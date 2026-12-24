# Octos 无头执行与回合恢复

用 `octoloop remote worker` 值守一个专用单元。外环在 Hub 派卡，执行器自动领取、调用 Octos、核对记录并交卷。支持 macOS、Linux 和 JSONL Hub。无头路径不依赖 herdr、Rex、Octoscode 或交互式终端。已有的交互线程走[会话接续](OLP_SESSION.md)。

## 选择单元能做的事

| Hub 的 `--worker` 模式 | 单元端参数 | 新派卡要求 | 交付 |
| --- | --- | --- | --- |
| `octos-deepseek` | `--delivery report --report-as octos-deepseek` | 不指定实现和复验方 | 一份只读报告 |
| `octos-kimi` | `--delivery report --report-as octos-kimi` | 同上 | 一份只读报告 |
| `report` | `--delivery report` | 一名实现方和另一名复验方 | 独立核对后的只读报告 |
| `push` | `--delivery push --repo "$repo"` | 同上 | 独立复验后的 `task/N` 分支及回执 |
| `off` | 停用无头执行 | 恢复普通心跳后再派卡 | 保留已有进度 |

两种身份是 `octos-deepseek` 和 `octos-kimi`，后者也接受 `octos-moonshot`。配对模式要求两者各承担一个角色。身份按本机受信任配置判定。定制网关可以把两个名字映射到同一模型，运维方需独立确认真实上游。

## 运行前

1. Hub 和单元安装同一版、包含 `remote worker` 的 OctoLoop。按[集群部署](OLP_CLUSTER.md)配置受限 SSH，单元的 `~/.octos/outer/unit.conf` 中保留 `hub` 与 `unit`。本机隔离演练可以设 `OLP_HUB=local`、`OLP_LOG` 为绝对路径、`OLP_UNIT_ID` 为单元号。
2. 单元使用独立非特权账户。将可信的 `octos` 放在绝对路径的 PATH 目录中，置于项目树之外。需要支持 `serve --stdio --solo --no-network`、OUP 的工作目录绑定、权限配置、会话回放及持久回合记录。无需 `client.json`。同一账户同时只处理一张卡。
3. 给每个使用的身份配置单独的 `~/.octos/olp/<身份>/config.json` 和 `profiles/<身份>.json`。前者含 `{"appui":{"sessions_in_cwd":true}}`。后者的 `id` 与目录名相同，`enabled` 为 true，`config.llm.primary.family_id` 分别为 `deepseek` 和 `moonshot`，`model_id` 不为空，`fallbacks` 为空。不用父配置、共享默认配置或 `OCTOS_INSTANCE_DATA_DIR`。使用仅账户可读写的普通文件，凭据通过站点的 Octos 配置提供。执行器清空继承环境，不能依靠传入个人 shell 的凭据。
4. 使用可信的模型端点和工具配置。Octos 的 `--no-network` 用于 stdio 服务，模型本身仍需访问推理端点。执行器要求工具权限为 `read_only` 或 `workspace_write`、网络为 `deny`，不会响应审批请求。用操作系统权限、容器和网络规则隔离敏感文件与生产设备。可见的代码和卡片正文会进入模型上下文，结果摘要会进入 Hub 日志。
5. `--repo` 可选用于报告，省略时只提供空工作目录和卡面。提供时仅导出已提交文件，排除本地未提交改动。快照拒绝非 UTF-8 路径、符号链接、子模块及 Octos 私有状态路径。

## 先从单模型报告开始

### 用 Kimi API 做只读任务

已有专用单元可以直接选 Kimi。先在该单元的独立 Octos 配置中确认 Moonshot API 地址、模型与凭据来源。不要把密钥写入卡面、命令行、Git 或检查点。Octos 主配置能读取个人环境中的 `KIMI_API_KEY`，不代表隔离的 `octos-kimi` 身份也能读取它。派第一张卡前，先在该身份下验证一次对云端 API 的访问。执行器启动 Octos 时设置 `OCTOS_NO_MODEL_DOWNLOAD=1`，无需下载本地推理权重。

```sh
# Hub 上选择单元模式
octoloop unit set-worker m07 octos-kimi

# 单元端处理一张卡，不提供项目文件
octoloop remote worker --delivery report --report-as octos-kimi --once --json
```

两个独立的 Kimi 会话可以验证原会话续接和只读交接。代码交付仍要求两个不同提供方，不能把第二个 Kimi 会话当作 DeepSeek 署名。

### 注册单元并持续收件

下面以 DeepSeek 为例。在 Hub 登记新单元，已有单元可用 `unit set-worker m07 octos-deepseek`。请用真实主机名和 MAC 替换示例变量。模式只影响随后派出的卡，原有人工卡不会被接管。

```sh
octoloop unit register m07 --hostname "$host" --mac "$mac" --worker octos-deepseek
```

在单元启动前台进程。正常空闲时约每分钟核对一次环境并通过现有 Hub 通道上报心跳。执行长回合时保留账户锁，心跳可能暂时过期。进程结束后，重新运行同一条命令即可核对仍在手的任务。需要开机值守时由站点的服务管理器拉起进程。

```sh
octoloop remote worker --delivery report --report-as octos-deepseek --repo "$repo" --follow --json
```

在 Hub 检查健康并派卡。检查使用磁盘、主机身份、站点插件与 Octos stdio 握手，权限显示为 `sandboxed`。握手不调用模型，首次上线还应派一张无副作用的测试卡验证推理。

```sh
octoloop unit check m07
printf '%s\n' '只读检查 README，列出测试入口与缺少的前提。' |
  octoloop card dispatch m07 --log "$log" --title '检查测试说明'
```

单次运行时，先在单元用同样的参数加 `--heartbeat` 生成一份 JSON 心跳，通过已有心跳通道交给 Hub 的 `unit receive --unit m07`。可用 `--nonce` 与 `--expect-nonce` 核对同一次探测。派单后按需运行以下命令。

```sh
octoloop remote worker --delivery report --report-as octos-deepseek --repo "$repo" --dry-run --json
octoloop remote worker --delivery report --report-as octos-deepseek --repo "$repo" --once --max-turns 1 --json
```

## 交付代码

专用单元需能通过受信任的 Git 配置读写 `hub`，配置[本地 PR](OLP_LOCAL_PR.md)的接收钩子。首次交付以本地 HEAD 和 Hub 的 `main` 完全相同为前提。返工以本卡上一轮已登记的提交为基线，本机也要持有该对象。执行器不会自动拉取、切分支或覆盖未提交的开发工作。

```sh
# Hub，先停掉同一单元的旧执行器
octoloop unit set-worker m07 push

# 单元，持续运行
octoloop remote worker --delivery push --repo "$repo" --follow --json

# Hub，等新心跳后派卡
octoloop unit check m07
printf '%s\n' '修正示例，补一个覆盖该输入的测试。' |
  octoloop card dispatch m07 --log "$log" --title '修正示例' \
    --impl octos-deepseek --review octos-kimi
```

执行器只从实现方列明的文件生成提交，最多 128 项。使用独立索引，核对变更清单、敏感路径与冻结路径。复验方在另一目录、另一会话读取候选提交，首轮输入包含完整 Git 文本差异。单轮输入总计上限 128 KiB。二进制变更或超长差异需人工核对或拆卡。

复验拒绝则回报 `blocked`。通过后只推送指定 SHA 到 `refs/heads/task/N`。Hub 的 Git 接收钩子单独核对派单类型、轮次、当前策略、复验检查点绑定的提交和署名。只读卡或尚未复验的代码卡即便带上署名也不能推送。单元完成回读后，Hub 日志中还要有同一执行代次、SHA、单元和复验方的 `pushed` 记录才写 `ACK(done)`。Git 已更新但日志缺失时保留现场，核查接收钩子。外环仍负责采认、签批和发布。

## 长任务与中断

- 默认每次处理一张卡。用 `--card N` 限定卡号，`--max-turns N` 限制每批**新增**的模型回合，默认 8。持续模式会接续下一批，同一派单代次最多 64 回合，含复验。`--timeout` 是每次 Octos 连接的上限，默认 1800 秒。`--interval` 控制空闲轮询，默认 15 秒。
- 实现方最终返回单个 JSON 对象，例如 `{"status":"continue","summary":"已处理解析，下一步补测试"}`。报告完成用 `done`，代码完成另加 `"files":["src/lib.rs"]`。复验用 `approved`、`changes`、`blocked` 或 `continue`。摘要保持单行，不超过 1800 个 UTF-8 字节。执行器自动提供格式说明。
- Hub 在 `claimed` 和 `worker_checkpoint` 事件中登记进度与摘要，单元在 `~/.octoloop-workers/` 下保留独立目录、原始 Octos 记录和 `checkpoint.json`。目录权限为 0700，检查点为 0600。不要把此目录传到 Hub 或提交进 Git。需要恢复时保留原账户、工作目录、程序和配置。
- `--dry-run` 查 Hub 和本机配置，显示 `idle`、`available` 或 `claimed`。已领取时可看 `checkpoint.stage`、`turns`、`pending` 与 `revision`。它不会写入领用记录，也不会启动推理。实际执行还会核对本机检查点和 Octos 历史。
- 进程在回合之间退出时，重跑原命令，执行器重新打开原会话并核对已有消息。模型完成但回包丢失时，只有对应的持久回合和最终答复均可核实时才接收结果。单次运行到达本批上限会返回 `checkpoint`。
- **回合内无法证明执行结果时暂停。** 超时、请求人工批准、历史缺口、旧备份覆盖、上下文被截断、配置漂移或不合规答复都需要检查。不会重发结果未知的 `turn/start`，也无法从某条 GPU 指令或工具内部续跑。保留原件，对账后由外环决定是否打回或作废。返工使用新的 `attempt_seq` 和新会话。
- 不接收窗格任务、Markdown 板、资源绑定或 `GO_ONCE` 任务。不能给同一张卡同时配置窗格唤醒和无头执行器。禁用可用 `unit set-worker m07 off`，运行中的回合可能继续执行到下一次对账。急停时还需停止单元服务。
