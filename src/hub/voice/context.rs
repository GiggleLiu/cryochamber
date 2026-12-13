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

use anyhow::{bail, Context, Result};
use ignore::gitignore::{Gitignore, GitignoreBuilder};
use ignore::WalkBuilder;

const MAX_HOT_BRIEF_CHARS: usize = 16_000;
const MAX_TREE_ENTRIES: usize = 120;
const MAX_LIST_ENTRIES: usize = 120;
const MAX_SEARCH_HITS: usize = 30;
const MAX_SEARCH_FILE_BYTES: u64 = 512 * 1024;
const MAX_READ_LINES: usize = 200;
const MAX_READ_CHARS: usize = 8_000;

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

/// File extensions that commonly carry private keys or keystores.
const BLOCKED_EXTENSIONS: &[&str] = &["pem", "key", "p12", "pfx", "jks", "keystore", "kdbx"];

#[derive(Debug, Clone)]
pub struct ProjectRoot {
    /// Display label used to disambiguate when multiple `project_dirs` exist.
    pub label: String,
    /// Canonicalized absolute path on disk.
    pub root: PathBuf,
}

#[derive(Debug, Clone)]
pub struct ProjectContext {
    pub chamber_dir: PathBuf,
    pub chamber_name: String,
    pub roots: Vec<ProjectRoot>,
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
        Self {
            chamber_dir,
            chamber_name,
            roots,
        }
    }

    /// Build the Tier 1 Hot Project Brief loaded into the realtime model's
    /// system instructions when the call connects.
    ///
    /// `include_private_chamber_docs` must only be `true` for owner sessions;
    /// guest invites never receive `plan.md` or `NOTES.md`.
    pub fn build_hot_brief(&self, include_private_chamber_docs: bool) -> String {
        let mut out = String::new();
        out.push_str(&format!("# Project Room: {}\n\n", self.chamber_name));

        if include_private_chamber_docs {
            if let Some(plan) = read_trimmed_file(&self.chamber_dir.join("plan.md"), 3_000) {
                out.push_str("## Chamber Plan (plan.md)\n");
                out.push_str(&plan);
                out.push_str("\n\n");
            }

            if let Some(notes) = read_trimmed_file(&self.chamber_dir.join("NOTES.md"), 2_500) {
                out.push_str("## Agent Notes (NOTES.md)\n");
                out.push_str(&notes);
                out.push_str("\n\n");
            }
        }

        let recent = self.format_recent_room(8, 2_500);
        if !recent.is_empty() {
            out.push_str("## Recent Room Timeline\n");
            out.push_str(&recent);
            out.push_str("\n\n");
        }

        if self.roots.is_empty() {
            if include_private_chamber_docs {
                out.push_str(
                    "## Attached Project Codebases\nNone attached yet. You can still discuss the chamber plan, notes, and room history, or search the web.\n",
                );
            } else {
                out.push_str(
                    "## Attached Project Codebases\nNone attached yet. You can still discuss the recent room history or search the web.\n",
                );
            }
        } else {
            out.push_str("## Attached Project Codebases (Read-Only)\n");
            let per_root_doc = (4_500 / self.roots.len()).max(1_000);
            for pr in &self.roots {
                out.push_str(&format!("\n### Codebase: {}\n", pr.label));
                for doc in ["README.md", "CLAUDE.md", "AGENTS.md"] {
                    if let Ok(Some((_, resolved))) = check_contained_file(pr, Path::new(doc), false)
                    {
                        if let Some(text) = read_trimmed_file(&resolved, per_root_doc / 2) {
                            out.push_str(&format!("#### {doc}\n{text}\n\n"));
                        }
                    }
                }
                let tree =
                    walk_tree_entries(&pr.root, &pr.root, 3, MAX_TREE_ENTRIES / self.roots.len());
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
            for entry in walk_tree_entries(&pr.root, &pr.root, 2, 40) {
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

    /// Tier 2 tool: list files under an attached project directory.
    pub fn list_files(&self, subdir: Option<&str>, max_depth: usize) -> Result<String> {
        if self.roots.is_empty() {
            return Ok("No project directories are attached to this room.".to_string());
        }
        let depth = max_depth.clamp(1, 5);
        let mut lines = Vec::new();

        if let Some(sub) = subdir.map(str::trim).filter(|s| !s.is_empty() && *s != ".") {
            let (pr, target) = self.resolve_dir(sub)?;
            let target_rel = target
                .strip_prefix(&pr.root)
                .unwrap_or(Path::new(""))
                .display()
                .to_string();
            for rel in walk_tree_entries(&pr.root, &target, depth, MAX_LIST_ENTRIES) {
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
        } else {
            let per_root = (MAX_LIST_ENTRIES / self.roots.len()).max(20);
            for pr in &self.roots {
                for rel in walk_tree_entries(&pr.root, &pr.root, depth, per_root) {
                    if self.roots.len() > 1 {
                        lines.push(format!("{}/{rel}", pr.label));
                    } else {
                        lines.push(rel);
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

    /// Tier 2 tool: fast case-insensitive substring search across project dirs.
    pub fn search_files(&self, query: &str, path_filter: Option<&str>) -> Result<Vec<SearchHit>> {
        let needle = query.trim();
        if needle.is_empty() {
            bail!("search query is empty");
        }
        if self.roots.is_empty() {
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
                // Always validate canonical containment, secret policy, and
                // .gitignore before reading so symlinks cannot escape the root.
                let Ok(Some((display_path, resolved))) =
                    check_contained_file(pr, rel, self.roots.len() > 1)
                else {
                    continue;
                };
                if let Some(ref flt) = filter_lower {
                    if !display_path.to_ascii_lowercase().contains(flt) {
                        continue;
                    }
                }
                let Ok(meta) = std::fs::metadata(&resolved) else {
                    continue;
                };
                if meta.len() > MAX_SEARCH_FILE_BYTES {
                    continue;
                }
                let Ok(bytes) = std::fs::read(&resolved) else {
                    continue;
                };
                if is_probably_binary(&bytes) {
                    continue;
                }
                let Ok(text) = std::str::from_utf8(&bytes) else {
                    continue;
                };
                for (idx, line) in text.lines().enumerate() {
                    if line.to_ascii_lowercase().contains(&needle_lower) {
                        hits.push(SearchHit {
                            display_path: display_path.clone(),
                            line_number: idx + 1,
                            line_text: truncate_chars(line.trim(), 200),
                        });
                        if hits.len() >= MAX_SEARCH_HITS {
                            return Ok(hits);
                        }
                    }
                }
            }
        }
        Ok(hits)
    }

    /// Tier 2 tool: read a bounded slice of a project file safely.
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
        if meta.len() > 2 * 1024 * 1024 {
            bail!("{display_path} is larger than 2 MiB; search for specific lines instead");
        }
        let bytes = std::fs::read(&resolved).with_context(|| format!("reading {display_path}"))?;
        if is_probably_binary(&bytes) {
            bail!("{display_path} appears to be a binary file");
        }
        let text = String::from_utf8(bytes)
            .with_context(|| format!("{display_path} is not valid UTF-8"))?;
        let lines: Vec<&str> = text.lines().collect();
        let total_lines = lines.len();
        if total_lines == 0 {
            return Ok(FileSlice {
                display_path,
                start_line: 1,
                end_line: 0,
                total_lines: 0,
                content: String::new(),
                truncated: false,
            });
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

        Ok(FileSlice {
            display_path,
            start_line: start,
            end_line: actual_end,
            total_lines,
            content,
            truncated,
        })
    }

    /// Read chamber-level context (`plan`, `notes`, `todos`, or `recent_messages`).
    ///
    /// Non-owner sessions may only read `recent_messages`; `plan`, `notes`, and
    /// `todos` are owner-only working state.
    pub fn read_chamber_doc(
        &self,
        kind: &str,
        include_private_chamber_docs: bool,
    ) -> Result<String> {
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
                if !include_private_chamber_docs {
                    bail!("permission denied: chamber todos are owner-only");
                }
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

    fn format_recent_room(&self, limit: usize, max_chars: usize) -> String {
        let msgs = crate::chamber_status::messages(&self.chamber_dir);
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
            let snippet = truncate_chars(m.body.trim(), 400);
            out.push_str(&format!(
                "- [{}] {}{}: {}\n",
                m.timestamp, m.from, tag, snippet
            ));
        }
        truncate_chars(&out, max_chars)
    }

    fn resolve_dir(&self, req_dir: &str) -> Result<(&ProjectRoot, PathBuf)> {
        let cleaned = sanitize_relative_path(req_dir)?;
        for pr in &self.roots {
            if cleaned == Path::new(&pr.label) {
                return Ok((pr, pr.root.clone()));
            }
            if let Some(stripped) = strip_root_label(&cleaned, &pr.label) {
                if let Some(resolved) = check_contained_dir(pr, &stripped) {
                    return Ok((pr, resolved));
                }
            }
            if let Some(resolved) = check_contained_dir(pr, &cleaned) {
                return Ok((pr, resolved));
            }
        }
        bail!("directory not found or not accessible: {req_dir}")
    }

    fn resolve_readable_file(&self, req_path: &str) -> Result<(String, PathBuf)> {
        if self.roots.is_empty() {
            bail!("no project directories are attached to this room");
        }
        let cleaned = sanitize_relative_path(req_path)?;
        if is_secret_path(&cleaned) {
            bail!("access denied: {req_path} is blocked by secret-file policy");
        }

        // First try explicit `<label>/...` prefix when multiple roots exist.
        for pr in &self.roots {
            if let Some(stripped) = strip_root_label(&cleaned, &pr.label) {
                if let Some(found) = check_contained_file(pr, &stripped, self.roots.len() > 1)? {
                    return Ok(found);
                }
            }
        }

        // Next try directly inside each root.
        for pr in &self.roots {
            if let Some(found) = check_contained_file(pr, &cleaned, self.roots.len() > 1)? {
                return Ok(found);
            }
        }

        bail!("file not found or outside project directories: {req_path}")
    }
}

fn check_contained_dir(pr: &ProjectRoot, rel: &Path) -> Option<PathBuf> {
    if is_secret_path(rel) {
        return None;
    }
    let candidate = pr.root.join(rel);
    let resolved = candidate.canonicalize().ok()?;
    if !resolved.starts_with(&pr.root) || !resolved.is_dir() {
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

/// Evaluate `.gitignore`, `.git/info/exclude`, and global gitignore rules
/// matching [`make_walker`]'s policy for a direct file or directory access.
fn is_gitignored(root: &Path, path: &Path, is_dir: bool) -> bool {
    if !path.starts_with(root) || path == root {
        return false;
    }
    let repo_root = root
        .ancestors()
        .find(|anc| anc.join(".git").exists())
        .map(Path::to_path_buf);
    let base = repo_root.as_deref().unwrap_or(root);

    let mut builder = GitignoreBuilder::new(base);
    if let Some(ref gr) = repo_root {
        let exclude = gr.join(".git").join("info").join("exclude");
        if let Ok(text) = std::fs::read_to_string(&exclude) {
            for line in text.lines() {
                let _ = builder.add_line(None, line);
            }
        }
    }

    // Collect directories from `base` down to `path.parent()` in outer-to-inner
    // order so deeper `.gitignore` files take precedence over shallower ones.
    let target_dir = if is_dir {
        path
    } else {
        path.parent().unwrap_or(root)
    };
    let mut dirs = Vec::new();
    for anc in target_dir.ancestors() {
        dirs.push(anc);
        if anc == base {
            break;
        }
    }
    dirs.reverse();
    for dir in dirs {
        let gi_file = dir.join(".gitignore");
        if gi_file.is_file() {
            let _ = builder.add(gi_file);
        }
    }

    if let Ok(gi) = builder.build() {
        match gi.matched_path_or_any_parents(path, is_dir) {
            ignore::Match::Ignore(_) => return true,
            ignore::Match::Whitelist(_) => return false,
            ignore::Match::None => {}
        }
    }

    let (global_gi, _) = Gitignore::global();
    global_gi
        .matched_path_or_any_parents(path, is_dir)
        .is_ignore()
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
    if lower.starts_with(".env.") || lower.starts_with("id_rsa") || lower.starts_with("id_ed25519")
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
        if entry.file_type().is_some_and(|ft| ft.is_symlink()) {
            let Ok(resolved) = entry.path().canonicalize() else {
                continue;
            };
            if !resolved.starts_with(boundary_root) {
                continue;
            }
            let resolved_rel = resolved.strip_prefix(boundary_root).unwrap_or(rel);
            if is_secret_path(resolved_rel)
                || is_gitignored(boundary_root, &resolved, resolved.is_dir())
            {
                continue;
            }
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
