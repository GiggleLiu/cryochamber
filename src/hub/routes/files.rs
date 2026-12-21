//! Chamber attachments over HTTP: uploads land in
//! `<chamber>/messages/attachments/` and downloads are confined to that directory.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::{
    body::Body,
    extract::{Multipart, Path as AxumPath, Query, State},
    http::{header, StatusCode},
    response::{IntoResponse, Json, Response},
};
use serde::Deserialize;
use serde_json::json;
use tokio_util::io::ReaderStream;

use crate::attachments::{resolve_local_attachment, ATTACHMENTS_SUBDIR};
use crate::hub::mime::mime_for;
use crate::hub::state::AppState;

pub(crate) struct UploadError(Box<Response>);

impl From<Response> for UploadError {
    fn from(response: Response) -> Self {
        Self(Box::new(response))
    }
}

impl IntoResponse for UploadError {
    fn into_response(self) -> Response {
        *self.0
    }
}

pub const MAX_ATTACHMENT_BYTES: usize = 25 * 1024 * 1024;

/// How much a single chamber's attachments directory may hold before further
/// uploads are refused with 507. The per-file cap bounds one request; this
/// bounds the total a leaked invite can accumulate.
pub const MAX_ATTACHMENTS_DIR_BYTES: u64 = 200 * 1024 * 1024;

/// How many uploads may be handled at once, process-wide.
///
/// Every upload buffers up to 25 MB and then touches the disk. Without a bound,
/// a handful of parallel requests from one authenticated client can pin memory
/// and stall the runtime — the per-request body limit does not constrain
/// aggregate use.
const MAX_CONCURRENT_UPLOADS: usize = 2;

#[cfg(test)]
type UploadStoreTestHook = (
    Arc<tokio::sync::Notify>,
    Arc<tokio::sync::Notify>,
    Arc<std::sync::atomic::AtomicBool>,
);

#[cfg(test)]
static TEST_UPLOAD_STORE_HOOKS: std::sync::LazyLock<
    std::sync::Mutex<std::collections::HashMap<PathBuf, UploadStoreTestHook>>,
> = std::sync::LazyLock::new(|| std::sync::Mutex::new(std::collections::HashMap::new()));

#[cfg(test)]
static TEST_UPLOAD_SLOTS_OVERRIDES: std::sync::LazyLock<
    std::sync::Mutex<std::collections::HashMap<PathBuf, Arc<tokio::sync::Semaphore>>>,
> = std::sync::LazyLock::new(|| std::sync::Mutex::new(std::collections::HashMap::new()));

pub(crate) fn upload_slots() -> &'static Arc<tokio::sync::Semaphore> {
    static SLOTS: std::sync::OnceLock<Arc<tokio::sync::Semaphore>> = std::sync::OnceLock::new();
    SLOTS.get_or_init(|| Arc::new(tokio::sync::Semaphore::new(MAX_CONCURRENT_UPLOADS)))
}

/// Reduce a client-supplied filename to a single safe path segment: keep
/// `[A-Za-z0-9._-]`, replace everything else with `_`, strip leading dots
/// (no dotfiles, no `..`). Never returns an empty string.
pub fn safe_name(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let cleaned = cleaned.trim_start_matches('.').to_string();
    if cleaned.is_empty() {
        "attachment".into()
    } else {
        cleaned
    }
}

fn attachments_dir(chamber: &Path) -> PathBuf {
    chamber.join(ATTACHMENTS_SUBDIR)
}

/// The canonicalized attachments directory, or `None` if it is missing, is
/// itself a symlink, or resolves outside the chamber.
///
/// Same shape as [`crate::attachments::resolve_local_attachment`]: resolve
/// first, then require containment. `symlink_metadata` is what catches a
/// swapped-out directory — `canonicalize` alone would cheerfully follow it and
/// then report a perfectly "contained" path outside the chamber.
fn contained_attachments_dir(chamber: &Path) -> Option<PathBuf> {
    let dir = attachments_dir(chamber);
    if std::fs::symlink_metadata(&dir)
        .ok()?
        .file_type()
        .is_symlink()
    {
        return None;
    }
    let root = chamber.canonicalize().ok()?;
    let resolved = dir.canonicalize().ok()?;
    resolved.starts_with(&root).then_some(resolved)
}

/// The canonical path of `name` inside the (already canonicalized) attachments
/// directory, if it really is a regular file inside it. A symlink pointing at
/// `../../cryo.toml` resolves outside `root` and is rejected here.
fn contained_file(root: &Path, name: &str) -> Option<PathBuf> {
    let resolved = root.join(name).canonicalize().ok()?;
    if !resolved.starts_with(root) {
        return None;
    }
    resolved.is_file().then_some(resolved)
}

/// Maximum subdirectory depth inspected when accounting attachment storage quota.
const MAX_ATTACHMENTS_SCAN_DEPTH: usize = 4;

/// Apparent size of the attachments directory via descriptor-relative fallible
/// traversal (ignoring symlinks and failing closed on unreadable entries or
/// nesting beyond [`MAX_ATTACHMENTS_SCAN_DEPTH`]) (Round 67 P3-5, Round 79 P3-3).
fn attachments_bytes_in_pin(att_pin: &crate::lifecycle::ChamberDirPin) -> anyhow::Result<u64> {
    att_pin.total_regular_bytes_recursive(MAX_ATTACHMENTS_SCAN_DEPTH)
}

#[cfg(test)]
fn attachments_bytes(dir: &Path) -> u64 {
    crate::lifecycle::ChamberDirPin::capture(dir)
        .and_then(|pin| attachments_bytes_in_pin(&pin))
        .unwrap_or(0)
}

/// Write `bytes` to `<chamber>/messages/attachments/<stored>` strictly anchored
/// to the pre-upload chamber identity (`expected_dir_id`, `expected_gen`) via
/// [`crate::lifecycle::PinnedChamberWriteGuard`] + `.attachments.lock` so an
/// upload waiting on permits or multipart streaming can never recreate a
/// deleted chamber, adopt a replacement, or publish across a chamber reset
/// (Round 78 P2-4, Round 79 P2-5, P3-3).
fn store_attachment_pinned(
    dir_pin: &crate::lifecycle::ChamberDirPin,
    expected_gen: &str,
    stored: &str,
    bytes: &[u8],
) -> Result<(), StatusCode> {
    let guard = crate::lifecycle::PinnedChamberWriteGuard::acquire_from_pin(dir_pin, expected_gen)
        .map_err(|e| crate::hub::routes::chamber::HubError::from(e).status)?;
    let canonical = guard.dir_pin.canonical_path();
    let _att_lock = crate::persistence::FileLock::lock_exclusive_in_existing_dir_distinct_from(
        canonical,
        &canonical.join(".cryo").join(".attachments.lock"),
        guard.reset_lock(),
    )
    .map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            StatusCode::CONFLICT
        } else {
            StatusCode::INTERNAL_SERVER_ERROR
        }
    })?;
    guard
        .verify_after("under attachment lock before storing attachment")
        .map_err(|e| crate::hub::routes::chamber::HubError::from(e).status)?;
    let messages_pin = guard
        .dir_pin
        .open_or_create_child_dir_pin("messages")
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    guard
        .dir_pin
        .verify_child_dir_pin(&messages_pin, "messages", "before storing attachment")
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let att_pin = messages_pin
        .open_or_create_child_dir_pin("attachments")
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    messages_pin
        .verify_child_dir_pin(&att_pin, "attachments", "before storing attachment")
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;

    let existing_len = att_pin
        .child_regular_file_len(stored)
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
        .unwrap_or(0);
    let used = attachments_bytes_in_pin(&att_pin).map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let projected = used
        .saturating_sub(existing_len)
        .saturating_add(bytes.len() as u64);
    if projected > MAX_ATTACHMENTS_DIR_BYTES {
        return Err(StatusCode::INSUFFICIENT_STORAGE);
    }
    att_pin
        .write_child_file_atomic_with_id(stored, bytes, 0o600)
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    guard
        .dir_pin
        .verify_child_dir_pin(&messages_pin, "messages", "after storing attachment")
        .map_err(|_| StatusCode::CONFLICT)?;
    messages_pin
        .verify_child_dir_pin(&att_pin, "attachments", "after storing attachment")
        .map_err(|_| StatusCode::CONFLICT)?;
    guard
        .verify_after("after storing attachment")
        .map_err(|e| crate::hub::routes::chamber::HubError::from(e).status)?;
    Ok(())
}

fn sha12(bytes: &[u8]) -> String {
    // No sha2 dependency: FNV-1a folded twice is enough for a collision-
    // avoiding storage prefix (not a security boundary — names are served
    // only from the attachments dir).
    let mut h1: u64 = 0xcbf29ce484222325;
    for b in bytes {
        h1 ^= *b as u64;
        h1 = h1.wrapping_mul(0x100000001b3);
    }
    let mut h2: u64 = 0xcbf29ce484222325;
    for b in bytes.iter().rev() {
        h2 ^= *b as u64;
        h2 = h2.wrapping_mul(0x100000001b3);
    }
    format!("{h1:08x}{h2:08x}")[..12].to_string()
}

/// Leave room for `persistence::write_durable`'s hidden temporary suffix under
/// the common 255-byte filesystem component limit.
const MAX_STORED_NAME_BYTES: usize = 180;

pub(crate) fn stored_attachment_name(original: &str, bytes: &[u8]) -> String {
    let prefix = format!("{}_", sha12(bytes));
    let safe = safe_name(original);
    let available = MAX_STORED_NAME_BYTES - prefix.len();
    if safe.len() <= available {
        return format!("{prefix}{safe}");
    }
    let shortened = safe
        .rsplit_once('.')
        .filter(|(stem, extension)| {
            !stem.is_empty() && !extension.is_empty() && extension.len() + 1 < available
        })
        .map_or_else(
            || safe[..available].to_string(),
            |(stem, extension)| {
                format!("{}.{}", &stem[..available - extension.len() - 1], extension)
            },
        );
    format!("{prefix}{shortened}")
}

/// `POST /api/chambers/{id}/uploads` — multipart field `file`.
///
/// The stored name is `<hash12>_<sanitized>` so two different files never
/// collide and no client-chosen name reaches the filesystem verbatim.
/// Returns the markdown snippet the composer pastes into a message.
///
/// Three bounds apply, in the order they can be checked most cheaply:
/// a process-wide concurrency permit, the chamber's storage quota (507), and
/// the per-file size cap (413). Every filesystem touch runs on a blocking
/// worker so a slow disk cannot stall the async runtime.
pub(crate) async fn post_upload(
    State(app): State<Arc<AppState>>,
    target: crate::hub::routes::chamber::MaybeCapturedChamber,
    role: Option<axum::Extension<crate::hub::tokens::Role>>,
    mut multipart: Multipart,
) -> Response {
    let target = match target {
        crate::hub::routes::chamber::MaybeCapturedChamber::V2 { id } => match app.v2() {
            Some(v2) => {
                return crate::hub::v2::routes::post_upload(app, v2, id, role, multipart).await
            }
            None => return StatusCode::NOT_FOUND.into_response(),
        },
        crate::hub::routes::chamber::MaybeCapturedChamber::V1(t) => *t,
    };
    post_upload_v1(app, target, role, &mut multipart)
        .await
        .into_response()
}

async fn post_upload_v1(
    app: Arc<AppState>,
    target: crate::hub::routes::chamber::CapturedChamberTarget,
    role: Option<axum::Extension<crate::hub::tokens::Role>>,
    multipart: &mut Multipart,
) -> Result<Json<serde_json::Value>, UploadError> {
    let entry = target.entry;
    // Same bucket as `send`: an upload is the other way a guest writes to the
    // owner's disk, so a flood of either must run the credential dry.
    if let Some(throttled) = app.write_limiter.refuse(role.as_ref().map(|e| &e.0)) {
        return Err(throttled.into());
    }
    // `target` was captured via `FromRequestParts` BEFORE waiting on the
    // upload semaphore or reading the multipart body (Round 80 P1-1, P2-1).
    // Acquire an OWNED permit and transfer it into the blocking worker along
    // with the buffered bytes so handler cancellation can never release the
    // memory bound early (Round 80 P2-3, Round 85 P3-6).
    #[cfg(test)]
    let slots = TEST_UPLOAD_SLOTS_OVERRIDES
        .lock()
        .ok()
        .and_then(|map| map.get(target.dir_pin.canonical_path()).cloned())
        .unwrap_or_else(|| Arc::clone(upload_slots()));
    #[cfg(not(test))]
    let slots = Arc::clone(upload_slots());
    let slot = slots
        .acquire_owned()
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())?;

    let precheck_pin = target.dir_pin.clone();
    let precheck_gen = target.generation.clone();
    let used = tokio::task::spawn_blocking(move || {
        if !precheck_pin
            .verify_checked("before upload quota precheck")
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
        {
            return Err(StatusCode::CONFLICT);
        }
        if !precheck_pin
            .child_is_regular_file("cryo.toml")
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
        {
            return Err(StatusCode::CONFLICT);
        }
        let live_gen = crate::lifecycle::chamber_generation_checked(precheck_pin.canonical_path())
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
        if live_gen != precheck_gen {
            return Err(StatusCode::CONFLICT);
        }
        let Some(messages_pin) = precheck_pin
            .open_existing_child_dir_pin("messages")
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
        else {
            return Ok::<_, StatusCode>(0u64);
        };
        let Some(att_pin) = messages_pin
            .open_existing_child_dir_pin("attachments")
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
        else {
            return Ok(0u64);
        };
        attachments_bytes_in_pin(&att_pin).map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)
    })
    .await
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())?
    .map_err(IntoResponse::into_response)?;
    if used >= MAX_ATTACHMENTS_DIR_BYTES {
        return Err(StatusCode::INSUFFICIENT_STORAGE.into_response().into());
    }

    while let Some(field) = multipart
        .next_field()
        .await
        .map_err(|_| StatusCode::BAD_REQUEST.into_response())?
    {
        if field.name() != Some("file") {
            continue;
        }
        let original = field.file_name().unwrap_or("attachment").to_string();
        let bytes = field
            .bytes()
            .await
            .map_err(|_| StatusCode::PAYLOAD_TOO_LARGE.into_response())?;
        if bytes.len() > MAX_ATTACHMENT_BYTES {
            return Err(StatusCode::PAYLOAD_TOO_LARGE.into_response().into());
        }
        let stored = stored_attachment_name(&original, &bytes);
        let write_pin = target.dir_pin;
        let write_gen = target.generation;
        let write_stored = stored.clone();
        // Transfer owned semaphore permit into the blocking worker so it stays
        // held until `bytes` are dropped even if the HTTP request is cancelled
        // (Round 80 P2-3).
        tokio::task::spawn_blocking(move || {
            #[cfg(test)]
            struct ExitGuard(
                Option<(Arc<tokio::sync::Notify>, Arc<std::sync::atomic::AtomicBool>)>,
            );
            #[cfg(test)]
            impl Drop for ExitGuard {
                fn drop(&mut self) {
                    if let Some((notify, flag)) = self.0.take() {
                        flag.store(true, std::sync::atomic::Ordering::SeqCst);
                        notify.notify_one();
                    }
                }
            }
            #[cfg(test)]
            let _exit_guard = {
                let hook = TEST_UPLOAD_STORE_HOOKS
                    .lock()
                    .ok()
                    .and_then(|mut map| map.remove(write_pin.canonical_path()));
                if let Some((entered, exited, flag)) = hook {
                    entered.notify_one();
                    ExitGuard(Some((exited, flag)))
                } else {
                    ExitGuard(None)
                }
            };
            let _slot = slot;
            store_attachment_pinned(&write_pin, &write_gen, &write_stored, &bytes)
        })
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())?
        .map_err(IntoResponse::into_response)?;
        let url = format!("/api/chambers/{}/files/{}", entry.id, stored);
        return Ok(Json(json!({
            "ok": true,
            "name": stored,
            "markdown": format!("[{original}]({url})"),
        })));
    }
    Err(StatusCode::BAD_REQUEST.into_response().into())
}

/// Attachments are downloads, never documents: anything a browser could run
/// or render as markup goes out as an opaque byte stream, on top of the
/// `Content-Disposition: attachment` every attachment already carries.
pub(crate) fn attachment_content_type(name: &str) -> &'static str {
    match name
        .rsplit('.')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase()
        .as_str()
    {
        "html" | "htm" | "xhtml" | "js" | "mjs" | "svg" => "application/octet-stream",
        _ => mime_for(name),
    }
}

/// `GET /api/chambers/{id}/files/{name}` — serve a stored attachment.
///
/// `{name}` must be exactly one already-sanitized segment. Anything that
/// could escape the attachments directory (separators, a leading dot, or any
/// character `safe_name` would have rewritten) is rejected *before* the path
/// is joined, so no traversal ever reaches the filesystem.
///
/// A legal name can still *point* out of the directory, so the resolved path
/// is checked for containment too — a symlinked entry, or a symlinked
/// attachments directory, 404s rather than serving whatever it aims at.
pub async fn get_file(
    State(app): State<Arc<AppState>>,
    AxumPath((id, name)): AxumPath<(String, String)>,
) -> Result<Response, StatusCode> {
    if let Some(v2) = app.v2() {
        return crate::hub::v2::routes::get_file(v2, id, name).await;
    }
    let (chamber, _) = app.resolve(&id).ok_or(StatusCode::NOT_FOUND)?;
    // Containment: exactly one sanitized segment, no separators, no dotfiles.
    if name.contains('/')
        || name.contains('\\')
        || name.starts_with('.')
        || name != safe_name(&name)
    {
        return Err(StatusCode::NOT_FOUND);
    }
    let read_name = name.clone();
    let bytes = tokio::task::spawn_blocking(move || {
        let root = contained_attachments_dir(&chamber)?;
        std::fs::read(contained_file(&root, &read_name)?).ok()
    })
    .await
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
    .ok_or(StatusCode::NOT_FOUND)?;
    Ok((
        [
            (
                header::CONTENT_TYPE,
                attachment_content_type(&name).to_string(),
            ),
            (
                header::CONTENT_DISPOSITION,
                format!("attachment; filename=\"{name}\""),
            ),
        ],
        bytes,
    )
        .into_response())
}

/// Top-level directories whose files may be shared through the console.
/// These are the research artifacts the agent produces on disk (reports in
/// `articles/`, references in `.knowledge/`) and links from messages. The
/// mailbox, `.cryo/` credentials/state, config and notes stay off the wire
/// even though they are chamber-contained.
const SHAREABLE_DIRS: &[&str] = &["articles", ".knowledge", "calls"];

/// Validate a chamber-relative path for the share endpoint: not absolute, no
/// backslashes, no NUL, and no `.`/`..`/empty path components. Containment is
/// still re-checked against the canonicalized chamber root before serving, so
/// this is the cheap first gate, not the boundary.
pub(crate) fn safe_rel_path(rel: &str) -> bool {
    if rel.is_empty() || rel.starts_with('/') || rel.contains('\\') || rel.contains('\0') {
        return false;
    }
    rel.split('/')
        .all(|c| !c.is_empty() && c != "." && c != "..")
}

/// ASCII fallback safe to interpolate into a quoted `Content-Disposition`
/// header: non-ASCII, quotes and control characters are dropped (the latter
/// two could otherwise break out of the quoted-string or smuggle header
/// lines). Chamber-file names are not sanitized like attachment names, so
/// this is the boundary for them.
fn disposition_filename(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .filter(|c| c.is_ascii() && *c != '"' && !c.is_control())
        .collect();
    if cleaned.is_empty() {
        "download".to_string()
    } else if cleaned.starts_with('.') {
        format!("download{cleaned}")
    } else {
        cleaned
    }
}

/// ASCII-safe fallback for every client, plus RFC 5987's UTF-8 form when the
/// real filename is non-ASCII. Header values themselves must remain ASCII.
pub(crate) fn attachment_disposition(name: &str) -> String {
    let fallback = disposition_filename(name);
    let safe_name: String = name
        .chars()
        .filter(|c| *c != '"' && *c != '\\' && !c.is_control())
        .collect();
    if safe_name.is_ascii() {
        format!("attachment; filename=\"{fallback}\"")
    } else {
        format!(
            "attachment; filename=\"{fallback}\"; filename*=UTF-8''{}",
            urlencoding::encode(&safe_name)
        )
    }
}

#[derive(Deserialize)]
pub struct ChamberFileQuery {
    path: String,
}

/// `GET /api/chambers/{id}/file?path=...` serves chamber-relative links from
/// messages, including research artifacts and files in attachment subdirectories.
/// The resolved file must remain inside its permitted directory.
pub async fn get_chamber_file(
    State(app): State<Arc<AppState>>,
    AxumPath(id): AxumPath<String>,
    Query(query): Query<ChamberFileQuery>,
) -> Result<Response, StatusCode> {
    if let Some(v2) = app.v2() {
        return crate::hub::v2::routes::get_chamber_file(v2, id, query.path).await;
    }
    let path = query.path;
    let (chamber, _) = app.resolve(&id).ok_or(StatusCode::NOT_FOUND)?;
    if !safe_rel_path(&path) {
        return Err(StatusCode::NOT_FOUND);
    }
    let read_path = path.clone();
    let name = path.rsplit('/').next().unwrap_or(&path).to_string();
    let (file, len) = tokio::task::spawn_blocking(move || {
        let resolved = if Path::new(&read_path).starts_with(ATTACHMENTS_SUBDIR) {
            let root = contained_attachments_dir(&chamber)?;
            let resolved = resolve_local_attachment(&chamber, &read_path)?;
            resolved.starts_with(root).then_some(resolved)?
        } else {
            shareable_artifact(&chamber, &read_path)?
        };
        // Only regular files. Note: a *hard link* inside a shareable dir to a
        // file elsewhere in the chamber is indistinguishable by path and would
        // be served. That requires local write access to the chamber — the
        // same privilege that can read any chamber file directly — so it is
        // accepted; the remote-reachable vector (a symlink planted over HTTP)
        // is rejected by the canonicalize+containment check above.
        let file = std::fs::File::open(&resolved).ok()?;
        let metadata = file.metadata().ok().filter(|m| m.is_file())?;
        Some((file, metadata.len()))
    })
    .await
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
    .ok_or(StatusCode::NOT_FOUND)?;
    let body = Body::from_stream(ReaderStream::new(tokio::fs::File::from_std(file)));
    Response::builder()
        .header(header::CONTENT_TYPE, attachment_content_type(&name))
        .header(header::CONTENT_DISPOSITION, attachment_disposition(&name))
        .header(header::CONTENT_LENGTH, len)
        .body(body)
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)
}

fn shareable_artifact(chamber: &Path, read_path: &str) -> Option<PathBuf> {
    let root = chamber.canonicalize().ok()?;
    let resolved = root.join(read_path).canonicalize().ok()?;
    if !resolved.starts_with(&root) {
        return None;
    }
    let rel_canonical = resolved.strip_prefix(&root).ok()?;
    let comps: Vec<_> = rel_canonical.components().collect();
    let top = comps.first()?.as_os_str().to_str()?;
    if !SHAREABLE_DIRS.contains(&top) {
        return None;
    }
    // Within `calls/`, only top-level call transcript markdown files
    // (`calls/<ts>_<caller>_<id>.md`) are shareable; internal owner-only
    // request records under `calls/requests/` must never be exposed.
    if top == "calls" {
        let is_top_level_md = comps.len() == 2
            && resolved
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("md"));
        if !is_top_level_md {
            return None;
        }
    }
    Some(resolved)
}

#[cfg(test)]
#[path = "../../unit_tests/hub/routes/files.rs"]
mod tests;
