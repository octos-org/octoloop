# 派单、返工与人工签批

## 用同一个入口判断能否投递

未指定单元的 `card open` 只立本地卡。带 `--unit` 时，无论是否指定窗格，使用 `card dispatch` 的参数校验、幂等键、资源清单、健康、复验能力、占用和外环积压检查。`relay open` 也走该入口。没有显式键时，相同单元、标题、正文和分工会复用原派单。如确实要另派一张，请给新键。指定 `--impl` 时须给 `--review`。旧测试或隔离沙箱没有心跳时可显式使用 `--skip-health`。资源、强制签批和代次检查始终执行。

`--policy` 是自动选单元的优选器。默认可回退到内置规则。`card dispatch auto --strict-policy` 要求提供策略，执行失败或选中不合格单元时拒绝派单。强制审批独立于优选器。

## 把结果交给正确的一轮

`attempt_seq` 取自本卡的派发或最近打回事件。它与单元内部复验的第几轮是两个数字。以 `remote inbox` 中 `items` 或 `held` 的 `next` 为准。例如卡 17 被事件 93 打回，经办人保留该通知的代次。

```sh
octoloop remote progress 17 rework 1 --attempt-seq 93
octoloop repo push 17 --verified-by m07-codex --attempt-seq 93
octoloop remote ack 17 done '修复并复验' --attempt-seq 93
```

本地 `card ack` 同样接受 `--attempt-seq`。断线重试携带原值。服务端不把旧结果补到新轮。重跑旧派单返回原派发序号，当前轮次从收件箱取得。普通卡首轮兼容未带代次的旧客户端。返工后或 `task dispatch` 登记的卡从第一轮起，遗漏、过期和未来代次均被拒收。升级先更新 Hub，再更新单元。旧 Hub 无法识别 `attempt=N` 时会拒收，客户端不会去掉代次重试。

下级集群用 `relay open 17 b1 --parent-attempt-seq 93 …` 保存上级原始代次。上级再打回时，在本地 `card return … --parent-attempt-seq 新序号` 明确绑定。合成上级交付时只使用本轮本地激活记录中确定的代次。不同代次混杂时拒绝交付。Git 接收钩子先检查再在记账时复查。若两次之间发生打回，Git 引用可能已经移动，须由主持核对，旧提交不会登记到新一轮。

`last_seq` 和 `quiet_seconds` 跟踪派发、打回、有效进度、回执和提交。监控告警、问答、用量与送达失败无法重置静默。未处理的 `returned.text` 保留至当轮进度或回执。窗格空闲时，持续两次催办后仍无进展，再经过一个等待周期上报告警。每个进展序号只上报一次。`board stall` 逐卡判断，单元只有一张进行中卡时允许工作心跳解释长构建。`cluster_silent` 单独显示总体静默。

## 在 Hub 配置受信公钥

`who.kind`、环境变量和远端自报身份只用于审计。批准事件只能在本地通过验签命令记录。站点操作员在可信 Hub 上初始化一次。日志、二进制、签名策略与私钥需要独立的写权限边界。能改写整个 Hub 或代用已解锁私钥的同 UID 程序，仍可能突破本机检查。高风险操作宜使用隔离的签署机或要求在场验证的硬件密钥。OctoLoop 不读取私钥。

受信列表使用 [OpenSSH allowed_signers](https://man.openbsd.org/ssh-keygen.1#ALLOWED_SIGNERS) 格式。用实际公钥替换占位符。初始化时绑定信任文件的绝对路径、内容摘要、项目随机标识和日志目录。替换密钥文件或搬动日志后会拒绝验签。轮换信任根需要单独运维流程。

```text
operator namespaces="octoloop-v1" ssh-ed25519 <公钥的Base64部分>
```

```sh
octoloop approval init --log "$log" --allowed-signers "$trust" --require all
```

`all` 要求该日志所有单元派单和对外发布独立签批。`resources` 覆盖绑定资源的任务和显式标记的任务。默认 `marked` 仅覆盖显式标记。若需防止直接派卡漏标，请选 `all`。启用前先处理存量未绑定任务的卡，避免其发布被拦。Markdown 旧板没有这些门禁，禁止作为受控项目的并行写入口。

## 审核不可变计划

任务可带 `depends_on`、`priority`、`required_evidence` 和 `go_once`。详见[任务依赖、验收证据与按需调度](OLP_SCHEDULING.md)。

多成员项目的 `request_ref` 绑定申请人、任务输入和资源需求，进入计划签批摘要。启用 `--require resources` 时，声明外部资源的申请也需签批。排队后启动前重新核验。外部作业成功、清场并收到同一轮次的新回执后才可采认。见[项目成员与外部作业](OLP_PROJECTS.md)。

`task add` 校验 JSON 文件并把规范化的计划和摘要写入日志，不执行正文。相同 ID 的相同计划可重试，变更计划请另立 ID。`task status` 返回待审计划。示例文件 `plan.json` 如下。

```json
{"id":"patch-17","unit":"m07","title":"核对补丁","body":"在隔离工作树执行回归测试","requires_human_approval":true}
```

```sh
octoloop task add --log "$log" --plan plan.json
octoloop task status patch-17 --log "$log"
octoloop approval challenge patch-17 --log "$log" --principal operator \
  --expires-at "$expires_at" > request.json
```

`expires_at` 使用将来有效的 RFC 3339 时间。操作员通过可信渠道核对项目、任务序号、计划内容与 `plan_sha256`、动作、撤销代次和过期时间，确认后单独在签署机执行。签名覆盖文件原始字节，包括末尾换行。

```sh
ssh-keygen -Y sign -f "$signing_key" -n octoloop-v1 request.json
```

将请求和签名交回 Hub。`record` 验签后写入签名、指纹、请求和审批事件。派单前重新验签，写锁中复核计划、批准和撤销代次。批准不会解除其他派单限制，也不能消耗或替代 GO_ONCE。

```sh
octoloop approval record --log "$log" --request request.json --signature request.json.sig
octoloop task dispatch patch-17 --log "$log"
```

`approval revoke patch-17 --log "$log" --reason '计划变更'` 使旧签批和未提交的旧挑战失效。已产生的外部效果不会回滚。发布需另行生成 `approval challenge patch-17 --promote --repo "$hub" --remote github …`，再按同一流程签名和登记。签批绑定本轮卡号、采认序号、精确提交、仓库、远端名称与单一推送地址摘要。`repo promote` 仅推送 `task/N`，最终合并仍走原有目标分支核验。

### 签批与发布使用的系统工具

会话核对和 Hub 验签、仓库核对使用 `/usr/bin/git` 和 `/usr/bin/ssh-keygen`。Linux 缺少对应工具时还会查找 `/run/current-system/sw/bin` 下的同名程序。找不到系统工具时停止核对。

签批挑战、签批后的推送和回读使用同一套 Git 环境，只读取仓库配置，忽略调用者的 `PATH`、`GIT_*` 配置覆盖以及系统和用户级 Git 配置。推送地址必须唯一且不含控制字符。请在 Hub 仓库内明确配置远端，避免依赖全局 URL 重写。需要认证时可用 `SSH_AUTH_SOCK` 和 `HOME`，或在仓库内配置可信的凭据助手。普通未要求签批的传输保留原有的认证环境。

若 `pushurl` 与拉取地址不同，签批发布会回读推送地址上的 `refs/heads/task/N`。回读使用仅供当前 Git 进程使用的临时远端，不修改仓库配置。地址被再次重写或无法核对时，推送前即停止。

## Octos 分工与冻结路径

把单元的 `OLP_OCTOS` 设为受信 Octos 二进制的绝对路径才启用登录探测。心跳只上报 `octos auth status` 的安装和登录状态，`active` 须唯一，空结果、歧义和未知状态均不能证明可用。该命令不会推理，录入生产前需单测两个模型端点。在下级 Hub 上为普通单元指定 `--impl octos-deepseek --review octos-kimi`，相应的 `--verified-by m07-octos-kimi` 必须与卡面和 Hub 准入策略相符。`octos-moonshot` 与 `octos-kimi` 是同一身份。`OLP_DENY_AGENTS=octos` 同时禁用两个提供方。普通窗格不能证明这两个模型已登录。Git 复验署名是单元的声明，独立验收仍用受信签名。上级只向集群指定交付目标。

`--avoid gateway/` 和 `--avoid 'path:docs/frozen specs'` 在 Git 接收和发布前按仓库相对路径核对。含空格的路径显式加 `path:`，否则按普通复验说明处理。拒绝绝对路径、上级目录、空段及通配符。冻结范围覆盖文件、子树及其被替换的祖先。Hub 要有 `refs/heads/main` 及共同祖先。检查最终差异和新增提交涉及的路径，包括改后回退、改名及删除。历史过大、差异超过读取上限或核对失败时拒绝交付。Git 路径检查无法证明接口语义保持一致，也不能禁止本地编辑或直接绕过 Hub 的写入。

新增具名签批可采用[配对试验](OLP_SCHEDULING.md#配对试验)。[独占资源交接](OLP_RELIABILITY.md#独占资源交接)和[会话接续](OLP_SESSION.md#octos-工作树会话)由站点分别配置。
