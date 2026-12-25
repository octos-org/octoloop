//! Only actionable deliveries may produce automatic wake-ups. Keep
//! ticket-bearing cards out of the ordinary wire buckets, so an older
//! watcher that cannot reconcile a local ledger cannot start them.
use super::{check_wake, graph::Graph};
use crate::olp::{
    execution,
    log::{Event, Floor, Log},
    ops::{Fault, Result, fail},
    protect::Protection,
};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::Path;

fn freeze(list: &mut Vec<Value>, row: &Value, reason: &str) {
    list.push(json!({"number":row["number"],"attempt_seq":row["attempt_seq"],"reason":reason}));
}

pub(in crate::olp) fn hub(
    log: &Log,
    path: &Path,
    events: &[Event],
    floor: &Floor,
    report: &mut Value,
) -> Result<()> {
    let assigned: BTreeMap<_, _> = events
        .iter()
        .filter(|e| e.kind == "dispatched")
        .filter_map(|e| e.card.map(|n| (n, e)))
        .collect();
    if !["items", "held"]
        .iter()
        .any(|k| report[*k].as_array().is_some_and(|a| !a.is_empty()))
    {
        return Ok(());
    }
    let graph = Graph::read(log, events, floor)?;
    // One current manifest per inbox snapshot. Never send local paths or
    // diagnostics about a different unit's resources over the wire.
    let protection = Protection::load(None);
    let mut checks = vec![];
    let mut manual = if let Some(rows) = report.get_mut("manual_review") {
        serde_json::from_value(rows.take())?
    } else {
        vec![]
    };
    for bucket in ["items", "held"] {
        let Some(rows) = report[bucket].as_array_mut() else {
            continue;
        };
        let mut eligible = Vec::new();
        for row in rows.drain(..) {
            let Some(sent) = row["number"].as_u64().and_then(|n| assigned.get(&n)) else {
                return fail(4, "收件箱缺少对应派单");
            };
            let task = sent.data["task"]["id"]
                .as_str()
                .and_then(|id| graph.plans.get(id));
            let allowed = protection.as_ref().is_ok_and(|leases| {
                task.is_none_or(|t| graph.admit(t).is_ok())
                    && check_wake(events, path, sent, task, leases, None).is_ok()
            });
            if !allowed {
                freeze(
                    &mut manual,
                    &row,
                    "请核对 Hub 上的前置任务、执行者、资源代次和签批",
                );
            } else if let Some(task) = task.filter(|t| !t.plan.go_once.is_empty()) {
                let initial = bucket == "items" && row["attempt_seq"] == sent.seq;
                checks.push(json!({"bucket":bucket,"row":row,"initial":initial,"tickets":task.plan.go_once}));
            } else {
                eligible.push(row);
            }
        }
        *rows = eligible;
    }
    if !checks.is_empty() {
        report["ticket_checks"] = checks.into();
    }
    if !manual.is_empty() {
        report["manual_review"] = manual.into();
    }
    Ok(())
}

pub(in crate::olp) fn local(report: &mut Value) -> Result<()> {
    let Some(checks) = report
        .as_object_mut()
        .and_then(|r| r.remove("ticket_checks"))
    else {
        return Ok(());
    };
    let malformed = || Fault(4, "Hub 的授权核对要求无效".into());
    let mut manual = if let Some(rows) = report.get_mut("manual_review") {
        serde_json::from_value(rows.take())?
    } else {
        vec![]
    };
    for check in checks.as_array().ok_or_else(malformed)? {
        let bucket = check["bucket"]
            .as_str()
            .filter(|n| matches!(*n, "items" | "held"))
            .ok_or_else(malformed)?;
        let row = &check["row"];
        let tickets: Vec<String> = serde_json::from_value(check["tickets"].clone())?;
        if tickets.is_empty()
            || tickets.len() > 32
            || !row["number"].is_u64()
            || !row["attempt_seq"].is_u64()
        {
            return Err(malformed());
        }
        let initial = bucket == "items" && check["initial"] == true;
        if let Err(e) = tickets
            .iter()
            .try_for_each(|id| execution::resume_ticket(id, initial).map(|_| ()))
        {
            freeze(
                &mut manual,
                row,
                &format!("GO_ONCE 待核对，暂停自动唤醒。{}", e.1),
            );
        } else {
            let mut card = row.clone();
            card["go_once"] = json!(tickets);
            report[bucket]
                .as_array_mut()
                .ok_or_else(malformed)?
                .push(card);
        }
    }
    for name in ["items", "held"] {
        if let Some(rows) = report[name].as_array_mut() {
            rows.sort_by_key(|row| row["number"].as_u64());
        }
    }
    if !manual.is_empty() {
        report["manual_review"] = manual.into();
    }
    Ok(())
}
