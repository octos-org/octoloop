//! Exact-session recovery. The CLI can only launch a typed role. Rebuild
//! argv from current policy after matching a private locator to the hub.
mod authority;
mod local;
mod osc7577;
pub(crate) mod worker;
use osc7577::Report;
pub(crate) use osc7577::capture;

use super::{
    client, dashboard, execution,
    ops::{self, Fault, Result, fail},
    outer, subscriptions,
};
pub(super) use authority::remote;
use authority::{Attempt, Binding, Context, Request, Scope};
use clap::{Parser, Subcommand, ValueEnum};
use local::{Agent, Directory, Loaded};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, atomic::AtomicBool};

#[derive(Serialize, Deserialize, Clone, Copy, ValueEnum, PartialEq)]
#[serde(rename_all = "kebab-case")]
enum Role {
    OuterDuty,
    UnitHost,
    InnerAgent,
    WatchServe,
    Dashboard,
}

impl Role {
    fn unit(self) -> bool {
        matches!(self, Self::UnitHost | Self::InnerAgent)
    }
    fn agent(self) -> bool {
        self.unit() || self == Self::OuterDuty
    }
}

#[derive(Serialize, Deserialize, Clone, Copy, ValueEnum, PartialEq)]
#[serde(rename_all = "lowercase")]
enum Provider {
    Codex,
    Claude,
    #[serde(rename = "octos-kimi")]
    #[value(name = "octos-kimi", alias = "octos-moonshot")]
    OctosKimi,
    #[serde(rename = "octos-deepseek")]
    OctosDeepseek,
}
impl Provider {
    fn name(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::OctosKimi => "octos-kimi",
            Self::OctosDeepseek => "octos-deepseek",
        }
    }
    fn family(self) -> Option<&'static str> {
        match self {
            Self::OctosKimi => Some("moonshot"),
            Self::OctosDeepseek => Some("deepseek"),
            _ => None,
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "site", rename_all = "lowercase", deny_unknown_fields)]
enum Endpoint {
    Hub { log: Directory },
    Unit { link_sha256: String },
}

impl Endpoint {
    fn log(&self) -> Result<&Path> {
        match self {
            Self::Hub { log } => {
                log.check()?;
                Ok(&log.path)
            }
            _ => fail(5, "该角色只能在 Hub 运行"),
        }
    }
    fn request(&self, req: Request) -> Result<Value> {
        match self {
            Self::Hub { .. } => authority::handle(self.log()?, None, req),
            Self::Unit { link_sha256 } => {
                client::session_rpc(link_sha256, req.command(), &serde_json::to_string(&req)?)
            }
        }
    }
    fn owner(&self) -> Result<Option<String>> {
        match self {
            Self::Hub { .. } => Ok(None),
            Self::Unit { link_sha256 } => {
                let (unit, digest) = client::session_target()?;
                if digest != *link_sha256 {
                    return fail(5, "单元绑定已变化");
                }
                Ok(Some(unit))
            }
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Stub {
    version: u32,
    id: String,
    cwd: Directory,
    endpoint: Endpoint,
    context: Context,
    local_policy_sha256: String,
    agent: Option<Agent>,
    ticket_hashes: BTreeMap<String, String>,
    port: Option<u16>,
    require_auth: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    rex: bool,
}

#[derive(Parser)]
#[command(
    bin_name = "octoloop session",
    about = "登记和撤销精确恢复会话。单元沿用本机 unit.conf，不挂载 Hub 日志"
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
    /// 登记现存会话或可持久化服务，不启动子进程
    Register(Register),
    /// 只查 Hub 绑定和撤销事件
    List,
    /// 本机封存并通知 Hub，或由 Hub 操作者指定日志直接撤销
    Revoke { id: String },
}

#[derive(clap::Args)]
struct Register {
    #[arg(long, value_enum)]
    role: Role,
    #[arg(long, value_enum)]
    agent: Option<Provider>,
    #[arg(long)]
    session_id: Option<String>,
    #[arg(long)]
    transcript: Option<PathBuf>,
    #[arg(long, requires = "attempt_seq")]
    card: Option<u64>,
    #[arg(long, requires = "card")]
    attempt_seq: Option<u64>,
    /// 允许在原 Git 分支上恢复到登记提交的后代，默认要求 HEAD 完全相同
    #[arg(long, requires = "agent")]
    allow_fast_forward: bool,
    /// 额外核对本机 GO_ONCE 账本中的授权 ID，可重复
    #[arg(long = "ticket")]
    tickets: Vec<String>,
    #[arg(long)]
    port: Option<u16>,
    #[arg(long)]
    require_auth: bool,
    /// 在 Agent 接管前台前或服务就绪时向支持 OSC 7577 的终端登记 UUID
    #[arg(long, alias = "program-resume")]
    rex: bool,
}

#[derive(Parser)]
#[command(
    bin_name = "octoloop resume",
    about = "仅按已登记的 UUID 恢复，禁止自由命令和模糊续接"
)]
struct Resume {
    id: String,
    /// 只读核对，不取主审权、不登记终端、不启动服务或 Agent
    #[arg(long)]
    check: bool,
    #[arg(long, requires = "check")]
    json: bool,
}

fn auth_required() -> Result<bool> {
    let Some(raw) = std::env::var_os("OLP_DASHBOARD_AUTH").filter(|s| !s.is_empty()) else {
        return Ok(false);
    };
    let text = raw
        .to_str()
        .ok_or_else(|| Fault(5, "Dashboard 凭据无效".into()))?;
    dashboard::validate_auth(text).map_err(|_| Fault(5, "Dashboard 凭据无效".into()))?;
    Ok(true)
}

fn thread(provider: Provider, id: &str) -> String {
    ops::digest(format!("{}/{id}", provider.name()).as_bytes())
}

impl Stub {
    fn role(&self) -> Role {
        self.context.scope.role
    }
    fn validate(&self) -> Result<()> {
        let owner = self.endpoint.owner()?;
        let scope = &self.context.scope;
        scope.validate(owner.as_deref())?;
        if self.role().unit() != owner.is_some()
            || scope.provider != self.agent.as_ref().map(|a| a.provider)
            || scope.thread_sha256
                != self
                    .agent
                    .as_ref()
                    .map(|a| thread(a.provider, &a.session_id))
            || self.local_policy_sha256 != authority::policy_hash()?
        {
            return fail(5, "角色、Agent 会话或本机策略发生变化");
        }
        if self.role() == Role::Dashboard {
            if self.port.is_none_or(|port| port < 1024) {
                return fail(2, "Dashboard 仅支持回环地址和非特权端口");
            }
            if !auth_required()? && self.require_auth {
                return fail(5, "缺少原有的 OLP_DASHBOARD_AUTH，拒绝匿名启动");
            }
        } else if self.port.is_some() || self.require_auth {
            return fail(2, "只有 Dashboard 接受端口和认证选项");
        }
        if self.role() == Role::WatchServe
            && !subscriptions::location(self.endpoint.log()?)
                .symlink_metadata()?
                .is_file()
        {
            return fail(5, "必须先创建持久订阅");
        }
        if !self.role().agent() && !self.ticket_hashes.is_empty() {
            return fail(2, "服务不能绑定执行授权");
        }
        if self
            .context
            .tickets
            .iter()
            .any(|id| !self.ticket_hashes.contains_key(id))
        {
            return fail(5, "缺少任务授权绑定");
        }
        if self.cwd != Directory::at(Path::new("."))? {
            return fail(5, "当前工作树与原会话不符");
        }
        Ok(())
    }

    fn info(&self) -> Value {
        json!({"id":self.id,"rex":self.rex,"role":self.role(),"provider":self.context.scope.provider,
            "allow_fast_forward": self.agent.as_ref().is_some_and(Agent::allows_fast_forward),
            "attempt":self.context.scope.attempt,"log_id":self.context.log_id})
    }
}

fn register(log: Option<PathBuf>, r: Register) -> Result<Value> {
    let cwd = Directory::at(Path::new("."))?;
    let (endpoint, attempt) = match (r.role.unit(), log, r.card, r.attempt_seq) {
        (true, None, Some(card), Some(attempt_seq)) => {
            let (unit, link_sha256) = client::session_target()?;
            (
                Endpoint::Unit { link_sha256 },
                Some(Attempt {
                    unit,
                    card,
                    attempt_seq,
                }),
            )
        }
        (false, Some(log), None, None) => (
            Endpoint::Hub {
                log: Directory::at(&log)?,
            },
            None,
        ),
        _ => {
            return fail(
                2,
                "Hub 角色须给 --log，单元角色须给 --card 与 --attempt-seq 且不得给 --log",
            );
        }
    };
    let agent = match (r.role.agent(), r.agent, r.session_id, r.transcript) {
        (true, Some(provider), Some(id), Some(path)) => {
            Some(Agent::capture(provider, &id, &path, &cwd.path, r.allow_fast_forward)?.0)
        }
        (false, None, None, None) => None,
        _ => {
            return fail(
                2,
                "Agent 角色必须给出 --agent、--session-id 和 --transcript，服务不得指定",
            );
        }
    };
    let scope = Scope {
        role: r.role,
        attempt,
        provider: r.agent,
        thread_sha256: agent.as_ref().map(|a| thread(a.provider, &a.session_id)),
    };
    scope.validate(endpoint.owner()?.as_deref())?;
    let context: Context = serde_json::from_value(endpoint.request(Request::Inspect {
        scope: scope.clone(),
    })?)?;
    if scope != context.scope {
        return fail(5, "Hub 响应与要登记的会话不符");
    }
    let mut ticket_hashes = BTreeMap::new();
    for id in context.tickets.iter().chain(&r.tickets) {
        ticket_hashes.insert(id.clone(), execution::resume_ticket(id, true)?);
    }
    let stub = Stub {
        version: 1,
        id: ops::uuid()?,
        cwd,
        endpoint,
        context,
        agent,
        ticket_hashes,
        local_policy_sha256: authority::policy_hash()?,
        port: if r.role == Role::Dashboard {
            Some(r.port.unwrap_or(dashboard::DEFAULT_PORT))
        } else {
            r.port
        },
        rex: r.rex,
        require_auth: r.require_auth || r.role == Role::Dashboard && auth_required()?,
    };
    stub.validate()?;
    let loaded = local::save(&stub)?;
    let binding = Binding {
        id: stub.id.clone(),
        stub_sha256: loaded.digest.clone(),
        context: stub.context.clone(),
    };
    match stub.endpoint.request(Request::Bind { binding }) {
        Ok(actual) if actual == json!(stub.context) => Ok(stub.info()),
        outcome => {
            // A lost response might follow a successful write. Fail closed
            // locally and retain the ID for explicit revocation on the hub.
            local::retire(&stub.id)?;
            let Fault(code, why) = outcome
                .err()
                .unwrap_or_else(|| Fault(5, "Hub 绑定响应不符".into()));
            fail(code, format!("{why}，本机已封存 {}，请核对 Hub", stub.id))
        }
    }
}

impl Loaded {
    fn check(&self) -> Result<()> {
        let s = &self.stub;
        local::live(&s.id)?;
        s.validate()?;
        let actual = s.endpoint.request(Request::Check {
            id: s.id.clone(),
            stub_sha256: self.digest.clone(),
        })?;
        if actual != json!(s.context) {
            return fail(5, "Hub 返回的日志、任务代次或策略与登记时不符");
        }
        for (id, hash) in &s.ticket_hashes {
            if execution::resume_ticket(id, false)? != *hash {
                return fail(5, "GO_ONCE 授权已变化，需人工核销");
            }
        }
        local::live(&s.id)?;
        Ok(())
    }
    fn close(&self) -> Result<Value> {
        local::retire(&self.stub.id)?;
        self.stub.endpoint.request(Request::Close {
            id: self.stub.id.clone(),
            stub_sha256: Some(self.digest.clone()),
        })
    }
}

fn reserve(s: &Stub) -> Result<()> {
    let err = |outer::Fail(code, why)| Fault(code, why);
    let state = outer::state_path(&s.cwd.path.to_string_lossy());
    let mut budget = outer::RestartBudget::claim(&state, false, 1800).map_err(err)?;
    if budget.attempts() >= 3 {
        return fail(5, "外环已达到 30 分钟内 3 次重启上限");
    }
    budget.reserve(&s.id).map_err(err)
}

fn launch_agent(session: &Loaded, agent: &Agent, check: bool) -> Result<i32> {
    let s = &session.stub;
    let outer = s.role() == Role::OuterDuty;
    if check {
        agent.command(&s.cwd.path)?;
        if outer && !local::vacant(&s.cwd.path)? {
            return fail(5, "主审权已被占用或不可核对");
        }
        return Ok(0);
    }
    if std::env::var_os("OLP_DUTY_LEASE").is_some_and(|v| !v.is_empty()) {
        return fail(5, "拒绝从持租约的进程内嵌套恢复 Agent");
    }
    let hold = if outer {
        Some(
            crate::cmd::outer_duty::acquire_lease(&s.cwd.path)
                .map_err(|e| Fault(5, format!("无法取得主审权 {e}")))?,
        )
    } else {
        None
    };
    let (command, tip) = agent.command(&s.cwd.path)?;
    if outer {
        reserve(s)?;
    }
    session.check()?;
    s.cwd.check()?;
    agent.confirm_checkout(&s.cwd.path, &tip)?;
    if agent.provider.family().is_some()
        && agent.command(&s.cwd.path)? != (command.clone(), tip.clone())
    {
        return fail(5, "Octos 会话或配置在对账期间变动");
    }
    // The agent's own foreground process group receives terminal Ctrl+C.
    // A SIGINT directed at the wrapper alone must not abandon the agent.
    signal_hook::flag::register(
        signal_hook::consts::SIGINT,
        Arc::new(AtomicBool::new(false)),
    )?;
    let mut report = Report::prepare(s.rex, &s.cwd.path, &s.id);
    // Register while we still own the foreground, before the provider
    // can write its first TUI frame or enable terminal job control.
    Report::started(&mut report);
    let mut child = crate::outer_duty::spawn_holder_child(&command).map_err(|e| {
        // No program started. Undo just this registration, leaving the
        // binding available for an explicit retry after repair.
        Report::clear(&mut report);
        Fault(4, format!("Agent 启动失败 {e}"))
    })?;
    if let Some(lock) = &hold {
        let _ = crate::outer_duty::write_metadata(
            &lock.lock_path,
            "octoloop resume",
            "outer-duty",
            Some(child.id()),
        );
    }
    let code = child.wait()?.code().unwrap_or(1);
    if code == 0 && Report::connected(&report) {
        session.close()?;
        Report::clear(&mut report);
    }
    Ok(code)
}

fn launch_service(session: &Loaded) -> Result<i32> {
    let s = &session.stub;
    let path = s.endpoint.log()?.to_string_lossy().into_owned();
    let mut deliberate = true;
    let mut report = Report::prepare(s.rex, &s.cwd.path, &s.id);
    let ready = || Report::started(&mut report);
    let code = match s.role() {
        Role::WatchServe => {
            let stop = Arc::new(AtomicBool::new(false));
            signal_hook::flag::register(signal_hook::consts::SIGINT, stop.clone())?;
            subscriptions::serve_registered(&[path], ready, || {
                stop.load(std::sync::atomic::Ordering::Relaxed)
            })
        }
        Role::Dashboard => dashboard::run_registered(
            &[
                "--log".into(),
                path,
                "--bind".into(),
                format!("127.0.0.1:{}", s.port.unwrap_or_default()),
            ],
            ready,
            &mut deliberate,
        ),
        _ => return fail(5, "服务角色不符"),
    };
    if code == 0 && deliberate && Report::connected(&report) {
        session.close()?;
        Report::clear(&mut report);
    }
    Ok(code)
}

pub(crate) fn run(argv: &[String]) -> i32 {
    ops::cli(argv, |a: Args| match a.action {
        Action::Register(r) => register(a.log, r),
        Action::List => authority::list(&a.log.ok_or_else(|| Fault(2, "需要 --log".into()))?),
        Action::Revoke { id } => match a.log {
            Some(log) => authority::handle(
                &log,
                None,
                Request::Close {
                    id,
                    stub_sha256: None,
                },
            ),
            None => local::read(&id, false)?.close(),
        },
    })
}

pub(crate) fn resume(argv: &[String]) -> i32 {
    ops::cli(argv, |args: Resume| {
        let session = local::read(&args.id, true)?;
        session.check()?;
        let s = &session.stub;
        let code = if let Some(agent) = s.agent.as_ref() {
            launch_agent(&session, agent, args.check)?
        } else if args.check {
            0
        } else {
            launch_service(&session)?
        };
        if args.check {
            let mut info = s.info();
            info["ready"] = json!(true);
            Ok(info)
        } else if code == 0 {
            Ok(Value::Null)
        } else {
            fail(code, "恢复的程序未正常结束，保留存根，禁止自动重放任务")
        }
    })
}
