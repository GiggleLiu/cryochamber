# Agent Console

**Agent Console** 是 `cryohub` 提供的网页界面——一个语音优先、可安装的应用，用来与 hub 所知的每一个 chamber 语音通话、阅读汇报并下发指令。每个 chamber 是一条统一的平铺房间消息流，汇总智能体报告、人类指令、文件附件、通话摘要和实时一对一**语音房间（Voice Rooms）**，工作区与 chamber 控制项一步直达。

它**内嵌在 `cryohub` 二进制中**，无需安装：启动 hub，打开它打印的 URL 即可。

```bash
cryohub start        # http://127.0.0.1:8765
```

![Agent Console 显示 chamber 的对话，包含智能体报告、表格和图像](images/agent-console.png)

## 登录

`cryohub start` 默认以**公开模式**运行：每个 `/api` 路由都需要 bearer token，控制台会显示登录页。首次启动会创建 owner token 并打印出来——这一行就是你的登录凭据，请保存好：

```
Owner token (save it — or reprint later with `cryohub token owner`):
3f9c…
```

两种 token 可以打开控制台：

- **Owner token。** 由首次 `cryohub start` 打印，之后随时可用 `cryohub token owner` 再次打印（幂等——始终是同一个密钥）。粘贴到 *Access token* 中。这就是你本人：对每个 chamber 拥有完全控制权。
- **邀请链接。** 持有 owner token 的人铸造一条仅限某个 chamber 的链接（可选 **Discuss** 或 **Collaborate** 权限）发给你。打开链接*就是*登录——token 位于 `#invite=` 片段中，被存储后会在任何其他代码运行之前从地址栏中抹去。

没有账户、密码或邮箱。token 即身份。

`cryohub start --no-public` 可以退出公开模式：没有登录环节，仅限监听 `127.0.0.1`（开放模式下会拒绝绑定非回环地址）。开放模式下分享与邀请链接无法工作。

## Owner 视图与访客视图

| | Owner | Collaborate 邀请 | Discuss（visitor）邀请 |
|---|---|---|---|
| 项目列表 | 全部 chamber，含状态点、下次唤醒、未接来电条、已完成 / 已归档分组 | 仅被邀请的 chamber，平铺 | 仅被邀请的 chamber，平铺 |
| 房间消息流 | 阅读、发文字、上传文件、查看附件 | 阅读、发文字、上传文件、查看附件 | 阅读消息流与附件（隐藏文字输入框） |
| **语音房间** | 实时通话 + 只读代码/Git 快照 + 联网搜索 + `add_todo` + `delegate_to_agent` | 实时通话 + 只读代码 + 联网搜索 + `delegate_to_agent` | 实时通话 + 只读代码 + 联网搜索（不可派发动作） |
| **智能体主动来电** | 接收响铃、接听、拒接、回拨、忽略未接来电 | 从不显示 | 从不显示 |
| **⋯ Chamber 控制**（启动、停止、重启、归档、删除；**Workspace** `Plan · Notes · Todos · Log`、**Settings**） | 有 | 从不显示 | 从不显示 |
| **Invite**（生成 Discuss / Collaborate 链接、People with access、Remove） | 有 | 从不显示 | 从不显示 |
| **+ 新建 chamber**、*Refresh chambers*、*Show completed & archived* | 有 | 从不显示 | 从不显示 |

这张表只是 UI 层面的决定，真正的边界在 hub：每个路由都按**默认拒绝**分类。访客直接调用 owner 路由——chamber 状态、todo、生命周期、来电请求、token 管理——无论应用画了什么都会得到 `403`；访客的实时事件流也从不携带日志行、主动来电或其他 chamber 的消息。

## 创建与删除 chamber

仅 owner 可见的 **+ New chamber** 面板会在一次操作中创建并启动 chamber：

- **Name**：在 `chamber_root` 下创建的 chamber 目录名。
- **Agent**：默认使用 `cryohub.toml` 中的主机级 `default_agent`，也可为该 chamber 单独选择 `pi`、`opencode`、`claude`、`codex`、`kimi` 或 `agy`。
- **Git repository（可选）**：粘贴 `https://`、`http://` 或 `ssh://` 仓库地址，创建前自动克隆到新 chamber 目录中；克隆失败会自动清理，不留半成品。
- **API key（可选，折叠）**：将该 chamber 的 `[provider] env` 密钥（以及 `opencode` / `pi` 的可选模型）写入其 `cryo.toml`。

hub 会在创建任何目录之前检查所选智能体的可执行文件是否可用。如果脚手架创建成功、但 daemon 启动失败，新 chamber 仍会保留，控制台会显示启动错误，修复后可从 **⋯ Chamber controls** 启动。

要删除 chamber，请打开 **⋯ Chamber controls → Delete chamber…**（仅 owner）。操作会停止守护进程并从 Cryohub 注销；对于创建在 `chamber_root` 下的 chamber，还支持一并删除磁盘目录（外部注册的项目目录仅从 hub 移除，不会被删除）。

## 语音房间（Voice Rooms）

在 hub 主机配置好[`cryohub-voice.toml`](./reference/configuration.md#cryohub-voicetoml)后，每个 chamber 底部都会出现微信风格的**语音优先交互栏**：

- 点击**电话按钮**发起一对一实时全双工语音通话；点击**键盘按钮**切换回文字输入框（两种模式下都可以直接上传附件）。
- 通话中可将浮层最小化为顶部紧凑通话条，边聊边翻看房间消息流或检查**可视化卡片**（代码片段、文件内容、搜索结果）。
- 语音助手扮演**前台客服**，chamber 里的编码智能体扮演**后台工程师**：
  - 语音助手启动时即掌握 `plan.md`、`NOTES.md`、近期消息，以及（仅 owner）实时 chamber 状态简报（运行状态、会话编号、下次唤醒、待办 TODO）和 chamber 及关联 `project_dirs` 的只读 Git 快照。
  - 它支持只读查阅 chamber 和 `project_dirs` 文件（自动过滤 `.gitignore` 与敏感文件）及实时联网搜索。
  - 对 **owner**，可直接调用 `add_todo` 记录待办与提醒（经运行中的守护进程实时生效并更新 `next_wake`）。
  - 对 **owner 与协作者**，可通过 `delegate_to_agent` 把重型编码或执行任务派发给后台 chamber 智能体。
- 通话结束后，Cryohub 会保存完整文字记录，并在房间消息流中发布共享的 **Call Summary**——本次通话中新建的所有 TODO 都会以 **New TODOs** 清单明确列出。

## 智能体主动来电与后台响铃

当 chamber 智能体遇到阻塞或需要人类实时决策时，可以调用 [`cryo-agent call`](./reference/cli.md#智能体-ipccryo-agent) 主动致电 owner：

- **打开控制台时**：弹出带主题、简报和紧急程度的来电响铃界面。接听后直接进入预加载了简报和相关文件的语音房间；拒接或超时未接时，Cryohub 会自动在对话流中发出一份简明的**未接来电文字摘要**，方便你忙完后直接文字回复。
- **未接来电条与卡片**：未接或拒接的来电会显示在首页顶部提示条和房间消息流中，支持一键 **Call back（回拨）** 或 **Dismiss（忽略）**。
- **后台响铃**：在 **Settings → Background call ring** 开启后台响铃，即便应用最小化或锁屏也能收到来电：
  - **Android 原生 App**：通过常驻前台服务（`CallMonitorService`）维护鉴权 SSE 长连接（支持 TLS 证书钉定），触发原生来电铃声和锁屏全屏来电界面，支持直接在通知或锁屏上接听/拒接。
  - **macOS 原生 App**：关闭窗口后常驻菜单栏，维护鉴权 SSE 长连接（支持 TLS 证书钉定），来电时弹出系统通知、播放有界系统铃声、跳动 Dock 图标并将窗口置顶。
  - **浏览器 / iOS PWA**：使用标准 Web Push 推送（在 iOS Safari 上请先*添加到主屏幕*，再从主屏幕图标打开并在 Settings 中开启 **Background call ring**）。
  - **外部 Webhook**：可在 `cryohub-voice.toml` 中配置 `[outbound_calls].webhook_url`，将每次 `call_ring` 转发到 ntfy、Bark、Pushover、飞书或自定义接口。

防打扰策略（开关、响铃超时、冷却间隔、勿扰时段、紧急来电穿透勿扰）均在 [`cryohub-voice.toml`](./reference/configuration.md#cryohub-voicetoml) 的 `[outbound_calls]` 中配置。

## 消息与附件

每个 chamber 采用一条平铺的统一消息流。消息正文支持 Markdown（包括表格和围栏代码块），也支持单美元符号包围的行内 LaTeX 与双美元符号包围的块级 LaTeX。控制台在浏览器中渲染并净化这些内容。

添加附件时可点击回形针、把文件拖入编辑框，或从剪贴板粘贴文件。每条消息最多暂存 10 个文件，每个文件不得超过 25 MB。发送前可以看到图片预览、上传进度、移除和重试操作。消息可以只有附件，无需填写文字。

已发送的文件显示为下载卡片。文本文件可以直接预览；PDF 使用浏览器内置阅读器，不支持时可下载后打开。

已上传完成的文件引用会随草稿保存，并在重新加载后恢复。排队中或上传中的文件字节只存在于当前浏览器标签页中；如果上传完成前重新加载页面，需要重新添加这些文件。

## 邀请他人加入某个 chamber

1. 用 owner token 登录，打开该 chamber，点击标题栏的 **Invite**。
2. 可选地为对方命名（留空则依次为 `guest-1`、`guest-2`……；名字在整个 hub 内唯一），选择 **Discuss**（只读语音与消息流）或 **Collaborate**（语音、文字对话、上传附件并委派任务给智能体），然后点击 **Copy invite link**。链接会被铸造、限定在这一个 chamber，并一步复制到剪贴板。
3. 发给对方。链接**只显示一次**，hub 不会再次显示。链接丢了就再铸一条。
4. 同一面板上的 **People with access** 列出所有能访问此 chamber 的有效链接。**Remove** 会在确认后吊销：链接立即失效，访客已打开的事件流结束，其下一次请求得到 `401`，并被送回登录页，提示 *"Your session is no longer valid — please sign in again."*（若再次打开那条已吊销的链接，则提示 *"This invite link is no longer valid."*）

分享需要公开模式——在开放的回环 hub 上，面板会直接说明这一点，而不是铸造一条谁也用不上的链接。

同样的 token 也可以从命令行管理：

```bash
cryohub token create --name alice --chambers qec-decoders --access visitor
cryohub token create --name bob   --chambers qec-decoders --access collaborator
cryohub token list
cryohub token revoke alice
```

## Workspace 与 Chamber 设置

点击 chamber 标题栏的 **⋯ Chamber controls** 可控制生命周期（启动、停止、重启、归档、删除），并进入两个详情页：

- **Workspace**：统一的单页工作区，包含四个标签页——**Plan**（查看与编辑 `plan.md`）、**Notes**（只读 `NOTES.md`）、**Todos**（待办、进行中与已完成 TODO）和 **Log**（会话编号、上次会话摘要、每日摘要与实时日志尾）。
- **Settings**：修改当前 chamber 的 **Agent** 运行器，以及只读查看关联的 **Project folders**（来自 `cryo.toml` 的 `project_dirs`）。

### 选择 chamber 运行哪个智能体

两个下拉框，都只对 owner 可见：

- **Settings → Default agent** 是主机级默认值，保存在 `cryohub.toml` 的 `default_agent` 中。它决定**新建** chamber 默认使用哪个运行器——包括控制台的 *+ New chamber* 和同一台机器上的普通 `cryo init`。修改它不会重写任何已存在的 chamber。
- **⋯ Chamber controls → Settings → Agent** 是单个 chamber 自己的运行器，保存在该 chamber 的 `cryo.toml` 的 `agent` 中。

两个列表都提供 `pi`、`opencode`、`claude`、`codex`、`kimi` 和 `agy`（Antigravity CLI），外加当前已保存的值——像 `pi --thinking high` 这样手写的命令，或指向自定义运行器的路径，都会保持可选，而不会被悄悄替换。其他想运行的命令请直接写进 `cryo.toml`。

保存任一下拉框时，hub 都会检查该命令的可执行文件在主机上是否可用。不可用的运行器会被拒绝，原设置保持不变。

守护进程在启动时读取 `cryo.toml`，因此修改**正在运行**的 chamber 的智能体要到下次重启才生效；遇到这种情况控制台会提示。保存同时会重写 `cryo.toml`，该文件中的注释不会被保留。

### 编辑 chamber 的计划

**⋯ Chamber controls → Workspace → Plan → Edit plan** 会以 markdown 源码打开 `plan.md` 并写回。仅 owner 可用。

无需重启任何东西：智能体被要求在每个会话开始时读取 `plan.md`，因此下一次唤醒就会按新的计划工作。以最后一次写入为准——控制台没有冲突提示，因为 chamber 自己的智能体被要求把运行状态保存在 `NOTES.md` 中；出于同样的原因，`NOTES.md` 在这里保持只读。

## 安装到手机或桌面

控制台是一个 PWA。在浏览器中打开后：

- **Android / Chrome：** *⋮ → 添加到主屏幕*（或 *安装应用*），或者安装[原生 Android APK](./install-app.md#android) 以获得多 hub 管理与原生后台来电响铃。
- **iOS / Safari：** *分享 → 添加到主屏幕*（同时解锁 Settings 中的 Web Push 后台来电通知）。
- **macOS：** Chrome *安装*、Safari *文件 → 添加到程序坞*，或原生 macOS App。

浏览器 PWA 绑定到提供它的那个 hub——一次安装对应一个 hub。原生 App 解除了这个限制，可以保存多份访问链接并按 **Owned** 与 **Joined** 分类，参见[安装 App](./install-app.md)。浏览器 PWA 的更新随 hub 自动到达：`cargo install cryochamber` 升级并 `cryohub restart` 后，已打开的应用会自动检测到新的 Service Worker 构建并显示 *Update available · Reload* 提示条。

你也可以随时在 **Settings → Send feedback** 中跳转至 GitHub Issues 提交问题或建议。

## 公网部署（在外用手机访问）

`cryohub` 始终只绑定回环地址。要在外面用手机访问，需要在前面放一个终止 TLS 的反向代理。公开模式本来就是默认的，无需切换——只要确认你手里有 owner token。

```bash
cryohub start                # 所有 /api 路由启用 bearer 鉴权；首次运行会打印 owner token
cryohub token owner          # 也可以事后再打印一次——这就是你的登录凭据
```

文档采用 Caddy 作为代理。把下面内容复制到 `/etc/caddy/Caddyfile`，替换主机名（在 reload 之前它必须已有指向此主机的 A/AAAA 记录，否则无法签发证书），然后 `systemctl reload caddy`：

```caddyfile
agents.example.com {
	encode zstd gzip
	reverse_proxy 127.0.0.1:8765
}
```

Caddy 会自动代理语音房间所需的 WebSocket 升级以及 SSE 事件流。hub 会拒绝 `Host` 头既不是回环地址也不是已配置名称的请求——这正是防御 DNS 重绑定的机制——而 Caddy 默认会转发公网主机名，因此要在 `cryohub.toml` 中放行它：

```toml
public_hosts = ["agents.example.com"]
```

（另一种做法是在 `reverse_proxy` 块里加 `header_up Host 127.0.0.1`。）然后在手机上打开 `https://agents.example.com`，粘贴 owner token 或打开邀请链接，再*添加到主屏幕*——或者直接在 Android 原生 App 中添加该 hub。

在 `--public` 下控制台自身的页面仍无需鉴权——它们就是登录页。`/api` 下的一切都在 token 之后。

在 public 模式下，每个凭证（访客与 owner 一视同仁）的发送与上传都受限流：突发额度 5 次，之后每分钟 10 次；超出后 hub 返回 `429`，并带上 `Retry-After` 头。收件箱消息可能唤醒智能体，上传则会占用 owner 的磁盘，因此限流可以防止邀请链接推高账单或用文件塞满 chamber。

## 从其他位置提供构建产物（`console_dir`）

使用控制台并不需要这一项。它用于开发，或运行一个比二进制内嵌版本更新、不同的控制台构建：

```toml
# ~/.config/cryo/cryohub.toml
console_dir = "/home/alice/src/cryochamber/console/dist"
```

路径必须是**绝对路径**（hub 会基于服务进程的工作目录规范化它，而工作目录由 launchd/systemd 决定）。`make console-build` 生成 `console/dist/`；`cryohub restart` 后生效。`cryohub status` 会打印当前生效的来源——`Console: embedded` 或 `Console: <path> (present|missing)`。

hub 对 `/` 和任何客户端路由返回 `index.html`，从 `/assets/` 提供带不可变缓存的哈希资源，并且绝不允许请求指向控制台目录之外的文件。`/api` 不受影响。

## 设备上存储了什么

在浏览器中，访问 token、hub 记录的你的名字、每个 chamber 的已读水位、文本草稿、已上传完成的附件引用，以及一小份最近消息缓存，都存放在该 hub 源（origin）的 `localStorage` 中。排队中和上传中的文件字节不会保存。退出登录会清除这些数据。在原生 App 中，bearer token 保存在操作系统受保护的凭据库中（Android Keystore / macOS Keychain），而非 `localStorage`。消息正文在客户端渲染，并在进入 DOM 之前经过净化。
