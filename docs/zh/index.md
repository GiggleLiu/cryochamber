---
layout: home

hero:
  name: Cryochamber
  text: AI 智能体的休眠舱
  tagline: 让智能体按自己的节奏醒来执行长周期科研与工程任务，随时与你语音沟通，遇到阻塞主动给你打电话。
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
  - title: 自主调度与休眠
    details: 智能体根据任务进展决定下次唤醒时间，告别固定 cron 的 token 浪费；借助 launchd 和 systemd 实现重启自动恢复。
  - title: 语音优先房间
    details: 在手机或电脑上直接与休眠舱语音通话。只读前台语音助手能查代码、记待办，并把重型开发任务派发给后台智能体。
  - title: 智能体主动来电
    details: 后台智能体遇到关键决策或长任务完成时，直接呼叫你的手机或 macOS 菜单栏；未接听时自动在房间留下文字摘要。
  - title: 自托管与细粒度分享
    details: 默认运行在你的工作站或服务器并启用 Bearer 鉴权。通过讨论（Discuss）或协作（Collaborator）链接只分享单个休眠舱，随时撤销。
---

<div class="home-section">

## 整体架构

Cryochamber 在你的 Linux 或 macOS 机器上以全局唯一的 **`cryohub`** 进程运行，使用内置 SQLite（`~/.cryo/cryohub.db`）统一持久化状态，在进程内托管所有休眠舱及其**后台执行智能体**（`pi`、`claude`、`codex`、`opencode`、`kimi`、`agy`），通过单个 Unix 套接字（`hub.sock`）通信，并提供语音优先网页控制台、可选的**前台语音智能体**（`cryohub-voice.toml`）以及 macOS / Android 原生应用。

![智能体制定计划、进入休眠、在合适时机醒来并自主决定下一次唤醒时间](/images/cryochamber-concept.jpg)

## 两分钟启动

```bash
(set -o pipefail; curl -q --proto '=https' --proto-redir '=https' --tlsv1.2 -LsSf https://giggleliu.github.io/cryochamber/install.sh | sh) \
  && export PATH="${CRYO_INSTALL_DIR:-$HOME/.local/bin}:$PATH" \
  && cryohub setup   # 引导配置执行智能体、可选语音智能体、服务及 Tailscale HTTPS / 二维码
```

*（也可以通过 `cargo install cryochamber` 从 crates.io 安装。）* 打开 `cryohub setup` 打印的链接或扫描二维码，点击顶部 **+** 即可创建并启动第一个休眠舱（支持直接克隆 Git 仓库）；也可以在终端中使用 `cryohub ch create`、`cryohub ch ls` 和 `cryohub ch send` 管理。

![Cryochamber 语音优先房间：展示科研扫描报告、含新增待办的通话摘要卡片以及底部语音工具栏](/images/voice-room.png)

</div>
