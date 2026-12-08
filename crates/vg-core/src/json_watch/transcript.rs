//! JSON reads and writes seen in a Claude Code session transcript (the main conversation plus its subagents):
//! the "Recent" tab of the add window, and "who changed it" next to a change.
//!
//! What counts: `Read` / `Write` / `Edit` / `MultiEdit` on a `.json` path, and `.json` paths inside a `Bash` command
//! (scripts like Penn's `stage apply` write JSON this way, so for Bash only the mention is known, not read vs write).
//! Who: a subagent's `agentType` (from its `.meta.json`); in the main conversation, the last `Skill` invoked before it.
//! Only the tail of each file is read (`TAIL_BYTES`): this is about what happened recently.

use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::insights::time::parse_rfc3339_ms;

const TAIL_BYTES: u64 = 4 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Op {
    Read,
    Write,
    Edit,
    /// Mentioned in a shell command
    Bash,
}

impl Op {
    pub fn label(self) -> &'static str {
        match self {
            Op::Read => "Read",
            Op::Write => "Write",
            Op::Edit => "Edit",
            Op::Bash => "Bash",
        }
    }
    pub fn writes(self) -> bool {
        matches!(self, Op::Write | Op::Edit)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Event {
    pub at_ms: i64,
    pub op: Op,
    /// Absolute when the tool gave one; for Bash, as written in the command, resolved against the session's cwd when relative
    pub path: PathBuf,
    /// Subagent type, or the skill in use in the main conversation; empty when neither is known
    pub who: String,
    /// For Bash: the start of the command
    pub detail: String,
}

/// Events from a session transcript and its subagents, newest first
pub fn events(transcript: &Path) -> Vec<Event> {
    let mut out = parse_file(transcript, "");
    let sub_dir = transcript.with_extension("").join("subagents");
    if let Ok(rd) = std::fs::read_dir(&sub_dir) {
        for e in rd.flatten() {
            let p = e.path();
            if p.extension().is_some_and(|x| x == "jsonl") {
                let who = agent_type(&p);
                out.extend(parse_file(&p, &who));
            }
        }
    }
    out.sort_by_key(|e| std::cmp::Reverse(e.at_ms));
    out
}

fn agent_type(jsonl: &Path) -> String {
    std::fs::read_to_string(jsonl.with_extension("meta.json"))
        .ok()
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .and_then(|v| v.get("agentType").and_then(Value::as_str).map(String::from))
        .unwrap_or_default()
}

fn read_tail(path: &Path) -> Option<String> {
    let mut f = std::fs::File::open(path).ok()?;
    let len = f.metadata().ok()?.len();
    let start = len.saturating_sub(TAIL_BYTES);
    f.seek(SeekFrom::Start(start)).ok()?;
    let mut buf = Vec::new();
    f.read_to_end(&mut buf).ok()?;
    // Starting mid-file: drop the partial first line
    let from = if start > 0 { buf.iter().position(|&b| b == b'\n').map_or(buf.len(), |i| i + 1) } else { 0 };
    Some(String::from_utf8_lossy(&buf[from..]).into_owned())
}

pub fn parse_file(path: &Path, subagent: &str) -> Vec<Event> {
    let Some(text) = read_tail(path) else { return vec![] };
    parse_text(&text, subagent)
}

pub fn parse_text(text: &str, subagent: &str) -> Vec<Event> {
    let mut out = Vec::new();
    let mut skill = String::new();
    for line in text.lines() {
        // Cheap filter before parsing: only assistant records with tool calls matter
        if !line.contains("\"tool_use\"") {
            continue;
        }
        let Ok(v) = serde_json::from_str::<Value>(line) else { continue };
        if v.get("type").and_then(Value::as_str) != Some("assistant") {
            continue;
        }
        let at_ms = v.get("timestamp").and_then(Value::as_str).and_then(parse_rfc3339_ms).unwrap_or(0);
        let cwd = v.get("cwd").and_then(Value::as_str).map(PathBuf::from);
        let Some(blocks) = v.pointer("/message/content").and_then(Value::as_array) else { continue };
        for b in blocks {
            if b.get("type").and_then(Value::as_str) != Some("tool_use") {
                continue;
            }
            let name = b.get("name").and_then(Value::as_str).unwrap_or_default();
            let input = b.get("input").cloned().unwrap_or(Value::Null);
            let who = if subagent.is_empty() { skill.clone() } else { subagent.to_string() };
            let op = match name {
                "Read" => Some(Op::Read),
                "Write" => Some(Op::Write),
                "Edit" | "MultiEdit" => Some(Op::Edit),
                _ => None,
            };
            if let Some(op) = op {
                if let Some(fp) = input.get("file_path").and_then(Value::as_str).filter(|p| is_json(p)) {
                    out.push(Event { at_ms, op, path: absolutize(fp, cwd.as_deref()), who, detail: String::new() });
                }
            } else if name == "Bash" {
                let cmd = input.get("command").and_then(Value::as_str).unwrap_or_default();
                let mut seen = Vec::new();
                for tok in bash_json_paths(cmd) {
                    if seen.contains(&tok) {
                        continue;
                    }
                    seen.push(tok.clone());
                    let detail: String = cmd.lines().next().unwrap_or_default().chars().take(120).collect();
                    out.push(Event { at_ms, op: Op::Bash, path: absolutize(&tok, cwd.as_deref()), who: who.clone(), detail });
                }
            } else if name == "Skill" {
                if let Some(s) = input.get("skill").and_then(Value::as_str) {
                    skill = s.to_string();
                }
            }
        }
    }
    out
}

fn is_json(p: &str) -> bool {
    p.to_ascii_lowercase().ends_with(".json")
}

fn absolutize(p: &str, cwd: Option<&Path>) -> PathBuf {
    let p = Path::new(p);
    match cwd {
        Some(c) if p.is_relative() => c.join(p),
        _ => p.to_path_buf(),
    }
}

/// `.json` paths in a shell command (quoted or bare; variables left as they are)
fn bash_json_paths(cmd: &str) -> Vec<String> {
    let mut out = Vec::new();
    for raw in cmd.split(|c: char| c.is_whitespace() || "'\";|&()<>=,".contains(c)) {
        let t = raw.trim_matches(['`', '[', ']', '{', '}']);
        if is_json(t) && !t.contains('$') && !t.contains('*') && t.len() > 5 {
            out.push(t.to_string());
        }
    }
    out
}

/// Short display name for "who": drop a plugin prefix (`penn:shoot-stage` → `shoot-stage`)
pub fn short_who(who: &str) -> &str {
    who.rsplit(':').next().unwrap_or(who)
}

/// The event most likely behind a change to `file` seen at `at_ms`: a write / edit of that exact file, or a Bash command
/// naming it (by full path or by a path ending in its name under the same folder), in the two minutes before, newest first
pub fn attribute<'a>(events: &'a [Event], file: &Path, at_ms: i64) -> Option<&'a Event> {
    let window = (at_ms - 120_000)..=(at_ms + 5_000);
    let name = file.file_name()?.to_string_lossy().into_owned();
    let parent = file.parent().and_then(|p| p.file_name()).map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let matches = |e: &&Event| {
        if !window.contains(&e.at_ms) {
            return false;
        }
        if e.path == file {
            return e.op != Op::Read;
        }
        // Bash with a relative path the cwd guess got wrong: match on the last two components
        e.op == Op::Bash && e.path.ends_with(Path::new(&parent).join(&name))
    };
    events.iter().find(matches)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rec(ts: &str, cwd: &str, block: &str) -> String {
        format!(r#"{{"type":"assistant","timestamp":"{ts}","cwd":"{cwd}","message":{{"content":[{block}]}}}}"#)
    }

    #[test]
    fn extracts_events_and_skill() {
        let text = [
            rec("2026-12-05T13:00:00.000Z", "/p", r#"{"type":"tool_use","name":"Skill","input":{"skill":"penn:blender-shoot"}}"#),
            rec("2026-12-05T13:00:01.000Z", "/p", r#"{"type":"tool_use","name":"Read","input":{"file_path":"/p/S1/shot.json"}}"#),
            rec("2026-12-05T13:00:02.000Z", "/p", r#"{"type":"tool_use","name":"Bash","input":{"command":"$SHOOT stage apply --out S1 && cat 'S1/stage/G3-grade.json' | head; cat $X.json"}}"#),
            rec("2026-12-05T13:00:03.000Z", "/p", r#"{"type":"tool_use","name":"Edit","input":{"file_path":"/p/notes.md"}}"#),
            r#"{"type":"user","message":{"content":"hi"}}"#.to_string(),
        ]
        .join("\n");
        let ev = parse_text(&text, "");
        assert_eq!(ev.len(), 2);
        assert_eq!(ev[0].op, Op::Read);
        assert_eq!(ev[0].who, "penn:blender-shoot");
        assert_eq!(ev[1].op, Op::Bash);
        assert_eq!(ev[1].path, PathBuf::from("/p/S1/stage/G3-grade.json"));
        assert_eq!(short_who(&ev[1].who), "blender-shoot");
        let sub = parse_text(&rec("2026-12-05T13:00:04.000Z", "/p", r#"{"type":"tool_use","name":"Write","input":{"file_path":"/p/S1/shot.json"}}"#), "shoot-design-grade");
        assert_eq!(sub[0].who, "shoot-design-grade");
    }

    #[test]
    fn attributes_changes() {
        let f = PathBuf::from("/p/S1/shot.json");
        let ev = vec![
            Event { at_ms: 10_000, op: Op::Edit, path: f.clone(), who: "a".into(), detail: String::new() },
            Event { at_ms: 9_000, op: Op::Read, path: f.clone(), who: "r".into(), detail: String::new() },
            Event { at_ms: 8_000, op: Op::Bash, path: PathBuf::from("/elsewhere/S1/shot.json"), who: "b".into(), detail: String::new() },
        ];
        assert_eq!(attribute(&ev, &f, 11_000).unwrap().who, "a");
        assert_eq!(attribute(&ev[1..], &f, 11_000).unwrap().who, "b", "reads don't count; bash matches on folder + name");
        assert!(attribute(&ev, &f, 500_000).is_none());
    }

    #[test]
    fn reads_subagents() {
        let t = tempfile::tempdir().unwrap();
        let main = t.path().join("s1.jsonl");
        std::fs::write(&main, rec("2026-12-05T13:00:00.000Z", "/p", r#"{"type":"tool_use","name":"Read","input":{"file_path":"/p/a.json"}}"#)).unwrap();
        let sub = t.path().join("s1/subagents");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::write(sub.join("agent-x.jsonl"), rec("2026-12-05T13:00:05.000Z", "/p", r#"{"type":"tool_use","name":"Write","input":{"file_path":"/p/b.json"}}"#)).unwrap();
        std::fs::write(sub.join("agent-x.meta.json"), r#"{"agentType":"penn:shoot-design-grade"}"#).unwrap();
        let ev = events(&main);
        assert_eq!(ev.len(), 2);
        assert_eq!(ev[0].who, "penn:shoot-design-grade", "newest first");
        assert_eq!(ev[1].path, PathBuf::from("/p/a.json"));
    }
}
