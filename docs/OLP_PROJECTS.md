# 项目成员、个人看板与外部作业

多人可以从各自的 Agent 提交申请。同一项目仍由一位主审决定哪些申请进入任务计划。OctoLoop 记录申请、派单轮次、外部作业、核销和最终采认。站点调度器管理队列、实际设备、资源租约和取消动作。

## 选对入口

| 身份 | 可以做什么 | 接口 |
|---|---|---|
| 成员 `member` | 提交申请，查询本人当前授权下的进度、结果和用量，申请取消 | `request send`、`request dashboard` |
| 观察员 `observer` | 查看全项目数量和累计用量，适合只读值班 Agent | `summary`、`dashboard`。无逐项明细、申请人、资源标签或制品 |
| Hub 管理员和主审 | 设置身份、审核意图、登记计划、派单、撤权和采认 | 受保护的本地 `request` 管理命令、`task`、`approval` 和 `card` |
| 受信调度适配器 | 先登记提交意图，核对实例，报告分配和终态 | 受保护的本地 `job prepare/check/record/status` |
| 人工核销人员 | 复核调度器和节点原始证据，处理未知结果或隔离状态 | 单独受控的 `job reconcile` |

一份 JSONL 日志对应一个项目和一个随机作用域。各项目独立建日志。新功能只用于 JSONL。日志、信任根和执行账本放在不会被清场的持久卷上。`project_event` 与派单使用同一把写锁。压缩保留身份、申请、回执和防重记录。已归档的裁决仍核对作业引用、执行轮次、交付版本和清场后的回执。

**信任边界在服务端。** 成员和观察员只获得独立受限入口。拥有 Hub 账号的普通 shell、日志写权限或任意命令执行权限的人可以直接行使本地权限。站点必须隔离管理员、主审、自动适配器与人工核销入口。不要给成员分发原始日志、完整 Hub 看板、适配器令牌或系统账号。模型可以提出计划，不可代签、消费凭据或自行确认清场。

## 管理员初始化

```sh
octoloop request init --project demo --log "$log" --json
octoloop request grant --subject alice --role member --expires-at "$expires" --log "$log" --json
octoloop request grant --subject duty --role observer --expires-at "$expires" --log "$log" --json
octoloop request status --log "$log" --json
```

`expires` 使用未来的 RFC 3339 绝对时间。记录返回的 `scope` 和每个身份自己的 `grant_seq`。为每个凭据固定不同的服务端入口。以下仅为命令结构，安装时用本站的常量和绝对路径替换占位符。

```text
restrict,command="/opt/bin/octoloop request serve --log /srv/projects/demo --scope SCOPE --subject alice --grant-seq N --json" PUBLIC_KEY
```

服务端只接受值为 `octoloop-request-v1` 的 `SSH_ORIGINAL_COMMAND`。独立 SSH 别名应指向固定主机和对应成员凭据。部署方禁用其他登录方式、转发、PTY 和不受信环境注入。客户端无权传入主体、角色、日志路径或授权代次。直接在本机设置环境变量只能模拟传输，不能证明 SSH 隔离已配置。

```sh
octoloop request revoke --log "$log" --subject alice --grant-seq "$old_grant" --json
```

旧入口立即失效。重新授权后重新安装包含新代次的强制命令。新授权不接管旧申请，旧编号仍保留。撤权不改写历史裁决。已运行作业仍要由适配器核对、停止和清场。

## 成员提交和跟踪

```sh
octoloop request schema --json
octoloop request send --hub demo-alice --json < request.json
octoloop request dashboard --hub demo-alice --project demo --json
octoloop request dashboard --hub demo-alice --project demo --html > my-snapshot.html
```

`request.json` 示例中的摘要仅演示格式。真实提交时对受控输入原件计算 SHA-256。Hub 只收摘要和简短说明，原件通过站点批准的制品通道送达。适配器应从实际执行输入重新计算摘要。

```json
{"version":1,"project":"demo","command":{"action":"submit","request":{"request_id":"trial-7","title":"核对候选版本的吞吐变化","input_sha256":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","resources":{"kind":"accelerator","count":2,"max_seconds":900}}}}
```

`resources` 可省略。无资源申请不能在计划里追加独占资源。标题为最长 256 字节的单行文字。载荷限 64 KiB，使用 UTF-8 JSON。拒绝额外和重复字段。不要放凭据、命令行、工作树路径或任务正文。

首次提交返回 `data.created=true` 和 `data.request_ref`。同一项目和主体下，原编号原内容重试返回相同引用，`created=false`。同号变更内容会被拒。断线后用同一编号查询，不要换号重发。其他操作沿用相同外层，仅替换 `command`。

| command | 返回 |
|---|---|
| `{"action":"get","request_id":"trial-7"}` | 当前任务、取消意图、作业阶段、结果是否可读 |
| `{"action":"list","after":0}` | 按申请登记序号分页，每页最多 100 项。用 `next` 续页，`more` 表示还有下一页 |
| `{"action":"cancel","request_id":"trial-7"}` | 记取消意图，阻止后续派发、唤醒、启动、采认和发布。已裁决的申请不可撤回 |
| `{"action":"result","request_id":"trial-7"}` | 有效采认后的轮次、交付 SHA、制品摘要和晋级结论。负收益实验可有结果且 `passes=false` |
| `{"action":"summary"}` | 当前授权可见的任务和作业汇总 |
| `{"action":"dashboard","after":0}` | 同一快照的汇总和获准的个人列表。观察员只收到汇总 |

`list` 是申请分页游标。已有申请的进度变化用 `get` 或新快照查询。HTML 在客户端生成，不起服务、不加载外部资源。撤权无法收回已经保存的快照，按个人资料保护。

## 主审把申请转成任务

主审用 `octoloop request inbox --log "$log" --json` 查看尚未处理的申请、待停止作业、清场和人工核销事项。`outer watch` 只发送固定查询命令，申请标题、个人资料和执行内容均不进入唤醒提示。`outer resume --json` 的 `task_handoff.request_inbox` 给出当前待办。值守游标记录已经送达的提醒。时间到期不产生新日志事件，适配器仍要按实际时间检查授权。

未立项的申请可由主审通过 `octoloop request decline --request-ref REF --reason incomplete --log "$log"` 拒绝。原因可选 `duplicate`、`out-of-scope`、`incomplete` 或 `unavailable`。成员用 `get` 查看 `decline_reason`。已挂到任务的申请继续走任务和作业核销流程。

从 `request status --request-ref REF --log "$log" --json` 核对归属和需求。审阅输入后，在不可变计划中写入返回的 `request_ref`。每份申请最多绑定一个任务。计划示例中的 `REF` 要替换为实际 64 位小写摘要。

```json
{"id":"bench-7","unit":"auto","title":"核对吞吐","body":"按已批准的输入和验收标准复测候选版本。","request_ref":"REF","priority":20,"requires_human_approval":true}
```

```sh
octoloop task add --log "$log" --plan plan.json
octoloop task status bench-7 --log "$log" --json
octoloop task pull --log "$log" --balance-members --dry-run --limit 3
```

标记需要人工批准的计划依照[签批流程](OLP_GOVERNANCE.md)操作。启用 `approval init --require resources` 后，声明了外部资源的成员申请也受这项策略约束。普通成员不能设置目标单元、执行程序、优先级、策略或签批。没有 `request_ref` 的旧计划保持原摘要和流程。

`--balance-members` 是单项目的可选排序。在相同优先级内按未结派单数、距上次派单或返工的轮次、当前可解阻的任务数、登记顺序选择。未链接申请的工作共享一个分组。每次真正选中才计入本轮占用，响应的 `member_load` 给出排序依据。撤销待核销的任务仍可能占用派单名额。自动派发仍需 `task configure --mode auto`、正的 `--max-active` 和 `task pull --apply`，不自动派含 `go_once` 的计划。硬件分配、公平份额、排队时限仍由外部调度器执行。

## 受信适配器关联外部作业

以下命令都在受信侧运行。适配器从站点验证过的输入中取得 `input_sha256`，从 Hub 取得当前 `attempt_seq`。先推送本轮需要验证的提交，再申请作业。

```sh
octoloop job schema --json
octoloop job prepare bench-7 --attempt-seq "$attempt" --scheduler pool-a --input-sha256 "$digest" --log "$log" --json
octoloop job status "$job_ref" --log "$log" --json
octoloop job record --log "$log" --json < observation.json
octoloop job check "$job_ref" --log "$log" --json
```

1. `prepare` 先在写锁内登记提交意图。仅收到 `created=true` 的受信调用者可尝试一次外部提交。任务、申请、计划摘要、轮次、调度域、当前提交和资源需求进入 `job_ref`。将该引用与调度器实例关联。超时、断线或 `created=false` 时先查询状态和外部证据，禁止自动发第二次提交。
2. `record` 的 JSON 见下表。`previous_seq` 必须等于上一条确认的作业版本，取 `prepare`、`record` 或 `status` 返回的 `seq`。同一回执重发只返回原序号，`changed=false`。同一版本的冲突内容会被拒绝。
3. 控制端确认排队实例后登记 `queued`。实例的 `id`、`submitted_at`、`restart_count` 共同绑定身份，重启次数只能为 0。单个项目日志内，同一调度域的旧编号未清场时不许复用。跨项目唯一性由统一调度器和受信适配器维护。
4. 节点即将启动前可做只读 `check`。写入 `running` 时会在锁内再次核对任务依赖、授予代次、审批有效期、角色策略、交付、资源数量与限时。只有首次成功响应 `new_start=true`，后续重放不能再次启动。适配器还要核对实际分配、项目归属、节点状态和本地执行权限。
5. 需要一次性执行时，计划须有一个 `resource` 绑定和一张 `go_once` 票据。`execution_sha256` 是将传给 `resource handoff prepare` 的计划文件原始字节摘要。计划限时不得超过申请限时。继续按[资源交接](OLP_RELIABILITY.md#独占资源交接)核对短期订单、资源代次和本机消费账本。作业回执不能替代物理锁或一次性授权。

### 回执格式

下面示出排队回执的形状。替换示例引用、时间、版本、观察文件摘要和实例标识后才可登记。

```json
{"job_ref":"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb","attempt_seq":17,"previous_seq":20,"observation_sha256":"cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc","instance":{"id":"720","submitted_at":"2026-12-20T05:02:00Z","restart_count":0},"observation":{"state":"queued"}}
```

| `observation.state` | 附加字段与处置 |
|---|---|
| `queued` | 首次绑定调度实例。后续每份回执均须携带相同实例 |
| `running` | `resources` 和原申请一致，`allocation_sha256` 标识已核实的分配证明。仅一次性计划提供 `execution_sha256` |
| `stop_reserved` | 成员申请取消、授权撤销或到期后，适配器用原实例和最新观察摘要登记准备撤单。仅首次确认返回 `new_stop=true`，作业进入 `stopping` |
| `unknown` | 结果不明，冻结任务。尚无实例时省略 `instance`。只准人工核销，不推定作业失败 |
| `terminal` | `outcome` 为 `succeeded`、`failed` 或 `cancelled`。成功必须有运行记录和 `artifact_sha256`，其他结果不能附制品。可附 `usage` |
| `quarantined` | 已终止但清场异常，保留现场。后续仅允许人工核销 |
| `cleared` | 各交一份 `controller` 和 `node`，格式为 `{"source":"名称","sha256":"观察原件摘要"}`。来源和摘要都须不同 |

作业状态链为 `prepared → queued → running → terminal → cleared`。排队中也可进入失败或取消终态。`terminal` 仍然占用。成员撤权、申请过期或变动时停止启动，允许记录真实的停止与清场结果。

### 如何安全撤单

1. `cancel_requested` 只记录成员意图。适配器发现 `request_active=false` 后停止启动，核实外部作业归属和实例。还没有实例时先查明是否已提交。已经结束则按真实终态登记。
2. 排队中或运行中需要撤单时，向 `job record` 提交同一调度域的绑定实例和 `{"state":"stop_reserved"}`。只有拿到 `new_stop=true` 的调用者可以尝试发送一次。外部调度器还要在发送时比对实例，单独使用可复用的作业编号有误停风险。无法核对时保留现场。
3. `stopping` 表示撤单待确认。进程重启、登记响应丢失、外部请求超时都不能重发。核对调度器终态，无法确认则登记 `unknown`，等待人工核销。撤单可能晚于正常退出，仍按真实结果记录用量。已取消的申请即便执行成功也不能采认。核实两份清场证明后才可作废。

证据冲突时由人工查阅调度器、节点和执行账本。用 `octoloop job reconcile --log "$log" --json < verified.json` 处理 `unknown` 或 `quarantined`。仅在从未绑定实例且已证实没有提交时，可把 `unknown` 核销为 `terminal` 并记录 `outcome=not_submitted`，随后仍需清场证明。已启动过的作业不能重新回到可启动的排队态。隔离作业只能补录独立的清场证据。摘要由适配器对可信原件计算，OctoLoop 只核对字段、绑定和状态顺序。独立来源、签名真实性、现场实际释放和调度端禁止提前重分配仍由站点保证。

若提交响应丢失、从未绑定实例，且历史缺失无法判明是否入队，站点可在独立审批并确认当前已无在途作业之后，以 `job reconcile` 登记 `{"state":"terminal","outcome":"unknown_settled"}`。保留原申请和全部提交记录，不填写实例、用量或产物。再通过 `job record` 附上控制器与执行节点各自的清场证明。清场只解除在途占用，历史仍然未知，站点应单列预算，不能据此记零或退款。原申请不再允许返工或重投。需要重做时使用新申请。先升级所有读取该项目事件的程序，再写入此终态。

### 采认和核算

清场后请单元使用同一 `attempt_seq` 重新回执。`card accept` 只接受成功、已清场、交付 SHA 与推送序号一致的作业，并继续执行原有的证据、依赖和签批校验。评测失败可清场后作废或按规则返工。已登记一次性作业不能复用原票据返工。遇到结果不明、未清场或隔离的作业，禁止通过返工、作废或会话恢复绕开核销。

终态可带 `usage`，例如 `{"queue_seconds":12,"run_seconds":30,"cost_usd_micros":0}`。省略费用表示没有报价。`resource_seconds` 以每轮运行秒数乘请求资源数，按资源类别汇总。`failed_cost_usd_micros` 为失败作业已知费用的子集，不能重复相加。`unit_usage` 单列单元通过 `remote usage` 自报的 Token 与美元费用。金额、时长或 Token 未报时为 `null`，合计超限会置 `overflow=true`。核算包含旧轮次，不能当成正式账单。

## 本地验证和上线边界

```sh
cargo test --locked --test olp_governance project_cases
```

测试使用独立临时项目、模拟 SSH 强制命令、临时 Git 仓库和本地生成的测试签名。上线仍需用不同身份实测 SSH 隔离和旧入口撤权，让真实适配器演练提交响应丢失、实例编号回收、排队时撤权、取消、清场失败和重启核销。现场未验证前请保持预览。启用前备份日志并升级所有读写端。旧版不识别这些治理事件，不可用它压缩写入了新事件的日志。
