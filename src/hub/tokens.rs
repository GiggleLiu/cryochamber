//! Bearer-token store for public-mode cryohub: one owner token, N named
//! invite tokens scoped to chamber ids. Backing file is JSON at
//! `~/.config/cryo/cryohub-tokens.json`, mode 0600. Revocation tombstones
//! (`revoked_at`) rather than deletes, so the audit trail survives.

use std::io::Read;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenFile {
    pub owner: Option<String>,
    #[serde(default)]
    pub invites: Vec<Invite>,
}

/// Access tier for an invite link.
///
/// - `Visitor` ("discuss link"): read room messages/files and start read-only
///   voice calls (project context + web search). Cannot write inbox messages,
///   upload attachments, or ask the voice agent to trigger chamber actions.
/// - `Collaborator` ("action link"): full room participation — voice calls
///   with `add_todo` (immediate wake), plus text invoke and attachment uploads.
///
/// Defaults to `Collaborator` so invites minted before this field existed keep
/// their previous permissions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InviteAccess {
    Visitor,
    #[default]
    Collaborator,
}

impl InviteAccess {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Visitor => "visitor",
            Self::Collaborator => "collaborator",
        }
    }

    pub fn can_act(self) -> bool {
        matches!(self, Self::Collaborator)
    }
}

impl std::str::FromStr for InviteAccess {
    type Err = anyhow::Error;

    fn from_str(s: &str) -> Result<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "visitor" | "discuss" | "read_only" | "readonly" => Ok(Self::Visitor),
            "collaborator" | "action" | "write" => Ok(Self::Collaborator),
            other => bail!("invalid invite access '{other}': expected 'visitor' or 'collaborator'"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Invite {
    #[serde(default)]
    pub token: String,
    pub name: String,
    #[serde(default)]
    pub chambers: Vec<String>,
    #[serde(default)]
    pub access: InviteAccess,
    #[serde(default)]
    pub created_at: String,
    #[serde(default)]
    pub revoked_at: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Role {
    Owner,
    Invite {
        name: String,
        chambers: Vec<String>,
        access: InviteAccess,
    },
}

impl Role {
    pub fn access_label(&self) -> &'static str {
        match self {
            Self::Owner => "owner",
            Self::Invite { access, .. } => access.as_str(),
        }
    }

    pub fn can_act(&self) -> bool {
        match self {
            Self::Owner => true,
            Self::Invite { access, .. } => access.can_act(),
        }
    }
}

/// 32 bytes from the OS CSPRNG, hex-encoded. No extra dependency: the hub
/// only runs on unix hosts (it already manages systemd/launchd services).
pub fn generate_token() -> Result<String> {
    let mut buf = [0u8; 32];
    std::fs::File::open("/dev/urandom")
        .context("open /dev/urandom")?
        .read_exact(&mut buf)
        .context("read /dev/urandom")?;
    Ok(buf.iter().map(|b| format!("{b:02x}")).collect())
}

/// Constant-time byte comparison — cheap insurance against timing probes.
fn ct_eq(a: &str, b: &str) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.bytes()
        .zip(b.bytes())
        .fold(0u8, |acc, (x, y)| acc | (x ^ y))
        == 0
}

fn is_default_access(access: &InviteAccess) -> bool {
    *access == InviteAccess::Collaborator
}

#[derive(Serialize)]
struct CompactInvite<'a> {
    #[serde(skip_serializing_if = "str::is_empty")]
    token: &'a str,
    name: &'a str,
    #[serde(skip_serializing_if = "<[String]>::is_empty")]
    chambers: &'a [String],
    #[serde(skip_serializing_if = "is_default_access")]
    access: InviteAccess,
    #[serde(skip_serializing_if = "str::is_empty")]
    created_at: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    revoked_at: &'a Option<String>,
}

#[derive(Serialize)]
struct CompactTokenFile<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    owner: &'a Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    invites: Vec<CompactInvite<'a>>,
}

/// Minimal round-trip-compatible compact JSON serializer omitting default
/// fields (`access == Collaborator`, `revoked_at == None`, empty `token` /
/// `chambers` / `created_at` / `invites`, `owner == None`). Guarantees legacy
/// near-limit stores — including accepted shorter tokens such as 32-character
/// hex tokens — never overflow `MAX_CONFIG_FILE_BYTES` on revocation (P2-7).
fn serialize_tokens_compact_minimal(tokens: &TokenFile) -> Result<String> {
    let view = CompactTokenFile {
        owner: &tokens.owner,
        invites: tokens
            .invites
            .iter()
            .map(|i| CompactInvite {
                token: &i.token,
                name: &i.name,
                chambers: &i.chambers,
                access: i.access,
                created_at: &i.created_at,
                revoked_at: &i.revoked_at,
            })
            .collect(),
    };
    Ok(serde_json::to_string(&view)?)
}

impl TokenFile {
    /// True when a persisted owner credential is usable as an HTTP
    /// `Authorization: Bearer <token>` value: non-empty visible ASCII
    /// (`0x21..=0x7E`, excluding whitespace, control characters, and non-ASCII
    /// bytes that `http::HeaderValue::to_str` rejects) (Round 20 P2-5, Round 21 P2-4).
    pub fn is_valid_owner_token(owner: &str) -> bool {
        !owner.is_empty() && owner.bytes().all(|b| b.is_ascii_graphic())
    }

    /// True when a token matches the Agent Console and native app `#invite=`
    /// URL-fragment grammar (`/^[0-9a-f]{32,}$/`) (Round 21 P2-4).
    pub fn is_console_link_compatible_token(token: &str) -> bool {
        token.len() >= 32
            && token
                .bytes()
                .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    }

    pub fn resolve(&self, bearer: &str) -> Option<Role> {
        if bearer.is_empty() {
            return None;
        }
        if let Some(owner) = &self.owner {
            if Self::is_valid_owner_token(owner) && ct_eq(owner, bearer) {
                return Some(Role::Owner);
            }
        }
        self.invites
            .iter()
            .filter(|i| i.revoked_at.is_none() && !i.token.is_empty())
            .find(|i| ct_eq(&i.token, bearer))
            .map(|i| Role::Invite {
                name: i.name.clone(),
                chambers: i.chambers.clone(),
                access: i.access,
            })
    }

    /// Compute the worst-case compact JSON byte length if every active invite
    /// in `self` were simultaneously revoked, ensuring token creation reserves
    /// headroom so revocation can never be blocked by `MAX_CONFIG_FILE_BYTES`.
    fn worst_case_revoked_compact_len(&self) -> Result<usize> {
        const WORST_CASE_REVOKED_TS: &str = "9999-12-31T23:59:59.999999999+00:0000000";
        let mut worst = self.clone();
        if worst.owner.is_none() {
            worst.owner = Some("0".repeat(64));
        }
        for inv in &mut worst.invites {
            if inv.revoked_at.is_none() {
                inv.revoked_at = Some(WORST_CASE_REVOKED_TS.to_string());
            }
        }
        Ok(serialize_tokens_compact_minimal(&worst)?.len())
    }

    /// Create the owner token if absent; return it either way.
    /// Rejects persisted empty/blank/control-corrupted owner credentials instead
    /// of returning unusable tokens to callers or setup (Round 20 P2-5).
    pub fn ensure_owner(&mut self) -> Result<String> {
        if let Some(owner) = &self.owner {
            if !Self::is_valid_owner_token(owner) {
                bail!(
                    "existing owner token in {} is empty or invalid (must be non-empty visible ASCII); remove the invalid `owner` entry (or delete the token file) and re-run `cryohub setup` or `cryohub token owner` to generate a new owner token",
                    default_tokens_path().display()
                );
            }
            return Ok(owner.clone());
        }
        let token = generate_token()?;
        let mut candidate = self.clone();
        candidate.owner = Some(token.clone());
        let worst_len = candidate.worst_case_revoked_compact_len()?;
        if worst_len as u64 > crate::persistence::MAX_CONFIG_FILE_BYTES {
            bail!(
                "token store exceeds {}-byte safety limit even with compact serialization ({worst_len} bytes)",
                crate::persistence::MAX_CONFIG_FILE_BYTES
            );
        }
        self.owner = Some(token.clone());
        Ok(token)
    }

    pub fn create_invite(&mut self, name: &str, chambers: Vec<String>) -> Result<Invite> {
        self.create_invite_with_access(name, chambers, InviteAccess::Collaborator)
    }

    pub fn create_invite_with_access(
        &mut self,
        name: &str,
        chambers: Vec<String>,
        access: InviteAccess,
    ) -> Result<Invite> {
        if name.trim().is_empty() {
            bail!("invite name is empty");
        }
        if self
            .invites
            .iter()
            .any(|i| i.name == name && i.revoked_at.is_none())
        {
            bail!("an active invite named '{name}' already exists");
        }
        // Store scopes in the canonical (encoded) form the chamber index keys
        // on. An operator may type either form on the CLI; normalizing here is
        // what lets the guard, the chamber list and the SSE filter all compare
        // the same string.
        let chambers: Vec<String> = chambers
            .iter()
            .map(|c| crate::hub::discovery::canonical_scope(c))
            .collect();
        let invite = Invite {
            token: generate_token()?,
            name: name.to_string(),
            chambers,
            access,
            created_at: chrono::Utc::now().to_rfc3339(),
            revoked_at: None,
        };
        let mut candidate = self.clone();
        candidate.invites.push(invite.clone());
        let worst_len = candidate.worst_case_revoked_compact_len()?;
        if worst_len as u64 > crate::persistence::MAX_CONFIG_FILE_BYTES {
            bail!(
                "token store is at capacity: adding invite '{name}' would exceed the {}-byte safety limit when reserving revocation headroom ({worst_len} bytes)",
                crate::persistence::MAX_CONFIG_FILE_BYTES
            );
        }
        self.invites.push(invite.clone());
        Ok(invite)
    }

    /// Tombstone the active invite with this name. Returns false if none.
    /// Guarantees the revoked store fits within [`crate::persistence::MAX_CONFIG_FILE_BYTES`]
    /// even for an externally constructed exact-capacity store with short tokens
    /// (such as 32-char hex tokens or shorter legacy tokens) by progressively
    /// compacting the tombstone (seconds-precision RFC3339 + clearing/omitting
    /// the dead secret token, then non-essential metadata, and only dropping the
    /// tombstone if no bounded representation can fit) (P2-7).
    pub fn revoke(&mut self, name: &str) -> bool {
        let Some(idx) = self
            .invites
            .iter()
            .position(|i| i.name == name && i.revoked_at.is_none())
        else {
            return false;
        };
        let now = chrono::Utc::now();
        self.invites[idx].revoked_at = Some(now.to_rfc3339());
        let fits = |tf: &TokenFile| -> bool {
            serialize_tokens_compact_minimal(tf)
                .is_ok_and(|s| s.len() as u64 <= crate::persistence::MAX_CONFIG_FILE_BYTES)
        };
        if !fits(self) {
            self.invites[idx].revoked_at =
                Some(now.to_rfc3339_opts(chrono::SecondsFormat::Secs, true));
            self.invites[idx].token.clear();
        }
        if !fits(self) {
            self.invites[idx].chambers.clear();
        }
        if !fits(self) {
            self.invites[idx].created_at.clear();
        }
        if !fits(self) {
            self.invites.remove(idx);
        }
        true
    }
}

/// Tokens live under the config root (honors `XDG_CONFIG_HOME`) rather than
/// `dirs::config_dir()` — see `crate::hub::paths::hub_tokens_path`.
pub fn default_tokens_path() -> PathBuf {
    crate::hub::paths::hub_tokens_path()
}

/// Deterministic sibling directory holding an isolated pre-mutation token
/// store during `isolate_before_publish` replacement so a crash (`SIGKILL` /
/// power loss) before publication can be detected and recovered under the
/// token lock instead of stranding existing invites/revocations (Round 31 P2-10).
pub(crate) fn tokens_tx_dir(path: &Path) -> PathBuf {
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("cryohub-tokens.json");
    path.with_file_name(format!(".{name}.cryo-tx"))
}

/// True when an unresolved transaction directory exists next to `path`.
pub(crate) fn tokens_tx_dir_exists(path: &Path) -> bool {
    std::fs::symlink_metadata(tokens_tx_dir(path)).is_ok()
}

/// Detect and recover (or reject if ambiguous/corrupt) an interrupted token
/// store transaction while the caller holds the exclusive token file lock
/// (`tokens_lock_path(path)`) (Round 31 P2-10).
///
/// - If `tokens_tx_dir(path)` does not exist: returns `Ok(())`.
/// - If `path` is absent AND `tx_dir/orig` is a valid non-symlink regular
///   `TokenFile` within `MAX_CONFIG_FILE_BYTES`: atomically restores `orig`
///   back to `path` via `RENAME_NOREPLACE`/hard-link, removes `tx_dir`, and
///   syncs the parent directory.
/// - Otherwise (both `path` and `tx_dir` exist, or `tx_dir` is a symlink/
///   non-directory, or `tx_dir/orig` is missing/corrupt/unreadable): refuses
///   automatic initialization with an explicit recovery error.
pub(crate) fn recover_interrupted_token_tx_locked(path: &Path) -> Result<()> {
    let tx_dir = tokens_tx_dir(path);
    let tx_meta = match std::fs::symlink_metadata(&tx_dir) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => {
            return Err(e).with_context(|| {
                format!(
                    "failed to inspect interrupted token transaction marker {}",
                    tx_dir.display()
                )
            });
        }
    };
    if tx_meta.file_type().is_symlink() || !tx_meta.file_type().is_dir() {
        bail!(
            "unresolved token transaction path {} is not a directory; inspect {} and resolve manually before retrying",
            tx_dir.display(),
            path.display()
        );
    }

    let orig_path = tx_dir.join("orig");
    let dest_exists = match std::fs::symlink_metadata(path) {
        Ok(_) => true,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
        Err(e) => {
            return Err(e).with_context(|| {
                format!(
                    "failed to inspect token store {} during transaction recovery",
                    path.display()
                )
            });
        }
    };
    if dest_exists {
        // Check whether publication already completed (deleted `orig`) and only
        // the empty transaction directory remained before the final `rmdir` +
        // parent sync (Round 33 P2-5). If `tx_dir` is strictly empty AND the
        // live token store is a valid regular `TokenFile`, clean up the stale
        // empty marker; otherwise refuse the genuinely ambiguous state!
        let mut entries = std::fs::read_dir(&tx_dir).with_context(|| {
            format!(
                "failed to inspect interrupted token transaction directory {}",
                tx_dir.display()
            )
        })?;
        if entries.next().is_none() {
            if let Ok(Some((live_bytes, _))) = crate::persistence::read_regular_file_bounded(
                path,
                "cryohub-tokens.json",
                crate::persistence::MAX_CONFIG_FILE_BYTES,
            ) {
                if std::str::from_utf8(&live_bytes)
                    .ok()
                    .and_then(|s| serde_json::from_str::<TokenFile>(s).ok())
                    .is_some()
                {
                    std::fs::remove_dir(&tx_dir).with_context(|| {
                        format!(
                            "failed to remove completed token transaction marker {}",
                            tx_dir.display()
                        )
                    })?;
                    if let Some(parent) = path.parent() {
                        crate::persistence::sync_parent_dir(parent)
                            .with_context(|| {
                                format!(
                                    "failed to sync parent directory {} after removing completed token transaction marker {}",
                                    parent.display(),
                                    tx_dir.display()
                                )
                            })
                            .map_err(|e| anyhow::Error::new(TokenRecoveryPostMutationError(e)))?;
                    }
                    return Ok(());
                }
            }
        }
        bail!(
            "unresolved interrupted token transaction at {} while {} also exists; \
             inspect both files and remove the obsolete transaction directory manually before retrying",
            tx_dir.display(),
            path.display()
        );
    }

    let Some((bytes, _)) = crate::persistence::read_regular_file_bounded(
        &orig_path,
        "interrupted token store backup",
        crate::persistence::MAX_CONFIG_FILE_BYTES,
    )
    .with_context(|| {
        format!(
            "interrupted token transaction at {} cannot be recovered automatically; \
             refusing to initialize an empty token store at {}",
            tx_dir.display(),
            path.display()
        )
    })?
    else {
        bail!(
            "interrupted token transaction directory {} has no recoverable `orig` file; \
             refusing to initialize an empty token store at {} — inspect and remove {} manually if intended",
            tx_dir.display(),
            path.display(),
            tx_dir.display()
        );
    };
    let raw = std::str::from_utf8(&bytes).with_context(|| {
        format!(
            "interrupted token transaction backup {} is not valid UTF-8; refusing to initialize empty store",
            orig_path.display()
        )
    })?;
    let _: TokenFile = serde_json::from_str(raw).with_context(|| {
        format!(
            "interrupted token transaction backup {} is not valid JSON; refusing to initialize empty store",
            orig_path.display()
        )
    })?;

    #[cfg(unix)]
    crate::persistence::restore_isolated_file_if_absent(&orig_path, path).with_context(|| {
        format!(
            "failed to restore interrupted token store from {} to {}",
            orig_path.display(),
            path.display()
        )
    })?;
    #[cfg(not(unix))]
    std::fs::rename(&orig_path, path).with_context(|| {
        format!(
            "failed to restore interrupted token store from {} to {}",
            orig_path.display(),
            path.display()
        )
    })?;
    std::fs::remove_dir(&tx_dir)
        .with_context(|| {
            format!(
                "failed to remove recovered token transaction directory {}",
                tx_dir.display()
            )
        })
        .map_err(|e| anyhow::Error::new(TokenRecoveryPostMutationError(e)))?;
    if let Some(parent) = path.parent() {
        crate::persistence::sync_parent_dir(parent)
            .with_context(|| {
                format!(
                    "failed to sync parent directory {} after recovering interrupted token transaction {}",
                    parent.display(),
                    tx_dir.display()
                )
            })
            .map_err(|e| anyhow::Error::new(TokenRecoveryPostMutationError(e)))?;
    }
    Ok(())
}

/// Typed error returned when interrupted-transaction recovery already modified
/// disk state (restoring `orig` or removing a completed transaction marker)
/// before a subsequent cleanup or parent-directory sync failed (Round 36 P3-5).
#[derive(Debug)]
pub struct TokenRecoveryPostMutationError(pub anyhow::Error);

impl std::fmt::Display for TokenRecoveryPostMutationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

impl std::error::Error for TokenRecoveryPostMutationError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(self.0.as_ref())
    }
}

pub fn is_token_recovery_post_mutation(err: &anyhow::Error) -> bool {
    err.chain()
        .any(|cause| cause.is::<TokenRecoveryPostMutationError>())
}

/// Typed error emitted when a read observes a missing token store while the
/// sibling transaction marker directory exists, indicating an in-flight or
/// interrupted isolate-before-publish transaction (Round 34 P2-1).
#[derive(Debug)]
pub struct TokenTransactionInProgressError(pub String);

impl std::fmt::Display for TokenTransactionInProgressError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for TokenTransactionInProgressError {}

pub fn is_token_tx_in_progress(err: &anyhow::Error) -> bool {
    err.chain()
        .any(|cause| cause.is::<TokenTransactionInProgressError>())
}

pub fn load_tokens(path: &Path) -> Result<TokenFile> {
    let Some((bytes, _)) = crate::persistence::read_regular_file_bounded(
        path,
        "cryohub-tokens.json",
        crate::persistence::MAX_CONFIG_FILE_BYTES,
    )
    .with_context(|| format!("read {path:?}"))?
    else {
        if tokens_tx_dir_exists(path) {
            return Err(anyhow::Error::new(TokenTransactionInProgressError(
                format!(
                    "detected interrupted token store transaction at {} while {} is missing; \
                     refusing to treat store as empty",
                    tokens_tx_dir(path).display(),
                    path.display()
                ),
            )));
        }
        return Ok(TokenFile::default());
    };
    let raw = String::from_utf8(bytes).with_context(|| format!("read {path:?}"))?;
    serde_json::from_str(&raw).with_context(|| format!("parse {path:?}"))
}

/// Sibling lock file serializing cross-process token read-modify-write
/// transactions (CLI + live `cryohub` server).
pub fn tokens_lock_path(path: &Path) -> PathBuf {
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("cryohub-tokens.json");
    path.with_file_name(format!(".{name}.lock"))
}

fn serialize_tokens_bounded(path: &Path, tokens: &TokenFile) -> Result<String> {
    let pretty = serde_json::to_string_pretty(tokens)?;
    if pretty.len() as u64 <= crate::persistence::MAX_CONFIG_FILE_BYTES {
        return Ok(pretty);
    }
    let compact = serde_json::to_string(tokens)?;
    if compact.len() as u64 <= crate::persistence::MAX_CONFIG_FILE_BYTES {
        return Ok(compact);
    }
    let minimal = serialize_tokens_compact_minimal(tokens)?;
    if minimal.len() as u64 <= crate::persistence::MAX_CONFIG_FILE_BYTES {
        return Ok(minimal);
    }
    anyhow::bail!(
        "serialized token store {} exceeds {}-byte safety limit even in minimal compact form ({} bytes); previous file preserved",
        path.display(),
        crate::persistence::MAX_CONFIG_FILE_BYTES,
        minimal.len()
    );
}

pub fn save_tokens(path: &Path, tokens: &TokenFile) -> Result<()> {
    let raw = serialize_tokens_bounded(path, tokens)?;
    crate::persistence::write_durable(path, raw).with_context(|| format!("write {path:?}"))?;
    Ok(())
}

pub(crate) type TokenSaveReceipt = (Option<(u64, u64)>, std::fs::Metadata, Vec<u8>);

pub(crate) fn save_tokens_checked_returning_receipt(
    path: &Path,
    tokens: &TokenFile,
    expected: crate::persistence::ExpectedFileState<'_>,
) -> Result<TokenSaveReceipt> {
    let bytes = serialize_tokens_bounded(path, tokens)?.into_bytes();
    // Use isolate-before-publish semantics so a concurrent external rotation
    // or revocation is ALWAYS verified before the draft is ever exposed at
    // `path` (Round 30 P1-2).
    let tx_dir = tokens_tx_dir(path);
    let (id, meta) = crate::persistence::write_file_checked_no_follow_isolate_returning_meta(
        path,
        "cryohub-tokens.json",
        &bytes,
        crate::persistence::MAX_CONFIG_FILE_BYTES,
        Some(0o600),
        expected,
        Some(&tx_dir),
    )
    .with_context(|| format!("write {path:?}"))?;
    Ok((id, meta, bytes))
}

#[cfg(test)]
#[path = "../unit_tests/hub/tokens.rs"]
mod tests;
