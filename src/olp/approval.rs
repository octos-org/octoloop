//! Local-only, detached approvals. The principal and signature are checked
//! against the signers pinned by the hub. Event attribution is not authority.
//! Never offer signing or an approval mutation on the remote unit protocol.

pub(super) mod evidence;
pub(super) mod paired;
use super::log::{Draft, Event, Floor, Log};
use super::ops::{self, Fault, Result, fail};
use super::task::{Task, graph::Graph};
use chrono::{DateTime, Utc};
use clap::{Parser, Subcommand, ValueEnum};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::path::{Path, PathBuf};
use std::time::Duration;

const NS: &str = "octoloop-v1";

#[derive(Clone, Copy, Serialize, Deserialize, ValueEnum)]
#[serde(rename_all = "snake_case")]
pub(super) enum Require {
    Marked,
    Resources,
    All,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Policy {
    project: String,
    log: PathBuf,
    allowed_signers: PathBuf,
    signers_sha256: String,
    require: Require,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    scorer: Option<String>,
}

#[derive(Parser)]
#[command(
    bin_name = "octoloop approval",
    about = "Hub 本地的 OpenSSH 离线人工审批，私钥不经 OctoLoop"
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
    /// 一次性固定 allowed_signers 和强制审批范围
    Init {
        #[arg(long)]
        allowed_signers: PathBuf,
        #[arg(long, value_enum, default_value = "marked")]
        require: Require,
        /// 独立评测签署人，只能签署计划声明的配对评测报告
        #[arg(long)]
        scorer: Option<String>,
    },
    /// 生成要签名的规范 JSON，保留末尾换行
    Challenge {
        id: String,
        #[arg(long)]
        principal: String,
        #[arg(long)]
        expires_at: DateTime<Utc>,
        #[arg(long, requires = "repo", conflicts_with = "evidence")]
        promote: bool,
        /// 签署该任务要求的具名证据，绑定当前轮回执、候选提交和制品
        #[arg(long,requires_all=["artifact","environment"])]
        evidence: Option<String>,
        #[arg(long, requires = "evidence")]
        artifact: Option<PathBuf>,
        #[arg(long, requires = "evidence")]
        environment: Option<String>,
        #[arg(long, requires = "promote")]
        repo: Option<PathBuf>,
        #[arg(long, default_value = "github")]
        remote: String,
    },
    /// 验签通过后才记录批准
    Record {
        #[arg(long)]
        request: PathBuf,
        #[arg(long)]
        signature: PathBuf,
    },
    /// 撤销本任务的批准与未提交的挑战
    Revoke {
        id: String,
        #[arg(long)]
        reason: String,
    },
}

#[derive(Serialize, Deserialize, PartialEq)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum Purpose {
    Dispatch,
    Evidence {
        name: String,
        environment: String,
        artifact_sha256: String,
        delivery: evidence::Delivery,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        paired: Option<paired::Score>,
    },
    Promote {
        card: u64,
        attempt_seq: u64,
        accepted_seq: u64,
        head: String,
        repo: PathBuf,
        remote: String,
        remote_sha256: String,
    },
}

#[derive(Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct Request {
    namespace: String,
    project: String,
    log: PathBuf,
    signers_sha256: String,
    task: String,
    task_seq: u64,
    plan_sha256: String,
    epoch: u64,
    principal: String,
    expires_at: DateTime<Utc>,
    operation: Purpose,
}

impl Purpose {
    fn event(&self) -> &'static str {
        if matches!(self, Self::Evidence { .. }) {
            "evidence_attested"
        } else {
            "approved"
        }
    }
}

impl Request {
    fn bytes(&self) -> Result<Vec<u8>> {
        let mut buf = serde_json::to_vec(&serde_json::to_value(self)?)?;
        buf.push(b'\n');
        Ok(buf)
    }
    fn validate(&self, events: &[Event], policy: &Policy, task: &Task) -> Result<()> {
        if matches!(self.operation, Purpose::Dispatch) && task.assigned(events).is_some() {
            return fail(5, "任务已经派出");
        }
        self.check_binding(events, policy, task)
    }
    fn check_binding(&self, events: &[Event], policy: &Policy, task: &Task) -> Result<()> {
        if self.namespace != NS
            || self.project != policy.project
            || self.log != policy.log
            || self.signers_sha256 != policy.signers_sha256
            || self.task != task.plan.id
            || self.task_seq != task.seq
            || self.plan_sha256 != task.digest
            || self.epoch != epoch(events, &self.task)
            || self.expires_at <= Utc::now()
            || !ops::valid_name(&self.principal)
        {
            return fail(5, "审批与项目、计划、签署人或撤销代次不符，或已过期");
        }
        let scored = matches!(
            &self.operation,
            Purpose::Evidence {
                paired: Some(_),
                ..
            }
        );
        if (policy.scorer.as_deref() == Some(&self.principal)) != scored {
            return fail(
                5,
                "配对评测仅允许本站独立判分人签署，判分人不能签发其他批准",
            );
        }
        evidence::validate(events, task, &self.operation)?;
        if let Purpose::Promote {
            card,
            attempt_seq,
            head,
            accepted_seq,
            ..
        } = &self.operation
        {
            let (n, a, sha, s) = candidate(events, task)?;
            if (*card, *attempt_seq, head.as_str(), *accepted_seq) != (n, a, sha, s) {
                return fail(5, "批准的候选提交或采认轮次已经改变");
            }
        }
        Ok(())
    }
}

fn pinned(events: &[Event]) -> Result<Option<Policy>> {
    let mut set = events.iter().filter(|e| e.kind == "approval_policy");
    let Some(e) = set.next() else { return Ok(None) };
    if set.next().is_some() {
        return fail(5, "有多个审批信任根，拒绝继续");
    }
    Ok(Some(serde_json::from_value(e.data.clone())?))
}
fn policy(events: &[Event]) -> Result<Policy> {
    pinned(events)?.ok_or_else(|| Fault(5, "请先在 Hub 本地初始化审批信任根".into()))
}
impl Require {
    pub(super) fn needs_signature(self, task: Option<&Task>, resource: bool) -> bool {
        task.is_some_and(|t| t.plan.requires_human_approval)
            || match self {
                Self::All => true,
                Self::Resources => resource,
                Self::Marked => false,
            }
    }
}
pub(super) fn require_scorer(events: &[Event]) -> Result<()> {
    if policy(events)?.scorer.is_none() {
        return fail(5, "配对评测需要先在可信 Hub 固定独立判分人");
    }
    Ok(())
}

pub(super) fn requirement(events: &[Event]) -> Result<Require> {
    Ok(pinned(events)?.map_or(Require::Marked, |p| p.require))
}
pub(super) fn required(events: &[Event], task: Option<&Task>, resource: bool) -> Result<bool> {
    let external = task
        .and_then(|t| t.plan.request_ref.as_deref())
        .is_some_and(|r| {
            events.iter().any(|e| {
                super::project::durable(e)
                    && e.data["op"] == "submitted"
                    && e.data["request_ref"] == r
                    && e.data["request"]["resources"].is_object()
            })
        });
    Ok(requirement(events)?.needs_signature(task, resource || external))
}

fn epoch(events: &[Event], task: &str) -> u64 {
    events
        .iter()
        .rev()
        .find(|e| e.kind == "approval_revoked" && e.data["task"] == task)
        .map_or(0, |e| e.seq)
}

fn signers(policy: &Policy) -> Result<Vec<u8>> {
    let bytes = ops::limited(&policy.allowed_signers, 1024 * 1024)?;
    if bytes.is_empty() || ops::digest(&bytes) != policy.signers_sha256 {
        return fail(5, "Hub 受信签署人文件已变动，拒绝审批");
    }
    Ok(bytes)
}

/// Opting into paired decisions narrows the allowed_signers syntax. A
/// wildcard identity or reused key would defeat separation of duties.
fn distinct_scorer(bytes: &[u8], scorer: &str) -> Result<()> {
    let invalid = || {
        Fault(
            2,
            "独立判分要求每行一个具名身份、一个独立公钥，且同时列出判分人和审批人".into(),
        )
    };
    let mut keys = std::collections::BTreeSet::new();
    let mut names = std::collections::BTreeSet::new();
    for line in std::str::from_utf8(bytes)
        .map_err(|_| invalid())?
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
    {
        let mut fields = line.split_ascii_whitespace();
        let id = fields.next().ok_or_else(invalid)?;
        let mut kind = fields.next().ok_or_else(invalid)?;
        if kind == r#"namespaces="octoloop-v1""# {
            kind = fields.next().ok_or_else(invalid)?;
        }
        let data = fields.next().ok_or_else(invalid)?;
        if !ops::valid_name(id)
            || !matches!(
                kind,
                "ssh-ed25519"
                    | "ecdsa-sha2-nistp256"
                    | "ecdsa-sha2-nistp384"
                    | "ecdsa-sha2-nistp521"
                    | "ssh-rsa"
                    | "sk-ssh-ed25519@openssh.com"
                    | "sk-ecdsa-sha2-nistp256@openssh.com"
            )
            || !keys.insert(data.trim_end_matches('='))
            || !names.insert(id)
        {
            return Err(invalid());
        }
    }
    if names.len() < 2 || !names.contains(scorer) {
        return Err(invalid());
    }
    Ok(())
}

/// Use the OS verifier with a clean environment, exact bytes and a bounded
/// process. Neither PATH nor request data selects the verifier or trust root.
fn verify(policy: &Policy, request: &Request, sig: &str) -> Result<String> {
    let dir = tempfile::tempdir()?;
    let allowed = dir.path().join("allowed");
    let signature = dir.path().join("signature");
    std::fs::write(&allowed, signers(policy)?)?;
    std::fs::write(&signature, sig)?;
    let mut cmd = super::system::ssh_keygen();
    cmd.args(["-Y", "verify", "-n", NS, "-I", &request.principal, "-f"])
        .arg(allowed)
        .arg("-s")
        .arg(signature);
    let ran = super::proc::run_with_cap(cmd, Some(&request.bytes()?), Duration::from_secs(5), 8192)
        .map_err(|_| Fault(5, "无法执行系统 ssh-keygen 验签或已超时".into()))?;
    if ran.code != Some(0) || ran.truncated {
        return fail(5, "SSH 签名、身份或命名空间不匹配");
    }
    let report = ran.stdout_text();
    let key = report
        .split_whitespace()
        .find(|s| s.starts_with("SHA256:"))
        .ok_or_else(|| Fault(5, "验签未返回密钥指纹".into()))?;
    Ok(key.to_owned())
}

fn candidate<'a>(events: &'a [Event], task: &Task) -> Result<(u64, u64, &'a str, u64)> {
    let no = || Fault(5, "需要当前轮已登记完整提交并经外环采认的任务".into());
    let assignment = task.assigned(events).ok_or_else(no)?;
    if assignment.data["task"] != task.binding() {
        return Err(no());
    }
    let n = assignment.card.ok_or_else(no)?;
    let seq = super::cards::activation(events, n).ok_or_else(no)?.seq;
    let mut verdicts = events.iter().rev().filter(|e| {
        e.card == Some(n)
            && e.seq > seq
            && matches!(e.kind.as_str(), "pushed" | "accepted" | "voided")
    });
    let accepted = verdicts
        .next()
        .filter(|e| e.kind == "accepted")
        .ok_or_else(no)?;
    if !evidence::eligible_for_promotion(events, task, accepted)? {
        return fail(5, "配对实验未达标，不得作为候选发布");
    }
    let push = verdicts
        .find(|e| e.kind != "accepted")
        .filter(|e| e.kind == "pushed" && e.data["attempt_seq"] == seq)
        .ok_or_else(no)?;
    let sha = push.data["sha"]
        .as_str()
        .filter(|s| matches!(s.len(), 40 | 64) && s.bytes().all(|b| b.is_ascii_hexdigit()))
        .ok_or_else(no)?;
    if events
        .iter()
        .any(|e| e.card == Some(n) && e.kind == "voided")
    {
        return Err(no());
    }
    if accepted.seq <= epoch(events, &task.plan.id)
        || (accepted.data.get("head").is_some() && accepted.data["head"] != sha)
    {
        return fail(5, "采认后已撤销或提交不符，请重新复验");
    }
    Ok((n, seq, sha, accepted.seq))
}

fn promotion(
    events: &[Event],
    task: &Task,
    repo: &Path,
    remote: &str,
) -> Result<(Purpose, Vec<u8>)> {
    let (card, attempt_seq, head, accepted_seq) = candidate(events, task)?;
    if !ops::valid_name(remote) {
        return fail(2, "无效的远程名");
    }
    let repo = repo.canonicalize()?;
    let address = super::system::push_url(&repo, remote)?;
    let operation = Purpose::Promote {
        card,
        attempt_seq,
        head: head.into(),
        accepted_seq,
        repo,
        remote: remote.into(),
        remote_sha256: ops::digest(&address),
    };
    Ok((operation, address))
}

fn grant<'a>(events: &'a [Event], task: &Task, op: &Purpose) -> Result<&'a Event> {
    let wanted = serde_json::to_value(op)?;
    events
        .iter()
        .rev()
        .find(|e| {
            e.kind == op.event()
                && e.data["request"]["task"] == task.plan.id
                && e.data["request"]["operation"] == wanted
                && e.seq > epoch(events, &task.plan.id)
        })
        .ok_or_else(|| Fault(5, "任务缺少此动作的有效人工签名批准".into()))
}

/// Signature validation is outside the write lock. The lock holder then
/// checks the same immutable proof, policy, plan, revocation epoch and time.
pub(super) struct Proof {
    digest: String,
    expires: DateTime<Utc>,
}
fn identify(event: &Event, policy: &Policy) -> Result<String> {
    Ok(ops::digest(&serde_json::to_vec(&(event, policy))?))
}
fn verified(events: &[Event], task: &Task, op: &Purpose, path: &Path) -> Result<Proof> {
    let policy = policy(events)?;
    if path.canonicalize()? != policy.log {
        return fail(5, "审批不属于当前日志目录");
    }
    let e = grant(events, task, op)?;
    let request: Request = serde_json::from_value(e.data["request"].clone())?;
    request.check_binding(events, &policy, task)?;
    let fingerprint = verify(
        &policy,
        &request,
        e.data["signature"].as_str().unwrap_or_default(),
    )?;
    if e.data["fingerprint"] != fingerprint {
        return fail(5, "审批人密钥指纹不符");
    }
    Ok(Proof {
        digest: identify(e, &policy)?,
        expires: request.expires_at,
    })
}

/// Resuming revalidates an existing grant. It can neither mint one
/// nor approve an already dispatched plan.
pub(super) fn resume(
    events: &[Event],
    task: Option<&Task>,
    resource: bool,
    path: &Path,
) -> Result<()> {
    if required(events, task, resource)? {
        let t = task.ok_or_else(|| Fault(5, "当前策略要求有签批的任务".into()))?;
        verified(events, t, &Purpose::Dispatch, path)?;
    }
    Ok(())
}

pub(super) fn preflight(events: &[Event], t: &Task, path: &Path) -> Result<Option<Proof>> {
    if !required(events, Some(t), t.plan.resource.is_some())? || t.assigned(events).is_some() {
        return Ok(None);
    }
    verified(events, t, &Purpose::Dispatch, path).map(Some)
}

/// External schedulers can wait longer than the approval TTL. Verify the
/// detached signature outside the log lock, then compare the grant inside it.
pub(super) fn job_proof(events: &[Event], task: &Task, path: &Path) -> Result<Option<Proof>> {
    if required(events, Some(task), true)? {
        return verified(events, task, &Purpose::Dispatch, path).map(Some);
    }
    Ok(None)
}

pub(super) fn check_grant(
    events: &[Event],
    task: Option<&Task>,
    resource: bool,
    proof: Option<&Proof>,
) -> Result<()> {
    if !required(events, task, resource)? {
        return Ok(());
    }
    let (Some(task), Some(proof)) = (task, proof) else {
        return fail(5, "本站要求人工批准，请使用 task add 和 task dispatch");
    };
    let policy = policy(events)?;
    let e = grant(events, task, &Purpose::Dispatch)?;
    signers(&policy)?;
    if proof.expires <= Utc::now() || identify(e, &policy)? != proof.digest {
        return fail(5, "审批已过期或变动");
    }
    Ok(())
}

pub(super) fn admit(
    events: &[Event],
    task: Option<&Task>,
    resource: bool,
    proof: Option<&Proof>,
) -> Result<()> {
    if let Some(t) = task {
        if Task::get(events, &t.plan.id)? != *t || t.assigned(events).is_some() {
            return fail(5, "任务已派发或计划发生变化");
        }
    }
    check_grant(events, task, resource, proof)
}

/// Governance events remain live. Publication also needs the signed push
/// history of already compacted cards, in original sequence order.
fn history(log: &Log) -> Result<Vec<Event>> {
    Ok(log
        .page(0, usize::MAX, |e| {
            super::project::durable(e)
                || matches!(
                    e.kind.as_str(),
                    "task_created"
                        | "approved"
                        | "evidence_attested"
                        | "ack"
                        | "archived"
                        | "approval_revoked"
                        | "approval_policy"
                        | "dispatched"
                        | "returned"
                        | "accepted"
                        | "voided"
                        | "pushed"
                )
        })?
        .events)
}

pub(super) fn promote(
    log: &Path,
    n: u64,
    head: &str,
    repo: &Path,
    remote: &str,
) -> Result<Option<super::system::Readback>> {
    if !log.is_dir() {
        let paths = super::repo::markdown_avoid(log, n).map_err(|s| Fault(5, s))?;
        super::frozen::check(Some(repo), head, &paths).map_err(|s| Fault(5, s))?;
        return Ok(None);
    }
    let events = history(&Log::at(log))?;
    let Some(sent) = events
        .iter()
        .find(|e| e.kind == "dispatched" && e.card == Some(n))
    else {
        return fail(5, "无法核对派单的审批范围，拒绝发布");
    };
    let paths = super::repo::frozen_paths(sent).map_err(|s| Fault(5, s))?;
    super::frozen::check(Some(repo), head, &paths).map_err(|s| Fault(5, s))?;
    let task = sent.data["task"]["id"]
        .as_str()
        .map(|id| Task::get(&events, id))
        .transpose()?;
    if let Some(t) = &task {
        // History includes archived cards, so do not splice in the floor a second time.
        let graph = Graph::read(&Log::at(log), &events, &Floor::default())?;
        graph.admit(t)?;
        if !graph.completed(&t.plan.id) || candidate(&events, t)?.2 != head {
            return fail(5, "任务、交付证据或前置任务已失效，禁止发布");
        }
    }
    if !required(&events, task.as_ref(), sent.data.get("resource").is_some())? {
        return Ok(None);
    }
    let task = task.ok_or_else(|| Fault(5, "本站发布需要审批任务".into()))?;
    let (op, address) = promotion(&events, &task, repo, remote)?;
    if !matches!(&op,Purpose::Promote{card,head:sha,..} if *card==n && sha==head) {
        return fail(5, "发布目标已经变化");
    }
    verified(&events, &task, &op, log)?;
    super::system::Readback::checked(repo, remote, &address).map(Some)
}

pub(crate) fn run(argv: &[String]) -> i32 {
    ops::cli(argv, |args: Args| {
        let path = args.log.ok_or_else(|| Fault(2, "需要 --log".into()))?;
        let log = Log::at(&path);
        match args.action {
            Action::Init {
                allowed_signers,
                require,
                scorer,
            } => {
                ops::gate()?;
                if scorer.as_deref().is_some_and(|name| !ops::valid_name(name)) {
                    return fail(2, "无效的独立判分人");
                }
                let bytes = ops::limited(&allowed_signers, 1024 * 1024)?;
                if bytes.is_empty() {
                    return fail(2, "签署人列表为空");
                }
                if let Some(name) = &scorer {
                    distinct_scorer(&bytes, name)?;
                }
                let project = ops::uuid()?;
                let signers_sha256 = ops::digest(&bytes);
                let written = ops::mutate(&log, |events, _| {
                    if pinned(events)?.is_some() {
                        return fail(5, "该日志已固定审批信任根，不能覆盖");
                    }
                    let policy = Policy {
                        project: project.clone(),
                        log: path.canonicalize()?,
                        allowed_signers: allowed_signers.canonicalize()?,
                        signers_sha256: signers_sha256.clone(),
                        require,
                        scorer: scorer.clone(),
                    };
                    signers(&policy)?;
                    Ok(vec![Draft {
                        kind: "approval_policy".into(),
                        actor: "外环(approval)".into(),
                        data: json!(policy),
                        ..Default::default()
                    }])
                })?;
                Ok(
                    json!({"seq":written[0].seq,"project":project,"signers_sha256":signers_sha256,"require":require}),
                )
            }
            Action::Challenge {
                id,
                principal,
                expires_at,
                promote,
                evidence,
                artifact,
                environment,
                repo,
                remote,
            } => {
                let events = history(&log)?;
                let policy = policy(&events)?;
                if path.canonicalize()? != policy.log {
                    return fail(5, "审批不属于当前日志目录");
                }
                let task = Task::get(&events, &id)?;
                let operation = if let Some(name) = evidence {
                    evidence::challenge(
                        &events,
                        &task,
                        &name,
                        environment.as_deref().unwrap_or(""),
                        artifact
                            .as_deref()
                            .ok_or_else(|| Fault(2, "须给 --artifact".into()))?,
                    )?
                } else {
                    match (promote, repo) {
                        (true, Some(ref dir)) => promotion(&events, &task, dir, &remote)?.0,
                        (false, None) => Purpose::Dispatch,
                        _ => return fail(2, "发布批准须提供 --promote 和 --repo"),
                    }
                };
                let request = Request {
                    namespace: NS.into(),
                    project: policy.project.clone(),
                    log: policy.log.clone(),
                    signers_sha256: policy.signers_sha256.clone(),
                    task: id.clone(),
                    task_seq: task.seq,
                    plan_sha256: task.digest.clone(),
                    epoch: epoch(&events, &id),
                    principal,
                    expires_at,
                    operation,
                };
                request.validate(&events, &policy, &task)?;
                Ok(serde_json::to_value(request)?)
            }
            Action::Record { request, signature } => {
                ops::gate()?;
                let bytes = ops::limited(&request, 16384)?;
                let req: Request = serde_json::from_slice(&bytes)?;
                if bytes != req.bytes()? {
                    return fail(5, "请求不是规范的原始审批字节");
                }
                let sig = String::from_utf8(ops::limited(&signature, 32768)?)
                    .map_err(|_| Fault(2, "签名格式无效".into()))?;
                let events = history(&log)?;
                let original = policy(&events)?;
                if path.canonicalize()? != original.log {
                    return fail(5, "审批不属于当前日志目录");
                }
                req.validate(&events, &original, &Task::get(&events, &req.task)?)?;
                let fingerprint = verify(&original, &req, &sig)?;
                let mut saved = None;
                let written = ops::mutate(&log, |live, _| {
                    let archived;
                    let live = if Task::get(live, &req.task)?.assigned(live).is_none()
                        && matches!(req.operation, Purpose::Promote { .. })
                    {
                        archived = history(&log)?;
                        &archived[..]
                    } else {
                        live
                    };
                    let policy = policy(live)?;
                    req.validate(live, &policy, &Task::get(live, &req.task)?)?;
                    signers(&policy)?;
                    if let Some(prior) = live.iter().find(|e| {
                        e.kind == req.operation.event()
                            && e.data["request"] == json!(req)
                            && e.data["signature"] == sig
                    }) {
                        saved = Some(prior.seq);
                        return Ok(vec![]);
                    }
                    Ok(vec![Draft {
                        kind: req.operation.event().into(),
                        actor: format!("签署人({})", req.principal),
                        data: json!({"request":req,"signature":sig,"fingerprint":fingerprint}),
                        ..Default::default()
                    }])
                })?;
                let mut result = json!({"event":req.operation.event(), "fingerprint":fingerprint,
                    "seq":written.first().map(|e|e.seq).or(saved)});
                let field = if matches!(req.operation, Purpose::Evidence { .. }) {
                    "attested"
                } else {
                    "approved"
                };
                result[field] = true.into();
                Ok(result)
            }
            Action::Revoke { id, reason } => {
                if reason.trim().is_empty() || reason.len() > 2048 {
                    return fail(2, "撤销需说明理由");
                }
                let written = ops::mutate(&log, |live, _| {
                    Task::get(live, &id)?;
                    Ok(vec![Draft {
                        kind: "approval_revoked".into(),
                        actor: "外环(approval)".into(),
                        data: json!({"task":id,"reason":reason}),
                        ..Default::default()
                    }])
                })?;
                Ok(json!({"revoked":id,"seq":written[0].seq}))
            }
        }
    })
}
