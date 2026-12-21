# 配置参考

Cryochamber 使用三个 TOML 配置文件：

- **`cryo.toml`** —— 位于各休眠舱目录内的单舱配置。
- **`cryohub.toml`** —— 宿主机全局中心配置（`~/.config/cryo/cryohub.toml`）。
- **`cryohub-voice.toml`** —— 宿主机语音房间与主动来电密钥/配置（`~/.config/cryo/cryohub-voice.toml`，权限 `0600`）。

旧版 `zulip_poll_interval` 字段仍可读取。删除 `zulip-sync.json` 和 `.cryo/zuliprc` 前，请先[停用旧版同步服务](/zh/deploy/self-hosting#zulip-migration)。

## `cryo.toml`

由 `cryo init` 或控制台的 **+ New chamber** 表单自动创建：

```toml
agent = "pi"                     # 智能体命令（pi, claude, codex, opencode, kimi, agy, ...）
max_session_duration = 3600      # 单次会话超时秒数（0 表示不限）
watch_dirs = ["messages/inbox"]  # 触发即时唤醒的监控目录（[] 关闭监听）
project_dirs = []                # 关联的外部代码目录（语音助手与提示词只读可见）

# 可选：注入到每次智能体会话进程的环境变量
[provider]
name = "anthropic"
env = { ANTHROPIC_API_KEY = "sk-ant-..." }
```

| 字段 | 默认值 | 说明 |
| --- | --- | --- |
| `agent` | `"pi"` | `PATH` 上可执行的智能体运行器命令（支持自定义参数）。新建休眠舱默认继承 `cryohub.toml` 的 `default_agent`；也可在 **⋯ Chamber controls → Settings → Agent** 修改（会重写 `cryo.toml`，下次重启生效；若该休眠舱启动时传入了 `cryo start --agent ...`，写入 `timer.json` 的 CLI 覆盖会在重启间保持，需先 `cryo cancel` 再不带 `--agent` 重新启动）。 |
| `max_session_duration` | `3600` | 单次会话最长运行秒数（`0` 不限）。在 `hibernate --linger` 回复窗口停留期间暂停计时。 |
| `watch_dirs` | `["messages/inbox"]` | 通过操作系统文件事件监听的目录列表，出现新文件即唤醒智能体。非绝对路径相对休眠舱目录解析；设为 `[]` 关闭即时唤醒。 |
| `project_dirs` | `[]` | 关联的外部项目或代码仓库路径。会出现在后台智能体提示词中，并以严格只读模式（遵循 `.gitignore` 与敏感文件过滤）同时开放给所有者及受邀访客的语音助手（Git 快照仅所有者可见）。在休眠舱设置页只读展示。 |

### `[provider]` {#provider}

单个活动 Provider 配置，其 `env` 映射会在每次派生智能体进程时注入环境（注意：`PATH` 为保留变量，在 `[provider].env` 中会被忽略，守护进程始终使用宿主机/服务的 `PATH` 解析智能体可执行文件）：

```toml
[provider]
name = "anthropic"
env = { ANTHROPIC_API_KEY = "sk-ant-...", OPENCODE_MODEL = "claude-sonnet-4-20250514" }
```

::: warning 请勿将密钥提交到 Git
`cryo init` 默认忽略 `.cryo/`，但不会忽略 `cryo.toml`。若要对休眠舱目录做版本控制，请将 `cryo.toml` 加入 `.gitignore`，或改为直接在宿主机环境变量中导出 API Key。
:::

*（旧版 `[[providers]]` 数组目前仍向后兼容读取首项并输出弃用警告，请迁移为单 `[provider]`。）*

## `cryohub.toml`

路径为 `${XDG_CONFIG_HOME:-$HOME/.config}/cryo/cryohub.toml`。启动时会严格校验未知字段，拼写错误会直接报错退出。

```toml
host = "127.0.0.1"
port = 8765
chamber_root = "/Users/alice/.cryo/chambers"
default_agent = "pi"
public = true
owner_name = "human"
public_hosts = ["agents.example.com"]
# console_dir = "/absolute/path/to/console/dist"  # 仅用于前端开发覆盖
```

| 字段 | 默认值 | 说明 |
| --- | --- | --- |
| `host` | `"127.0.0.1"` | 监听地址。免鉴权模式（`public = false`）拒绝非回环地址。 |
| `port` | `8765` | 监听端口。 |
| `chamber_root` | `~/.cryo/chambers` | 通过控制台 **+ New chamber** 创建休眠舱的默认根目录。 |
| `default_agent` | `"pi"` | 宿主机新建休眠舱的默认运行器（控制台与 `cryo init` 共用），不影响既有休眠舱。在控制台设置页修改后立即生效，无需重启。 |
| `public` | `true` | 对 REST/SSE `/api` 接口强制启用 Bearer 鉴权（浏览器语音房间 WebSocket 升级使用通过 `/api` 签发的 30 秒一次性票据），仅通过 `cryohub start --no-public` 显式关闭。 |
| `owner_name` | `"human"` | 公开模式下所有者发送消息时写入的发件人名称。 |
| `public_hosts` | `[]` | 额外允许的 `Host` 请求头白名单（配合 Tailscale Serve 或 Caddy 反向代理必填）。 |
| `console_dir` | *（内嵌）* | 覆盖内嵌控制台的 Vite `console/dist` 绝对路径（仅开发调试使用）。 |

手动编辑 `cryohub.toml` 后运行 `cryohub restart` 生效。

## `cryohub-voice.toml` {#cryohub-voice-toml}

<span id="cryohub-voicetoml"></span>

路径为 `${XDG_CONFIG_HOME:-$HOME/.config}/cryo/cryohub-voice.toml`（请设置 `chmod 600`）。

```toml
provider = "doubao"
max_visitor_call_secs = 900
max_collaborator_call_secs = 3600

[doubao]
api_key = "<your-doubao-seed-realtime-api-key>"
# ws_url = "wss://openspeech.bytedance.com/api/v3/seedrealtime"
# model = "1.3.0.0"
# voice = "zh_female_vv_jupiter_bigtts"
# speed = 0
# loudness = 0
# enable_websearch = false

[search]
provider = "duckduckgo"              # "duckduckgo"、"tavily" 或 "brave"
# api_key = "..."                    # tavily / brave 必填
timeout_secs = 8

# 可选：OpenAI 兼容聊天接口，用于生成更丰富的通话摘要
# [summarizer]
# base_url = "https://ark.cn-beijing.volces.com/api/v3"
# api_key = "<your-llm-api-key>"
# model = "<model-or-endpoint-id>"
# timeout_secs = 15

[outbound_calls]
enabled = true
ring_timeout_secs = 90
min_interval_secs = 300
# quiet_hours = "23:00-08:00"
urgent_bypasses_quiet_hours = false
# webhook_url = "https://hooks.example.com/cryochamber-ring"
# webhook_bearer = "<optional-bearer-token>"
```

| 配置段 / 字段 | 默认值 | 说明 |
| --- | --- | --- |
| `provider` | `"doubao"` | 实时语音提供方（`"doubao"` / `"doubao-seed-realtime"`）。配置非空 `[doubao].api_key` 后自动启用语音房间。 |
| `max_visitor_call_secs` | `900` | 讨论（Discuss）邀请的单次通话上限秒数（`0` 不限）；所有者不限时长。 |
| `max_collaborator_call_secs` | `3600` | 协作（Collaborator）邀请的单次通话上限秒数（`0` 不限）。 |
| `[doubao].api_key` | *（必填）* | 豆包实时语音（Doubao-Seed-Realtime）API Key。 |
| `[doubao].ws_url`, `model`, `voice`, `speed`, `loudness` | 火山引擎默认值 | WebSocket 地址、模型版本（`"1.3.0.0"`）、音色 ID 及语速/音量调节。 |
| `[search].provider`, `api_key`, `timeout_secs` | `"duckduckgo"`、空、`8` | 语音助手 `web_search` 工具使用的搜索后端。 |
| `[summarizer]` | *（可选）* | 用于生成通话摘要的 OpenAI 兼容接口（未配置或超时时回退为本地摘要；**New TODOs** 始终显式列出）。 |
| `[outbound_calls].enabled` | `true` | `cryo-agent call` 主动来电总开关。 |
| `[outbound_calls].ring_timeout_secs` | `90` | 无人接听超时转为未接来电摘要的秒数。 |
| `[outbound_calls].min_interval_secs` | `300` | 单个休眠舱主动来电的最小冷却间隔秒数。 |
| `[outbound_calls].quiet_hours` | *（未设）* | 本地时间免打扰区间 `"HH:MM-HH:MM"`（支持跨零点如 `"23:00-08:00"`）。 |
| `[outbound_calls].urgent_bypasses_quiet_hours` | `false` | 是否允许 `--urgency urgent` 穿透免打扰时段。 |
| `[outbound_calls].webhook_url`, `webhook_bearer` | *（未设）* | 每次响铃触发的可选 HTTP POST Webhook，发送 `call_ring` JSON 载荷（含 `chamber_id`、`chamber_name`、`request_id`、`subject`、最多 240 字符的 `brief`、`urgency`、`expires_at`、`expires_at_ms`）。由于载荷包含来电主题与简报，请使用带鉴权的端点，若推送到 `ntfy.sh` 等公共中继务必使用不可猜测的私有主题名。 |

编辑 `cryohub-voice.toml` 后运行 `cryohub restart` 生效。

## 命令行覆盖与配置/状态区分

传给 `cryo start` 的参数（如 `cryo start --agent claude --max-session-duration 1800`）仅对本次运行生效并保存在 `timer.json`，不会修改 `cryo.toml`。

| 文件 | 作用域 | `cryo cancel` 后保留 |
| --- | --- | :---: |
| `cryo.toml` | 单个休眠舱配置 | 是 |
| `timer.json` | 运行时 PID 锁、会话计数、命令行临时覆盖 | 否 |
| `cryohub.toml` | 宿主机全局 Cryohub 配置 | 是 |
| `cryohub-voice.toml` | 宿主机语音与来电密钥配置（`0600`） | 是 |
