//! Project-scoped requests share the Hub log and its write lock. A request is
//! untrusted intent. Only a separately reviewed task can turn it into work.
//! Non-card governance events never enter a unit's event feed or reset a timer.
mod dashboard;
pub(crate) mod job;
mod report;
pub(crate) mod request;
mod schema;
mod triage;
pub(super) use triage::watch;

use super::{
    log::{Draft, Event},
    ops::{self, Fault, Result, fail},
    protect::valid_hash,
    task::{Plan, Task},
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io::Read;

const KIND: &str = "project_event";
const MAX_INPUT: usize = 64 * 1024;
pub(super) fn durable(e: &Event) -> bool {
    e.kind == KIND
}

fn ensure(ok: bool, message: &str) -> Result<()> {
    if ok { Ok(()) } else { fail(5, message) }
}

fn input<T: serde::de::DeserializeOwned>() -> Result<T> {
    let mut bytes = Vec::new();
    std::io::stdin()
        .take((MAX_INPUT + 1) as u64)
        .read_to_end(&mut bytes)?;
    if bytes.len() > MAX_INPUT {
        return fail(2, "输入超过 64 KiB");
    }
    serde_json::from_slice(&bytes)
        .map_err(|_| Fault(2, "输入不符合协议，拒绝未知或重复字段".into()))
}

#[derive(Clone, Copy, clap::ValueEnum, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
enum Role {
    Member,
    Observer,
}

#[derive(Clone, Copy, clap::ValueEnum, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
enum Decline {
    Duplicate,
    OutOfScope,
    Incomplete,
    Unavailable,
}

#[derive(Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct Demand {
    kind: String,
    count: u32,
    max_seconds: u32,
}

#[derive(Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct Submission {
    request_id: String,
    title: String,
    input_sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    resources: Option<Demand>,
}

impl Submission {
    fn validate(&self) -> Result<()> {
        if !ops::valid_name(&self.request_id)
            || self.title.is_empty()
            || self.title.len() > 256
            || self.title.trim() != self.title
            || self.title.chars().any(char::is_control)
            || !valid_hash(&self.input_sha256)
            || self.resources.as_ref().is_some_and(|r| {
                !ops::valid_name(&r.kind)
                    || !(1..=65535).contains(&r.count)
                    || !(1..=31_536_000).contains(&r.max_seconds)
            })
        {
            return fail(2, "申请号、标题、输入摘要或资源需求无效");
        }
        Ok(())
    }

    fn reference(&self, scope: &str, subject: &str) -> Result<String> {
        Ok(ops::digest(&serde_json::to_vec(&(
            "octoloop-request-v1",
            scope,
            subject,
            self,
        ))?))
    }
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum Change {
    Opened {
        project: String,
        scope: String,
    },
    Granted {
        subject: String,
        role: Role,
        expires_at: DateTime<Utc>,
    },
    Revoked {
        subject: String,
        grant_seq: u64,
    },
    Submitted {
        subject: String,
        grant_seq: u64,
        request_ref: String,
        request: Submission,
    },
    CancelRequested {
        subject: String,
        grant_seq: u64,
        request_ref: String,
    },
    Declined {
        request_ref: String,
        reason: Decline,
    },
    Prepared {
        ticket: job::Ticket,
    },
    Reported {
        report: job::Report,
        reconciled: bool,
    },
}

impl Change {
    fn draft(&self) -> Result<Draft> {
        Ok(Draft {
            kind: KIND.into(),
            actor: "项目入口".into(),
            data: serde_json::to_value(self)?,
            ..Default::default()
        })
    }
}

struct Grant {
    seq: u64,
    last_change: u64,
    role: Role,
    expires_at: DateTime<Utc>,
    revoked: bool,
}

struct Entry {
    seq: u64,
    subject: String,
    grant_seq: u64,
    request: Submission,
    task: Option<String>,
    cancelled: Option<u64>,
    declined: Option<Decline>,
}

#[derive(Default)]
pub(super) struct Registry {
    name: String,
    scope: String,
    grants: BTreeMap<String, Grant>,
    requests: BTreeMap<String, Entry>,
    keys: BTreeMap<(String, String), String>,
    jobs: job::Jobs,
}

impl Registry {
    pub(super) fn read(events: &[Event]) -> Result<Self> {
        let mut p = Self::default();
        for e in events {
            if durable(e) {
                let change: Change = serde_json::from_value(e.data.clone())?;
                if e.card.is_some()
                    || e.unit.is_some()
                    || e.key.is_some()
                    || p.apply(change, e).is_err()
                {
                    return fail(4, format!("项目记录不一致，序号 {}", e.seq));
                }
            } else if e.kind == "task_created" && !e.data["plan"]["request_ref"].is_null() {
                let plan = &e.data["plan"];
                let entry = plan["request_ref"]
                    .as_str()
                    .and_then(|r| p.requests.get_mut(r))
                    .ok_or_else(|| Fault(4, "任务缺少对应的申请".into()))?;
                let id = plan["id"]
                    .as_str()
                    .ok_or_else(|| Fault(4, "申请缺少任务标识".into()))?;
                if entry.task.replace(id.into()).is_some()
                    || entry.cancelled.is_some()
                    || entry.declined.is_some()
                    || !p.grants.get(&entry.subject).is_some_and(|g| {
                        g.seq == entry.grant_seq && g.role == Role::Member && !g.revoked
                    })
                {
                    return fail(4, "同一申请重复绑定或先前已取消");
                }
            }
        }
        Ok(p)
    }

    fn apply(&mut self, change: Change, event: &Event) -> Result<()> {
        let seq = event.seq;
        if self.scope.is_empty() && !matches!(change, Change::Opened { .. }) {
            return fail(4, "项目没有初始化");
        }
        match change {
            Change::Opened { project, scope } => {
                ensure(
                    self.scope.is_empty() && ops::valid_name(&project) && ops::valid_name(&scope),
                    "项目绑定无效",
                )?;
                self.name = project;
                self.scope = scope;
            }
            Change::Granted {
                subject,
                role,
                expires_at,
            } => {
                ensure(
                    ops::valid_name(&subject)
                        && self
                            .grants
                            .get(&subject)
                            .is_none_or(|previous| previous.revoked),
                    "身份无效或已有未撤销的授权",
                )?;
                self.grants.insert(
                    subject,
                    Grant {
                        seq,
                        last_change: seq,
                        role,
                        expires_at,
                        revoked: false,
                    },
                );
            }
            Change::Revoked { subject, grant_seq } => {
                let g = self
                    .grants
                    .get_mut(&subject)
                    .ok_or_else(|| Fault(5, "找不到授权".into()))?;
                ensure(g.seq == grant_seq && !g.revoked, "授权代次不符")?;
                g.revoked = true;
                g.last_change = seq;
            }
            Change::Submitted {
                subject,
                grant_seq,
                request_ref,
                request,
            } => {
                request.validate()?;
                ensure(
                    self.granted(&subject, grant_seq, Role::Member)
                        && request_ref == request.reference(&self.scope, &subject)?,
                    "申请绑定错误",
                )?;
                let key = (subject.clone(), request.request_id.clone());
                ensure(
                    self.keys.insert(key, request_ref.clone()).is_none(),
                    "重复申请",
                )?;
                ensure(
                    self.requests
                        .insert(
                            request_ref,
                            Entry {
                                subject,
                                seq,
                                grant_seq,
                                request,
                                task: None,
                                cancelled: None,
                                declined: None,
                            },
                        )
                        .is_none(),
                    "申请重复",
                )?;
            }
            Change::CancelRequested {
                subject,
                grant_seq,
                request_ref,
            } => {
                ensure(
                    self.granted(&subject, grant_seq, Role::Member),
                    "无效的取消身份",
                )?;
                let e = self
                    .requests
                    .get_mut(&request_ref)
                    .ok_or_else(|| Fault(5, "找不到申请".into()))?;
                ensure(
                    e.subject == subject
                        && e.grant_seq == grant_seq
                        && e.declined.is_none()
                        && e.cancelled.replace(seq).is_none(),
                    "取消归属不符",
                )?;
            }
            Change::Declined {
                request_ref,
                reason,
            } => {
                let e = self
                    .requests
                    .get_mut(&request_ref)
                    .ok_or_else(|| Fault(5, "申请不存在".into()))?;
                ensure(
                    e.task.is_none()
                        && e.cancelled.is_none()
                        && e.declined.replace(reason).is_none(),
                    "只能拒绝尚未处理的申请",
                )?;
            }
            Change::Prepared { ticket } => {
                let e = self.entry(&ticket.request_ref)?;
                ensure(
                    e.task.as_ref() == Some(&ticket.task)
                        && e.cancelled.is_none()
                        && self.granted(&e.subject, e.grant_seq, Role::Member)
                        && e.request.resources.as_ref() == Some(&ticket.resources)
                        && e.request.input_sha256 == ticket.input_sha256
                        && ticket.scope == self.scope,
                    "作业与申请不符",
                )?;
                self.jobs.start(ticket, seq)?;
            }
            Change::Reported { report, reconciled } => {
                self.apply_report(report, reconciled, Some(event))?;
            }
        }
        Ok(())
    }

    fn granted(&self, subject: &str, seq: u64, role: Role) -> bool {
        self.grants
            .get(subject)
            .is_some_and(|g| g.seq == seq && g.role == role && !g.revoked)
    }

    fn entry(&self, reference: &str) -> Result<&Entry> {
        self.requests
            .get(reference)
            .ok_or_else(|| Fault(5, "未找到当前项目的申请".into()))
    }

    fn active(&self, e: &Entry) -> bool {
        e.cancelled.is_none()
            && e.declined.is_none()
            && self.granted(&e.subject, e.grant_seq, Role::Member)
            && self.grants[&e.subject].expires_at > Utc::now()
    }

    pub(super) fn check_new_plan(&self, plan: &Plan) -> Result<()> {
        if let Some(reference) = &plan.request_ref {
            let e = self.entry(reference)?;
            ensure(
                plan.resource.is_none() || e.request.resources.is_some(),
                "未申请外部资源的成员任务不能追加独占资源",
            )?;
            if e.request.resources.is_some() && !plan.go_once.is_empty() {
                ensure(
                    plan.resource.is_some() && plan.go_once.len() == 1,
                    "关联外部作业的一次性授权须绑定一个资源和一张票据",
                )?;
            }
            ensure(
                e.task.is_none() && self.active(e),
                "申请已绑定、取消或原授权已失效",
            )?;
        }
        Ok(())
    }

    pub(super) fn needs_resources(&self, t: &Task) -> Result<bool> {
        match &t.plan.request_ref {
            Some(reference) => Ok(self.entry(reference)?.request.resources.is_some()),
            None => Ok(false),
        }
    }

    pub(super) fn owner(&self, t: &Task) -> Option<&str> {
        let reference = t.plan.request_ref.as_ref()?;
        Some(self.requests.get(reference)?.subject.as_str())
    }

    pub(super) fn admit(&self, t: &Task) -> Result<()> {
        if let Some(reference) = &t.plan.request_ref {
            let e = self.entry(reference)?;
            ensure(
                e.task.as_ref() == Some(&t.plan.id) && self.active(e),
                "申请绑定不符、已取消或原授权已失效",
            )?;
            ensure(
                !self.jobs.frozen(reference),
                "作业结果未知、未清场或被隔离，需先核对",
            )?;
        }
        Ok(())
    }
}
