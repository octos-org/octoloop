//! A single projection for detailed task status and a compact handoff.
//! A binding means the dispatcher has a locator to reconcile. It is never
//! a liveness signal, proof of possession, or an instruction to start work.
use super::{graph::Graph, schedule};
use crate::olp::{
    approval,
    log::{Event, Floor, Log},
    ops::{Result, fail},
};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

pub(super) fn report(
    log: &Log,
    events: &[Event],
    floor: &Floor,
    head: u64,
    id: Option<&str>,
    brief: bool,
) -> Result<Value> {
    let graph = Graph::read(log, events, floor)?;
    let unlocks = graph.unlocks();
    let require = approval::requirement(events)?;
    let snoozed = crate::olp::cards::snoozed(events, chrono::Local::now().date_naive());
    let mut grants = BTreeMap::new();
    let mut evidence: BTreeMap<&str, Vec<Value>> = BTreeMap::new();
    let mut owners: BTreeMap<_, _> = floor
        .gone
        .iter()
        .filter_map(|(&card, g)| Some((card, g.unit.as_deref()?)))
        .collect();
    let mut bindings = BTreeMap::new();
    let mut closed = BTreeSet::new();
    for e in events {
        let request = &e.data["request"];
        match e.kind.as_str() {
            "approved" if request["operation"]["action"] == "dispatch" => {
                if let Some(key) = request["task"].as_str() {
                    grants.insert(key, e.seq);
                }
            }
            "approval_revoked" => {
                if let Some(key) = e.data["task"].as_str() {
                    grants.remove(key);
                }
            }
            "dispatched" => {
                if let (Some(card), Some(unit)) = (e.card, e.unit.as_deref()) {
                    owners.insert(card, unit);
                }
            }
            "evidence_attested" if !brief => {
                if let Some(key) = request["task"].as_str() {
                    evidence.entry(key).or_default().push(json!({"seq":e.seq,
                    "operation":request["operation"],"fingerprint":e.data["fingerprint"]}));
                }
            }
            "session_bound" => {
                if let Some(uuid) = e.data["id"].as_str() {
                    bindings.insert(uuid, e);
                }
            }
            "session_closed" => {
                if let Some(uuid) = e.data["id"].as_str() {
                    closed.insert(uuid);
                }
            }
            _ => (),
        }
    }
    let mut sessions: BTreeMap<_, Vec<_>> = BTreeMap::new();
    let mut unclosed = 0;
    for (uuid, e) in bindings {
        if closed.contains(uuid) {
            continue;
        }
        unclosed += 1;
        let scope = &e.data["context"]["scope"];
        let a = &scope["attempt"];
        if let (Some(n), Some(seq)) = (a["card"].as_u64(), a["attempt_seq"].as_u64()) {
            sessions
                .entry((n, seq))
                .or_default()
                .push(json!({"id":uuid,"role":scope["role"],"bound_seq":e.seq}));
        }
    }
    let mut plans: Vec<_> = graph.plans.values().collect();
    plans.sort_by_key(|task| task.seq);
    let mut tasks = Vec::new();
    for task in plans {
        let key = &task.plan.id;
        if id.is_some_and(|wanted| wanted != key) {
            continue;
        }
        let current = graph.assignments.get(key);
        let complete = graph.completed(key);
        let verdict = graph.experiments.get(key);
        if brief
            && (complete || verdict.is_some() || current.is_some_and(|(_, s)| s.state == "voided"))
        {
            continue;
        }
        let mut row = task.binding();
        if let Some(reference) = &task.plan.request_ref {
            row["request"] = graph
                .project
                .task_view(reference, current.map(|(_, s)| s.attempt_seq))?;
        }
        let missing = graph.waiting(task);
        row["card"] = json!(current.map(|(n, _)| n));
        row["assigned_unit"] = json!(current.and_then(|(n, _)| owners.get(n)));
        row["attempt_seq"] = json!(current.map(|(_, s)| s.attempt_seq));
        row["state"] = json!(current.map_or(
            if missing.is_empty() {
                "pending"
            } else {
                "waiting"
            },
            |(_, s)| s.state.as_str()
        ));
        if let Some(until) = current.and_then(|(n, _)| snoozed.get(n)) {
            row["state"] = "snoozed".into();
            row["snoozed_until"] = json!(until);
        }
        row["priority"] = task.plan.priority.into();
        row["waiting_for"] = json!(missing);
        row["satisfies_dependencies"] = json!(complete);
        if task.plan.paired_gate.is_some() {
            row["experiment_complete"] = json!(verdict.is_some());
            row["paired_passed"] = json!(verdict);
        }
        row["unlocks"] = json!(unlocks.get(key.as_str()).copied().unwrap_or_default());
        row["decision_seq"] = json!(current.and_then(|(_, s)| s.decision_seq));
        row["head"] = json!(current.and_then(|(_, s)| s.head.as_ref()));
        row["accepted_evidence"] = json!(current.map(|(_, s)| &s.evidence));
        row["requires_human_approval"] = require
            .needs_signature(
                Some(task),
                task.plan.resource.is_some() || graph.project.needs_resources(task)?,
            )
            .into();
        row["recorded_approval_seq"] = json!(grants.get(key.as_str()));
        row["session_bindings"] = json!(
            current
                .and_then(|(n, s)| sessions.remove(&(*n, s.attempt_seq)))
                .unwrap_or_default()
        );
        if brief {
            row["title"] = json!(task.plan.title);
            row["go_once_count"] = json!(task.plan.go_once.len());
            row["required_evidence"] = json!(task.plan.required_evidence);
        } else {
            row["attestations"] = json!(evidence.remove(key.as_str()).unwrap_or_default());
            row["plan"] = json!(task.plan);
        }
        tasks.push(row);
    }
    if id.is_some() && tasks.is_empty() {
        return fail(5, "找不到任务");
    }
    let mut value = json!({"head_seq":head,"tasks":tasks,"scheduler":schedule::policy(events)?,
        "unclosed_session_bindings":unclosed});
    if brief && graph.project.initialized() {
        value["request_inbox"] = graph.project.inbox(&graph, head);
    }
    Ok(value)
}
