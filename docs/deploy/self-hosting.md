# Deploy Cryohub

`cryohub` binds to loopback (`127.0.0.1:8765`) and enforces bearer-token authentication by default. Choose the access pattern that fits your machine:

- **Local only** — use `http://127.0.0.1:8765` directly on the same machine.
- **Tailscale Serve** — zero-domain HTTPS for your own devices (ideal for a lab workstation, Linux box, or Mac Mini).
- **Caddy + your domain** — standard public HTTPS when you also want to share invite links with collaborators.

## Option 1: Tailscale Serve (zero domain)

If your workstation and phone/laptop are on the same [Tailscale](https://tailscale.com) tailnet, `tailscale serve` terminates a trusted HTTPS certificate automatically with no domain registration, no Caddyfile, and no open firewall ports.

The fastest path is `cryohub setup --tailscale`, which verifies HTTP `401` auth on loopback, runs `tailscale serve --bg`, adds your MagicDNS hostname to `public_hosts`, restarts Cryohub, and prints a scannable QR code.

::: warning Tailscale Serve persists across Cryohub restarts
`tailscale serve --bg` stays active independently of Cryohub. Before ever opting out of authentication (`cryohub start --no-public`), inspect `tailscale serve status` first and remove the exact HTTPS port forwarding to Cryohub (for example `tailscale serve --https=443 off` for the default port, or `tailscale serve --https=<port> off` for a custom port such as `8443` — use `tailscale serve reset` only if you want to clear every Serve mapping on this machine), and remove remote entries from `public_hosts` in `cryohub.toml` (`cryohub start --no-public` refuses to run while remote `public_hosts` remain configured).
:::

To run the Tailscale Serve steps manually instead:

1. Start Cryohub explicitly in authenticated public mode (a prior `--no-public` run persists `public = false`, so always pass `--public` before exposing it) and verify that unauthenticated API calls are rejected with `401`:

```bash
cryohub start --public
cryohub token owner
test "$(curl -s -o /dev/null -w '%{http_code}' http://127.0.0.1:8765/api/chambers)" = 401 \
  && echo "Auth verified (401)"
```

2. Only after confirming `Auth verified (401)`, expose port `8765` over HTTPS inside your tailnet:

```bash
tailscale serve --bg 8765
```

Tailscale prints your HTTPS address (for example `https://lab-box.tail1234.ts.net`). Allow that hostname in `~/.config/cryo/cryohub.toml` so Cryohub's DNS-rebinding guard accepts it:

```toml
public_hosts = ["lab-box.tail1234.ts.net"]
```

Restart the hub:

```bash
cryohub restart
```

Open `https://lab-box.tail1234.ts.net` on your phone or add it in the [native app](/deploy/apps).

## Option 2: Caddy + your own domain (public & sharing)

To share chamber invite links with people outside your private network, put a TLS-terminating reverse proxy in front of `127.0.0.1:8765`.

1. Ensure bearer authentication is explicitly enabled (a local reverse proxy connects over loopback, so an open `--no-public` hub would be exposed without auth):

```bash
cryohub start --public
cryohub token owner
curl -i http://127.0.0.1:8765/api/chambers   # confirm HTTP 401 Unauthorized
```

2. Point an `A` or `AAAA` DNS record (e.g. `agents.example.com`) at your server **before** reloading Caddy so ACME can issue the certificate.
3. Add the site block to `/etc/caddy/Caddyfile`:

```text
agents.example.com {
	encode zstd gzip
	reverse_proxy 127.0.0.1:8765
}
```

4. Allow the public hostname in `~/.config/cryo/cryohub.toml` (otherwise Cryohub rejects unknown `Host` headers to prevent DNS rebinding):

```toml
public_hosts = ["agents.example.com"]
```

*(Alternative: rewrite the upstream host inside Caddy with `header_up Host 127.0.0.1`.)*

5. Reload Caddy and restart Cryohub:

```bash
sudo systemctl reload caddy
cryohub restart
```

Caddy proxies both Server-Sent Events (`/api/events`) and Voice Room WebSockets automatically.

::: tip DNS & latency tip
If you manage DNS with Cloudflare, **DNS-only** (grey cloud) gives direct TLS to your Caddy server and typically lowers WebSocket/SSE latency compared to routing realtime audio through an extra CDN hop. If you expose Cryohub over a private IP with a self-signed certificate instead, the [native app](/deploy/apps#tls-trust-and-certificate-pinning) supports explicit SHA-256 certificate pinning.
:::

## Security model & rate limits

- **Default-authenticated `/api`:** In public mode (the default), REST and SSE `/api/*` routes require `Authorization: Bearer <token>`; browser Voice Room WebSocket upgrades authenticate with a 30-second single-use ticket minted over the bearer-authenticated API (so do not configure your proxy to reject WebSocket upgrades lacking an `Authorization` header). The Console's HTML/JS assets stay unauthenticated because they render the login screen. Because a TLS-terminating reverse proxy decrypts traffic and forwards bearer headers, the reverse proxy itself (Caddy, Tailscale Serve, etc.) is part of your trusted boundary — route the entire hub origin (`/` and `/api/*`) to the same Cryohub backend.
- **Open loopback mode:** `cryohub start --no-public` disables auth on loopback only (non-loopback binds are refused and invite links are disabled).
- **Rate limits:** In public mode, every credential (owner and guests alike) is rate-limited on sends and uploads to a burst of 5 and 10 requests per minute (`429` with `Retry-After`) so a leaked invite link cannot run up unbounded agent sessions or disk usage.
- **Host header guard:** Requests whose `Host` header is neither loopback, the bind `host`, nor in `public_hosts` are rejected.

## Upgrading Cryohub

::: warning Upgrading from v0.4 (legacy per-chamber `cryo` daemons)
v0.5 retires the standalone `cryo` binary and automatically migrates legacy chambers into `cryohub.db` on first boot — **only when every legacy `cryo` daemon is stopped**. Before replacing your binaries, run `cryo cancel` inside each running v0.4 chamber (and `cryohub stop`), then install the new binaries and start `cryohub`.
:::

For a same-path upgrade of an existing XDG-pinned service installed via the prebuilt installer (`~/.local/bin`):

```bash
(set -o pipefail; curl -q --proto '=https' --proto-redir '=https' --tlsv1.2 -LsSf https://giggleliu.github.io/cryochamber/install.sh | sh) && "${HOME}/.local/bin/cryohub" restart
```

*(If installed from crates.io via Cargo, run `cargo install cryochamber && "${HOME}/.cargo/bin/cryohub" restart`.)*

If you are upgrading from an older Cryohub release whose OS service definition did not pin XDG paths (`XDG_CONFIG_HOME`, `XDG_STATE_HOME`, `XDG_DATA_HOME`) — or if you are switching install paths (for example, moving from Cargo's `~/.cargo/bin` to the installer's default `~/.local/bin`) — run a one-time reinstall using the new executable so the service unit/plist records both the pinned XDG paths and the current binary path:

```bash
(set -o pipefail; curl -q --proto '=https' --proto-redir '=https' --tlsv1.2 -LsSf https://giggleliu.github.io/cryochamber/install.sh | sh) && "${HOME}/.local/bin/cryohub" start
```

*(Or stop the old service with `cryohub stop` and re-run `"${HOME}/.local/bin/cryohub" setup`.)*

Because the Agent Console is embedded inside `cryohub`, upgrading the binary upgrades the web UI automatically. Open browser tabs detect the new Service Worker build and display an **Update available · Reload** banner.

## Migrate from Zulip sync {#zulip-migration}

The legacy `zulip-sync` user service can keep forwarding and archiving outbox messages after an upgrade or reboot. In each chamber directory where you enabled Zulip sync, including chambers you normally manage through Cryohub, run the retained `cryo-zulip unsync` command before deleting `zulip-sync.json` and `.cryo/zuliprc`.

If the old `cryo-zulip` command is unavailable, find the chamber's legacy user service, confirm it belongs to the intended chamber, and then stop, disable, and remove it:

- **macOS (`launchd`):** Check `~/Library/LaunchAgents/com.cryo.zulip-sync.<hash>.plist` (label `com.cryo.zulip-sync.<hash>`) and inspect its `WorkingDirectory` entry to verify it matches the chamber directory before removing it:

  ```bash
  # List matching plists and inspect WorkingDirectory
  ls ~/Library/LaunchAgents/com.cryo.zulip-sync.*.plist
  grep -A1 '<key>WorkingDirectory</key>' ~/Library/LaunchAgents/com.cryo.zulip-sync.<hash>.plist

  # Unload and remove only the matching chamber's plist
  launchctl unload ~/Library/LaunchAgents/com.cryo.zulip-sync.<hash>.plist
  rm ~/Library/LaunchAgents/com.cryo.zulip-sync.<hash>.plist
  ```

- **Linux (`systemd --user`):** Check `~/.config/systemd/user/com.cryo.zulip-sync.<hash>.service` (unit `com.cryo.zulip-sync.<hash>.service`; if `XDG_CONFIG_HOME` is set, also check `$XDG_CONFIG_HOME/systemd/user/`) and inspect its `WorkingDirectory=` line to verify it matches the chamber directory before disabling and removing it:

  ```bash
  # List matching units and inspect WorkingDirectory=
  ls ~/.config/systemd/user/com.cryo.zulip-sync.*.service
  grep '^WorkingDirectory=' ~/.config/systemd/user/com.cryo.zulip-sync.<hash>.service

  # Stop, disable, remove only the matching unit, and reload systemd
  systemctl --user disable --now com.cryo.zulip-sync.<hash>.service
  rm ~/.config/systemd/user/com.cryo.zulip-sync.<hash>.service
  systemctl --user daemon-reload
  ```

After the service stops, new replies stay in `messages/outbox/`.

## Backup and restore {#backup-and-restore}

Back up a **stopped** hub so the SQLite WAL database and chamber workspaces are completely quiescent:

```bash
# 1. Stop Cryohub:
#    - If running as an OS service, uninstall/stop it with `cryohub stop`.
#    - If running via `cryohub start --foreground`, stop it with Ctrl-C / SIGTERM.
cryohub stop
# Confirm no `cryohub` process is still running (and `hub.sock` is gone) before archiving:
pgrep -af cryohub || true

# 2. Archive $CRYO_HOME (excluding the runtime Unix socket) and host config
umask 077
tar --exclude='hub.sock' -czf cryochamber-backup.tar.gz \
  "${CRYO_HOME:-$HOME/.cryo}" \
  "${XDG_CONFIG_HOME:-$HOME/.config}/cryo"
```

*(If you need a live snapshot of `cryohub.db` without stopping a foreground/service hub, use SQLite's online backup API instead of copying raw WAL files: `sqlite3 "${CRYO_HOME:-$HOME/.cryo}/cryohub.db" ".backup cryohub-backup.db"`.)*

Because backups contain SQLite tokens and voice API keys, store them encrypted with restricted permissions.

### Restoring

1. With `cryohub` stopped, extract the archive back to `$CRYO_HOME` and `${XDG_CONFIG_HOME:-$HOME/.config}/cryo`, and remove any stale `hub.sock`.
2. Start Cryohub (`cryohub start --public`). Startup recovery reconciles any interrupted sessions automatically and resumes chambers that were previously running.

::: warning Native app credentials
Device-bound credentials (macOS Keychain / Android Keystore) are intentionally not portable backups. On a new device, reconnect with `cryohub token owner` or newly minted invite links.
:::
