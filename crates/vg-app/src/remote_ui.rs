//! 「手机输入」浮窗:开关、配对二维码、作废链接;以及每帧把窗格列表交给服务线程。

use egui::{vec2, Color32, Rect, RichText, Sense};
use vg_core::i18n::t;

use super::VoiceGhosttyApp;
use crate::kit::{self, Kind};
use crate::remote::Entry;
use crate::style::{self, palette};

/// 二维码边长(点)
const QR_SIDE: f32 = 196.0;

impl VoiceGhosttyApp {
    /// 让服务与设置一致;开着却还没有 token 时先生成一个
    pub(crate) fn sync_remote(&mut self) {
        if self.settings.remote_enabled && self.settings.remote_token.is_empty() {
            self.settings.remote_token = vg_remote::new_token();
            let _ = self.settings.save();
        }
        let s = &self.settings;
        self.remote.apply(s.remote_enabled, &s.remote_token, s.remote_port);
    }

    /// 每帧:刷新交给服务线程的窗格列表,处理手机上点的「在电脑上切过去」
    pub(super) fn pump_remote(&mut self) {
        if self.remote.server.is_none() {
            // 开着却没起来(比如端口被占):apply 自己限频重试
            if self.settings.remote_enabled {
                self.sync_remote();
            }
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
                // 分屏的标签页里每格单独一项,用各自的目录名;不分屏就用标签名(可能是手动改过的)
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
                    "扫码后在手机浏览器里向终端输入 · 只在局域网内,不经第三方服务器",
                    "Scan to type into the terminal from your phone's browser · local network only, no third-party servers",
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
                    "链接走明文 HTTP,同一网络里的人能截获链接和终端内容:不要在公司或公共 Wi-Fi 上开启。",
                    "The link uses plain HTTP, so others on the network can intercept it and the terminal contents. Don't turn this on at work or on public Wi-Fi.",
                ),
                t(
                    "链接等同于这台电脑终端的控制权,不要发给别人;怀疑泄露就点「作废链接」。",
                    "The link gives control of this computer's terminal. Don't share it; if you think it leaked, click Revoke link.",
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

    /// 二维码、地址、连接中的设备、作废按钮
    fn pairing(&mut self, ui: &mut egui::Ui, p: &style::Palette, reset_token: &mut bool) {
        if let Some(err) = &self.remote.error {
            ui.label(RichText::new(err).color(p.error));
            return;
        }
        let Some(port) = self.remote.server.as_ref().map(|s| s.port()) else { return };
        let addrs = self.remote.addresses().to_vec();
        let Some((_, ip)) = addrs.get(self.remote.addr_choice).cloned() else {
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
                    egui::ComboBox::from_id_salt("remote-addr")
                        .selected_text(label(&addrs[self.remote.addr_choice]))
                        .width(190.0)
                        .show_ui(ui, |ui| {
                            for (i, a) in addrs.iter().enumerate() {
                                ui.selectable_value(&mut self.remote.addr_choice, i, label(a));
                            }
                        })
                        .response
                        .on_hover_text(t("手机连不上时换一个地址试试", "If your phone can't connect, try another address"));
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
                            "换一个新 token:已经连上的手机立即失效,要重新扫码",
                            "Generates a new token. Connected phones are cut off immediately and must scan again",
                        ))
                        .clicked()
                    {
                        *reset_token = true;
                    }
                });
            });
        });
    }
}

/// 画二维码:白底(四格静区)黑块,深浅主题下都能扫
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
            // 稍微外扩半个像素,免得相邻黑块之间露出细缝
            let r = Rect::from_min_size(origin + vec2(x * cell, y * cell), vec2(cell, cell)).expand(0.25);
            painter.rect_filled(r, 0.0, Color32::BLACK);
        }
    }
}
