//! Scope at the source. Never serialize a plan, raw receipt, command, or
//! another member's record and then ask an untrusted client to redact it.
use super::{Entry, Registry, ensure, job::Job};
use crate::olp::{ops::Result, task::graph::Graph};
use serde_json::{Value, json};
use std::collections::BTreeMap;

impl Registry {
    pub(in crate::olp) fn task_view(&self, reference: &str, attempt: Option<u64>) -> Result<Value> {
        let e = self.entry(reference)?;
        Ok(
            json!({"request_ref":reference,"active":self.active(e),"cancel_requested":e.cancelled.is_some(),
            "job":attempt.and_then(|a|self.jobs.get(a)).map(|j|j.view(false))}),
        )
    }
}

fn state<'a>(g: &'a Graph, e: &Entry) -> (&'a str, Option<&'a Job>) {
    let Some((_, s)) = e.task.as_ref().and_then(|id| g.assignments.get(id)) else {
        if e.declined.is_some() {
            return ("declined", None);
        }
        if e.cancelled.is_some() {
            return ("cancelled", None);
        }
        if !g.project.active(e) {
            return ("expired", None);
        }
        return (
            if e.task.is_some() {
                "planned"
            } else {
                "submitted"
            },
            None,
        );
    };
    let job = g.project.jobs.get(s.attempt_seq);
    (s.state.as_str(), job)
}

pub(super) fn personal(g: &Graph, reference: &str, result: bool) -> Result<Value> {
    let e = g.project.entry(reference)?;
    let (phase, job) = state(g, e);
    let accepted = e
        .task
        .as_ref()
        .is_some_and(|id| g.completed(id) || g.experiments.contains_key(id));
    let mut row = json!({"request_id":e.request.request_id,"request_ref":reference,"seq":e.seq,
        "task_state":phase,"cancel_requested":e.cancelled.is_some(),"request_active":g.project.active(e),
        "decline_reason":e.declined,"job":job.map(|j|j.view(false)),"result_ready":accepted});
    if result {
        ensure(accepted, "尚无有效的项目采认结果")?;
        if let Some(id) = &e.task {
            let (_, s) = &g.assignments[id];
            row["result"] = json!({"decision_seq":s.decision_seq,"head":s.head,"attempt_seq":s.attempt_seq,
                "passes":g.completed(id),"artifact_sha256":job.and_then(|j|j.artifact.as_ref())});
        }
    }
    Ok(row)
}

pub(super) fn page(g: &Graph, owner: &str, after: u64) -> Result<Value> {
    let mut entries: Vec<_> = g
        .project
        .requests
        .iter()
        .filter(|(_, e)| {
            e.subject == owner
                && e.seq > after
                && g.project.granted(owner, e.grant_seq, super::Role::Member)
        })
        .collect();
    entries.sort_unstable_by_key(|(_, e)| e.seq);
    let more = entries.len() > 100;
    entries.truncate(100);
    let next = entries.last().map_or(after, |(_, e)| e.seq);
    let rows = entries
        .into_iter()
        .map(|(r, _)| personal(g, r, false))
        .collect::<Result<Vec<_>>>()?;
    Ok(json!({"items":rows,"next":next,"more":more}))
}

/// Adapter usage can be partial. Never turn missing costs into zero,
/// never add worker-reported API prices to a controller's charge.
#[derive(Default)]
struct Totals<'a> {
    tasks: BTreeMap<&'a str, u64>,
    job_counts: BTreeMap<super::job::Phase, u64>,
    outcomes: BTreeMap<super::job::Outcome, u64>,
    requests: u64,
    cancel_requests: u64,
    unreleased: u64,
    measured: u64,
    priced: u64,
    failed_priced: u64,
    queued: u128,
    runtime: u128,
    cost: u128,
    failed_cost: u128,
    units: BTreeMap<&'a str, u128>,
    reported: crate::olp::metrics::Usage,
}

impl<'a> Totals<'a> {
    fn request(&mut self, g: &'a Graph, e: &'a Entry) {
        self.requests += 1;
        self.cancel_requests += u64::from(e.cancelled.is_some());
        *self.tasks.entry(state(g, e).0).or_default() += 1;
        if let Some(usage) = e
            .task
            .as_ref()
            .and_then(|id| g.assignments.get(id))
            .and_then(|(_, s)| s.unit_usage.as_ref())
        {
            self.reported.add(usage);
        }
    }

    fn job(&mut self, e: &'a Entry, job: &Job) {
        *self.job_counts.entry(job.summary_key().1).or_default() += 1;
        self.unreleased += u64::from(!job.cleared());
        if let Some(outcome) = job.outcome {
            *self.outcomes.entry(outcome).or_default() += 1;
        }
        if let Some(u) = &job.usage {
            self.measured += 1;
            self.queued += u128::from(u.queue_seconds);
            self.runtime += u128::from(u.run_seconds);
            if let Some(r) = &e.request.resources {
                *self.units.entry(&r.kind).or_default() +=
                    u128::from(u.run_seconds) * u128::from(r.count);
            }
            if let Some(c) = u.cost_usd_micros {
                self.priced += 1;
                self.cost += u128::from(c);
                if job.outcome == Some(super::job::Outcome::Failed) {
                    self.failed_priced += 1;
                    self.failed_cost += u128::from(c);
                }
            }
        }
    }

    fn view(&self, show_labels: bool) -> Value {
        let unit_totals: Option<BTreeMap<_, _>> = self
            .units
            .iter()
            .map(|(&k, &v)| u64::try_from(v).ok().map(|n| (k, n)))
            .collect();
        let overflow = unit_totals.is_none()
            || [self.cost, self.queued, self.runtime]
                .into_iter()
                .any(|n| n > u128::from(u64::MAX));
        let number = |value: u128, count| u64::try_from(value).ok().filter(|_| count > 0);
        let reported = &self.reported;
        json!({"requests":self.requests,"cancel_requests":self.cancel_requests,
            "tasks":self.tasks,"jobs":self.job_counts,"outcomes":self.outcomes,
            "unreleased_jobs":self.unreleased,
            "unit_usage":{"reports":reported.reports,
                "input_tokens":(reported.input_reports>0).then_some(reported.input_tokens),
                "output_tokens":(reported.output_reports>0).then_some(reported.output_tokens),
                "cost_usd":(reported.cost_reports>0).then_some(reported.cost_usd),
                "seconds":(reported.duration_reports>0).then_some(reported.seconds),
                "cost_reports":reported.cost_reports},
            "usage":{"measured_jobs":self.measured,"priced_jobs":self.priced,"overflow":overflow,
                "queue_seconds":number(self.queued,self.measured),
                "run_seconds":number(self.runtime,self.measured),
                "resource_seconds":(self.measured>0 && show_labels).then_some(unit_totals),
                "cost_usd_micros":number(self.cost,self.priced),
                "priced_failed_jobs":self.failed_priced,
                "failed_cost_usd_micros":number(self.failed_cost,self.failed_priced)}})
    }
}

pub(super) fn summary(g: &Graph, owner: Option<&str>) -> Value {
    let mut totals = Totals::default();
    let allowed = |e: &Entry| {
        owner.is_none_or(|u| {
            u == e.subject && g.project.granted(u, e.grant_seq, super::Role::Member)
        })
    };
    for e in g.project.requests.values().filter(|e| allowed(e)) {
        totals.request(g, e);
    }
    for job in g.project.jobs.by_ref.values() {
        let e = &g.project.requests[job.summary_key().0];
        if allowed(e) {
            totals.job(e, job);
        }
    }
    // Resource labels are supplied by members. Even an aggregate grouped
    // by those labels would leak arbitrary strings into the observer view.
    totals.view(owner.is_some())
}

fn by_owner(g: &Graph) -> Value {
    let mut grouped = BTreeMap::<&str, Totals>::new();
    for e in g.project.requests.values() {
        grouped.entry(&e.subject).or_default().request(g, e);
    }
    for j in g.project.jobs.by_ref.values() {
        let e = &g.project.requests[j.summary_key().0];
        grouped.entry(&e.subject).or_default().job(e, j);
    }
    grouped
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v.view(true)))
        .collect()
}

pub(super) fn admin(g: &Graph, filter: Option<&str>, head: u64) -> Result<Value> {
    let p = &g.project;
    ensure(!p.scope.is_empty(), "项目未初始化")?;
    if let Some(reference) = filter {
        p.entry(reference)?;
    }
    let mut rows = vec![];
    for (r, e) in p
        .requests
        .iter()
        .filter(|(r, _)| filter.is_none_or(|f| f == *r))
    {
        let mut row = personal(g, r, false)?;
        row["subject"] = json!(e.subject);
        row["grant_seq"] = e.grant_seq.into();
        row["request"] = json!(e.request);
        row["task"] = json!(e.task);
        rows.push(row);
    }
    rows.sort_unstable_by_key(|v| v["seq"].as_u64());
    Ok(json!({"project":p.name,"scope":p.scope,"head_seq":head,
        "requests":rows,"summary":summary(g,None),"by_member":by_owner(g)}))
}
