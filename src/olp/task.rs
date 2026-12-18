//! An immutable task is admitted once. Its assignment and progress are
//! projections of dispatch/return/receipt events, never a parallel database.
use super::log::{Draft, Event, Log};
use super::ops::{self, Fault, Result, fail};
use super::{approval, dispatch, protect::Binding};
use clap::{Parser, Subcommand};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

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
        if self.go_once.len() > 32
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
            Action::Status { id } => {
                let (events, floor, head) = log.snapshot()?;
                let mut tasks = Vec::new();
                for entry in events.iter().filter(|e| e.kind == "task_created") {
                    let task = Task::from_event(entry)?;
                    if id.as_ref().is_some_and(|wanted| *wanted != task.plan.id) {
                        continue;
                    }
                    let n = task
                        .assigned(&events)
                        .and_then(|e| e.card)
                        .or_else(|| floor.card_of_key(&format!("task/{}", task.plan.id)));
                    let mut row = task.binding();
                    row["card"] = json!(n);
                    row["attempt_seq"] = json!(
                        n.and_then(|n| super::cards::activation(&events, n))
                            .map(|e| e.seq)
                    );
                    row["requires_human_approval"] = json!(approval::required(
                        &events,
                        Some(&task),
                        task.plan.resource.is_some()
                    )?);
                    row["plan"] = json!(task.plan);
                    tasks.push(row);
                }
                if id.is_some() && tasks.is_empty() {
                    return fail(5, "找不到任务");
                }
                Ok(json!({"head_seq":head,"tasks":tasks}))
            }
        }
    })
}
