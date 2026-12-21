// Cryochamber — Two User Journeys (Developer & Guest)
// Compact 2-page product handout in Typst (zero external packages).
// Compile: typst compile docs/reports/user-journeys.typ docs/reports/user-journeys.pdf

#let navy      = rgb("#1a2744")
#let slate     = rgb("#2d5a8e")
#let sky       = rgb("#5ba3d9")
#let ice       = rgb("#a8d8ea")
#let frost     = rgb("#eef6fb")
#let frost2    = rgb("#f5f9fc")
#let mint      = rgb("#166e44")
#let mint-bg   = rgb("#edf7f1")
#let mint-bd   = rgb("#b9e2c9")
#let amber     = rgb("#9a5b13")
#let amber-bg  = rgb("#fdf6ea")
#let ink       = rgb("#1c2536")
#let muted     = rgb("#536275")
#let line-clr  = rgb("#d5e2ee")
#let code-bg   = rgb("#0f172a")
#let code-ink  = rgb("#e2edf8")

#set document(
  title: "Cryochamber — Developer & Guest User Journeys",
  author: "Cryochamber",
)

#set page(
  paper: "a4",
  margin: (top: 12mm, bottom: 13mm, left: 13mm, right: 13mm),
  footer-descent: 4mm,
  footer: context {
    let p = counter(page).get().first()
    let total = counter(page).final().first()
    set text(size: 7.5pt, fill: muted)
    line(length: 100%, stroke: 0.4pt + line-clr)
    v(2.5pt)
    grid(
      columns: (1fr, auto),
      [Cryochamber · Autonomous Research Chambers & Voice Rooms · #link("https://giggleliu.github.io/cryochamber/")[giggleliu.github.io/cryochamber]],
      [*Page #p / #total*],
    )
  },
)

#set text(
  font: ("Libertinus Serif", "New Computer Modern"),
  size: 8.8pt,
  fill: ink,
  lang: "en",
)
#set par(leading: 0.56em, spacing: 0.55em)

#let mono(body) = text(font: "DejaVu Sans Mono", size: 7.6pt, body)

// Exact Cryochamber eclipse-with-ring-gap mark (mirrors docs/public/mark.svg)
#let cryo-mark(size) = {
  let u = size / 100
  let dot(cx, cy, r, clr) = place(
    top + left,
    dx: (cx - r) * u,
    dy: (cy - r) * u,
    circle(radius: r * u, fill: clr, stroke: none),
  )
  box(width: size, height: size, {
    dot(50, 50, 45, rgb("#1a2744"))
    dot(50, 48.75, 40.5, white)
    dot(50, 47.5, 37, rgb("#2d5a8e"))
    dot(50, 43.75, 26.25, rgb("#5ba3d9"))
    dot(50, 41.25, 15, rgb("#a8d8ea"))
    dot(50, 40.5, 6.25, rgb("#e0f0f8"))
  })
}

#let chip(label, bg: frost, fg: navy, bd: ice) = box(
  fill: bg,
  stroke: 0.5pt + bd,
  radius: 3pt,
  inset: (x: 4pt, y: 1.6pt),
  baseline: 12%,
  text(font: "DejaVu Sans Mono", size: 6.9pt, weight: "bold", fill: fg, label),
)

#let ui-btn(label) = box(
  fill: frost,
  stroke: 0.5pt + line-clr,
  radius: 2.5pt,
  inset: (x: 3.5pt, y: 0.8pt),
  baseline: 12%,
  text(font: "DejaVu Sans Mono", size: 7.1pt, weight: "bold", fill: navy, label),
)

#let step-card(num, title, accent: slate, height: auto, body) = block(
  width: 100%,
  height: height,
  fill: white,
  stroke: (left: 2.5pt + accent, rest: 0.5pt + line-clr),
  radius: 4pt,
  inset: (x: 8pt, y: 5.5pt),
  breakable: false,
)[
  #grid(
    columns: (auto, 1fr),
    column-gutter: 6.5pt,
    align: (top, top),
    box(
      width: 15.5pt,
      height: 15.5pt,
      radius: 8pt,
      fill: accent,
      align(center + horizon, text(size: 8pt, weight: "bold", fill: white, [#num])),
    ),
    [
      #text(size: 9.3pt, weight: "bold", fill: navy, title)
      #v(1.8pt)
      #body
    ],
  )
]

#let code-strip(body) = block(
  width: 100%,
  fill: code-bg,
  radius: 3.5pt,
  inset: (x: 6.5pt, y: 4.5pt),
  {
    set smartquote(enabled: false)
    set text(font: "DejaVu Sans Mono", size: 6.5pt, fill: code-ink)
    body
  },
)

#let mini-pill(title, body, accent: slate, bg: frost2, height: 50pt) = block(
  width: 100%,
  height: height,
  fill: bg,
  stroke: 0.5pt + line-clr,
  radius: 4pt,
  inset: (x: 7pt, y: 5pt),
  breakable: false,
)[
  #text(size: 8.2pt, weight: "bold", fill: accent, title)
  #v(1.5pt)
  #text(size: 7.8pt, fill: ink, body)
]

// ============================================================================
// PAGE 1 — DEVELOPER (CHAMBER OWNER) JOURNEY
// ============================================================================

#block(
  width: 100%,
  fill: navy,
  radius: 6pt,
  inset: (x: 12pt, y: 9.5pt),
)[
  #grid(
    columns: (auto, 1fr, auto),
    column-gutter: 10pt,
    align: (horizon, horizon, right + horizon),
    cryo-mark(28pt),
    [
      #text(size: 15.5pt, weight: "bold", fill: white)[Cryochamber — User Journeys]
      #v(1.5pt)
      #text(size: 8.6pt, fill: ice)[Persistent autonomous chambers for developers · private voice & feedback for invited guests]
    ],
    box(
      fill: slate,
      stroke: 0.6pt + sky,
      radius: 10pt,
      inset: (x: 8pt, y: 3.5pt),
      text(size: 7.8pt, weight: "bold", fill: white)[PROFILE 1 · DEVELOPER],
    ),
  )
]

#v(5.5pt)

// Persona Card — Developer
#block(
  width: 100%,
  fill: frost,
  stroke: 0.6pt + ice,
  radius: 5pt,
  inset: (x: 10pt, y: 7pt),
)[
  #grid(
    columns: (1.08fr, 1.17fr),
    column-gutter: 12pt,
    [
      #text(size: 7.4pt, weight: "bold", fill: slate, tracking: 0.6pt)[USER PROFILE · CHAMBER OWNER]
      #v(1pt)
      #text(size: 11pt, weight: "bold", fill: navy)[Dr. Lin Chen — Research Software Developer]
      #v(2pt)
      Maintains an open-source computational physics repository (#mono("rydberg-sim")) with multi-hour cluster benchmarks, recurring regression checks, and frequent questions from collaborators.
    ],
    [
      #text(size: 7.4pt, weight: "bold", fill: slate, tracking: 0.6pt)[PRIMARY GOALS & ENVIRONMENT]
      #v(2pt)
      - Run an autonomous coding agent across scheduled wakes with zero idle token burn.
      - Discuss results by voice on the go; receive urgent rings when jobs diverge.
      - Share read-only project access safely and triage guest ideas into TODOs.
      #v(1.5pt)
      #chip("Linux · macOS") #h(2pt) #chip("pi · claude · codex") #h(2pt) #chip("PWA · Mac · Android")
    ],
  )
]

#v(6pt)
#text(size: 8.2pt, weight: "bold", fill: slate, tracking: 0.7pt)[END-TO-END DEVELOPER PATH — FROM FRESH HOST TO AUTONOMOUS CHAMBER & TRIAGE]
#v(3pt)

// Step 1
#step-card(1, [Install & Run Guided Setup (2 minutes)], accent: navy)[
  Install prebuilt binaries (no Rust or Node.js required; the web Agent Console is embedded inside #mono("cryohub")) and launch the interactive setup wizard:
  #v(2.5pt)
  #code-strip[
    curl -q --proto '=https' --proto-redir '=https' --tlsv1.2 -LsSf https://giggleliu.github.io/cryochamber/install.sh | sh \
    cryohub setup
  ]
  #v(2.5pt)
  #mono("cryohub setup") selects your default worker CLI (#mono("pi"), #mono("claude"), #mono("codex"), #mono("opencode"), #mono("kimi"), or #mono("agy")), optionally saves a #mono("0600") voice config (#mono("cryohub-voice.toml")), installs a reboot-persistent #mono("launchd")/#mono("systemd") user service with bearer auth on #mono("127.0.0.1:8765"), optionally configures *Tailscale Serve* HTTPS, and prints a pairing QR code + owner token.
]

#v(4.5pt)

// Step 2
#step-card(2, [Create a Chamber from Git & Write `plan.md`], accent: slate)[
  Sign in via browser PWA or the native macOS/Android app (zero accounts or passwords — your owner token is your identity):
  - Tap #ui-btn("+") in the Projects top bar → paste #mono("git@github.com:lab/rydberg-sim.git") (auto-fills chamber name & attaches the cloned repo to #mono("project_dirs")) → pick your worker agent → tap *Create and start* (or run #mono("cryo init && cryo start") locally).
  - Open #ui-btn("⋯") *Chamber controls → Workspace → Plan → Edit plan* and write the recurring mission in plain Markdown (e.g., check cluster logs every 2 h, post metric summaries via #mono("cryo-agent send"), update #mono("NOTES.md"), ring on divergence). No restart needed — the agent reads #mono("plan.md") on every wake.
]

#v(4.5pt)

// Step 3 — Two-Agent Split
#step-card(3, [Collaborate via Two-Agent Voice-First Rooms & Outbound Calls], accent: slate)[
  Cryochamber splits live conversation from background engineering so voice stays fast and shell execution stays safe:
  #v(2.5pt)
  #grid(
    columns: (1fr, auto, 1fr),
    column-gutter: 6pt,
    align: (top, horizon, top),
    block(width: 100%, height: 73pt, fill: frost2, stroke: 0.5pt + line-clr, radius: 3.5pt, inset: 5.5pt)[
      #text(size: 8.1pt, weight: "bold", fill: navy)[Live Voice Front Desk (24/7)]
      #v(1.5pt)
      Tap *Call* while walking. Inspects #mono("plan.md"), #mono("NOTES.md"), TODOs, Git snapshot, and source files read-only; displays *Visual Cards*; records reminders via #mono("add_todo") and queues engineering tasks via #mono("delegate_to_agent").
    ],
    text(size: 11pt, weight: "bold", fill: sky)[⇄],
    block(width: 100%, height: 73pt, fill: frost2, stroke: 0.5pt + line-clr, radius: 3.5pt, inset: 5.5pt)[
      #text(size: 8.1pt, weight: "bold", fill: navy)[Background Chamber Agent (Engineer)]
      #v(1.5pt)
      Wakes on inbox tasks or due TODOs, edits code, runs builds/cluster jobs, and posts results to the room stream. If blocked, rings the owner's phone/Mac directly via #mono("cryo-agent call") (with missed-call fallback & *Call back* / *Dismiss*).
    ],
  )
  #v(2pt)
  Every finished Owner or Collaborator call posts a shared *Call Summary* (explicitly listing new TODOs) into the room stream so both human and agent stay in sync.
]

#v(4.5pt)

// Steps 4 & 5 side-by-side
#grid(
  columns: (1fr, 1fr),
  column-gutter: 6pt,
  step-card(4, [Share One Room Safely], accent: sky, height: 84pt)[
    Tap *Invite* in the chamber header → label #mono("prof-patel") → choose *Discuss* (read-only) → *Copy invite link* (or show QR code).
    #v(2pt)
    Server-side default-deny keeps other chambers hidden (#mono("404")), blocks owner controls (#mono("403")), and lets you revoke access instantly in *People with access*.
  ],
  step-card(5, [Triage Visitor Feedback → TODOs], accent: mint, height: 84pt)[
    Open #ui-btn("⋯") *→ Workspace → Feedback* (#mono("Plan · Notes · Todos · Feedback · Log")).
    #v(2pt)
    Every guest note (tagged #chip("voice", bg: frost, fg: slate, bd: ice) or #chip("text", bg: frost, fg: slate, bd: ice)) awaits review. Click *Promote to TODO (+1h)* to schedule work without waking the agent immediately, or click *Dismiss*.
  ],
)

#v(6pt)

// Bottom Guarantee Strip
#grid(
  columns: (1fr, 1fr, 1fr),
  column-gutter: 6pt,
  mini-pill(
    [Plain Local Files — Zero Lock-In],
    [Each chamber is a normal directory: #mono("cryo.toml"), #mono("plan.md"), #mono("NOTES.md"), #mono("messages/"), #mono("todo.json"), and #mono(".cryo/feedback.json").],
    accent: navy,
    height: 61pt,
  ),
  mini-pill(
    [Four Reliability Invariants],
    [Every wake posts a visible update; every inbox message gets a reply; crashed TODOs retry with backoff; claimed work never loops.],
    accent: slate,
    height: 61pt,
  ),
  mini-pill(
    [Cross-Device & Localized UI],
    [Browser PWA + Apple Silicon macOS app (menu bar + ringing) + Android arm64 APK, with switchable English & Chinese UI.],
    accent: mint,
    bg: mint-bg,
    height: 61pt,
  ),
)

// ============================================================================
// PAGE 2 — GUEST (DISCUSS-LINK VISITOR) JOURNEY
// ============================================================================
#pagebreak()

#block(
  width: 100%,
  fill: slate,
  radius: 6pt,
  inset: (x: 12pt, y: 9pt),
)[
  #grid(
    columns: (auto, 1fr, auto),
    column-gutter: 10pt,
    align: (horizon, horizon, right + horizon),
    cryo-mark(26pt),
    [
      #text(size: 14.5pt, weight: "bold", fill: white)[Guest Journey — Explore Privately & Give Feedback]
      #v(1.5pt)
      #text(size: 8.3pt, fill: frost)[Zero-install Discuss link · ephemeral voice Q&A · private owner feedback without waking the agent]
    ],
    box(
      fill: mint,
      stroke: 0.6pt + mint-bd,
      radius: 10pt,
      inset: (x: 8pt, y: 3.5pt),
      text(size: 7.8pt, weight: "bold", fill: white)[PROFILE 2 · GUEST],
    ),
  )
]

#v(4.5pt)

// Persona Card — Guest
#block(
  width: 100%,
  fill: mint-bg,
  stroke: 0.6pt + mint-bd,
  radius: 5pt,
  inset: (x: 10pt, y: 6pt),
)[
  #grid(
    columns: (1.25fr, 1fr),
    column-gutter: 12pt,
    [
      #text(size: 7.4pt, weight: "bold", fill: mint, tracking: 0.6pt)[USER PROFILE · DISCUSS-LINK VISITOR]
      #v(1pt)
      #text(size: 10.8pt, weight: "bold", fill: navy)[Prof. Maya Patel — External Collaborator / Reviewer]
      #v(1.5pt)
      Received a single-chamber *Discuss* link for #mono("rydberg-sim"). Wants to inspect the solver, check benchmark figures, and suggest a calibration export — without installing tools or risking any repo changes.
    ],
    [
      #text(size: 7.4pt, weight: "bold", fill: mint, tracking: 0.6pt)[EXPERIENCE & PRIVACY PROMISE]
      #v(1.5pt)
      - Opens directly in any phone or desktop browser — *zero account or install*.
      - Voice calls stay *private & ephemeral* (no transcript or room summary).
      - Feedback reaches the owner via voice or text with zero agent spend.
      #v(1.5pt)
      #chip("Discuss Link", bg: white, fg: mint, bd: mint-bd) #h(2pt) #chip("Private Voice", bg: white, fg: navy, bd: line-clr) #h(2pt) #chip("Text Feedback", bg: white, fg: navy, bd: line-clr)
    ],
  )
]

#v(5pt)
#text(size: 8.2pt, weight: "bold", fill: slate, tracking: 0.7pt)[END-TO-END GUEST PATH — EXPLORE FREELY & DELIVER ACTIONABLE FEEDBACK]
#v(2.5pt)

// Step 1
#step-card(1, [Open the Discuss Link — Zero-Friction Read-Only Entry], accent: slate)[
  Clicking the #mono("#invite=...") URL (or scanning the QR code) signs Prof. Patel directly into #mono("rydberg-sim"). She reads the shared room stream, Owner/Collaborator Call Summaries, uploaded plots/attachments, and #mono("articles/") or #mono(".knowledge/") artifacts. The coding-agent composer and #ui-btn("⋯") *Chamber controls* stay hidden; tapping #ui-btn("+") explains how to launch her own Cryohub.
]

#v(3.5pt)

// Step 2
#step-card(2, [Ask Anything in a Private, Ephemeral Voice Call], accent: navy)[
  Tapping *Call* in the bottom Discuss dock starts a live 1-on-1 voice session with the project's voice assistant:
  - *Verified Privacy Notice:* Once the hub confirms #mono("recorded: false"), the call screen displays _"Private call — not saved to the room. Share feedback anytime for the owner."_#h(2.5pt)When the call ends, *nothing* is written to #mono("calls/") or #mono("messages/outbox/").
  - *Deep Technical Answers:* The assistant searches and reads non-ignored files in attached #mono("project_dirs") (honoring nested #mono(".gitignore") & secret filters), pushes exact excerpts as on-screen *Visual Cards*, and runs live web search — while server gates block #mono("plan.md"), #mono("NOTES.md"), TODOs, logs, code edits, and #mono("delegate_to_agent").
]

#v(3.5pt)

// Step 3 — Dual Feedback Paths
#step-card(3, [Provide Feedback — Voice or Text (Never Wakes the Coding Agent)], accent: mint)[
  Whenever Prof. Patel spots a bug, missing figure, or research suggestion, she picks whichever channel fits:
  #v(2pt)
  #grid(
    columns: (1fr, 1fr),
    column-gutter: 7pt,
    block(width: 100%, height: 73pt, fill: frost2, stroke: 0.5pt + ice, radius: 4pt, inset: 5.5pt)[
      #text(size: 8.1pt, weight: "bold", fill: navy)[Path A · Spoken Feedback During Voice Call]
      #v(1.5pt)
      _"Please tell Lin to expose temperature scaling in the CSV export and add a calibration plot."_
      #v(1.5pt)
      The voice assistant calls #mono("submit_feedback"), re-checks live token validity under lock, writes #mono(".cryo/feedback.json"), and shows a *Feedback (fb-...)* visual card.
    ],
    block(width: 100%, height: 73pt, fill: frost2, stroke: 0.5pt + ice, radius: 4pt, inset: 5.5pt)[
      #text(size: 8.1pt, weight: "bold", fill: navy)[Path B · Lightweight Text Box (No Mic Needed)]
      #v(1.5pt)
      In the bottom Discuss dock, Prof. Patel types into _"Leave feedback for the owner…"_#h(2pt)and taps *Send feedback* (works even if voice is unconfigured).
      #v(1.5pt)
      Posts to #mono("POST /api/chambers/{id}/feedback") with CSRF checks, rate limiting, and server-derived author (#mono("prof-patel")).
    ],
  )
  #v(2pt)
  *Strict isolation guarantee:* Both paths write exclusively to #mono(".cryo/feedback.json") — outside root #mono("watch_dirs"), never touching #mono("messages/inbox/") or #mono("todo.json"), so guest input *never* triggers unintended coding-agent runs or LLM billing.
]

#v(3.5pt)

// Step 4 — Handoff loop
#step-card(4, [Private Owner Review & Optional Promotion to Scheduled Work], accent: sky)[
  Prof. Patel's note appears exclusively in Dr. Chen's *Workspace → Feedback* tab (hidden from other guests and invisible to the coding agent). Dr. Chen inspects the author, source (#mono("voice")/#mono("text")), and timestamp, then clicks *Promote to TODO (+1h)* — scheduling #mono("[Feedback fb-... from prof-patel] ...") for the next daemon run — or *Dismiss*.
]

#v(5pt)
#text(size: 8.2pt, weight: "bold", fill: slate, tracking: 0.7pt)[ACCESS & PRIVACY BOUNDARY SUMMARY (SERVER-ENFORCED DEFAULT-DENY)]
#v(2pt)

#set table(
  stroke: (x, y) => if y == 0 { (bottom: 1pt + navy) } else { (bottom: 0.4pt + line-clr) },
  inset: (x: 5.5pt, y: 3.1pt),
  align: (left, center, center, center),
)

#table(
  columns: (2.35fr, 0.95fr, 1.05fr, 1.15fr),
  fill: (_, y) => if y == 0 { frost } else if calc.odd(y) { white } else { frost2 },
  table.header(
    [*Capability / Surface*],
    [*Owner*],
    [*Collaborator*],
    [*Guest (Discuss)*],
  ),
  [Read room stream, attachments & artifacts], [Yes], [Yes], [Yes],
  [Read-only source code search & Visual Cards], [Yes], [Yes], [Yes],
  [Voice call recording (transcript + room summary)], [Recorded], [Recorded], [*Private (ephemeral)*],
  [Trigger coding agent (#mono("/send"), #mono("delegate_to_agent"))], [Yes], [Yes], [Blocked (#mono("403"))],
  [Private feedback (#mono("submit_feedback") & dock box)], [N/A (TODOs)], [N/A (chat)], [*Voice + Text dock*],
  [Private docs (#mono("plan.md"), #mono("NOTES.md")), TODOs & triage], [Owner-only], [Blocked (#mono("403"))], [Blocked (#mono("403"))],
)

#v(5pt)

// Bottom Guardrails Strip
#grid(
  columns: (1fr, 1fr, 1fr),
  column-gutter: 6pt,
  mini-pill(
    [Zero Leak & Instant Revoke],
    [Out-of-scope chambers return #mono("404"). Revoking an invite closes SSE streams and refuses in-flight voice commits.],
    accent: navy,
    height: 55pt,
  ),
  mini-pill(
    [Bounded Cost & Rate Limits],
    [Calls honor #mono("max_visitor_call_secs") (default 15 min); feedback writes share per-invite rate limits and 2,000-char caps.],
    accent: amber,
    bg: amber-bg,
    height: 55pt,
  ),
  mini-pill(
    [Reset & Clean Safe],
    [#mono(".cryo/feedback.json") uses unique opaque IDs across generations, archives on reset, and cleans cleanly.],
    accent: mint,
    bg: mint-bg,
    height: 55pt,
  ),
)
