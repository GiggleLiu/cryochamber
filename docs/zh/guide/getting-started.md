# 快速开始

从零开始在一台机器上跑起 **Cryohub** 和你的第一个自主休眠舱。

::: info 平台支持
`cryo` 与 `cryohub` 守护进程支持 **macOS** 与 **Linux**（依赖 Unix 域套接字及 `launchd` / `systemd` 用户级服务，暂不支持 Windows）。客户端支持任意现代浏览器（PWA）以及 **macOS**（Apple Silicon）和 **Android**（arm64）原生应用。
:::

## 1. 安装并启动 Cryohub

从 crates.io 安装 Cryochamber。网页控制台（Agent Console）已内嵌在 `cryohub` 二进制中，无需额外安装前端。

```bash
cargo install cryochamber
cryohub start
```

*（如果从源码构建，请先确保已安装 Rust 与 Node.js 22，然后运行 `make console-build && cargo install --path . --locked`。）*

`cryohub start` 会将 Cryohub 安装为开机自启的用户服务，监听 `http://127.0.0.1:8765`，默认开启 Bearer 令牌鉴权，并在首次运行时打印**所有者令牌（owner token）**：

```text
Owner token (save it — or reprint later with `cryohub token owner`):
3f9c...
```

没有账号、密码或邮箱注册流程——令牌即身份。随时可运行 `cryohub token owner` 重新打印。

## 2. 配置智能体运行器 {#set-up-an-agent-runner}

每个休眠舱都需要宿主机器上已安装并完成认证的 CLI 智能体。内置支持以下运行器：

| 运行器 | 命令 | 说明 |
| --- | --- | --- |
| **Pi** *（默认）* | `pi` | `npm install -g @mariozechner/pi-coding-agent` |
| **Claude Code** | `claude` | Anthropic CLI |
| **Codex** | `codex` | OpenAI CLI |
| **OpenCode** | `opencode` | OpenCode CLI |
| **Kimi Code** | `kimi` | Moonshot CLI |
| **Antigravity** | `agy` | Antigravity CLI |

确认所选命令在 `PATH` 中且无需交互式登录即可运行（例如 `which claude`、`which pi`）。Cryohub 在创建或启动休眠舱前会自动校验命令是否存在。

你可以在控制台的 **Settings → Default agent**（或运行 `cryohub start --default-agent claude`）设置宿主机默认运行器，也可以为每个休眠舱单独指定。

::: tip 环境变量与 API Key
如果你的运行器通过环境变量读取模型 API Key，可以直接在服务环境中导出，或写入对应休眠舱 `cryo.toml` 的 `[provider] env` 中（见 [配置参考](/zh/reference/configuration#provider)）。
:::

## 3. 连接控制台

- **本机访问：** 浏览器打开 `http://127.0.0.1:8765`，粘贴所有者令牌即可登录。
- **手机或其他电脑远程访问：** `cryohub` 默认仅监听回环地址（`127.0.0.1`）。推荐使用 **Tailscale Serve**（无需域名）或 **Caddy** 提供 HTTPS 代理，详见 [部署 Cryohub](/zh/deploy/self-hosting)，随后通过浏览器 PWA 或 [macOS / Android 原生应用](/zh/deploy/apps) 登录。

## 4. 创建第一个休眠舱

### 通过控制台创建（推荐）

1. 点击项目列表顶部栏的 **+**。
2. 输入休眠舱 **Name**（必填；如果粘贴了可选的 **Git repo** 远程地址，支持 `https://`、`http://`、`ssh://` 或 `git@host:owner/repo`，系统会自动克隆仓库并据此填充名称）。
3. 选择 **Agent** 运行器（默认跟随宿主机设置），点击 **Create and start**。
4. 打开 **⋯ Chamber controls → Workspace → Plan → Edit plan**，用纯 Markdown 写下任务目标：

```markdown
# 算例与实验巡检助手

## 目标
维护模拟代码仓库并跟踪夜间集群作业。

## 任务
1. 检查 `slurm_status.log` 以及仓库中最新的基准测试输出。
2. 若作业已完成，用 `cryo-agent send` 汇报关键指标（耗时、误差率、回归情况）并更新 `NOTES.md`。
3. 若作业失败或需要人工确认参数，用 `cryo-agent call` 给我打电话或发送简明诊断。
4. 使用 `cryo-agent todo add` 安排下次检查：作业运行期间每 2 小时一次，空闲时每天 09:00 检查一次。
```

编辑 `plan.md` 后无需重启休眠舱：智能体在每次会话开始时都会重新读取它。

### 通过终端创建

如果你想把现有目录直接初始化为休眠舱：

```bash
mkdir my-chamber && cd my-chamber
cryo init --agent claude
# 编辑 plan.md
cryo start
```

`cryo start` 会自动将该休眠舱注册到本机注册表并显示在 Cryohub 中。仓库的 [`examples/chambers/`](https://github.com/GiggleLiu/cryochamber/tree/main/examples/chambers) 目录也提供了多个可直接运行的示例。

## 5. 下一步

- **开启语音房间与主动来电：** 配置 [`cryohub-voice.toml`](/zh/guide/voice-and-calls#setup)，随时语音对话并接收智能体来电。
- **远程访问你的中心：** 配置 [Tailscale Serve 或 Caddy HTTPS](/zh/deploy/self-hosting)。
- **安装原生应用：** 在 [macOS 或 Android](/zh/deploy/apps) 上使用多中心账号、证书固定与后台响铃。
- **邀请协作者：** 生成只针对单个休眠舱的 [讨论或协作邀请链接](/zh/deploy/sharing)。
