//! Reads the context usage of a Claude Code session in a pane, from claude's own transcript.
//!
//! Claude Code appends every record to `~/.claude/projects/<dir name derived from cwd>/<session>.jsonl`, and every assistant
//! record carries that request's `usage`. Better than scraping the TUI: no API cost, no pane cooperation needed, and it won't break when claude changes its UI.
//! The cost is not seeing in-flight requests -- records are written after the response completes, so the reading lags the live session by one turn.
//!
//! Incremental file consumption (`offset` + `carry`): read the whole file the first time (model info is near the start), then only newly appended bytes.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use serde_json::Value;

use crate::paths::home_dir;

pub const STANDARD_LIMIT: u64 = 200_000;
pub const LONG_LIMIT: u64 = 1_000_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContextUsage {
    /// Prompt + output tokens of the last request, roughly what the next request will carry
    pub tokens: u64,
    /// Context window: 200K, or 1M when the model in the transcript has `[1m]`
    pub limit: u64,
    pub model: Option<String>,
    pub session_id: Option<String>,
    pub transcript: PathBuf,
    /// Time of the most recent request (Unix ms); the cache countdown is measured from here
    pub last_request_ms: Option<i64>,
    /// Cache lifetime: 1 hour if this session ever wrote a 1-hour cache, otherwise 5 minutes
    pub cache_ttl_ms: i64,
}

impl ContextUsage {
    /// Milliseconds left on the cache; negative once expired, None if unknown
    pub fn cache_left_ms(&self, now_ms: i64) -> Option<i64> {
        self.last_request_ms.map(|t| t + self.cache_ttl_ms - now_ms)
    }

    pub fn fraction(&self) -> f64 {
        if self.limit == 0 {
            0.0
        } else {
            (self.tokens as f64 / self.limit as f64).min(1.0)
        }
    }

    pub fn percent(&self) -> u32 {
        (self.fraction() * 100.0).round() as u32
    }

    /// "65K / 1M"
    pub fn short(&self) -> String {
        format!("{} / {}", compact(self.tokens), compact(self.limit))
    }
}

pub fn compact(n: u64) -> String {
    if n >= 1_000_000 {
        let m = n as f64 / 1_000_000.0;
        return if m >= 10.0 || m == m.round() {
            format!("{}M", m.round() as u64)
        } else {
            format!("{m:.1}M")
        };
    }
    if n >= 1_000 {
        return format!("{}K", (n as f64 / 1_000.0).round() as u64);
    }
    n.to_string()
}

#[derive(Debug, Default)]
pub struct UsageWatcher {
    path: Option<PathBuf>,
    offset: u64,
    carry: Vec<u8>,
    tokens: Option<u64>,
    model: Option<String>,
    /// Model attachment from the transcript; unlike `message.model`, it keeps the `[1m]` suffix
    model_id: Option<String>,
    session_id: Option<String>,
    last_request_ms: Option<i64>,
    uses_1h: bool,
    projects_root: Option<PathBuf>,
}

impl UsageWatcher {
    /// For tests: set the projects root directory
    pub fn with_projects_root(root: PathBuf) -> UsageWatcher {
        UsageWatcher { projects_root: Some(root), ..UsageWatcher::default() }
    }

    fn root(&self) -> PathBuf {
        self.projects_root
            .clone()
            .unwrap_or_else(|| home_dir().join(".claude").join("projects"))
    }

    /// Poll the transcript of the Claude Code session under `directory`; `None` (foreground isn't claude) clears the reading
    pub fn refresh(&mut self, directory: Option<&Path>) -> Option<ContextUsage> {
        let Some(directory) = directory else {
            self.reset(false);
            return None;
        };
        let root = self.root();
        let newest = project_directories(&root, directory)
            .iter()
            .filter_map(|d| newest_transcript(d))
            .max_by_key(|(_, modified)| *modified)
            .map(|(p, _)| p);
        let Some(file) = newest else {
            self.reset(false);
            return None;
        };
        if self.path.as_ref() != Some(&file) {
            self.reset(false);
            self.path = Some(file.clone());
        }
        self.consume_new_bytes(&file);
        self.reading()
    }

    fn consume_new_bytes(&mut self, file: &Path) {
        let Ok(mut f) = File::open(file) else { return };
        let Ok(size) = f.seek(SeekFrom::End(0)) else { return };
        // File shorter than the cursor: it's not the same file anymore (rotated/rewritten), start over
        if size < self.offset {
            self.reset(true);
        }
        if size == self.offset || f.seek(SeekFrom::Start(self.offset)).is_err() {
            return;
        }
        let mut fresh = Vec::new();
        if f.read_to_end(&mut fresh).is_err() || fresh.is_empty() {
            return;
        }
        self.offset += fresh.len() as u64;

        let mut data = std::mem::take(&mut self.carry);
        data.extend_from_slice(&fresh);
        let mut start = 0;
        while let Some(pos) = data[start..].iter().position(|b| *b == b'\n') {
            self.consume(&data[start..start + pos]);
            start += pos + 1;
        }
        // After the last newline is a record claude is still writing; keep it for next time
        self.carry = data[start..].to_vec();
    }

    fn consume(&mut self, line: &[u8]) {
        if line.len() <= 2 {
            return;
        }
        let Ok(text) = std::str::from_utf8(line) else { return };
        // Filter by substring first: parsing a multi-MB transcript as JSON line by line costs more than everything else combined
        if !text.contains("\"usage\"") && !text.contains("\"modelId\"") {
            return;
        }
        let Ok(record) = serde_json::from_str::<Value>(text) else { return };

        let is_assistant = record.get("type").and_then(Value::as_str) == Some("assistant");
        // Sub-agent turns count toward their own context, not this session's
        let sidechain = record.get("isSidechain").and_then(Value::as_bool) == Some(true);
        if is_assistant && !sidechain {
            if let Some(usage) = record.pointer("/message/usage") {
                let field = |k: &str| usage.get(k).and_then(Value::as_u64).unwrap_or(0);
                self.tokens = Some(
                    field("input_tokens")
                        + field("cache_creation_input_tokens")
                        + field("cache_read_input_tokens")
                        + field("output_tokens"),
                );
                if let Some(m) = record.pointer("/message/model").and_then(Value::as_str) {
                    self.model = Some(m.to_string());
                }
                if let Some(s) = record.get("sessionId").and_then(Value::as_str) {
                    self.session_id = Some(s.to_string());
                }
                if let Some(t) = record.get("timestamp").and_then(Value::as_str).and_then(crate::insights::time::parse_rfc3339_ms) {
                    self.last_request_ms = Some(t);
                }
                if usage.pointer("/cache_creation/ephemeral_1h_input_tokens").and_then(Value::as_u64).unwrap_or(0) > 0 {
                    self.uses_1h = true;
                }
            }
        }

        if let Some(att) = record.get("attachment") {
            if att.get("type").and_then(Value::as_str) == Some("model") {
                if let Some(id) = att.pointer("/identity/modelId").and_then(Value::as_str) {
                    self.model_id = Some(id.to_string());
                }
            }
        }
    }

    fn reading(&self) -> Option<ContextUsage> {
        let tokens = self.tokens?;
        Some(ContextUsage {
            tokens,
            limit: self.limit(tokens),
            model: self.model_id.clone().or_else(|| self.model.clone()),
            session_id: self.session_id.clone(),
            transcript: self.path.clone()?,
            last_request_ms: self.last_request_ms,
            cache_ttl_ms: if self.uses_1h { 3_600_000 } else { 300_000 },
        })
    }

    /// A model id with `[1m]` means the long window. A reading above the assumed window itself proves it's an unrecognized long-context model --
    /// trust the token count rather than the guess, and don't pin the meter at 100%
    fn limit(&self, tokens: u64) -> u64 {
        let base = if self.model_id.as_deref().is_some_and(|m| m.contains("[1m]")) {
            LONG_LIMIT
        } else {
            STANDARD_LIMIT
        };
        if tokens > base { LONG_LIMIT } else { base }
    }

    fn reset(&mut self, keep_path: bool) {
        if !keep_path {
            self.path = None;
        }
        self.offset = 0;
        self.carry.clear();
        self.tokens = None;
        self.model = None;
        self.model_id = None;
        self.session_id = None;
        self.last_request_ms = None;
        self.uses_1h = false;
    }
}

/// The folder claude creates for a working directory: path separators become `-` (`/Users/me/app` → `-Users-me-app`).
/// Some versions also replace `.`, so both spellings are returned and the caller picks whichever exists. On Windows the drive `:` and `\` are replaced the same way.
pub fn project_directories(root: &Path, cwd: &Path) -> Vec<PathBuf> {
    let cwd = cwd.to_string_lossy();
    let dashed: String = cwd
        .chars()
        .map(|c| if matches!(c, '/' | '\\' | ':') { '-' } else { c })
        .collect();
    let dotless = dashed.replace('.', "-");
    let mut names = vec![dashed.clone()];
    if dotless != dashed {
        names.push(dotless);
    }
    names.into_iter().map(|n| root.join(n)).collect()
}

/// Most recently written `.jsonl` in the project folder
fn newest_transcript(dir: &Path) -> Option<(PathBuf, SystemTime)> {
    std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "jsonl"))
        .filter_map(|e| Some((e.path(), e.metadata().ok()?.modified().ok()?)))
        .max_by_key(|(_, t)| *t)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn assistant(tokens: (u64, u64, u64, u64), sidechain: bool) -> String {
        format!(
            r#"{{"type":"assistant","isSidechain":{sidechain},"sessionId":"s1","message":{{"model":"claude-opus-5-5","usage":{{"input_tokens":{},"cache_creation_input_tokens":{},"cache_read_input_tokens":{},"output_tokens":{}}}}}}}"#,
            tokens.0, tokens.1, tokens.2, tokens.3
        )
    }

    #[test]
    fn compacts_numbers() {
        assert_eq!(compact(999), "999");
        assert_eq!(compact(65_400), "65K");
        assert_eq!(compact(1_000_000), "1M");
        assert_eq!(compact(1_500_000), "1.5M");
    }

    #[test]
    fn maps_project_directories() {
        let dirs = project_directories(Path::new("/r"), Path::new("/Users/me/my.app"));
        assert_eq!(dirs, vec![PathBuf::from("/r/-Users-me-my.app"), PathBuf::from("/r/-Users-me-my-app")]);
    }

    #[test]
    fn reads_incrementally_and_ignores_sidechains() {
        let root = tempfile::tempdir().unwrap();
        let cwd = Path::new("/work/proj");
        let dir = root.path().join("-work-proj");
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("abc.jsonl");
        let mut f = File::create(&file).unwrap();
        writeln!(f, r#"{{"attachment":{{"type":"model","identity":{{"modelId":"claude-opus-5-5[1m]"}}}}}}"#).unwrap();
        writeln!(f, "{}", assistant((10, 20, 30_000, 40), false)).unwrap();
        f.flush().unwrap();

        let mut w = UsageWatcher::with_projects_root(root.path().to_path_buf());
        let u = w.refresh(Some(cwd)).unwrap();
        assert_eq!(u.tokens, 30_070);
        assert_eq!(u.limit, LONG_LIMIT);
        assert_eq!(u.model.as_deref(), Some("claude-opus-5-5[1m]"));
        assert_eq!(u.session_id.as_deref(), Some("s1"));

        // Sub-agent records don't count; a half line (still being written) doesn't count yet
        writeln!(f, "{}", assistant((1, 1, 1, 1), true)).unwrap();
        write!(f, "{}", &assistant((0, 0, 50_000, 0), false)[..20]).unwrap();
        f.flush().unwrap();
        assert_eq!(w.refresh(Some(cwd)).unwrap().tokens, 30_070);

        // Finish that line
        writeln!(f, "{}", &assistant((0, 0, 50_000, 0), false)[20..]).unwrap();
        f.flush().unwrap();
        assert_eq!(w.refresh(Some(cwd)).unwrap().tokens, 50_000);

        // Foreground isn't claude: clear
        assert!(w.refresh(None).is_none());
    }

    #[test]
    fn overflowing_standard_window_means_long_context() {
        let w = UsageWatcher::default();
        assert_eq!(w.limit(150_000), STANDARD_LIMIT);
        assert_eq!(w.limit(250_000), LONG_LIMIT);
    }
}
