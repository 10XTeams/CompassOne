//! Price table and vendor grouping.
//!
//! Built-in prices follow Anthropic's official pricing (the Claude API skill's model table and cache pricing notes, cached on 2026-11-03):
//! 5-minute cache write = 1.25 × input, 1-hour = 2 × input; cache reads vary by model, using the listed value where the docs list one
//! and the generic 0.1 × input otherwise. Codex model prices haven't been checked against official pricing, so they're not built in and cost shows "—".
//! Users can override per model in settings (`insights-prices`).
//!
//! Subscription plans aren't billed per token, so the numbers here are only "equivalent cost", for comparing how heavy usage is.

use std::collections::BTreeMap;

use super::TurnRecord;

/// USD price per million tokens
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Price {
    pub input: f64,
    pub cache_write_5m: f64,
    pub cache_write_1h: f64,
    pub cache_read: f64,
    pub output: f64,
}

impl Price {
    /// Derives cache-write prices from input, cache read, and output using the official multipliers
    const fn anthropic(input: f64, cache_read: f64, output: f64) -> Price {
        Price { input, cache_write_5m: input * 1.25, cache_write_1h: input * 2.0, cache_read, output }
    }

    /// Settings format: [input, 5-minute cache write, 1-hour cache write, cache read, output]
    pub fn from_array(a: [f64; 5]) -> Price {
        Price { input: a[0], cache_write_5m: a[1], cache_write_1h: a[2], cache_read: a[3], output: a[4] }
    }
}

/// (model id prefix, prices). Matched by prefix, longer first, so `claude-opus-5-5` isn't swallowed by `claude-opus-5`
const BUILTIN: &[(&str, Price)] = &[
    ("claude-fable-5-2", Price::anthropic(8.0, 0.20, 40.0)),
    ("claude-mythos-5-2", Price::anthropic(8.0, 0.20, 40.0)),
    ("claude-fable-5-1", Price::anthropic(10.0, 0.25, 50.0)),
    ("claude-mythos-5-1", Price::anthropic(10.0, 0.25, 50.0)),
    ("claude-fable-5", Price::anthropic(10.0, 1.0, 50.0)),
    ("claude-mythos-5", Price::anthropic(10.0, 1.0, 50.0)),
    ("claude-opus-5-5", Price::anthropic(4.0, 0.20, 20.0)),
    ("claude-opus-5", Price::anthropic(5.0, 0.50, 25.0)),
    ("claude-opus-4-8", Price::anthropic(5.0, 0.50, 25.0)),
    ("claude-opus-4-7", Price::anthropic(5.0, 0.50, 25.0)),
    ("claude-opus-4-6", Price::anthropic(5.0, 0.50, 25.0)),
    ("claude-sonnet-5-5", Price::anthropic(2.0, 0.10, 10.0)),
    ("claude-sonnet-5", Price::anthropic(2.0, 0.20, 10.0)),
    ("claude-sonnet-4-6", Price::anthropic(3.0, 0.30, 15.0)),
    // Haiku 5.5: prompts over 100K cost $0.50 / $2.50, which per-turn accounting can't distinguish; priced as under 100K here
    ("claude-haiku-5-5", Price::anthropic(0.10, 0.01, 0.50)),
    ("claude-haiku-4-5", Price::anthropic(1.0, 0.10, 5.0)),
];

/// Built-in prices + user overrides
#[derive(Debug, Clone, Default)]
pub struct PriceTable {
    overrides: BTreeMap<String, Price>,
}

impl PriceTable {
    pub fn with_overrides(overrides: &BTreeMap<String, [f64; 5]>) -> PriceTable {
        PriceTable { overrides: overrides.iter().map(|(k, v)| (normalize(k), Price::from_array(*v))).collect() }
    }

    pub fn get(&self, model: &str) -> Option<Price> {
        let id = normalize(model);
        if let Some(p) = self.overrides.get(&id) {
            return Some(*p);
        }
        BUILTIN.iter().find(|(prefix, _)| id == *prefix || id.starts_with(&format!("{prefix}-"))).map(|(_, p)| *p)
    }
}

/// Strips suffixes like `[1m]` and lowercases
fn normalize(model: &str) -> String {
    model.split('[').next().unwrap_or(model).trim().to_ascii_lowercase()
}

pub fn cost_of(p: &Price, r: &TurnRecord) -> f64 {
    (r.input as f64 * p.input
        + r.cache_write_5m as f64 * p.cache_write_5m
        + r.cache_write_1h as f64 * p.cache_write_1h
        + r.cache_read as f64 * p.cache_read
        + r.output as f64 * p.output)
        / 1_000_000.0
}

/// Vendor grouping, used to group the filter bar and model table; unrecognized ones go under "其他" (Other)
pub fn vendor_of(model: &str) -> &'static str {
    let m = model.to_ascii_lowercase();
    if m.starts_with("claude") {
        "Anthropic"
    } else if m.starts_with("gpt") || m.starts_with("o1") || m.starts_with("o3") || m.starts_with("o4") || m.starts_with("codex") {
        "OpenAI"
    } else if m.starts_with("gemini") {
        "Google"
    } else {
        crate::i18n::t("其他", "Other")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn longest_prefix_wins_and_suffixes_are_ignored() {
        let t = PriceTable::default();
        assert_eq!(t.get("claude-opus-5-5").unwrap().input, 4.0);
        assert_eq!(t.get("claude-opus-5-5[1m]").unwrap().input, 4.0);
        assert_eq!(t.get("claude-opus-5").unwrap().input, 5.0);
        assert_eq!(t.get("claude-opus-5-20260101").unwrap().input, 5.0);
        assert_eq!(t.get("claude-fable-5-2").unwrap().cache_write_1h, 16.0);
        assert!(t.get("<synthetic>").is_none());
        assert!(t.get("gpt-5.5").is_none());
    }

    #[test]
    fn overrides_take_precedence() {
        let mut o = BTreeMap::new();
        o.insert("gpt-5.5".to_string(), [1.0, 0.0, 0.0, 0.1, 8.0]);
        o.insert("claude-opus-5-5".to_string(), [1.0, 1.0, 1.0, 1.0, 1.0]);
        let t = PriceTable::with_overrides(&o);
        assert_eq!(t.get("gpt-5.5").unwrap().output, 8.0);
        assert_eq!(t.get("claude-opus-5-5[1m]").unwrap().output, 1.0);
    }

    #[test]
    fn groups_vendors() {
        assert_eq!(vendor_of("claude-opus-5-5"), "Anthropic");
        assert_eq!(vendor_of("gpt-5.5-codex"), "OpenAI");
        assert_eq!(vendor_of("codex-auto-review"), "OpenAI");
        assert_eq!(vendor_of("llama"), "其他");
    }
}
