//! Recovery is a read-only comparison. In particular, it never "replays"
//! an ACK, ticket, prompt or claim from an earlier connection.
use super::capacity::{Allocation, Holder, PaneState, Report};
use super::inbox::Partition;
use super::log::Event;
use super::ops::{Fault, Result};
use super::phase::{self, Phase};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

/// Apply the pane gate before constructing ticket checks or notifications.
/// Never send a different unit's profile, allocation or agent diagnostics.
pub(super) fn guard(dir: &Path, events: &[Event], unit: &str, head: u64, report: &mut Value) {
    if dir
        .join("capacity.json")
        .symlink_metadata()
        .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
        && !events
            .iter()
            .any(|e| e.unit.as_deref() == Some(unit) && e.data.get("allocation").is_some())
    {
        return;
    }
    let capacity = Report::build(
        dir,
        events,
        &super::unit::report(super::unit::DEFAULT_STALE),
    );
    if capacity.as_ref().is_ok_and(|r| !r.enabled) {
        return;
    }
    let view = capacity.as_ref().ok().and_then(|r| r.units.get(unit));
    let mut blocked = Vec::new();
    if let Some(v) = view {
        blocked.extend(
            v.reasons
                .iter()
                .copied()
                .filter(|r| !matches!(*r, "unit_limit" | "review_limit")),
        );
        if v.synced_seq.is_some_and(|s| s > head) {
            blocked.push("cursor_ahead");
        }
    } else {
        blocked.push("capacity_unconfirmed");
    }
    let holders = view
        .into_iter()
        .flat_map(|v| v.panes.iter().filter_map(|p| p.reported.as_ref()))
        .collect::<Vec<_>>();
    let anchor = super::log::Log::at(dir).cursor(events, head).ok().flatten();
    if head > 0 && anchor.is_none() {
        blocked.push("head_unconfirmed");
    }
    report["recovery"] = json!({"head_seq":head,"head_anchor":anchor,
        "confirmed_anchor":view.and_then(|v|v.anchor.as_deref()),"generation":view.map(|v|v.generation),
                                   "holders":holders,"blocked":blocked});
    let history = phase::by_card(events);
    let mut manual = Vec::new();
    for name in ["items", "held"] {
        let Some(rows) = report[name].as_array_mut() else {
            continue;
        };
        rows.retain_mut(|row| {
            let matched = || {
                let n = row["number"].as_u64()?;
                let seq = row["attempt_seq"].as_u64()?;
                let events = history.get(&n)?;
                let sent = events.iter().find(|e| e.kind == "dispatched")?;
                let a = phase::inspect(Partition::Working, events);
                let route = sent.data.get("allocation")?;
                let slots = route["slots"].as_array()?;
                if !blocked.is_empty()
                    || sent.unit.as_deref() != Some(unit)
                    || a.attempt_seq != seq
                    || row["pane"] != sent.data["pane"]
                    || slots.is_empty()
                    || !slots.iter().all(|p| {
                        view.is_some_and(|v| {
                            v.panes.iter().any(|s| {
                                s.reserved.as_ref().is_some_and(|h| {
                                    h.number == n && h.attempt_seq == seq && h.pane == p["pane"]
                                })
                            })
                        })
                    })
                {
                    return None;
                }
                // A local holder for a never-claimed card needs investigation,
                // not a second wake-up on the other side of a network break.
                if (name == "held")
                    != holders
                        .iter()
                        .any(|h| h.number == n && h.attempt_seq == seq)
                {
                    return None;
                }
                Some((a, route))
            };
            if let Some((activity, route)) = matched() {
                row["allocation"] = route.clone();
                row["phase"] = json!(activity.phase);
                row["checkpoint_seq"] = json!(activity.checkpoint_seq);
                true
            } else {
                manual.push(
                    json!({"number":row["number"],"attempt_seq":row["attempt_seq"],
                  "reason":"请核对 Hub 窗格占用、资源代次、租期和内环持有者"}),
                );
                false
            }
        });
    }
    if !manual.is_empty() {
        report["manual_review"] = manual.into();
    }
}

pub(super) struct Options {
    state: PaneState,
    output: Option<PathBuf>,
}

/// Keep acknowledgement and notification commands unaware of these flags.
pub(super) fn options(
    argv: &[String],
) -> std::result::Result<(Vec<String>, Option<Options>), String> {
    let mut kept = Vec::new();
    let (mut input, mut output) = (None, None);
    let mut it = argv.iter();
    while let Some(s) = it.next() {
        let target = match &**s {
            "--reconcile" => &mut input,
            "--write-state" => &mut output,
            _ => {
                kept.push(s.clone());
                continue;
            }
        };
        if target.is_some() {
            return Err(format!("{s} 不应重复"));
        }
        let path = it
            .next()
            .filter(|p| !p.starts_with("--") && !p.is_empty())
            .ok_or_else(|| format!("{s} 需要路径"))?;
        *target = Some(PathBuf::from(path));
    }
    let opts = match input {
        Some(p) => Some(Options {
            state: PaneState::read(&p)?,
            output,
        }),
        None if output.is_some() => return Err("--write-state 需要 --reconcile".into()),
        None => None,
    };
    Ok((kept, opts))
}
fn hold_set(holders: &[Holder]) -> BTreeSet<(String, u64, u64)> {
    holders
        .iter()
        .map(|h| (h.pane.clone(), h.number, h.attempt_seq))
        .collect()
}

impl Options {
    pub(super) fn matches(&self, unit: &str) -> bool {
        self.state.unit == unit
    }

    fn plan(&mut self, wire: &Value) -> Result<Value> {
        let wrong = || Fault(4, "Hub 缺少有效的窗格恢复信息，请核对两端版本和配置".into());
        if wire["unit"] != self.state.unit {
            return Err(wrong());
        }
        let recover = &wire["recovery"];
        let head = recover["head_seq"].as_u64().ok_or_else(wrong)?;
        let generation = recover["generation"].as_u64().ok_or_else(wrong)?;
        let reported: Vec<Holder> =
            serde_json::from_value(recover["holders"].clone()).map_err(|_| wrong())?;
        let mut issues: Vec<String> =
            serde_json::from_value(recover["blocked"].clone()).map_err(|_| wrong())?;
        if generation != self.state.generation {
            issues.push("generation_changed".into());
        }
        if head < self.state.synced_seq {
            issues.push("cursor_ahead".into());
        }
        if self.state.anchor.as_deref() != recover["confirmed_anchor"].as_str() {
            issues.push("heartbeat_cursor_disagrees".into());
        }
        if hold_set(&reported) != hold_set(&self.state.holders) {
            issues.push("heartbeat_disagrees".into());
        }
        let mut pending = hold_set(&self.state.holders);
        let mut rows = BTreeMap::new();
        for bucket in ["items", "held", "manual_review", "pickup_only", "snoozed"] {
            let list = match wire.get(bucket) {
                None if !matches!(bucket, "items" | "held") => continue,
                Some(rows) => rows.as_array().ok_or_else(wrong)?,
                _ => return Err(wrong()),
            };
            for row in list {
                let n = row["number"]
                    .as_u64()
                    .filter(|n| *n > 0)
                    .ok_or_else(wrong)?;
                let seq = row["attempt_seq"]
                    .as_u64()
                    .filter(|s| *s > 0 && *s <= head)
                    .ok_or_else(wrong)?;
                if rows.contains_key(&n) {
                    return Err(wrong());
                }
                let mut result = json!({"number":n,"attempt_seq":seq});
                let action = match bucket {
                    "manual_review" => "needs_review",
                    "pickup_only" => "confirm_only",
                    "snoozed" => "paused",
                    _ => {
                        let a: Allocation = serde_json::from_value(row["allocation"].clone())
                            .map_err(|_| wrong())?;
                        let phase: Phase =
                            serde_json::from_value(row["phase"].clone()).map_err(|_| wrong())?;
                        if a.generation != generation
                            || a.slots.is_empty()
                            || row["pane"] != a.destination()
                        {
                            return Err(wrong());
                        }
                        result["phase"] = json!(phase);
                        result["slots"] = json!(a.slots);
                        result["checkpoint_seq"] = row["checkpoint_seq"].clone();
                        let mut held = false;
                        for p in &a.slots {
                            held |= pending.remove(&(p.pane.clone(), n, seq));
                        }
                        match (bucket, held, phase) {
                            _ if row.get("go_once").is_some() || row.get("returned").is_some() => {
                                "needs_review"
                            }
                            ("items", false, Phase::Waiting) => "waiting",
                            (
                                "held",
                                true,
                                Phase::Claimed | Phase::Active | Phase::Review | Phase::Rework,
                            ) => "resume",
                            _ => "needs_review",
                        }
                    }
                };
                if action == "needs_review" {
                    issues.push(format!("check_card_{n}"));
                }
                result["action"] = json!(action);
                rows.insert(n, result);
            }
        }
        for (pane, n, seq) in pending {
            issues.push(format!("unmatched_holder:{pane}:{n}:{seq}"));
        }
        let clean = issues.is_empty();
        if !clean {
            for row in rows.values_mut() {
                if matches!(row["action"].as_str(), Some("resume" | "waiting")) {
                    row["action"] = json!("needs_review");
                }
            }
        }
        let old = self.state.synced_seq;
        if clean {
            self.state.synced_seq = head;
            self.state.anchor = recover["head_anchor"].as_str().map(str::to_owned);
            if head > 0 && self.state.anchor.is_none() {
                return Err(wrong());
            }
            self.state.validate(&self.state.unit).map_err(|_| wrong())?;
            if let Some(file) = &self.output {
                let parent = file
                    .parent()
                    .filter(|v| !v.as_os_str().is_empty())
                    .unwrap_or(Path::new("."));
                let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
                serde_json::to_writer(tmp.as_file_mut(), &self.state)?;
                tmp.as_file().sync_all()?;
                tmp.persist_noclobber(file)
                    .map_err(|e| Fault(4, format!("无法保存到新文件 ({})", e.error)))?;
            }
        }
        Ok(
            json!({"unit":self.state.unit,"generation":generation,"previous_seq":old,"head_seq":head,
                  "synced_seq":self.state.synced_seq,"clean":clean,"issues":issues,"cards":rows.into_values().collect::<Vec<_>>() }),
        )
    }

    pub(super) fn run(mut self, report: &Value) -> i32 {
        match self.plan(report) {
            Ok(plan) => {
                println!("{plan}");
                if plan["clean"] == true { 0 } else { 3 }
            }
            Err(Fault(code, why)) => {
                eprintln!("olp remote inbox: {why}");
                code
            }
        }
    }
}
