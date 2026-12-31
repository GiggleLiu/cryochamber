//! 2-tier read-only project context engine for voice sessions.
//!
//! - **Tier 1 (Hot Brief):** compact snapshot of `plan.md`, `NOTES.md`, recent
//!   room history, and top-level docs/tree for each attached `project_dir`,
//!   loaded into the realtime model's system instructions at call connect so
//!   ~80% of technical questions answer with zero tool-call delay.
//! - **Tier 2 (Fast Local Tools):** sub-50ms `.gitignore`-aware file listing,
//!   substring search, and bounded file reads across `project_dirs`, guarded
//!   by canonical path containment and a hard secret-file blocklist.

use std::collections::HashSet;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{bail, Context, Result};
use ignore::gitignore::GitignoreBuilder;
use ignore::WalkBuilder;

const MAX_HOT_BRIEF_CHARS: usize = 16_000;
const MAX_TREE_ENTRIES: usize = 120;
const MAX_LIST_ENTRIES: usize = 120;
const MAX_SEARCH_HITS: usize = 30;
const MAX_SEARCH_FILE_BYTES: u64 = 512 * 1024;
const MAX_READ_LINES: usize = 200;
const MAX_READ_CHARS: usize = 8_000;
const MAX_PDF_BYTES: u64 = 10 * 1024 * 1024;
const MAX_PDF_STDOUT_BYTES: usize = 256 * 1024;
const PDF_EXTRACT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

/// Directory names never entered during traversal or direct reads.
const BLOCKED_DIRS: &[&str] = &[".git", ".cryo", ".ssh", ".aws", ".gnupg"];

/// Heavy build/dependency dirs skipped during tree/search walks (still readable
/// if a user explicitly names a file unless blocked by secret rules).
const SKIP_WALK_DIRS: &[&str] = &[
    "node_modules",
    "target",
    ".venv",
    "venv",
    "__pycache__",
    ".next",
    "dist",
    "build",
];

/// Exact filenames that must never be exposed to a voice caller.
const BLOCKED_EXACT_NAMES: &[&str] = &[
    "cryo.toml",
    "cryohub.toml",
    "cryohub-tokens.json",
    "cryohub-voice.toml",
    "cryohub-push.json",
    "cryohub.db",
    "cryohub.db-wal",
    "cryohub.db-shm",
    "hub.sock",
    "zuliprc",
    ".env",
    ".npmrc",
    ".pypirc",
    ".netrc",
    "id_rsa",
    "id_dsa",
    "id_ecdsa",
    "id_ed25519",
    "credentials.json",
    "keystore.properties",
];

/// Canonicalized host hub configuration directory (`~/.config/cryo`), excluded
/// unconditionally from voice project reads even if an attached `project_dir`
/// contains `$HOME` or `~/.config`.
fn is_inside_hub_config_dir(resolved: &Path) -> bool {
    let hub_dir = crate::hub::paths::hub_config_dir();
    let canonical_hub = hub_dir.canonicalize().unwrap_or(hub_dir);
    resolved.starts_with(&canonical_hub)
}

/// File extensions that commonly carry private keys or keystores.
const BLOCKED_EXTENSIONS: &[&str] = &["pem", "key", "p12", "pfx", "jks", "keystore", "kdbx"];

#[derive(Debug, Clone)]
pub struct ProjectRoot {
    /// Display label used to disambiguate when multiple `project_dirs` exist.
    pub label: String,
    /// Canonicalized absolute path on disk.
    pub root: PathBuf,
}

/// Top-level chamber runtime/private paths that non-owner guests must never
/// read through attached `project_dirs` even if a `project_dir` overlaps the
/// chamber directory itself.
const PRIVATE_CHAMBER_TOP_LEVEL: &[&str] = &[
    "agents.md",
    "agent.log",
    "plan.md",
    "notes.md",
    "todo.json",
    "timer.json",
    "cryo.log",
    "cryo-agent.log",
    "cryohub.db",
    "cryohub.db-wal",
    "cryohub.db-shm",
    "messages",
    "calls",
    "history",
    ".cryo",
    ".cryo-v1-backup",
];

/// Additional chamber-local artifact trees (chat attachments, shared articles,
/// and `.knowledge/`) that Collaborators may read via HTTP `/file`, but
/// Discuss-only Visitors must never read, search, or list through attached
/// `project_dirs` when a `project_dir` overlaps the chamber directory.
const VISITOR_EXCLUDED_CHAMBER_TOP_LEVEL: &[&str] =
    &["attachments", "articles", "reports", ".knowledge"];

#[derive(Debug, Clone, Copy)]
struct ChamberFileGuard<'a> {
    chamber_root: &'a Path,
    block_private_docs: bool,
    block_chamber_artifacts: bool,
}

#[derive(Debug, Clone)]
pub struct ProjectContext {
    pub chamber_dir: PathBuf,
    pub canonical_chamber_dir: PathBuf,
    pub chamber_name: String,
    pub roots: Vec<ProjectRoot>,
    pub include_private_chamber_docs: bool,
    pub include_chamber_artifacts: bool,
}

#[derive(Debug, Clone)]
pub struct SearchHit {
    pub display_path: String,
    pub line_number: usize,
    pub line_text: String,
}

#[derive(Debug, Clone)]
pub struct FileSlice {
    pub display_path: String,
    pub start_line: usize,
    pub end_line: usize,
    pub total_lines: usize,
    pub content: String,
    pub truncated: bool,
}

impl ProjectContext {
    pub fn load(chamber_dir: PathBuf, chamber_name: String) -> Self {
        let cfg = crate::config::load_config(&crate::config::config_path(&chamber_dir))
            .ok()
            .flatten()
            .unwrap_or_default();
        Self::with_project_dirs(chamber_dir, chamber_name, cfg.project_dirs)
    }

    pub fn with_project_dirs(
        chamber_dir: PathBuf,
        chamber_name: String,
        project_dirs: Vec<PathBuf>,
    ) -> Self {
        let mut roots = Vec::new();
        let mut seen_paths = HashSet::new();
        let mut used_labels = HashSet::new();
        for dir in project_dirs {
            if !dir.is_absolute() {
                continue;
            }
            let Ok(canonical) = dir.canonicalize() else {
                continue;
            };
            if !canonical.is_dir() || !seen_paths.insert(canonical.clone()) {
                continue;
            }
            let base = canonical
                .file_name()
                .and_then(|n| n.to_str())
                .filter(|s| !s.is_empty())
                .unwrap_or("project")
                .to_string();
            let mut label = base.clone();
            let mut idx = 2usize;
            while !used_labels.insert(label.clone()) {
                label = format!("{base}-{idx}");
                idx += 1;
            }
            roots.push(ProjectRoot {
                label,
                root: canonical,
            });
        }
        let canonical_chamber_dir = chamber_dir
            .canonicalize()
            .unwrap_or_else(|_| chamber_dir.clone());
        Self {
            chamber_dir,
            canonical_chamber_dir,
            chamber_name,
            roots,
            include_private_chamber_docs: true,
            include_chamber_artifacts: true,
        }
    }

    /// Restrict project-file tools according to caller role. Non-owners never
    /// see owner-only chamber documents (`AGENTS.md`, `plan.md`, `NOTES.md`,
    /// `todo.json`, `calls/`, `messages/`, etc.), and Discuss-only Visitors
    /// (`!can_act`) also never see chamber-local `attachments/`, `articles/`,
    /// or `.knowledge/` even if an attached `project_dir` overlaps the chamber.
    pub fn with_access(mut self, is_owner: bool, can_act: bool) -> Self {
        self.include_private_chamber_docs = is_owner;
        self.include_chamber_artifacts = is_owner || can_act;
        self
    }

    /// Convenience wrapper for owner vs collaborator file access.
    pub fn with_owner_access(self, is_owner: bool) -> Self {
        self.with_access(is_owner, true)
    }

    fn chamber_file_guard(&self) -> Option<ChamberFileGuard<'_>> {
        let block_private_docs = !self.include_private_chamber_docs;
        let block_chamber_artifacts = !self.include_chamber_artifacts;
        (block_private_docs || block_chamber_artifacts).then_some(ChamberFileGuard {
            chamber_root: self.canonical_chamber_dir.as_path(),
            block_private_docs,
            block_chamber_artifacts,
        })
    }

    /// Strict guard used when exposing chamber workspace files (`attachments/`,
    /// `reports/`, `articles/`, etc.) to Owner/Collaborator voice sessions.
    /// Always excludes internal runtime files (`AGENTS.md`, `plan.md`,
    /// `NOTES.md`, `agent.log`, `messages/`, `calls/`, `.cryo/`, `cryohub.db*`).
    fn chamber_workspace_guard(&self) -> ChamberFileGuard<'_> {
        ChamberFileGuard {
            chamber_root: self.canonical_chamber_dir.as_path(),
            block_private_docs: true,
            block_chamber_artifacts: !self.include_chamber_artifacts,
        }
    }

    fn chamber_workspace_available(&self) -> bool {
        self.include_chamber_artifacts
            && self.canonical_chamber_dir.is_dir()
            && !is_inside_hub_config_dir(&self.canonical_chamber_dir)
    }

    fn chamber_already_in_roots(&self) -> bool {
        self.roots
            .iter()
            .any(|pr| pr.root == self.canonical_chamber_dir)
    }

    /// List non-private files inside `<chamber>/` (e.g. `attachments/`,
    /// `reports/`, `articles/`) for Owner/Collaborator voice sessions,
    /// excluding any subtree already managed as an attached project root
    /// (such as `<chamber>/repo`) so `.gitignore` rules are never bypassed.
    fn list_chamber_workspace_entries(
        &self,
        start_dir: &Path,
        max_depth: usize,
        limit: usize,
        files_only: bool,
    ) -> Vec<String> {
        if !self.chamber_workspace_available() {
            return Vec::new();
        }
        let guard = self.chamber_workspace_guard();
        walk_chamber_entries(
            &self.canonical_chamber_dir,
            start_dir,
            &self.roots,
            max_depth,
            limit,
            guard,
            files_only,
        )
    }

    /// Cryohub v2 variant of [`Self::build_hot_brief`] reading live chamber
    /// status, pending TODOs, and recent room history directly from SQLite.
    ///
    /// Collaborators (`!include_private_chamber_docs && include_room_history`)
    /// receive safe worker state (working/asleep/stopped, next wake, open
    /// TODOs) plus recent room history — NEVER `AGENTS.md`, `agent.log`,
    /// `agent_cmd`, Git snapshots, or private `call_request` cards.
    /// Discuss-only Visitors (`include_room_history == false`) receive NONE of
    /// the chamber status, TODOs, or internal dev room messages.
    pub fn build_hot_brief_v2(
        &self,
        db: &crate::db::Db,
        chamber_id: &str,
        include_private_chamber_docs: bool,
        include_room_history: bool,
    ) -> String {
        let mut out = String::new();
        out.push_str(&format!("# Project Room: {}\n\n", self.chamber_name));

        if include_private_chamber_docs {
            if let Ok(Some(chamber)) = db.get_chamber(chamber_id) {
                let latest = db.latest_session(chamber_id).ok().flatten();
                let todos = db.list_todos(chamber_id).unwrap_or_default();
                let mut status_lines = vec![format!(
                    "- State: {} (agent_cmd: {})",
                    chamber.status.as_str(),
                    chamber.agent_cmd
                )];
                if let Some(ref s) = latest {
                    status_lines.push(format!(
                        "- Latest session: #{} ({})",
                        s.session_num,
                        s.status.as_str()
                    ));
                    if let Some(ref sum) = s.summary {
                        if !sum.trim().is_empty() {
                            status_lines.push(format!(
                                "- Last summary: {}",
                                truncate_chars(sum.trim(), 240)
                            ));
                        }
                    }
                }
                let pending: Vec<_> = todos
                    .iter()
                    .filter(|t| {
                        matches!(
                            t.status,
                            crate::db::todos::TodoStatus::Pending
                                | crate::db::todos::TodoStatus::Claimed
                        )
                    })
                    .take(8)
                    .collect();
                if !pending.is_empty() {
                    status_lines.push("- Open TODOs:".into());
                    for t in pending {
                        let mark = if t.status == crate::db::todos::TodoStatus::Claimed {
                            "~"
                        } else {
                            " "
                        };
                        status_lines.push(format!(
                            "  - #{}: [{}] {} (at: {})",
                            t.seq_id,
                            mark,
                            truncate_chars(&t.text, 120),
                            t.due_at.as_deref().unwrap_or("unscheduled")
                        ));
                    }
                }
                out.push_str("## Live Chamber Status\n");
                out.push_str(&status_lines.join("\n"));
                out.push_str("\n\n");
            }

            let instructions = crate::hub::v2::read_instructions_file(&self.chamber_dir);
            if !instructions.trim().is_empty() {
                out.push_str("## Chamber Instructions (AGENTS.md)\n");
                out.push_str(&truncate_chars(instructions.trim(), 3_000));
                out.push_str("\n\n");
            }
        } else if include_room_history {
            if let Ok(Some(chamber)) = db.get_chamber(chamber_id) {
                let latest = db.latest_session(chamber_id).ok().flatten();
                let todos = db.list_todos(chamber_id).unwrap_or_default();
                let running = chamber.status == crate::db::chambers::ChamberStatus::Running;
                let agent_running = latest
                    .as_ref()
                    .is_some_and(|s| s.status == crate::db::sessions::SessionStatus::Running);
                let state_label = if running && agent_running {
                    "working"
                } else if running {
                    "asleep"
                } else {
                    "stopped"
                };
                let mut status_lines = vec![format!("- Worker state: {state_label}")];
                if let Some(ref s) = latest {
                    status_lines.push(format!("- Session: #{}", s.session_num));
                }
                let pending: Vec<_> = todos
                    .iter()
                    .filter(|t| {
                        matches!(
                            t.status,
                            crate::db::todos::TodoStatus::Pending
                                | crate::db::todos::TodoStatus::Claimed
                        )
                    })
                    .take(8)
                    .collect();
                if pending.is_empty() {
                    status_lines.push("- Open TODOs: none".into());
                } else {
                    status_lines.push("- Open TODOs:".into());
                    for t in pending {
                        let mark = if t.status == crate::db::todos::TodoStatus::Claimed {
                            "~"
                        } else {
                            " "
                        };
                        status_lines.push(format!(
                            "  - #{}: [{}] {} (at: {})",
                            t.seq_id,
                            mark,
                            truncate_chars(&t.text, 120),
                            t.due_at.as_deref().unwrap_or("unscheduled")
                        ));
                    }
                }
                out.push_str("## Worker Status & Open TODOs\n");
                out.push_str(&status_lines.join("\n"));
                out.push_str("\n\n");
            }
        }

        if include_room_history {
            if let Ok(msgs) = db.list_messages(chamber_id, Some(16)) {
                let mut recent_lines = Vec::new();
                for m in msgs.iter().rev() {
                    if !include_private_chamber_docs
                        && m.kind == crate::db::messages::MessageKind::CallRequest
                    {
                        continue;
                    }
                    recent_lines.push(format!(
                        "- [{}] {}: {}",
                        m.created_at,
                        m.from_name,
                        truncate_chars(m.body.trim(), 600)
                    ));
                    if recent_lines.len() >= 10 {
                        break;
                    }
                }
                recent_lines.reverse();
                if !recent_lines.is_empty() {
                    out.push_str("## Recent Room Timeline\n");
                    out.push_str(&truncate_chars(&recent_lines.join("\n"), 3_600));
                    out.push_str("\n\n");
                }
            }

            if self.chamber_workspace_available() {
                let files =
                    self.list_chamber_workspace_entries(&self.canonical_chamber_dir, 3, 25, true);
                if !files.is_empty() {
                    out.push_str("## Chamber Workspace & Chat Files\n");
                    out.push_str(
                        "Uploaded chat attachments and agent-generated files in this chamber (readable via `read_project_file`):\n",
                    );
                    for entry in files {
                        out.push_str(&format!("- chamber/{entry}\n"));
                    }
                    out.push('\n');
                }
            }
        }

        if self.roots.is_empty() {
            if include_private_chamber_docs {
                out.push_str(
                    "## Attached Project Codebases\nNone attached yet. You can still discuss the chamber instructions and room history, or search the web.\n",
                );
            } else if include_room_history {
                out.push_str(
                    "## Attached Project Codebases\nNone attached yet. You can still discuss the recent room history or search the web.\n",
                );
            } else {
                out.push_str(
                    "## Attached Project Codebases\nNone attached yet. You can still answer general questions, search the web, or record feedback for the project owner.\n",
                );
            }
        } else {
            out.push_str("## Attached Project Codebases (Read-Only)\n");
            let per_root_doc = (4_500 / self.roots.len()).max(1_000);
            for pr in &self.roots {
                out.push_str(&format!("\n### Codebase: {}\n", pr.label));
                let allow_git = include_private_chamber_docs
                    && !is_inside_hub_config_dir(&pr.root)
                    && !self.chamber_file_guard().is_some_and(|g| {
                        pr.root == g.chamber_root
                            || g.chamber_root.starts_with(&pr.root)
                            || pr.root.starts_with(g.chamber_root)
                    });
                if allow_git {
                    if let Some(git_summary) = read_git_snapshot(&pr.root) {
                        out.push_str(&format!("#### Git Snapshot\n{git_summary}\n\n"));
                    }
                }
                for doc in ["README.md", "AGENTS.md"] {
                    if let Ok(Some((_, resolved))) =
                        check_contained_file(pr, Path::new(doc), false, self.chamber_file_guard())
                    {
                        if let Some(txt) = read_trimmed_file(&resolved, per_root_doc / 2) {
                            out.push_str(&format!("#### {doc}\n{txt}\n\n"));
                        }
                    }
                }
                let tree = walk_tree_entries(
                    &pr.root,
                    &pr.root,
                    3,
                    MAX_TREE_ENTRIES / self.roots.len(),
                    self.chamber_file_guard(),
                );
                if !tree.is_empty() {
                    out.push_str("#### File Map\n");
                    for entry in tree {
                        out.push_str(&format!("- {entry}\n"));
                    }
                    out.push('\n');
                }
            }
        }

        truncate_chars(&out, MAX_HOT_BRIEF_CHARS)
    }

    /// Build the Tier 1 Hot Project Brief loaded into the realtime model's
    /// system instructions when the call connects.
    ///
    /// `include_private_chamber_docs` must only be `true` for owner sessions;
    /// guest invites never receive `plan.md` or `NOTES.md`.
    /// `include_room_history` is `true` for Owner and Collaborator sessions and
    /// `false` for Discuss-only Visitors so internal dev messages never leak.
    pub fn build_hot_brief(
        &self,
        include_private_chamber_docs: bool,
        include_room_history: bool,
    ) -> String {
        let mut out = String::new();
        out.push_str(&format!("# Project Room: {}\n\n", self.chamber_name));

        if include_private_chamber_docs {
            let live_status = self.format_live_chamber_status();
            if !live_status.is_empty() {
                out.push_str("## Live Chamber Status\n");
                out.push_str(&live_status);
                out.push_str("\n\n");
            }

            if let Some(instructions) =
                read_trimmed_file(&self.chamber_dir.join("AGENTS.md"), 3_000)
            {
                out.push_str("## Chamber Instructions (AGENTS.md)\n");
                out.push_str(&instructions);
                out.push_str("\n\n");
            } else if let Some(plan) = read_trimmed_file(&self.chamber_dir.join("plan.md"), 3_000) {
                out.push_str("## Chamber Plan (plan.md)\n");
                out.push_str(&plan);
                out.push_str("\n\n");
            }

            if let Some(notes) = read_trimmed_file(&self.chamber_dir.join("NOTES.md"), 2_500) {
                out.push_str("## Agent Notes (NOTES.md)\n");
                out.push_str(&notes);
                out.push_str("\n\n");
            }
        } else if include_room_history {
            let live_status = self.format_live_chamber_status();
            if !live_status.is_empty() {
                out.push_str("## Worker Status & Open TODOs\n");
                out.push_str(&live_status);
                out.push_str("\n\n");
            }
        }

        if include_room_history {
            let recent = self.format_recent_room(10, 3_600);
            if !recent.is_empty() {
                out.push_str("## Recent Room Timeline\n");
                out.push_str(&recent);
                out.push_str("\n\n");
            }
            if self.chamber_workspace_available() {
                let files =
                    self.list_chamber_workspace_entries(&self.canonical_chamber_dir, 3, 25, true);
                if !files.is_empty() {
                    out.push_str("## Chamber Workspace & Chat Files\n");
                    out.push_str(
                        "Uploaded chat attachments and agent-generated files in this chamber (readable via `read_project_file`):\n",
                    );
                    for entry in files {
                        out.push_str(&format!("- chamber/{entry}\n"));
                    }
                    out.push('\n');
                }
            }
        }

        if self.roots.is_empty() {
            if include_private_chamber_docs {
                out.push_str(
                    "## Attached Project Codebases\nNone attached yet. You can still discuss the chamber plan, notes, and room history, or search the web.\n",
                );
            } else if include_room_history {
                out.push_str(
                    "## Attached Project Codebases\nNone attached yet. You can still discuss the recent room history or search the web.\n",
                );
            } else {
                out.push_str(
                    "## Attached Project Codebases\nNone attached yet. You can still answer general questions, search the web, or record feedback for the project owner.\n",
                );
            }
        } else {
            out.push_str("## Attached Project Codebases (Read-Only)\n");
            let per_root_doc = (4_500 / self.roots.len()).max(1_000);
            for pr in &self.roots {
                out.push_str(&format!("\n### Codebase: {}\n", pr.label));
                let allow_git = include_private_chamber_docs
                    && !is_inside_hub_config_dir(&pr.root)
                    && !self.chamber_file_guard().is_some_and(|g| {
                        pr.root == g.chamber_root
                            || g.chamber_root.starts_with(&pr.root)
                            || pr.root.starts_with(g.chamber_root)
                    });
                if allow_git {
                    if let Some(git_summary) = read_git_snapshot(&pr.root) {
                        out.push_str(&format!("#### Git Snapshot\n{git_summary}\n\n"));
                    }
                }
                for doc in ["README.md", "AGENTS.md"] {
                    if let Ok(Some((_, resolved))) =
                        check_contained_file(pr, Path::new(doc), false, self.chamber_file_guard())
                    {
                        if let Some(text) = read_trimmed_file(&resolved, per_root_doc / 2) {
                            out.push_str(&format!("#### {doc}\n{text}\n\n"));
                        }
                    }
                }
                let tree = walk_tree_entries(
                    &pr.root,
                    &pr.root,
                    3,
                    MAX_TREE_ENTRIES / self.roots.len(),
                    self.chamber_file_guard(),
                );
                if !tree.is_empty() {
                    out.push_str("#### File Map\n");
                    for entry in tree {
                        out.push_str(&format!("- {entry}\n"));
                    }
                    out.push('\n');
                }
            }
        }

        truncate_chars(&out, MAX_HOT_BRIEF_CHARS)
    }

    /// Extract high-signal technical terms for ASR hotword boosting.
    pub fn extract_hotwords(&self, limit: usize) -> Vec<String> {
        let mut seen = HashSet::new();
        let mut words = Vec::new();
        let mut push = |raw: &str| {
            let trimmed = raw.trim();
            if trimmed.len() < 2 || trimmed.len() > 40 || words.len() >= limit {
                return;
            }
            let key = trimmed.to_ascii_lowercase();
            if seen.insert(key) {
                words.push(trimmed.to_string());
            }
        };

        push(&self.chamber_name);
        for pr in &self.roots {
            push(&pr.label);
            for entry in walk_tree_entries(&pr.root, &pr.root, 2, 40, self.chamber_file_guard()) {
                if let Some(name) = Path::new(&entry).file_name().and_then(|s| s.to_str()) {
                    push(name);
                    if let Some(stem) = Path::new(name).file_stem().and_then(|s| s.to_str()) {
                        if stem.len() >= 3 {
                            push(stem);
                        }
                    }
                }
            }
        }
        words
    }

    /// Tier 2 tool: list files under an attached project directory (and, for
    /// Owner/Collaborator sessions, non-private chamber workspace files such as
    /// `attachments/` and `reports/`).
    pub fn list_files(&self, subdir: Option<&str>, max_depth: usize) -> Result<String> {
        let has_chamber = self.chamber_workspace_available();
        if self.roots.is_empty() && !has_chamber {
            return Ok("No project directories are attached to this room.".to_string());
        }
        let depth = max_depth.clamp(1, 5);
        let mut lines = Vec::new();

        if let Some(sub) = subdir.map(str::trim).filter(|s| !s.is_empty() && *s != ".") {
            if let Ok((pr, target)) = self.resolve_dir(sub) {
                let target_rel = target
                    .strip_prefix(&pr.root)
                    .unwrap_or(Path::new(""))
                    .display()
                    .to_string();
                for rel in walk_tree_entries(
                    &pr.root,
                    &target,
                    depth,
                    MAX_LIST_ENTRIES,
                    self.chamber_file_guard(),
                ) {
                    let inside = if target_rel.is_empty() {
                        rel
                    } else {
                        format!("{target_rel}/{rel}")
                    };
                    let display = if self.roots.len() > 1 {
                        format!("{}/{inside}", pr.label)
                    } else {
                        inside
                    };
                    lines.push(display);
                }
            } else if has_chamber {
                let target = self.resolve_chamber_dir(sub)?;
                let target_rel = target
                    .strip_prefix(&self.canonical_chamber_dir)
                    .unwrap_or(Path::new(""))
                    .display()
                    .to_string();
                for rel in
                    self.list_chamber_workspace_entries(&target, depth, MAX_LIST_ENTRIES, false)
                {
                    let inside = if target_rel.is_empty() {
                        rel
                    } else {
                        format!("{target_rel}/{rel}")
                    };
                    lines.push(format!("chamber/{inside}"));
                }
            } else {
                self.resolve_dir(sub)?;
            }
        } else {
            if !self.roots.is_empty() {
                let per_root = (MAX_LIST_ENTRIES / self.roots.len()).max(20);
                for pr in &self.roots {
                    for rel in walk_tree_entries(
                        &pr.root,
                        &pr.root,
                        depth,
                        per_root,
                        self.chamber_file_guard(),
                    ) {
                        if self.roots.len() > 1 {
                            lines.push(format!("{}/{rel}", pr.label));
                        } else {
                            lines.push(rel);
                        }
                    }
                }
            }
            if has_chamber && !self.chamber_already_in_roots() {
                let remaining = MAX_LIST_ENTRIES.saturating_sub(lines.len()).min(40);
                if remaining > 0 {
                    for rel in self.list_chamber_workspace_entries(
                        &self.canonical_chamber_dir,
                        depth,
                        remaining,
                        false,
                    ) {
                        lines.push(format!("chamber/{rel}"));
                    }
                }
            }
        }

        if lines.is_empty() {
            Ok("Directory is empty or has no visible non-ignored files.".to_string())
        } else {
            Ok(lines.join("\n"))
        }
    }

    /// Tier 2 tool: fast case-insensitive substring search across project dirs
    /// (and, for Owner/Collaborator sessions, non-private chamber workspace
    /// text files such as `attachments/` and `reports/`).
    pub fn search_files(&self, query: &str, path_filter: Option<&str>) -> Result<Vec<SearchHit>> {
        let needle = query.trim();
        if needle.is_empty() {
            bail!("search query is empty");
        }
        let has_chamber = self.chamber_workspace_available();
        if self.roots.is_empty() && !has_chamber {
            return Ok(Vec::new());
        }
        let needle_lower = needle.to_ascii_lowercase();
        let filter_lower = path_filter
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.to_ascii_lowercase());

        let mut hits = Vec::new();
        for pr in &self.roots {
            let walker = make_walker(&pr.root, None);
            for entry in walker.flatten() {
                if hits.len() >= MAX_SEARCH_HITS {
                    return Ok(hits);
                }
                if entry.depth() == 0 {
                    continue;
                }
                let path = entry.path();
                let Ok(rel) = path.strip_prefix(&pr.root) else {
                    continue;
                };
                // Always validate canonical containment, secret policy,
                // private-chamber policy, and .gitignore before reading.
                let Ok(Some((display_path, resolved))) =
                    check_contained_file(pr, rel, self.roots.len() > 1, self.chamber_file_guard())
                else {
                    continue;
                };
                search_single_file(
                    &display_path,
                    &resolved,
                    &needle_lower,
                    filter_lower.as_deref(),
                    &mut hits,
                );
            }
        }
        if has_chamber && !self.chamber_already_in_roots() && hits.len() < MAX_SEARCH_HITS {
            let guard = self.chamber_workspace_guard();
            for rel_str in
                self.list_chamber_workspace_entries(&self.canonical_chamber_dir, 5, 200, true)
            {
                if hits.len() >= MAX_SEARCH_HITS {
                    break;
                }
                let Ok(Some((display_path, resolved))) = check_contained_chamber_file(
                    &self.canonical_chamber_dir,
                    Path::new(&rel_str),
                    &self.roots,
                    guard,
                ) else {
                    continue;
                };
                search_single_file(
                    &display_path,
                    &resolved,
                    &needle_lower,
                    filter_lower.as_deref(),
                    &mut hits,
                );
            }
        }
        Ok(hits)
    }

    /// Tier 2 tool: read a bounded slice of a project or chamber file safely.
    pub fn read_file(
        &self,
        req_path: &str,
        start_line: Option<usize>,
        end_line: Option<usize>,
    ) -> Result<FileSlice> {
        let (display_path, resolved) = self.resolve_readable_file(req_path)?;
        let meta = std::fs::metadata(&resolved)
            .with_context(|| format!("reading metadata for {display_path}"))?;
        if !meta.is_file() {
            bail!("{display_path} is not a regular file");
        }
        let ext_lower = resolved
            .extension()
            .and_then(|e| e.to_str())
            .map(str::to_ascii_lowercase)
            .unwrap_or_default();
        if ext_lower == "pdf" {
            if meta.len() > MAX_PDF_BYTES {
                bail!(
                    "{display_path} is larger than {} MiB; cannot extract PDF text in a live call",
                    MAX_PDF_BYTES / (1024 * 1024)
                );
            }
            if let Some(pdf_text) = extract_pdf_text(&resolved) {
                return Ok(slice_text_lines(
                    display_path,
                    &pdf_text,
                    start_line,
                    end_line,
                ));
            }
            if let Some(alt) = self.find_readable_source_for_pdf(&resolved) {
                bail!(
                    "{display_path} is a PDF file (pdftotext is not available on this host); a readable source file is available at '{alt}' — call read_project_file on '{alt}' instead."
                );
            }
            bail!(
                "{display_path} is a PDF binary and pdftotext is not installed on this host to extract its text directly"
            );
        }
        if matches!(
            ext_lower.as_str(),
            "png" | "jpg" | "jpeg" | "webp" | "gif" | "bmp" | "ico" | "heic"
        ) {
            bail!(
                "{display_path} is an image file (the live voice assistant cannot inspect image pixels directly)"
            );
        }
        if meta.len() > 2 * 1024 * 1024 {
            bail!("{display_path} is larger than 2 MiB; search for specific lines instead");
        }
        let bytes = std::fs::read(&resolved).with_context(|| format!("reading {display_path}"))?;
        if is_probably_binary(&bytes) {
            bail!("{display_path} appears to be a binary file");
        }
        let text = String::from_utf8(bytes)
            .with_context(|| format!("{display_path} is not valid UTF-8"))?;
        Ok(slice_text_lines(display_path, &text, start_line, end_line))
    }

    /// Read chamber-level context (`plan`, `notes`, `todos`, or `recent_messages`).
    ///
    /// Owners may read all four; Collaborators (`!is_owner && can_act`) may
    /// read `todos` and `recent_messages`; Discuss-only Visitors (`!can_act`)
    /// are denied all chamber context.
    pub fn read_chamber_doc(
        &self,
        kind: &str,
        include_private_chamber_docs: bool,
        can_act: bool,
    ) -> Result<String> {
        if !include_private_chamber_docs && !can_act {
            bail!("permission denied: discuss-only visitors cannot read internal chamber context");
        }
        let normalized = kind.trim().to_ascii_lowercase();
        match normalized.as_str() {
            "plan" | "plan.md" => {
                if !include_private_chamber_docs {
                    bail!("permission denied: chamber plan is owner-only");
                }
                Ok(read_trimmed_file(&self.chamber_dir.join("plan.md"), 8_000)
                    .unwrap_or_else(|| "(plan.md is empty)".to_string()))
            }
            "notes" | "notes.md" => {
                if !include_private_chamber_docs {
                    bail!("permission denied: chamber notes are owner-only");
                }
                Ok(read_trimmed_file(&self.chamber_dir.join("NOTES.md"), 8_000)
                    .unwrap_or_else(|| "(NOTES.md is empty)".to_string()))
            }
            "todos" | "todo" => {
                let items = crate::chamber_status::todos(&self.chamber_dir);
                if items.is_empty() {
                    return Ok("No TODOs recorded.".to_string());
                }
                let lines: Vec<String> = items
                    .into_iter()
                    .take(40)
                    .map(|item| {
                        let mark = if item.done {
                            "[x]"
                        } else if item.claimed {
                            "[~]"
                        } else {
                            "[ ]"
                        };
                        format!("{mark} #{} ({}) {}", item.id, item.at, item.text)
                    })
                    .collect();
                Ok(lines.join("\n"))
            }
            "recent_messages" | "messages" | "history" => {
                let text = self.format_recent_room(20, 8_000);
                if text.is_empty() {
                    Ok("No messages in this room yet.".to_string())
                } else {
                    Ok(text)
                }
            }
            other => bail!(
                "unknown chamber context '{other}'; expected one of: plan, notes, todos, recent_messages"
            ),
        }
    }

    fn format_live_chamber_status(&self) -> String {
        let now = chrono::Local::now().format("%Y-%m-%dT%H:%M");
        let ov = crate::chamber_status::overview(&self.chamber_dir);
        let session_suffix = ov
            .session
            .map(|n| format!(", session #{n}"))
            .unwrap_or_default();
        let state_label = if ov.running && ov.agent_running {
            format!("running (background engineer actively working{session_suffix})")
        } else if ov.running {
            format!("running (idle{session_suffix})")
        } else {
            "stopped".to_string()
        };
        let mut out = format!("- Current local time: {now}\n- Chamber daemon: {state_label}\n");
        if let Some(ref wake) = ov.next_wake {
            out.push_str(&format!("- Next scheduled wake: {wake}\n"));
        }
        let open_todos: Vec<_> = crate::chamber_status::todos(&self.chamber_dir)
            .into_iter()
            .filter(|t| !t.done)
            .take(10)
            .collect();
        if open_todos.is_empty() {
            out.push_str("- Pending TODOs: none\n");
        } else {
            out.push_str("- Pending TODOs:\n");
            for item in open_todos {
                let mark = if item.claimed { "[~]" } else { "[ ]" };
                out.push_str(&format!(
                    "  - {mark} #{} ({}) {}\n",
                    item.id,
                    item.at,
                    truncate_chars(item.text.trim(), 140)
                ));
            }
        }
        out.trim_end().to_string()
    }

    fn format_recent_room(&self, limit: usize, max_chars: usize) -> String {
        let mut msgs = crate::chamber_status::messages(&self.chamber_dir);
        if !self.include_private_chamber_docs {
            // Owner-only outbound call requests (and their private briefs) must
            // never enter guest voice context or hot briefs.
            msgs.retain(|m| m.kind.as_deref() != Some("call_request"));
        }
        let slice = if msgs.len() > limit {
            &msgs[msgs.len() - limit..]
        } else {
            &msgs[..]
        };
        let mut out = String::new();
        for m in slice {
            let tag = if m.kind.as_deref() == Some("call_summary") {
                " [call summary]"
            } else {
                ""
            };
            let snippet = truncate_chars(m.body.trim(), 600);
            out.push_str(&format!(
                "- [{}] {}{}: {}\n",
                m.timestamp, m.from, tag, snippet
            ));
        }
        truncate_chars(&out, max_chars)
    }

    fn resolve_dir(&self, req_dir: &str) -> Result<(&ProjectRoot, PathBuf)> {
        let cleaned = sanitize_relative_path(req_dir)?;
        let guard = self.chamber_file_guard();
        for pr in &self.roots {
            if cleaned == Path::new(&pr.label) {
                return Ok((pr, pr.root.clone()));
            }
            if let Some(stripped) = strip_root_label(&cleaned, &pr.label) {
                if let Some(resolved) = check_contained_dir(pr, &stripped, guard) {
                    return Ok((pr, resolved));
                }
            }
            if let Some(resolved) = check_contained_dir(pr, &cleaned, guard) {
                return Ok((pr, resolved));
            }
        }
        bail!("directory not found or not accessible: {req_dir}")
    }

    fn resolve_chamber_dir(&self, req_dir: &str) -> Result<PathBuf> {
        if !self.chamber_workspace_available() {
            bail!("directory not found or not accessible: {req_dir}");
        }
        let cleaned = sanitize_relative_path(req_dir)?;
        let guard = self.chamber_workspace_guard();
        if cleaned == Path::new("chamber") {
            return Ok(self.canonical_chamber_dir.clone());
        }
        let rel = strip_root_label(&cleaned, "chamber").unwrap_or(cleaned);
        if is_secret_path(&rel) {
            bail!("access denied: directory is blocked by secret-file policy");
        }
        let candidate = self.canonical_chamber_dir.join(&rel);
        let resolved = candidate
            .canonicalize()
            .with_context(|| format!("directory not found or not accessible: {req_dir}"))?;
        if !resolved.starts_with(&self.canonical_chamber_dir)
            || !resolved.is_dir()
            || is_blocked_chamber_path(&resolved, Some(guard))
            || is_inside_hub_config_dir(&resolved)
        {
            bail!("directory not found or not accessible: {req_dir}");
        }
        let canonical_rel = resolved
            .strip_prefix(&self.canonical_chamber_dir)
            .unwrap_or(&rel);
        if is_secret_path(canonical_rel) {
            bail!("access denied: directory is blocked by secret-file policy");
        }
        Ok(resolved)
    }

    fn find_readable_source_for_pdf(&self, pdf_path: &Path) -> Option<String> {
        let stem = pdf_path.file_stem()?.to_str()?;
        let exts = ["typ", "md", "tex", "txt"];
        let mut search_dirs: Vec<PathBuf> = Vec::new();
        if let Some(parent) = pdf_path.parent() {
            search_dirs.push(parent.to_path_buf());
        }
        if self.chamber_workspace_available() {
            search_dirs.push(self.canonical_chamber_dir.join("reports"));
            search_dirs.push(self.canonical_chamber_dir.join("articles"));
            search_dirs.push(self.canonical_chamber_dir.clone());
        }
        for dir in search_dirs {
            for ext in exts {
                let candidate = dir.join(format!("{stem}.{ext}"));
                let Ok(resolved) = candidate.canonicalize() else {
                    continue;
                };
                if !resolved.is_file() {
                    continue;
                }
                if self.chamber_workspace_available()
                    && resolved.starts_with(&self.canonical_chamber_dir)
                {
                    if let Ok(rel) = resolved.strip_prefix(&self.canonical_chamber_dir) {
                        if let Ok(Some((disp, _))) = check_contained_chamber_file(
                            &self.canonical_chamber_dir,
                            rel,
                            &self.roots,
                            self.chamber_workspace_guard(),
                        ) {
                            return Some(disp);
                        }
                    }
                }
                for pr in &self.roots {
                    if let Ok(rel) = resolved.strip_prefix(&pr.root) {
                        if let Ok(Some((disp, _))) = check_contained_file(
                            pr,
                            rel,
                            self.roots.len() > 1,
                            self.chamber_file_guard(),
                        ) {
                            return Some(disp);
                        }
                    }
                }
            }
        }
        None
    }

    fn resolve_readable_file(&self, req_path: &str) -> Result<(String, PathBuf)> {
        let has_chamber = self.chamber_workspace_available();
        if self.roots.is_empty() && !has_chamber {
            bail!("no project directories are attached to this room");
        }

        // Recognize chat attachment / chamber file links like
        // `/api/chambers/<id>/files/<name>` or `/api/chambers/<id>/file?path=<rel>`
        // (Owner & Collaborator only; Discuss Visitors never pass `has_chamber`).
        if has_chamber {
            if let Some(chat_rel) = parse_chamber_chat_file_url(req_path) {
                let guard = self.chamber_workspace_guard();
                if let Some(found) = check_contained_chamber_file(
                    &self.canonical_chamber_dir,
                    &chat_rel,
                    &self.roots,
                    guard,
                )? {
                    return Ok(found);
                }
                bail!("chat file not found in chamber: {req_path}");
            }
        }

        let cleaned = sanitize_relative_path(req_path)?;
        if is_secret_path(&cleaned) {
            bail!("access denied: {req_path} is blocked by secret-file policy");
        }

        let guard = self.chamber_file_guard();

        // First try attached project roots (explicit `<label>/...`, then direct
        // inside each root) so attached repos containing `chamber/...` or
        // labeled `chamber` are never shadowed by the chamber workspace namespace.
        for pr in &self.roots {
            if let Some(stripped) = strip_root_label(&cleaned, &pr.label) {
                if let Some(found) =
                    check_contained_file(pr, &stripped, self.roots.len() > 1, guard)?
                {
                    return Ok(found);
                }
            }
        }

        for pr in &self.roots {
            if let Some(found) = check_contained_file(pr, &cleaned, self.roots.len() > 1, guard)? {
                return Ok(found);
            }
        }

        // Finally, for Owner/Collaborator sessions, check non-private chamber
        // workspace files under both `chamber/<rel>` and direct `<rel>`
        // (e.g. `attachments/...`, `reports/...`).
        if has_chamber {
            let ws_guard = self.chamber_workspace_guard();
            if let Some(chamber_rel) = strip_root_label(&cleaned, "chamber") {
                if let Some(found) = check_contained_chamber_file(
                    &self.canonical_chamber_dir,
                    &chamber_rel,
                    &self.roots,
                    ws_guard,
                )? {
                    return Ok(found);
                }
            }
            if let Some(found) = check_contained_chamber_file(
                &self.canonical_chamber_dir,
                &cleaned,
                &self.roots,
                ws_guard,
            )? {
                return Ok(found);
            }
        }

        bail!("file not found or outside project directories: {req_path}")
    }
}

fn search_single_file(
    display_path: &str,
    resolved: &Path,
    needle_lower: &str,
    filter_lower: Option<&str>,
    hits: &mut Vec<SearchHit>,
) {
    if let Some(flt) = filter_lower {
        if !display_path.to_ascii_lowercase().contains(flt) {
            return;
        }
    }
    let Ok(meta) = std::fs::metadata(resolved) else {
        return;
    };
    if meta.len() > MAX_SEARCH_FILE_BYTES {
        return;
    }
    let Ok(bytes) = std::fs::read(resolved) else {
        return;
    };
    if is_probably_binary(&bytes) {
        return;
    }
    let Ok(text) = std::str::from_utf8(&bytes) else {
        return;
    };
    for (idx, line) in text.lines().enumerate() {
        if line.to_ascii_lowercase().contains(needle_lower) {
            hits.push(SearchHit {
                display_path: display_path.to_string(),
                line_number: idx + 1,
                line_text: truncate_chars(line.trim(), 200),
            });
            if hits.len() >= MAX_SEARCH_HITS {
                return;
            }
        }
    }
}

fn slice_text_lines(
    display_path: String,
    text: &str,
    start_line: Option<usize>,
    end_line: Option<usize>,
) -> FileSlice {
    let lines: Vec<&str> = text.lines().collect();
    let total_lines = lines.len();
    if total_lines == 0 {
        return FileSlice {
            display_path,
            start_line: 1,
            end_line: 0,
            total_lines: 0,
            content: String::new(),
            truncated: false,
        };
    }

    let start = start_line.unwrap_or(1).max(1).min(total_lines);
    let requested_end = end_line
        .unwrap_or(start + MAX_READ_LINES - 1)
        .max(start)
        .min(total_lines);
    let capped_end = requested_end.min(start + MAX_READ_LINES - 1);

    let mut content = String::new();
    let mut actual_end = start.saturating_sub(1);
    let mut truncated = capped_end < total_lines;
    let mut total_chars = 0usize;
    for (offset, line) in lines[(start - 1)..capped_end].iter().enumerate() {
        let line_no = start + offset;
        let formatted = format!("{line_no:>4} | {line}\n");
        let line_chars = formatted.chars().count();
        if total_chars + line_chars > MAX_READ_CHARS {
            if content.is_empty() {
                content = truncate_chars(&formatted, MAX_READ_CHARS);
                actual_end = line_no;
            }
            truncated = true;
            break;
        }
        content.push_str(&formatted);
        total_chars += line_chars;
        actual_end = line_no;
    }

    FileSlice {
        display_path,
        start_line: start,
        end_line: actual_end,
        total_lines,
        content,
        truncated,
    }
}

/// Best-effort PDF text extraction via `pdftotext` when installed on the host,
/// strictly bounded by output bytes and wall-clock deadline so large PDFs never
/// exhaust memory or wedge a blocking worker thread.
fn extract_pdf_text(path: &Path) -> Option<String> {
    use std::io::Read as _;

    let mut child = Command::new("pdftotext")
        .arg("-layout")
        .arg(path)
        .arg("-")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let stdout = child.stdout.take()?;
    let reader_handle = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stdout
            .take(MAX_PDF_STDOUT_BYTES as u64)
            .read_to_end(&mut buf);
        buf
    });
    let deadline = std::time::Instant::now() + PDF_EXTRACT_TIMEOUT;
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break Some(st),
            Ok(None) if std::time::Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
            Ok(None) => std::thread::sleep(std::time::Duration::from_millis(25)),
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
        }
    };
    let bytes = reader_handle.join().ok()?;
    if status.is_none() && bytes.is_empty() {
        return None;
    }
    if let Some(st) = status {
        if !st.success() && bytes.is_empty() {
            return None;
        }
    }
    let text = String::from_utf8_lossy(&bytes).trim().to_string();
    if text.is_empty() {
        None
    } else {
        Some(text)
    }
}

/// Parse a hub chat attachment or chamber-file link such as:
/// - `/api/chambers/<id>/files/<filename>` → `attachments/<filename>`
/// - `/api/chambers/<id>/file?path=<rel>` → `<rel>`
fn parse_chamber_chat_file_url(raw: &str) -> Option<PathBuf> {
    let trimmed = raw.trim();
    let idx = trimmed.find("/api/chambers/")?;
    let path_and_query = &trimmed[idx..];
    let rest = path_and_query.strip_prefix("/api/chambers/")?;
    let (_chamber_seg, after_id) = rest.split_once('/')?;
    let after_id = after_id.split('#').next().unwrap_or(after_id);
    if let Some(file_part) = after_id.strip_prefix("files/") {
        let name_encoded = file_part.split('?').next().unwrap_or(file_part);
        let decoded = percent_decode_path(name_encoded)?;
        if decoded.is_empty()
            || decoded.contains('/')
            || decoded.contains('\\')
            || decoded == "."
            || decoded == ".."
        {
            return None;
        }
        return Some(PathBuf::from("attachments").join(decoded));
    }
    if let Some(query) = after_id.strip_prefix("file?") {
        for pair in query.split('&') {
            if let Some(val) = pair.strip_prefix("path=") {
                let decoded = percent_decode_path(val)?;
                return sanitize_relative_path(&decoded).ok();
            }
        }
    }
    None
}

fn percent_decode_path(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hi = (bytes[i + 1] as char).to_digit(16)?;
            let lo = (bytes[i + 2] as char).to_digit(16)?;
            let b = ((hi << 4) | lo) as u8;
            if b == 0 {
                return None;
            }
            out.push(b);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

fn is_inside_attached_project_root(resolved: &Path, roots: &[ProjectRoot]) -> bool {
    roots.iter().any(|pr| resolved.starts_with(&pr.root))
}

fn check_contained_chamber_file(
    chamber_root: &Path,
    rel: &Path,
    roots: &[ProjectRoot],
    guard: ChamberFileGuard<'_>,
) -> Result<Option<(String, PathBuf)>> {
    if rel.as_os_str().is_empty() {
        return Ok(None);
    }
    if is_secret_path(rel) {
        bail!("access denied: file is blocked by secret-file policy");
    }
    let candidate = chamber_root.join(rel);
    let Ok(resolved) = candidate.canonicalize() else {
        return Ok(None);
    };
    if !resolved.starts_with(chamber_root) {
        bail!("access denied: path escapes chamber directory");
    }
    // Never bypass `.gitignore` for an attached project root nested inside the
    // chamber (e.g. `<chamber>/repo` created via `--git`); those files are
    // served strictly through `self.roots` + `check_contained_file`.
    if is_inside_attached_project_root(&resolved, roots) {
        return Ok(None);
    }
    if is_blocked_chamber_path(&resolved, Some(guard)) {
        bail!("access denied: chamber document is not accessible at this permission level");
    }
    if is_inside_hub_config_dir(&resolved) {
        bail!("access denied: file is inside host hub configuration directory");
    }
    let canonical_rel = resolved.strip_prefix(chamber_root).unwrap_or(rel);
    if is_secret_path(canonical_rel) {
        bail!("access denied: file is blocked by secret-file policy");
    }
    if chamber_root.join(".git").exists()
        && (is_gitignored(chamber_root, &candidate, false)
            || is_gitignored(chamber_root, &resolved, false))
    {
        bail!("access denied: file is excluded by .gitignore");
    }
    if !resolved.is_file() {
        return Ok(None);
    }
    Ok(Some((
        format!("chamber/{}", canonical_rel.display()),
        resolved,
    )))
}

fn walk_chamber_entries(
    chamber_root: &Path,
    start_dir: &Path,
    roots: &[ProjectRoot],
    max_depth: usize,
    limit: usize,
    guard: ChamberFileGuard<'_>,
    files_only: bool,
) -> Vec<String> {
    let respect_git = chamber_root.join(".git").exists();
    let mut builder = WalkBuilder::new(start_dir);
    builder
        .hidden(true)
        .require_git(false)
        .git_ignore(respect_git)
        .git_global(respect_git)
        .git_exclude(respect_git)
        .parents(false)
        .max_depth(Some(max_depth))
        .sort_by_file_path(|a, b| a.cmp(b))
        .filter_entry(|entry| {
            if entry.depth() == 0 {
                return true;
            }
            let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
            if BLOCKED_DIRS.contains(&name.as_str()) {
                return false;
            }
            if entry.file_type().is_some_and(|ft| ft.is_dir())
                && SKIP_WALK_DIRS.contains(&name.as_str())
            {
                return false;
            }
            true
        });

    let mut out = Vec::new();
    for entry in builder.build().flatten() {
        if entry.depth() == 0 {
            continue;
        }
        if out.len() >= limit {
            break;
        }
        let is_dir = entry.file_type().is_some_and(|ft| ft.is_dir());
        if files_only && is_dir {
            continue;
        }
        let Ok(rel_from_start) = entry.path().strip_prefix(start_dir) else {
            continue;
        };
        let Ok(rel_from_chamber) = entry.path().strip_prefix(chamber_root) else {
            continue;
        };
        if is_secret_path(rel_from_chamber) {
            continue;
        }
        let Ok(resolved) = entry.path().canonicalize() else {
            continue;
        };
        if !resolved.starts_with(chamber_root)
            || is_inside_attached_project_root(&resolved, roots)
            || is_blocked_chamber_path(&resolved, Some(guard))
            || is_inside_hub_config_dir(&resolved)
        {
            continue;
        }
        let canonical_rel = resolved
            .strip_prefix(chamber_root)
            .unwrap_or(rel_from_chamber);
        if is_secret_path(canonical_rel) {
            continue;
        }
        if respect_git && is_gitignored(chamber_root, &resolved, resolved.is_dir()) {
            continue;
        }
        let mut s = rel_from_start.display().to_string();
        if is_dir {
            s.push('/');
        }
        out.push(s);
    }
    out
}

fn is_blocked_chamber_path(resolved: &Path, guard: Option<ChamberFileGuard<'_>>) -> bool {
    let Some(guard) = guard else {
        return false;
    };
    let Ok(rel) = resolved.strip_prefix(guard.chamber_root) else {
        return false;
    };
    let Some(first) = rel.components().next().and_then(|c| c.as_os_str().to_str()) else {
        return false;
    };
    let lower = first.to_ascii_lowercase();
    if guard.block_private_docs && PRIVATE_CHAMBER_TOP_LEVEL.contains(&lower.as_str()) {
        return true;
    }
    if guard.block_chamber_artifacts && VISITOR_EXCLUDED_CHAMBER_TOP_LEVEL.contains(&lower.as_str())
    {
        return true;
    }
    false
}

fn check_contained_dir(
    pr: &ProjectRoot,
    rel: &Path,
    guard: Option<ChamberFileGuard<'_>>,
) -> Option<PathBuf> {
    if is_secret_path(rel) {
        return None;
    }
    let candidate = pr.root.join(rel);
    let resolved = candidate.canonicalize().ok()?;
    if !resolved.starts_with(&pr.root) || !resolved.is_dir() {
        return None;
    }
    if is_blocked_chamber_path(&resolved, guard) || is_inside_hub_config_dir(&resolved) {
        return None;
    }
    let canonical_rel = resolved.strip_prefix(&pr.root).unwrap_or(rel);
    if is_secret_path(canonical_rel) {
        return None;
    }
    if is_gitignored(&pr.root, &candidate, true) || is_gitignored(&pr.root, &resolved, true) {
        return None;
    }
    Some(resolved)
}

fn check_contained_file(
    pr: &ProjectRoot,
    rel: &Path,
    prefix_label: bool,
    guard: Option<ChamberFileGuard<'_>>,
) -> Result<Option<(String, PathBuf)>> {
    if rel.as_os_str().is_empty() {
        return Ok(None);
    }
    if is_secret_path(rel) {
        bail!("access denied: file is blocked by secret-file policy");
    }
    let candidate = pr.root.join(rel);
    let Ok(resolved) = candidate.canonicalize() else {
        return Ok(None);
    };
    if !resolved.starts_with(&pr.root) {
        bail!("access denied: path escapes project directory");
    }
    if is_blocked_chamber_path(&resolved, guard) {
        bail!("access denied: chamber document is not accessible at this permission level");
    }
    if is_inside_hub_config_dir(&resolved) {
        bail!("access denied: file is inside host hub configuration directory");
    }
    let canonical_rel = resolved.strip_prefix(&pr.root).unwrap_or(rel);
    if is_secret_path(canonical_rel) {
        bail!("access denied: file is blocked by secret-file policy");
    }
    if !resolved.is_file() {
        return Ok(None);
    }
    if is_gitignored(&pr.root, &candidate, false) || is_gitignored(&pr.root, &resolved, false) {
        bail!("access denied: file is excluded by .gitignore");
    }
    let display = if prefix_label {
        format!("{}/{}", pr.label, canonical_rel.display())
    } else {
        canonical_rel.display().to_string()
    };
    Ok(Some((display, resolved)))
}

/// Evaluate global gitignore, `.git/info/exclude`, and each ancestor directory's
/// `.gitignore` rooted at its own containing directory (matching Git's exact
/// hierarchical precedence without relying on `Gitignore::global()`'s CWD root).
fn is_gitignored(root: &Path, path: &Path, is_dir: bool) -> bool {
    if !path.starts_with(root) || path == root {
        return false;
    }
    let repo_root = root
        .ancestors()
        .find(|anc| anc.join(".git").exists())
        .map(Path::to_path_buf);
    let base = repo_root.as_deref().unwrap_or(root);

    // Build the chain of directories from `base` down to `path.parent()` (or
    // `path` itself when `is_dir`), outer-to-inner.
    let target_dir = if is_dir {
        path
    } else {
        path.parent().unwrap_or(root)
    };
    let mut dirs: Vec<&Path> = Vec::new();
    for anc in target_dir.ancestors() {
        dirs.push(anc);
        if anc == base {
            break;
        }
    }
    dirs.reverse();

    // Helper: check a matcher rooted at `matcher_root` for `target` (and any
    // ancestor directory strictly between `matcher_root` and `target`).
    // Returns `Some(true)` if an ancestor directory is ignored (cannot be
    // re-included by deeper `.gitignore` files), `Some(false)` if explicitly
    // whitelisted at the target level, or `None` if unmatched.
    let eval_matcher = |gi: &ignore::gitignore::Gitignore,
                        matcher_root: &Path,
                        target: &Path,
                        target_is_dir: bool|
     -> (bool, Option<bool>) {
        // Check strict ancestor directories under `matcher_root` first.
        let mut anc_dirs: Vec<&Path> = Vec::new();
        let mut cur = target.parent();
        while let Some(d) = cur {
            if d == matcher_root || !d.starts_with(matcher_root) {
                break;
            }
            anc_dirs.push(d);
            cur = d.parent();
        }
        anc_dirs.reverse();
        for anc in anc_dirs {
            if gi.matched(anc, true).is_ignore() {
                return (true, Some(true));
            }
        }
        match gi.matched(target, target_is_dir) {
            ignore::Match::Ignore(_) => (false, Some(true)),
            ignore::Match::Whitelist(_) => (false, Some(false)),
            ignore::Match::None => (false, None),
        }
    };

    let mut ignored = false;

    // 1. Global git excludes (lowest precedence), rooted at `base` so
    // `ignore`'s root-containment assertion never panics for paths outside CWD.
    if let Some(global_path) = ignore::gitignore::gitconfig_excludes_path() {
        if global_path.is_file() {
            let mut gb = GitignoreBuilder::new(base);
            let _ = gb.add(&global_path);
            if let Ok(gi) = gb.build() {
                let (dir_blocked, decision) = eval_matcher(&gi, base, path, is_dir);
                if dir_blocked {
                    return true;
                }
                if let Some(val) = decision {
                    ignored = val;
                }
            }
        }
    }

    // 2. Repository `.git/info/exclude` (rooted at `base`).
    if let Some(ref gr) = repo_root {
        let exclude = gr.join(".git").join("info").join("exclude");
        if exclude.is_file() {
            let mut eb = GitignoreBuilder::new(base);
            let _ = eb.add(&exclude);
            if let Ok(gi) = eb.build() {
                let (dir_blocked, decision) = eval_matcher(&gi, base, path, is_dir);
                if dir_blocked {
                    return true;
                }
                if let Some(val) = decision {
                    ignored = val;
                }
            }
        }
    }

    // 3. Per-directory `.gitignore` files from outermost (`base`) to innermost,
    // each rooted at its own containing directory so relative/anchored patterns
    // apply at the exact directory level Git specifies.
    for dir in dirs {
        let gi_file = dir.join(".gitignore");
        if !gi_file.is_file() {
            continue;
        }
        let mut db = GitignoreBuilder::new(dir);
        let _ = db.add(&gi_file);
        if let Ok(gi) = db.build() {
            let (dir_blocked, decision) = eval_matcher(&gi, dir, path, is_dir);
            if dir_blocked {
                return true;
            }
            if let Some(val) = decision {
                ignored = val;
            }
        }
    }

    ignored
}

fn sanitize_relative_path(raw: &str) -> Result<PathBuf> {
    let trimmed = raw.trim().trim_start_matches("./");
    if trimmed.is_empty() {
        bail!("path is empty");
    }
    let p = Path::new(trimmed);
    if p.is_absolute() {
        bail!("path must be relative to the project directory");
    }
    let mut clean = PathBuf::new();
    for comp in p.components() {
        match comp {
            Component::Normal(seg) => clean.push(seg),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                bail!("path traversal is not allowed: {raw}");
            }
        }
    }
    if clean.as_os_str().is_empty() {
        bail!("path is empty");
    }
    Ok(clean)
}

fn strip_root_label(path: &Path, label: &str) -> Option<PathBuf> {
    let mut comps = path.components();
    let first = comps.next()?;
    if first.as_os_str().to_str()? == label {
        let rest: PathBuf = comps.collect();
        if !rest.as_os_str().is_empty() {
            return Some(rest);
        }
    }
    None
}

/// Hard secret-file filter applied to both walks and direct file reads.
pub fn is_secret_path(rel: &Path) -> bool {
    for comp in rel.components() {
        let Some(name) = comp.as_os_str().to_str() else {
            continue;
        };
        let lower = name.to_ascii_lowercase();
        if BLOCKED_DIRS.contains(&lower.as_str()) {
            return true;
        }
    }
    let Some(filename) = rel.file_name().and_then(|s| s.to_str()) else {
        return false;
    };
    let lower = filename.to_ascii_lowercase();
    if BLOCKED_EXACT_NAMES.contains(&lower.as_str()) {
        return true;
    }
    if lower.starts_with(".env.")
        || lower.starts_with("id_rsa")
        || lower.starts_with("id_ed25519")
        || lower.contains("cryohub-tokens")
        || lower.contains("cryohub-voice")
        || lower.contains("cryohub-agents")
        || lower.contains("cryohub-push")
    {
        return true;
    }
    if let Some(ext) = rel.extension().and_then(|s| s.to_str()) {
        let ext_lower = ext.to_ascii_lowercase();
        if BLOCKED_EXTENSIONS.contains(&ext_lower.as_str()) {
            return true;
        }
        // Block config/data files explicitly named secret/credential/token,
        // without blocking source files like `tokens.rs` or `auth.ts`.
        if matches!(
            ext_lower.as_str(),
            "json" | "toml" | "yaml" | "yml" | "ini" | "cfg" | "env"
        ) && (lower.contains("secret")
            || lower.contains("credential")
            || lower.contains("token"))
        {
            return true;
        }
    }
    false
}

fn make_walker(root: &Path, max_depth: Option<usize>) -> ignore::Walk {
    let mut builder = WalkBuilder::new(root);
    builder
        .hidden(false)
        .require_git(false)
        .git_ignore(true)
        .git_global(true)
        .git_exclude(true)
        .parents(true)
        .sort_by_file_path(|a, b| a.cmp(b))
        .filter_entry(|entry| {
            if entry.depth() == 0 {
                return true;
            }
            let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
            if BLOCKED_DIRS.contains(&name.as_str()) {
                return false;
            }
            if entry.file_type().is_some_and(|ft| ft.is_dir())
                && SKIP_WALK_DIRS.contains(&name.as_str())
            {
                return false;
            }
            true
        });
    if let Some(d) = max_depth {
        builder.max_depth(Some(d));
    }
    builder.build()
}

fn walk_tree_entries(
    boundary_root: &Path,
    start_dir: &Path,
    max_depth: usize,
    limit: usize,
    guard: Option<ChamberFileGuard<'_>>,
) -> Vec<String> {
    let mut out = Vec::new();
    for entry in make_walker(start_dir, Some(max_depth)).flatten() {
        if entry.depth() == 0 {
            continue;
        }
        if out.len() >= limit {
            break;
        }
        let Ok(rel) = entry.path().strip_prefix(start_dir) else {
            continue;
        };
        if is_secret_path(rel) {
            continue;
        }
        if let Ok(resolved) = entry.path().canonicalize() {
            if !resolved.starts_with(boundary_root)
                || is_blocked_chamber_path(&resolved, guard)
                || is_inside_hub_config_dir(&resolved)
            {
                continue;
            }
            if entry.file_type().is_some_and(|ft| ft.is_symlink()) {
                let resolved_rel = resolved.strip_prefix(boundary_root).unwrap_or(rel);
                if is_secret_path(resolved_rel)
                    || is_gitignored(boundary_root, &resolved, resolved.is_dir())
                {
                    continue;
                }
            }
        } else if entry.file_type().is_some_and(|ft| ft.is_symlink()) {
            continue;
        }
        let mut s = rel.display().to_string();
        if entry.file_type().is_some_and(|ft| ft.is_dir()) {
            s.push('/');
        }
        out.push(s);
    }
    out
}

fn read_trimmed_file(path: &Path, max_chars: usize) -> Option<String> {
    let text = std::fs::read_to_string(path).ok()?;
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    Some(truncate_chars(trimmed, max_chars))
}

fn is_probably_binary(bytes: &[u8]) -> bool {
    let sample = &bytes[..bytes.len().min(512)];
    sample.contains(&0)
}

pub fn truncate_chars(s: &str, max_chars: usize) -> String {
    let mut iter = s.chars();
    let taken: String = iter.by_ref().take(max_chars).collect();
    if iter.next().is_some() {
        format!("{taken}\n... [truncated]")
    } else {
        taken
    }
}

/// Build a compact read-only Git snapshot (sanitized origin remote, active
/// branch/commit, recent HEAD commits, and comparison with `main`/`master` if
/// checked out on another branch) for an attached project root.
///
/// Only runs when `root/.git` exists directly so we never climb outside the
/// attached directory, and uses `GIT_OPTIONAL_LOCKS=0` so read-only queries
/// never contend with active chamber agents or builds.
fn read_git_snapshot(root: &Path) -> Option<String> {
    if !root.join(".git").exists() {
        return None;
    }

    let branch = run_git_readonly(root, &["rev-parse", "--abbrev-ref", "HEAD"])?;
    let head_sha = run_git_readonly(root, &["rev-parse", "--short", "HEAD"])?;

    let mut lines = Vec::new();
    if let Some(raw_remote) = run_git_readonly(root, &["remote", "get-url", "origin"]) {
        if let Some(clean_remote) = sanitize_git_remote(&raw_remote) {
            lines.push(format!("- Remote: {clean_remote}"));
        }
    }
    lines.push(format!("- Checked out: `{branch}` (`{head_sha}`)"));

    let default_ref = ["main", "master", "origin/main", "origin/master"]
        .into_iter()
        .find(|candidate| {
            run_git_readonly(root, &["rev-parse", "--verify", "--quiet", candidate]).is_some()
        });
    let default_differs = default_ref.and_then(|ref_name| {
        if ref_name == branch {
            return None;
        }
        let ref_sha = run_git_readonly(root, &["rev-parse", "--short", ref_name])?;
        if ref_sha == head_sha {
            return None;
        }
        Some((ref_name, ref_sha))
    });

    if let Some((ref_name, ref_sha)) = &default_differs {
        if let Some(counts) = run_git_readonly(
            root,
            &[
                "rev-list",
                "--left-right",
                "--count",
                &format!("HEAD...{ref_name}"),
            ],
        ) {
            let mut parts = counts.split_whitespace();
            if let (Some(ahead), Some(behind)) = (parts.next(), parts.next()) {
                lines.push(format!(
                    "- Compared to `{ref_name}` (`{ref_sha}`): {ahead} ahead, {behind} behind"
                ));
            }
        }
    }

    if let Some(head_log) = run_git_readonly(root, &["log", "-n", "5", "--format=%h %cs %s"]) {
        lines.push("- Recent commits on `HEAD`:".to_string());
        for entry in head_log.lines().take(5) {
            let trimmed = entry.trim();
            if !trimmed.is_empty() {
                lines.push(format!("  - {}", truncate_chars(trimmed, 140)));
            }
        }
    }

    if let Some((ref_name, _)) = default_differs {
        if let Some(main_log) =
            run_git_readonly(root, &["log", "-n", "5", "--format=%h %cs %s", ref_name])
        {
            lines.push(format!("- Recent commits on `{ref_name}`:"));
            for entry in main_log.lines().take(5) {
                let trimmed = entry.trim();
                if !trimmed.is_empty() {
                    lines.push(format!("  - {}", truncate_chars(trimmed, 140)));
                }
            }
        }
    }

    if lines.is_empty() {
        None
    } else {
        Some(truncate_chars(&lines.join("\n"), 1_400))
    }
}

fn run_git_readonly(root: &Path, args: &[&str]) -> Option<String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(root)
        .arg("-c")
        .arg("core.fsmonitor=false")
        .arg("-c")
        .arg("core.hooksPath=/dev/null")
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .stdin(Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if text.is_empty() {
        None
    } else {
        Some(text)
    }
}

/// Strip embedded credentials from a remote URL and omit local/file remotes.
fn sanitize_git_remote(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_control) {
        return None;
    }
    for scheme in ["https://", "http://", "ssh://"] {
        if let Some(rest) = trimmed.strip_prefix(scheme) {
            let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
            let authority = &rest[..authority_end];
            let path_raw = &rest[authority_end..];
            let path = path_raw.split(['?', '#']).next().unwrap_or("");
            let host = match authority.rfind('@') {
                Some(idx) => &authority[idx + 1..],
                None => authority,
            };
            if host.is_empty() {
                return None;
            }
            return Some(format!("{scheme}{host}{path}"));
        }
    }
    // SCP-style SSH remote like `git@github.com:owner/repo.git` (no password).
    // Reject any other `scheme://...` URL (e.g. `file://`) or `ext::...`.
    if !trimmed.contains("://") && !trimmed.contains("::") {
        if let Some((user_host, repo_path)) = trimmed.split_once(':') {
            if !user_host.contains('/')
                && !user_host.contains(' ')
                && !repo_path.is_empty()
                && !repo_path.starts_with('/')
            {
                let host = match user_host.rfind('@') {
                    Some(idx) => &user_host[idx + 1..],
                    None => user_host,
                };
                if !host.is_empty() && host.contains('.') {
                    return Some(format!("{host}/{repo_path}"));
                }
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn git(root: &Path, args: &[&str]) {
        let status = Command::new("git")
            .arg("-C")
            .arg(root)
            .args(args)
            .env("GIT_AUTHOR_NAME", "Tester")
            .env("GIT_AUTHOR_EMAIL", "tester@example.com")
            .env("GIT_COMMITTER_NAME", "Tester")
            .env("GIT_COMMITTER_EMAIL", "tester@example.com")
            .status()
            .expect("git command should execute");
        assert!(status.success(), "git {args:?} failed");
    }

    #[test]
    fn sanitize_git_remote_strips_credentials_and_blocks_local_paths() {
        assert_eq!(
            sanitize_git_remote("https://ghp_secret@github.com/GiggleLiu/fugu.git?token=abc"),
            Some("https://github.com/GiggleLiu/fugu.git".into())
        );
        assert_eq!(
            sanitize_git_remote("https://user:pass@github.com:443/GiggleLiu/fugu"),
            Some("https://github.com:443/GiggleLiu/fugu".into())
        );
        assert_eq!(
            sanitize_git_remote("git@github.com:GiggleLiu/fugu.git"),
            Some("github.com/GiggleLiu/fugu.git".into())
        );
        assert_eq!(sanitize_git_remote("/home/user/private.git"), None);
        assert_eq!(sanitize_git_remote("file:///tmp/repo"), None);
    }

    #[test]
    fn hot_brief_includes_git_snapshot_and_main_comparison() {
        let tmp = tempfile::tempdir().unwrap();
        let chamber = tmp.path().join("chamber");
        let repo = tmp.path().join("fugu");
        std::fs::create_dir_all(&chamber).unwrap();
        std::fs::create_dir_all(&repo).unwrap();

        git(&repo, &["init", "-b", "main"]);
        std::fs::write(repo.join("README.md"), "# fugu\nAtomic physics library.\n").unwrap();
        git(&repo, &["add", "README.md"]);
        git(&repo, &["commit", "-m", "initial main commit"]);
        git(
            &repo,
            &[
                "remote",
                "add",
                "origin",
                "https://secret-token@github.com/GiggleLiu/fugu.git",
            ],
        );

        // Diverge a feature branch from main so both HEAD and main logs appear.
        git(&repo, &["checkout", "-b", "work/fugu-next"]);
        std::fs::write(repo.join("wip.txt"), "wip\n").unwrap();
        git(&repo, &["add", "wip.txt"]);
        git(&repo, &["commit", "-m", "WIP feature branch"]);

        git(&repo, &["checkout", "main"]);
        std::fs::write(repo.join("main.txt"), "newer\n").unwrap();
        git(&repo, &["add", "main.txt"]);
        git(&repo, &["commit", "-m", "PR #37 newer main work"]);
        git(&repo, &["checkout", "work/fugu-next"]);

        let ctx = ProjectContext::with_project_dirs(chamber, "fugu".into(), vec![repo]);
        let brief = ctx.build_hot_brief(true, true);
        assert!(brief.contains("#### Git Snapshot"), "brief: {brief}");
        assert!(brief.contains("https://github.com/GiggleLiu/fugu.git"));
        assert!(!brief.contains("secret-token"));
        assert!(brief.contains("Checked out: `work/fugu-next`"));
        assert!(brief.contains("1 ahead, 1 behind"));
        assert!(brief.contains("WIP feature branch"));
        assert!(brief.contains("PR #37 newer main work"));
    }

    #[test]
    fn guest_hot_brief_skips_git_snapshot_when_project_overlaps_chamber() {
        let tmp = tempfile::tempdir().unwrap();
        let chamber = tmp.path().join("chamber");
        std::fs::create_dir_all(&chamber).unwrap();
        git(&chamber, &["init", "-b", "main"]);
        std::fs::write(chamber.join("plan.md"), "Secret owner plan\n").unwrap();
        git(&chamber, &["add", "plan.md"]);
        git(&chamber, &["commit", "-m", "secret chamber commit"]);

        let ctx = ProjectContext::with_project_dirs(chamber.clone(), "fugu".into(), vec![chamber])
            .with_owner_access(false);
        let guest_brief = ctx.build_hot_brief(false, true);
        assert!(!guest_brief.contains("Git Snapshot"));
        assert!(!guest_brief.contains("secret chamber commit"));
    }

    #[test]
    fn chamber_workspace_and_chat_files_accessible_to_owner_and_collab_but_blocked_for_visitor() {
        let tmp = tempfile::tempdir().unwrap();
        let chamber = tmp.path().join("fugu-chamber");
        let repo = tmp.path().join("fugu-repo");
        std::fs::create_dir_all(chamber.join("attachments")).unwrap();
        std::fs::create_dir_all(chamber.join("reports")).unwrap();
        std::fs::create_dir_all(chamber.join("messages/outbox")).unwrap();
        std::fs::create_dir_all(chamber.join(".cryo")).unwrap();
        std::fs::create_dir_all(&repo).unwrap();

        std::fs::write(
            chamber.join("attachments/spec.md"),
            "# Uploaded Spec\nAlpha coupling constant = 0.007297.\n",
        )
        .unwrap();
        std::fs::write(
            chamber.join("attachments/progress-report.pdf"),
            b"%PDF-1.4\n\0binary",
        )
        .unwrap();
        std::fs::write(
            chamber.join("reports/progress-report.typ"),
            "= Progress Report\nKey result: PR #62 merged.\n",
        )
        .unwrap();
        std::fs::write(chamber.join("AGENTS.md"), "SECRET STANDING INSTRUCTIONS").unwrap();
        std::fs::write(chamber.join(".env"), "SECRET_API_KEY=12345").unwrap();
        std::fs::write(chamber.join("messages/outbox/1.md"), "RAW MAILBOX FILE").unwrap();
        std::fs::write(repo.join("lib.rs"), "pub fn run() {}\n").unwrap();

        // Owner & Collaborator can list, search, and read chat attachments & reports,
        // including via `/api/chambers/.../files/...` links copied from chat.
        for is_owner in [true, false] {
            let ctx = ProjectContext::with_project_dirs(
                chamber.clone(),
                "fugu".into(),
                vec![repo.clone()],
            )
            .with_access(is_owner, true);

            let brief = ctx.build_hot_brief(is_owner, true);
            assert!(
                brief.contains("## Chamber Workspace & Chat Files"),
                "{brief}"
            );
            assert!(brief.contains("chamber/attachments/spec.md"), "{brief}");
            assert!(
                brief.contains("chamber/reports/progress-report.typ"),
                "{brief}"
            );
            assert!(!brief.contains(".env"), "{brief}");

            let by_url = ctx
                .read_file("/api/chambers/fugu/files/spec.md", None, None)
                .unwrap();
            assert!(by_url.content.contains("Alpha coupling constant"));

            let by_file_query = ctx
                .read_file(
                    "/api/chambers/fugu/file?path=reports%2Fprogress-report.typ",
                    None,
                    None,
                )
                .unwrap();
            assert!(by_file_query.content.contains("PR #62 merged"));

            let by_rel = ctx.read_file("attachments/spec.md", None, None).unwrap();
            assert!(by_rel.content.contains("Uploaded Spec"));

            let listed = ctx.list_files(Some("chamber"), 3).unwrap();
            assert!(listed.contains("chamber/attachments/spec.md"), "{listed}");
            assert!(!listed.contains("AGENTS.md"), "{listed}");
            assert!(!listed.contains(".env"), "{listed}");

            let hits = ctx.search_files("PR #62 merged", None).unwrap();
            assert_eq!(hits.len(), 1);
            assert_eq!(hits[0].display_path, "chamber/reports/progress-report.typ");

            // Private runtime files & secrets remain blocked in chamber workspace reads.
            assert!(ctx.read_file("chamber/AGENTS.md", None, None).is_err());
            assert!(ctx.read_file("chamber/.env", None, None).is_err());
            assert!(ctx
                .read_file("chamber/messages/outbox/1.md", None, None)
                .is_err());

            // PDF read either extracts text (if pdftotext is installed) or hints the .typ source.
            if let Err(err) = ctx.read_file("attachments/progress-report.pdf", None, None) {
                assert!(
                    err.to_string()
                        .contains("chamber/reports/progress-report.typ"),
                    "unexpected pdf error: {err}"
                );
            }
        }

        // Discuss Visitor is completely isolated from chamber workspace & chat files.
        let visitor = ProjectContext::with_project_dirs(chamber.clone(), "fugu".into(), vec![repo])
            .with_access(false, false);
        let v_brief = visitor.build_hot_brief(false, false);
        assert!(!v_brief.contains("## Chamber Workspace & Chat Files"));
        assert!(!v_brief.contains("spec.md"));
        assert!(visitor
            .read_file("attachments/spec.md", None, None)
            .is_err());
        assert!(visitor
            .read_file("/api/chambers/fugu/files/spec.md", None, None)
            .is_err());
        assert!(visitor
            .read_file("chamber/reports/progress-report.typ", None, None)
            .is_err());
        assert!(visitor
            .search_files("PR #62 merged", None)
            .unwrap()
            .is_empty());

        // Regression: nested `<chamber>/repo` attached as a project root must
        // keep enforcing `.gitignore`, and attached project paths under
        // `chamber/...` must never be shadowed by the workspace namespace!
        let nested_repo = chamber.join("repo");
        std::fs::create_dir_all(nested_repo.join("chamber/src")).unwrap();
        git(&nested_repo, &["init", "-b", "main"]);
        std::fs::write(nested_repo.join(".gitignore"), "ignored-secret.txt\n").unwrap();
        std::fs::write(
            nested_repo.join("ignored-secret.txt"),
            "GITIGNORED_REPO_SECRET",
        )
        .unwrap();
        std::fs::write(
            nested_repo.join("chamber/src/lib.rs"),
            "pub fn project_chamber_mod() {}\n",
        )
        .unwrap();
        let nested_ctx =
            ProjectContext::with_project_dirs(chamber, "cloned".into(), vec![nested_repo])
                .with_access(false, true);
        let nested_brief = nested_ctx.build_hot_brief(false, true);
        assert!(
            !nested_brief.contains("ignored-secret.txt"),
            "{nested_brief}"
        );
        assert!(nested_ctx
            .read_file("chamber/repo/ignored-secret.txt", None, None)
            .is_err());
        assert!(nested_ctx
            .read_file("repo/ignored-secret.txt", None, None)
            .is_err());
        assert!(nested_ctx
            .search_files("GITIGNORED_REPO_SECRET", None)
            .unwrap()
            .is_empty());
        let shadowed = nested_ctx
            .read_file("chamber/src/lib.rs", None, None)
            .unwrap();
        assert!(shadowed.content.contains("project_chamber_mod"));
    }

    #[test]
    fn secret_path_filter_blocks_worker_agent_profile_configs() {
        assert!(is_secret_path(Path::new("cryohub-agents.toml")));
        assert!(is_secret_path(Path::new("configs/cryohub-agents.toml.bak")));
        assert!(is_secret_path(Path::new(".cryohub-agents.toml.tmp-1")));
    }
}
