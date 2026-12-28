# 任务依赖、验收证据与按需调度

Hub 的 JSONL 事件日志记录任务、轮次、签名、采认、调度配置和会话绑定。`task status` 与 `outer resume` 读取回放结果。下文只在隔离项目中演练。示例假定 `log` 指向 Hub 日志的绝对路径，单元已登记且心跳健康。

## 先登记依赖

每个文件放一个 JSON 对象。先登记 `build.json`，再登记依赖它的 `check.json`。

```json
{"id":"build","title":"打包候选版本","unit":"auto","priority":20,"body":"构建并交付可追溯的测试制品","required_evidence":["host","cross"]}
```

```json
{"id":"check","title":"复核候选版本","unit":"m07","priority":10,"body":"核对提交和制品摘要","depends_on":["build"],"requires_human_approval":true}
```

```sh
octoloop task add --log "$log" --plan build.json
octoloop task add --log "$log" --plan check.json
octoloop task status --log "$log"
octoloop task pull --log "$log" --dry-run --limit 3
```

一个计划可引用最多 64 个不同的前置任务。引用只能指向更早登记的 ID，因此不会形成环。优先级为 0 到 65535 的整数，默认 0。计划一经登记不可改写。改变正文、依赖、证据或优先级需另立 ID，原来的签名不能沿用。

- `waiting_for` 列出未通过的直接前置任务。`satisfies_dependencies` 表示这次采认现在能否用于解锁后继。回执、作废和单纯归档均不能解锁。
- 上游被打回或采认后撤销签批时，受影响的后继停止派发、自动唤醒、会话恢复、采认与发布。重新采认上游不会追认时间更早的下游裁决。已压缩的卡不能重开，确需重做时登记新的任务链。
- `state` 表示最近的业务状态。`assigned_unit` 给出实际接单单元，`attempt_seq` 标明执行轮次。`recorded_approval_seq` 只说明日志中有未撤销的派单签批，使用时还会验签和检查过期时间。

## 先预览，按项目决定是否启用

多人项目可选 `task pull --balance-members`。同优先级下，先选未结派单少的成员，再选距上次派单轮次较远的成员，最后沿用直接解阻数和登记顺序。未绑定申请的计划同属一个分组。仅本轮成功选择的任务占一次轮次。排序依据单次读取的任务快照，实际写入仍核对最新权限、依赖和容量。成员负载与外部作业资源用量的区别见[项目成员与外部作业](OLP_PROJECTS.md)。

默认手动模式。`task dispatch build --log "$log"` 派指定任务。`task pull` 默认只读，既不启动调度服务，也不写事件或样本。预览使用内置规则，跳过 `OLP_DISPATCH_POLICY` 选择程序，若跳过会标注 `external_policy_skipped`。实际单元、卡号和轮次以最终派单结果为准。

可选的自动调度需同时满足日志中启用 `auto` 和调用方给出 `--apply`。`configure` 本身不启动进程。

```sh
octoloop task configure --log "$log" --mode auto --max-active 2 --reason "隔离环境演练"
octoloop task pull --log "$log" --apply --limit 2
```

每轮默认最多派发一张，`--limit` 可设为 1 到 256。排序依次比较较高的优先级、当前仅等待这项工作的未派后继数量、较早的登记序号。跳过被拦的任务后继续尝试后续项。`selected` 列出本轮选择，`blocked` 给出已知阻塞原因，`deferred` 表示本轮没有继续评估或其他进程已投递的数量。预览用 `proposed_number` 表示预测卡号。

自动调度复用日常派单检查。写锁内重新核对项目配置代次、未结容量、依赖、签批、资源清单、单元健康与占用、复验资格和积压。相同任务以 `task/<id>` 保持幂等。项目上限计入所有已派单元且未结的卡，含待复验、搁置与返工。`--skip-health`、`--allow-busy` 和 `--allow-backlog` 均不能越过这个上限。打回已结卡会重新占用一个名额。

若需要前台持续轮询，可显式运行下列命令。示例最多三轮。省略 `--max-cycles` 时持续运行，直至停止或配置改变。

```sh
octoloop task pull --log "$log" --apply --follow --interval 15 --max-cycles 3
octoloop watch list --json
octoloop watch stop "$watch_id"
octoloop task configure --log "$log" --mode manual --max-active 0 --reason "结束隔离演练"
```

每个日志只允许一个持续轮询进程。`watch stop` 使用 `watch list` 返回的 `task-pull` 实例号，需在另一终端运行。也可用 Ctrl+C。配置代次改变后，原轮询进程退出并返回 5。手动模式仍可设置正数上限，0 表示不限。停用调度不会撤销已派任务。

## 交付和签署证据

`required_evidence` 可列最多 64 个不同的证据名。名称和测试环境由站点定义，例如 `host`、`cross`、`device`。需先按[签批指南](OLP_GOVERNANCE.md)初始化受信公钥。要求人工批准的任务还须独立取得派单签名。

单元按 `remote inbox` 的当轮指令回报。如果有 Git 提交，先推送，再给 `done` 回执。主持核对测试和交叉复验产物，可将 `review` 取证结果作为候选制品。Hub 分别为每种证据生成请求。

```sh
octoloop approval challenge build --log "$log" --principal operator \
  --expires-at "$expires_at" --evidence host --environment macos-arm64 \
  --artifact "$report" > host.request
```

请求中的 `operation` 包含制品 SHA-256、证据名、环境和交付身份。交付身份包括卡号、执行轮次、回执序号以及存在时的推送序号和完整提交号。制品须为非空普通文件，最大 64 MiB。原件由站点保存。签署人应独立核对原件及其摘要、提交和实际执行环境，确认后在隔离签署机上签名。

```sh
ssh-keygen -Y sign -f "$signing_key" -n octoloop-v1 host.request
```

将原始请求与签名交回 Hub。对 `cross` 重复生成、审核、签名和登记流程。所有证据齐备后，外环才可采认。

```sh
octoloop approval record --log "$log" --request host.request --signature host.request.sig
octoloop task status build --log "$log"
octoloop card accept "$card" "已复核本轮交付及两项证据" --log "$log"
```

`attestations` 是历史证据，`accepted_evidence` 指向当前采认引用的事件。新回执、重新推送或返工会使旧证据不再匹配。签名只能证明授权签署人对指定摘要作了确认。设备实测、业务验收和目标分支合并核验仍依赖站点流程。

## 重启与人工核对

`outer resume --project "$project" --board "$log" --json` 的 `task_handoff` 按同一日志快照列出待处理的登记任务、当前轮次的会话绑定和调度配置。没有有效 R7 租约时仍可读简报，退出码为 3。绑定不能证明原进程还活着。按[会话接续指南](OLP_SESSION.md)在原机器先执行 `octoloop resume "$id" --check --json`。

当指定窗格的卡在领取前就已回执或采认，`remote inbox` 只在 `pickup_only` 列出原卡号和轮次。使用其中的 `next.claim` 补确认送达即可。补确认前归档仍会保留这张卡，监听器不会要求重做。搁置中的新卡列入 `snoozed`。打回后以新轮次提示一次返工，不会再以同一张新卡唤醒。

唤醒和会话恢复共用项目检查。Hub 每次生成收件箱时都会读取 `OLP_PROTECT_MANIFEST`，按单元、卡号、派单键和资源代次核对。即使派单时用过 `--protect-manifest`，也需要让 Hub 进程能从项目清单读取该资源。资源代次不符、处于 `HELD` 或 `KEPT`、释放证据不足、执行者被禁用、缺少当前策略要求的签批时，相关卡转入 `manual_review`。有效清单中其他不相关的单元可以继续接单。已配置的清单丢失、过期或格式错误时，无法确定影响范围，自动唤醒暂停。普通 `card open` 和 `card dispatch` 也适用这些检查。

暂停唤醒不会终止已有进程，也不改变设备上的授权。已由站点托管的操作仍由操作者按原授权和执行账本核对。`remote inbox` 只控制新投递，历史事件仍可由本单元读取。

带 `go_once` 的任务在预览和自动拉取中都要求人工核对后手工派单。Hub 将此类任务单列给新版单元，由本机 `OLP_EXEC_LEDGER` 核对。原始首次投递可以交给单元处理尚未消费的票据。已领取、返工或恢复时，须有成功的持久结果或明确撤销记录才允许自动提示。未签发、账本损坏、正在执行、结果未知等情况进入 `remote inbox` 的 `manual_review`。此处不给执行正文和领取命令。配置了 `remote watch --notify` 的单元可收到 `OLP_NOTIFY_KIND=manual_review` 提示。旧客户端不能自动处理这类任务。

对账、调度、提醒与会话恢复都不会调用 `exec run`。未声明的设备动作、外部授权以及已在运行的程序仍需站点单独约束。

## 配对试验

新日志可在初始化时用 `approval init --log "$log" --allowed-signers "$signers" --scorer judge` 固定一个独立判分人。需要至少两个不同公钥和两个具名身份。每行只有一个身份、可选的 `namespaces="octoloop-v1"` 及 OpenSSH 公钥。此模式不接受通配、别名复用、重复密钥或证书授权。判分人只签配对报告，其他人签常规证据、派单或发布。既有信任根不能覆盖，先用新隔离日志验证。

在普通任务计划中加入下列字段，摘要和基线按实际值填写。

```json
{
  "required_evidence": ["t1", "t2"],
  "paired_gate": {
    "name": "t2",
    "host": "bench-a",
    "environment": "baseline-v1",
    "baseline_head": "1111111111111111111111111111111111111111",
    "workload_sha256": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
  }
}
```

推送候选提交并回报 `done` 后，独立评测端整理原始记录。`--artifact` 传最多 4096 字节的 JSON 对象，以下为字段示例，数据仅用于说明格式。

```json
{
  "version": 1,
  "card": 1,
  "attempt_seq": 9,
  "head": "2222222222222222222222222222222222222222",
  "baseline_head": "1111111111111111111111111111111111111111",
  "host": "bench-a",
  "environment": "baseline-v1",
  "workload_sha256": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
  "pairs": [
    {"order":"AB","baseline":{"run_id":"a1","milli_tps":1000,"p95_us":100},"candidate":{"run_id":"b1","milli_tps":1030,"p95_us":105}},
    {"order":"BA","baseline":{"run_id":"a2","milli_tps":1000,"p95_us":100},"candidate":{"run_id":"b2","milli_tps":1040,"p95_us":101}},
    {"order":"AB","baseline":{"run_id":"a3","milli_tps":1000,"p95_us":100},"candidate":{"run_id":"b3","milli_tps":1010,"p95_us":104}}
  ]
}
```

```sh
octoloop approval challenge "$task" --log "$log" --principal judge \
  --expires-at "$expires_at" --evidence t2 --environment baseline-v1 \
  --artifact "$report" > t2.request
```

A 是基线，B 是候选。六个运行编号互异，三对交替，`milli_tps` 为每秒输出 token 数乘 1000，`p95_us` 为预先约定的 P95 延迟微秒数。所有指标用正整数。逐对吞吐均提高，三对提升中位数至少 3%，且每对 P95 都不超过其基线的 105%，才标为通过。每次登记和采认复算签名请求中的原始报告。站点独立核对实机身份、候选、计数、时间窗和原始记录，再用隔离判分密钥签署实际结论。密钥、采样和完整原件留在受信端。合规的负收益报告也应签署，不能伪装成通过。

`card accept` 确认本轮实验交付与证据齐备。任务状态 `experiment_complete=true` 表示可供汇总，`paired_passed` 表示是否达标。后续任务用 `"after_experiments":["trial"]` 等待试验完成，允许采认的负结果。用 `"depends_on":["trial"]` 等待达标，负结果禁止直接发布。两类边均只能指向既有任务，同一条边不能兼用。`wontdo`、缺证据、签名撤销和返工均不解锁汇总。依赖汇总的发布任务仍需列出所有必需的正收益前置项。上级 Hub 要重新核对原始记录并签发绑定上级提交的证据，`relay deliver --ack` 仅传回执。

## 外部作业调度器

外部调度器可以在一个项目里承接多名成员的资源申请。例如两名成员各申请四张卡，第三名申请一张。即使三张申请都已派出，八张卡也可能全在忙，第三项在批处理系统排队。这里有三个独立的计数。

| 计数 | 决定者 | 释放条件 |
|---|---|---|
| 窗格 | Herdr 单元 | 该窗格不再承担未结工作 |
| 在途任务 | Hub 的 `max_active` | 任务结案。作业退出后尚未完成清场或验收的卡仍占名额 |
| 作业和设备 | 例如 Slurm | 外部系统分配与回收，站点提供真实实例和清场证据 |

在专用 Hub 日志中，由受信管理员登记一种无需窗格和模型的本机适配器。将下列主机名与网卡地址换成实际值。先升级全部写入方。

```sh
octoloop unit register batch --hostname broker --mac 02:00:00:00:00:10 --worker scheduler
octoloop task configure --log "$LOG" --mode auto --max-active 4
```

适配器通过本地 `unit receive --unit batch` 提交带当前时间、唯一 nonce 和真实主机身份的 v1 心跳。声明 `worker=scheduler`、`permission=sandboxed`，在 `checks` 中报告 `disk` 和 `scheduler`。不声明 Agent、窗格、复验器或模型。远端 worker 上报口不接受此模式。心跳只反映适配器状态，站点另查分区、配额、凭据和设备健康。

成员按项目协议提交资源申请。适配器核验申请，创建绑定 `request_ref`、显式指定 `unit=batch` 的计划。此入口拒绝无资源申请、指定内环、复验方或一次性授权的计划。普通派单和未指定调度器的拉取不能把任务交给该单元。

```sh
octoloop task pull --log "$LOG" --scheduler-unit batch --balance-members --limit 4 --json
# 核对预览之后才写入
octoloop task pull --log "$LOG" --scheduler-unit batch --balance-members --limit 4 --apply --json
```

`--limit` 只限制一轮的派发数。正数 `max_active` 限制整个日志，`--balance-members` 在同优先级考虑每人已有工作量。每一张派单都要再次核对当前状态。不要给调度器单元配置窗格容量。派单只生成卡和轮次，适配器仍需按项目作业协议准备、授权提交、绑定实例、跟踪结束并核销。提交结果未知时先核对原作业，切勿重发。暂停新派单可将该日志切回 `--mode manual`，已提交的作业由外部系统继续管理。

## 窗格容量与复核积压

默认沿用单元级派单。`octoloop unit status --log DIR --json` 和 Dashboard 从日志的全部未结卡计算 `capacity.backlog`，即使没有开启窗格容量也可查看。`review` 是当前轮次正在内环复核的卡，`oldest_review_seconds` 从进入复核起算，`rework` 包含内环返工与外环打回，`outer` 是等待外环处理的回执。它们与项目原先的总量和外环积压限制分别生效。

### 在隔离日志试用

先将所有写入该日志的程序升级到支持容量的版本。旧版本不会读取该文件。只对直接连接的 Herdr 单元启用，联邦和 worker 传输尚不支持此模式。每个物理窗格只分配给一个日志、一个单元。不同日志之间没有共享锁。

在 Hub 的日志目录原子放置 `capacity.json`。只有 Hub 操作者可以维护这份配置，不能接受策略或内环传来的清单。示例需要两名主持、一名实现者和一名复核者，最多同时有两张未结卡。

```json
{
  "version": 1,
  "units": [{
    "unit": "m01", "generation": 7, "max_active": 2,
    "lease_seconds": 3600, "review_backlog_max": 1,
    "tools": ["cargo", "kicad"],
    "panes": [
      {"pane":"w1:p1","role":"host","kind":"codex"},
      {"pane":"w1:p2","role":"host","kind":"codex"},
      {"pane":"w1:p3","role":"implement","kind":"codex"},
      {"pane":"w1:p4","role":"review","kind":"agy"}
    ]
  }]
}
```

用实际窗格和已获准的代理名称替换示例值。工具是 Hub 核实的能力声明，未作在线探测。`review_backlog_max` 为 0 或省略时只监测。`lease_seconds` 为 1 至 604800 秒。更换资源前先结清占用，再递增 `generation` 并重新确认两端。只有清单里的单元能接单。

在内环端维护独立的 `pane-state.json`。仅在确认没有本地任务时用空清单初始化。`synced_seq` 是最后核对的 Hub 序号。

```json
{"unit":"m01","generation":7,"synced_seq":0,"holders":[]}
```

```sh
octoloop unit heartbeat --unit m01 --pane-state ./pane-state.json
```

按既有受限通道送到 Hub。也可给心跳进程设置 `OLP_PANE_STATE` 为绝对路径。看板把 Hub 预留的 `reserved` 与本地实测的 `reported` 分开显示。主持或集成程序根据真实持有情况更新文件，例如 `"holders":[{"pane":"w1:p1","number":8,"attempt_seq":25}]`，同时将 `synced_seq` 更新为已核对且不小于 25 的序号。看板中 `Idle` 按本次可信心跳统计，`Available` 还要扣除预留和复核积压等限制。上一份心跳失效后，保留派单和进度记录，窗格状态显示 `unknown`。空数组不释放任何预留。不要从忙碌标志推测正在处理哪张卡。

在 Hub 试派一张有明确工具要求的卡。

```sh
printf '%s\n' 'Run tests' | octoloop card dispatch auto --title check --log DIR --require-tool cargo --json
octoloop unit status --log DIR --json
```

任务计划可写 `"require_tools":["cargo"]`。无 `--impl` 时选择一个 `host`，有 `--impl` 时选择同类 `implement`，每个 `--review` 角色另占同类 `review` 窗格。`--pane` 限定首个窗格。内环仍需按预留组织执行，派单不会自动启动新代理。只有最近心跳中唯一、同类、空闲且获准的窗格可用。`--allow-busy` 与 `--allow-backlog` 不绕过窗格限制，`--skip-health` 和 `--allow-reviewers` 不能用于新容量派单。

写入前在事件日志锁内重新核对分配、任务依赖、签批、资源与上限。若策略执行期间提议的窗格或代次变了，用原键重试。成功后同一请求返回同一卡号和窗格。直到外环正式结清或作废，每张卡都继续占用预留，包括交回、暂停与返工。长时间无本轮有效进度只冻结单元，重传同一心跳不能延期。核实真实进度后提交本轮进度或处理回执。不得用改代次、删配置或伪造心跳来解锁。

### 断线后核对

1. 内环先检查窗格实际持有的卡号和轮次，把真实状态写入本地文件，保留上次保存的 `synced_seq` 与 `anchor`。若是刚领取的任务，先按下文的步骤核对派单游标。把心跳送回原 Hub。不要用其他工程的心跳或状态文件。
2. 使用正常的 `OLP_HUB` 和 `OLP_UNIT_ID` 运行以下命令。范围是完整单元，不能同时传窗格名。

```sh
octoloop remote inbox --reconcile ./pane-state.json --write-state ./checked-new.json
```

3. `waiting` 可按正常流程领取。第一次领取前保存派单所在的已核对游标，领取时使用当前 `attempt_seq`。`resume` 表示本机持有者与 Hub 当前轮次一致，先查看检查点和现有进程。`confirm_only` 只补收件，`paused` 继续暂停。`needs_review` 包括持有者冲突、打回的新轮次和需要核对的一次性票据。命令只输出恢复建议，省略正文、票据与操作命令。它不发送提示、执行任务或写回 Hub。
4. 退出 0 时核对新文件后替换旧状态并重新发送心跳。`--write-state` 可省略，只创建新文件并拒绝覆盖。游标沿用事件日志的内容指纹，覆盖归档后的同一日志。首次手工建档没有指纹，必须核对工程和日志身份。换日志后不要复用旧状态文件。
5. 退出 3 时先解决争议，保留旧游标。退出 2 表示本地参数问题，4 表示无法读取有效恢复信息或不能写新文件，75 表示连接失败。上述情况均不推进游标。若已接单却没有对应持有者，正常收件箱也先放入 `manual_review`，核对完成前不自动提示执行。

### 选择自动派单规则

`capacity.json` 顶层可以增加 `"strategy":"least_loaded"`。省略时仍用 `first_eligible`，在合格单元和窗格中按名称排序。规则只在通过硬性检查的候选中选择，不调换任务队列中已有的优先级与前置依赖。指定单元的派单仍只在指定单元内选择窗格。

1. 对每台单元分别计算未结卡占上限的比例、该卡所需各角色与代理类型的窗格不可用比例，取最大值作为 `pressure_bps`。一万个基点表示 100%。例如 A 占用 1/2、B 占用 1/4，其他条件相同时优先 B。单元里与本任务无关的角色不影响该卡的窗格比例。
2. 优先压力较低的单元。同压时按复核积压从小到大、最近派单序号从早到晚、单元名排序。每个角色先选最久没有预留的合格窗格，再按名称排序。历史只看当前日志仍保留的事件。换代后重新统计窗格，压缩历史可能重置平局顺序。
3. `capacity.load.choices` 是可互换的主窗格。在线策略只能建议合格单元和其中一个主窗格，或明确暂缓。主程序固定角色、复核窗格、工具与代次。写锁下按最初选择重新核对资格和全部预留，发生竞争时原键重试。不会因其他单元负载刚刚降低而撤销已经合格的决策。
4. 先查看 `unit status --log DIR --json`、看板和[策略对照](OLP_POLICY.md)，再由 Hub 操作者决定是否切换。策略不负责释放、搬迁或抢占已有预留。改变排序规则时不需要重启现有任务。
