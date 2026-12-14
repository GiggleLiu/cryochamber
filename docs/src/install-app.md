# Installing the app

The **Cryochamber app** is a native Tauri shell around the same [Agent
Console](./agent-console.md) a hub serves in a browser. It gives you capabilities
a browser tab cannot match:

- **Several hubs and access links at once**, grouped under **Owned** and
  **Joined**, reaching each hub over the OS network stack rather than the
  page's own origin.
- **Native background call ringing (Android & macOS)**: on Android, a
  foreground service keeps an authenticated event stream open while minimized or
  locked with native ringtones and full-screen incoming call UI; on macOS,
  Cryochamber stays resident in the menu bar, posts Notification Center alerts,
  plays a system chime, bounces the Dock icon, and brings the window to front
  whenever an agent invokes `cryo-agent call`.
- **Native Voice Room WebSockets & TLS certificate pinning**: connect voice
  calls and API traffic through Rust/rustls with explicit trust verification for
  self-signed certificates or private CAs.
- **OS-protected token storage**: bearer tokens are stored in Android Keystore
  (AES-GCM) or macOS Keychain rather than browser storage.

Nothing about the hub changes. The browser console stays right where it was —
open `http://127.0.0.1:8765` or *Add to Home Screen* as a PWA for single-hub
access (including iOS Safari Web Push call notifications).

Download installers from [GitHub
Releases](https://github.com/GiggleLiu/cryochamber/releases), or build locally
from source using
[`app/README.md`](https://github.com/GiggleLiu/cryochamber/blob/main/app/README.md).
The release workflow produces these filenames:

| File | For |
|---|---|
| `cryochamber-vX.Y.Z-android-arm64.apk` | 64-bit ARM Android phones and tablets |
| `cryochamber-vX.Y.Z-macos-arm64.dmg` | macOS on Apple Silicon (Developer ID notarized when Apple secrets are configured, otherwise ad-hoc signed) |
| `cryochamber-vX.Y.Z-macos-arm64.app.zip` | the same macOS app, zipped, if you would rather not mount a disk image |

There is no Play Store, App Store, Windows, or Intel Mac build. What is above
is what exists.

## Android

1. Download `cryochamber-vX.Y.Z-android-arm64.apk` from the latest [GitHub
   release](https://github.com/GiggleLiu/cryochamber/releases).
2. Open it and allow *Install unknown apps* for the browser or file manager when
   Android asks. Return to the APK and install it.
3. Enter a hub address and access token, or paste an admin or invite link into
   *Admin or invite link*.
4. `cryochamber://` links open directly in the app. For an ordinary web invite
   link, use Android's **Share** action and choose Cryochamber.
5. For voice calls and agent-initiated rings: grant microphone permission when
   starting a call, and turn on **Settings → Background call ring** (granting
   notification permission and allowing full-screen call alerts when prompted)
   so agents can ring your phone while Cryochamber is in the background.

The APK supports arm64 devices running Android 7 (API 24) or later. It is
release-signed with a consistent signing key, distributed directly through
GitHub rather than Google Play.

## macOS

Every GitHub Release attaches Apple Silicon installers
(`cryochamber-vX.Y.Z-macos-arm64.dmg` and `.app.zip`), or you can build locally
with `make app-macos` (see
[`app/README.md`](https://github.com/GiggleLiu/cryochamber/blob/main/app/README.md)).

1. Download `cryochamber-vX.Y.Z-macos-arm64.dmg`, open it, and drag
   **Cryochamber** to *Applications*.
2. **Ad-hoc signed builds need a one-time first-launch approval.** Until Apple
   Developer ID notarization secrets are configured, release `.dmg` builds are
   ad-hoc signed (`codesign --deep -s -`), so the first launch triggers
   *"cannot be opened because the developer cannot be verified"*. On **macOS 15
   (Sequoia) and later**, dismiss the refusal and approve the app under *System
   Settings → Privacy & Security → **Open Anyway***; on older macOS, right-click
   **Cryochamber** in *Applications* → **Open** → **Open**. macOS remembers the
   choice afterwards. (When Developer ID secrets are configured, notarized
   releases open on double-click.)
3. Enter a hub address and access token, or paste an admin or invite link into
   *Admin or invite link*.
4. Closing the window hides Cryochamber to the **menu bar** so it stays ready
   in the background (`Cmd+Q` or **Quit Cryochamber** in the menu bar exits).
   Turn on **Settings → Background call ring** so agent-initiated calls
   (`cryo-agent call`) chime, show a menu bar indicator + macOS notification,
   and bring the window to front.

Apple Silicon only.

## Trust: what the app asks before it sends your token

An access token is a password. Before the app sends one to an address, it
decides — visibly — how much that address can be trusted. There are three
cases.

**HTTPS with a certificate your system already trusts.** Nothing is asked.
This is a hub behind a reverse proxy with a real certificate ([Caddy, as in the
console guide](./agent-console.md#public-deployment-phone-outside-your-network))
and it is the case to aim for.

**Plain `http://`.** A warning appears under the address as soon as you type
one, and **Add chamber** stays disabled until you tick *"I understand traffic to
this hub is unencrypted"*. What it means literally: the token and every message
you send travel readable by anything between the device and the hub. On your
own machine (`http://127.0.0.1:8765`) that is nothing at all and the tick is a
formality. On a café or conference network it is everyone else on that network.
Editing the address unticks the box — the acknowledgement is about one host,
not about the form.

**HTTPS with a certificate your system does not trust** — a self-signed
certificate, or a private CA. The app does not silently accept it and does not
silently refuse it. It probes the host, then shows an **Untrusted certificate**
sheet with the certificate's SHA-256 fingerprint as colon-grouped uppercase
hex. Compare it against what the hub's operator reads out:

```bash
# on the hub host, against the certificate the proxy serves
openssl x509 -fingerprint -sha256 -noout -in /path/to/cert.pem
# sha256 Fingerprint=88:44:DD:65:…

# or from anywhere, off the live handshake
openssl s_client -connect hub.example:8443 </dev/null 2>/dev/null \
  | openssl x509 -fingerprint -sha256 -noout
```

The sheet uses exactly that grouping so the two can be read group by group
instead of eyeballed as one 64-character run. If they match, **Add chamber anyway**
pins *that* certificate for *that* hub from then on (for HTTP, SSE, Voice Room
WebSockets, and Android background call monitoring). If they do not match,
someone else is answering for the hub — **Cancel** stores nothing.

A pinned hub that later presents a different certificate stops connecting
rather than quietly trusting the new one. When the operator legitimately
renews, use the **Re-pin** button (or remove and re-add the hub) in *Settings →
Hubs*.

## Several chamber accesses at once

*Settings → Hubs* lists every hub access the app remembers. Each row shows its
label, hub address, Owner or Guest role, and `cryohub` version, with controls
to update the token, re-pin a certificate, or remove the hub, and **Add hub**
below. Adding a second token for the same hub keeps both scopes; it never
replaces the chambers already saved.

The main list has **Owned** and **Joined** sections. If an owner token and an
invite token both expose the same chamber on the same hub, the app shows it
once under Owned so the admin controls remain available. Unread counts,
drafts, and read watermarks stay separate for every saved access.

An owner can copy an admin link from **Settings → Copy admin link**. The app
warns first because anyone holding that link can administer every chamber on
the selected hub. The copied `cryochamber://` link opens the add-hub form
directly.

Hubs fail independently. A hub that stops answering has its rows' chips read
**· unreachable** and go muted — the row still shows the last thing that hub
said rather than disappearing — while every other hub keeps streaming, sending,
and updating. When it comes back, its rows recover on their own; no restart, no
re-entering the token.

Hub metadata lives in the app's private data directory (`hubs.json` — on macOS,
`~/Library/Application Support/com.cryochamber.console/hubs.json`), while the
bearer tokens themselves are stored in OS-protected storage: **macOS Keychain**
on macOS and **Android Keystore (AES-GCM)** on Android (Android app backup is
disabled because device keys cannot be restored onto another device). Clearing
a browser or losing a WebView's cache does not cost you your tokens. On a new
device, reconnect hubs using your owner token or newly minted invite links.

## Updating

There is no in-app updater and no update channel. Download the next release's
build and install it over the old one.

- **Android:** install the newer APK over the old one. The release signing key
  stays the same, so Android treats it as an in-place update and preserves your
  saved hubs and Keystore credentials.
- **macOS:** replace *Cryochamber* in *Applications*. The hub store and
  Keychain entries live outside the bundle and are preserved.

The hubs themselves upgrade separately (`cargo install cryochamber`, then
`cryohub restart`). If a hub is older than the app, *Settings* notes it on that
hub's row — *"hub is older — some features may be missing"*.
