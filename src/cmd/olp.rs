//! Native command registry for the standalone OctoLoop binary.
//! Catalog routes retain the legacy `octoscode olp` prefix for existing
//! consumers. See `docs/OLP_CLI.md` for the standalone spelling.

use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

/// Instructions, documentation and inert example sources. Policy manifests
/// are templates in the source tree so Cargo includes the complete examples.
const BUNDLE: &[(&str, &[u8])] = &[
    (
        "docs/OCTOLOOP_AGENTS.md",
        include_bytes!("../../docs/OCTOLOOP_AGENTS.md"),
    ),
    (
        "docs/OCTOLOOP_AGENTS.zh-CN.md",
        include_bytes!("../../docs/OCTOLOOP_AGENTS.zh-CN.md"),
    ),
    (
        "docs/OCTOLOOP_FEATURES.md",
        include_bytes!("../../docs/OCTOLOOP_FEATURES.md"),
    ),
    (
        "docs/OCTOLOOP_GUIDE.md",
        include_bytes!("../../docs/OCTOLOOP_GUIDE.md"),
    ),
    ("docs/OLP_CLI.md", include_bytes!("../../docs/OLP_CLI.md")),
    (
        "docs/OLP_GOVERNANCE.md",
        include_bytes!("../../docs/OLP_GOVERNANCE.md"),
    ),
    (
        "docs/OLP_SCHEDULING.md",
        include_bytes!("../../docs/OLP_SCHEDULING.md"),
    ),
    (
        "docs/OLP_PROJECTS.md",
        include_bytes!("../../docs/OLP_PROJECTS.md"),
    ),
    (
        "docs/OLP_SESSION.md",
        include_bytes!("../../docs/OLP_SESSION.md"),
    ),
    (
        "docs/OLP_HEADLESS.md",
        include_bytes!("../../docs/OLP_HEADLESS.md"),
    ),
    (
        "docs/OLP_RELIABILITY.md",
        include_bytes!("../../docs/OLP_RELIABILITY.md"),
    ),
    (
        "docs/OLP_CLUSTER.md",
        include_bytes!("../../docs/OLP_CLUSTER.md"),
    ),
    (
        "docs/OLP_INNER_AGENTS.md",
        include_bytes!("../../docs/OLP_INNER_AGENTS.md"),
    ),
    (
        "docs/OLP_KEEPALIVE.md",
        include_bytes!("../../docs/OLP_KEEPALIVE.md"),
    ),
    (
        "docs/OLP_LOCAL_GIT.md",
        include_bytes!("../../docs/OLP_LOCAL_GIT.md"),
    ),
    (
        "docs/OLP_LOCAL_PR.md",
        include_bytes!("../../docs/OLP_LOCAL_PR.md"),
    ),
    (
        "docs/OLP_OUTER_BOOT.md",
        include_bytes!("../../docs/OLP_OUTER_BOOT.md"),
    ),
    (
        "docs/OLP_QUICKSTART.en.md",
        include_bytes!("../../docs/OLP_QUICKSTART.en.md"),
    ),
    (
        "docs/OLP_QUICKSTART.md",
        include_bytes!("../../docs/OLP_QUICKSTART.md"),
    ),
    (
        "docs/OLP_REMOTE_BOARD.md",
        include_bytes!("../../docs/OLP_REMOTE_BOARD.md"),
    ),
    (
        "docs/OLP_REVIEW_EVIDENCE.md",
        include_bytes!("../../docs/OLP_REVIEW_EVIDENCE.md"),
    ),
    (
        "docs/OLP_POLICY.md",
        include_bytes!("../../docs/OLP_POLICY.md"),
    ),
    (
        "examples/stall-policy/Cargo.toml",
        include_bytes!("../../examples/stall-policy/Cargo.toml.in"),
    ),
    (
        "examples/stall-policy/Cargo.lock",
        include_bytes!("../../examples/stall-policy/Cargo.lock"),
    ),
    (
        "examples/stall-policy/src/main.rs",
        include_bytes!("../../examples/stall-policy/src/main.rs"),
    ),
    (
        "examples/dispatch-policy/Cargo.toml",
        include_bytes!("../../examples/dispatch-policy/Cargo.toml.in"),
    ),
    (
        "examples/dispatch-policy/Cargo.lock",
        include_bytes!("../../examples/dispatch-policy/Cargo.lock"),
    ),
    (
        "examples/dispatch-policy/src/main.rs",
        include_bytes!("../../examples/dispatch-policy/src/main.rs"),
    ),
    (
        "docs/OLP_FEDERATION.md",
        include_bytes!("../../docs/OLP_FEDERATION.md"),
    ),
    (
        "docs/OUTER_LOOP_PROTOCOL.md",
        include_bytes!("../../docs/OUTER_LOOP_PROTOCOL.md"),
    ),
    (
        "skills/octoloop/AGENTS.md",
        include_bytes!("../../skills/octoloop/AGENTS.md"),
    ),
];

/// What a command runs.
enum Target {
    /// A command that is already Rust: re-enter the dispatcher.
    Native(&'static str, &'static [&'static str]),
    /// A command written in Rust (`src/olp/`).
    Rust(fn(&[String]) -> i32),
}

struct Entry {
    group: &'static str,
    /// `None`: the next word is the script's own subcommand, passed through.
    action: Option<&'static str>,
    target: Target,
    help: &'static str,
}

/// The command surface (docs/OLP_CLI.md §2). Order is the listing order.
const COMMANDS: &[Entry] = &[
    Entry {
        group: "init",
        action: None,
        target: Target::Rust(crate::olp::init::init),
        help: "铺 OctoLoop 脚手架:olp init [目录]",
    },
    Entry {
        group: "skill",
        action: Some("install"),
        target: Target::Rust(|argv| crate::olp::init::skill_install_with(argv, bundle_dir)),
        help: "安装 OctoLoop 全局入口，--agents 供 Codex 和 agy 共享",
    },
    Entry {
        group: "doctor",
        action: None,
        target: Target::Rust(crate::olp::doctor::run),
        help: "检查钩子、保活任务、ssh 强制命令等处写下的命令还能不能用:olp doctor [--repo R] [--work W] [--json]",
    },
    Entry {
        group: "board",
        action: Some("append"),
        target: Target::Rust(crate::olp::append::board_append),
        help: "在锁内向黑板追加(分配 {N}、按键去重)",
    },
    Entry {
        group: "board",
        action: Some("inbox"),
        target: Target::Rust(crate::olp::inbox::run),
        help: "收件箱:等谁决定的卡;--units 看单元占用",
    },
    Entry {
        group: "board",
        action: Some("import"),
        target: Target::Rust(crate::olp::import::run),
        help: "将 Markdown 黑板导入空日志，支持 --verify-parity 和 --lossless --archive FILE",
    },
    Entry {
        group: "board",
        action: Some("archive"),
        target: Target::Rust(crate::olp::archive::run),
        help: "归档已结案卡和有明确边界的独立消息，支持 --keep-hours",
    },
    Entry {
        group: "watch",
        action: Some("list"),
        target: Target::Rust(crate::olp::watcher::list),
        help: "列出本机的监听实例，可按 --session 过滤",
    },
    Entry {
        group: "watch",
        action: Some("status"),
        target: Target::Rust(crate::olp::watcher::status),
        help: "按实例号查询监听",
    },
    Entry {
        group: "watch",
        action: Some("stop"),
        target: Target::Rust(crate::olp::watcher::stop),
        help: "请求指定的监听实例在本轮操作后退出",
    },
    Entry {
        group: "watch",
        action: Some("subscribe"),
        target: Target::Rust(crate::olp::subscriptions::subscribe),
        help: "从当前末尾注册有期限的订阅",
    },
    Entry {
        group: "watch",
        action: Some("serve"),
        target: Target::Rust(crate::olp::subscriptions::serve),
        help: "按项目集中监听，支持 --once、终态退出和超时",
    },
    Entry {
        group: "watch",
        action: Some("poll"),
        target: Target::Rust(crate::olp::subscriptions::poll),
        help: "读取待确认的订阅通知",
    },
    Entry {
        group: "watch",
        action: Some("ack"),
        target: Target::Rust(crate::olp::subscriptions::ack),
        help: "确认订阅通知序号",
    },
    Entry {
        group: "watch",
        action: Some("unsubscribe"),
        target: Target::Rust(crate::olp::subscriptions::unsubscribe),
        help: "注销已经清空的订阅",
    },
    Entry {
        group: "board",
        action: Some("watch"),
        target: Target::Rust(crate::olp::sentinel::run),
        help: "板面侦听哨",
    },
    Entry {
        group: "board",
        action: Some("summary"),
        target: Target::Rust(crate::olp::summary::run),
        help: "汇总进展,交给项目全景台",
    },
    Entry {
        group: "id",
        action: Some("alloc"),
        target: Target::Rust(crate::olp::append::id_alloc),
        help: "按自然键分配黑板以外的编号",
    },
    Entry {
        group: "card",
        action: Some("open"),
        target: Target::Rust(|argv| crate::olp::card::run("open", argv)),
        help: "事件日志:立一张卡,分配卡号(正文从 stdin):card open --log <目录> --title T [--unit U]",
    },
    Entry {
        group: "card",
        action: Some("ack"),
        target: Target::Rust(|argv| crate::olp::card::run("ack", argv)),
        help: "事件日志:内环回执 done / wontdo / blocked",
    },
    Entry {
        group: "card",
        action: Some("accept"),
        target: Target::Rust(|argv| crate::olp::card::run("accept", argv)),
        help: "事件日志:外环采认",
    },
    Entry {
        group: "card",
        action: Some("return"),
        target: Target::Rust(|argv| crate::olp::card::run("return", argv)),
        help: "事件日志:外环打回",
    },
    Entry {
        group: "card",
        action: Some("void"),
        target: Target::Rust(|argv| crate::olp::card::run("void", argv)),
        help: "事件日志:外环改判作废",
    },
    Entry {
        group: "card",
        action: Some("snooze"),
        target: Target::Rust(|argv| crate::olp::card::run("snooze", argv)),
        help: "事件日志:外环搁置到某一天",
    },
    Entry {
        group: "policy",
        action: Some("shadow"),
        target: Target::Rust(crate::olp::shadow::run),
        help: "离线对照候选策略，只报告建议与差异",
    },
    Entry {
        group: "board",
        action: Some("stall"),
        target: Target::Rust(crate::olp::stall::run),
        help: "按本轮进度逐卡提示在等谁，另报集群静默状态",
    },
    Entry {
        group: "log",
        action: Some("status"),
        target: Target::Rust(crate::olp::compact::status),
        help: "只读检查在用事件数、字节数、上次压缩和本机监听数",
    },
    Entry {
        group: "log",
        action: Some("compact"),
        target: Target::Rust(crate::olp::compact::run),
        help: "事件日志:把已了结的卡移入归档,日常命令只读还需要的部分",
    },
    Entry {
        group: "log",
        action: Some("note"),
        target: Target::Rust(crate::olp::append::log_note),
        help: "按键记录独立的日报或交接，正文从 stdin 读取",
    },
    Entry {
        group: "log",
        action: Some("tail"),
        target: Target::Rust(|argv| crate::olp::compact::query(argv, false)),
        help: "按序号分页读取事件，自动补读归档，校验读者游标",
    },
    Entry {
        group: "log",
        action: Some("lookup"),
        target: Target::Rust(|argv| crate::olp::compact::query(argv, true)),
        help: "按键、卡号或代次跨归档查找事件",
    },
    Entry {
        group: "log",
        action: Some("history"),
        target: Target::Rust(crate::olp::compact::history),
        help: "事件日志:输出完整历史(归档 + 在用)",
    },
    Entry {
        group: "log",
        action: Some("metrics"),
        target: Target::Rust(crate::olp::metrics::run),
        help: "事件日志:交付指标(每张卡多久、时间花在哪一段、打回多少;只读)",
    },
    Entry {
        group: "log",
        action: Some("symptoms"),
        target: Target::Rust(crate::olp::symptom::run),
        help: "事件日志:交付在哪里变差了(连续两个窗口比基线差),列出说明它的卡;--record 记进日志",
    },
    Entry {
        group: "tune",
        action: None,
        target: Target::Rust(crate::olp::tune::run),
        help: "随使用调整的阈值:list / set / revert / replay(换个值历史会怎样)/ auto(按症状试改,变差自动撤回)",
    },
    Entry {
        group: "relay",
        action: None,
        target: Target::Rust(crate::olp::relay::run),
        help: "下级集群的 hub:open 把上级的卡拆成本地卡 / status 看对应 / deliver 合成上级的分支并回执 / watch 值守 / init 建只跟上级 main 的仓库",
    },
    Entry {
        group: "board",
        action: Some("render"),
        target: Target::Rust(crate::olp::render::run),
        help: "事件日志:输出成 Markdown 黑板(只读视图)",
    },
    Entry {
        group: "board",
        action: Some("note"),
        target: Target::Rust(crate::olp::notes::run),
        help: "以有边界的独立消息向 Markdown 追加日报或交接",
    },
    Entry {
        group: "board",
        action: Some("recover"),
        target: Target::Rust(crate::olp::transaction::run),
        help: "检查或恢复 Markdown 归档事务（--check 只读，--restore 回退未决交换）",
    },
    Entry {
        group: "card",
        action: Some("dispatch"),
        target: Target::Rust(crate::olp::dispatch::run),
        help: "一步派卡(查健康、查复验方、查空闲、写入);--log 事件日志,--board Markdown 板",
    },
    Entry {
        group: "unit",
        action: None,
        target: Target::Rust(crate::olp::unit::run),
        help: "单元:register / set-state / set-worker / status / check / where / receive / heartbeat",
    },
    Entry {
        group: "remote",
        action: Some("ack"),
        target: Target::Rust(|argv| {
            if crate::olp::client::log_mode() {
                crate::olp::client::ack(argv)
            } else {
                let mut words = vec!["ack".to_string()];
                words.extend(argv.iter().cloned());
                crate::olp::mdremote::run(&words)
            }
        }),
        help: "单元回执 done / wontdo / blocked(hub 用事件日志时走新通道,否则写 Markdown 黑板)",
    },
    Entry {
        group: "remote",
        action: Some("mirror"),
        target: Target::Rust(|argv| {
            if crate::olp::client::log_mode() {
                crate::olp::client::mirror(argv)
            } else {
                let mut words = vec!["mirror".to_string()];
                words.extend(argv.iter().cloned());
                crate::olp::mdremote::run(&words)
            }
        }),
        help: "把 hub 上本单元的卡同步成本机的只读 Markdown",
    },
    Entry {
        group: "remote",
        action: Some("progress"),
        target: Target::Rust(crate::olp::client::progress),
        help: "事件日志:单元上报进度节点 claimed / review <轮次> / rework <轮次>",
    },
    Entry {
        group: "remote",
        action: Some("usage"),
        target: Target::Rust(crate::olp::client::usage),
        help: "事件日志:单元自报办一张卡的用量(token、费用、时长)",
    },
    Entry {
        group: "remote",
        action: Some("question"),
        target: Target::Rust(crate::olp::client::question),
        help: "事件日志:把内环的提问及其结局记进 hub 的日志(提问服务自动调用)",
    },
    Entry {
        group: "remote",
        action: Some("inbox"),
        target: Target::Rust(crate::olp::client::inbox),
        help: "事件日志收件箱，按 next 领取并保留 --attempt-seq",
    },
    Entry {
        group: "remote",
        action: Some("watch"),
        target: Target::Rust(crate::olp::client::watch),
        help: "事件日志:单元值守,有新派卡且 agent 空闲时往窗格发一句固定短句",
    },
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    Entry {
        group: "remote",
        action: Some("worker"),
        target: Target::Rust(crate::olp::session::worker::run),
        help: "无头 Octos 执行器，按派单轮次领卡、续接、复验和交付",
    },
    Entry {
        group: "remote",
        action: Some("serve-log"),
        target: Target::Rust(crate::olp::serve::run),
        help: "SSH 强制命令，限定单元身份的收件、进度、回执、会话与无头执行器对账",
    },
    Entry {
        group: "remote",
        action: None,
        target: Target::Rust(crate::olp::mdremote::run),
        help: "单元写 hub 的黑板:append / ack / flush / queue / mirror / serve",
    },
    Entry {
        group: "repo",
        action: Some("init"),
        target: Target::Rust(|argv| crate::olp::repo::run("init", argv)),
        help: "建或刷新 hub 的本地仓库与钩子",
    },
    Entry {
        group: "repo",
        action: Some("serve"),
        target: Target::Rust(|argv| crate::olp::repo::run("serve", argv)),
        help: "ssh 强制命令:单元推拉 hub 仓库",
    },
    Entry {
        group: "repo",
        action: Some("connect-local"),
        target: Target::Rust(|argv| crate::olp::repo::run("connect-local", argv)),
        help: "单机部署:把克隆的 hub 远程接到本机仓库",
    },
    Entry {
        group: "repo",
        action: Some("push"),
        target: Target::Rust(|argv| crate::olp::localpr::run("push", argv)),
        help: "复验通过后推送 task/N",
    },
    Entry {
        group: "repo",
        action: Some("status"),
        target: Target::Rust(|argv| crate::olp::localpr::run("status", argv)),
        help: "本地 PR 状态",
    },
    Entry {
        group: "repo",
        action: Some("promote"),
        target: Target::Rust(|argv| crate::olp::localpr::run("promote", argv)),
        help: "采认后推 GitHub",
    },
    Entry {
        group: "repo",
        action: Some("hook"),
        target: Target::Rust(|argv| crate::olp::repo::run("hook", argv)),
        help: "(由 git 调用)",
    },
    Entry {
        group: "repo",
        action: Some("local-pack"),
        target: Target::Rust(|argv| crate::olp::repo::run("local-pack", argv)),
        help: "(由 git 调用)",
    },
    Entry {
        group: "repo",
        action: Some("verify-merge"),
        target: Target::Rust(crate::olp::merge::run),
        help: "核对 GitHub PR 的目标分支、完整提交和合并结果，只发送 GET 查询",
    },
    Entry {
        group: "ask",
        action: Some("mcp"),
        target: Target::Native("olp-mcp-serve", &[]),
        help: "单元上的提问 MCP 服务(ask_outer / report_blocked)",
    },
    Entry {
        group: "ask",
        action: None,
        target: Target::Rust(crate::olp::answer::run),
        help: "提问:list / show / answer(hub),serve(单元)",
    },
    Entry {
        group: "guard",
        action: Some("watch"),
        target: Target::Native("olp-runtime-watch", &[]),
        help: "运行时守护(只观察)",
    },
    Entry {
        group: "guard",
        action: Some("forward"),
        target: Target::Rust(crate::olp::forward::run),
        help: "把守护的告警作为负哨送到 hub",
    },
    Entry {
        group: "keepalive",
        action: None,
        target: Target::Rust(crate::olp::keepalive::run),
        help: "保活:doctor / heartbeat / install / uninstall / list / render(macOS launchd,Linux systemd)",
    },
    Entry {
        group: "outer",
        action: None,
        target: Target::Rust(crate::olp::outer::run),
        help: "外环挂了自动拉起:supervise(检查一次,锁空着就在外环窗格里重新 hold)/ install(注册成常驻任务)",
    },
    Entry {
        group: "duty",
        action: None,
        target: Target::Native("outer-duty", &[]),
        help: "主审权锁:hold / check / lease",
    },
    Entry {
        group: "evo",
        action: Some("harvest"),
        target: Target::Rust(crate::olp::evoharvest::run),
        help: "采集摩擦信号成症状卡",
    },
    Entry {
        group: "evo",
        action: Some("retro"),
        target: Target::Rust(crate::olp::evoretro::run),
        help: "出 retro 简报",
    },
    Entry {
        group: "evo",
        action: Some("metrics"),
        target: Target::Rust(crate::olp::evometrics::run),
        help: "窗口化诊断",
    },
    Entry {
        group: "evo",
        action: Some("index"),
        target: Target::Rust(crate::olp::evo::index),
        help: "生成 FLAW 索引",
    },
    Entry {
        group: "evo",
        action: Some("skeleton"),
        target: Target::Rust(crate::olp::evo::skeleton),
        help: "从 FLAW 记录出契约骨架",
    },
    Entry {
        group: "review",
        action: Some("cargo"),
        target: Target::Rust(crate::olp::reviewcargo::run_cli),
        help: "互审:cargo 测试执行适配",
    },
    Entry {
        group: "review",
        action: Some("monitor"),
        target: Target::Rust(crate::olp::reviewmonitor::run_cli),
        help: "互审:只读进度视图",
    },
    Entry {
        group: "dashboard",
        action: None,
        target: Target::Rust(crate::olp::dashboard::run),
        help: "只读全景监控台(HTTP/1.1 + SSE):卡、单元、事件流与交付指标",
    },
    Entry {
        group: "review",
        action: None,
        target: Target::Rust(crate::olp::reviewevidence::run_cli),
        help: "行为证据互审:init / freeze / challenge / cross / status / classify",
    },
    Entry {
        group: "exec",
        action: Some("check"),
        target: Target::Rust(crate::olp::execution::check),
        help: "检查计划、工具、环境和资源证据，不执行",
    },
    Entry {
        group: "exec",
        action: Some("issue"),
        target: Target::Rust(crate::olp::execution::issue),
        help: "签发绑定执行计划的一次性授权",
    },
    Entry {
        group: "exec",
        action: Some("run"),
        target: Target::Rust(crate::olp::execution::run),
        help: "先持久化消费记录，再按计划运行一次",
    },
    Entry {
        group: "exec",
        action: Some("status"),
        target: Target::Rust(crate::olp::execution::status),
        help: "只读查询授权和执行结果",
    },
    Entry {
        group: "exec",
        action: Some("revoke"),
        target: Target::Rust(crate::olp::execution::revoke),
        help: "撤销尚未使用的本地授权",
    },
    #[cfg(unix)]
    Entry {
        group: "resource",
        action: Some("handoff"),
        target: Target::Rust(crate::olp::protect::handoff::run),
        help: "站点专用的独占资源交接与双观察释放",
    },
    Entry {
        group: "resource",
        action: Some("status"),
        target: Target::Rust(crate::olp::protect::status),
        help: "读取资源清单，检查托管代次和释放证据",
    },
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    Entry {
        group: "session",
        action: None,
        target: Target::Rust(crate::olp::session::run),
        help: "绑定、核对或撤销精确恢复会话",
    },
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    Entry {
        group: "resume",
        action: None,
        target: Target::Rust(crate::olp::session::resume),
        help: "按 UUID 对账并续接已登记的会话",
    },
    Entry {
        group: "request",
        action: None,
        target: Target::Rust(crate::olp::project::request::run),
        help: "项目成员申请、撤权、受限 SSH 收件与分权查询",
    },
    Entry {
        group: "job",
        action: None,
        target: Target::Rust(crate::olp::project::job::run),
        help: "登记外部调度意图、核对作业实例与清场回执",
    },
    Entry {
        group: "task",
        action: None,
        target: Target::Rust(crate::olp::task::run),
        help: "登记、派发和核对事件日志中的任务",
    },
    Entry {
        group: "approval",
        action: None,
        target: Target::Rust(crate::olp::approval::run),
        help: "在 Hub 上生成、验签和撤销人工审批",
    },
    Entry {
        group: "reader",
        action: None,
        target: Target::Rust(crate::olp::reader::run),
        help: "管理多读者进度和换代回执，register / status / tail / ack / pause / resume / unregister",
    },
];

/// Where a command is meant to run.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum RunsOn {
    Hub,
    Unit,
    Any,
    /// Called by git or by an ssh forced command, never typed.
    Internal,
}

/// What an agent needs to know before it tries a command. `None` on
/// `writes` / `needs_lease` means "not recorded here": the answer depends
/// on a subcommand or has not been established yet, and the command's own
/// `--help` is the place to look. Never guess `false`.
struct Meta {
    runs_on: RunsOn,
    writes: Option<bool>,
    needs_lease: Option<bool>,
}

const fn meta_of(runs_on: RunsOn, writes: Option<bool>, needs_lease: Option<bool>) -> Meta {
    Meta {
        runs_on,
        writes,
        needs_lease,
    }
}

/// The catalog facts for one entry. A command missing here fails
/// `every_command_has_catalog_facts`.
fn meta(group: &str, action: Option<&str>) -> Option<Meta> {
    use RunsOn::*;
    let (yes, no) = (Some(true), Some(false));
    Some(match (group, action) {
        ("board", Some("note")) => meta_of(Hub, yes, yes),
        ("repo", Some("verify-merge")) => meta_of(Hub, None, None),
        ("exec", Some("check")) => meta_of(Any, no, no),
        ("exec", Some("issue")) => meta_of(Any, yes, yes),
        ("exec", Some("run")) => meta_of(Any, yes, yes),
        ("exec", Some("status")) => meta_of(Any, no, no),
        ("exec", Some("revoke")) => meta_of(Any, yes, yes),
        ("watch", Some("subscribe")) => meta_of(Any, yes, no),
        ("watch", Some("serve")) => meta_of(Any, yes, no),
        ("watch", Some("poll")) => meta_of(Any, no, no),
        ("watch", Some("ack")) => meta_of(Any, yes, no),
        ("watch", Some("unsubscribe")) => meta_of(Any, yes, no),
        ("resource", Some("status")) => meta_of(Any, no, no),
        ("resource", Some("handoff")) => meta_of(Any, None, yes),
        ("session" | "resume", None) => meta_of(Any, None, None),
        ("request", None) => meta_of(Any, None, None),
        ("task" | "approval" | "job", None) => meta_of(Hub, None, None),
        ("reader", None) => meta_of(Any, None, no),
        ("board", Some("recover")) => meta_of(Hub, yes, yes),
        ("init", None) | ("skill", Some("install")) => meta_of(Any, yes, no),
        ("doctor", None) | ("watch", Some("list" | "status")) => meta_of(Any, no, no),
        ("watch", Some("stop")) => meta_of(Any, yes, no),
        ("board", Some("append" | "archive" | "import")) => meta_of(Hub, yes, yes),
        ("board", Some("inbox" | "watch" | "summary")) => meta_of(Hub, no, no),
        ("id", Some("alloc")) => meta_of(Hub, yes, no),
        ("card", Some("dispatch" | "open" | "accept" | "return" | "void" | "snooze")) => {
            meta_of(Hub, yes, yes)
        }
        ("card", Some("ack")) => meta_of(Any, yes, no),
        ("policy", Some("shadow")) | ("board", Some("render" | "stall")) => meta_of(Hub, no, no),
        ("log", Some("note")) => meta_of(Hub, yes, yes),
        ("log", Some("compact")) => meta_of(Hub, yes, no),
        ("log", Some("history" | "tail" | "lookup" | "status")) => meta_of(Hub, no, no),
        ("log", Some("metrics")) => meta_of(Hub, no, no),
        ("log", Some("symptoms")) => meta_of(Hub, None, no),
        ("dashboard", None) => meta_of(Hub, no, no),
        ("tune", None) => meta_of(Hub, None, None),
        ("relay", None) => meta_of(Hub, None, None),
        ("unit", None) | ("keepalive", None) | ("ask", None) => meta_of(Any, None, None),
        ("remote", None) => meta_of(Unit, None, no),
        ("repo", Some("init")) => meta_of(Hub, yes, no),
        ("repo", Some("status")) => meta_of(Hub, no, no),
        ("repo", Some("promote")) => meta_of(Hub, yes, yes),
        ("repo", Some("connect-local" | "push")) => meta_of(Unit, yes, no),
        ("repo", Some("serve" | "hook" | "local-pack")) => meta_of(Internal, None, no),
        ("remote", Some("serve-log")) => meta_of(Internal, None, no),
        ("remote", Some("ack" | "progress" | "usage" | "question" | "mirror" | "worker")) => {
            meta_of(Unit, yes, no)
        }
        ("remote", Some("inbox" | "watch")) => meta_of(Unit, no, no),
        ("ask", Some("mcp")) | ("guard", Some("watch")) => meta_of(Unit, no, no),
        ("guard", Some("forward")) => meta_of(Unit, yes, no),
        ("outer", None) | ("duty", None) => meta_of(Hub, None, None),
        ("evo", Some(_)) | ("review", _) => meta_of(Hub, None, None),
        _ => return None,
    })
}

fn route(e: &Entry) -> String {
    match e.action {
        Some(a) => format!("octoscode olp {} {a}", e.group),
        None => format!("octoscode olp {}", e.group),
    }
}

/// One catalog record: what `olp commands --json` lists and what
/// `olp <命令> --help --json` prints for a single command.
fn describe(e: &Entry) -> serde_json::Value {
    let m = meta(e.group, e.action);
    let runs_on = match m.as_ref().map(|m| m.runs_on) {
        Some(RunsOn::Hub) => "hub",
        Some(RunsOn::Unit) => "unit",
        Some(RunsOn::Internal) => "internal",
        Some(RunsOn::Any) | None => "any",
    };
    let route = route(e);
    serde_json::json!({
        "route": route,
        "summary": e.help,
        // The next word is the tool's own subcommand; its --help lists them.
        "subcommands": e.action.is_none()
            && e.group != "init"
            && e.group != "doctor"
            && e.group != "dashboard",
        "runs_on": runs_on,
        "writes": m.as_ref().and_then(|m| m.writes),
        "needs_lease": m.as_ref().and_then(|m| m.needs_lease),
        "implementation": match e.target {
            Target::Native(..) | Target::Rust(..) => "rust",
        },
        "help": format!("{route} --help"),
    })
}

fn catalog() -> serde_json::Value {
    let aliases: Vec<serde_json::Value> = ALIASES
        .iter()
        .map(|(alias, g, a)| {
            serde_json::json!({
                "alias": format!("octoscode olp {alias}"),
                "route": format!("octoscode olp {g} {a}"),
            })
        })
        .collect();
    serde_json::json!({
        "version": env!("CARGO_PKG_VERSION"),
        "commands": COMMANDS.iter().map(describe).collect::<Vec<_>>(),
        "aliases": aliases,
    })
}

fn print_json(value: &serde_json::Value) {
    println!(
        "{}",
        serde_json::to_string_pretty(value).unwrap_or_else(|_| value.to_string())
    );
}

/// Top-level shortcuts for the three most used commands.
const ALIASES: &[(&str, &str, &str)] = &[
    ("dispatch", "card", "dispatch"),
    ("inbox", "board", "inbox"),
    ("summary", "board", "summary"),
];

fn usage() -> String {
    let mut out =
        String::from("octoloop <组> <动作> [参数…] — OctoLoop 工具的统一入口(docs/OLP_CLI.md)\n\n");
    for e in COMMANDS {
        let name = match e.action {
            Some(a) => format!("{} {}", e.group, a),
            None => format!("{} …", e.group),
        };
        if e.help.starts_with("(由 git") {
            continue;
        }
        out.push_str(&format!("  {name:<20} {}\n", e.help));
    }
    out.push_str("\n别名:");
    for (alias, g, a) in ALIASES {
        out.push_str(&format!(" {alias}={g} {a}"));
    }
    out.push_str("\n使用 `octoloop <组> <动作> --help` 查看命令帮助。\n");
    out.push_str("使用 `octoloop commands --json` 读取命令目录，使用 `octoloop <组> <动作> --help --json` 读取单条命令的帮助。查帮助不执行命令。\n");
    out
}

/// Where the bundle for this binary lives, written on first use.
fn bundle_dir() -> std::io::Result<PathBuf> {
    let root = match std::env::var_os("OCTOSCODE_OLP_BUNDLE") {
        Some(dir) => PathBuf::from(dir),
        None => {
            let home = std::env::var_os("HOME")
                .or_else(|| std::env::var_os("USERPROFILE"))
                .ok_or_else(|| std::io::Error::other("找不到 HOME"))?;
            Path::new(&home)
                .join(".octos")
                .join("outer")
                .join("olp-bundle")
        }
    };
    let tag = unpack_bundle(&root)?;
    point_current(&root, &tag);
    Ok(root.join(tag))
}

pub(crate) fn bundle_tag() -> String {
    let mut hasher = Sha256::new();
    for (name, bytes) in BUNDLE {
        hasher.update(name.as_bytes());
        hasher.update([0u8]);
        hasher.update(bytes);
    }
    let digest = hasher.finalize();
    digest.iter().take(8).map(|b| format!("{b:02x}")).collect()
}

/// The shared skill pins the returned directory name in its card. Only the
/// compatibility installer above updates the user's `current` symlink.
pub(crate) fn unpack_bundle(root: &Path) -> std::io::Result<String> {
    let tag = bundle_tag();
    let dir = root.join(&tag);
    if !dir.try_exists()? {
        std::fs::create_dir_all(root)?;
        let staging = tempfile::Builder::new()
            .prefix(&format!(".{tag}-"))
            .tempdir_in(root)?;
        for (name, bytes) in BUNDLE {
            let path = staging.path().join(name);
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::write(&path, bytes)?;
        }
        std::fs::write(staging.path().join(".complete"), b"")?;
        // Another installer can win the rename. Verify the winner below.
        if let Err(e) = std::fs::rename(staging.path(), &dir) {
            if !dir.try_exists()? {
                return Err(e);
            }
        } else {
            let _ = staging.keep();
        }
    }
    verify_bundle(&dir)?;
    Ok(tag)
}

/// A completion marker alone cannot prove a cached install is intact.
pub(crate) fn verify_bundle(dir: &Path) -> std::io::Result<()> {
    if dir.is_symlink()
        || !dir
            .join(".complete")
            .symlink_metadata()
            .is_ok_and(|m| m.is_file())
    {
        return Err(std::io::Error::other(format!(
            "规程包不完整 {}",
            dir.display()
        )));
    }
    for (name, bytes) in BUNDLE {
        let path = dir.join(name);
        if path
            .ancestors()
            .take_while(|p| *p != dir)
            .any(Path::is_symlink)
            || !path.is_file()
            || std::fs::read(&path)? != *bytes
        {
            return Err(std::io::Error::other(format!(
                "规程内容不符 {}",
                path.display()
            )));
        }
    }
    Ok(())
}

/// Keep `<root>/current` pointing at this binary's directory: a path that
/// stays valid across upgrades (`olp skill install` records it). Best effort.
fn point_current(root: &Path, tag: &str) {
    #[cfg(unix)]
    {
        let link = root.join("current");
        if std::fs::read_link(&link).is_ok_and(|target| target == Path::new(tag)) {
            return;
        }
        // A fresh link renamed over the old one: readers never see none.
        let staged = root.join(format!(".current-{}", std::process::id()));
        let _ = std::fs::remove_file(&staged);
        if std::os::unix::fs::symlink(tag, &staged).is_ok()
            && std::fs::rename(&staged, &link).is_err()
        {
            let _ = std::fs::remove_file(&staged);
        }
    }
    #[cfg(not(unix))]
    let _ = (root, tag);
}

/// `argv` is everything after `olp`. Returns the process exit code.
/// A reader that stops early (`… | head`) closes the pipe; `println!` then
/// panics. That is the reader's choice, not a fault: end quietly, with the
/// status a shell gives a program stopped by SIGPIPE.
fn quiet_on_closed_pipe() {
    let default = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let said = info
            .payload()
            .downcast_ref::<String>()
            .map(String::as_str)
            .or_else(|| info.payload().downcast_ref::<&str>().copied())
            .unwrap_or("");
        if said.contains("failed printing to stdout") && said.contains("Broken pipe") {
            std::process::exit(141);
        }
        default(info);
    }));
}

pub fn run(argv: &[String]) -> i32 {
    quiet_on_closed_pipe();
    let mut words: Vec<String> = argv.to_vec();
    if words.is_empty() || matches!(words[0].as_str(), "-h" | "--help" | "help") {
        print!("{}", usage());
        return 0;
    }
    if words[0] == "commands" {
        // The catalog of this version's commands. Read-only.
        return match words.get(1).map(String::as_str) {
            None | Some("-h") | Some("--help") => {
                print!("{}", usage());
                0
            }
            Some("--json") if words.len() == 2 => {
                print_json(&catalog());
                0
            }
            Some(other) => {
                eprintln!(
                    "octoscode olp commands: 不认识的参数: {other}(用法:octoscode olp commands [--json])"
                );
                2
            }
        };
    }
    if let Some((_, g, a)) = ALIASES.iter().find(|(alias, _, _)| *alias == words[0]) {
        words.splice(0..1, [g.to_string(), a.to_string()]);
    }
    let group = words[0].clone();
    let in_group: Vec<&Entry> = COMMANDS.iter().filter(|e| e.group == group).collect();
    if in_group.is_empty() {
        eprintln!("octoscode olp: 没有这个组: {group}\n\n{}", usage());
        return 2;
    }
    let action = words.get(1).cloned();
    let entry = in_group
        .iter()
        .find(|e| e.action.is_some() && e.action == action.as_deref())
        .or_else(|| in_group.iter().find(|e| e.action.is_none()));
    // `olp <组> --help` where a script handles the rest of the group: say
    // the actions this binary has first — the script's help cannot know them.
    if words.len() == 2
        && matches!(action.as_deref(), Some("-h") | Some("--help"))
        && entry.is_some_and(|e| e.action.is_none())
        && in_group.iter().any(|e| e.action.is_some())
    {
        println!("octoscode olp {group} <动作>:");
        for e in in_group.iter().filter(|e| e.action.is_some()) {
            println!("  {:<10} {}", e.action.unwrap_or_default(), e.help);
        }
        println!("\n其余动作(下面是它们的帮助):\n");
    }
    let Some(entry) = entry else {
        let actions: Vec<&str> = in_group.iter().filter_map(|e| e.action).collect();
        match action.as_deref() {
            None | Some("-h") | Some("--help") => {
                println!("octoscode olp {group} <动作>:{}", actions.join(" / "));
                return if action.is_none() { 2 } else { 0 };
            }
            Some(other) => {
                eprintln!(
                    "octoscode olp {group}: 没有这个动作: {other}(可选:{})",
                    actions.join(" / ")
                );
                return 2;
            }
        }
    };
    // Arguments after the matched words.
    let rest: Vec<String> = if entry.action.is_some() {
        words[2..].to_vec()
    } else {
        words[1..].to_vec()
    };
    // `--help --json`, in either order and with nothing else: describe the
    // command and stop. Help never runs the command; `--json` on its own
    // belongs to the command and still runs it.
    if rest.len() == 2
        && rest.iter().any(|w| w == "--help" || w == "-h")
        && rest.iter().any(|w| w == "--json")
    {
        print_json(&describe(entry));
        return 0;
    }
    match &entry.target {
        Target::Rust(native) => native(&rest),
        Target::Native(sub, fixed) => {
            let mut inner = vec!["octoscode".to_string(), sub.to_string()];
            inner.extend(fixed.iter().map(|s| s.to_string()));
            inner.extend(rest);
            match super::dispatch(inner) {
                Ok(Some(code)) => code,
                Ok(None) => 2,
                Err(e) => {
                    eprintln!("octoscode olp: {e}");
                    1
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Retrospective #05: the skill read from the bundle (`olp skill install`
    /// records `olp-bundle/current`) pointed at docs that were not there.
    /// Check literal docs/*.md paths and relative Markdown links with anchors.
    #[test]
    fn every_doc_a_bundled_text_names_is_bundled() {
        let bundled: Vec<&str> = BUNDLE.iter().map(|(path, _)| *path).collect();
        let mut missing = Vec::new();
        for (path, bytes) in BUNDLE {
            if !(path.ends_with(".md")) {
                continue;
            }
            let text = String::from_utf8_lossy(bytes);
            if path.starts_with("docs/") {
                for link in text.split("](").skip(1) {
                    let name = link.split([')', '#', '?']).next().unwrap_or_default();
                    let name = name.strip_prefix("./").unwrap_or(name);
                    if name.ends_with(".md") && !name.contains(':') {
                        let doc = match name.strip_prefix("../") {
                            Some(root_path) => root_path.to_string(),
                            None => format!("docs/{name}"),
                        };
                        if !bundled.contains(&doc.as_str()) {
                            missing.push((doc, *path));
                        }
                    }
                }
            }
            let mut rest = text.as_ref();
            while let Some(at) = rest.find("docs/") {
                let tail = &rest[at..];
                let end = tail
                    .find(|c: char| !(c.is_ascii_alphanumeric() || "/_.-".contains(c)))
                    .unwrap_or(tail.len());
                let name = tail[..end].trim_end_matches('.');
                if name.ends_with(".md")
                    && !name[5..].contains('/')
                    && !bundled.contains(&name)
                    && !missing.contains(&(name.to_string(), *path))
                {
                    missing.push((name.to_string(), *path));
                }
                rest = &tail[end.max(5)..];
            }
        }
        assert!(
            missing.is_empty(),
            "named but not bundled (doc, named in): {missing:?}"
        );
    }

    #[test]
    fn every_alias_names_a_command() {
        for (_, g, a) in ALIASES {
            assert!(
                COMMANDS
                    .iter()
                    .any(|e| e.group == *g && e.action == Some(*a))
            );
        }
    }

    #[test]
    fn every_command_has_catalog_facts() {
        for e in COMMANDS {
            let m = meta(e.group, e.action)
                .unwrap_or_else(|| panic!("{} {:?} has no catalog facts", e.group, e.action));
            // Commands git calls are the ones the listing hides.
            assert_eq!(
                e.help.starts_with("(由 git"),
                // ssh forced commands are internal too, but an operator
                // writes them into authorized_keys: those stay listed.
                m.runs_on == RunsOn::Internal && !e.action.is_some_and(|a| a.starts_with("serve")),
                "{} {:?}",
                e.group,
                e.action
            );
            assert!(
                COMMANDS.iter().all(|other| other.group != "commands"),
                "`commands` is the catalog, not a group"
            );
        }
    }
}
