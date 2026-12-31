# Apps & browser

Use Cryochamber in any browser (including as a phone PWA) or install the native **macOS** or **Android** app for multi-hub accounts, TLS certificate pinning, OS-protected token storage, and native background call ringing.

## Native app vs. browser PWA

| Capability | Browser / PWA | Native app (macOS & Android) |
| --- | --- | --- |
| Single hub over HTTPS or loopback | Yes | Yes |
| Multiple hubs & invites at once (**Owned** / **Joined**) | — | Yes |
| OS-protected token storage | `localStorage` | macOS Keychain / Android Keystore (AES-GCM) |
| Self-signed / private CA certificate pinning | Browser trust only | Explicit SHA-256 pinning (HTTP, SSE, WebSocket) |
| Background call ringing | Web Push (Chrome, iOS Safari PWA) | Native foreground service (Android) / menu bar + chime + alert (macOS) |

Download native builds from [GitHub Releases](https://github.com/GiggleLiu/cryochamber/releases), or build locally from [`app/README.md`](https://github.com/GiggleLiu/cryochamber/blob/main/app/README.md):

| Release asset | Platform |
| --- | --- |
| `cryochamber-vX.Y.Z-macos-arm64.dmg` | Apple Silicon macOS (installer image) |
| `cryochamber-vX.Y.Z-macos-arm64.app.zip` | Apple Silicon macOS (zipped `.app` bundle) |
| `cryochamber-vX.Y.Z-android-arm64.apk` | 64-bit ARM Android (Android 7 / API 24+) |

*(There is no Play Store, App Store, Windows, or Intel Mac release.)*

## Install by platform

### macOS (Apple Silicon) {#macos}

1. Download `cryochamber-vX.Y.Z-macos-arm64.dmg` from [GitHub Releases](https://github.com/GiggleLiu/cryochamber/releases) and drag **Cryochamber** into *Applications*.
2. **First-launch approval for ad-hoc builds:** when a release is ad-hoc signed rather than Apple Developer ID notarized, macOS blocks the first launch. On **macOS 15 (Sequoia)+**, dismiss the prompt and approve it under *System Settings → Privacy & Security → Open Anyway*. On earlier macOS, right-click **Cryochamber** in *Applications* → **Open**. macOS remembers this choice afterwards.
3. Paste a hub URL + owner token, or paste an admin/invite link directly.
4. Closing the window hides Cryochamber to the **menu bar** so it stays ready (`Cmd+Q` quits). Enable **Settings → Background call ring** so `cryo-agent call` plays a chime, shows a notification, and raises the window.

### Android (arm64) {#android}

1. Download `cryochamber-vX.Y.Z-android-arm64.apk` from [GitHub Releases](https://github.com/GiggleLiu/cryochamber/releases).
2. Open the APK and allow *Install unknown apps* for your browser or file manager if prompted.
3. Add a hub by address + token, or paste an admin/invite link. `cryochamber://` links open directly in the app; for ordinary web invite links, use Android **Share → Cryochamber**.
4. Grant microphone permission for voice calls, and enable **Settings → Background call ring** (allowing notifications and full-screen call alerts) so agents can ring your phone while minimized or locked.

### Browser & iOS PWA

Open your hub URL (e.g. `https://agents.example.com` or `http://127.0.0.1:8765`) in any modern browser:

- **iOS / Safari:** tap *Share → Add to Home Screen*. Installing as a Home Screen PWA is required on iOS to enable **Settings → Background call ring** via Web Push.
- **Android / Chrome:** *⋮ → Install app* (or *Add to Home screen*).
- **Desktop:** Chrome *Install* or Safari *File → Add to Dock*.

## Multiple hubs & accounts

The native app can hold any number of owner and invite tokens across hubs (**Settings → Hubs**):

- Chambers are grouped under **Owned** and **Joined**. If both an owner token and an invite token expose the same chamber on the same hub, it appears once under **Owned** so admin controls remain available.
- Owners can tap a hub row in **Settings** (or **Settings → Hubs**) and choose **Copy admin link** to copy a `cryochamber://` admin link and pair another device quickly (treat it like a password — anyone holding it can administer all chambers on that hub).
- Hubs fail independently: an unreachable hub's rows show `· unreachable` and stay muted while every other hub keeps working, recovering automatically when it returns.
- Unread counts, drafts, and read watermarks stay isolated per saved hub access.

## TLS trust and certificate pinning {#tls-trust-and-certificate-pinning}

Before the native app sends a bearer token to any address, it verifies transport security visibly:

- **Trusted HTTPS (Tailscale Serve / Caddy ACME):** connects immediately with no prompt.
- **Plain `http://`:** shows a warning and keeps **Add chamber** disabled until you confirm traffic is unencrypted (a one-time formality on `http://127.0.0.1:8765`, and a deliberate guard on shared Wi-Fi).
- **Self-signed or private CA HTTPS:** displays an **Untrusted certificate** sheet with the server certificate's SHA-256 fingerprint in colon-separated hex. Compare it against the certificate file directly on the hub host (read out over SSH or another trusted out-of-band channel — never verify against an untrusted network handshake from the same client):

```bash
# On the hub host, against the certificate served by your proxy
openssl x509 -fingerprint -sha256 -noout -in /path/to/cert.pem
```

If the fingerprints match, approving pins that exact certificate for HTTP, SSE, Voice Room WebSockets, and Android background monitoring. If the certificate later changes (such as renewal), the app refuses to connect until you explicitly **Re-pin** under **Settings → Hubs**.

## Updating

- **Native app:** download the next release from [GitHub Releases](https://github.com/GiggleLiu/cryochamber/releases) and install it over the existing build. On Android (same release signing key) and macOS (hub metadata in `~/Library/Application Support/com.cryochamber.console/hubs.json` + Keychain), saved hubs and tokens are preserved.
- **Browser PWA:** updates automatically whenever the hub upgrades (`cargo install cryochamber && cryohub restart`); open tabs show an **Update available · Reload** bar.
- **Version mismatch:** hubs and native apps upgrade independently; if a hub is older than the app, **Settings → Hubs** notes it on that hub's row.
