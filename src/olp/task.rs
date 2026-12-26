//! An immutable task is admitted once. Its assignment and progress are
//! projections of dispatch/return/receipt events, never a parallel database.
mod balance;
pub(super) mod graph;
pub(super) mod notifications;
pub(super) mod schedule;
mod status;
use super::log::{Draft, Event, Log};
use super::ops::{self, Fault, Result, fail};
use super::{
    approval, dispatch,
    protect::{Binding, Protection},
    unit,
};
use clap::{Parser, Subcommand};
use graph::Graph;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

fn zero(value: &u16) -> bool {
    *value == 0
}

#[derive(Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub(super) struct Plan {
    pub id: String,
    pub unit: String,
    pub title: String,
    pub body: String,
    #[serde(default, rename = "impl")]
    pub implementer: Option<String>,
    #[serde(default)]
    pub review: Vec<String>,
    #[serde(default)]
    pub pane: Option<String>,
    #[serde(default)]
    pub avoid: Vec<String>,
    #[serde(default)]
    pub resource: Option<Binding>,
    #[serde(default)]
    pub requires_human_approval: bool,
    /// Local ledger IDs. Default omitted to keep existing signed plans stable.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub go_once: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub depends_on: Vec<String>,
    /// Opt in to the Hub's declared tool inventory, preserving legacy digests.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub require_tools: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub required_evidence: Vec<String>,
    #[serde(default, skip_serializing_if = "zero")]
    pub priority: u16,
    /// A negative, signed experiment may unblock retrospectives only.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub after_experiments: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paired_gate: Option<approval::paired::Gate>,
    /// A content-addressed request in this project's log. Part of the signed plan.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_ref: Option<String>,
}

impl Plan {
    /// Construct only typed options understood by dispatch. No arbitrary
    /// override flags, command strings, policy programs or environment.
    fn args(&self, log: &Path) -> Result<Vec<String>> {
        let log = log
            .to_str()
            .ok_or_else(|| Fault(2, "日志路径不是 UTF-8".into()))?;
        let mut out = vec![
            self.unit.clone(),
            "--log".into(),
            log.into(),
            "--title".into(),
            self.title.clone(),
            "--key".into(),
            format!("task/{}", self.id),
            "--json".into(),
        ];
        for (k, v) in [("--impl", &self.implementer), ("--pane", &self.pane)] {
            if let Some(v) = v {
                out.extend([k.to_string(), v.clone()]);
            }
        }
        if !self.review.is_empty() {
            out.extend(["--review".into(), self.review.join(",")]);
        }
        for name in &self.require_tools {
            out.extend(["--require-tool".into(), name.clone()]);
        }
        for item in &self.avoid {
            out.extend(["--avoid".into(), item.clone()]);
        }
        if let Some(b) = &self.resource {
            out.extend([
                "--resource".into(),
                b.id.clone(),
                "--generation".into(),
                b.generation.to_string(),
            ]);
        }
        Ok(out)
    }

    fn validate(&self, log: &Path) -> Result<()> {
        graph::validate(self)?;
        if self
            .request_ref
            .as_deref()
            .is_some_and(|r| !super::protect::valid_hash(r))
        {
            return fail(2, "request_ref 必须是项目申请的 64 位小写摘要");
        }
        if self.require_tools.len() > 32
            || self
                .require_tools
                .iter()
                .any(|s| !super::capacity::token(s))
            || self.go_once.len() > 32
            || self
                .go_once
                .iter()
                .enumerate()
                .any(|(i, n)| !ops::valid_name(n) || self.go_once[..i].contains(n))
            || !ops::valid_name(&self.id)
            || !super::unit::is_unit(&self.unit)
            || self.body.trim().is_empty()
            || self.review.iter().any(|s| !super::unit::is_unit(s))
            || self.title != self.title.trim()
            || self
                .implementer
                .as_ref()
                .is_some_and(|s| !super::unit::is_unit(s))
        {
            return fail(2, "任务 ID、目标、角色、标题或正文无效");
        }
        dispatch::validate_task(&self.args(log)?).map_err(|why| Fault(2, why))
    }
}

#[derive(Clone, PartialEq)]
pub(super) struct Task {
    pub plan: Plan,
    pub seq: u64,
    pub digest: String,
}

impl Task {
    pub fn binding(&self) -> Value {
        json!({"id":self.plan.id,"seq":self.seq,"plan_sha256":self.digest})
    }
    fn from_event(e: &Event) -> Result<Self> {
        let plan: Plan = serde_json::from_value(e.data["plan"].clone())?;
        let digest = ops::digest(&serde_json::to_vec(&plan)?);
        if e.data["plan_sha256"] != digest {
            return fail(4, "任务计划摘要不匹配");
        }
        Ok(Self {
            plan,
            seq: e.seq,
            digest,
        })
    }
    pub fn get(events: &[Event], id: &str) -> Result<Self> {
        let mut found = events
            .iter()
            .filter(|e| e.kind == "task_created" && e.data["plan"]["id"] == id);
        let e = found
            .next()
            .ok_or_else(|| Fault(5, format!("没有任务 {id}")))?;
        if found.next().is_some() {
            return fail(4, "任务 ID 重复，拒绝执行");
        }
        Self::from_event(e)
    }
    pub fn assigned<'a>(&self, events: &'a [Event]) -> Option<&'a Event> {
        events
            .iter()
            .find(|e| e.kind == "dispatched" && e.data["task"]["id"] == self.plan.id)
    }
}

/// A wake-up can bring a stopped agent back to work. Reapply the same
/// role, resource and approval gates as explicit session reconciliation,
/// including for assignments made without a task plan. This grants no
/// authority to acquire a resource or consume an execution ticket.
pub(super) fn check_wake(
    events: &[Event],
    path: &Path,
    sent: &Event,
    task: Option<&Task>,
    protection: &Protection,
    inner: Option<&str>,
) -> Result<()> {
    let (Some(n), Some(owner)) = (sent.card, sent.unit.as_deref()) else {
        return fail(4, "缺少派单卡号或单元");
    };
    let implementer = sent.data["impl"].as_str().filter(|x| !x.is_empty());
    let reviewers: Vec<String> = match sent.data.get("review") {
        None | Some(Value::Null) => vec![],
        Some(v) => serde_json::from_value(v.clone())?,
    };
    unit::check_roles(implementer, &reviewers).map_err(|s| Fault(5, s))?;
    if let Some(provider) = inner {
        if implementer.is_some_and(|name| unit::canonical_agent(name) != provider)
            && !reviewers
                .iter()
                .any(|name| unit::canonical_agent(name) == provider)
        {
            return fail(5, "Agent 不是该任务指定的执行者或复验者");
        }
    }
    let binding: Option<Binding> = serde_json::from_value(sent.data["resource"].clone())?;
    if let Some(t) = task {
        if sent.data["task"] != t.binding()
            || t.plan.resource != binding
            || t.plan.implementer.as_deref() != implementer
            || t.plan.review != reviewers
        {
            return fail(5, "任务计划与派单不一致");
        }
    } else if sent.data.get("task").is_some() {
        return fail(4, "找不到已派发任务的计划");
    }
    protection
        .dispatch(
            binding.as_ref(),
            owner,
            sent.key.as_deref().unwrap_or_default(),
            &[n],
        )
        .map_err(|s| Fault(5, s))?;
    approval::resume(events, task, binding.is_some(), path)
}

#[derive(Parser)]
#[command(
    bin_name = "octoloop task",
    about = "在 Hub 的同一事件日志中登记任务、派单和查进度"
)]
struct Args {
    #[arg(long, global = true)]
    log: Option<PathBuf>,
    #[arg(long, global = true)]
    json: bool,
    #[command(subcommand)]
    action: Action,
}
#[derive(Subcommand)]
enum Action {
    /// 登记不可变的任务计划，不投递
    Add {
        #[arg(long)]
        plan: PathBuf,
    },
    /// 按已登记的计划投递
    Dispatch { id: String },
    /// 配置项目派单上限和自动派单开关，默认关闭
    Configure(schedule::Configuration),
    /// 每轮按优先级、直接解阻数和登记顺序选任务，默认预览
    Pull(schedule::Pull),
    /// 读取任务投影
    Status { id: Option<String> },
}

pub(crate) fn run(argv: &[String]) -> i32 {
    ops::cli(argv, |args: Args| {
        let path = args.log.ok_or_else(|| Fault(2, "需要 --log".into()))?;
        let log = Log::at(&path);
        match args.action {
            Action::Add { plan } => {
                let plan: Plan = serde_json::from_slice(&ops::limited(&plan, 512 * 1024)?)
                    .map_err(|e| Fault(2, format!("无效的任务计划 {e}")))?;
                plan.validate(&path)?;
                let digest = ops::digest(&serde_json::to_vec(&plan)?);
                let mut previous = None;
                let written = ops::mutate(&log, |events, floor| {
                    let graph = Graph::read(&log, events, floor)?;
                    graph.check_parents(&plan)?;
                    if plan.paired_gate.is_some() {
                        approval::require_scorer(events)?;
                    }
                    if events
                        .iter()
                        .any(|e| e.kind == "task_created" && e.data["plan"]["id"] == plan.id)
                    {
                        let existing = Task::get(events, &plan.id)?;
                        if existing.plan != plan {
                            return fail(5, "同一任务 ID 已绑定不同计划");
                        }
                        previous = Some(existing.seq);
                        return Ok(vec![]);
                    }
                    graph.project.check_new_plan(&plan)?;
                    if log
                        .event_for_key(events, floor, &format!("task/{}", plan.id))?
                        .is_some()
                    {
                        return fail(5, "任务派单键已被占用");
                    }
                    Ok(vec![Draft {
                        kind: "task_created".into(),
                        actor: "外环(task)".into(),
                        data: json!({"plan":plan,"plan_sha256":digest}),
                        ..Default::default()
                    }])
                })?;
                Ok(
                    json!({"id":plan.id,"seq":written.first().map(|e|e.seq).or(previous),"created":previous.is_none(),"plan_sha256":digest}),
                )
            }
            Action::Dispatch { id } => {
                let events = log.read()?;
                let task = Task::get(&events, &id)?;
                task.plan.validate(&path)?;
                let supplied = task.plan.args(&path)?;
                let code = dispatch::task(&supplied, &task);
                if code == 0 {
                    Ok(Value::Null)
                } else {
                    fail(code, "任务未派出")
                }
            }
            Action::Configure(options) => schedule::configure(&log, options),
            Action::Pull(options) => schedule::pull(&log, &path, options),
            Action::Status { id } => {
                let (events, floor, head) = log.snapshot()?;
                status::report(&log, &events, &floor, head, id.as_deref(), false)
            }
        }
    })
}

/// A read-only briefing shares one sequence boundary for open tasks,
/// dependencies and session bindings. It never starts or claims anything.
pub(super) fn handoff(
    log: &Log,
    events: &[Event],
    floor: &super::log::Floor,
    head: u64,
) -> Result<Value> {
    status::report(log, events, floor, head, None, true)
}
