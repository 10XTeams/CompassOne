//! Instruction files for coding agents: Claude Code reads `CLAUDE.md`, Codex (and most other agents) read `AGENTS.md`.
//! Picks which file to open from the CLI running in the pane, and keeps reusable templates in
//! `~/.config/compassone/templates/agent-docs/<name>.md`. Only file logic here; the editor UI is `vg-app/src/agent_docs_panel.rs`.

use std::path::{Path, PathBuf};

use crate::i18n::t;
use crate::paths;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Agent {
    Claude,
    Codex,
}

impl Agent {
    pub const ALL: [Agent; 2] = [Agent::Claude, Agent::Codex];

    pub fn file_name(self) -> &'static str {
        match self {
            Agent::Claude => "CLAUDE.md",
            Agent::Codex => "AGENTS.md",
        }
    }

    /// The user-wide file, applied to every project
    pub fn global_file(self) -> PathBuf {
        let home = paths::home_dir();
        match self {
            Agent::Claude => home.join(".claude").join("CLAUDE.md"),
            Agent::Codex => home.join(".codex").join("AGENTS.md"),
        }
    }

    /// Recognize the agent from a program: an executable path (`~/.local/share/claude/versions/2.1.0`, `/opt/homebrew/bin/codex`)
    /// or a command line typed at the shell (`claude --resume`, `npx @openai/codex`). None = some other program
    pub fn detect(program: &str) -> Option<Agent> {
        let lower = program.to_lowercase();
        // Path: any component naming the agent counts (the native claude install's file name is just a version number)
        if lower.contains('/') && !lower.contains(' ') {
            if lower.split('/').any(|c| matches!(c, "claude" | ".claude" | "claude-code")) {
                return Some(Agent::Claude);
            }
            if lower.split('/').any(|c| c == "codex" || c == "@openai") {
                return Some(Agent::Codex);
            }
            return None;
        }
        // Command line: skip env assignments and launchers, then look at the program word
        let words = lower.split_whitespace().filter(|w| !w.contains('='));
        for word in words {
            let name = word.rsplit('/').next().unwrap_or(word);
            match name {
                "npx" | "bunx" | "pnpx" | "exec" | "command" | "nohup" | "env" | "sudo" | "time" => continue,
                n if n.starts_with('-') => continue,
                "claude" | "claude-code" | "@anthropic-ai/claude-code" => return Some(Agent::Claude),
                "codex" | "@openai/codex" => return Some(Agent::Codex),
                _ => return None,
            }
        }
        None
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Scope {
    /// The project's file (next to the code, usually committed)
    Project,
    /// The user-wide file under the home directory
    Global,
}

/// The file to edit for this agent and scope. `dir` is the CLI's working directory.
/// Project scope: the nearest existing file walking up from `dir` to the repository root (Claude and Codex both read those);
/// if there is none yet, a new one at the repository root, or at `dir` outside a repository
pub fn target(agent: Agent, scope: Scope, dir: Option<&Path>) -> Option<PathBuf> {
    match scope {
        Scope::Global => Some(agent.global_file()),
        Scope::Project => {
            let dir = dir?;
            let root = repo_root(dir);
            for d in dir.ancestors() {
                let f = d.join(agent.file_name());
                if f.is_file() {
                    return Some(f);
                }
                if Some(d) == root.as_deref() {
                    break;
                }
            }
            Some(root.unwrap_or_else(|| dir.to_path_buf()).join(agent.file_name()))
        }
    }
}

/// Nearest ancestor (including `dir`) containing `.git`
fn repo_root(dir: &Path) -> Option<PathBuf> {
    dir.ancestors().find(|d| d.join(".git").exists()).map(Path::to_path_buf)
}

/// Read a file; a missing file is empty (it will be created on save)
pub fn read(path: &Path) -> std::io::Result<String> {
    match std::fs::read_to_string(path) {
        Ok(s) => Ok(s),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(e) => Err(e),
    }
}

/// Write via a temp file + rename so a crash never leaves half a file
pub fn write(path: &Path, text: &str) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("md.compassone-tmp");
    std::fs::write(&tmp, text)?;
    std::fs::rename(&tmp, path)
}

// MARK: Templates

pub fn templates_dir() -> PathBuf {
    paths::config_dir().join("templates").join("agent-docs")
}

/// Template names (file stems), sorted case-insensitively
pub fn list_templates(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let path = e.path();
            (path.extension().is_some_and(|x| x == "md") && path.is_file())
                .then(|| path.file_stem()?.to_str().map(str::to_string))
                .flatten()
        })
        .collect();
    names.sort_by_key(|n| n.to_lowercase());
    names
}

/// Turn what the user typed into a safe file stem: path separators and control characters removed, trimmed, at most 60 characters
pub fn sanitize_name(name: &str) -> Option<String> {
    let clean: String = name
        .chars()
        .filter(|c| !c.is_control())
        .map(|c| if matches!(c, '/' | '\\' | ':') { '-' } else { c })
        .take(60)
        .collect();
    let clean = clean.trim().trim_start_matches('.').trim().to_string();
    (!clean.is_empty()).then_some(clean)
}

pub fn template_path(dir: &Path, name: &str) -> Option<PathBuf> {
    sanitize_name(name).map(|n| dir.join(format!("{n}.md")))
}

pub fn save_template(dir: &Path, name: &str, text: &str) -> std::io::Result<PathBuf> {
    let path = template_path(dir, name)
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidInput, t("模板名不能为空", "Template name can't be empty")))?;
    write(&path, text)?;
    Ok(path)
}

pub fn load_template(dir: &Path, name: &str) -> std::io::Result<String> {
    let path = template_path(dir, name).ok_or_else(|| std::io::Error::from(std::io::ErrorKind::NotFound))?;
    std::fs::read_to_string(path)
}

pub fn delete_template(dir: &Path, name: &str) -> std::io::Result<()> {
    let path = template_path(dir, name).ok_or_else(|| std::io::Error::from(std::io::ErrorKind::NotFound))?;
    std::fs::remove_file(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_agent_from_paths_and_commands() {
        assert_eq!(Agent::detect("/Users/a/.local/share/claude/versions/2.1.3"), Some(Agent::Claude));
        assert_eq!(Agent::detect("/opt/homebrew/bin/codex"), Some(Agent::Codex));
        assert_eq!(Agent::detect("/opt/homebrew/bin/node"), None);
        assert_eq!(Agent::detect("claude --resume"), Some(Agent::Claude));
        assert_eq!(Agent::detect("FOO=1 codex exec hi"), Some(Agent::Codex));
        assert_eq!(Agent::detect("npx @openai/codex"), Some(Agent::Codex));
        assert_eq!(Agent::detect("npx -y @anthropic-ai/claude-code"), Some(Agent::Claude));
        assert_eq!(Agent::detect("vim CLAUDE.md"), None);
        assert_eq!(Agent::detect("git status"), None);
    }

    #[test]
    fn project_target_prefers_existing_file_up_to_repo_root() {
        let tmp = std::env::temp_dir().join(format!("cmp-agent-docs-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let repo = tmp.join("repo");
        let sub = repo.join("a").join("b");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        // None yet: new file at the repo root
        assert_eq!(target(Agent::Claude, Scope::Project, Some(&sub)), Some(repo.join("CLAUDE.md")));
        // A nearer one wins
        std::fs::write(repo.join("a").join("CLAUDE.md"), "x").unwrap();
        assert_eq!(target(Agent::Claude, Scope::Project, Some(&sub)), Some(repo.join("a").join("CLAUDE.md")));
        // A file above the repo root doesn't count
        std::fs::write(tmp.join("AGENTS.md"), "x").unwrap();
        assert_eq!(target(Agent::Codex, Scope::Project, Some(&sub)), Some(repo.join("AGENTS.md")));
        assert_eq!(target(Agent::Codex, Scope::Project, None), None);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn templates_round_trip() {
        let dir = std::env::temp_dir().join(format!("cmp-agent-tpl-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        assert!(list_templates(&dir).is_empty());
        save_template(&dir, " Rust 项目 ", "# rules").unwrap();
        save_template(&dir, "a/b", "x").unwrap();
        assert!(save_template(&dir, "  ", "x").is_err());
        assert_eq!(list_templates(&dir), ["a-b", "Rust 项目"]);
        assert_eq!(load_template(&dir, "Rust 项目").unwrap(), "# rules");
        delete_template(&dir, "a-b").unwrap();
        assert_eq!(list_templates(&dir), ["Rust 项目"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_file_reads_empty_and_write_creates_dirs() {
        let dir = std::env::temp_dir().join(format!("cmp-agent-rw-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let f = dir.join("x").join("CLAUDE.md");
        assert_eq!(read(&f).unwrap(), "");
        write(&f, "hi").unwrap();
        assert_eq!(read(&f).unwrap(), "hi");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
