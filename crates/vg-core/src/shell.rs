//! Shell selection and zsh integration (ZDOTDIR wrapper).
//!
//! For zsh, write a ZDOTDIR wrapper directory (`~/.config/compassone/shell/`) whose dotfiles first source the user's real
//! `~/.z*`, then append CompassOne's integration. Running it from `.zshrc` means it takes effect **before the first prompt is drawn**, with no flicker.
//! - **Input highlighting**: a `line-pre-redraw` hook colors the command line being typed, reading the color file with the builtin `read` on every redraw (no subprocess),
//!   so color changes in settings apply to all tabs immediately
//! - **Command boundaries**: `preexec`/`precmd` write `C <n>` (followed by the command text on the next line) / `D <n> <exit code>` to `$VG_STATE_FILE`
//!   (zsh builtin redirection, no subprocess); the App polls it to drive accurate status lights.
//!   alacritty_terminal drops OSCs it doesn't recognize, so we can't use OSC 133 like the Swift version; OSC 133 is still emitted so other terminals work too
//!
//! - **Client mode**: `claude` / `codex` become shell functions that add the arguments in `$VG_STATE_FILE.link-<name>`
//!   when that file exists (the pane is bound to a remote client; see `vg-link`), and run the real command unchanged otherwise
//!
//! The wrapper directory is `shell-rs/` rather than the Swift version's `shell/`: both Apps rewrite their own version every time a pane opens, so sharing would make them overwrite each other.

use std::path::{Path, PathBuf};

use crate::paths::config_dir;
use crate::settings::Settings;

/// The shell program to launch
pub fn default_shell() -> String {
    if cfg!(windows) {
        // Prefer pwsh (PowerShell 7); fall back to the system's built-in powershell
        return if which("pwsh.exe") { "pwsh.exe".into() } else { "powershell.exe".into() };
    }
    std::env::var("SHELL")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "/bin/sh".into())
}

fn which(program: &str) -> bool {
    std::env::var_os("PATH")
        .map(|paths| std::env::split_paths(&paths).any(|dir| dir.join(program).is_file()))
        .unwrap_or(false)
}

/// Environment variables added to the shell process (including the zsh ZDOTDIR wrapper)
/// `state_file`: this pane's command-boundary state file (see the module docs)
pub fn shell_environment(shell: &str, settings: &Settings, state_file: &Path) -> Vec<(String, String)> {
    let mut env = vec![
        ("TERM".to_string(), "xterm-256color".to_string()),
        ("COLORTERM".to_string(), "truecolor".to_string()),
        ("TERM_PROGRAM".to_string(), "CompassOne".to_string()),
        ("VG_STATE_FILE".to_string(), state_file.to_string_lossy().into_owned()),
    ];
    let name = Path::new(shell).file_name().and_then(|s| s.to_str()).unwrap_or("");
    if name == "zsh" {
        if let Some(dir) = prepare_zdotdir(settings) {
            env.push(("ZDOTDIR".into(), dir.to_string_lossy().into_owned()));
        }
    }
    env
}

/// Write the ZDOTDIR wrapper and return its path (None on failure; the shell still starts normally, just without integration)
pub fn prepare_zdotdir(settings: &Settings) -> Option<PathBuf> {
    // Make sure the color file exists before the hook reads it
    settings.write_input_color_file().ok()?;
    let dir = config_dir().join("shell-rs");
    std::fs::create_dir_all(&dir).ok()?;
    let color_file = Settings::input_color_file();

    let files = zdotdir_files(&dir, &color_file);
    for (name, content) in files {
        std::fs::write(dir.join(name), content).ok()?;
    }
    Some(dir)
}

fn zdotdir_files(dir: &Path, color_file: &Path) -> [(&'static str, String); 4] {
    let dir = dir.display();
    let color = color_file.display();
    [
        (
            ".zshenv",
            format!("[ -f \"$HOME/.zshenv\" ] && source \"$HOME/.zshenv\"\nZDOTDIR='{dir}'\n"),
        ),
        (".zprofile", "[ -f \"$HOME/.zprofile\" ] && source \"$HOME/.zprofile\"\n".into()),
        (".zlogin", "[ -f \"$HOME/.zlogin\" ] && source \"$HOME/.zlogin\"\n".into()),
        (
            ".zshrc",
            format!(
                r#"[ -f "$HOME/.zshrc" ] && source "$HOME/.zshrc"
# --- CompassOne shell integration (auto-generated; regenerated each launch) ---
export COLORTERM=truecolor
autoload -Uz add-zsh-hook add-zle-hook-widget
_vg_ic(){{ local c; IFS= read -r c < '{color}' 2>/dev/null; region_highlight=("0 ${{#BUFFER}} fg=${{c:-#5CC8FF}}") }}
add-zle-hook-widget line-pre-redraw _vg_ic
typeset -gi _vg_n=0
_vg_pe(){{ print -n '\e]133;C\e\\'; (( ++_vg_n )); [[ -n $VG_STATE_FILE ]] && print -r -- "C $_vg_n"$'\n'"$1" >| $VG_STATE_FILE }}
_vg_pc(){{ local ec=$?; print -n '\e]133;D\e\\'; print -n "\e]7;file://$HOST$PWD\e\\"; [[ -n $VG_STATE_FILE ]] && print -r -- "D $_vg_n $ec" >| $VG_STATE_FILE }}
add-zsh-hook preexec _vg_pe
add-zsh-hook precmd _vg_pc
# Client mode: in a pane bound to a remote computer, CompassOne writes extra arguments (NUL-separated) for claude / codex
# that add its remote tools; `function name` (not `name()`) so a user alias with the same name can't break the definition
_vg_link_run(){{ local f="$VG_STATE_FILE.link-$1"; if [[ -n $VG_STATE_FILE && -s $f ]]; then local -a a; a=("${{(@ps:\0:)$(<$f)}}"); command "$1" "${{a[@]}}" "${{@:2}}"; else command "$@"; fi }}
function claude {{ _vg_link_run claude "$@" }}
function codex {{ _vg_link_run codex "$@" }}
"#
            ),
        ),
    ]
}

/// Safely put a path into a shell command (spaces and quotes won't break the command)
pub fn quote(path: &str) -> String {
    // Single quotes are literal in both POSIX shell and PowerShell; the only difference is how a single quote itself is escaped
    if cfg!(windows) {
        format!("'{}'", path.replace('\'', "''"))
    } else {
        format!("'{}'", path.replace('\'', r"'\''"))
    }
}

/// `cd <dir> && <agent>` (claude / codex / agy / copilot): the action of the frequent-projects menu. This is sent by an explicit user click,
/// so it runs with Enter, which doesn't conflict with the voice safety rule of "never press Enter automatically"
pub fn launch_agent_command(dir: &Path, agent: crate::settings::ProjectAgent) -> String {
    format!("cd {} && {}\r", quote(&dir.to_string_lossy()), agent.command())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn quotes_paths() {
        assert_eq!(quote("/a b/it's"), r"'/a b/it'\''s'");
        use crate::settings::ProjectAgent;
        assert_eq!(launch_agent_command(Path::new("/p q"), ProjectAgent::Claude), "cd '/p q' && claude\r");
        assert_eq!(launch_agent_command(Path::new("/p"), ProjectAgent::Antigravity), "cd '/p' && agy\r");
    }

    #[test]
    fn zshrc_sources_user_rc_and_installs_hooks() {
        let files = zdotdir_files(Path::new("/x/shell"), Path::new("/x/input-color"));
        let zshrc = &files[3].1;
        assert!(zshrc.starts_with("[ -f \"$HOME/.zshrc\" ] && source"));
        assert!(zshrc.contains("read -r c < '/x/input-color'"));
        assert!(zshrc.contains("${#BUFFER}"));
        assert!(zshrc.contains(r"'\e]133;C\e\\'"));
        assert!(zshrc.contains(r#"print -r -- "C $_vg_n"$'\n'"$1" >| $VG_STATE_FILE"#));
        assert!(zshrc.contains(r#"_vg_pc(){ local ec=$?;"#));
        assert!(zshrc.contains(r#"print -r -- "D $_vg_n $ec" >| $VG_STATE_FILE"#));
        assert!(files[0].1.contains("ZDOTDIR='/x/shell'"));
        assert!(zshrc.contains(r#"a=("${(@ps:\0:)$(<$f)}")"#), "{zshrc}");
        assert!(zshrc.contains("function claude { _vg_link_run claude \"$@\" }"));
    }
}
