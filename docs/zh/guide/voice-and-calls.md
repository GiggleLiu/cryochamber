# 语音房间与主动来电

在 Cryohub 宿主机配置语音后，每个休眠舱都会升级为**语音优先房间**：你可以随时拨通实时通话、边聊边在屏幕上查看代码与图表，也可以让遇阻的后台智能体直接呼叫你的手机或 Mac。

![Cryochamber 语音优先房间](/images/voice-room.png)

## 语音优先底部栏

**所有者**与**协作者**房间采用简洁的三键底部栏（**讨论访客 Discuss** 则进入专属的**语音 + 反馈**访客视图，仅提供主呼叫按钮与私密反馈框，不提供开发聊天输入框）：

- **中间电话按钮：** 发起全双工 1 对 1 实时语音通话。
- **左侧键盘按钮：** 在语音模式与文字输入框之间一键切换。
- **右侧回形针按钮：** 无论处于语音还是文字模式，都可随时上传图片或文件附件（单次最多 10 个，单个最大 25 MB）。

通话过程中可以**最小化**通话浮层为顶部状态条，在不挂断的情况下浏览房间历史记录、打开附件，或查看助手实时推送的**视觉卡片（Visual Cards）**（代码片段、文件节选、搜索结果）。除自然语音插话外，助手说话时轻点中央光球也可手动打断。

通话时，如果设备支持切换音频输出，可以点按音频输出按钮来选择扬声器或耳机。Android 设备上只有听筒和扬声器可用时，点按按钮即可在两者之间切换。如果系统提示授予蓝牙权限，请在授权后选择输出设备。

## 语音助手的能力边界

上下文可见性与可用工具按访问权限区分：**所有者**接通时自动预载入常驻指令（`AGENTS.md`）、TODO 列表、实时状态、近期消息与 Git 快照；**协作者（Collaborator）**可见后台智能体状态、未完成待办、近期房间消息、共享通话摘要及关联代码库只读检索工具；**讨论访客（Discuss）**仅可使用关联代码库只读检索、联网搜索与 `submit_feedback`，不可访问内部开发聊天记录、`AGENTS.md`、TODO 列表、实时状态、休眠舱产物或 Git 快照：

| 能力 | 所有者（Owner） | 协作邀请（Collaborator） | 讨论邀请（Discuss） |
| --- | :---: | :---: | :---: |
| 实时语音问答 + 近期房间消息与共享通话摘要 | 支持 | 支持 | 仅语音问答（无内部开发聊天） |
| 后台实时状态与待办进度（语音上下文 + 工作区） | 支持 | 支持（只读） | — |
| 关联代码仓库只读检索（`project_dirs` 与克隆到休眠舱的仓库，按 `.gitignore` 及敏感文件过滤） | 支持 | 支持 | 支持 |
| 所有者私有上下文（`AGENTS.md`、`agent.log`、Git 快照） | 支持 | — | — |
| 实时联网搜索（`web_search`） | 支持 | 支持 | 支持 |
| 派发后台任务 / 登记待办（`add_todo`） | 支持即时（`"now"`）或预约 `at`，可配 `cryo-agent call` 回电 | 仅即时（`"now"`，结果回写聊天流） | — |
| 记录访客反馈（`submit_feedback`） | — | — | 支持 |
| 单次通话时长上限 | 不限 | `max_collaborator_call_secs`（默认 60 分钟） | `max_visitor_call_secs`（默认 15 分钟） |

::: warning 访客可见的代码范围与通话隐私
通过 **Discuss** 或 **Collaborator** 分享休眠舱时，访客的语音助手可以只读访问该休眠舱关联的 `project_dirs`（及克隆到休眠舱中的 Git 仓库）内未被忽略的源码文件；对于 Discuss 访客，即使 `project_dirs` 与休眠舱目录重叠，休眠舱本地的 `attachments/`、`articles/` 与 `.knowledge/` 也会被屏蔽。**所有者**与 **Collaborator** 的通话结束后会自动保存**通话摘要**与归档逐字稿（在主对话流中默认折叠为单行胶囊，支持展开与“在对话中跟进”，完整记录可点击房间**顶部状态栏 → 通话**集中浏览）。**Discuss（访客）**通话严格保持**个人私密**——仅保存在该访客本人令牌下的**我的通话记录**中（不会写入共享房间流或 `<chamber>/calls/`，对其他访客、开发聊天流和后台智能体均不可见）。
:::

所有者或协作者挂断电话后，Cryohub 会自动在房间流中写入一张**通话摘要卡片**，通话中新建的待办会单独列在 **New TODOs** 下，通话逐字稿（上限 250 轮或 64,000 字符）归档至 `<chamber>/calls/`。仅讨论（Discuss）访客的通话摘要与逐字稿仅私密保存在其本人的通话历史中，方便回顾且绝不打扰共享房间流。

## 智能体主动来电（`cryo-agent call`）

运行中的后台智能体遇到阻塞或需要你快速拍板时，可直接发起呼叫：

```bash
cryo-agent call \
  --subject "4 号节点 distance-9 扫描发散" \
  --brief "目前有两种预条件器方案，继续跑需消耗 6 GPU-小时，请确认选哪一种。" \
  --file logs/node4.err \
  --urgency urgent
```

完整流程如下：

1. **响铃通知：** Cryohub 先检查 `[outbound_calls]` 护栏（`enabled`、冷却时间 `min_interval_secs`、免打扰时段 `quiet_hours`），然后同步呼叫所有者：
   - **已打开浏览器或客户端：** 弹出全屏来电界面，展示主题与简报。
   - **Android 原生应用（后台 / 锁屏）：** 前台保活服务拉起系统铃声与全屏接听/拒接界面。
   - **macOS 原生应用（后台 / 菜单栏）：** 播放提示音、推送系统通知、弹跳 Dock 图标并前置窗口。
   - **浏览器 / iOS PWA：** 通过 **Web Push** 推送通知（需在 **Settings → Background call ring** 开启）。
   - **可选 Webhook：** 向 `webhook_url` 发送 JSON 格式的 HTTP `POST`（`type: "call_ring"`，包含 `chamber_id`、`chamber_name`、`request_id`、`subject`、最多 240 字符的 `brief`、`urgency`、`expires_at`、`expires_at_ms`，并可选附带 `Authorization: Bearer <webhook_bearer>`）。可直接对接通用 JSON Webhook 接收端，或通过轻量转发器接入 Pushover / Bark / 飞书等服务。由于载荷包含来电主题与简报，若推送到 `ntfy.sh` 等公共中继，请使用带鉴权的端点或不可猜测的私有主题名。
2. **接听：** 直接进入语音房间，助手已预载入智能体的简报与 `--file` 指向的文件，立刻汇报问题并把你的决定回传给后台智能体。
3. **挂断或未接：** 拒接或超过 `ring_timeout_secs`（默认 90 秒）未接听时，Cryohub 会通知后台智能体，并在房间流中发出一张简明的**未接来电文字摘要**卡片，附带**回拨（Call back）**与**忽略（Dismiss）**按钮。

## 语音配置（`cryohub-voice.toml`） {#setup}

语音配置保存在 `~/.config/cryo/cryohub-voice.toml`（或 `$XDG_CONFIG_HOME/cryo/cryohub-voice.toml`），与 `cryohub.toml` 隔离存放，确保密钥绝不进入任何 HTTP 响应或休眠舱目录。

```bash
mkdir -p ~/.config/cryo
touch ~/.config/cryo/cryohub-voice.toml
chmod 600 ~/.config/cryo/cryohub-voice.toml
```

写入 **豆包实时语音（Doubao-Seed-Realtime）** 配置：

```toml
provider = "doubao"
max_visitor_call_secs = 900
max_collaborator_call_secs = 3600

[doubao]
api_key = "<your-doubao-seed-realtime-api-key>"
# model = "1.3.0.0"
# voice = "zh_female_vv_jupiter_bigtts"   # 也可按需切换火山引擎支持的其他中英文音色

[search]
provider = "duckduckgo"                   # 免密钥默认项；也支持 "tavily" 或 "brave"

# 可选：配置任意 OpenAI 兼容接口，生成更高质量的通话摘要
# [summarizer]
# base_url = "https://ark.cn-beijing.volces.com/api/v3"
# api_key = "<your-llm-api-key>"
# model = "<model-or-endpoint-id>"

[outbound_calls]
enabled = true
ring_timeout_secs = 90
min_interval_secs = 300
# quiet_hours = "23:00-08:00"
urgent_bypasses_quiet_hours = false
# webhook_url = "https://hooks.example.com/cryochamber-ring"
# webhook_bearer = "<optional-bearer-token>"
```

也可以选择 **Qwen-Omni-Realtime**。将文件开头的 `provider` 改为 `"qwen"`，再添加 `[qwen]`。示例使用北京地域的端点，请使用对应地域的 DashScope API Key。

```toml
provider = "qwen"

[qwen]
api_key = "<your-dashscope-api-key>"
model = "qwen3.5-omni-plus-realtime"
voice = "Jennifer"

[opening]
inbound = "你好，欢迎来到 {chamber}，今天想聊些什么？"
owner = ""
outbound = "这里是 {chamber}，想跟你确认一下{subject}。{brief}"
```

### 配置多个语音助手与按语言自动切换

如果希望同时提供多个语音助手（例如中文使用 **豆包**、英文使用 **Qwen**，或同一提供方下的多种音色），可在 `cryohub-voice.toml` 中添加 `[[agents]]` 列表并声明各自的 BCP-47 `languages`。每个条目会自动继承顶层 `[doubao]` / `[qwen]` 与 `[opening]` 的默认配置，也可单独覆盖 `voice`、`model`、`[agents.opening]` 或提供方专属参数（`[agents.doubao]` / `[agents.qwen]`）：

```toml
default_agent = "doubao-zh"

[doubao]
api_key = "<your-doubao-seed-realtime-api-key>"

[qwen]
api_key = "<your-dashscope-api-key>"

[[agents]]
id = "doubao-zh"
name = "Doubao"
provider = "doubao"
languages = ["zh"]

[[agents]]
id = "qwen-en"
name = "Jennifer"
provider = "qwen"
languages = ["en"]
voice = "Jennifer"

[agents.opening]
inbound = "Welcome to {chamber}. What would you like to discuss?"
```

当服务端配置了两个及以上语音助手时，Agent Console 默认采用 **自动（按语言匹配）** 模式，自动根据客户端或浏览器语言选择最合适的语音助手（未命中时回退到 `default_agent` 或首个条目）。如需为单个休眠舱手动指定，可点击房间顶部的 **状态栏 → 智能体设置 → 语音模型**（讨论访客点击顶部标题即可打开仅含 **语音模型** 的精简设置面板），保持全局 `⚙️` 设置、底部语音栏与通话界面简洁。

### 自定义开场白

两个提供方共用 `[opening]`（每个 `[[agents]]` 条目也可通过 `[agents.opening]` 单独覆盖任意字段），保存后从下一通电话开始生效。上例中，协作者和访客会听到欢迎语，所有者主动拨入时助手会先听，智能体来电时助手会说出来电主题和简报。

`owner` 和 `guest` 分别覆盖所有者和受邀用户的 `inbound`。智能体来电单独使用 `outbound`。省略设置时使用内置开场白（默认中文；若语音助手首要语言为 `en` 则默认英文），空字符串表示等待对方先说话。所有模板都支持 `{chamber}`，仅 `outbound` 支持 `{subject}` 和 `{brief}`（简报前 180 个字符）。Qwen 会按提示朗读，实际措辞可能略有变化。

如果 `cryohub-voice.toml` 权限过宽（同组或其他用户可读），Cryohub 会在启动时给出警告。完整字段说明见 [配置参考 → `cryohub-voice.toml`](/zh/reference/configuration#cryohub-voice-toml)。

::: tip 网络与语音流畅度建议
实时语音通过 WebSocket 上行传输 16 kHz PCM 麦克风音频、下行传输 24 kHz PCM 助手语音流。如果你的域名开启了 CDN 代理（如 Cloudflare 橙色云朵）并感觉界面偏慢或通话延迟高，切换为 **仅 DNS（灰色云朵，直连反向代理）** 或使用 **Tailscale** 往往能明显降低抖动与延迟。
:::
