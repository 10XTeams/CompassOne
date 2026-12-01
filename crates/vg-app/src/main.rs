//! CompassOne(Rust 版):跨平台语音终端。

mod app;
mod fonts;
mod hotkey;
mod icons;
mod insights;
mod insights_panel;
mod kit;
mod loader_panel;
mod model_ui;
#[cfg(target_os = "macos")]
mod macos;
mod monitor;
mod notify;
mod pipeline;
mod remote;
mod ptt;
mod settings_ui;
mod shortcuts;
mod split;
mod style;
mod workspace;
mod terminal;
mod version;
mod widgets;

fn main() -> eframe::Result {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("warn")).init();
    // 产品更名:把 ~/.config/voiceghostty 搬到 ~/.config/compassone,必须在读任何配置之前
    vg_core::paths::migrate_legacy_dir();
    // 让 shell 继承正确的 locale 等环境变量(alacritty 的约定)
    alacritty_terminal::tty::setup_env();

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("CompassOne")
            .with_inner_size([960.0, 600.0])
            .with_min_inner_size([520.0, 300.0])
            // 不设的话 eframe 会在启动时用它自带的 egui 图标覆盖 Dock 图标(.icns 失效)
            .with_icon(
                eframe::icon_data::from_png_bytes(include_bytes!(
                    "../../../packaging/macos/AppIcon.png"
                ))
                .expect("AppIcon.png 无法解码"),
            ),
        ..Default::default()
    };
    eframe::run_native(
        "CompassOne",
        options,
        Box::new(|cc| Ok(Box::new(app::CompassOneApp::new(cc)))),
    )
}
