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

Cryochamber 在你的 Linux 或 macOS 机器上由两层协同工作：按目录运行的 **`cryo` 守护进程**（负责驱动 `pi`、`claude`、`codex`、`opencode`、`kimi`、`agy` 等智能体休眠与唤醒），以及全局唯一的 **`cryohub` 服务**（提供语音优先的网页控制台以及 macOS / Android 原生应用）。

![智能体制定计划、进入休眠、在合适时机醒来并自主决定下一次唤醒时间](/images/cryochamber-concept.jpg)

## 两分钟启动

```bash
cargo install cryochamber
cryohub start      # 在 127.0.0.1:8765 安装用户级服务并打印所有者令牌
```

打开 `http://127.0.0.1:8765`，粘贴所有者令牌，点击顶部 **+** 即可创建并启动第一个休眠舱（支持直接克隆 Git 仓库）；也可以在终端中使用 `cryo init` 和 `cryo start` 管理。

![Cryochamber 语音优先房间：展示科研扫描报告、含新增待办的通话摘要卡片以及底部语音工具栏](/images/voice-room.png)

</div>
