//! Main window: tab bar + split terminals + search bar + status bar (voice mode, engine, recording level, result message, claude usage)
//! plus the settings / 🧩 loader / shortcut help / quit confirmation popups.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};


use vg_core::i18n::t;
use vg_core::tr;
use vg_core::voice_commands::VoiceCommand;
use vg_core::{Config, Settings, VoiceEngineKind};

use crate::hotkey::{GlobalHotkey, HotkeyEvent};
use crate::insights::Insights;
use crate::insights_panel::{InsightsPanel, Tab as InsightsTab};
use crate::agent_docs_panel::AgentDocsPanel;
use crate::loader_panel::LoaderPanel;
use crate::monitor::Monitor;
use crate::pipeline::{Pipeline, PipelineEvent};
use crate::ptt::PttAction;
use crate::shortcuts::Action;
use crate::split::{Axis, Dir};
use crate::terminal::{self, search::SearchState};
use crate::terminal::session::{GridSize, TerminalSession};
use crate::terminal::view::{self, InputState, ViewOptions};
use crate::style;
use crate::workspace::{PaneId, Workspace};

pub(crate) struct Pane {
    pub session: TerminalSession,
    pub input: InputState,
    pub search: SearchState,
}

#[derive(Default)]
pub(crate) struct Status {
    text: String,
    is_error: bool,
    at: Option<Instant>,
}

/// Gap between splits (shows the divider color underneath)
const SPLIT_GAP: f32 = 1.0;
/// How far the drag hit area extends on each side of a divider. Must be smaller than the terminal padding (TERM_PAD) so it doesn't fight the pane's own clicks and drag-selection
const DIVIDER_HIT: f32 = 4.0;
const FONT_MIN: f32 = *vg_core::settings::FONT_SIZE_RANGE.start();
const FONT_MAX: f32 = *vg_core::settings::FONT_SIZE_RANGE.end();

/// Where voice results land: the terminal cursor, or the text box that had focus when recording started (search, rename, settings inputs)
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum VoiceTarget {
    Terminal,
    Field(egui::Id),
}

/// Record of one voice input typed (for undo)
#[derive(Clone, Copy, Debug)]
struct VoiceInsert {
    pane: PaneId,
    chars: usize,
    typed_seq: u64,
}

/// The looks of the status bar voice capsule
#[derive(Clone, Debug)]
pub(crate) enum VoiceUi {
    /// Ready to talk; carries the engine name
    Idle(String),
    /// No usable engine; carries the reason
    Unconfigured(String),
    Off,
    Recording { secs: f32, levels: Vec<f32> },
    /// Recognizing / correcting / generating a command; carries the stage name
    Working(String),
}

pub struct CompassOneApp {
    pub(crate) config: Config,
    pub(crate) settings: Settings,
    pub(crate) ws: Workspace<Pane>,
    pipeline: Pipeline,
    status: Status,
    pub(crate) font_size: f32,
    pub(crate) show_settings: bool,
    /// "Download voice model" popup; opens automatically at first launch when no engine is usable
    pub(crate) show_model_dialog: bool,
    /// Model selected in the popup (index into `vg_core::model_download::MODELS`)
    pub(crate) model_choice: usize,
    /// Model download in progress (or just failed / cancelled)
    pub(crate) model_download: Option<vg_core::model_download::Download>,
    pub(crate) monitor: Monitor,
    loader: LoaderPanel,
    show_loader: bool,
    agent_docs: AgentDocsPanel,
    show_agent_docs: bool,
    /// Usage insights: background ledger thread + panel
    pub(crate) insights: Insights,
    pub(crate) insights_panel: InsightsPanel,
    pub(crate) show_insights: bool,
    /// Remote: LAN listener for the web page and CompassOne Client, paired devices, and the "Remote" popup
    pub(crate) remote: crate::remote::Remote,
    pub(crate) show_remote: bool,
    /// File preview (directory tree + file list), one per tab
    pub(crate) files: files::Files,
    pub(crate) jwatch: json_watch_panel::JsonWatch,
    /// Commands typed into the terminal one by one with a delay. If the second arrives while claude is running the first slash command, it sits in the input box unsubmitted, so they must be spaced out
    pending_commands: VecDeque<(Instant, String)>,
    /// Name clash notice after adding a folder in settings
    pub(crate) library_notice: Option<String>,
    search_open: bool,
    search_focus: bool,
    search_note: Option<String>,
    /// Tab being renamed (index, draft)
    renaming: Option<(usize, String)>,
    /// Name draft in the favorite projects "New project" popup; None means it's not open
    new_project: Option<String>,
    /// Give focus to the "New project" input box next frame (when just opened)
    new_project_focus: bool,
    /// Agent picked in the "New project" popup (starts as the last one used)
    pub(crate) new_project_agent: vg_core::settings::ProjectAgent,
    /// Folder picked by "Add folder…", waiting for the user to choose which agent it starts; None = popup not open
    pub(crate) add_project: Option<(PathBuf, vg_core::settings::ProjectAgent)>,
    /// Folder about to be opened is already open in another tab: waiting for the user to confirm
    open_dir_confirm: Option<PendingOpen>,
    show_help: bool,
    confirm_quit: bool,
    quit_confirmed: bool,
    /// macOS: whether the "Quit" menu item (⌘Q) has been rerouted through the close-window confirmation; the menu may be built after the first frame, so retry next frame if not done
    quit_menu_patched: bool,
    /// Recording start time and recent levels (status bar waveform, newest last)
    rec_started: Option<Instant>,
    levels: VecDeque<f32>,
    level_sampled: Option<Instant>,
    /// Live caption: what's been recognized so far during recording, kept after release until the final result arrives
    pub(crate) caption: Option<String>,
    /// Last voice input typed: which pane, how many characters, and that pane's keystroke count at the time. Undo requires all three to match
    last_voice_insert: Option<VoiceInsert>,
    /// Whether the terminal widget has keyboard focus this frame, and which egui widget currently holds focus (sampled at the start of each frame)
    terminal_focused: bool,
    focused_widget: Option<egui::Id>,
    /// Landing target decided when this recording started
    voice_target: VoiceTarget,
    /// Global hotkey (when configured and registered successfully) and when it was pressed: on release, stop if held long enough, otherwise treat as a toggle
    global_hotkey: Option<GlobalHotkey>,
    global_hotkey_pressed: Option<Instant>,
    /// Reason registration failed, shown in settings
    pub(crate) global_hotkey_error: Option<String>,
    #[cfg(test)]
    preview_voice: Option<VoiceUi>,
}

pub fn effective_config(settings: &Settings) -> Config {
    let mut config = Config::load();
    settings.apply_to(&mut config);
    config
}

/// Human-readable form of the talk key name (egui's `Key::name()`, also the value stored in settings)
pub(crate) fn ptt_key_display(name: &str) -> &str {
    if name == "Space" { t("空格", "Space") } else { name }
}

impl CompassOneApp {
    pub fn new(cc: &eframe::CreationContext<'_>) -> CompassOneApp {
        if cfg!(test) {
            vg_core::settings::disable_saving();
        }
        crate::monitor::clean_stale_state_files();
        let settings = Settings::load();
        // Tests don't touch the global language (keep the default Chinese), so assertions and screenshots don't vary with the system language of the environment
        if !cfg!(test) {
            vg_core::i18n::apply(settings.ui_language.as_deref());
        }
        let config = effective_config(&settings);
        crate::fonts::install(&cc.egui_ctx, &config.font_family);
        style::apply(&cc.egui_ctx, &config.theme());

        vg_voice::preload(&config.voice);

        // Tests (screenshots) don't scan real records in the background; the data is injected by the test
        let insights = Insights::start(cc.egui_ctx.clone(), settings.insights_scan_minutes, settings.insights_enabled && !cfg!(test));
        let mut app = CompassOneApp {
            insights,
            insights_panel: InsightsPanel::default(),
            show_insights: false,
            remote: crate::remote::Remote::new(cc.egui_ctx.clone()),
            show_remote: false,
            files: files::Files::default(),
            jwatch: json_watch_panel::JsonWatch::default(),
            font_size: config.font_size,
            monitor: Monitor::start(cc.egui_ctx.clone(), settings.done_sound, settings.notify_in_background),
            config,
            settings,
            ws: Workspace::default(),
            pipeline: Pipeline::new(),
            status: Status::default(),
            show_settings: false,
            show_model_dialog: false,
            model_choice: 0,
            model_download: None,
            loader: LoaderPanel::default(),
            show_loader: false,
            agent_docs: AgentDocsPanel::default(),
            show_agent_docs: false,
            pending_commands: VecDeque::new(),
            library_notice: None,
            search_open: false,
            search_focus: false,
            search_note: None,
            renaming: None,
            new_project: None,
            new_project_focus: false,
            new_project_agent: vg_core::settings::ProjectAgent::Claude,
            add_project: None,
            open_dir_confirm: None,
            show_help: false,
            confirm_quit: false,
            quit_confirmed: false,
            quit_menu_patched: !cfg!(target_os = "macos"),
            rec_started: None,
            levels: VecDeque::new(),
            level_sampled: None,
            caption: None,
            last_voice_insert: None,
            terminal_focused: true,
            focused_widget: None,
            voice_target: VoiceTarget::Terminal,
            global_hotkey: None,
            global_hotkey_pressed: None,
            global_hotkey_error: None,
            #[cfg(test)]
            preview_voice: None,
        };
        // Tests never open a port or a bridge socket unless they turn Remote on themselves (settings.json may have it on)
        if cfg!(test) {
            app.settings.remote_enabled = false;
        }
        app.sync_global_hotkey(&cc.egui_ctx);
        // Tests (screenshots) don't open a port
        if !cfg!(test) {
            app.sync_remote();
        }
        // First launch: whisper is compiled in but there's no model and no other usable engine, so ask right away whether to download
        app.show_model_dialog = vg_voice::needs_model(&app.config.voice) && !app.settings.model_prompt_dismissed;
        let first_cwd = app.settings.default_dir.clone();
        if let Some(pane) = app.spawn_pane(&cc.egui_ctx, first_cwd) {
            app.ws.add_tab(pane);
        }
        app
    }

    // MARK: Panes

    /// `cwd`: starting directory of the new shell, None = home directory
    fn spawn_pane(&mut self, ctx: &egui::Context, cwd: Option<PathBuf>) -> Option<Pane> {
        // Any initial size will do; the first frame's layout resizes to the actual area
        let size = GridSize { cols: 80, rows: 24, cell_w: 8, cell_h: 16 };
        match TerminalSession::spawn(ctx, size, self.config.scrollback, &self.settings, self.ws.next_pane_id(), cwd, Some(&self.remote.sock)) {
            Ok(session) => {
                self.monitor.watch(&session.shared);
                Some(Pane { session, input: InputState::default(), search: SearchState::default() })
            }
            Err(e) => {
                self.set_status(tr!("无法启动 shell:{e:#}", "Couldn't start the shell: {e:#}"), true);
                None
            }
        }
    }

    /// New tabs start in the default folder from settings (home directory if unset)
    fn new_tab(&mut self, ctx: &egui::Context) {
        if let Some(pane) = self.spawn_pane(ctx, self.settings.default_dir.clone()) {
            self.ws.add_tab(pane);
        }
    }

    /// New tab whose shell starts in `dir`, then `cd <dir> && <agent>` in it. False if the shell couldn't start (status already set)
    pub(crate) fn open_tab_with_agent(&mut self, ctx: &egui::Context, dir: &std::path::Path, agent: vg_core::settings::ProjectAgent) -> bool {
        let Some(pane) = self.spawn_pane(ctx, Some(dir.to_path_buf())) else { return false };
        pane.session.write(vg_core::shell::launch_agent_command(dir, agent).into_bytes());
        self.ws.add_tab(pane);
        true
    }

    /// Indexes of tabs with a pane whose shell is in `dir` (skipping the active tab when `skip_active`).
    /// Asks the OS for each shell's directory (fresher than the polled cwd), compares canonical paths
    pub(crate) fn tabs_in_dir(&self, dir: &std::path::Path, skip_active: bool) -> Vec<usize> {
        let canon = |p: &std::path::Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
        let want = canon(dir);
        (0..self.ws.tabs.len())
            .filter(|&i| !(skip_active && i == self.ws.active_tab))
            .filter(|&i| {
                self.ws.tabs[i].panes().iter().filter_map(|id| self.ws.panes.get(id)).any(|p| {
                    p.session.current_directory().or_else(|| p.session.shared.cwd()).is_some_and(|c| canon(&c) == want)
                })
            })
            .collect()
    }

    pub(crate) fn tab_titles(&self, indexes: &[usize]) -> Vec<String> {
        indexes.iter().map(|&i| self.tab_title(i)).collect()
    }

    /// A split's new pane opens its shell in the original pane's directory. Asking the OS for the latest directory directly
    /// is fresher than the polled, cached cwd (right after a cd, ⌘D is still correct).
    fn split(&mut self, ctx: &egui::Context, axis: Axis) {
        if self.block_if_files(self.ws.active_tab) {
            return;
        }
        let cwd = self.active_session().and_then(|s| s.current_directory()).or_else(|| self.active_cwd());
        if let Some(pane) = self.spawn_pane(ctx, cwd) {
            self.ws.split_active(pane, axis);
        }
    }

    /// Closed panes finish writing their log and hang up the shell on drop. If the last one is closed too, quit (it's an explicit action, no further confirmation)
    fn close_active(&mut self, ctx: &egui::Context) {
        drop(self.ws.close_active());
        if self.ws.tabs.is_empty() {
            self.quit_confirmed = true;
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
    }

    fn active_session(&self) -> Option<&TerminalSession> {
        self.ws.active_pane().map(|p| &p.session)
    }

    fn active_cwd(&self) -> Option<PathBuf> {
        self.active_session().and_then(|s| s.shared.cwd())
    }

    pub(crate) fn set_status(&mut self, text: impl Into<String>, is_error: bool) {
        self.status = Status { text: text.into(), is_error, at: Some(Instant::now()) };
    }

    pub(crate) fn reload_config(&mut self, ctx: &egui::Context) {
        self.config = effective_config(&self.settings);
        style::apply(ctx, &self.config.theme());
        self.sync_global_hotkey(ctx);
        if let Err(e) = self.settings.save() {
            self.set_status(tr!("设置保存失败:{e}", "Couldn't save settings: {e}"), true);
        }
    }

    /// Keep the registered global hotkey in sync with the config: unregister and re-register when it changes, unregister when cleared
    fn sync_global_hotkey(&mut self, ctx: &egui::Context) {
        let want = self.config.voice.global_hotkey.trim().to_string();
        if self.global_hotkey.as_ref().map(|h| h.spec.as_str()) == Some(want.as_str()) {
            return;
        }
        self.global_hotkey = None; // unregister the old one first
        self.global_hotkey_error = None;
        if want.is_empty() {
            return;
        }
        match GlobalHotkey::register(&want, ctx) {
            Ok(h) => self.global_hotkey = h,
            Err(e) => {
                log::warn!("global hotkey: {e}");
                self.global_hotkey_error = Some(e);
            }
        }
    }

    /// Talk key (key name from the config; falls back to Space if unrecognized)
    pub(crate) fn ptt_key(&self) -> egui::Key {
        egui::Key::from_name(&self.config.voice.ptt_key).unwrap_or(egui::Key::Space)
    }

    /// Label of the registered global hotkey (`⌃⌥Space`); None if not configured or registration failed
    pub(crate) fn global_hotkey_label(&self) -> Option<String> {
        self.global_hotkey.as_ref().map(|h| crate::hotkey::pretty(&h.spec))
    }

    /// Human-readable name of the talk key
    pub(crate) fn ptt_key_label(&self) -> String {
        ptt_key_display(self.ptt_key().name()).to_string()
    }

    /// Tab name: a manual name wins; otherwise the splits' directory names joined with -
    fn tab_title(&self, index: usize) -> String {
        let tab = &self.ws.tabs[index];
        if let Some(t) = tab.custom_title.as_ref().filter(|t| !t.is_empty()) {
            return t.clone();
        }
        let names: Vec<String> =
            tab.panes().iter().filter_map(|id| self.ws.panes.get(id)).map(|p| p.session.display_name()).collect();
        if names.is_empty() { "shell".into() } else { names.join("-") }
    }

    // MARK: Shortcuts

    fn handle_shortcuts(&mut self, ctx: &egui::Context) {
        use Action::*;
        if NewTab.consume(ctx) {
            self.new_tab(ctx);
        }
        if Close.consume(ctx) {
            self.close_active(ctx);
        }
        if SplitRight.consume(ctx) {
            self.split(ctx, Axis::Horizontal);
        }
        if SplitDown.consume(ctx) {
            self.split(ctx, Axis::Vertical);
        }
        if NextTab.consume(ctx) {
            self.ws.cycle_tab(1);
        }
        if PrevTab.consume(ctx) {
            self.ws.cycle_tab(-1);
        }
        for n in 1..=8u8 {
            if Tab(n).consume(ctx) {
                self.ws.select_tab(n as usize - 1);
            }
            if MoveToTab(n).consume(ctx) {
                self.move_to_tab(n as usize - 1);
            }
        }
        if LastTab.consume(ctx) {
            self.ws.select_tab(self.ws.tabs.len().saturating_sub(1));
        }
        for (action, dir) in [(FocusLeft, Dir::Left), (FocusRight, Dir::Right), (FocusUp, Dir::Up), (FocusDown, Dir::Down)] {
            if action.consume(ctx) {
                self.ws.focus_dir(dir);
            }
        }
        for (action, dir) in [(SwapLeft, Dir::Left), (SwapRight, Dir::Right), (SwapUp, Dir::Up), (SwapDown, Dir::Down)] {
            if action.consume(ctx) {
                self.ws.swap_active(dir);
            }
        }
        if MoveToNewTab.consume(ctx) {
            self.ws.move_active_to_new_tab();
        }
        if MoveToPrevTab.consume(ctx) {
            self.move_to_adjacent_tab(-1);
        }
        if MoveToNextTab.consume(ctx) {
            self.move_to_adjacent_tab(1);
        }
        if ToggleZoom.consume(ctx) {
            self.ws.toggle_zoom();
        }
        if EqualizeSplits.consume(ctx) {
            self.ws.equalize_active();
        }
        if FontBigger.consume(ctx) {
            self.font_size = (self.font_size + 1.0).min(FONT_MAX);
        }
        if FontSmaller.consume(ctx) {
            self.font_size = (self.font_size - 1.0).max(FONT_MIN);
        }
        if FontReset.consume(ctx) {
            self.font_size = self.config.font_size;
        }
        if ClearScreen.consume(ctx) {
            if let Some(s) = self.active_session() {
                s.clear_screen();
            }
        }
        // Before Find: egui ignores an extra Shift when matching, so ⌘F would also swallow ⇧⌘F
        if ToggleFiles.consume(ctx) {
            self.toggle_files();
        }
        if ToggleWatch.consume(ctx) {
            self.toggle_watch();
        }
        if Find.consume(ctx) {
            self.search_open = true;
            self.search_focus = true;
        }
        if SelectAll.consume(ctx) {
            if let Some(s) = self.active_session() {
                view::select_all(s);
            }
        }
        if ToggleRecording.consume(ctx) {
            let action = if self.pipeline.is_recording() { PttAction::StopRecording } else { PttAction::StartRecording };
            self.on_ptt(action);
        }
        if UndoVoice.consume(ctx) {
            if self.undo_voice() {
                self.set_status(t("已撤销上一次语音输入", "Undid the last voice input"), false);
            } else {
                self.set_status(t("没有可撤销的语音输入", "No voice input to undo"), true);
            }
        }
        if Loader.consume(ctx) {
            self.toggle_loader();
        }
        if Insights.consume(ctx) {
            self.toggle_insights(InsightsTab::Advice, false);
        }
        if Settings.consume(ctx) {
            self.show_settings = !self.show_settings;
        }
        if Help.consume(ctx) {
            self.show_help = !self.show_help;
        }
        if Sidebar.consume(ctx) {
            self.toggle_sidebar();
        }
    }

    /// Move the current pane to another tab; don't if that tab has the file preview open
    fn move_to_tab(&mut self, index: usize) {
        if index != self.ws.active_tab && !self.block_if_files(index) {
            self.ws.move_active_to_tab(index);
        }
    }

    fn move_to_adjacent_tab(&mut self, delta: isize) {
        let n = self.ws.tabs.len() as isize;
        if n >= 2 && !self.block_if_files((self.ws.active_tab as isize + delta).rem_euclid(n) as usize) {
            self.ws.move_active_adjacent(delta);
        }
    }

    // MARK: Per-frame background events

    fn pump(&mut self, ctx: &egui::Context) {
        let theme = self.config.theme();
        let mut clipboard = None;
        for pane in self.ws.panes.values_mut() {
            pane.session.pump_events(&theme, &mut clipboard);
        }
        if let Some(text) = clipboard {
            ctx.copy_text(text);
        }
        while self.pending_commands.front().is_some_and(|(at, _)| *at <= Instant::now()) {
            let (_, cmd) = self.pending_commands.pop_front().unwrap();
            if let Some(s) = self.active_session() {
                // Use \r (Return) rather than \n: TUIs like claude in raw mode recognize \r
                s.write(format!("{cmd}\r").into_bytes());
            }
        }
        if let Some((at, _)) = self.pending_commands.front() {
            ctx.request_repaint_after(at.saturating_duration_since(Instant::now()));
        }

        // Panes whose shell exited close automatically; quit when all are closed
        if !self.ws.retain(|p| !p.session.exited).is_empty() && self.ws.tabs.is_empty() {
            self.quit_confirmed = true;
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }

        // Recording level: sample about every 40ms to advance the status bar waveform
        if self.pipeline.is_recording() {
            let due = self.level_sampled.is_none_or(|t| t.elapsed() >= Duration::from_millis(40));
            if due {
                self.levels.push_back(self.pipeline.level());
                while self.levels.len() > chrome::WAVE_BARS {
                    self.levels.pop_front();
                }
                self.level_sampled = Some(Instant::now());
            }
        }

        // Global hotkey: press to start recording; on release, stop if held long enough, or if just tapped, keep recording until pressed again
        let mut hotkey_events = Vec::new();
        if let Some(h) = &self.global_hotkey {
            while let Ok(ev) = h.rx.try_recv() {
                hotkey_events.push(ev);
            }
        }
        for ev in hotkey_events {
            let hold = Duration::from_millis(self.config.voice.hold_ms);
            match ev {
                HotkeyEvent::Pressed => {
                    if self.pipeline.is_recording() {
                        self.global_hotkey_pressed = None;
                        self.on_ptt(PttAction::StopRecording);
                    } else if !self.pipeline.is_busy() {
                        self.global_hotkey_pressed = Some(Instant::now());
                        self.on_ptt(PttAction::StartRecording);
                    }
                }
                HotkeyEvent::Released => {
                    if let Some(at) = self.global_hotkey_pressed.take() {
                        if at.elapsed() >= hold && self.pipeline.is_recording() {
                            self.on_ptt(PttAction::StopRecording);
                        }
                    }
                }
            }
        }

        while let Ok(event) = self.pipeline.rx.try_recv() {
            match event {
                PipelineEvent::Stage(s) => self.set_status(s, false),
                PipelineEvent::Partial(text) => {
                    // After release the caption thread may still send one last round; accept it only during recording / recognition
                    if self.pipeline.is_recording() || self.pipeline.is_busy() {
                        self.caption = Some(text);
                    }
                }
                PipelineEvent::Insert(text) => {
                    self.pipeline.finished();
                    self.caption = None;
                    match self.voice_target {
                        // Focus was in a text box when recording started: hand the text to it as keyboard input events.
                        // pump runs before widgets are drawn, so it receives this frame's input events just in time; give focus back to it first
                        // (clicking the status bar capsule to stop recording makes the input box lose focus)
                        VoiceTarget::Field(id) => {
                            ctx.memory_mut(|m| m.request_focus(id));
                            ctx.input_mut(|i| i.events.push(egui::Event::Text(text.clone())));
                            self.last_voice_insert = None;
                        }
                        VoiceTarget::Terminal => {
                            if let Some(pane) = self.ws.active_pane() {
                                pane.session.type_text(&text);
                                self.last_voice_insert = Some(VoiceInsert {
                                    pane: self.ws.active_pane_id().unwrap_or_default(),
                                    chars: text.chars().count(),
                                    typed_seq: pane.input.typed_seq,
                                });
                            }
                        }
                    }
                    self.set_status(tr!("已上屏:{text}", "Inserted: {text}"), false);
                }
                PipelineEvent::Action(cmd) => {
                    self.pipeline.finished();
                    self.caption = None;
                    self.run_voice_command(ctx, cmd);
                }
                PipelineEvent::Nothing => {
                    self.pipeline.finished();
                    self.caption = None;
                    self.set_status(t("没听到声音", "Didn't hear anything"), false);
                }
                PipelineEvent::Error(e) => {
                    self.pipeline.finished();
                    self.caption = None;
                    self.set_status(e, true);
                }
            }
        }
    }

    fn on_ptt(&mut self, action: PttAction) {
        match action {
            PttAction::StartRecording => match self.pipeline.start(&self.config, self.hotwords()) {
                Ok(()) => {
                    // Focus is not in the terminal but in some text box (search, rename, settings): this utterance goes there
                    self.voice_target = match self.focused_widget {
                        Some(id) if !self.terminal_focused => VoiceTarget::Field(id),
                        _ => VoiceTarget::Terminal,
                    };
                    self.rec_started = Some(Instant::now());
                    self.levels = std::iter::repeat_n(0.0, chrome::WAVE_BARS).collect();
                    self.status = Status::default();
                    self.caption = None;
                }
                Err(e) => self.set_status(e, true),
            },
            PttAction::StopRecording => {
                self.pipeline.stop(&self.config);
            }
            _ => {}
        }
    }

    /// Execute a voice action command (through the same methods as the corresponding shortcut)
    fn run_voice_command(&mut self, ctx: &egui::Context, cmd: VoiceCommand) {
        match cmd {
            VoiceCommand::ClearScreen => {
                if let Some(s) = self.active_session() {
                    s.clear_screen();
                }
            }
            VoiceCommand::NewTab => self.new_tab(ctx),
            VoiceCommand::CloseActive => self.close_active(ctx),
            VoiceCommand::NextTab => self.ws.cycle_tab(1),
            VoiceCommand::PrevTab => self.ws.cycle_tab(-1),
            VoiceCommand::Tab(n) => {
                if n as usize > self.ws.tabs.len() {
                    self.set_status(tr!("只有 {} 个标签页", "There are only {} tabs", self.ws.tabs.len()), true);
                    return;
                }
                self.ws.select_tab(n as usize - 1);
            }
            VoiceCommand::LastTab => self.ws.select_tab(self.ws.tabs.len().saturating_sub(1)),
            VoiceCommand::SplitRight => self.split(ctx, Axis::Horizontal),
            VoiceCommand::SplitDown => self.split(ctx, Axis::Vertical),
            VoiceCommand::Find => {
                self.search_open = true;
                self.search_focus = true;
            }
            VoiceCommand::Insights => {
                if !self.show_insights {
                    self.toggle_insights(InsightsTab::Advice, false);
                }
            }
            VoiceCommand::UndoVoice => {
                if !self.undo_voice() {
                    self.set_status(t("没有可撤销的语音输入", "No voice input to undo"), true);
                    return;
                }
            }
        }
        self.set_status(tr!("已执行:{}", "Done: {}", cmd.label()), false);
    }

    /// Undo the last voice input: send the same number of backspaces to that pane. Only when that pane hasn't had keystrokes since and still exists,
    /// otherwise the backspaces would eat what you typed yourself. Each input can be undone only once
    fn undo_voice(&mut self) -> bool {
        let Some(rec) = self.last_voice_insert else { return false };
        let Some(pane) = self.ws.panes.get(&rec.pane) else {
            self.last_voice_insert = None;
            return false;
        };
        if pane.input.typed_seq != rec.typed_seq || rec.chars == 0 {
            self.last_voice_insert = None;
            return false;
        }
        // Voice text has no newlines, so one backspace per character works; wide characters also take one backspace each in zsh / readline
        pane.session.write(vec![0x7f; rec.chars]);
        self.last_voice_insert = None;
        true
    }

    /// Hot words for this recording: the manual list + file names and branch name in the active pane's directory
    fn hotwords(&self) -> Vec<String> {
        let cwd = self.active_session().and_then(|s| s.current_directory()).or_else(|| self.active_cwd());
        vg_core::hotwords::collect(cwd.as_deref(), &self.config.voice.hotwords, self.config.voice.hotwords_auto)
    }

    pub(crate) fn toggle_sidebar(&mut self) {
        self.settings.show_sidebar = !self.settings.show_sidebar;
        let _ = self.settings.save();
    }

    // MARK: 🧩 and favorite projects

    /// UI language switched: prebuilt, stored notices won't change by themselves, so clear or regenerate them
    pub(crate) fn relocalize(&mut self) {
        self.status = Status::default();
        self.library_notice = None;
        self.remote.relocalize();
        if self.show_loader {
            self.loader.open(self.active_cwd().as_deref(), &self.config.skill_library_dirs);
        }
    }

    /// Open / close the CLAUDE.md / AGENTS.md editor for the CLI running in the current pane
    pub(crate) fn toggle_agent_docs(&mut self) {
        self.show_agent_docs = !self.show_agent_docs;
        if self.show_agent_docs {
            let detected = self.active_session().and_then(|s| s.shared.foreground_agent());
            self.agent_docs.open(detected, self.active_cwd());
        }
    }

    fn agent_docs_window(&mut self, ctx: &egui::Context) {
        let mut open = self.show_agent_docs;
        let width = 680.0_f32.min(ctx.content_rect().width() - 48.0).max(360.0);
        let mut output = None;
        crate::kit::window("Agent 说明").anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0]).show(ctx, |ui| {
            ui.set_width(width);
            if crate::kit::window_header(
                ui,
                t("Agent 说明文件", "Agent instructions"),
                Some(t("查看、修改 CLAUDE.md / AGENTS.md,可存为模板或载入模板", "View and edit CLAUDE.md / AGENTS.md; save as a template or load one")),
            ) {
                open = false;
            }
            output = Some(self.agent_docs.show(ui));
        });
        self.show_agent_docs = open && !output.is_some_and(|o| o.close);
    }

    fn toggle_loader(&mut self) {
        self.show_loader = !self.show_loader;
        if self.show_loader {
            self.loader.open(self.active_cwd().as_deref(), &self.config.skill_library_dirs);
        }
    }

    /// Open / close usage insights. Always scans once on open; when `this_project` is true, filter by the current pane's project
    pub(crate) fn toggle_insights(&mut self, tab: InsightsTab, this_project: bool) {
        if self.show_insights && !this_project {
            self.show_insights = false;
            return;
        }
        let project = if this_project {
            self.active_session()
                .and_then(|s| s.shared.usage())
                .and_then(|u| self.claude_project(&u))
        } else {
            None
        };
        self.insights_panel.open(tab, project);
        self.show_insights = true;
        self.insights.scan_now();
    }

    /// The project for the usage meter: the ledger records claude's working directory, the one matching the transcript's folder
    fn claude_project(&self, usage: &vg_core::claude_usage::ContextUsage) -> Option<String> {
        let folder = usage.transcript.parent()?.file_name()?.to_string_lossy().into_owned();
        let snap = self.insights.snapshot();
        let found = snap.records.iter().rev().find(|r| {
            let dashed: String = r.project.chars().map(|c| if matches!(c, '/' | '\\' | ':') { '-' } else { c }).collect();
            dashed == folder || dashed.replace('.', "-") == folder
        });
        found.map(|r| r.project.clone()).or_else(|| self.active_cwd().map(|p| p.to_string_lossy().into_owned()))
    }

    fn insights_window(&mut self, ctx: &egui::Context) {
        let mut open = self.show_insights;
        let snap = self.insights.snapshot();
        let prices = vg_core::insights::PriceTable::with_overrides(&self.settings.insights_prices);
        let muted = self.settings.insights_muted_rules.clone();
        let now = vg_core::insights::time::now_ms();
        let tz = crate::insights_panel::tz_offset_ms();
        // Narrow along with the app window when it's narrower than the panel
        let width = crate::insights_panel::PANEL_W.min(ctx.content_rect().width() - 48.0).max(360.0);
        let mut output = None;
        crate::kit::window("用量洞察").anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0]).show(ctx, |ui| {
            ui.set_width(width);
            let subtitle = match snap.last_scan_ms {
                Some(_) => t(
                    "Claude Code 的本地记录 · 只读本机,不调 API · 费用按官方单价折算,仅供比较",
                    "Claude Code's local logs · read on this computer only, no API calls · costs use list prices, for comparison only",
                ),
                None => t("Claude Code 的本地记录 · 只读本机,不调 API", "Claude Code's local logs · read on this computer only, no API calls"),
            };
            if crate::kit::window_header(ui, t("用量洞察", "Usage insights"), Some(subtitle)) {
                open = false;
            }
            output = Some(self.insights_panel.show(ui, &snap, &prices, &muted, now, tz));
        });
        self.show_insights = open;
        let Some(out) = output else { return };
        if out.close {
            self.show_insights = false;
        }
        if out.refresh {
            self.insights.scan_now();
        }
        if let Some(rule) = out.mute {
            self.settings.insights_muted_rules.insert(rule.as_str().to_string());
            let _ = self.settings.save();
        }
        if let Some(cmd) = out.type_command {
            // Only type it in without Enter; you decide whether to run it
            if let Some(s) = self.active_session() {
                s.type_text(cmd);
            }
            self.show_insights = false;
            self.set_status(tr!("已敲入 {cmd},回车执行", "Typed {cmd}. Press Return to run it"), false);
        }
        if out.open_loader {
            self.show_insights = false;
            if !self.show_loader {
                self.toggle_loader();
            }
        }
    }

    fn loader_window(&mut self, ctx: &egui::Context) {
        let mut open = self.show_loader;
        let cwd = self.active_cwd();
        let dirs = self.config.skill_library_dirs.clone();
        let mut collapsed = self.settings.loader_groups_collapsed.clone();
        let mut output = None;
        crate::kit::window("加载器").anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0]).show(ctx, |ui| {
            ui.set_width(420.0);
            if crate::kit::window_header(
                ui,
                t("加载器", "Loader"),
                Some(t("把技能、Agent、插件、MCP 加载进当前目录", "Load skills, agents, plugins and MCP servers into the current directory")),
            ) {
                open = false;
            }
            output = Some(self.loader.show(ui, cwd.as_deref(), &dirs, &mut collapsed));
        });
        self.show_loader = open;
        let Some(out) = output else { return };
        if out.collapsed_changed {
            self.settings.loader_groups_collapsed = collapsed;
            let _ = self.settings.save();
        }
        if out.close {
            self.show_loader = false;
        }
        if out.open_settings {
            self.show_settings = true;
            crate::settings_ui::select_tab(ctx, crate::settings_ui::Tab::Loader);
        }
        if !out.add_folders.is_empty() {
            let mut all = dirs;
            all.extend(out.add_folders.iter().cloned());
            self.library_notice = crate::widgets::duplicate_notice(&out.add_folders, &all);
            self.settings.skill_library_dirs = Some(all);
            self.reload_config(ctx);
            self.loader.open(cwd.as_deref(), &self.config.skill_library_dirs);
        }
        let now = Instant::now();
        for (i, cmd) in out.reloads.into_iter().enumerate() {
            self.pending_commands.push_back((now + Duration::from_secs(2 * i as u64), cmd.to_string()));
        }
    }

    // MARK: Terminal area

    fn terminals(&mut self, ui: &mut egui::Ui) {
        let mut area = ui.available_rect_before_wrap();
        // File preview open: the two left columns belong to it, the terminal moves to the far right
        if let Some(pane) = self.files_pane() {
            area = self.files_layout(ui, area, pane);
        } else if let Some(pane) = self.watch_pane() {
            area = self.watch_layout(ui, area, pane);
        } else {
            self.jwatch.wants_keyboard = false;
        }
        let Some(tab) = self.ws.active_tab() else { return };
        let frames = tab.visible_frames(area, SPLIT_GAP);
        let (active, split, zoomed) = (tab.active, tab.is_split(), tab.is_zoomed());
        let window_focused = ui.input(|i| i.focused);
        self.monitor.window_focused.store(window_focused, Ordering::Relaxed);
        let theme = self.config.theme();
        let p = style::palette(ui.ctx());
        // Keyboard focus goes to the terminal unless the search box, rename box or "New project" popup is in use
        let terminal_owns_keyboard = !self.search_open
            && self.renaming.is_none()
            && self.new_project.is_none()
            && self.add_project.is_none()
            && self.open_dir_confirm.is_none()
            && !self.jwatch.wants_keyboard
            && self.jwatch.adding.is_none();

        let ptt_key = self.ptt_key();
        let mut clicked = None;
        let mut actions = vec![];
        let mut any_focused = false;
        for (id, rect) in frames {
            let Some(pane) = self.ws.panes.get_mut(&id) else { continue };
            let is_active = id == active;
            let opts = ViewOptions {
                theme: &theme,
                font_size: self.font_size,
                hold: Duration::from_millis(self.config.voice.hold_ms),
                ptt_enabled: self.config.voice.engine != VoiceEngineKind::Off && !self.pipeline.is_busy(),
                ptt_key,
                grab_focus: is_active && terminal_owns_keyboard,
            };
            // Background fills the whole pane, text is inset a bit: text right against the edge is hard to read
            ui.painter().rect_filled(rect, 0.0, p.term);
            let inner = rect.shrink2(style::TERM_PAD);
            let mut child = ui.new_child(egui::UiBuilder::new().max_rect(inner).id_salt(("pane", id)));
            let out = view::show(&mut child, &mut pane.session, &mut pane.input, &opts);
            if out.clicked {
                clicked = Some(id);
            }
            if let Some(url) = out.open_url {
                terminal::links::open(&url);
            }
            any_focused |= out.focused;
            actions.extend(out.actions);
            // With splits, dim the other panes one notch so you can see where voice and input will go
            if split && !is_active {
                ui.painter().rect_filled(rect, 0.0, style::alpha(p.chrome, 0.42));
            }
            // The pane you're looking at (with splits, the one holding focus): a full second of looking counts as seen; the yellow/green blink turns steady green, after that only the red fan spins, no blinking.
            // Once the window goes to the background it's exactly the one most worth reporting, so it advances as usual
            pane.session.shared.neutral.store(window_focused && is_active, Ordering::Relaxed);
        }
        if zoomed {
            zoom_badge(ui, area, &p);
        } else {
            self.split_dividers(ui, area, &p);
        }
        ui.allocate_rect(ui.available_rect_before_wrap(), egui::Sense::hover());
        self.terminal_focused = any_focused;
        if let Some(id) = clicked {
            self.ws.focus_pane(id);
        }
        for action in actions {
            self.on_ptt(action);
        }
    }
}

impl CompassOneApp {
    /// Divider: on hover, show the resize cursor and highlight; drag to change the ratio of the two sides; double-click to reset this row to equal sizes.
    /// Registered after the panes, and the hit area falls only within the panes' padding, so it doesn't conflict with terminal clicks / drag-selection
    fn split_dividers(&mut self, ui: &mut egui::Ui, area: egui::Rect, p: &style::Palette) {
        use crate::split::Axis;
        let ti = self.ws.active_tab;
        let Some(tab) = self.ws.tabs.get_mut(ti) else { return };
        for d in tab.root.dividers(area, SPLIT_GAP) {
            let (hit, cursor) = match d.axis {
                Axis::Horizontal => (d.rect.expand2(egui::vec2(DIVIDER_HIT, 0.0)), egui::CursorIcon::ResizeHorizontal),
                Axis::Vertical => (d.rect.expand2(egui::vec2(0.0, DIVIDER_HIT)), egui::CursorIcon::ResizeVertical),
            };
            let id = ui.id().with(("split-divider", ti, &d.path, d.index));
            let resp = ui.interact(hit, id, egui::Sense::click_and_drag());
            if resp.hovered() || resp.dragged() {
                ui.ctx().set_cursor_icon(cursor);
                let line = match d.axis {
                    Axis::Horizontal => d.rect.expand2(egui::vec2(1.0, 0.0)),
                    Axis::Vertical => d.rect.expand2(egui::vec2(0.0, 1.0)),
                };
                ui.painter().rect_filled(line, 0.0, style::alpha(p.accent, 0.7));
            }
            if resp.double_clicked() {
                tab.root.equalize_at(&d.path);
            } else if resp.dragged() {
                if let Some(pos) = resp.interact_pointer_pos() {
                    let along = match d.axis {
                        Axis::Horizontal => pos.x,
                        Axis::Vertical => pos.y,
                    };
                    tab.root.drag_divider(&d, along, SPLIT_GAP);
                }
            }
        }
    }
}

/// Zoomed: a small badge at the bottom right, reminding you the other splits are only hidden and how to restore
fn zoom_badge(ui: &egui::Ui, area: egui::Rect, p: &style::Palette) {
    let text = tr!("已放大 · {} 还原", "Zoomed · {} to restore", Action::ToggleZoom.label());
    let galley = ui.painter().layout_no_wrap(text, style::small(), p.text2);
    let size = galley.size() + egui::vec2(16.0, 6.0);
    let rect = egui::Rect::from_min_size(area.max - size - egui::vec2(8.0, 6.0), size);
    ui.painter().rect_filled(rect, size.y / 2.0, style::alpha(p.chrome, 0.9));
    ui.painter().galley(rect.center() - galley.size() / 2.0, galley, p.text2);
}

impl eframe::App for CompassOneApp {
    /// On quit, write the lines remaining on each pane's screen into the log (done when the pane drops) and hang up the shells; then release the whisper model
    fn on_exit(&mut self) {
        self.remote.stop();
        self.ws.panes.clear();
        vg_voice::shutdown();
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();

        #[cfg(target_os = "macos")]
        if !self.quit_menu_patched {
            self.quit_menu_patched = crate::macos::redirect_quit_to_close();
        }

        // Confirm before closing the window: it hangs up all shells (on macOS ⌘Q comes through here too, see macos.rs)
        if ctx.input(|i| i.viewport().close_requested()) && !self.quit_confirmed {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.confirm_quit = true;
        }

        // Record who holds focus before any widget changes it: decides at recording start whether the result goes to the terminal or a text box
        self.focused_widget = ctx.memory(|m| m.focused());
        self.handle_shortcuts(&ctx);
        self.pump(&ctx);
        self.pump_remote();
        self.prune_files();
        self.watch_tick(&ctx);
        // Panes outside the current tab: not what you're looking at, so advance their status lights as usual
        let visible: Vec<_> = self.ws.active_tab().map(|t| t.panes()).unwrap_or_default();
        for (id, pane) in &self.ws.panes {
            if !visible.contains(id) {
                pane.session.shared.neutral.store(false, Ordering::Relaxed);
            }
        }

        if let Some(s) = self.active_session() {
            ctx.send_viewport_cmd(egui::ViewportCommand::Title(format!("{} — CompassOne", s.title)));
        }

        let p = style::palette(&ctx);
        // Tab bar and pane list are mutually exclusive: the list already has every tab (plus splits), so keeping the top row would say the same thing twice
        if !self.settings.show_sidebar {
            egui::Panel::top("tabs")
                .exact_size(style::BAR_H)
                .frame(egui::Frame::NONE.fill(p.chrome).inner_margin(egui::Margin { left: 8, right: 8, top: 6, bottom: 0 }))
                .show(ui, |ui| self.tab_bar(ui));
        }
        egui::Panel::bottom("status")
            .exact_size(style::STATUS_H)
            .frame(egui::Frame::NONE.fill(p.chrome).inner_margin(egui::Margin::symmetric(8, 0)))
            .show(ui, |ui| self.status_bar(ui));
        if self.settings.show_sidebar {
            egui::Panel::left("panes")
                .exact_size(style::SIDEBAR_W)
                .frame(egui::Frame::NONE.fill(p.chrome).inner_margin(egui::Margin { left: 8, right: 6, top: 6, bottom: 6 }))
                .show(ui, |ui| self.sidebar(ui));
        }

        // Background is the divider color: gaps between splits show through as a thin line
        let central = egui::CentralPanel::default()
            .frame(egui::Frame::NONE.fill(p.border))
            .show(ui, |ui| self.terminals(ui));
        if self.search_open {
            self.search_box(&ctx, central.response.rect);
        }

        if self.show_settings {
            self.settings_window(&ctx);
        }
        if self.show_loader {
            self.loader_window(&ctx);
        }
        if self.show_agent_docs {
            self.agent_docs_window(&ctx);
        }
        if self.jwatch.adding.is_some() {
            self.watch_add_window(&ctx);
        }
        if self.show_insights {
            self.insights_window(&ctx);
        }
        if self.show_help {
            self.help_window(&ctx);
        }
        if self.show_remote {
            self.remote_window(&ctx);
        }
        if self.confirm_quit {
            self.quit_dialog(&ctx);
        }
        if self.open_dir_confirm.is_some() {
            self.open_dir_dialog(&ctx);
        }
        if self.new_project.is_some() {
            self.new_project_dialog(&ctx);
        }
        if self.add_project.is_some() {
            self.add_project_dialog(&ctx);
        }
        self.finish_model_download(&ctx);
        if self.show_model_dialog {
            self.model_dialog(&ctx);
        }

        // egui-winit places the IME candidate window by `rect` (the whole text box), not `cursor_rect`. For multi-line boxes
        // (e.g. the CLAUDE.md editor) that puts the candidates at the box's edge instead of at the caret; point both at the caret.
        ctx.output_mut(|o| {
            if let Some(ime) = &mut o.ime {
                ime.rect = ime.cursor_rect;
            }
        });
    }
}

#[path = "chrome.rs"]
mod chrome;

#[path = "remote_ui.rs"]
mod remote_ui;

#[path = "files.rs"]
mod files;

#[path = "json_watch_panel.rs"]
mod json_watch_panel;

#[cfg(test)]
#[path = "shots.rs"]
mod shots;

/// What to do once the user confirms opening a folder that another tab already has open
pub(crate) enum OpenAction {
    /// "New project": create (or reuse) `root/name`, add it to Projects, open it in a new tab running `agent`
    NewProject { root: PathBuf, name: String, agent: vg_core::settings::ProjectAgent },
    /// Favourite project: `cd <dir> && <its agent>` in the current pane
    Favorite,
}

pub(crate) struct PendingOpen {
    pub dir: PathBuf,
    pub action: OpenAction,
    /// Tabs that already have the folder open (indexes at the time of asking)
    pub tabs: Vec<usize>,
}
