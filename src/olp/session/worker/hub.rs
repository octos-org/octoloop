//! The log is the only queue. A claim is an ordinary attempt-scoped
//! progress event plus a digest of the worker's private run descriptor.
//! No command, local path, provider credentials or session id crosses SSH.
use super::{
    Delivery, Provider, digest,
    state::{Mark, Stage},
};
use crate::olp::{
    cards, client,
    log::{AppendError, Draft, Event, Floor, Log},
    ops::{self, Fault, Result, fail},
    protect::{Protection, valid_hash},
    task::{self, Task, graph::Graph},
    unit,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::path::Path;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Job {
    pub log_id: String,
    pub unit: String,
    pub card: u64,
    pub attempt_seq: u64,
    pub implementer: Provider,
    pub reviewer: Option<Provider>,
    pub title: String,
    pub body: String,
    pub avoid: Vec<String>,
    pub returned: Option<String>,
    pub previous_head: Option<String>,
    policy: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Offer {
    pub job: Job,
    pub checkpoint: Option<Mark>,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
enum Request {
    Heartbeat {
        beat: Value,
    },
    Next {
        card: Option<u64>,
        delivery: Delivery,
        report_as: Option<Provider>,
    },
    Update {
        card: u64,
        attempt_seq: u64,
        job_sha256: String,
        owner: String,
        mark: Mark,
        report_as: Option<Provider>,
        delivery: Delivery,
        action: Action,
    },
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Action {
    Claim,
    Check,
    Finish {
        blocked: bool,
        summary: String,
        head: Option<String>,
    },
}

fn rpc(link: &str, req: Request) -> Result<Value> {
    client::session_rpc(link, "worker", &serde_json::to_string(&req)?)
}

pub(super) fn heartbeat(link: &str, beat: Value) -> Result<()> {
    if rpc(link, Request::Heartbeat { beat })? != json!({"received":true}) {
        return fail(5, "Hub 未确认无头心跳");
    }
    Ok(())
}

pub(super) fn next(
    link: &str,
    card: Option<u64>,
    delivery: Delivery,
    report_as: Option<Provider>,
) -> Result<Option<Offer>> {
    Ok(serde_json::from_value(rpc(
        link,
        Request::Next {
            card,
            delivery,
            report_as,
        },
    )?)?)
}

impl Job {
    pub fn signer(&self) -> Result<String> {
        let reviewer = self
            .reviewer
            .ok_or_else(|| Fault(5, "缺少指定复验方".into()))?;
        Ok(format!("{}-{}", self.unit, reviewer.name()))
    }

    pub fn sync(
        &self,
        link: &str,
        owner: &str,
        delivery: Delivery,
        mark: &Mark,
        action: Action,
    ) -> Result<()> {
        let reply = rpc(
            link,
            Request::Update {
                card: self.card,
                attempt_seq: self.attempt_seq,
                job_sha256: digest(self)?,
                owner: owner.into(),
                mark: mark.clone(),
                report_as: self.reviewer.is_none().then_some(self.implementer),
                delivery,
                action,
            },
        )?;
        if reply != json!({"ok":true,"attempt_seq":self.attempt_seq}) {
            return fail(5, "Hub 未确认本轮操作");
        }
        Ok(())
    }
}

fn lane(name: &str) -> Option<Provider> {
    match unit::canonical_agent(name) {
        "octos-kimi" => Some(Provider::OctosKimi),
        "octos-deepseek" => Some(Provider::OctosDeepseek),
        _ => None,
    }
}

fn roles(d: &Event, report_as: Option<Provider>) -> Option<(Provider, Option<Provider>)> {
    if !matches!(d.data.get("pane"), None | Some(Value::Null)) && d.data["pane"] != ""
        || !d.data["resource"].is_null()
    {
        return None;
    }
    if let Some(p) = report_as {
        return (p.family().is_some()
            && d.data["impl"].is_null()
            && (d.data["review"].is_null() || d.data["review"] == json!([])))
        .then_some((p, None));
    }
    let implementation = lane(d.data["impl"].as_str()?)?;
    let [review] = d.data["review"].as_array()?.as_slice() else {
        return None;
    };
    let reviewer = lane(review.as_str()?)?;
    (reviewer != implementation).then_some((implementation, Some(reviewer)))
}

struct Queue<'a> {
    mode: &'a str,
    path: &'a Path,
    log: &'a Log,
    unit: &'a str,
    report_as: Option<Provider>,
}

impl Queue<'_> {
    fn offer(&self, events: &[Event], floor: &Floor, card: Option<u64>) -> Result<Option<Offer>> {
        let snoozed = cards::snoozed(events, chrono::Local::now().date_naive());
        let mut first = None;
        for d in events.iter().filter(|e| {
            e.kind == "dispatched"
                && e.unit.as_deref() == Some(self.unit)
                && e.data["worker"] == self.mode
                && (card.is_none() || card == e.card)
        }) {
            let (Some(n), Some((implementer, reviewer))) = (d.card, roles(d, self.report_as))
            else {
                continue;
            };
            if snoozed.contains_key(&n)
                || floor.gone.contains_key(&n)
                || cards::unit_of(events, n).flatten().as_deref() != Some(self.unit)
            {
                continue;
            }
            let Some(start) = cards::activation(events, n) else {
                continue;
            };
            if cards::check_attempt(events, n, Some(start.seq)).is_err() {
                continue;
            }
            let mut checkpoint = None;
            let busy = events
                .iter()
                .filter(|e| e.card == Some(n) && e.seq > start.seq)
                .any(|e| match e.kind.as_str() {
                    "ack" => true,
                    "progress" if e.data["node"] == "claimed" && e.data["worker"].is_object() => {
                        checkpoint = Some(&e.data["checkpoint"]);
                        false
                    }
                    "progress" if e.data["node"] == "worker_checkpoint" && checkpoint.is_some() => {
                        checkpoint = Some(&e.data["checkpoint"]);
                        false
                    }
                    "progress" => e.data["node"] != "undelivered",
                    "pushed" => checkpoint.is_none(),
                    _ => false,
                });
            let claimed = checkpoint.is_some();
            if busy || (!claimed && first.is_some()) {
                continue;
            }
            unit::check_roles(Some(implementer.name()), &[]).map_err(|e| Fault(5, e))?;
            let task = d.data["task"]["id"]
                .as_str()
                .map(|id| Task::get(events, id))
                .transpose()?;
            if let Some(t) = &task {
                if !t.plan.go_once.is_empty() || t.plan.resource.is_some() {
                    continue;
                }
                if t.assigned(events).map(|a| a.seq) != Some(d.seq) {
                    return fail(5, "任务与派单轮次不符");
                }
                Graph::read(self.log, events, floor)?.admit(t)?;
            }
            task::check_wake(
                events,
                self.path,
                d,
                task.as_ref(),
                &Protection::load(None).map_err(|e| Fault(5, e))?,
                Some(implementer.name()),
            )?;
            // Match log tail's identity. Most checks already hold the
            // first event. Consult archived segments only if necessary.
            let log_id = match events.first().filter(|e| e.seq == 1) {
                Some(first) => crate::olp::log::fingerprint(first, ""),
                None => self
                    .log
                    .page(0, 1, |_| true)?
                    .log_id
                    .ok_or_else(|| Fault(5, "缺少日志身份".into()))?,
            };
            let job = Job {
                log_id,
                unit: self.unit.into(),
                card: n,
                attempt_seq: start.seq,
                implementer,
                reviewer,
                title: d.data["title"].as_str().unwrap_or_default().into(),
                body: d.data["body"].as_str().unwrap_or_default().into(),
                avoid: d
                    .data
                    .get("avoid")
                    .cloned()
                    .map(serde_json::from_value)
                    .transpose()?
                    .unwrap_or_default(),
                returned: (start.kind == "returned")
                    .then(|| start.data["text"].as_str().unwrap_or_default().into()),
                previous_head: events
                    .iter()
                    .rev()
                    .find(|e| e.card == Some(n) && e.seq < start.seq && e.kind == "pushed")
                    .and_then(|e| e.data["sha"].as_str())
                    .map(str::to_owned),
                policy: super::super::authority::policy_hash()?,
            };
            first = Some(Offer {
                job,
                checkpoint: checkpoint
                    .cloned()
                    .map(serde_json::from_value)
                    .transpose()?,
            });
            if claimed {
                break;
            }
        }
        Ok(first)
    }
}

/// Git can be reached without going through the worker CLI. Recheck the
/// dispatch and its latest Hub checkpoint before accepting the ref.
pub(in crate::olp) fn authorize_push(
    path: &Path,
    events: &[Event],
    floor: &Floor,
    dispatch: &Event,
    head: &str,
    signer: Option<&str>,
) -> Result<()> {
    let denied = || Fault(5, "无头卡仅接受本轮复验已完成的指定提交和署名".into());
    let unit = dispatch.unit.as_deref().ok_or_else(denied)?;
    let n = dispatch.card.ok_or_else(denied)?;
    if dispatch.data["worker"] != "push" {
        return fail(5, "只读无头卡不能推送代码");
    }
    unit::check_worker(unit, "push").map_err(|s| Fault(5, s))?;
    let log = Log::at(path);
    let queue = Queue {
        mode: "push",
        path,
        log: &log,
        unit,
        report_as: None,
    };
    let offer = queue.offer(events, floor, Some(n))?.ok_or_else(denied)?;
    let mark = offer.checkpoint.ok_or_else(denied)?;
    let job = offer.job;
    let evidence = events
        .iter()
        .rev()
        .find(|e| {
            e.card == Some(n)
                && e.seq > job.attempt_seq
                && e.kind == "progress"
                && e.data["node"] == "worker_checkpoint"
        })
        .ok_or_else(denied)?;
    if mark.pending
        || mark.stage != Stage::Ready
        || mark.candidate.as_deref() != Some(head)
        || signer != Some(job.signer()?.as_str())
        || evidence.data["attempt_seq"] != job.attempt_seq
        || evidence.data["worker"]["delivery"] != "push"
        || evidence.data["worker"]["job_sha256"] != digest(&job)?
    {
        return Err(denied());
    }
    Ok(())
}

fn update(
    events: &[Event],
    offer: Offer,
    owner: &str,
    mark: Mark,
    delivery: Delivery,
    action: Action,
) -> Result<Vec<Draft>> {
    let j = offer.job;
    if delivery == Delivery::Push && j.reviewer.is_none() {
        return fail(5, "单模型报告模式禁止代码推送");
    }
    let (n, seq, unit) = (j.card, j.attempt_seq, j.unit.as_str());
    let worker = json!({"owner_sha256":ops::digest(owner.as_bytes()),"delivery":delivery,"job_sha256":digest(&j)?});
    let mut draft = Draft {
        card: Some(n),
        unit: Some(unit.into()),
        actor: format!("单元({unit})"),
        ..Default::default()
    };
    let current = || {
        events
            .iter()
            .rev()
            .take_while(|e| e.seq > seq)
            .filter(|e| e.card == Some(n))
    };
    if let Some(last) = offer.checkpoint {
        let found = current().find(|e| {
            e.kind == "progress"
                && matches!(
                    e.data["node"].as_str(),
                    Some("claimed" | "worker_checkpoint")
                )
        });
        if found.is_none_or(|c| c.data["worker"] != worker || c.data["attempt_seq"] != seq) {
            return fail(5, "本轮已由其他执行器领取，或任务、配置已变化");
        }
        if last != mark {
            if !matches!(action, Action::Check)
                || !mark.follows(Some(&last), delivery)
                || (last.stage == Stage::Prepare
                    && (mark.stage == Stage::Review) != j.reviewer.is_some())
            {
                return fail(5, "Hub 已登记不同或更晚的检查点，禁止重放");
            }
            draft.kind = "progress".into();
            draft.key = Some(format!("{unit}:worker:{n}:checkpoint:{}", mark.revision));
            draft.data = json!({"node":"worker_checkpoint","round":mark.revision,"worker":worker,"checkpoint":mark});
            cards::bind_attempt(events, n, Some(seq), &mut draft).map_err(|e| Fault(5, e))?;
            return Ok(vec![draft]);
        }
        let Action::Finish {
            blocked,
            summary,
            head,
        } = action
        else {
            return Ok(vec![]);
        };
        if mark.pending
            || mark.candidate != head
            || mark.stage
                != if blocked {
                    Stage::Blocked
                } else {
                    Stage::Ready
                }
        {
            return fail(5, "检查点尚未完成本轮执行或复验");
        }
        if summary.trim().is_empty()
            || summary.len() > 4096
            || summary.chars().any(char::is_control)
        {
            return fail(3, "回执需要简短单行说明");
        }
        let pushed = current().find(|e| e.kind == "pushed");
        let signer = j.reviewer.map(|p| format!("{unit}-{}", p.name()));
        if delivery == Delivery::Push && !blocked {
            let Some(sha) = &head else {
                return fail(5, "交付缺少提交号");
            };
            if !super::git::valid_oid(sha)
                || pushed.is_none_or(|e| {
                    e.data["attempt_seq"] != seq
                        || e.unit.as_deref() != Some(unit)
                        || e.data["sha"] != *sha
                        || e.data["verified_by"].as_str() != signer.as_deref()
                })
            {
                return fail(5, "Hub 未登记完全匹配的本轮推送和复验人");
            }
        } else if head.is_some() || pushed.is_some() {
            return fail(5, "报告或阻塞回执不能混用代码交付");
        }
        draft.kind = "ack".into();
        draft.key = Some(format!("{unit}:worker:{n}:ack"));
        draft.data = json!({"text":summary,"result":if blocked{"blocked"}else{"done"},
            "worker":worker,"verified_by":signer.filter(|_|!blocked),"sha":head});
    } else {
        if !matches!(action, Action::Claim) || !mark.follows(None, delivery) {
            return fail(5, "尚未领取本轮任务");
        }
        draft.kind = "progress".into();
        draft.key = Some(format!("{unit}:progress:{n}:claimed:0"));
        draft.data = json!({"node":"claimed","round":0,"text":"Octos headless","worker":worker,"checkpoint":mark});
    }
    cards::bind_attempt(events, n, Some(seq), &mut draft).map_err(|e| Fault(5, e))?;
    Ok(vec![draft])
}

pub(in crate::olp::session) fn remote(path: &Path, unit: &str, body: &str) -> Result<Value> {
    let request: Request =
        serde_json::from_str(body).map_err(|_| Fault(3, "无效的 worker 请求".into()))?;
    if let Request::Heartbeat { beat } = request {
        unit::receive_worker(unit, beat).map_err(|reason| Fault(5, reason))?;
        return Ok(json!({"received":true}));
    }
    let (report_as, delivery) = match &request {
        Request::Heartbeat { .. } => unreachable!(),
        Request::Next {
            report_as,
            delivery,
            ..
        }
        | Request::Update {
            report_as,
            delivery,
            ..
        } => (*report_as, *delivery),
    };
    if report_as.is_some_and(|p| p.family().is_none() || delivery != Delivery::Report) {
        return fail(5, "无效的单模型模式");
    }
    let mode = delivery.mode(report_as);
    unit::check_worker(unit, mode).map_err(|s| Fault(5, s))?;
    let log = Log::at(path);
    let queue = Queue {
        mode,
        path,
        log: &log,
        unit,
        report_as,
    };
    match request {
        Request::Heartbeat { .. } => unreachable!(),
        Request::Next { card, .. } => {
            let (events, floor, _) = log.snapshot()?;
            Ok(json!(queue.offer(&events, &floor, card)?))
        }
        Request::Update {
            card,
            attempt_seq,
            job_sha256,
            owner,
            mark,
            delivery,
            action,
            ..
        } => {
            if !valid_hash(&owner) || !valid_hash(&job_sha256) {
                return fail(3, "worker 身份格式无效");
            }
            log.append_with_floor(|events, floor| {
                unit::check_worker(unit, mode).map_err(|s| Fault(5, s))?;
                let offer = queue
                    .offer(events, floor, Some(card))?
                    .ok_or_else(|| Fault(5, "该单元没有可执行的本轮任务".into()))?;
                if offer.job.attempt_seq != attempt_seq || digest(&offer.job)? != job_sha256 {
                    return fail(5, "任务、审批策略或轮次已变化");
                }
                let drafts = update(events, offer, &owner, mark, delivery, action)?;
                for draft in &drafts {
                    if let Some(key) = &draft.key {
                        if log.event_for_key(events, floor, key)?.is_some() {
                            return fail(5, "本次操作的幂等键已被占用");
                        }
                    }
                }
                Ok(drafts)
            })
            .map_err(|e| match e {
                AppendError::Log(e) => Fault::from(e),
                AppendError::Refused(e) => e,
            })?;
            Ok(json!({"ok":true,"attempt_seq":attempt_seq}))
        }
    }
}
