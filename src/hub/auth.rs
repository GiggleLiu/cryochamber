//! Bearer-token guard for public-mode cryohub.
//!
//! Route classification is a pure function over (method, path); enforcement
//! happens in one middleware so no handler can be reached unclassified.
//! Out-of-scope chambers 404 (an invite must not learn which ids exist);
//! wrong-role access 403; missing/invalid token 401. On success the resolved
//! `Role` is inserted into request extensions for handlers to consume.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};
use std::time::SystemTime;

use anyhow::Context;
use axum::{
    extract::Request,
    http::{Method, StatusCode},
    middleware::Next,
    response::{IntoResponse, Response},
    Router,
};

use crate::hub::state::AppState;
use crate::hub::tokens::{
    recover_interrupted_token_tx_locked, save_tokens_checked_returning_receipt, tokens_lock_path,
    tokens_tx_dir, tokens_tx_dir_exists, Role, TokenFile,
};

/// Verified publication receipt captured inside [`AuthCtx`]'s exclusive token
/// lock (AFTER interrupted-transaction recovery) so startup rollback restores
/// the exact recovered pre-mutation store or removes a newly created store ONLY
/// if no concurrent token mutation occurred (Round 51 P2-2).
#[derive(Debug, Clone)]
pub struct TokenMutationReceipt {
    pub path: PathBuf,
    pub prior_bytes: Option<Vec<u8>>,
    pub published_id: Option<(u64, u64)>,
    pub published_bytes: Vec<u8>,
}

/// Maximum time a request-side live reload will wait on the token store lock
/// when synchronizing an in-flight or interrupted transaction (Round 54 P2-4).
const TOKEN_RELOAD_LOCK_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);

/// Bounded, rollback-safe lock timeout used by standalone startup token
/// rollback so a stalled token writer can never hang service recovery
/// indefinitely (Round 53 P2-2).
const TOKEN_ROLLBACK_LOCK_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

/// Synchronized checked rollback of a token store mutation captured by
/// [`TokenMutationReceipt`]. Acquires the exclusive token lock with an
/// independent wall-clock bound (never aborted by forward cancellation, never
/// hanging indefinitely on a stalled writer), recovers any interrupted
/// transaction, and restores `prior_bytes` (or removes the newly created store
/// when `prior_bytes` is `None`) ONLY when the file on disk still matches the
/// exact `(published_id, published_bytes)` we published.
pub fn rollback_token_mutation(receipt: &TokenMutationReceipt) -> anyhow::Result<()> {
    rollback_token_mutation_bounded(receipt, TOKEN_ROLLBACK_LOCK_TIMEOUT)
}

pub fn rollback_token_mutation_bounded(
    receipt: &TokenMutationReceipt,
    timeout: std::time::Duration,
) -> anyhow::Result<()> {
    let _file_lock = crate::persistence::FileLock::lock_exclusive_with_timeout_and_cancel(
        &tokens_lock_path(&receipt.path),
        timeout,
        || false,
    )
    .with_context(|| format!("lock token store for rollback ({})", receipt.path.display()))?;
    recover_interrupted_token_tx_locked(&receipt.path)?;
    match receipt.prior_bytes.as_deref() {
        Some(prior) => {
            let tx_dir = tokens_tx_dir(&receipt.path);
            if let Err(mut err) =
                crate::persistence::write_file_checked_no_follow_isolate_returning_meta(
                    &receipt.path,
                    "cryohub-tokens.json",
                    prior,
                    crate::persistence::MAX_CONFIG_FILE_BYTES,
                    Some(0o600),
                    crate::persistence::ExpectedFileState::MustMatch {
                        id: receipt.published_id,
                        bytes: &receipt.published_bytes,
                    },
                    Some(&tx_dir),
                )
            {
                if let Some(pm) = crate::persistence::partial_publish_mismatch(&err) {
                    if let (Some(staging_path), Some(staged_bytes)) =
                        (pm.leftover_staging_path.clone(), pm.staged_bytes.clone())
                    {
                        if let Err(se) = crate::persistence::remove_regular_file_checked(
                            &staging_path,
                            "token store rollback staging file",
                            crate::persistence::MAX_CONFIG_FILE_BYTES,
                            pm.staged_still_at_dest,
                            &staged_bytes,
                        ) {
                            err = err.context(format!(
                                "also failed to remove token store rollback staging file {}: {se:#}",
                                staging_path.display()
                            ));
                        }
                    }
                }
                return Err(err.context(format!("restore token store {}", receipt.path.display())));
            }
        }
        None => {
            crate::persistence::remove_regular_file_checked(
                &receipt.path,
                "cryohub-tokens.json",
                crate::persistence::MAX_CONFIG_FILE_BYTES,
                receipt.published_id,
                &receipt.published_bytes,
            )
            .with_context(|| format!("remove token store {}", receipt.path.display()))?;
        }
    }
    Ok(())
}

/// Cheap fingerprint of the tokens file, used to notice writes made by another
/// process. `None` means the file does not exist.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FileStamp {
    mtime: Option<SystemTime>,
    len: u64,
    #[cfg(unix)]
    ino: u64,
}

fn stamp_from_meta(meta: &std::fs::Metadata) -> FileStamp {
    #[cfg(unix)]
    let ino = {
        use std::os::unix::fs::MetadataExt;
        meta.ino()
    };
    FileStamp {
        mtime: meta.modified().ok(),
        len: meta.len(),
        #[cfg(unix)]
        ino,
    }
}

/// Observed filesystem state of the token store path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DiskStamp {
    Missing,
    Regular(FileStamp),
    /// Symlink, FIFO/directory/special file, or unreadable metadata.
    Invalid,
}

/// Cached reload status paired with the last observed [`DiskStamp`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CachedStamp {
    Loaded(DiskStamp),
    Failed(DiskStamp),
    /// Unresolved partial-publication conflict observed while `self.path` had
    /// this exact [`DiskStamp`]. Live auth remains fail-closed until `self.path`
    /// changes to a distinct replacement stamp (Round 31 P1-1).
    Conflict(DiskStamp),
}

fn disk_stamp_of(path: &Path) -> DiskStamp {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_file() => DiskStamp::Regular(stamp_from_meta(&meta)),
        Ok(_) => DiskStamp::Invalid,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => DiskStamp::Missing,
        Err(_) => DiskStamp::Invalid,
    }
}

pub const SETUP_CHALLENGE_HEADER: &str = "x-cryo-setup-challenge";
pub const SETUP_PROOF_HEADER: &str = "x-cryo-setup-proof";
pub const SETUP_PID_HEADER: &str = "x-cryo-hub-pid";

/// Compute a domain-separated, path-bound HMAC-SHA256 readiness proof over
/// `(pid, path, nonce)` using the owner token. Used by `cryohub setup` to
/// verify that both `/` and `/api/whoami` on a local or remote origin reach
/// this exact public-mode Cryohub process without ever transmitting the owner
/// token over HTTP.
pub fn compute_setup_challenge_proof(
    owner_token: &str,
    pid: u32,
    path: &str,
    nonce: &str,
) -> String {
    let key = ring::hmac::Key::new(ring::hmac::HMAC_SHA256, owner_token.as_bytes());
    let payload = format!("cryohub-setup-proof-v1:{pid}:{path}:{nonce}");
    let tag = ring::hmac::sign(&key, payload.as_bytes());
    tag.as_ref().iter().map(|b| format!("{b:02x}")).collect()
}

/// Constant-time verification of a hex-encoded [`compute_setup_challenge_proof`]
/// tag using `ring::hmac::verify`.
pub fn verify_setup_challenge_proof(
    owner_token: &str,
    pid: u32,
    path: &str,
    nonce: &str,
    proof_hex: &str,
) -> bool {
    if proof_hex.len() != 64 || !proof_hex.is_ascii() {
        return false;
    }
    let mut tag_bytes = [0u8; 32];
    for (i, slot) in tag_bytes.iter_mut().enumerate() {
        let Ok(byte) = u8::from_str_radix(&proof_hex[i * 2..i * 2 + 2], 16) else {
            return false;
        };
        *slot = byte;
    }
    let key = ring::hmac::Key::new(ring::hmac::HMAC_SHA256, owner_token.as_bytes());
    let payload = format!("cryohub-setup-proof-v1:{pid}:{path}:{nonce}");
    ring::hmac::verify(&key, payload.as_bytes(), &tag_bytes).is_ok()
}

/// Captured exact on-disk bytes and Unix `(dev, ino)` identity read from the
/// same open FD as [`TokenFile`] for compare-and-swap checked publication
/// (Round 29 P2-6).
type LoadedTokenFileState = Option<(Vec<u8>, Option<(u64, u64)>)>;

/// Read the token file, its filesystem stamp, and exact bytes + `(dev, ino)`
/// identity from the *same* open file descriptor without following symlinks or
/// blocking on FIFOs/special files, enforcing [`crate::persistence::MAX_CONFIG_FILE_BYTES`].
fn load_tokens_with_stamp_and_state(
    path: &Path,
) -> anyhow::Result<(TokenFile, DiskStamp, LoadedTokenFileState)> {
    #[cfg(unix)]
    use std::os::unix::fs::OpenOptionsExt;

    match std::fs::symlink_metadata(path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                anyhow::bail!(
                    "token store {} is a symlink; refusing to read symlinked credential file",
                    path.display()
                );
            }
            if !meta.file_type().is_file() {
                anyhow::bail!(
                    "token store {} is not a regular file; refusing to read special/directory entry",
                    path.display()
                );
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            if tokens_tx_dir_exists(path) {
                return Err(anyhow::Error::new(
                    crate::hub::tokens::TokenTransactionInProgressError(format!(
                        "detected interrupted token store transaction at {} while {} is missing; refusing to initialize empty store",
                        tokens_tx_dir(path).display(),
                        path.display()
                    )),
                ));
            }
            return Ok((TokenFile::default(), DiskStamp::Missing, None));
        }
        Err(e) => return Err(e).with_context(|| format!("inspect {path:?}")),
    }

    let mut opts = std::fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    opts.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    let file = match opts.open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            if tokens_tx_dir_exists(path) {
                return Err(anyhow::Error::new(
                    crate::hub::tokens::TokenTransactionInProgressError(format!(
                        "detected interrupted token store transaction at {} while {} is missing; refusing to initialize empty store",
                        tokens_tx_dir(path).display(),
                        path.display()
                    )),
                ));
            }
            return Ok((TokenFile::default(), DiskStamp::Missing, None));
        }
        Err(e) => return Err(e).with_context(|| format!("read {path:?}")),
    };
    let meta = file.metadata().with_context(|| format!("stat {path:?}"))?;
    if !meta.file_type().is_file() {
        anyhow::bail!(
            "token store {} is not a regular file after open; refusing to read",
            path.display()
        );
    }
    let max_bytes = crate::persistence::MAX_CONFIG_FILE_BYTES;
    if meta.len() > max_bytes {
        anyhow::bail!(
            "token store {} exceeds {max_bytes}-byte safety limit ({} bytes)",
            path.display(),
            meta.len()
        );
    }
    let stamp = DiskStamp::Regular(stamp_from_meta(&meta));
    #[cfg(unix)]
    let file_id = {
        use std::os::unix::fs::MetadataExt;
        Some((meta.dev(), meta.ino()))
    };
    #[cfg(not(unix))]
    let file_id: Option<(u64, u64)> = None;
    let mut bytes = Vec::with_capacity(meta.len().min(max_bytes) as usize);
    file.take(max_bytes + 1)
        .read_to_end(&mut bytes)
        .with_context(|| format!("read {path:?}"))?;
    if bytes.len() as u64 > max_bytes {
        anyhow::bail!(
            "token store {} exceeded {max_bytes}-byte safety limit while reading",
            path.display()
        );
    }
    let raw = std::str::from_utf8(&bytes).with_context(|| format!("read {path:?}"))?;
    let tokens: TokenFile = serde_json::from_str(raw).with_context(|| format!("parse {path:?}"))?;
    Ok((tokens, stamp, Some((bytes, file_id))))
}

fn load_tokens_with_stamp(path: &Path) -> anyhow::Result<(TokenFile, DiskStamp)> {
    load_tokens_with_stamp_and_state(path).map(|(tokens, stamp, _)| (tokens, stamp))
}

/// The exact bearer token a request presented, inserted into request extensions
/// next to the resolved [`Role`].
///
/// Long-lived surfaces (the SSE stream) must re-authorize against *this*
/// credential rather than against the invite name it resolved to at connect
/// time: names are reusable after revocation, secrets are not.
#[derive(Debug, Clone)]
pub struct BearerToken(pub String);

/// Why a token mutation did not happen.
#[derive(Debug)]
pub enum MutateError {
    /// The store rejected it (duplicate name, no such active invite). Nothing
    /// was written and nothing changed.
    Rejected(anyhow::Error),
    /// It was accepted by domain rules, but persistence did not finish cleanly.
    ///
    /// Clean pre-publication failures leave the on-disk file untouched and
    /// reload live memory from disk. Post-publication failures
    /// (`crate::persistence::partial_publish_mismatch(err).is_some()`, such as
    /// unresolved cleanup, parent-directory sync failure, or a concurrent
    /// conflict after mutation) mean the new store may already be installed on
    /// disk; live memory fails closed until the on-disk state is inspected or
    /// superseded (Round 30 P1-2, Round 35 P3-7).
    Persist(anyhow::Error),
}

/// Accurate user-facing context for a [`MutateError::Persist`] failure,
/// distinguishing clean pre-publish aborts (`"no change was made"`) from
/// post-publication cleanup/sync/conflict failures (where the new store may
/// already be installed) and post-recovery cleanup/sync failures (where
/// recovery modified disk state while the requested mutation was aborted)
/// (Round 30 P1-2, Round 34 P2-5, Round 36 P3-5).
pub fn persist_error_context(err: &anyhow::Error) -> &'static str {
    if crate::persistence::partial_publish_mismatch(err).is_some() {
        "token store publication may have installed the new store, but post-publication cleanup, sync, or conflict resolution did not complete cleanly; inspect the store and any remaining transaction or displaced files before retrying"
    } else if crate::hub::tokens::is_token_recovery_post_mutation(err) {
        "interrupted token transaction recovery modified disk state before post-recovery cleanup or sync failed; the requested mutation was aborted — inspect the token store and retry"
    } else {
        "token store could not be written; no change was made"
    }
}

#[cfg(test)]
type TestOptimisticLoadHook = Box<dyn FnOnce(&Path)>;

#[cfg(test)]
std::thread_local! {
    static TEST_BEFORE_OPTIMISTIC_LOAD_HOOK: std::cell::RefCell<Option<TestOptimisticLoadHook>> =
        std::cell::RefCell::new(None);
    static TEST_AFTER_OPTIMISTIC_LOAD_HOOK: std::cell::RefCell<Option<TestOptimisticLoadHook>> =
        std::cell::RefCell::new(None);
    static TEST_BEFORE_MUTATE_LOCK_HOOK: std::cell::RefCell<Option<TestOptimisticLoadHook>> =
        std::cell::RefCell::new(None);
}

#[cfg(test)]
pub(crate) fn set_test_before_optimistic_load_hook(hook: Option<TestOptimisticLoadHook>) {
    TEST_BEFORE_OPTIMISTIC_LOAD_HOOK.with(|cell| *cell.borrow_mut() = hook);
}

#[cfg(test)]
pub(crate) fn set_test_after_optimistic_load_hook(hook: Option<TestOptimisticLoadHook>) {
    TEST_AFTER_OPTIMISTIC_LOAD_HOOK.with(|cell| *cell.borrow_mut() = hook);
}

#[cfg(test)]
pub(crate) fn set_test_before_mutate_lock_hook(hook: Option<TestOptimisticLoadHook>) {
    TEST_BEFORE_MUTATE_LOCK_HOOK.with(|cell| *cell.borrow_mut() = hook);
}

fn load_tokens_locked_with_stamp_using(
    path: &Path,
    acquire_lock: impl FnOnce(&Path) -> std::io::Result<crate::persistence::FileLock>,
) -> anyhow::Result<(TokenFile, DiskStamp)> {
    let _lock = acquire_lock(&tokens_lock_path(path))?;
    recover_interrupted_token_tx_locked(path)?;
    load_tokens_with_stamp(path)
}

/// Optimistically read the token store in the common lock-free case, but
/// synchronize under the exclusive token lock whenever an in-flight or
/// interrupted isolate-before-publish transaction is observed before, during,
/// or after the optimistic read — even if the writer finishes and removes the
/// transaction marker before the retry guard runs (Round 33 P2-6, Round 34 P2-1).
fn load_tokens_synchronized_with_stamp_using(
    path: &Path,
    acquire_lock: impl FnOnce(&Path) -> std::io::Result<crate::persistence::FileLock>,
) -> anyhow::Result<(TokenFile, DiskStamp)> {
    if tokens_tx_dir_exists(path) {
        return load_tokens_locked_with_stamp_using(path, acquire_lock);
    }
    #[cfg(test)]
    if let Some(hook) = TEST_BEFORE_OPTIMISTIC_LOAD_HOOK.with(|cell| cell.borrow_mut().take()) {
        hook(path);
    }
    let res = load_tokens_with_stamp(path);
    #[cfg(test)]
    if let Some(hook) = TEST_AFTER_OPTIMISTIC_LOAD_HOOK.with(|cell| cell.borrow_mut().take()) {
        hook(path);
    }
    match res {
        Ok((tokens, stamp)) => {
            if tokens_tx_dir_exists(path) || disk_stamp_of(path) != stamp {
                return load_tokens_locked_with_stamp_using(path, acquire_lock);
            }
            Ok((tokens, stamp))
        }
        Err(e) => {
            if crate::hub::tokens::is_token_tx_in_progress(&e) || tokens_tx_dir_exists(path) {
                return load_tokens_locked_with_stamp_using(path, acquire_lock);
            }
            Err(e)
        }
    }
}

fn load_tokens_synchronized_with_stamp(path: &Path) -> anyhow::Result<(TokenFile, DiskStamp)> {
    load_tokens_synchronized_with_stamp_using(path, crate::persistence::FileLock::lock_exclusive)
}

/// Bounded, cancellation-aware variant of synchronized token loading used by
/// standalone startup transactions so a stalled token writer cannot make
/// Ctrl+C / SIGTERM hang indefinitely (Round 53 P2-2).
pub fn load_tokens_synchronized_cancellable(
    path: &Path,
    timeout: std::time::Duration,
    is_cancelled: impl Fn() -> bool,
) -> anyhow::Result<TokenFile> {
    load_tokens_synchronized_with_stamp_using(path, |lock_path| {
        crate::persistence::FileLock::lock_exclusive_with_timeout_and_cancel(
            lock_path,
            timeout,
            &is_cancelled,
        )
    })
    .map(|(tokens, _)| tokens)
}

/// Non-mutating preflight verifying that a public Cryohub restart will be able
/// to load or auto-provision its owner token on startup: acquires the
/// exclusive token lock with bounded timeout/cancellation, recovers any
/// interrupted transaction (callers MUST establish configuration-directory
/// agreement first!), validates an existing owner token, OR when no owner
/// exists yet verifies BOTH via the exact startup capacity rule
/// (`TokenFile::ensure_owner` on an in-memory clone) AND via an atomic
/// temporary create+unlink probe in the token store's parent directory that
/// owner-token persistence will actually succeed without mutating the store
/// (Round 68 P2-19, Round 69 P2-15).
pub fn preflight_owner_provisioning_feasible_cancellable(
    path: &Path,
    timeout: std::time::Duration,
    is_cancelled: impl Fn() -> bool,
) -> anyhow::Result<()> {
    let (_lock, loaded) = {
        let lock = crate::persistence::FileLock::lock_exclusive_with_timeout_and_cancel(
            &tokens_lock_path(path),
            timeout,
            &is_cancelled,
        )?;
        recover_interrupted_token_tx_locked(path)?;
        let (loaded, _) = load_tokens_with_stamp(path)?;
        (lock, loaded)
    };
    let needs_persist = loaded.owner.is_none();
    let mut candidate = loaded;
    let _ = candidate.ensure_owner()?;
    if needs_persist {
        // Public startup will create `.cryo-tx` and a temporary replacement
        // inside `path.parent()`, rename/replace files, and remove transaction
        // artifacts to persist the minted owner token. Exercise ALL required
        // directory operations (create file, mkdir, rename, unlink, rmdir)
        // using disposable probe objects and propagate cleanup errors so
        // non-removable or partially-writable directories fail BEFORE stopping
        // the live daemon (Round 69 P2-15, Round 70 P2-2).
        let parent = path.parent().ok_or_else(|| {
            anyhow::anyhow!(
                "token store path {} has no parent directory; cannot provision owner token",
                path.display()
            )
        })?;
        let tag = format!(
            "{:x}.{}",
            std::process::id(),
            crate::state::new_instance_id()
        );
        let probe_file_a = parent.join(format!(".cryo-tok-preflight-a.{tag}"));
        let probe_file_b = parent.join(format!(".cryo-tok-preflight-b.{tag}"));
        let probe_file_c = parent.join(format!(".cryo-tok-preflight-c.{tag}"));
        let probe_dir = parent.join(format!(".cryo-tok-preflight-dir.{tag}"));
        let probe_isolated = probe_dir.join("orig");
        let create_probe = |p: &Path| -> anyhow::Result<()> {
            let mut opts = std::fs::OpenOptions::new();
            opts.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                opts.mode(0o600).custom_flags(libc::O_NOFOLLOW);
            }
            let mut f = opts.open(p).with_context(|| {
                format!(
                    "token store directory {} is not writable; cannot auto-provision owner token on public restart",
                    parent.display()
                )
            })?;
            use std::io::Write;
            f.write_all(b"{}")?;
            f.flush()?;
            Ok(())
        };
        let probe_res: anyhow::Result<()> = (|| {
            create_probe(&probe_file_a)?;
            create_probe(&probe_file_b)?;
            create_probe(&probe_file_c)?;
            std::fs::create_dir(&probe_dir).with_context(|| {
                format!(
                    "token store directory {} cannot create transaction directory for owner provisioning",
                    parent.display()
                )
            })?;
            // Exercise isolating a file into a transaction subdirectory.
            std::fs::rename(&probe_file_a, &probe_isolated).with_context(|| {
                format!(
                    "token store directory {} cannot isolate files into transaction directory for owner provisioning",
                    parent.display()
                )
            })?;
            // Exercise atomic replacement of an existing destination entry.
            std::fs::rename(&probe_file_b, &probe_file_c).with_context(|| {
                format!(
                    "token store directory {} cannot replace files for transactional owner provisioning",
                    parent.display()
                )
            })?;
            std::fs::remove_file(&probe_isolated).with_context(|| {
                format!(
                    "token store directory {} cannot remove isolated files inside transaction directory for owner provisioning",
                    parent.display()
                )
            })?;
            std::fs::remove_file(&probe_file_c).with_context(|| {
                format!(
                    "token store directory {} cannot remove temporary files for transactional owner provisioning",
                    parent.display()
                )
            })?;
            std::fs::remove_dir(&probe_dir).with_context(|| {
                format!(
                    "token store directory {} cannot remove transaction directory for owner provisioning",
                    parent.display()
                )
            })?;
            Ok(())
        })();
        if let Err(err) = probe_res {
            let _ = std::fs::remove_file(&probe_isolated);
            let _ = std::fs::remove_file(&probe_file_a);
            let _ = std::fs::remove_file(&probe_file_b);
            let _ = std::fs::remove_file(&probe_file_c);
            let _ = std::fs::remove_dir(&probe_dir);
            return Err(err);
        }
    }
    Ok(())
}

/// The live token store plus the file it is mirrored from.
///
/// Two invariants make this the single source of truth for authorization:
///
/// 1. **It follows the file.** `cryohub token create/revoke` runs in a separate
///    process and only rewrites the file, so every resolve re-stats it and
///    reloads when it changed. Without that, CLI revocation would not take
///    effect until the next server restart.
/// 2. **Mutations are transactional.** A change is applied to a copy, persisted,
///    and only then published in memory — under one write lock, so concurrent
///    mutations can neither interleave their saves nor lose each other.
pub struct AuthCtx {
    pub store: RwLock<TokenFile>,
    pub path: PathBuf,
    /// Stamp and load validity of `path` as of the last load, failed reload, or save.
    stamp: Mutex<CachedStamp>,
    /// Optional Cryohub v2 SQLite token backend. When set, all live token
    /// verification, owner fingerprinting, and `/api/tokens` mutations operate
    /// directly on SQLite with zero JSON file reloads.
    v2_db: Option<Arc<crate::db::Db>>,
}

impl AuthCtx {
    pub fn load(path: &Path) -> anyhow::Result<Arc<Self>> {
        let (tokens, stamp) = load_tokens_synchronized_with_stamp(path)?;
        Ok(Arc::new(Self {
            store: RwLock::new(tokens),
            stamp: Mutex::new(CachedStamp::Loaded(stamp)),
            path: path.to_path_buf(),
            v2_db: None,
        }))
    }

    /// Construct a Cryohub v2 `AuthCtx` backed directly by SQLite `tokens` table.
    pub fn from_db(db: Arc<crate::db::Db>) -> Arc<Self> {
        Arc::new(Self {
            store: RwLock::new(TokenFile::default()),
            stamp: Mutex::new(CachedStamp::Loaded(DiskStamp::Missing)),
            path: PathBuf::new(),
            v2_db: Some(db),
        })
    }

    pub fn v2_db(&self) -> Option<&Arc<crate::db::Db>> {
        self.v2_db.as_ref()
    }

    /// Pull in any out-of-band edit to the tokens file. Cheap in the common
    /// case: one `lstat`, and the write lock is taken only when it changed.
    /// If a changed credential store cannot be loaded (symlink, special file,
    /// oversized, or corrupt JSON), or an unresolved publication conflict
    /// occurred on the current stamp, live authentication fails closed until a
    /// distinct valid store replaces it on disk.
    pub fn sync(&self) {
        let tx_exists = tokens_tx_dir_exists(&self.path);
        let current = disk_stamp_of(&self.path);
        let cached = *self.stamp.lock().unwrap_or_else(|e| e.into_inner());
        if cached == CachedStamp::Conflict(current)
            || (!tx_exists
                && ((current != DiskStamp::Invalid && cached == CachedStamp::Loaded(current))
                    || (current == DiskStamp::Invalid
                        && cached == CachedStamp::Failed(DiskStamp::Invalid))))
        {
            return;
        }
        let mut store = self.store.write().unwrap_or_else(|e| e.into_inner());
        self.sync_locked(&mut store);
    }

    /// `sync` for a caller that already holds the write lock.
    fn sync_locked(&self, store: &mut TokenFile) {
        let tx_exists = tokens_tx_dir_exists(&self.path);
        let mut current = disk_stamp_of(&self.path);
        let cached = *self.stamp.lock().unwrap_or_else(|e| e.into_inner());
        if cached == CachedStamp::Conflict(current)
            || (!tx_exists
                && ((current != DiskStamp::Invalid && cached == CachedStamp::Loaded(current))
                    || (current == DiskStamp::Invalid
                        && cached == CachedStamp::Failed(DiskStamp::Invalid))))
        {
            return;
        }
        // During isolate-before-publish replacement by another process holding
        // the token store lock, `path` is briefly isolated for a few
        // microseconds. If the file previously existed as a regular file and
        // the sibling lock is actively held, wait briefly before concluding
        // the store was deleted (Round 30 P1-2).
        if !tx_exists
            && current == DiskStamp::Missing
            && matches!(cached, CachedStamp::Loaded(DiskStamp::Regular(_)))
        {
            let lock_path = tokens_lock_path(&self.path);
            for _ in 0..10 {
                if !lock_path.exists() {
                    break;
                }
                match crate::persistence::FileLock::try_lock_exclusive(&lock_path) {
                    Ok(None) => {
                        std::thread::sleep(std::time::Duration::from_millis(1));
                        current = disk_stamp_of(&self.path);
                        if current != DiskStamp::Missing || tokens_tx_dir_exists(&self.path) {
                            break;
                        }
                    }
                    _ => break,
                }
            }
            if !tokens_tx_dir_exists(&self.path)
                && current != DiskStamp::Invalid
                && cached == CachedStamp::Loaded(current)
            {
                return;
            }
        }
        // Synchronize against any `.cryo-tx` marker (including alongside a
        // regular destination file!) using a bounded exclusive lock so live
        // authentication never accepts an ambiguous interrupted publication
        // that startup would reject, and never hangs on a stalled writer
        // (Round 54 P2-4). Fail closed on any load error!
        let load_res = load_tokens_synchronized_with_stamp_using(&self.path, |lock_path| {
            crate::persistence::FileLock::lock_exclusive_with_timeout_and_cancel(
                lock_path,
                TOKEN_RELOAD_LOCK_TIMEOUT,
                || false,
            )
        });
        let mut stamp = self.stamp.lock().unwrap_or_else(|e| e.into_inner());
        match load_res {
            Ok((fresh, fd_stamp)) => {
                *store = fresh;
                *stamp = CachedStamp::Loaded(fd_stamp);
            }
            Err(_) => {
                *store = TokenFile::default();
                *stamp = CachedStamp::Failed(disk_stamp_of(&self.path));
            }
        }
    }

    /// Resolve a bearer token against the *live* store.
    pub fn resolve(&self, bearer: &str) -> Option<Role> {
        if let Some(ref db) = self.v2_db {
            return db.verify_bearer(bearer).ok().flatten().map(|v| v.role);
        }
        self.sync();
        self.store
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .resolve(bearer)
    }

    /// Resolve a bearer token into its SQLite [`crate::db::tokens::VerifiedToken`]
    /// (carrying both `token_id` and `Role`) when backed by v2 SQLite.
    pub fn resolve_verified(&self, bearer: &str) -> Option<crate::db::tokens::VerifiedToken> {
        let db = self.v2_db.as_ref()?;
        db.verify_bearer(bearer).ok().flatten()
    }

    /// Stable non-secret fingerprint (SHA-256 hex) of the currently active owner
    /// token. Used to bind Web Push subscriptions to the owner credential so
    /// rotating or replacing the owner token immediately invalidates old
    /// subscriptions without storing the raw secret in `cryohub-push.json`.
    pub fn owner_generation(&self) -> Option<String> {
        if let Some(ref db) = self.v2_db {
            let tok = db.get_active_owner_token().ok().flatten()?;
            if !TokenFile::is_valid_owner_token(&tok) {
                return None;
            }
            let digest = ring::digest::digest(&ring::digest::SHA256, tok.as_bytes());
            return Some(
                digest
                    .as_ref()
                    .iter()
                    .map(|b| format!("{b:02x}"))
                    .collect::<String>(),
            );
        }
        self.sync();
        let store = self.store.read().unwrap_or_else(|e| e.into_inner());
        store
            .owner
            .as_deref()
            .filter(|tok| TokenFile::is_valid_owner_token(tok))
            .map(|tok| {
                let digest = ring::digest::digest(&ring::digest::SHA256, tok.as_bytes());
                digest
                    .as_ref()
                    .iter()
                    .map(|b| format!("{b:02x}"))
                    .collect::<String>()
            })
    }

    /// Compute a path-bound readiness proof binding `(pid, path, nonce)` to the live owner token.
    pub fn setup_challenge_proof(&self, pid: u32, path: &str, nonce: &str) -> Option<String> {
        if let Some(ref db) = self.v2_db {
            let owner = db.get_active_owner_token().ok().flatten()?;
            return TokenFile::is_valid_owner_token(&owner)
                .then(|| compute_setup_challenge_proof(&owner, pid, path, nonce));
        }
        self.sync();
        let store = self.store.read().unwrap_or_else(|e| e.into_inner());
        store
            .owner
            .as_deref()
            .filter(|owner| TokenFile::is_valid_owner_token(owner))
            .map(|owner| compute_setup_challenge_proof(owner, pid, path, nonce))
    }

    /// Read the live store.
    pub fn with_store<R>(&self, f: impl FnOnce(&TokenFile) -> R) -> R {
        self.sync();
        f(&self.store.read().unwrap_or_else(|e| e.into_inner()))
    }

    /// Apply `f` as one cross-process transaction: acquire the OS file lock,
    /// reload the latest on-disk store, mutate a copy, persist durably, then
    /// publish both store and stamp in memory before releasing the lock.
    pub fn mutate<T>(
        &self,
        f: impl FnOnce(&mut TokenFile) -> anyhow::Result<T>,
    ) -> Result<T, MutateError> {
        self.mutate_with_locker(
            crate::persistence::FileLock::lock_exclusive,
            f,
            || {},
            false,
        )
        .map(|(v, _)| v)
    }

    /// Transactional mutation returning BOTH the callback output AND an
    /// optional [`TokenMutationReceipt`] (`Some` only when this call actually
    /// published a change to disk) captured under the exclusive token lock
    /// after interrupted-transaction recovery (Round 51 P2-2). If publication
    /// succeeds cleanly and ONLY post-publication cleanup or parent-directory
    /// sync fails, immediately rolls back under the held token lock so an
    /// unannounced owner token never escapes startup rollback (Round 52 P2-5).
    pub fn mutate_returning_receipt<T>(
        &self,
        f: impl FnOnce(&mut TokenFile) -> anyhow::Result<T>,
    ) -> Result<(T, Option<TokenMutationReceipt>), MutateError> {
        self.mutate_with_locker(crate::persistence::FileLock::lock_exclusive, f, || {}, true)
    }

    /// Bounded, cancellation-aware variant of [`Self::mutate`] used by
    /// transactional setup so a stalled token-lock holder cannot block
    /// cancellation or rollback indefinitely (P2-8).
    pub fn mutate_cancellable<T>(
        &self,
        timeout: std::time::Duration,
        is_cancelled: impl Fn() -> bool,
        f: impl FnOnce(&mut TokenFile) -> anyhow::Result<T>,
    ) -> Result<T, MutateError> {
        self.mutate_with_locker(
            |lock_path| {
                crate::persistence::FileLock::lock_exclusive_with_timeout_and_cancel(
                    lock_path,
                    timeout,
                    &is_cancelled,
                )
            },
            f,
            || {},
            false,
        )
        .map(|(v, _)| v)
    }

    /// Bounded, cancellation-aware variant of [`Self::mutate_returning_receipt`]
    /// that performs interrupted-transaction recovery and receipt-bearing
    /// mutation under ONE bounded, cancellable lock acquisition without first
    /// calling blocking [`AuthCtx::load`] (Round 53 P2-2).
    pub fn mutate_at_returning_receipt_cancellable<T>(
        path: &Path,
        timeout: std::time::Duration,
        is_cancelled: impl Fn() -> bool,
        f: impl FnOnce(&mut TokenFile) -> anyhow::Result<T>,
    ) -> Result<(T, Option<TokenMutationReceipt>), MutateError> {
        let ctx = Self {
            store: RwLock::new(TokenFile::default()),
            stamp: Mutex::new(CachedStamp::Failed(DiskStamp::Missing)),
            path: path.to_path_buf(),
            v2_db: None,
        };
        ctx.mutate_with_locker(
            |lock_path| {
                crate::persistence::FileLock::lock_exclusive_with_timeout_and_cancel(
                    lock_path,
                    timeout,
                    &is_cancelled,
                )
            },
            f,
            || {},
            true,
        )
    }

    /// Run an interrupted-transaction recovery + transactional mutation under a
    /// SINGLE bounded, cancellable lock acquisition without first calling
    /// [`AuthCtx::load`] (which would wait unboundedly on a stalled writer if a
    /// transaction marker exists) (Round 32 P2-2).
    pub fn mutate_at_cancellable<T>(
        path: &Path,
        timeout: std::time::Duration,
        is_cancelled: impl Fn() -> bool,
        f: impl FnOnce(&mut TokenFile) -> anyhow::Result<T>,
    ) -> Result<T, MutateError> {
        let ctx = Self {
            store: RwLock::new(TokenFile::default()),
            stamp: Mutex::new(CachedStamp::Failed(DiskStamp::Missing)),
            path: path.to_path_buf(),
            v2_db: None,
        };
        ctx.mutate_cancellable(timeout, is_cancelled, f)
    }

    #[cfg(test)]
    pub(crate) fn mutate_with_post_publish_hook<T>(
        &self,
        f: impl FnOnce(&mut TokenFile) -> anyhow::Result<T>,
        after_publish: impl FnOnce(),
    ) -> Result<T, MutateError> {
        self.mutate_with_locker(
            crate::persistence::FileLock::lock_exclusive,
            f,
            after_publish,
            false,
        )
        .map(|(v, _)| v)
    }

    fn mutate_with_locker<T>(
        &self,
        acquire_lock: impl FnOnce(&Path) -> std::io::Result<crate::persistence::FileLock>,
        f: impl FnOnce(&mut TokenFile) -> anyhow::Result<T>,
        after_publish: impl FnOnce(),
        rollback_on_finalization_failure: bool,
    ) -> Result<(T, Option<TokenMutationReceipt>), MutateError> {
        #[cfg(test)]
        if let Some(hook) = TEST_BEFORE_MUTATE_LOCK_HOOK.with(|cell| cell.borrow_mut().take()) {
            hook(&self.path);
        }
        let mut store = self.store.write().unwrap_or_else(|e| e.into_inner());
        let _file_lock = acquire_lock(&tokens_lock_path(&self.path))
            .map_err(|e| MutateError::Persist(e.into()))?;
        if let Err(e) = recover_interrupted_token_tx_locked(&self.path) {
            *store = TokenFile::default();
            // Classify pre-publication peer recovery failure as retryable
            // `Failed` (so clearing the peer's `.cryo-tx` recovers
            // automatically without rewriting the live file), while preserving
            // any pre-existing `Conflict` from this context's own failed
            // publication (Round 55 P2-5).
            let cur = disk_stamp_of(&self.path);
            let mut stamp_guard = self.stamp.lock().unwrap_or_else(|e| e.into_inner());
            if *stamp_guard != CachedStamp::Conflict(cur) {
                *stamp_guard = CachedStamp::Failed(cur);
            }
            return Err(MutateError::Persist(e));
        }
        let (latest, loaded_stamp, orig_file_state) =
            match load_tokens_with_stamp_and_state(&self.path) {
                Ok(loaded) => loaded,
                Err(e) => {
                    *store = TokenFile::default();
                    *self.stamp.lock().unwrap_or_else(|e| e.into_inner()) =
                        CachedStamp::Failed(disk_stamp_of(&self.path));
                    return Err(MutateError::Persist(e));
                }
            };
        let mut draft = latest.clone();
        let out = f(&mut draft).map_err(MutateError::Rejected)?;
        if draft == latest {
            // Avoid rewriting an unchanged token store (e.g., `ensure_owner()`
            // when a valid owner token already exists) so concurrent external
            // rotation or revocation can never be overwritten (Round 29 P2-6).
            let live_stamp = disk_stamp_of(&self.path);
            if live_stamp == loaded_stamp {
                *store = draft;
                *self.stamp.lock().unwrap_or_else(|e| e.into_inner()) =
                    CachedStamp::Loaded(loaded_stamp);
            } else {
                match load_tokens_with_stamp(&self.path) {
                    Ok((fresh, fd_stamp)) => {
                        *store = fresh;
                        *self.stamp.lock().unwrap_or_else(|e| e.into_inner()) =
                            CachedStamp::Loaded(fd_stamp);
                    }
                    Err(_) => {
                        *store = TokenFile::default();
                        *self.stamp.lock().unwrap_or_else(|e| e.into_inner()) =
                            CachedStamp::Failed(live_stamp);
                    }
                }
            }
            return Ok((out, None));
        }
        let expected = match orig_file_state.as_ref() {
            None => crate::persistence::ExpectedFileState::MustBeAbsent,
            Some((orig_bytes, orig_id)) => crate::persistence::ExpectedFileState::MustMatch {
                id: *orig_id,
                bytes: orig_bytes.as_slice(),
            },
        };
        let (published_id, published_meta, published_bytes) =
            match save_tokens_checked_returning_receipt(&self.path, &draft, expected) {
                Ok(res) => res,
                Err(e) => {
                    // On partial-publication mismatch, clean up any leftover
                    // hard-linked staging file (e.g. `.cryohub-tokens.json.cryo-tmp.*`)
                    // under the held token lock via checked removal so serialized
                    // credentials never survive in a stray alias (Round 38 P3-1),
                    // and fail CLOSED instead of trusting or reactivating whatever
                    // currently sits at `self.path` (Round 30 P1-2). On clean
                    // pre-publish rejection (e.g. `FileIdentityMismatchError` where
                    // external rotation was preserved intact), reload immediately
                    // so live auth honors the latest valid store (or fails closed
                    // if disk is invalid).
                    let mut err = e;
                    if let Some(pm) = crate::persistence::partial_publish_mismatch(&err) {
                        let staged_id = pm.staged_still_at_dest;
                        let staged_bytes = pm.staged_bytes.clone();
                        let leftover_staging = pm.leftover_staging_path.clone();
                        let displaced_path = pm.displaced_path.clone();
                        let tx_marker_path = pm.tx_marker_path.clone();
                        let clean_before_fin = pm.published_cleanly_before_finalization_failure;
                        if let (Some(staging_path), Some(sb)) =
                            (leftover_staging, staged_bytes.as_ref())
                        {
                            if let Err(se) = crate::persistence::remove_regular_file_checked(
                                &staging_path,
                                "token store staging file",
                                crate::persistence::MAX_CONFIG_FILE_BYTES,
                                staged_id,
                                sb,
                            ) {
                                err = err.context(format!(
                                    "also failed to remove token store staging file {}: {se:#}",
                                    staging_path.display()
                                ));
                            }
                        }
                        if rollback_on_finalization_failure && clean_before_fin {
                            if let Some(ref sb) = staged_bytes {
                                let tx_dir = tokens_tx_dir(&self.path);
                                let rb_res: anyhow::Result<()> = match orig_file_state.as_ref() {
                                    Some((orig_bytes, orig_id)) => {
                                        // Clear verified leftover transaction artifacts
                                        // (`orig` backup and `tx_dir`) FIRST under the held
                                        // exclusive lock so rollback's isolated write using
                                        // `tx_dir` never collides with `ScopedAsideDir::create_at_exact`
                                        // (Round 53 P2-1).
                                        let mut pre_clean: anyhow::Result<()> = Ok(());
                                        if let Some(ref disp_p) = displaced_path {
                                            pre_clean =
                                                crate::persistence::remove_regular_file_checked(
                                                    disp_p,
                                                    "displaced token store backup",
                                                    crate::persistence::MAX_CONFIG_FILE_BYTES,
                                                    *orig_id,
                                                    orig_bytes,
                                                )
                                                .map(|_| ());
                                        }
                                        if pre_clean.is_ok()
                                            && (displaced_path.is_some()
                                                || tx_marker_path.is_some())
                                        {
                                            if let Err(de) = std::fs::remove_dir(&tx_dir) {
                                                if de.kind() != std::io::ErrorKind::NotFound {
                                                    pre_clean = Err(anyhow::Error::from(de)
                                                        .context(format!(
                                                            "failed to clear leftover token transaction directory {}",
                                                            tx_dir.display()
                                                        )));
                                                }
                                            }
                                        }
                                        pre_clean.and_then(|()| {
                                            crate::persistence::write_file_checked_no_follow_isolate_returning_meta(
                                                &self.path,
                                                "cryohub-tokens.json",
                                                orig_bytes,
                                                crate::persistence::MAX_CONFIG_FILE_BYTES,
                                                Some(0o600),
                                                crate::persistence::ExpectedFileState::MustMatch {
                                                    id: staged_id,
                                                    bytes: sb,
                                                },
                                                Some(&tx_dir),
                                            )
                                            .map(|_| ())
                                        })
                                    }
                                    None => crate::persistence::remove_regular_file_checked(
                                        &self.path,
                                        "cryohub-tokens.json",
                                        crate::persistence::MAX_CONFIG_FILE_BYTES,
                                        staged_id,
                                        sb,
                                    )
                                    .map(|_| ()),
                                };
                                match rb_res {
                                    Ok(()) => match load_tokens_with_stamp(&self.path) {
                                        Ok((fresh, fd_stamp)) => {
                                            *store = fresh;
                                            *self.stamp.lock().unwrap_or_else(|e| e.into_inner()) =
                                                CachedStamp::Loaded(fd_stamp);
                                        }
                                        Err(_) => {
                                            *store = TokenFile::default();
                                            *self.stamp.lock().unwrap_or_else(|e| e.into_inner()) =
                                                CachedStamp::Failed(disk_stamp_of(&self.path));
                                        }
                                    },
                                    Err(rb_err) => {
                                        err = err.context(format!(
                                            "also failed to roll back published token store after finalization failure: {rb_err:#}"
                                        ));
                                        *store = TokenFile::default();
                                        *self.stamp.lock().unwrap_or_else(|e| e.into_inner()) =
                                            CachedStamp::Conflict(disk_stamp_of(&self.path));
                                    }
                                }
                            } else {
                                *store = TokenFile::default();
                                *self.stamp.lock().unwrap_or_else(|e| e.into_inner()) =
                                    CachedStamp::Conflict(disk_stamp_of(&self.path));
                            }
                        } else {
                            *store = TokenFile::default();
                            *self.stamp.lock().unwrap_or_else(|e| e.into_inner()) =
                                CachedStamp::Conflict(disk_stamp_of(&self.path));
                        }
                    } else {
                        match load_tokens_with_stamp(&self.path) {
                            Ok((fresh, fd_stamp)) => {
                                *store = fresh;
                                *self.stamp.lock().unwrap_or_else(|e| e.into_inner()) =
                                    CachedStamp::Loaded(fd_stamp);
                            }
                            Err(_) => {
                                *store = TokenFile::default();
                                *self.stamp.lock().unwrap_or_else(|e| e.into_inner()) =
                                    CachedStamp::Failed(disk_stamp_of(&self.path));
                            }
                        }
                    }
                    return Err(MutateError::Persist(err));
                }
            };
        after_publish();
        // Bind the draft strictly to the FD-captured metadata of the exact file
        // we published (never to an unrelated replacement, Missing, or Invalid
        // entry observed after rename!) (P1-4).
        let published_stamp = DiskStamp::Regular(stamp_from_meta(&published_meta));
        let live_stamp = disk_stamp_of(&self.path);
        if live_stamp == published_stamp {
            *store = draft;
            *self.stamp.lock().unwrap_or_else(|e| e.into_inner()) =
                CachedStamp::Loaded(published_stamp);
        } else {
            match load_tokens_with_stamp(&self.path) {
                Ok((fresh, fd_stamp)) => {
                    *store = fresh;
                    *self.stamp.lock().unwrap_or_else(|e| e.into_inner()) =
                        CachedStamp::Loaded(fd_stamp);
                }
                Err(_) => {
                    *store = TokenFile::default();
                    *self.stamp.lock().unwrap_or_else(|e| e.into_inner()) =
                        CachedStamp::Failed(live_stamp);
                }
            }
        }
        let receipt = TokenMutationReceipt {
            path: self.path.clone(),
            prior_bytes: orig_file_state.map(|(bytes, _)| bytes),
            published_id,
            published_bytes,
        };
        Ok((out, Some(receipt)))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Access {
    Public,
    AnyToken,
    /// Discuss-tier chamber access (`POST /feedback`, `POST /voice/ticket`).
    /// Allowed for `Owner`, `Collaborator`, and `Visitor` invites scoped to
    /// this chamber.
    ChamberDiscuss(String),
    /// Collaborator-tier chamber access (`GET /messages`, `GET /files/{name}`,
    /// `GET /file`, `POST /send`, `POST /uploads`). Requires `Owner` or a
    /// `Collaborator` invite scoped to this chamber; a `Visitor` (Discuss-only)
    /// invite scoped to this chamber receives `403` so internal dev messages
    /// and attachments never leak to casual guests.
    ChamberCollaborate(String),
    OwnerOnly,
}

/// Classify a request. Chamber-scoped routes are the exact surface an invite
/// may use; every other `/api` route is owner-only BY DEFAULT so a future route
/// added without thinking about auth fails closed.
pub fn classify(method: &Method, path: &str) -> Access {
    // Segment-exact prefix: `/api` and `/api/...` are guarded, but `/apiary`
    // and `/api-v2` are ordinary public paths (a substring match would guard
    // — and 401 — every page whose name merely begins with "api").
    if path != "/api" && !path.starts_with("/api/") {
        return Access::Public;
    }
    let segments: Vec<&str> = path.trim_start_matches('/').split('/').collect();
    match (method.as_str(), segments.as_slice()) {
        ("GET", ["api", "chambers"]) => Access::AnyToken,
        ("GET", ["api", "events"]) => Access::AnyToken,
        ("GET", ["api", "whoami"]) => Access::AnyToken,
        // Discuss-tier guests (Visitors) get voice calls, their own private
        // call history, and private feedback submission only — never internal
        // dev chat messages or attachments.
        ("POST", ["api", "chambers", id, "feedback"]) => Access::ChamberDiscuss((*id).to_string()),
        ("POST", ["api", "chambers", id, "voice", "ticket"]) => {
            Access::ChamberDiscuss((*id).to_string())
        }
        ("GET", ["api", "chambers", id, "my-calls"]) => Access::ChamberDiscuss((*id).to_string()),
        ("GET", ["api", "chambers", id, "my-calls", _call_id, "transcript"]) => {
            Access::ChamberDiscuss((*id).to_string())
        }
        // Browser WebSockets cannot send `Authorization: Bearer` headers, so
        // the upgrade route is authenticated inside its handler using a
        // 30-second single-use ticket minted by `POST .../voice/ticket` above.
        // Without a valid ticket for the exact chamber, the handler returns 401.
        ("GET", ["api", "chambers", _id, "voice"]) => Access::Public,
        // Shared dev stream (messages, TODOs, attachments, transcripts, send,
        // uploads) requires Owner or Collaborator access.
        ("GET", ["api", "chambers", id, "messages"]) => {
            Access::ChamberCollaborate((*id).to_string())
        }
        ("GET", ["api", "chambers", id, "todos"]) => Access::ChamberCollaborate((*id).to_string()),
        ("POST", ["api", "chambers", id, "send" | "uploads"]) => {
            Access::ChamberCollaborate((*id).to_string())
        }
        ("GET", ["api", "chambers", id, "files", _name]) => {
            Access::ChamberCollaborate((*id).to_string())
        }
        ("GET", ["api", "chambers", id, "file"]) => Access::ChamberCollaborate((*id).to_string()),
        _ => Access::OwnerOnly,
    }
}

/// Does this invite scope cover chamber `id`?
///
/// Both sides are reduced to the canonical (encoded) form first, so it does not
/// matter whether the caller passes an encoded index id (the chamber list, the
/// SSE filter, the raw URI segment the guard reads) or a decoded path (what
/// axum's `Path` extractor hands a handler), nor which form the scope was
/// written in. `create_invite` canonicalizes scopes on the way in; stored
/// scopes are canonicalized here too so invites minted before that change keep
/// working.
pub fn scope_covers(chambers: &[String], id: &str) -> bool {
    let wanted = crate::hub::discovery::canonical_scope(&decode_chamber_id(id));
    chambers
        .iter()
        .any(|c| crate::hub::discovery::canonical_scope(c) == wanted)
}

/// Percent-decode a chamber id captured from the raw request URI, exactly
/// once, so it reaches `scope_covers` in the same form axum's `Path`
/// extractor hands to handlers (and `AppState::resolve`). Re-encoding an
/// already-encoded id would double-encode it (`%2F` → `%252F`) and never
/// match a stored scope. Ids with invalid percent escapes are left as-is.
pub fn decode_chamber_id(id: &str) -> String {
    urlencoding::decode(id)
        .map(|s| s.into_owned())
        .unwrap_or_else(|_| id.to_string())
}

pub fn apply_auth(router: Router, _app: Arc<AppState>, ctx: Arc<AuthCtx>) -> Router {
    router.layer(axum::middleware::from_fn(
        move |req: Request, next: Next| {
            let ctx = ctx.clone();
            async move { guard(&ctx, req, next).await }
        },
    ))
}

fn extract_setup_challenge(req: &Request) -> Option<String> {
    req.headers()
        .get(SETUP_CHALLENGE_HEADER)
        .and_then(|v| v.to_str().ok())
        .filter(|n| (32..=64).contains(&n.len()) && n.bytes().all(|b| b.is_ascii_hexdigit()))
        .map(str::to_string)
}

fn attach_setup_proof(resp: &mut Response, ctx: &AuthCtx, path: &str, nonce: &str) {
    let pid = std::process::id();
    if let Some(proof) = ctx.setup_challenge_proof(pid, path, nonce) {
        if let (Ok(proof_val), Ok(pid_val)) = (
            axum::http::HeaderValue::from_str(&proof),
            axum::http::HeaderValue::from_str(&pid.to_string()),
        ) {
            resp.headers_mut().insert(
                axum::http::header::HeaderName::from_static(SETUP_PROOF_HEADER),
                proof_val,
            );
            resp.headers_mut().insert(
                axum::http::header::HeaderName::from_static(SETUP_PID_HEADER),
                pid_val,
            );
            resp.headers_mut().insert(
                axum::http::header::CACHE_CONTROL,
                axum::http::HeaderValue::from_static("no-store"),
            );
        }
    }
}

async fn guard(ctx: &AuthCtx, mut req: Request, next: Next) -> Response {
    let access = classify(req.method(), req.uri().path());
    if access == Access::Public {
        let challenge = if req.method() == Method::GET && req.uri().path() == "/" {
            extract_setup_challenge(&req)
        } else {
            None
        };
        let mut resp = next.run(req).await;
        if let Some(nonce) = challenge {
            if matches!(
                resp.status(),
                StatusCode::OK | StatusCode::SERVICE_UNAVAILABLE
            ) {
                attach_setup_proof(&mut resp, ctx, "/", &nonce);
            }
        }
        return resp;
    }
    let whoami_challenge = if req.method() == Method::GET
        && req.uri().path() == "/api/whoami"
        && !req
            .headers()
            .contains_key(axum::http::header::AUTHORIZATION)
    {
        extract_setup_challenge(&req)
    } else {
        None
    };
    let bearer = req
        .headers()
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .map(str::to_string);
    let Some((bearer, role)) = bearer.and_then(|t| ctx.resolve(&t).map(|r| (t, r))) else {
        let mut resp = StatusCode::UNAUTHORIZED.into_response();
        if let Some(nonce) = whoami_challenge {
            // Unauthenticated `/api/whoami` remains strictly 401 Unauthorized,
            // while attaching a path-bound proof so `cryohub setup` can verify
            // that `/api/whoami` routes to this exact Cryohub process (not a
            // split-routed upstream) without ever transmitting a bearer token.
            resp.headers_mut().insert(
                axum::http::header::X_CONTENT_TYPE_OPTIONS,
                axum::http::HeaderValue::from_static("nosniff"),
            );
            resp.headers_mut().insert(
                axum::http::header::REFERRER_POLICY,
                axum::http::HeaderValue::from_static("no-referrer"),
            );
            attach_setup_proof(&mut resp, ctx, "/api/whoami", &nonce);
        }
        return resp;
    };
    let scope_matches_id = |chambers: &[String], id: &str| -> bool {
        if scope_covers(chambers, id) {
            return true;
        }
        if let Some(db) = ctx.v2_db() {
            let decoded = decode_chamber_id(id);
            if let Ok(Some(rec)) = db.resolve_chamber(&decoded) {
                return scope_covers(chambers, &rec.id);
            }
        }
        false
    };
    let allowed = match (&access, &role) {
        (_, Role::Owner) => true,
        (Access::AnyToken, _) => true,
        (Access::ChamberDiscuss(id), Role::Invite { chambers, .. }) => {
            if scope_matches_id(chambers, id) {
                true
            } else {
                // 404, not 403: invites must not be able to probe chamber ids.
                return StatusCode::NOT_FOUND.into_response();
            }
        }
        (
            Access::ChamberCollaborate(id),
            Role::Invite {
                chambers, access, ..
            },
        ) => {
            if !scope_matches_id(chambers, id) {
                // 404, not 403: invites must not be able to probe chamber ids.
                return StatusCode::NOT_FOUND.into_response();
            }
            if access.can_act() {
                true
            } else {
                return StatusCode::FORBIDDEN.into_response();
            }
        }
        (Access::OwnerOnly, Role::Invite { .. }) => {
            return StatusCode::FORBIDDEN.into_response();
        }
        (Access::Public, _) => unreachable!("handled above"),
    };
    debug_assert!(allowed);
    req.extensions_mut().insert(role);
    // The credential itself, so a handler holding a connection open can
    // re-check *it* rather than the name it resolved to (see `get_events`).
    req.extensions_mut().insert(BearerToken(bearer));
    next.run(req).await
}

#[cfg(test)]
#[path = "../unit_tests/hub/auth.rs"]
mod tests;
