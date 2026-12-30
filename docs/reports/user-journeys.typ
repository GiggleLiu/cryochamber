// Cryochamber user journeys (developer and guest)
// Single-page editorial guide in Typst (zero external packages).
// Compile: typst compile docs/reports/user-journeys.typ docs/reports/user-journeys.pdf

#let navy     = rgb("#17263c")
#let slate    = rgb("#28527a")
#let frost    = rgb("#f3f7fb")
#let ink      = rgb("#1e2631")
#let muted    = rgb("#596775")
#let rule-clr = rgb("#cfdbe6")
#let code-ink = rgb("#1b3654")

#let serif = ("Libertinus Serif", "New Computer Modern")
#let sans  = ("Avenir Next", "Helvetica Neue", "Libertinus Serif")
#let mono  = "DejaVu Sans Mono"

#set document(
  title: "Cryochamber user journeys",
  author: "Cryochamber",
)

#set smartquote(enabled: false)

#set page(
  paper: "a4",
  margin: (top: 18mm, bottom: 18mm, left: 24mm, right: 24mm),
  footer-descent: 6mm,
  footer: context {
    set text(font: sans, size: 7.8pt, fill: muted)
    line(length: 100%, stroke: 0.4pt + rule-clr)
    v(3pt)
    grid(
      columns: (1fr, auto),
      [Cryochamber · #link("https://giggleliu.github.io/cryochamber/")[giggleliu.github.io/cryochamber]],
      [#counter(page).display()],
    )
  },
)

#set text(
  font: serif,
  size: 9.9pt,
  fill: ink,
  lang: "en",
)
#set par(
  justify: true,
  leading: 0.58em,
  spacing: 0.68em,
)

#show link: set text(fill: slate)
#show raw: set text(font: mono, size: 8.3pt, fill: code-ink, hyphenate: false, ligatures: false)
#show raw.where(block: false): box

#show heading: set text(font: sans, weight: "bold", fill: navy)
#show heading.where(level: 1): it => block(
  sticky: true,
  above: 1.18em,
  below: 0.45em,
  text(size: 11.5pt, it.body),
)

#let lead(title) = text(font: sans, size: 9.1pt, weight: "bold", fill: navy, title + [.])

// Cryochamber eclipse-with-ring-gap mark (mirrors docs/public/mark.svg)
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

// ============================================================================
// HEADER
// ============================================================================

#block(breakable: false, below: 0.8em)[
  #set par(justify: false, leading: 0.35em)
  #grid(
    columns: (auto, 1fr),
    column-gutter: 9pt,
    align: (horizon, horizon),
    cryo-mark(22pt),
    [
      #text(font: sans, size: 15.8pt, weight: "bold", fill: navy)[Cryochamber user journeys]
      #v(2pt)
      #text(font: sans, size: 8.6pt, fill: muted)[Autonomous coding agents for developers and private voice Q&A for invited guests]
    ],
  )
  #v(5.5pt)
  #line(length: 100%, stroke: 0.6pt + navy)
]

Long simulations and recurring code checks rarely fit inside a single chat session. Cryochamber lets a coding agent sleep at zero cost between scheduled runs while giving you a live web and voice room to check progress from your computer or phone, receive a phone ring when a job needs a decision, and share read-only access with collaborators.

// ============================================================================
// 1. DEVELOPER JOURNEY
// ============================================================================

= 1. Developer journey

Dr. Lin Chen maintains `rydberg-sim`, an open-source physics codebase with multi-hour cluster benchmarks and recurring regression checks.

#lead[One-time setup] On her Linux or macOS machine, Dr. Chen runs Cryochamber's guided setup. Because her jobs run unattended over days, she selects a coding agent whose authentication stays valid without interactive re-login, such as `pi`, `agy`, or `codex`. She enables voice and private remote access, then scans a QR code to sign in on her phone and laptop with no account or password to manage.

#lead[Starting a project] Dr. Chen pastes her repository URL to attach `rydberg-sim` and describes the recurring job in plain chat: check cluster logs every two hours, post metric summaries to the project feed, and call her if a benchmark diverges.

#lead[Voice check-ins and urgent calls] While walking between meetings, Dr. Chen calls the project from her phone. A read-only voice assistant answers immediately without interrupting any running build, checks recent results and source files, puts relevant code or plots on screen, and queues follow-up tasks; hanging up posts a brief call summary and the new tasks to the feed. Between calls, the coding agent wakes on schedule or on new messages to edit code and run jobs. When a parameter choice blocks a long run, it rings her phone or Mac directly, and if a run crashes, Cryochamber retries and posts a notice so failures never go silent.

#lead[Sharing one project safely] Before a review meeting, Dr. Chen sends an outside colleague a read-only invite link scoped to `rydberg-sim` alone, which she can revoke anytime. Her other projects remain invisible, and guest suggestions wait in a private feedback list rather than waking the coding agent, so she decides what becomes a scheduled task.

// ============================================================================
// 2. GUEST JOURNEY
// ============================================================================

= 2. Guest journey

Prof. Maya Patel receives Dr. Chen's invite link to review the solver and recent benchmark plots.

#lead[Instant browser access] Opening the link or QR code brings Prof. Patel straight into `rydberg-sim` in any phone or desktop browser with no account or local installation. She can read the project feed, Dr. Chen's call summaries, plots, and reports, while coding controls and other projects stay hidden.

#lead[Private voice Q&A] To check how the solver handles boundary conditions, Prof. Patel starts a voice call. Unlike Dr. Chen's calls, guest calls stay private to that invite link and never post transcripts or summaries to the shared feed, so she can ask exploratory questions without cluttering the project. The assistant searches the codebase, displays relevant code or plots on screen, and checks references on the web, while private instructions, task lists, logs, and file edits remain off-limits and call length is capped so shared links cannot run up a bill.

#lead[Leaving feedback] Spotting a missing calibration plot, Prof. Patel either asks the voice assistant to pass a note to Dr. Chen or types it into the feedback box without using a microphone. Her note spends no coding-agent compute and waits privately for Dr. Chen to review.

// ============================================================================
// 3. VOICE AGENT COMPARISON
// ============================================================================

= 3. Choosing a voice agent

Cryochamber ships with Doubao Realtime built in and uses a pluggable voice layer that also fits Google's Gemini Live API, letting hosts pick based on network reach, language mix, and call cost.

#v(1.5pt)
#{
  set text(size: 8.5pt)
  set par(justify: false, leading: 0.44em)
  table(
    columns: (1.05fr, 1.35fr, 1.55fr, 1.25fr),
    align: (left + top, left + top, left + top, left + top),
    inset: (x: 5.5pt, y: 4.5pt),
    stroke: (_, y) => if y == 0 {
      (top: 0.8pt + navy, bottom: 0.6pt + navy)
    } else if y == 2 {
      (bottom: 0.8pt + navy)
    } else {
      (bottom: 0.35pt + rule-clr)
    },
    fill: (_, y) => if y == 0 { frost } else { none },
    table.header(
      repeat: true,
      ..([Service & fit], [Model], [Bilingual EN + ZH voices], [Typical call cost]).map(
        h => text(font: sans, size: 8.1pt, weight: "bold", fill: navy, h)
      ),
    ),
    [*Doubao Realtime*\ #text(size: 7.7pt, fill: muted)[Built in today; direct low latency in mainland China]],
    [Doubao-Seed-Realtime],
    [*Vivi* (default female) and *Yunzhou* (male) switch naturally between Mandarin and English technical terms.],
    [About ¥0.3 to ¥0.8 / min\ #text(size: 7.7pt, fill: muted)[¥80 in, ¥300 out per 1M audio tokens]],
    [*Gemini Live API*\ #text(size: 7.7pt, fill: muted)[Global alternative; direct overseas access]],
    [Gemini 2.5 Flash Native Audio or Gemini Live 1],
    [*Aoede*, *Kore*, and *Puck* HD voices handle native English and Mandarin in one stream.],
    [About \$0.015 to \$0.04 / min\ #text(size: 7.7pt, fill: muted)[\$3 in, \$12 out per 1M audio tokens]],
  )
}
