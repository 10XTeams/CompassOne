//! Watched files: cheap mtime + size checks, a parse only when either changed, and a short history of snapshots per file.
//! Shared by every pane: two panes watching the same file read it once.

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::Value;

use super::diff::{diff, Changes};

/// Snapshots kept per file
pub const HISTORY: usize = 20;
/// Larger files aren't parsed (a watch window isn't the place for them)
pub const MAX_BYTES: u64 = 4 * 1024 * 1024;
pub const INTERVAL: Duration = Duration::from_millis(500);

#[derive(Debug, Clone)]
pub struct Snapshot {
    pub value: Arc<Value>,
    /// Wall-clock time the change was seen (Unix ms)
    pub at_ms: i64,
    /// For highlight fading
    pub seen: Instant,
    /// Changes from the previous snapshot; empty for the first one
    pub changes: Changes,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Status {
    Ok,
    Missing,
    /// Couldn't parse (probably caught mid-write); the last good value is kept
    Partial(String),
    TooBig(u64),
}

#[derive(Debug)]
pub struct FileState {
    pub status: Status,
    /// Oldest first
    pub history: VecDeque<Snapshot>,
    stamp: Option<(SystemTime, u64)>,
}

impl FileState {
    pub fn latest(&self) -> Option<&Snapshot> {
        self.history.back()
    }
    /// Time of the last change after the first read (the first read isn't a change)
    pub fn last_change_ms(&self) -> Option<i64> {
        (self.history.len() > 1).then(|| self.history.back().map(|s| s.at_ms)).flatten()
    }
}

#[derive(Default)]
pub struct Poller {
    files: HashMap<PathBuf, FileState>,
    last: Option<Instant>,
}

pub fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

impl Poller {
    /// Whether a poll is due (call once per frame; returns true at most every `INTERVAL`)
    pub fn due(&mut self) -> bool {
        let now = Instant::now();
        if self.last.is_some_and(|l| now.duration_since(l) < INTERVAL) {
            return false;
        }
        self.last = Some(now);
        true
    }

    /// Check these files now. Files no longer listed are dropped. Returns whether any value changed
    pub fn poll<'a>(&mut self, paths: impl IntoIterator<Item = &'a Path>) -> bool {
        let mut keep = std::collections::HashSet::new();
        let mut changed = false;
        for p in paths {
            keep.insert(p.to_path_buf());
            changed |= self.check(p);
        }
        self.files.retain(|p, _| keep.contains(p));
        changed
    }

    pub fn get(&self, path: &Path) -> Option<&FileState> {
        self.files.get(path)
    }

    /// Check one file; returns whether a new snapshot with changes was added
    pub fn check(&mut self, path: &Path) -> bool {
        let st = self.files.entry(path.to_path_buf()).or_insert_with(|| FileState { status: Status::Missing, history: VecDeque::new(), stamp: None });
        let meta = match std::fs::metadata(path) {
            Ok(m) if m.is_file() => m,
            _ => {
                st.status = Status::Missing;
                st.stamp = None;
                return false;
            }
        };
        let stamp = (meta.modified().unwrap_or(UNIX_EPOCH), meta.len());
        if st.stamp == Some(stamp) {
            return false;
        }
        if stamp.1 > MAX_BYTES {
            st.stamp = Some(stamp);
            st.status = Status::TooBig(stamp.1);
            return false;
        }
        let parsed = std::fs::read(path).map_err(|e| e.to_string()).and_then(|b| serde_json::from_slice::<Value>(&b).map_err(|e| e.to_string()));
        match parsed {
            Ok(v) => {
                st.stamp = Some(stamp);
                st.status = Status::Ok;
                let changes = match st.history.back() {
                    Some(prev) if *prev.value == v => return false,
                    Some(prev) => diff(&prev.value, &v),
                    None => Changes::new(),
                };
                let changed = !changes.is_empty();
                st.history.push_back(Snapshot { value: Arc::new(v), at_ms: now_ms(), seen: Instant::now(), changes });
                while st.history.len() > HISTORY {
                    st.history.pop_front();
                }
                changed
            }
            Err(e) => {
                // Don't remember the stamp: retry on the next poll even if the file doesn't change again
                st.status = Status::Partial(e);
                false
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tracks_changes_and_keeps_last_good_value() {
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("a.json");
        let mut p = Poller::default();
        assert!(!p.poll([f.as_path()]));
        assert_eq!(p.get(&f).unwrap().status, Status::Missing);

        std::fs::write(&f, r#"{"x": 1}"#).unwrap();
        assert!(!p.poll([f.as_path()]), "the first read is a baseline, not a change");
        assert_eq!(p.get(&f).unwrap().history.len(), 1);

        std::fs::write(&f, r#"{"x": 2, "y": 0}"#).unwrap();
        assert!(p.poll([f.as_path()]));
        let st = p.get(&f).unwrap();
        assert_eq!(st.history.len(), 2);
        assert_eq!(st.latest().unwrap().changes.len(), 2);
        assert!(st.last_change_ms().is_some());

        std::fs::write(&f, r#"{"x": 3"#).unwrap();
        assert!(!p.poll([f.as_path()]));
        let st = p.get(&f).unwrap();
        assert!(matches!(st.status, Status::Partial(_)));
        assert_eq!(st.latest().unwrap().value["x"], 2);

        // Rewritten with the same content: no new snapshot
        std::fs::write(&f, r#"{"x": 2, "y": 0}"#).unwrap();
        assert!(!p.poll([f.as_path()]));
        assert_eq!(p.get(&f).unwrap().history.len(), 2);

        assert!(!p.poll(std::iter::empty()));
        assert!(p.get(&f).is_none(), "unlisted files are dropped");
    }
}
