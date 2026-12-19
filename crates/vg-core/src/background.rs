//! Background commands a coding agent left running after its turn ended (Claude Code "2 shells still running", Copilot "1 background",
//! Codex "1 background terminal running"). The status light only sees screen output, so it turns green as soon as the agent stops talking,
//! even though work is still going on; this module finds that work so the light can carry a "⏳N" badge.
//!
//! How each agent's background commands look (checked 2026-12 against Claude Code, Copilot CLI 1.0.114, Codex 0.171):
//! - **Claude Code**: every Bash tool call is a direct child of the `claude` process, `zsh -c source ~/.claude/shell-snapshots/snapshot-… && eval '…'`.
//!   After the turn has ended no foreground call can be running, so any such child still alive is a background shell.
//! - **Copilot CLI**: an async shell is `sh -c __copilot_pid_path=$1; …` under the native `copilot` binary (itself under `node copilot` with an npm install).
//! - **Codex**: commands run in the shared `codex app-server` daemon, not under the pane's `codex` process, and that daemon serves every session,
//!   so the process tree can't say which pane they belong to. Only the TUI footer tells: `N background terminal(s) running · /ps to view`.

/// What one process in the pane's process tree is, judged by its arguments
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Marker {
    /// A Claude Code Bash tool shell
    ClaudeShell,
    /// A Copilot CLI async shell
    CopilotShell,
}

/// Recognize an agent's tool shell by its arguments (argv joined with spaces is fine)
pub fn marker(args: &str) -> Option<Marker> {
    if args.contains("/.claude/shell-snapshots/snapshot-") {
        Some(Marker::ClaudeShell)
    } else if args.contains("__copilot_pid_path=") {
        Some(Marker::CopilotShell)
    } else {
        None
    }
}

/// One process of the pane: pid, parent pid, arguments
#[derive(Debug, Clone)]
pub struct Proc {
    pub pid: u32,
    pub ppid: u32,
    pub argv: Vec<String>,
}

impl Proc {
    fn line(&self) -> String {
        self.argv.join(" ")
    }
}

/// Background work found in a pane
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Background {
    /// Commands we could name (from the process tree), shortened for a tooltip
    pub commands: Vec<String>,
    /// Background commands we only know the number of (Codex's footer)
    pub unnamed: usize,
}

impl Background {
    pub fn count(&self) -> usize {
        self.commands.len() + self.unnamed
    }

    pub fn is_empty(&self) -> bool {
        self.count() == 0
    }
}

/// How deep below the foreground process to look: claude (native) → shell; node → copilot → shell
pub const MAX_DEPTH: usize = 3;

/// The tool shells among the descendants of `root` (at most [`MAX_DEPTH`] levels down; nothing below a tool shell is searched),
/// as (shell pid, what it runs). What it runs is its first child's arguments (`npm start`), or for a shell that has no child the
/// command it was given
pub fn tool_shells(root: u32, procs: &[Proc]) -> Vec<(u32, String)> {
    let mut found = Vec::new();
    let mut level = vec![root];
    for _ in 0..MAX_DEPTH {
        let mut next = Vec::new();
        for p in procs.iter().filter(|p| level.contains(&p.ppid)) {
            match marker(&p.line()) {
                Some(m) => {
                    let child = procs.iter().find(|c| c.ppid == p.pid).map(Proc::line);
                    found.push((p.pid, shorten(&child.unwrap_or_else(|| given_command(m, &p.argv)))));
                }
                None => next.push(p.pid),
            }
        }
        if next.is_empty() {
            break;
        }
        level = next;
    }
    found
}

/// The command a tool shell was asked to run, for a shell whose command hasn't started a child (or was exec'd in place)
fn given_command(m: Marker, argv: &[String]) -> String {
    let line = argv.join(" ");
    match m {
        // zsh -c "source … && eval '<command>' < /dev/null && pwd -P >| …"
        Marker::ClaudeShell => line
            .split_once("eval '")
            .map(|(_, rest)| rest.split("' < /dev/null").next().unwrap_or(rest).replace("'\\''", "'"))
            .unwrap_or(line),
        // sh -c <script> <$0> <pid path> <exit path> <executable> <args…>: the script runs "$3" with the rest
        Marker::CopilotShell => match argv.get(6..) {
            Some(cmd) if !cmd.is_empty() => cmd.join(" "),
            _ => line,
        },
    }
}

/// One line, at most 80 characters
pub fn shorten(command: &str) -> String {
    let one_line = command.split_whitespace().collect::<Vec<_>>().join(" ");
    if one_line.chars().count() > 80 {
        let mut s: String = one_line.chars().take(79).collect();
        s.push('…');
        s
    } else {
        one_line
    }
}

/// Codex's footer under the composer: `1 background terminal running · /ps to view · /stop to close`.
/// Returns the number, or None when no line has it
pub fn codex_background_terminals(lines: &[String]) -> Option<usize> {
    lines.iter().rev().find_map(|line| {
        let lower = line.to_lowercase();
        let at = lower.find(" background terminal")?;
        let tail = &lower[at..];
        if !tail.contains(" running") || !lower.contains("/ps") {
            return None;
        }
        lower[..at].split(|c: char| !c.is_ascii_digit()).rfind(|w| !w.is_empty())?.parse().ok()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(pid: u32, ppid: u32, args: &str) -> Proc {
        Proc { pid, ppid, argv: vec![args.into()] }
    }

    fn argv(pid: u32, ppid: u32, argv: &[&str]) -> Proc {
        Proc { pid, ppid, argv: argv.iter().map(|s| s.to_string()).collect() }
    }

    const CLAUDE_SHELL: &str = "/bin/zsh -c source /Users/me/.claude/shell-snapshots/snapshot-zsh-1797297581815-ig97wj.sh 2>/dev/null || true && \\builtin setopt NO_EXTENDED_GLOB && eval 'npm start' < /dev/null && pwd -P >| /var/folders/x/claude-ab12-cwd";
    const COPILOT_SCRIPT: &str = "__copilot_pid_path=$1; __copilot_exit_path=$2; __copilot_executable=$3; shift 3; \"$__copilot_executable\" \"$@\" & __copilot_pid=$!; printf '%s\\n' \"$__copilot_pid\" > \"$__copilot_pid_path\"";
    const COPILOT_ARGV: [&str; 8] = ["sh", "-c", COPILOT_SCRIPT, "sh", "/tmp/a.pid", "/tmp/a.exit", "sleep", "4343"];

    #[test]
    fn recognizes_markers() {
        assert_eq!(marker(CLAUDE_SHELL), Some(Marker::ClaudeShell));
        assert_eq!(marker(&COPILOT_ARGV.join(" ")), Some(Marker::CopilotShell));
        assert_eq!(marker("node /usr/local/bin/mcp-server"), None);
        assert_eq!(marker("/bin/zsh -l"), None);
    }

    #[test]
    fn claude_background_shell_named_by_its_child() {
        // Real tree from 2026-12-17: claude → zsh -c source …shell-snapshots… → npm start; plus an MCP server that isn't a shell
        let procs = [p(70878, 70330, "claude"), p(21604, 70878, CLAUDE_SHELL), p(21605, 21604, "npm start"), p(300, 70878, "node mcp-server.js")];
        assert_eq!(tool_shells(70878, &procs), vec![(21604, "npm start".to_string())]);
    }

    #[test]
    fn claude_shell_without_child_uses_eval_command() {
        let procs = [p(1, 0, "claude"), p(2, 1, CLAUDE_SHELL)];
        assert_eq!(tool_shells(1, &procs), vec![(2, "npm start".to_string())]);
    }

    #[test]
    fn copilot_shell_two_levels_down() {
        // Real tree from 2026-12-19: node copilot → native copilot → sh -c __copilot_pid_path… → sleep 4343
        let procs = [p(84580, 1, "node copilot"), p(84582, 84580, "copilot"), argv(85077, 84582, &COPILOT_ARGV), p(85078, 85077, "sleep 4343")];
        assert_eq!(tool_shells(84580, &procs), vec![(85077, "sleep 4343".to_string())]);
        let without_child = &procs[..3];
        assert_eq!(tool_shells(84580, without_child), vec![(85077, "sleep 4343".to_string())]);
    }

    #[test]
    fn nothing_below_a_tool_shell_and_nothing_outside_the_pane() {
        // A claude started from inside a Bash call has its own shells; they belong to the inner claude, not counted twice
        let procs = [
            p(1, 0, "claude"),
            p(2, 1, CLAUDE_SHELL),
            p(3, 2, "claude -p hi"),
            p(4, 3, CLAUDE_SHELL),
            p(9, 8, CLAUDE_SHELL), // another pane's claude
        ];
        assert_eq!(tool_shells(1, &procs).len(), 1);
    }

    #[test]
    fn codex_footer() {
        let lines = |s: &str| s.lines().map(String::from).collect::<Vec<_>>();
        assert_eq!(codex_background_terminals(&lines("› \n  1 background terminal running · /ps to view · /stop to close")), Some(1));
        assert_eq!(codex_background_terminals(&lines("  3 background terminals running · /ps to view")), Some(3));
        assert_eq!(codex_background_terminals(&lines("No background terminals running.")), None);
        assert_eq!(codex_background_terminals(&lines("ran 2 background terminal jobs")), None);
    }

    #[test]
    fn shortens() {
        assert_eq!(shorten("npm   run\n dev"), "npm run dev");
        assert_eq!(shorten(&"x".repeat(100)).chars().count(), 80);
    }
}
