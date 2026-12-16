//! CompassOne Client: the native Remote front end. Runs on a second computer (Mac / Windows): pair with CompassOne using
//! its address and pairing code, pick a pane to mirror (both sides can type), browse / download / upload the files in
//! that pane's working directory on the server, and run the agent commands of every pane that picked this computer as
//! its executor device. MCP servers set up here (`mcp.json`) offer their tools to those agents too.

#![cfg_attr(windows, windows_subsystem = "windows")]

mod files;
mod fonts;
mod mcp_panel;
mod mirror;

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use egui::{vec2, Color32, RichText};
use serde::{Deserialize, Serialize};
use vg_link::client::{ActState, Activity, Conn, Event, Pairing, Session, Target, Work};
use vg_link::exec::{Executor, Shell};
use vg_link::mcp_host::McpHost;
use vg_link::proto::{PaneInfo, PaneStatus, Request};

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
    /// MCP tools (`server/tool`) that run without asking even when asking is on
    allowed_tools: Vec<String>,
}

fn config_path() -> PathBuf {
    dirs::config_dir().unwrap_or_else(vg_link::exec::home_dir).join("CompassOne Client").join("client.json")
}

impl Config {
    fn load() -> Config {
        let mut cfg: Config = std::fs::read(config_path()).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        // Pairings from an incompatible protocol (an older CompassOne) can't resume: pair again
        if cfg.pairing.as_ref().is_some_and(|p| p.version != vg_link::proto::VERSION) {
            cfg.pairing = None;
        }
        cfg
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

/// `192.168.1.20` or `192.168.1.20:8787`
fn parse_addr(s: &str) -> Result<SocketAddr, String> {
    let s = s.trim().trim_start_matches("https://").trim_end_matches('/');
    let with_port = if s.contains(':') { s.to_string() } else { format!("{s}:{}", vg_link::DEFAULT_PORT) };
    with_port.parse().map_err(|_| t("地址格式不对,应该像 192.168.1.20:8787", "Address should look like 192.168.1.20:8787").to_string())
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
    /// The Files view instead of the mirrored screen
    show_files: bool,
    files: files::FilesView,
    /// This computer's MCP servers (runs whether or not connected)
    host: Arc<McpHost>,
    show_mcp: bool,
    ctx: egui::Context,
}

impl ClientApp {
    fn new(cc: &eframe::CreationContext) -> ClientApp {
        fonts::install(&cc.egui_ctx);
        let cfg = Config::load();
        EN.store(cfg.english.unwrap_or_else(system_is_english), Ordering::Relaxed);
        vg_link::client::set_english(EN.load(Ordering::Relaxed));
        let executor = Arc::new(Executor::new(Shell::detect(), vg_link::exec::home_dir()));
        let host = Arc::new(McpHost::new(config_path().with_file_name(vg_link::mcp_host::CONFIG_FILE)));
        {
            let ctx = cc.egui_ctx.clone();
            host.set_notify(move || ctx.request_repaint());
        }
        // Tests (screenshots) must not start the user's real servers
        if !cfg!(test) {
            host.reload();
        }
        let mut app = ClientApp {
            addr: cfg.last_addr.clone(),
            code: String::new(),
            cfg,
            session: None,
            executor,
            form_error: None,
            show_activity: true,
            expanded: None,
            show_files: false,
            files: files::FilesView::default(),
            host,
            show_mcp: false,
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
        let session = Session::start_with_host(target, self.executor.clone(), Some(self.host.clone()), VERSION, self.cfg.ask, move || ctx.request_repaint());
        session.set_allowed_tools(self.cfg.allowed_tools.clone());
        self.session = Some(session);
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
            self.form_error = Some(t("配对码是 8 位,像 ABCD-EFGH", "The code has 8 characters, like ABCD-EFGH").into());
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
                    "连接到另一台电脑上的 CompassOne:这里能看到并操作它的窗格;选这台电脑作为「执行设备」的窗格,里面的 Claude Code / Codex / Copilot 会在这台电脑上执行命令、读写文件。",
                    "Connect to CompassOne on another computer: see and type into its panes here. Panes that pick this computer as their executor run their Claude Code / Codex / Copilot commands and file operations here.",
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
                    ui.label(RichText::new(t("或者用新的配对码配对:", "Or pair with a new code:")).weak());
                    ui.add_space(6.0);
                }
                egui::Grid::new("form").num_columns(2).spacing(vec2(10.0, 10.0)).show(ui, |ui| {
                    ui.label(t("服务端地址", "Server address"));
                    ui.add(egui::TextEdit::singleline(&mut self.addr).hint_text("192.168.1.20:8787").desired_width(220.0));
                    ui.end_row();
                    ui.label(t("配对码", "Pairing code"));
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
                    "地址和配对码在 CompassOne 状态栏的「远程」里。连上后,那边选这台电脑执行的窗格里,Agent 能在这台电脑上执行任何命令:只连你自己信任的电脑。",
                    "Find the address and pairing code under Remote in CompassOne's status bar. Once connected, the agent of any pane that picks this computer can run any command here: only connect to computers you trust.",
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
                    let running = self.host.catalog().len();
                    let label = if running > 0 { format!("MCP ({running})") } else { "MCP".to_string() };
                    ui.toggle_value(&mut self.show_mcp, label)
                        .on_hover_text(t("这台电脑上给服务端 Agent 用的 MCP 服务器", "MCP servers on this computer that the server's agents can use"));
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

        let panes = session.panes();
        let shown = session.screen_pane();
        if !panes.is_empty() {
            egui::Panel::left("panes").default_size(230.0).min_size(160.0).resizable(true).show(ui, |ui| {
                pane_list(ui, &panes, shown, session);
            });
        }

        let asking = activity.iter().any(|a| a.state == ActState::Asking);
        let show_files = &mut self.show_files;
        let files_view = &mut self.files;
        egui::CentralPanel::default().show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.selectable_value(show_files, false, t("屏幕", "Screen"));
                ui.selectable_value(show_files, true, t("文件", "Files"))
                    .on_hover_text(t("服务端这个窗格工作目录里的文件:点文件下载,也可以上传", "Files in this pane's working directory on the server: click to download, or upload"));
                if !*show_files {
                    if let Some(p) = panes.iter().find(|p| Some(p.id) == shown) {
                        ui.separator();
                        pane_status_line(ui, p, session);
                    }
                }
            });
            if *show_files {
                files_view.show(ui, session, shown);
                return;
            }
            match session.screen().1 {
                Some(screen) => {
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
        if self.show_mcp {
            let allowed = self.session.as_ref().map(|s| s.allowed_tools()).unwrap_or_default();
            if let Some(mcp_panel::Action::ClearAllowed) = mcp_panel::show(ui.ctx(), &mut self.show_mcp, &self.host, &allowed) {
                if let Some(s) = &self.session {
                    s.set_allowed_tools(Vec::new());
                }
                self.cfg.allowed_tools.clear();
                self.cfg.save();
            }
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
                    Work::Tool { server, tool, args, read_only } => {
                        ui.label(format!("{} {server} {} {tool}", t("MCP 服务器", "MCP server"), t("的工具", "· tool")));
                        if *read_only {
                            ui.label(RichText::new(t("服务器标注为只读(仅供参考)", "The server marks it read-only (for information only)")).small().weak());
                        }
                        if let Some(desc) = self.host.tool(server, tool).map(|t| t.description).filter(|d| !d.is_empty()) {
                            let short: String = desc.chars().take(300).collect();
                            ui.label(RichText::new(short).small().weak());
                        }
                        let pretty = serde_json::to_string_pretty(args).unwrap_or_default();
                        let mut shown: String = pretty.chars().take(3000).collect();
                        if shown.len() < pretty.len() {
                            shown.push('…');
                        }
                        ui.label(RichText::new(shown).monospace().small());
                    }
                    Work::Exec(Request::Shell { command, .. }) => {
                        ui.label(RichText::new(command).monospace());
                    }
                    Work::Exec(Request::WriteFile { path, content }) => {
                        ui.label(format!("{} {path}", t("写入文件", "Write file")));
                        let preview: String = content.lines().take(30).collect::<Vec<_>>().join("\n");
                        ui.label(RichText::new(preview).monospace().small());
                    }
                    Work::Exec(Request::EditFile { path, old_string, new_string, .. }) => {
                        ui.label(format!("{} {path}", t("修改文件", "Edit file")));
                        ui.label(RichText::new(format!("- {old_string}")).monospace().small().color(Color32::from_rgb(0xe0, 0x5a, 0x4f)));
                        ui.label(RichText::new(format!("+ {new_string}")).monospace().small().color(Color32::from_rgb(0x3f, 0xb9, 0x50)));
                    }
                    Work::Exec(other) => {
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
                    // Commands: stop asking altogether (as before). MCP tools: only this tool of this server
                    let always = if a.req.tool_key().is_some() { t("允许,这个工具以后不再询问", "Allow, and don't ask again for this tool") } else { t("允许,以后不再询问", "Allow, and stop asking") };
                    if ui.button(always).clicked() {
                        answer = Some((true, true));
                    }
                });
            });
        if let Some((yes, stop_asking)) = answer {
            if let Some(key) = a.req.tool_key().filter(|_| stop_asking) {
                session.allow_tool(&key);
                self.cfg.allowed_tools = session.allowed_tools();
                self.cfg.save();
                return;
            }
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

fn rgb(c: [u8; 3]) -> Color32 {
    Color32::from_rgb(c[0], c[1], c[2])
}

/// Status light, same colors and meaning as in CompassOne: steady green idle, red fan running, yellow/green blink done
/// (not yet seen), fast yellow/red blink waiting for an answer. Returns whether it animates
fn status_light(ui: &egui::Ui, center: egui::Pos2, r: f32, status: PaneStatus) -> bool {
    use std::f64::consts::TAU;
    let time = ui.input(|i| i.time);
    let (main, other) = status.colors();
    let painter = ui.painter();
    match (status, other) {
        (PaneStatus::Busy, _) => {
            // A spinning three-blade fan: a different shape from the dot, so red-green colorblind users can tell it apart
            let spin = (time * TAU).rem_euclid(TAU) as f32;
            let radius = r + 0.8;
            for k in 0..3 {
                let a0 = spin + k as f32 * std::f32::consts::TAU / 3.0;
                let mut pts = vec![center];
                pts.extend((0..=6).map(|j| {
                    let a = a0 + j as f32 / 6.0 * 1.13;
                    center + radius * vec2(a.cos(), a.sin())
                }));
                painter.add(egui::Shape::convex_polygon(pts, rgb(main), egui::Stroke::NONE));
            }
            painter.circle_filled(center, radius * 0.28, rgb(main));
            true
        }
        (_, Some(other)) => {
            let phase = (0.5 + 0.5 * (time * TAU * status.blink_hz()).cos()) as f32;
            let k = ((phase - 0.5) * 3.0 + 0.5).clamp(0.0, 1.0);
            let color = rgb(other).lerp_to_gamma(rgb(main), k);
            painter.circle_filled(center, r + 2.5, color.gamma_multiply(0.25));
            painter.circle_filled(center, r, color);
            true
        }
        _ => {
            painter.circle_filled(center, r, rgb(main));
            false
        }
    }
}

fn status_label(status: PaneStatus) -> &'static str {
    let (zh, en) = status.label();
    t(zh, en)
}

/// The server's panes, like the web page's list: tab number, title, status light, claude badge, and ⚙ for panes whose
/// agent runs its commands on this computer. Click a row to mirror that pane
fn pane_list(ui: &mut egui::Ui, panes: &[PaneInfo], shown: Option<u64>, session: &Session) {
    ui.add_space(6.0);
    ui.label(RichText::new(t("服务端窗格", "Server panes")).strong());
    ui.add_space(4.0);
    let mut animating = false;
    egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
        for p in panes {
            let selected = shown == Some(p.id);
            let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 28.0), egui::Sense::click());
            let visuals = ui.visuals();
            if selected {
                ui.painter().rect_filled(rect, 5.0, visuals.selection.bg_fill.gamma_multiply(0.6));
            } else if resp.hovered() {
                ui.painter().rect_filled(rect, 5.0, visuals.widgets.hovered.weak_bg_fill);
            }
            animating |= status_light(ui, egui::pos2(rect.min.x + 12.0, rect.center().y), 4.0, p.status);
            let text_color = if selected { visuals.strong_text_color() } else { visuals.text_color() };
            // Badges on the right, title in what's left
            let mut right = rect.max.x - 6.0;
            let small = egui::FontId::proportional(11.0);
            if p.executor {
                let g = ui.painter().layout_no_wrap("⚙".into(), egui::FontId::proportional(13.0), Color32::from_rgb(0x5c, 0xc8, 0xff));
                right -= g.size().x;
                ui.painter().galley(egui::pos2(right, rect.center().y - g.size().y / 2.0), g, Color32::WHITE);
                right -= 6.0;
            }
            if p.claude {
                let g = ui.painter().layout_no_wrap("claude".into(), small.clone(), visuals.weak_text_color());
                right -= g.size().x;
                ui.painter().galley(egui::pos2(right, rect.center().y - g.size().y / 2.0), g, Color32::WHITE);
                right -= 6.0;
            }
            let title_x = rect.min.x + 24.0;
            let job = egui::text::LayoutJob::simple_singleline(format!("{}  {}", p.tab, p.title), egui::FontId::proportional(13.0), text_color);
            let mut job = job;
            job.wrap = egui::text::TextWrapping::truncate_at_width((right - title_x).max(10.0));
            let g = ui.painter().layout_job(job);
            ui.painter().galley(egui::pos2(title_x, rect.center().y - g.size().y / 2.0), g, text_color);

            let mut tip = format!("{}  {}\n{}", p.tab, p.title, status_label(p.status));
            if p.active {
                tip.push_str(t("\n服务端正看着这个窗格", "\nFocused on the server"));
            }
            if p.executor {
                tip.push_str(t("\n⚙ 这个窗格的 Agent 在这台电脑上执行命令", "\n⚙ This pane's agent runs its commands on this computer"));
            }
            if p.claude {
                tip.push_str(t("\n窗格里在运行 Claude Code", "\nClaude Code is running in this pane"));
            }
            if resp.on_hover_text(tip).clicked() {
                session.watch(p.id);
            }
        }
    });
    if animating {
        let focused = ui.input(|i| i.focused);
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(if focused { 33 } else { 200 }));
    }
}

/// Above the mirror: the pane's status, whether the server shows it, and "show on server" (same as the web page)
fn pane_status_line(ui: &mut egui::Ui, p: &PaneInfo, session: &Session) {
    ui.horizontal(|ui| {
        ui.label(RichText::new(status_label(p.status)).small().strong());
        if p.active {
            ui.label(RichText::new(t("· 服务端正看着这个窗格", "· Focused on the server")).small().weak());
        } else if ui.small_button(t("在服务端切过去", "Show on server")).clicked() {
            session.focus(p.id);
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.label(RichText::new(t("点击画面后可直接输入", "Click the screen to type")).small().weak());
        });
    });
}

fn activity_list(ui: &mut egui::Ui, activity: &[Activity], expanded: &mut Option<u64>, session: &Session) {
    ui.label(RichText::new(t("服务端发来的请求", "Requests from the server")).strong());
    ui.add_space(4.0);
    if activity.is_empty() {
        ui.label(RichText::new(t("还没有。CompassOne 窗格里的 Agent 执行命令时会出现在这里。", "None yet. Commands from the agent in a CompassOne pane show up here.")).weak().small());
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
    use vg_link::devices::{Code, Devices};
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
        fn list(&self) -> Vec<PaneInfo> {
            vec![
                PaneInfo { id: 1, tab: 1, title: "project".into(), status: PaneStatus::Busy, claude: true, ..PaneInfo::default() },
                PaneInfo { id: 2, tab: 2, title: "docs".into(), active: true, ..PaneInfo::default() },
                PaneInfo { id: 3, tab: 2, title: "server".into(), status: PaneStatus::Waiting, claude: true, ..PaneInfo::default() },
            ]
        }
        fn focus(&self, _: u64) -> bool {
            true
        }
        fn cwd(&self, _: u64) -> Option<PathBuf> {
            std::env::var_os("VG_DEMO_DIR").map(PathBuf::from)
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
        let devices = Arc::new(Devices::in_memory());
        let hub = Hub::new(devices.clone(), vg_link::pair::fingerprint(&id.cert), Arc::new(DemoPane)).unwrap();
        let server =
            vg_remote::Server::start(std::net::Ipv4Addr::LOCALHOST, 0, id.server_config().unwrap(), devices.clone(), Arc::new(DemoPane), Some(hub.handle()))
                .unwrap();
        let Code::Active { code, .. } = devices.code() else { panic!("locked") };

        let mut h = Harness::builder().with_size(vec2(1100.0, 640.0)).with_pixels_per_point(2.0).wgpu().build_eframe(|cc| {
            let mut app = ClientApp::new(cc);
            app.session = None;
            app.cfg = Config::default();
            app.addr = format!("127.0.0.1:{}", server.port());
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
        hub.set_executor(1, Some(&devices.list()[0].id));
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

        // Files view (VG_DEMO_DIR = the pane's working directory): list, one download done, one upload running
        if std::env::var_os("VG_DEMO_DIR").is_some() {
            h.state_mut().show_files = true;
            h.state_mut().show_activity = false;
            save(&mut h, &dir, "44-client-files");
            let into = dir.join("downloads");
            std::fs::create_dir_all(&into).unwrap();
            let s = h.state().session.as_ref().unwrap();
            s.download(1, "big.bin", &into);
            s.download(1, "missing.txt", &into);
            save(&mut h, &dir, "45-client-transfers");
        }
        // The test session must not write the real client config
        h.state_mut().session = None;
    }
}
