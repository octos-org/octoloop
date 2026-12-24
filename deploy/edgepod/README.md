# EdgePod 操作端与单机两级联邦

这套可选工具把上级 Hub、下级 Hub 和一个 Octos 工作单元放在同一台 Linux Agent 主机。操作端只需通过 SSH 主动连接这台主机。Mac 断开时，两层事件日志、Git 仓库和工作树保留在主机上。每条命令按需启动临时服务，没有常驻调度器。

| 入口 | 身份与数据 | 能力 |
| --- | --- | --- |
| `control` | `olp-control`，上级日志和裸仓 | 管理上级计划，接收下级交付 |
| `hub` | `olp-edge`，下级日志、裸仓和集成工作树 | 作为上级的集群单元，管理本地计划 |
| `worker` | `olp-worker`，独立工作树和 Octos 会话 | 向下级取件，按配置访问一个内网推理服务 |

相邻两级用临时 Linux Unix 域套接字通信。双方核对 `SO_PEERCRED`，通道只转交日志协议、Git 服务和心跳接收。操作端的 `olp`、`git` 透传以对应角色权限运行，面向受信运维人员。不要把操作端权限授予模型。

当前模板使用 `octos-deepseek`，没有 Kimi 凭据或自动回退。`chat` 支持单次无头推理，`tui` 使用 Octoscode 和 `octos serve --stdio`。`headless` 可自动领卡、生成只读报告并回执，无需 herdr。代码推送、独立复验和 GPU 操作均未向这个单模型入口开放。

## 已有站点的操作端

在本目录运行以下命令。客户端使用 `/usr/bin/python3`（3.9+）和系统 OpenSSH，不需要第三方 Python 包。先在仓库之外创建仅自己可读写的配置。已有文件请直接核对，勿覆盖。

```sh
umask 077
cfg="$HOME/.config/octoloop-edgepod"
mkdir -p "$cfg"
if [ ! -e "$cfg/client.json" ] && [ ! -L "$cfg/client.json" ]; then
    cp -n client.json.example "$cfg/client.json"
fi
```

按 [client.json.example](client.json.example) 填写目标主机、SSH 端口、操作账户、已有身份文件路径、版本目录名和 **Linux** `bin/octoloop` 的 SHA-256。摘要从可信发布记录取得。只填写身份文件路径，认证交给 OpenSSH。主机密钥应已独立核对并保存在本机 known_hosts。客户端禁用个人 SSH 配置、代理转发、端口转发和交互式登录。可在子命令前用 `--config FILE` 指定另一份私有配置。

```sh
./octoloop-edgepod check-config
./octoloop-edgepod status --json
./octoloop-edgepod worker endpoints
./octoloop-edgepod hub inbox
./octoloop-edgepod worker inbox
./octoloop-edgepod doctor
```

`check-config` 只校验本机字段。连接时先核对远端账户、`current` 的实际目标和二进制摘要，任一不符返回 35。`status` 还核对三角色版本与 Skill、两层 Git 钩子、黑板绑定和日志读者。`endpoints` 只查询 `/v1/models`。`heartbeat` 会写入两级心跳，`probe` 与 `chat` 都会发起真实推理。请勿在提示词中输入密钥或敏感数据，Octos 的本机启动参数中会出现提示词。

### 无头只读报告

先升级操作端、两个 Hub 和 worker 的二进制及配套脚本，确认普通 `probe` 能连到预期的模型，并排空旧的交互任务。配置变更由操作员明确执行，旧卡不会转成无头任务。

```sh
./octoloop-edgepod headless enable
./octoloop-edgepod headless heartbeat
./octoloop-edgepod status --json
```

在下级 Hub 派一张不带 `--pane`、`--impl`、`--review`、资源或一次性票据的卡。执行器只读取隔离仓库已提交的 HEAD。用服务端返回的卡号替换示例中的 7。

```sh
./octoloop-edgepod headless --dry-run --card 7
./octoloop-edgepod headless --once --card 7 --max-turns 1
./octoloop-edgepod headless --follow
```

`--follow` 在前台值守，空闲时自动更新下级 Hub 的单元心跳。通知上级集群仍用 `headless heartbeat`，不要混用普通窗格心跳。SSH 断线或站点的 12 小时运行上限中断进程后，在同一版本、账户和目录重跑原命令。检查点仅续接已确认的回合。遇到未知结果先按[恢复说明](../../docs/OLP_HEADLESS.md)对账。停用时先停止值守，再执行 `./octoloop-edgepod headless disable`，重新上报普通心跳。

新建配置会给独立的 Octos profile 提供本地端点的无认证标记。升级时保留已有 profile 的原始内容。若旧配置只依赖进程环境，切换到隔离 profile 环境的 Octos 版本前，先在没有活动任务时由运维核对并更新配置，完成一次真实推理验证。握手检查不验证模型可用性。

### 计划与会话

[单卡示例](plan-example.json) 使用示例下级的 `worker-a`。在本机私有副本中改成真实单元名。`plan --check` 在共享读锁内复制当前有效日志到临时目录，在副本上验证依赖、重复登记和计划摘要。它不预约容量、不锁定后续写入。忙时稍后重试。

```sh
./octoloop-edgepod hub plan --check < plan-example.json
./octoloop-edgepod hub olp task status --log @log
```

确认后才运行 `./octoloop-edgepod hub plan --register < plan.json`。这会写入下级日志，仍需另行派单。上级大卡使用 `control plan`，单元填 `cluster_unit`。上下级独立验收，跨级交付按[联邦规程](../../docs/OLP_FEDERATION.md)执行。一次只接收一个 JSON 计划，最多 512 KiB。

```sh
./octoloop-edgepod probe
printf '%s\n' '请只回答 ready' | ./octoloop-edgepod chat
./octoloop-edgepod tui
./octoloop-edgepod worker threads
```

`worker bind THREAD_UUID CARD ATTEMPT_SEQ` 将已有的交互线程绑定到当前在手卡和执行代次。保存返回的恢复 UUID，先用 `worker olp resume RESUME_UUID --check --json` 对账，通过后再在终端执行 `worker olp resume RESUME_UUID`。单次 `chat` 不会生成这种绑定。恢复限制见[会话指南](../../docs/OLP_SESSION.md)。

## 新建隔离站点

以下步骤只适用于空站点。主机需要 Linux、systemd、Python 3.9+、Git、OpenSSH 和可用的物理网卡。先核验支持动态用户、私有状态目录、资源控制和 cgroup BPF 网络限制。保留表中三个用户名及 `olp-project` 状态目录，避免与静态账户、旧服务或已有数据重名。主机策略应另行限制推理目标端口，systemd 的 `IPAddressAllow` 仅限制到 IP。

1. 在 `/opt/octoloop/releases/` 下创建全新版本目录。该目录和上层目录由 root 控制，其他用户不可写。只使用经过来源和摘要核验且兼容主机架构与 libc 的 Linux 产物。准备 `bin/octoloop`、`bin/octos`、`bin/octoscode`、`bin/octos-sandbox`、`bin/model_catalog.json`，需要窗格巡检时提供 `bin/herdr`。服务进程不依赖用户 PATH。本仓库不打包这些产物。
2. 将 [site.json.example](site.json.example) 复制到仓库之外。设置两个不同的单元名，填写本机需隐藏的绝对路径和执行者禁用清单。推理目标使用内网 IPv4、端口、模型 ID 和显示标签，`probe_ports` 只供探测。文档保留地址不能通过校验。工作单元通过内网 HTTP 使用兼容 OpenAI 的 `/v1` 接口，限受控内网、无密钥站点。配置内容可能出现在进程参数中，请勿添加凭据。
3. 在受信管理终端以 root 安装脚本。下面假设 `R` 指向上述新版本目录，`SITE` 指向私有配置文件，当前目录为本目录。

```sh
set -eu
test -x "$R/bin/octoloop"
test ! -e /opt/octoloop/current && test ! -L /opt/octoloop/current || exit 1
test ! -e /etc/octoloop/edgepod.json && test ! -L /etc/octoloop/edgepod.json || exit 1
test -d "$R/lib" || install -d -m 0755 "$R/lib"
test -d /etc/octoloop || install -d -m 0755 /etc/octoloop
install -m 0755 server/bin/edgepod server/bin/olp-link "$R/bin/"
install -m 0644 server/lib/runner.py server/lib/site_ops.py "$R/lib/"
install -m 0600 "$SITE" /etc/octoloop/edgepod.json
"$R/bin/edgepod" check-config
"$R/bin/edgepod" control init
"$R/bin/edgepod" hub init
"$R/bin/edgepod" worker init
ln -sT "$R" /opt/octoloop/current
```

4. 只给受信操作账户配置该版本 `bin/edgepod` 所需的非交互 sudo 权限。执行操作端状态核验，再决定是否发心跳或请求模型。`init` 会创建 Git 仓、工作树、日志、单元登记和 Skill。工作单元的项目目录由 systemd 绑定到 `/srv/edgepod`，宿主的持久状态由 `StateDirectory` 管理。各角色没有直接 GPU 设备权限。
5. 已有站点升级时，先备份两级仓库、日志、状态和配置。逐项检查旧钩子的绝对路径、`olp.board`、配置兼容性和旧会话。保留可回退的原版本。只改 `current` 无法更新已有钩子或操作端摘要。已保存的模型路由不一致时会拒绝启动，请先人工核对。

## 离线验收

从仓库根目录执行。测试在临时目录中运行，Linux 覆盖套接字对端校验和管道转交，其他系统跳过这两项。`OCTOLOOP_TEST_BINARY` 启用真实 CLI 的计划预检测试。

```sh
cargo build --locked
OCTOLOOP_TEST_BINARY="$PWD/target/debug/octoloop" \
  python3 -I -B -m unittest discover -s deploy/edgepod/tests -v
python3 -I -B deploy/edgepod/examples/validate_plans.py target/debug/octoloop
python3 -I -B deploy/edgepod/examples/verify_scoring.py target/debug/octoloop
```

可选的 `python3 -I -B deploy/edgepod/prepare_local.py target/debug/octoloop` 使用已配置的版本名，在 `~/.local/share/octoloop-edgepod/` 创建独立离线包。已有同名目录会拒绝覆盖。之后运行 `deploy/edgepod/octoloop-edgepod offline-check` 核对清单并复跑两组样例。清单用于发现本机文件变化，安装前仍须核实二进制来源。

- [十张演练计划](examples/plans/) 使用虚拟单元、虚拟资源和占位提交，覆盖双基线、L6 实验、汇总和 L5 解锁，不可原样用于现场派单。
- [配对评分](examples/score_pairs.py) 接收计划、六次原始运行和 `--card`、`--attempt-seq`、`--head`。同机同负载三对交替，每对吞吐提升且首词延迟 P95 不超过基线 105%，至少两对提升 3%。通过返回 0，有效负结果返回 3 且保留报告，输入无效返回 2。输入样例和临时签名验证见 [verify_scoring.py](examples/verify_scoring.py)。
- 真实评测需要站点独占锁、受控入口、独立判分与签批。离线验收只用临时测试密钥，不发现场授权，不接触 GPU。负结果可解锁 `after_experiments` 汇总，依赖晋级的 `depends_on` 继续等待。详见[调度与证据](../../docs/OLP_SCHEDULING.md)。
