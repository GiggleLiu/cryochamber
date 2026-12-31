# 客户端与浏览器

你可以在任意现代浏览器中直接使用 Cryochamber（支持安装为手机 PWA），也可以安装 **macOS** 或 **Android** 原生应用，获得多中心账号管理、TLS 证书固定、系统级令牌加密存储以及原生后台来电响铃能力。

## 原生应用 vs. 浏览器 PWA

| 能力 | 浏览器 / PWA | 原生应用（macOS & Android） |
| --- | --- | --- |
| 连接单个 HTTPS 或本机中心 | 支持 | 支持 |
| 同时管理多个中心与邀请（**Owned** / **Joined**） | — | 支持 |
| 系统级令牌保护 | `localStorage` | macOS Keychain / Android Keystore（AES-GCM） |
| 自签名 / 私有 CA 证书固定 | 仅依赖浏览器信任库 | 显式 SHA-256 指纹固定（覆盖 HTTP / SSE / WebSocket） |
| 后台来电响铃 | Web Push（Chrome、iOS Safari PWA） | Android 前台保活服务 / macOS 菜单栏提示音与通知 |

前往 [GitHub Releases](https://github.com/GiggleLiu/cryochamber/releases) 下载安装包，或参考 [`app/README.md`](https://github.com/GiggleLiu/cryochamber/blob/main/app/README.md) 本地构建：

| 发布文件 | 适用平台 |
| --- | --- |
| `cryochamber-vX.Y.Z-macos-arm64.dmg` | Apple Silicon macOS（磁盘镜像安装包） |
| `cryochamber-vX.Y.Z-macos-arm64.app.zip` | Apple Silicon macOS（压缩 `.app` 包） |
| `cryochamber-vX.Y.Z-android-arm64.apk` | 64 位 ARM Android（Android 7 / API 24+） |

*（目前不提供 Google Play、App Store、Windows 或 Intel Mac 安装包。）*

## 按平台安装

### macOS（Apple Silicon） {#macos}

1. 从 [GitHub Releases](https://github.com/GiggleLiu/cryochamber/releases) 下载 `cryochamber-vX.Y.Z-macos-arm64.dmg`，将 **Cryochamber** 拖入 *应用程序（Applications）*。
2. **临时签名（ad-hoc）版本的首次放行：** 未配置 Apple Developer ID 公证的版本首次打开时会被系统拦截。在 **macOS 15（Sequoia）及更新版本** 中，关闭弹窗后前往 *系统设置 → 隐私与安全性 → 仍要打开（Open Anyway）*；在旧版 macOS 上右键 *应用程序* 中的 **Cryochamber** → **打开**。首次确认后系统会记住该选择。
3. 输入中心地址与访问令牌，或直接粘贴管理员/邀请链接。
4. 关闭主窗口会将应用隐藏到**菜单栏**继续待命（`Cmd+Q` 彻底退出）。开启 **Settings → Background call ring** 后，`cryo-agent call` 会响起提示音、弹出通知并前置窗口。

### Android（arm64） {#android}

1. 从 [GitHub Releases](https://github.com/GiggleLiu/cryochamber/releases) 下载 `cryochamber-vX.Y.Z-android-arm64.apk`。
2. 打开 APK，按系统提示允许浏览器或文件管理器*安装未知应用*。
3. 填写中心地址与令牌，或粘贴管理员/邀请链接。`cryochamber://` 链接会直接唤起应用；普通网页邀请链接可通过 Android 的 **分享 → Cryochamber** 导入。
4. 发起语音通话时授予麦克风权限，并在 **Settings → Background call ring** 中开启后台来电响铃（授予通知与全屏来电提醒权限），即可在锁屏或后台接收智能体来电。

### 浏览器与 iOS PWA

在任意浏览器打开你的中心地址（如 `https://agents.example.com` 或 `http://127.0.0.1:8765`）：

- **iOS / Safari：** 点击 *分享 → 添加到主屏幕*。iOS 必须安装到主屏幕后才能通过 Web Push 开启 **Settings → Background call ring**。
- **Android / Chrome：** 点击 *⋮ → 安装应用*（或 *添加到主屏幕*）。
- **桌面端：** Chrome 点击地址栏*安装*，或 Safari 点击 *文件 → 添加到程序坞*。

## 同时管理多个中心

原生应用可在 **Settings → Hubs** 中同时保存多个所有者或访客凭据：

- 主列表自动按 **Owned（我拥有的）** 与 **Joined（我加入的）** 分组；如果同一中心的同一休眠舱同时被所有者令牌和邀请令牌覆盖，仅在 **Owned** 下展示一次，确保管理入口完整。
- 所有者可在 **Settings**（或 **Settings → Hubs**）中点击对应中心，选择 **Copy admin link** 复制 `cryochamber://` 管理员链接以便快速配对另一台设备（请视同密码妥善保管）。
- 各中心故障相互隔离：某个中心离线时，对应条目会置灰并标出 `· unreachable`，其他中心继续正常收发；恢复后自动重连，无需重启或重输令牌。
- 每个保存的访问条目独立维护未读数、草稿与已读游标。

## TLS 信任与证书固定 {#tls-trust-and-certificate-pinning}

在发送 Bearer 令牌前，原生应用会显式确认传输层信任状态：

- **受系统信任的 HTTPS（Tailscale Serve / Caddy ACME）：** 无弹窗直接连接。
- **明文 `http://`：** 显示不安全警告，需手动勾选确认后才允许添加（本机 `http://127.0.0.1:8765` 可直接确认，公共 Wi-Fi 下切勿使用明文传输令牌）。
- **自签名或私有 CA 证书：** 弹出 **Untrusted certificate** 面板并展示冒号分组的大写 SHA-256 指纹，请直接在中心宿主机上查看证书文件并通过 SSH 等受信任带外渠道核对（切勿在同一不可信网络上通过实时 TLS 握手“自证”）：

```bash
# 在中心宿主机上查看反向代理所提供的证书指纹
openssl x509 -fingerprint -sha256 -noout -in /path/to/cert.pem
```

确认一致后批准添加，应用会将该证书固定到该中心（同时覆盖 HTTP、SSE、语音房间 WebSocket 与 Android 后台监听）。若证书日后续期变更，应用会拒绝静默连接，直到你在 **Settings → Hubs** 中手动点击 **Re-pin**。

## 升级客户端

- **原生应用：** 从 [GitHub Releases](https://github.com/GiggleLiu/cryochamber/releases) 下载新版直接覆盖安装。Android（签名密钥保持一致）与 macOS（配置位于 `~/Library/Application Support/com.cryochamber.console/hubs.json` 及 Keychain）均会保留已保存的中心与令牌。
- **浏览器 PWA：** 随宿主机 `cargo install cryochamber && cryohub restart` 自动更新，已打开页面会提示 **Update available · Reload**。
- **版本差异：** 客户端与服务端可独立升级；若某中心版本低于客户端，**Settings → Hubs** 会在该行给出提示。
