//! All permission decisions are projections. The hub retains no local
//! paths, raw session IDs, command lines or terminal credentials.
use super::{Provider, Role};
use crate::olp::{
    approval, cards,
    log::{Draft, Event, Floor, Log},
    ops::{self, Fault, Result, fail},
    protect::{Binding as Resource, Protection, valid_hash},
    task::{Task, graph::Graph},
    unit,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::path::Path;

#[derive(Serialize, Deserialize, Clone, PartialEq)]
#[serde(deny_unknown_fields)]
pub(super) struct Attempt {
    pub unit: String,
    pub card: u64,
    pub attempt_seq: u64,
}

#[derive(Serialize, Deserialize, Clone, PartialEq)]
#[serde(deny_unknown_fields)]
pub(super) struct Scope {
    pub role: Role,
    pub attempt: Option<Attempt>,
    pub provider: Option<Provider>,
    pub thread_sha256: Option<String>,
}

impl Scope {
    pub fn validate(&self, owner: Option<&str>) -> Result<()> {
        if self.role.unit() != self.attempt.is_some()
            || self.role.agent() != self.provider.is_some()
            || self.role.agent() != self.thread_sha256.is_some()
            || self
                .thread_sha256
                .as_deref()
                .is_some_and(|s| !valid_hash(s))
            || self
                .attempt
                .as_ref()
                .is_some_and(|a| !unit::is_unit(&a.unit) || a.card == 0 || a.attempt_seq == 0)
            || owner.is_some_and(|u| self.attempt.as_ref().is_none_or(|a| a.unit != u))
        {
            return fail(5, "恢复角色、单元或执行轮次不符");
        }
        if let Some(p) = self.provider {
            unit::check_roles(Some(p.name()), &[]).map_err(|why| Fault(5, why))?;
        }
        Ok(())
    }
}

#[derive(Serialize, Deserialize, PartialEq, Clone)]
#[serde(deny_unknown_fields)]
pub(super) struct Context {
    pub log_id: String,
    pub scope: Scope,
    pub tickets: Vec<String>,
    pub policy_sha256: String,
}

#[derive(Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub(super) struct Binding {
    pub id: String,
    pub stub_sha256: String,
    pub context: Context,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Request {
    Inspect {
        scope: Scope,
    },
    Check {
        id: String,
        stub_sha256: String,
    },
    Bind {
        binding: Binding,
    },
    Close {
        id: String,
        stub_sha256: Option<String>,
    },
}

impl Request {
    pub fn command(&self) -> &'static str {
        match self {
            Self::Inspect { .. } | Self::Check { .. } => "reconcile",
            Self::Bind { .. } => "session-bind",
            Self::Close { .. } => "session-close",
        }
    }
}

pub(super) fn policy_hash() -> Result<String> {
    let setting = |name: &str| std::env::var_os(name).unwrap_or_default();
    Ok(ops::digest(&serde_json::to_vec(&(
        setting("OLP_DENY_AGENTS"),
        setting("OLP_PROTECT_MANIFEST"),
    ))?))
}

fn assess(
    path: &Path,
    events: &[Event],
    scope: &Scope,
    owner: Option<&str>,
) -> Result<Vec<String>> {
    scope.validate(owner)?;
    let Some(a) = &scope.attempt else {
        return Ok(vec![]);
    };
    let n = a.card;
    cards::check_attempt(events, n, Some(a.attempt_seq)).map_err(|s| Fault(5, s))?;
    if !cards::held_by(events, &a.unit, chrono::Utc::now())
        .iter()
        .any(|h| h.number == n && h.attempt_seq == a.attempt_seq)
    {
        return fail(5, "该单元不再持有本轮任务，禁止恢复");
    }
    let d = events
        .iter()
        .find(|e| e.kind == "dispatched" && e.card == Some(n) && e.unit.as_ref() == Some(&a.unit))
        .ok_or_else(|| Fault(5, "派单归属不符".into()))?;
    let provider = scope
        .provider
        .ok_or_else(|| Fault(5, "缺少执行者".into()))?
        .name();
    let implementer = d.data["impl"].as_str().filter(|x| !x.is_empty());
    let reviewers: Vec<String> = match d.data.get("review") {
        None | Some(Value::Null) => vec![],
        Some(v) => serde_json::from_value(v.clone())?,
    };
    unit::check_roles(implementer, &reviewers).map_err(|why| Fault(5, why))?;
    if scope.role == Role::InnerAgent
        && implementer.is_some_and(|name| unit::canonical_agent(name) != provider)
        && !reviewers
            .iter()
            .any(|name| unit::canonical_agent(name) == provider)
    {
        return fail(5, "Agent 不是该任务指定的执行者或复验者");
    }
    let resource: Option<Resource> = serde_json::from_value(d.data["resource"].clone())?;
    Protection::load(None)
        .and_then(|p| {
            p.dispatch(
                resource.as_ref(),
                &a.unit,
                d.key.as_deref().unwrap_or_default(),
                &[n],
            )
        })
        .map_err(|s| Fault(5, s))?;
    let task = d.data["task"]["id"]
        .as_str()
        .map(|id| Task::get(events, id))
        .transpose()?;
    if let Some(t) = &task {
        if d.data["task"] != t.binding() || t.assigned(events).map(|e| e.seq) != Some(d.seq) {
            return fail(5, "任务计划与派单不一致");
        }
    }
    approval::resume(events, task.as_ref(), resource.is_some(), path)?;
    Ok(task.map(|t| t.plan.go_once).unwrap_or_default())
}

fn bound(events: &[Event], id: &str, hash: Option<&str>, owner: Option<&str>) -> Result<Binding> {
    if !unit::is_uuid(id)
        || hash.is_some_and(|h| !valid_hash(h))
        || (owner.is_some() && hash.is_none())
    {
        return fail(5, "无效的恢复标识");
    }
    let mut found = events
        .iter()
        .filter(|e| e.kind == "session_bound" && e.data["id"] == id);
    let b: Binding = serde_json::from_value(
        found
            .next()
            .ok_or_else(|| Fault(5, "Hub 没有对应会话".into()))?
            .data
            .clone(),
    )?;
    if found.next().is_some()
        || hash.is_some_and(|s| s != b.stub_sha256)
        || owner.is_some_and(|u| b.context.scope.attempt.as_ref().is_none_or(|a| a.unit != u))
    {
        return fail(5, "恢复存根摘要或归属不匹配");
    }
    Ok(b)
}

fn closed(events: &[Event], id: &str) -> bool {
    events
        .iter()
        .any(|e| e.kind == "session_closed" && e.data["id"] == id)
}

/// Compare only events that can change this decision. A busy unrelated
/// unit must not invalidate an otherwise current remote reconciliation.
/// Session closure and uniqueness are checked separately in the same view.
fn revision(events: &[Event], scope: &Scope) -> (u64, u64) {
    let Some(a) = &scope.attempt else {
        return (0, 0);
    };
    let card = events
        .iter()
        .rev()
        .find(|e| {
            e.card == Some(a.card)
                && matches!(
                    e.kind.as_str(),
                    "dispatched"
                        | "progress"
                        | "ack"
                        | "returned"
                        | "accepted"
                        | "snoozed"
                        | "voided"
                        | "archived"
                )
        })
        .map_or(0, |e| e.seq);
    let grants = events
        .iter()
        .rev()
        .find(|e| {
            matches!(
                e.kind.as_str(),
                "approval_policy" | "approved" | "approval_revoked" | "task_created"
            )
        })
        .map_or(0, |e| e.seq);
    (card, grants)
}

/// Parent decisions can change without advancing this card's revision.
/// Check the projection in both the assessed and committed snapshots.
fn dependencies(log: &Log, events: &[Event], floor: &Floor, scope: &Scope) -> Result<()> {
    let Some(a) = &scope.attempt else {
        return Ok(());
    };
    if let Some(id) = events
        .iter()
        .find(|e| e.kind == "dispatched" && e.card == Some(a.card))
        .and_then(|e| e.data["task"]["id"].as_str())
    {
        let task = Task::get(events, id)?;
        Graph::read(log, events, floor)?.admit(&task)?;
    }
    Ok(())
}

fn inspect(
    path: &Path,
    log: &Log,
    scope: &Scope,
    owner: Option<&str>,
) -> Result<(Context, (u64, u64))> {
    let log_id = log
        .page(0, 1, |_| true)?
        .log_id
        .ok_or_else(|| Fault(5, "没有可核对的日志身份，请先初始化项目".into()))?;
    let (events, floor, _) = log.snapshot()?;
    dependencies(log, &events, &floor, scope)?;
    let tickets = assess(path, &events, scope, owner)?;
    Ok((
        Context {
            log_id,
            scope: scope.clone(),
            tickets,
            policy_sha256: policy_hash()?,
        },
        revision(&events, scope),
    ))
}

pub(super) fn handle(path: &Path, owner: Option<&str>, req: Request) -> Result<Value> {
    let log = Log::at(path);
    match req {
        Request::Inspect { scope } => Ok(json!(inspect(path, &log, &scope, owner)?.0)),
        Request::Check { id, stub_sha256 } => {
            let b = bound(&log.read()?, &id, Some(&stub_sha256), owner)?;
            let (actual, observed) = inspect(path, &log, &b.context.scope, owner)?;
            let (current, floor, _) = log.snapshot()?;
            dependencies(&log, &current, &floor, &b.context.scope)?;
            if actual != b.context
                || revision(&current, &b.context.scope) != observed
                || closed(&current, &id)
                || bound(&current, &id, Some(&stub_sha256), owner)? != b
            {
                return fail(5, "会话已撤销、日志或策略已变，请重新核对");
            }
            Ok(json!(actual))
        }
        Request::Bind { binding: b } => {
            if !unit::is_uuid(&b.id) || !valid_hash(&b.stub_sha256) {
                return fail(5, "无效的恢复标识或摘要");
            }
            let scope = &b.context.scope;
            let (actual, observed) = inspect(path, &log, scope, owner)?;
            if actual != b.context {
                return fail(5, "当前任务或策略不再允许登记");
            }
            ops::mutate(&log, |events, floor| {
                dependencies(&log, events, floor, scope)?;
                if revision(events, scope) != observed {
                    return fail(5, "登记期间日志发生变化，请重新核对");
                }
                for e in events.iter().filter(|e| e.kind == "session_bound") {
                    let existing: Binding = serde_json::from_value(e.data.clone())?;
                    if existing.id == b.id {
                        if existing == b && !closed(events, &b.id) {
                            return Ok(vec![]);
                        }
                        return fail(5, "恢复标识已用过");
                    }
                    if scope.thread_sha256.is_some()
                        && scope.thread_sha256 == existing.context.scope.thread_sha256
                        && !closed(events, &existing.id)
                    {
                        return fail(5, "此 Agent 会话已有绑定，请先撤销原绑定");
                    }
                }
                Ok(vec![Draft {
                    kind: "session_bound".into(),
                    actor: "session".into(),
                    unit: scope.attempt.as_ref().map(|a| a.unit.clone()),
                    data: json!(b),
                    ..Default::default()
                }])
            })?;
            Ok(json!(actual))
        }
        Request::Close { id, stub_sha256 } => {
            ops::mutate(&log, |events, _| {
                let b = bound(events, &id, stub_sha256.as_deref(), owner)?;
                if closed(events, &id) {
                    return Ok(vec![]);
                }
                Ok(vec![Draft {
                    kind: "session_closed".into(),
                    actor: "session".into(),
                    unit: b.context.scope.attempt.map(|a| a.unit),
                    data: json!({"id":id}),
                    ..Default::default()
                }])
            })?;
            Ok(json!({"closed":true,"id":id}))
        }
    }
}

pub(in crate::olp) fn remote(path: &Path, owner: &str, cmd: &str, body: &str) -> Result<Value> {
    let req: Request = serde_json::from_str(body).map_err(|_| Fault(3, "无效的会话请求".into()))?;
    if req.command() != cmd {
        return fail(3, "该接口不接受此操作");
    }
    handle(path, Some(owner), req)
}

pub(super) fn list(path: &Path) -> Result<Value> {
    let events = Log::at(path).read()?;
    let mut rows = Vec::new();
    for e in events.iter().filter(|e| e.kind == "session_bound") {
        let b: Binding = serde_json::from_value(e.data.clone())?;
        rows.push(json!({"id":b.id,"bound_seq":e.seq,"scope":b.context.scope,"closed":closed(&events,&b.id)}));
    }
    Ok(json!({"sessions":rows}))
}
