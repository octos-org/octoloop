//! One private local directory per physical resource, owned by the site's
//! trusted executor. Neither a remote command nor a distributed lock. The
//! operator must authorize the plan, observations, and transport independently.
//! The live v2 manifest is the sole mutable lease, replaced under the site lock.
use super::{
    Authorization, GrantState, Manifest, Mode, Observation, Protection, Reservation, Resource,
    State, valid_hash,
};
use crate::olp::{
    cards, execution,
    log::Log,
    ops::{self, Fault, Result, fail},
    task::{self, Task, graph::Graph},
};
use chrono::{DateTime, Utc};
use clap::{Parser, Subcommand};
use fs2::FileExt;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
};

#[derive(Parser)]
#[command(
    bin_name = "octoloop resource handoff",
    about = "仅供受信站点管理者使用，交接一台独占资源，不自动执行程序"
)]
struct Args {
    #[arg(long, global = true)]
    json: bool,
    #[command(subcommand)]
    action: Action,
}

#[derive(Subcommand)]
enum Action {
    /// 固定单机、单元、执行程序摘要与两位独立观察者
    Init {
        #[arg(long)]
        root: PathBuf,
        #[arg(long)]
        proof: PathBuf,
        #[arg(long)]
        program_sha256: String,
    },
    /// 仅刷新当前已释放代次的两份观察
    Refresh {
        #[arg(long)]
        root: PathBuf,
        #[arg(long)]
        proof: PathBuf,
    },
    /// 在 Hub 对账，输出只经站点受保护通道转交的短期绑定
    Prepare {
        #[arg(long)]
        log: PathBuf,
        #[arg(long)]
        task: String,
        #[arg(long)]
        attempt_seq: u64,
        #[arg(long)]
        plan: PathBuf,
        #[arg(long)]
        protect_manifest: PathBuf,
    },
    /// 站点独占写入 HELD，不签发或消费票据
    Hold {
        #[arg(long)]
        root: PathBuf,
        #[arg(long)]
        order: PathBuf,
        #[arg(long)]
        plan: PathBuf,
    },
    /// 仅在本机票据完成或已撤销且双观察一致时推进代次
    Release {
        #[arg(long)]
        root: PathBuf,
        #[arg(long)]
        proof: PathBuf,
    },
}

#[derive(Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct Site {
    resource: String,
    unit: String,
    observers: BTreeSet<String>,
    program_sha256: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Proof {
    resource: String,
    unit: String,
    observations: [Observation; 2],
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Order {
    task: String,
    attempt_seq: u64,
    plan_sha256: String,
    manifest_sha256: String,
    issued_at: DateTime<Utc>,
    expires_at: DateTime<Utc>,
}

fn read<T: serde::de::DeserializeOwned>(path: &Path) -> Result<T> {
    Ok(serde_json::from_slice(&ops::limited(path, 64 * 1024)?)?)
}

fn plan(path: &Path) -> Result<(execution::Plan, String)> {
    let bytes = ops::limited(path, 1024 * 1024)?;
    let plan: execution::Plan = serde_json::from_slice(&bytes)?;
    if plan.version != 1
        || !ops::valid_name(&plan.id)
        || !plan.program_sha256.as_deref().is_some_and(valid_hash)
        || !(1..=86400).contains(&plan.timeout_secs)
        || plan.expires_at <= Utc::now()
        || plan.resource.is_none()
    {
        return fail(5, "需要未过期、已绑定独占资源和执行程序摘要的计划");
    }
    Ok((plan, ops::digest(&bytes)))
}

fn binding(plan: &execution::Plan) -> Result<&Authorization> {
    plan.resource
        .as_ref()
        .ok_or_else(|| Fault(5, "未指定执行资源".into()))
}

fn prepare(path: &Path, id: &str, seq: u64, plan_path: &Path, manifest: &Path) -> Result<Value> {
    let (plan, plan_sha256) = plan(plan_path)?;
    let a = binding(&plan)?;
    let log = Log::at(path);
    let (events, floor, head) = log.snapshot()?;
    let graph = Graph::read(&log, &events, &floor)?;
    let t = Task::get(&events, id)?;
    graph.admit(&t)?;
    graph
        .project
        .check_handoff(&t, a.card, seq, &plan_sha256, plan.timeout_secs, &events)?;
    let sent = t
        .assigned(&events)
        .ok_or_else(|| Fault(5, "任务尚未投递".into()))?;
    cards::check_attempt(&events, a.card, Some(seq)).map_err(|why| Fault(5, why))?;
    let protection = Protection::load(Some(manifest)).map_err(|why| Fault(5, why))?;
    task::check_wake(&events, path, sent, Some(&t), &protection, None)?;
    let source = manifest.canonicalize()?;
    let manifest_sha256 = protection
        .sources
        .get(&source)
        .ok_or_else(|| Fault(5, "找不到受信证据".into()))?
        .clone();
    let bytes = ops::limited(&source, 64 * 1024)?;
    let m: Manifest = serde_json::from_slice(&bytes)?;
    let r = single(&m)?;
    if ops::digest(&bytes) != manifest_sha256
        || sent.card != Some(a.card)
        || sent.unit.as_deref() != Some(&a.unit)
        || t.plan.go_once.as_slice() != std::slice::from_ref(&plan.id)
        || sent.seq != seq
        || t.plan
            .resource
            .as_ref()
            .is_none_or(|b| b.id != a.id || b.generation != a.generation)
        || r.id != a.id
        || r.generation != a.generation
        || r.evidence_sha256 != a.evidence_sha256
        || r.state != State::Absent
        || events
            .iter()
            .any(|e| e.card == Some(a.card) && e.seq > seq && e.kind == "ack")
    {
        return fail(5, "任务、授权、执行轮次或未释放资源不满足独占交接");
    }
    protection
        .recheck(Some(manifest))
        .map_err(|why| Fault(5, why))?;
    if log.snapshot()?.2 != head {
        return fail(75, "对账期间日志已变化，请重新核对");
    }
    let issued_at = Utc::now();
    let expires_at = (issued_at + chrono::Duration::seconds(60))
        .min(plan.expires_at)
        .min(m.expires_at);
    Ok(serde_json::to_value(Order {
        task: id.into(),
        attempt_seq: seq,
        plan_sha256,
        manifest_sha256,
        issued_at,
        expires_at,
    })?)
}

fn absent(
    proof: &Path,
    program_sha256: String,
    generation: Option<u64>,
    after: Option<DateTime<Utc>>,
) -> Result<(Site, Manifest)> {
    let bytes = ops::limited(proof, 64 * 1024)?;
    let p: Proof = serde_json::from_slice(&bytes)?;
    let [a, b] = &p.observations;
    let site = Site {
        resource: p.resource.clone(),
        unit: p.unit.clone(),
        observers: BTreeSet::from([a.source.clone(), b.source.clone()]),
        program_sha256,
    };
    let expires_at = a.expires_at.min(b.expires_at);
    let r = Resource {
        id: p.resource,
        generation: a.generation,
        state: State::Absent,
        mode: Mode::Write,
        evidence_sha256: ops::digest(&bytes),
        cards: BTreeSet::new(),
        units: BTreeSet::from([p.unit]),
        keys: BTreeSet::new(),
        grants: BTreeMap::new(),
        capabilities: BTreeSet::new(),
        managed: None,
        observations: p.observations.into(),
    };
    if !valid_hash(&site.program_sha256)
        || !r.valid()
        || r.blocked(Utc::now()).is_some()
        || r.observations[0].evidence_sha256 == r.observations[1].evidence_sha256
        || generation.is_some_and(|g| g != r.generation)
        || after.is_some_and(|time| r.observations.iter().any(|o| o.observed_at <= time))
    {
        return fail(5, "需要同一代次、两个独立来源的最新释放观察");
    }
    Ok((
        site,
        Manifest {
            version: 2,
            expires_at,
            cards: BTreeSet::new(),
            keys: BTreeSet::new(),
            resources: Some(vec![r]),
        },
    ))
}

fn single(m: &Manifest) -> Result<&Resource> {
    match m.resources.as_deref() {
        Some([r])
            if m.version == 2
                && m.cards.is_empty()
                && m.keys.is_empty()
                && r.valid()
                && r.mode == Mode::Write =>
        {
            Ok(r)
        }
        _ => fail(5, "独占站点清单无效，须人工核实"),
    }
}

fn init(root: &Path, proof: &Path, program_sha256: String) -> Result<Value> {
    let (site, m) = absent(proof, program_sha256, None, None)?;
    // Never reinitialize a previously used / partially initialized site.
    fs::DirBuilder::new().mode(0o700).create(root)?;
    crate::olp::log::sync_dir(
        root.canonicalize()?
            .parent()
            .ok_or_else(|| Fault(2, "无效站点目录".into()))?,
    )?;
    ops::exclusive(&root.join("site.json"), &site)?;
    ops::private_dir(&root.join("ledger"))?;
    ops::exclusive(&root.join("manifest.json"), &m)?;
    report(&m)
}

fn report(m: &Manifest) -> Result<Value> {
    let r = single(m)?;
    Ok(
        json!({"resource":r.id,"state":r.state,"generation":r.generation,"evidence_sha256":r.evidence_sha256,"expires_at":m.expires_at}),
    )
}

fn hold(root: &Path, site: &Site, m: &mut Manifest, order: &Path, file: &Path) -> Result<()> {
    let o: Order = read(order)?;
    let (p, digest) = plan(file)?;
    let a = binding(&p)?;
    let now = Utc::now();
    let r = single(m)?;
    let ledger = root.join("ledger");
    if o.plan_sha256 != digest
        || !ops::valid_name(&o.task)
        || o.attempt_seq == 0
        || o.issued_at > now
        || o.expires_at <= now
        || o.expires_at > o.issued_at + chrono::Duration::seconds(60)
        || o.manifest_sha256 != ops::digest(&ops::limited(&root.join("manifest.json"), 64 * 1024)?)
        || r.state != State::Absent
        || r.blocked(now).is_some()
        || m.expires_at <= now
        || p.program_sha256.as_ref() != Some(&site.program_sha256)
        || r.evidence_sha256 != a.evidence_sha256
        || a.id != site.resource
        || a.unit != site.unit
        || a.generation != r.generation
        || a.card == 0
        || !a.capabilities.is_empty()
        || ledger.join(&p.id).try_exists()?
    {
        return fail(5, "过期、已占用、计划不匹配或票据已分配，拒绝交接");
    }
    let lock = Reservation {
        ledger,
        task: o.task,
        attempt_seq: o.attempt_seq,
        plan_sha256: digest,
        since: now,
    };
    m.resources = Some(vec![Resource {
        id: r.id.clone(),
        generation: r.generation,
        state: State::Held,
        mode: Mode::Write,
        evidence_sha256: r.evidence_sha256.clone(),
        units: r.units.clone(),
        cards: BTreeSet::from([a.card]),
        grants: BTreeMap::from([(p.id, GrantState::Pending)]),
        keys: BTreeSet::new(),
        capabilities: BTreeSet::new(),
        observations: vec![],
        managed: Some(lock),
    }]);
    m.expires_at = p.expires_at;
    Ok(())
}

fn confirmed(root: &Path, r: &Resource) -> Result<DateTime<Utc>> {
    let ledger = root.join("ledger");
    let lock = r
        .managed
        .as_ref()
        .filter(|l| l.ledger == ledger)
        .ok_or_else(|| Fault(5, "缺少站点托管记录".into()))?;
    let grant = r
        .grants
        .keys()
        .next()
        .filter(|_| r.grants.len() == 1)
        .ok_or_else(|| Fault(5, "无法核对唯一授权".into()))?;
    let status = execution::inspect_status(Some(&ledger), grant)?;
    if status["plan_sha256"] != lock.plan_sha256
        || serde_json::from_value::<DateTime<Utc>>(status["issued_at"].clone())? < lock.since
    {
        return fail(5, "账本与站点托管计划不一致");
    }
    let at = match status["state"].as_str() {
        Some("COMPLETED") if status["result"]["exit_code"] == 0 => &status["result"]["at"],
        Some("REVOKED") => &status["consumed_at"],
        Some("PENDING" | "IN_PROGRESS" | "EXPIRED") => {
            return fail(75, "授权尚未结束，请等待或显式撤销未使用的授权");
        }
        _ => return fail(5, "授权失败或结果未知，保留资源，须人工核销"),
    };
    Ok(serde_json::from_value(at.clone())?)
}

fn transition(root: &Path, action: &Action) -> Result<Value> {
    let meta = root.symlink_metadata()?;
    if !meta.is_dir()
        || meta.mode() & 0o077 != 0
        || meta.uid() != rustix::process::geteuid().as_raw()
    {
        return fail(5, "站点须为当前用户独占的真实目录");
    }
    let root = root.canonicalize()?;
    let lock = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .read(true)
        .write(true)
        .open(root.join("owner.lock"))?;
    if !lock.metadata()?.is_file() || lock.metadata()?.nlink() != 1 {
        return fail(5, "无效的站点锁");
    }
    FileExt::try_lock_exclusive(&lock).map_err(|_| Fault(75, "站点正在交接或无法加锁".into()))?;
    let site: Site = read(&root.join("site.json"))?;
    let path = root.join("manifest.json");
    let mut m: Manifest = read(&path)?;
    let r = single(&m)?;
    if r.id != site.resource || r.units != BTreeSet::from([site.unit.clone()]) {
        return fail(5, "清单不属于本站");
    }
    match action {
        Action::Hold { order, plan, .. } => hold(&root, &site, &mut m, order, plan)?,
        Action::Refresh { proof, .. } if r.state == State::Absent => {
            let after = r.observations.iter().map(|o| o.observed_at).max();
            let (check, new) = absent(
                proof,
                site.program_sha256.clone(),
                Some(r.generation),
                after,
            )?;
            if check != site {
                return fail(5, "站点或观察者已变更");
            }
            m = new;
        }
        Action::Release { proof, .. } if matches!(r.state, State::Held | State::Kept) => {
            let next = r
                .generation
                .checked_add(1)
                .ok_or_else(|| Fault(5, "资源代次耗尽".into()))?;
            let result = confirmed(&root, r).and_then(|at| {
                let (check, new) =
                    absent(proof, site.program_sha256.clone(), Some(next), Some(at))?;
                if check != site {
                    return fail(5, "站点或观察者已变更");
                }
                Ok(new)
            });
            match result {
                Ok(new) => m = new,
                Err(e) if e.0 == 75 => return Err(e),
                Err(e) => {
                    // A missing ticket or an inconclusive cleanup is never a
                    // release. Keep enough information to re-check the ledger.
                    if let Some([entry]) = m.resources.as_deref_mut() {
                        entry.state = State::Kept;
                        for g in entry.grants.values_mut() {
                            *g = GrantState::Unknown;
                        }
                    }
                    ops::save(&path, &m)?;
                    return fail(5, format!("KEPT，{}", e.1));
                }
            }
        }
        _ => return fail(5, "当前资源状态不允许该操作"),
    }
    ops::gate()?;
    ops::save(&path, &m)?;
    report(&m)
}

pub(crate) fn run(argv: &[String]) -> i32 {
    ops::cli(argv, |a: Args| {
        ops::gate()?;
        match a.action {
            Action::Init {
                root,
                proof,
                program_sha256,
            } => init(&root, &proof, program_sha256),
            Action::Prepare {
                log,
                task,
                attempt_seq,
                plan,
                protect_manifest,
            } => prepare(&log, &task, attempt_seq, &plan, &protect_manifest),
            Action::Refresh { ref root, .. }
            | Action::Hold { ref root, .. }
            | Action::Release { ref root, .. } => transition(root, &a.action),
        }
    })
}
