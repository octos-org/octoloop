//! A signed attestation binds a separately reviewed artifact to a precise
//! delivery. It is not a test runner. The signer is responsible for checking
//! the host, review or device evidence before signing the canonical request.
use super::{Proof, Purpose, epoch, identify, policy, required, signers, verified};
use crate::olp::{
    cards,
    log::{Draft, Event, Floor, Log},
    ops::{self, Fault, Result, fail},
    task::{Task, graph::Graph},
};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::path::Path;

/// The receipt and the most recent pushed object are independent identities.
/// A fresh receipt or a new push (even of the same SHA) invalidates evidence.
#[derive(Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub(super) struct Delivery {
    card: u64,
    attempt_seq: u64,
    receipt_seq: u64,
    push_seq: Option<u64>,
    head: Option<String>,
}

fn delivery(events: &[Event], t: &Task) -> Result<Delivery> {
    let sent = t
        .assigned(events)
        .ok_or_else(|| Fault(5, "任务尚未投递".into()))?;
    if sent.data["task"] != t.binding() {
        return fail(5, "任务派单与计划不符");
    }
    let n = sent.card.ok_or_else(|| Fault(4, "任务没有卡号".into()))?;
    let start = cards::activation(events, n).ok_or_else(|| Fault(5, "执行轮次已失效".into()))?;
    cards::check_attempt(events, n, Some(start.seq)).map_err(|s| Fault(5, s))?;
    let about = || {
        events
            .iter()
            .rev()
            .filter(|e| e.card == Some(n) && e.seq > start.seq)
    };
    let ack = about()
        .find(|e| e.kind == "ack")
        .filter(|e| e.data["result"] == "done" && e.data["attempt_seq"] == start.seq)
        .ok_or_else(|| Fault(5, "采认登记任务前须先取得本轮 done 回执".into()))?;
    let push = about().find(|e| e.kind == "pushed");
    let head = push
        .map(|e| {
            let sha = e.data["sha"].as_str().unwrap_or("");
            if e.data["attempt_seq"] != start.seq
                || !matches!(sha.len(), 40 | 64)
                || !sha.bytes().all(|b| b.is_ascii_hexdigit())
            {
                return fail(5, "提交轮次或完整 SHA 不符");
            }
            if e.seq > ack.seq {
                return fail(5, "候选提交晚于回执，请针对新提交重新回报");
            }
            Ok(sha.to_string())
        })
        .transpose()?;
    Ok(Delivery {
        card: n,
        attempt_seq: start.seq,
        receipt_seq: ack.seq,
        push_seq: push.map(|e| e.seq),
        head,
    })
}

pub(super) fn challenge(
    events: &[Event],
    task: &Task,
    name: &str,
    environment: &str,
    artifact: &Path,
) -> Result<Purpose> {
    let op = Purpose::Evidence {
        name: name.to_owned(),
        environment: environment.to_owned(),
        artifact_sha256: ops::digest(&ops::limited(artifact, 64 * 1024 * 1024)?),
        delivery: delivery(events, task)?,
    };
    validate(events, task, &op)?;
    Ok(op)
}

pub(super) fn validate(events: &[Event], t: &Task, op: &Purpose) -> Result<()> {
    if let Purpose::Evidence {
        name,
        artifact_sha256,
        environment,
        delivery: d,
    } = op
    {
        if !t.plan.required_evidence.contains(name)
            || !ops::valid_name(environment)
            || !crate::olp::protect::valid_hash(artifact_sha256)
            || artifact_sha256 == &ops::digest(&[])
            || delivery(events, t)? != *d
        {
            return fail(5, "证据名称、环境、制品摘要或交付轮次不符");
        }
    }
    Ok(())
}

pub(in crate::olp) struct Acceptance {
    task: Task,
    delivery: Delivery,
    dispatch: Option<Proof>,
    attestations: Vec<(Purpose, Proof)>,
}

/// Verify signatures without holding the log write lock.
pub(in crate::olp) fn prepare(log: &Log, path: &Path, n: u64) -> Result<Option<Acceptance>> {
    let events = log.read()?;
    let Some(id) = events
        .iter()
        .find(|e| e.card == Some(n) && e.kind == "dispatched")
        .and_then(|e| e.data["task"]["id"].as_str())
    else {
        return Ok(None);
    };
    let t = Task::get(&events, id)?;
    let d = delivery(&events, &t)?;
    let dispatch = if required(&events, Some(&t), t.plan.resource.is_some())? {
        Some(verified(&events, &t, &Purpose::Dispatch, path)?)
    } else {
        None
    };
    let mut attestations = Vec::new();
    for name in &t.plan.required_evidence {
        let op = events
            .iter()
            .rev()
            .find(|e| {
                let request = &e.data["request"];
                e.kind == "evidence_attested"
                    && request["task"] == id
                    && request["operation"]["name"] == *name
                    && e.seq > epoch(&events, id)
            })
            .ok_or_else(|| Fault(5, format!("缺少本轮签名证据 {name}")))?;
        let purpose: Purpose = serde_json::from_value(op.data["request"]["operation"].clone())?;
        if !matches!(&purpose,Purpose::Evidence{name:n,..} if n==name) {
            return fail(4, "证据记录不符");
        }
        let proof = verified(&events, &t, &purpose, path)?;
        attestations.push((purpose, proof));
    }
    Ok(Some(Acceptance {
        task: t,
        delivery: d,
        dispatch,
        attestations,
    }))
}

/// Recheck the exact same snapshot under the writer lock. A receipt, push,
/// return, revocation or trust root change cannot race the decision.
pub(in crate::olp) fn commit(
    log: &Log,
    floor: &Floor,
    events: &[Event],
    n: u64,
    proof: Option<&Acceptance>,
    draft: &mut Draft,
) -> Result<()> {
    let Some(e) = events
        .iter()
        .find(|e| e.card == Some(n) && e.kind == "dispatched" && e.data["task"].is_object())
    else {
        return Ok(());
    };
    let p = proof.ok_or_else(|| Fault(5, "缺少任务采认核对记录".into()))?;
    let t = &p.task;
    Graph::read(log, events, floor)?.admit(t)?;
    if e.data["task"] != t.binding()
        || Task::get(events, &t.plan.id)? != *t
        || delivery(events, t)? != p.delivery
        || required(events, Some(t), t.plan.resource.is_some())? != p.dispatch.is_some()
    {
        return fail(5, "签批范围或交付已变化，请重新采认");
    }
    let check = |op: &Purpose, proof: &Proof| -> Result<u64> {
        let policy = policy(events)?;
        signers(&policy)?;
        let current = super::grant(events, t, op)?;
        if proof.expires <= Utc::now() || identify(current, &policy)? != proof.digest {
            return fail(5, "签批或证据已过期或撤销");
        }
        Ok(current.seq)
    };
    if let Some(grant) = &p.dispatch {
        draft.data["approval_seq"] = check(&Purpose::Dispatch, grant)?.into();
    }
    let ids: Vec<u64> = p
        .attestations
        .iter()
        .map(|(op, proof)| check(op, proof))
        .collect::<Result<_>>()?;
    draft.data["evidence"] = json!(ids);
    draft.data["attempt_seq"] = p.delivery.attempt_seq.into();
    draft.data["receipt_seq"] = p.delivery.receipt_seq.into();
    draft.data["head"] = json!(p.delivery.head);
    Ok(())
}
