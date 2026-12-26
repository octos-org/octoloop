//! Actionable, redacted operator work. The watcher sends only a fixed
//! instruction. A closed historical event must not wake a new operator.
use super::{
    Registry, durable,
    job::{Outcome, Phase},
};
use crate::olp::{
    log::{Event, Floor, Log},
    ops::Result,
    task::graph::Graph,
};
use serde::Serialize;
use serde_json::{Value, json};

#[derive(Serialize)]
struct Item<'a> {
    seq: u64,
    request_ref: &'a str,
    action: &'static str,
    task: Option<&'a str>,
    job_ref: Option<&'a str>,
}

impl Registry {
    fn pending<'a>(&'a self, g: &Graph) -> Vec<Item<'a>> {
        let mut items = vec![];
        for (reference, e) in &self.requests {
            let assigned = e.task.as_ref().and_then(|id| g.assignments.get(id));
            let mut item = Item {
                seq: e.seq,
                request_ref: reference,
                action: "review_request",
                task: e.task.as_deref(),
                job_ref: None,
            };
            let Some((_, s)) = assigned else {
                if e.task.is_none() && self.active(e) {
                    items.push(item);
                }
                continue;
            };
            if s.decision_seq.is_some() {
                continue;
            }
            let stopped = !self.active(e);
            if stopped {
                item.action = "stop_and_reconcile";
                item.seq = e.cancelled.unwrap_or(self.grants[&e.subject].last_change);
            }
            if let Some(job) = self.jobs.get(s.attempt_seq) {
                item.job_ref = Some(&job.reference);
                item.seq = item.seq.max(job.seq);
                item.action = match job.summary_key().1 {
                    Phase::Unknown | Phase::Quarantined => "manual_review",
                    Phase::Stopping => "confirm_stop",
                    Phase::Terminal => "verify_cleanup",
                    Phase::Cleared if stopped => "void_after_cleanup",
                    Phase::Cleared if job.outcome != Some(Outcome::Succeeded) => "review_failure",
                    _ if stopped => "stop_and_reconcile",
                    _ => continue,
                };
            } else if !stopped {
                continue;
            }
            items.push(item);
        }
        items.sort_by_key(|item| item.seq);
        items
    }

    pub(in crate::olp) fn inbox(&self, g: &Graph, head: u64) -> Value {
        let items = self.pending(g);
        json!({"project":self.name,"head_seq":head,"count":items.len(),"items":items})
    }

    pub(in crate::olp) fn initialized(&self) -> bool {
        !self.scope.is_empty()
    }
}

pub(in crate::olp) fn watch(
    log: &Log,
    events: &[Event],
    floor: &Floor,
    after: u64,
) -> Result<usize> {
    if !events.iter().any(durable) {
        return Ok(0);
    }
    let g = Graph::read(log, events, floor)?;
    Ok(g.project
        .pending(&g)
        .into_iter()
        .filter(|x| x.seq > after)
        .count())
}
