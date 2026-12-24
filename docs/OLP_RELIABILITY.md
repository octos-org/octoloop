# OctoLoop 归档、订阅和执行校验

这份指南面向维护已有黑板的操作者。命令使用独立的 `octoloop` 二进制。首次评估请用隔离副本和独立目录。生产侧的锁管理、设备归还、审批、合并和旧读者切换仍由站点负责。

## 一张卡和一条消息

日报、授权说明和交接使用独立消息。`--card` 只提供查询关联，不改变领取、占用、交付、验收或静默计时。消息键跨归档有效。相同键、关联和正文可以重试，改动任一内容后重用同一个键会失败。新消息不能指向已归档的桩。正文从标准输入读取，末尾的换行会被规范化。

```bash
octoloop board note board.md --key daily:42:1 --card 42 --json < report.md
octoloop board archive board.md --keep 10 --keep-hours 72 --if-over-lines 50000 --if-over-bytes 8388608 --dry-run --json
octoloop log note events --key daily:42:1 --card 42 --json < report.md
octoloop log compact events --keep 10 --keep-hours 72 --dry-run --json
octoloop log lookup events --key daily:42:1 --generation 1 --json
```

- Markdown 的 `## olp-note` 标题结束前一个任务，正文使用围栏，键标记结束消息。归档只搬走消息本身，保留标题、归档文件名、键和后接的其他内容。`--keep-hours` 选定消息窗口。省略时不搬走独立消息，卡片继续使用原有的 `--keep` 规则。行数与字节阈值满足其一即可。
- 启用时间窗口后，Markdown 卡的标题、ACK 和判词等记录须有可核实的时刻。支持带时区的 RFC 3339 时间和行末的 ` <!-- olp-ts: 2026-12-16T10:00:00Z -->`。只写日期不够。缺时刻、在窗口内、有未划界的判词后正文或仍有保护证据时保留。`retained` 和 `retained_messages` 显示原因。保留旧板原件，避免从自由文本猜测消息起点。
- JSONL 的消息可以在关联卡仍打开时独立归档。`--keep` 针对卡片。`--keep-hours` 与 `--keep-days` 二选一。`OLP_LOG_COMPACT_KEEP_HOURS=72` 可供外环自动压缩使用。未配置时继续采用原有默认值。
- 日志代次从 1 开始。压缩确实封存新序号时才进入下一代。旧版已有基线但无代次表的历史合并视作第一代。`log lookup` 至少指定 `--generation`、`--key` 或 `--card` 之一。代次可与另一筛选条件合用，键和卡号互斥。`active_generation` 给出当前代，`indexed_segments` 给出本次使用索引的分段数。
- `base.jsonl` 绑定序号范围和索引摘要。`index/through-*.json` 保存键、卡号、偏移与分段摘要。文件缺失或索引校验失败时，从原始分段顺序回放。使用有效索引时仍核对原文摘要。保留原始分段，索引不含正文。每种查询分别保管 `next_seq` 和 `next_cursor`，筛选无命中也能推进到已扫描末尾。

## 中断恢复与读者交接

Markdown 归档使用与原生写入相同的板锁，先落盘归档和待换入文件，再写 `PREPARED`，原子交换后校验两边文件、归档前缀和目录持久化结果。`<板>.olp-state/` 保存事务、读者进度和最近一次完整原件。请连同板和归档一起保管。暂不支持原子交换的文件系统会停止替换。

```bash
octoloop board recover board.md --check --json
octoloop board recover board.md --json
```

第一条只读。第二条在板锁内判定交换是否发生。未交换时撤销准备记录，已交换且归档完整时完成提交。发现外部修改时保留现场。仅当两边文件仍精确匹配未决事务时，`--restore` 可以把已交换的板恢复到先前状态。它不会回退已提交的后续写入。旧文件描述符迟到的写入会使后续原生写入停止，需核对恢复副本。

```bash
octoloop reader register events report-reader
octoloop reader tail events report-reader --limit 100 > page.json
# 业务方处理完这一页后再确认
octoloop reader ack events report-reader --receipt - < page.json
octoloop reader status events
```

只读页不会移动进度。JSONL 读者保存在 `readers.json`，确认时核对注册号、原进度、日志身份和页末摘要。压缩期间可照常按序号读取。`reader unregister PATH NAME --registration ID` 要求登记时得到的注册号。重新注册会换号，旧回执失效。

Markdown 读者使用相同的注册、读取和确认命令，`--limit` 按完整行计算。换代步骤如下。

1. 暂停外部写入。每个读者读到完整 EOF 后，用最后一页执行 `reader pause board.md NAME --receipt -`。可以用已确认至 EOF 后再次读取的空页。第一个暂停生效后，原生追加也会暂停。
2. 全部读者暂停且旧边界一致后才可归档。文件身份、代次、有效字节、行数和前缀摘要参与核对。半行不能作为换代边界。
3. 用 `reader status board.md` 查看每个读者的 `resume_receipt`，把对应对象交给 `reader resume board.md NAME --receipt -`。尚未交换时也可以按原边界取消暂停。
4. 任一读者尚未完成确认，原生追加仍被拦截。重启后只处理未确认的读者。未注册的旧文件偏移不受该协议管理，仍须在站点单独交接。

如果归档已经提交，但外部编辑器在最后一次 `resume` 前向同一文件追加了内容，仍可使用原 `resume_receipt`。系统核对换代时的文件身份、代次和完整行前缀，只把游标推进到回执中的位置。之后执行 `reader tail` 即可读取新增的完整行，半行会等到换行后再交付。文件被替换、前缀改写或截断时仍会停止确认。`PREPARED` 阶段继续执行严格的两侧校验。

## 隔离导入和原文对账

```bash
octoloop board import board.md --to shadow --lossless --archive board.archive.md --dry-run --json
```

`--lossless` 强制对账。按归档桩逐个提供 `--archive FILE`，可重复。工具依据文件名匹配，绝不按黑板正文自动打开文件。重复或缺失的映射、错误编号、冲突键、错误单元、归档损坏、未解析的标题或生命周期差异会阻止写入。历史判词保存在只供审计的 `archive_snapshot` 中，不能变成新的 ACK。`source_snapshot.data.raw` 保留原板，按来源和序号拼接 `archive_snapshot.data.raw` 可还原每份归档。审计副本可能包含敏感旧正文，应按原板的访问级别保管。

对旧板中未加围栏的非编号二、三级标题，先看 `differences`。确认为任务正文时用 `--body-heading N` 逐行指定，确认为独立段落时用 `--section-heading N`。这里的 N 为原文件行号。`--source-sha256` 可绑定先前查看过的原板摘要。标题决定会保留在报告和原件记录中。改变收件箱、签名、问题或生命周期的决定仍会被拒绝。去掉 `--dry-run` 才会写入空日志，写入前重新核对各输入摘要，完成后回读验证。原始文件继续保留。

## 每个项目一个监听服务

```bash
octoloop watch subscribe events build --card 42 --session ci --ttl 3600
octoloop watch subscribe events digest --key daily:42:1
octoloop watch serve events --interval 2 --timeout 3600
octoloop watch poll events build
octoloop watch ack events build --registration "$registration" --through "$through"
octoloop watch unsubscribe events build --registration "$registration"
```

- `serve` 在前台运行。先登记订阅，再在单独的进程中启动服务。`--once` 只处理一批。锁按规范化后的板或日志目录区分，改会话或 `OLP_WATCH_DIR` 不能重复启动。`watch list/status/stop` 可查看、停止常驻实例。
- 每个订阅从登记时的末尾开始。JSONL 按键或卡号订阅，卡订阅默认随该卡结案。Markdown 使用 `--token TEXT`，可加 `--until-settled N`。服务只统计完整行，按相同行的出现次数计数。在原生归档前先收集旧板通知，按代次选择新基线。
- `poll` 返回按批次聚合的 `notices`。`first` 和 `last` 在日志中为序号，在 Markdown 中为该代行号。`hits` 为命中数。通知不包含正文，原文通过日志或保留的相应板版本读取。处理后用同一订阅的 `registration` 和 `through` 确认。未确认的通知在重启、到期或结案后仍可取回。
- 单项目至多 256 个订阅，每个订阅至多 128 批待确认通知。队列满时保留进度，其他订阅继续处理。无法在换代前安全保存通知时停止归档。过期且没有待确认通知的记录在 24 小时后可清理。`--ttl` 取 1 至 604800 秒，默认 3600 秒。全部订阅终止后服务退出。
- `<板>.olp-watch/` 或 `<日志>/.olp-watch/` 保存私有选择器和进度。`log status --json` 和 Dashboard 展示 `readers`、`subscriptions`、`outstanding`、`compactions`。读者的指纹和落后量均按同一次历史读取核对。`readers.head_seq` 是这次读取的末序号，可能比存储快照的 `head_seq` 更新。没有注册读者时该字段为 `null`。读者摘要失败时 `valid=false`，落后量未知。`outstanding` 统计待交付、待裁决和未答问题的事件，未注明时间的条目单列。压缩统计在本地监听目录的 `metrics/` 中按项目路径隔离，记录触发条件、结果和最近一次保留原因。统计写入失败会告警，不改变压缩的返回结果。试运行不累计。

## 设备证据和一次性执行

站点锁管理器原子发布 v2 清单。下面是结构示例。实际证据、时间、代次和授权必须来自站点。`capabilities` 表示设备侧已核实的能力。

```json
{
  "version": 2,
  "expires_at": "2026-12-17T10:00:00Z",
  "cards": [],
  "resources": [{
    "id": "lab-a",
    "generation": 8,
    "mode": "WRITE",
    "state": "HELD",
    "evidence_sha256": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
    "units": ["m07"],
    "cards": [42],
    "keys": ["daily:42:1"],
    "grants": {"go-42": "PENDING"},
    "capabilities": ["native_probe"]
  }]
}
```

`resource status --protect-manifest FILE` 列出保护原因。环境变量 `OLP_PROTECT_MANIFEST` 与显式文件合并，显式文件不能替站点清单签发缺失的授权。

- `HELD` 和 `KEPT` 始终保留关联卡与键。`ABSENT` 还要求 `observations` 中至少两个独立 `source` 在同一 `generation` 给出相同的 `state=ABSENT`。每条观察含 `observed_at`、`expires_at` 和 `evidence_sha256`。有冲突或过期观察时继续保护。
- `PENDING`、`CONSUMED` 和 `UNKNOWN` 都阻止释放。只有 `COMPLETED` 或 `REVOKED` 允许进一步判断释放。清单缺失、过期或资源身份冲突时停止相关操作。未配置清单时无法得知外部锁状态。
- 未释放的资源即使没有关联卡和消息键，也可通过 `resource status --protect-manifest FILE --json` 查询。此类资源继续限制自身、关联单元和冲突授权，其他单元仍可按各自证据派单和执行。`retention_blockers` 列出无法确定历史保护范围的资源 ID。列表非空时，归档和压缩均停止。站点需补全卡号或消息键，或提供满足释放条件的证据。
- 只有已确认释放、代次未被使用且未倒退的资源可通过 `card dispatch … --resource lab-a --generation 8 --protect-manifest FILE` 分配。匹配的原派单可以幂等重试。`--skip-health` 和 `--allow-busy` 不绕过资源检查。
- 执行阶段需要当前代次的 `HELD` 写锁及绑定本卡、单元、证据和票据的 `PENDING` 授权。`OBSERVE` 不能执行写操作。OctoLoop 只读证据，设备锁的实际获取、归还、授权签发与结果对账均由站点负责。

以下为本地计划的结构示例，路径和凭据需要由受信调用方提供。

```json
{
  "version": 1,
  "id": "go-42",
  "expires_at": "2026-12-17T09:59:00Z",
  "program": "/opt/site/bin/check-device",
  "cwd": "/opt/site/work",
  "args": ["--summary"],
  "timeout_secs": 60,
  "pass_env": ["HDC_SERIAL"],
  "tools": {"PROBE": {"path": "/opt/site/bin/native-probe"}},
  "resource": {
    "id": "lab-a",
    "generation": 8,
    "unit": "m07",
    "card": 42,
    "evidence_sha256": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
    "capabilities": ["native_probe"]
  }
}
```

```bash
export OLP_EXEC_LEDGER=/opt/site/private/ledger
export OLP_PROTECT_MANIFEST=/opt/site/private/leases.json
octoloop exec check plan.json
octoloop exec issue plan.json
octoloop exec status go-42
# 只有站点已批准且允许实际副作用时才运行下一条
octoloop exec run plan.json
```

`check` 不创建账本、不启动程序。`issue` 按 ID 独占创建票据，绑定计划原始字节、程序、工作目录、工具、清单和环境值。可在计划中给出 `program_sha256` 和各工具的 `sha256`。子进程从空环境开始，按 `pass_env` 明确传递非空变量，工具通过 `OLP_TOOL_PROBE` 这样的绝对路径提供。Unix 上 `PATH=/dev/null`，不会自动调用 shell、awk 或依赖临时文件描述符。继承的加载器变量被拒绝。输出和参数正文不写入票据，业务程序应自行在获准的位置保存结果。

`run` 独占创建消费记录，同步文件和目录，核对回读、票据、清单和执行条件，再启动一次进程。只允许尚未消费的票据使用 `exec revoke ID` 撤销。`status` 区分 `PENDING`、`EXPIRED`、`REVOKED`、`IN_PROGRESS`、`COMPLETED`、`FAILED`、`SPAWN_FAILED`、`ABORTED_BEFORE_START`、`CRASHED`、`TIMEOUT_UNKNOWN` 和 `INTERRUPTED_UNKNOWN`。执行程序缺少解释器时记录 `SPAWN_FAILED`，没有子程序退出码。程序实际启动后返回 127 时记录 `FAILED` 和原退出码。消费后任何失败都不能重新执行该票。消费记录残缺、结果未落盘或父进程死亡时保留现场，先核对外部副作用。需要再次授权时使用新 ID。

在 Unix 上，`exec run` 在最终复核前启动独立的本地进程组组长。组长持有执行锁的副本，包装进程意外退出时会终止同组进程。执行超时或主程序退出时也会清理该组的后台进程。组长先异常退出时，包装进程终止同组任务并记录 `CRASHED`。缺少结果且锁仍被占用时，`status` 报告 `IN_PROGRESS`。锁已释放时再次核对结果，仍无结果才报告 `INTERRUPTED_UNKNOWN`。

需要持续运行的服务请使用单独的服务管理器。一次性计划请在前台执行，并等所有工作完成后再退出。另建会话、脱离进程组的程序及已下发的远端动作可能继续运行。维护停机前先暂停签发和启动，按票据查询运行状态，核对设备和远端结果后再归还写锁。任何未知结果均须人工对账。

同一授权域要用同一可信账本。可用 `--ledger DIR` 显式指定目录，不能覆盖已有 `OLP_EXEC_LEDGER`。账本的排他性依赖文件系统持久化和站点权限隔离。掌握写权限的调用方能够签发本地票据，请限制入口、保护程序和目录。没有资源清单的普通本地计划可省略 `resource`，不会获得任何设备权限证明。

## 升级二进制后的本地 Git 入口

`repo init`、`repo connect-local` 和 `outer supervise` 优先使用 `PATH` 中指向当前二进制的绝对路径 `octoloop`，其次兼容指向同一文件的 `octoscode`。找不到时使用运行中的二进制路径。请将包管理器的稳定链接目录加入 `PATH`。已有的钩子和远端命令不会自动更新。若它们仍指向带版本号的旧目录，请先核对原有板路径、单元和远端名，再用原参数重新执行相应的初始化和连接命令。

## GitHub 合并检查

使用已登录的 `gh` 对 github.com 发起只读查询。默认目标为 `main`，其他目标在两步中须明确使用相同的 `--base`。站点可用 `--base-sha` 再绑定已审核的目标头。

```bash
octoloop repo verify-merge before --repository "$repo" --pr "$pr" --head "$head" --receipt "$receipt" --ttl 900 --json
# 由受信调用方保管输出中的 receipt_sha256，并从站点合并操作取得实际 merge_sha
octoloop repo verify-merge after --repository "$repo" --pr "$pr" --head "$head" --receipt "$receipt" --receipt-sha256 "$receipt_sha256" --merge-sha "$merge_sha" --json
```

预检拒绝草稿、不可合并或可合并性未确定的 PR，核对仓库、PR 号、完整 head、目标分支和目标头后，独占保存带有效期的凭据。调用方要在独立可信位置保存摘要。摘要校验依赖调用方的保管，不提供签名身份认证。默认有效期为 900 秒，可选 1 至 86400 秒。凭据过期或核验期间目标变化时停止，重新查询，禁止自动重做合并。

GitHub 对 [PR 合并提交的定义](https://docs.github.com/en/rest/pulls/pulls#get-a-pull-request)随合并方式变化。复核要求 GitHub 明确报告已合并，并且实际提交与站点返回值一致。工具通过[目标引用](https://docs.github.com/en/rest/git/refs#get-a-reference)和[提交比较](https://docs.github.com/en/rest/commits/commits#compare-two-commits)核验冻结的目标头、实际合并结果、当前目标头依次可达，最后重读 PR 和目标分支。`repo promote` 继续只发布任务分支。两步之间的合并操作、冻结预签和分支保护仍由站点执行。

## 发布前复验

在允许本地回环端口、进程观察和进程组测试的独立环境运行 `scripts/verify.sh --release-check`。脚本执行格式检查、默认与 `relax` 功能的 Clippy、Rust 1.89.0 Clippy、默认与 Rust 1.85.0 的全目标测试。缺少工具链或测试失败都会返回非零，并继续报告余下检查。它不安装工具链，不迁移板，不向 GitHub 写入。

## 独占资源交接

Unix 站点可以用 `resource handoff` 在一台物理资源上维护一份 v2 清单。每台设备仅允许一个受信管理账户和一个常驻的本地 `root`，保存在不会随轮次重置的磁盘上。站点负责排他设备权限、调度器预约、硬件探针、审批和传输。文件锁只串行化同一目录的交接。其他目录、绕过站点直接占卡的程序及两台主机的本地锁互不排斥。不要向执行 Agent 开放该目录的写权限或任意 `exec issue`。一般 v2 写锁也要求只剩一个未结授权。

**1. 在设备端建站。** 先用站点锁管理器确认整机可交接。`proof` 来自两个独立的受信观察源。例如排期系统核对占用，宿主探针核对计算进程及资源回收。下例时间、名称和摘要都是占位值，实测时分别填两个原件的 SHA-256。站点保留原件，工具只校验来源、状态、代次、摘要格式和时间，无法从摘要判定实机是否空闲。

```json
{
  "resource":"lab-a", "unit":"bench-a",
  "observations":[
    {"source":"scheduler","state":"ABSENT","generation":8,"observed_at":"2026-01-01T01:00:00Z","expires_at":"2026-01-01T01:04:00Z","evidence_sha256":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"},
    {"source":"device","state":"ABSENT","generation":8,"observed_at":"2026-01-01T01:00:01Z","expires_at":"2026-01-01T01:04:00Z","evidence_sha256":"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"}
  ]
}
```

```sh
octoloop resource handoff init --root "$root" --proof "$proof" --program-sha256 "$launcher_hash"
octoloop resource status --protect-manifest "$root/manifest.json" --json
```

首次创建专用目录，固定设备、单元、观察者和执行程序摘要。在 `ABSENT` 状态下，`resource handoff refresh --root "$root" --proof "$new_proof"` 只接受同代次的新观察。刷新会使旧交接单失效。文件更新经排他锁和原子替换。站点重复初始化或跳过损坏记录会破坏互斥依据，请保留现场核对。

**2. 在 Hub 派单并对账。** 通过受限管理通道把清单原字节同步到 Hub 的 `OLP_PROTECT_MANIFEST`。声明 `resource` 和单一 `go_once` 的任务需手动派发。站点生成一份 `exec` 计划，给出唯一票据名、实际卡号、单元、资源 ID、代次、清单中的 `evidence_sha256`、固定程序摘要和绝对工作目录。此接口不推断设备能力，`capabilities` 留空。确认该程序会自行复核物理锁、赛事状态、参数白名单和硬件前提。

```sh
octoloop resource handoff prepare --log "$log" --task "$task" \
  --attempt-seq "$attempt" --plan "$plan" --protect-manifest "$snapshot" > order.json
```

交接单有效期至多 60 秒，限定首次派单且尚未回执。重新交接要重新对账。交接单本身没有签名，只能由受信管理端经已认证的通道传递。不能接受工作树或执行 Agent 提供的交接单。两机时钟要同步，站点在消费前还需确认上级未撤销批准。

**3. 设备端独占执行。** 持有整机排他锁后才执行 `hold`。指定同一计划原件，`hold` 只写 `HELD` 和一张 `PENDING`，不启动程序。立即镜像清单至 Hub，保留关联卡且阻拦新任务。用同一受信账户按需执行以下命令，每次先检查命令返回值。计划、程序或环境变化须重新审查。

```sh
export OLP_PROTECT_MANIFEST="$root/manifest.json"
export OLP_EXEC_LEDGER="$root/ledger"
octoloop resource handoff hold --root "$root" --order order.json --plan "$plan"
octoloop exec check "$plan" --json
octoloop exec issue "$plan" --json
octoloop exec run "$plan" --json
octoloop exec status "$ticket" --json
```

**4. 核销。** 只允许成功完成的执行或明确撤销的未消费票据进入清场。收回执行权限，核对站点排期与执行结果。完成后重新取得两个观察，使用原代次加一，再运行 `resource handoff release --root "$root" --proof "$next_proof"`。成功后同步 `ABSENT` 清单到 Hub。仍在执行、未消费或已过期的票据保持占用。账本缺失、执行失败、状态未知或证据不一致则保留 `KEPT` 并退出 5。仅清场证据不足时，可在确认账本正常后补新观察再核销。结果未知须人工核销，禁止重放。远端同步、现场抢锁、判定真实负载及跨机故障恢复由站点承担。
