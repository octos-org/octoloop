# OctoLoop 的外部策略

OctoLoop 里有些判定是固定规则,但规则本身会随着使用变:什么算停滞、每张卡该说它在等谁。
外部策略让这类规则可以改而**不用重新构建和安装 octoscode**:工具收集事实,交给一个外部程序
判定,再校验它的回答。

工具始终是主导的一方:

- 事实由工具收集,策略只读 stdin 里的那份 JSON,看不到日志、锁和关口,也不该去碰它们。
- 回答必须在约定范围内,越界的整份不用。
- 策略起不来、失败、超时或回答不合规时,工具改用内置规则,并在 stderr 说明原因。普通模式继续执行。自动派单的 `--strict-policy` 在策略失败时拒绝派单。

目前接入的两个判定:

- `octoscode olp board stall`:集群是否整体静默、每张卡在等谁;
- `octoscode olp card dispatch auto`:自动派卡时在合格候选单元里挑哪一台。

## 两种给法

| 给法 | 适用 | 超时 |
|---|---|---|
| `--policy <命令>`,或环境变量 `OLP_STALL_POLICY` / `OLP_DISPATCH_POLICY` | 任何可执行程序;命令行按 shell 的规则拆词,但不经过 shell | 20 秒 |
| `--policy-crate <目录>` | 策略是一个 Rust 包,由 [Relax](https://github.com/makepad/relax) 从源码直接运行 | 180 秒(首次运行要编译) |

`--policy-crate` 需要带 `relax` feature 的构建:

```sh
cargo build --release --features relax
```

这个 feature 默认关闭,不增加任何依赖:Relax 是运行时找到的外部程序(环境变量 `OLP_RELAX`,
否则 `PATH` 里的 `relax`),octoscode 在包目录里执行 `relax run --unattended --quiet <包名>`。
没带 feature 的构建遇到 `--policy-crate` 会以退出码 2 拒绝并说明。Relax 自称是实验性的开发工具,
所以它只用来跑策略;日志、锁、推送关口都不经过它。

## `board stall` 的约定

stdin(一份 JSON):

| 字段 | 含义 |
|---|---|
| `quiet` | `--quiet` 的秒数 |
| `silent_seconds` | 日志最后一条事件距今的秒数，诊断用 |
| `working_units` | 心跳里有内环处于 `working` 的单元 |
| `unknown_units` | 看不到的单元(未登记或心跳失联) |
| `cards[]` | 每张未了结的卡:`number`、`unit`、`partition`(`inbox` 等外环 / `working`)、`reason`、`claimed`、`last_seq`、`last_ts`、`last_kind`、`silent_seconds`、`agents`(该单元各内环的状态:`working`/`idle`/`blocked`/`done`,看不到时为空)、`quiet`(只在该单元单独设了 `stall_quiet` 时有:这张卡按自己的 `silent_seconds` 对这个上限单独判定) |

stdout:最后一行以 `{` 开头的内容当作回答。

```json
{"stalled": true, "alerts": [{"number": 2, "waits_on": "unit", "cause": "m08 的内环停在审批框上"}]}
```

- `stalled`:是否算静默。为 false 时不报任何卡。
- `alerts[]`:要报的卡。`number` 必须是 `cards` 里的卡且不重复;`waits_on` 只能是 `unit` 或 `outer`;
  `cause` 是 1 到 200 字的一行。
- 单元、起始事件与时间由工具填,策略说了不算。"同一段沉默最多报三次"的限制也仍由工具执行。

新样本的 `cards[]` 还带本轮 `phase`、`attempt_seq`、最近有效 `checkpoint_seq` 和心跳年龄 `heartbeat_age`（秒）。旧样本可缺这些字段。`unknown_units` 中的单元需要检查回传链路。告警保留卡的最后有效阶段。

## `card dispatch auto` 的约定

只有事件日志模式(`--log`)且目标单元写 `auto` 时生效;Markdown 板(`--board`)拒绝 `auto`。

stdin(一份 JSON):

| 字段 | 含义 |
|---|---|
| `title` | 卡的标题 |
| `impl_by` | `--impl` 指定的实现方(未给时省略) |
| `review` | `--review` 指定的复验方列表 |
| `candidates[]` | 每个已登记单元按单元名排序:`unit`、`state`(`healthy`/`degraded`/`stale`/`offline`)、`dispatchable`、`kinds`(心跳里在跑的内环种类)、`permission`(心跳上报的权限档位)、`reviewers`(可用的复验 CLI)、`open_cards`(该单元当前未了结的卡数)、`missing_reviewers`(缺哪些复验方)、`eligible`(`dispatchable && missing_reviewers.is_empty() && open_cards == 0`,加 `--allow-busy` 时不限 `open_cards`) |

stdout:最后一行以 `{` 开头的内容当作回答。

```json
{"unit": "m08", "reason": "优先选 full 权限单元"}
```

- `unit`:选中的单元名,必须是 `candidates` 里 `eligible == true` 的单元;也可以显式返回 `null` 表示不派(如没有合格单元或全部不满足策略条件)。缺少 `unit` 字段算格式不合规。
- `reason`:可选,不超过 200 字的单行说明。
- 默认规则选择按名称排序的首个 `eligible` 单元。开启[按负载选择](OLP_SCHEDULING.md)后，内置规则按 `capacity.load.pressure_bps`、复核积压、上次派单序号与名称依次排序。没有合格单元时拒绝派卡并列出原因。
- 只有在 `least_loaded` 模式下才可以返回 `{"unit":"m01","pane":"w1:p2"}`。主窗格必须列在该候选的 `capacity.load.choices` 内。省略 `pane` 表示保留主程序选择。不得返回 `allocation` 或复核分配，暂缓时也不能指定窗格。
- 策略失败、超时、回答不合规或选中了不合格/未知单元时,在 stderr 说明原因并退回内置规则。写入前仍在日志锁内复核健康、复验方与占用。
- 样本与重放同 `board stall`:`--samples <文件>`(或环境变量 `OLP_DISPATCH_SAMPLES`,最多 2000 行)记录 `ts`、`facts`、`builtin`、`policy`、`policy_error`;`octoscode olp card dispatch --replay <样本文件> [--policy 命令 | --policy-crate 目录] [--json]` 离线重算并比对(全同退出码 0,有不同退出码 1)。

[派单示例包](../examples/dispatch-policy/src/main.rs) 按合格候选的压力、复核积压和最近派单序号排序，把窗格选择交给主程序。对没有压力字段的旧样本，示例优先未结卡较少的单元。先离线观察这些选择与原来按名称排序的差异。

```sh
target/release/octoloop policy shadow dispatch --replay "$DISPATCH_SAMPLES" \
  --policy-crate examples/dispatch-policy --batch 32 --json
```

## 可回放的基线

[示例包](../examples/stall-policy/src/main.rs) 直接参与 OctoLoop 的一致性测试。它和默认停滞规则逐卡判断。每张卡先比较自己的静默时间与单元门槛，未配置才用全局门槛。外环待办不受忙碌心跳抑制。使用默认的单元级调度，且单元只持有一张工作卡时，忙碌心跳可抑制该卡的告警。同一单元有多张工作卡时，单元级忙碌无法证明其中任一张仍在推进。`silent_seconds` 顶层字段只供观察日志活跃度。

启用窗格容量时，`cards[].ownership` 提供 `confirmed`、`holders`、`working` 和 `expired`。告警只认可与本轮预留一致、且有新鲜心跳的持有者。其他窗格的活动不能推迟该卡的告警。超过窗格占用有效期的卡提示核对进度，即使有持续忙碌的心跳。告警和看板保留最后一次有效阶段，心跳失联后持有状态未知。这些提示不会释放资源。

```sh
cargo build --release --features relax
target/release/octoloop board stall --replay "$SAMPLES" --policy-crate examples/stall-policy --json
```

要试验新的提醒方式，先复制包到独立目录，再重放同一组样本。判定与文字都是回放合约的一部分。

## 策略状态

`octoloop doctor --json` 与看板快照的 `policy` 字段区分当前进程的编译能力、可执行文件探测、环境默认选择以及最近一次实际判定。探测只检查文件，不执行程序。配置 `OLP_RELAX` 指定运行程序不会自动启用策略。`--policy-crate` 只影响给出它的那次调用。`--policy` 是普通命令，即使命令指向自定义的 Relax 包装器。

如需在不同进程间共享最近判定，令同一项目的看板、派单命令和停滞检查使用同一个专用 `OLP_POLICY_STATE_DIR`。每个入口只保留一条记录，写入采用原子替换。记录包含判定时间、请求与实际采用的引擎、耗时、判定类别、失败类别及可用的摘要。它不表示派单已经落盘。未开启时显示未记录。`--peek`、任务预演和回放不写入这些记录。命令摘要标识参数串，源码摘要覆盖 `Cargo.toml`、存在的 `Cargo.lock` 及 `src/` 文件，不代表外部依赖已固定。状态不含命令原文、标题、策略输出或 stderr。

启用判定记录后，`last.comparison` 只记录与内置判定的差异类别。`same` 代表同一判定，`selection`、`pane`、`defer` 分别表示改选单元、改选窗格、主动暂缓。`notification`、`targets`、`owner`、`wording` 区分是否提示、提示对象、处理人和文字变化。`failed` 表示策略没有给出有效判定，此时再看 `failure`、`applied`、`outcome` 区分故障、回退与严格拒绝。单独使用内置规则无对照值。

## 让新策略先给建议

分两步运行。先以现有内置规则处理真实请求，另存同一时点的决策输入。在隔离环境用独立进程读文件并对照。采样不启动候选程序，也不等待候选结果。没有常驻服务，不会因对照结果而自动切换策略。

```sh
# Hub 上，每个入口使用独立的私有文件
octoloop board stall "$LOG" --shadow-outbox "$TRIAL/stall.jsonl" --json
printf '%s\n' 'Run tests' | octoloop card dispatch auto --title check \
  --log "$LOG" --shadow-outbox "$TRIAL/dispatch.jsonl" --json

# 在独立工作区，读取只读副本。Rust 示例需在构建时启用 relax
octoloop policy shadow stall --replay "$TRIAL/stall.jsonl" \
  --policy-crate examples/stall-policy --batch 32 --json
octoloop policy shadow dispatch --replay "$TRIAL/dispatch.jsonl" \
  --policy ./trusted-selector --json
```

`OLP_STALL_SHADOW_OUTBOX` 和 `OLP_DISPATCH_SHADOW_OUTBOX` 可代替显式路径。仅内置判定使用这些环境默认值。给出在线策略或使用普通 `--samples` 时忽略环境默认路径，显式冲突会报错。`--peek`、`task pull` 预演、同键重试与指定单元均不采样。状态中的 `shadow_outbox_configured` 只说明本进程环境里配置了采样。采样成功与实际派送是两件事，写入前仍执行全部门禁。

- 在本地私有目录使用独立 `.jsonl`。每条最多 128 KiB，文件最多 16 MiB。采样时尝试一次非阻塞文件锁，争用、权限不符、目录缺失或文件已满时跳过并在标准错误流提示。文件系统的普通读写仍有开销。需要操作者定期切换文件并妥善处理旧样本。
- 只保存结构化调度信息、内置建议与时间。派单标题置空，不记录命令、正文、检查点内容或票据。记录仍含单元标识、窗格、角色、时间等运维信息，需按内部资料保管。普通 `--samples` 可能有敏感内容，离线对照也接受这种文件，会先去掉派单标题。
- 对照一次至多 2000 条。先校验整份输入，再按相同的在线规则校验候选输出。结果有引擎、策略摘要、事实摘要、输入行号、耗时、差异类别、错误类别和重试情况。`recorded_applied` 指记录时的判定来源。`builtin_changed` 用来识别旧样本基线变化。在副本的 `human_label` 上可标 `accept`、`reject`、`uncertain`。不输出策略的原始文字、标准错误或参数。
- 退出 0 为最终判定全同，1 为存在不同或失败，2 为用法错误，4 为输入不合法。批量首次失败后若逐条全同也返回 0，必须同时查看 `batch_failure` 和 `retried`。逐批耗时 `batch_ms` 是整组共用值，不能在组内相加。
- 子进程只继承运行所需的一小部分环境变量，仍有当前账号的文件与网络访问能力。只使用审过的源码或程序。另行隔离凭据、可写目录与网络，固定工具链、源码和依赖，切勿把 JSON 通信当作安全隔离。

### 批量协议

无 `--batch` 时按既有单次协议运行。`--batch 32` 每次向一个进程发送至多 32 行 `{"id":7,"facts":{…}}`，输出每行 `{"id":7,"decision":{…}}`，编号为输入文件的原始行号，顺序必须一致。空行不分配编号。缺失、错位、无效的建议按单条协议重试。额外行、重复编号、进程错误或无法解析的批量输出使该批整组失效。每批 1 到 128 条，缺省批大小 32。`--retry-limit` 默认整次最多重试 32 条，耗尽后标为 `retry_limit`。`--timeout-ms` 可以缩短每个进程的默认超时，不能延长。批量仅适用于离线对照。

## 沉淀:样本、重放、并回内置规则

策略改得快,但改出来的规则最终要回到 octoscode 里随版本发布,否则每台机器各有一套。为此有两个开关:

- `--samples <文件>`(或环境变量 `OLP_STALL_SAMPLES` / `OLP_DISPATCH_SAMPLES`):每次运行把事实和判定追加到样本文件,
  一行一份 JSON:`ts`、`facts`、`builtin`(内置规则的判定)、`policy`(策略的判定,用了策略时)、
  `policy_error`(策略失败的原因)。`board stall` 在没有未了结的卡时不记、与上一份只差秒数的不重复记;
  文件最多 2000 行,满了丢掉较旧的一半。
- `octoscode olp board stall --replay <样本文件>` / `octoscode olp card dispatch --replay <样本文件>` `[--policy 命令 | --policy-crate 目录]`:不读日志,
  把样本里的事实逐份重算并比较两个判定。全部一致退出码 0,有不同退出码 1 并逐条列出。
  - 带策略:**内置规则 对 这个策略**。上线一条策略前,先看它在真实样本上改变了什么。
  - 不带策略:**这个版本的内置规则 对 样本里当时的判定**(当时用了策略就是策略的,否则是内置规则的)。
    把策略并回内置规则之后用它核对:全部一致,说明新版本的内置规则已经等于现场那条策略。

一条规则从现场到版本的一轮:

1. 现场带 `--samples` 运行,用 `--policy-crate` 改策略,`--replay … --policy-crate` 看差异是不是想要的。
2. 策略包提交到仓库,带它自己的测试。
3. 稳定后把策略的判定函数和测试搬进 `src/olp/stall.rs` 的内置规则。
4. 用新构建执行 `--replay <现场的样本文件>`(不带策略),要求退出码 0。
5. 发版;现场去掉策略参数。

内置规则出错时同理:`--replay` 不带策略能看出新版本的判定和旧版本当时的判定差在哪些样本上。

## 实测(2026-11-25,M 系列 MacBook)

| | 耗时 |
|---|---|
| 内置规则 | 0.01 秒 |
| 策略包经 Relax,已运行过 | 0.10 秒 |
| 策略包首次运行(含编译 serde) | 约 25 秒 |
| 改一条规则:编辑 → `relax test` → 输出变化 | 5.6 秒 |
| 对照:改 octoscode 后增量构建 | 15 到 60 秒(debug),之后还要重装到每台机器 |

## 限制

- 策略只能在给它的事实里做文章。事实不够时要先改 octoscode 把它加进去。
- 每个策略包在自己的 `target/relax` 下有约 300M 的缓存;新机器或清过缓存后第一次运行慢,
  定时任务上线前先手动跑一次。
- Relax 目前支持 x86-64 与 AArch64 的 Linux 和 macOS。
