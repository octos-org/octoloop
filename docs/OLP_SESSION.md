# 会话接续与任务对账

适用于 macOS、Linux 与 JSONL Hub。恢复显式登记的会话需在原工作树根目录执行。默认没有任何任务、Agent 或服务会自行登记。`outer resume` 仍然只给接班简报。

## 登记与核对

用原 Agent 的会话 UUID 和本机已保存的 JSONL 文件登记。先确认旧实例已停止，或在登记后等旧实例停止再启动恢复命令。两个 UUID 用途不同。`session register` 输出的 `id` 是下面使用的恢复 UUID。

```sh
cd "$project"
octoloop session register --role outer-duty --log "$log" \
  --agent codex --session-id "$thread" --transcript "$rollout"
octoloop session list --log "$log"
octoloop resume "$id" --check --json
octoloop resume "$id"
```

Hub 日志须已初始化且至少有一条事件。只读检查不会创建主审权文件、启动 Agent、消费授权或报告终端。它不能预留之后的锁或重启预算。启动时重新核对。外环重新取得原项目的 R7 锁、写入新租约、与 `outer supervise` 共用重启记录，30 分钟内默认允许 3 次尝试。锁争用时不接管。主进程与 Agent 采用和 `outer-duty hold` 相同的死亡耦合。

| 角色 | 必需的绑定 | 启动范围 |
|---|---|---|
| `outer-duty` | 本机 `--log` 和精确 Agent 会话 | 同一工作树，持新租约 |
| `unit-host`、`inner-agent` | 本机单元配置、`--card`、`--attempt-seq` 和精确 Agent 会话 | Hub 确认是该单元已领取且尚未回执的本轮 |
| `watch-serve` | 本机 `--log` 和已登记的持久订阅 | 单实例持续处理，沿用磁盘游标 |
| `dashboard` | 本机 `--log`，可选 `--port`、`--require-auth` | 仅 `127.0.0.1`，默认端口 8787 |

`session list` 列出绑定和关闭记录，不代表进程存活。工作树根目录、设备号和 inode、Git HEAD、安装路径或程序内容、会话账本身份和元数据不符时暂停。手工核实后撤销并重新登记。工作树允许未提交内容，检查不保证所有未提交文件均未变化。

支持 Codex 的 `$CODEX_HOME/sessions/**/rollout-…-<UUID>.jsonl` 和 Claude 的 `$CLAUDE_CONFIG_DIR/projects/**/<UUID>.jsonl`。默认目录分别是 `~/.codex` 和 `~/.claude`。在开头 2 MiB 内核对完整元数据行中的 ID 与工作目录。程序从 PATH 的绝对目录解析，拒绝工作树内、组或其他用户可改写的 Agent 可执行文件。重新构造的参数仅有 `codex --no-daemon resume <UUID>` 或 `claude --resume <UUID>`。不会补发提示词、恢复危险参数或猜测最近的对话。未知格式、暂不支持的 Agent、已改变的授权或未保存的会话，使用 `outer resume` 和 `remote inbox` 人工交接。

## 远端单元

`unit.conf` 中使用 `store=log`、`hub=…`、`unit=m07`。Hub 在 SSH 强制命令中固定 `remote serve-log --unit m07 --log …`。远端单元不用挂载或填写 Hub 目录。`hub=local` 测试模式额外需要本机绝对日志路径。轮次来自派单或返工通知，不能临时改成最新值。

```sh
octoloop session register --role inner-agent --card "$card" \
  --attempt-seq "$attempt" --agent claude --session-id "$thread" \
  --transcript "$transcript"
octoloop resume "$id" --check --json
```

`reconcile` 只读。`session-bind` 和 `session-close` 只能改变该单元自己的绑定，不能写人工批准。Hub 与本机均检查执行者政策。断线、撤销、返工、改派、关闭、挂起、失去持有权、原计划签名失效或资源代次与清单不符时不拉起进程。网络恢复后可再次核对。已经启动的程序仍需在每次回报或推送时通过当轮检查。

`task add` 的计划可用 `"go_once":["ticket-id"]` 列出关联的本机执行账本 ID。登记还可追加多个 `--ticket ID`，不能排除计划中的条目。两者都通过执行单元的 `OLP_EXEC_LEDGER` 查验票据摘要和消费状态。待消费的票据可登记，自动启动须等到 `COMPLETED` 且退出码为零，或明确 `REVOKED`。进行中、写入中断、超时、异常退出、状态缺失或不识别均须停下人工核查。恢复流程从不调用 `exec run`，也不会把已消费记录变回待消费。未声明的外部设备动作仍由站点的托管和授权流程负责。

## 服务、撤销与安全边界

```sh
octoloop watch subscribe "$log" feed --card "$card"
octoloop session register --role watch-serve --log "$log"
octoloop session register --role dashboard --log "$log" --port 8787 --require-auth
octoloop session revoke "$id"
# Hub 操作者也可单独撤销，不要求持有单元的本机存根
octoloop session revoke "$id" --log "$log"
```

Dashboard 的口令从外部安全注入 `OLP_DASHBOARD_AUTH`。登记时已配置认证的服务始终要求认证。恢复不接受明文 `--auth`，旧的手动启动选项会在进程列表暴露凭据。`board watch` 的基线只在内存中，`outer watch` 和 `remote watch` 可能产生额外副作用，三者均不开放为恢复角色。

恢复存根位于 `$HOME/.octoloop-resume/<UUID>.json`。目录 0700，文件 0600，核对有效用户、链接数、文件类型和规范字节。Hub 的 `session_bound` 持有日志身份、角色、执行轮次及存根摘要，`session_closed` 永久撤销该 UUID。两者随同一日志压缩保留。正常结束先在本机封存，Hub 不可达时仍拒绝本机重启。随后可在 Hub 核对未关闭的绑定并显式撤销。撤销只影响以后的恢复，不会杀掉在跑的进程。

可信边界包括本机安装、单元配置、Hub 与 Agent 本身。相同 UID 若能改写整个 Hub、二进制、PATH 或签名代理，单靠本地文件权限无法阻止。高敏场景应分离 Hub 用户、受信签名密钥与单元账户。见[派单与签批](OLP_GOVERNANCE.md)。
