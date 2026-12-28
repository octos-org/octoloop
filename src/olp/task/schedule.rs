//! Hub-only scheduler. Configuration, work and delivery all live in the
//! event log. The watcher lease serializes polling, never grants admission.
use super::graph::Graph;
use crate::olp::{
    cards,
    dispatch::{self, Mode},
    inbox::{self, Partition},
    log::{Draft, Event, Log},
    ops::{self, Fault, Result, fail},
    watcher,
};
use clap::ValueEnum;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::cmp::Reverse;
use std::path::Path;
use std::time::Duration;

#[derive(Clone, Copy, Default, PartialEq, Serialize, Deserialize, ValueEnum)]
#[serde(rename_all = "lowercase")]
enum Control {
    #[default]
    Manual,
    Auto,
}

#[derive(clap::Args)]
pub(super) struct Configuration {
    #[arg(long, value_enum)]
    mode: Control,
    /// 同时未结的单元派单总数。0 表示不限，只能在手动模式使用
    #[arg(long)]
    max_active: u32,
    #[arg(long)]
    reason: Option<String>,
}

#[derive(clap::Args)]
pub(super) struct Pull {
    #[arg(long, conflicts_with = "apply")]
    dry_run: bool,
    #[arg(long)]
    apply: bool,
    /// 同优先级内优先未结派单少、距上次派单久的成员，默认保持原排序
    #[arg(long)]
    balance_members: bool,
    /// 只派给已登记的外部调度器单元。仅适用于有资源申请的具名单元任务。
    #[arg(long)]
    scheduler_unit: Option<String>,
    #[arg(long,default_value_t=1,value_parser=clap::value_parser!(u32).range(1..=256))]
    limit: u32,
    /// 持续轮询，仅可在 --apply 下使用
    #[arg(long, requires = "apply")]
    follow: bool,
    #[arg(long,default_value_t=15,value_parser=clap::value_parser!(u32).range(1..=3600))]
    interval: u32,
    #[arg(long,requires="follow",value_parser=clap::value_parser!(u32).range(1..))]
    max_cycles: Option<u32>,
}

#[derive(Default, Clone, Copy, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub(super) struct Policy {
    mode: Control,
    max_active: u32,
    #[serde(default)]
    seq: u64,
}
impl Policy {
    fn validate(&self) -> Result<()> {
        if self.mode == Control::Auto && self.max_active == 0 {
            return fail(5, "自动派单必须设置正数 --max-active");
        }
        Ok(())
    }
}

pub(super) fn policy(events: &[Event]) -> Result<Policy> {
    let Some(e) = events
        .iter()
        .rev()
        .find(|e| e.kind == "scheduler_configured")
    else {
        return Ok(Policy::default());
    };
    let mut config: Policy = serde_json::from_value(e.data["policy"].clone())?;
    config.seq = e.seq;
    config.validate()?;
    Ok(config)
}

pub(super) fn configure(log: &Log, args: Configuration) -> Result<Value> {
    if args
        .reason
        .as_ref()
        .is_some_and(|s| s.trim().is_empty() || s.len() > 1024 || s.contains(['\n', '\r']))
    {
        return fail(2, "变更原因必须是非空单行，最长 1024 字节");
    }
    let mut next = Policy {
        mode: args.mode,
        max_active: args.max_active,
        seq: 0,
    };
    next.validate()?;
    let rows = ops::mutate(log, |events, _| {
        let current = policy(events)?;
        if current.mode == next.mode && current.max_active == next.max_active {
            next.seq = current.seq;
            return Ok(vec![]);
        }
        Ok(vec![Draft {
            kind: "scheduler_configured".into(),
            actor: "外环(task)".into(),
            data: json!({"policy":next,"reason":args.reason}),
            ..Default::default()
        }])
    })?;
    if let Some(row) = rows.first() {
        next.seq = row.seq;
    }
    Ok(json!({"scheduler":next,"changed":!rows.is_empty()}))
}

/// This check also runs on a direct dispatch with --allow-busy or
/// --skip-health. Disabling or changing the policy fences old pullers.
pub(in crate::olp) fn capacity(events: &[Event], mode: Mode) -> std::result::Result<(), String> {
    let cfg = policy(events).map_err(|e| e.1)?;
    if let Mode::Automatic(seq) = mode {
        if cfg.mode != Control::Auto || seq != cfg.seq {
            return Err("自动派单配置已改变".into());
        }
    }
    if cfg.max_active > 0 {
        let mut scan = cards::scan(events);
        let occupied = inbox::items(&mut scan, chrono::Local::now().date_naive(), |_| true)
            .iter()
            .filter(|i| i.unit.is_some() && i.partition != Partition::Settled)
            .count();
        if occupied >= cfg.max_active as usize {
            return Err(format!(
                "项目未结派单已达上限 max-active={}",
                cfg.max_active
            ));
        }
    }
    Ok(())
}

fn round(log: &Log, path: &Path, pull: &Pull, expected: Option<u64>) -> Result<Value> {
    let (mut events, floor, head) = log.snapshot()?;
    let config = policy(&events)?;
    let mode = if pull.apply {
        ops::gate()?;
        if config.mode != Control::Auto || expected.is_some_and(|seq| seq != config.seq) {
            return fail(5, "自动派单未启用或配置已经变化，请核对 task configure");
        }
        Mode::Automatic(config.seq)
    } else {
        Mode::Preview
    };
    if let Some(name) = &pull.scheduler_unit {
        if !crate::olp::unit::is_unit(name)
            || name == "auto"
            || crate::olp::unit::registered_worker(name).as_deref() != Some("scheduler")
            || config.mode != Control::Auto
            || config.max_active == 0
        {
            return fail(5, "需已登记的调度器单元、自动模式和正数派单上限");
        }
    }
    let graph = Graph::read(log, &events, &floor)?;
    let unlocks = graph.unlocks();
    let mut ranked = graph
        .plans
        .values()
        .filter(|t| !graph.assignments.contains_key(&t.plan.id))
        .filter(|t| {
            pull.scheduler_unit
                .as_ref()
                .is_none_or(|unit| unit == &t.plan.unit)
        })
        .collect::<Vec<_>>();
    let gain = |id: &str| unlocks.get(id).copied().unwrap_or(0);
    ranked.sort_by_key(|t| (Reverse(t.plan.priority), Reverse(gain(&t.plan.id)), t.seq));
    let mut chosen = vec![];
    let mut blocked = vec![];
    let mut deferred = 0;
    let mut queue = super::balance::Queue::new(&graph, ranked, pull.balance_members);
    while let Some((task, owner, load)) = queue.pop() {
        let id = &task.plan.id;
        let unmet = graph.waiting(task);
        if !unmet.is_empty() {
            blocked.push(json!({"id":id,"waiting_for":unmet,"reason":"前置任务未有效采认"}));
            continue;
        }
        // A Hub cannot infer the state of a unit-local permit. Never
        // arrange unattended work that might replay its effects.
        if !task.plan.go_once.is_empty() {
            blocked.push(json!({"id":id,"reason":"关联 GO_ONCE，请核对单元台账后手工派单"}));
            continue;
        }
        if chosen.len() >= pull.limit as usize {
            deferred += 1;
            continue;
        }
        let delivery = (|| {
            task.plan.validate(path)?;
            let args = task.plan.args(path)?;
            dispatch::scheduled(
                &args,
                task,
                log,
                (&events, &floor),
                mode,
                pull.scheduler_unit.is_some(),
            )
        })();
        match delivery {
            Ok(mut d) if d.created => {
                if let Some(event) = d.event.take() {
                    events.push(event);
                }
                let mut row = json!(d);
                row["id"] = json!(id);
                row["priority"] = json!(task.plan.priority);
                row["unlocks"] = json!(gain(id));
                row["created"] = json!(pull.apply);
                if pull.balance_members {
                    row["member_load"] = json!(load);
                    queue.selected(owner, chosen.len() + 1);
                }
                if !pull.apply {
                    row["proposed_number"] = row["number"].take();
                    row.as_object_mut().unwrap().remove("number");
                    row.as_object_mut().unwrap().remove("attempt_seq");
                }
                chosen.push(row);
            }
            Ok(_) => {
                deferred += 1;
            }
            Err(Fault(1 | 2 | 5, why)) => {
                blocked.push(json!({"id":id,"reason":why}));
            }
            // Never continue automatically after an ambiguous I/O failure.
            Err(e) => return Err(e),
        }
    }
    Ok(
        json!({"dry_run":!pull.apply,"scheduler":config,"snapshot_seq":head,"selected":chosen,
       "blocked":blocked,"deferred":deferred,"external_policy_skipped":!pull.apply && std::env::var_os("OLP_DISPATCH_POLICY").is_some_and(|v|!v.is_empty())}),
    )
}

pub(super) fn pull(log: &Log, path: &Path, options: Pull) -> Result<Value> {
    if !options.follow {
        return round(log, path, &options, None);
    }
    ops::gate()?;
    let config = policy(&log.read()?)?;
    if config.mode != Control::Auto {
        return fail(5, "尚未启用自动派单");
    }
    let canonical = path.canonicalize()?;
    let _guard = watcher::claim_path(&canonical.join("task-pull"))
        .map_err(|e| Fault(75, format!("无法独占调度服务 {e}")))?;
    let lease = watcher::Lease::start("task-pull", &watcher::target(&canonical), None, &(), false)?;
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    #[cfg(unix)]
    signal_hook::flag::register(signal_hook::consts::SIGINT, stop.clone())?;
    let stopping = || stop.load(std::sync::atomic::Ordering::Relaxed);
    let mut cycles = 0_u64;
    while !lease.stopped() && !stopping() {
        let report = round(log, path, &options, Some(config.seq))?;
        println!("{report}");
        cycles += 1;
        if options.max_cycles.is_some_and(|n| cycles >= u64::from(n))
            || lease.wait_until(Duration::from_secs(options.interval.into()), stopping)
        {
            break;
        }
    }
    Ok(Value::Null)
}
