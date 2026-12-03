//! Pane status light (four states; drawn by `widgets::status_light` in `vg-app`):
//! - `Busy` running: a small red fan spinning, no blinking - the most common state and the one that needs you least, so it stays unobtrusive;
//! - `Done` finished but not yet seen: blinks yellow/green;
//! - `Normal` seen / idle: steady green;
//! - `Waiting` **stuck waiting for your input** (permission prompt, y/n, password): blinks yellow/red, silent (blink only).
//!
//! Yellow = you need to go over there (look at a result, answer a prompt); green = nothing to do.
//!
//! "Seen" = the window is in front and this pane has held focus for [`SEEN_AFTER`] (judged by `vg-app`'s monitor tick).
//!
//! - **Precise mode** (shell-integration command boundaries seen): command start -> yellow, command end -> green; green stays until you look or the next command.
//!   Exception: an interactive full-screen program (claude, vim, less) is one very long "command" to the shell, so its light is decided by output heuristics instead,
//!   otherwise the whole session would be yellow.
//! - **Fallback heuristics** (no shell integration): a bell, or "output followed by silence >= threshold" -> green; recent output -> yellow.
//!
//! An interactive program must be silent for [`TUI_SILENCE`] to count as done (longer than for plain commands): claude / codex pause
//! between tool calls, and with too short a threshold the light would flip back and forth between the red fan and yellow/green blinking.
//!
//! An interactive program turns red only after **sustained** output for [`TUI_SUSTAIN`]: claude's spinner keeps redrawing while it works, whereas the startup screen
//! and the occasional hint / usage notice while idle are one-off blips, not work. Echo of your typing (output within [`ECHO_WINDOW`] of a keypress)
//! doesn't count either. Without having gone red it never blinks yellow/green: just opening claude and doing nothing keeps the light steady green.
//!
//! The chime is stricter than the light: a bell and a command ending are the program **declaring** it is done; "output went quiet" is only an inference, and in a TUI it is usually wrong -
//! claude pausing between tool calls looks exactly like being done. So a TUI going quiet only changes the light, no chime;
//! the fallback branch can't tell the two cases apart and doesn't try: quiet means chime.

use std::time::{Duration, Instant};

use crate::i18n::t;

/// How long an interactive full-screen program (claude, codex, vim...) must be silent to count as done
pub const TUI_SILENCE: Duration = Duration::from_millis(4500);

/// The pane must hold focus (window in front) this long to count as "seen": yellow/green blinking becomes steady green. Lights glanced at while quickly switching tabs don't count
pub const SEEN_AFTER: Duration = Duration::from_secs(1);

/// An interactive program's output must be continuous (gaps no longer than [`BURST_GAP`]) over this span to count as working (turn red)
pub const TUI_SUSTAIN: Duration = Duration::from_millis(1500);

/// A gap between two outputs longer than this starts a new burst
pub const BURST_GAP: Duration = Duration::from_millis(1200);

/// Output within this long after a keypress counts as echo, not the program working
pub const ECHO_WINDOW: Duration = Duration::from_millis(500);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SessionStatus {
    /// Idle, or finished and you've already seen it (steady green)
    #[default]
    Normal,
    /// Running (red fan)
    Busy,
    /// Finished, not yet seen by you (blinks yellow/green)
    Done,
    /// The command is still running but has gone quiet, and the end of the screen looks like a question ("Do you want to...", "[y/N]", "Password:").
    /// For claude this means waiting for you to approve a tool call - it needs you more than "done" does (blinks yellow/red)
    Waiting,
}

impl SessionStatus {
    /// Priority when aggregating several panes: waiting > done > busy > normal
    pub fn priority(self) -> u8 {
        match self {
            SessionStatus::Normal => 0,
            SessionStatus::Busy => 1,
            SessionStatus::Done => 2,
            SessionStatus::Waiting => 3,
        }
    }

    /// The light is blinking and worth going to look at (yellow/green or yellow/red)
    pub fn needs_attention(self) -> bool {
        matches!(self, SessionStatus::Done | SessionStatus::Waiting)
    }

    pub fn label(self) -> &'static str {
        match self {
            SessionStatus::Normal => t("空闲", "Idle"),
            SessionStatus::Busy => t("执行中", "Running"),
            SessionStatus::Done => t("已完成", "Done"),
            SessionStatus::Waiting => t("等你输入", "Needs input"),
        }
    }
}

/// External observations needed for one step
#[derive(Debug, Clone, Copy)]
pub struct Observation {
    pub now: Instant,
    /// The foreground is an interactive full-screen program (tty in raw mode). Unknown is treated as "plain command"
    pub interactive_app: bool,
    /// The end of the screen looks like a prompt waiting for an answer (see [`looks_like_prompt`])
    pub prompt_visible: bool,
}

impl Observation {
    pub fn new(now: Instant, interactive_app: bool) -> Observation {
        Observation { now, interactive_app, prompt_visible: false }
    }
}

/// Whether the last few lines of the screen are a prompt waiting for your answer. Only the last few non-empty lines are checked (lowercased, trimmed);
/// matching any entry is enough. The word list is conservative: better to light orange too rarely than mistake ordinary output for a question
pub fn looks_like_prompt(last_lines: &[String]) -> bool {
    const NEEDLES: &[&str] = &[
        // permission prompts from claude code / various agents
        "do you want to",
        "yes, and don't ask again",
        "allow once",
        "allow always",
        "esc to cancel",
        "enter to confirm",
        "press enter to",
        // generic y/n
        "(y/n)",
        "[y/n]",
        "[y/n]",
        "(yes/no)",
        "[yes/no]",
        "y/n?",
        "continue?",
        "proceed?",
        "overwrite?",
        "are you sure",
        // passwords
        "password:",
        "passphrase",
        // Chinese
        "是否继续",
        "是否覆盖",
        "(是/否)",
        "确认吗",
        "继续吗",
        "请输入",
    ];
    last_lines
        .iter()
        .rev()
        .filter(|l| !l.trim().is_empty())
        .take(8)
        .map(|l| l.trim().to_lowercase())
        .any(|l| NEEDLES.iter().any(|n| l.contains(n)))
}

#[derive(Debug, Default)]
pub struct StatusMachine {
    pub status: SessionStatus,
    last_output: Option<Instant>,
    /// When the current burst of non-echo output started and when its latest output was (to tell whether an interactive program keeps outputting)
    burst_start: Option<Instant>,
    burst_last: Option<Instant>,
    last_input: Option<Instant>,
    has_activity: bool,
    bell_pending: bool,
    cmd_running: bool,
    cmd_ended_pending: bool,
    /// Switches to precise mode once a command boundary has been seen
    integration_seen: bool,
}

impl StatusMachine {
    // MARK: signals

    pub fn note_output(&mut self, at: Instant) {
        let echo = self.last_input.is_some_and(|i| at >= i && at.duration_since(i) <= ECHO_WINDOW);
        if !echo {
            let continues = self.burst_last.is_some_and(|t| at.saturating_duration_since(t) <= BURST_GAP);
            if !continues {
                self.burst_start = Some(at);
            }
            self.burst_last = Some(at);
        }
        self.last_output = Some(at);
        self.has_activity = true;
    }

    /// You typed into this pane (output shortly afterwards counts as echo)
    pub fn note_input(&mut self, at: Instant) {
        self.last_input = Some(at);
    }

    pub fn note_bell(&mut self) {
        self.bell_pending = true;
    }

    /// A new command starts from a clean activity state; the TUI light is judged only by its own output
    pub fn note_command_start(&mut self) {
        self.cmd_running = true;
        self.integration_seen = true;
        self.has_activity = false;
        self.burst_start = None;
        self.burst_last = None;
    }

    pub fn note_command_end(&mut self) {
        self.integration_seen = true;
        if self.cmd_running {
            self.cmd_running = false;
            self.cmd_ended_pending = true;
        }
    }

    /// The shell is sitting at its prompt waiting for a command (only claimed once shell integration has been seen)
    pub fn at_prompt(&self) -> bool {
        self.integration_seen && !self.cmd_running
    }

    /// Shell integration reports a running command (without integration, inferred from output activity: any recent output counts)
    pub fn is_command_running(&self) -> bool {
        if self.integration_seen { self.cmd_running } else { self.has_activity }
    }

    // MARK: stepping

    /// The terminal you're using stays neutral (don't nag yourself with its own light). `cmd_running` reflects the real state and is not cleared.
    /// Returns whether the status changed.
    pub fn reset(&mut self) -> bool {
        let changed = self.status != SessionStatus::Normal
            || self.has_activity
            || self.bell_pending
            || self.cmd_ended_pending;
        self.status = SessionStatus::Normal;
        self.has_activity = false;
        self.bell_pending = false;
        self.cmd_ended_pending = false;
        changed
    }

    /// The pane you're looking at: busy still spins the red fan (after pressing Enter you should see it working), but it doesn't blink or chime -
    /// you're right here, no reminder needed. Returns whether the status changed.
    pub fn refresh_watched(&mut self, obs: Observation, silence: Duration) -> bool {
        let old = self.status;
        self.refresh(obs, silence);
        if self.status.needs_attention() {
            self.reset();
        }
        self.status != old
    }

    /// Returns `(status changed, whether turning green this time deserves a chime)`
    pub fn refresh(&mut self, obs: Observation, silence: Duration) -> (bool, bool) {
        let old = self.status;
        let mut chimeworthy = false;
        if self.integration_seen {
            if self.bell_pending {
                self.bell_pending = false;
                self.cmd_ended_pending = false;
                self.status = SessionStatus::Done;
                chimeworthy = true;
            } else if self.cmd_running {
                if obs.interactive_app {
                    self.advance_tui(obs.now, silence.max(TUI_SILENCE));
                } else {
                    self.status = SessionStatus::Busy;
                }
                // The command is still running but quiet, and the end of the screen looks like a question: it's waiting for you. Signal only by yellow/red blinking, no chime
                if self.is_quiet(obs.now, silence) && obs.prompt_visible {
                    self.status = SessionStatus::Waiting;
                } else if self.status == SessionStatus::Waiting {
                    // The prompt went away (you answered) or there is new output: back to busy
                    self.status = SessionStatus::Busy;
                }
            } else if self.cmd_ended_pending {
                self.cmd_ended_pending = false;
                self.status = SessionStatus::Done;
                chimeworthy = true;
            }
            // Otherwise hold: a finished command stays green until you look or start the next one
        } else if self.bell_pending {
            self.bell_pending = false;
            self.has_activity = false;
            self.status = SessionStatus::Done;
            chimeworthy = true;
        } else {
            self.advance_by_output(obs.now, silence);
            chimeworthy = self.status == SessionStatus::Done;
        }
        // Chime only when becoming "done"; waiting for input only blinks, no chime
        let turned_done = old != SessionStatus::Done && self.status == SessionStatus::Done;
        (self.status != old, turned_done && chimeworthy)
    }

    /// Whether it has been quiet for `silence` since the last output (never having output also counts as quiet)
    fn is_quiet(&self, now: Instant, silence: Duration) -> bool {
        self.last_output.is_none_or(|t| now.duration_since(t) >= silence)
    }

    /// Interactive program: sustained output for [`TUI_SUSTAIN`] -> busy; quiet for `silence` after being busy -> done.
    /// One-off blips of output (splash screen, idle hints, key echo) don't change the light
    fn advance_tui(&mut self, now: Instant, silence: Duration) {
        if !self.has_activity {
            return;
        }
        if self.is_quiet(now, silence) {
            if self.status == SessionStatus::Busy {
                self.status = SessionStatus::Done;
            }
            self.has_activity = false;
        } else if self.burst_start.zip(self.burst_last).is_some_and(|(s, e)| e.duration_since(s) >= TUI_SUSTAIN) {
            self.status = SessionStatus::Busy;
        }
    }

    /// Recent output -> busy; output followed by `silence` of quiet -> done. Never had output -> no change
    fn advance_by_output(&mut self, now: Instant, silence: Duration) {
        if !self.has_activity {
            return;
        }
        let quiet = self.last_output.is_none_or(|t| now.duration_since(t) >= silence);
        if quiet {
            self.status = SessionStatus::Done;
            self.has_activity = false; // after done, stop judging until the next output
        } else {
            self.status = SessionStatus::Busy;
        }
    }
}

/// Contents of the status file written by shell integration: `C <n>` (command n started) or `D <n>` (back at the prompt after command n).
/// Uses a sequence number rather than just C/D: a fast command that finishes between two polls only leaves `D n`; a changed number shows a command happened in between.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShellMark {
    Started(u64),
    Prompt(u64),
}

impl ShellMark {
    pub fn parse(text: &str) -> Option<ShellMark> {
        StateFile::parse(text).map(|f| f.mark)
    }
}

/// The full contents of the status file. The first line `C <n>` is followed by the command text (possibly multi-line); `D <n> <exit>` carries the previous command's exit code
/// (older hooks have no exit code and still parse). The command text and exit code are fed to the natural-language-mode LLM so that phrases like "why did that just fail"
/// have something to refer to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StateFile {
    pub mark: ShellMark,
    pub exit_code: Option<i32>,
    pub command: Option<String>,
}

impl StateFile {
    pub fn parse(text: &str) -> Option<StateFile> {
        let (head, rest) = match text.split_once('\n') {
            Some((h, r)) => (h, Some(r)),
            None => (text, None),
        };
        let mut parts = head.split_whitespace();
        let kind = parts.next()?;
        let n = parts.next()?.parse().ok()?;
        let third = parts.next().and_then(|s| s.parse::<i32>().ok());
        match kind {
            "C" => Some(StateFile {
                mark: ShellMark::Started(n),
                exit_code: None,
                command: rest.map(str::trim).filter(|c| !c.is_empty()).map(str::to_string),
            }),
            "D" => Some(StateFile { mark: ShellMark::Prompt(n), exit_code: third, command: None }),
            _ => None,
        }
    }
}

/// The most recent command seen via shell integration: its text and (once back at the prompt) its exit code
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LastCommand {
    pub seq: u64,
    pub text: String,
    pub exit_code: Option<i32>,
}

impl LastCommand {
    /// Merge one read of the status file: a new command starts -> switch to it; back at the prompt -> fill in the exit code
    pub fn absorb(slot: &mut Option<LastCommand>, file: &StateFile) {
        match file.mark {
            ShellMark::Started(n) => {
                if let Some(text) = &file.command {
                    if slot.as_ref().is_none_or(|c| c.seq != n) {
                        *slot = Some(LastCommand { seq: n, text: text.clone(), exit_code: None });
                    }
                }
            }
            ShellMark::Prompt(n) => {
                if let Some(c) = slot.as_mut() {
                    if c.seq == n && c.exit_code.is_none() {
                        c.exit_code = file.exit_code;
                    }
                }
            }
        }
    }
}

/// Translate status-file changes into command start/end signals
#[derive(Debug, Default)]
pub struct ShellMarkTracker {
    last: Option<ShellMark>,
}

impl ShellMarkTracker {
    pub fn apply(&mut self, mark: ShellMark, machine: &mut StatusMachine) {
        if self.last == Some(mark) {
            return;
        }
        let prev_seq = match self.last {
            Some(ShellMark::Started(n) | ShellMark::Prompt(n)) => n,
            None => 0,
        };
        match mark {
            ShellMark::Started(n) => {
                if n > prev_seq && matches!(self.last, Some(ShellMark::Started(_))) {
                    // The previous one ended between two polls, and a new one has started
                    machine.note_command_start();
                    machine.note_command_end();
                }
                machine.note_command_start();
            }
            ShellMark::Prompt(n) => {
                if n > 0 {
                    if n > prev_seq && !matches!(self.last, Some(ShellMark::Started(m)) if m == n) {
                        // The whole command fell between two polls: synthesize a start
                        machine.note_command_start();
                    }
                    machine.note_command_end();
                } else {
                    // `D 0`: the shell has just reached its first prompt; it only shows the integration is working
                    machine.integration_seen = true;
                }
            }
        }
        self.last = Some(mark);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SILENCE: Duration = Duration::from_secs(2);

    fn obs(now: Instant) -> Observation {
        Observation::new(now, false)
    }

    #[test]
    fn heuristic_busy_then_done_with_chime() {
        let mut m = StatusMachine::default();
        let t0 = Instant::now();
        m.note_output(t0);
        assert_eq!(m.refresh(obs(t0 + Duration::from_millis(500)), SILENCE), (true, false));
        assert_eq!(m.status, SessionStatus::Busy);
        assert_eq!(m.refresh(obs(t0 + Duration::from_secs(3)), SILENCE), (true, true));
        assert_eq!(m.status, SessionStatus::Done);
        // Stay green, don't chime again
        assert_eq!(m.refresh(obs(t0 + Duration::from_secs(4)), SILENCE), (false, false));
    }

    #[test]
    fn precise_mode_command_boundaries() {
        let mut m = StatusMachine::default();
        let t0 = Instant::now();
        m.note_command_start();
        m.refresh(obs(t0), SILENCE);
        assert_eq!(m.status, SessionStatus::Busy);
        m.note_command_end();
        assert_eq!(m.refresh(obs(t0), SILENCE), (true, true));
        assert_eq!(m.status, SessionStatus::Done);
    }

    /// Simulates an interactive program outputting every 0.5 s between `[from, to]` seconds (like claude's spinner redrawing while it works)
    fn work(m: &mut StatusMachine, t0: Instant, from: f32, to: f32) {
        let mut t = from;
        while t <= to + 1e-3 {
            m.note_output(t0 + Duration::from_secs_f32(t));
            t += 0.5;
        }
    }

    fn at(t0: Instant, secs: f32) -> Instant {
        t0 + Duration::from_secs_f32(secs)
    }

    #[test]
    fn tui_going_quiet_lights_green_without_chime() {
        let mut m = StatusMachine::default();
        let t0 = Instant::now();
        m.note_command_start();
        let tui = |now| Observation::new(now, true);
        work(&mut m, t0, 0.0, 2.0);
        assert_eq!(m.refresh(tui(at(t0, 2.0)), SILENCE), (true, false));
        assert_eq!(m.status, SessionStatus::Busy);
        // A 3-second pause between tool calls: still counts as working, the light doesn't flip
        assert_eq!(m.refresh(tui(at(t0, 5.0)), SILENCE), (false, false));
        assert_eq!(m.status, SessionStatus::Busy);
        assert_eq!(m.refresh(tui(at(t0, 7.0)), SILENCE), (true, false));
        assert_eq!(m.status, SessionStatus::Done);
        // A one-off blip of output (an idle hint) doesn't change the light
        m.note_output(at(t0, 8.0));
        assert_eq!(m.refresh(tui(at(t0, 8.0)), SILENCE), (false, false));
        assert_eq!(m.status, SessionStatus::Done);
        // Sustained output again: back to busy
        work(&mut m, t0, 10.0, 12.0);
        assert_eq!(m.refresh(tui(at(t0, 12.0)), SILENCE), (true, false));
        assert_eq!(m.status, SessionStatus::Busy);
        // Only a TUI bell (claude rings when done) deserves a chime
        m.note_bell();
        assert_eq!(m.refresh(tui(at(t0, 12.5)), SILENCE), (true, true));
    }

    #[test]
    fn tui_startup_and_idle_redraws_stay_calm() {
        let mut m = StatusMachine::default();
        let t0 = Instant::now();
        m.note_command_start();
        let tui = |now| Observation::new(now, true);
        // claude just started: welcome screen drawn within half a second, then quiet - no red, no yellow/green blinking
        work(&mut m, t0, 0.0, 0.5);
        assert_eq!(m.refresh(tui(at(t0, 0.5)), SILENCE), (false, false));
        assert_eq!(m.refresh(tui(at(t0, 6.0)), SILENCE), (false, false));
        assert_eq!(m.status, SessionStatus::Normal);
        // While idle, a hint / usage notice pops up every few seconds
        for s in [10.0, 18.0, 26.0] {
            m.note_output(at(t0, s));
            m.refresh(tui(at(t0, s)), SILENCE);
            m.refresh(tui(at(t0, s + 5.0)), SILENCE);
            assert_eq!(m.status, SessionStatus::Normal);
        }
    }

    #[test]
    fn typing_echo_is_not_work() {
        let mut m = StatusMachine::default();
        let t0 = Instant::now();
        m.note_command_start();
        let tui = |now| Observation::new(now, true);
        // Typing continuously in claude's input box for 3 seconds: every output closely follows a keypress
        let mut t = 0.0;
        while t <= 3.0 {
            m.note_input(at(t0, t));
            m.note_output(at(t0, t + 0.05));
            m.refresh(tui(at(t0, t + 0.1)), SILENCE);
            assert_eq!(m.status, SessionStatus::Normal, "typing at {t}s lit the light");
            t += 0.25;
        }
        // After Enter claude starts working; output no longer closely follows keypresses
        work(&mut m, t0, 4.0, 6.0);
        m.refresh(tui(at(t0, 6.0)), SILENCE);
        assert_eq!(m.status, SessionStatus::Busy);
    }

    #[test]
    fn quiet_prompt_turns_waiting_silently_then_back_to_busy() {
        let mut m = StatusMachine::default();
        let t0 = Instant::now();
        m.note_command_start();
        let tui = |now, prompt| Observation { now, interactive_app: true, prompt_visible: prompt };
        work(&mut m, t0, 0.0, 2.0);
        assert_eq!(m.refresh(tui(at(t0, 2.0), true), SILENCE), (true, false)); // just had output: busy, the prompt doesn't count yet
        assert_eq!(m.status, SessionStatus::Busy);
        // Recognizes the question after 2 s of quiet (without waiting for the TUI done threshold); blinks only, no chime
        assert_eq!(m.refresh(tui(at(t0, 5.0), true), SILENCE), (true, false));
        assert_eq!(m.status, SessionStatus::Waiting);
        // Staying quiet longer remains waiting, never treated as done
        assert_eq!(m.refresh(tui(at(t0, 8.0), true), SILENCE), (false, false));
        // You answered and the program starts outputting again
        m.note_output(at(t0, 8.5));
        assert_eq!(m.refresh(tui(at(t0, 8.5), false), SILENCE), (true, false));
        assert_eq!(m.status, SessionStatus::Busy);
        // Plain command (not raw) quiet + prompt -> waiting as well
        let mut m2 = StatusMachine::default();
        m2.note_command_start();
        m2.note_output(t0);
        m2.refresh(Observation { now: t0 + Duration::from_secs(3), interactive_app: false, prompt_visible: true }, SILENCE);
        assert_eq!(m2.status, SessionStatus::Waiting);
        assert!(SessionStatus::Waiting.priority() > SessionStatus::Done.priority());
    }

    #[test]
    fn prompt_detection() {
        let lines = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert!(looks_like_prompt(&lines(&["Edit file src/main.rs", "", "Do you want to make this edit?", " ❯ 1. Yes", "   2. Yes, and don't ask again", "   3. No"])));
        assert!(looks_like_prompt(&lines(&["rm: remove regular file 'a.txt'? [y/N]"])));
        assert!(looks_like_prompt(&lines(&["Password:"])));
        assert!(looks_like_prompt(&lines(&["是否继续?(是/否)"])));
        assert!(!looks_like_prompt(&lines(&["Compiling vg-core v0.1.0", "Finished dev profile"])));
        assert!(!looks_like_prompt(&lines(&["$ "])));
        // Only the last 8 lines are checked: an old question doesn't count
        let mut old: Vec<String> = lines(&["Do you want to continue?"]);
        old.extend((0..9).map(|i| format!("line {i}")));
        assert!(!looks_like_prompt(&old));
    }

    #[test]
    fn reset_neutralizes() {
        let mut m = StatusMachine::default();
        m.note_bell();
        m.refresh(obs(Instant::now()), SILENCE);
        assert!(m.reset());
        assert_eq!(m.status, SessionStatus::Normal);
        assert!(!m.reset());
    }

    #[test]
    fn watched_pane_shows_busy_but_never_attention() {
        let mut m = StatusMachine::default();
        let t0 = Instant::now();
        m.note_command_start();
        assert!(m.refresh_watched(obs(t0), SILENCE));
        assert_eq!(m.status, SessionStatus::Busy);
        m.note_command_end();
        assert!(m.refresh_watched(obs(t0), SILENCE));
        assert_eq!(m.status, SessionStatus::Normal);
        // The moment it finished was already seen by you: switching away afterwards won't light green again
        assert_eq!(m.refresh(obs(t0), SILENCE), (false, false));
        // TUI: sustained output -> busy, quiet -> back to normal; a question doesn't light yellow either
        m.note_command_start();
        let tui = |now| Observation { now, interactive_app: true, prompt_visible: true };
        work(&mut m, t0, 0.0, 2.0);
        m.refresh_watched(tui(at(t0, 2.0)), SILENCE);
        assert_eq!(m.status, SessionStatus::Busy);
        m.refresh_watched(tui(at(t0, 7.0)), SILENCE);
        assert_eq!(m.status, SessionStatus::Normal);
    }

    #[test]
    fn parses_marks() {
        assert_eq!(ShellMark::parse("C 3\n"), Some(ShellMark::Started(3)));
        assert_eq!(ShellMark::parse("D 0"), Some(ShellMark::Prompt(0)));
        assert_eq!(ShellMark::parse("D 2 127"), Some(ShellMark::Prompt(2)));
        assert_eq!(ShellMark::parse("X 1"), None);
        assert_eq!(ShellMark::parse(""), None);
    }

    #[test]
    fn parses_state_file_with_command_and_exit_code() {
        let c = StateFile::parse("C 3\ngit push -u origin main\n").unwrap();
        assert_eq!(c.mark, ShellMark::Started(3));
        assert_eq!(c.command.as_deref(), Some("git push -u origin main"));
        assert_eq!(c.exit_code, None);
        let d = StateFile::parse("D 3 1\n").unwrap();
        assert_eq!(d.mark, ShellMark::Prompt(3));
        assert_eq!(d.exit_code, Some(1));
        assert_eq!(StateFile::parse("D 3").unwrap().exit_code, None);

        let mut slot = None;
        LastCommand::absorb(&mut slot, &c);
        assert_eq!(slot.as_ref().unwrap().text, "git push -u origin main");
        LastCommand::absorb(&mut slot, &d);
        assert_eq!(slot.as_ref().unwrap().exit_code, Some(1));
        // An exit code with a mismatched sequence number isn't misattributed
        LastCommand::absorb(&mut slot, &StateFile::parse("D 9 0").unwrap());
        assert_eq!(slot.as_ref().unwrap().exit_code, Some(1));
    }

    #[test]
    fn tracker_sees_fast_command_between_polls() {
        let mut m = StatusMachine::default();
        let mut t = ShellMarkTracker::default();
        t.apply(ShellMark::Prompt(0), &mut m);
        // A command runs entirely between two polls: only D 1 is seen
        t.apply(ShellMark::Prompt(1), &mut m);
        assert_eq!(m.refresh(obs(Instant::now()), SILENCE), (true, true));
        assert_eq!(m.status, SessionStatus::Done);
    }

    #[test]
    fn tracker_normal_sequence() {
        let mut m = StatusMachine::default();
        let mut t = ShellMarkTracker::default();
        t.apply(ShellMark::Prompt(0), &mut m);
        t.apply(ShellMark::Started(1), &mut m);
        m.refresh(obs(Instant::now()), SILENCE);
        assert_eq!(m.status, SessionStatus::Busy);
        t.apply(ShellMark::Started(1), &mut m); // same content read again: nothing happens
        t.apply(ShellMark::Prompt(1), &mut m);
        assert_eq!(m.refresh(obs(Instant::now()), SILENCE), (true, true));
    }
}
