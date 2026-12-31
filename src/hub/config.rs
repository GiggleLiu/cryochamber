use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Persisted hub configuration (`cryohub.toml`).
///
/// Unknown keys are an error, not a warning: a misspelled key that loads
/// silently is worse than one that refuses, because the next `save_config`
/// would erase it and the operator would never learn why the setting had no
/// effect.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HubConfig {
    #[serde(default = "default_host")]
    pub host: String,
    #[serde(default = "default_port")]
    pub port: u16,
    #[serde(default = "default_chamber_root")]
    pub chamber_root: PathBuf,
    /// Agent command written into newly scaffolded chambers. Individual
    /// chambers can still override it in their own `cryo.toml`, and
    /// `cryo init --agent` overrides it for one scaffold operation.
    #[serde(default = "crate::config::default_agent")]
    pub default_agent: String,
    /// Sender name stamped on messages the owner sends in public mode. The
    /// owner's identity is the server's to decide, not the browser's.
    #[serde(default = "default_owner_name")]
    pub owner_name: String,
    /// Extra `Host` header values the hub accepts, on top of loopback and the
    /// bind host. A reverse proxy that preserves the public hostname (the
    /// documented Caddy deployment does) otherwise trips the DNS-rebinding
    /// guard and every request comes back 403.
    #[serde(default)]
    pub public_hosts: Vec<String>,
    /// Whether bearer auth is enforced. Defaults to `true`: a hub whose whole
    /// point is to be reachable from a phone should not have to be turned
    /// secure by hand, and sharing (invites) only works with auth on.
    /// Persisted, so a later plain `cryohub start` — or a reboot — cannot
    /// silently drop the hub back to open mode while a proxy is still
    /// publishing it to the internet; equally, a file that already spells
    /// `public = false` keeps its open mode across the upgrade.
    #[serde(default = "default_public")]
    pub public: bool,
    /// Overrides the console embedded in the binary. Set this only to serve a
    /// build from somewhere else, and make it absolute: the hub canonicalizes
    /// it from the service process's working directory, which launchd/systemd
    /// choose.
    #[serde(default)]
    pub console_dir: Option<PathBuf>,
}

impl HubConfig {
    /// Where the console is served from: an operator override, else the build
    /// embedded in the binary. Whether a build is actually there is decided
    /// per request, so an override directory may be filled without restarting.
    pub fn console_source(&self) -> crate::hub::routes::console::ConsoleSource {
        match &self.console_dir {
            Some(dir) => crate::hub::routes::console::ConsoleSource::Dir(dir.clone()),
            None => crate::hub::routes::console::ConsoleSource::Embedded,
        }
    }

    /// A relative `console_dir` would be resolved from the service process's
    /// working directory, which launchd/systemd choose — so it is refused
    /// before a service is installed rather than 503ing after a reboot.
    pub fn validate_console_dir(&self) -> anyhow::Result<()> {
        self.validate_console_dir_for(&crate::hub::paths::hub_config_path())
    }

    pub fn validate_console_dir_for(&self, config_path: &Path) -> anyhow::Result<()> {
        if let Some(dir) = &self.console_dir {
            anyhow::ensure!(
                dir.is_absolute(),
                "console_dir in {} must be an absolute path (got {})",
                config_path.display(),
                dir.display()
            );
        }
        Ok(())
    }

    /// A relative `chamber_root` would resolve against the invoking shell's
    /// working directory during `cryohub setup` but against the OS service's
    /// working directory (`hub_service_dir()`) at runtime — refuse relative
    /// paths before mutating files or installing a service (Round 46 P3-4).
    pub fn validate_chamber_root(&self) -> anyhow::Result<()> {
        self.validate_chamber_root_for(&crate::hub::paths::hub_config_path())
    }

    pub fn validate_chamber_root_for(&self, config_path: &Path) -> anyhow::Result<()> {
        anyhow::ensure!(
            self.chamber_root.is_absolute(),
            "chamber_root in {} must be an absolute path (got {})",
            config_path.display(),
            self.chamber_root.display()
        );
        Ok(())
    }
}

fn default_host() -> String {
    "127.0.0.1".to_string()
}

fn default_port() -> u16 {
    8765
}

fn default_chamber_root() -> PathBuf {
    crate::hub::paths::global_chambers_dir()
}

fn default_owner_name() -> String {
    "human".to_string()
}

fn default_public() -> bool {
    true
}

impl Default for HubConfig {
    fn default() -> Self {
        Self {
            host: default_host(),
            port: default_port(),
            chamber_root: default_chamber_root(),
            default_agent: crate::config::default_agent(),
            owner_name: default_owner_name(),
            public_hosts: Vec::new(),
            public: default_public(),
            console_dir: None,
        }
    }
}

/// The configured owner sender name, layered into every request so
/// `post_send` can stamp it without re-reading the config file.
#[derive(Debug, Clone)]
pub struct OwnerName(pub String);

pub fn load_config() -> Result<HubConfig> {
    crate::hub::paths::validate_xdg_env()?;
    load_config_at(&crate::hub::paths::hub_config_path())
}

/// Load `cryohub.toml` from an explicit file path so pre-restart validation can
/// check the exact configuration file an installed OS service will actually
/// read (Round 49 P2-3).
pub fn load_config_at(path: &Path) -> Result<HubConfig> {
    Ok(load_config_with_snapshot_at(path)?.0)
}

/// Returns `true` when raw `cryohub.toml` bytes explicitly define a
/// `default_agent` key (distinguishing an explicit `default_agent = "pi"`
/// override from an omitted key falling back to the built-in default).
pub fn config_bytes_have_explicit_default_agent(bytes: &[u8]) -> bool {
    let Ok(text) = std::str::from_utf8(bytes) else {
        return false;
    };
    let Ok(table) = toml::from_str::<toml::Table>(text) else {
        return false;
    };
    table.contains_key("default_agent")
}

/// Returns `true` when `path` exists as a regular `cryohub.toml` file and
/// explicitly specifies `default_agent`.
pub fn config_file_has_explicit_default_agent(path: &Path) -> bool {
    let Ok(Some((bytes, _))) = crate::persistence::read_regular_file_bounded(
        path,
        "cryohub.toml",
        crate::persistence::MAX_CONFIG_FILE_BYTES,
    ) else {
        return false;
    };
    config_bytes_have_explicit_default_agent(&bytes)
}

/// Load `cryohub.toml` together with its exact bounded raw bytes and Unix
/// `(dev, ino)` identity (`None` when absent) so checked read-modify-write
/// callers can refuse to clobber concurrent external edits (Round 57 P3-8).
pub fn load_config_with_snapshot_at(
    path: &Path,
) -> Result<(HubConfig, Option<crate::persistence::BoundedFileRead>)> {
    let snapshot = crate::persistence::read_regular_file_bounded(
        path,
        "cryohub.toml",
        crate::persistence::MAX_CONFIG_FILE_BYTES,
    )
    .with_context(|| format!("reading {}", path.display()))?;
    let Some((ref bytes, _)) = snapshot else {
        return Ok((HubConfig::default(), None));
    };
    // Name the file in every failure: a rejected unknown key says which key,
    // but `cryohub.toml` is not somewhere an operator would think to look
    // without being told where it is.
    let text = std::str::from_utf8(bytes).with_context(|| format!("reading {}", path.display()))?;
    let config: HubConfig =
        toml::from_str(text).with_context(|| format!("reading {}", path.display()))?;
    Ok((config, snapshot))
}

/// Checked atomic read-modify-write persistence of `cryohub.toml` against a
/// previously observed `snapshot` (from [`load_config_with_snapshot_at`]),
/// refusing to overwrite any concurrent external modification (Round 57 P3-8).
pub fn save_config_checked_at(
    path: &Path,
    config: &HubConfig,
    prior_snapshot: Option<&crate::persistence::BoundedFileRead>,
) -> Result<Vec<u8>> {
    let bytes = toml::to_string_pretty(config)?.into_bytes();
    if bytes.len() as u64 > crate::persistence::MAX_CONFIG_FILE_BYTES {
        anyhow::bail!(
            "serialized {} exceeds {}-byte safety limit ({} bytes); previous file preserved",
            path.display(),
            crate::persistence::MAX_CONFIG_FILE_BYTES,
            bytes.len()
        );
    }
    let expected = match prior_snapshot {
        Some((prev_bytes, prev_id)) => crate::persistence::ExpectedFileState::MustMatch {
            id: *prev_id,
            bytes: prev_bytes.as_slice(),
        },
        None => crate::persistence::ExpectedFileState::MustBeAbsent,
    };
    if let Err(pub_err) = crate::persistence::write_file_checked_no_follow(
        path,
        "cryohub.toml",
        &bytes,
        crate::persistence::MAX_CONFIG_FILE_BYTES,
        None,
        expected,
    ) {
        return Err(rollback_partial_config_publish(
            path,
            &bytes,
            prior_snapshot,
            pub_err,
        ));
    }
    Ok(bytes)
}

/// Guarded rollback when `write_file_checked_no_follow` fails AFTER cleanly
/// publishing `cryohub.toml` (e.g., parent dir fsync or temp-file cleanup
/// failed), restoring `prior` only if destination still matches the staged
/// identity and bytes (Round 67 P2-11).
pub(crate) fn rollback_partial_config_publish(
    path: &Path,
    published_bytes: &[u8],
    prior: Option<&crate::persistence::BoundedFileRead>,
    pub_err: anyhow::Error,
) -> anyhow::Error {
    if let Some(pm) = crate::persistence::partial_publish_mismatch(&pub_err) {
        if pm.published_cleanly_before_finalization_failure {
            let staged_id = pm.staged_still_at_dest;
            let staged_bytes = pm.staged_bytes.as_deref().unwrap_or(published_bytes);
            let mut rb_errs = Vec::new();
            if let Some(ref staging_p) = pm.leftover_staging_path {
                if let Err(se) = crate::persistence::remove_regular_file_checked(
                    staging_p,
                    "cryohub.toml staging file",
                    crate::persistence::MAX_CONFIG_FILE_BYTES,
                    staged_id,
                    staged_bytes,
                ) {
                    rb_errs.push(format!("remove staging file failed: {se:#}"));
                }
            }
            let restore_res: Result<()> = match prior {
                Some((orig_bytes, _)) => crate::persistence::write_file_checked_no_follow(
                    path,
                    "cryohub.toml",
                    orig_bytes,
                    crate::persistence::MAX_CONFIG_FILE_BYTES,
                    None,
                    crate::persistence::ExpectedFileState::MustMatch {
                        id: staged_id,
                        bytes: staged_bytes,
                    },
                )
                .map(|_| ()),
                None => crate::persistence::remove_regular_file_checked(
                    path,
                    "cryohub.toml",
                    crate::persistence::MAX_CONFIG_FILE_BYTES,
                    staged_id,
                    staged_bytes,
                )
                .map(|_| ()),
            };
            if let Err(re) = restore_res {
                rb_errs.push(format!("restore {} failed: {re:#}", path.display()));
            } else if let (Some(disp_p), Some((orig_bytes, orig_id))) =
                (pm.displaced_path.as_ref(), prior)
            {
                if let Err(de) = crate::persistence::remove_regular_file_checked(
                    disp_p,
                    "displaced cryohub.toml staging file",
                    crate::persistence::MAX_CONFIG_FILE_BYTES,
                    *orig_id,
                    orig_bytes,
                ) {
                    rb_errs.push(format!("remove displaced staging file failed: {de:#}"));
                }
            }
            if !rb_errs.is_empty() {
                return pub_err.context(format!(
                    "cryohub.toml finalization rollback issues: {}",
                    rb_errs.join("; ")
                ));
            }
        }
    }
    pub_err
}

/// Write the config atomically: the whole file lands under a temporary name
/// and is renamed into place, so a crash mid-write (or a concurrent reader)
/// Save `cryohub.toml` atomically and return the exact serialized bytes written.
pub fn save_config_returning_bytes(config: &HubConfig) -> Result<Vec<u8>> {
    crate::hub::paths::validate_xdg_env()?;
    let path = crate::hub::paths::hub_config_path();
    let bytes = toml::to_string_pretty(config)?.into_bytes();
    if bytes.len() as u64 > crate::persistence::MAX_CONFIG_FILE_BYTES {
        anyhow::bail!(
            "serialized {} exceeds {}-byte safety limit ({} bytes); previous file preserved",
            path.display(),
            crate::persistence::MAX_CONFIG_FILE_BYTES,
            bytes.len()
        );
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    crate::persistence::write_atomic(&path, &bytes)?;
    Ok(bytes)
}

/// Save `cryohub.toml` atomically so a concurrently running `cryohub daemon`
/// never sees a truncated `cryohub.toml`.
pub fn save_config(config: &HubConfig) -> Result<()> {
    save_config_returning_bytes(config).map(|_| ())
}

pub fn load_or_create_config() -> Result<HubConfig> {
    let config = load_config()?;
    if !crate::hub::paths::hub_config_path().exists() {
        save_config(&config)?;
    }
    Ok(config)
}

/// Apply CLI overrides to a loaded config, in memory only.
///
/// `public` is `None` when neither `--public` nor `--no-public` was given, in
/// which case the saved mode stands: turning auth *off* has to be an explicit
/// act, never a side effect of restarting without the flag.
pub fn overlay_config(
    mut config: HubConfig,
    host: Option<String>,
    port: Option<u16>,
    public: Option<bool>,
    default_agent: Option<String>,
) -> HubConfig {
    if let Some(host) = host {
        config.host = host;
    }
    if let Some(port) = port {
        config.port = port;
    }
    if let Some(public) = public {
        config.public = public;
    }
    if let Some(default_agent) = default_agent {
        config.default_agent = default_agent;
    }
    config
}

/// True when `host` names a loopback address (`localhost`, `127.0.0.0/8`, `::1`).
pub fn is_loopback_host(host: &str) -> bool {
    let trimmed = host.trim();
    let unbracketed = trimmed
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(trimmed);
    if unbracketed.eq_ignore_ascii_case("localhost") {
        return true;
    }
    unbracketed
        .parse::<std::net::IpAddr>()
        .is_ok_and(|ip| ip.is_loopback())
}

/// Validate that `host` uses bind-compatible syntax accepted by
/// `tokio::net::lookup_host((host, port))` (bare IPv4/IPv6 literal or valid
/// DNS hostname without surrounding whitespace, brackets, port suffixes, or
/// control characters) so invalid bind hosts are rejected BEFORE persisting
/// configuration or stopping a healthy service during restart (Round 65 P2-10).
pub fn validate_bind_host_syntax(host: &str) -> Result<()> {
    if host.is_empty()
        || host != host.trim()
        || host.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        anyhow::bail!(
            "Invalid bind host '{host}': must be a non-empty IP address or hostname with no whitespace"
        );
    }
    if host.contains('[') || host.contains(']') {
        anyhow::bail!(
            "Invalid bind host '{host}': omit brackets around IPv6 addresses (use e.g. '::1' instead of '[::1]')"
        );
    }
    if host.parse::<std::net::IpAddr>().is_ok() {
        return Ok(());
    }
    if host.contains(':')
        || host.contains('/')
        || host.contains('\\')
        || host.contains('@')
        || host.contains('?')
        || host.contains('#')
    {
        anyhow::bail!(
            "Invalid bind host '{host}': expected a bare IP address or DNS hostname without scheme or port"
        );
    }
    let trimmed_root = host.strip_suffix('.').unwrap_or(host);
    let valid_dns = !trimmed_root.is_empty()
        && trimmed_root.len() <= 253
        && trimmed_root.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        });
    if !valid_dns {
        anyhow::bail!(
            "Invalid bind host '{host}': expected a valid IP address (e.g. 127.0.0.1, ::1) or DNS hostname"
        );
    }
    Ok(())
}

/// Enforce that open (unauthenticated) mode may only bind loopback hosts, and
/// that every configured bind host uses valid bind-host syntax.
pub fn validate_bind_policy(host: &str, public: bool) -> Result<()> {
    validate_bind_host_syntax(host)?;
    if !public && !is_loopback_host(host) {
        anyhow::bail!(
            "Refusing to run open (unauthenticated) mode on non-loopback host '{host}'. \
             Bind to 127.0.0.1 / ::1 / localhost, or enable bearer authentication with --public."
        );
    }
    Ok(())
}

/// Enforce that open (unauthenticated) mode is not enabled while remote
/// reverse-proxy hostnames remain configured in `public_hosts`.
pub fn validate_open_mode_hosts(public_hosts: &[String], public: bool) -> Result<()> {
    if !public && public_hosts.iter().any(|h| !is_loopback_host(h)) {
        anyhow::bail!(
            "Refusing to run open (unauthenticated) mode while non-loopback `public_hosts` \
             are configured in cryohub.toml. Inspect `tailscale serve status` and remove your forwarding route first \
             (e.g. `tailscale serve --https=<port> off`, or `tailscale serve reset` only to clear all Serve routes) \
             and clear remote entries from `public_hosts`, or keep bearer auth enabled with --public."
        );
    }
    Ok(())
}

struct PinnedHubDir {
    path: PathBuf,
    canonical_dir: PathBuf,
    #[cfg(unix)]
    fd: std::sync::Arc<std::fs::File>,
    #[cfg(unix)]
    id: (u64, u64),
}

impl PinnedHubDir {
    fn capture(path: &Path, kind: &str) -> Result<Self> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let file = open_dir_flags(path, 0)
                .with_context(|| format!("Failed to open {kind} {}", path.display()))?;
            let meta = file
                .metadata()
                .with_context(|| format!("Failed to stat {kind} {}", path.display()))?;
            if !meta.file_type().is_dir() {
                anyhow::bail!("{kind} {} is not a directory", path.display());
            }
            let id = (meta.dev(), meta.ino());
            let canonical_dir = path
                .canonicalize()
                .with_context(|| format!("Failed to resolve {kind} {}", path.display()))?;
            let pinned = Self {
                path: path.to_path_buf(),
                canonical_dir,
                fd: std::sync::Arc::new(file),
                id,
            };
            if !pinned.matches_path(&pinned.canonical_dir) || !pinned.matches_path(path) {
                anyhow::bail!(
                    "{kind} '{}' changed identity during lock preparation; retry the command",
                    path.display()
                );
            }
            Ok(pinned)
        }
        #[cfg(not(unix))]
        {
            let canonical_dir = std::fs::canonicalize(path)
                .with_context(|| format!("Failed to resolve {kind} {}", path.display()))?;
            if !canonical_dir.is_dir() {
                anyhow::bail!("{kind} {} is not a directory", path.display());
            }
            Ok(Self {
                path: path.to_path_buf(),
                canonical_dir,
            })
        }
    }

    fn matches_path(&self, other: &Path) -> bool {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            std::fs::metadata(other)
                .ok()
                .is_some_and(|m| m.is_dir() && (m.dev(), m.ino()) == self.id)
        }
        #[cfg(not(unix))]
        {
            std::fs::canonicalize(other)
                .ok()
                .is_some_and(|c| c.is_dir() && c == self.canonical_dir)
        }
    }
}

/// Identity of a pinned Cryohub configuration directory captured at hub
/// startup or lock acquisition, retaining a shared open directory descriptor
/// for the Hub lifetime so directory deletion and inode reuse can never defeat
/// later identity checks (Round 59 P2-5, Round 67 P3-3).
#[derive(Clone, Debug)]
pub struct PinnedConfigDirId {
    canonical_dir: PathBuf,
    #[cfg(unix)]
    id: (u64, u64),
    #[cfg(unix)]
    _dir_fd: std::sync::Arc<std::fs::File>,
}

impl PartialEq for PinnedConfigDirId {
    fn eq(&self, other: &Self) -> bool {
        self.matches(other)
    }
}

impl Eq for PinnedConfigDirId {}

impl PinnedConfigDirId {
    /// Capture the identity of an existing configuration directory, returning
    /// `Ok(None)` if the directory does not yet exist on disk.
    pub fn capture_existing(dir: &Path) -> Result<Option<Self>> {
        if !dir.exists() {
            return Ok(None);
        }
        let pinned = PinnedHubDir::capture(dir, "Cryohub configuration directory")?;
        Ok(Some(Self {
            canonical_dir: pinned.canonical_dir,
            #[cfg(unix)]
            id: pinned.id,
            #[cfg(unix)]
            _dir_fd: pinned.fd,
        }))
    }

    pub fn canonical_dir(&self) -> &Path {
        &self.canonical_dir
    }

    pub fn matches(&self, other: &Self) -> bool {
        #[cfg(unix)]
        {
            self.id == other.id && self.canonical_dir == other.canonical_dir
        }
        #[cfg(not(unix))]
        {
            self.canonical_dir == other.canonical_dir
        }
    }
}

/// Cross-process exclusive transaction lock serializing every cooperating
/// Cryohub configuration writer and OS service lifecycle operation (`cryohub setup`,
/// `cryohub start`, `cryohub stop`, `cryohub restart`, and `POST /api/config`).
///
/// Acquires BOTH the configuration lock (`$XDG_CONFIG_HOME/cryo/cryohub.lock`)
/// AND the service-identity lock (`$XDG_STATE_HOME/cryo/hub/cryohub-service.lock`)
/// in a deterministic canonical path order, pinning BOTH directory identities
/// BEFORE acquiring the locks and re-verifying them immediately AFTER acquisition
/// so symlink retargeting while waiting for a contended lock fails closed
/// (Round 56 P2-4).
pub struct HubTransactionLock {
    #[allow(dead_code)]
    locks: Vec<crate::persistence::FileLock>,
    pinned_cfg_dir: PinnedHubDir,
    pinned_service_dir: PinnedHubDir,
}

impl HubTransactionLock {
    /// Verify that the Cryohub configuration and service-state directories
    /// still resolve to the exact directory identities pinned BEFORE
    /// transaction-lock acquisition (Round 56 P2-4, Round 57 P2-3).
    pub fn verify_config_dir_unchanged(&self) -> Result<()> {
        let current_cfg_dir = hub_lock_path()
            .parent()
            .context("Failed to determine Cryohub configuration directory")?
            .to_path_buf();
        if !self.pinned_cfg_dir.matches_path(&self.pinned_cfg_dir.path)
            || !self.pinned_cfg_dir.matches_path(&current_cfg_dir)
            || !self
                .pinned_cfg_dir
                .matches_path(&self.pinned_cfg_dir.canonical_dir)
        {
            anyhow::bail!(
                "Cryohub configuration directory '{}' changed identity while acquiring or holding the hub transaction lock; retry the command",
                self.pinned_cfg_dir.path.display()
            );
        }
        let current_svc_dir = crate::hub::paths::hub_service_dir();
        if !self
            .pinned_service_dir
            .matches_path(&self.pinned_service_dir.path)
            || !self.pinned_service_dir.matches_path(&current_svc_dir)
            || !self
                .pinned_service_dir
                .matches_path(&self.pinned_service_dir.canonical_dir)
        {
            anyhow::bail!(
                "Cryohub service state directory '{}' changed identity while acquiring or holding the hub transaction lock; retry the command",
                self.pinned_service_dir.path.display()
            );
        }
        Ok(())
    }

    /// Verified canonical configuration directory pinned before transaction
    /// lock acquisition (Round 57 P2-3).
    pub fn pinned_config_dir(&self) -> &Path {
        &self.pinned_cfg_dir.canonical_dir
    }

    /// Path to `cryohub.toml` inside the verified pinned configuration
    /// directory (Round 57 P2-3).
    pub fn pinned_config_path(&self) -> PathBuf {
        self.pinned_cfg_dir.canonical_dir.join("cryohub.toml")
    }

    /// Verified canonical service-state directory pinned before transaction
    /// lock acquisition (Round 57 P2-3).
    pub fn pinned_service_dir(&self) -> &Path {
        &self.pinned_service_dir.canonical_dir
    }

    /// Snapshot of the pinned configuration directory's canonical path and
    /// Unix `(dev, ino)` identity (Round 59 P2-5).
    pub fn pinned_config_dir_id(&self) -> PinnedConfigDirId {
        PinnedConfigDirId {
            canonical_dir: self.pinned_cfg_dir.canonical_dir.clone(),
            #[cfg(unix)]
            id: self.pinned_cfg_dir.id,
            #[cfg(unix)]
            _dir_fd: std::sync::Arc::clone(&self.pinned_cfg_dir.fd),
        }
    }
}

/// Path to the shared Cryohub configuration transaction lock file.
pub fn hub_lock_path() -> PathBuf {
    crate::hub::paths::hub_config_path().with_extension("lock")
}

/// Path to the shared Cryohub OS-service-identity transaction lock file.
pub fn hub_service_lock_path() -> PathBuf {
    crate::hub::paths::hub_service_dir().join("cryohub-service.lock")
}

struct PreparedHubLocks {
    pinned_cfg_dir: PinnedHubDir,
    pinned_service_dir: PinnedHubDir,
    paths: Vec<PathBuf>,
}

fn prepare_hub_locks() -> Result<PreparedHubLocks> {
    let cfg_lock = hub_lock_path();
    let cfg_dir = cfg_lock
        .parent()
        .context("Failed to determine Cryohub configuration directory")?
        .to_path_buf();
    let svc_lock = hub_service_lock_path();
    let svc_dir = svc_lock
        .parent()
        .context("Failed to determine Cryohub service state directory")?
        .to_path_buf();

    std::fs::create_dir_all(&cfg_dir).with_context(|| {
        format!(
            "Failed to create Cryohub configuration directory {}",
            cfg_dir.display()
        )
    })?;
    std::fs::create_dir_all(&svc_dir).with_context(|| {
        format!(
            "Failed to create Cryohub service state directory {}",
            svc_dir.display()
        )
    })?;

    let pinned_cfg_dir = PinnedHubDir::capture(&cfg_dir, "Cryohub configuration directory")?;
    let pinned_service_dir = PinnedHubDir::capture(&svc_dir, "Cryohub service state directory")?;

    let mut paths = vec![
        pinned_cfg_dir.canonical_dir.join("cryohub.lock"),
        pinned_service_dir
            .canonical_dir
            .join("cryohub-service.lock"),
    ];
    paths.sort();
    paths.dedup();
    Ok(PreparedHubLocks {
        pinned_cfg_dir,
        pinned_service_dir,
        paths,
    })
}

fn finalize_hub_lock(
    locks: Vec<crate::persistence::FileLock>,
    prepared: PreparedHubLocks,
) -> Result<HubTransactionLock> {
    let lock = HubTransactionLock {
        locks,
        pinned_cfg_dir: prepared.pinned_cfg_dir,
        pinned_service_dir: prepared.pinned_service_dir,
    };
    lock.verify_config_dir_unchanged()?;
    Ok(lock)
}

/// Block until both the configuration and service-identity locks are acquired
/// in globally consistent `(dev, ino)` order with symlink rejection and inode
/// deduplication (Round 57 P3-2).
pub fn acquire_hub_lock() -> Result<HubTransactionLock> {
    crate::hub::paths::validate_xdg_env()?;
    let prepared = prepare_hub_locks()?;
    let held = crate::persistence::FileLock::acquire_all_exclusive(&prepared.paths)
        .context("Failed to acquire hub transaction locks")?;
    finalize_hub_lock(held, prepared)
}

/// Non-blocking acquisition of the shared Cryohub transaction locks. Fails fast
/// if another Cryohub command is actively mutating config or the OS service.
pub fn try_acquire_hub_lock() -> Result<HubTransactionLock> {
    crate::hub::paths::validate_xdg_env()?;
    let prepared = prepare_hub_locks()?;
    match crate::persistence::FileLock::try_acquire_all_exclusive(&prepared.paths)
        .context("Failed to acquire hub transaction locks")?
    {
        Ok(held) => finalize_hub_lock(held, prepared),
        Err(lock_path) => anyhow::bail!(
            "Another Cryohub command is modifying hub configuration or the OS service (lock: {}). \
             Wait for it to finish and retry.",
            lock_path.display()
        ),
    }
}

/// Try acquiring both shared Cryohub transaction locks up to `timeout`. Returns
/// `Ok(None)` if either lock remains contended after `timeout`.
pub fn acquire_hub_lock_timeout(timeout: Duration) -> Result<Option<HubTransactionLock>> {
    crate::hub::paths::validate_xdg_env()?;
    let prepared = prepare_hub_locks()?;
    let deadline = Instant::now() + timeout;
    loop {
        match crate::persistence::FileLock::try_acquire_all_exclusive(&prepared.paths)
            .context("Failed to acquire hub transaction locks")?
        {
            Ok(held) => return Ok(Some(finalize_hub_lock(held, prepared)?)),
            Err(_) => {
                if Instant::now() >= deadline {
                    return Ok(None);
                }
                std::thread::sleep(Duration::from_millis(25));
            }
        }
    }
}

/// Validate all runtime invariants of a loaded [`HubConfig`] (bind host policy,
/// open-mode `public_hosts`, absolute `console_dir`, and absolute `chamber_root`).
pub fn validate_runtime_config(config: &HubConfig) -> Result<()> {
    validate_runtime_config_for(config, &crate::hub::paths::hub_config_path())
}

/// Validate all runtime invariants of a [`HubConfig`] loaded from an explicit
/// `config_path` so error messages point to the file that failed validation.
pub fn validate_runtime_config_for(config: &HubConfig, config_path: &Path) -> Result<()> {
    validate_bind_policy(&config.host, config.public)?;
    validate_open_mode_hosts(&config.public_hosts, config.public)?;
    config.validate_console_dir_for(config_path)?;
    config.validate_chamber_root_for(config_path)?;
    Ok(())
}

/// Verified publication receipt returned directly from checked `cryohub.toml`
/// persistence so startup rollback never infers ownership from a racy post-save
/// reread (Round 51 P2-3).
#[derive(Debug, Clone)]
pub struct ConfigMutationReceipt {
    pub path: PathBuf,
    pub prior_bytes: Option<Vec<u8>>,
    pub published_id: Option<(u64, u64)>,
    pub published_bytes: Vec<u8>,
}

/// Result of [`effective_config_locked_for_start`]: the validated effective
/// config, an optional [`ConfigMutationReceipt`] (`Some` only when this call
/// actually wrote `cryohub.toml`), plus the exact config path and pre-mutation
/// on-disk bytes captured under the exclusive hub lock (Round 52 P2-1).
#[derive(Debug)]
pub struct EffectiveConfigStartupResult {
    pub config: HubConfig,
    pub receipt: Option<ConfigMutationReceipt>,
    pub config_path: PathBuf,
    pub prior_bytes: Option<Vec<u8>>,
}

/// Load the hub config, apply any CLI overrides, and persist them via checked
/// atomic publication while the caller already holds [`HubTransactionLock`],
/// verifying the pinned configuration directory identity before reading and
/// before writing so symlink retargeting after lock acquisition can never write
/// into an unpinned directory (Round 57 P2-3).
pub fn effective_config_locked_for_start(
    lock: &HubTransactionLock,
    host: Option<String>,
    port: Option<u16>,
    public: Option<bool>,
    default_agent: Option<String>,
) -> Result<EffectiveConfigStartupResult> {
    effective_config_locked_for_start_with_policy(lock, host, port, public, default_agent, true)
}

/// Like [`effective_config_locked_for_start`], additionally enforcing
/// `port != 0` on the final locked effective configuration whenever
/// `allow_ephemeral_port` is `false` (persistent OS service startup) so an
/// edit setting `port = 0` after preview validation can never be persisted or
/// activated (Round 63 P3-1).
pub fn effective_config_locked_for_start_with_policy(
    lock: &HubTransactionLock,
    host: Option<String>,
    port: Option<u16>,
    public: Option<bool>,
    default_agent: Option<String>,
    allow_ephemeral_port: bool,
) -> Result<EffectiveConfigStartupResult> {
    crate::hub::paths::validate_xdg_env()?;
    lock.verify_config_dir_unchanged()?;
    let path = lock.pinned_config_path();
    let prior = crate::persistence::read_regular_file_bounded(
        &path,
        "cryohub.toml",
        crate::persistence::MAX_CONFIG_FILE_BYTES,
    )
    .with_context(|| format!("reading {}", path.display()))?;
    let base = match prior.as_ref() {
        None => HubConfig::default(),
        Some((bytes, _)) => {
            let text = std::str::from_utf8(bytes)
                .with_context(|| format!("reading {}", path.display()))?;
            toml::from_str(text).with_context(|| format!("reading {}", path.display()))?
        }
    };
    // Keep an explicitly requested ephemeral foreground port (`--port 0`) as a
    // runtime-only override so `cryohub.toml` never persists `port = 0` into
    // managed-service configuration (Round 64 P3-2).
    let ephemeral_port_override = allow_ephemeral_port && port == Some(0);
    let persisted_port = if ephemeral_port_override { None } else { port };
    let persisted_config =
        overlay_config(base.clone(), host, persisted_port, public, default_agent);
    let config = if ephemeral_port_override {
        let mut runtime = persisted_config.clone();
        runtime.port = 0;
        runtime
    } else {
        persisted_config.clone()
    };
    validate_runtime_config(&persisted_config)?;
    validate_runtime_config(&config)?;
    if !allow_ephemeral_port && config.port == 0 {
        anyhow::bail!(
            "Invalid port 0 for persistent Cryohub service (in {}); pass --port <1-65535> \
             (or use --foreground for an ephemeral port)",
            path.display()
        );
    }
    lock.verify_config_dir_unchanged()?;
    if prior.is_some() && persisted_config == base {
        return Ok(EffectiveConfigStartupResult {
            config,
            receipt: None,
            config_path: path,
            prior_bytes: prior.map(|(bytes, _)| bytes),
        });
    }
    let published_bytes = toml::to_string_pretty(&persisted_config)?.into_bytes();
    if published_bytes.len() as u64 > crate::persistence::MAX_CONFIG_FILE_BYTES {
        anyhow::bail!(
            "serialized {} exceeds {}-byte safety limit ({} bytes); previous file preserved",
            path.display(),
            crate::persistence::MAX_CONFIG_FILE_BYTES,
            published_bytes.len()
        );
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    lock.verify_config_dir_unchanged()?;
    let expected = match prior.as_ref() {
        None => crate::persistence::ExpectedFileState::MustBeAbsent,
        Some((orig_bytes, orig_id)) => crate::persistence::ExpectedFileState::MustMatch {
            id: *orig_id,
            bytes: orig_bytes.as_slice(),
        },
    };
    let published_id = match crate::persistence::write_file_checked_no_follow(
        &path,
        "cryohub.toml",
        &published_bytes,
        crate::persistence::MAX_CONFIG_FILE_BYTES,
        None,
        expected,
    ) {
        Ok(id) => id,
        Err(pub_err) => {
            return Err(rollback_partial_config_publish(
                &path,
                &published_bytes,
                prior.as_ref(),
                pub_err,
            ));
        }
    };
    let prior_bytes = prior.map(|(bytes, _)| bytes);
    let receipt = ConfigMutationReceipt {
        path: path.clone(),
        prior_bytes: prior_bytes.clone(),
        published_id,
        published_bytes,
    };
    Ok(EffectiveConfigStartupResult {
        config,
        receipt: Some(receipt),
        config_path: path,
        prior_bytes,
    })
}

/// Load the hub config, apply any CLI overrides, and persist them via checked
/// atomic publication while the caller already holds [`HubTransactionLock`],
/// returning `Some(ConfigMutationReceipt)` ONLY when this call actually wrote
/// `cryohub.toml` (Round 51 P2-3).
pub fn effective_config_locked_with_receipt(
    lock: &HubTransactionLock,
    host: Option<String>,
    port: Option<u16>,
    public: Option<bool>,
    default_agent: Option<String>,
) -> Result<(HubConfig, Option<ConfigMutationReceipt>)> {
    let res = effective_config_locked_for_start(lock, host, port, public, default_agent)?;
    Ok((res.config, res.receipt))
}

/// Load the hub config, apply any CLI overrides, and persist them while the
/// caller already holds [`HubTransactionLock`].
pub fn effective_config_locked(
    lock: &HubTransactionLock,
    host: Option<String>,
    port: Option<u16>,
    public: Option<bool>,
    default_agent: Option<String>,
) -> Result<HubConfig> {
    effective_config_locked_with_receipt(lock, host, port, public, default_agent)
        .map(|(cfg, _)| cfg)
}

/// Load the hub config, apply any CLI overrides, and persist them under the
/// shared hub transaction lock. This is the `cryohub start` path — the one
/// place flags become configuration. The service unit's `cryohub daemon` uses
/// [`overlay_config`] without saving.
pub fn effective_config(
    host: Option<String>,
    port: Option<u16>,
    public: Option<bool>,
    default_agent: Option<String>,
) -> Result<HubConfig> {
    let lock = acquire_hub_lock()?;
    effective_config_locked(&lock, host, port, public, default_agent)
}

#[cfg(unix)]
struct OwnedDirEntry {
    /// Resolved parent directory descriptor captured at creation time (following
    /// legitimate parent symlinks such as `/var -> /private/var` on macOS or a
    /// symlinked chamber root parent) so rollback removes only the exact child
    /// entry inside that verified parent directory (Round 53 P3-5).
    parent_fd: std::fs::File,
    parent_path: PathBuf,
    dir_name: std::ffi::OsString,
    /// Open `O_RDONLY | O_DIRECTORY | O_NOFOLLOW` descriptor pinning the created
    /// directory's `(dev, ino)` so the kernel cannot recycle the inode while
    /// startup is in flight (Round 52 P3-1).
    pinned_fd: std::fs::File,
    id: (u64, u64),
}

#[cfg(not(unix))]
struct OwnedDirEntry {
    path: PathBuf,
}

#[cfg(all(test, unix))]
pub(crate) type TestAfterMkdiratHook = Box<dyn FnMut(&Path)>;
#[cfg(all(test, unix))]
pub(crate) type TestBeforeDirRollbackIsolateHook = Box<dyn FnMut(&std::ffi::OsStr)>;
#[cfg(all(test, unix))]
pub(crate) type TestAfterDirRollbackIsolateHook = Box<dyn FnMut(&Path, &Path)>;

#[cfg(all(test, unix))]
std::thread_local! {
    static TEST_AFTER_MKDIRAT_HOOK: std::cell::RefCell<Option<TestAfterMkdiratHook>> =
        std::cell::RefCell::new(None);
    static TEST_BEFORE_DIR_ROLLBACK_ISOLATE_HOOK: std::cell::RefCell<Option<TestBeforeDirRollbackIsolateHook>> =
        std::cell::RefCell::new(None);
    static TEST_AFTER_DIR_ROLLBACK_ISOLATE_HOOK: std::cell::RefCell<Option<TestAfterDirRollbackIsolateHook>> =
        std::cell::RefCell::new(None);
}

#[cfg(all(test, unix))]
pub(crate) fn set_test_after_mkdirat_hook(hook: Option<TestAfterMkdiratHook>) {
    TEST_AFTER_MKDIRAT_HOOK.with(|cell| *cell.borrow_mut() = hook);
}

#[cfg(all(test, unix))]
pub(crate) fn set_test_before_dir_rollback_isolate_hook(
    hook: Option<TestBeforeDirRollbackIsolateHook>,
) {
    TEST_BEFORE_DIR_ROLLBACK_ISOLATE_HOOK.with(|cell| *cell.borrow_mut() = hook);
}

#[cfg(all(test, unix))]
pub(crate) fn set_test_after_dir_rollback_isolate_hook(
    hook: Option<TestAfterDirRollbackIsolateHook>,
) {
    TEST_AFTER_DIR_ROLLBACK_ISOLATE_HOOK.with(|cell| *cell.borrow_mut() = hook);
}

#[cfg(unix)]
fn open_dir_flags(path: &Path, extra_flags: libc::c_int) -> std::io::Result<std::fs::File> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::io::FromRawFd;

    let c_path = CString::new(path.as_os_str().as_bytes()).map_err(|_| {
        std::io::Error::new(std::io::ErrorKind::InvalidInput, "path contains NUL byte")
    })?;
    let fd = unsafe {
        libc::open(
            c_path.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC | extra_flags,
        )
    };
    if fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(unsafe { std::fs::File::from_raw_fd(fd) })
}

#[cfg(unix)]
fn openat_dir_flags(
    parent_fd: &std::fs::File,
    c_name: &std::ffi::CStr,
    extra_flags: libc::c_int,
) -> std::io::Result<std::fs::File> {
    use std::os::unix::io::{AsRawFd, FromRawFd};

    let fd = unsafe {
        libc::openat(
            parent_fd.as_raw_fd(),
            c_name.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC | extra_flags,
        )
    };
    if fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(unsafe { std::fs::File::from_raw_fd(fd) })
}

/// Guard owning only the empty directories actually created by
/// [`create_owned_dirs`], pinned by parent FD + non-following child FD + Unix
/// `(dev, ino)` identity so rollback works cleanly even under symlinked parents
/// without ever deleting an externally created, populated, or replaced dir
/// (Round 51 P2-3, Round 53 P3-5, Round 54 P2-5/P3-1).
#[derive(Default)]
pub struct OwnedDirGuard {
    entries: Vec<OwnedDirEntry>,
}

impl OwnedDirGuard {
    pub fn rollback(&mut self) -> Result<()> {
        remove_owned_dirs(&mut self.entries)
    }
}

/// Create `target` and any missing parent directories one component at a time,
/// returning an [`OwnedDirGuard`] that rolls back ONLY directories actually
/// created by THIS call.
pub fn create_owned_dirs(target: &Path) -> Result<OwnedDirGuard> {
    Ok(OwnedDirGuard {
        entries: create_dirs_recording_owned(target)?,
    })
}

/// Create `target` and any missing parent directories one component at a time
/// using descriptor-relative `mkdirat` + `openat(O_NOFOLLOW)` + `fdopendir` on
/// Unix, pinning an open non-following directory descriptor and resolved parent
/// descriptor with Unix `(dev, ino)` identity ONLY for directories actually
/// created by THIS operation so retargeting a parent symlink during capture
/// cannot claim an unrelated directory (Round 51 P2-3, Round 52 P3-1, Round 53
/// P3-5, Round 54 P3-1).
fn create_dirs_recording_owned(target: &Path) -> Result<Vec<OwnedDirEntry>> {
    #[cfg(unix)]
    {
        use std::ffi::{CString, OsString};
        use std::os::unix::ffi::OsStrExt;
        use std::os::unix::fs::MetadataExt;
        use std::os::unix::io::AsRawFd;

        let mut missing_names: Vec<(OsString, PathBuf)> = Vec::new();
        let mut cur = target;
        while !cur.exists() {
            let Some(name) = cur.file_name() else {
                break;
            };
            missing_names.push((name.to_os_string(), cur.to_path_buf()));
            match cur.parent() {
                Some(p) if !p.as_os_str().is_empty() => cur = p,
                _ => {
                    cur = Path::new(".");
                    break;
                }
            }
        }
        if missing_names.is_empty() {
            if !std::fs::metadata(target).is_ok_and(|m| m.is_dir()) {
                anyhow::bail!("{} already exists and is not a directory", target.display());
            }
            return Ok(Vec::new());
        }
        let mut cur_parent_fd = open_dir_flags(cur, 0)
            .with_context(|| format!("failed to open parent directory {}", cur.display()))?;
        let mut created = Vec::new();
        for (comp_name, display_path) in missing_names.into_iter().rev() {
            let c_name = CString::new(comp_name.as_bytes()).map_err(|_| {
                unwind_owned_dirs_with_err(
                    &mut created,
                    anyhow::anyhow!(
                        "directory name in {} contains NUL byte",
                        display_path.display()
                    ),
                )
            })?;
            // Create a private temporary directory inside `cur_parent_fd`, pin
            // its non-following FD and `(dev, ino)` BEFORE publication, then
            // atomically publish it to `c_name` via `renameat_dir_noreplace` so
            // a concurrent replacement of `c_name` immediately after creation
            // can never have its inode claimed as owned (Round 55 P3-1).
            let mut tmp_created: Option<(CString, std::fs::File, (u64, u64))> = None;
            for attempt in 0..32u32 {
                let tmp_str = format!(
                    ".cryo-dir-tmp.{}.{}.{}",
                    std::process::id(),
                    crate::state::new_instance_id(),
                    attempt
                );
                let Ok(c_tmp) = CString::new(tmp_str) else {
                    continue;
                };
                let rc = unsafe { libc::mkdirat(cur_parent_fd.as_raw_fd(), c_tmp.as_ptr(), 0o777) };
                if rc == 0 {
                    match openat_dir_flags(&cur_parent_fd, &c_tmp, libc::O_NOFOLLOW) {
                        Ok(pinned) => match pinned.metadata() {
                            Ok(meta)
                                if meta.file_type().is_dir()
                                    && meta.uid() == unsafe { libc::geteuid() }
                                    && crate::persistence::is_dir_fd_empty(&pinned)
                                        .unwrap_or(false) =>
                            {
                                tmp_created = Some((c_tmp, pinned, (meta.dev(), meta.ino())));
                                break;
                            }
                            _ => {
                                unsafe {
                                    let _ = libc::unlinkat(
                                        cur_parent_fd.as_raw_fd(),
                                        c_tmp.as_ptr(),
                                        libc::AT_REMOVEDIR,
                                    );
                                }
                                break;
                            }
                        },
                        Err(_) => {
                            unsafe {
                                let _ = libc::unlinkat(
                                    cur_parent_fd.as_raw_fd(),
                                    c_tmp.as_ptr(),
                                    libc::AT_REMOVEDIR,
                                );
                            }
                            break;
                        }
                    }
                } else {
                    let e = std::io::Error::last_os_error();
                    if e.kind() == std::io::ErrorKind::AlreadyExists {
                        continue;
                    }
                    return Err(unwind_owned_dirs_with_err(
                        &mut created,
                        anyhow::Error::new(e).context(format!(
                            "failed to create directory {}",
                            display_path.display()
                        )),
                    ));
                }
            }

            if let Some((c_tmp, pinned, pinned_id)) = tmp_created {
                match crate::persistence::renameat_dir_noreplace(
                    cur_parent_fd.as_raw_fd(),
                    &c_tmp,
                    &c_name,
                ) {
                    Ok(()) => {
                        #[cfg(test)]
                        TEST_AFTER_MKDIRAT_HOOK.with(|cell| {
                            if let Some(ref mut hook) = *cell.borrow_mut() {
                                hook(&display_path);
                            }
                        });
                        if let (Ok(parent_clone), Ok(pinned_clone)) =
                            (cur_parent_fd.try_clone(), pinned.try_clone())
                        {
                            created.push(OwnedDirEntry {
                                parent_fd: parent_clone,
                                parent_path: display_path
                                    .parent()
                                    .map(Path::to_path_buf)
                                    .unwrap_or_default(),
                                dir_name: comp_name,
                                pinned_fd: pinned_clone,
                                id: pinned_id,
                            });
                        }
                        cur_parent_fd = pinned;
                        continue;
                    }
                    Err(e)
                        if e.kind() == std::io::ErrorKind::AlreadyExists
                            || e.raw_os_error() == Some(libc::ENOTEMPTY) =>
                    {
                        drop(pinned);
                        unsafe {
                            let _ = libc::unlinkat(
                                cur_parent_fd.as_raw_fd(),
                                c_tmp.as_ptr(),
                                libc::AT_REMOVEDIR,
                            );
                        }
                        match openat_dir_flags(&cur_parent_fd, &c_name, 0) {
                            Ok(existing_dir) => {
                                cur_parent_fd = existing_dir;
                                continue;
                            }
                            Err(oe) => {
                                return Err(unwind_owned_dirs_with_err(
                                    &mut created,
                                    anyhow::Error::new(oe).context(format!(
                                        "{} already exists and is not a directory",
                                        display_path.display()
                                    )),
                                ));
                            }
                        }
                    }
                    Err(e)
                        if matches!(
                            e.raw_os_error(),
                            Some(libc::ENOSYS | libc::ENOTSUP | libc::EINVAL)
                        ) =>
                    {
                        // Filesystem does not support atomic no-replace directory
                        // rename: remove staging dir and fall back to plain
                        // `mkdirat` WITHOUT recording rollback ownership (never
                        // risking deletion of an unprovable replacement dir).
                        drop(pinned);
                        unsafe {
                            let _ = libc::unlinkat(
                                cur_parent_fd.as_raw_fd(),
                                c_tmp.as_ptr(),
                                libc::AT_REMOVEDIR,
                            );
                        }
                    }
                    Err(e) => {
                        drop(pinned);
                        unsafe {
                            let _ = libc::unlinkat(
                                cur_parent_fd.as_raw_fd(),
                                c_tmp.as_ptr(),
                                libc::AT_REMOVEDIR,
                            );
                        }
                        return Err(unwind_owned_dirs_with_err(
                            &mut created,
                            anyhow::Error::new(e).context(format!(
                                "failed to create directory {}",
                                display_path.display()
                            )),
                        ));
                    }
                }
            }

            // Fallback path (only when atomic no-replace rename is unsupported
            // by the filesystem): create directly without claiming rollback ownership.
            let rc = unsafe { libc::mkdirat(cur_parent_fd.as_raw_fd(), c_name.as_ptr(), 0o777) };
            if rc == 0 {
                match openat_dir_flags(&cur_parent_fd, &c_name, 0) {
                    Ok(dir_fd) => cur_parent_fd = dir_fd,
                    Err(e) => {
                        return Err(unwind_owned_dirs_with_err(
                            &mut created,
                            anyhow::Error::new(e).context(format!(
                                "failed to open newly created directory {}",
                                display_path.display()
                            )),
                        ));
                    }
                }
            } else {
                let e = std::io::Error::last_os_error();
                if e.kind() == std::io::ErrorKind::AlreadyExists {
                    match openat_dir_flags(&cur_parent_fd, &c_name, 0) {
                        Ok(existing_dir) => {
                            cur_parent_fd = existing_dir;
                        }
                        Err(oe) => {
                            return Err(unwind_owned_dirs_with_err(
                                &mut created,
                                anyhow::Error::new(oe).context(format!(
                                    "{} already exists and is not a directory",
                                    display_path.display()
                                )),
                            ));
                        }
                    }
                } else {
                    return Err(unwind_owned_dirs_with_err(
                        &mut created,
                        anyhow::Error::new(e).context(format!(
                            "failed to create directory {}",
                            display_path.display()
                        )),
                    ));
                }
            }
        }
        Ok(created)
    }
    #[cfg(not(unix))]
    {
        let mut missing = Vec::new();
        let mut cur = Some(target);
        while let Some(dir) = cur {
            if dir.exists() {
                break;
            }
            missing.push(dir.to_path_buf());
            cur = dir.parent();
        }
        if missing.is_empty() && !std::fs::metadata(target).is_ok_and(|m| m.is_dir()) {
            anyhow::bail!("{} already exists and is not a directory", target.display());
        }
        let mut created = Vec::new();
        for dir in missing.into_iter().rev() {
            match std::fs::create_dir(&dir) {
                Ok(()) => {
                    created.push(OwnedDirEntry { path: dir });
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    if !std::fs::metadata(&dir).is_ok_and(|m| m.is_dir()) {
                        return Err(unwind_owned_dirs_with_err(
                            &mut created,
                            anyhow::Error::new(e).context(format!(
                                "{} already exists and is not a directory",
                                dir.display()
                            )),
                        ));
                    }
                }
                Err(e) => {
                    return Err(unwind_owned_dirs_with_err(
                        &mut created,
                        anyhow::Error::new(e)
                            .context(format!("failed to create directory {}", dir.display())),
                    ));
                }
            }
        }
        Ok(created)
    }
}

fn unwind_owned_dirs_with_err(
    created: &mut Vec<OwnedDirEntry>,
    primary: anyhow::Error,
) -> anyhow::Error {
    match remove_owned_dirs(created) {
        Ok(()) => primary,
        Err(rb_err) => primary.context(format!("directory creation rollback issue: {rb_err:#}")),
    }
}

fn remove_owned_dirs(created: &mut Vec<OwnedDirEntry>) -> Result<()> {
    while let Some(entry) = created.pop() {
        #[cfg(unix)]
        {
            use std::ffi::CString;
            use std::os::unix::ffi::OsStrExt;
            use std::os::unix::io::AsRawFd;

            let Ok(c_name) = CString::new(entry.dir_name.as_bytes()) else {
                continue;
            };
            let parent_raw = entry.parent_fd.as_raw_fd();
            // Skip already-populated directories BEFORE moving them aside so
            // external files added to a newly created directory are never
            // temporarily displaced into `.cryo-dir-rm.*` (Round 57 P2-5).
            match crate::persistence::is_dir_fd_empty(&entry.pinned_fd) {
                Ok(true) => {}
                Ok(false) | Err(_) => {
                    drop(entry);
                    continue;
                }
            }
            // Quick non-destructive pre-check so obviously external or
            // replaced entries are never moved at all.
            let mut st: libc::stat = unsafe { std::mem::zeroed() };
            let rc = unsafe {
                libc::fstatat(
                    parent_raw,
                    c_name.as_ptr(),
                    &mut st,
                    libc::AT_SYMLINK_NOFOLLOW,
                )
            };
            #[allow(clippy::unnecessary_cast)]
            let matches_owned_dir = rc == 0
                && (st.st_mode & libc::S_IFMT) == libc::S_IFDIR
                && (st.st_dev as u64, st.st_ino as u64) == entry.id;
            if matches_owned_dir {
                #[cfg(test)]
                TEST_BEFORE_DIR_ROLLBACK_ISOLATE_HOOK.with(|cell| {
                    if let Some(hook) = cell.borrow_mut().as_mut() {
                        hook(&entry.dir_name);
                    }
                });
                // Atomically isolate the candidate directory to a unique sibling
                // name via RENAME_NOREPLACE / RENAME_EXCL, re-verify its
                // `(dev, ino)` identity AFTER isolation while `pinned_fd`
                // prevents inode recycling, and only then call `unlinkat(...,
                // AT_REMOVEDIR)`. Any restoration failure propagates with the
                // exact preserved path and halts ancestor cleanup (Round 56 P3-2,
                // Round 57 P2-5).
                let mut isolated: Option<(String, CString)> = None;
                for _ in 0..16 {
                    let candidate = format!(
                        ".cryo-dir-rm.{}.{}",
                        std::process::id(),
                        crate::state::new_instance_id()
                    );
                    let Ok(c_iso) = CString::new(candidate.as_str()) else {
                        break;
                    };
                    match crate::persistence::renameat_dir_noreplace(parent_raw, &c_name, &c_iso) {
                        Ok(()) => {
                            isolated = Some((candidate, c_iso));
                            break;
                        }
                        Err(e)
                            if e.kind() == std::io::ErrorKind::AlreadyExists
                                || e.raw_os_error() == Some(libc::ENOTEMPTY) =>
                        {
                            continue;
                        }
                        Err(_) => break,
                    }
                }
                if let Some((iso_name, c_iso)) = isolated {
                    let orig_path = entry.parent_path.join(&entry.dir_name);
                    let preserved_path = entry.parent_path.join(&iso_name);
                    #[cfg(test)]
                    TEST_AFTER_DIR_ROLLBACK_ISOLATE_HOOK.with(|cell| {
                        if let Some(hook) = cell.borrow_mut().as_mut() {
                            hook(&orig_path, &preserved_path);
                        }
                    });
                    let mut iso_st: libc::stat = unsafe { std::mem::zeroed() };
                    let iso_rc = unsafe {
                        libc::fstatat(
                            parent_raw,
                            c_iso.as_ptr(),
                            &mut iso_st,
                            libc::AT_SYMLINK_NOFOLLOW,
                        )
                    };
                    #[allow(clippy::unnecessary_cast)]
                    let iso_matches = iso_rc == 0
                        && (iso_st.st_mode & libc::S_IFMT) == libc::S_IFDIR
                        && (iso_st.st_dev as u64, iso_st.st_ino as u64) == entry.id;
                    if iso_matches {
                        let unl_rc = unsafe {
                            libc::unlinkat(parent_raw, c_iso.as_ptr(), libc::AT_REMOVEDIR)
                        };
                        if unl_rc != 0 {
                            if let Err(restore_err) = crate::persistence::renameat_dir_noreplace(
                                parent_raw, &c_iso, &c_name,
                            ) {
                                // Stop ancestor cleanup immediately so the preserved
                                // directory stays reachable inside its intact parent!
                                created.clear();
                                drop(entry);
                                anyhow::bail!(
                                    "failed to restore populated directory '{}' after rollback isolation \
                                     (original pathname may have been recreated concurrently); \
                                     directory preserved at '{}': {restore_err}",
                                    orig_path.display(),
                                    preserved_path.display()
                                );
                            }
                            // Child still exists inside parent, so no ancestor can be empty.
                            created.clear();
                            drop(entry);
                            return Ok(());
                        }
                    } else if let Err(restore_err) =
                        crate::persistence::renameat_dir_noreplace(parent_raw, &c_iso, &c_name)
                    {
                        created.clear();
                        drop(entry);
                        anyhow::bail!(
                            "failed to restore concurrently replaced entry '{}' after rollback isolation; \
                             displaced entry preserved at '{}': {restore_err}",
                            orig_path.display(),
                            preserved_path.display()
                        );
                    }
                }
            }
            // Drop `pinned_fd` only AFTER verified removal/restoration completes
            // so inode recycling cannot occur before verification finishes.
            drop(entry);
        }
        #[cfg(not(unix))]
        {
            let _ = std::fs::remove_dir(&entry.path);
        }
    }
    Ok(())
}

/// Return `true` only when `path` is a regular file (or absent when
/// `expected_bytes` is `None`) whose exact on-disk contents match
/// `expected_bytes` without following symlinks (Round 52 P2-1).
pub fn verify_config_bytes_match(path: &Path, expected_bytes: Option<&[u8]>) -> bool {
    match crate::persistence::read_regular_file_bounded(
        path,
        "cryohub.toml",
        crate::persistence::MAX_CONFIG_FILE_BYTES,
    ) {
        Ok(actual) => actual.as_ref().map(|(b, _)| b.as_slice()) == expected_bytes,
        Err(_) => false,
    }
}

/// Checked persistence rollback guard for service-mode `cryohub start` backed
/// exclusively by verified mutation receipts from checked config persistence,
/// locked token-store mutation, and atomic `create_dir` directory creation
/// (Round 50 P3-1, Round 51 P2-2/P2-3).
#[derive(Default)]
pub struct HubStartRollbackGuard {
    config_receipt: Option<ConfigMutationReceipt>,
    token_receipt: Option<crate::hub::auth::TokenMutationReceipt>,
    created_dirs: Vec<OwnedDirEntry>,
}

impl HubStartRollbackGuard {
    pub fn new() -> Self {
        Self::default()
    }

    /// Record a verified [`ConfigMutationReceipt`] returned directly from
    /// [`effective_config_locked_with_receipt`].
    pub fn set_config_receipt(&mut self, receipt: Option<ConfigMutationReceipt>) {
        self.config_receipt = receipt;
    }

    /// Record a verified [`TokenMutationReceipt`] returned directly from
    /// [`crate::hub::ensure_owner_token_with_receipt`].
    pub fn set_token_receipt(&mut self, receipt: crate::hub::auth::TokenMutationReceipt) {
        self.token_receipt = Some(receipt);
    }

    /// Create `chamber_root` (and missing parents) while recording ONLY
    /// directories actually created by this call.
    pub fn create_chamber_root(&mut self, chamber_root: &Path) -> Result<()> {
        let owned = create_dirs_recording_owned(chamber_root)?;
        self.created_dirs.extend(owned);
        Ok(())
    }

    /// Roll back ONLY `cryohub.toml` (for coordinated restoration before
    /// reactivating a previously active hub service) (Round 51 P2-1).
    pub fn rollback_config_only(&mut self) -> Result<()> {
        if let Some(receipt) = self.config_receipt.take() {
            match receipt.prior_bytes.as_deref() {
                Some(prior) => crate::persistence::write_file_checked_no_follow(
                    &receipt.path,
                    "cryohub.toml",
                    prior,
                    crate::persistence::MAX_CONFIG_FILE_BYTES,
                    None,
                    crate::persistence::ExpectedFileState::MustMatch {
                        id: receipt.published_id,
                        bytes: &receipt.published_bytes,
                    },
                )
                .map(|_| ())?,
                None => crate::persistence::remove_regular_file_checked(
                    &receipt.path,
                    "cryohub.toml",
                    crate::persistence::MAX_CONFIG_FILE_BYTES,
                    receipt.published_id,
                    &receipt.published_bytes,
                )
                .map(|_| ())?,
            }
        }
        Ok(())
    }

    /// Roll back ONLY `cryohub-tokens.json` via the synchronized token lock
    /// (for coordinated restoration BEFORE reactivating a previously active
    /// public hub service so live auth never races post-restart token removal)
    /// (Round 52 P2-3).
    pub fn rollback_tokens_only(&mut self) -> Result<()> {
        if let Some(receipt) = self.token_receipt.take() {
            crate::hub::auth::rollback_token_mutation(&receipt)?;
        }
        Ok(())
    }

    /// Remove only empty directories verified to have been created by this
    /// startup transaction.
    pub fn rollback_dirs_only(&mut self) -> Result<()> {
        remove_owned_dirs(&mut self.created_dirs)
    }

    /// Roll back all startup-owned persistence changes (`cryohub.toml`,
    /// `cryohub-tokens.json` via synchronized token lock, and verified newly
    /// created empty directories), refusing to overwrite concurrent external
    /// edits or delete recovered invitations.
    pub fn rollback(&mut self) -> Result<()> {
        let mut errs = Vec::new();
        if let Err(e) = self.rollback_config_only() {
            errs.push(format!("cryohub.toml rollback failed: {e:#}"));
        }
        if let Err(e) = self.rollback_tokens_only() {
            errs.push(format!("cryohub-tokens.json rollback failed: {e:#}"));
        }
        if let Err(e) = self.rollback_dirs_only() {
            errs.push(format!("chamber directory rollback failed: {e:#}"));
        }
        if !errs.is_empty() {
            anyhow::bail!("{}", errs.join("; "));
        }
        Ok(())
    }
}
