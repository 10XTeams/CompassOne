//! "Remote" popup: on/off switch, address and port, pairing QR code + code, paired devices (revoke), and the executor
//! device of the current pane; plus handing the pane list to the connection threads every frame.

use egui::{vec2, Color32, Rect, RichText, Sense};
use vg_core::i18n::t;
use vg_core::tr;
use vg_link::devices::{Code, Device, Kind as DeviceKind};

use super::CompassOneApp;
use crate::kit::{self, Kind};
use crate::remote::Entry;
use crate::style::{self, palette};

/// QR code side length (points)
const QR_SIDE: f32 = 176.0;

impl CompassOneApp {
    /// Bring the listener in line with the settings
    pub(crate) fn sync_remote(&mut self) {
        self.remote.apply(self.settings.remote_enabled, self.settings.remote_port);
    }

    /// Every frame: refresh the pane list handed to the connection threads, handle "show on computer" taps from the web page
    pub(super) fn pump_remote(&mut self) {
        if self.settings.remote_enabled {
            // When it failed to start (e.g. port taken), apply retries with its own rate limit; switching Wi-Fi or an address change also re-listens here
            self.sync_remote();
        }
        if self.remote.server.is_none() && self.remote.hub.is_none() {
            return;
        }
        if let Some(id) = self.remote.panes.take_focus() {
            self.ws.focus_pane(id);
        }
        let active = self.ws.active_pane_id();
        let mut list = Vec::new();
        for (i, tab) in self.ws.tabs.iter().enumerate() {
            let tab_title = self.tab_title(i);
            let panes = tab.panes();
            for id in &panes {
                let Some(pane) = self.ws.panes.get(id) else { continue };
                // In a split tab each pane is its own entry, using its directory name; without splits use the tab name (possibly renamed by hand)
                let title = if panes.len() > 1 { pane.session.display_name() } else { tab_title.clone() };
                list.push(Entry { id: *id, tab: i + 1, title, active: Some(*id) == active, handle: pane.session.handle() });
            }
        }
        let theme = self.config.theme();
        self.remote.sync(list, &theme);
    }

    pub(super) fn remote_window(&mut self, ctx: &egui::Context) {
        let p = palette(ctx);
        let mut open = true;
        let mut changed = false;
        // The code renews itself, connections come and go, countdowns tick: refresh every second while the popup is open
        ctx.request_repaint_after(std::time::Duration::from_secs(1));
        kit::window("远程").anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0]).show(ctx, |ui| {
            ui.set_width(480.0);
            if kit::window_header(
                ui,
                t("远程", "Remote"),
                Some(t(
                    "在手机浏览器或另一台电脑的 CompassOne Client 上看窗格、向终端输入、下载和上传窗格工作目录里的文件;Client 还能替窗格执行 Claude Code / Codex / Copilot 的命令 · 只在局域网内,不经第三方服务器",
                    "See and type into panes from a phone browser or CompassOne Client on another computer, and download / upload files in a pane's working directory; the Client can also run a pane's Claude Code / Codex / Copilot commands · local network only, no third-party servers",
                )),
            ) {
                open = false;
            }
            egui::ScrollArea::vertical().max_height(ui.ctx().content_rect().height() - 160.0).show(ui, |ui| {
                kit::card(ui, |ui| self.remote_settings(ui, &p, &mut changed));
                if self.settings.remote_enabled {
                    ui.add_space(10.0);
                    kit::card(ui, |ui| self.pairing(ui, &p));
                }
                ui.add_space(10.0);
                kit::card(ui, |ui| self.device_list(ui, &p));
                if self.remote.hub.is_some() {
                    ui.add_space(10.0);
                    kit::card(ui, |ui| self.executor_picker(ui, &p));
                }
                ui.add_space(8.0);
                for note in [
                    t(
                        "手机 / 另一台电脑和这台电脑要在同一个局域网;路由器开了「AP 隔离」会连不上。首次开启时 macOS 可能询问是否允许传入连接,选「允许」。",
                        "The phone / other computer must be on the same local network as this one. It won't connect if the router has AP isolation on. The first time, macOS may ask whether to allow incoming connections. Choose Allow.",
                    ),
                    t(
                        "连接用 TLS 加密,证书是这台电脑自己签的:浏览器第一次打开会提示「连接不是私密连接」,点「显示详细信息」→「访问此网站」即可。自签证书挡得住偷听,挡不住有人冒充这台电脑:不要在公司或公共 Wi-Fi 上开启。Client 会记住这台电脑的密钥,冒充不了。",
                        "The connection is TLS-encrypted with a self-signed certificate: the first time, the browser warns the connection isn't private. Tap Show Details → visit this website. That stops eavesdropping but not someone impersonating this computer, so don't turn this on at work or on public Wi-Fi. The Client remembers this computer's key and can't be fooled.",
                    ),
                    t(
                        "配对码等同于这台电脑终端的控制权,不要发给别人。每台设备有自己的凭证,可单独撤销;配对码用过一次、10 分钟后或连错 5 次就会换。",
                        "The pairing code gives control of this computer's terminal. Don't share it. Every device gets its own credential and can be revoked on its own; the code changes after one use, after 10 minutes, or after 5 wrong tries.",
                    ),
                    t(
                        "文件:配对过的设备能浏览所选窗格的工作目录和它下面的文件夹,点文件下载到设备,也能把设备上的文件上传进来(同名不覆盖,自动改成「名称 (1)」)。指向工作目录之外的符号链接打不开。撤销设备或关闭远程后,正在进行的传输会立即停止,没传完的上传不会留下文件。",
                        "Files: paired devices can browse the selected pane's working directory and the folders below it, download files to the device and upload files from it (never replacing a file: a clash becomes \"name (1)\"). Links pointing outside the working directory can't be opened. Revoking a device or turning Remote off stops its transfers at once; an unfinished upload leaves nothing behind.",
                    ),
                ] {
                    ui.label(RichText::new(format!("·  {note}")).font(style::small()).color(p.text3));
                }
            });
        });
        if changed {
            let _ = self.settings.save();
            self.sync_remote();
        }
        self.show_remote = open;
    }

    /// Switch, address, port
    fn remote_settings(&mut self, ui: &mut egui::Ui, p: &style::Palette, changed: &mut bool) {
        kit::setting_row(
            ui,
            t("允许局域网内的设备向终端发送命令", "Let devices on the local network send commands"),
            Some(t(
                "配对过的设备可以在这台电脑的终端里执行任何命令,并能下载、上传每个窗格工作目录(及其子文件夹)里的文件",
                "Paired devices can run any command in this computer's terminal, and download / upload files in each pane's working directory (and its subfolders)",
            )),
            |ui| {
                if crate::settings_ui::toggle(ui, &mut self.settings.remote_enabled).changed() {
                    *changed = true;
                }
            },
        );
        if !self.settings.remote_enabled {
            return;
        }
        kit::hairline(ui);
        let addrs = self.remote.addresses().to_vec();
        let ip = self.remote.chosen_ip();
        kit::setting_row(ui, t("监听地址", "Listen on"), Some(t("只在这个地址上接受连接;连不上时换一个试试", "Only accepts connections on this address. If a device can't connect, try another")), |ui| {
            let label = |(name, ip): &(String, std::net::Ipv4Addr)| format!("{ip}  ({name})");
            match ip {
                Some(ip) if addrs.len() > 1 => {
                    let current = addrs.iter().find(|(_, a)| *a == ip).map(label).unwrap_or_else(|| ip.to_string());
                    egui::ComboBox::from_id_salt("remote-addr").selected_text(current).width(190.0).show_ui(ui, |ui| {
                        for a in &addrs {
                            ui.selectable_value(&mut self.remote.addr_choice, Some(a.1), label(a));
                        }
                    });
                }
                Some(ip) => {
                    ui.label(RichText::new(ip.to_string()).monospace().color(p.text));
                }
                None => {
                    ui.label(RichText::new(t("没找到局域网地址", "No local network address")).color(p.text2));
                }
            }
        });
        kit::hairline(ui);
        kit::setting_row(ui, t("端口", "Port"), Some(t("网页和 Client 共用;避开 5000 和 7000(隔空播放占用)", "Shared by the web page and the Client. Avoid 5000 and 7000 (used by AirPlay)")), |ui| {
            let mut port = self.settings.remote_port;
            let drag = egui::DragValue::new(&mut port).range(1024..=65535).speed(1.0);
            if ui.add_sized(vec2(80.0, 24.0), drag).changed() {
                self.settings.remote_port = port;
                *changed = true;
            }
        });
    }

    /// QR code, address, pairing code
    fn pairing(&mut self, ui: &mut egui::Ui, p: &style::Palette) {
        if let Some(err) = &self.remote.error {
            ui.label(RichText::new(err).color(p.error));
            return;
        }
        // Use the address actually being listened on, so the QR code always matches the real listener
        let Some((std::net::IpAddr::V4(ip), port)) = self.remote.server.as_ref().map(|s| (s.ip(), s.port())) else {
            ui.label(RichText::new(t("没找到局域网地址:连上 Wi-Fi 或网线后再打开这里", "No local network address found. Connect to a network, then open this again")).color(p.text2));
            return;
        };
        let base = vg_remote::base_url(ip, port);
        let code = self.remote.devices.code();
        let mut renew = false;
        ui.horizontal(|ui| {
            match &code {
                Code::Active { code, .. } => paint_qr(ui, &vg_remote::pairing_url(ip, port, code)),
                Code::Locked(_) => {
                    ui.allocate_exact_size(vec2(QR_SIDE, QR_SIDE), Sense::hover());
                }
            }
            ui.add_space(8.0);
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 6.0;
                ui.label(RichText::new(t("用手机相机扫码,或在浏览器里打开", "Scan with your phone's camera, or open in a browser")).color(p.text));
                ui.horizontal(|ui| {
                    ui.label(RichText::new(&base).monospace().color(p.text));
                    if kit::button(ui, t("复制", "Copy"), Kind::Secondary, true).clicked() {
                        ui.ctx().copy_text(base.clone());
                        self.set_status(t("已复制地址", "Address copied"), false);
                    }
                });
                ui.add_space(2.0);
                ui.label(RichText::new(t("配对码", "Pairing code")).font(style::small()).color(p.text3));
                match &code {
                    Code::Active { code, left } => {
                        ui.horizontal(|ui| {
                            ui.label(RichText::new(code).monospace().size(24.0).strong().color(p.accent));
                            if kit::button(ui, t("换一个", "New code"), Kind::Secondary, true)
                                .on_hover_text(t("旧配对码立即失效;已经配对的设备不受影响", "The old code stops working. Paired devices stay paired"))
                                .clicked()
                            {
                                renew = true;
                            }
                        });
                        let left = left.as_secs();
                        ui.label(
                            RichText::new(tr!("{} 分 {:02} 秒后自动更换,用一次就失效", "Changes in {}:{:02}, works once", left / 60, left % 60))
                                .font(style::small())
                                .color(p.text3),
                        );
                    }
                    Code::Locked(left) => {
                        ui.label(
                            RichText::new(tr!("连错太多次,{} 秒后显示新配对码", "Too many wrong tries. New code in {} s", left.as_secs() + 1))
                                .color(p.error),
                        );
                    }
                }
                ui.label(
                    RichText::new(tr!(
                        "另一台电脑:打开 CompassOne Client,填地址 {ip}:{port} 和同一个配对码",
                        "Another computer: open CompassOne Client and enter {ip}:{port} and the same code"
                    ))
                    .font(style::small())
                    .color(p.text2),
                );
            });
        });
        if renew {
            self.remote.devices.renew_code();
        }
    }

    /// Paired devices: kind, name, connected, what it is, revoke
    fn device_list(&mut self, ui: &mut egui::Ui, p: &style::Palette) {
        let devices = self.remote.devices.list();
        let mut revoke: Option<Device> = None;
        let mut revoke_all = false;
        ui.horizontal(|ui| {
            ui.label(RichText::new(t("已配对的设备", "Paired devices")).color(p.text));
            if !devices.is_empty() {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if kit::button(ui, t("全部撤销", "Revoke all"), Kind::Danger, true)
                        .on_hover_text(t("所有设备都要重新配对", "Every device has to pair again"))
                        .clicked()
                    {
                        revoke_all = true;
                    }
                });
            }
        });
        if devices.is_empty() {
            ui.label(RichText::new(t("还没有。用上面的二维码或配对码连接一台设备。", "None yet. Use the QR code or pairing code above to connect a device.")).font(style::small()).color(p.text3));
        }
        for d in &devices {
            kit::hairline(ui);
            let peer = self.remote.device_peer(&d.id);
            ui.horizontal(|ui| {
                let (r, _) = ui.allocate_exact_size(vec2(10.0, 16.0), Sense::hover());
                kit::dot(ui, r.center(), 4.0, if peer.is_some() { p.done } else { p.text3 }, peer.is_some());
                let kind = match d.kind {
                    DeviceKind::Web => t("网页", "Web"),
                    DeviceKind::Client => "Client",
                };
                ui.label(RichText::new(kind).font(style::small()).color(p.text3));
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 1.0;
                    ui.add(egui::Label::new(RichText::new(&d.name).color(p.text)).truncate());
                    let mut detail = match peer {
                        Some(ip) => tr!("已连接 · {ip}", "Connected · {ip}"),
                        None => ago(d.last_seen),
                    };
                    if let Some(info) = &d.info {
                        detail = format!("{detail} · {}", info.describe());
                    }
                    ui.add(egui::Label::new(RichText::new(detail).font(style::small()).color(p.text3)).truncate());
                });
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if kit::button(ui, t("撤销", "Revoke"), Kind::Secondary, true)
                        .on_hover_text(t("这台设备立即断开(正在执行的那一条会先做完),要重新配对才能再连", "Cut this device off now (a command already running finishes first). It has to pair again to come back"))
                        .clicked()
                    {
                        revoke = Some(d.clone());
                    }
                });
            });
        }
        if let Some(d) = revoke {
            self.remote.devices.revoke(&d.id);
            self.set_status(&tr!("已撤销 {}", "Revoked {}", d.name), false);
        }
        if revoke_all {
            self.remote.devices.revoke_all();
            self.set_status(t("已撤销所有设备", "All devices revoked"), false);
        }
    }

    /// Which paired Client runs the current pane's agent commands
    fn executor_picker(&mut self, ui: &mut egui::Ui, p: &style::Palette) {
        let Some(hub) = self.remote.hub.as_ref() else { return };
        ui.label(RichText::new(t("执行设备", "Executor")).color(p.text));
        let Some(pane) = self.ws.active_pane_id() else {
            ui.label(RichText::new(t("先打开一个终端窗格", "Open a terminal pane first")).color(p.text2));
            return;
        };
        let title = self.ws.panes.get(&pane).map(|p| p.session.display_name()).unwrap_or_default();
        let clients: Vec<Device> = self.remote.devices.list().into_iter().filter(|d| d.kind == DeviceKind::Client).collect();
        let current = hub.executor(pane);
        let mut choice = current.clone();
        kit::setting_row(
            ui,
            &tr!("当前窗格:{title}", "Current pane: {title}"),
            Some(t("这个窗格里 Claude Code / Codex / Copilot 的命令和文件操作在哪台电脑上执行", "Which computer runs the commands and file operations of Claude Code / Codex / Copilot in this pane")),
            |ui| {
                let name = |id: &Option<String>| match id {
                    None => t("本机(不转发)", "This computer").to_string(),
                    Some(id) => clients.iter().find(|d| &d.id == id).map(|d| d.name.clone()).unwrap_or_else(|| "?".into()),
                };
                egui::ComboBox::from_id_salt("remote-executor").selected_text(name(&choice)).width(170.0).show_ui(ui, |ui| {
                    ui.selectable_value(&mut choice, None, name(&None));
                    for d in &clients {
                        ui.selectable_value(&mut choice, Some(d.id.clone()), d.name.clone());
                    }
                });
            },
        );
        if clients.is_empty() {
            ui.label(RichText::new(t("要先用 CompassOne Client 配对一台电脑,才能选它执行。", "Pair a computer with CompassOne Client first to pick it here.")).font(style::small()).color(p.text3));
        }
        if choice != current {
            hub.set_executor(pane, choice.as_deref());
        }
        if current.is_some() {
            let connected = current.as_deref().and_then(|id| hub.peer(id)).is_some();
            if let Some(info) = hub.info(pane) {
                ui.label(RichText::new(tr!("远程工作目录:{}", "Remote working directory: {}", info.cwd)).font(style::small()).color(p.text2));
            }
            if !connected {
                ui.label(RichText::new(t("执行设备没连上:请求会等它重连,等不到就失败", "The executor isn't connected: requests wait for it to reconnect, then fail")).font(style::small()).color(p.warn));
            }
            // MCP servers running on the executor computer itself, whose tools the agent gets next to the remote tools
            let relayed = hub.relayed(pane);
            if !relayed.servers.is_empty() {
                let tools: usize = relayed.servers.iter().map(|s| s.tools.len()).sum();
                let names = relayed.servers.iter().map(|s| s.name.as_str()).collect::<Vec<_>>().join(", ");
                ui.label(
                    RichText::new(tr!(
                        "那台电脑上的 MCP:{} 个服务器、{} 个工具({})",
                        "MCP on that computer: {} servers, {} tools ({})",
                        relayed.servers.len(),
                        tools,
                        names
                    ))
                    .font(style::small())
                    .color(p.text2),
                )
                .on_hover_text(t(
                    "这些 MCP 服务器在 Client 那台电脑上配置和运行,Agent 可以调用它们的工具(名字是「服务器__工具」),每次调用前 Agent 都会照常询问。",
                    "These MCP servers are set up and run on the Client's computer; the agent can call their tools (named server__tool), and asks before each call as usual.",
                ));
            }
            let recent = hub.recent(pane);
            if !recent.is_empty() {
                let busy = hub.busy(pane);
                let title = if busy > 0 { tr!("最近的请求(进行中 {})", "Recent requests ({} running)", busy) } else { t("最近的请求", "Recent requests").to_string() };
                ui.label(RichText::new(title).font(style::small()).color(p.text3));
                for r in recent.iter().rev().take(6) {
                    ui.add(egui::Label::new(RichText::new(r).monospace().size(11.5).color(p.text2)).truncate());
                }
            }
        }
        let agents = crate::link::supported_agents().map(|a| a.command()).collect::<Vec<_>>();
        ui.label(
            RichText::new(tr!(
                "选好后在这个窗格里重新启动 {} 才生效(只对 CompassOne 默认的 zsh 有效);Google Antigravity(agy)还不支持,它的命令仍在这台电脑上运行。执行设备在 CompassOne 重启或窗格关闭后清空。",
                "Restart {} in this pane for the choice to take effect (CompassOne's default zsh only); Google Antigravity (agy) isn't supported yet and still runs its commands on this computer. The choice is cleared when CompassOne restarts or the pane closes.",
                agents.join(" / ")
            ))
            .font(style::small())
            .color(p.text3),
        );
    }
}

/// "5 分钟前" / "5 min ago"
fn ago(unix: u64) -> String {
    let s = vg_link::devices::now_secs().saturating_sub(unix);
    match s {
        0..60 => t("刚刚", "just now").to_string(),
        60..3600 => tr!("{} 分钟前", "{} min ago", s / 60),
        3600..86400 => tr!("{} 小时前", "{} h ago", s / 3600),
        _ => tr!("{} 天前", "{} days ago", s / 86400),
    }
}

/// Draw the QR code: black modules on white (four-module quiet zone), scannable in both light and dark themes
fn paint_qr(ui: &mut egui::Ui, text: &str) {
    let (rect, _) = ui.allocate_exact_size(vec2(QR_SIDE, QR_SIDE), Sense::hover());
    let painter = ui.painter();
    painter.rect_filled(rect, 8.0, Color32::WHITE);
    let Some((n, cells)) = vg_remote::qr_matrix(text) else { return };
    let quiet = 4.0;
    let cell = QR_SIDE / (n as f32 + quiet * 2.0);
    let origin = rect.min + vec2(cell * quiet, cell * quiet);
    for (i, dark) in cells.iter().enumerate() {
        if *dark {
            let (x, y) = ((i % n) as f32, (i / n) as f32);
            // Expand by half a pixel so no hairline gaps show between adjacent black modules
            let r = Rect::from_min_size(origin + vec2(x * cell, y * cell), vec2(cell, cell)).expand(0.25);
            painter.rect_filled(r, 0.0, Color32::BLACK);
        }
    }
}
