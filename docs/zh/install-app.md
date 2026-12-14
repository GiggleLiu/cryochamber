# 安装 App

**Cryochamber App** 是把 hub 在浏览器里提供的 [Agent Console](./agent-console.md) 装进原生 Tauri 窗口的版本。它带来了浏览器标签页无法提供的能力：

- **同时连接多个 hub 与多份访问链接**，按 **Owned** 与 **Joined** 分类，并通过操作系统网络栈访问每个 hub，不受页面 origin 限制。
- **原生后台来电响铃（Android 与 macOS）**：Android 通过前台服务在退到后台或锁屏时保持鉴权事件流，智能体调用 `cryo-agent call` 立即触发原生来电铃声和全屏来电界面；macOS 驻留在菜单栏中，来电时弹出系统通知、播放提示铃声、跳动 Dock 图标并将窗口置顶。
- **原生语音 WebSocket 与 TLS 证书钉定**：所有 HTTP、SSE 与语音房间 WebSocket 均经由 Rust/rustls 传输，支持自签名证书和私有 CA 的显式指纹确认与钉定。
- **操作系统级凭据保护**：bearer token 保存在 Android Keystore（AES-GCM 加密）或 macOS Keychain 中，而不是浏览器存储。

hub 这边什么都不变。浏览器控制台依然照常可用——打开 `http://127.0.0.1:8765`，或*添加到主屏幕*当作 PWA 使用（包括 iOS Safari 上的 Web Push 来电通知）。

从 [GitHub Releases](https://github.com/GiggleLiu/cryochamber/releases) 下载安装包，或按 [`app/README.md`](https://github.com/GiggleLiu/cryochamber/blob/main/app/README.md) 从源码构建。发布工作流生成的文件名如下：

| 文件 | 适用于 |
|---|---|
| `cryochamber-vX.Y.Z-android-arm64.apk` | 64 位 ARM Android 手机与平板 |
| `cryochamber-vX.Y.Z-macos-arm64.dmg` | Apple Silicon 上的 macOS（配置 Apple 公证密钥时为公证签名版，否则为 ad-hoc 签名版） |
| `cryochamber-vX.Y.Z-macos-arm64.app.zip` | 同一个 macOS App 的 zip 包，适合不想挂载磁盘映像的场景 |

目前没有 Play Store、App Store、Windows 或 Intel Mac 构建。上面列出的就是全部。

## Android

1. 从最新的 [GitHub Release](https://github.com/GiggleLiu/cryochamber/releases) 下载 `cryochamber-vX.Y.Z-android-arm64.apk`。
2. 打开文件；Android 提示时，允许浏览器或文件管理器*安装未知应用*，然后返回并安装 APK。
3. 填入 hub 地址和访问 token，或把管理员/邀请链接粘贴到 *Admin or invite link*。
4. `cryochamber://` 链接会直接打开 App。普通网页邀请链接可通过 Android 的**分享**操作发送给 Cryochamber。
5. 如需语音通话与后台响铃：首次通话时授予麦克风权限，并在 **Settings → Background call ring** 中开启后台来电响铃（按提示授予通知与全屏来电权限），这样 App 最小化或锁屏时智能体也能拨通你的手机。

该 APK 支持 Android 7（API 24）及以上的 arm64 设备。它使用固定的发布密钥签名，通过 GitHub 直接分发。

## macOS

每次 GitHub Release 都会附带 Apple Silicon 安装包（`cryochamber-vX.Y.Z-macos-arm64.dmg` 和 `.app.zip`），也可以使用 `make app-macos` 从源码构建（见 [`app/README.md`](https://github.com/GiggleLiu/cryochamber/blob/main/app/README.md)）。

1. 下载 `cryochamber-vX.Y.Z-macos-arm64.dmg`，打开它，把 **Cryochamber** 拖到 *应用程序*。
2. **ad-hoc 签名构建首次启动需要一次性放行。** 在尚未配置 Apple Developer ID 公证凭据前，发布包使用 ad-hoc 签名（`codesign --deep -s -`），首次打开会提示*「无法打开，因为无法验证开发者」*。在 **macOS 15（Sequoia）及之后**，先让首次启动被拒绝，再到*系统设置 → 隐私与安全性 → **仍要打开***放行；更早版本在*应用程序*中右键 → **打开** → **打开**即可，之后会记住该选择。（配置 Developer ID 凭据后，公证发布版可直接双击启动。）
3. 填入 hub 地址和访问 token，或把管理员/邀请链接粘贴到 *Admin or invite link*。
4. 关闭窗口会让 Cryochamber 隐藏到**菜单栏**常驻（按 `Cmd+Q` 或点击菜单栏里的 **Quit Cryochamber** 完全退出）。在 **Settings → Background call ring** 开启后台响铃后，智能体调用 `cryo-agent call` 时会播放系统铃声、在菜单栏显示来电提示、发送通知并将窗口置顶。

仅支持 Apple Silicon。

## 信任：App 在发送 token 之前会问什么

访问 token 就是密码。在把它发往某个地址之前，App 会**显式地**判定这个地址可以被信任到什么程度。一共三种情况。

**系统已信任其证书的 HTTPS。** 什么都不问。这就是挂在反向代理后、持有真实证书的 hub（[控制台指南里的 Caddy 配置](./agent-console.md#公网部署在外用手机访问)），也是应当追求的情况。

**明文 `http://`。** 只要你输入的是明文地址，地址下方立刻出现警告，并且 **Add chamber** 按钮保持禁用，直到你勾选 *「I understand traffic to this hub is unencrypted」*（我明白发往此 hub 的流量未加密）。字面含义是：token 和你发送的每一条消息，在设备与 hub 之间的任何一环上都是可读的。在自己机器上（`http://127.0.0.1:8765`）这个「任何一环」是空的，勾选只是走个形式；在咖啡馆或会场的网络里，它是同一网络上的所有人。修改地址会取消勾选——这份确认针对的是某一个主机，而不是这张表单。

**系统不信任其证书的 HTTPS**——自签名证书，或私有 CA。App 既不会默默接受，也不会默默拒绝。它会探测该主机，然后弹出 **Untrusted certificate**（不受信任的证书）面板，以冒号分组的大写十六进制显示证书的 SHA-256 指纹。请与 hub 运维者念给你听的值比对：

```bash
# 在 hub 主机上，针对代理所提供的证书
openssl x509 -fingerprint -sha256 -noout -in /path/to/cert.pem
# sha256 Fingerprint=88:44:DD:65:…

# 或者从任意位置，直接取自实时握手
openssl s_client -connect hub.example:8443 </dev/null 2>/dev/null \
  | openssl x509 -fingerprint -sha256 -noout
```

面板正是采用这种分组方式，好让两者可以一组一组地对读，而不是把 64 个字符当成一整串去瞪。如果一致，**Add chamber anyway** 会从此把*那一张*证书钉死（pin）在*那一个* hub 上（同时覆盖 HTTP、SSE、语音房间 WebSocket 与 Android 后台来电监控）。如果不一致，那么是别人在冒充这个 hub——**Cancel** 不会存下任何东西。

被钉死的 hub 之后若换了另一张证书，连接会直接失败，而不是悄悄信任新证书。当运维者正常更换证书时，在 *Settings → Hubs* 点击 **Re-pin**（或移除后重新添加）即可重新钉定。

## 同时保存多份 chamber 访问

*Settings → Hubs* 列出 App 记住的每一份 hub 访问——标签、hub 地址、Owner 或 Guest 角色以及 `cryohub` 版本——支持更新 token、重新钉定证书或移除，底部是 **Add hub**。即使两个 token 指向同一个 hub，也会同时保留；新加入的范围不会覆盖之前保存的 chamber。

主列表分为 **Owned** 和 **Joined**。如果同一个 hub 的管理员 token 与邀请 token 都能看到同一个 chamber，App 只在 Owned 中显示一次，并保留管理员控制。未读计数、草稿和已读水位按每份访问分开保存。

Owner 可以在 *Settings → Copy admin link* 复制管理员链接。App 会先警告，因为拿到该链接的人可以管理所选 hub 上的全部 chamber。复制出的 `cryochamber://` 链接会直接打开添加 hub 表单。

各个 hub 独立失败。某个 hub 不再应答时，它那些行的标签片会显示 **· unreachable** 并变灰——该行仍然展示这个 hub 最后说过的话，而不是消失——与此同时其他每个 hub 照常推流、发送、更新。它恢复之后，那些行会自行复原；不需要重启，也不需要重新输入 token。

Hub 元数据保存在 App 私有数据目录的 `hubs.json` 中（macOS 为 `~/Library/Application Support/com.cryochamber.console/hubs.json`），而 bearer token 本体保存在操作系统受保护的存储中：**macOS Keychain** 或 **Android Keystore（AES-GCM）**（Android 已禁用云备份，因为硬件密钥不可跨设备迁移）。清空浏览器缓存或 WebView 数据不会丢失 token；更换新设备时，请使用 owner token 或重新生成邀请链接重新连接。

## 更新

没有应用内更新器，也没有更新通道。下载下一个 release 的构建，覆盖安装即可。

- **Android：** 直接覆盖安装新版 APK。各版本使用同一发布签名密钥，所以 Android 会原地升级并保留已保存的 hub 和 Keystore 凭据。
- **macOS：** 替换 *应用程序* 里的 *Cryochamber*。hub 元数据和 Keychain 凭据位于 App 包之外，不受影响。

hub 自身是单独升级的（`cargo install cryochamber`，然后 `cryohub restart`）。如果某个 hub 比 App 旧，*Settings* 会在该 hub 那一行注明——*「hub is older — some features may be missing」*。
