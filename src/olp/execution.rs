//! An explicitly authorised, at-most-once local process. The ledger is a
//! trusted site directory. Nothing in this module acquires a device lock,
//! edits the evidence, invokes a shell implicitly, or retries an action.
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use chrono::{DateTime, Utc};
use fs2::FileExt;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::ops::{self, Fault, Result, fail};
use super::protect::{Authorization, Protection};
use super::{proc, watcher};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Plan {
    pub(super) version: u32,
    pub(super) id: String,
    pub(super) expires_at: DateTime<Utc>,
    cwd: PathBuf,
    program: PathBuf,
    pub(super) program_sha256: Option<String>,
    #[serde(default)]
    args: Vec<String>,
    pub(super) timeout_secs: u32,
    #[serde(default)]
    pass_env: Vec<String>,
    #[serde(default)]
    tools: BTreeMap<String, Tool>,
    pub(super) resource: Option<Authorization>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Tool {
    path: PathBuf,
    sha256: Option<String>,
}

#[derive(Serialize)]
struct Executable {
    path: PathBuf,
    sha256: String,
}

fn executable(path: &Path, expected: Option<&str>) -> Result<Executable> {
    if !path.is_absolute() {
        return fail(2, "执行文件必须使用绝对路径");
    }
    if !path.is_file() {
        return fail(5, format!("执行文件不存在 {}", path.display()));
    }
    let path = path.canonicalize()?;
    let mut file = File::open(&path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if file.metadata()?.permissions().mode() & 0o111 == 0 {
            return fail(5, format!("执行文件缺少执行权限 {}", path.display()));
        }
    }
    let mut h = Sha256::new();
    std::io::copy(&mut file, &mut h)?;
    let sha256 = format!("{:x}", h.finalize());
    if expected.is_some_and(|s| s != sha256) {
        return fail(5, format!("执行文件摘要不符 {}", path.display()));
    }
    Ok(Executable { path, sha256 })
}

fn env_name(name: &str) -> bool {
    name.len() <= 96
        && name.as_bytes().first().is_some_and(u8::is_ascii_uppercase)
        && name
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
}

struct Checked {
    spec: Plan,
    plan_sha256: String,
    binding: String,
    cwd: PathBuf,
    program: Executable,
    tools: BTreeMap<String, Executable>,
    env: BTreeMap<String, String>,
    protection: Protection,
}

impl Checked {
    /// The program, files and inherited values must still be the ones
    /// approved at issuance. Only hashes, never arguments or values, are
    /// persisted. Remote capabilities come from the v2 resource owner.
    fn inspect(plan: &Path, manifest: Option<&Path>) -> Result<Self> {
        if !plan.is_file() || plan.metadata()?.len() > 1024 * 1024 {
            return fail(2, "执行计划须为不超过 1 MiB 的普通文件");
        }
        let raw = fs::read(plan)?;
        let spec: Plan = serde_json::from_slice(&raw).map_err(|e| {
            Fault(
                2,
                format!("执行计划格式不符，第 {} 行第 {} 列", e.line(), e.column()),
            )
        })?;
        if spec.version != 1
            || !ops::valid_name(&spec.id)
            || !(1..=86400).contains(&spec.timeout_secs)
            || spec.args.iter().any(|v| v.contains('\0'))
            || !spec.cwd.is_absolute()
            || !spec.cwd.is_dir()
        {
            return fail(2, "计划版本、ID、绝对工作目录、参数或超时无效");
        }
        let cwd = spec.cwd.canonicalize()?;
        #[cfg(unix)]
        let identity = {
            use std::os::unix::fs::MetadataExt;
            let meta = cwd.metadata()?;
            (meta.dev(), meta.ino())
        };
        #[cfg(not(unix))]
        let identity = ();
        let program = executable(&spec.program, spec.program_sha256.as_deref())?;
        let mut env = BTreeMap::new();
        let mut names = BTreeSet::new();
        for k in &spec.pass_env {
            if !env_name(k)
                || !names.insert(k)
                || ["LD_", "DYLD_", "OLP_", "OSC7577_", "REX_", "HERDR_"]
                    .iter()
                    .any(|s| k.starts_with(s))
                || matches!(
                    k.as_str(),
                    "PATH"
                        | "PROGRAM_RESUME_TOKEN"
                        | "ENV"
                        | "BASH_ENV"
                        | "SHELLOPTS"
                        | "BASHOPTS"
                        | "CDPATH"
                        | "IFS"
                        | "PYTHONPATH"
                        | "NODE_OPTIONS"
                        | "RUBYOPT"
                        | "PERL5OPT"
                )
            {
                return fail(2, "环境变量名不合法、重复或影响程序加载");
            }
            let v = std::env::var(k)
                .ok()
                .filter(|s| !s.is_empty())
                .ok_or_else(|| Fault(5, format!("缺少必需环境变量 {k}")))?;
            env.insert(k.clone(), v);
        }
        let mut tools = BTreeMap::new();
        for (k, t) in &spec.tools {
            if !env_name(k) {
                return fail(2, "工具名须使用大写环境变量名");
            }
            tools.insert(k.clone(), executable(&t.path, t.sha256.as_deref())?);
        }
        let plan_sha256 = ops::digest(&raw);
        let deny = |message| Fault(5, message);
        let protection = Protection::load(manifest).map_err(deny)?;
        protection
            .authorize(spec.resource.as_ref(), &spec.id, &plan_sha256)
            .map_err(deny)?;
        // An extra file cannot supply a missing grant on behalf of the site.
        if manifest.is_some()
            && std::env::var_os("OLP_PROTECT_MANIFEST").is_some_and(|s| !s.is_empty())
        {
            Protection::load(None)
                .map_err(deny)?
                .authorize(spec.resource.as_ref(), &spec.id, &plan_sha256)
                .map_err(deny)?;
        }
        if spec.expires_at <= Utc::now() {
            return fail(5, "授权计划已过期");
        }
        let binding = ops::digest(&serde_json::to_vec(&(
            &plan_sha256,
            &cwd,
            identity,
            &program,
            &tools,
            &env,
            protection.evidence_digest().map_err(deny)?,
        ))?);
        Ok(Self {
            spec,
            plan_sha256,
            binding,
            cwd,
            program,
            tools,
            env,
            protection,
        })
    }

    fn command(&self) -> Command {
        let mut cmd = Command::new(&self.program.path);
        cmd.current_dir(&self.cwd)
            .args(&self.spec.args)
            .env_clear()
            .envs(&self.env);
        // Never fall back to the caller's PATH or to a device-side awk.
        #[cfg(unix)]
        cmd.env("PATH", "/dev/null");
        for (name, tool) in &self.tools {
            cmd.env(format!("OLP_TOOL_{name}"), &tool.path);
        }
        cmd
    }

    fn report(&self) -> Value {
        json!({"id":self.spec.id,"plan_sha256":self.plan_sha256,"program_sha256":self.program.sha256,
          "expires_at":self.spec.expires_at,"pass_env":self.spec.pass_env,"tools":self.tools,
          "resource":self.spec.resource.as_ref().map(|r|&r.id),"executed":false})
    }
}

#[derive(clap::Parser)]
#[command(
    bin_name = "octoloop exec",
    about = "按计划核验、签发或消费一次性授权。计划必须使用绝对程序路径和工作目录。"
)]
struct Request {
    plan: PathBuf,
    #[arg(long)]
    ledger: Option<PathBuf>,
    #[arg(long)]
    protect_manifest: Option<PathBuf>,
    #[arg(long)]
    json: bool,
}

#[derive(clap::Parser)]
#[command(
    bin_name = "octoloop exec",
    about = "查看或撤销未使用的授权，须使用签发时的账本"
)]
struct Identifier {
    id: String,
    #[arg(long)]
    ledger: Option<PathBuf>,
    #[arg(long)]
    json: bool,
}

#[derive(Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Ticket {
    id: String,
    ledger: PathBuf,
    issued_at: DateTime<Utc>,
    expires_at: DateTime<Utc>,
    plan_sha256: String,
    binding: String,
}

#[derive(Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Receipt {
    ticket_sha256: String,
    at: DateTime<Utc>,
    revoked: bool,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Completion {
    receipt_sha256: String,
    at: DateTime<Utc>,
    state: String,
    exit_code: Option<i32>,
    truncated: bool,
}

fn sha(data: &impl Serialize) -> Result<String> {
    Ok(ops::digest(&serde_json::to_vec(data)?))
}

fn ledger(arg: Option<&Path>, create: bool) -> Result<PathBuf> {
    let configured = std::env::var_os("OLP_EXEC_LEDGER")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);
    let path = configured
        .as_deref()
        .or(arg)
        .ok_or_else(|| Fault(2, "需要 --ledger 或 OLP_EXEC_LEDGER".into()))?;
    let absolute = std::path::absolute(path)?;
    if let (Some(_), Some(other)) = (configured.as_ref(), arg) {
        if absolute != std::path::absolute(other)?
            && !matches!((absolute.canonicalize(),other.canonicalize()),(Ok(a),Ok(b)) if a==b)
        {
            return fail(5, "不能改用其他授权账本");
        }
    }
    if create {
        ops::private_dir(&absolute)?;
    }
    if !absolute.symlink_metadata()?.is_dir() {
        return fail(5, "账本必须是实际目录");
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if absolute.metadata()?.permissions().mode() & 0o022 != 0 {
            return fail(5, "账本不允许组或其他用户写入");
        }
    }
    Ok(absolute.canonicalize()?)
}

fn issued(root: &Path, id: &str) -> Result<(PathBuf, Ticket)> {
    if !ops::valid_name(id) {
        return fail(2, "无效授权 ID");
    }
    let dir = root.join(id);
    if !dir.symlink_metadata()?.is_dir() {
        return fail(4, "授权目录类型错误");
    }
    let ticket: Ticket = ops::read(&dir.join("issued.json"))?
        .ok_or_else(|| Fault(4, "签发记录缺失，禁止执行".into()))?;
    if ticket.id != id || ticket.ledger != root || ticket.issued_at >= ticket.expires_at {
        return fail(5, "签发记录与账本或 ID 不符");
    }
    Ok((dir, ticket))
}

pub fn check(argv: &[String]) -> i32 {
    ops::cli(argv, |a: Request| {
        Ok(Checked::inspect(&a.plan, a.protect_manifest.as_deref())?.report())
    })
}

pub fn issue(argv: &[String]) -> i32 {
    ops::cli(argv, |a: Request| {
        ops::gate()?;
        let manifest = a.protect_manifest.as_deref();
        let validated = Checked::inspect(&a.plan, manifest)?;
        let root = ledger(a.ledger.as_deref(), true)?;
        validated
            .protection
            .check_ledger(validated.spec.resource.as_ref(), &root)?;
        let dir = root.join(&validated.spec.id);
        let ticket = Ticket {
            id: validated.spec.id.clone(),
            ledger: root.clone(),
            issued_at: Utc::now(),
            expires_at: validated.spec.expires_at,
            plan_sha256: validated.plan_sha256.clone(),
            binding: validated.binding.clone(),
        };
        validated
            .protection
            .recheck(manifest)
            .map_err(|s| Fault(5, s))?;
        ops::gate()?;
        let mut mkdir = fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            mkdir.mode(0o700);
        }
        mkdir.create(&dir).map_err(|e| {
            if e.kind() == std::io::ErrorKind::AlreadyExists {
                Fault(5, "授权 ID 已分配，拒绝重复签发".into())
            } else {
                e.into()
            }
        })?;
        super::log::sync_dir(&root)?;
        ops::exclusive(&dir.join("issued.json"), &ticket)?;
        let mut report = validated.report();
        report["state"] = json!("PENDING");
        Ok(report)
    })
}

/// All paths to a child process go through this function. The OS lock
/// distinguishes a live owner from a worker which died after consumption.
fn consume(dir: &Path, ticket: &Ticket, revoked: bool) -> Result<(File, Receipt)> {
    let (guard, _) = watcher::claim_path(&dir.join("attempt")).map_err(|e| {
        if e.kind() == std::io::ErrorKind::WouldBlock {
            Fault(5, "授权正在消费".into())
        } else {
            e.into()
        }
    })?;
    let (_, current) = issued(&ticket.ledger, &ticket.id)?;
    if &current != ticket {
        return fail(5, "签发记录已变化");
    }
    for file in ["consumed.json", "result.json"] {
        match dir.join(file).symlink_metadata() {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
            Ok(_) => return fail(5, "已消费、已撤销或记录不完整，禁止重放"),
        }
    }
    ops::gate()?;
    let receipt = Receipt {
        ticket_sha256: sha(ticket)?,
        at: Utc::now(),
        revoked,
    };
    ops::exclusive(&dir.join("consumed.json"), &receipt)?;
    Ok((guard, receipt))
}

fn same_ticket(ticket: &Ticket, checked: &Checked) -> Result<()> {
    if ticket.binding != checked.binding
        || ticket.plan_sha256 != checked.plan_sha256
        || ticket.expires_at != checked.spec.expires_at
        || ticket.id != checked.spec.id
        || ticket.expires_at <= Utc::now()
    {
        return fail(5, "授权过期，或计划、工具、目录、证据、环境已变化");
    }
    Ok(())
}

fn pre_spawn(dir: &Path, ticket: &Ticket, receipt: &Receipt, request: &Request) -> Result<Checked> {
    let manifest = request.protect_manifest.as_deref();
    let checked = Checked::inspect(&request.plan, manifest)?;
    same_ticket(ticket, &checked)?;
    let (actual, issued) = issued(&ticket.ledger, &ticket.id)?;
    let spent: Option<Receipt> = ops::read(&dir.join("consumed.json"))?;
    if dir != actual
        || &issued != ticket
        || spent.as_ref() != Some(receipt)
        || receipt.revoked
        || sha(&issued)? != receipt.ticket_sha256
    {
        return fail(5, "消费凭据或签发记录不符");
    }
    checked
        .protection
        .recheck(manifest)
        .map_err(|s| Fault(5, s))?;
    ops::gate()?;
    if Utc::now() >= ticket.expires_at {
        return fail(5, "执行前授权已到期");
    }
    Ok(checked)
}

fn finish(
    dir: &Path,
    receipt: &Receipt,
    state: &str,
    exit_code: Option<i32>,
    truncated: bool,
) -> Result<()> {
    let result = Completion {
        receipt_sha256: sha(receipt)?,
        at: Utc::now(),
        state: state.into(),
        exit_code,
        truncated,
    };
    ops::exclusive(&dir.join("result.json"), &result).map_err(|_| {
        Fault(
            4,
            "授权已消费，结果记录写入失败，须人工核对，禁止重试".into(),
        )
    })
}

pub fn run(argv: &[String]) -> i32 {
    let mut action_code = 0;
    let rc = ops::cli(argv, |a: Request| {
        ops::gate()?;
        let checked = Checked::inspect(&a.plan, a.protect_manifest.as_deref())?;
        let root = ledger(a.ledger.as_deref(), false)?;
        checked
            .protection
            .check_ledger(checked.spec.resource.as_ref(), &root)?;
        let (dir, ticket) = issued(&root, &checked.spec.id)?;
        same_ticket(&ticket, &checked)?;
        let (_guard, receipt) = consume(&dir, &ticket, false)?;
        // Arm the lifetime guard before the final ticket and evidence checks.
        #[cfg(unix)]
        let group = match proc::guard::Group::start(&_guard) {
            Ok(group) => group,
            Err(e) => {
                finish(&dir, &receipt, "ABORTED_BEFORE_START", None, false)?;
                return fail(4, format!("已消费，无法启动执行守护进程: {e}"));
            }
        };
        let ready = match pre_spawn(&dir, &ticket, &receipt, &a) {
            Ok(plan) => plan,
            Err(Fault(rc, reason)) => {
                finish(&dir, &receipt, "ABORTED_BEFORE_START", None, false)?;
                return fail(rc, format!("已消费，启动前终止: {reason}"));
            }
        };
        let deadline = Duration::from_secs(ready.spec.timeout_secs.into());
        let (state, code, cut, rc) = match proc::run_with_group(
            ready.command(),
            None,
            deadline,
            proc::Options {
                max_output: Some(64 * 1024),
                isolate_group: false,
            },
            #[cfg(unix)]
            Some(group),
        ) {
            Err(proc::DetailedRunError::Spawn(_)) => ("SPAWN_FAILED", None, false, 4),
            Err(proc::DetailedRunError::Timeout { .. }) => ("TIMEOUT_UNKNOWN", None, true, 4),
            Ok(result) => match result.code {
                Some(0) => ("COMPLETED", Some(0), result.truncated, 0),
                Some(n) => ("FAILED", Some(n), result.truncated, 1),
                None => ("CRASHED", None, result.truncated, 4),
            },
        };
        finish(&dir, &receipt, state, code, cut)?;
        action_code = rc;
        Ok(
            json!({"id":ticket.id,"consumed":true,"state":state,"exit_code":code,"output_truncated":cut}),
        )
    });
    if rc == 0 { action_code } else { rc }
}

pub fn revoke(argv: &[String]) -> i32 {
    ops::cli(argv, |a: Identifier| {
        let (dir, ticket) = issued(&ledger(a.ledger.as_deref(), false)?, &a.id)?;
        let (_guard, _receipt) = consume(&dir, &ticket, true)?;
        Ok(json!({"id":a.id,"state":"REVOKED","consumed":true}))
    })
}

pub fn status(argv: &[String]) -> i32 {
    ops::cli(argv, |a: Identifier| {
        inspect_status(a.ledger.as_deref(), &a.id)
    })
}

pub(super) fn inspect_status(path: Option<&Path>, id: &str) -> Result<Value> {
    let (dir, ticket) = issued(&ledger(path, false)?, id)?;
    // A result is published after consumption and before releasing the lock.
    // Read in reverse order and recheck a missing result if the lock is free.
    let result_path = dir.join("result.json");
    let mut result: Option<Completion> = ops::read(&result_path)?;
    let spent: Option<Receipt> = ops::read(&dir.join("consumed.json"))?;
    let mut active = false;
    if result.is_none() && spent.as_ref().is_some_and(|r| !r.revoked) {
        let file = File::open(dir.join("attempt.lock"))?;
        match FileExt::try_lock_shared(&file) {
            Ok(()) => result = ops::read(&result_path)?,
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => active = true,
            Err(e) => return Err(e.into()),
        }
    }
    let state = match (&spent, &result) {
        (None, None) if ticket.expires_at <= Utc::now() => "EXPIRED",
        (None, None) => "PENDING",
        (None, Some(_)) => return fail(4, "结果存在但缺少消费记录，禁止重放"),
        (Some(r), _) if r.ticket_sha256 != sha(&ticket)? => {
            return fail(4, "消费记录与授权不符");
        }
        (Some(r), Some(out)) => {
            if r.revoked || out.receipt_sha256 != sha(r)? {
                return fail(4, "结果记录与消费凭据不符");
            }
            &out.state
        }
        (Some(r), None) if r.revoked => "REVOKED",
        (Some(_), None) if active => "IN_PROGRESS",
        (Some(_), None) => "INTERRUPTED_UNKNOWN",
    };
    Ok(
        json!({"id":id,"plan_sha256":ticket.plan_sha256,"issued_at":ticket.issued_at,
            "expires_at":ticket.expires_at,"consumed":spent.is_some(),"consumed_at":spent.as_ref().map(|r|r.at),
            "state":state,"result":result}),
    )
}

/// A locator stores only the digest of the immutable ticket, never the
/// capability itself. Pending tickets can be bound but cannot auto-resume.
pub(super) fn resume_ticket(id: &str, register: bool) -> Result<String> {
    let root = ledger(None, false)?;
    let (_, ticket) = issued(&root, id)?;
    let report = inspect_status(Some(&root), id)?;
    let state = report["state"].as_str().unwrap_or_default();
    let safe = match state {
        "PENDING" => register,
        "COMPLETED" => report["result"]["exit_code"] == 0,
        "REVOKED" => true,
        _ => false,
    };
    if !safe {
        return fail(
            5,
            format!("GO_ONCE {state}，停止恢复并要求人工核销，禁止重放"),
        );
    }
    sha(&ticket)
}
