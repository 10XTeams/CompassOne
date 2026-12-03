//! Usage insights: turns Claude Code's (and later Codex's) local session logs into a numbers-only ledger;
//! the panel and cost-saving tips both read the ledger. Design in `backlog/usage-insights.md`.
//!
//! Data flow: adapter (`claude`) parses JSONL -> scan (`scan`, cursor + dedup) -> ledger (`ledger`)
//! -> aggregation (`Filter` / `Totals` here) -> rules (`rules`). The existing status-bar usage bar doesn't go through here.

pub mod claude;
pub mod ledger;
pub mod pricing;
pub mod rules;
pub mod scan;
pub mod time;

use std::collections::BTreeSet;

pub use pricing::{cost_of, vendor_of, Price, PriceTable};
pub use rules::{Advice, AdviceAction, RuleId, Severity};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Agent {
    Claude,
    Codex,
}

impl Agent {
    pub const ALL: [Agent; 2] = [Agent::Claude, Agent::Codex];

    pub fn as_str(self) -> &'static str {
        match self {
            Agent::Claude => "claude",
            Agent::Codex => "codex",
        }
    }

    pub fn parse(s: &str) -> Option<Agent> {
        match s {
            "claude" => Some(Agent::Claude),
            "codex" => Some(Agent::Codex),
            _ => None,
        }
    }
}

/// One ledger row: one turn (from the user sending a message until the agent stops and waits for the next).
/// Subagent conversations get their own rows, with `session` set to the parent session and `subagent_id` non-empty. Stores only numbers, never conversation content
#[derive(Debug, Clone, PartialEq)]
pub struct TurnRecord {
    /// When this turn started (Unix ms, UTC)
    pub at_ms: i64,
    pub agent: Agent,
    /// Working directory
    pub project: String,
    pub session: String,
    /// Index within the same session (same subagent), starting at 0; together with `session` and `subagent_id` forms the dedup key
    pub turn: u32,
    pub model: String,
    /// Input not served from cache
    pub input: u64,
    pub cache_write_5m: u64,
    pub cache_write_1h: u64,
    pub cache_read: u64,
    pub output: u64,
    /// How many API requests this turn made
    pub requests: u32,
    pub duration_ms: u64,
    pub thinking_ms: u64,
    pub tool_calls: u32,
    pub max_tool_output: u64,
    /// Time waiting for confirmation (orange light), only known when running in a CompassOne pane; None shows "—"
    pub wait_ms: Option<u64>,
    /// Context sent with this turn's first request (input + cache write + cache read)
    pub first_context: u64,
    /// The largest request in this turn (context + output)
    pub peak_context: u64,
    /// Tokens rewritten into the cache by requests sent after more than the cache TTL had passed
    pub cache_rebuild: u64,
    pub subagent_type: String,
    pub subagent_id: String,
    /// Skills triggered in this turn, comma-separated
    pub skills: String,
    pub skill_bytes: u64,
}

impl TurnRecord {
    pub fn cache_write(&self) -> u64 {
        self.cache_write_5m + self.cache_write_1h
    }

    /// Total tokens: the four raw counts added directly (Claude's `input_tokens` excludes cache reads/writes, so they can be summed)
    pub fn tokens(&self) -> u64 {
        self.input + self.cache_write() + self.cache_read + self.output
    }

    /// Equivalent cost (USD); None when the model isn't in the price table
    pub fn cost(&self, prices: &pricing::PriceTable) -> Option<f64> {
        prices.get(&self.model).map(|p| cost_of(&p, self))
    }

    pub fn is_subagent(&self) -> bool {
        !self.subagent_id.is_empty()
    }

    /// Dedup key
    pub fn key(&self) -> (Agent, String, String, u32) {
        (self.agent, self.session.clone(), self.subagent_id.clone(), self.turn)
    }
}

/// Panel filter, applied to all tabs at once
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Filter {
    /// Only turns starting at or after this time
    pub since_ms: i64,
    pub agent: Option<Agent>,
    /// Empty = all models
    pub models: BTreeSet<String>,
    pub project: Option<String>,
}

impl Filter {
    pub fn accepts(&self, r: &TurnRecord) -> bool {
        r.at_ms >= self.since_ms
            && self.agent.is_none_or(|a| a == r.agent)
            && (self.models.is_empty() || self.models.contains(&r.model))
            && self.project.as_ref().is_none_or(|p| *p == r.project)
    }
}

/// Totals for a set of turns
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Totals {
    pub turns: u64,
    pub input: u64,
    pub cache_write: u64,
    pub cache_read: u64,
    pub output: u64,
    /// Cost of the part that has prices
    pub cost: f64,
    /// Whether any turns have no computable cost (model not in the price table)
    pub unpriced_turns: u64,
    pub duration_ms: u64,
}

impl Totals {
    pub fn add(&mut self, r: &TurnRecord, prices: &pricing::PriceTable) {
        self.turns += 1;
        self.input += r.input;
        self.cache_write += r.cache_write();
        self.cache_read += r.cache_read;
        self.output += r.output;
        self.duration_ms += r.duration_ms;
        match r.cost(prices) {
            Some(c) => self.cost += c,
            None => self.unpriced_turns += 1,
        }
    }

    pub fn tokens(&self) -> u64 {
        self.input + self.cache_write + self.cache_read + self.output
    }

    /// Cache hit rate: cache reads / all input-side tokens
    pub fn cache_hit(&self) -> Option<f64> {
        let all = self.input + self.cache_write + self.cache_read;
        (all > 0).then(|| self.cache_read as f64 / all as f64)
    }

    /// Shows "—" when nothing has a price
    pub fn cost_known(&self) -> bool {
        self.unpriced_turns < self.turns
    }
}

/// Amount: under $1, show one more decimal beyond two so differences are visible
pub fn money(v: f64) -> String {
    if v >= 100.0 {
        format!("${v:.0}")
    } else if v >= 1.0 {
        format!("${v:.2}")
    } else {
        format!("${v:.3}")
    }
}

/// Milliseconds -> "1:05:03" / "4:12" / "12s"
pub fn duration_label(ms: u64) -> String {
    let s = ms / 1000;
    if s < 60 {
        return format!("{s}s");
    }
    let (h, m, s) = (s / 3600, (s % 3600) / 60, s % 60);
    if h > 0 { format!("{h}:{m:02}:{s:02}") } else { format!("{m}:{s:02}") }
}
