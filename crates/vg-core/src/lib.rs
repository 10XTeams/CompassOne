//! CompassOne core library. Platform- and GUI-independent logic lives here, for easy unit testing and cross-platform reuse.

pub mod agent_docs;
pub mod background;
pub mod claude_usage;
pub mod config;
pub mod hotwords;
pub mod i18n;
pub mod insights;
pub mod json_watch;
pub mod loader;
pub mod model_download;
pub mod paths;
pub mod rewrite;
pub mod settings;
pub mod shell;
pub mod status;
pub mod theme;
pub mod voice_commands;

pub use config::{Config, VoiceConfig, VoiceEngineKind};
pub use settings::Settings;
pub use status::{SessionStatus, StatusMachine};
pub use theme::{Rgb, Theme};
