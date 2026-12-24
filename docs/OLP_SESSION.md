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
| `dashboard` | 本机 `--log`，可选 `--port`、`--require-auth` | 仅 `127.0.0.1`，默认端口 7788 |

`session list` 列出绑定和关闭记录，不代表进程存活。工作树根目录、设备号和 inode、安装路径或程序内容、会话账本身份和元数据不符时暂停。工作树允许未提交内容，检查不保证所有未提交文件均未变化。

### 提交代码后继续同一会话

默认要求 HEAD 与登记时完全相同。旧版存根仍按此规则核对。若会话需要在同一个本地分支连续提交，可以在登记 Agent 时显式加 `--allow-fast-forward`。已有绑定应先核实原实例已停止，再执行 `octoloop session revoke "$old_id"`，使用同一份会话账本重新登记。核对并保存新输出的 `id`。

```sh
octoloop session register --role outer-duty --log "$log" \
  --agent codex --session-id "$thread" --transcript "$rollout" \
  --allow-fast-forward --rex
octoloop resume "$id" --check --json
```

登记和只读核对的输出都包含 `allow_fast_forward`。选项只适用于 Agent 角色，不能在 `resume` 时临时加上。启用后会把本地分支全名和原始提交绑定到存根摘要。仅当分支未变、HEAD 仍为原提交或能在本地证明是其后代时才允许恢复。切到同一个提交的另一分支、分离 HEAD、退到登记点之前、历史分叉或缺少必要对象都会暂停。最终对账期间分支或提交发生变化时也会中止本次启动，请重新核对。

比较基准始终是登记时的提交。它无法识别两次核对之间先推进又退回到某个后代的操作，也不验证提交作者。需要固定代码版本的会话请保留默认设置。这个选项不会更新存根、改派任务、放宽签批或重放一次性授权。

支持 Codex 的 `$CODEX_HOME/sessions/**/rollout-…-<UUID>.jsonl` 和 Claude 的 `$CLAUDE_CONFIG_DIR/projects/**/<UUID>.jsonl`。默认目录分别是 `~/.codex` 和 `~/.claude`。在开头 2 MiB 内核对完整元数据行中的 ID 与工作目录。程序从 PATH 的绝对目录解析，拒绝工作树内、组或其他用户可改写的 Agent 可执行文件。上述两类 Agent 的恢复参数分别为 `codex --no-daemon resume <UUID>` 或 `claude --resume <UUID>`。不会补发提示词、恢复危险参数或猜测最近的对话。未知格式、暂不支持的 Agent、已改变的授权或未保存的会话，使用 `outer resume` 和 `remote inbox` 人工交接。

### Octos 工作树会话

本节用于已有的交互线程。无人值守时使用 [Octos 无头执行器](OLP_HEADLESS.md)。它为每轮派单建立独立会话，重启时重新运行原来的 `remote worker` 命令即可核对进度。

`octos-kimi` 和 `octos-deepseek` 走本地 Octos UI Protocol。需要 PATH 上受信的 `octoscode` 和 `octos`，兼容本地 `serve --stdio --solo`、`appui.sessions_in_cwd` 及第 2 版会话元数据。`octos chat` 没有精确线程入口，`--goals` 的目标不能替代已保存的聊天线程。不会新开空白 chat 作为恢复结果。

每个提供方使用独立的 `$HOME/.octos/olp/<提供方>` 数据目录。设置前先在测试目录建立目标配置。

- `client.json` 只含 `{}`。`config.json` 至少包含 `{"appui":{"sessions_in_cwd":true}}`。控制套接字路径过长时，选一个当前用户独占的短 `TMPDIR`。程序与数据目录使用绝对路径，只含英文字母、数字、斜线、点、下划线、加号或连字符。
- `profiles/<提供方>.json` 为 Octos 导出的独立启用配置。`id` 等于提供方，`config.llm.primary.family_id` 分别为 `moonshot` 和 `deepseek`，`model_id` 须明确。关闭模型回退，使用默认数据位置，移除父配置、`profile-defaults.json` 和 `OCTOS_INSTANCE_DATA_DIR` 的影响。两类配置的模型路由与账号由站点验证。
- 登记前已有 `<提供方>:local:<小写 UUID>` 会话，且至少一条可回放消息。只支持工作树下的独立账本。旧平铺账本和新账本并存、提供方变化、程序或配置变化时暂停。正常写入允许原子替换文件，以父目录身份、会话键和创建时间核验同一会话。

```sh
name=octos-deepseek
file=".octos/$name/users/${name}%3Alocal%3A${thread}/sessions/default.jsonl"
flat=".octos/$name/sessions/${name}%3Alocal%3A${thread}.jsonl"
if [ ! -e "$file" ] && [ -f "$flat" ]; then file="$flat"; fi
octoloop session register --role inner-agent --agent "$name" \
  --card "$card" --attempt-seq "$attempt" --session-id "$thread" --transcript "$file"
octoloop resume "$id" --check --json
```

`id` 是登记输出的恢复 UUID。实际启动只向本机 stdio 后端传固定的配置、提供方、会话和工作树参数。不会补发提示词。`--check` 做本地和 Hub 对账，不能确认模型 API 可达或 UI 已成功回放。首次接入在隔离项目里核对一条已有消息。若使用不兼容的 Octos 版本或储存布局，请人工接班。

## 远端单元

`unit.conf` 中使用 `store=log`、`hub=…`、`unit=m07`。Hub 在 SSH 强制命令中固定 `remote serve-log --unit m07 --log …`。远端单元不用挂载或填写 Hub 目录。`hub=local` 测试模式额外需要本机绝对日志路径。轮次来自派单或返工通知，不能临时改成最新值。

```sh
octoloop session register --role inner-agent --card "$card" \
  --attempt-seq "$attempt" --agent claude --session-id "$thread" \
  --transcript "$transcript"
octoloop resume "$id" --check --json
```

`outer resume --json` 的 `task_handoff` 汇总未结任务和会话绑定，`task status` 可以按任务查看。撤销前置任务或将其打回会阻止依赖方恢复。单元端碰到不可自动唤醒的任务时可查 `remote inbox` 的 `manual_review`，详见[重启与人工核对](OLP_SCHEDULING.md#重启与人工核对)。

`reconcile` 只读。`session-bind` 和 `session-close` 只能改变该单元自己的绑定，不能写人工批准。Hub 与本机均检查执行者政策。断线、撤销、返工、改派、关闭、挂起、失去持有权、原计划签名失效或资源代次与清单不符时不拉起进程。网络恢复后可再次核对。已经启动的程序仍需在每次回报或推送时通过当轮检查。

`task add` 的计划可用 `"go_once":["ticket-id"]` 列出关联的本机执行账本 ID。登记还可追加多个 `--ticket ID`，不能排除计划中的条目。两者都通过执行单元的 `OLP_EXEC_LEDGER` 查验票据摘要和消费状态。待消费的票据可登记，自动启动须等到 `COMPLETED` 且退出码为零，或明确 `REVOKED`。进行中、写入中断、超时、异常退出、状态缺失或不识别均须停下人工核查。恢复流程从不调用 `exec run`，也不会把已消费记录变回待消费。未声明的外部设备动作仍由站点的托管和授权流程负责。

## 可选的 Rex 终端恢复

给 `session register` 加上 `--rex`。登记动作只保存绑定，实际前台进程由 `octoloop resume <UUID>` 启动。进入会话时通过 [Program Resume Protocol](https://www.superlogical.com/rex/docs/build/program-resume) 向控制终端上报。`--check`、未启用的绑定、无效令牌、标准输入或输出重定向，都不会发送序列。

```sh
octoloop session register --role watch-serve --log "$log" --rex
octoloop resume "$id" --check --json
octoloop resume "$id"
```

终端只收到当前 OctoLoop 安装的绝对路径、`resume`、恢复 UUID 和工作目录。Agent 包装器完成对账后，先在前台登记，再启动子进程并交出控制终端。常驻服务在就绪后登记。程序需要可验证的 `octoloop` 安装路径，不能位于当前工作树内或允许组和其他用户修改。上报长度限制为 2048 字节。`OSC7577_TOKEN` 只用于本进程的协议摘要，启动任何子进程前已从环境移除。所有手动或一次性命令均不登记，`exec run` 也不转发令牌。

下面是最小权限的 [Rex 信任规则](https://www.superlogical.com/rex/docs/customize/resume-rules) 示例。将两个绝对路径替换为自己的稳定安装路径和专用工作树目录。Rex 的 `dir` 还覆盖其子目录。不要授予任意子命令、额外 flags 或 shell 通配权限。

```lua
rex.set("resume.trust.octoloop", {
    command = { "/opt/homebrew/bin/octoloop", "resume", rex.match.uuid },
    dir = "/absolute/path/to/project",
})
```

在临时配置副本上用 `rex --autostart=false config check /path/to/init.lua --json` 核对语法。真实恢复还取决于所用版本、父进程链、Rex 的信任判定与本机环境。应由用户从受信 shell 启动最外层的 `octoloop resume`，避免嵌套在另一个包装器下。机器重启后需要启动 Rex 或既有的受控保活服务。避免为同一会话配置两个自动启动器。一次性授权永远不会通过此入口自动执行。

| 事件 | 预期动作 |
|---|---|
| Agent 中断流式输出，子进程仍在 | 继续持锁，保留登记 |
| 子 Agent 正常成功退出、服务收到 Ctrl+C 或订阅自然终止 | 先封存会话，再向仍在线的终端发送 `clear=1` |
| 已发登记，但操作系统无法启动子程序 | 向在线终端发 `clear=1` 撤回本次登记，保留本地存根和 Hub 绑定，修复后可手工重试 |
| SIGHUP、SIGTERM、丢失控制终端或已启动的程序异常退出（包括退出码 127） | 不发 `clear`，下次仍须从头对账 |
| 会话切换、分叉或工作树改变 | 主动撤销旧 UUID，核实新会话后登记。外部 Agent 内部切换不会自动修改已有绑定 |

## 服务、撤销与安全边界

```sh
octoloop watch subscribe "$log" feed --card "$card"
octoloop session register --role watch-serve --log "$log"
octoloop session register --role dashboard --log "$log" --port 7788 --require-auth
octoloop session revoke "$id"
# Hub 操作者也可单独撤销，不要求持有单元的本机存根
octoloop session revoke "$id" --log "$log"
```

Dashboard 的口令从外部安全注入 `OLP_DASHBOARD_AUTH`。登记时已配置认证的服务始终要求认证。恢复不接受明文 `--auth`，旧的手动启动选项会在进程列表暴露凭据。`board watch` 的基线只在内存中，`outer watch` 和 `remote watch` 可能产生额外副作用，三者均不开放为恢复角色。

恢复存根位于 `$HOME/.octoloop-resume/<UUID>.json`。目录 0700，文件 0600，核对有效用户、链接数、文件类型和规范字节。Hub 的 `session_bound` 持有日志身份、角色、执行轮次及存根摘要，`session_closed` 永久撤销该 UUID。两者随同一日志压缩保留。正常结束先在本机封存，Hub 不可达时仍拒绝本机重启。随后可在 Hub 核对未关闭的绑定并显式撤销。撤销只影响以后的恢复，不会杀掉在跑的进程。

可信边界包括本机安装、单元配置、Hub 与 Agent 本身。相同 UID 若能改写整个 Hub、二进制、PATH 或签名代理，单靠本地文件权限无法阻止。高敏场景应分离 Hub 用户、受信签名密钥与单元账户。见[派单与签批](OLP_GOVERNANCE.md)。
