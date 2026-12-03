//! "Phone input" popup: on/off switch, pairing QR code, address and verification code, revoke link; plus handing the pane list to the server thread every frame.

use egui::{vec2, Color32, Rect, RichText, Sense};
use vg_core::i18n::t;

use super::CompassOneApp;
use crate::kit::{self, Kind};
use crate::remote::Entry;
use crate::style::{self, palette};

/// QR code side length (points)
const QR_SIDE: f32 = 196.0;

impl CompassOneApp {
    /// Bring the server in line with the settings; if it's on but has no token yet, generate one first
    pub(crate) fn sync_remote(&mut self) {
        if self.settings.remote_enabled && self.settings.remote_token.is_empty() {
            self.settings.remote_token = vg_remote::new_token();
            let _ = self.settings.save();
        }
        let s = &self.settings;
        self.remote.apply(s.remote_enabled, &s.remote_token, s.remote_port);
    }

    /// Every frame: refresh the pane list handed to the server thread, handle "switch to it on the computer" taps from the phone
    pub(super) fn pump_remote(&mut self) {
        if self.settings.remote_enabled {
            // When it failed to start (e.g. port taken), apply retries with its own rate limit; switching Wi-Fi or an address change also re-listens here
            self.sync_remote();
        }
        if self.remote.server.is_none() {
            return;
        }
        if let Some(id) = self.remote.host.take_focus() {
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
        self.remote.host.set_panes(list);
    }

    pub(super) fn remote_window(&mut self, ctx: &egui::Context) {
        let p = palette(ctx);
        let mut open = true;
        let mut changed = false;
        let mut reset_token = false;
        kit::window("手机输入").anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0]).show(ctx, |ui| {
            ui.set_width(440.0);
            if kit::window_header(
                ui,
                t("手机输入", "Phone input"),
                Some(t(
                    "扫码,或在浏览器里打开地址并输入验证码,即可向终端输入 · 只在局域网内,不经第三方服务器",
                    "Scan, or open the address in a browser and enter the code, to type into the terminal · local network only, no third-party servers",
                )),
            ) {
                open = false;
            }
            kit::card(ui, |ui| {
                kit::setting_row(
                    ui,
                    t("允许局域网内的设备向终端发送命令", "Let devices on the local network send commands"),
                    Some(t("拿到链接的人可以在这台电脑的终端里执行任何命令", "Anyone with the link can run any command in this computer's terminal")),
                    |ui| {
                        if crate::settings_ui::toggle(ui, &mut self.settings.remote_enabled).changed() {
                            changed = true;
                            // Turning it off revokes the token: the next time it's a new link, and previously connected devices must pair again
                            if !self.settings.remote_enabled {
                                self.settings.remote_token.clear();
                            }
                        }
                    },
                );
                kit::hairline(ui);
                kit::setting_row(ui, t("端口", "Port"), Some(t("避开 5000 和 7000(隔空播放占用)", "Avoid 5000 and 7000 (used by AirPlay)")), |ui| {
                    let mut port = self.settings.remote_port;
                    let drag = egui::DragValue::new(&mut port).range(1024..=65535).speed(1.0);
                    if ui.add_sized(vec2(80.0, 24.0), drag).changed() {
                        self.settings.remote_port = port;
                        changed = true;
                    }
                });
            });

            if self.settings.remote_enabled {
                ui.add_space(10.0);
                kit::card(ui, |ui| self.pairing(ui, &p, &mut reset_token));
            }

            ui.add_space(8.0);
            for note in [
                t(
                    "手机和这台电脑要连同一个 Wi-Fi;路由器开了「AP 隔离」会连不上。",
                    "Your phone and this computer must be on the same Wi-Fi. It won't connect if the router has AP isolation on.",
                ),
                t(
                    "首次开启时 macOS 可能询问是否允许传入连接,选「允许」。",
                    "The first time, macOS may ask whether to allow incoming connections. Choose Allow.",
                ),
                t(
                    "连接用 HTTPS 加密,但证书是这台电脑自己签的:手机第一次打开会提示「连接不是私密连接」,点「显示详细信息」→「访问此网站」即可。",
                    "The connection is encrypted with HTTPS, but the certificate is self-signed: the first time, your phone warns the connection isn't private. Tap Show Details → visit this website.",
                ),
                t(
                    "自签证书挡得住偷听,挡不住有人冒充这台电脑:不要在公司或公共 Wi-Fi 上开启。",
                    "A self-signed certificate stops eavesdropping but not someone impersonating this computer. Don't turn this on at work or on public Wi-Fi.",
                ),
                t(
                    "链接和验证码等同于这台电脑终端的控制权,不要发给别人;怀疑泄露就点「作废链接」。关掉再打开也会换新链接。验证码用过一次或连错 5 次就会换。",
                    "The link and the code give control of this computer's terminal. Don't share them; if you think one leaked, click Revoke link. Turning this off and on also makes a new link. The code changes after one use or 5 wrong tries.",
                ),
            ] {
                ui.label(RichText::new(format!("·  {note}")).font(style::small()).color(p.text3));
            }
        });
        if reset_token {
            self.settings.remote_token = vg_remote::new_token();
            changed = true;
            self.set_status(t("旧链接已作废,请用新二维码重新扫码", "Old link revoked. Scan the new QR code to reconnect"), false);
        }
        if changed {
            let _ = self.settings.save();
            self.sync_remote();
        }
        self.show_remote = open;
    }

    /// QR code, address, connected devices, revoke button
    fn pairing(&mut self, ui: &mut egui::Ui, p: &style::Palette, reset_token: &mut bool) {
        if let Some(err) = &self.remote.error {
            ui.label(RichText::new(err).color(p.error));
            return;
        }
        let Some(port) = self.remote.server.as_ref().map(|s| s.port()) else { return };
        let addrs = self.remote.addresses().to_vec();
        // Use the address actually being listened on, so the QR code always matches the real listener
        let Some(std::net::IpAddr::V4(ip)) = self.remote.server.as_ref().map(|s| s.ip()) else {
            ui.label(RichText::new(t("没找到局域网地址:连上 Wi-Fi 后再打开这里", "No local network address found. Connect to Wi-Fi, then open this again")).color(p.text2));
            return;
        };
        let url = vg_remote::pairing_url(ip, port, &self.settings.remote_token);

        ui.horizontal(|ui| {
            paint_qr(ui, &url);
            ui.add_space(8.0);
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 6.0;
                ui.label(RichText::new(t("用手机相机扫码", "Scan with your phone's camera")).color(p.text));
                ui.label(RichText::new(t(
                    "在浏览器里打开后,可以选窗格、看屏幕、输入文字、按 Esc / 方向键 / 回车。",
                    "Once it opens in the browser, you can pick a pane, view the screen, type text, and press Esc / arrow keys / Return.",
                )).font(style::small()).color(p.text3));
                if addrs.len() > 1 {
                    let label = |(name, ip): &(String, std::net::Ipv4Addr)| format!("{ip}  ({name})");
                    let current = addrs.iter().find(|(_, a)| *a == ip).map(label).unwrap_or_else(|| ip.to_string());
                    egui::ComboBox::from_id_salt("remote-addr")
                        .selected_text(current)
                        .width(190.0)
                        .show_ui(ui, |ui| {
                            for a in &addrs {
                                ui.selectable_value(&mut self.remote.addr_choice, Some(a.1), label(a));
                            }
                        })
                        .response
                        .on_hover_text(t(
                            "只在选中的地址上接受连接;手机连不上时换一个试试",
                            "Only accepts connections on the selected address. If your phone can't connect, try another",
                        ));
                }
                let clients = self.remote.server.as_ref().map(|s| s.clients()).unwrap_or_default();
                let who = if clients.is_empty() {
                    t("还没有设备连上", "No devices connected yet").to_string()
                } else {
                    vg_core::tr!(
                        "已连接:{}",
                        "Connected: {}",
                        clients.iter().map(|c| c.to_string()).collect::<Vec<_>>().join(t("、", ", "))
                    )
                };
                ui.label(RichText::new(who).font(style::small()).color(if clients.is_empty() { p.text3 } else { p.done }));
                ui.horizontal(|ui| {
                    if kit::button(ui, t("复制链接", "Copy link"), Kind::Secondary, true).clicked() {
                        ui.ctx().copy_text(url.clone());
                        self.set_status(t("已复制手机输入链接", "Phone input link copied"), false);
                    }
                    if kit::button(ui, t("作废链接", "Revoke link"), Kind::Danger, true)
                        .on_hover_text(t(
                            "换一个新 token:已经连上的手机立即失效(正在执行的那一条会先做完),要重新扫码",
                            "Generates a new token. Connected phones are cut off immediately (a command already running finishes first) and must scan again",
                        ))
                        .clicked()
                    {
                        *reset_token = true;
                    }
                });
            });
        });

        ui.add_space(10.0);
        kit::hairline(ui);
        ui.add_space(8.0);
        self.code_login(ui, p, ip, port);
    }

    /// Without scanning: address + verification code, entered manually in any browser
    fn code_login(&mut self, ui: &mut egui::Ui, p: &style::Palette, ip: std::net::Ipv4Addr, port: u16) {
        let Some(code) = self.remote.server.as_ref().map(|s| s.pairing_code()) else { return };
        let base = vg_remote::base_url(ip, port);
        // The verification code changes itself after use / a wrong attempt, and the lockout countdown must tick: refresh every second while the popup is open
        ui.ctx().request_repaint_after(std::time::Duration::from_secs(1));
        ui.label(RichText::new(t("或在浏览器里打开地址,输入验证码", "Or open this address in a browser and enter the code")).color(p.text));
        ui.add_space(4.0);
        let mut renew = false;
        egui::Grid::new("remote-code").num_columns(3).spacing(vec2(12.0, 8.0)).show(ui, |ui| {
            ui.label(RichText::new(t("地址", "Address")).font(style::small()).color(p.text3));
            ui.label(RichText::new(&base).monospace().size(15.0).color(p.text));
            if kit::button(ui, t("复制", "Copy"), Kind::Secondary, true).clicked() {
                ui.ctx().copy_text(base.clone());
                self.set_status(t("已复制地址", "Address copied"), false);
            }
            ui.end_row();

            ui.label(RichText::new(t("验证码", "Code")).font(style::small()).color(p.text3));
            match &code {
                vg_remote::PairingCode::Code(c) => {
                    ui.label(RichText::new(format!("{} {}", &c[..3], &c[3..])).monospace().size(22.0).strong().color(p.accent));
                    if kit::button(ui, t("换一个", "New code"), Kind::Secondary, true)
                        .on_hover_text(t("旧验证码立即失效;已经连上的设备不受影响", "The old code stops working. Devices already connected stay connected"))
                        .clicked()
                    {
                        renew = true;
                    }
                }
                vg_remote::PairingCode::Locked(left) => {
                    ui.label(
                        RichText::new(vg_core::tr!(
                            "连错太多次,{} 秒后显示新验证码",
                            "Too many wrong tries. New code in {} s",
                            left.as_secs() + 1
                        ))
                        .color(p.error),
                    );
                    ui.label("");
                }
            }
            ui.end_row();
        });
        if let (true, Some(server)) = (renew, self.remote.server.as_ref()) {
            server.renew_code();
        }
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
