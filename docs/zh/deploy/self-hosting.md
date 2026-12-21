# 部署 Cryohub

`cryohub` 默认仅监听回环地址（`127.0.0.1:8765`）并强制开启 Bearer 令牌鉴权。根据你的使用场景选择接入方式：

- **仅本机使用：** 直接打开 `http://127.0.0.1:8765`。
- **Tailscale Serve：** 零域名、免开端口的私有 HTTPS，最适合实验室工作站、Linux 主机或 Mac Mini。
- **Caddy + 自有域名：** 标准公网 HTTPS，同时支持把邀请链接发给外部协作者。

## 方案一：Tailscale Serve（无需域名）

如果工作站与你的手机/笔记本在同一个 [Tailscale](https://tailscale.com) 网络中，`tailscale serve` 会自动签发可信 HTTPS 证书，无需购买域名、编写 Caddyfile 或暴露公网端口。

最快捷的方式是直接运行 `cryohub setup --tailscale`：它会自动校验回环 `401` 鉴权、执行 `tailscale serve --bg`、将你的 MagicDNS 主机名写入 `public_hosts`、重启 Cryohub，并输出可直接扫码连接的二维码。

::: warning Tailscale Serve 独立于 Cryohub 持久运行
`tailscale serve --bg` 在 Cryohub 停止或重启后仍会保持代理。若后续要关闭鉴权（`cryohub start --no-public`），务必先运行 `tailscale serve status` 确认实际转发端口并移除对应的代理规则（默认端口为 `tailscale serve --https=443 off`，若使用自定义端口如 `8443` 则应执行 `tailscale serve --https=<port> off`；仅在需要清空本机全部 Serve 映射时再使用 `tailscale serve reset`），同时清空 `cryohub.toml` 中的远程 `public_hosts`（存在远程 `public_hosts` 时 `cryohub start --no-public` 会直接拒绝启动）。
:::

如果想手动执行，步骤如下：

1. 显式以鉴权公开模式启动 Cryohub（先前若运行过 `--no-public` 会持久化 `public = false`，因此暴露前务必显式传入 `--public`），并确认未鉴权的 API 请求被 `401` 拒绝：

```bash
cryohub start --public
cryohub token owner
test "$(curl -s -o /dev/null -w '%{http_code}' http://127.0.0.1:8765/api/chambers)" = 401 \
  && echo "Auth verified (401)"
```

2. 确认输出 `Auth verified (401)` 后，再在 tailnet 内通过 HTTPS 暴露 8765 端口：

```bash
tailscale serve --bg 8765
```

Tailscale 会输出你的 HTTPS 地址（例如 `https://lab-box.tail1234.ts.net`）。将该主机名加入 `~/.config/cryo/cryohub.toml`，让 Cryohub 的防 DNS 重绑定校验放行它：

```toml
public_hosts = ["lab-box.tail1234.ts.net"]
```

重启服务：

```bash
cryohub restart
```

随后在手机浏览器打开 `https://lab-box.tail1234.ts.net`，或在 [原生应用](/zh/deploy/apps) 中添加该地址即可。

## 方案二：Caddy + 自有域名（公网与协作分享）

如果需要向私网之外的协作者分享休眠舱邀请链接，可在 `127.0.0.1:8765` 前部署支持自动 TLS 的反向代理。

1. 先显式开启 Bearer 鉴权（本地反向代理走回环地址连接，若误留在 `--no-public` 模式会把未鉴权中心直接暴露出去）：

```bash
cryohub start --public
cryohub token owner
curl -i http://127.0.0.1:8765/api/chambers   # 确认返回 HTTP 401 Unauthorized
```

2. 为域名（如 `agents.example.com`）添加指向服务器的 `A` / `AAAA` DNS 记录，再重载 Caddy 以便自动申请证书。
3. 将以下配置写入 `/etc/caddy/Caddyfile`：

```text
agents.example.com {
	encode zstd gzip
	reverse_proxy 127.0.0.1:8765
}
```

4. 在 `~/.config/cryo/cryohub.toml` 中允许该公网主机名：

```toml
public_hosts = ["agents.example.com"]
```

*（另一种做法是在 Caddy 的 `reverse_proxy` 块内添加 `header_up Host 127.0.0.1`。）*

5. 重载 Caddy 并重启 Cryohub：

```bash
sudo systemctl reload caddy
cryohub restart
```

Caddy 会自动代理 SSE 事件流（`/api/events`）以及语音房间的 WebSocket 升级请求。

::: tip DNS 与延迟提示
若使用 Cloudflare 托管 DNS，建议开启 **仅 DNS（DNS-only）** 直连你的 Caddy 服务器，通常能获得更低的 SSE 与实时语音延迟。如果你在私网 IP 上使用自签名证书，[原生应用](/zh/deploy/apps#tls-trust-and-certificate-pinning) 内置了显式 SHA-256 证书固定校验。
:::

## 安全模型与限流

- **默认全量 `/api` 鉴权：** 公开模式（默认）下，所有 REST 与 SSE `/api/*` 接口都需要 `Authorization: Bearer <token>`；浏览器语音房间的 WebSocket 升级则使用通过 Bearer 鉴权接口签发的 30 秒一次性票据验证（因此反向代理不要强制拦截缺少 `Authorization` 头的 WebSocket 升级请求）。控制台自身的静态页面保持可访问，用于渲染登录页。由于终止 TLS 的反向代理（如 Caddy、Tailscale Serve）会解密并转发 Bearer 凭据，反向代理本身属于受信任边界，请务必将整个中心源站（`/` 与 `/api/*`）统一转发到同一个 Cryohub 后端。
- **免鉴权回环模式：** `cryohub start --no-public` 仅允许在回环地址关闭鉴权（拒绝非回环绑定，且分享功能关闭）。
- **请求限流：** 公开模式下，每个凭据（含所有者与访客）发送消息和上传文件都会限制为突发 5 次、每分钟 10 次（超限返回 `429` 与 `Retry-After`），避免泄露的邀请链接无限唤醒智能体或占满磁盘。
- **Host 头校验：** 任何不在回环、绑定地址或 `public_hosts` 列表中的 `Host` 请求都会被拒绝，防止 DNS 重绑定攻击。

## 升级 Cryohub

若你通过预编译安装脚本安装到 `~/.local/bin`，且现有系统服务定义已固定 XDG 路径（`XDG_CONFIG_HOME`、`XDG_STATE_HOME`、`XDG_DATA_HOME`），可使用新二进制原地重启升级：

```bash
(set -o pipefail; curl -q --proto '=https' --proto-redir '=https' --tlsv1.2 -LsSf https://giggleliu.github.io/cryochamber/install.sh | sh) && "${HOME}/.local/bin/cryohub" restart
```

*（若通过 crates.io 安装，可运行 `cargo install cryochamber && "${HOME}/.cargo/bin/cryohub" restart`。）*

若你从尚未固定 XDG 路径的旧版 Cryohub 升级，或更换了安装路径（例如从 Cargo 的 `~/.cargo/bin` 切换到安装脚本默认的 `~/.local/bin`），请使用新二进制执行一次重装，以重新生成带有固定 XDG 路径和当前可执行文件路径的系统服务定义：

```bash
(set -o pipefail; curl -q --proto '=https' --proto-redir '=https' --tlsv1.2 -LsSf https://giggleliu.github.io/cryochamber/install.sh | sh) && "${HOME}/.local/bin/cryohub" start
```

*（或者先运行 `cryohub stop`，再使用新路径运行 `"${HOME}/.local/bin/cryohub" setup`。）*

由于网页控制台直接内嵌在 `cryohub` 二进制中，升级二进制即同时升级网页端；已打开的浏览器标签页会检测到新版本 Service Worker 并提示 **Update available · Reload**。

## 从 Zulip 同步迁移 {#zulip-migration}

旧版 `zulip-sync` 是独立的用户服务，升级后仍可能在后台转发和归档发件箱消息，并在重启后继续运行。请进入每个曾启用 Zulip 同步的休眠舱目录（包括平时通过 Cryohub 管理的休眠舱），运行保留的旧版 `cryo-zulip unsync` 停止该服务，再删除 `zulip-sync.json` 和 `.cryo/zuliprc`。

如果旧版 `cryo-zulip` 命令已不可用，请先找到对应的旧版用户服务并确认它属于目标休眠舱，再停止、禁用并移除：

- **macOS（`launchd`）：** 检查 `~/Library/LaunchAgents/com.cryo.zulip-sync.<hash>.plist`（服务标签为 `com.cryo.zulip-sync.<hash>`），查看其中的 `WorkingDirectory` 字段确认与目标休眠舱目录一致后，再卸载并删除该 plist：

  ```bash
  # 列出匹配的 plist 并确认 WorkingDirectory
  ls ~/Library/LaunchAgents/com.cryo.zulip-sync.*.plist
  grep -A1 '<key>WorkingDirectory</key>' ~/Library/LaunchAgents/com.cryo.zulip-sync.<hash>.plist

  # 仅卸载并删除目标休眠舱对应的 plist
  launchctl unload ~/Library/LaunchAgents/com.cryo.zulip-sync.<hash>.plist
  rm ~/Library/LaunchAgents/com.cryo.zulip-sync.<hash>.plist
  ```

- **Linux（`systemd --user`）：** 检查 `~/.config/systemd/user/com.cryo.zulip-sync.<hash>.service`（单元名为 `com.cryo.zulip-sync.<hash>.service`；若设置了 `XDG_CONFIG_HOME`，请同时检查 `$XDG_CONFIG_HOME/systemd/user/`），查看其中的 `WorkingDirectory=` 行确认与目标休眠舱目录一致后，再停用、移除并重载 systemd：

  ```bash
  # 列出匹配的 unit 并确认 WorkingDirectory=
  ls ~/.config/systemd/user/com.cryo.zulip-sync.*.service
  grep '^WorkingDirectory=' ~/.config/systemd/user/com.cryo.zulip-sync.<hash>.service

  # 仅停止、禁用并删除目标休眠舱对应的 unit，然后重载 systemd
  systemctl --user disable --now com.cryo.zulip-sync.<hash>.service
  rm ~/.config/systemd/user/com.cryo.zulip-sync.<hash>.service
  systemctl --user daemon-reload
  ```

服务停止后，新回复会保留在 `messages/outbox/`。

## 备份与恢复 {#backup-and-restore}

请在**停止服务后**执行备份，避免邮箱归档或配置写入与打包过程竞争：

```bash
# 1. 停止 Cryohub 与各休眠舱
cryohub stop
cd /path/to/my-chamber && cryo cancel

# 2. 打包休眠舱目录（排除运行时 Unix 套接字）
cd /path/to
umask 077
tar --exclude='./my-chamber/.cryo/cryo.sock' -czf chamber-backup.tar.gz ./my-chamber
```

同时备份宿主机配置目录 `${XDG_CONFIG_HOME:-$HOME/.config}/cryo` 与休眠舱注册表（若设置了 `XDG_STATE_HOME` 则在 `$XDG_STATE_HOME/cryo/chambers`，否则在 `~/.cryo/chambers`）。备份包含 API Key 与访问令牌，请加密并限制访问权限。

### 恢复步骤

1. 在所有服务均处于停止状态时解压到新目录，确认原实例不会再同时访问外部服务。
2. 删除可能被打包进去的 `.cryo/cryo.sock`；如果备份中存在 `timer.json`（例如异常中止后的备份——正常执行 `cryo cancel` 会删除 `timer.json`），仅清除其中的旧进程标识，保留 `todo.json` 与 `.cryo/reply-obligation.json`：

```python
import json
from pathlib import Path

path = Path("timer.json")
if path.exists():
    state = json.loads(path.read_text())
    state["pid"] = None
    state["instance_id"] = None
    path.write_text(json.dumps(state, indent=2))
Path(".cryo/cryo.sock").unlink(missing_ok=True)
```

3. 运行 `cryo start`（注意：重新启动休眠舱会在 `timer.json` 中初始化新的会话计数，同时保留邮箱历史、`plan.md`、`NOTES.md`、`todo.json` 及待输出的中断提示），验证历史记录与测试消息收发正常，再执行 `cryohub start --public`。

::: warning 原生应用凭据不可迁移
原生客户端中的令牌保存在本机硬件/系统凭据库（macOS Keychain / Android Keystore）中，设计上不可导出备份。更换设备时，请使用 `cryohub token owner` 或新生成的邀请链接重新连接。
:::
