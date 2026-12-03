//! User configuration, read from `~/.config/compassone/config` (before the rename it lived in `~/.config/voiceghostty/` and is moved over automatically at startup).
//! Minimal `key = value`; lines starting with `#` are comments; unknown keys and malformed lines are ignored.
//!
//! Terminal/LLM: font-family, font-size, theme, foreground, background, scrollback,
//!           llm-provider, llm-model, llm-api-key, llm-local-model, llm-local-url, correction,
//!           skill-library-dir
//! Voice (new in the Rust version, pluggable recognition engines):
//!           voice-engine, voice-language, voice-punctuation, voice-api-url, voice-api-key,
//!           voice-api-model, voice-command, voice-model, voice-device, voice-hold-ms

use std::path::PathBuf;

use crate::paths::{config_file, expand_tilde};
use crate::theme::{Rgb, Theme};
use crate::{claude, ollama};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LlmProvider {
    /// Use Claude if there's a Claude key, otherwise local Ollama
    #[default]
    Auto,
    Claude,
    /// `apple` in old configs also maps here: Apple's on-device model isn't cross-platform
    Ollama,
}

impl LlmProvider {
    pub fn parse(v: &str) -> LlmProvider {
        match v.to_ascii_lowercase().as_str() {
            "claude" => LlmProvider::Claude,
            "ollama" | "local" | "apple" => LlmProvider::Ollama,
            _ => LlmProvider::Auto,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            LlmProvider::Auto => "auto",
            LlmProvider::Claude => "claude",
            LlmProvider::Ollama => "ollama",
        }
    }
}

/// Speech recognition engine. The implementations live in the vg-voice crate; this only describes "what the user picked".
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum VoiceEngineKind {
    /// Pick automatically by availability: built-in whisper (compiled in and has a model) -> external command -> HTTP (has a key or a local service)
    #[default]
    Auto,
    /// OpenAI-compatible `/v1/audio/transcriptions` (OpenAI, Groq, local faster-whisper-server, whisper.cpp server...)
    Http,
    /// Any external command, with `{wav}` `{lang}` placeholders; stdout is read as the result (e.g. whisper.cpp's whisper-cli)
    Command,
    /// In-process whisper.cpp (requires the `whisper` feature at compile time)
    Whisper,
    /// Voice off
    Off,
}

impl VoiceEngineKind {
    pub fn parse(v: &str) -> VoiceEngineKind {
        match v.to_ascii_lowercase().as_str() {
            "http" | "api" | "openai" => VoiceEngineKind::Http,
            "command" | "cmd" | "exec" => VoiceEngineKind::Command,
            "whisper" | "local" => VoiceEngineKind::Whisper,
            "off" | "none" | "disabled" => VoiceEngineKind::Off,
            _ => VoiceEngineKind::Auto,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            VoiceEngineKind::Auto => "auto",
            VoiceEngineKind::Http => "http",
            VoiceEngineKind::Command => "command",
            VoiceEngineKind::Whisper => "whisper",
            VoiceEngineKind::Off => "off",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct VoiceConfig {
    pub engine: VoiceEngineKind,
    /// ISO 639-1: "zh" / "en" / "auto". The Swift version's zh-CN / en-US forms are also accepted
    pub language: String,
    /// Whether to include punctuation (HTTP engines hint via the prompt; periods are noise when dictating shell commands, so it can be turned off)
    pub punctuation: bool,
    pub api_url: String,
    /// When empty, falls back to the VOICE_API_KEY / OPENAI_API_KEY environment variables
    pub api_key: String,
    pub api_model: String,
    /// External command template, e.g.: `whisper-cli -m ~/models/ggml-base.bin -l {lang} -nt -f {wav}`
    pub command: String,
    /// ggml model path for built-in whisper; if unset, looks for `ggml-*.bin` in `<config dir>/models/`
    pub model_path: Option<PathBuf>,
    /// Microphone device name (empty = system default)
    pub device: String,
    /// How long the talk key must be held to count as push-to-talk; shorter counts as a normal tap
    pub hold_ms: u64,
    /// Talk key (egui key name, default Space; can also be a non-character key like F13-F19 or Insert)
    pub ptt_key: String,
    /// Global hotkey (`ctrl+alt+space`, `f19`, etc.; empty = not registered). Allows push-to-talk while the window is in the background; currently macOS only
    pub global_hotkey: String,
    /// Show live captions while recording (only for local engines: in-process whisper, local HTTP service)
    pub live_caption: bool,
    /// Dictation mode turns spoken symbol names into symbols ("点" (dot) -> `.`, "横杠" (dash) -> `-`, see the rewrite module)
    pub spoken_symbols: bool,
    /// Personal dictionary: `(misheard, intended)`, applied first in both modes
    pub replacements: Vec<(String, String)>,
    /// When the whole utterance is an action like "清屏" (clear screen) or "新标签" (new tab), execute it directly (see the voice_commands module)
    pub commands: bool,
    /// When recording starts, feed file names in the current directory and the git branch name into the Whisper prompt as hotwords
    pub hotwords_auto: bool,
    /// Manual hotwords (`voice-hotwords`, comma-separated, can accumulate across multiple lines)
    pub hotwords: Vec<String>,
}

impl Default for VoiceConfig {
    fn default() -> Self {
        VoiceConfig {
            engine: VoiceEngineKind::Auto,
            language: "zh".into(),
            punctuation: true,
            api_url: "https://api.openai.com/v1/audio/transcriptions".into(),
            api_key: String::new(),
            api_model: "whisper-1".into(),
            command: String::new(),
            model_path: None,
            device: String::new(),
            hold_ms: 250,
            ptt_key: "Space".into(),
            global_hotkey: String::new(),
            live_caption: true,
            spoken_symbols: true,
            replacements: Vec::new(),
            commands: true,
            hotwords_auto: true,
            hotwords: Vec::new(),
        }
    }
}

impl VoiceConfig {
    /// Model for built-in whisper: use the configured one if set (None if it doesn't exist), otherwise the first `ggml-*.bin` in the model directory
    pub fn resolved_model(&self) -> Option<PathBuf> {
        if let Some(p) = &self.model_path {
            return p.is_file().then(|| p.clone());
        }
        let mut found: Vec<PathBuf> = std::fs::read_dir(models_dir())
            .ok()?
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.is_file()
                    && p.file_name().is_some_and(|n| {
                        let n = n.to_string_lossy();
                        n.starts_with("ggml-") && n.ends_with(".bin")
                    })
            })
            .collect();
        found.sort();
        found.into_iter().next()
    }

    pub fn resolved_api_key(&self) -> Option<String> {
        if !self.api_key.is_empty() {
            return Some(self.api_key.clone());
        }
        ["VOICE_API_KEY", "OPENAI_API_KEY"]
            .iter()
            .find_map(|k| std::env::var(k).ok().filter(|v| !v.is_empty()))
    }
}

/// Default model directory for built-in whisper
pub fn models_dir() -> PathBuf {
    crate::paths::config_dir().join("models")
}

/// "zh-CN" -> "zh", "en-US" -> "en", "auto" unchanged
pub fn normalize_language(v: &str) -> String {
    let v = v.trim().to_ascii_lowercase();
    if v == "auto" {
        return v;
    }
    v.split(['-', '_']).next().unwrap_or("zh").to_string()
}

fn parse_bool(v: &str) -> bool {
    !matches!(v.to_ascii_lowercase().as_str(), "off" | "false" | "no" | "0")
}

#[derive(Debug, Clone, PartialEq)]
pub struct Config {
    /// Empty = the platform's default monospace font
    pub font_family: String,
    pub font_size: f32,
    pub theme_name: String,
    pub foreground_override: Option<Rgb>,
    pub background_override: Option<Rgb>,
    /// How many lines of scrolled-off history each pane keeps
    pub scrollback: usize,

    pub llm_provider: LlmProvider,
    pub llm_model: String,
    /// When empty, falls back to the ANTHROPIC_API_KEY environment variable
    pub llm_api_key: String,

    /// Transcription correction (natural-language mode only; dictation mode is always verbatim)
    pub correction_enabled: bool,
    /// Natural-language mode feeds the last few dozen screen lines and the previous command (with exit code) to the LLM,
    /// so things like "why did that just fail" or "delete that file above" have a referent. When off, only the working directory is given
    pub llm_screen_context: bool,
    pub llm_local_model: String,
    pub llm_local_url: String,

    /// Source folders for the loader, one set per folder. Empty by default: `~/.claude/` is the global directory Claude itself loads everywhere,
    /// not an asset library to copy into projects
    pub skill_library_dirs: Vec<PathBuf>,

    pub voice: VoiceConfig,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            font_family: String::new(),
            font_size: 13.0,
            theme_name: "dark".into(),
            foreground_override: None,
            background_override: None,
            scrollback: 10_000,
            llm_provider: LlmProvider::Auto,
            llm_model: claude::DEFAULT_MODEL.into(),
            llm_api_key: String::new(),
            correction_enabled: true,
            llm_screen_context: true,
            llm_local_model: ollama::DEFAULT_MODEL.into(),
            llm_local_url: ollama::DEFAULT_BASE_URL.into(),
            skill_library_dirs: vec![],
            voice: VoiceConfig::default(),
        }
    }
}

impl Config {
    /// The final resolved theme (fg/bg overrides applied)
    pub fn theme(&self) -> Theme {
        Theme::named(&self.theme_name).overriding(self.foreground_override, self.background_override)
    }

    /// Read and parse the config file; use defaults if the file doesn't exist
    pub fn load() -> Config {
        std::fs::read_to_string(config_file())
            .map(|text| Config::parse(&text))
            .unwrap_or_default()
    }

    pub fn parse(text: &str) -> Config {
        let mut config = Config::default();

        for raw in text.lines() {
            let line = raw.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let Some((key, value)) = line.split_once('=') else { continue };
            let (key, value) = (key.trim(), value.trim());
            if value.is_empty() {
                continue;
            }
            let v = &mut config.voice;
            match key {
                "font-family" => config.font_family = value.into(),
                "font-size" => {
                    if let Ok(n) = value.parse::<f32>() {
                        if n > 0.0 {
                            config.font_size = n;
                        }
                    }
                }
                "theme" => config.theme_name = value.into(),
                "foreground" => config.foreground_override = Rgb::parse(value),
                "background" => config.background_override = Rgb::parse(value),
                "scrollback" => {
                    if let Ok(n) = value.parse() {
                        config.scrollback = n;
                    }
                }
                "llm-provider" => config.llm_provider = LlmProvider::parse(value),
                "llm-model" => config.llm_model = value.into(),
                "llm-api-key" => config.llm_api_key = value.into(),
                "llm-local-model" => config.llm_local_model = value.into(),
                "llm-local-url" => config.llm_local_url = value.into(),
                "correction" => config.correction_enabled = parse_bool(value),
                "llm-screen-context" => config.llm_screen_context = parse_bool(value),
                "skill-library-dir" => {
                    let dirs: Vec<PathBuf> = value
                        .split(',')
                        .map(str::trim)
                        .filter(|d| !d.is_empty())
                        .map(expand_tilde)
                        .collect();
                    config.skill_library_dirs.extend(dirs);
                }
                "voice-engine" => v.engine = VoiceEngineKind::parse(value),
                "voice-language" => v.language = normalize_language(value),
                "voice-punctuation" => v.punctuation = parse_bool(value),
                "voice-api-url" => v.api_url = value.into(),
                "voice-api-key" => v.api_key = value.into(),
                "voice-api-model" => v.api_model = value.into(),
                "voice-command" => v.command = value.into(),
                "voice-model" => v.model_path = Some(expand_tilde(value)),
                "voice-device" => v.device = value.into(),
                "voice-hold-ms" => {
                    if let Ok(n) = value.parse() {
                        v.hold_ms = n;
                    }
                }
                "voice-live-caption" => v.live_caption = parse_bool(value),
                "voice-ptt-key" => v.ptt_key = value.into(),
                "voice-global-hotkey" => v.global_hotkey = value.into(),
                "voice-spoken-symbols" => v.spoken_symbols = parse_bool(value),
                "voice-hotwords-auto" => v.hotwords_auto = parse_bool(value),
                "voice-commands" => v.commands = parse_bool(value),
                "voice-hotwords" => {
                    v.hotwords.extend(value.split(',').map(str::trim).filter(|w| !w.is_empty()).map(str::to_string))
                }
                "voice-replace" => {
                    if let Some(rule) = crate::rewrite::parse_rule(value) {
                        v.replacements.push(rule);
                    }
                }
                _ => {} // ignore unknown keys
            }
        }
        config
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_text_gives_defaults() {
        assert_eq!(Config::parse(""), Config::default());
    }

    #[test]
    fn parses_known_keys_and_ignores_junk() {
        let c = Config::parse(
            "# comment\n\
             font-size = 15\n\
             theme = dracula\n\
             background = #000000\n\
             llm-provider = apple\n\
             correction = off\n\
             garbage line\n\
             unknown-key = 1\n\
             scrollback = -3\n",
        );
        assert_eq!(c.font_size, 15.0);
        assert_eq!(c.theme().id, "dracula");
        assert_eq!(c.theme().background, Rgb(0, 0, 0));
        assert_eq!(c.llm_provider, LlmProvider::Ollama);
        assert!(!c.correction_enabled);
        assert_eq!(c.scrollback, 10_000);
    }

    #[test]
    fn voice_replace_rules_accumulate() {
        let c = Config::parse("voice-replace = 卡狗 => cargo\nvoice-replace = 鬼 ghostty -> Ghostty\nvoice-replace = junk\nvoice-spoken-symbols = off\n");
        assert_eq!(
            c.voice.replacements,
            vec![("卡狗".to_string(), "cargo".to_string()), ("鬼 ghostty".to_string(), "Ghostty".to_string())]
        );
        assert!(!c.voice.spoken_symbols);
        let c = Config::parse("voice-hotwords = CompassOne, cargo\nvoice-hotwords = egui\nvoice-hotwords-auto = off\n");
        assert_eq!(c.voice.hotwords, vec!["CompassOne", "cargo", "egui"]);
        assert!(!c.voice.hotwords_auto);
    }

    #[test]
    fn skill_dirs_default_empty_then_append() {
        assert!(Config::default().skill_library_dirs.is_empty());
        let c = Config::parse("skill-library-dir = /a, /b\nskill-library-dir = /c\n");
        assert_eq!(
            c.skill_library_dirs,
            vec![PathBuf::from("/a"), PathBuf::from("/b"), PathBuf::from("/c")]
        );
    }

    #[test]
    fn parses_voice_section() {
        let c = Config::parse(
            "voice-engine = command\n\
             voice-language = en-US\n\
             voice-punctuation = no\n\
             voice-command = whisper-cli -l {lang} -f {wav}\n\
             voice-hold-ms = 300\n",
        );
        assert_eq!(c.voice.engine, VoiceEngineKind::Command);
        assert_eq!(c.voice.language, "en");
        assert!(!c.voice.punctuation);
        assert_eq!(c.voice.command, "whisper-cli -l {lang} -f {wav}");
        assert_eq!(c.voice.hold_ms, 300);
    }
}
