//! A terminal session = one PTY + one shell + one alacritty terminal state machine.
//! PTY reads/writes run on alacritty's own IO thread; the UI thread only locks briefly to read the grid while drawing.
//! "Check every so often" work such as status lights, session history, and claude usage lives in [`PaneShared`] and is driven by a background monitor thread
//! (see `monitor.rs`), so the alert sound still plays when the window is in the background and not repainting.

use std::borrow::Cow;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use alacritty_terminal::event::{Event, EventListener, WindowSize};
use alacritty_terminal::event_loop::{EventLoop, EventLoopSender, Msg};
use alacritty_terminal::grid::{Dimensions, Scroll};
use alacritty_terminal::index::Line;
use alacritty_terminal::sync::FairMutex;
use alacritty_terminal::term::test::TermSize;
use alacritty_terminal::term::{Config as TermConfig, Term, TermMode};
use alacritty_terminal::tty;
use alacritty_terminal::vte::ansi::Rgb as AnsiRgb;

use vg_core::background::Background;
use vg_core::claude_usage::{ContextUsage, UsageWatcher};
use vg_core::status::{LastCommand, Observation, ShellMarkTracker, StateFile, SEEN_AFTER};
use vg_core::settings::HISTORY_SAVE_RANGE;
use vg_core::{paths, shell, SessionStatus, Settings, StatusMachine, Theme};

use super::history::{line_text, SessionLogger};
use super::proc::{self, PtyProbe};

/// Atomic signals written by the PTY IO thread and read by the monitor thread (lock-free; values are idempotent, races are harmless)
pub struct Signals {
    epoch: Instant,
    last_output_ms: AtomicU64,
    output_seq: AtomicU64,
    /// When keys / text were last written to the PTY (ms since epoch, +1 so that 0 means never written)
    last_input_ms: AtomicU64,
    bell: AtomicBool,
}

impl Signals {
    fn new() -> Signals {
        Signals {
            epoch: Instant::now(),
            last_output_ms: AtomicU64::new(0),
            output_seq: AtomicU64::new(0),
            last_input_ms: AtomicU64::new(0),
            bell: AtomicBool::new(false),
        }
    }

    fn note_output(&self) {
        let ms = self.epoch.elapsed().as_millis() as u64;
        self.last_output_ms.store(ms, Ordering::Relaxed);
        self.output_seq.fetch_add(1, Ordering::Relaxed);
    }

    fn note_input(&self) {
        let ms = self.epoch.elapsed().as_millis() as u64;
        self.last_input_ms.store(ms + 1, Ordering::Relaxed);
    }
}

/// Forwards terminal events back to the UI thread and wakes egui to repaint
#[derive(Clone)]
pub struct EventProxy {
    tx: Sender<Event>,
    ctx: egui::Context,
    signals: Arc<Signals>,
}

impl EventListener for EventProxy {
    fn send_event(&self, event: Event) {
        match event {
            // Sent once per batch of PTY output read
            Event::Wakeup => self.signals.note_output(),
            Event::Bell => self.signals.bell.store(true, Ordering::Relaxed),
            other => {
                let _ = self.tx.send(other);
            }
        }
        self.ctx.request_repaint();
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GridSize {
    pub cols: u16,
    pub rows: u16,
    pub cell_w: u16,
    pub cell_h: u16,
}

impl GridSize {
    fn window_size(self) -> WindowSize {
        WindowSize {
            num_cols: self.cols,
            num_lines: self.rows,
            cell_width: self.cell_w,
            cell_height: self.cell_h,
        }
    }
}

#[derive(Default)]
struct StatusState {
    machine: StatusMachine,
    marks: ShellMarkTracker,
    seen_output_seq: u64,
    /// The most recent command and its exit code reported by shell integration
    last_command: Option<LastCommand>,
    /// Since when you've been watching this pane (`neutral` continuously true); counts as seen after [`SEEN_AFTER`]
    watched_since: Option<Instant>,
}

/// How long the state machine must be quiet before it counts as done
const SILENCE: Duration = Duration::from_secs(2);
/// claude usage is read every 4 ticks (about 2 seconds). The session history write interval is set in settings (`history_every`)
const USAGE_EVERY: u64 = 4;
/// Background commands an agent left running are looked for every 4 ticks (about 2 seconds)
const BACKGROUND_EVERY: u64 = 4;

/// Background commands of the pane's agent (see `vg_core::background`)
#[derive(Default)]
struct BackgroundState {
    shown: Background,
    /// Tool shells seen by the previous scan. A shell counts only once two scans in a row have seen it, so a hook or
    /// a foreground call that is just finishing doesn't flash the badge
    last_pids: Vec<u32>,
}

/// Write interval in seconds from settings -> monitor thread ticks (0.5 s per tick)
fn history_ticks(seconds: u32) -> u64 {
    u64::from(seconds.clamp(*HISTORY_SAVE_RANGE.start(), *HISTORY_SAVE_RANGE.end())) * 2
}

/// The part of a pane shared between the UI thread and the monitor thread
pub struct PaneShared {
    pub term: Arc<FairMutex<Term<EventProxy>>>,
    signals: Arc<Signals>,
    status: Mutex<StatusState>,
    usage_watcher: Mutex<UsageWatcher>,
    usage: Mutex<Option<ContextUsage>>,
    background: Mutex<BackgroundState>,
    logger: Mutex<Option<SessionLogger>>,
    cwd: Mutex<Option<PathBuf>>,
    probe: Option<PtyProbe>,
    shell_pid: Option<u32>,
    state_file: PathBuf,
    scrollback: AtomicUsize,
    /// Write session history to disk every this many ticks
    history_every: AtomicU64,
    /// Set by the UI: this is the pane you're watching (window in front, pane has focus). Counts as seen after [`SEEN_AFTER`]:
    /// busy still spins the red fan, but no blinking or sound; your own light shouldn't nag you
    pub neutral: AtomicBool,
    /// Screenshot / demo tests: pin the status light to this state regardless of what the monitor sees
    #[cfg(test)]
    pub forced_status: Mutex<Option<SessionStatus>>,
}

/// Result of one monitor tick
#[derive(Default)]
pub struct TickResult {
    pub changed: bool,
    pub chime: bool,
    /// This tick the light switched to a "worth going to look" state (yellow-green / yellow-red alternating), with status and pane name, for system notifications
    pub attention: Option<(SessionStatus, String)>,
}

impl PaneShared {
    pub fn status(&self) -> SessionStatus {
        #[cfg(test)]
        if let Some(s) = *self.forced_status.lock().unwrap() {
            return s;
        }
        self.status.lock().unwrap().machine.status
    }

    /// Commands the pane's agent left running in the background (Claude Code / Copilot shells, Codex background terminals).
    /// Empty while the light is the red fan: the agent is working anyway, and its foreground tool calls look the same
    pub fn background(&self) -> Background {
        if self.status() == SessionStatus::Busy {
            return Background::default();
        }
        self.background.lock().unwrap().shown.clone()
    }

    pub fn usage(&self) -> Option<ContextUsage> {
        self.usage.lock().unwrap().clone()
    }

    pub fn cwd(&self) -> Option<PathBuf> {
        self.cwd.lock().unwrap().clone()
    }

    /// The shell is sitting at a prompt (only known with zsh integration); click-to-move-cursor only happens then
    pub fn at_prompt(&self) -> bool {
        self.status.lock().unwrap().machine.at_prompt()
    }

    /// Which coding agent (claude / codex) is running in the foreground, and its working directory.
    /// First by the foreground process's executable path; an npm install runs as node, so then fall back to the command line
    /// typed at the shell (zsh integration), as long as that command is still running
    pub fn foreground_agent(&self) -> Option<(vg_core::agent_docs::Agent, Option<PathBuf>)> {
        use vg_core::agent_docs::Agent;
        let pid = self.probe.as_ref().and_then(PtyProbe::foreground_pid).filter(|pid| Some(*pid) != self.shell_pid);
        let pid_cwd = pid.and_then(proc::process_cwd);
        if let Some(agent) = pid.and_then(proc::executable_path).and_then(|exe| Agent::detect(&exe.to_string_lossy())) {
            return Some((agent, pid_cwd.or_else(|| self.cwd())));
        }
        let st = self.status.lock().unwrap();
        let cmd = st.last_command.as_ref().filter(|c| c.exit_code.is_none() && st.machine.is_command_running())?;
        Agent::detect(&cmd.text).map(|agent| (agent, pid_cwd.or_else(|| self.cwd())))
    }

    /// Called by the monitor thread every 0.5 seconds
    pub fn tick(&self, n: u64) -> TickResult {
        let mut result = TickResult::default();
        {
            let mut guard = self.status.lock().unwrap();
            let st = &mut *guard;
            let file = std::fs::read_to_string(&self.state_file).ok().and_then(|s| StateFile::parse(&s));
            if let Some(file) = file {
                st.marks.apply(file.mark, &mut st.machine);
                LastCommand::absorb(&mut st.last_command, &file);
            }
            // Record keys before output: echoes within the same tick must be recognizable
            let input_ms = self.signals.last_input_ms.load(Ordering::Relaxed);
            if input_ms > 0 {
                st.machine.note_input(self.signals.epoch + Duration::from_millis(input_ms - 1));
            }
            let seq = self.signals.output_seq.load(Ordering::Relaxed);
            if seq != st.seen_output_seq {
                st.seen_output_seq = seq;
                let ms = self.signals.last_output_ms.load(Ordering::Relaxed);
                st.machine.note_output(self.signals.epoch + Duration::from_millis(ms));
            }
            if self.signals.bell.swap(false, Ordering::Relaxed) {
                st.machine.note_bell();
            }
            let interactive_app = self.probe.as_ref().and_then(PtyProbe::is_raw_mode) == Some(true);
            // Only read the screen to check for a question while a command is still running (every 0.5 s, a dozen lines, very cheap)
            let prompt_visible = st.machine.is_command_running() && self.screen_looks_like_prompt();
            let now = Instant::now();
            let obs = Observation { now, interactive_app, prompt_visible };
            let watched = self.neutral.load(Ordering::Relaxed);
            st.watched_since = if watched { Some(st.watched_since.unwrap_or(now)) } else { None };
            let seen = st.watched_since.is_some_and(|t| now.duration_since(t) >= SEEN_AFTER);
            if seen {
                result.changed = st.machine.refresh_watched(obs, SILENCE);
            } else {
                let old = st.machine.status;
                let (changed, chime) = st.machine.refresh(obs, SILENCE);
                let new = st.machine.status;
                // A pane you just switched to and haven't watched for a full second still advances, but you're already here: no sound, no notification
                let chime = chime && !watched;
                // System notification: done (the kind that plays a sound) or just started waiting for input. Waiting for input is silent, but still worth a notification when the window is in the background
                let notify = !watched && (chime || (new == SessionStatus::Waiting && old != SessionStatus::Waiting));
                let attention = notify.then(|| (new, self.folder_name()));
                result = TickResult { changed, chime, attention };
            }
        }

        // Current directory: ask the OS, don't rely on shell integration. If unavailable, keep the last value so the tab name doesn't flicker back
        if let Some(dir) = self.shell_pid.and_then(proc::process_cwd) {
            let mut cwd = self.cwd.lock().unwrap();
            if cwd.as_ref() != Some(&dir) {
                if let Some(logger) = self.logger.lock().unwrap().as_mut() {
                    logger.current_directory = Some(dir.clone());
                }
                *cwd = Some(dir);
                result.changed = true;
            }
        }

        if n.is_multiple_of(BACKGROUND_EVERY) && self.refresh_background() {
            result.changed = true;
        }

        if n.is_multiple_of(self.history_every.load(Ordering::Relaxed).max(1)) {
            self.flush_history(false);
        }
        if n.is_multiple_of(USAGE_EVERY) {
            let dir = self.probe.as_ref().and_then(PtyProbe::claude_working_directory);
            let next = self.usage_watcher.lock().unwrap().refresh(dir.as_deref());
            let mut usage = self.usage.lock().unwrap();
            if *usage != next {
                *usage = next;
                result.changed = true;
            }
        }
        result
    }

    /// Look for the agent's background commands; true when what's shown changed
    fn refresh_background(&self) -> bool {
        let fg = self.probe.as_ref().and_then(PtyProbe::foreground_pid).filter(|pid| Some(*pid) != self.shell_pid);
        let (shells, unnamed) = match fg {
            Some(pid) => {
                let shells = vg_core::background::tool_shells(pid, &proc::descendants(pid, vg_core::background::MAX_DEPTH));
                // Codex runs its commands in a shared daemon: only its footer tells. Only full-screen programs have one
                let raw = self.probe.as_ref().and_then(PtyProbe::is_raw_mode) == Some(true);
                let codex = if raw { vg_core::background::codex_background_terminals(&self.screen_bottom(8)).unwrap_or(0) } else { 0 };
                (shells, codex)
            }
            None => (Vec::new(), 0),
        };
        let mut bg = self.background.lock().unwrap();
        let commands = shells.iter().filter(|(pid, _)| bg.last_pids.contains(pid)).map(|(_, cmd)| cmd.clone()).collect();
        bg.last_pids = shells.iter().map(|(pid, _)| *pid).collect();
        let next = Background { commands, unnamed };
        let changed = bg.shown != next;
        bg.shown = next;
        changed
    }

    /// The last `n` lines of the screen
    fn screen_bottom(&self, n: usize) -> Vec<String> {
        let term = self.term.lock();
        let rows = term.grid().screen_lines();
        (rows.saturating_sub(n)..rows).map(|i| line_text(&term, Line(i as i32))).collect()
    }

    /// Folder name of the pane's directory (~ for home), used in notifications
    fn folder_name(&self) -> String {
        match self.cwd() {
            Some(dir) if dir == paths::home_dir() => "~".into(),
            Some(dir) => dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "/".into()),
            None => vg_core::i18n::t("终端", "Terminal").into(),
        }
    }

    /// Whether the last few lines of the screen look like a prompt waiting for an answer (permission confirmation, y/n, password)
    fn screen_looks_like_prompt(&self) -> bool {
        let term = self.term.lock();
        let rows = term.grid().screen_lines();
        let cursor_row = term.grid().cursor.point.line.0.max(0) as usize;
        // Look at a dozen lines up from the cursor line: questions are always near the cursor, and the screen below it is empty
        let end = (cursor_row + 1).min(rows);
        let start = end.saturating_sub(12);
        let lines: Vec<String> = (start..end).map(|i| line_text(&term, Line(i as i32))).collect();
        vg_core::status::looks_like_prompt(&lines)
    }

    fn flush_history(&self, finish: bool) {
        let mut logger = self.logger.lock().unwrap();
        if let Some(logger) = logger.as_mut() {
            let term = self.term.lock();
            let limit = self.scrollback.load(Ordering::Relaxed);
            if finish {
                logger.finish(&term, limit);
            } else {
                logger.flush(&term, limit);
            }
        }
    }
}

/// A pane's input handle: write bytes to the PTY, read the current screen. Can be cloned to other threads (the Remote server threads),
/// so input from the web page or the client still gets written even when the Mac isn't repainting (locked screen, minimized window)
#[derive(Clone)]
pub struct PaneHandle {
    pub shared: Arc<PaneShared>,
    sender: EventLoopSender,
}

impl PaneHandle {
    pub fn write(&self, bytes: impl Into<Cow<'static, [u8]>>) {
        self.shared.signals.note_input();
        let _ = self.sender.send(Msg::Input(bytes.into()));
    }

    pub fn type_text(&self, text: &str) {
        self.shared.term.lock().scroll_display(Scroll::Bottom);
        self.write(text.as_bytes().to_vec());
    }

    pub fn paste(&self, text: &str) {
        let mode = {
            let mut term = self.shared.term.lock();
            term.scroll_display(Scroll::Bottom);
            *term.mode()
        };
        if mode.contains(TermMode::BRACKETED_PASTE) {
            // Strip the end marker from the content so pasted content can't "escape" bracketed paste mode and execute directly
            let clean = text.replace("\x1b[201~", "");
            self.write(format!("\x1b[200~{clean}\x1b[201~").into_bytes());
        } else {
            self.write(text.replace("\r\n", "\r").replace('\n', "\r").into_bytes());
        }
    }

    /// This pane's state file; with an executor device the App writes `<it>.link-<agent>` next to it (see `vg_core::shell`)
    pub fn state_file(&self) -> &std::path::Path {
        &self.shared.state_file
    }

    /// Screen for the Remote mirror (live bottom, not the scrolled view)
    pub fn link_screen(&self, theme: &Theme, title: &str) -> vg_link::proto::Screen {
        super::view::link_screen(&self.shared.term.lock(), theme, title)
    }

    #[cfg(test)]
    pub fn screen_tail(&self, max_lines: usize) -> String {
        let term = self.shared.term.lock();
        let rows = term.grid().screen_lines();
        let mut lines: Vec<String> = (0..rows).map(|i| line_text(&term, Line(i as i32))).collect();
        while lines.last().is_some_and(|l| l.is_empty()) {
            lines.pop();
        }
        let start = lines.len().saturating_sub(max_lines);
        lines[start..].join("\n")
    }
}

pub struct TerminalSession {
    pub shared: Arc<PaneShared>,
    pub term: Arc<FairMutex<Term<EventProxy>>>,
    io: PaneHandle,
    events: Receiver<Event>,
    pub title: String,
    pub exited: bool,
    size: GridSize,
}

impl TerminalSession {
    /// `cwd`: the shell's starting directory. When splitting, pass the original pane's directory so the new pane keeps working in the same place;
    /// None, or a directory that no longer exists, falls back to the home directory.
    pub fn spawn(
        ctx: &egui::Context,
        size: GridSize,
        scrollback: usize,
        settings: &Settings,
        id: u64,
        cwd: Option<PathBuf>,
        link_sock: Option<&Path>,
    ) -> anyhow::Result<TerminalSession> {
        let cwd = cwd.filter(|d| d.is_dir()).unwrap_or_else(paths::home_dir);
        let (tx, events) = mpsc::channel();
        let signals = Arc::new(Signals::new());
        let proxy = EventProxy { tx, ctx: ctx.clone(), signals: signals.clone() };

        let config = TermConfig { scrolling_history: scrollback, ..TermConfig::default() };
        let term = Term::new(config, &TermSize::new(size.cols as usize, size.rows as usize), proxy.clone());
        let term = Arc::new(FairMutex::new(term));

        // State files are keyed by App process + pane number; clear any leftovers first
        let state_file = paths::run_dir().join(format!("{}-{id}.state", std::process::id()));
        let _ = std::fs::create_dir_all(paths::run_dir());
        let _ = std::fs::remove_file(&state_file);

        let program = shell::default_shell();
        let options = tty::Options {
            shell: Some(tty::Shell::new(program.clone(), login_args(&program))),
            working_directory: Some(cwd.clone()),
            env: shell::shell_environment(&program, settings, &state_file)
                .into_iter()
                .chain(crate::link::pane_environment(id, link_sock))
                .collect(),
            ..tty::Options::default()
        };
        let pty = tty::new(&options, size.window_size(), id)?;
        #[cfg(unix)]
        let (shell_pid, probe) = (Some(pty.child().id()), PtyProbe::new(pty.file()));
        #[cfg(not(unix))]
        let (shell_pid, probe) = (None, None);

        let event_loop = EventLoop::new(term.clone(), proxy, pty, false, false)?;
        let sender = event_loop.channel();
        event_loop.spawn();

        let shared = Arc::new(PaneShared {
            term: term.clone(),
            signals,
            status: Mutex::new(StatusState::default()),
            usage_watcher: Mutex::new(UsageWatcher::default()),
            usage: Mutex::new(None),
            background: Mutex::default(),
            logger: Mutex::new(settings.save_history.then(|| SessionLogger::new(paths::history_dir()))),
            cwd: Mutex::new(Some(cwd)),
            probe,
            shell_pid,
            state_file,
            scrollback: AtomicUsize::new(scrollback),
            history_every: AtomicU64::new(history_ticks(settings.history_save_seconds)),
            neutral: AtomicBool::new(false),
            #[cfg(test)]
            forced_status: Mutex::new(None),
        });

        Ok(TerminalSession {
            io: PaneHandle { shared: shared.clone(), sender },
            shared,
            term,
            events,
            title: short_name(&program),
            exited: false,
            size,
        })
    }

    pub fn write(&self, bytes: impl Into<Cow<'static, [u8]>>) {
        self.io.write(bytes);
    }

    /// Only types text at the cursor, without Enter (the sole entry point for voice input; execution is always triggered by the user pressing Enter)
    pub fn type_text(&self, text: &str) {
        self.io.type_text(text);
    }

    /// Write as a paste: wrap it if the program has bracketed paste on (newlines in the content won't execute line by line), otherwise convert newlines to carriage returns
    pub fn paste(&self, text: &str) {
        self.io.paste(text);
    }

    /// A handle that can write and read the screen from other threads (used by the Remote server threads)
    pub fn handle(&self) -> PaneHandle {
        self.io.clone()
    }

    /// Change how many history lines this pane keeps, effective immediately (shrinking drops the oldest lines right away)
    pub fn set_scrollback(&self, lines: usize) {
        self.shared.scrollback.store(lines, Ordering::Relaxed);
        self.term.lock().set_options(TermConfig { scrolling_history: lines, ..TermConfig::default() });
    }

    /// Change the session history write interval (seconds), effective from the next tick
    pub fn set_history_interval(&self, seconds: u32) {
        self.shared.history_every.store(history_ticks(seconds), Ordering::Relaxed);
    }

    /// Cmd-K: send Ctrl-L so the shell redraws and clears the screen
    pub fn clear_screen(&self) {
        self.write(&b"\x0c"[..]);
    }

    pub fn resize(&mut self, size: GridSize) {
        if size == self.size || size.cols == 0 || size.rows == 0 {
            return;
        }
        self.size = size;
        self.term.lock().resize(TermSize::new(size.cols as usize, size.rows as usize));
        let _ = self.io.sender.send(Msg::Resize(size.window_size()));
    }

    /// Handle events sent back by the terminal (title, query replies that need writing back to the PTY...)
    pub fn pump_events(&mut self, theme: &Theme, clipboard_out: &mut Option<String>) {
        while let Ok(event) = self.events.try_recv() {
            match event {
                Event::Title(t) => self.title = t,
                Event::ResetTitle => self.title = short_name(&shell::default_shell()),
                Event::PtyWrite(s) => self.write(s.into_bytes()),
                Event::ClipboardStore(_, s) => *clipboard_out = Some(s),
                Event::ColorRequest(index, reply) => {
                    let rgb = self.term.lock().colors()[index].unwrap_or_else(|| {
                        let c = super::view::resolve_index(theme, index);
                        AnsiRgb { r: c.0, g: c.1, b: c.2 }
                    });
                    self.write(reply(rgb).into_bytes());
                }
                Event::TextAreaSizeRequest(reply) => {
                    self.write(reply(self.size.window_size()).into_bytes())
                }
                Event::ChildExit(_) | Event::Exit => self.exited = true,
                _ => {}
            }
        }
    }

    /// The shell's current directory (fed to command generation). Doesn't rely on shell integration; asks the OS directly.
    pub fn current_directory(&self) -> Option<PathBuf> {
        self.shared.shell_pid.and_then(proc::process_cwd)
    }

    /// The last `max_lines` non-empty lines of the visible screen (excluding scrolled-out history); used by the screenshot tests.
    /// Always looks at the live screen regardless of scroll position; trailing blank lines are removed.
    #[cfg(test)]
    pub fn screen_tail(&self, max_lines: usize) -> String {
        self.io.screen_tail(max_lines)
    }

    /// Tab display name: folder name of the current directory (~ for home), falling back to the terminal title
    pub fn display_name(&self) -> String {
        match self.shared.cwd() {
            Some(dir) if dir == paths::home_dir() => "~".into(),
            Some(dir) => dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "/".into()),
            None => self.title.clone(),
        }
    }
}

impl Drop for TerminalSession {
    fn drop(&mut self) {
        // Before the pane closes, also write the lines remaining on screen into the history
        self.shared.flush_history(true);
        let _ = std::fs::remove_file(&self.shared.state_file);
        let _ = self.io.sender.send(Msg::Shutdown);
    }
}

fn short_name(program: &str) -> String {
    std::path::Path::new(program)
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| program.to_string())
}

/// On Unix-like systems, start as a login shell (reads .zprofile / .bash_profile to get the full PATH)
fn login_args(program: &str) -> Vec<String> {
    if cfg!(windows) {
        return vec!["-NoLogo".into()];
    }
    match short_name(program).as_str() {
        "zsh" | "bash" | "fish" | "sh" | "ksh" => vec!["-l".into()],
        _ => vec![],
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    /// Tests must not write into the real history directory
    fn test_settings() -> Settings {
        Settings { save_history: false, ..Settings::default() }
    }

    fn screen_text(session: &TerminalSession) -> String {
        let term = session.term.lock();
        let mut out = String::new();
        let mut last_line = None;
        for cell in term.grid().display_iter() {
            if last_line.is_some_and(|l| l != cell.point.line) {
                out.push('\n');
            }
            last_line = Some(cell.point.line);
            out.push(cell.c);
        }
        out
    }

    /// A fake agent in a real pane leaves a Claude-style tool shell running: found after two scans, named by what it runs
    #[test]
    fn finds_an_agents_background_shell() {
        if !shell::default_shell().ends_with("zsh") {
            return;
        }
        let ctx = egui::Context::default();
        let size = GridSize { cols: 100, rows: 30, cell_w: 8, cell_h: 16 };
        let mut s = TerminalSession::spawn(&ctx, size, 1000, &test_settings(), 96, None, None).unwrap();
        assert!(wait_for(&mut s, "%") || wait_for(&mut s, "$") || wait_for(&mut s, "❯"), "no prompt");
        // `; true` keeps sh from exec'ing sleep in place, like Claude's `… && pwd -P` does
        s.write(&b"sh -c 'sh -c \"sleep 30; true # /x/.claude/shell-snapshots/snapshot-t\" & echo fake-agent-up; wait'\r"[..]);
        assert!(wait_for(&mut s, "fake-agent-up"));

        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            s.shared.refresh_background();
            let shown = s.shared.background.lock().unwrap().shown.clone();
            if !shown.is_empty() {
                assert_eq!(shown.commands, ["sleep 30"]);
                assert_eq!(shown.unnamed, 0);
                break;
            }
            assert!(Instant::now() < deadline, "background shell never found");
            std::thread::sleep(Duration::from_millis(200));
        }
        s.write(&b"\x03"[..]);
    }

    fn wait_for(session: &mut TerminalSession, needle: &str) -> bool {
        let deadline = Instant::now() + Duration::from_secs(15);
        let mut clip = None;
        while Instant::now() < deadline {
            session.pump_events(&Theme::DARK, &mut clip);
            if screen_text(session).contains(needle) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        false
    }

    /// Split inherits the directory: the given cwd is the shell's starting directory; a nonexistent directory falls back to home
    #[test]
    fn spawn_starts_in_given_directory() {
        let ctx = egui::Context::default();
        let size = GridSize { cols: 80, rows: 24, cell_w: 8, cell_h: 16 };
        let dir = tempfile::tempdir().unwrap();
        let want = dir.path().canonicalize().unwrap();

        let s = TerminalSession::spawn(&ctx, size, 100, &test_settings(), 92, Some(want.clone()), None).unwrap();
        assert_eq!(s.shared.cwd(), Some(want.clone()));
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut got = None;
        while Instant::now() < deadline {
            got = s.current_directory().and_then(|p| p.canonicalize().ok());
            if got.as_ref() == Some(&want) {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        assert_eq!(got, Some(want), "shell did not start in the requested directory");

        let gone = dir.path().join("does-not-exist");
        let s = TerminalSession::spawn(&ctx, size, 100, &test_settings(), 91, Some(gone), None).unwrap();
        assert_eq!(s.shared.cwd(), Some(paths::home_dir()));
    }

    /// End to end: real shell + PTY + emulator. Typed text has no Enter and doesn't run; it only runs after Enter
    #[test]
    fn runs_a_real_shell() {
        let ctx = egui::Context::default();
        let size = GridSize { cols: 100, rows: 30, cell_w: 8, cell_h: 16 };
        let mut s = TerminalSession::spawn(&ctx, size, 1000, &test_settings(), 99, None, None).unwrap();

        s.type_text("echo vg-$((40+2))");
        assert!(wait_for(&mut s, "echo vg-$((40+2))"), "typed text never echoed:\n{}", screen_text(&s));
        assert!(!screen_text(&s).contains("vg-42"), "typed text must not execute without Enter");

        s.write(&b"\r"[..]);
        assert!(wait_for(&mut s, "vg-42"), "command output missing:\n{}", screen_text(&s));

        s.write(&b"cd /tmp\r"[..]);
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut cwd = None;
        while Instant::now() < deadline {
            cwd = s.current_directory();
            if cwd.as_deref().is_some_and(|p| p.ends_with("tmp")) {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        assert!(cwd.is_some_and(|p| p.ends_with("tmp")), "shell cwd not tracked");

        s.write(&b"exit\r"[..]);
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut clip = None;
        while !s.exited && Instant::now() < deadline {
            s.pump_events(&Theme::DARK, &mut clip);
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(s.exited, "exit not detected");
    }

    /// One frame of headless egui rendering: the terminal widget can lay out, resize, and emit primitives without panicking
    #[test]
    fn view_renders_headless() {
        use crate::terminal::view::{self, InputState, ViewOptions};
        let ctx = egui::Context::default();
        let size = GridSize { cols: 80, rows: 24, cell_w: 8, cell_h: 16 };
        let mut s = TerminalSession::spawn(&ctx, size, 1000, &test_settings(), 98, None, None).unwrap();
        s.type_text("中文 and ascii");
        assert!(wait_for(&mut s, "ascii"));

        let mut state = InputState::default();
        let theme = Theme::DARK;
        let opts = ViewOptions { theme: &theme, font_size: 13.0, hold: Duration::from_millis(250), ptt_enabled: true, ptt_key: egui::Key::Space, grab_focus: true };
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(800.0, 400.0))),
            ..Default::default()
        };
        let mut out = ctx.run_ui(input, |ui| {
            let out = view::show(ui, &mut s, &mut state, &opts);
            assert!(out.actions.is_empty());
        });
        assert!(!out.shapes.is_empty());
        out.textures_delta.clear(); // headless: no renderer consumes texture updates
        use alacritty_terminal::grid::Dimensions;
        let term = s.term.lock();
        assert!(term.grid().columns() > 80, "view should resize the grid to the available width");
    }

    /// Status light end to end: real zsh hooks write the state file -> monitor tick -> red -> yellow-green alternating blink + alert sound due
    #[test]
    fn status_follows_shell_integration() {
        if !shell::default_shell().ends_with("zsh") {
            return; // command-boundary integration is currently only installed for zsh
        }
        let ctx = egui::Context::default();
        let size = GridSize { cols: 100, rows: 30, cell_w: 8, cell_h: 16 };
        let mut s = TerminalSession::spawn(&ctx, size, 1000, &test_settings(), 97, None, None).unwrap();
        let state_file = s.shared.state_file.clone();

        let deadline = Instant::now() + Duration::from_secs(15);
        while !std::fs::read_to_string(&state_file).is_ok_and(|t| t.starts_with("D 0")) {
            assert!(Instant::now() < deadline, "shell integration never wrote the state file");
            std::thread::sleep(Duration::from_millis(100));
        }

        s.write(&b"sleep 1.5\r"[..]);
        let mut n = 1;
        let (mut saw_busy, mut chimed) = (false, false);
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            let r = s.shared.tick(n);
            n += 1;
            chimed |= r.chime;
            match s.shared.status() {
                SessionStatus::Busy => saw_busy = true,
                SessionStatus::Done if saw_busy => break,
                _ => {}
            }
            std::thread::sleep(Duration::from_millis(250));
        }
        assert!(saw_busy, "never went busy");
        assert_eq!(s.shared.status(), SessionStatus::Done);
        assert!(chimed, "command end should earn the chime");

        // The pane you're watching: still blinking right after switching; only after a full second does it count as seen, and the alternating blink becomes steady green
        s.shared.neutral.store(true, Ordering::Relaxed);
        s.shared.tick(n);
        assert_eq!(s.shared.status(), SessionStatus::Done);
        std::thread::sleep(SEEN_AFTER + Duration::from_millis(50));
        s.shared.tick(n + 1);
        assert_eq!(s.shared.status(), SessionStatus::Normal);
        let mut clip = None;
        s.pump_events(&Theme::DARK, &mut clip);
    }

    /// IME composition leftovers: if the pane loses focus mid-composition (the end notification lands elsewhere), or plain text arrives next, leftover pinyin must be cleared
    #[test]
    fn stale_preedit_is_cleared() {
        use crate::terminal::view::{self, InputState, ViewOptions};
        let ctx = egui::Context::default();
        let size = GridSize { cols: 80, rows: 24, cell_w: 8, cell_h: 16 };
        let mut s = TerminalSession::spawn(&ctx, size, 1000, &test_settings(), 96, None, None).unwrap();
        let mut state = InputState::default();
        let theme = Theme::DARK;
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(800.0, 400.0));
        let frame = |events: Vec<egui::Event>, grab_focus: bool, s: &mut TerminalSession, state: &mut InputState| {
            let opts = ViewOptions { theme: &theme, font_size: 13.0, hold: Duration::from_millis(250), ptt_enabled: true, ptt_key: egui::Key::Space, grab_focus };
            let input = egui::RawInput { screen_rect: Some(screen), events, focused: true, ..Default::default() };
            let mut out = ctx.run_ui(input, |ui| {
                if !grab_focus {
                    ui.memory_mut(|m| m.request_focus(egui::Id::new("elsewhere")));
                }
                view::show(ui, s, state, &opts);
            });
            out.textures_delta.clear();
        };
        let preedit = || egui::Event::Ime(egui::ImeEvent::Preedit { text: "OPERA".into(), active_range_chars: None });
        frame(vec![], true, &mut s, &mut state);

        // Plain text arrives mid-composition
        frame(vec![preedit()], true, &mut s, &mut state);
        assert_eq!(state.preedit, "OPERA");
        frame(vec![egui::Event::Text("x".into())], true, &mut s, &mut state);
        assert_eq!(state.preedit, "");

        // Focus taken by another widget mid-composition
        frame(vec![preedit()], true, &mut s, &mut state);
        assert_eq!(state.preedit, "OPERA");
        frame(vec![], false, &mut s, &mut state);
        frame(vec![], false, &mut s, &mut state);
        assert_eq!(state.preedit, "");
    }

    /// Select + copy end to end: real egui pointer events double-click a word, then send a copy event and check clipboard output
    #[test]
    fn double_click_selects_word_and_copies() {
        use crate::terminal::view::{self, InputState, ViewOptions};
        let ctx = egui::Context::default();
        let size = GridSize { cols: 80, rows: 24, cell_w: 8, cell_h: 16 };
        let mut s = TerminalSession::spawn(&ctx, size, 1000, &test_settings(), 96, None, None).unwrap();
        s.type_text("vgword");
        assert!(wait_for(&mut s, "vgword"));

        let mut state = InputState::default();
        let theme = Theme::DARK;
        let opts = ViewOptions { theme: &theme, font_size: 13.0, hold: Duration::from_millis(250), ptt_enabled: true, ptt_key: egui::Key::Space, grab_focus: true };
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(800.0, 400.0));
        let frame = |events: Vec<egui::Event>, s: &mut TerminalSession, state: &mut InputState| {
            let input = egui::RawInput { screen_rect: Some(screen), events, ..Default::default() };
            let mut out = ctx.run_ui(input, |ui| {
                view::show(ui, s, state, &opts);
            });
            out.textures_delta.clear();
            out.platform_output.commands
        };
        frame(vec![], &mut s, &mut state); // first frame: layout, gain focus

        // Find the word's position and compute screen coordinates
        let font = egui::FontId::monospace(13.0);
        let (cw, ch) = ctx.fonts_mut(|f| (f.glyph_width(&font, 'M'), f.row_height(&font)));
        let text = screen_text(&s);
        let (row, line) = text.lines().enumerate().find(|(_, l)| l.contains("vgword")).unwrap();
        let byte = line.find("vgword").unwrap();
        let col = line[..byte].chars().count() + 2; // click in the middle of the word
        let pos = egui::pos2((col as f32 + 0.5) * cw, (row as f32 + 0.5) * ch);

        let click = |pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        for _ in 0..2 {
            frame(vec![egui::Event::PointerMoved(pos), click(true)], &mut s, &mut state);
            frame(vec![click(false)], &mut s, &mut state);
        }
        assert_eq!(s.term.lock().selection_to_string().as_deref(), Some("vgword"));

        let copy_modifiers = if cfg!(target_os = "macos") { egui::Modifiers::MAC_CMD } else { egui::Modifiers::CTRL | egui::Modifiers::SHIFT };
        let commands = frame(
            vec![egui::Event::Key { key: egui::Key::C, physical_key: None, pressed: true, repeat: false, modifiers: copy_modifiers }, egui::Event::Copy],
            &mut s,
            &mut state,
        );
        assert!(
            commands.iter().any(|c| matches!(c, egui::OutputCommand::CopyText(t) if t == "vgword")),
            "{commands:?}"
        );
    }

    /// Links end to end: Cmd+hover over a URL turns the cursor into a hand, Cmd+click hands the address (trailing punctuation stripped) to the App to open without touching the selection;
    /// clicking without Cmd still makes a normal selection; Cmd+click on non-link text doesn't open anything
    #[test]
    fn cmd_click_opens_link() {
        use crate::terminal::view::{self, InputState, ViewOptions};
        let ctx = egui::Context::default();
        let size = GridSize { cols: 80, rows: 24, cell_w: 8, cell_h: 16 };
        let mut s = TerminalSession::spawn(&ctx, size, 1000, &test_settings(), 96, None, None).unwrap();
        s.type_text("see https://example.com/vg?x=1.");
        assert!(wait_for(&mut s, "https://example.com/vg?x=1."));

        let mut state = InputState::default();
        let theme = Theme::DARK;
        let opts = ViewOptions { theme: &theme, font_size: 13.0, hold: Duration::from_millis(250), ptt_enabled: true, ptt_key: egui::Key::Space, grab_focus: true };
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(800.0, 400.0));
        let frame = |mut events: Vec<egui::Event>, modifiers: egui::Modifiers, s: &mut TerminalSession, state: &mut InputState| {
            // egui remembers the currently held modifiers from ModifiersChanged events
            events.insert(0, egui::Event::ModifiersChanged(modifiers));
            let input = egui::RawInput { screen_rect: Some(screen), events, ..Default::default() };
            let mut open_url = None;
            let mut out = ctx.run_ui(input, |ui| {
                open_url = view::show(ui, s, state, &opts).open_url;
            });
            out.textures_delta.clear();
            (open_url, out.platform_output.cursor_icon)
        };
        frame(vec![], egui::Modifiers::NONE, &mut s, &mut state);

        let font = egui::FontId::monospace(13.0);
        let (cw, ch) = ctx.fonts_mut(|f| (f.glyph_width(&font, 'M'), f.row_height(&font)));
        let text = screen_text(&s);
        let (row, line) = text.lines().enumerate().find(|(_, l)| l.contains("https://")).unwrap();
        let link_col = line[..line.find("https://").unwrap()].chars().count();
        let at = |col: usize| egui::pos2((col as f32 + 0.5) * cw, (row as f32 + 0.5) * ch);
        let press = |pos, modifiers, pressed| egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers };
        let on_link = at(link_col + 10);
        let off_link = at(link_col.saturating_sub(3)); // on the word "see"

        // Cmd+hover: hand cursor, not opened yet
        let (url, icon) = frame(vec![egui::Event::PointerMoved(on_link)], egui::Modifiers::COMMAND, &mut s, &mut state);
        assert_eq!(url, None);
        assert_eq!(icon, egui::CursorIcon::PointingHand);

        // Cmd+click: hands over the address with the trailing period stripped; selection unchanged
        let (url, _) = frame(vec![press(on_link, egui::Modifiers::COMMAND, true)], egui::Modifiers::COMMAND, &mut s, &mut state);
        assert_eq!(url.as_deref(), Some("https://example.com/vg?x=1"));
        frame(vec![press(on_link, egui::Modifiers::COMMAND, false)], egui::Modifiers::COMMAND, &mut s, &mut state);
        assert!(s.term.lock().selection.is_none());

        // Cmd+click on plain text: doesn't open, handled as a normal click
        let (url, icon) = frame(vec![egui::Event::PointerMoved(off_link), press(off_link, egui::Modifiers::COMMAND, true)], egui::Modifiers::COMMAND, &mut s, &mut state);
        assert_eq!(url, None);
        assert_ne!(icon, egui::CursorIcon::PointingHand);
        frame(vec![press(off_link, egui::Modifiers::COMMAND, false)], egui::Modifiers::COMMAND, &mut s, &mut state);

        // Clicking a link without Cmd: doesn't open
        let (url, icon) = frame(vec![egui::Event::PointerMoved(on_link), press(on_link, egui::Modifiers::NONE, true)], egui::Modifiers::NONE, &mut s, &mut state);
        assert_eq!(url, None);
        assert_ne!(icon, egui::CursorIcon::PointingHand);
        frame(vec![press(on_link, egui::Modifiers::NONE, false)], egui::Modifiers::NONE, &mut s, &mut state);
    }

    /// Search end to end: output two markers; Cmd-F hits the newest first, going up finds the older one, going down returns to the newest; not found reports NotFound
    #[test]
    fn search_walks_matches() {
        use crate::terminal::search::{SearchResult, SearchState};
        let ctx = egui::Context::default();
        let size = GridSize { cols: 80, rows: 24, cell_w: 8, cell_h: 16 };
        let s = TerminalSession::spawn(&ctx, size, 1000, &test_settings(), 95, None, None).unwrap();
        s.write(&b"printf 'vgfind-one\\nfiller\\nvgfind-two\\n'\r"[..]);
        // The marker appears twice: once in the typed command, once in the output
        let deadline = Instant::now() + Duration::from_secs(15);
        while screen_text(&s).matches("vgfind-two").count() < 2 {
            assert!(Instant::now() < deadline, "{}", screen_text(&s));
            std::thread::sleep(Duration::from_millis(100));
        }

        let mut search = SearchState::default();
        search.query = "vgfind-".into();
        let selected = |s: &TerminalSession| s.term.lock().selection_to_string().unwrap_or_default();
        let row_of_selection = |s: &TerminalSession| {
            let term = s.term.lock();
            term.selection.as_ref().and_then(|sel| sel.to_range(&term)).map(|r| r.start.line.0)
        };

        assert_eq!(search.step(&s, false), SearchResult::Found);
        assert_eq!(selected(&s), "vgfind-");
        let newest = row_of_selection(&s).unwrap();
        assert_eq!(search.step(&s, false), SearchResult::Found);
        let older = row_of_selection(&s).unwrap();
        assert!(older < newest, "second hit should be above the first ({older} vs {newest})");
        assert_eq!(search.step(&s, true), SearchResult::Found);
        assert_eq!(row_of_selection(&s).unwrap(), newest);

        let mut missing = SearchState::default();
        missing.query = "zz-not-there-zz".into();
        assert_eq!(missing.step(&s, false), SearchResult::NotFound);
    }

    /// Split: two panes render side by side, only the current pane gets keyboard focus; clicking the other pane reports clicked
    #[test]
    fn split_panes_focus_and_click() {
        use crate::split::{Axis, Node};
        use crate::terminal::view::{self, InputState, ViewOptions};
        let ctx = egui::Context::default();
        let size = GridSize { cols: 40, rows: 20, cell_w: 8, cell_h: 16 };
        let mut left = TerminalSession::spawn(&ctx, size, 100, &test_settings(), 93, None, None).unwrap();
        let mut right = TerminalSession::spawn(&ctx, size, 100, &test_settings(), 94, None, None).unwrap();
        let (mut in_l, mut in_r) = (InputState::default(), InputState::default());
        let tree = Node::Leaf(1u64).inserting(2, 1, Axis::Horizontal);
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(800.0, 400.0));
        let theme = Theme::DARK;

        let mut frame = |events: Vec<egui::Event>| {
            let mut clicked = vec![];
            let input = egui::RawInput { screen_rect: Some(screen), events, ..Default::default() };
            let mut out = ctx.run_ui(input, |ui| {
                for (id, rect) in tree.frames(ui.available_rect_before_wrap(), 2.0) {
                    let opts = ViewOptions {
                        theme: &theme,
                        font_size: 13.0,
                        hold: Duration::from_millis(250),
                        ptt_enabled: true,
                        ptt_key: egui::Key::Space,
                        grab_focus: id == 1,
                    };
                    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect).id_salt(("pane", id)));
                    let (s, st) = if id == 1 { (&mut left, &mut in_l) } else { (&mut right, &mut in_r) };
                    if view::show(&mut child, s, st, &opts).clicked {
                        clicked.push(id);
                    }
                }
            });
            out.textures_delta.clear();
            clicked
        };
        frame(vec![]);
        frame(vec![]);
        let focused = ctx.memory(|m| m.focused());
        assert!(focused.is_some(), "active pane should own keyboard focus");

        // Click the right half
        let pos = egui::pos2(600.0, 200.0);
        let press = |pressed| egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE };
        let clicked = frame(vec![egui::Event::PointerMoved(pos), press(true)]);
        assert_eq!(clicked, vec![2]);
    }
}
