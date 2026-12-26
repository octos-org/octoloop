//! Dependencies refer to immutable, already registered plans. A task can
//! therefore only have edges pointing to a strictly earlier event. The
//! archived projection carries the actual decision, not just "gone".
use super::{Plan, Task};
use crate::olp::{
    log::{Event, Floor, Log, TaskOutcome},
    ops::{self, Result, fail},
};
use std::collections::{BTreeMap, BTreeSet};

pub(super) fn validate(plan: &Plan) -> Result<()> {
    for (name, items) in [
        ("depends_on", &plan.depends_on),
        ("after_experiments", &plan.after_experiments),
        ("required_evidence", &plan.required_evidence),
    ] {
        let mut seen = BTreeSet::new();
        if items.len() > 64
            || items
                .iter()
                .any(|id| !ops::valid_name(id) || !seen.insert(id))
        {
            return fail(2, format!("{name} 最多 64 项，须为合法且不重复的标识"));
        }
    }
    if plan
        .after_experiments
        .iter()
        .any(|p| plan.depends_on.contains(p))
        || plan
            .paired_gate
            .as_ref()
            .is_some_and(|g| !g.valid(&plan.required_evidence))
    {
        return fail(
            2,
            "实验完成依赖和晋级依赖不能重复，配对门禁必须指定有效的证据和基线",
        );
    }
    if plan.depends_on.contains(&plan.id) || plan.after_experiments.contains(&plan.id) {
        return fail(2, "不能依赖自己");
    }
    Ok(())
}

/// All transitions are ordered by seq. A later alert, receipt on a
/// different card or compaction cannot turn a void into acceptance.
pub(in crate::olp) fn project(events: &[Event]) -> BTreeMap<u64, TaskOutcome> {
    let mut state = BTreeMap::new();
    for e in events {
        let Some(n) = e.card else { continue };
        if e.kind == "dispatched" {
            if let Some(id) = e.data["task"]["id"].as_str() {
                state.insert(
                    n,
                    TaskOutcome {
                        id: id.into(),
                        plan_sha256: e.data["task"]["plan_sha256"]
                            .as_str()
                            .unwrap_or_default()
                            .into(),
                        attempt_seq: e.seq,
                        state: "dispatched".into(),
                        decision_seq: None,
                        head: None,
                        evidence: vec![],
                        external_job: None,
                        unit_usage: None,
                    },
                );
            }
            continue;
        }
        let Some(item) = state.get_mut(&n) else {
            continue;
        };
        if e.kind == "usage" {
            item.unit_usage
                .get_or_insert_with(Default::default)
                .count(e);
            continue;
        }
        if item.state == "voided" {
            continue;
        }
        match e.kind.as_str() {
            "voided" | "accepted" => {
                item.state = e.kind.clone();
                item.decision_seq = Some(e.seq);
                item.external_job =
                    e.data["job_ref"]
                        .as_str()
                        .map(|reference| crate::olp::log::JobDecision {
                            job_ref: reference.to_owned(),
                            receipt_seq: e.data["receipt_seq"].as_u64().unwrap_or(0),
                            push_seq: e.data["push_seq"].as_u64(),
                        });
                item.evidence = e.data["evidence"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|v| v.as_u64())
                    .collect();
            }
            "returned" => {
                item.attempt_seq = e.seq;
                item.state = "returned".into();
                item.decision_seq = None;
                item.head = None;
                item.external_job = None;
                item.evidence.clear();
            }
            _ if item.state == "accepted" => (),
            "pushed" if e.data["attempt_seq"] == item.attempt_seq => {
                item.head = e.data["sha"].as_str().map(String::from);
            }
            "ack" if e.data["attempt_seq"] == item.attempt_seq => {
                item.state = match e.data["result"].as_str() {
                    Some("done") => "awaiting_review",
                    Some("wontdo") => "wontdo",
                    _ => "blocked",
                }
                .into();
            }
            "progress"
                if !matches!(
                    item.state.as_str(),
                    "awaiting_review" | "blocked" | "wontdo"
                ) && e.data["attempt_seq"] == item.attempt_seq
                    && matches!(
                        e.data["node"].as_str(),
                        Some("claimed" | "review" | "rework")
                    ) =>
            {
                item.state = "working".into();
            }
            _ => (),
        }
    }
    state
}

fn evidence_matches(
    events: &[Event],
    task: &Task,
    card: u64,
    row: &TaskOutcome,
    decision: u64,
) -> bool {
    let required = &task.plan.required_evidence;
    required.len() == row.evidence.len()
        && required.iter().zip(&row.evidence).all(|(name, seq)| {
            let Ok(at) = events.binary_search_by_key(seq, |e| e.seq) else {
                return false;
            };
            let e = &events[at];
            let req = &e.data["request"];
            let op = &req["operation"];
            let delivery = &op["delivery"];
            e.kind == "evidence_attested"
                && e.seq > row.attempt_seq
                && e.seq < decision
                && req["task"] == task.plan.id
                && req["task_seq"] == task.seq
                && req["plan_sha256"] == task.digest
                && op["action"] == "evidence"
                && op["name"] == *name
                && delivery["card"] == card
                && delivery["attempt_seq"] == row.attempt_seq
                && delivery["head"].as_str() == row.head.as_deref()
                && delivery["receipt_seq"]
                    .as_u64()
                    .is_some_and(|n| n > row.attempt_seq && n < e.seq)
        })
}

pub(in crate::olp) struct Graph {
    pub project: crate::olp::project::Registry,
    pub plans: BTreeMap<String, Task>,
    pub assignments: BTreeMap<String, (u64, TaskOutcome)>,
    completed: BTreeSet<String>,
    pub experiments: BTreeMap<String, bool>,
}

impl Graph {
    pub fn read(log: &Log, events: &[Event], floor: &Floor) -> Result<Self> {
        let registry = crate::olp::project::Registry::read(events)?;
        let mut plans: BTreeMap<String, Task> = BTreeMap::new();
        let mut order = Vec::new();
        let mut revoked = BTreeMap::new();
        for e in events {
            if e.kind == "approval_revoked" {
                if let Some(id) = e.data["task"].as_str() {
                    revoked.insert(id.to_string(), e.seq);
                }
            }
            if e.kind != "task_created" {
                continue;
            }
            let t = Task::from_event(e)?;
            if plans.contains_key(&t.plan.id)
                || t.plan.depends_on.iter().any(|id| !plans.contains_key(id))
                || t.plan
                    .after_experiments
                    .iter()
                    .any(|id| plans.get(id).is_none_or(|p| p.plan.paired_gate.is_none()))
            {
                return fail(4, "任务重复，依赖缺失或顺序有环");
            }
            order.push(t.plan.id.clone());
            plans.insert(t.plan.id.clone(), t);
        }
        let mut cards = project(events);
        let mut legacy = BTreeSet::new();
        for g in floor.gone.values() {
            if let Some(ref outcome) = g.task {
                cards.insert(g.card, outcome.clone());
            } else if g.key.as_deref().is_some_and(|k| {
                k.strip_prefix("task/")
                    .is_some_and(|id| plans.contains_key(id))
            }) {
                legacy.insert(g.card);
            }
        }
        if !legacy.is_empty() {
            let prior = log.page(0, usize::MAX, |e| {
                e.seq <= floor.upto && e.card.is_some_and(|n| legacy.contains(&n))
            })?;
            cards.extend(project(&prior.events));
            if !legacy.iter().all(|n| cards.contains_key(n)) {
                return fail(4, "无法核对归档任务的裁决");
            }
        }
        let mut assignments = BTreeMap::new();
        for (n, row) in cards {
            if !plans
                .get(&row.id)
                .is_some_and(|t| t.digest == row.plan_sha256 && t.seq < row.attempt_seq)
                || assignments.insert(row.id.clone(), (n, row)).is_some()
            {
                return fail(4, "任务的派单记录重复或与登记计划不符");
            }
        }
        registry.check_assignments(&plans, &assignments)?;
        // Registration order is topological. A parent withdrawn, returned
        // or re-accepted after its child invalidates the entire downstream
        // chain until each affected decision is reviewed again.
        let mut completed = BTreeSet::new();
        let mut experiments = BTreeMap::new();
        for id in order {
            let Some((card, row)) = assignments.get(&id) else {
                continue;
            };
            let Some(decision) = row.decision_seq else {
                continue;
            };
            if row.state != "accepted" {
                continue;
            }
            let t = &plans[&id];
            registry.verify_decision(t, *card, row, decision)?;
            if decision <= revoked.get(&id).copied().unwrap_or(0) {
                continue;
            }
            if !evidence_matches(events, t, *card, row, decision) {
                return fail(4, "采认记录引用的证据与任务、交付或轮次不符");
            }
            if t.plan.depends_on.iter().all(|parent| {
                completed.contains(parent)
                    && assignments[parent]
                        .1
                        .decision_seq
                        .is_some_and(|s| s < decision)
            }) && t.plan.after_experiments.iter().all(|parent| {
                experiments.contains_key(parent)
                    && assignments[parent]
                        .1
                        .decision_seq
                        .is_some_and(|s| s < decision)
            }) {
                if let Some(passed) =
                    crate::olp::approval::evidence::verdict(events, t, &row.evidence)?
                {
                    experiments.insert(id.clone(), passed);
                    if !passed {
                        continue;
                    }
                }
                completed.insert(id);
            }
        }
        Ok(Self {
            project: registry,
            plans,
            assignments,
            completed,
            experiments,
        })
    }

    pub fn completed(&self, id: &str) -> bool {
        self.completed.contains(id)
    }

    pub fn waiting<'a>(&self, t: &'a Task) -> Vec<&'a String> {
        t.plan
            .depends_on
            .iter()
            .filter(|id| !self.completed(id))
            .chain(
                t.plan
                    .after_experiments
                    .iter()
                    .filter(|id| !self.experiments.contains_key(*id)),
            )
            .collect()
    }
    pub fn check_parents(&self, plan: &Plan) -> Result<()> {
        if plan
            .depends_on
            .iter()
            .any(|id| !self.plans.contains_key(id))
            || plan.after_experiments.iter().any(|id| {
                self.plans
                    .get(id)
                    .is_none_or(|p| p.plan.paired_gate.is_none())
            })
        {
            return fail(5, "前置任务必须先登记，不允许前向引用或循环依赖");
        }
        Ok(())
    }
    pub fn admit(&self, t: &Task) -> Result<()> {
        if self.plans.get(&t.plan.id) != Some(t) {
            return fail(5, "任务计划已变化");
        }
        if let Some(id) = self.waiting(t).first() {
            return fail(5, format!("前置任务 {id} 尚未有效采认"));
        }
        self.project.admit(t)
    }
    /// Rank by the number of tasks this one alone can unblock right now.
    /// Do not count already dispatched children or still-blocked diamonds.
    pub fn unlocks(&self) -> BTreeMap<&str, usize> {
        let mut counts = BTreeMap::new();
        for t in self
            .plans
            .values()
            .filter(|t| !self.assignments.contains_key(&t.plan.id))
        {
            if let [id] = self.waiting(t).as_slice() {
                *counts.entry(id.as_str()).or_default() += 1;
            }
        }
        counts
    }
}
