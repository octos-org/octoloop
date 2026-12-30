//! Controller-independent execution receipts. The adapter supplies authenticated
//! observations. No path here submits, cancels, allocates or executes anything.
mod cli;
use super::{Demand, Registry, ensure};
use crate::olp::{
    log::{Event, TaskOutcome},
    ops::{self, Fault, Result},
    protect::valid_hash,
    task::Task,
};
use chrono::{DateTime, Utc};
pub(crate) use cli::run;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub(super) struct Ticket {
    pub(super) scope: String,
    pub(super) request_ref: String,
    pub(super) task: String,
    task_seq: u64,
    plan_sha256: String,
    card: u64,
    attempt_seq: u64,
    push_seq: Option<u64>,
    head: Option<String>,
    scheduler: String,
    resource: Option<crate::olp::protect::Binding>,
    needs_execution_plan: bool,
    pub(super) input_sha256: String,
    pub(super) resources: Demand,
}

impl Ticket {
    fn reference(&self) -> Result<String> {
        Ok(ops::digest(&serde_json::to_vec(&(
            "octoloop-job-v1",
            self,
        ))?))
    }

    fn matches(&self, t: &Task, n: u64, attempt: u64) -> bool {
        t.plan.request_ref.as_ref() == Some(&self.request_ref)
            && self.task == t.plan.id
            && self.task_seq == t.seq
            && self.plan_sha256 == t.digest
            && self.card == n
            && self.attempt_seq == attempt
            && self.resource == t.plan.resource
            && self.needs_execution_plan != t.plan.go_once.is_empty()
    }
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(deny_unknown_fields)]
struct Instance {
    id: String,
    submitted_at: DateTime<Utc>,
    restart_count: u32,
}

#[derive(Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct Witness {
    source: String,
    sha256: String,
}

#[derive(Clone, Copy, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub(super) enum Outcome {
    Succeeded,
    Failed,
    Cancelled,
    NotSubmitted,
    /// The scheduler's history is incomplete. There is no attributed
    /// runtime, result, or permission to replay this request.
    UnknownSettled,
}

#[derive(Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub(super) struct Usage {
    pub(super) queue_seconds: u64,
    pub(super) run_seconds: u64,
    pub(super) cost_usd_micros: Option<u64>,
}

#[derive(Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
enum Observation {
    Queued {},
    Running {
        resources: Demand,
        allocation_sha256: String,
        execution_sha256: Option<String>,
    },
    StopReserved {},
    Unknown {},
    Terminal {
        outcome: Outcome,
        artifact_sha256: Option<String>,
        usage: Option<Usage>,
    },
    Quarantined {},
    Cleared {
        controller: Witness,
        node: Witness,
    },
}

#[derive(Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub(super) struct Report {
    job_ref: String,
    attempt_seq: u64,
    previous_seq: u64,
    observation_sha256: String,
    instance: Option<Instance>,
    observation: Observation,
}

#[derive(Clone, Copy, Serialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub(super) enum Phase {
    Prepared,
    Queued,
    Running,
    Stopping,
    Unknown,
    Terminal,
    Quarantined,
    Cleared,
}

pub(super) struct Job {
    ticket: Ticket,
    pub(super) reference: String,
    pub(super) seq: u64,
    phase: Phase,
    known: Phase,
    instance: Option<Instance>,
    allocation: Option<String>,
    execution: Option<String>,
    pub(super) outcome: Option<Outcome>,
    pub(super) artifact: Option<String>,
    pub(super) usage: Option<Usage>,
    receipts: BTreeMap<u64, (u64, Report)>,
}

impl Job {
    fn new(ticket: Ticket, reference: String, seq: u64) -> Self {
        Self {
            ticket,
            reference,
            seq,
            phase: Phase::Prepared,
            known: Phase::Prepared,
            instance: None,
            allocation: None,
            execution: None,
            outcome: None,
            artifact: None,
            usage: None,
            receipts: BTreeMap::new(),
        }
    }

    pub(super) fn summary_key(&self) -> (&str, Phase) {
        (&self.ticket.request_ref, self.phase)
    }

    pub(super) fn cleared(&self) -> bool {
        self.phase == Phase::Cleared
    }

    pub(super) fn view(&self, admin: bool) -> Value {
        let mut view = json!({"phase":self.phase,"outcome":self.outcome,"released":self.cleared(),
            "usage":self.usage,"attempt_seq":self.ticket.attempt_seq});
        if admin {
            view["job_ref"] = json!(self.reference);
            view["seq"] = self.seq.into();
            view["ticket"] = json!(self.ticket);
            view["instance"] = json!(self.instance);
            view["allocation_sha256"] = json!(self.allocation);
            view["execution_sha256"] = json!(self.execution);
            view["artifact_sha256"] = json!(self.artifact);
            view["latest_observation_sha256"] = json!(
                self.receipts
                    .last_key_value()
                    .map(|(_, (_, r))| &r.observation_sha256)
            );
            view["requires_reconciliation"] =
                matches!(self.phase, Phase::Unknown | Phase::Quarantined).into();
        }
        view
    }

    fn duplicate(&self, r: &Report) -> Result<Option<u64>> {
        if let Some((seq, old)) = self.receipts.get(&r.previous_seq) {
            ensure(old == r, "同一状态版本已记录其他回执")?;
            return Ok(Some(*seq));
        }
        Ok(None)
    }

    fn advance(&mut self, r: Report, seq: u64) -> Result<()> {
        use Observation::*;
        ensure(
            self.seq == r.previous_seq
                && self.ticket.attempt_seq == r.attempt_seq
                && valid_hash(&r.observation_sha256),
            "回执版本、轮次或观察摘要无效",
        )?;
        if let Some(i) = &r.instance {
            ensure(
                ops::valid_name(&i.id) && i.restart_count == 0,
                "拒绝无效实例或调度器自动重启",
            )?;
        }
        if !matches!(r.observation, Observation::Queued { .. }) || self.instance.is_some() {
            ensure(r.instance == self.instance, "外部作业实例已变化")?;
        }
        let phase = match &r.observation {
            Unknown {} => {
                ensure(
                    matches!(
                        self.phase,
                        Phase::Prepared | Phase::Queued | Phase::Running | Phase::Stopping
                    ) && self.instance == r.instance,
                    "未知回执与原实例不符或已经终结",
                )?;
                Phase::Unknown
            }
            Queued {} => {
                ensure(
                    r.instance.is_some()
                        && (self.known == Phase::Prepared
                            || (self.phase == Phase::Unknown && self.known == Phase::Queued)),
                    "无法登记排队实例",
                )?;
                Phase::Queued
            }
            Running {
                resources,
                allocation_sha256,
                execution_sha256,
            } => {
                ensure(
                    self.ticket.needs_execution_plan == execution_sha256.is_some()
                        && execution_sha256.as_deref().is_none_or(valid_hash),
                    "执行计划摘要缺失、无效或不适用于本作业",
                )?;
                ensure(
                    r.instance.is_some()
                        && self.known == Phase::Queued
                        && self.phase != Phase::Unknown
                        && resources == &self.ticket.resources
                        && valid_hash(allocation_sha256),
                    "实际分配、限时或调度阶段与申请不符",
                )?;
                self.allocation = Some(allocation_sha256.clone());
                self.execution = execution_sha256.clone();
                Phase::Running
            }
            StopReserved {} => {
                ensure(
                    r.instance.is_some() && matches!(self.phase, Phase::Queued | Phase::Running),
                    "仅可为已核实的排队或运行实例登记一次撤单",
                )?;
                Phase::Stopping
            }
            Terminal {
                outcome,
                artifact_sha256,
                usage,
            } => {
                ensure(
                    matches!(
                        self.known,
                        Phase::Prepared | Phase::Queued | Phase::Running | Phase::Stopping
                    ),
                    "终态不可覆盖",
                )?;
                if matches!(outcome, Outcome::NotSubmitted | Outcome::UnknownSettled) {
                    ensure(
                        self.phase == Phase::Unknown
                            && self.known == Phase::Prepared
                            && r.instance.is_none()
                            && usage.is_none(),
                        "仅允许核销未绑定、无用量的失联申请",
                    )?;
                } else {
                    ensure(
                        r.instance.is_some() && self.instance.is_some(),
                        "缺少已绑定的调度实例",
                    )?;
                }
                if *outcome == Outcome::Succeeded {
                    ensure(
                        self.allocation.is_some()
                            && artifact_sha256.as_deref().is_some_and(valid_hash),
                        "成功回执需要运行记录和制品摘要",
                    )?;
                } else {
                    ensure(artifact_sha256.is_none(), "未成功的作业不能发布结果")?;
                }
                if let Some(u) = usage {
                    ensure(
                        u.queue_seconds <= u32::MAX.into()
                            && u.run_seconds <= u32::MAX.into()
                            && (self.allocation.is_some() || u.run_seconds == 0),
                        "用量与运行阶段不符",
                    )?;
                }
                self.outcome = Some(*outcome);
                self.artifact = artifact_sha256.clone();
                self.usage = usage.clone();
                Phase::Terminal
            }
            Quarantined {} => {
                ensure(
                    self.phase == Phase::Terminal,
                    "只允许隔离尚未清场的终态作业",
                )?;
                Phase::Quarantined
            }
            Cleared { controller, node } => {
                ensure(
                    matches!(self.phase, Phase::Terminal | Phase::Quarantined)
                        && ops::valid_name(&controller.source)
                        && ops::valid_name(&node.source)
                        && controller.source != node.source
                        && valid_hash(&controller.sha256)
                        && valid_hash(&node.sha256)
                        && controller.sha256 != node.sha256,
                    "缺少控制端和执行端两份独立清场凭据",
                )?;
                Phase::Cleared
            }
        };
        self.instance = r.instance.clone();
        if phase != Phase::Unknown {
            self.known = phase;
        }
        self.phase = phase;
        self.seq = seq;
        self.receipts.insert(r.previous_seq, (seq, r));
        Ok(())
    }
}

#[derive(Default)]
pub(super) struct Jobs {
    pub(super) by_ref: BTreeMap<String, Job>,
    attempts: BTreeMap<u64, String>,
    latest: BTreeMap<String, u64>,
    instances: BTreeSet<(String, Instance)>,
    live_ids: BTreeSet<(String, String)>,
}

impl Jobs {
    pub(super) fn frozen(&self, reference: &str) -> bool {
        self.latest
            .get(reference)
            .and_then(|a| self.get(*a))
            .is_some_and(|j| {
                matches!(
                    j.phase,
                    Phase::Stopping | Phase::Unknown | Phase::Terminal | Phase::Quarantined
                )
            })
    }

    pub(super) fn start(&mut self, ticket: Ticket, seq: u64) -> Result<()> {
        let reference = ticket.reference()?;
        if let Some(attempt) = self.latest.get(&ticket.request_ref) {
            ensure(
                ticket.attempt_seq > *attempt
                    && self.get(*attempt).is_some_and(|j| {
                        j.cleared()
                            && j.outcome != Some(Outcome::UnknownSettled)
                            && !j.ticket.needs_execution_plan
                            && j.seq < ticket.attempt_seq
                    }),
                "上轮尚未清场或一次性授权不可重用",
            )?;
        }
        ensure(
            ticket.attempt_seq > ticket.task_seq
                && ticket.attempt_seq < seq
                && ticket.card > 0
                && ops::valid_name(&ticket.scheduler)
                && valid_hash(&ticket.plan_sha256)
                && self
                    .attempts
                    .insert(ticket.attempt_seq, reference.clone())
                    .is_none(),
            "本轮已有提交意图",
        )?;
        self.latest
            .insert(ticket.request_ref.clone(), ticket.attempt_seq);
        self.by_ref
            .insert(reference.clone(), Job::new(ticket, reference, seq));
        Ok(())
    }

    pub(super) fn get(&self, attempt: u64) -> Option<&Job> {
        self.attempts.get(&attempt).and_then(|r| self.by_ref.get(r))
    }

    fn find(&self, reference: &str) -> Result<&Job> {
        self.by_ref
            .get(reference)
            .ok_or_else(|| Fault(5, "找不到本项目的作业".into()))
    }

    fn apply(&mut self, r: Report, seq: u64, reconcile: bool) -> Result<()> {
        let job = self
            .by_ref
            .get_mut(&r.job_ref)
            .ok_or_else(|| Fault(5, "未登记提交意图".into()))?;
        ensure(
            reconcile == matches!(job.phase, Phase::Unknown | Phase::Quarantined),
            "未知或隔离中的作业只能通过 reconcile 核销，普通回执请用 record",
        )?;
        let binding = job.instance.is_none();
        job.advance(r, seq)?;
        if let Some(i) = &job.instance {
            let key = (job.ticket.scheduler.clone(), i.id.clone());
            if binding {
                ensure(
                    self.instances
                        .insert((job.ticket.scheduler.clone(), i.clone()))
                        && self.live_ids.insert(key.clone()),
                    "作业实例已绑定或旧编号尚未核销",
                )?;
            }
            if job.cleared() {
                self.live_ids.remove(&key);
            }
        }
        Ok(())
    }
}

impl Registry {
    /// Record a stop intent under the same lock as the current instance.
    /// A lost response must never grant another cancellation attempt, even
    /// when the controller reuses job numbers. A stop can race normal exit.
    pub(super) fn apply_report(
        &mut self,
        report: Report,
        reconcile: bool,
        replay: Option<&Event>,
    ) -> Result<()> {
        let job = self.jobs.find(&report.job_ref)?;
        let e = self.entry(&job.ticket.request_ref)?;
        let authorized =
            e.cancelled.is_none() && self.granted(&e.subject, e.grant_seq, super::Role::Member);
        match report.observation {
            Observation::Running { .. } => {
                ensure(
                    authorized && (replay.is_some() || self.active(e)),
                    "已取消或授权失效的申请不能启动",
                )?;
            }
            Observation::StopReserved {} if authorized => {
                // Historical TTL checks use the persisted time (millisecond
                // precision), never the replayer's clock.
                let expired = match replay {
                    Some(row) => {
                        let when = DateTime::parse_from_rfc3339(&row.ts)
                            .map_err(|_| Fault(4, "撤单时间无效".into()))?;
                        self.grants[&e.subject].expires_at.timestamp_millis()
                            <= when.timestamp_millis()
                    }
                    None => !self.active(e),
                };
                ensure(expired, "当前申请未撤回且授权仍有效")?;
            }
            _ => {}
        }
        self.jobs
            .apply(report, replay.map_or(0, |row| row.seq), reconcile)
    }

    pub(in crate::olp) fn check_assignments(
        &self,
        plans: &BTreeMap<String, Task>,
        assignments: &BTreeMap<String, (u64, TaskOutcome)>,
    ) -> Result<()> {
        for job in self.jobs.by_ref.values() {
            let ticket = &job.ticket;
            let valid = assignments.get(&ticket.task).is_some_and(|(n, state)| {
                ticket.matches(&plans[&ticket.task], *n, ticket.attempt_seq)
                    && state.attempt_seq >= ticket.attempt_seq
                    && (job.cleared()
                        || state.decision_seq.is_none() && state.attempt_seq == ticket.attempt_seq)
            });
            if !valid {
                return ops::fail(4, "外部作业缺少对应派单或上轮尚未核销");
            }
        }
        Ok(())
    }

    /// The short-lived handoff order still has to pass its own independent
    /// lease, grant and generation checks. A queue receipt never replaces it.
    pub(in crate::olp) fn check_handoff(
        &self,
        t: &Task,
        card: u64,
        attempt: u64,
        digest: &str,
        timeout_secs: u32,
        events: &[Event],
    ) -> Result<()> {
        if !self.needs_resources(t)? {
            return Ok(());
        }
        let Some(j) = self.jobs.get(attempt) else {
            return ops::fail(5, "本轮缺少已核对的外部作业");
        };
        ensure(
            j.ticket.matches(t, card, attempt)
                && j.phase == Phase::Running
                && j.execution.as_deref() == Some(digest)
                && timeout_secs <= j.ticket.resources.max_seconds
                && !events
                    .iter()
                    .any(|e| e.card == Some(card) && e.kind == "pushed" && e.seq > j.seq),
            "本轮外部作业、执行计划、限时或交付版本不符",
        )
    }

    /// A return cannot strand an active execution in the previous attempt.
    pub(in crate::olp) fn check_transition(
        events: &[Event],
        card: u64,
        returning: bool,
    ) -> Result<()> {
        let Some(sent) = events
            .iter()
            .find(|e| e.kind == "dispatched" && e.card == Some(card))
        else {
            return Ok(());
        };
        let Some(id) = sent.data["task"]["id"].as_str() else {
            return Ok(());
        };
        let t = Task::get(events, id)?;
        if t.plan.request_ref.is_none() {
            return Ok(());
        }
        let p = Self::read(events)?;
        let start = crate::olp::cards::activation(events, card)
            .ok_or_else(|| Fault(5, "找不到当前轮次".into()))?;
        if let Some(j) = p.jobs.get(start.seq) {
            ensure(j.cleared(), "本轮外部作业未核销，先对账和清场")?;
            if returning {
                ensure(
                    j.outcome != Some(Outcome::UnknownSettled),
                    "历史未知的作业已经封存，不允许重投原申请",
                )?;
                ensure(
                    t.plan.go_once.is_empty(),
                    "一次性授权不能用于返工，请另立计划",
                )?;
            }
        }
        if returning {
            p.admit(&t)?;
        }
        Ok(())
    }

    pub(in crate::olp) fn verify_decision(
        &self,
        t: &Task,
        card: u64,
        row: &TaskOutcome,
        decision: u64,
    ) -> Result<()> {
        // Historical decisions are checked against the recorded attempt, not
        // today's grant expiry. Revocations are evaluated separately by Graph.
        let valid = match &row.external_job {
            Some(d) => {
                d.receipt_seq < decision
                    && self
                        .accept_job(
                            t,
                            card,
                            row.attempt_seq,
                            d.push_seq,
                            row.head.as_deref(),
                            d.receipt_seq,
                        )
                        .is_ok_and(|r| r.as_ref() == Some(&d.job_ref))
            }
            None => !self.needs_resources(t)?,
        };
        if !valid {
            return ops::fail(4, "采认与外部作业、交付或清场回执不符");
        }
        Ok(())
    }

    pub(in crate::olp) fn accept_job(
        &self,
        t: &Task,
        card: u64,
        attempt: u64,
        push_seq: Option<u64>,
        head: Option<&str>,
        receipt: u64,
    ) -> Result<Option<String>> {
        let Some(reference) = &t.plan.request_ref else {
            return Ok(None);
        };
        if self.entry(reference)?.request.resources.is_none() {
            return Ok(None);
        }
        let j = self
            .jobs
            .get(attempt)
            .ok_or_else(|| Fault(5, "本轮缺少外部作业".into()))?;
        ensure(
            j.ticket.matches(t, card, attempt)
                && j.cleared()
                && j.outcome == Some(Outcome::Succeeded)
                && j.ticket.push_seq == push_seq
                && j.ticket.head.as_deref() == head
                && receipt > j.seq,
            "作业未成功清场、提交已变动或需要清场后重新回执",
        )?;
        Ok(Some(j.reference.clone()))
    }
}
