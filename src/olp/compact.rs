//! `octoscode olp log compact <日志目录>` — move what is over out of the
//! log's way, and `octoscode olp log history <日志目录>` — read all of it.
//!
//! Every command replays the log, so the log's size is every command's
//! cost. Compaction is the checkpoint of an event-sourced store: what is
//! still needed is written to a base, the segments it was read from move
//! to `archive/` byte for byte, and the log goes on in a new segment.
//! Sequence numbers are never reused or renumbered — after a compaction
//! there are gaps where archived events were — so a watcher's "read up to"
//! stays valid.
//!
//! What goes: every event of a card that is settled, whose last event is
//! older than `--keep-days`, that is not among the `--keep` most recently
//! settled, that its unit is not still waiting to claim, and that no card
//! which stays is a re-test of; and events about
//! no card that are that old, unless they ask a question still open. What
//! is left of such a card is its number, its unit, its title and the key
//! it was opened with: the number is not given out again, the key still
//! stands for that card, and a late write about it is refused.
//!
//! Before anything is replaced, the kept events are replayed and compared
//! with the whole log: the same cards in the same states, the same open
//! questions, the same work waiting for and held by every unit. Any
//! difference and nothing is written.
//!
//! Exit codes: 0 (compacted, or nothing to do); 2 usage; 4 the log could
//! not be read or written; 5 the kept events would read differently.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use chrono::{DateTime, Utc};
use serde_json::json;

use super::cards;
use super::inbox::items;
use super::log::{AppendError, Event, Gone, Log, Rebase};
use super::protect::Protection;

const USAGE: &str = "用法: octoscode olp log compact <日志目录> [--keep-days 14 | --keep-hours N] [--keep 10] [--protect-manifest FILE] [--if-over MiB] [--dry-run] [--json]
      octoscode olp log history <日志目录> [--card N] [--json]

compact:把已了结的卡移出日常要读的日志。已了结、所有事件都有可核实的时间且早于保留窗口、
不在最近了结的 --keep 张之内、单元已领取、也不是某张未归档卡的回测对象的卡,全部事件移入归档;
与卡无关的事件过了 --keep-days 天也移入(还没回答的提问除外)。卡号、立卡用的键保留:
卡号不会再发出去,同一个键仍指那张卡,之后再写这张卡会被拒收。
旧分段原样搬到 <日志目录>/archive/,序号不重排。替换前先核对:留下的事件算出的
卡状态、未答提问、各单元的待办与在办,必须与完整日志一致,否则不写。
--if-over:在用的日志不到这么多 MiB、或不到上次压缩后的两倍时什么都不做(定时任务这样用)。
--dry-run:只说会移走什么。
history:按序输出完整历史(归档 + 在用),--card 只看一张卡。
退出码:0;2 用法;4 日志读写失败;5 核对不一致,没有写";

/// What a compaction would keep and what it would move away.
pub struct Plan {
    pub keep: Vec<Event>,
    pub gone: Vec<Gone>,
}

fn at(event: &Event) -> Option<DateTime<Utc>> {
    event.occurred_at()
}

/// Decide what stays. `keep_days`: how long a settled card stays after
/// its last event; `keep_recent`: how many of the last settled cards stay
/// whatever their age.
pub fn plan(events: &[Event], now: DateTime<Utc>, keep_days: i64, keep_recent: usize) -> Plan {
    protected_plan(
        events,
        now,
        chrono::Duration::days(keep_days),
        keep_recent,
        &Protection::default(),
    )
    .0
}

/// Counts overlap when a card has multiple reasons to remain live.
/// No protected key or message text is exported.
#[derive(Default, Clone, serde::Serialize, serde::Deserialize)]
pub struct Retention {
    pub within_window: usize,
    pub unknown_time: usize,
    pub keep_recent: usize,
    pub manifest_cards: usize,
    pub manifest_keys: usize,
    pub pending_delivery: usize,
    pub pending_relay: usize,
    pub verify_of: usize,
    pub pending_questions: usize,
    pub messages_rolled: usize,
}

/// These non-card events define durable governance. A retention window
/// must never erase a trust anchor, signed plan or revocation.
fn governance(e: &Event) -> bool {
    super::project::durable(e)
        || matches!(
            e.kind.as_str(),
            "approval_policy"
                | "task_created"
                | "approved"
                | "approval_revoked"
                | "session_bound"
                | "session_closed"
                | "scheduler_configured"
                | "evidence_attested"
        )
}

fn associated_card(e: &Event) -> Option<u64> {
    e.card
        .or_else(|| e.data.get("source_card").and_then(|n| n.as_u64()))
}

fn protected_plan(
    events: &[Event],
    now: DateTime<Utc>,
    window: chrono::Duration,
    keep_recent: usize,
    protect: &Protection,
) -> (Plan, Retention) {
    let today = now.with_timezone(&chrono::Local).date_naive();
    let cutoff = now - window;
    let protected = protected_cards(events, protect);
    // An event without a readable time is never old.
    let old = |event: &Event| at(event).is_some_and(|at| at <= cutoff);
    let settled = cards::settled(events, today);
    // Per card: its opening event and its last one.
    let mut first: BTreeMap<u64, &Event> = BTreeMap::new();
    let mut last: BTreeMap<u64, &Event> = BTreeMap::new();
    // Sequence order is authoritative for lifecycle decisions, not wall
    // time. An earlier record can be newer than the final verdict.
    let mut recent_time = BTreeSet::new();
    let mut unknown_time = BTreeSet::new();
    for event in events {
        if let Some(card) = associated_card(event) {
            match at(event) {
                None => {
                    unknown_time.insert(card);
                }
                Some(time) if time > cutoff => {
                    recent_time.insert(card);
                }
                _ => (),
            }
        }
        let Some(card) = event.card else { continue };
        if event.kind == "dispatched" {
            first.entry(card).or_insert(event);
        }
        last.insert(card, event);
    }
    let mut by_end: Vec<u64> = settled.iter().copied().collect();
    by_end.sort_by_key(|card| std::cmp::Reverse(last.get(card).map_or(0, |e| e.seq)));
    let recent: BTreeSet<u64> = by_end.into_iter().take(keep_recent).collect();
    // A card its unit was sent and never claimed is still in that unit's
    // delivery inbox, settled or not: it stays where the unit reads it.
    let units: BTreeSet<&str> = events.iter().filter_map(|e| e.unit.as_deref()).collect();
    let undelivered: BTreeSet<u64> = units
        .iter()
        .flat_map(|unit| cards::pending_for(events, unit))
        .map(|pending| pending.number)
        .collect();
    let relaying = super::relay::undelivered(events);
    let mut going: BTreeSet<u64> = settled
        .iter()
        .copied()
        .filter(|card| !recent.contains(card) && first.contains_key(card))
        .filter(|card| !protected.contains(card))
        .filter(|card| !undelivered.contains(card))
        // A local card of an upper card not delivered since: the delivery
        // still has to read it (`olp relay`).
        .filter(|card| !relaying.contains(card))
        .filter(|card| !recent_time.contains(card) && !unknown_time.contains(card))
        .collect();
    let eligible_before_dependencies = going.len();
    // A card that stays keeps the card it is a re-test of.
    loop {
        let needed: Vec<u64> = first
            .iter()
            .filter(|(card, _)| !going.contains(card))
            .filter_map(|(_, opened)| opened.data.get("verify_of").and_then(|v| v.as_u64()))
            .filter(|original| going.contains(original))
            .collect();
        if needed.is_empty() {
            break;
        }
        for original in needed {
            going.remove(&original);
        }
    }
    let mut keep_questions: BTreeSet<_> = cards::pending_questions(events)
        .into_iter()
        .map(|q| (q.unit, q.id))
        .collect();
    let mut retention = Retention {
        messages_rolled: 0,
        within_window: recent_time.intersection(&settled).count(),
        unknown_time: unknown_time.intersection(&settled).count(),
        keep_recent: recent.len(),
        manifest_cards: protected.len(),
        manifest_keys: events
            .iter()
            .filter(|e| e.key.as_ref().is_some_and(|k| protect.keys.contains(k)))
            .count(),
        pending_delivery: undelivered.intersection(&settled).count(),
        pending_relay: relaying.intersection(&settled).count(),
        verify_of: eligible_before_dependencies - going.len(),
        pending_questions: keep_questions.len(),
    };
    // Keep the complete exchange if a recent or protected event needs it.
    let question = |e: &Event| {
        if !matches!(e.kind.as_str(), "asked" | "answered" | "timed_out") {
            return None;
        }
        Some((e.unit.clone(), e.data["id"].as_str()?.to_owned()))
    };
    for e in events {
        if let Some(id) = question(e) {
            if !old(e) || e.key.as_ref().is_some_and(|key| protect.keys.contains(key)) {
                keep_questions.insert(id);
            }
        }
    }
    // Bounded compaction for non-card state events: when an event is old,
    // keep only the latest event per key (latest `unit_state` per unit,
    // latest `relayed` per parent card, latest `tuned` per `(name, unit)`).
    let mut latest_unit_state: BTreeMap<&str, u64> = BTreeMap::new();
    let mut latest_relayed: BTreeMap<u64, u64> = BTreeMap::new();
    let mut latest_tuned: BTreeMap<(&str, &str), u64> = BTreeMap::new();
    for event in events {
        if event.card.is_some() {
            continue;
        }
        match event.kind.as_str() {
            "unit_state" => {
                if let Some(unit) = event.unit.as_deref() {
                    latest_unit_state.insert(unit, event.seq);
                }
            }
            "relayed" => {
                if let Some(parent) = super::relay::parent_of(event) {
                    latest_relayed.insert(parent, event.seq);
                }
            }
            "tuned" => {
                let name = event
                    .data
                    .get("name")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                let unit = event
                    .data
                    .get("unit")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                if !name.is_empty() {
                    latest_tuned.insert((name, unit), event.seq);
                }
            }
            _ => {}
        }
    }
    let stays = |event: &Event| match associated_card(event) {
        Some(card) => !going.contains(&card),
        None => {
            if governance(event)
                || !old(event)
                || event
                    .linked_card()
                    .is_some_and(|card| protected.contains(&card) || protect.cards.contains(&card))
                || event
                    .key
                    .as_ref()
                    .is_some_and(|key| protect.keys.contains(key))
            {
                return true;
            }
            let keep_exchange = question(event).is_some_and(|id| keep_questions.contains(&id));
            // A knob's value is its last change, however old; so is a
            // unit's state, and that an upper card was delivered. Earlier
            // superseded ones move to the archive once old.
            let latest_state = match event.kind.as_str() {
                "unit_state" => event
                    .unit
                    .as_deref()
                    .is_some_and(|unit| latest_unit_state.get(unit) == Some(&event.seq)),
                "relayed" => super::relay::parent_of(event)
                    .is_some_and(|parent| latest_relayed.get(&parent) == Some(&event.seq)),
                "tuned" => {
                    let name = event
                        .data
                        .get("name")
                        .and_then(|v| v.as_str())
                        .unwrap_or("");
                    let unit = event
                        .data
                        .get("unit")
                        .and_then(|v| v.as_str())
                        .unwrap_or("");
                    latest_tuned.get(&(name, unit)) == Some(&event.seq)
                }
                _ => false,
            };
            keep_exchange || latest_state
        }
    };
    retention.messages_rolled = events
        .iter()
        .filter(|e| e.kind == "message" && !stays(e))
        .count();
    let outcomes = super::task::graph::project(events);
    let gone = going
        .iter()
        .filter_map(|card| {
            let (opened, ended) = (first.get(card)?, last.get(card)?);
            Some(Gone {
                card: *card,
                unit: opened.unit.clone(),
                title: opened
                    .data
                    .get("title")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string(),
                key: opened.key.clone(),
                first: opened.seq,
                last: ended.seq,
                ended: ended.ts.clone(),
                task: outcomes.get(card).cloned(),
            })
        })
        .collect();
    (
        Plan {
            keep: events.iter().filter(|e| stays(e)).cloned().collect(),
            gone,
        },
        retention,
    )
}

/// Do the kept events read as the whole log does, the archived cards
/// apart? `Err` names the first difference.
pub fn same_reading(events: &[Event], plan: &Plan, now: DateTime<Utc>) -> Result<(), String> {
    let today = now.with_timezone(&chrono::Local).date_naive();
    let gone: BTreeSet<u64> = plan.gone.iter().map(|g| g.card).collect();
    let states = |events: &[Event]| -> Vec<serde_json::Value> {
        let mut scan = cards::scan(events);
        items(&mut scan, today, |_| true)
            .into_iter()
            .filter(|item| !gone.contains(&item.number))
            .map(|item| json!(item))
            .collect()
    };
    if !events
        .iter()
        .filter(|e| governance(e))
        .eq(plan.keep.iter().filter(|e| governance(e)))
    {
        return Err("任务或审批记录不一致".into());
    }
    let mut after = super::task::graph::project(&plan.keep);
    for g in &plan.gone {
        if let Some(t) = &g.task {
            after.insert(g.card, t.clone());
        }
    }
    if super::task::graph::project(events) != after {
        return Err("归档后任务或证据裁决改变".into());
    }
    let whole = cards::settled(events, today);
    if let Some(open) = gone.iter().find(|card| !whole.contains(card)) {
        return Err(format!("#{open} 没有了结,却要归档"));
    }
    let (before, after) = (states(events), states(&plan.keep));
    if before != after {
        let differs = before
            .iter()
            .zip(&after)
            .find(|(a, b)| a != b)
            .map(|(a, _)| a["number"].to_string())
            .unwrap_or_else(|| "数量".to_string());
        return Err(format!("卡的状态不一致(#{differs})"));
    }
    let questions = |events: &[Event]| -> Vec<(String, Option<String>, String, usize)> {
        cards::pending_questions(events)
            .into_iter()
            .map(|q| (q.id, q.unit, q.question, q.line))
            .collect()
    };
    if questions(events) != questions(&plan.keep) {
        return Err("未答的提问不一致".to_string());
    }
    let units: BTreeSet<&str> = events.iter().filter_map(|e| e.unit.as_deref()).collect();
    for unit in units {
        if cards::pending_for(events, unit) != cards::pending_for(&plan.keep, unit) {
            return Err(format!("单元 {unit} 的待办不一致"));
        }
        if cards::held_by(events, unit, now) != cards::held_by(&plan.keep, unit, now) {
            return Err(format!("单元 {unit} 在办的卡不一致"));
        }
    }
    if super::tune::values(events) != super::tune::values(&plan.keep) {
        return Err("旋钮的值不一致".to_string());
    }
    let unit_knobs = |events: &[Event]| -> BTreeMap<(&'static str, String), Option<u64>> {
        super::tune::KNOBS
            .iter()
            .flat_map(|k| {
                super::tune::units_with_own(events, k.name)
                    .into_iter()
                    .map(move |(unit, e)| {
                        ((k.name, unit), e.data.get("value").and_then(|v| v.as_u64()))
                    })
            })
            .collect()
    };
    if unit_knobs(events) != unit_knobs(&plan.keep) {
        return Err("按单元设的旋钮值不一致".to_string());
    }
    if super::tune::open_trial(events).map(|e| e.seq)
        != super::tune::open_trial(&plan.keep).map(|e| e.seq)
    {
        return Err("试行中的旋钮改动不一致".to_string());
    }
    let unit_states = |events: &[Event]| -> BTreeMap<String, Option<String>> {
        let mut out = BTreeMap::new();
        for e in events.iter().filter(|e| e.kind == "unit_state") {
            if let Some(unit) = e.unit.as_deref() {
                let state = e
                    .data
                    .get("state")
                    .and_then(|v| v.as_str())
                    .map(str::to_string);
                out.insert(unit.to_string(), state);
            }
        }
        out
    };
    if unit_states(events) != unit_states(&plan.keep) {
        return Err("单元状态不一致".to_string());
    }
    let latest_relayed = |events: &[Event]| -> BTreeMap<u64, (u64, String, bool)> {
        let mut out = BTreeMap::new();
        for e in events.iter().filter(|e| e.kind == "relayed") {
            if let Some(parent) = super::relay::parent_of(e) {
                let sha = e
                    .data
                    .get("sha")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                let acked = e.data.get("acked").and_then(|v| v.as_bool()) == Some(true);
                out.insert(parent, (e.seq, sha, acked));
            }
        }
        out
    };
    if latest_relayed(events) != latest_relayed(&plan.keep) {
        return Err("上级交付记录不一致".to_string());
    }
    let ever = |events: &[Event]| {
        events
            .iter()
            .filter(|e| e.kind == "dispatched")
            .filter_map(|e| e.card)
            .max()
    };
    if ever(&plan.keep).max(gone.iter().next_back().copied()) != ever(events) {
        return Err("最大卡号不一致".to_string());
    }
    Ok(())
}

/// The outcome of one compaction, for people and for `--json`.
#[derive(serde::Serialize)]
pub struct Outcome {
    pub compacted: bool,
    pub dry_run: bool,
    /// Why nothing was done, when nothing was.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub skipped: Option<String>,
    pub events_before: usize,
    pub events_after: usize,
    pub cards_archived: Vec<u64>,
    pub cards_protected: Vec<u64>,
    pub retained_by: Retention,
    pub bytes_before: u64,
    pub bytes_after: u64,
    /// Every event up to this number is in the archive.
    pub upto: u64,
}

pub enum Failed {
    /// Exit 4.
    Log(String),
    /// Exit 5: the kept events would read differently.
    Differs(String),
}

/// Compact the log in `dir`. `if_over`: do nothing unless the log in use
/// is at least this many bytes and at least twice what the last
/// compaction left.
pub fn compact(
    dir: &Path,
    keep_days: i64,
    keep_recent: usize,
    if_over: Option<u64>,
    dry_run: bool,
) -> Result<Outcome, Failed> {
    compact_with(
        dir,
        chrono::Duration::days(keep_days),
        keep_recent,
        if_over,
        dry_run,
        None,
        "manual",
    )
}

fn protected_cards(events: &[Event], protect: &Protection) -> BTreeSet<u64> {
    events
        .iter()
        .filter(|e| {
            e.linked_card().is_some_and(|n| protect.cards.contains(&n))
                || e.key.as_ref().is_some_and(|key| protect.keys.contains(key))
        })
        .filter_map(Event::linked_card)
        .collect()
}

fn compact_with(
    dir: &Path,
    window: chrono::Duration,
    keep_recent: usize,
    if_over: Option<u64>,
    dry_run: bool,
    manifest: Option<&Path>,
    trigger: &str,
) -> Result<Outcome, Failed> {
    let result = compact_inner(dir, window, keep_recent, if_over, dry_run, manifest);
    if !dry_run && dir.is_dir() {
        if let Err(e) = super::health::record(dir, trigger, &result) {
            eprintln!("log compact: 无法保存本机统计: {}", e.1);
        }
    }
    result
}

fn compact_inner(
    dir: &Path,
    window: chrono::Duration,
    keep_recent: usize,
    if_over: Option<u64>,
    dry_run: bool,
    manifest: Option<&Path>,
) -> Result<Outcome, Failed> {
    let log = Log::at(dir);
    let io = |e: super::log::LogError| Failed::Log(e.to_string());
    let (base, segments, upto) = log.bytes_and_upto().map_err(io)?;
    let bytes = base.saturating_add(segments);
    let mut outcome = Outcome {
        compacted: false,
        dry_run,
        skipped: None,
        events_before: 0,
        events_after: 0,
        cards_archived: Vec::new(),
        cards_protected: Vec::new(),
        retained_by: Retention::default(),
        bytes_before: bytes,
        bytes_after: bytes,
        upto,
    };
    if let Some(least) = if_over {
        if bytes < least || bytes < base.saturating_mul(2) {
            outcome.skipped = Some("在用的日志还不够大".to_string());
            return Ok(outcome);
        }
    }
    let mut seen = (0usize, 0usize, Vec::new());
    let mut decide = |events: &[Event]| -> Result<(Rebase, Protection), String> {
        let now = Utc::now();
        let protect = Protection::for_retention(manifest)?;
        let (plan, retained_by) = protected_plan(events, now, window, keep_recent, &protect);
        outcome.retained_by = retained_by;
        outcome.cards_protected = protected_cards(events, &protect).into_iter().collect();
        same_reading(events, &plan, now)?;
        protect.recheck(manifest)?;
        seen = (
            events.len(),
            plan.keep.len(),
            plan.gone.iter().map(|g| g.card).collect(),
        );
        Ok((
            Rebase {
                keep: plan.keep,
                gone: plan.gone,
            },
            protect,
        ))
    };
    if dry_run {
        let (events, floor, head) = log.snapshot().map_err(io)?;
        // Validate archived boundaries just like the writer, but do not
        // take a lock, trim a torn tail or stage any temporary files.
        if floor.upto > 0 {
            log.page(head, 1, |_| false).map_err(io)?;
        }
        outcome.upto = floor.upto;
        decide(&events).map_err(Failed::Differs)?;
    } else {
        match log.rebase_checked(|events, _| {
            let (plan, protect) = decide(events)?;
            Ok((plan, move || protect.recheck(manifest)))
        }) {
            Ok(Some(floor)) => {
                outcome.compacted = true;
                outcome.upto = floor.upto;
            }
            Ok(None) => {}
            Err(AppendError::Refused(why)) => return Err(Failed::Differs(why)),
            Err(AppendError::Log(e)) => return Err(io(e)),
        }
    }
    (
        outcome.events_before,
        outcome.events_after,
        outcome.cards_archived,
    ) = seen;
    if outcome.events_before == outcome.events_after {
        outcome.skipped = Some("没有可以归档的".to_string());
    }
    let (base, segments, upto) = log.bytes_and_upto().map_err(io)?;
    outcome.bytes_after = base.saturating_add(segments);
    if !dry_run && !outcome.compacted {
        outcome.upto = upto;
    }
    Ok(outcome)
}

/// How large the log in use may grow before the outer loop's watcher
/// compacts it: `OLP_LOG_COMPACT_MIB`, 32 by default, 0 for never.
pub fn auto_threshold() -> Option<u64> {
    let mib = std::env::var("OLP_LOG_COMPACT_MIB")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .unwrap_or(32);
    (mib > 0).then_some(mib.saturating_mul(1024 * 1024))
}

/// What the watcher's compaction keeps: cards quiet for fewer than
/// `OLP_LOG_COMPACT_KEEP_DAYS` days (14) and the `OLP_LOG_COMPACT_KEEP`
/// most recently settled (10).
pub fn auto_keep() -> (i64, usize) {
    let read = |name: &str| std::env::var(name).ok().and_then(|v| v.trim().parse().ok());
    (
        read("OLP_LOG_COMPACT_KEEP_DAYS")
            .filter(|n| (0..=36_500).contains(n))
            .unwrap_or(14),
        std::env::var("OLP_LOG_COMPACT_KEEP")
            .ok()
            .and_then(|v| v.trim().parse().ok())
            .unwrap_or(10),
    )
}

/// A time or event threshold is opt-in and independent of byte growth.
/// An invalid setting must not silently shorten the retention period.
pub(super) struct Automatic {
    bytes: u64,
    events: Option<u64>,
    interval: Option<u64>,
    window: chrono::Duration,
    keep: usize,
}

impl Automatic {
    pub(super) fn load() -> Result<Option<Self>, String> {
        let get = |name: &str, max: u64| -> Result<Option<u64>, String> {
            match std::env::var(name) {
                Err(std::env::VarError::NotPresent) => Ok(None),
                Ok(s) if s.trim().is_empty() => Ok(None),
                Ok(s) => s
                    .trim()
                    .parse::<u64>()
                    .ok()
                    .filter(|v| *v <= max)
                    .map(Some)
                    .ok_or_else(|| format!("{name} 必须是 0 到 {max} 的整数")),
                Err(_) => Err(format!("{name} 必须是 UTF-8 文本")),
            }
        };
        let mib = get("OLP_LOG_COMPACT_MIB", u64::MAX / (1024 * 1024))?.unwrap_or(32);
        if mib == 0 {
            return Ok(None);
        }
        let days = get("OLP_LOG_COMPACT_KEEP_DAYS", 36_500)?;
        let hours = get("OLP_LOG_COMPACT_KEEP_HOURS", 36_500 * 24)?;
        if days.is_some() && hours.is_some() {
            return Err(
                "OLP_LOG_COMPACT_KEEP_HOURS 和 OLP_LOG_COMPACT_KEEP_DAYS 只能指定一项".into(),
            );
        }
        Ok(Some(Self {
            bytes: mib * 1024 * 1024,
            events: get("OLP_LOG_COMPACT_MAX_EVENTS", u64::MAX)?.filter(|&n| n > 0),
            interval: get("OLP_LOG_COMPACT_INTERVAL_SECS", u64::MAX)?.filter(|&n| n > 0),
            window: chrono::Duration::hours(hours.unwrap_or(days.unwrap_or(14) * 24) as i64),
            keep: get("OLP_LOG_COMPACT_KEEP", usize::MAX as u64)?.unwrap_or(10) as usize,
        }))
    }

    pub(super) fn check(
        &self,
        dir: &Path,
        events: u64,
        now: u64,
        last: &AutoCheck,
    ) -> Result<Option<Outcome>, Failed> {
        let (base, segments) = Log::at(dir)
            .bytes()
            .map_err(|e| Failed::Log(e.to_string()))?;
        let bytes = base.saturating_add(segments);
        // Successful size/count checks back off until 25% growth. An
        // explicit periodic check can reclaim records which have aged out.
        let grew = |value: u64, previous: u64| {
            previous == 0 || value >= previous.saturating_add(previous.div_ceil(4))
        };
        let by_size = bytes >= self.bytes
            && bytes >= base.saturating_mul(2)
            && grew(bytes, last.compacted_at);
        let by_count = self
            .events
            .is_some_and(|n| events >= n && grew(events, last.compacted_events));
        let by_time = self.interval.is_some_and(|seconds| {
            last.checked_at == 0 || now.saturating_sub(last.checked_at) >= seconds
        });
        if !by_size && !by_count && !by_time {
            return Ok(None);
        }
        let triggers = [
            (by_size, "bytes"),
            (by_count, "events"),
            (by_time, "interval"),
        ]
        .into_iter()
        .filter_map(|(yes, name)| yes.then_some(name))
        .collect::<Vec<_>>()
        .join("+");
        compact_with(dir, self.window, self.keep, None, false, None, &triggers).map(Some)
    }
}

/// Kept in the watcher's durable cursor. Only successful checks count.
#[derive(Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub(super) struct AutoCheck {
    pub compacted_at: u64,
    pub compacted_events: u64,
    pub checked_at: u64,
}

/// `argv` is what follows `olp log compact`.
pub fn run(argv: &[String]) -> i32 {
    let prog = "olp log compact";
    let (mut window, mut keep_recent, mut if_over) = (None, 10usize, None);
    let mut manifest = None;
    let (mut dry_run, mut as_json, mut rest) = (false, false, Vec::new());
    let mut words = argv.iter();
    while let Some(word) = words.next() {
        let mut number = || words.next().and_then(|v| v.parse::<u64>().ok());
        let ok = match word.as_str() {
            "-h" | "--help" => {
                println!("{USAGE}");
                return 0;
            }
            "--dry-run" => {
                dry_run = true;
                true
            }
            "--json" => {
                as_json = true;
                true
            }
            "--keep-days" if window.is_none() => number()
                .map(|n| window = Some(chrono::Duration::days(n.min(36_500) as i64)))
                .is_some(),
            "--keep-hours" if window.is_none() => number()
                .map(|n| window = Some(chrono::Duration::hours(n.min(36_500 * 24) as i64)))
                .is_some(),
            "--protect-manifest" if manifest.is_none() => {
                manifest = words.next().map(Path::new);
                manifest.is_some()
            }
            "--keep" => number().map(|n| keep_recent = n as usize).is_some(),
            "--if-over" => number()
                .map(|n| if_over = Some(n.saturating_mul(1024 * 1024)))
                .is_some(),
            other if other.starts_with("--") => false,
            other => {
                rest.push(other.to_string());
                true
            }
        };
        if !ok {
            eprintln!("{prog}: 参数不对: {word}\n{USAGE}");
            return 2;
        }
    }
    let [dir] = rest.as_slice() else {
        eprintln!("{USAGE}");
        return 2;
    };
    if !Path::new(dir).is_dir() {
        eprintln!("{prog}: 日志目录不存在: {dir}");
        return 2;
    }
    let outcome = match compact_with(
        Path::new(dir),
        window.unwrap_or_else(|| chrono::Duration::days(14)),
        keep_recent,
        if_over,
        dry_run,
        manifest,
        "manual",
    ) {
        Ok(outcome) => outcome,
        Err(Failed::Log(why)) => {
            eprintln!("{prog}: {why}");
            return 4;
        }
        Err(Failed::Differs(why)) => {
            eprintln!("{prog}: 留下的事件与完整日志读起来不一致({why}),没有写");
            return 5;
        }
    };
    if as_json {
        println!("{}", json!(outcome));
        return 0;
    }
    let moved = outcome.events_before - outcome.events_after;
    match &outcome.skipped {
        Some(why) => println!("没有压缩:{why}"),
        None => println!(
            "{}:{} 条事件移入归档,留下 {} 条;归档了 {} 张卡;在用的日志 {} → {} 字节",
            if dry_run { "会压缩" } else { "已压缩" },
            moved,
            outcome.events_after,
            outcome.cards_archived.len(),
            outcome.bytes_before,
            outcome.bytes_after,
        ),
    }
    0
}

/// `argv` is what follows `olp log history`.
pub fn history(argv: &[String]) -> i32 {
    let prog = "olp log history";
    let (mut card, mut as_json, mut rest) = (None, false, Vec::new());
    let mut words = argv.iter();
    while let Some(word) = words.next() {
        let ok = match word.as_str() {
            "-h" | "--help" => {
                println!("{USAGE}");
                return 0;
            }
            "--json" => {
                as_json = true;
                true
            }
            "--card" => {
                card = words
                    .next()
                    .and_then(|v| v.trim_start_matches('#').parse::<u64>().ok());
                card.is_some()
            }
            other if other.starts_with("--") => false,
            other => {
                rest.push(other.to_string());
                true
            }
        };
        if !ok {
            eprintln!("{prog}: 参数不对: {word}\n{USAGE}");
            return 2;
        }
    }
    let [dir] = rest.as_slice() else {
        eprintln!("{USAGE}");
        return 2;
    };
    if !Path::new(dir).is_dir() {
        eprintln!("{prog}: 日志目录不存在: {dir}");
        return 2;
    }
    let events = match Log::at(dir).history() {
        Ok(events) => events,
        Err(e) => {
            eprintln!("{prog}: {e}");
            return 4;
        }
    };
    for event in events
        .iter()
        .filter(|e| card.is_none() || e.linked_card() == card)
    {
        if as_json {
            println!("{}", json!(event));
            continue;
        }
        let said = ["title", "text", "node", "result", "question"]
            .iter()
            .filter_map(|field| event.data.get(field).and_then(|v| v.as_str()))
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        println!(
            "{:>7}  {}  {}{}  {}  {}",
            event.seq,
            event.ts,
            event.kind,
            event
                .linked_card()
                .map(|c| format!(" #{c}"))
                .unwrap_or_default(),
            event.actor,
            said.chars().take(120).collect::<String>(),
        );
    }
    0
}

/// Read-only operational counters without replaying archived segments.
pub fn status(argv: &[String]) -> i32 {
    const HELP: &str = "用法: octoloop log status <日志目录> [--json]";
    let mut dir = None;
    let mut json = false;
    for word in argv {
        match word.as_str() {
            "--help" | "-h" => {
                println!("{HELP}");
                return 0;
            }
            "--json" => json = true,
            s if !s.starts_with('-') && dir.is_none() => dir = Some(Path::new(s)),
            _ => {
                eprintln!("{HELP}");
                return 2;
            }
        }
    }
    let Some(dir) = dir.filter(|p| p.is_dir()) else {
        eprintln!("{HELP}\n需要已存在的日志目录");
        return 2;
    };
    match Log::at(dir).monitored(false) {
        Ok((_, s)) => {
            if json {
                println!("{}", json!(s));
            } else {
                println!(
                    "当前序号 {}，在用事件 {}，在用字节 {}（基线 {}，分段 {}）",
                    s.head_seq, s.active_events, s.active_bytes, s.base_bytes, s.segment_bytes
                );
                println!(
                    "已归档至 {}，归档卡 {}，上次压缩 {}，本机监听 {}",
                    s.archive_upto,
                    s.archived_cards,
                    s.last_compaction_at.as_deref().unwrap_or("无"),
                    s.local_watchers
                        .map_or_else(|| "未知".to_string(), |n| n.to_string())
                );
            }
            0
        }
        Err(e) => {
            eprintln!("octoloop log status: {e}");
            if matches!(e, super::log::LogError::Busy) {
                75
            } else {
                4
            }
        }
    }
}

/// Page the complete history without acquiring a writer lock. A reader
/// checkpoints next_seq + next_cursor only after processing the entire page.
pub fn query(argv: &[String], lookup: bool) -> i32 {
    const HELP: &str = "用法: octoloop log tail <目录> [--after-seq N] [--cursor 摘要] [--limit 100] [--json]\n      octoloop log lookup <目录> [--key K | --card N] [--generation N] [--after-seq N] [--limit 100] [--json]";
    let mut generation = None;
    let (mut dir, mut after, mut cursor, mut key, mut card, mut limit, mut json_output) =
        (None, 0u64, None, None, None, 100usize, false);
    let mut args = argv.iter().map(String::as_str);
    while let Some(arg) = args.next() {
        let ok = match arg {
            "--help" | "-h" => {
                println!("{HELP}");
                return 0;
            }
            "--json" => {
                json_output = true;
                true
            }
            "--after-seq" => args
                .next()
                .and_then(|s| s.parse().ok())
                .map(|n| after = n)
                .is_some(),
            "--cursor" => {
                cursor = args.next();
                cursor.is_some_and(|c| c.len() == 64 && c.bytes().all(|b| b.is_ascii_hexdigit()))
            }
            "--limit" => args
                .next()
                .and_then(|s| s.parse().ok())
                .filter(|n| (1..=10_000).contains(n))
                .map(|n| limit = n)
                .is_some(),
            "--generation" if lookup && generation.is_none() => {
                generation = args
                    .next()
                    .and_then(|s| s.parse::<u64>().ok())
                    .filter(|n| *n > 0);
                generation.is_some()
            }
            "--key" if lookup && key.is_none() => {
                key = args.next();
                key.is_some_and(|s| !s.is_empty())
            }
            "--card" if lookup && card.is_none() => {
                card = args.next().and_then(|s| s.parse::<u64>().ok());
                card.is_some()
            }
            path if !path.starts_with('-') && dir.is_none() => {
                dir = Some(path);
                true
            }
            _ => false,
        };
        if !ok {
            eprintln!("{HELP}");
            return 2;
        }
    }
    let Some(dir) = dir.filter(|p| Path::new(p).is_dir()) else {
        eprintln!("{HELP}");
        return 2;
    };
    if (lookup && generation.is_none() && key.is_none() && card.is_none())
        || (key.is_some() && card.is_some())
        || (cursor.is_some() && after == 0)
    {
        eprintln!("{HELP}");
        return 2;
    }
    let log = Log::at(dir);
    let page = log.query_page(
        after,
        limit,
        |_| true,
        lookup.then_some(super::log::Lookup {
            key,
            card,
            generation,
        }),
    );
    if matches!(page, Err(super::log::LogError::Busy)) {
        if json_output {
            println!(
                "{}",
                json!({"error":"日志正在变更，请从原游标重试","after_seq":after,"retryable":true,"gap":false})
            );
        }
        eprintln!("olp log: 日志正在变更，请从原游标重试");
        return 75;
    }
    let result = page.map_err(|e| e.to_string()).and_then(|p| {
        if cursor.is_some() && p.anchor.as_deref() != cursor {
            Err(format!("序号 {after} 的游标摘要不符，日志可能已替换"))
        } else {
            Ok(p)
        }
    });
    match result {
        Ok(page) => {
            if json_output {
                println!(
                    "{}",
                    serde_json::to_string(&page).expect("serialize history page")
                );
            } else {
                for event in page.events {
                    println!("{}", json!(event));
                }
            }
            0
        }
        Err(why) => {
            if json_output {
                println!("{}", json!({"error":why, "after_seq":after, "gap":true}));
            }
            eprintln!("olp log: {why}，不要推进游标");
            4
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn make_event(
        seq: u64,
        ts: DateTime<Utc>,
        kind: &str,
        unit: Option<&str>,
        data: serde_json::Value,
    ) -> Event {
        Event {
            seq,
            ts: ts.to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
            kind: kind.to_string(),
            card: None,
            actor: "外环(hub)".to_string(),
            unit: unit.map(str::to_string),
            key: None,
            data,
            who: None,
        }
    }

    #[test]
    fn old_superseded_unit_state_tuned_and_relayed_are_compacted_and_preserved_in_history() {
        let now = Utc::now();
        let old = now - chrono::Duration::days(30);
        let recent = now - chrono::Duration::days(1);

        let events = vec![
            // unit_state for m07: all old -> keep only latest (seq 3).
            make_event(
                1,
                old,
                "unit_state",
                Some("m07"),
                json!({"state": "healthy"}),
            ),
            make_event(
                2,
                old,
                "unit_state",
                Some("m07"),
                json!({"state": "degraded"}),
            ),
            make_event(
                3,
                old,
                "unit_state",
                Some("m07"),
                json!({"state": "offline"}),
            ),
            // unit_state for m08: old (seq 4) superseded by recent (seq 5) -> drop 4, keep 5.
            make_event(4, old, "unit_state", Some("m08"), json!({"state": "stale"})),
            make_event(
                5,
                recent,
                "unit_state",
                Some("m08"),
                json!({"state": "healthy"}),
            ),
            // General tuned follow_up_after: old 6, 7 (trial), 8 (judged) -> drop 6 & 7, keep 8.
            make_event(
                6,
                old,
                "tuned",
                None,
                json!({"name": "follow_up_after", "value": 600, "previous": 900}),
            ),
            make_event(
                7,
                old,
                "tuned",
                None,
                json!({"name": "follow_up_after", "value": 480, "previous": 600, "trial": true}),
            ),
            make_event(
                8,
                old,
                "tuned",
                None,
                json!({"name": "follow_up_after", "value": 480, "previous": 480, "judges": 7, "verdict": "kept"}),
            ),
            // General tuned review_backlog_max: open trial (seq 9) -> kept.
            make_event(
                9,
                old,
                "tuned",
                None,
                json!({"name": "review_backlog_max", "value": 4, "previous": 0, "trial": true}),
            ),
            // Per-unit tuned follow_up_after for m07: old 10 superseded by old 11 -> drop 10, keep 11.
            make_event(
                10,
                old,
                "tuned",
                None,
                json!({"name": "follow_up_after", "unit": "m07", "value": 1200, "previous": null}),
            ),
            make_event(
                11,
                old,
                "tuned",
                None,
                json!({"name": "follow_up_after", "unit": "m07", "value": 1800, "previous": 1200}),
            ),
            // Per-unit tuned stall_quiet for m08: set then cleared -> drop 12, keep 13.
            make_event(
                12,
                old,
                "tuned",
                None,
                json!({"name": "stall_quiet", "unit": "m08", "value": 900, "previous": null}),
            ),
            make_event(
                13,
                old,
                "tuned",
                None,
                json!({"name": "stall_quiet", "unit": "m08", "value": null, "previous": 900}),
            ),
            // relayed for parent 5: old 14 superseded by old 15 -> drop 14, keep 15.
            make_event(
                14,
                old,
                "relayed",
                None,
                json!({"parent": {"card": 5}, "sha": "aaa111", "acked": false}),
            ),
            make_event(
                15,
                old,
                "relayed",
                None,
                json!({"parent": {"card": 5}, "sha": "bbb222", "acked": true}),
            ),
            // relayed for parent 6: old 16 superseded by recent 17 -> drop 16, keep 17.
            make_event(
                16,
                old,
                "relayed",
                None,
                json!({"parent": {"card": 6}, "sha": "ccc333", "acked": false}),
            ),
            make_event(
                17,
                recent,
                "relayed",
                None,
                json!({"parent": {"card": 6}, "sha": "ddd444", "acked": true}),
            ),
        ];

        let p = plan(&events, now, 14, 10);
        let kept_seqs: Vec<u64> = p.keep.iter().map(|e| e.seq).collect();
        assert_eq!(kept_seqs, [3, 5, 8, 9, 11, 13, 15, 17]);
        assert_eq!(same_reading(&events, &p, now), Ok(()));

        // End-to-end compaction on disk: active log stays bounded while history keeps all 17.
        let dir = tempfile::tempdir().unwrap();
        let seg = dir.path().join("events-000001.jsonl");
        let mut file = std::fs::File::create(&seg).unwrap();
        for event in &events {
            writeln!(file, "{}", serde_json::to_string(event).unwrap()).unwrap();
        }
        drop(file);

        let outcome = compact(dir.path(), 14, 10, None, false).unwrap_or_else(|_| panic!("failed"));
        assert!(outcome.compacted);
        assert_eq!((outcome.events_before, outcome.events_after), (17, 8));

        let log = Log::at(dir.path());
        let active_seqs: Vec<u64> = log.read().unwrap().iter().map(|e| e.seq).collect();
        assert_eq!(active_seqs, [3, 5, 8, 9, 11, 13, 15, 17]);
        let history_seqs: Vec<u64> = log.history().unwrap().iter().map(|e| e.seq).collect();
        assert_eq!(history_seqs, (1..=17).collect::<Vec<_>>());
    }

    #[test]
    fn same_reading_catches_missing_unit_knob_trial_unit_state_or_relayed() {
        let now = Utc::now();
        let old = now - chrono::Duration::days(30);
        let events = vec![
            make_event(
                1,
                old,
                "unit_state",
                Some("m07"),
                json!({"state": "healthy"}),
            ),
            make_event(
                2,
                old,
                "tuned",
                None,
                json!({"name": "follow_up_after", "unit": "m07", "value": 1800, "previous": null}),
            ),
            make_event(
                3,
                old,
                "tuned",
                None,
                json!({"name": "review_backlog_max", "value": 3, "previous": 0, "trial": true}),
            ),
            make_event(
                4,
                old,
                "relayed",
                None,
                json!({"parent": {"card": 9}, "sha": "abc123", "acked": true}),
            ),
        ];

        for (drop_seq, expected) in [
            (1u64, "单元状态不一致"),
            (2u64, "按单元设的旋钮值不一致"),
            (3u64, "旋钮的值不一致"),
            (4u64, "上级交付记录不一致"),
        ] {
            let bad = Plan {
                keep: events
                    .iter()
                    .filter(|e| e.seq != drop_seq)
                    .cloned()
                    .collect(),
                gone: Vec::new(),
            };
            let err = same_reading(&events, &bad, now).unwrap_err();
            assert!(err.contains(expected), "seq {drop_seq}: {err}");
        }

        // Dropping an open trial that kept the same value as default still fails open_trial check.
        let trial_same_val = vec![make_event(
            1,
            old,
            "tuned",
            None,
            json!({"name": "follow_up_after", "value": 900, "previous": 900, "trial": true}),
        )];
        let bad_trial = Plan {
            keep: Vec::new(),
            gone: Vec::new(),
        };
        let err = same_reading(&trial_same_val, &bad_trial, now).unwrap_err();
        assert!(err.contains("试行中的旋钮改动不一致"), "{err}");
    }
}
