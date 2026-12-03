//! Hotwords: proper nouns fed into the Whisper prompt so words like "CompassOne", "cargo" and "main.rs" stop being misheard as homophones.
//!
//! There are two sources, both collected the moment recording starts (live captions and final recognition use the same set):
//! - **Automatic** (`voice-hotwords-auto`, on by default): file and folder names in the current directory (skipping hidden items and all-digit names),
//!   plus the git branch name. You're working in this directory, so what you say is likely these names.
//! - **Manual** (`voice-hotwords`, comma-separated): names of projects, colleagues and tools; long-lived.
//!
//! The Whisper prompt has only a 224-token window, so the total is capped; manual words go first, automatic words longest name first
//! (the model already knows short names like `src`; only long names need hinting).

use std::path::{Path, PathBuf};

/// At most this many automatic hotwords; at most this many characters overall
pub const MAX_AUTO_WORDS: usize = 30;
pub const MAX_TOTAL_CHARS: usize = 400;

/// Collect hotwords: manual list + (when automatic is on) directory entries and the branch name. Deduped, capped
pub fn collect(cwd: Option<&Path>, manual: &[String], auto: bool) -> Vec<String> {
    let mut words: Vec<String> = manual.iter().map(|w| w.trim().to_string()).filter(|w| !w.is_empty()).collect();
    if auto {
        if let Some(dir) = cwd {
            if let Some(branch) = git_branch(dir) {
                words.push(branch);
            }
            words.extend(directory_names(dir, MAX_AUTO_WORDS));
        }
    }
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    let mut total = 0usize;
    for w in words {
        if !seen.insert(w.to_lowercase()) {
            continue;
        }
        total += w.chars().count() + 2;
        if total > MAX_TOTAL_CHARS {
            break;
        }
        out.push(w);
    }
    out
}

/// Names in the directory worth using as hotwords: skips hidden items, all-digit / all-symbol names and too-short ones (the model already knows <= 2 chars);
/// longest first, at most `limit`
pub fn directory_names(dir: &Path, limit: usize) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut names: Vec<String> = entries
        .filter_map(|e| e.ok())
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| !n.starts_with('.'))
        .filter(|n| n.chars().count() > 2)
        .filter(|n| n.chars().any(|c| c.is_alphabetic()))
        .collect();
    names.sort_by(|a, b| b.chars().count().cmp(&a.chars().count()).then_with(|| a.cmp(b)));
    names.truncate(limit);
    names
}

/// Current git branch name (reads `.git/HEAD`, no subprocess; supports a worktree's `.git` file). Detached HEAD returns None
pub fn git_branch(dir: &Path) -> Option<String> {
    let git_dir = find_git_dir(dir)?;
    let head = std::fs::read_to_string(git_dir.join("HEAD")).ok()?;
    let rest = head.trim().strip_prefix("ref: refs/heads/")?;
    (!rest.is_empty()).then(|| rest.to_string())
}

/// Walk up from `dir` looking for `.git`; when it's a file (worktree / submodule), read the `gitdir:` in it
fn find_git_dir(dir: &Path) -> Option<PathBuf> {
    for d in dir.ancestors() {
        let dot = d.join(".git");
        if dot.is_dir() {
            return Some(dot);
        }
        if dot.is_file() {
            let text = std::fs::read_to_string(&dot).ok()?;
            let target = text.trim().strip_prefix("gitdir:")?.trim();
            let path = PathBuf::from(target);
            return Some(if path.is_absolute() { path } else { d.join(path) });
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collects_branch_and_names_with_caps() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        std::fs::create_dir(root.join(".git")).unwrap();
        std::fs::write(root.join(".git/HEAD"), "ref: refs/heads/loader-panel\n").unwrap();
        std::fs::create_dir(root.join("crates")).unwrap();
        std::fs::write(root.join("Cargo.toml"), "").unwrap();
        std::fs::write(root.join("README.zh-CN.md"), "").unwrap();
        std::fs::write(root.join("ab"), "").unwrap(); // too short
        std::fs::write(root.join("2026"), "").unwrap(); // all digits
        std::fs::write(root.join(".hidden"), "").unwrap();

        let words = collect(Some(root), &["CompassOne".into(), " ".into(), "compassone".into()], true);
        assert_eq!(words[0], "CompassOne");
        assert_eq!(words[1], "loader-panel");
        assert_eq!(&words[2..], &["README.zh-CN.md", "Cargo.toml", "crates"]);
        assert_eq!(words.len(), 5);

        // With automatic off only the manual ones remain
        assert_eq!(collect(Some(root), &["x".into()], false), vec!["x".to_string()]);
    }

    #[test]
    fn git_worktree_file_and_detached_head() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        std::fs::create_dir_all(root.join("real/worktrees/w1")).unwrap();
        std::fs::write(root.join("real/worktrees/w1/HEAD"), "ref: refs/heads/feature/x\n").unwrap();
        std::fs::create_dir(root.join("wt")).unwrap();
        std::fs::write(root.join("wt/.git"), format!("gitdir: {}\n", root.join("real/worktrees/w1").display())).unwrap();
        assert_eq!(git_branch(&root.join("wt")).as_deref(), Some("feature/x"));

        std::fs::write(root.join("real/worktrees/w1/HEAD"), "0123abcd\n").unwrap();
        assert_eq!(git_branch(&root.join("wt")), None);
        assert_eq!(git_branch(Path::new("/nonexistent/dir")), None);
    }

    #[test]
    fn total_chars_cap() {
        let manual: Vec<String> = (0..100).map(|i| format!("word-number-{i:03}")).collect();
        let words = collect(None, &manual, false);
        let total: usize = words.iter().map(|w| w.chars().count() + 2).sum();
        assert!(total <= MAX_TOTAL_CHARS);
        assert!(words.len() < 100);
    }
}
