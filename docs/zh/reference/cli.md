# CLI 参考

Cryochamber 提供两个二进制程序：**`cryohub`**（全局中心服务 + 操作者 CLI）与 **`cryo-agent`**（后台智能体 IPC CLI）。每个程序均支持 `--version` 与 `--help`。配置文件字段请参见 [配置参考](/zh/reference/configuration)。

## 中心服务与令牌（`cryohub`） {#hub-cryohub}

每台机器全局运行一个用户服务，可在任意目录执行。

| 命令 | 说明 |
| --- | --- |
| `cryohub setup [--default-agent <cmd>] [--port <n>] [--public-url <url>] [--tailscale \| --no-tailscale] [--no-qr] [--print-token] [--yes]` | 首次引导配置：检测已安装的后台执行智能体、可选配置前台语音智能体（`cryohub-voice.toml`）、启用 Bearer 鉴权并启动用户服务（Linux 需同时具备 `systemd --user` 与 `busctl --json=short`，缺失时以失败闭合拒绝启动，可改用 `cryohub start --foreground` 并用 `cryohub token owner` 获取登录令牌）、校验就绪与鉴权、可选配置 Tailscale Serve HTTPS 与 `public_hosts`，并输出网页/原生应用管理员链接与终端二维码（仅在交互终端或传入 `--print-token` 时输出凭据）。 |
| `cryohub start [--host <ip>] [--port <n>] [--default-agent <cmd>]` | 安装并启动全局中心服务（默认 `127.0.0.1:8765`，开启 Bearer 鉴权），首次运行仅在标准输出为交互终端时打印所有者令牌；当输出被重定向或通过管道捕获时，会抑制令牌并提示改用 `cryohub token owner` 获取。传入参数会持久化到 `cryohub.toml`。 |
| `cryohub start --foreground` | 在当前终端前台运行，不安装系统服务。 |
| `cryohub start --public` | 对 REST/SSE `/api` 路由启用 Bearer 令牌鉴权（浏览器语音 WebSocket 使用一次性票据；默认项，写入 `cryohub.toml`）。 |
| `cryohub start --no-public` | 关闭鉴权（仅限回环绑定，禁止分享功能，写入 `cryohub.toml`）。 |
| `cryohub stop` | 停止并卸载全局中心服务（优雅关闭所有托管中的休眠舱）。 |
| `cryohub restart` | 重启已安装的全局中心服务。 |
| `cryohub status` | 显示中心地址、鉴权模式、`chamber_root`、`default_agent`、配置与日志路径、控制台来源（`embedded` 或 `console_dir`）与服务状态。 |
| `cryohub token owner` | 打印所有者令牌（首次调用自动在 `cryohub.db` 中生成，幂等）。 |
| `cryohub token create --name <name> --chambers <slug,...> [--access visitor\|collaborator]` | 按休眠舱名称/ID 生成命名邀请（默认 `collaborator`；`visitor` 对应只读讨论），密钥与 `#invite=` 片段仅打印**一次**。 |
| `cryohub token list` | 列出所有邀请的权限级别、作用范围、创建时间与撤销状态（不打印密钥）。 |
| `cryohub token revoke <name>` | 按名称立即撤销邀请，并断开其活动 SSE 流。 |

## 休眠舱 CLI（`cryohub ch` / `cryohub chamber`）

通过 `$CRYO_HOME/hub.sock`（默认 `~/.cryo/hub.sock`）与运行中的中心通信。对于非破坏性子命令（`status`、`start`、`stop`、`restart`、`send`、`receive`、`log`、`export`），在已挂载的 `--attach` 项目目录内执行时可省略 `[name]`（自动从 `$PWD` 解析）；破坏性命令 `reset` 与 `delete` 必须显式指定休眠舱名称。

| 分类 | 命令 | 说明 |
| --- | --- | --- |
| **生命周期** | `cryohub ch create <name> [--attach <dir>...] [--watch <dir>...] [--git <url>] [--agent <cmd>] [--instructions <file>] [--no-start]` | 在 `~/.cryo/chambers/<name>/` 下创建托管休眠舱并立即启动（传入 `--no-start` 则保持停止状态）。 |
| | `cryohub ch ls` | 列出所有休眠舱的状态、活跃会话、未读回复、待处理反馈数与下次唤醒时间。 |
| | `cryohub ch status [name]` | 查看单个休眠舱的详细状态、运行器、工作目录、下次唤醒、待处理计数与挂载/监听目录。 |
| | `cryohub ch start [name]` | 启动已停止的休眠舱。 |
| | `cryohub ch stop [name]` | 停止运行中的休眠舱并优雅终止其后台执行进程组。 |
| | `cryohub ch restart [name]` | 重启休眠舱。 |
| | `cryohub ch reset <name>` | 永久清除已停止休眠舱的运行时历史（消息、会话、待办、访客反馈与日志），保留 `AGENTS.md` 与配置。 |
| | `cryohub ch delete <name>` | 删除已停止的休眠舱记录及其托管目录（`~/.cryo/chambers/<name>/`；外部挂载的项目目录绝不会被删除）。 |
| **消息** | `cryohub ch send [name] "<msg>" [--from <name>] [--thread <id>]` | 向休眠舱发送消息并立即唤醒（可用 `--stdin` 从标准输入读取正文）。 |
| | `cryohub ch receive [name] [--limit N] [--no-mark-read]` | 查看近期房间消息（默认将返回的发件箱消息标为已读，除非传入 `--no-mark-read`）。 |
| **诊断** | `cryohub ch log [name] [--tail N] [--follow]` | 查看或实时跟踪 `<chamber>/agent.log`（按 inode 与字节偏移跟踪日志轮转）。 |
| | `cryohub ch export [name] [--format md\|json]` | 将休眠舱对话历史导出为 Markdown 或 JSON。 |

## 智能体 IPC（`cryo-agent`）

供被唤醒的 AI 智能体通过 `CRYO_HUB_SOCK` 与 `CRYO_SESSION_TOKEN` 与中心交互，非人工操作命令。

| 分类 | 命令 | 说明 |
| --- | --- | --- |
| **休眠** | `cryo-agent hibernate --summary "..." [--linger <secs>]` | 结束本次会话（仍有后续工作）。若存在未读收件箱消息或无待办声明下次唤醒，会被拒绝。可选 `--linger` 回复窗口（默认 `300`，上限 `86400`，`0` 立即休眠）。 |
| | `cryo-agent hibernate --complete` | 结束会话并标记计划全部完成（有未读消息或到期 TODO 时拒绝）。 |
| | `cryo-agent hibernate --exit <N>` | 上报会话失败；已认领 TODO 会被重新排期为带指数退避的编号重试项。永不拒绝或停留。 |
| **待办** | `cryo-agent todo add "<text>" --at <TIME>` | 通过待办预约下一次唤醒。`--at` 支持相对偏移（`+30 minutes`）、ISO 8601（`2026-08-15T22:00`）或纯日期（`2026-08-15`）。 |
| | `cryo-agent todo list` | 列出全部 TODO。 |
| | `cryo-agent todo done <id>` | 将 TODO 标为已完成。 |
| | `cryo-agent todo remove <id>` | 删除 TODO。 |
| **消息与通话** | `cryo-agent send "<message>"` | 向发件箱写入可见回复，并履约本会话的回复义务。 |
| | `cryo-agent send --stdin` | 从标准输入原样读取消息正文（适合多行 Markdown 或含特殊符号内容）。 |
| | `cryo-agent call --subject "..." (--brief "..." \| --stdin) [--file <path,...>] [--urgency normal\|urgent]` | 主动呼叫所有者进入语音房间，预载入简报与参考文件；未接或拒接时在房间流写入未接来电摘要。 |
| | `cryo-agent receive` | 认领下一组待处理的收件箱会话（每次认领一个对话线程，使用 `cryo-agent send` 回复前其余线程保持排队）；附件链接自动改写为本地 `attachments/...` 路径。 |
| | `cryo-agent dialog [--last N \| --all \| --since <iso>]` | 打印历史对话（默认最近 20 条），并在当前无活跃回复义务时认领下一组待处理收件箱会话。 |
| **时间** | `cryo-agent time [OFFSET \| ISO]` | 纯本地工具：输出当前 ISO 8601 本地时间、计算 `+N minutes\|hours\|days\|weeks` 偏移，或校验标准化 ISO 时间戳。 |
