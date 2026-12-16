//! "MCP" window: the MCP servers this computer runs for the server's agents (from `mcp.json` next to `client.json`):
//! status, tools, on / off, restart, open the config, reload, and the tools allowed without asking.

use std::path::Path;
use std::time::Instant;

use egui::{Color32, RichText};
use vg_link::mcp_host::{McpHost, ServerView, Status};

use crate::t;

const RED: Color32 = Color32::from_rgb(0xe0, 0x5a, 0x4f);
const GREEN: Color32 = Color32::from_rgb(0x3f, 0xb9, 0x50);
const YELLOW: Color32 = Color32::from_rgb(0xd9, 0xa4, 0x41);

/// What the user did in the window that the app has to handle
pub enum Action {
    /// Forget the tools allowed without asking
    ClearAllowed,
}

fn status_text(s: &ServerView) -> (Color32, String) {
    match &s.status {
        Status::Starting => (YELLOW, t("启动中…", "Starting…").to_string()),
        Status::Running => (GREEN, format!("{} · {} {}", t("运行中", "Running"), s.tools.len(), t("个工具", "tools"))),
        Status::Disabled => (Color32::GRAY, t("已停用", "Disabled").to_string()),
        Status::Unsupported(why) => (Color32::GRAY, format!("{}{why}", t("不支持:", "Not supported: "))),
        Status::Failed { reason, retry_at } => {
            let retry = match retry_at {
                Some(at) => {
                    let secs = at.saturating_duration_since(Instant::now()).as_secs() + 1;
                    if crate::EN.load(std::sync::atomic::Ordering::Relaxed) {
                        format!(" (retrying in {secs} s)")
                    } else {
                        format!("({secs} 秒后重试)")
                    }
                }
                None => String::new(),
            };
            (RED, format!("{}{reason}{retry}", t("失败:", "Failed: ")))
        }
    }
}

/// Open the config in a text editor
fn edit(path: &Path) {
    let mut cmd = if cfg!(target_os = "macos") {
        let mut c = std::process::Command::new("open");
        c.arg("-t").arg(path);
        c
    } else if cfg!(windows) {
        let mut c = std::process::Command::new("notepad");
        c.arg(path);
        c
    } else {
        let mut c = std::process::Command::new("xdg-open");
        c.arg(path);
        c
    };
    let _ = cmd.spawn();
}

pub fn show(ctx: &egui::Context, open: &mut bool, host: &McpHost, allowed: &[String]) -> Option<Action> {
    let mut action = None;
    let servers = host.servers();
    egui::Window::new(t("这台电脑上的 MCP 服务器", "MCP servers on this computer")).open(open).default_width(520.0).resizable(true).show(ctx, |ui| {
        ui.label(
            RichText::new(t(
                "这些 MCP 服务器在这台电脑上运行(用你的账户权限),也只能在这里配置。服务端窗格里的 Agent(这台电脑是它的执行设备时)可以调用它们的工具,和 remote_shell 等内置工具并列;服务端不能添加、修改或启动任何程序,只能调用这里开着的服务器的工具。每次调用都记在活动记录里,开了「逐条确认」时先问你。只支持本地(stdio)服务器。",
                "These MCP servers run on this computer (with your account's rights) and can only be set up here. The agent of a server pane that uses this computer as its executor can call their tools, next to built-in tools like remote_shell; the server can't add, change or start any program, only call tools of the servers turned on here. Every call shows up in the activity list, and with \"Ask before running\" on you're asked first. Only local (stdio) servers are supported.",
            ))
            .small()
            .weak(),
        );
        ui.add_space(6.0);
        ui.horizontal_wrapped(|ui| {
            if ui.button(t("打开配置文件", "Open config file")).on_hover_text(host.config_path().display().to_string()).clicked() {
                let _ = host.ensure_config();
                edit(host.config_path());
            }
            if ui.button(t("重新加载", "Reload")).on_hover_text(t("改完配置文件后点这里生效", "Apply changes to the config file")).clicked() {
                host.reload();
            }
        });
        ui.label(RichText::new(host.config_path().display().to_string()).small().monospace().weak());
        if let Some(e) = host.config_error() {
            ui.label(RichText::new(format!("{}{e}", t("配置文件有误,没有应用:", "The config file has an error and wasn't applied: "))).color(RED));
        }
        ui.separator();
        if servers.is_empty() {
            ui.label(RichText::new(t("还没有配置 MCP 服务器。在配置文件里按常见格式添加,例如:", "No MCP servers yet. Add them to the config file in the usual format, e.g.:")).weak());
            ui.label(
                RichText::new("{\n  \"mcpServers\": {\n    \"blender\": { \"command\": \"uvx\", \"args\": [\"blender-mcp\"] },\n    \"playwright\": { \"command\": \"npx\", \"args\": [\"@playwright/mcp@latest\"] }\n  }\n}")
                    .monospace()
                    .small(),
            );
        }
        let mut retrying = false;
        egui::ScrollArea::vertical().max_height(420.0).auto_shrink([false, true]).show(ui, |ui| {
            for s in &servers {
                let (color, text) = status_text(s);
                retrying |= matches!(s.status, Status::Failed { retry_at: Some(_), .. } | Status::Starting);
                ui.horizontal(|ui| {
                    let (r, _) = ui.allocate_exact_size(egui::vec2(10.0, 10.0), egui::Sense::hover());
                    ui.painter().circle_filled(r.center(), 4.5, color);
                    ui.label(RichText::new(&s.name).strong());
                    let configurable = !matches!(s.status, Status::Unsupported(_));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if configurable {
                            let mut on = s.status != Status::Disabled;
                            if ui.checkbox(&mut on, t("开启", "On")).changed() {
                                if let Err(e) = host.set_enabled(&s.name, on) {
                                    log::warn!("mcp: {e}");
                                }
                            }
                            if on && ui.small_button(t("重启", "Restart")).clicked() {
                                host.restart(&s.name);
                            }
                        }
                    });
                });
                ui.add(egui::Label::new(RichText::new(text).small().color(color)).wrap());
                egui::CollapsingHeader::new(RichText::new(t("详情", "Details")).small()).id_salt(("mcp", &s.name)).show(ui, |ui| {
                    if !s.command.is_empty() {
                        ui.label(RichText::new(&s.command).monospace().small());
                    }
                    for tool in &s.tools {
                        let mut line = tool.name.clone();
                        if tool.read_only() {
                            line.push_str(t("  (只读)", "  (read-only)"));
                        }
                        ui.label(RichText::new(line).monospace().small()).on_hover_text(&tool.description);
                    }
                    if !s.stderr.is_empty() {
                        ui.label(RichText::new(t("最近的错误输出:", "Recent stderr:")).small().weak());
                        egui::ScrollArea::vertical().id_salt(("stderr", &s.name)).max_height(120.0).show(ui, |ui| {
                            ui.label(RichText::new(&s.stderr).monospace().small().weak());
                        });
                    }
                });
                ui.add_space(4.0);
            }
        });
        if retrying {
            ui.ctx().request_repaint_after(std::time::Duration::from_millis(500));
        }
        if !allowed.is_empty() {
            ui.separator();
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new(format!("{}{}", t("不再询问的工具:", "Tools allowed without asking: "), allowed.join(", "))).small());
                if ui.small_button(t("清除", "Clear")).clicked() {
                    action = Some(Action::ClearAllowed);
                }
            });
        }
    });
    action
}
