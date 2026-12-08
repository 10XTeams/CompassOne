//! JSON paths for watch items: `a.b[0].c`, wildcards `[*]` / `.*`, and `["key.with.dots"]` for awkward keys.
//! Evaluating returns every concrete match with its canonical path string; the same strings key the diff, so the tree
//! view can tell which node changed by comparing strings.

use serde_json::Value;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Seg {
    Key(String),
    Index(usize),
    /// Every child of an object or array
    Any,
}

/// Parse a path. Empty (or only whitespace) means the whole document
pub fn parse(s: &str) -> Result<Vec<Seg>, String> {
    let s = s.trim();
    let mut out = Vec::new();
    let b: Vec<char> = s.chars().collect();
    let mut i = 0;
    // Leading `$` / `$.` (JSONPath habit) is accepted and ignored
    if b.first() == Some(&'$') {
        i = 1;
    }
    let mut expect_key = i == 0;
    while i < b.len() {
        match b[i] {
            '.' => {
                if expect_key && !out.is_empty() {
                    return Err("路径里有空的键".into());
                }
                i += 1;
                expect_key = true;
            }
            '[' => {
                let close = (i + 1..b.len()).find(|&j| b[j] == ']' && !in_quotes(&b[i + 1..j])).ok_or("缺少 ]")?;
                let inner: String = b[i + 1..close].iter().collect();
                let inner = inner.trim();
                if inner == "*" {
                    out.push(Seg::Any);
                } else if let Some(q) = inner.strip_prefix('"').and_then(|r| r.strip_suffix('"')) {
                    out.push(Seg::Key(q.replace("\\\"", "\"")));
                } else if let Ok(n) = inner.parse::<usize>() {
                    out.push(Seg::Index(n));
                } else {
                    return Err(format!("[{inner}] 不是序号、* 或带引号的键"));
                }
                i = close + 1;
                expect_key = false;
            }
            _ if expect_key || out.is_empty() => {
                let start = i;
                while i < b.len() && b[i] != '.' && b[i] != '[' {
                    i += 1;
                }
                let key: String = b[start..i].iter().collect();
                let key = key.trim();
                if key.is_empty() {
                    return Err("路径里有空的键".into());
                }
                out.push(if key == "*" { Seg::Any } else { Seg::Key(key.to_string()) });
                expect_key = false;
            }
            c => return Err(format!("意外的字符 {c}")),
        }
    }
    Ok(out)
}

fn in_quotes(chars: &[char]) -> bool {
    chars.iter().filter(|&&c| c == '"').count() % 2 == 1
}

/// Append an object key to a canonical path
pub fn join_key(base: &str, key: &str) -> String {
    let plain = !key.is_empty() && key.chars().all(|c| c.is_alphanumeric() || c == '_' || c == '-' || c == '$');
    match (base.is_empty(), plain) {
        (true, true) => key.to_string(),
        (false, true) => format!("{base}.{key}"),
        (_, false) => format!("{base}[\"{}\"]", key.replace('"', "\\\"")),
    }
}

pub fn join_index(base: &str, i: usize) -> String {
    format!("{base}[{i}]")
}

/// All matches of the path in `v`, as (canonical path, value). A path with no wildcard has at most one match
pub fn eval<'a>(v: &'a Value, segs: &[Seg]) -> Vec<(String, &'a Value)> {
    let mut cur = vec![(String::new(), v)];
    for seg in segs {
        let mut next = Vec::new();
        for (p, v) in cur {
            match (seg, v) {
                (Seg::Key(k), Value::Object(m)) => {
                    if let Some(c) = m.get(k) {
                        next.push((join_key(&p, k), c));
                    }
                }
                (Seg::Index(i), Value::Array(a)) => {
                    if let Some(c) = a.get(*i) {
                        next.push((join_index(&p, *i), c));
                    }
                }
                (Seg::Any, Value::Object(m)) => next.extend(m.iter().map(|(k, c)| (join_key(&p, k), c))),
                (Seg::Any, Value::Array(a)) => next.extend(a.iter().enumerate().map(|(i, c)| (join_index(&p, i), c))),
                _ => {}
            }
        }
        cur = next;
    }
    cur
}

/// Whether `node` is `path` itself or one of its ancestors (`a` touches `a.b`, `a[0]`; not `ab`)
pub fn is_ancestor_or_self(node: &str, path: &str) -> bool {
    if node.is_empty() {
        return true;
    }
    path == node || (path.starts_with(node) && matches!(path.as_bytes().get(node.len()), Some(b'.') | Some(b'[')))
}

/// One-line preview of a value: scalars as JSON, containers as `{n}` / `[n]`
pub fn preview(v: &Value, max_chars: usize) -> String {
    let s = match v {
        Value::Object(m) => return format!("{{{}}}", m.len()),
        Value::Array(a) => return format!("[{}]", a.len()),
        Value::String(s) => format!("\"{}\"", s.replace('\n', "⏎")),
        other => other.to_string(),
    };
    if s.chars().count() > max_chars {
        let mut t: String = s.chars().take(max_chars.saturating_sub(1)).collect();
        t.push('…');
        t
    } else {
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_common_forms() {
        assert_eq!(parse("").unwrap(), vec![]);
        assert_eq!(parse("a.b[0].c").unwrap(), vec![Seg::Key("a".into()), Seg::Key("b".into()), Seg::Index(0), Seg::Key("c".into())]);
        assert_eq!(parse("cameras[*].lens").unwrap(), vec![Seg::Key("cameras".into()), Seg::Any, Seg::Key("lens".into())]);
        assert_eq!(parse("$.a.*").unwrap(), vec![Seg::Key("a".into()), Seg::Any]);
        assert_eq!(parse("[\"x.y\"].z").unwrap(), vec![Seg::Key("x.y".into()), Seg::Key("z".into())]);
        assert_eq!(parse("[0]").unwrap(), vec![Seg::Index(0)]);
        assert!(parse("a[").is_err());
        assert!(parse("a[x]").is_err());
        assert!(parse("a..b").is_err());
    }

    #[test]
    fn evaluates_with_wildcards() {
        let v = json!({"cameras": [{"lens": 24}, {"lens": 35}], "x.y": {"z": 1}});
        let got: Vec<_> = eval(&v, &parse("cameras[*].lens").unwrap()).into_iter().map(|(p, v)| (p, v.clone())).collect();
        assert_eq!(got, vec![("cameras[0].lens".into(), json!(24)), ("cameras[1].lens".into(), json!(35))]);
        let got = eval(&v, &parse("[\"x.y\"].z").unwrap());
        assert_eq!(got[0].0, "[\"x.y\"].z");
        assert!(eval(&v, &parse("missing").unwrap()).is_empty());
        assert_eq!(eval(&v, &[]).len(), 1);
    }

    #[test]
    fn ancestors_and_previews() {
        assert!(is_ancestor_or_self("a", "a.b"));
        assert!(is_ancestor_or_self("a", "a[0]"));
        assert!(!is_ancestor_or_self("a", "ab"));
        assert!(is_ancestor_or_self("", "ab"));
        assert_eq!(preview(&json!({"a": 1}), 10), "{1}");
        assert_eq!(preview(&json!("abcdefghijk"), 6), "\"abcd…");
    }
}
