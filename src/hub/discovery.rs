//! Chamber discovery for Cryohub.
//!
//! Product discovery is registry-only: Cryohub shows chambers remembered by
//! `cryo start` or created through the hub. Workspace scanning remains as a
//! test/helper mode for route tests that need isolated chamber indexes.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// Encode a canonicalized absolute path as a URL-safe chamber id.
pub fn encode_id(path: &Path) -> String {
    urlencoding::encode(&path.to_string_lossy()).into_owned()
}

/// Decode a chamber id back to an absolute path.
pub fn decode_id(id: &str) -> Option<PathBuf> {
    // Validate that all % sequences are valid hex pairs
    let mut chars = id.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '%' {
            let hex1 = chars.next()?;
            let hex2 = chars.next()?;
            if !hex1.is_ascii_hexdigit() || !hex2.is_ascii_hexdigit() {
                return None;
            }
        }
    }
    urlencoding::decode(id)
        .ok()
        .map(|s| PathBuf::from(s.into_owned()))
}

/// Reduce a chamber reference to the one form the index keys on: the
/// percent-encoded id produced by [`encode_id`].
///
/// A chamber may be named in two ways — the encoded index id
/// (`%2Fhome%2Fme%2Falpha`) or the plain decoded path (`/home/me/alpha`) — and
/// invite scopes are written by hand on the CLI, so both reach the server.
/// Every scope comparison runs through this function, so an invite cannot end
/// up passing the route guard while its chamber is missing from the list and
/// its SSE stream.
///
/// Inputs that are neither (a bare name like `alpha`, used in unit tests) map
/// to themselves: `encode_id` only escapes characters a plain name lacks.
pub fn canonical_scope(reference: &str) -> String {
    if let Some(path) = decode_id(reference) {
        let re_encoded = encode_id(&path);
        // Already canonical: decoding then re-encoding is the identity.
        if re_encoded == reference {
            return re_encoded;
        }
    }
    encode_id(Path::new(reference))
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct ChamberEntry {
    pub id: String,
    pub name: String,
    pub path: PathBuf,
    pub path_hint: Option<String>,
    pub config_error: Option<String>,
    pub running: bool,
    pub agent_running: bool,
    pub session: Option<u32>,
    pub next_wake: Option<String>,
    pub next_wake_display: Option<String>,
    pub wake_imminent: bool,
    pub has_open_question: bool,
    pub has_missed_call: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub latest_missed_call: Option<crate::call_request::MissedCallSummary>,
    pub open_feedback_count: u64,
    pub task: Option<String>,
    pub last_message_preview: Option<String>,
    pub completed: bool,
    /// Hub display state carried from the registry: archived chambers fold into
    /// the dashboard's "Archived" section and cannot be launched until
    /// unarchived. Not a runtime field — `populate_runtime` leaves it untouched.
    pub archived: bool,
    /// Retained open directory pin captured at discovery time (holding an open
    /// non-following `O_DIRECTORY` FD so the kernel cannot recycle the inode
    /// across deletion/recreation). Discovery never publishes an entry without
    /// a valid pin; mutating handlers fail closed if absent (Round 80 P1-1).
    #[serde(skip)]
    pub dir_pin: Option<crate::lifecycle::ChamberDirPin>,
    /// Retained open workspace root pin captured alongside `dir_pin`, required
    /// before any managed chamber deletion (Round 80 P1-1).
    #[serde(skip)]
    pub workspace_pin: Option<crate::lifecycle::ChamberDirPin>,
    /// Chamber generation fingerprint captured at discovery time so in-flight
    /// sends/uploads/edits queued across a reset fail with 409 Conflict
    /// (Round 79 P2-5, Round 80 P1-1).
    #[serde(skip)]
    pub generation: Option<String>,
}

impl ChamberEntry {
    pub fn dir_id(&self) -> Option<(u64, u64)> {
        self.dir_pin.as_ref().and_then(|p| p.dir_id())
    }
}

/// A map from chamber id → entry.
pub type ChamberIndex = BTreeMap<String, ChamberEntry>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DiscoveryOptions {
    pub scan_workspace: bool,
    pub include_registry: bool,
}

impl DiscoveryOptions {
    pub fn all_chambers() -> Self {
        Self {
            scan_workspace: false,
            include_registry: true,
        }
    }

    pub fn local_only() -> Self {
        Self {
            scan_workspace: true,
            include_registry: false,
        }
    }
}

/// Scan `<dir>/*` for chambers. A subdirectory is treated as a chamber
/// only if it contains a `cryo.toml`; chambers with a malformed
/// `cryo.toml` are still listed and tagged with `config_error` so the
/// operator can see what's broken. Subdirectories without any
/// `cryo.toml` (e.g. a stray `messages/` or unrelated folder) are
/// skipped entirely. Runtime fields (`running`, `session`, `next_wake`,
/// `has_open_question`) are filled in by `populate_runtime`, not here.
pub fn scan_workspace(dir: &Path) -> ChamberIndex {
    scan_workspace_checked(dir).0
}

/// Detailed outcome of [`discover_with_options_detailed`] preserving exact
/// per-chamber uncertainty and the lock-held post-repair registry fingerprint
/// so partial refreshes never resurrect deliberately forgotten chambers and
/// registry polls advance strictly to the snapshot actually discovered
/// (Round 81 P2-6, P2-7).
pub struct DiscoveryOutcome {
    pub index: ChamberIndex,
    pub had_error: bool,
    pub unknown_missing: bool,
    pub uncertain_paths: std::collections::HashSet<PathBuf>,
    pub registry_fingerprint: Option<u64>,
}

fn scan_workspace_checked(
    dir: &Path,
) -> (ChamberIndex, bool, bool, std::collections::HashSet<PathBuf>) {
    let mut out = ChamberIndex::new();
    let mut uncertain = std::collections::HashSet::new();
    let workspace_pin = match crate::lifecycle::ChamberDirPin::capture(dir) {
        Ok(pin) => pin,
        Err(err) => {
            let is_absent = err
                .chain()
                .filter_map(|c| c.downcast_ref::<std::io::Error>())
                .any(crate::lifecycle::is_confirmed_dir_absence_or_type_mismatch);
            return (out, !is_absent, !is_absent, uncertain);
        }
    };
    let rd = match std::fs::read_dir(workspace_pin.canonical_path()) {
        Ok(rd) => rd,
        Err(err) => {
            let err_flag = !crate::lifecycle::is_confirmed_dir_absence_or_type_mismatch(&err);
            return (out, err_flag, err_flag, uncertain);
        }
    };
    let mut had_error = false;
    let mut unknown_missing = false;
    for entry_res in rd {
        let entry = match entry_res {
            Ok(e) => e,
            Err(_) => {
                had_error = true;
                unknown_missing = true;
                continue;
            }
        };
        if entry
            .file_name()
            .to_str()
            .is_some_and(|n| n.starts_with(".cryo-del-"))
        {
            continue;
        }
        let path = entry.path();
        let Ok(ft) = entry.file_type() else {
            had_error = true;
            uncertain.insert(path.canonicalize().unwrap_or(path));
            continue;
        };
        if !ft.is_dir() {
            continue;
        }
        let Ok(dir_pin) = crate::lifecycle::ChamberDirPin::capture(&path) else {
            had_error = true;
            uncertain.insert(path.canonicalize().unwrap_or(path));
            continue;
        };
        let canonical = dir_pin.canonical_path().to_path_buf();
        let config_error = match crate::lifecycle::load_chamber_config_coordinated(&dir_pin, false)
        {
            Ok(crate::lifecycle::CoordinatedConfigRead::Loaded(_)) => None,
            Ok(crate::lifecycle::CoordinatedConfigRead::ConfigError(err)) => Some(err),
            Ok(crate::lifecycle::CoordinatedConfigRead::ConfirmedAbsent) => continue,
            Ok(crate::lifecycle::CoordinatedConfigRead::ContendedOrUncertain) | Err(_) => {
                had_error = true;
                uncertain.insert(canonical);
                continue;
            }
        };
        let Ok(generation) = crate::lifecycle::chamber_generation_checked(&canonical) else {
            had_error = true;
            uncertain.insert(canonical);
            continue;
        };
        let name = chamber_display_name(&canonical);
        let id = encode_id(&canonical);
        out.insert(
            id.clone(),
            ChamberEntry {
                id,
                name,
                path: canonical,
                path_hint: None,
                config_error,
                running: false,
                agent_running: false,
                session: None,
                next_wake: None,
                next_wake_display: None,
                wake_imminent: false,
                has_open_question: false,
                has_missed_call: false,
                latest_missed_call: None,
                open_feedback_count: 0,
                task: None,
                last_message_preview: None,
                completed: false,
                archived: false,
                dir_pin: Some(dir_pin),
                workspace_pin: Some(workspace_pin.clone()),
                generation: Some(generation),
            },
        );
    }
    (out, had_error, unknown_missing, uncertain)
}

fn chamber_display_name(path: &Path) -> String {
    if path.file_name().is_some_and(|name| name == ".cryo") {
        if let Some(parent_name) = path
            .parent()
            .and_then(|parent| parent.file_name())
            .map(|name| name.to_string_lossy().into_owned())
        {
            return parent_name;
        }
    }
    path.file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "(unknown)".into())
}

enum RegistryEntryLookup {
    Entry(Box<ChamberEntry>),
    Absent,
    Error,
}

fn registry_entry_for_path(
    workspace: &Path,
    workspace_pin: Option<&crate::lifecycle::ChamberDirPin>,
    path: PathBuf,
) -> RegistryEntryLookup {
    let dir_pin = match crate::lifecycle::ChamberDirPin::capture(&path) {
        Ok(pin) => pin,
        Err(err) => {
            let is_absent = err
                .chain()
                .filter_map(|c| c.downcast_ref::<std::io::Error>())
                .any(crate::lifecycle::is_confirmed_dir_absence_or_type_mismatch);
            return if is_absent {
                RegistryEntryLookup::Absent
            } else {
                RegistryEntryLookup::Error
            };
        }
    };
    let canonical = dir_pin.canonical_path().to_path_buf();
    let config_error = match crate::lifecycle::load_chamber_config_coordinated(&dir_pin, false) {
        Ok(crate::lifecycle::CoordinatedConfigRead::Loaded(_)) => None,
        Ok(crate::lifecycle::CoordinatedConfigRead::ConfigError(err)) => Some(err),
        Ok(crate::lifecycle::CoordinatedConfigRead::ConfirmedAbsent) => {
            return RegistryEntryLookup::Absent;
        }
        Ok(crate::lifecycle::CoordinatedConfigRead::ContendedOrUncertain) | Err(_) => {
            return RegistryEntryLookup::Error;
        }
    };
    let Ok(generation) = crate::lifecycle::chamber_generation_checked(&canonical) else {
        return RegistryEntryLookup::Error;
    };
    let under_workspace = canonical.starts_with(workspace);
    if under_workspace && workspace_pin.is_none() {
        return RegistryEntryLookup::Error;
    }
    let name = chamber_display_name(&canonical);
    let id = encode_id(&canonical);
    let path_hint = if under_workspace {
        None
    } else {
        canonical.parent().map(|p| p.display().to_string())
    };
    RegistryEntryLookup::Entry(Box::new(ChamberEntry {
        id,
        name,
        path: canonical,
        path_hint,
        config_error,
        running: false,
        agent_running: false,
        session: None,
        next_wake: None,
        next_wake_display: None,
        wake_imminent: false,
        has_open_question: false,
        has_missed_call: false,
        latest_missed_call: None,
        open_feedback_count: 0,
        task: None,
        last_message_preview: None,
        completed: false,
        archived: false,
        dir_pin: Some(dir_pin),
        workspace_pin: workspace_pin.cloned(),
        generation: Some(generation),
    }))
}

fn merge_registry(
    workspace: &Path,
    idx: &mut ChamberIndex,
    unknown_missing: &mut bool,
    uncertain_paths: &mut std::collections::HashSet<PathBuf>,
) -> (bool, Option<u64>) {
    let listing = match crate::registry::list_checked_detailed() {
        Ok(res) => res,
        Err(err) => {
            eprintln!("[hub] failed to read chamber registry during discovery: {err:#}");
            *unknown_missing = true;
            return (true, None);
        }
    };
    let mut had_error = listing.had_error;
    if listing.unknown_missing {
        *unknown_missing = true;
    }
    uncertain_paths.extend(listing.uncertain_paths);
    let workspace_pin = crate::lifecycle::ChamberDirPin::capture(workspace).ok();
    let workspace_canon = workspace_pin
        .as_ref()
        .map(|p| p.canonical_path().to_path_buf())
        .unwrap_or_else(|| {
            workspace
                .canonicalize()
                .unwrap_or_else(|_| workspace.to_path_buf())
        });
    for registered in listing.entries {
        let archived = registered.archived;
        let path = PathBuf::from(registered.dir);
        match registry_entry_for_path(&workspace_canon, workspace_pin.as_ref(), path.clone()) {
            RegistryEntryLookup::Entry(mut entry) => {
                entry.archived = archived;
                idx.entry(entry.id.clone()).or_insert(*entry);
            }
            RegistryEntryLookup::Absent => {}
            RegistryEntryLookup::Error => {
                had_error = true;
                uncertain_paths.insert(path.canonicalize().unwrap_or(path));
            }
        }
    }
    (had_error, listing.post_repair_fingerprint)
}

/// Fill in runtime fields on each entry from its on-disk state.
pub fn populate_runtime(idx: &mut ChamberIndex) {
    for entry in idx.values_mut() {
        let overview = crate::chamber_status::overview(&entry.path);
        entry.running = overview.running;
        entry.agent_running = overview.agent_running;
        entry.session = overview.session;
        entry.next_wake = overview.next_wake;
        entry.next_wake_display = overview.next_wake_display;
        entry.wake_imminent = overview.wake_imminent;
        entry.has_open_question = overview.has_open_question;
        entry.has_missed_call = overview.has_missed_call;
        entry.latest_missed_call = overview.latest_missed_call;
        entry.open_feedback_count = entry
            .dir_pin
            .as_ref()
            .and_then(|pin| crate::feedback::FeedbackFile::load_in_pin(pin).ok())
            .map(|items| {
                items
                    .iter()
                    .filter(|i| i.status == crate::feedback::FeedbackStatus::Open)
                    .count() as u64
            })
            .unwrap_or(0);
        entry.task = overview.task;
        entry.last_message_preview = overview.last_message_preview;
        entry.completed = overview.completed;
    }
}

/// One-shot product discovery: read the registry and populate runtime fields.
pub fn discover(workspace: &Path) -> ChamberIndex {
    discover_with_options(workspace, DiscoveryOptions::all_chambers())
}

pub fn discover_with_options(workspace: &Path, options: DiscoveryOptions) -> ChamberIndex {
    discover_with_options_detailed(workspace, options).index
}

/// Like [`discover_with_options`], returning `(index, registry_had_error)`.
pub fn discover_with_options_checked(
    workspace: &Path,
    options: DiscoveryOptions,
) -> (ChamberIndex, bool) {
    let outcome = discover_with_options_detailed(workspace, options);
    (outcome.index, outcome.had_error)
}

fn discover_pass(workspace: &Path, options: DiscoveryOptions) -> DiscoveryOutcome {
    // Reap any verified `.cryo-del-*.json` managed-deletion tombstones in the
    // Hub workspace regardless of whether workspace chamber scanning is enabled
    // (production `all_chambers()` sets `scan_workspace: false`) (Round 86 P2-1).
    if let Ok(workspace_pin) = crate::lifecycle::ChamberDirPin::capture(workspace) {
        let _ = workspace_pin.reap_pending_deletion_tombstones();
    }
    let (mut idx, mut had_error, mut unknown_missing, mut uncertain_paths) =
        if options.scan_workspace {
            scan_workspace_checked(workspace)
        } else {
            (
                ChamberIndex::new(),
                false,
                false,
                std::collections::HashSet::new(),
            )
        };
    let mut registry_fingerprint = None;
    if options.include_registry {
        let (reg_err, reg_fp) = merge_registry(
            workspace,
            &mut idx,
            &mut unknown_missing,
            &mut uncertain_paths,
        );
        if reg_err {
            had_error = true;
        }
        registry_fingerprint = reg_fp;
    }
    populate_runtime(&mut idx);
    DiscoveryOutcome {
        index: idx,
        had_error,
        unknown_missing,
        uncertain_paths,
        registry_fingerprint,
    }
}

/// Full discovery pass returning exact per-chamber uncertainty and the
/// lock-held post-repair registry fingerprint. When uncertain candidates
/// include a crashed `cryo.toml` CAS isolation directory, performs non-blocking
/// descriptor-anchored recovery outside `.registry.lock` and re-runs discovery
/// once so cold Hub restarts self-heal immediately without ever clobbering a
/// live settings writer (Round 81 P2-6, P2-7, Round 82 P2-2).
pub fn discover_with_options_detailed(
    workspace: &Path,
    options: DiscoveryOptions,
) -> DiscoveryOutcome {
    let outcome = discover_pass(workspace, options);
    if !outcome.uncertain_paths.is_empty() {
        let mut recovered_any = false;
        for path in &outcome.uncertain_paths {
            if crate::lifecycle::try_recover_chamber_config_cas_nonblocking(path).unwrap_or(false) {
                recovered_any = true;
            }
        }
        if recovered_any {
            return discover_pass(workspace, options);
        }
    }
    outcome
}

#[cfg(test)]
#[path = "../unit_tests/hub/discovery.rs"]
mod tests;
