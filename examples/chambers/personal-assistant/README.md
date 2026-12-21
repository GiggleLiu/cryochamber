# personal-assistant

A [cryochamber](https://github.com/GiggleLiu/cryochamber) application.

## Start the Service

```bash
cryo start                                                    # start the daemon
```

To use the Agent Console, start Cryohub:
```bash
cd <chambers-parent-dir> && cryohub start                     # if using the web UI
```

## Manage the running service

Go to the project folder and type:
```bash
cryo status          # check if the daemon is running
cryo watch           # follow the live log
cryo send "message"  # send a message to the agent
cryo cancel          # stop the daemon
```

**Control the daemon:**

```bash
cryo restart      # stop and restart the daemon
cryo cancel       # stop the daemon and clean up state
cryo ps           # list all running cryochamber daemons on this machine
```

## Chatting

Reply within an hour of the assistant's last message and the conversation
continues in the same live session (interactive mode). After an hour of
silence the assistant hibernates; the next message wakes it again.

## Troubleshooting

If the agent crashes or doesn't hibernate, check the logs:

```bash
cryo log              # look for error messages or missing "agent hibernated"
cat cryo-agent.log    # raw agent output — useful for API errors or crashes
```

To verify the agent can respond, start a single session and check the log:

```bash
cryo start && cryo watch      # watch the first session
cryo cancel                   # stop after verifying
```

If the agent exits immediately or shows API errors in `cryo-agent.log`, check your API keys in `cryo.toml`.

## Files

| File | Purpose |
|------|---------|
| `plan.md` | Task plan — the agent reads this every session |
| `cryo.toml` | Project configuration (agent command, retries, inbox) |
| `cryo.log` | Session event log — append-only history of every session |
| `cryo-agent.log` | Raw agent stdout/stderr output |
| `messages/inbox/` | Incoming messages for the agent |
| `messages/outbox/` | Outgoing messages from the agent |
| `messages/attachments/` | Files uploaded through the Agent Console |
