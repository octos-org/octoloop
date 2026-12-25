use super::{Observation, Phase, Report, Ticket};
use crate::olp::{
    approval, cards,
    log::{Event, Log},
    ops::{self, Fault, Result},
    project::{Change, Registry, ensure, input},
    protect::Protection,
    task::{Task, graph::Graph},
    unit,
};
use clap::{Parser, Subcommand};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

#[derive(Parser)]
#[command(
    bin_name = "octoloop job",
    about = "Hub 受信适配器接口。只登记意图和调度证据，不启动程序、不分配设备。"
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
    /// 返回 record 和 reconcile 的回执 JSON Schema，不读取日志
    Schema,
    /// 按已派任务登记提交意图。只有首次成功写入才返回 created=true
    Prepare {
        task: String,
        #[arg(long)]
        attempt_seq: u64,
        #[arg(long)]
        scheduler: String,
        #[arg(long)]
        input_sha256: String,
    },
    /// 从 stdin 读一次调度回执。必须携带 job_ref、attempt_seq 和 previous_seq
    Record,
    /// 人工核销未知结果或隔离状态，从 stdin 读入已核实的回执
    Reconcile,
    /// 仅检查排队作业当前是否仍能进入启动阶段
    Check { job_ref: String },
    /// 读取单项或本项目全部作业，包含历史轮次
    Status { job_ref: Option<String> },
}

fn push(events: &[Event], card: u64, attempt: u64) -> Result<(Option<u64>, Option<String>)> {
    let Some(e) = events
        .iter()
        .rev()
        .find(|e| e.card == Some(card) && e.kind == "pushed" && e.seq > attempt)
    else {
        return Ok((None, None));
    };
    let sha = e.data["sha"].as_str().unwrap_or("");
    ensure(
        e.data["attempt_seq"] == attempt
            && matches!(sha.len(), 40 | 64)
            && sha.bytes().all(|b| b.is_ascii_hexdigit()),
        "本轮提交身份不完整",
    )?;
    Ok((Some(e.seq), Some(sha.into())))
}

fn ticket(
    graph: &Graph,
    events: &[Event],
    t: &Task,
    attempt: u64,
    scheduler: &str,
    digest: &str,
    proof: Option<&approval::Proof>,
) -> Result<Ticket> {
    graph.admit(t)?;
    let reference = t
        .plan
        .request_ref
        .as_deref()
        .ok_or_else(|| Fault(5, "任务没有关联成员申请".into()))?;
    let p = &graph.project;
    let request = &p.entry(reference)?.request;
    let resources = request
        .resources
        .clone()
        .ok_or_else(|| Fault(5, "申请未声明外部资源".into()))?;
    ensure(
        ops::valid_name(scheduler) && digest == request.input_sha256,
        "调度器或输入摘要不符",
    )?;
    let sent = t
        .assigned(events)
        .ok_or_else(|| Fault(5, "任务尚未派发或已归档".into()))?;
    let owner = sent
        .unit
        .as_deref()
        .ok_or_else(|| Fault(4, "派单没有单元".into()))?;
    let card = sent.card.ok_or_else(|| Fault(4, "任务没有卡号".into()))?;
    cards::check_attempt(events, card, Some(attempt)).map_err(|s| Fault(5, s))?;
    ensure(
        sent.data["task"] == t.binding()
            && (t.plan.unit == "auto" || owner == t.plan.unit)
            && !cards::snoozed(events, chrono::Local::now().date_naive()).contains_key(&card)
            && !events
                .iter()
                .any(|e| e.card == Some(card) && e.seq > attempt && e.kind == "ack"),
        "派单不符、已搁置或本轮已有回执",
    )?;
    unit::check_roles(t.plan.implementer.as_deref(), &t.plan.review).map_err(|s| Fault(5, s))?;
    let protection = Protection::load(None).map_err(|s| Fault(5, s))?;
    protection
        .dispatch(
            t.plan.resource.as_ref(),
            owner,
            sent.key.as_deref().unwrap_or_default(),
            &[card],
        )
        .map_err(|s| Fault(5, s))?;
    approval::check_grant(events, Some(t), true, proof)?;
    protection.recheck(None).map_err(|s| Fault(5, s))?;
    let (push_seq, head) = push(events, card, attempt)?;
    Ok(Ticket {
        scope: p.scope.clone(),
        request_ref: reference.into(),
        task: t.plan.id.clone(),
        task_seq: t.seq,
        plan_sha256: t.digest.clone(),
        card,
        attempt_seq: attempt,
        push_seq,
        head,
        scheduler: scheduler.into(),
        resource: t.plan.resource.clone(),
        needs_execution_plan: !t.plan.go_once.is_empty(),
        resources,
        input_sha256: digest.into(),
    })
}

fn prepare(
    log: &Log,
    path: &Path,
    id: &str,
    attempt: u64,
    scheduler: &str,
    digest: &str,
) -> Result<Value> {
    let before = log.read()?;
    let task = Task::get(&before, id)?;
    let proof = approval::job_proof(&before, &task, path)?;
    let mut response = Value::Null;
    let rows = ops::mutate(log, |events, floor| {
        let g = Graph::read(log, events, floor)?;
        let ticket = ticket(
            &g,
            events,
            &task,
            attempt,
            scheduler,
            digest,
            proof.as_ref(),
        )?;
        let job_ref = ticket.reference()?;
        response = json!({"job_ref":job_ref,"ticket":ticket,"created":false});
        if let Some(existing) = g.project.jobs.get(attempt) {
            ensure(existing.ticket == ticket, "本轮已绑定另一提交意图")?;
            response["seq"] = existing.seq.into();
            response["phase"] = json!(existing.phase);
            return Ok(vec![]);
        }
        Ok(vec![Change::Prepared { ticket }.draft()?])
    })?;
    if let Some(row) = rows.first() {
        response["seq"] = row.seq.into();
        response["phase"] = json!(Phase::Prepared);
        response["created"] = true.into();
    }
    Ok(response)
}

fn launch_check(
    g: &Graph,
    events: &[Event],
    work: &Ticket,
    proof: Option<&approval::Proof>,
) -> Result<()> {
    let t = Task::get(events, &work.task)?;
    let current = ticket(
        g,
        events,
        &t,
        work.attempt_seq,
        &work.scheduler,
        &work.input_sha256,
        proof,
    )?;
    ensure(current == *work, "排队期间计划、轮次或提交已改变，禁止启动")
}

fn record(log: &Log, path: &Path, report: Report, reconcile: bool) -> Result<Value> {
    let starting = matches!(report.observation, Observation::Running { .. });
    let proof = if starting {
        let before = log.read()?;
        let project = Registry::read(&before)?;
        let work = &project.jobs.find(&report.job_ref)?.ticket;
        approval::job_proof(&before, &Task::get(&before, &work.task)?, path)?
    } else {
        None
    };
    let mut prior = None;
    let rows = ops::mutate(log, |events, floor| {
        let mut graph = Graph::read(log, events, floor)?;
        let job = graph.project.jobs.find(&report.job_ref)?;
        let work = &job.ticket;
        let (n, state) = graph
            .assignments
            .get(&work.task)
            .ok_or_else(|| Fault(5, "找不到当前派单".into()))?;
        ensure(
            *n == work.card
                && state.attempt_seq == work.attempt_seq
                && work.attempt_seq == report.attempt_seq,
            "拒绝其他轮次的迟到回执",
        )?;
        prior = job.duplicate(&report)?;
        if prior.is_some() {
            return Ok(vec![]);
        }
        if starting {
            launch_check(&graph, events, work, proof.as_ref())?;
        }
        // Exercise the same reducer as replay, before allowing a byte on disk.
        graph
            .project
            .apply_report(report.clone(), reconcile, None)?;
        Ok(vec![
            Change::Reported {
                report: report.clone(),
                reconciled: reconcile,
            }
            .draft()?,
        ])
    })?;
    Ok(json!({"job_ref":report.job_ref,"changed":!rows.is_empty(),
        "seq":rows.first().map(|e|e.seq).or(prior),"new_start":starting && !rows.is_empty(),
        "new_stop": matches!(report.observation,Observation::StopReserved {}) && !rows.is_empty()}))
}

pub(crate) fn run(argv: &[String]) -> i32 {
    ops::cli(argv, |args: Args| {
        if let Action::Schema = args.action {
            return Ok(crate::olp::project::schema::job());
        }
        let path = args.log.ok_or_else(|| Fault(2, "需要 --log".into()))?;
        let log = Log::at(&path);
        match args.action {
            Action::Schema => unreachable!(),
            Action::Prepare {
                task,
                attempt_seq,
                scheduler,
                input_sha256,
            } => prepare(&log, &path, &task, attempt_seq, &scheduler, &input_sha256),
            Action::Record => record(&log, &path, input()?, false),
            Action::Reconcile => record(&log, &path, input()?, true),
            Action::Check { job_ref } => {
                let (events, floor, head) = log.snapshot()?;
                let g = Graph::read(&log, &events, &floor)?;
                let job = g.project.jobs.find(&job_ref)?;
                ensure(
                    job.phase == Phase::Queued,
                    "只核对已绑定且尚未运行的排队作业",
                )?;
                let work = &job.ticket;
                let proof = approval::job_proof(&events, &Task::get(&events, &work.task)?, &path)?;
                launch_check(&g, &events, work, proof.as_ref())?;
                ensure(log.snapshot()?.2 == head, "核对期间事件已变化，请重新读取")?;
                Ok(json!({"job_ref":job_ref,"seq":job.seq,"eligible":true,"read_only":true}))
            }
            Action::Status { job_ref } => {
                let (events, _, head) = log.snapshot()?;
                let p = Registry::read(&events)?;
                let view = |j: &super::Job| {
                    let mut v = j.view(true);
                    let e = &p.requests[&j.ticket.request_ref];
                    v["cancel_requested"] = e.cancelled.is_some().into();
                    v["request_active"] = p.active(e).into();
                    v
                };
                let jobs = match job_ref {
                    Some(r) => vec![view(p.jobs.find(&r)?)],
                    None => p.jobs.by_ref.values().map(view).collect(),
                };
                Ok(json!({"project":p.name,"head_seq":head,"jobs":jobs}))
            }
        }
    })
}
