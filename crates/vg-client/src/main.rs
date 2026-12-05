//! CompassOne Client: the simplified app for client mode. Runs on the second computer (Mac / Windows):
//! connect to a CompassOne pane with its address and code, then the agent in that pane runs its commands here,
//! and this window mirrors the pane (both sides can type).

#![cfg_attr(windows, windows_subsystem = "windows")]

mod fonts;
mod mirror;

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use egui::{vec2, Color32, RichText};
use serde::{Deserialize, Serialize};
use vg_link::client::{ActState, Activity, Conn, Event, Pairing, Session, Target};
use vg_link::exec::{Executor, Shell};
use vg_link::proto::Request;

const VERSION: &str = env!("CARGO_PKG_VERSION");

static EN: AtomicBool = AtomicBool::new(false);

fn t(zh: &'static str, en: &'static str) -> &'static str {
    if EN.load(Ordering::Relaxed) { en } else { zh }
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct Config {
    pairing: Option<Pairing>,
    last_addr: String,
    /// Ask before running each request
    ask: bool,
    /// None = follow the system
    english: Option<bool>,
}

fn config_path() -> PathBuf {
    dirs::config_dir().unwrap_or_else(vg_link::exec::home_dir).join("CompassOne Client").join("client.json")
}

impl Config {
    fn load() -> Config {
        std::fs::read(config_path()).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
    }

    fn save(&self) {
        if cfg!(test) {
            return;
        }
        let path = config_path();
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Ok(json) = serde_json::to_vec_pretty(self) {
            // The token in here reconnects to the server: keep it private
            #[cfg(unix)]
            {
                use std::io::Write;
                use std::os::unix::fs::OpenOptionsExt;
                if let Ok(mut f) = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&path) {
                    let _ = f.write_all(&json);
                }
            }
            #[cfg(not(unix))]
            let _ = std::fs::write(&path, json);
        }
    }
}

fn system_is_english() -> bool {
    let locale = ["LC_ALL", "LC_MESSAGES", "LANG"].iter().filter_map(|k| std::env::var(k).ok()).find(|v| !v.is_empty() && v != "C");
    match locale {
        Some(l) => !l.to_ascii_lowercase().starts_with("zh"),
        // Windows has no LANG; macOS apps launched from Finder neither: default to Chinese like CompassOne
        None => false,
    }
}

/// `192.168.1.20` or `192.168.1.20:8788`
fn parse_addr(s: &str) -> Result<SocketAddr, String> {
    let s = s.trim().trim_start_matches("https://").trim_end_matches('/');
    let with_port = if s.contains(':') { s.to_string() } else { format!("{s}:{}", vg_link::DEFAULT_PORT) };
    with_port.parse().map_err(|_| t("地址格式不对,应该像 192.168.1.20:8788", "Address should look like 192.168.1.20:8788").to_string())
}

struct ClientApp {
    cfg: Config,
    addr: String,
    code: String,
    session: Option<Session>,
    executor: Arc<Executor>,
    form_error: Option<String>,
    show_activity: bool,
    expanded: Option<u64>,
    ctx: egui::Context,
}

impl ClientApp {
    fn new(cc: &eframe::CreationContext) -> ClientApp {
        fonts::install(&cc.egui_ctx);
        let cfg = Config::load();
        EN.store(cfg.english.unwrap_or_else(system_is_english), Ordering::Relaxed);
        vg_link::client::set_english(EN.load(Ordering::Relaxed));
        let executor = Arc::new(Executor::new(Shell::detect(), vg_link::exec::home_dir()));
        let mut app = ClientApp {
            addr: cfg.last_addr.clone(),
            code: String::new(),
            cfg,
            session: None,
            executor,
            form_error: None,
            show_activity: true,
            expanded: None,
            ctx: cc.egui_ctx.clone(),
        };
        // Paired before: reconnect right away
        if let Some(p) = app.cfg.pairing.clone() {
            app.start(Target::Resume(p));
        }
        app
    }

    fn start(&mut self, target: Target) {
        let ctx = self.ctx.clone();
        self.session = Some(Session::start(target, self.executor.clone(), VERSION, self.cfg.ask, move || ctx.request_repaint()));
    }

    fn connect(&mut self) {
        let addr = match parse_addr(&self.addr) {
            Ok(a) => a,
            Err(e) => {
                self.form_error = Some(e);
                return;
            }
        };
        let code = vg_link::pair::normalize(&self.code);
        if code.len() != 8 {
            self.form_error = Some(t("授权码是 8 位,像 ABCD-EFGH", "The code has 8 characters, like ABCD-EFGH").into());
            return;
        }
        self.form_error = None;
        self.cfg.last_addr = self.addr.trim().to_string();
        self.cfg.save();
        self.start(Target::Pair { addr, code });
    }

    fn pump_events(&mut self) {
        let Some(s) = &self.session else { return };
        for e in s.take_events() {
            match e {
                Event::Paired(p) => {
                    self.cfg.pairing = Some(p);
                    self.code.clear();
                }
                Event::Forget => self.cfg.pairing = None,
            }
            self.cfg.save();
        }
    }
}

impl eframe::App for ClientApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.pump_events();
        let conn = self.session.as_ref().map(|s| s.conn());
        match conn {
            None | Some(Conn::Stopped { .. }) => {
                let reason = match conn {
                    Some(Conn::Stopped { reason }) => Some(reason),
                    _ => None,
                };
                self.form(ui, reason);
            }
            Some(conn) => self.main_view(ui, conn),
        }
    }
}

impl ClientApp {
    fn form(&mut self, ui: &mut egui::Ui, reason: Option<String>) {
        egui::CentralPanel::default().show(ui, |ui| {
            ui.add_space(24.0);
            ui.vertical_centered(|ui| {
                ui.set_max_width(420.0);
                ui.heading("CompassOne Client");
                ui.add_space(4.0);
                ui.label(RichText::new(t(
                    "连接到另一台电脑上 CompassOne 的一个窗格:那里的 Claude / Codex 会在这台电脑上执行命令、读写文件,这里能看到并操作那个窗格。",
                    "Connect to a pane of CompassOne on another computer: Claude / Codex there run their commands and file operations on this computer, and you can see and type into that pane here.",
                )).weak());
                ui.add_space(16.0);
                if let Some(r) = reason.as_ref().or(self.form_error.as_ref()) {
                    ui.label(RichText::new(r).color(Color32::from_rgb(0xe0, 0x5a, 0x4f)));
                    ui.add_space(8.0);
                }
                if let Some(p) = self.cfg.pairing.clone() {
                    ui.group(|ui| {
                        ui.label(format!("{}{} ({})", t("已配对:", "Paired with: "), p.server, p.addr));
                        ui.horizontal(|ui| {
                            if ui.button(t("重新连接", "Reconnect")).clicked() {
                                self.start(Target::Resume(p.clone()));
                            }
                            if ui.button(t("忘记配对", "Forget pairing")).clicked() {
                                self.cfg.pairing = None;
                                self.cfg.save();
                                self.session = None;
                            }
                        });
                    });
                    ui.add_space(12.0);
                    ui.label(RichText::new(t("或者用新的授权码配对:", "Or pair with a new code:")).weak());
                    ui.add_space(6.0);
                }
                egui::Grid::new("form").num_columns(2).spacing(vec2(10.0, 10.0)).show(ui, |ui| {
                    ui.label(t("服务端地址", "Server address"));
                    ui.add(egui::TextEdit::singleline(&mut self.addr).hint_text("192.168.1.20:8788").desired_width(220.0));
                    ui.end_row();
                    ui.label(t("授权码", "Code"));
                    let code = ui.add(
                        egui::TextEdit::singleline(&mut self.code)
                            .hint_text("ABCD-EFGH")
                            .desired_width(220.0)
                            .font(egui::TextStyle::Monospace),
                    );
                    if code.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                        self.connect();
                    }
                    ui.end_row();
                });
                ui.add_space(12.0);
                if ui.add_sized(vec2(160.0, 30.0), egui::Button::new(t("连接", "Connect"))).clicked() {
                    self.connect();
                }
                ui.add_space(16.0);
                ui.label(RichText::new(t(
                    "地址和授权码在 CompassOne 状态栏的「客户端模式」里。连上后,那边的 Agent 能在这台电脑上执行任何命令:只连你自己信任的电脑。",
                    "Find the address and code under Client mode in CompassOne's status bar. Once connected, the agent there can run any command on this computer: only connect to computers you trust.",
                )).small().weak());
                ui.add_space(20.0);
                self.language_switch(ui);
            });
        });
    }

    fn language_switch(&mut self, ui: &mut egui::Ui) {
        let en = EN.load(Ordering::Relaxed);
        if ui.small_button(if en { "中文" } else { "English" }).clicked() {
            EN.store(!en, Ordering::Relaxed);
            vg_link::client::set_english(!en);
            self.cfg.english = Some(!en);
            self.cfg.save();
        }
    }

    fn main_view(&mut self, ui: &mut egui::Ui, conn: Conn) {
        let Some(session) = self.session.as_ref() else { return };
        let activity = session.activity();
        let mut disconnect = false;
        egui::Panel::top("bar").show(ui, |ui| {
            ui.horizontal(|ui| {
                let (color, text) = match &conn {
                    Conn::Connected { server } => (Color32::from_rgb(0x3f, 0xb9, 0x50), format!("{}{server}", t("已连接 ", "Connected to "))),
                    Conn::Connecting => (Color32::from_rgb(0xd9, 0xa4, 0x41), t("正在连接…", "Connecting…").to_string()),
                    Conn::Reconnecting { reason } => (Color32::from_rgb(0xd9, 0xa4, 0x41), reason.clone()),
                    Conn::Stopped { reason } => (Color32::GRAY, reason.clone()),
                };
                let (r, _) = ui.allocate_exact_size(vec2(10.0, 10.0), egui::Sense::hover());
                ui.painter().circle_filled(r.center(), 4.5, color);
                ui.label(text);
                ui.separator();
                ui.label(RichText::new(format!("{} · {}", self.executor.shell().name(), self.executor.cwd().display())).weak().small());
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button(t("断开", "Disconnect")).clicked() {
                        disconnect = true;
                    }
                    ui.toggle_value(&mut self.show_activity, t("活动记录", "Activity"));
                    let mut ask = session.ask();
                    if ui
                        .checkbox(&mut ask, t("逐条确认", "Ask before running"))
                        .on_hover_text(t("每条命令 / 文件操作执行前先问你", "Ask before each command or file operation"))
                        .changed()
                    {
                        session.set_ask(ask);
                        self.cfg.ask = ask;
                        self.cfg.save();
                    }
                });
            });
        });

        if self.show_activity {
            egui::Panel::right("activity").default_size(340.0).resizable(true).show(ui, |ui| {
                activity_list(ui, &activity, &mut self.expanded, session);
            });
        }

        let asking = activity.iter().any(|a| a.state == ActState::Asking);
        egui::CentralPanel::default().show(ui, |ui| {
            let (_, screen) = session.screen();
            match screen {
                Some(screen) => {
                    ui.label(RichText::new(format!("{}  ·  {}", screen.title, t("点击画面后可直接输入", "Click the screen to type"))).small().weak());
                    egui::Frame::new().show(ui, |ui| {
                        mirror::show(ui, &screen, session, !asking);
                    });
                }
                None => {
                    ui.centered_and_justified(|ui| ui.label(RichText::new(t("等待服务端画面…", "Waiting for the server's screen…")).weak()));
                }
            }
        });

        if let Some(asking) = activity.iter().find(|a| a.state == ActState::Asking) {
            self.approval(ui.ctx(), asking);
        }
        if disconnect {
            self.session = None;
        }
    }

    fn approval(&mut self, ctx: &egui::Context, a: &Activity) {
        let Some(session) = self.session.as_ref() else { return };
        let mut answer = None;
        egui::Window::new(t("服务端请求执行", "The server wants to run"))
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .default_width(460.0)
            .show(ctx, |ui| {
                egui::ScrollArea::vertical().max_height(260.0).show(ui, |ui| match &a.req {
                    Request::Shell { command, .. } => {
                        ui.label(RichText::new(command).monospace());
                    }
                    Request::WriteFile { path, content } => {
                        ui.label(format!("{} {path}", t("写入文件", "Write file")));
                        let preview: String = content.lines().take(30).collect::<Vec<_>>().join("\n");
                        ui.label(RichText::new(preview).monospace().small());
                    }
                    Request::EditFile { path, old_string, new_string, .. } => {
                        ui.label(format!("{} {path}", t("修改文件", "Edit file")));
                        ui.label(RichText::new(format!("- {old_string}")).monospace().small().color(Color32::from_rgb(0xe0, 0x5a, 0x4f)));
                        ui.label(RichText::new(format!("+ {new_string}")).monospace().small().color(Color32::from_rgb(0x3f, 0xb9, 0x50)));
                    }
                    other => {
                        ui.label(RichText::new(other.summary()).monospace());
                    }
                });
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if ui.button(t("允许", "Allow")).clicked() || ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                        answer = Some((true, false));
                    }
                    if ui.button(t("拒绝", "Decline")).clicked() || ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                        answer = Some((false, false));
                    }
                    if ui.button(t("允许,以后不再询问", "Allow, and stop asking")).clicked() {
                        answer = Some((true, true));
                    }
                });
            });
        if let Some((yes, stop_asking)) = answer {
            session.approve(a.id, yes);
            if stop_asking {
                session.set_ask(false);
                self.cfg.ask = false;
                self.cfg.save();
                // Approve the rest that were already waiting
                for other in session.activity().iter().filter(|o| o.state == ActState::Asking) {
                    session.approve(other.id, true);
                }
            }
        }
    }
}

fn activity_list(ui: &mut egui::Ui, activity: &[Activity], expanded: &mut Option<u64>, session: &Session) {
    ui.label(RichText::new(t("服务端发来的请求", "Requests from the server")).strong());
    ui.add_space(4.0);
    if activity.is_empty() {
        ui.label(RichText::new(t("还没有。服务端窗格里的 Claude / Codex 执行命令时会出现在这里。", "None yet. Commands from Claude / Codex in the server pane show up here.")).weak().small());
        return;
    }
    egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
        for a in activity.iter().rev() {
            let (mark, color) = match a.state {
                ActState::Asking => ("?", Color32::from_rgb(0xd9, 0xa4, 0x41)),
                ActState::Running => ("…", Color32::from_rgb(0x5c, 0xa8, 0xff)),
                ActState::Done => ("✓", Color32::from_rgb(0x3f, 0xb9, 0x50)),
                ActState::Failed => ("✗", Color32::from_rgb(0xe0, 0x5a, 0x4f)),
                ActState::Declined => ("⊘", Color32::GRAY),
            };
            let took = a.took.map(|d| format!("{:.1}s", d.as_secs_f32())).unwrap_or_default();
            let open = *expanded == Some(a.id);
            let resp = ui
                .horizontal(|ui| {
                    ui.label(RichText::new(mark).color(color).monospace());
                    ui.add(egui::Label::new(RichText::new(a.req.summary()).monospace().small()).truncate().sense(egui::Sense::click()))
                        .on_hover_text(t("点击看输出", "Click for output"))
                        .clicked()
                        || ui.label(RichText::new(took).weak().small()).clicked()
                })
                .inner;
            if resp {
                *expanded = if open { None } else { Some(a.id) };
            }
            if open {
                if a.state == ActState::Running && ui.small_button(t("终止", "Stop")).clicked() {
                    session.cancel(a.id);
                }
                if let Some(out) = &a.output {
                    egui::Frame::new().fill(ui.visuals().extreme_bg_color).inner_margin(6.0).show(ui, |ui| {
                        egui::ScrollArea::vertical().id_salt(a.id).max_height(220.0).show(ui, |ui| {
                            ui.add(egui::Label::new(RichText::new(out).monospace().small()).wrap());
                        });
                    });
                }
            }
        }
    });
}

fn main() -> eframe::Result {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("warn")).init();
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("CompassOne Client")
            .with_inner_size([1100.0, 680.0])
            .with_min_inner_size([520.0, 360.0]),
        ..Default::default()
    };
    eframe::run_native("CompassOne Client", options, Box::new(|cc| Ok(Box::new(ClientApp::new(cc)))))
}

#[cfg(test)]
mod shots {
    //! Client screenshots, rendered off-screen against an in-process server. Skipped by default:
    //!   VG_SHOTS=/tmp/shots cargo test -p vg-client -- --ignored --nocapture
    use super::*;
    use egui_kittest::Harness;
    use vg_link::proto::{Run, Screen};
    use vg_link::server::{Hub, Panes};

    struct DemoPane;

    impl Panes for DemoPane {
        fn write(&self, _: u64, _: &str, _: bool) -> bool {
            true
        }
        fn screen(&self, _: u64) -> Option<Screen> {
            let fg = [0xd4, 0xd4, 0xd4];
            let bg = [0x1e, 0x1e, 0x1e];
            let run = |col: u16, text: &str, c: [u8; 3]| Run { col, text: text.into(), fg: c, bg, flags: 0 };
            let mut lines = vec![Vec::new(); 24];
            lines[0] = vec![run(0, "me@mac project % ", fg), run(17, "claude", [0x5c, 0xc8, 0xff])];
            lines[2] = vec![run(0, "⏺ ", [0x3f, 0xb9, 0x50]), run(2, "compassone - remote_shell (MCP)(command: \"git status\")", fg)];
            lines[3] = vec![run(0, "  ⎿  On branch main · nothing to commit", [0x99, 0x99, 0x99])];
            let wide = |col: u16, text: &str, c: [u8; 3]| Run { col, text: text.into(), fg: c, bg, flags: Run::WIDE };
            lines[5] = vec![run(0, "⏺ ", fg), wide(2, "工作区是干净的,", fg), wide(18, "没有", [0xe5, 0xe5, 0x10]), wide(22, "未提交的改动。", fg)];
            lines[7] = vec![run(0, "> ", fg)];
            Some(Screen { cols: 100, rows: 24, fg, bg, cursor_color: [0xff, 0xff, 0xff], cursor: Some((2, 7)), lines, title: "project".into(), app_cursor: false })
        }
    }

    fn save(h: &mut Harness<'_, ClientApp>, dir: &std::path::Path, name: &str) {
        for _ in 0..10 {
            h.step();
            std::thread::sleep(std::time::Duration::from_millis(30));
        }
        let img = h.render().expect("wgpu render");
        img.save(dir.join(format!("{name}.png"))).unwrap();
        eprintln!("saved {name}");
    }

    #[test]
    #[ignore]
    fn client_shots() {
        let Some(dir) = std::env::var_os("VG_SHOTS").map(PathBuf::from) else {
            eprintln!("skipped: set VG_SHOTS=<dir>");
            return;
        };
        std::fs::create_dir_all(&dir).unwrap();
        let id = vg_remote::tls::generate(&[]).unwrap();
        let hub = Hub::start(std::net::Ipv4Addr::LOCALHOST, 0, id.server_config().unwrap(), vg_link::pair::fingerprint(&id.cert), Arc::new(DemoPane)).unwrap();
        let code = hub.bind(1).unwrap();

        let mut h = Harness::builder().with_size(vec2(1100.0, 640.0)).with_pixels_per_point(2.0).wgpu().build_eframe(|cc| {
            let mut app = ClientApp::new(cc);
            app.session = None;
            app.cfg = Config::default();
            app.addr = hub.addr().to_string();
            app.code = code.clone();
            app
        });
        save(&mut h, &dir, "41-client-form");

        h.state_mut().connect();
        for _ in 0..100 {
            h.step();
            if matches!(h.state().session.as_ref().map(|s| s.conn()), Some(Conn::Connected { .. })) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(30));
        }
        let handle = hub.handle();
        std::thread::spawn({
            let handle = handle.clone();
            move || handle.call(1, Request::Shell { command: "echo ok".into(), timeout_ms: None }, &AtomicBool::new(false))
        })
        .join()
        .unwrap();
        save(&mut h, &dir, "42-client-connected");

        h.state().session.as_ref().unwrap().set_ask(true);
        let t = std::thread::spawn(move || handle.call(1, Request::Shell { command: "Remove-Item -Recurse .\\build".into(), timeout_ms: None }, &AtomicBool::new(false)));
        save(&mut h, &dir, "43-client-approval");
        let s = h.state().session.as_ref().unwrap();
        let id = s.activity().last().unwrap().id;
        s.approve(id, false);
        t.join().unwrap();
        // The test session must not write the real client config
        h.state_mut().session = None;
    }
}
