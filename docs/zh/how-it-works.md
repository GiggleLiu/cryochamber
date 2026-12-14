# 工作原理

五分钟了解 chamber 的各个部件。

## Chamber 就是一个目录

`cryo init` 会创建三个文件：

- **`plan.md`** —— 智能体的使命：目标、任务和规则。智能体在每次会话开始时都会重新阅读它。
- **`cryo.toml`** —— chamber 配置：运行哪个智能体命令、会话超时、收件箱监听，以及可选关联的 `project_dirs`。参见 [配置](./reference/configuration.md)。
- **`NOTES.md`** —— 智能体跨会话的记忆。它直接读取并向该文件追加内容。

守护进程运行时，旁边会出现运行时状态：日志、`todo.json`，以及 `messages/inbox/` 和 `messages/outbox/`。

## 计划就是纯 Markdown

一个监听 GitHub 仓库新版本的 chamber：

```markdown
# Release watcher

## Goal
Tell me when acme/widgets publishes a new release.

## Tasks
1. Run `gh release list --repo acme/widgets --limit 1` and compare
   the version with the one recorded in NOTES.md.
2. If it changed: send me the release notes with `cryo-agent send`,
   then record the new version in NOTES.md.
3. Schedule the next check with `cryo-agent todo add` — every 2 hours
   on weekdays, once a day on weekends.
4. Hibernate with `cryo-agent hibernate --summary "..."`.
```

不需要代码，也不需要 cron 表达式——智能体自己判断情况（这里是工作日还是周末）并决定下一次唤醒时机。

## 会话循环

```text
daemon wakes agent        <- earliest TODO due, or inbox message
    │
    v
agent reads plan.md + NOTES.md
    │
    v
does the work
    │
    v
cryo-agent send "..."                    <- a visible message, never silent
    │
    v
cryo-agent todo add "..." --at <when>    <- declares the next wake
    │
    v
cryo-agent hibernate                     <- daemon sleeps until that wake
    │
    └────────────── back to the top ──────────────┘
```

一次唤醒、一次智能体运行、再回到休眠——这就是一个**会话**：

1. 当最早到期（due）的 TODO 到来时，守护进程唤醒智能体；若有收件箱消息到达，则立即唤醒。
2. 智能体阅读 `plan.md` 和 `NOTES.md`，然后开始干活。
3. 它用 `cryo-agent send` 至少发送一条可见消息。如果它在发送前退出，守护进程会写入一条兜底消息——会话绝不会静默。
4. 它用 `cryo-agent todo add "..." --at <time>` 声明自己的下一次唤醒。守护进程的下一次唤醒永远是「最早到期的 TODO」——没有 TODO，就不唤醒。
5. 它调用 `cryo-agent hibernate` 并退出。守护进程一直休眠到下一个触发时机。`hibernate --complete` 则彻底结束计划。

## 与智能体对话：文字与语音

每个 chamber 使用一条**平铺的统一对话流**。

- **文字消息：** 从终端（`cryo send "..."`）或 Agent Console 发送消息。消息会落入 `messages/inbox/`，并在默认的 `watch_dirs` 配置下立即唤醒智能体。会话中，智能体通过 `cryo-agent receive` 或 `cryo-agent dialog` 一次性领取并归档全部待处理收件箱消息到 `messages/inbox/archive/`，随后用 `cryo-agent send` 回复，结果呈现在对话流中。
- **语音房间（前台助手 + 后台工程师）：** 配置好[语音服务](./reference/configuration.md#cryohub-voicetoml)后，点击底部电话按钮即可发起一对一实时全双工语音通话。语音助手自带 chamber 的 `plan.md`、`NOTES.md`、近期对话、实时状态与 TODO 列表，以及（仅 owner）chamber 与关联 `project_dirs` 的只读 Git 快照。它可以只读检索项目代码、在线搜索、弹出可视化卡片（代码片段、文件、搜索结果），对 owner 可直接用 `add_todo` 记录待办提醒，对 owner 和协作者可将复杂编码或操作任务通过 `delegate_to_agent` 派发给后台 chamber 智能体。通话结束后，一份包含本次新增 **New TODOs** 清单的 **Call Summary** 会自动发布到房间消息流中。
- **智能体主动来电：** 当运行中的 chamber 智能体遇到阻塞或需要实时人类决策时，可以调用 `cryo-agent call --subject "..." --brief "..."`。Cryohub 会向 owner 发起响铃（打开的控制台、Web Push 或 Android 后台来电服务）。接听后，语音助手会带着该简报和预加载文件直接开场并将你的决策委派回智能体；若挂断或未接听，Cryohub 会自动在对话流中发出一份简明未接来电文字摘要，方便你稍后文字回复或一键回拨。

## 会话意外中断

Daemon 在归档已领取的收件箱批次前，会持久化回复义务到 `.cryo/reply-obligation.json`。进程被强制结束后，下次启动会检查是否已有回复；若没有，就写入中断通知。外部操作可能已部分完成，请先检查历史记录，再决定是否重发指令。已领取消息仍在归档中，不会自动重放；未读取的消息仍留在收件箱。恢复日志损坏时，启动会报错，不会悄悄丢弃记录。

备份和升级步骤见[运行维护与发布](./operations.md)。

## 下一步

- [Agent Console](./agent-console.md)——语音房间、智能体来电、邀请、公网部署。
- [CLI 参考](./reference/cli.md)——所有 `cryo`、`cryohub`、`cryo-agent` 和 `cryo-zulip` 命令。
- [配置](./reference/configuration.md)——所有 `cryo.toml`、`cryohub.toml` 和 `cryohub-voice.toml` 字段。
