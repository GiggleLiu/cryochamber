# 配置

每个 chamber 都通过其目录下的 `cryo.toml` 文件进行配置。`cryo init` 会创建一个带合理默认值的配置。主机级 hub 配置位于 `cryohub.toml`，可选的语音房间与主动来电配置位于 `cryohub-voice.toml`。

## `cryo.toml`

```toml
# cryo.toml — cryochamber 项目配置
agent = "pi"                     # 智能体命令 (pi, opencode, claude, codex, kimi, agy, ...)
max_session_duration = 3600      # 会话超时秒数 (0 = 不超时)
watch_dirs = ["messages/inbox"]  # 监听以实现响应式唤醒的目录 ([] 表示禁用)
project_dirs = []                # 可选关联的外部项目/仓库目录（语音助手只读访问）
zulip_poll_interval = 5          # Zulip 同步轮询间隔（秒）

# 注入到每个智能体会话的 Provider 环境变量（可选）。
[provider]
name = "anthropic"               # 显示名称，在 `cryo status` 中展示
env = { ANTHROPIC_API_KEY = "sk-ant-..." }  # 派生智能体时设置的环境变量
```

| 字段 | 默认值 | 说明 |
|-------|---------|-------------|
| `agent` | `"pi"` | 要运行的智能体命令。内置支持 `"pi"`、`"opencode"`、`"claude"`、`"codex"`、`"kimi"`、`"agy"`（Antigravity CLI），或 `PATH` 上的任何可执行文件。除非 `cryo init --agent` 或控制台的 *+ New chamber* 显式指定，新 chamber 默认使用主机级 `default_agent`。owner 也可以在 **⋯ Chamber controls → Settings → Agent** 中修改：这会重写本文件（其中的注释和未知键不会保留），并在该 chamber 下次重启时生效。 |
| `max_session_duration` | `3600` | 会话超时秒数。`0` 表示禁用超时。 |
| `watch_dirs` | `["messages/inbox"]` | 守护进程监听新文件的目录列表，用于响应式唤醒智能体。路径相对于 chamber 目录解释，除非是绝对路径。设为 `[]` 可完全禁用响应式唤醒。 |
| `project_dirs` | `[]` | 可选关联的外部项目或代码仓库路径列表。语音房间助手会以严格只读方式访问这些目录（过滤 `.gitignore` 与敏感文件），并为 owner 提供只读 Git 快照；chamber 智能体也会在唤醒提示中看到它们。可在 **⋯ Chamber controls → Settings → Project folders** 只读查看。 |
| `zulip_poll_interval` | `5` | `cryo-zulip sync` 轮询 Zulip 的间隔（秒）。`cryo-zulip sync --interval N` 可单次覆盖它。 |

> **回复窗口不在此处配置。**休眠成功后会话为后续消息保持打开的时长由智能体在每次休眠时自行选择：`cryo-agent hibernate --linger <秒数>`（省略 = 300 秒，上限 86400；`0` 表示立即入睡）。休眠驻留期间会话计时暂停，且每一轮后续消息都会重新发放工作预算，因此较长的 linger 可能让同一会话远远超过 `max_session_duration`。

## `[provider]`

Cryochamber 只支持一个活动的 provider 配置。`[provider]` 表携带一个显示用 `name` 和一个 `env` 映射，包含注入到每个派生智能体会话的环境变量——智能体模型的 API 密钥就放在这里。

```toml
[provider]
name = "anthropic"
env = { ANTHROPIC_API_KEY = "sk-ant-...", OPENCODE_MODEL = "claude-sonnet-4-20250514" }
```

配置好之后，`cryo status` 会显示 provider 名称。

> **安全提示**：`[provider].env` 下的值是机密。`cryo init` 会写入一个忽略 `.cryo/` 的 chamber `.gitignore`，但 `cryo.toml` 本身**不会**被 gitignore——如果你提交或推送这个 chamber，请让 API 密钥远离版本控制。要么把 `cryo.toml` 加入你自己的 `.gitignore`，要么不把密钥写进 `cryo.toml`，而是在 `cryo start` 之前把它们导出到环境变量中。

### 遗留 `[[providers]]`（已弃用）

旧配置使用 `[[providers]]` 数组。出于向后兼容它仍会被接受，但只会使用第一项——provider 轮换已被移除。加载使用 `[[providers]]` 的配置会打印弃用警告，下一次 `save` 会把它重写为规范的单一 `[provider]` 形式。请迁移到 `[provider]`。

## `cryohub.toml`

Cryohub 设置位于 `$XDG_CONFIG_HOME/cryo/cryohub.toml`；若未设置 `XDG_CONFIG_HOME`，则位于 `~/.config/cryo/cryohub.toml`。默认的本地仪表盘 URL 是 `http://127.0.0.1:8765`。仪表盘的 **+ New chamber** 表单会在配置的 `chamber_root` 下创建 chamber，默认是 `~/.cryo/chambers`。

```toml
host = "127.0.0.1"
port = 8765
chamber_root = "/Users/alice/.cryo/chambers"
default_agent = "pi"
public = true
owner_name = "human"
public_hosts = []
# console_dir = "/absolute/path/to/console/dist"   # 可选覆盖，见下文
```

对于项目自有的 chamber 集合，把 `chamber_root` 设为项目路径，例如 `/path/to/project/.cryo/chambers`。

未知的键会被拒绝：像 `console-dir` 这样的拼写错误会让 `cryohub start` 报错并指出该键，而不是被静默忽略。

| 字段 | 默认值 | 说明 |
|-------|---------|-------------|
| `host` | `"127.0.0.1"` | 全局仪表盘服务的绑定地址。开放模式（`public = false`）会拒绝绑定非回环地址。 |
| `port` | `8765` | 全局仪表盘服务的 TCP 端口。 |
| `chamber_root` | `~/.cryo/chambers` | 从仪表盘 UI 创建的 chamber 的默认位置。 |
| `default_agent` | `"pi"` | 由控制台或普通 `cryo init` 创建新 chamber 时使用的主机级智能体命令。可在控制台的「设置」中修改、直接编辑此文件，或运行 `cryohub start --default-agent <命令>`。显式的 `cryo init --agent <命令>` 或 *+ New chamber* 中的单独选择优先。现有 chamber 保留自己的 `cryo.toml`。 |
| `public` | `true` | 是否对每个 `/api` 路由强制 bearer token 鉴权。默认开启；在此默认之前写下的、缺少该键的配置文件同样按 `true` 加载，而显式的 `public = false` 会保持开放模式。只有 `cryohub start --no-public` 会清除——普通的 `cryohub start` 保持这里保存的值。 |
| `owner_name` | `"human"` | 公开模式下 owner 发送的消息所标记的发送者名字。客户端提供的 `from` 会被忽略。 |
| `public_hosts` | `[]` | 在回环地址和 `host` 之外额外接受的 `Host` 头值。当反向代理转发公网主机名时需要设置。 |
| `console_dir` | *（未设置——使用内嵌版本）* | 从此目录提供 [Agent Console](../agent-console.md)，而不是使用 `cryohub` 二进制中内嵌的构建。必须是指向 vite `dist/` 的绝对路径。仅用于开发和自定义构建。 |

控制台修改 `default_agent` 后无需重启 hub。下一次创建 chamber 时会使用新命令；现有 chamber 不会被重写。与这里的其他键一样，手工编辑本文件要到下次 `cryohub restart` 才被读取。保存该设置、修改某个 chamber 的 agent、传入 `cryohub start --default-agent` 以及启动 chamber 时，都会检查命令的可执行文件是否可用。

### 提供 Agent Console

[Agent Console](../agent-console.md) 是 hub 的网页界面——没有其他仪表盘——并且它**内嵌在二进制中**：`cryohub start` 无需任何配置即可提供它。

hub 对 `/` 和任何客户端路由返回控制台的 `index.html`，从 `/assets/` 提供带不可变缓存的哈希资源，并保持 `/api` 不受影响。控制台来源之外的任何内容都不可访问——`../` 路径或指向覆盖目录之外的符号链接都会得到 404。即使在 `--public` 下，控制台自身的页面也不需要鉴权，因为它们就是登录页；每个 `/api` 路由都在 bearer token 之后。

只有在需要提供不同构建时才设置 `console_dir`（`make console-build` 会生成 `console/dist/`）。它必须是**绝对路径**：hub 会基于服务进程的工作目录规范化它，而工作目录由 launchd/systemd 决定。`cryohub status` 会报告当前生效的来源。如果覆盖目录中没有 `index.html`——或者二进制在构建时没有内嵌控制台且没有覆盖——hub 会对页面返回一个简短的设置页（HTTP 503），而不是空白的 404；API 全程正常工作。

### 反向代理之后

hub 会拒绝 `Host` 头既不是回环地址也不是已配置主机的请求——这正是阻止恶意页面通过 DNS 重绑定操控回环服务的机制。保留公网主机名的代理（Caddy 的默认行为）因此需要放行该名字：

```toml
public_hosts = ["agents.example.com"]
```

另一种做法是让代理改写它——在 Caddy 中，在 `reverse_proxy` 块内加 `header_up Host 127.0.0.1`。

## `cryohub-voice.toml` {#cryohub-voicetoml}

可选的主机本地配置，用于开启**语音房间（Voice Rooms）**与**智能体主动来电（`cryo-agent call`）**。位于 `$XDG_CONFIG_HOME/cryo/cryohub-voice.toml`（默认 `~/.config/cryo/cryohub-voice.toml`），与 `cryohub.toml` 分离存放，确保 API 密钥仅对本机 owner 可见且绝不会出现在任何 HTTP 响应或 chamber 配置中。请设置权限为 `chmod 600 ~/.config/cryo/cryohub-voice.toml`（若权限过宽，Cryohub 启动时会打印警告）。

```toml
provider = "doubao"
max_visitor_call_secs = 900          # Discuss 访客单次通话上限秒数（0 = 不限）
max_collaborator_call_secs = 3600    # Collaborate 协作者单次通话上限秒数（0 = 不限）

[doubao]
api_key = "<your-doubao-seed-realtime-api-key>"
# ws_url = "wss://openspeech.bytedance.com/api/v3/seedrealtime"
# model = "1.3.0.0"
# voice = "zh_female_vv_jupiter_bigtts"
# speed = 0                          # 语速微调
# loudness = 0                       # 音量微调
# enable_websearch = false           # 火山引擎内置搜索（需同时配置 volc_websearch_api_key）

[search]
provider = "duckduckgo"              # "duckduckgo"（免密钥默认）、"tavily" 或 "brave"
# api_key = "..."                    # 使用 tavily / brave 时必填
timeout_secs = 8

# 可选：配置 OpenAI 兼容大模型生成更丰富的通话摘要
# [summarizer]
# base_url = "https://ark.cn-beijing.volces.com/api/v3"
# api_key = "<your-llm-api-key>"
# model = "<model-or-endpoint-id>"
# timeout_secs = 15

# 智能体主动来电（`cryo-agent call`）的防打扰规则
[outbound_calls]
enabled = true
ring_timeout_secs = 90               # 未接听响铃超时秒数（超时转为 missed）
min_interval_secs = 300              # 同一 chamber 两次主动来电的最小冷却间隔
# quiet_hours = "23:00-08:00"        # 本地勿扰时段
urgent_bypasses_quiet_hours = false  # 是否允许 `--urgency urgent` 穿透勿扰时段
# webhook_url = "https://ntfy.sh/my-cryochamber-topic"
# webhook_bearer = "<optional-bearer-token>"
```

| 配置段 / 字段 | 默认值 | 说明 |
|---------------|--------|------|
| `provider` | `"doubao"` | 实时语音提供方（`"doubao"` / `"doubao-seed-realtime"`）。填好 `[doubao].api_key` 后语音房间自动启用。 |
| `max_visitor_call_secs` | `900` | `visitor`（Discuss）邀请链接的单次通话时长上限（秒，`0` 表示不限）。Owner 通话无时长限制。 |
| `max_collaborator_call_secs` | `3600` | `collaborator` 邀请链接的单次通话时长上限（秒，`0` 表示不限）。 |
| `[doubao].api_key` | *（开启语音必填）* | Doubao-Seed-Realtime API key。 |
| `[doubao].ws_url`、`model`、`voice`、`speed`、`loudness` | 火山引擎默认值 | 实时 WebSocket 地址、模型版本（`"1.3.0.0"`）、音色 ID 与语速/音量调节。 |
| `[search].provider`、`api_key`、`timeout_secs` | `"duckduckgo"`、`None`、`8` | 语音房间 `web_search` 工具使用的联网搜索后端（`"duckduckgo"`、`"tavily"` 或 `"brave"`）。 |
| `[summarizer]` | *（可选）* | 通话结束后用于生成房间摘要的 OpenAI 兼容接口。未配置或超时时自动降级为本地确定性摘要，且通话中新建的 TODO 始终会明确列出。 |
| `[outbound_calls].enabled` | `true` | `cryo-agent call` 总开关。 |
| `[outbound_calls].ring_timeout_secs` | `90` | 响铃超时秒数；超时后标记为未接并在对话流发布未接来电简报。 |
| `[outbound_calls].min_interval_secs` | `300` | 单个 chamber 两次主动来电之间的最小间隔秒数。 |
| `[outbound_calls].quiet_hours` | *（未设置）* | 本地时间勿扰窗口 `"HH:MM-HH:MM"`（支持跨午夜，如 `"23:00-08:00"`）。 |
| `[outbound_calls].urgent_bypasses_quiet_hours` | `false` | `--urgency urgent` 是否允许在勿扰时段响铃。 |
| `[outbound_calls].webhook_url`、`webhook_bearer` | *（未设置）* | 可选 HTTP POST webhook，每次 `call_ring` 时通知外部推送服务（ntfy、Bark、Pushover、飞书等）。 |

修改 `cryohub-voice.toml` 后请运行 `cryohub restart` 使其生效。

## 从命令行覆盖配置

传给 `cryo start` 的旗标会覆盖本次会话的 `cryo.toml`。这些覆盖项存储在 `timer.json`（运行时状态）中，不会修改 `cryo.toml`。

```bash
cryo start --agent claude
cryo start --max-session-duration 3600
```

## 配置与状态

| 文件 | 用途 | 跨运行保留 |
|------|---------|----------------------|
| `cryo.toml` | 项目配置。 | 是 |
| `timer.json` | 运行时状态：会话编号、PID 锁、CLI 覆盖项。 | 否 |
| `cryohub.toml` | 主机级 Cryohub 配置。 | 是 |
| `cryohub-voice.toml` | 主机级语音房间与主动来电密钥/配置（`0600`）。 | 是 |
