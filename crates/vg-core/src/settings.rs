//! Settings editable from the GUI, stored in `settings.json` (the Swift version's UserDefaults).
//! For keys shared with the read-only config file the GUI setting wins; `None` means "never set in the GUI", fall back to the config file.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::config::{normalize_language, Config, VoiceEngineKind};
use crate::paths::{config_dir, settings_file};

pub const SCROLLBACK_RANGE: std::ops::RangeInclusive<usize> = 500..=200_000;
/// For tests: subsequent `save()` calls don't write to disk. Screenshot tests start with real settings and then change them; without this they'd corrupt your settings.json
static SAVING_DISABLED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn disable_saving() {
    SAVING_DISABLED.store(true, std::sync::atomic::Ordering::Relaxed);
}

/// Whether `disable_saving` was called (other stores, like the JSON watch list, honor it too)
pub fn saving_disabled() -> bool {
    SAVING_DISABLED.load(std::sync::atomic::Ordering::Relaxed)
}

/// Terminal font size (same bounds as ⌘+ / ⌘-)
pub const FONT_SIZE_RANGE: std::ops::RangeInclusive<f32> = 8.0..=48.0;
/// Session log flush interval (seconds)
pub const HISTORY_SAVE_RANGE: std::ops::RangeInclusive<u32> = 1..=300;
/// Most folders Projects can hold (the menu shows 10 per column, two columns)
pub const MAX_PROJECTS: usize = 20;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct Settings {
    /// Recognition language ("zh" / "en" / "auto"), overrides voice-language
    pub default_language: Option<String>,
    /// Overrides voice-engine
    pub voice_engine: Option<String>,
    /// Overrides voice-punctuation
    pub adds_punctuation: Option<bool>,
    /// Overrides voice-live-caption
    pub live_caption: Option<bool>,
    /// Overrides voice-spoken-symbols
    pub spoken_symbols: Option<bool>,
    /// Overrides voice-ptt-key
    pub ptt_key: Option<String>,
    /// Overrides voice-device (microphone name); empty string = follow the system default input device
    pub voice_device: Option<String>,
    /// Overrides voice-commands
    pub voice_commands: Option<bool>,
    /// Personal dictionary (maintained in the settings panel); when None, use voice-replace from the config file
    pub voice_replacements: Option<Vec<(String, String)>>,
    /// Whisper model downloaded with one click, overrides voice-model. If the file is gone, treat it as unset and fall back to searching the directory
    pub voice_model: Option<PathBuf>,
    /// The first-launch "Download voice model" prompt was dismissed with "Later"; don't pop it up automatically again (still reachable from the status bar)
    pub model_prompt_dismissed: bool,
    /// Overrides scrollback
    pub scrollback: Option<usize>,
    /// Whether each pane's session log is written to a file
    pub save_history: bool,
    /// How often (seconds) the session log is flushed to disk (always flushed once more when the pane closes)
    pub history_save_seconds: u32,
    /// Color of the command being typed at the zsh prompt
    pub input_color: String,
    /// Whether to play a chime when the status light turns green (command finished)
    pub done_sound: bool,
    /// While the window is in the background, send a system notification when a pane turns green / orange
    pub notify_in_background: bool,
    /// Skill library directories; once written, they're authoritative even if empty (clearing is a choice too)
    pub skill_library_dirs: Option<Vec<PathBuf>>,
    /// Groups collapsed in the 🧩 panel, keyed as "<tab>/<folder>"
    pub loader_groups_collapsed: BTreeSet<String>,
    /// Favorite projects: one click cds into it in the current pane and starts claude
    pub claude_dirs: Vec<PathBuf>,
    /// Which coding agent each favorite project starts; a folder missing here (saved before 3.5.0) starts Claude Code
    pub project_agents: std::collections::BTreeMap<PathBuf, ProjectAgent>,
    /// The agent picked last in "Add folder…" / "New project…", preselected next time
    pub last_project_agent: ProjectAgent,
    /// Starting directory for new tabs (⌘T) and the first pane at launch; None = home directory. Splits don't use it; they follow the original pane
    pub default_dir: Option<PathBuf>,
    /// Where the favorite projects menu's "New project" creates folders; when None, use default_dir, then the home directory
    pub projects_dir: Option<PathBuf>,
    /// Whether the pane list sidebar is expanded (⌘B)
    pub show_sidebar: bool,
    /// List hidden files (starting with .) in the file preview
    pub files_show_hidden: bool,
    /// Which side of the terminal the JSON watch panel sits on: "right" (default) or "left"
    pub json_watch_side: String,
    /// Usage insights: scan Claude Code session logs in the background and maintain the ledger
    pub insights_enabled: bool,
    /// Usage insight rules dismissed with "Don't show again"
    pub insights_muted_rules: BTreeSet<String>,
    /// Background scan interval (minutes)
    pub insights_scan_minutes: u32,
    /// Theme id, overrides theme
    pub theme: Option<String>,
    /// UI language: None / "system" = follow the system, "zh" / "en". Unrelated to the recognition language
    pub ui_language: Option<String>,
    /// Terminal font, overrides font-family; empty string = platform default monospace font
    pub font_family: Option<String>,
    /// Terminal font size, overrides font-size
    pub font_size: Option<f32>,
    /// HTTP recognition API, overrides voice-api-url / voice-api-key / voice-api-model
    pub voice_api_url: Option<String>,
    pub voice_api_key: Option<String>,
    pub voice_api_model: Option<String>,
    /// External recognition command, overrides voice-command
    pub voice_command: Option<String>,
    /// Price overrides: model id → [input, 5-minute cache write, 1-hour cache write, cache read, output] (USD per million tokens)
    pub insights_prices: std::collections::BTreeMap<String, [f64; 5]>,
    /// Quick buttons on the status bar; one set for the whole app, independent of windows / tabs
    pub quick_buttons: Vec<QuickButton>,
    /// Phone input: let devices on the LAN that scanned the QR code send text and keys to the terminal. Off by default; turn it on manually in the "Phone input" popup
    pub remote_enabled: bool,
    /// Phone input token (the string carried in the QR link); empty = not generated yet. Replaced when revoked or when the feature is turned off.
    /// The key was renamed when 2.6.0 switched to HTTPS: old tokens had travelled over plain HTTP, so they're revoked and regenerated on upgrade
    #[serde(rename = "remote-token-https")]
    pub remote_token: String,
    /// Port that phone input listens on
    pub remote_port: u16,
    /// Client mode: port the client link listens on (only while a pane is bound to a client)
    pub link_port: u16,
}

/// Status bar quick button: one click types `text` into the current active pane
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct QuickButton {
    /// Name shown on the button
    pub label: String,
    /// Content typed into the terminal
    pub text: String,
    /// Whether to press Enter after typing; off by default, like voice input, so you press it yourself
    pub run: bool,
}

impl QuickButton {
    /// Content to write to the terminal: without execute, strip trailing newlines so a click doesn't run it; with execute, append one Enter
    pub fn payload(&self) -> Option<(String, bool)> {
        let body = self.text.trim_end_matches(['\r', '\n']);
        if body.is_empty() {
            return None;
        }
        Some((body.to_string(), self.run))
    }

    /// Name shown on the status bar: falls back to the start of the content when unnamed
    pub fn title(&self) -> String {
        let label = self.label.trim();
        if !label.is_empty() {
            return label.to_string();
        }
        let first = self.text.trim().lines().next().unwrap_or("");
        let mut t: String = first.chars().take(12).collect();
        if first.chars().count() > 12 {
            t.push('…');
        }
        t
    }
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            default_language: None,
            voice_engine: None,
            adds_punctuation: None,
            live_caption: None,
            spoken_symbols: None,
            ptt_key: None,
            voice_device: None,
            voice_commands: None,
            voice_replacements: None,
            voice_model: None,
            model_prompt_dismissed: false,
            scrollback: None,
            save_history: true,
            history_save_seconds: 5,
            input_color: "#5CC8FF".into(),
            done_sound: true,
            notify_in_background: true,
            skill_library_dirs: None,
            loader_groups_collapsed: BTreeSet::new(),
            claude_dirs: Vec::new(),
            project_agents: std::collections::BTreeMap::new(),
            last_project_agent: ProjectAgent::Claude,
            default_dir: None,
            projects_dir: None,
            show_sidebar: false,
            files_show_hidden: false,
            json_watch_side: "right".into(),
            insights_enabled: true,
            insights_muted_rules: BTreeSet::new(),
            insights_scan_minutes: 60,
            insights_prices: std::collections::BTreeMap::new(),
            quick_buttons: Vec::new(),
            remote_enabled: false,
            remote_token: String::new(),
            remote_port: 8787,
            link_port: 8788,
            theme: None,
            ui_language: None,
            font_family: None,
            font_size: None,
            voice_api_url: None,
            voice_api_key: None,
            voice_api_model: None,
            voice_command: None,
        }
    }
}

impl Settings {
    pub fn load() -> Settings {
        std::fs::read_to_string(settings_file())
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    pub fn save(&self) -> std::io::Result<()> {
        if SAVING_DISABLED.load(std::sync::atomic::Ordering::Relaxed) {
            return Ok(());
        }
        std::fs::create_dir_all(config_dir())?;
        let json = serde_json::to_string_pretty(self).map_err(std::io::Error::other)?;
        std::fs::write(settings_file(), json)?;
        self.write_input_color_file()
    }

    /// Color file read by the zsh `line-pre-redraw` hook on every redraw
    pub fn input_color_file() -> PathBuf {
        config_dir().join("input-color")
    }

    /// Mirror the input color to a file so color changes take effect live in all open tabs
    pub fn write_input_color_file(&self) -> std::io::Result<()> {
        std::fs::create_dir_all(config_dir())?;
        std::fs::write(Self::input_color_file(), format!("{}\n", self.input_color))
    }

    /// The agent a favorite project starts (Claude Code when never chosen)
    pub fn project_agent(&self, dir: &Path) -> ProjectAgent {
        self.project_agents.get(dir).copied().unwrap_or_default()
    }

    /// Add (or update) a favorite project and the agent it starts; also remembered as the next default. Doesn't save
    /// Returns false (and changes nothing) when it's a new folder and Projects already holds MAX_PROJECTS
    pub fn add_project(&mut self, dir: PathBuf, agent: ProjectAgent) -> bool {
        if !self.claude_dirs.contains(&dir) {
            if self.projects_full() {
                return false;
            }
            self.claude_dirs.push(dir.clone());
        }
        self.project_agents.insert(dir, agent);
        self.last_project_agent = agent;
        true
    }

    /// Projects holds MAX_PROJECTS folders; no new ones can be added
    pub fn projects_full(&self) -> bool {
        self.claude_dirs.len() >= MAX_PROJECTS
    }

    /// Drop a favorite project and its agent choice. Doesn't save
    pub fn remove_project(&mut self, dir: &Path) {
        self.claude_dirs.retain(|d| d != dir);
        self.project_agents.remove(dir);
    }

    /// Parent directory for new projects: project directory → default folder → home directory
    pub fn projects_root(&self) -> PathBuf {
        self.projects_dir
            .clone()
            .or_else(|| self.default_dir.clone())
            .unwrap_or_else(crate::paths::home_dir)
    }

    /// Layer the GUI settings over the config file to get the effective config
    pub fn apply_to(&self, config: &mut Config) {
        if let Some(lang) = &self.default_language {
            config.voice.language = normalize_language(lang);
        }
        if let Some(engine) = &self.voice_engine {
            config.voice.engine = VoiceEngineKind::parse(engine);
        }
        if let Some(p) = self.adds_punctuation {
            config.voice.punctuation = p;
        }
        if let Some(l) = self.live_caption {
            config.voice.live_caption = l;
        }
        if let Some(s) = self.spoken_symbols {
            config.voice.spoken_symbols = s;
        }
        if let Some(k) = &self.ptt_key {
            config.voice.ptt_key = k.clone();
        }
        if let Some(d) = &self.voice_device {
            config.voice.device = d.clone();
        }
        if let Some(c) = self.voice_commands {
            config.voice.commands = c;
        }
        if let Some(rules) = &self.voice_replacements {
            config.voice.replacements = rules.clone();
        }
        if let Some(model) = self.voice_model.as_ref().filter(|p| p.is_file()) {
            config.voice.model_path = Some(model.clone());
        }
        if let Some(n) = self.scrollback {
            config.scrollback = clamp_scrollback(n);
        }
        if let Some(dirs) = &self.skill_library_dirs {
            config.skill_library_dirs = dedupe(dirs);
        }
        let set = |dst: &mut String, src: &Option<String>| {
            if let Some(v) = src {
                *dst = v.clone();
            }
        };
        set(&mut config.theme_name, &self.theme);
        set(&mut config.font_family, &self.font_family);
        if let Some(n) = self.font_size.filter(|n| FONT_SIZE_RANGE.contains(n)) {
            config.font_size = n;
        }
        set(&mut config.voice.api_url, &self.voice_api_url);
        set(&mut config.voice.api_key, &self.voice_api_key);
        set(&mut config.voice.api_model, &self.voice_api_model);
        set(&mut config.voice.command, &self.voice_command);
    }
}

/// The coding agent CLI a favorite project starts in its folder
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ProjectAgent {
    /// Claude Code (`claude`)
    #[default]
    Claude,
    /// OpenAI Codex CLI (`codex`)
    Codex,
    /// Google Antigravity CLI (`agy`)
    Antigravity,
    /// GitHub Copilot CLI (`copilot`)
    Copilot,
}

impl ProjectAgent {
    pub const ALL: [ProjectAgent; 4] = [ProjectAgent::Claude, ProjectAgent::Codex, ProjectAgent::Antigravity, ProjectAgent::Copilot];

    /// Full product name
    pub fn label(self) -> &'static str {
        match self {
            ProjectAgent::Claude => "Claude Code",
            ProjectAgent::Codex => "Codex",
            ProjectAgent::Antigravity => "Google Antigravity",
            ProjectAgent::Copilot => "GitHub Copilot",
        }
    }

    /// Short tag for tight places (menu rows, segmented control)
    pub fn short(self) -> &'static str {
        match self {
            ProjectAgent::Claude => "CC",
            ProjectAgent::Codex => "Codex",
            ProjectAgent::Antigravity => "AGY",
            ProjectAgent::Copilot => "GHCP",
        }
    }

    /// The command that starts it in a terminal
    pub fn command(self) -> &'static str {
        match self {
            ProjectAgent::Claude => "claude",
            ProjectAgent::Codex => "codex",
            ProjectAgent::Antigravity => "agy",
            ProjectAgent::Copilot => "copilot",
        }
    }
}

/// Create a project directory named `name` under `root`. Returns (full path, whether newly created); an existing directory isn't an error,
/// it's simply reused. The name must be a single folder name: not empty, no path separators, not `.` / `..`
pub fn create_project_dir(root: &Path, name: &str) -> Result<(PathBuf, bool), String> {
    let name = name.trim();
    if name.is_empty() {
        return Err(crate::i18n::t("请输入项目名", "Enter a project name").into());
    }
    if name == "." || name == ".." || name.contains(['/', '\\', '\0']) {
        return Err(crate::i18n::t(
            "项目名不能含 / 或 \\,也不能是 . 或 ..",
            "Project names can't contain / or \\, and can't be . or ..",
        )
        .into());
    }
    let dir = root.join(name);
    if dir.is_dir() {
        return Ok((dir, false));
    }
    if dir.exists() {
        return Err(crate::tr!("{} 已存在,但不是文件夹", "{} already exists but isn't a folder", dir.display()));
    }
    std::fs::create_dir_all(&dir).map_err(|e| crate::tr!("创建 {} 失败:{e}", "Couldn't create {}: {e}", dir.display()))?;
    Ok((dir, true))
}

pub fn clamp_scrollback(n: usize) -> usize {
    n.clamp(*SCROLLBACK_RANGE.start(), *SCROLLBACK_RANGE.end())
}

/// Drop empty and duplicate entries, keeping the caller's order (i.e. panel group order)
fn dedupe(dirs: &[PathBuf]) -> Vec<PathBuf> {
    let mut seen = std::collections::HashSet::new();
    dirs.iter()
        .filter(|d| !d.as_os_str().is_empty() && seen.insert((*d).clone()))
        .cloned()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrips_and_tolerates_missing_fields() {
        let s: Settings = serde_json::from_str(r#"{"done-sound": false, "default-dir": "/tmp"}"#).unwrap();
        assert!(!s.done_sound);
        assert!(s.save_history);
        assert_eq!(s.default_dir, Some(PathBuf::from("/tmp")));
        let back: Settings = serde_json::from_str(&serde_json::to_string(&s).unwrap()).unwrap();
        assert_eq!(back, s);
    }

    #[test]
    fn overrides_appearance_and_voice() {
        let mut c = Config::default();
        let s = Settings {
            theme: Some("dracula".into()),
            font_family: Some(String::new()),
            font_size: Some(200.0), // Out of range: ignored
            voice_api_url: Some("http://127.0.0.1:8000/v1/audio/transcriptions".into()),
            voice_command: Some("whisper-cli -f {wav}".into()),
            ..Settings::default()
        };
        s.apply_to(&mut c);
        assert_eq!(c.theme_name, "dracula");
        assert_eq!(c.font_size, 13.0);
        assert_eq!(c.voice.api_url, "http://127.0.0.1:8000/v1/audio/transcriptions");
        assert_eq!(c.voice.command, "whisper-cli -f {wav}");
    }

    #[test]
    fn overrides_config() {
        let mut c = Config::default();
        let s = Settings {
            default_language: Some("en-US".into()),
            voice_engine: Some("http".into()),
            scrollback: Some(1),
            skill_library_dirs: Some(vec!["/a".into(), "/a".into(), "".into()]),
            ..Settings::default()
        };
        s.apply_to(&mut c);
        assert_eq!(c.voice.language, "en");
        assert_eq!(c.voice.engine, VoiceEngineKind::Http);
        assert_eq!(c.scrollback, 500);
        assert_eq!(c.skill_library_dirs, vec![PathBuf::from("/a")]);
    }

    #[test]
    fn quick_button_payload_and_title() {
        let b = QuickButton { label: String::new(), text: "git status\n".into(), run: false };
        assert_eq!(b.payload(), Some(("git status".into(), false)));
        assert_eq!(b.title(), "git status");
        let b = QuickButton { label: " 构建 ".into(), text: "cargo build --release --workspace".into(), run: true };
        assert_eq!(b.payload(), Some(("cargo build --release --workspace".into(), true)));
        assert_eq!(b.title(), "构建");
        assert_eq!(QuickButton { text: "cargo build --release".into(), ..Default::default() }.title(), "cargo build …");
        assert_eq!(QuickButton { text: "\n".into(), ..Default::default() }.payload(), None);
        let s: Settings = serde_json::from_str(r#"{"quick-buttons":[{"label":"a","text":"ls"}]}"#).unwrap();
        assert_eq!(s.quick_buttons[0], QuickButton { label: "a".into(), text: "ls".into(), run: false });
    }

    #[test]
    fn project_agents_default_and_roundtrip() {
        let mut s = Settings::default();
        assert_eq!(s.project_agent(Path::new("/old")), ProjectAgent::Claude);
        s.add_project("/a".into(), ProjectAgent::Antigravity);
        s.add_project("/a".into(), ProjectAgent::Copilot);
        assert_eq!(s.claude_dirs, vec![PathBuf::from("/a")]);
        assert_eq!(s.last_project_agent, ProjectAgent::Copilot);
        let json = serde_json::to_string(&s).unwrap();
        assert!(json.contains(r#""/a":"copilot""#), "{json}");
        let back: Settings = serde_json::from_str(&json).unwrap();
        assert_eq!(back.project_agent(Path::new("/a")), ProjectAgent::Copilot);
        s.remove_project(Path::new("/a"));
        assert!(s.claude_dirs.is_empty() && s.project_agents.is_empty());
        for i in 0..MAX_PROJECTS {
            assert!(s.add_project(format!("/p{i}").into(), ProjectAgent::Claude));
        }
        assert!(s.projects_full());
        assert!(!s.add_project("/extra".into(), ProjectAgent::Claude));
        assert!(s.add_project("/p0".into(), ProjectAgent::Codex), "existing folder can still change agent");
        assert_eq!(s.claude_dirs.len(), MAX_PROJECTS);
        // Settings written before agents existed still load, every folder starting Claude
        let old: Settings = serde_json::from_str(r#"{"claude-dirs":["/x"]}"#).unwrap();
        assert_eq!(old.project_agent(Path::new("/x")), ProjectAgent::Claude);
    }

    #[test]
    fn projects_root_falls_back() {
        let mut s = Settings::default();
        assert_eq!(s.projects_root(), crate::paths::home_dir());
        s.default_dir = Some("/d".into());
        assert_eq!(s.projects_root(), PathBuf::from("/d"));
        s.projects_dir = Some("/p".into());
        assert_eq!(s.projects_root(), PathBuf::from("/p"));
    }

    #[test]
    fn creates_project_dir_and_rejects_bad_names() {
        let root = std::env::temp_dir().join(format!("vg-proj-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for bad in ["", "  ", ".", "..", "a/b", "a\\b"] {
            assert!(create_project_dir(&root, bad).is_err(), "{bad:?}");
        }
        let (dir, created) = create_project_dir(&root, " demo ").unwrap();
        assert_eq!(dir, root.join("demo"));
        assert!(created && dir.is_dir());
        // Second time: already exists, reused without error
        assert_eq!(create_project_dir(&root, "demo").unwrap(), (dir.clone(), false));
        std::fs::write(root.join("file"), b"x").unwrap();
        assert!(create_project_dir(&root, "file").is_err());
        let _ = std::fs::remove_dir_all(&root);
    }
}
