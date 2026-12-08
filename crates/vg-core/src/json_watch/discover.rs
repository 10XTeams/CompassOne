//! Which JSON files an agent / skill touches, read from its own Markdown, plus field-level read / write notes from a
//! TypeScript schema (`*.d.ts`) when the plugin ships one. Static and best effort: it finds what the instructions mention,
//! and the add dialog shows how many files each pattern matches right now so misses are visible.
//!
//! Where it looks (project = the watch panel's project root):
//! - `<project>/.claude/agents/*.md`, `<project>/.claude/skills/<name>/**.md`, and the same under `~/.claude`
//! - plugins inside the project: any folder up to two levels down holding `.claude-plugin/`, with its `agents/` and `skills/`
//!
//! Path normalizing (so `<out_dir>/source/P01/cast.json` becomes `{dir}/source/*/cast.json`):
//! `<out_dir>` / `<out>` / `$OUT` / `{out_dir}` → `{dir}`; other `<…>` / `{…}` / `$VAR` → `*`; `P01`, `C0x` style ids → `*`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use super::{resolve, wildcard};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum SourceKind {
    Agent,
    Skill,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Source {
    pub kind: SourceKind,
    pub name: String,
    /// Plugin name, or empty for project / user level
    pub origin: String,
    /// The main Markdown file (agent .md or SKILL.md)
    pub path: PathBuf,
    pub refs: Vec<JsonRef>,
    /// Schema files of the plugin it belongs to (for field notes)
    pub schemas: Vec<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JsonRef {
    /// Watch-item file pattern (may contain `{dir}` and `*`)
    pub pattern: String,
    /// As written in the Markdown (first occurrence)
    pub raw: String,
    pub writes: bool,
    pub reads: bool,
}

/// Every agent and skill visible from this project, sorted by kind then name
pub fn scan(root: &Path) -> Vec<Source> {
    let mut out = Vec::new();
    let home_claude = crate::paths::home_dir().join(".claude");
    for (base, origin) in [(root.join(".claude"), String::new()), (home_claude, "~/.claude".to_string())] {
        collect(&base, &origin, root, &[], &mut out);
    }
    for plugin in plugin_dirs(root) {
        let name = plugin_name(&plugin);
        let schemas = schema_files(&plugin);
        collect(&plugin, &name, root, &schemas, &mut out);
    }
    out.sort_by(|a, b| a.kind.cmp(&b.kind).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())).then_with(|| a.origin.cmp(&b.origin)));
    out
}

fn collect(base: &Path, origin: &str, root: &Path, schemas: &[PathBuf], out: &mut Vec<Source>) {
    if let Ok(rd) = std::fs::read_dir(base.join("agents")) {
        let mut files: Vec<PathBuf> = rd.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "md")).collect();
        files.sort();
        for f in files {
            let Ok(text) = std::fs::read_to_string(&f) else { continue };
            let name = front_matter_name(&text).unwrap_or_else(|| f.file_stem().unwrap_or_default().to_string_lossy().into_owned());
            out.push(Source { kind: SourceKind::Agent, name, origin: origin.to_string(), refs: refs_in(&text, base, root), path: f, schemas: schemas.to_vec() });
        }
    }
    if let Ok(rd) = std::fs::read_dir(base.join("skills")) {
        let mut dirs: Vec<PathBuf> = rd.flatten().map(|e| e.path()).filter(|p| p.join("SKILL.md").is_file()).collect();
        dirs.sort();
        for d in dirs {
            let main = d.join("SKILL.md");
            let Ok(text) = std::fs::read_to_string(&main) else { continue };
            let name = front_matter_name(&text).unwrap_or_else(|| d.file_name().unwrap_or_default().to_string_lossy().into_owned());
            // The skill's other Markdown (references/…) counts too
            let mut all = text;
            for extra in markdown_under(&d, 2) {
                if extra != main {
                    if let Ok(t) = std::fs::read_to_string(&extra) {
                        all.push('\n');
                        all.push_str(&t);
                    }
                }
            }
            out.push(Source { kind: SourceKind::Skill, name, origin: origin.to_string(), refs: refs_in(&all, base, root), path: main, schemas: schemas.to_vec() });
        }
    }
}

fn markdown_under(dir: &Path, depth: usize) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let Ok(rd) = std::fs::read_dir(dir) else { return out };
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() && depth > 0 && !e.file_name().to_string_lossy().starts_with('.') {
            out.extend(markdown_under(&p, depth - 1));
        } else if p.extension().is_some_and(|x| x == "md") {
            out.push(p);
        }
    }
    out.sort();
    out
}

/// Folders up to two levels below the project root that declare a plugin
fn plugin_dirs(root: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut level = vec![root.to_path_buf()];
    for _ in 0..2 {
        let mut next = Vec::new();
        for d in &level {
            let Ok(rd) = std::fs::read_dir(d) else { continue };
            for e in rd.flatten() {
                let p = e.path();
                let n = e.file_name().to_string_lossy().into_owned();
                if !p.is_dir() || n.starts_with('.') || n == "node_modules" || n == "target" {
                    continue;
                }
                if p.join(".claude-plugin").is_dir() {
                    out.push(p);
                } else {
                    next.push(p);
                }
            }
        }
        level = next;
    }
    out.sort();
    out
}

fn plugin_name(dir: &Path) -> String {
    std::fs::read_to_string(dir.join(".claude-plugin/plugin.json"))
        .ok()
        .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
        .and_then(|v| v.get("name").and_then(|n| n.as_str()).map(String::from))
        .unwrap_or_else(|| dir.file_name().unwrap_or_default().to_string_lossy().into_owned())
}

fn schema_files(dir: &Path) -> Vec<PathBuf> {
    fn walk(d: &Path, depth: usize, out: &mut Vec<PathBuf>) {
        let Ok(rd) = std::fs::read_dir(d) else { return };
        for e in rd.flatten() {
            let p = e.path();
            let n = e.file_name().to_string_lossy().into_owned();
            if p.is_dir() && depth > 0 && !n.starts_with('.') && n != "node_modules" {
                walk(&p, depth - 1, out);
            } else if n.ends_with(".d.ts") {
                out.push(p);
            }
        }
    }
    let mut out = Vec::new();
    walk(dir, 3, &mut out);
    out.sort();
    out
}

fn front_matter_name(text: &str) -> Option<String> {
    let body = text.strip_prefix("---")?;
    let end = body.find("\n---")?;
    body[..end].lines().find_map(|l| l.trim().strip_prefix("name:").map(|v| v.trim().trim_matches('"').to_string())).filter(|s| !s.is_empty())
}

const WRITE_WORDS: [&str; 9] = ["写", "write", "Write", "输出", "生成", "保存", "save", "导出", "盖"];
const READ_WORDS: [&str; 6] = ["读", "read", "Read", "参考", "按", "load"];

/// JSON paths mentioned in Markdown, normalized to watch patterns, with read / write guessed from the line they're on
pub fn refs_in(text: &str, base: &Path, root: &Path) -> Vec<JsonRef> {
    let mut by_pattern: BTreeMap<String, JsonRef> = BTreeMap::new();
    for line in text.lines() {
        for raw in json_tokens(line) {
            let Some(pattern) = normalize(&raw, base, root) else { continue };
            let writes = WRITE_WORDS.iter().any(|w| line.contains(w));
            let reads = READ_WORDS.iter().any(|w| line.contains(w)) || !writes;
            let e = by_pattern.entry(pattern.clone()).or_insert(JsonRef { pattern, raw: raw.clone(), writes: false, reads: false });
            e.writes |= writes;
            e.reads |= reads;
        }
    }
    let mut v: Vec<JsonRef> = by_pattern.into_values().collect();
    // `grade_presets.json` next to `${CLAUDE_PLUGIN_ROOT}/…/grade_presets.json` is the same file: keep the anchored one
    let anchored: Vec<String> = v.iter().filter(|r| !r.pattern.starts_with("{dir}")).filter_map(|r| r.pattern.rsplit('/').next().map(String::from)).collect();
    v.retain(|r| !(r.pattern.starts_with("{dir}/") && !r.pattern[6..].contains('/') && anchored.iter().any(|n| *n == r.pattern[6..])));
    // Written files first: those are what you'd watch
    v.sort_by(|a, b| b.writes.cmp(&a.writes).then_with(|| a.pattern.cmp(&b.pattern)));
    v
}

fn is_path_char(c: char) -> bool {
    c.is_alphanumeric() || "_-./{}<>*$~".contains(c)
}

/// Tokens ending in `.json` within a line
fn json_tokens(line: &str) -> Vec<String> {
    let chars: Vec<char> = line.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i + 5 <= chars.len() {
        if chars[i..i + 5].iter().collect::<String>().eq_ignore_ascii_case(".json") && chars.get(i + 5).is_none_or(|c| !c.is_alphanumeric() && *c != 'l') {
            let mut s = i;
            while s > 0 && is_path_char(chars[s - 1]) {
                s -= 1;
            }
            let tok: String = chars[s..i + 5].iter().collect();
            let tok = tok.trim_start_matches(['.', '/']).to_string();
            if tok.len() > 5 && !tok.starts_with('*') || tok.contains('/') {
                out.push(tok);
            }
            i += 5;
        } else {
            i += 1;
        }
    }
    out
}

/// Turn a path as written into a watch pattern; None for things that aren't project files (URLs, package.json-style noise)
pub fn normalize(raw: &str, base: &Path, root: &Path) -> Option<String> {
    let mut s = raw.to_string();
    // Anchored paths keep their place; everything else is taken as relative to the folder being watched (`{dir}`)
    let mut anchored = false;
    // Files under the plugin itself (`${CLAUDE_PLUGIN_ROOT}/x.json`): relative to the project if the plugin lives in it
    for var in ["${CLAUDE_PLUGIN_ROOT}/", "$CLAUDE_PLUGIN_ROOT/", "{CLAUDE_PLUGIN_ROOT}/"] {
        if let Some(rest) = s.strip_prefix(var) {
            let full = base.join(rest);
            s = full.strip_prefix(root).map(|r| r.to_string_lossy().into_owned()).unwrap_or_else(|_| full.to_string_lossy().into_owned());
            anchored = true;
        }
    }
    for var in ["${CLAUDE_PROJECT_DIR}/", "$CLAUDE_PROJECT_DIR/", "{CLAUDE_PROJECT_DIR}/"] {
        if let Some(rest) = s.strip_prefix(var) {
            s = rest.to_string();
            anchored = true;
        }
    }
    if s.starts_with("~/") || s.contains("://") {
        return None;
    }
    anchored |= s.starts_with('/');
    for dir in ["<out_dir>", "<out>", "{out_dir}", "{out}", "$OUT_DIR", "$OUT", "<shoot>", "<shoot_dir>", "{dir}"] {
        if let Some(rest) = s.strip_prefix(dir) {
            s = rest.trim_start_matches('/').to_string();
            anchored = false;
        }
    }
    let s = generalize_ids(&replace_placeholders(&s));
    if s.trim_matches(['*', '/', '.']).is_empty() || s.ends_with("/.json") || s.starts_with("*.json") {
        return None;
    }
    Some(if anchored { s } else { format!("{{dir}}/{s}") })
}

fn replace_placeholders(s: &str) -> String {
    let mut out = String::new();
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '<' | '{' => {
                let close = if c == '<' { '>' } else { '}' };
                for d in chars.by_ref() {
                    if d == close {
                        break;
                    }
                }
                out.push('*');
            }
            '$' => {
                let braced = chars.peek() == Some(&'{');
                if braced {
                    for d in chars.by_ref() {
                        if d == '}' {
                            break;
                        }
                    }
                } else {
                    while chars.peek().is_some_and(|d| d.is_alphanumeric() || *d == '_') {
                        chars.next();
                    }
                }
                out.push('*');
            }
            _ => out.push(c),
        }
    }
    collapse_stars(&out)
}

/// `P01`, `C12`, `C0x`, `G3` (an uppercase letter and digits, or digits then x, standing alone in a name) → `*`
fn generalize_ids(s: &str) -> String {
    let chars: Vec<char> = s.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        let prev_ok = i == 0 || !chars[i - 1].is_alphanumeric();
        if prev_ok && c.is_ascii_uppercase() && chars.get(i + 1).is_some_and(|d| d.is_ascii_digit()) {
            let mut j = i + 1;
            while j < chars.len() && (chars[j].is_ascii_digit() || chars[j] == 'x') {
                j += 1;
            }
            if j >= chars.len() || !chars[j].is_alphanumeric() {
                out.push('*');
                i = j;
                continue;
            }
        }
        out.push(c);
        i += 1;
    }
    collapse_stars(&out)
}

fn collapse_stars(s: &str) -> String {
    let mut out = String::new();
    for c in s.chars() {
        if !(c == '*' && out.ends_with('*')) {
            out.push(c);
        }
    }
    out
}

/// When a pattern matches nothing under `{dir}`, look for files with the same name up to four levels down and offer those
/// locations instead (generalized the same way). Example: `{dir}/Camera-shot/*_view.json` → `{dir}/source/Camera-shot/*_view.json`
pub fn locate(root: &Path, dir: &str, pattern: &str) -> Vec<String> {
    if resolve(root, dir, pattern).iter().any(|p| p.is_file()) || !pattern.starts_with("{dir}") {
        return vec![];
    }
    let base = root.join(dir);
    let tail: Vec<&str> = pattern.trim_start_matches("{dir}/").split('/').collect();
    let name = tail.last().copied().unwrap_or_default();
    let mut found = Vec::new();
    find(&base, name, 4, &mut found);
    let mut out: Vec<String> = found
        .iter()
        .filter_map(|p| p.strip_prefix(&base).ok())
        .map(|rel| rel.to_string_lossy().into_owned())
        // The pattern's folder names must still line up at the end of the found path
        .filter(|rel| {
            let parts: Vec<&str> = rel.split('/').collect();
            parts.len() >= tail.len() && parts[parts.len() - tail.len()..].iter().zip(&tail).all(|(a, b)| wildcard(b, a))
        })
        .map(|rel| format!("{{dir}}/{}", generalize_ids(&rel)))
        .collect();
    out.sort();
    out.dedup();
    out.truncate(4);
    out
}

fn find(dir: &Path, name_pat: &str, depth: usize, out: &mut Vec<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let p = e.path();
        let n = e.file_name().to_string_lossy().into_owned();
        if n.starts_with('.') {
            continue;
        }
        if p.is_dir() {
            if depth > 0 {
                find(&p, name_pat, depth - 1, out);
            }
        } else if wildcard(name_pat, &n) {
            out.push(p);
            if out.len() > 200 {
                return;
            }
        }
    }
}

/// A field of a JSON document described in a schema, with its `@writes` / `@reads` notes
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SchemaField {
    pub name: String,
    pub writes: String,
    pub reads: String,
}

/// Top-level fields of each JSON file a `.d.ts` documents: an interface whose doc comment names a `*.json` path
/// (`/** <out>/shot.json — … */ interface Shot {`), keyed by its normalized pattern
pub fn schema_fields(dts: &str, base: &Path, root: &Path) -> BTreeMap<String, Vec<SchemaField>> {
    let mut out = BTreeMap::new();
    let lines: Vec<&str> = dts.lines().collect();
    let mut comment = String::new();
    let mut i = 0;
    while i < lines.len() {
        let l = lines[i].trim();
        if l.starts_with("/**") {
            comment.clear();
            loop {
                comment.push_str(lines[i]);
                comment.push('\n');
                if lines[i].contains("*/") || i + 1 >= lines.len() {
                    break;
                }
                i += 1;
            }
            i += 1;
            continue;
        }
        if l.starts_with("interface ") || l.starts_with("export interface ") {
            let file = json_tokens(&comment).into_iter().find_map(|t| normalize(&t, base, root));
            let (fields, end) = interface_fields(&lines, i);
            if let Some(f) = file {
                out.insert(f, fields);
            }
            comment.clear();
            i = end + 1;
            continue;
        }
        if !l.is_empty() {
            comment.clear();
        }
        i += 1;
    }
    out
}

fn interface_fields(lines: &[&str], start: usize) -> (Vec<SchemaField>, usize) {
    let mut depth = 0i32;
    let mut fields = Vec::new();
    let mut doc = String::new();
    let mut i = start;
    while i < lines.len() {
        let line = lines[i];
        let t = line.trim();
        if depth == 1 && t.starts_with("/**") {
            doc.clear();
            loop {
                doc.push_str(lines[i]);
                doc.push('\n');
                if lines[i].contains("*/") || i + 1 >= lines.len() {
                    break;
                }
                i += 1;
            }
            i += 1;
            continue;
        }
        if depth == 1 {
            let name: String = t.chars().take_while(|c| c.is_alphanumeric() || *c == '_').collect();
            let after = t[name.len()..].trim_start();
            if !name.is_empty() && (after.starts_with(':') || after.starts_with("?:")) {
                fields.push(SchemaField { name, writes: tag(&doc, "@writes"), reads: tag(&doc, "@reads") });
                doc.clear();
            } else if !t.is_empty() && !t.starts_with("//") {
                doc.clear();
            }
        }
        for c in line.chars() {
            match c {
                '{' => depth += 1,
                '}' => depth -= 1,
                _ => {}
            }
        }
        if depth <= 0 && line.contains('}') {
            return (fields, i);
        }
        i += 1;
    }
    (fields, i)
}

fn tag(doc: &str, name: &str) -> String {
    let Some(pos) = doc.find(name) else { return String::new() };
    let rest = &doc[pos + name.len()..];
    let end = rest.find('@').unwrap_or(rest.len());
    rest[..end].replace("*/", "").replace('*', " ").split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Whether an `@writes` / `@reads` note mentions this agent or skill (by full name, or the name without its plugin prefix)
pub fn mentions(note: &str, name: &str) -> bool {
    let short = name.rsplit(':').next().unwrap_or(name);
    !short.is_empty() && note.contains(short)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn n(raw: &str) -> Option<String> {
        normalize(raw, Path::new("/proj/Penn"), Path::new("/proj"))
    }

    #[test]
    fn normalizes_paths() {
        assert_eq!(n("<out_dir>/shot.json").as_deref(), Some("{dir}/shot.json"));
        assert_eq!(n("shot.json").as_deref(), Some("{dir}/shot.json"));
        assert_eq!(n("source/P01/cast.json").as_deref(), Some("{dir}/source/*/cast.json"));
        assert_eq!(n("Camera-shot/C0x_view.json").as_deref(), Some("{dir}/Camera-shot/*_view.json"));
        assert_eq!(n("<out_dir>/stage/<G>-*.json").as_deref(), Some("{dir}/stage/*-*.json"));
        assert_eq!(n("${CLAUDE_PLUGIN_ROOT}/shoot-core/grade_presets.json").as_deref(), Some("Penn/shoot-core/grade_presets.json"));
        assert_eq!(n("P01_A_rig.json").as_deref(), Some("{dir}/*_A_rig.json"));
        assert_eq!(n("~/.claude/settings.json"), None);
        assert_eq!(n("<x>.json"), None);
    }

    #[test]
    fn finds_tokens_and_guesses_direction() {
        let text = "写进 shot.json 的 grade_rec\n读 `${CLAUDE_PLUGIN_ROOT}/shoot-core/grade_presets.json`，参考 shot.json\nsee foo.jsonl and a.json5";
        let refs = refs_in(text, Path::new("/proj/Penn"), Path::new("/proj"));
        assert_eq!(refs.len(), 2);
        assert_eq!(refs[0].pattern, "{dir}/shot.json");
        assert!(refs[0].writes && refs[0].reads);
        assert_eq!(refs[1].pattern, "Penn/shoot-core/grade_presets.json");
        assert!(!refs[1].writes && refs[1].reads);
    }

    #[test]
    fn parses_schema_notes() {
        let dts = r#"
/** 一个值 */
type X = string;

/** <out>/shot.json — 唯一的事实来源 */
interface Shot {
  /** 标题
   * @writes 新建页；设计 agent
   * @reads  页面 */
  title: string;                        // "金色海湾"
  shoot?: string;
  /** 调色推荐
   * @writes shoot-design-grade recommend
   * @reads  G3 页面 */
  grade_rec?: { preset: string };
  nested?: {
    inner: number;
  };
}
interface Other {
  a: number;
}
"#;
        let m = schema_fields(dts, Path::new("/p/Penn"), Path::new("/p"));
        let f = &m["{dir}/shot.json"];
        assert_eq!(f.iter().map(|x| x.name.as_str()).collect::<Vec<_>>(), ["title", "shoot", "grade_rec", "nested"]);
        assert_eq!(f[2].writes, "shoot-design-grade recommend");
        assert_eq!(f[2].reads, "G3 页面");
        assert!(mentions(&f[2].writes, "penn:shoot-design-grade"));
        assert_eq!(m.len(), 1);
    }

    #[test]
    fn scans_plugins_and_locates() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path();
        std::fs::create_dir_all(root.join("Penn/.claude-plugin")).unwrap();
        std::fs::write(root.join("Penn/.claude-plugin/plugin.json"), r#"{"name": "penn"}"#).unwrap();
        std::fs::create_dir_all(root.join("Penn/agents")).unwrap();
        std::fs::write(root.join("Penn/agents/grade.md"), "---\nname: shoot-design-grade\n---\n写进 shot.json\n输出 Camera-shot/C01_view.json").unwrap();
        std::fs::create_dir_all(root.join("Penn/skills/blender-shoot")).unwrap();
        std::fs::write(root.join("Penn/skills/blender-shoot/SKILL.md"), "---\nname: blender-shoot\n---\nstage/G0-brief.json").unwrap();
        std::fs::create_dir_all(root.join("S1/source/Camera-shot")).unwrap();
        std::fs::write(root.join("S1/source/Camera-shot/C01_view.json"), "{}").unwrap();
        let all = scan(root);
        let agent = all.iter().find(|s| s.name == "shoot-design-grade").unwrap();
        assert_eq!(agent.origin, "penn");
        assert_eq!(agent.kind, SourceKind::Agent);
        assert_eq!(agent.refs.iter().map(|r| r.pattern.as_str()).collect::<Vec<_>>(), ["{dir}/Camera-shot/*_view.json", "{dir}/shot.json"]);
        assert!(all.iter().any(|s| s.name == "blender-shoot" && s.kind == SourceKind::Skill));
        assert_eq!(locate(root, "S1", "{dir}/Camera-shot/*_view.json"), ["{dir}/source/Camera-shot/*_view.json"]);
    }
}

/// Prints what a real project yields: `VG_DISCOVER=<project> cargo test -p vg-core discover_real -- --ignored --nocapture`
#[cfg(test)]
#[test]
#[ignore]
fn discover_real() {
    let Some(root) = std::env::var_os("VG_DISCOVER").map(PathBuf::from) else { return };
    let dir = std::env::var("VG_DIR").unwrap_or_default();
    for s in scan(&root) {
        println!("{:?} {} ({})", s.kind, s.name, s.origin);
        for r in &s.refs {
            let n = resolve(&root, &dir, &r.pattern).iter().filter(|p| p.is_file()).count();
            println!("    {}{} {} [{n}] {:?}", if r.writes { "W" } else { " " }, if r.reads { "R" } else { " " }, r.pattern, locate(&root, &dir, &r.pattern));
        }
    }
}
