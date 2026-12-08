//! Structural diff of two JSON values, keyed by canonical path (see `jpath`). Arrays are compared index by index:
//! agents rewrite whole arrays in place far more often than they insert into the middle, so index diff reads naturally.

use std::collections::BTreeMap;

use serde_json::Value;

use super::jpath::{join_index, join_key};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change {
    Added,
    Removed,
    /// A scalar changed, or the value changed type
    Modified,
}

pub type Changes = BTreeMap<String, Change>;

/// Leaf-level changes from `old` to `new`. Containers aren't listed unless added / removed / retyped as a whole
pub fn diff(old: &Value, new: &Value) -> Changes {
    let mut out = Changes::new();
    walk(old, new, String::new(), &mut out);
    out
}

fn walk(old: &Value, new: &Value, path: String, out: &mut Changes) {
    match (old, new) {
        (Value::Object(a), Value::Object(b)) => {
            for (k, va) in a {
                match b.get(k) {
                    Some(vb) => walk(va, vb, join_key(&path, k), out),
                    None => {
                        out.insert(join_key(&path, k), Change::Removed);
                    }
                }
            }
            for k in b.keys().filter(|k| !a.contains_key(*k)) {
                out.insert(join_key(&path, k), Change::Added);
            }
        }
        (Value::Array(a), Value::Array(b)) => {
            for i in 0..a.len().max(b.len()) {
                match (a.get(i), b.get(i)) {
                    (Some(va), Some(vb)) => walk(va, vb, join_index(&path, i), out),
                    (Some(_), None) => {
                        out.insert(join_index(&path, i), Change::Removed);
                    }
                    (None, Some(_)) => {
                        out.insert(join_index(&path, i), Change::Added);
                    }
                    (None, None) => {}
                }
            }
        }
        (a, b) if a != b => {
            out.insert(path, Change::Modified);
        }
        _ => {}
    }
}

/// The change at `node` or anywhere below it, most significant first (a node with any change below counts as Modified)
pub fn change_at(changes: &Changes, node: &str) -> Option<Change> {
    if let Some(c) = changes.get(node) {
        return Some(*c);
    }
    changes.range(node.to_string()..).take_while(|(p, _)| p.starts_with(node)).any(|(p, _)| super::jpath::is_ancestor_or_self(node, p)).then_some(Change::Modified)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn finds_leaf_changes() {
        let a = json!({"grade": {"sat": -0.1, "preset": "p"}, "cams": [1, 2, 3], "gone": 1});
        let b = json!({"grade": {"sat": -0.15, "preset": "p", "grain": 0.1}, "cams": [1, 5], "new": {"x": 1}});
        let d = diff(&a, &b);
        assert_eq!(d.get("grade.sat"), Some(&Change::Modified));
        assert_eq!(d.get("grade.grain"), Some(&Change::Added));
        assert_eq!(d.get("cams[1]"), Some(&Change::Modified));
        assert_eq!(d.get("cams[2]"), Some(&Change::Removed));
        assert_eq!(d.get("gone"), Some(&Change::Removed));
        assert_eq!(d.get("new"), Some(&Change::Added));
        assert_eq!(d.len(), 6);
        assert!(diff(&a, &a).is_empty());
    }

    #[test]
    fn change_at_bubbles_up() {
        let d = diff(&json!({"a": {"b": 1}, "ab": 1}), &json!({"a": {"b": 2}, "ab": 1}));
        assert_eq!(change_at(&d, "a"), Some(Change::Modified));
        assert_eq!(change_at(&d, "a.b"), Some(Change::Modified));
        assert_eq!(change_at(&d, "ab"), None);
        assert_eq!(change_at(&d, ""), Some(Change::Modified));
    }
}
