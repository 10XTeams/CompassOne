//! Money-saving advice: rules only, no LLM - spending tokens to save tokens isn't worth it. Pure functions; input is the filtered turns.
//!
//! The first iteration has just two: resuming after the cache expired, and heavy starting context. Savings are estimated and ranked by equivalent cost
//! (token counts get inflated by cheap cache reads, so they're unsuitable for comparison).

use std::collections::{BTreeMap, BTreeSet};

use super::pricing::PriceTable;
use super::{Agent, TurnRecord};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum RuleId {
    CacheExpired,
    HeavyStart,
}

impl RuleId {
    /// Stored in settings ("不再提示" / Don't show again)
    pub fn as_str(self) -> &'static str {
        match self {
            RuleId::CacheExpired => "cache-expired",
            RuleId::HeavyStart => "heavy-start",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Severity {
    Low,
    Medium,
    High,
}

#[derive(Debug, Clone, PartialEq)]
pub enum AdviceAction {
    /// Only typed into the terminal, without Return, consistent with the existing safety model
    TypeCommand(&'static str),
    OpenLoader,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Advice {
    pub rule: RuleId,
    pub severity: Severity,
    pub agent: Agent,
    pub model: Option<String>,
    pub project: Option<String>,
    pub title: String,
    pub evidence: String,
    pub suggestion: String,
    /// Equivalent cost, used for sorting; None when the model has no price, sorted last
    pub saving_cost: Option<f64>,
    pub action: Option<AdviceAction>,
}

/// No advice when starting context is below this (system prompt + tool definitions alone are about this much)
const HEAVY_START_FLOOR: u64 = 40_000;
/// Only counts as heavy when this far above the median of all your projects: Claude Code's own starting size changes between versions, so compare only against yourself
const HEAVY_START_RATIO: f64 = 1.3;

pub fn advise(records: &[TurnRecord], prices: &PriceTable, muted: &BTreeSet<String>) -> Vec<Advice> {
    let mut out = Vec::new();
    if !muted.contains(RuleId::CacheExpired.as_str()) {
        out.extend(cache_expired(records, prices));
    }
    if !muted.contains(RuleId::HeavyStart.as_str()) {
        out.extend(heavy_start(records, prices));
    }
    out.sort_by(|a, b| match (a.saving_cost, b.saving_cost) {
        (Some(x), Some(y)) => y.total_cmp(&x),
        (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (None, None) => b.severity.cmp(&a.severity),
    });
    out
}

fn severity(saving: Option<f64>, tokens: u64) -> Severity {
    match saving {
        Some(s) if s >= 5.0 => Severity::High,
        Some(s) if s >= 1.0 => Severity::Medium,
        Some(_) => Severity::Low,
        None if tokens >= 5_000_000 => Severity::High,
        None if tokens >= 1_000_000 => Severity::Medium,
        None => Severity::Low,
    }
}

/// Resuming after more than the TTL: the whole context has to be paid again as cache writes. The savings are the "cache write - cache read" price difference
fn cache_expired(records: &[TurnRecord], prices: &PriceTable) -> Vec<Advice> {
    // Aggregate per project so advice can point at a specific place
    let mut by_project: BTreeMap<&str, (u64, u64, Option<f64>, BTreeSet<&str>)> = BTreeMap::new();
    for r in records.iter().filter(|r| r.agent == Agent::Claude && r.cache_rebuild > 0) {
        let e = by_project.entry(&r.project).or_insert((0, 0, Some(0.0), BTreeSet::new()));
        e.0 += 1;
        e.1 += r.cache_rebuild;
        e.3.insert(&r.model);
        e.2 = match (e.2, prices.get(&r.model)) {
            // Extra paid on rebuild: the 1-hour write price (Claude Code uses the 1-hour cache by default) minus the read price
            (Some(acc), Some(p)) => Some(acc + r.cache_rebuild as f64 * (p.cache_write_1h - p.cache_read) / 1_000_000.0),
            _ => None,
        };
    }
    by_project
        .into_iter()
        .filter(|(_, (n, tokens, _, _))| *n >= 2 || *tokens >= 100_000)
        .map(|(project, (n, tokens, saving, models))| Advice {
            rule: RuleId::CacheExpired,
            severity: severity(saving, tokens),
            agent: Agent::Claude,
            model: (models.len() == 1).then(|| models.iter().next().unwrap().to_string()),
            project: Some(project.to_string()),
            title: crate::i18n::t("缓存过期后接着聊", "Resumed after the cache expired").into(),
            evidence: crate::tr!(
                "{n} 次在缓存过期后继续对话,重新写入缓存 {} tokens",
                "Resumed {n} times after the cache expired, rewriting {} tokens to cache",
                crate::claude_usage::compact(tokens)
            ),
            suggestion: crate::i18n::t(
                "离开前先 /compact 压缩上下文,或者回来后换新任务时直接 /clear,别带着整段旧上下文重付一遍",
                "Run /compact before stepping away, or /clear when you come back to a new task, instead of paying for the whole old context again",
            )
            .into(),
            saving_cost: saving,
            action: Some(AdviceAction::TypeCommand("/compact")),
        })
        .collect()
}

/// The session's first request is already heavy: most likely the project has a pile of unused skills / plugins / MCP installed.
/// Compared with your own other projects' starting sizes, not a fixed value; only clearly heavy projects are picked out
fn heavy_start(records: &[TurnRecord], prices: &PriceTable) -> Vec<Advice> {
    let starts: Vec<&TurnRecord> =
        records.iter().filter(|r| r.agent == Agent::Claude && r.turn == 0 && !r.is_subagent() && r.first_context > 0).collect();
    if starts.is_empty() {
        return Vec::new();
    }
    let baseline = median(starts.iter().map(|r| r.first_context).collect());
    let mut by_project: BTreeMap<&str, Vec<&TurnRecord>> = BTreeMap::new();
    for r in starts {
        by_project.entry(&r.project).or_default().push(r);
    }
    let mut out = Vec::new();
    for (project, starts) in by_project {
        let m = median(starts.iter().map(|r| r.first_context).collect());
        if starts.len() < 2 || m < HEAVY_START_FLOOR || (m as f64) < baseline as f64 * HEAVY_START_RATIO {
            continue;
        }
        let excess = m - baseline;
        // The extra written into cache on each session's first request; every later turn also pays more on cache reads, but only the first is counted here, to be conservative
        let saving = starts.iter().try_fold(0.0, |acc, r| {
            prices.get(&r.model).map(|p| acc + excess as f64 * p.cache_write_1h / 1_000_000.0)
        });
        let models: BTreeSet<&str> = starts.iter().map(|r| r.model.as_str()).collect();
        out.push(Advice {
            rule: RuleId::HeavyStart,
            severity: severity(saving, excess * starts.len() as u64),
            agent: Agent::Claude,
            model: (models.len() == 1).then(|| models.iter().next().unwrap().to_string()),
            project: Some(project.to_string()),
            title: crate::i18n::t("起步上下文偏重", "Heavy starting context").into(),
            evidence: crate::tr!(
                "{} 个会话第一条请求的上下文中位数 {} tokens,你所有项目的中位数是 {}",
                "Median first-request context across {} sessions is {} tokens, versus {} across all your projects",
                starts.len(),
                crate::claude_usage::compact(m),
                crate::claude_usage::compact(baseline)
            ),
            suggestion: crate::i18n::t(
                "在加载器里停用这个项目用不到的技能、Agent、插件;项目里配的 MCP 服务器也是一开始就加载的",
                "Disable skills, agents and plugins this project doesn't need in the Loader; MCP servers configured for the project also load at startup",
            )
            .into(),
            saving_cost: saving,
            action: Some(AdviceAction::OpenLoader),
        });
    }
    out
}

fn median(mut v: Vec<u64>) -> u64 {
    v.sort_unstable();
    v.get(v.len() / 2).copied().unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rec(project: &str, turn: u32, first: u64, rebuild: u64) -> TurnRecord {
        TurnRecord {
            at_ms: 0,
            agent: Agent::Claude,
            project: project.into(),
            session: format!("{project}{first}"),
            turn,
            model: "claude-opus-5-5".into(),
            input: 0,
            cache_write_5m: 0,
            cache_write_1h: rebuild,
            cache_read: 0,
            output: 0,
            requests: 1,
            duration_ms: 0,
            thinking_ms: 0,
            tool_calls: 0,
            max_tool_output: 0,
            wait_ms: None,
            first_context: first,
            peak_context: first,
            cache_rebuild: rebuild,
            subagent_type: String::new(),
            subagent_id: String::new(),
            skills: String::new(),
            skill_bytes: 0,
        }
    }

    #[test]
    fn flags_cache_expiry_and_heavy_starts_sorted_by_saving() {
        let rs = vec![
            rec("/a", 3, 0, 200_000),
            rec("/a", 5, 0, 300_000),
            rec("/b", 0, 60_000, 0),
            rec("/b", 0, 70_000, 0),
            rec("/c", 0, 40_000, 0),
            rec("/c", 0, 42_000, 0),
            rec("/d", 0, 41_000, 0),
            rec("/d", 0, 43_000, 0),
        ];
        let advice = advise(&rs, &PriceTable::default(), &BTreeSet::new());
        assert_eq!(advice.len(), 2);
        assert_eq!(advice[0].rule, RuleId::CacheExpired);
        // 500K × ($8 − $0.2) / 1M = $3.9
        assert!((advice[0].saving_cost.unwrap() - 3.9).abs() < 1e-9);
        assert_eq!(advice[1].rule, RuleId::HeavyStart);
        assert_eq!(advice[1].project.as_deref(), Some("/b"));

        let muted: BTreeSet<String> = [RuleId::CacheExpired.as_str().to_string()].into();
        assert_eq!(advise(&rs, &PriceTable::default(), &muted).len(), 1);
    }
}
