---
layout: home

hero:
  name: Cryochamber
  text: 分享项目，致电智能体
  tagline: 10 分钟向他人介绍项目，10 分钟让协作者上手。发送浏览器链接即可致电熟悉代码库的语音助手，后台休眠的编程智能体持续推进实际工作。
  image:
    src: /mark.svg
    alt: Cryochamber
  actions:
    - theme: brand
      text: 快速开始
      link: /zh/guide/getting-started
    - theme: alt
      text: 部署 Cryohub
      link: /zh/deploy/self-hosting
    - theme: alt
      text: GitHub
      link: https://github.com/GiggleLiu/cryochamber

features:
  - title: 10 分钟介绍项目
    details: 无需约会议或本地配置环境。发送一个讨论（Discuss）链接，访客在任意浏览器中即可致电语音助手查代码、看结果并留下反馈，你的其他项目保持私密。
  - title: 10 分钟上手协作
    details: 发送协作者（Collaborator）链接，队友可以语音梳理代码仓库、查看共享聊天与待办，并直接向后台编程智能体排队下达开发任务。
  - title: 按需唤醒与零成本休眠
    details: 后台编程智能体（Pi、Claude、Codex、OpenCode、Kimi Code 或 Antigravity）在任务间隙零成本休眠，按自主计划、新消息或文件变化唤醒，机器重启后也会自动恢复运行。
  - title: 主动来电与任意浏览器访问
    details: 后台任务卡在关键决策时会直接呼叫你的手机或 macOS 应用，未接听则留下摘要。任何现代浏览器（Windows、macOS、Linux、Android、iOS）均可打开控制台，另有 Android 和 macOS 原生应用。
---

<div class="home-section">

## 整体架构

Cryochamber 通过全局唯一的自托管后台服务 **`cryohub`** 运行在你的 Linux 或 macOS 机器上。每个接入的项目都会成为一个独立的休眠舱（chamber），拥有专属工作区、编程智能体（Pi、Claude、Codex、OpenCode、Kimi Code 或 Antigravity）、任务计划、消息记录和可选的语音前台。单个 `cryohub` 进程统一管理所有休眠舱，并直接内置网页控制台，支持任意现代浏览器（Windows、macOS、Linux、Android、iOS）以及 macOS 和 Android 原生客户端访问。

![Cryochamber 插画（标题“Share a project. Call an agent.”）：窗边访客手持共享项目文件夹，开发者通过电话与语音助手共同查看项目蓝图，戴安全帽的执行机器人拿走待办前往工作台，右侧休眠舱内机器人正在休眠](/images/cryochamber-concept.jpg)

## 两分钟启动

```bash
(set -o pipefail; curl -q --proto '=https' --proto-redir '=https' --tlsv1.2 -LsSf https://giggleliu.github.io/cryochamber/install.sh | sh) \
  && export PATH="${CRYO_INSTALL_DIR:-$HOME/.local/bin}:$PATH" \
  && cryohub setup   # 引导配置执行智能体、可选语音智能体、服务及 Tailscale HTTPS / 二维码
```

*（也可以通过 `cargo install cryochamber` 从 crates.io 安装。）* 打开 `cryohub setup` 打印的链接或扫描二维码，点击顶部 **+** 即可创建并启动第一个休眠舱（支持直接克隆 Git 仓库）；也可以在终端中使用 `cryohub ch create`、`cryohub ch ls` 和 `cryohub ch send` 管理。

![Cryochamber 语音优先房间：展示科研扫描报告、含新增待办的通话摘要卡片以及底部语音工具栏](/images/voice-room.png)

</div>
