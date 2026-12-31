# 快速开始

从零开始在一台机器上跑起 **Cryohub** 和你的第一个自主休眠舱。

::: info 平台支持
`cryohub` 与 `cryo-agent` 支持 **macOS** 与 **Linux**（依赖 Unix 域套接字及 `launchd` / `systemd` 用户级服务，暂不支持 Windows）。在 Linux 上，事务性用户服务安装（`cryohub setup` / `cryohub start`）除 `systemd --user`（`systemctl`）外，还依赖支持 `--json=short` 结构化 D-Bus 属性查询（`org.freedesktop.DBus.Properties.GetAll`）的 `busctl`；在缺少 `busctl` 或无用户级 `systemd` 的精简/容器 Linux 环境中，服务安装会以失败闭合（fail-closed）拒绝启动未经校验的单元，请改用 `cryohub start --foreground` 启动（并用 `cryohub token owner` 获取登录令牌）。客户端支持任意现代浏览器（PWA）以及 **macOS**（Apple Silicon）和 **Android**（arm64）原生应用。
:::

如果你从启用了 Zulip 同步的旧版本升级，请先[停用旧版同步服务](/zh/deploy/self-hosting#zulip-migration)。

## 1. 安装并配置 Cryohub

一行命令安装预编译二进制文件（支持 macOS 与 Linux，无需 Rust 或 Node.js，网页控制台已内嵌在 `cryohub` 中），先确认后台执行智能体 CLI（如 `pi`、`codex` 或 `agy`）已在 `PATH` 中，再运行交互式引导配置：

```bash
(set -o pipefail; curl -q --proto '=https' --proto-redir '=https' --tlsv1.2 -LsSf https://giggleliu.github.io/cryochamber/install.sh | sh) \
  && export PATH="${CRYO_INSTALL_DIR:-$HOME/.local/bin}:$PATH" \
  && cryohub setup
# 先安装后台执行智能体，确保系统服务捕获正确的 PATH，例如：
# npm install -g @mariozechner/pi-coding-agent
```

*也可以通过 crates.io 安装：*

```bash
cargo install cryochamber
cryohub setup
```

*（如果从源码构建，请先确保已安装 Rust 与 Node.js 22，然后运行 `make console-build && cargo install --path . --locked`。）*

`cryohub setup` 会把当前 Shell 的 `PATH` 写入后台系统服务。如果之后才安装执行智能体或修改了 `PATH`（例如通过 `nvm`、`fnm` 或 `mise` 安装 Node），请在包含该命令的 Shell 中重新运行 `cryohub setup`（或 `cryohub start`）以刷新服务的 `PATH`。

`cryohub setup` 会引导配置**后台执行智能体**与可选的**前台语音智能体**（`cryohub-voice.toml`）、将 Cryohub 安装为开机自启的用户服务（监听 `http://127.0.0.1:8765`，默认开启 Bearer 鉴权）、可选配置 **Tailscale Serve** 私有 HTTPS 与 `public_hosts`，并在配置远程 HTTPS 后打印管理员链接与终端二维码。

如果不使用引导向导，也可以直接运行 `cryohub start`，首次运行时仅在标准输出为交互终端的情况下打印**所有者令牌（owner token）**：

```text
Owner token (save it — or reprint later with `cryohub token owner`):
3f9c...
```

当标准输出被重定向或通过管道捕获（如日志或脚本）时，令牌会被抑制，仅输出获取指引。没有账号、密码或邮箱注册流程——令牌即身份。随时可运行 `cryohub token owner` 查看。

## 2. 配置执行智能体与语音智能体 {#set-up-an-agent-runner}

Cryochamber 由**两类协同智能体**分工配合：

- **后台执行智能体（必填，按休眠舱配置）：** 安装在宿主机上的 CLI 编程智能体，在每个休眠舱内醒来后读取常驻指令（`AGENTS.md`，自动注入唤醒提示词）、修改代码、运行实验并安排待办。
- **前台语音智能体（可选，宿主机全局配置）：** 在 `~/.config/cryo/cryohub-voice.toml` 中配置的实时语音前台，负责在每个房间内与你语音通话、只读查阅关联代码、记录 TODO、向后台执行智能体派发工程任务，并支持智能体主动来电（`cryo-agent call`）。

### 后台执行智能体（CLI 编程运行器）

内置支持以下运行器：

| 运行器 | 命令 | 说明 |
| --- | --- | --- |
| **Pi** *（默认）* | `pi` | `npm install -g @mariozechner/pi-coding-agent` |
| **Codex** | `codex` | OpenAI CLI |
| **OpenCode** | `opencode` | OpenCode CLI |
| **Kimi Code** | `kimi` | Moonshot CLI |
| **Antigravity** | `agy` | Antigravity CLI |

请在运行 `cryohub setup` **之前**确认所选命令在 `PATH` 中且无需交互式登录即可运行（例如 `which pi`、`which codex`）。Cryohub 在创建或启动休眠舱前会按系统服务的 `PATH` 校验命令是否存在；若之后才安装运行器或调整了 `PATH`，请重新运行 `cryohub setup`（或 `cryohub start`）更新服务环境。

你可以通过 `cryohub setup`、`~/.config/cryo/cryohub-agents.toml`（`default = true` / `default_agent`）、`~/.config/cryo/cryohub.toml`，或运行 `cryohub start --default-agent codex` 设置宿主机默认运行器，也可以在 **+ 新建休眠舱** 或休眠舱 **顶部状态栏 → 智能体设置** 中为每个休眠舱单独指定。

::: tip 命名智能体配置与 API Key
你可以在 `~/.config/cryo/cryohub-agents.toml`（`0600` 权限）中定义可复用的命名后台执行智能体（自定义模型、参数及仅服务端可见的 API Key），控制台会自动在下拉列表中展示这些配置（见 [配置参考](/zh/reference/configuration#cryohub-agents-toml)）。未配置该文件时，Cryohub 会自动探测 `PATH` 中已安装的运行器，也支持在控制台的 **+ 新建休眠舱 → Provider** 折叠区为单个休眠舱配置密钥。
:::

### 前台语音智能体（可选，语音房间与主动来电）

实时语音房间与 `cryo-agent call` 由宿主机独立的 `~/.config/cryo/cryohub-voice.toml`（`0600` 权限）驱动，支持 **豆包实时语音（Doubao-Seed-Realtime）** 和 **Qwen-Omni-Realtime**，密钥与休眠舱目录完全隔离。

- **交互式配置：** 在 `cryohub setup` 询问是否配置语音智能体时输入 `y` 并粘贴 Doubao-Seed-Realtime API Key（输入自动隐藏，并以 `0600` 权限写入）。
- **手动 / 进阶配置：** 随时编辑 `~/.config/cryo/cryohub-voice.toml` 切换到 Qwen，或自定义开场白、音色、联网搜索（`duckduckgo` / `tavily` / `brave`）、通话摘要 `[summarizer]` 或 `[outbound_calls]` 免打扰与 Webhook，详见 [语音房间与主动来电](/zh/guide/voice-and-calls#setup)。

如果暂不配置语音智能体，文字对话、附件上传、计划、待办、日志与生命周期控制等全部功能依然开箱可用。

## 3. 连接控制台

- **本机访问：** 浏览器打开 `http://127.0.0.1:8765`，粘贴所有者令牌即可登录。
- **手机或其他电脑远程访问：** `cryohub` 默认仅监听回环地址（`127.0.0.1`）。推荐使用 **Tailscale Serve**（无需域名）或 **Caddy** 提供 HTTPS 代理，详见 [部署 Cryohub](/zh/deploy/self-hosting)，随后通过浏览器 PWA 或 [macOS / Android 原生应用](/zh/deploy/apps) 登录。

## 4. 创建第一个休眠舱

### 通过控制台创建（推荐）

1. 点击项目列表顶部栏的 **+**。
2. 输入休眠舱 **Name**（必填；如果粘贴了可选的 **Git repo** 远程地址，支持 `https://`、`http://`、`ssh://` 或 `git@host:owner/repo`，系统会自动克隆仓库并据此填充名称）。
3. 选择 **Agent** 运行器（默认跟随宿主机设置），点击 **Create and start**。
4. 直接在对话中描述休眠舱的任务目标（或在 `<chamber>/AGENTS.md` 中写入常驻指令，例如创建时传入 `cryohub ch create --instructions`，或直接在对话里让后台智能体更新 `AGENTS.md`）：

```markdown
# 算例与实验巡检助手

## 目标
维护模拟代码仓库并跟踪夜间集群作业。

## 任务
1. 检查 `slurm_status.log` 以及仓库中最新的基准测试输出。
2. 若作业已完成，用 `cryo-agent send` 汇报关键指标（耗时、误差率、回归情况）。
3. 若作业失败或需要人工确认参数，用 `cryo-agent call` 给我打电话或发送简明诊断。
4. 使用 `cryo-agent todo add` 安排下次检查：作业运行期间每 2 小时一次，空闲时每天 09:00 检查一次。
```

编辑 `AGENTS.md` 后无需重启休眠舱：常驻指令会在下一次会话唤醒时直接注入提示词。

### 通过终端创建

在任意目录下通过 `cryohub ch`（`cryohub chamber`）经由 `hub.sock` 创建并管理休眠舱：

```bash
cryohub ch create my-chamber --attach ~/code/my-project --agent codex
cryohub ch status my-chamber
cryohub ch send my-chamber "开始检查夜间集群作业"
```

在已挂载的项目目录（`--attach`）内运行时，`cryohub ch status`、`cryohub ch send "<msg>"` 与 `cryohub ch log --follow` 等命令会自动从 `$PWD` 解析对应休眠舱。仓库的 [`examples/chambers/`](https://github.com/GiggleLiu/cryochamber/tree/main/examples/chambers) 目录也提供了可直接运行的示例指令。

## 5. 下一步

- **开启语音房间与主动来电：** 配置 [`cryohub-voice.toml`](/zh/guide/voice-and-calls#setup)，随时语音对话并接收智能体来电。
- **远程访问你的中心：** 配置 [Tailscale Serve 或 Caddy HTTPS](/zh/deploy/self-hosting)。
- **安装原生应用：** 在 [macOS 或 Android](/zh/deploy/apps) 上使用多中心账号、证书固定与后台响铃。
- **邀请协作者：** 生成只针对单个休眠舱的 [讨论或协作邀请链接](/zh/deploy/sharing)。
