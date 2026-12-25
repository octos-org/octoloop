# OctoLoop 统一命令面

独立 Rust 二进制支持 `octoloop <组> <动作>`，也接受 `octoloop olp <组> <动作>`。
下文表格把命令简写成 `olp …`，执行时换成 `octoloop …` 即可。
旧命令目录或帮助中的 `octoscode olp …` 也按这个规则转换。
本版没有旧 Python/Shell 实现或 `OCTOSCODE_OLP_LEGACY` 回退开关。
表中的旧脚本名只供迁移时核对。
按仓库归档约定，`.spec/*.spec.md`、`.fixtures/` 和 `.knowledge/` 只在本地保管。
执行器、写入与监听的行为合约见 `.spec/task-olp-agent-policy.spec.md`、`.spec/task-olp-production.spec.md` 和 `.spec/task-olp-reliability.spec.md`。
Octos 多提供方、跨级交付、冻结路径、独占交接与配对实验的行为合约见 `.spec/task-olp-edgepod.spec.md`。
干净检出无需这些目录。没有历史演化夹具时，测试在自己的临时目录生成合成输入。

[归档、订阅和执行校验指南](OLP_RELIABILITY.md) 包含事务恢复、读者交接、v2 清单、一次性执行、合并核验与发布前复验步骤。

[派单、返工与人工签批](OLP_GOVERNANCE.md) 说明 `task`、`approval`、`--attempt-seq` 与 Git 接收门禁。合约见 `.spec/task-olp-governance.spec.md`。

[精确会话接续](OLP_SESSION.md) 说明 `session register|list|revoke`、可选的 `--allow-fast-forward` 和 `--rex`、`resume <UUID> [--check --json]` 与 Hub 只读对账。合约见 `.spec/task-olp-session.spec.md` 和 `.spec/task-olp-program-resume.spec.md`。

[Octos 无头执行](OLP_HEADLESS.md) 说明如何登记专用单元、持续领卡、按会话回合恢复、只读回报或复验后推送任务分支。

[任务依赖与验收](OLP_SCHEDULING.md) 说明 `task configure`、`task pull`、`approval challenge --evidence` 和 `manual_review`。合约见 `.spec/task-olp-scheduler.spec.md`。

[项目成员与外部作业](OLP_PROJECTS.md) 说明 `request send|dashboard`、`task pull --balance-members` 与 `job prepare|check|record|reconcile`。用 `request schema --json` 和 `job schema --json` 离线读取输入契约。行为合约见 `specs/task-olp-project-jobs.spec.md`。

## 1. 写入和迁移

新项目运行 `octoloop init .`，先检查 `AGENTS.md`。迁移已有项目时保留原板、历史归档、
读者进度、资源托管证据和旧版二进制，先在隔离副本上对账。生产过渡期间只允许一个系统派单和执行。
切换前暂停旧写入、推送和自动维护，排空读者，重新导入最终快照并核对。已有新写入后回退需要核对增量和实际动作。

### 切换 Git 裸仓库的黑板绑定

影子演练只在隔离裸仓库改绑。正式切换时，先确认所有收件钩子和旧写入者已停，保存旧的 `olp.board` 值与相应快照。`hub` 是裸仓库绝对路径，`new_log` 是最终对账通过的日志目录绝对路径。`n` 是一张已采认且尚未发布的测试卡号。以下各步分别执行并核对结果。

```bash
git -C "$hub" config --local --get-all olp.board
git -C "$hub" config --local --replace-all olp.board "$new_log"
git -C "$hub" config --local --get-all olp.board
octoloop repo status --repo "$hub" --board "$new_log" --json
octoloop repo promote "$n" --repo "$hub" --board "$new_log" --dry-run
```

绑定应只有一个非空值，重复项即使为空也会被拒绝。收件钩子和 `repo promote` 都按裸仓库目录解释配置中的相对路径。命令行传入的 `--board` 仍相对于调用方的工作目录。使用绝对路径可以避免歧义。
在隔离仓库验证旧板预检被拒、正确板预检通过，确认新推送只在目标日志留下完整提交号。同步更新 `remote serve-log`、单元、维护命令、读者和保护清单后再放开写入。
新系统尚无新增写入时，可用 `git -C "$hub" config --local --replace-all olp.board "$old_board"` 恢复已记录的原值，重做预检。原来未配置时恢复原先未配置状态。
一旦有新写入或动作，保持冻结，先对账提交、日志、游标和授权消费，再决定回退方案。

## 1b. 给 agent 的四条约定

命令清单由 CLI 自己提供,文档只维护这四条:

- 不确定用哪条命令时,执行 `octoloop commands --json` 查当前版本的命令目录。按
  `summary` 选命令,用 `route` 给出的正式写法。
- 已经知道命令时,执行 `octoloop <组> <动作> --help` 看用法和示例;要用程序取字段
  时执行 `octoloop <组> <动作> --help --json`。
- 参数取值取决于当前环境时,先用对应的查询命令拿到可选值,例如
  `octoloop unit status --json`。
- 查帮助不会执行命令。要执行就写 `octoloop <组> <动作> [参数]`;单独传 `--json`
  时该选项由命令自己处理,命令仍会执行。

目录里每条命令的字段:

| 字段 | 含义 |
|---|---|
| `route` | 兼容路由，如 `octoscode olp card dispatch`，独立版执行 `octoloop card dispatch` |
| `summary` | 一句话说明 |
| `subcommands` | `true`:下一个词是工具自己的子命令,用它的 `--help` 查 |
| `runs_on` | 在哪一侧运行:`hub`、`unit`、`any`;`internal` 是 git 或 ssh 强制命令调用的,不手工执行 |
| `writes` | 是否改动数据;`false` 的命令可以放心试 |
| `needs_lease` | 是否需要主审权租约(没有时退出码 6) |
| `implementation` | `script`(打包的脚本)或 `rust` |
| `help` | 查这条命令帮助的写法 |

`writes`、`needs_lease` 为 `null` 表示这里没有记录(取决于子命令,或尚未核实),以该命令
自己的 `--help` 为准,不要当成 `false`。参数的用法提示(`args`)和可选值的查询命令
(`values_from`)随命令迁到 Rust 逐条补上,现在还没有。

事件日志(JSON Lines,`.spec/task-olp-event-log.spec.md`):`octoloop board import <板.md>
--to <目录>` 把 Markdown 黑板一次性导入成事件日志;`board inbox <路径>` 的路径是目录时读
事件日志,结论与原板相同。日志不手工编辑,写入走命令(`.spec/task-olp-card-writes.spec.md`):
`card open`(立卡,分配卡号)、`card ack`(内环回执)、`card accept` / `return` / `void` /
`snooze`(外环判词),都带 `--log <目录>`;`board render <目录>` 把日志输出成只读的 Markdown。
单元经 ssh 强制命令 `remote serve-log --unit <单元号> --log <目录>` 访问日志
(`.spec/task-olp-unit-serve.spec.md`):只能对派给自己的卡回执(`ack`)、报进度节点
(`progress`)、单条或批量报用量(`usage` / `usage-batch`),只能读到自己的卡的事件(`events`)。单元上的命令(`.spec/task-olp-unit-client.spec.md`):
`unit.conf` 里写了 `store = log` 时,`remote ack`、`remote mirror` 走这条通道,另有
`remote progress <N> claimed|review <轮次>|rework <轮次> --attempt-seq <S>`。`claimed` 不带复验轮次。
指定 `--unit` 的 `card open` 与 `card dispatch` 使用同一套派单检查。单元按收件箱的 `next` 执行，保留原 `--attempt-seq`。任务计划派出的卡从首轮起就要求代次，普通卡在打回后也必须携带。
`card ack` 与(事件日志通道下的)`remote ack` 支持可选的 `--fail-on-blocked`(或环境变量
`OLP_FAIL_ON_BLOCKED=1`):默认行为不变(成功写完退出 0);启用后仅当回执结果为 `blocked` 且已成功
写入时,在 stderr 提示 `已记录 blocked 回执(退出码 10)` 并返回退出码 10(`done`/`wontdo` 仍为 0,
其余失败退出码 1/2/3/4/75 不变)。
办卡的一方还可以用 `remote usage <N> [--in <输入 token>] [--out <输出 token>] [--cost <美元>] [--seconds <秒>] [--model <模型>] [--key <键>]`
自报这张卡的用量(`.spec/task-olp-log-usage.spec.md`):知道才报,不要估;同一张卡可报多次,指标相加;带 `--key` 时相同数值在不同键下分别记录、同键重发幂等。
回执的键在一轮之内去重:外环打回之后,同样的结果、同样的说明是新的一次回执,不当成重发。
一个键只代表一件事:已用于别的卡或别的种类的键被拒收,不会悄悄当成"已记录"。
到 hub 的每个 ssh 请求有总时限(`OLP_SSH_TIMEOUT` 秒,默认 60):连上以后卡住的,到时限算没有连上,
命令退出码 75,原样重跑即可。
`card dispatch` 重试使用同一幂等键时会核对单元、标题、正文、角色、避让项和关联卡。
指定窗格时必须与原派单一致。Markdown 重试可省略 `--wake` 只查询原卡号，已结案或已转入收件箱的卡不会再次唤醒。
同键内容冲突返回 1。确实要另派一张卡时使用新键。正文里像卡号、签名判词、角色行或提问的示例会自动加围栏。
手写 `board append` 仍接受原始 Markdown。卡号和键只认围栏外完整记录，围栏未闭合时拒绝追加带键或自动编号的条目。

派卡与唤醒(`.spec/task-olp-delivery-wake.spec.md`):`card open --unit U --pane <窗格>` 写进日志
就是送达;单元用 `remote inbox [<窗格>]` 看还没领取的卡(`body` 是卡的全文,`next` 是接下来的
领取与回执命令)，按 `next.claim` 里的 `remote progress <N> claimed --attempt-seq <S>` 领取。
`pickup_only` 只补领取确认，禁止再次执行。`snoozed` 等待到期。`manual_review` 请操作者核对资源、签批和依赖，禁止自动重放 GO_ONCE。详见[待核对任务](OLP_SCHEDULING.md#重启与人工核对)。
即使尚未领取原卡，打回也会产生新的 `attempt_seq`。上轮的通知和失败记录不会抑制新一轮。`--notify` 按轮次发送 `returned`，返工说明从 `remote inbox` 的 `returned.text` 读取。
`remote watch <窗格>` 是单元上的值守(不是 agent):有新卡且 agent 空闲时往窗格发一句
固定短句"有新派卡,请执行:octoloop remote inbox <窗格>,再按输出里的 next 领取、办理、回执",
不带卡的内容。窗格里是 herdr 跟不上的 agent(如 Kimi Code:一开始工作就改掉进程标题)时加 `--typed`:herdr 不肯发话而窗格没被挡住时,值守自己把短句敲进去,看到屏幕回显才按回车,那一行离开输入框才算送达。发话后 agent 开始工作才算提醒过;没接住的隔 `--retry` 秒再发一次,连续两次没接住就
不再追发。窗格被对话框或审批挡住(herdr 报 `blocked`)时不往里打字;持续接不了卡就向 hub
上报 `progress <N> undelivered`,外环的 `olp inbox` 会把这张卡列出来并写明"送达失败"。
已领取的卡 `--follow-up` 秒(默认 900)没有新进展、窗格又空闲时,说明主持停在了半路:值守发一句
"已领取的卡 #N 还没有回执,而这个窗格已经空闲:请接着办理…",同一张卡没有新进展时最多发两次。再过一个催办周期仍未响应时，向 Hub 补记一次 `alert`，告警本身不会重置静默时钟。`remote inbox` 的输出里 `held` 列出这些已领取未回执的卡。
断线后可用 `octoloop remote inbox --reconcile FILE [--write-state NEW]` 核对整个单元的持有人、派单轮次与游标。命令不写 Hub，不触发任务。冲突退出 3，断联退出 75，均保留原游标。参见[断线后核对](OLP_SCHEDULING.md#断线后核对)。

`remote inbox` 带窗格时只给派到这个窗格的卡;不带窗格时给本单元全部的卡,包括派卡时没有指定窗格的
(主持是人时用这个)。被外环打回的卡带 `returned`（返工说明），只会出现在 `held` 或 `items` 其中一处;值守看到它,不等
`--follow-up`,窗格一空闲就发一句只带编号的短句请它返工。
`remote watch … --notify <命令>`:有新派卡、卡被打回、已领取的卡静默过久时各执行一次这条命令,短句从
stdin 给它(`OLP_NOTIFY_KIND` 是 `new`/`returned`/`quiet`/`manual_review`,`OLP_NOTIFY_CARDS` 是卡号),用什么通知由
命令决定。带 `--notify` 时可以不给窗格:`remote watch --notify <命令>` 只通知、不往任何窗格发话。
内环用 `ask_outer` 提问时,提问服务(`olp ask mcp`)在 `store = log` 的单元上自动运行
`remote question ask|answer|timeout <提问id>`,把提问和它的结局记进 hub 的日志:外环值守看到
`asked` 事件就叫醒外环,外环用 `olp ask list|show|answer <单元>` 作答。

### 迁移对账和读取历史

```bash
octoloop board import source.md --to shadow --dry-run --verify-parity --json
octoloop board import source.md --to shadow --verify-parity --json
octoloop log tail shadow --after-seq 0 --limit 100 --json
octoloop log lookup shadow --card 42 --json
octoloop log lookup shadow --key daily:2026-12-16 --json
```

`--to` 指向新日志。报告列出源文件 SHA-256、卡数、事件数、键数、时间未知数、
`parity`、`differences` 和 `written`。严格模式在写入前核对收件箱、领取与送达失败、
待答问题和复验判词。发现重复键、歧义或差异时返回 5。写入后再回读核对，
若此时失败则保留源板和目标日志待查。默认只处理活板。`--lossless` 会保留原板并校验历史映射，每份归档须通过 `--archive FILE` 显式指定。
仅信任带时区的明确时间。导入时刻保存在 `ts`，可识别的原始时间保存在 `data.source_ts`。
时间未知时不会依据导入时刻判定过期。没有明确分隔的长正文无法按日报自动拆分，应单独核对。
未围栏的 `## ` 或 `### ` 子标题会结束原卡区块。如果卡键落在子标题后面，严格导入可能返回 5。
对照 `differences` 的源行检查归属，只在副本中整理示例围栏或键的位置，核实原始信息后再对账，避免强行导入。

`log tail` 每次返回一页，包含 `log_id`、`archive_upto`、`head_seq`、`events`、`has_more`、
`next_seq` 和 `next_cursor`。每个读者在处理成功后单独持久化最后两项，
下一次用 `--after-seq <next_seq> --cursor <next_cursor>` 续读。空日志从 0 开始，省略空游标。
游标校验首事件与上次确认位置的事件，压缩后自动从原始分段补读。它不校验已确认的全部历史内容。
缺段、序号越界或游标不符时返回 4，JSON 中 `gap=true`。保留原游标并核对归档，
避免从最新位置跳过事件。并发压缩时会重新读取快照。基线持续变化时返回 75，JSON 中 `retryable=true`、`gap=false`，使用原游标重试。
`log lookup` 按键、卡号或代次过滤，必须为每个筛选条件分别保存进度。存在下一页时从本页最后一个命中继续。
已经扫到末尾时，即便没有匹配项，也会返回对应 `head_seq` 的 `next_seq` 和摘要。
两条命令的 `--limit` 默认 100，范围为 1 到 10000。

日报与交接独立写入，例如 `octoloop log note shadow --key daily:2026-12-16 --json < report.md`。
可用 `--card N` 添加关联。同键、同关联、同正文重试返回最初的序号，归档后同样有效。键与另一份内容冲突返回 1。
消息正文在渲染时放入代码围栏，里面的标题、ACK 和签名不触发卡片状态变化。

### 查看日志和监听状态

```sh
octoloop log status ./events --json
octoloop watch list --json
octoloop watch list --session nightly --json
octoloop watch status "$id" --json
octoloop watch stop "$id" --json
```

`log status` 只读检查在用日志。`head_seq` 是已写入的最高序号，全部事件已归档时也不会回到 0。
`active_events` 是当前仍需回放的事件数，`active_bytes` 是 `base_bytes` 与 `segment_bytes` 之和，
不含归档目录。`archive_upto`、`archived_cards`、`last_compaction_at` 分别记录归档边界、归档卡数和基线生成时间。
`local_watchers` 只统计本机登记且直接监听该日志的常驻实例，登记表忙或无法读取时为 `null`。
Dashboard 的 `storage` 输出同一组字段，`oldest_inbox_activity_at` 输出收件箱中最早的已知末次活动时间。
要查完整归档是否连续，使用 `log history`。`readers.lag` 按注册名给出已核验的读者落后量。`subscriptions`、`outstanding` 和 `compactions` 分别报告订阅、待处理事件和本机压缩统计。

`board watch`、`outer watch`、`remote watch` 和 `relay watch` 会登记常驻实例。
`watch list` 输出的 `id` 对应一次启动，`watch stop` 请求该实例在完成当前操作后退出。
收到 `stopping=true` 只表示已请求停止。实例退出后 `watch status` 返回 1 和 `running=false`，旧编号不能停止新实例。
登记目录由 `OLP_WATCH_DIR` 指定，默认使用 `~/.octos/outer/watch/running`。
`OLP_WATCH_SESSION` 可区分会话，默认 `default`。`board watch` 与 `outer watch` 可以用 `--session` 覆盖它，
后者还用该参数选择 herdr 会话。令牌与通知命令不写入登记记录。

同一会话的相同监听重复启动返回 75。一次性 `--once` 任务不登记，仍与常驻任务共用游标独占锁。
同一游标已被占用时返回 75，文件损坏时返回 4 并保留原件。外环保存序号及事件摘要，发现日志已换或游标越界时停止。
通知和本地游标写入是两个操作，若通知已发而保存进度失败，先核对通知记录再重试。

### 外部保护与归档

外部资源管理器可以定期原子更新以下格式的 JSON 文件。过期时间由资源管理器提供。

```json
{"version":1,"expires_at":"2026-12-17T09:00:00Z","cards":[42],"keys":["daily:2026-12-16"]}
```

`OLP_PROTECT_MANIFEST` 环境变量指定项目清单的文件路径。空字符串相当于未设置，显式的 `--protect-manifest` 依然生效。`board archive` 和 `log compact` 可以用
`--protect-manifest FILE` 追加清单，取两份的并集。外环自动压缩继承环境配置。
声明的文件缺失、格式错误、已过期或保护集合在检查期间改变时停止归档。
未指定清单时沿用既有规则，不会自动发现外部锁。资源管理器应把 KEPT、释放尚未确认或授权未决的卡和消息列入保护范围。
v1 只约束归档。v2 增加资源、观察和授权，支持派单与 `exec` 校验。设备锁和外部授权仍由站点维护。

```bash
octoloop log compact shadow --keep-hours 72 --keep 10 --protect-manifest protect.json --dry-run --json
octoloop board archive source.md --keep 10 --protect-manifest protect.json --dry-run --json
```

JSONL 的 `--keep-hours` 与 `--keep-days` 二选一。Markdown 可用 `--keep-hours` 保护近期和时间不明的记录。归档结果中的 `cards_protected` 列出清单直接保护的卡号。
Markdown 的 `board archive --json` 返回此次涉及的卡号、是否替换和 `before`、`after` 两个文件边界。
其中 `file_id` 在 Unix 上由设备号和 inode 组成。`bytes` 是整个文件长度，`end_byte`、`end_line`、
`prefix_sha256` 只计算到最后一个换行符。试运行的 `after` 为空。只有旧读者确认处理完原边界、写入者暂停且新边界验证通过，
才能把该读者切到新位置。已注册的读者按 `reader pause` 和 `reader resume` 协议分别确认。未注册的旧游标仍须由站点交接。

Markdown 只归档已结案的卡，并保留最近 `--keep` 张。给出 `--keep-hours` 后，`board note` 产生的消息单独按时间窗归档。
可选的 `--if-over-lines N`、`--if-over-bytes N` 在任一阈值达到时执行，均须为正整数。
`--json` 返回 `threshold_met`、`lines` 和 `retained`。后者列出保留窗口外仍被保护的已结案卡及首个原因，
包括外部清单、未完或跨卡提问、没有明确起点的带键消息、最后一行未写完。没有键或边界的旧正文仍需人工确认归属。

追加与归档使用实际目标路径的写锁。归档另锁定历史文件，拒绝悬空链接、多个硬链接和锁文件冲突。
缩板前核对卡片、ACK、进度、幂等键和待答问题。返回 4 时先检查诊断、并发改动和清单，
重试会核对先前复制的正文。`board watch` 按完整命中行和出现次数识别缩板后的新增通知，
命中时返回 0，`--until-settled N` 在卡已经结案时返回 3，`--timeout 秒` 到期返回 124。
传入日志目录会提示使用 `log tail` 并返回 2。`--harvest` 每次运行默认限时 60 秒，
可通过 `OLP_CMD_TIMEOUT_MS` 设置，且不超过本次监听剩余时间。需要可恢复的消费进度时使用 `log tail`。

## 2. 命令一览

### 2.1 起步

| 新命令 | 现在的入口 | 在哪运行 |
|---|---|---|
| `olp init [目录]` | Rust(`src/olp/init.rs`),原 `scripts/olp-init.sh` | 任意 |
| `octoloop skill install --agents` | Codex 与 agy 共享的入口和规程 | 任意 |
| `octoloop skill install [--to F \| --print \| --home-only] [--force]` | 兼容入口 | 任意 |
| `olp doctor [--repo R]… [--work W]… [--remote hub] [--json]` | Rust(`src/olp/doctor.rs`),原 `scripts/olp-doctor.py` | 任意 |

### 2.2 黑板(board)——一块黑板文件上的操作

| 新命令 | 现在的入口 | 在哪运行 |
|---|---|---|
| `olp board append [--key K] <板>` | Rust(`src/olp/append.rs`),原 `olp-board-append.sh` | 黑板所在机器 |
| `olp board note <板> --key K [--card N]` | `src/olp/notes.rs` | hub |
| `olp board recover <板> [--check \| --restore]` | `src/olp/transaction.rs` | hub |
| `olp board import <板> --to <目录> [--lossless] [--archive FILE] [--dry-run] [--verify-parity]` | `src/olp/import.rs` | hub |
| `olp reader register/status/tail/ack/pause/resume/unregister PATH [NAME]` | `src/olp/reader.rs` | 存储所在机器 |
| `olp watch subscribe/serve/poll/ack/unsubscribe PATH …` | `src/olp/subscriptions.rs` | 存储所在机器 |
| `olp resource status [--protect-manifest FILE]` | `src/olp/protect.rs` | 本机 |
| `olp resource handoff init / refresh / prepare / hold / release` | `src/olp/protect/handoff.rs` | Unix 站点管理者，prepare 在 Hub 运行，详见[交接流程](OLP_RELIABILITY.md#独占资源交接) |
| `olp exec check/issue/run/status/revoke …` | `src/olp/execution.rs` | 受信执行机 |
| `olp board inbox <板> [--units] [--json] …` | `olp-inbox.py` | hub |
| `olp board archive <板> [--keep N] [--keep-hours N] [--if-over-lines N] [--if-over-bytes N] [--protect-manifest FILE] [--dry-run] [--json]` | Rust(`src/olp/archive.rs`),原 `olp-board-archive.py` | hub |
| `olp board watch <板> <token> [--timeout 秒] [--until-settled N] …` | Rust(`src/olp/sentinel.rs`),原 `olp-watch-board.sh` | hub |
| `olp board summary --board <板或日志目录> [--repo R] [--json]` | Rust(`src/olp/summary.rs`),原 `olp-summary.py` | hub |
| `olp id alloc …` | Rust(`src/olp/append.rs`),原 `olp-id-alloc.sh` | 任意 |
| `octoloop policy shadow stall\|dispatch --replay FILE (--policy CMD \| --policy-crate DIR) [--batch N] [--json]` | 离线比较策略，不写事件 | 隔离环境 |
| `olp board stall <日志目录> [--quiet 秒] [--policy 命令 \| --policy-crate 目录] [--json]` | Rust(`src/olp/stall.rs`) | hub |
| `olp log compact <日志目录> [--keep-days 14 \| --keep-hours H] [--keep 10] [--if-over MiB] [--protect-manifest FILE] [--dry-run] [--json]` | Rust(`src/olp/compact.rs`) | hub |
| `olp log status <日志目录> [--json]` | Rust(`src/olp/compact.rs`) | hub |
| `olp watch list [--session 名称] [--json]` | Rust(`src/olp/watcher.rs`) | 本机 |
| `olp watch status <实例号> [--json]` | Rust(`src/olp/watcher.rs`) | 本机 |
| `olp watch stop <实例号> [--json]` | Rust(`src/olp/watcher.rs`) | 本机 |
| `olp log note <日志目录> --key K [--card N] [--json]` | Rust(`src/olp/append.rs`) | hub |
| `olp log tail <日志目录> [--after-seq N] [--cursor HASH] [--limit N] [--json]` | Rust(`src/olp/compact.rs`) | hub |
| `olp log lookup <日志目录> [--key K \| --card N] [--generation N] [--after-seq N] [--limit N] [--json]` | Rust(`src/olp/compact.rs`) | hub |
| `olp log history <日志目录> [--card N] [--json]` | Rust(`src/olp/compact.rs`) | hub |
| `olp remote usage <N> [--in N] [--out N] [--cost 美元] [--seconds 秒] [--model M] [--key K]` | Rust(`src/olp/client.rs`) | 单元 |
| `olp log metrics <日志目录> [--since 日期] [--until 日期] [--by unit\|impl\|week\|cluster] [--cards] [--json]` | Rust(`src/olp/metrics.rs`) | hub |
| `olp log symptoms <日志目录> [--window 7] [--min-cards 5] [--now 时刻] [--record] [--json]` | Rust(`src/olp/symptom.rs`) | hub |
| `olp tune list\|set\|revert\|replay\|auto <日志目录> … [--unit 单元]` | Rust(`src/olp/tune.rs`) | hub |

`log compact` 在写锁内核对回放结果。关联事件中只要有一条时间未知或还在保留窗口内，整张卡就会保留。
投递待领取、回测依赖、上级交付未完成、问题待答以及外部清单也会影响保留结果。
`--json` 的 `retained_by` 分项统计保留原因，可能重叠。`log history <目录> --card N` 可看原始记录。
新基线带 SHA-256，旧基线仍可读取。在用日志回放会核对基线、序号和保留数量。
试运行也会检查已有归档的分段边界。`upto` 始终指实际归档边界，试运行或没有新增归档时保留原值。
压缩先同步候选文件，复核保护清单后再替换基线。已发布基线但分段搬移中断时，重试压缩会继续搬移。
发现基线缺失而归档仍在、基线损坏或归档缺段时，先保留现场核对历史，避免重置序号。

`outer watch` 的自动压缩参数如下。时间与事件数条件可单独触发检查，未设置时沿用容量判断。

| 环境变量 | 默认值 | 用途 |
|---|---|---|
| `OLP_LOG_COMPACT_MIB` | 32 | 在用容量阈值，设为 0 关闭全部自动压缩 |
| `OLP_LOG_COMPACT_MAX_EVENTS` | 0 | 在用事件数阈值，0 关闭此条件 |
| `OLP_LOG_COMPACT_INTERVAL_SECS` | 0 | 周期检查秒数，0 关闭此条件 |
| `OLP_LOG_COMPACT_KEEP_DAYS` | 14 | 保留天数，与小时设置互斥 |
| `OLP_LOG_COMPACT_KEEP_HOURS` | 未设 | 保留小时数，允许明确指定 72 |
| `OLP_LOG_COMPACT_KEEP` | 10 | 保留最近了结的卡数 |

容量触发还要求在用字节数至少为基线的两倍。成功检查后，下一次按容量或数量触发需要对应值至少增长 25%。
周期检查不受增长限制。保护清单失效时保留现场，恢复后可以重试。参数无效时值守仍会通知，但停用本次进程的自动压缩。

单元自报的用量(`usage` 事件)和外环值守记下的单元状态变化(`unit_state` 事件)也进指标:汇总里有
自报用量一行(几张卡报了、token、费用、耗时),每台单元有一行可派时间(处在正常状态的时间占比)。
命令的输出被读的一方提前关掉(如 `… | head`)时安静结束,退出码 141。
`log metrics`(`.spec/task-olp-log-metrics.spec.md`)从完整历史算交付指标:每张卡一行(`--cards`),
时间按事件切成等认领、单元在做、等外环裁决三段,另数打回、阻塞、告警与单元提问;时长给中位数
与 90 分位。只读,是诊断不是考核。外环的裁决(采认、打回、作废、搁置)按写事件的是人、agent
还是工具分开数:事件的 `who` 字段(`.spec/task-olp-log-who.spec.md`)由命令上面的进程判断(claude、
codex、kimi、octoscode 的界面是 agent;连着终端又没有 agent 的是人),也可以用 `OLP_ACTOR_KIND`
(`human` / `agent` / `tool` / `none`)、`OLP_ACTOR_AGENT`、`OLP_ACTOR_MODEL` 明说;模型只在明说时记,
说不清的不记。它是自报的记录,不是权限。

`log symptoms` 与 `tune`(`.spec/task-olp-log-evolve.spec.md`)把指标接成闭环:一个指标连续两个
窗口都比基线差、且有足够的卡,才是症状,带着说明它的卡;`--record` 记进日志(外环值守每天自己
记一次,并唤醒外环)。`tune` 管随使用调整的阈值——`review_backlog_max`(等外环裁决的卡到这么多
张就不再派新卡,默认不限,`card dispatch --allow-backlog` 放行)与 `follow_up_after`(单元认领后
静默多久提醒主持,默认 900 秒,随收件箱下发给单元值守)——值是日志里最后一条 `tuned` 事件:
`set` 要写原因,`revert` 撤回,`replay` 回放换一个值历史会怎样,`auto --apply` 按症状一次试改
一处,之后派出的卡够数时对冲指标变差就自动撤回、否则保留。外环值守只在 `OLP_TUNE_AUTO=1` 时
自动调;默认关。

`board stall` 逐卡检查本轮最后一次有效进展，其他任务的活动不会刷新计时。`stalled` 表示有卡需要提醒，`cluster_silent` 单独报告集群整体静默。内环工作心跳只有在能够确认对应的卡时才延后提醒。外环待办始终单独计时。心跳失联时不靠旧心跳证明有人在工作。同一段沉默最多报三次。`--peek` 只查看本次本应报告的卡，不扣次数。

未设 `--quiet` 时取 `olp tune` 的 `stall_quiet`，默认 600 秒。`follow_up_after` 与 `stall_quiet` 均可单独设置，例如 `olp tune set <日志> stall_quiet 14400 --unit city-b --reason …`。值写 `none` 取消。单元的停滞门槛优先于全局值。

`--samples` 可记录判定，`--replay` 在已有样本上重算。可用 `--policy` 指定命令，或在启用 `relax` 的构建上用 `--policy-crate` 运行源码。`--shadow-outbox` 只采集内置判断的脱敏输入和结论。用 `octoloop policy shadow` 在独立进程离线对照。参见[策略说明](OLP_POLICY.md)。

### 2.3 卡(card)——派发

| 新命令 | 现在的入口 | 在哪运行 |
|---|---|---|
| `olp card dispatch <单元> --board <板> --title … [--impl A] [--review B,C] [--wake 窗格] …` | Rust(`src/olp/dispatch.rs`),原 `olp-dispatch.py` | hub |
| `olp card dispatch <单元\|auto> --log <目录> --title … [--impl A] [--review B,C] [--avoid 文本]… [--verify-of M] [--policy 命令 \| --policy-crate 目录] [--samples 文件] [--wake 窗格] …` | Rust(`src/olp/dispatch.rs`) | hub |
| `olp card dispatch --replay <样本文件> [--policy 命令 \| --policy-crate 目录]` | Rust(`src/olp/dispatch.rs`):在历史样本上离线对比选单元策略 | hub |

事件日志派卡在写锁内检查单元健康、复验资格、回测回避和可用容量。传统单元模式可由操作者显式用 `--allow-reviewers` 放宽复验方检查。窗格模式保留全部复验要求。`--avoid` 声明这张卡不能碰的内容，单元在收件箱里可以读到。使用 `--log` 时，`auto` 默认取首个符合条件的单元，启用 `least_loaded` 后优先选择负载较低的单元。`--board` 不支持 `auto`，`--pane` 和 `--wake` 也只适用于指定单元。

`--policy`、`OLP_DISPATCH_POLICY` 或启用 Relax 后的 `--policy-crate` 可以提出外部决策。策略出错默认回退，`--strict-policy` 则拒绝派单。写入前在日志锁内复核全部约束。未给 `--key` 时以不含单元号的 `dispatch:auto:<摘要>` 标识同一请求。

`--samples` 或 `OLP_DISPATCH_SAMPLES` 记录自动选择时的事实与判定，上限为 2000 行 JSONL。`--replay <样本文件>` 离线比较策略或内置规则。仅做策略试验时优先使用[离线对照](OLP_POLICY.md#让新策略先给建议)。

### 2.4 单元(unit)——登记、心跳、健康

| 新命令 | 现在的入口 | 在哪运行 |
|---|---|---|
| `olp unit register\|set-state\|status\|check [--expect-nonce N]\|where …` | Rust(`src/olp/unit.rs`),原 `olp-unit.py` 同名子命令 | hub |
| `olp unit receive [--unit U] [--expect-nonce N]` | Rust,原 `olp-unit.py receive`(校验 `sent_at` ≤ 120s 偏差与防重放) | hub(ssh 强制命令) |
| `olp unit heartbeat --unit U [--pane-state FILE] [--require …] [--nonce N] [--strict-codex] [--cluster <日志目录> [--duty-project <项目>]]` | Rust,原 `olp-unit.py heartbeat` | 单元 |
| `olp unit panes [--json] [--strict-codex]` | Rust(`src/olp/unit.rs`):只读列出本机 herdr 内环窗格(状态、权限、是否需关注) | 单元 |
| `olp unit host --pane <窗格> \| --label <标签> … -- <主持的启动命令>` | Rust(`src/olp/unithost.rs`,新增):主持的窗格里没有程序时重新启动它并送接班提示 | 单元 |

登记文件与心跳文件的格式不变,hub 换二进制不用重新登记。
`olp unit panes [--json]` 严格只读(绝不杀死或改动窗格):按 `herdr agent list` 与启动权限检查
汇总本机内环窗格数量(`total`/`working`/`idle`/`done`/`blocked`/`other`)与逐窗格的
`pane`/`kind`/`status`/`permission`/`attention`(`idle`/`done`/`blocked` 或被项目策略禁用的窗格标为需关注,被禁用的窗格的 `permission` 标为 `disallowed`);0 个窗格也退出 0,参数错误退出 2,`herdr agent list` 失败退出 1。
心跳的 `full` 权限检查同时支持 Pi 执行器(从 `${OLP_PI_LAUNCH_DIR:-~/.octos/outer/pi-launch}/<pid>.json`
读取启动记录,校验 `pi_dir`/`PI_CODING_AGENT_DIR`、生产白名单参数、`--session` 首行 `cwd` 与
`${OLP_PI_AGENT_DIR:-~/.pi/agent}` / 项目 `.pi/` 工具门控,配合 `PI_OK_EXT` / `PI_OK_PKG` 放行)与 Codex 严格模式
(`--strict-codex` 或 `OLP_STRICT_CODEX=1`,按生产严格启动文法支持 `--no-daemon`/`--cd`/任意位置 `resume <uuid>`/`exec`
与白名单 `-c` 键,显式沙箱/审批限制判 `sandboxed`,其余判 `unknown`)。心跳插件巡检名一律带 `plugin:` 前缀,hub 要求必选内置项 `disk`、`full` 与 `agent`/`serve` 齐备,`receive` 在每单元锁内按 `sent_at`(±120s)与 `nonce` 防乱序与重放。
**Antigravity 内环。** 按 [Google 条款第 6 条](https://antigravity.google/terms/)与[官方 FAQ](https://antigravity.google/docs/faq/)（2026-12-18 核对），允许把完整任务交给本人登录、未经修改的官方 CLI。支持 `agy`、`antigravity`、`antigravity-cli` 作为实现和复验方。凭据由官方运行时管理，禁止提取令牌、多人共用个人订阅、修改运行时或转作通用模型代理。权限巡检独立执行，缺少明确启动证据时为 `unknown`，启用沙箱时不会判为 `full`。请保留项目自身的生产审批与资源授权检查。

启用[窗格容量与复核监测](OLP_SCHEDULING.md)时，用 `unit status --log DIR --json` 区分 Hub 的预留与内环报告的持有者。未启用时仍按单元派单。

`unit heartbeat` 通过 `agy login --status` 探测本地 CLI（可用 `OLP_AGY` 指定可执行文件）。只上报是否安装和登录状态，不传账号或登录输出。0 表示已登录，1 表示未登录，超时和其他退出码表示未知。已登录时，显式派卡和自动选单元都不需要提前常驻复验窗格。仅凭安装且登录未知时不自动选作 agy 复验方。已有运行窗格可作为能力证据，明确未登录仍会拒绝。
启动权限识别支持项目、附加目录、日志文件和运行模式的分隔或等号写法。`--mode auto` 本身不证明完整权限，沙箱、计划模式和参数歧义不会授予完整权限。

可在项目启动环境中设置 `OLP_DENY_AGENTS=agy,kimi` 禁用指定执行器。忽略空项和两端空白。名称以字母开头，可含英文字母、数字和连字符，最多 32 字节。非法词元会产生配置错误。hub、单元及其值守进程需使用相同配置。别名归一，单元名不参与匹配。默认不设限。策略独立于自动选单元，`--skip-health` 和 `--allow-reviewers` 不会跳过角色检查。启用时在通知窗格前复查执行器，无法辨认时停止投递。`unit host` 在重启前检查直接启动的程序名，在输入接班提示前再检查窗格中的实际执行器。任意包装脚本仍需项目自行审查。hub 的 `pre-receive` 会逐项检查实际复验署名，包括卡上未指定复验方以及额外参加复验的执行器。

### 2.4b 下级集群(relay)——把上级的一张卡拆成本地卡再交回

| 新命令 | 现在的入口 | 在哪运行 |
|---|---|---|
| `olp relay open <上级卡号> <单元> --parent-attempt-seq <上级轮次> --log <日志目录> --title <标题> [派卡选项]` | Rust(`src/olp/relay.rs`) | 下级 hub |
| `olp relay status [<上级卡号>] --log <日志目录> [--json]` | Rust(`src/olp/relay.rs`) | 下级 hub |
| `olp relay deliver <上级卡号> --log <日志目录> [--repo <工作克隆>] [--from low] [--to hub] [--base main] [--verified-by 署名] [--ack] [--dry-run]` | Rust(`src/olp/relay.rs`) | 下级 hub |
| `olp relay watch --log <日志目录> [--notify <命令>] [--auto-ack] [--once] [--interval 秒]` | Rust(`src/olp/relay.rs`) | 下级 hub |
| `olp relay init <裸仓库> --board <日志目录> --from <上级仓库地址> [--base main] [--ssh-command <命令>]` | Rust(`src/olp/relay.rs`) | 下级 hub |

一个集群可以整体登记成另一个集群的一台单元(`docs/OLP_FEDERATION.md`,`.spec/task-olp-relay.spec.md`)。
下级 hub 的主持用 `relay open` 把上级的卡拆成本地卡:就是一次 `card dispatch`,事件里多记一项
`parent`（上级卡号），并用 `--parent-attempt-seq` 保存上级收件箱的原轮次。对应关系只在下级的日志里,上级不需要知道。`relay status` 按上级卡列出本地卡
各自到哪一步:本地卡(作废的不算)全部采认即可交付;有回执 `blocked` / `wontdo` 的等主持判断。

`relay deliver` 在一个工作克隆里(远程 `--from` 是下级 hub 的仓库,`--to` 是上级的)把本地卡的
`task/<本地卡号>` 依次合进上级的 `task/<上级卡号>`,不压缩提交,经 `repo push` 推上去——两边的卡号
各管各的,不靠人改分支名。上级已有这条分支(被打回后再交付)时接着它合,所以推送总是快进。带 `--ack`
时再把本地卡的用量逐条转报到上级的卡上,并回执 `done`,证据由本地卡的回执拼成,写明每张是哪台单元、
谁回执的。交付在下级日志里记一条 `relayed` 事件;同一批本地卡不交付两次,上级打回后本地卡有了新动静
(打回、重做、新卡)才能再交付。没有本地卡推过分支时只回执,不推分支。合并冲突时撤销合并、退出码 1。
压缩日志(`log compact`)不归档还没交付的本地卡。

`relay watch` 是值守:上级卡可以交付时通知主持一次(`--notify`,短句从 stdin,`OLP_NOTIFY_KIND=ready`,
`OLP_NOTIFY_CARDS` 是上级卡号),本地卡回执了 `blocked` / `wontdo` 时通知一次(`held`);带 `--auto-ack`
时可以交付就直接交付并回执,失败时通知(`failed`)。`relay init` 建下级 hub 的仓库:同 `repo init`,
另加远程 `up`,只跟上级的 `--base` 分支,不带上级的 `task/*`。

下级 hub 的心跳带 `--cluster <本集群的日志目录>` 时另报集群的情况:几台本地单元、几台可派、在手几张
上级卡和本地卡;给了 `--duty-project` 时再报主审权锁有没有人持有。上级的 `unit status` 显示这些,
派卡检查据此拒绝:没有可派的本地单元、或主持不在时不派。派给这样的单元的卡不能带 `--impl` / `--review`
(内部分工由下级的主持定)。下级的单元配置里写 `cluster = <名字>`(或环境变量 `OLP_ACTOR_CLUSTER`)后,
它写到上级日志的事件在 `who` 里带 `cluster`,`log metrics --by cluster` 按它分组。

### 2.5 远程写板(remote)——单元写 hub 的黑板

| 新命令 | 现在的入口 | 在哪运行 |
|---|---|---|
| `olp remote append\|ack\|flush\|queue\|mirror …` | Rust(`src/olp/mdremote.rs`),原 `olp-board-remote.py` 同名子命令 | 单元 |
| `olp remote serve --unit U --board <板>` | Rust(`src/olp/mdremote.rs`),原 `olp-board-remote.py serve` | hub(ssh 强制命令) |

### 2.6 本地仓库与本地 PR(repo)

| 新命令 | 现在的入口 | 在哪运行 |
|---|---|---|
| `olp repo init <裸仓库> --board <板>` | Rust(`src/olp/repo.rs`),原 `olp-git-hub.py init` | hub |
| `olp repo serve --unit U --repo R` | Rust(`src/olp/repo.rs`),原 `olp-git-hub.py serve` | hub(ssh 强制命令) |
| `olp repo connect-local --unit U --repo R` | Rust(`src/olp/repo.rs`),原 `olp-git-hub.py connect-local` | 单元(单机部署) |
| `olp repo push <N> --verified-by <署名> [--attempt-seq <S>] [--force]` | Rust(`src/olp/localpr.rs`),原 `olp-task-push.sh` | 单元 |
| `olp repo status --repo R --board <板>` | Rust(`src/olp/localpr.rs`),原 `olp-local-pr.py status` | hub |
| `olp repo verify-merge before/after --repository OWNER/REPO --pr N --head SHA --receipt FILE …` | `src/olp/merge.rs` | hub |
| `olp repo promote <N> --repo R --board <板>` | Rust(`src/olp/localpr.rs`),原 `olp-local-pr.py promote` | hub |
| (内部)`olp repo hook …`、`olp repo local-pack …` | `olp-git-hub.py hook / local-pack` | 由 git 调用 |

`repo promote` 只发布 `task/N` 分支。仓库设置了 `olp.board` 时，预检和发布必须使用同一块板。复验登记与卡号、署名单元和提交绑定。卡上指定了单元时，复验登记也必须来自该单元。新登记保存完整 SHA，
旧的短 SHA 必须在该仓库唯一解析到分支头。作废后拒绝发布。真实推送使用核验过的提交，
随后读取远端分支核对结果。`--dry-run` 只做预检。发布系统可用 `repo verify-merge before` 和 `after` 分别核对仓库、PR、完整 head、预期 base、实际合并结果和祖先关系。实际合并由发布系统负责。

### 2.7 提问(ask)

| 新命令 | 现在的入口 | 在哪运行 |
|---|---|---|
| `olp ask list\|show\|answer <单元> [id]` | Rust(`src/olp/answer.rs`),原 `olp-answer.py` 同名子命令 | hub |
| `olp ask serve` | Rust,原 `olp-answer.py serve` | 单元(ssh 强制命令) |
| `olp ask mcp` | `octoloop olp-mcp-serve` | 单元(MCP 服务) |

MCP 原生写入 `OUTER_LOOP_MCP.md`。若仍有旧的 `board_append.sh`，传入同一个板路径，并核对这次调用新增的完整审计行。脚本已追加时只同步文件，仅转发时由原生写入补齐。转发脚本须在退出前完成追加。
提问无法投递时返回原始错误并保留配额，附带可能的审计错误。回答须在 `mcp/consumed/` 持久化并回读通过。归档失败时返回 `result.isError=true` 并保留原件。
成功归档后上报结案，清理或转发故障通过 `result._meta["octoloop/warnings"]` 和标准错误告知，答复原文仍然有效。残留问题只有在匹配完整消费记录时才从待答列表隐藏。处理故障前应核对消费记录，避免重复提问或执行。

### 2.8 守护(guard)——单元上的负哨

| 新命令 | 现在的入口 | 在哪运行 |
|---|---|---|
| `olp guard watch …` | `octoloop olp-runtime-watch` | 单元 |
| `olp guard forward [--include K] [--only K]` | Rust(`src/olp/forward.rs`),原 `olp-alert-forward.py` | 单元 |

`guard forward` 按单元的配置选通道:`store = log` 时告警经 `remote serve-log` 的 `alert` 请求记成
日志里的 `alert` 事件(指向本单元的卡时挂在卡上:外环值守会为它叫醒外环,`olp inbox <日志>` 与进展汇总在卡未了结期间列出它);hub 连不上的留在进程里,
守护的下一条记录到来时(以及输入结束时)按顺序补发,不必等新的告警。没写 `store = log` 时照旧往 Markdown 黑板追加一行。

### 2.9 保活(keepalive)——按平台自动选 launchd 或 systemd

| 新命令 | 现在的入口 | 在哪运行 |
|---|---|---|
| `olp keepalive doctor\|heartbeat\|install\|uninstall\|list\|render …` | Rust(`src/olp/keepalive.rs`);原 macOS:`olp-launchd.py`,Linux:`olp-systemd.py` | 单元(hub 也可) |

### 2.10 主审权锁(duty)

| 新命令 | 现在的入口 | 在哪运行 |
|---|---|---|
| `olp duty hold\|check\|lease …` | `octoloop outer-duty` | hub |
| `olp outer supervise\|resume\|install …` | Rust(`src/olp/outer.rs`),原 `olp-outer.py` | hub(外环所在机器) |
| `olp outer watch <日志目录> --pane <窗格> \| --label <工作区标签> [--once]` | Rust(`src/olp/outerwatch.rs`) | hub(外环所在机器) |

`octoloop outer supervise` 和 `octoloop unit host` 在把启动命令交给 herdr 前，先将这次尝试原子写入重启记录并同步文件与目录。
外环按项目、单元主持按会话和窗格选择参数分别互斥。所有同一目标的任务应使用同一个状态目录与同一组选择参数。
并发执行（包括 `--reset`）返回 75，读写记录失败返回 1，达到窗口内的尝试上限返回 4。
启动失败、超时或丢失回执都占用一次额度。核对实际窗格及持锁状态后，才可用 `--reset` 清空计数并重新检查。
工作区标签重复、无法确认前台进程时停止启动，新建的窗格也要检查。主审权始终由 `outer-duty hold` 的独占锁决定。

`olp outer supervise` 的留言(已自动重启、重启已暂停、接班提示未送达):`--board` 是 Markdown 黑板
时追加一行;是事件日志目录时写成一条 `note` 事件,`olp board render` 与 `olp outer resume` 都会
显示。接班提示打进窗格后要看到 agent 开始办才算送到;没看到且 agent 空闲时补按回车,最多四次。
重启成功后它还把带 `hold` 的整条命令登记成窗格的 herdr 恢复命令,herdr 重启后回来的仍是持锁的
外环;外环以 `env -u HERDR_ENV …` 启动,agent 自带的 herdr 集成在这个窗格里不生效(`docs/OLP_KEEPALIVE.md` §4a)。

外环值守(`.spec/task-olp-outer-watch.spec.md`)是"收件箱 + 唤醒"往上的那一半:日志里出现等外环处理
的事件(单元的回执、推送登记、提问、送达失败)或有卡需要停滞提醒时,在外环的 agent 空闲时往它的窗格
发一句固定短句,指向 `octoloop board inbox` 与 `octoloop board stall`。短句不带内容;外环不轮询。
静默由值守用 `board stall --peek` 询问,不占报告次数;外环窗格忙多久都不会把次数耗掉。同一段沉默
值守说一次;外环一直没去看的话,隔一个 `--quiet`(至少 60 秒)再说,最多三次。
值守不由外环自己启动:`olp outer install` 在 `--board` 是事件日志时另注册一个常驻任务
`<name>-watch`,每分钟按工作区标签找到外环的窗格跑一轮。外环死了它照常跑,接班的外环不用再启动。

### 2.11 进化环(evo)

| 新命令 | 现在的入口 | 在哪运行 |
|---|---|---|
| `olp evo harvest <repo> [--dry-run]` | Rust(`src/olp/evoharvest.rs`),原 `olp-evo-harvest.sh` | hub |
| `olp evo retro <repo> [--dry-run]` | Rust(`src/olp/evoretro.rs`),原 `olp-evo-retro.sh` | hub |
| `olp evo metrics <repo> …` | Rust(`src/olp/evometrics.rs`),原 `olp-evo-metrics.sh` | hub |
| `olp evo index <repo>` | Rust(`src/olp/evo.rs`),原 `olp-evo-index.sh` | hub |
| `olp evo skeleton <FLAW-NNN.md> [--out F]` | Rust(`src/olp/evo.rs`),原 `olp-evo-spec-skeleton.sh` | hub |

### 2.12 行为证据互审(review)

| 新命令 | 现在的入口 | 在哪运行 |
|---|---|---|
| `olp review init\|freeze\|challenge\|cross\|status\|classify …` | Rust(`src/olp/reviewevidence.rs`、`reviewclassify.rs`),原 `olp-review-evidence.py` | 任意 |
| `olp review cargo …` | Rust(`src/olp/reviewcargo.rs`),原 `olp-review-evidence-cargo.py` | 任意 |
| `olp review monitor …` | Rust(`src/olp/reviewmonitor.rs`),原 `olp-review-monitor.py` | 任意 |

### 2.13 只读全景监控台(dashboard)

| 新命令 | 现在的入口 | 在哪运行 |
|---|---|---|
| `olp dashboard --log <目录> [--units-dir <目录>] [--bind <host:port>] [--interval <秒>] [--stale-after <秒>] [--duty-project <目录>] [--outer-agent <名称>] [--auth <user:pass>]` | Rust(`src/olp/dashboard.rs`),零额外依赖纯 tokio HTTP/1.1 + SSE | hub |

- **严格只读**:直接无锁读事件日志与单元登记/心跳文件,绝不写入 `--log`、`--units-dir`、任何锁文件,也不调用 `herdr`。
- **大外环主控识别**:按优先级解析主控 Agent(`outer-duty` HELD 持锁者 → `--outer-agent` / `OLP_OUTER_AGENT` → 最近外环事件 `actor` → `未识别`),并在快照 `outer` 与拓扑 Tier-1 / 顶栏突出展示。
- **路由**:`GET /`(内置面板 HTML)、`GET /api/snapshot`(完整 JSON 快照)、`GET /api/stream`(SSE 实时推送 `event: snapshot` + 每 15 秒 `: ping`)。
- **鉴权** 推荐安全注入环境变量 `OLP_DASHBOARD_AUTH`，兼容选项 `--auth <user:pass>` 会在进程列表暴露凭据。启用 HTTP Basic Auth(覆盖所有路由,未通过返回 `401` + `WWW-Authenticate: Basic realm="OctoLoop"`);绑定非回环地址且未配鉴权时在 stderr 给出告警。
- **端口**:默认 `127.0.0.1:7788`,支持 `:0` / `127.0.0.1:0` 随机端口,启动后向 stdout 输出实际 `http://<addr>/`。

## 3. 写进系统里的命令

优先使用 `octoloop` 的绝对路径，便于 git 钩子、保活任务与 ssh 强制命令在精简 PATH 下运行。
`octoloop doctor --json` 可检查工具路径、受管钩子、心跳与默认安装卡、写板和监听入口中的旧脚本引用。可执行文件缺失时需要重新接线。
单元唤醒后运行 `octoloop remote mirror` 同步镜像。

## 4. 已定的选择

- 按对象分组;最常用的三个另有顶层别名:`olp dispatch` = `olp card dispatch`,
  `olp inbox` = `olp board inbox`,`olp summary` = `olp board summary`。
- 单元写 hub 黑板的命令独立成 `remote` 组,不和 hub 本机的 `board append` 混在一起。
- 保活只有一个 `keepalive` 组:macOS 走 launchd,Linux 走 systemd,其他平台报错。
- `review` 纳入命令面;它的实现最后一批才换成 Rust。

## 5. 规程分发

### Codex 和 agy 共享入口

安装或升级独立二进制后运行一次 `octoloop skill install --agents`。
它把 `SKILL.md` 放入 `~/.agents/skills/octoloop/`，先核对同目录下
`references/<内容摘要>/` 中的规程和文档，再原子替换入口。
共享模式独立使用，不写 `~/.claude/`、`octoscode-home` 或旧版 `current` 链接。
它会拒绝覆盖其他来源的入口和重定向安装目录的符号链接。

`octoloop doctor --json` 的 `shared-skill` 项会对照当前二进制逐一检查入口和文档。
`ok` 表示本机内容一致，`warn` 提示入口版本或路径需要核对，`fail` 表示引用的规程包不完整或内容异常。
该检查离线运行，不查询远端版本，也不会改写安装目录。

升级时检查各客户端原有的同名入口，避免旧入口优先加载。新会话里可用
Codex 的 `$octoloop` 或 agy 的 `/octoloop`。安装 Skill 不会启动客户端、授予权限或登记会话。
会话恢复范围见[会话接续](OLP_SESSION.md)。

### 兼容入口

不带选项的 `octoloop skill install` 仍安装到 `~/.claude/skills/octoloop/SKILL.md`。
`--to <文件>` 可指定目标，`--home-only` 只记录规程位置，`--print` 只打印入口。
兼容安装解包到 `~/.octos/outer/olp-bundle/`，可由 `OCTOSCODE_OLP_BUNDLE` 指定目录。
`current` 指向最近安装的版本。兼容入口按顺序查找 `OCTOSCODE_HOME`、
`~/.octos/outer/octoscode-home` 中的路径和当前仓库根目录。
