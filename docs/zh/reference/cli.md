# CLI 参考

Cryochamber 的每个二进制程序均支持 `--version` 与 `--help`。配置文件字段请参见 [配置参考](/zh/reference/configuration)。

## 操作者 CLI（`cryo`）

除特别说明外，请在休眠舱目录内运行。

| 分类 | 命令 | 说明 |
| --- | --- | --- |
| **生命周期** | `cryo init [--agent <cmd>]` | 初始化 `cryo.toml`、`plan.md`、`NOTES.md` 与 `README.md`（不覆盖已有文件）。未指定 `--agent` 时沿用 `cryohub.toml` 中的 `default_agent`（内置默认 `pi`）。 |
| | `cryo start [--agent <cmd>] [--max-session-duration <secs>]` | 将守护进程安装为系统用户服务（`launchd` / `systemd`）并启动。命令行覆盖项写入 `timer.json`。设置 `CRYO_NO_SERVICE=1` 可直接后台派生进程。 |
| | `cryo status` | 查看守护进程状态、当前会话序号、Provider 名称及下次唤醒时间。 |
| | `cryo restart` | 原地重启正在运行的休眠舱守护进程（不卸载现有系统服务）。 |
| | `cryo cancel` | 停止守护进程并清理运行时状态。 |
| **日志** | `cryo watch [--all] [--viewpoint cryo\|agent]` | 实时跟踪日志。`cryo`（默认）跟踪结构化事件日志（`cryo.log`）；`agent` 跟踪智能体原始输出（`cryo-agent.log`）。 |
| | `cryo log` | 打印完整结构化会话日志。 |
| **消息** | `cryo send "<msg>" [--from <name>] [--subject <text>]` | 向 `messages/inbox/` 投递消息；当 `watch_dirs` 包含收件箱时会立即唤醒智能体。 |
| | `cryo receive` | 查看智能体写入 `messages/outbox/` 的消息。 |
| **维护** | `cryo clean [--force]` | 清理日志、状态与消息等运行时文件。 |
| | `cryo ps [--kill-all]` | 列出（或停止）本机所有运行中的 `cryo` 守护进程，可在任意目录执行。 |

## 中心服务（`cryohub`） {#hub-cryohub}

每台机器全局运行一个用户服务，可在任意目录执行。

| 命令 | 说明 |
| --- | --- |
| `cryohub start [--host <ip>] [--port <n>] [--default-agent <cmd>]` | 安装并启动全局中心服务（默认 `127.0.0.1:8765`，开启 Bearer 鉴权），首次运行打印所有者令牌；传入参数会持久化到 `cryohub.toml`。 |
| `cryohub start --foreground` | 在当前终端前台运行，不安装系统服务。 |
| `cryohub start --public` | 对 REST/SSE `/api` 路由启用 Bearer 令牌鉴权（浏览器语音 WebSocket 使用一次性票据；默认项，写入 `cryohub.toml`）。 |
| `cryohub start --no-public` | 关闭鉴权（仅限回环绑定，禁止分享功能，写入 `cryohub.toml`）。 |
| `cryohub stop` | 停止并卸载全局中心服务。 |
| `cryohub restart` | 重启已安装的全局中心服务。 |
| `cryohub status` | 显示中心地址、鉴权模式、`chamber_root`、`default_agent`、配置与日志路径、控制台来源（`embedded` 或 `console_dir`）、服务状态及旧版目录级服务。 |
| `cryohub token owner` | 打印所有者令牌（首次调用自动生成，幂等）。 |
| `cryohub token create --name <name> --chambers <path,...> [--access visitor\|collaborator]` | 生成绑定到指定休眠舱规范绝对路径（如 `$(pwd -P)`）或编码 ID 的命名邀请（默认 `collaborator`；`visitor` 对应只读讨论），密钥与 `#invite=` 片段仅打印**一次**。 |
| `cryohub token list` | 列出所有邀请的权限级别、作用范围、创建时间与撤销状态（不打印密钥）。 |
| `cryohub token revoke <name>` | 按名称立即撤销邀请，并断开其活动 SSE 流。 |

## 智能体 IPC（`cryo-agent`）

供被唤醒的 AI 智能体通过 `.cryo/cryo.sock`（由 `CRYO_CHAMBER_DIR` 定位）与守护进程交互，非人工操作命令。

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
| | `cryo-agent receive` | 认领并立即归档全部待处理收件箱消息；附件链接自动改写为本地 `messages/attachments/...` 路径。 |
| | `cryo-agent dialog [--last N \| --all \| --since <iso>]` | 打印历史对话（默认最近 20 条）并认领归档待处理收件箱批次。 |
| **时间** | `cryo-agent time [OFFSET \| ISO]` | 纯本地工具：输出当前 ISO 8601 本地时间、计算 `+N minutes\|hours\|days\|weeks` 偏移，或校验标准化 ISO 时间戳。 |

## Zulip 同步（`cryo-zulip`） {#zulip-sync-cryo-zulip}

可选桥接工具，将休眠舱本地邮箱同步到 Zulip 频道与主题。

| 命令 | 说明 |
| --- | --- |
| `cryo-zulip init --config <zuliprc> --stream <name> [--topic <topic>] [--history]` | 校验凭据、解析频道并写入 `zulip-sync.json`（凭据复制到 `.cryo/zuliprc`）。 |
| `cryo-zulip sync [--interval N]` | 启动后台 Zulip 同步系统服务（默认轮询间隔读取 `cryo.toml`，兜底 `5` 秒）。 |
| `cryo-zulip unsync` | 停止后台同步服务。 |
| `cryo-zulip pull` | 单次从 Zulip 拉取到 `messages/inbox/`。 |
| `cryo-zulip push` | 单次将 `messages/outbox/` 推送到 Zulip。 |
| `cryo-zulip status` | 查看当前 Zulip 同步配置与状态。 |
