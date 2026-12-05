//! "Client mode" popup for the active pane: bind → show address and code → connected client, recent requests, unbind.

use egui::{vec2, RichText};
use vg_core::i18n::t;
use vg_core::tr;

use super::CompassOneApp;
use crate::kit::{self, Kind};
use crate::style::{self, palette};

impl CompassOneApp {
    /// Every frame while the hub runs: pane handles and titles for it, argument files for the zsh wrappers
    pub(super) fn pump_link(&mut self) {
        if self.link.hub.is_none() {
            return;
        }
        let mut list = Vec::new();
        for (i, tab) in self.ws.tabs.iter().enumerate() {
            let tab_title = self.tab_title(i);
            let panes = tab.panes();
            for id in &panes {
                let Some(pane) = self.ws.panes.get(id) else { continue };
                let title = if panes.len() > 1 { pane.session.display_name() } else { tab_title.clone() };
                list.push((*id, pane.session.handle(), title));
            }
        }
        let theme = self.config.theme();
        self.link.sync(list, &theme);
    }

    pub(super) fn link_window(&mut self, ctx: &egui::Context) {
        let p = palette(ctx);
        let mut open = true;
        let pane = self.ws.active_pane_id();
        // Countdown and connection state change without input
        ctx.request_repaint_after(std::time::Duration::from_secs(1));
        kit::window("客户端模式").anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0]).show(ctx, |ui| {
            ui.set_width(460.0);
            if kit::window_header(
                ui,
                t("客户端模式", "Client mode"),
                Some(t(
                    "这个窗格里的 Claude / Codex 照常在本机运行,但它执行的命令和文件操作都发到另一台电脑(Mac / Windows)上做,结果回到对话里 · 只在局域网内",
                    "Claude / Codex keep running here, but their commands and file operations run on another computer (Mac / Windows) and the results come back into the conversation · local network only",
                )),
            ) {
                open = false;
            }
            let Some(pane) = pane else {
                ui.label(RichText::new(t("先打开一个终端窗格", "Open a terminal pane first")).color(p.text2));
                return;
            };
            let title = self.ws.panes.get(&pane).map(|p| p.session.display_name()).unwrap_or_default();
            ui.label(RichText::new(tr!("当前窗格:{title}", "Current pane: {title}")).font(style::small()).color(p.text2));
            ui.add_space(4.0);
            if let Some(err) = &self.link.error {
                ui.label(RichText::new(err).color(p.error));
                ui.add_space(6.0);
            }
            match self.link.status(pane) {
                None => self.link_unbound(ui, &p, pane),
                Some(st) if !st.paired => self.link_pairing(ui, &p, pane, &st),
                Some(st) => self.link_paired(ui, &p, pane, &st),
            }

            ui.add_space(8.0);
            for note in [
                t(
                    "绑定后,另一台电脑上的客户端能看到这个窗格的画面并输入;这里的 Claude / Codex 能在那台电脑上执行任何命令。只绑定你自己的电脑。",
                    "Once bound, the client sees this pane and can type into it, and Claude / Codex here can run any command on that computer. Only bind your own computers.",
                ),
                t(
                    "绑定后在这个窗格里启动 claude 或 codex 即可带上远程工具;已经在运行的要退出后重开。只对 CompassOne 默认的 zsh 生效。",
                    "After binding, start claude or codex in this pane to get the remote tools; restart any already running. Works with CompassOne's default zsh only.",
                ),
                t(
                    "连接用 TLS 加密,授权码只用于双方互相证明身份,不在网络上传输;配对后客户端会记住这台电脑的证书。",
                    "The link is TLS-encrypted. The code only lets both sides prove who they are and never crosses the network; after pairing the client remembers this computer's certificate.",
                ),
            ] {
                ui.label(RichText::new(format!("·  {note}")).font(style::small()).color(p.text3));
            }
        });
        self.show_link = open;
    }

    fn link_unbound(&mut self, ui: &mut egui::Ui, p: &style::Palette, pane: u64) {
        let addrs = self.remote.addresses().to_vec();
        let Some(ip) = self.remote.chosen_ip() else {
            ui.label(RichText::new(t("没找到局域网地址:连上 Wi-Fi 或网线后再打开这里", "No local network address found. Connect to a network, then open this again")).color(p.text2));
            return;
        };
        kit::card(ui, |ui| {
            kit::setting_row(ui, t("监听地址", "Listen on"), Some(t("客户端要能连到这个地址", "The client must be able to reach this address")), |ui| {
                let label = |(name, ip): &(String, std::net::Ipv4Addr)| format!("{ip}  ({name})");
                let current = addrs.iter().find(|(_, a)| *a == ip).map(label).unwrap_or_else(|| ip.to_string());
                if addrs.len() > 1 {
                    egui::ComboBox::from_id_salt("link-addr").selected_text(current).width(190.0).show_ui(ui, |ui| {
                        for a in &addrs {
                            ui.selectable_value(&mut self.remote.addr_choice, Some(a.1), label(a));
                        }
                    });
                } else {
                    ui.label(RichText::new(current).monospace().color(p.text));
                }
            });
            kit::hairline(ui);
            kit::setting_row(ui, t("端口", "Port"), Some(t("手机输入用的是另一个端口", "Phone input uses a different port")), |ui| {
                let mut port = self.settings.link_port;
                if ui.add_sized(vec2(80.0, 24.0), egui::DragValue::new(&mut port).range(1024..=65535).speed(1.0)).changed() {
                    self.settings.link_port = port;
                    let _ = self.settings.save();
                }
            });
        });
        ui.add_space(10.0);
        if kit::button(ui, t("为当前窗格开启客户端模式", "Turn on client mode for this pane"), Kind::Primary, true).clicked() {
            let port = self.settings.link_port;
            self.link.bind(pane, ip, port);
        }
    }

    fn link_pairing(&mut self, ui: &mut egui::Ui, p: &style::Palette, pane: u64, st: &vg_link::server::Status) {
        let addr = self.link.listening.map(|(ip, port)| format!("{ip}:{port}")).unwrap_or_default();
        let mut renew = false;
        let mut cancel = false;
        kit::card(ui, |ui| {
            ui.label(RichText::new(t("在另一台电脑上打开 CompassOne Client,填入:", "On the other computer, open CompassOne Client and enter:")).color(p.text));
            ui.add_space(6.0);
            egui::Grid::new("link-code").num_columns(3).spacing(vec2(12.0, 8.0)).show(ui, |ui| {
                ui.label(RichText::new(t("地址", "Address")).font(style::small()).color(p.text3));
                ui.label(RichText::new(&addr).monospace().size(16.0).color(p.text));
                if kit::button(ui, t("复制", "Copy"), Kind::Secondary, true).clicked() {
                    ui.ctx().copy_text(addr.clone());
                    self.set_status(t("已复制地址", "Address copied"), false);
                }
                ui.end_row();
                ui.label(RichText::new(t("授权码", "Code")).font(style::small()).color(p.text3));
                match &st.code {
                    Some(code) => {
                        ui.label(RichText::new(code).monospace().size(24.0).strong().color(p.accent));
                    }
                    None => {
                        ui.label(RichText::new(t("已过期", "Expired")).color(p.error));
                    }
                }
                if kit::button(ui, t("换一个", "New code"), Kind::Secondary, true).clicked() {
                    renew = true;
                }
                ui.end_row();
            });
            let left = st.code_left.map(|d| d.as_secs()).unwrap_or(0);
            let hint = if st.code.is_some() {
                tr!("{} 分 {:02} 秒内有效,用一次就失效", "Valid for {}:{:02}, works once", left / 60, left % 60)
            } else {
                t("点「换一个」生成新的授权码", "Click New code for a fresh one").to_string()
            };
            ui.label(RichText::new(hint).font(style::small()).color(p.text3));
        });
        ui.add_space(8.0);
        if kit::button(ui, t("取消", "Cancel"), Kind::Secondary, true).clicked() {
            cancel = true;
        }
        if renew {
            let (ip, port) = self.link.listening.unwrap_or((std::net::Ipv4Addr::LOCALHOST, self.settings.link_port));
            self.link.bind(pane, ip, port);
        }
        if cancel {
            self.link.unbind(pane);
        }
    }

    fn link_paired(&mut self, ui: &mut egui::Ui, p: &style::Palette, pane: u64, st: &vg_link::server::Status) {
        let mut unbind = false;
        kit::card(ui, |ui| {
            ui.horizontal(|ui| {
                let (r, _) = ui.allocate_exact_size(vec2(10.0, 16.0), egui::Sense::hover());
                kit::dot(ui, r.center(), 4.0, if st.connected { p.done } else { p.text3 }, st.connected);
                let who = st.info.as_ref().map(|i| i.describe()).unwrap_or_default();
                let line = if st.connected {
                    tr!("已连接:{who}", "Connected: {who}")
                } else {
                    tr!("客户端已断开,等它自动重连… ({who})", "Client disconnected; waiting for it to reconnect… ({who})")
                };
                ui.label(RichText::new(line).color(p.text));
            });
            if let Some(info) = &st.info {
                ui.label(RichText::new(tr!("远程工作目录:{}", "Remote working directory: {}", info.cwd)).font(style::small()).color(p.text2));
            }
            if let Some(peer) = st.peer {
                ui.label(RichText::new(tr!("来自 {}", "From {}", peer.ip())).font(style::small()).color(p.text3));
            }
            if !st.recent.is_empty() {
                ui.add_space(6.0);
                kit::hairline(ui);
                ui.add_space(4.0);
                let title = if st.busy > 0 { tr!("最近的请求(进行中 {})", "Recent requests ({} running)", st.busy) } else { t("最近的请求", "Recent requests").to_string() };
                ui.label(RichText::new(title).font(style::small()).color(p.text3));
                for r in st.recent.iter().rev().take(8) {
                    ui.add(egui::Label::new(RichText::new(r).monospace().size(11.5).color(p.text2)).truncate());
                }
            }
        });
        ui.add_space(8.0);
        if kit::button(ui, t("解除绑定", "Unbind"), Kind::Danger, true)
            .on_hover_text(t("客户端会断开并忘掉配对,要重新输入授权码", "The client disconnects and forgets the pairing; it needs a new code to come back"))
            .clicked()
        {
            unbind = true;
        }
        if unbind {
            self.link.unbind(pane);
        }
    }
}
