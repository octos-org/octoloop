//! One restricted command per SSH credential. Local operator subcommands
//! are never selected by remote input. No role or subject on the wire.
use super::{Change, Decline, Registry, Role, Submission, ensure, input, report};
use crate::olp::{
    log::{Event, Floor, Log},
    ops::{self, Fault, Result, fail},
    proc,
    task::graph::Graph,
    unit,
};
use chrono::{DateTime, Utc};
use clap::{Parser, Subcommand};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{path::PathBuf, process::Command};

const WIRE: &str = "octoloop-request-v1";

#[derive(Parser)]
#[command(
    bin_name = "octoloop request",
    about = "项目申请。成员通过 send 和受限 SSH 提交 JSON。管理操作仅供可信 Hub。"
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
    /// 固定本日志的项目标识和随机作用域
    Init {
        #[arg(long)]
        project: String,
    },
    /// 授予成员或只读观察者权限。新授权需先撤销旧授权
    Grant {
        #[arg(long)]
        subject: String,
        #[arg(long, value_enum)]
        role: Role,
        #[arg(long)]
        expires_at: DateTime<Utc>,
    },
    /// 撤销指定授权代次，不能误撤后来的授权
    Revoke {
        #[arg(long)]
        subject: String,
        #[arg(long)]
        grant_seq: u64,
    },
    /// 仅限 Hub 管理员，列出申请、归属与作业进度
    Status {
        #[arg(long)]
        request_ref: Option<String>,
    },
    /// Hub 主审待办。只列引用和原因，标题和输入另行核对
    Inbox,
    /// 主审拒绝未立项的申请，固定原因码对该成员可见
    Decline {
        #[arg(long)]
        request_ref: String,
        #[arg(long, value_enum)]
        reason: Decline,
    },
    /// 返回成员接口的 JSON Schema
    Schema,
    /// 通过个人 SSH 别名读取同一快照的概览和本人申请。--html 输出本地静态页面
    Dashboard {
        #[arg(long)]
        hub: String,
        #[arg(long)]
        project: String,
        #[arg(long, default_value_t = 0)]
        after: u64,
        #[arg(long, conflicts_with = "json")]
        html: bool,
    },
    /// 从 stdin 读取一个 JSON 对象，通过独立 SSH 别名发送
    Send {
        #[arg(long)]
        hub: String,
    },
    /// SSH 强制命令。所有参数由管理员固定，载荷只能来自 stdin
    Serve {
        #[arg(long)]
        scope: String,
        #[arg(long)]
        subject: String,
        #[arg(long)]
        grant_seq: u64,
    },
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Wire {
    version: u8,
    project: String,
    command: Operation,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum Operation {
    Submit {
        request: Submission,
    },
    Get {
        request_id: String,
    },
    List {
        #[serde(default)]
        after: u64,
    },
    Cancel {
        request_id: String,
    },
    Result {
        request_id: String,
    },
    Summary {},
    Dashboard {
        #[serde(default)]
        after: u64,
    },
}

impl Wire {
    fn parse() -> Result<Self> {
        let wire: Self = input()?;
        if wire.version != 1 || !ops::valid_name(&wire.project) {
            return fail(2, "无效的协议版本或项目");
        }
        match &wire.command {
            Operation::Submit { request } => request.validate()?,
            Operation::Get { request_id }
            | Operation::Cancel { request_id }
            | Operation::Result { request_id }
                if !ops::valid_name(request_id) =>
            {
                return fail(2, "申请号无效");
            }
            _ => (),
        }
        Ok(wire)
    }
}

fn send(hub: &str, wire: &Wire) -> Result<Value> {
    if !unit::is_target(hub) {
        return fail(2, "需要有效的成员 SSH 目标");
    }
    let mut cmd = Command::new("ssh");
    cmd.args([
        "-T",
        "-o",
        "BatchMode=yes",
        "-o",
        "ClearAllForwardings=yes",
        "-o",
        "ForwardAgent=no",
        "-o",
        "ConnectTimeout=10",
        hub,
        WIRE,
    ]);
    let out = proc::run_with_cap(
        cmd,
        Some(&serde_json::to_vec(wire)?),
        proc::ssh_limit(),
        1024 * 1024,
    )
    .map_err(|_| Fault(75, "未收到确认，用相同申请号核对".into()))?;
    if out.truncated || matches!(out.code, None | Some(255)) {
        return fail(75, "响应不完整，用相同申请号核对");
    }
    let value: Value = serde_json::from_slice(&out.stdout)
        .map_err(|_| Fault(75, "无法核对响应，用相同申请号核对".into()))?;
    if out.code != Some(0) {
        return fail(
            out.code.unwrap_or(75),
            value["error"].as_str().unwrap_or("申请被拒绝"),
        );
    }
    ensure(
        value["project"] == wire.project && value["version"] == 1,
        "响应项目或版本不符",
    )?;
    Ok(value)
}

struct Access {
    scope: String,
    subject: String,
    grant_seq: u64,
}

impl Access {
    fn authorize(&self, p: &Registry, wire: &Wire) -> Result<()> {
        let summary = matches!(
            wire.command,
            Operation::Summary {} | Operation::Dashboard { .. }
        );
        let ok = p.scope == self.scope
            && p.name == wire.project
            && p.grants.get(&self.subject).is_some_and(|g| {
                g.seq == self.grant_seq
                    && !g.revoked
                    && g.expires_at > Utc::now()
                    && (g.role == Role::Member || summary)
            });
        ensure(ok, "当前身份、项目或授权代次不允许此操作")
    }

    fn reference<'a>(&self, p: &'a Registry, id: &str) -> Result<&'a str> {
        p.keys
            .get(&(self.subject.clone(), id.to_owned()))
            .filter(|r| p.requests[*r].grant_seq == self.grant_seq)
            .map(String::as_str)
            .ok_or_else(|| Fault(5, "找不到本人的申请".into()))
    }

    fn decide(
        &self,
        log: &Log,
        events: &[Event],
        floor: &Floor,
        wire: &Wire,
    ) -> Result<(Value, Option<Change>)> {
        let p = Registry::read(events)?;
        self.authorize(&p, wire)?;
        match &wire.command {
            Operation::Submit { request } => {
                let reference = request.reference(&p.scope, &self.subject)?;
                let change = if let Ok(old) = self.reference(&p, &request.request_id) {
                    ensure(old == reference, "该申请号已绑定其他内容")?;
                    None
                } else {
                    ensure(
                        !p.keys
                            .contains_key(&(self.subject.clone(), request.request_id.clone())),
                        "申请号已保留，请使用新编号",
                    )?;
                    Some(Change::Submitted {
                        subject: self.subject.clone(),
                        grant_seq: self.grant_seq,
                        request_ref: reference.clone(),
                        request: request.clone(),
                    })
                };
                Ok((
                    json!({"request_ref":reference,"created":change.is_some()}),
                    change,
                ))
            }
            Operation::Cancel { request_id } => {
                let reference = self.reference(&p, request_id)?;
                let entry = p.entry(reference)?;
                ensure(entry.declined.is_none(), "申请已经被拒绝")?;
                let change = if entry.cancelled.is_some() {
                    None
                } else {
                    if let Some(task) = &entry.task {
                        let g = Graph::read(log, events, floor)?;
                        ensure(
                            g.assignments
                                .get(task)
                                .is_none_or(|(_, s)| s.decision_seq.is_none()),
                            "任务已裁决，无法撤回",
                        )?;
                    }
                    Some(Change::CancelRequested {
                        subject: self.subject.clone(),
                        grant_seq: self.grant_seq,
                        request_ref: reference.to_owned(),
                    })
                };
                Ok((
                    json!({"request_ref":reference,"cancel_requested":true,"changed":change.is_some()}),
                    change,
                ))
            }
            _ => fail(2, "只读命令不能写入"),
        }
    }

    fn serve(self, log: &Log) -> Result<Value> {
        ensure(
            std::env::var("SSH_ORIGINAL_COMMAND").as_deref() == Ok(WIRE),
            "仅接受固定的 octoloop-request-v1 命令",
        )?;
        let wire = Wire::parse()?;
        let value = if matches!(
            wire.command,
            Operation::Submit { .. } | Operation::Cancel { .. }
        ) {
            let mut value = Value::Null;
            ops::mutate(log, |events, floor| {
                let (result, change) = self.decide(log, events, floor, &wire)?;
                value = result;
                change.iter().map(Change::draft).collect()
            })?;
            value
        } else {
            let (events, floor, _) = log.snapshot()?;
            let registry = Registry::read(&events)?;
            self.authorize(&registry, &wire)?;
            let graph = Graph::read(log, &events, &floor)?;
            let p = &graph.project;
            match &wire.command {
                Operation::Get { request_id } | Operation::Result { request_id } => {
                    let reference = self.reference(p, request_id)?;
                    report::personal(
                        &graph,
                        reference,
                        matches!(wire.command, Operation::Result { .. }),
                    )?
                }
                Operation::List { after } => report::page(&graph, &self.subject, *after)?,
                Operation::Summary {} | Operation::Dashboard { .. } => {
                    let owner = (p.grants[&self.subject].role == Role::Member)
                        .then_some(self.subject.as_str());
                    let summary = report::summary(&graph, owner);
                    if let Operation::Dashboard { after } = wire.command {
                        let mut view = json!({"role":p.grants[&self.subject].role,"summary":summary,
                            "as_of":Utc::now().to_rfc3339()});
                        if let Some(member) = owner {
                            view["page"] = report::page(&graph, member, after)?;
                        }
                        view
                    } else {
                        summary
                    }
                }
                _ => unreachable!(),
            }
        };
        Ok(json!({"version":1,"project":wire.project,"data":value}))
    }
}

pub(crate) fn run(argv: &[String]) -> i32 {
    ops::cli(argv, |args: Args| {
        if let Action::Schema = args.action {
            return Ok(super::schema::request(WIRE));
        }
        if let Action::Send { hub } = args.action {
            return send(&hub, &Wire::parse()?);
        }
        if let Action::Dashboard {
            hub,
            project,
            after,
            html,
        } = args.action
        {
            if !ops::valid_name(&project) {
                return fail(2, "无效的项目标识");
            }
            let value = send(
                &hub,
                &Wire {
                    version: 1,
                    project,
                    command: Operation::Dashboard { after },
                },
            )?;
            if html {
                println!("{}", super::dashboard::render(&value)?);
                return Ok(Value::Null);
            }
            return Ok(value);
        }
        let path = args.log.ok_or_else(|| Fault(2, "需要 --log".into()))?;
        let log = Log::at(&path);
        if let Action::Serve {
            scope,
            subject,
            grant_seq,
        } = args.action
        {
            return Access {
                scope,
                subject,
                grant_seq,
            }
            .serve(&log)
            .map_err(|e| match e.0 {
                4 => Fault(4, "项目记录无法核对".into()),
                _ => e,
            });
        }
        if let Action::Status { request_ref } = args.action {
            let (events, floor, head) = log.snapshot()?;
            let g = Graph::read(&log, &events, &floor)?;
            return report::admin(&g, request_ref.as_deref(), head);
        }
        if let Action::Inbox = args.action {
            let (events, floor, head) = log.snapshot()?;
            let g = Graph::read(&log, &events, &floor)?;
            return Ok(g.project.inbox(&g, head));
        }
        let mut response = Value::Null;
        let rows = ops::mutate(&log, |events, _| {
            let p = Registry::read(events)?;
            let change = match args.action {
                Action::Init { project } => {
                    ensure(ops::valid_name(&project), "无效的项目标识")?;
                    if !p.scope.is_empty() {
                        ensure(p.name == project, "本日志已绑定另一项目")?;
                        response = json!({"project":p.name,"scope":p.scope});
                        return Ok(vec![]);
                    }
                    let scope = ops::uuid()?;
                    response = json!({"project":project,"scope":scope});
                    Change::Opened { project, scope }
                }
                Action::Grant {
                    subject,
                    role,
                    expires_at,
                } => {
                    ensure(
                        !p.scope.is_empty() && ops::valid_name(&subject) && expires_at > Utc::now(),
                        "需要已初始化的项目、有效身份和未来截止时间",
                    )?;
                    response = json!({"project":p.name,"scope":p.scope,"subject":subject,"role":role,"expires_at":expires_at});
                    if let Some(g) = p.grants.get(&subject).filter(|g| !g.revoked) {
                        ensure(
                            g.expires_at == expires_at && g.role == role,
                            "请先撤销原授权",
                        )?;
                        response["grant_seq"] = g.seq.into();
                        return Ok(vec![]);
                    }
                    Change::Granted {
                        subject,
                        role,
                        expires_at,
                    }
                }
                Action::Revoke { subject, grant_seq } => {
                    let g = p
                        .grants
                        .get(&subject)
                        .filter(|g| g.seq == grant_seq)
                        .ok_or_else(|| Fault(5, "没有该授权代次".into()))?;
                    response = json!({"subject":subject,"grant_seq":grant_seq,"revoked":true});
                    if g.revoked {
                        return Ok(vec![]);
                    }
                    Change::Revoked { subject, grant_seq }
                }
                Action::Decline {
                    request_ref,
                    reason,
                } => {
                    let e = p.entry(&request_ref)?;
                    response = json!({"request_ref":request_ref,"reason":reason});
                    if let Some(previous) = e.declined {
                        ensure(previous == reason, "申请已有其他拒绝原因")?;
                        return Ok(vec![]);
                    }
                    ensure(
                        e.task.is_none() && p.active(e),
                        "只能拒绝尚未处理的有效申请",
                    )?;
                    Change::Declined {
                        request_ref,
                        reason,
                    }
                }
                _ => unreachable!(),
            };
            Ok(vec![change.draft()?])
        })?;
        if response["role"].is_string() && !rows.is_empty() {
            response["grant_seq"] = rows[0].seq.into();
        }
        response["changed"] = json!(!rows.is_empty());
        Ok(response)
    })
}
