# News

## Unreleased

Security and reliability hardening.

### Cryohub

- **Pi is now the default agent.** The host-level `default_agent` setting in
  `cryohub.toml` controls both Console-created chambers and plain `cryo init`.
  Owners can update it live from the Console Settings sheet or with
  `cryohub start --default-agent <cmd>`; explicit per-chamber and CLI choices
  still win, and existing chambers are never rewritten. Agent settings and
  chamber starts reject missing executables up front. The Console now creates
  and starts a chamber in one action, surfacing a launch failure without
  discarding a successfully scaffolded chamber.

- **The Console can edit a chamber's plan.** Chamber controls → Plan → *Edit
  plan* opens `plan.md` as markdown source and writes it back. No restart: the
  agent reads the plan at the top of every session, so the next wake works from
  the new brief. `NOTES.md` stays read-only — it is the agent's own memory.

- **The Console can change one chamber's agent.** Chamber controls → Settings →
  Agent writes `agent` into that chamber's own `cryo.toml`. Both this and the
  host default are dropdowns listing the known runners plus whatever is already
  saved, so a hand-written command stays selectable. A running chamber picks up
  its new runner on the next restart, and the sheet says so — as it does for a
  `cryo start --agent` override, which outranks `cryo.toml` until the chamber is
  started again without the flag.

- **Public mode (bearer auth) is now the default** (breaking). `cryohub start`
  enforces the bearer token on every `/api` route and on first run prints the
  owner token only when stdout is an interactive terminal — copy it and paste
  it into the console to sign in. When stdout is redirected or piped, the
  secret is suppressed and retrieval instructions (`cryohub token owner`) are
  printed instead (`cryohub token owner` displays it any time). A missing owner
  token is no longer a startup error. `cryohub start --no-public` opts out into
  the old open (loopback-only) mode, where sharing and invite links do not
  work. An existing `cryohub.toml` keeps whatever `public` value it already
  spells out.
- **The Agent Console replaces the bundled dashboard** (breaking). `cryohub`
  no longer serves the old `web_shell.html` panel; its only web surface is the
  Agent Console — a phone-first, installable app with one flat conversation
  per chamber, owner controls (lifecycle, todos, plan, notes, settings,
  live log), and **per-chamber invite links** that give a guest one
  conversation and nothing else. The console is **embedded in the binary**:
  `cargo install cryochamber && cryohub start` is the whole install. Set
  `console_dir` in `cryohub.toml` only to serve a different build. See the
  [Agent Console guide](https://giggleliu.github.io/cryochamber/agent-console.html).
- **The console UI is English-only for now.** The Chinese translation of the
  removed dashboard did not carry over; a console string table is a follow-up.
- **`cryohub.toml` rejects unknown keys** instead of silently dropping them on
  the next save, and is written atomically.
- **`/api/whoami` reports the hub version and the owner's name**, so a client
  can show who it is signed in as and which build it is talking to.
- **`POST /api/chambers/:id/send` returns the created message id**, so a client
  can reconcile its optimistic echo with the stored message.
- **Streams resync instead of going stale.** The SSE endpoint emits a `resync`
  event when a client may have missed updates, and owner streams are closed on
  token rotation so a revoked credential stops receiving events.
- **Sends and uploads are rate-limited per credential in public mode**, and a
  throttled caller gets a `429` with a `Retry-After` header.

### Security

- **Hub hardened against cross-origin abuse.** The dashboard now validates the
  `Host` header (blocking DNS-rebinding) and enforces CSRF protection on
  lifecycle actions.
- **Secrets stay out of status.** Provider `env` values (API keys) are no
  longer echoed in `cryo status` or the hub's status views.
- **Log and message frontmatter are sanitized**, so untrusted inbox content
  cannot forge log lines or message headers.
- **`cryo init` writes a chamber `.gitignore`** covering `.cryo/`, keeping
  private runtime state out of version control.
- **LICENSE added** to the repository.

### Reliability

- **Socket IPC has timeouts**, so a stuck agent or daemon can no longer hang a
  `cryo-agent` call indefinitely.
- **Sessions terminate by process group**, so a crashed or timed-out agent
  cannot leave orphaned child processes behind.
- **Inbox messages waiting at startup wake the agent** instead of sitting until
  the next scheduled wake.
- **Default session timeout applied** and `cryo-agent send` made more robust.
- Removed an unused dependency.

### Changed

- **Hibernate quietness gate.** `cryo-agent hibernate` is refused (non-zero
  exit) while unread inbox mail exists — the agent must `receive`, reply, and
  retry, so a session never ends with mail waiting for it. `--complete` is
  additionally refused while a TODO is due. Failure reports (`--exit N`) are
  never refused.
- **Reply window.** A successful `hibernate` now stays open for the reply
  window so a quick follow-up is answered by the same live session instead of
  a cold new one. The agent chooses the window per hibernate with
  `cryo-agent hibernate --linger <seconds>` (omitted = 300, capped at 86400;
  `0` sleeps immediately). Note `hibernate` may now block up to the window
  long.

### Removed

- **Removed: Zulip sync.** The legacy `zulip-sync` service can continue to
  forward and archive outbox messages after an upgrade. In each chamber where
  you enabled sync (including chambers managed through Cryohub), run the
  previous `cryo-zulip unsync` command before deleting `zulip-sync.json` and
  `.cryo/zuliprc`. If the old command is unavailable, inspect each matching
  `com.cryo.zulip-sync.<hash>` service file to confirm its `WorkingDirectory`
  (`~/Library/LaunchAgents/com.cryo.zulip-sync.<hash>.plist` on macOS
  `launchd`, or `~/.config/systemd/user/com.cryo.zulip-sync.<hash>.service` on
  Linux `systemd --user`), then unload/disable and remove it (and run
  `systemctl --user daemon-reload` on Linux). The installer preserves the old
  executable. `cryo start` and `cryo status` print a migration notice when
  either legacy file is present and leave both files untouched. Once the
  service is stopped, new replies stay in `messages/outbox/`. Existing
  `cryo.toml` files can still contain `zulip_poll_interval`.

- **`cryo wake` and `cryo send --wake` removed**, along with the SIGUSR1 wake
  path. A chamber wakes for its schedule, for mail via the `watch_dirs`
  inbox watcher, or at daemon start; `cryo send` is how an operator reaches
  the agent.
- **`cryo-agent receive --wait` / `--timeout` removed.** The reply window is
  the one waiting mechanism: just `hibernate` — a follow-up inside the window
  rejects the hibernate back into the same session.
- **`wait_timeout` config key removed** (superseded by the agent-chosen
  reply window, `hibernate --linger`). Leftover keys are silently ignored;
  update existing `cryo.toml` files.
- **GitHub Discussions message sync (`cryo-gh`) removed.** The `cryo-gh` binary
  and its Discussion-based sync channel are gone.

## v0.2.5 — 2026-05-19

- **Daily digests replace the report interval.** Periodic status reports are
  now daily digests derived from the session log; the old `report_time` /
  `report_interval` settings are gone.
- **Untrusted inbox wake sources are surfaced**, so you can tell when a wake
  came from an unverified sender.
- **`cryo restart` and `cryohub restart` no longer reinstall the OS service** —
  they restart the existing one in place.

## v0.2.4 — 2026-05-12

- **`watch_dirs` replaces `watch_inbox`.** Configure any list of directories to
  watch for reactive wake. The default is `["messages/inbox"]`; `[]` disables
  reactive wake entirely.
- **Daemon stand-in replies differentiate by hibernate state**, so a fallback
  message reads differently depending on how the session ended.

## v0.2.3 — 2026-05-04

- **Documentation restructured** into a Diátaxis mdbook (tutorial, how-to,
  reference, explanation), published to GitHub Pages.
- **Protocol template invariants restored.**

## v0.2.2 — 2026-05-03

- **Protocol prompt embedded in the binary**, so every session gets the
  canonical protocol without relying on an external file.
- **Cryohub chamber discovery expanded** and the dashboard UI improved.

## v0.2.1 — 2026-04-26

- **`cryo-agent dialog`** renders the cross-session conversation transcript and
  archives any pending inbox batch as a side effect.
- **Chamber scaffolding flow.** `cryo init` now seeds `README.md` and
  `NOTES.md` alongside `plan.md` and `cryo.toml`.

## v0.2.0 — 2026-04-25

User-facing improvements over v0.1.2.

### New

- **Web dashboard for all your chambers.** A new `cryohub` binary serves a
  multi-chamber web UI over HTTP. Run it once at the workspace level and you
  can monitor, start/stop, and view notes for every chamber under that
  directory in your browser. Installs as a launchd/systemd service so it
  survives reboots.
- **Smarter wake scheduling.** Wake times are now derived from the agent's
  TODO list rather than a one-shot `--wake` argument. The agent writes a
  TODO with a time, and the daemon wakes for it — so the schedule you see
  in `cryo status` matches what the agent actually plans to do, and
  rescheduling is just editing a TODO.
- **`cryo status` shows next wake.** Status output now displays the upcoming
  TODO-derived wake time, so you can see at a glance when the agent will
  run next.
- **Alerts use the outbox.** Removed desktop pop-up notifications (`notify-rust`).

### Reliability

- **Daemon survives crashes more cleanly.** If the daemon crashes between
  scheduling a fallback alert and sending it, the alert is replayed on next
  startup with a `(replay after crash)` prefix instead of being silently
  lost.
- **`make release` works on macOS.** Previously broke due to a BSD `sed`
  incompatibility.

### Migration notes

- `cryo-agent hibernate --wake <time>` no longer accepts `--wake`. Use
  `cryo-agent todo` to schedule the next wake.
