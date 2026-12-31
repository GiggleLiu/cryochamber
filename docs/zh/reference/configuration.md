# 配置参考

Cryochamber 使用宿主机级 TOML 配置文件加一个 SQLite 数据库（`$CRYO_HOME/cryohub.db`，默认 `~/.cryo/cryohub.db`）：

- **`cryohub.toml`** —— 宿主机全局中心配置（`~/.config/cryo/cryohub.toml`）。
- **`cryohub-agents.toml`** —— 可选的宿主机命名后台智能体配置与各配置项环境变量密钥（`~/.config/cryo/cryohub-agents.toml`，权限 `0600`）。
- **`cryohub-voice.toml`** —— 宿主机语音房间与主动来电密钥/配置（`~/.config/cryo/cryohub-voice.toml`，权限 `0600`）。
- **单舱配置**（`agent`、`max_session_duration`、`project_dirs`、`watch_dirs`、可选 Provider 环境变量）直接存储在 `cryohub.db` 中；常驻指令存放在 `<chamber>/AGENTS.md`。

## 单舱配置与 Provider 环境变量 {#provider}

通过控制台的 **+ 新建休眠舱**（支持 `agent`、可选 Git 仓库、可选 Provider API Key / 模型）或 `cryohub ch create`（支持 `--agent`、`--attach`、`--watch`、`--git`、`--instructions`、`--no-start`）创建休眠舱时，Cryohub 会将单舱配置持久化到 `cryohub.db`。已停止的 v0.4 休眠舱（`cryo.toml`）会在首次启动时自动迁移（升级前请先用 `cryo cancel` 停止旧版守护进程）：

| 字段 | 默认值 | 说明 |
| --- | --- | --- |
| `agent` | 宿主机 `default_agent`（`"pi"`） | `PATH` 上可执行的智能体运行器命令（或 `cryohub-agents.toml` 中的命名 `profile:<id>`），可在控制台 **+ 新建休眠舱** 或 `cryohub ch create --agent` 中指定，也可随时在休眠舱 **顶部状态栏 → 智能体设置 → 执行智能体** 修改（下次重启生效）。 |
| `max_session_duration` | `3600` | 单次会话最长运行秒数（`0` 不限；兼容迁移自旧版 `cryo.toml` 的值）。在 `hibernate --linger` 回复窗口停留期间暂停计时。 |
| `project_dirs` | `[]` | 关联的外部代码目录（`cryohub ch create --attach <dir>` 或克隆的仓库）。会出现在后台智能体提示词中，并以严格只读模式（遵循 `.gitignore` 与敏感文件过滤）同时开放给所有者及受邀访客的语音助手（Git 快照仅所有者可见）。 |
| `watch_dirs` | `[]` | 可选的外部监控目录（`cryohub ch create --watch <dir>`），出现文件变更时唤醒智能体。内部消息与待办均通过进程内 SQLite 通知即时唤醒，无需文件监听。 |
| Provider 环境变量 | *（可选）* | 通过控制台 **+ 新建休眠舱 → Provider** 折叠区配置的单一 Provider 环境变量（或迁移自旧版 `[provider]`），会在每次派生智能体进程时注入环境（`PATH` 为保留变量并被忽略，始终使用宿主机/服务的 `PATH` 解析可执行文件）。 |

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
| `default_agent` | `"pi"` | 宿主机新建休眠舱的默认运行器（控制台与 `cryohub ch create` 共用），不影响既有休眠舱。可通过 `cryohub.toml`、`cryohub-agents.toml`（`default = true` / `default_agent`）、`cryohub setup`、`cryohub start --default-agent` 或 `POST /api/config` 设置。 |
| `public` | `true` | 对 REST/SSE `/api` 接口强制启用 Bearer 鉴权（浏览器语音房间 WebSocket 升级使用通过 `/api` 签发的 30 秒一次性票据），仅通过 `cryohub start --no-public` 显式关闭。 |
| `owner_name` | `"human"` | 公开模式下所有者发送消息时写入的发件人名称。 |
| `public_hosts` | `[]` | 额外允许的 `Host` 请求头白名单（配合 Tailscale Serve 或 Caddy 反向代理必填）。 |
| `console_dir` | *（内嵌）* | 覆盖内嵌控制台的 Vite `console/dist` 绝对路径（仅开发调试使用）。 |

手动编辑 `cryohub.toml` 后运行 `cryohub restart` 生效。

## `cryohub-agents.toml` {#cryohub-agents-toml}

路径为 `${XDG_CONFIG_HOME:-$HOME/.config}/cryo/cryohub-agents.toml`（请设置 `chmod 600`，拒绝加载同组或其他用户可写的文件）。该文件可选：未配置时，Cryohub 会自动探测 `PATH` 中已安装的内置运行器（`pi`、`agy`、`opencode`、`codex`、`kimi`）。

```toml
default_agent = "codex-fast"

[[agents]]
id = "codex-fast"
name = "Codex (GPT-5.5)"
command = "codex -m gpt-5.5"
default = true
[agents.env]
OPENAI_API_KEY = "<your-openai-api-key>"

[[agents]]
id = "pi-qwen"
name = "Pi (Qwen Coder)"
command = "pi --provider dashscope --model qwen3-coder-plus"
[agents.env]
DASHSCOPE_API_KEY = "<your-dashscope-api-key>"

[[agents]]
id = "agy"
name = "Antigravity"
command = "agy"
```

| 字段 | 默认值 | 说明 |
| --- | --- | --- |
| `default_agent` | 首个 `[[agents]]`（或标记 `default = true` 者） | 未在 `cryohub.toml` 显式覆盖 `default_agent` 时，新建休眠舱使用的默认配置 ID。 |
| `[[agents]].id` | *（必填）* | 稳定的配置标识（`[A-Za-z0-9._-]`，最多 64 字符）。休眠舱以 `profile:<id>` 形式持久化保存引用（CLI 参数兼容 `<id>` 与 `profile:<id>`），删除配置时安全失败而不回退执行同名二进制。 |
| `[[agents]].name` | `id` | 在所有者控制台下拉菜单中展示的名称。 |
| `[[agents]].command` | *（必填）* | 每次休眠舱唤醒时执行的完整 CLI 命令与参数；必须为绝对路径或与工作目录无关的 `PATH` 命令（拒绝 `./worker` 等相对路径）。 |
| `[[agents]].default` | `false` | 可替代顶层 `default_agent`（最多只能有一项设为 `true`）。 |
| `[agents.env]` | `{}` | 派生后台智能体进程时注入的服务端环境变量（如 API Key 或自定义端点）。严格保存在此 `0600` 文件中，永不下发给 `/api` 客户端或写入 `cryohub.db`。禁止覆盖保留变量（`PATH`、`CRYO_CHAMBER_DIR`、`CRYO_HUB_SOCK`、`CRYO_SESSION_TOKEN`）。 |

Cryohub 在每次休眠舱唤醒和配置读取时都会重新加载 `cryohub-agents.toml`，因此轮换密钥或升级模型参数会在下次会话自动生效，无需逐个修改休眠舱。非敏感的 `worker_agents` 列表仅对所有者令牌可见（协作者与讨论访客不可见）。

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
| `provider` | `"doubao"` | 未配置 `[[agents]]` 时的单助手兼容提供方（`doubao` 或 `qwen`）。 |
| `default_agent` | 首个 `[[agents]]`（或标记 `default = true` 者） | 配置 `[[agents]]` 且客户端语言未命中任何项时的默认回退语音助手 ID。 |
| `[[agents]]` | *（可选；未配置时按 `provider` 自动合成单助手）* | 向客户端公开的命名语音助手列表，支持 `id`、可选 `name`、`provider`、BCP-47 `languages`（如 `["zh"]`、`["en"]`）、可选 `default = true`、`voice` / `model` / `ws_url` / `api_key`、`[agents.opening]` 以及 `[agents.doubao]` / `[agents.qwen]` 覆盖。未填写的密钥与参数自动继承顶层 `[doubao]` / `[qwen]` 与 `[opening]`；密钥永不下发给客户端。 |
| `[opening].inbound`, `owner`, `guest`, `outbound` | 内置中文（`en` 助手内置英文）开场白 | 共用的[开场白模板](/zh/guide/voice-and-calls#自定义开场白)（可在 `[agents.opening]` 按助手单独覆盖）。空字符串表示先听。 |
| `[qwen].api_key`, `ws_url` | 选择 Qwen 时需填写密钥 | DashScope API Key，默认端点为 `wss://dashscope.aliyuncs.com/api-ws/v1/realtime`。 |
| `[qwen].model`, `voice`, `transcription_model` | `qwen3.5-omni-plus-realtime`, `Jennifer`, `qwen3-asr-flash-realtime` | 模型、音色与语音识别模型。 |
| `[qwen].vad_type`, `vad_threshold`, `silence_duration_ms` | `semantic_vad`, `0.5`, `800` | 语音活动检测方式、阈值（−1 至 1）与静音时长（200 至 6000 毫秒）。 |
| `max_visitor_call_secs` | `900` | 讨论（Discuss）邀请的单次通话上限秒数（`0` 不限）；所有者不限时长。 |
| `max_collaborator_call_secs` | `3600` | 协作（Collaborator）邀请的单次通话上限秒数（`0` 不限）。 |
| `[doubao].api_key` | 选择豆包时必填 | 豆包实时语音（Doubao-Seed-Realtime）API Key。 |
| `[doubao].ws_url`, `model`, `voice`, `speed`, `loudness` | 火山引擎默认值 | WebSocket 地址、模型版本（`"1.3.0.0"`）、音色 ID 及语速/音量调节。 |
| `[search].provider`, `api_key`, `timeout_secs` | `"duckduckgo"`、空、`8` | 语音助手 `web_search` 工具使用的搜索后端。 |
| `[summarizer]` | *（可选）* | 用于生成通话摘要的 OpenAI 兼容接口（未配置或超时时回退为本地摘要；**New TODOs** 始终显式列出）。 |
| `[outbound_calls].enabled` | `true` | `cryo-agent call` 主动来电总开关。 |
| `[outbound_calls].ring_timeout_secs` | `90` | 无人接听超时转为未接来电摘要的秒数。 |
| `[outbound_calls].min_interval_secs` | `300` | 单个休眠舱主动来电的最小冷却间隔秒数。 |
| `[outbound_calls].quiet_hours` | *（未设）* | 本地时间免打扰区间 `"HH:MM-HH:MM"`（支持跨零点如 `"23:00-08:00"`）。 |
| `[outbound_calls].urgent_bypasses_quiet_hours` | `false` | 是否允许 `--urgency urgent` 穿透免打扰时段。 |
| `[outbound_calls].webhook_url`, `webhook_bearer` | *（未设）* | 每次响铃触发的可选 HTTP POST Webhook，发送 `call_ring` JSON 载荷（含 `chamber_id`、`chamber_name`、`request_id`、`subject`、最多 240 字符的 `brief`、`urgency`、`expires_at`、`expires_at_ms`）。由于载荷包含来电主题与简报，请使用带鉴权的端点，若推送到 `ntfy.sh` 等公共中继务必使用不可猜测的私有主题名。 |

Cryohub 会在每次新通话开始时重新读取 `cryohub-voice.toml`。

## 运行时文件与环境变量

设置 `CRYO_HOME`（默认 `~/.cryo`）可自定义数据库、Unix 套接字与托管休眠舱目录的存放位置：

| 路径 | 作用域 | 用途 |
| --- | --- | --- |
| `$CRYO_HOME/cryohub.db` | 全局（权限 `0600`） | SQLite WAL 存储：休眠舱、消息、待办、反馈、来电、令牌与推送订阅 |
| `$CRYO_HOME/hub.sock` | 全局（权限 `0600`） | `cryo-agent` 与 `cryohub ch` 共用的单一 Unix 域套接字 |
| `$CRYO_HOME/chambers/<slug>/` | 单舱 | `AGENTS.md`、`attachments/`、`calls/`、`articles/`、`.knowledge/`、`repo/`、`agent.log` |
| `~/.config/cryo/cryohub.toml` | 全局 | 宿主机全局网络与默认设置 |
| `~/.config/cryo/cryohub-voice.toml` | 全局（权限 `0600`） | 宿主机语音与主动来电密钥配置 |
