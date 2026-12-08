//! JSON watch: like a debugger's watch window, for the JSON files agents / skills read and write while they run.
//! Design in `backlog/json-watch.md`.
//!
//! - `jpath`: paths inside a document (`a.b[0].c`, `[*]`); `diff`: what changed between two versions;
//!   `poll`: mtime-checked reads and per-file history.
//! - Watch items belong to a project root and are stored in the config directory (`json-watch.json`), never in the project.
//!   Item files are relative to that root and may use `{dir}` (the folder picked in the panel header) and `*` wildcards.

pub mod diff;
pub mod discover;
pub mod jpath;
pub mod poll;
pub mod transcript;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

pub const DIR_VAR: &str = "{dir}";

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct WatchItem {
    /// Relative to the project root; may contain `{dir}` and `*`
    pub file: String,
    /// JSON path inside the file; empty = the whole document
    pub path: String,
    /// Group shown in the panel: the agent / skill it was added from, or empty for "manual"
    pub group: String,
}

impl WatchItem {
    /// Display name: the path if there is one, otherwise the file name
    pub fn label(&self) -> String {
        if !self.path.is_empty() {
            return self.path.clone();
        }
        self.file.replace("{dir}/", "")
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct ProjectWatch {
    /// Folder substituted for `{dir}`, relative to the project root ("" = the root itself)
    pub dir: String,
    pub items: Vec<WatchItem>,
    pub collapsed_groups: BTreeSet<String>,
}

impl ProjectWatch {
    /// Add an item unless an identical one is already there; returns whether it was added
    pub fn add(&mut self, item: WatchItem) -> bool {
        if self.items.contains(&item) {
            return false;
        }
        self.items.push(item);
        true
    }

    /// Groups in first-appearance order
    pub fn groups(&self) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for it in &self.items {
            if !out.contains(&it.group) {
                out.push(it.group.clone());
            }
        }
        out
    }
}

/// Every project's watch list, keyed by the project root's absolute path
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WatchStore {
    pub projects: BTreeMap<String, ProjectWatch>,
}

pub fn store_file() -> PathBuf {
    crate::paths::config_dir().join("json-watch.json")
}

impl WatchStore {
    pub fn load() -> WatchStore {
        Self::load_from(&store_file())
    }

    pub fn load_from(path: &Path) -> WatchStore {
        std::fs::read_to_string(path).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
    }

    pub fn save(&self) -> std::io::Result<()> {
        if crate::settings::saving_disabled() {
            return Ok(());
        }
        self.save_to(&store_file())
    }

    pub fn save_to(&self, path: &Path) -> std::io::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let json = serde_json::to_string_pretty(self).map_err(std::io::Error::other)?;
        std::fs::write(path, json)
    }

    pub fn project(&self, root: &Path) -> Option<&ProjectWatch> {
        self.projects.get(&root.to_string_lossy().into_owned())
    }

    pub fn project_mut(&mut self, root: &Path) -> &mut ProjectWatch {
        self.projects.entry(root.to_string_lossy().into_owned()).or_default()
    }
}

/// The project a working directory belongs to: the nearest ancestor (or itself) with `.git` or `.claude`; otherwise the directory itself.
/// The home directory doesn't count (`~/.claude` is Claude's own config, not a project)
pub fn project_root(cwd: &Path) -> PathBuf {
    let home = crate::paths::home_dir();
    for d in cwd.ancestors() {
        if d == home {
            break;
        }
        if d.join(".git").exists() || d.join(".claude").is_dir() {
            return d.to_path_buf();
        }
    }
    cwd.to_path_buf()
}

/// Substitute `{dir}` into an item's file pattern
pub fn substitute_dir(file: &str, dir: &str) -> String {
    let dir = dir.trim_matches('/');
    if dir.is_empty() {
        file.replace("{dir}/", "").replace(DIR_VAR, "")
    } else {
        file.replace(DIR_VAR, dir)
    }
}

/// Files an item pattern stands for right now (relative to `root`; `*` / `?` per path component), sorted.
/// A pattern without wildcards always yields its one path, existing or not, so the panel can say "doesn't exist yet"
pub fn resolve(root: &Path, dir: &str, file: &str) -> Vec<PathBuf> {
    let rel = substitute_dir(file, dir);
    let rel = rel.trim_start_matches("./");
    let full = if Path::new(rel).is_absolute() { PathBuf::from(rel) } else { root.join(rel) };
    if !rel.contains(['*', '?']) {
        return vec![full];
    }
    let mut cur = vec![PathBuf::new()];
    for comp in full.components() {
        let part = comp.as_os_str().to_string_lossy();
        let mut next = Vec::new();
        if part.contains(['*', '?']) {
            for base in &cur {
                let Ok(rd) = std::fs::read_dir(base) else { continue };
                let mut names: Vec<String> = rd.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
                names.sort();
                for n in names {
                    if !n.starts_with('.') && wildcard(&part, &n) {
                        next.push(base.join(n));
                    }
                }
            }
        } else {
            next = cur.iter().map(|b| b.join(comp.as_os_str())).collect();
        }
        cur = next;
    }
    cur.retain(|p| p.is_file());
    cur
}

/// `*` matches any run of characters, `?` one character
pub fn wildcard(pat: &str, s: &str) -> bool {
    let (p, s): (Vec<char>, Vec<char>) = (pat.chars().collect(), s.chars().collect());
    let (mut pi, mut si, mut star, mut mark) = (0, 0, None, 0);
    while si < s.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == s[si]) {
            pi += 1;
            si += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some(pi);
            mark = si;
            pi += 1;
        } else if let Some(st) = star {
            pi = st + 1;
            mark += 1;
            si = mark;
        } else {
            return false;
        }
    }
    p[pi..].iter().all(|&c| c == '*')
}

/// Folders offered for `{dir}`: the root itself ("") and its non-hidden subfolders, those holding JSON files first
pub fn dir_candidates(root: &Path) -> Vec<String> {
    let Ok(rd) = std::fs::read_dir(root) else { return vec![String::new()] };
    let mut dirs: Vec<(bool, String)> = rd
        .flatten()
        .filter(|e| e.path().is_dir())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| !n.starts_with('.'))
        .map(|n| {
            let has_json = std::fs::read_dir(root.join(&n))
                .map(|rd| rd.flatten().any(|e| e.path().extension().is_some_and(|x| x == "json")))
                .unwrap_or(false);
            (!has_json, n)
        })
        .collect();
    dirs.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.to_lowercase().cmp(&b.1.to_lowercase())));
    std::iter::once(String::new()).chain(dirs.into_iter().map(|(_, n)| n)).collect()
}

/// A path relative to the root for display (falls back to the full path)
pub fn rel_display(root: &Path, p: &Path) -> String {
    p.strip_prefix(root).map(|r| r.to_string_lossy().into_owned()).unwrap_or_else(|_| p.to_string_lossy().into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wildcard_matches() {
        assert!(wildcard("P*", "P01"));
        assert!(wildcard("*.json", "cast.json"));
        assert!(wildcard("G?-*.json", "G3-grade.json"));
        assert!(!wildcard("P*", "C01"));
        assert!(wildcard("*", ""));
    }

    #[test]
    fn resolves_dir_and_globs() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path();
        for p in ["S1/source/P01/cast.json", "S1/source/P02/cast.json", "S1/source/P02/other.json", "S1/shot.json", "S2/shot.json"] {
            std::fs::create_dir_all(root.join(p).parent().unwrap()).unwrap();
            std::fs::write(root.join(p), "{}").unwrap();
        }
        let got = resolve(root, "S1", "{dir}/source/P*/cast.json");
        assert_eq!(got, vec![root.join("S1/source/P01/cast.json"), root.join("S1/source/P02/cast.json")]);
        assert_eq!(resolve(root, "S2", "{dir}/shot.json"), vec![root.join("S2/shot.json")]);
        assert_eq!(resolve(root, "", "{dir}/S1/shot.json"), vec![root.join("S1/shot.json")]);
        assert_eq!(resolve(root, "S9", "{dir}/shot.json"), vec![root.join("S9/shot.json")], "no wildcard: kept even if missing");
        assert!(resolve(root, "S9", "{dir}/*.json").is_empty());
        let c = dir_candidates(root);
        assert_eq!(c[0], "");
        assert!(c.contains(&"S1".to_string()));
    }

    #[test]
    fn project_root_finds_marker() {
        let t = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(t.path().join("p/.claude")).unwrap();
        std::fs::create_dir_all(t.path().join("p/a/b")).unwrap();
        assert_eq!(project_root(&t.path().join("p/a/b")), t.path().join("p"));
        assert_eq!(project_root(&t.path().join("q")), t.path().join("q"));
    }

    #[test]
    fn store_round_trips_and_dedupes() {
        let t = tempfile::tempdir().unwrap();
        let f = t.path().join("w.json");
        let mut s = WatchStore::default();
        let pw = s.project_mut(Path::new("/x"));
        assert!(pw.add(WatchItem { file: "{dir}/shot.json".into(), path: "grade".into(), group: "g".into() }));
        assert!(!pw.add(WatchItem { file: "{dir}/shot.json".into(), path: "grade".into(), group: "g".into() }));
        pw.dir = "S1".into();
        s.save_to(&f).unwrap();
        assert_eq!(WatchStore::load_from(&f), s);
    }
}
