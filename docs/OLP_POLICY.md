# OctoLoop 的外部策略

OctoLoop 支持两种外部判断。`octoloop board stall` 按卡片判断哪里需要提醒、谁能继续推进。`octoloop card dispatch auto` 从已经通过资格检查的候选中选单元，或明确建议暂缓。更换策略无须重装主程序。

主程序收集事实、校验策略输出，并保留所有写入和审批检查。策略超时、退出异常或输出不合规时，默认回退内置判断并在标准错误流说明。自动派单加 `--strict-policy` 后遇到策略错误会拒绝派单。策略收到的标准输入只有约定的 JSON。进程仍具有运行账号的文件和网络权限，务必先审查代码。

## 选择运行方式

| 给法 | 运行方式 | 超时 |
|---|---|---|
| `--policy <命令>`，或 `OLP_STALL_POLICY`、`OLP_DISPATCH_POLICY` | 可执行程序，按 shell 规则拆词，不经过 shell | 20 秒 |
| `--policy-crate <目录>` | [Relax](https://github.com/makepad/relax) 运行 Rust 包源码 | 180 秒，首次运行含编译 |

`--policy-crate` 需要构建时启用 `relax`。Debug 和 Release 均可用。缺省构建未启用，传入该选项会退出 2。运行时还须准备独立的 Relax 程序。OctoLoop 先读 `OLP_RELAX`，否则在 `PATH` 中找 `relax`，在包目录运行 `relax run --unattended --quiet <包名>`。设置路径本身不会执行策略。

```sh
cargo build --locked --release --features relax
target/release/octoloop doctor --json
```

### 准备示例

以下命令从源码仓库根目录或已安装规程的 `references/<内容摘要>/` 目录复制两份锁定依赖的示例。源码中的 `Cargo.toml.in` 避免 Cargo 打包时跳过嵌套的工程。规程包已经把它还原为 `Cargo.toml`。在临时副本构建和试验，保持原目录只读。

```sh
TRIAL=$(mktemp -d)
for name in stall-policy dispatch-policy
do
  src=examples/$name
  dest=$TRIAL/$name
  mkdir -p "$dest/src"
  cp "$src/src/main.rs" "$dest/src/"
  cp "$src/Cargo.lock" "$dest/"
  manifest=$src/Cargo.toml.in
  if [ ! -f "$manifest" ]; then manifest=$src/Cargo.toml; fi
  cp "$manifest" "$dest/Cargo.toml"
done
```

即使 OctoLoop 没有编入 Relax，也能用 `cargo build --release --locked --manifest-path "$TRIAL/stall-policy/Cargo.toml"` 编译示例，再把可执行文件路径交给 `--policy`。以下命令假定 `octoloop` 指向要检查的二进制，`SAMPLES` 与 `DISPATCH_SAMPLES` 分别指向已有的停滞及派单样本。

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

- `stalled` 表示有卡需要提醒。为 false 时不报任何卡。主程序另外计算 `cluster_silent`，其值不影响逐卡判断。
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
| `candidates[]` | 每个已登记单元按单元名排序:`unit`、`state`(`healthy`/`degraded`/`stale`/`offline`)、`dispatchable`、`kinds`(心跳里在跑的内环种类)、`permission`(心跳上报的权限档位)、`reviewers`(可用的复验 CLI)、`open_cards`(该单元当前未了结的卡数)、`missing_reviewers`(缺哪些复验方)、`eligible`（健康、复核能力与容量检查均通过）。默认容量要求没有未结卡，`--allow-busy` 可放宽。启用窗格容量时读取 `capacity` 中的预留、拒绝原因、复核积压和可选的负载信息。此时 `--allow-busy` 不会放宽限制 |

stdout:最后一行以 `{` 开头的内容当作回答。

```json
{"unit": "m08", "reason": "优先选 full 权限单元"}
```

- `unit`:选中的单元名,必须是 `candidates` 里 `eligible == true` 的单元;也可以显式返回 `null` 表示不派(如没有合格单元或全部不满足策略条件)。缺少 `unit` 字段算格式不合规。
- `reason`:可选,不超过 200 字的单行说明。
- 默认规则选择按名称排序的首个 `eligible` 单元。开启[按负载选择](OLP_SCHEDULING.md)后，内置规则按 `capacity.load.pressure_bps`、复核积压、上次派单序号与名称依次排序。没有合格单元时拒绝派卡并列出原因。
- 只有在 `least_loaded` 模式下才可以返回 `{"unit":"m01","pane":"w1:p2"}`。主窗格必须列在该候选的 `capacity.load.choices` 内。省略 `pane` 表示保留主程序选择。不得返回 `allocation` 或复核分配，暂缓时也不能指定窗格。
- 策略失败、超时、回答不合规或选中了不合格单元时，普通模式报告原因并回退，`--strict-policy` 拒绝派单。写入前仍在日志锁内复核健康、复验方与占用。
- 样本与重放同 `board stall`:`--samples <文件>`(或环境变量 `OLP_DISPATCH_SAMPLES`,最多 2000 行)记录 `ts`、`facts`、`builtin`、`policy`、`policy_error`;`octoloop card dispatch --replay <样本文件> [--policy 命令 | --policy-crate 目录] [--json]` 离线重算并比对(全同退出码 0,有不同退出码 1)。

[派单示例包](../examples/dispatch-policy/src/main.rs) 按合格候选的压力、复核积压和最近派单序号排序，把窗格选择交给主程序。对没有压力字段的旧样本，示例优先未结卡较少的单元。先离线观察这些选择与原来按名称排序的差异。

```sh
octoloop policy shadow dispatch --replay "$DISPATCH_SAMPLES" \
  --policy-crate "$TRIAL/dispatch-policy" --batch 32 --json
```

## 可回放的基线

[示例包](../examples/stall-policy/src/main.rs) 直接参与 OctoLoop 的一致性测试。它和默认停滞规则逐卡判断。每张卡先比较自己的静默时间与单元门槛，未配置才用全局门槛。外环待办不受忙碌心跳抑制。使用默认的单元级调度，且单元只持有一张工作卡时，忙碌心跳可抑制该卡的告警。同一单元有多张工作卡时，单元级忙碌无法证明其中任一张仍在推进。`silent_seconds` 顶层字段只供观察日志活跃度。

启用窗格容量时，`cards[].ownership` 提供 `confirmed`、`holders`、`working` 和 `expired`。告警只认可与本轮预留一致、且有新鲜心跳的持有者。其他窗格的活动不能推迟该卡的告警。超过窗格占用有效期的卡提示核对进度，即使有持续忙碌的心跳。告警和看板保留最后一次有效阶段，心跳失联后持有状态未知。这些提示不会释放资源。

```sh
octoloop board stall --replay "$SAMPLES" --policy-crate "$TRIAL/stall-policy" --json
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
  --policy-crate "$TRIAL/stall-policy" --batch 32 --json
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

无 `--batch` 时按既有单次协议运行。`--batch 32` 每次向一个进程发送至多 32 行 `{"id":7,"facts":{…}}`，输出每行 `{"id":7,"decision":{…}}`，编号为输入文件的原始行号，顺序必须一致。空行不分配编号。缺失、错位、无效的建议按单条协议重试。额外行、重复编号、进程错误或无法解析的批量输出使该批整组失效。显式指定的批大小为 1 到 128。只给 `--batch` 而未指定数字时，每批最多 32 条。`--retry-limit` 默认整次最多重试 32 条，耗尽后标为 `retry_limit`。`--timeout-ms` 可以缩短每个进程的默认超时，不能延长。批量仅适用于离线对照。

## 保存判定与回归检查

普通 `--samples <文件>` 也可由 `OLP_STALL_SAMPLES` 或 `OLP_DISPATCH_SAMPLES` 指定。JSONL 每行包含 `ts`、`facts`、`builtin`，还可包含 `policy` 和 `policy_error`。`board stall` 跳过没有未结卡的检查和只改变时间计数的重复事实。文件最多保留 2000 行，满后清掉较早的一半。普通样本可包含原始标题和策略文本，应使用私有目录。

`octoloop board stall --replay FILE` 和 `octoloop card dispatch --replay FILE` 不读实时事件日志。显式提供策略时与当前内置判定比较。没有配置策略时用当前内置规则对照文件里当时采用的判定。退出 0 表示这批样本上的结果一致，1 表示有差异。若要只测内置规则，先确认未在环境里设置默认策略。

试验时先查 `doctor --json`，再在独立进程做 `policy shadow`。对分歧逐条检查，覆盖故障与冲突情形，并为预期差异补测试。要把规则合入程序时，将判定函数和回归测试一起评审。上线前用新构建重放同一批输入，检查错误处理和回退。部署仍需操作者明确决定。

## 历史实测（2026-11-25，M 系列 MacBook）

以下为当时的单次测量，仅作参考。比较批量策略时请固定输入、工具链与缓存条件，另记进程数、总耗时和重试情况。

| | 耗时 |
|---|---|
| 内置规则 | 0.01 秒 |
| 策略包经 Relax,已运行过 | 0.10 秒 |
| 策略包首次运行(含编译 serde) | 约 25 秒 |
| 改一条规则:编辑 → `relax test` → 输出变化 | 5.6 秒 |
| 对照:改 octoscode 后增量构建 | 15 到 60 秒(debug),之后还要重装到每台机器 |

## 限制

- 策略只能根据收到的字段提建议。需要其他事实时应先改主程序的输入协议。
- 首次编译会生成缓存，实际空间和耗时取决于程序、依赖和工具链。将试验副本放在独立的可写目录。
- 部署前在目标平台验证 Relax 版本、构建特性和真实回放，不能只看运行程序是否存在。
