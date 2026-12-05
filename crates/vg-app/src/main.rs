//! CompassOne (Rust version): a cross-platform voice terminal.

mod app;
mod fonts;
mod hotkey;
mod icons;
mod insights;
mod insights_panel;
mod kit;
mod link;
mod agent_docs_panel;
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
    // `compassone mcp …`: the client-mode bridge that claude / codex start (stdio MCP server, no window)
    if let Some(code) = link::run_mcp_from_args() {
        std::process::exit(code);
    }
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("warn")).init();
    // Product rename: move ~/.config/voiceghostty to ~/.config/compassone; must happen before any config is read
    vg_core::paths::migrate_legacy_dir();
    // Let the shell inherit the correct locale and other env vars (alacritty's convention)
    alacritty_terminal::tty::setup_env();

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("CompassOne")
            .with_inner_size([960.0, 600.0])
            .with_min_inner_size([520.0, 300.0])
            // Without this, eframe overrides the Dock icon with its bundled egui icon at startup (the .icns stops working)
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
