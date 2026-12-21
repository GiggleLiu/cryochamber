//! OS service management: install/uninstall launchd (macOS) or systemd (Linux)
//! user services that survive reboots.

#[cfg(any(target_os = "macos", target_os = "linux"))]
mod daemon_args;
#[cfg(any(target_os = "macos", target_os = "linux"))]
mod fs;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(any(target_os = "macos", target_os = "linux"))]
mod plist_xml;
#[cfg(not(any(target_os = "macos", target_os = "linux")))]
mod unsupported;

use std::path::{Path, PathBuf};
#[cfg(any(target_os = "macos", target_os = "linux"))]
use std::time::Duration;

#[cfg(any(target_os = "macos", target_os = "linux"))]
use anyhow::Result;

#[cfg(target_os = "linux")]
pub use linux::{
    active_pid, active_pid_checked, install, install_transactional,
    install_transactional_with_preflight, install_with_preflight, is_active, is_installed,
    list_installed, preflight_install, restart, restart_with_config_check, restart_with_preflight,
    restore_snapshot, restore_snapshot_for_standalone_start, restore_snapshot_with_receipt,
    snapshot, uninstall, uninstall_with_preflight, ServiceSnapshot,
};
#[cfg(target_os = "macos")]
pub use macos::{
    active_pid, active_pid_checked, install, install_transactional,
    install_transactional_with_preflight, install_with_preflight, is_active, is_installed,
    list_installed, preflight_install, restart, restart_with_config_check, restart_with_preflight,
    restore_snapshot, restore_snapshot_for_standalone_start, restore_snapshot_with_receipt,
    snapshot, uninstall, uninstall_with_preflight, ServiceSnapshot,
};
#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub use unsupported::{
    active_pid, active_pid_checked, install, install_transactional,
    install_transactional_with_preflight, install_with_preflight, is_active, is_installed,
    list_installed, preflight_install, restart, restart_with_config_check, restart_with_preflight,
    restore_snapshot, restore_snapshot_for_standalone_start, restore_snapshot_with_receipt,
    snapshot, uninstall, uninstall_with_preflight, ServiceSnapshot,
};

#[cfg(any(target_os = "macos", target_os = "linux"))]
const SERVICE_CMD_TIMEOUT: Duration = Duration::from_secs(30);

/// Run an OS service-manager command (`systemctl` / `busctl` / `launchctl`)
/// with a hard wall-clock timeout, bounded output capture, and optional
/// mutation cancellation (disabled during rollback so recovery remains
/// independently bounded).
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn run_service_cmd_with_timeout(
    cmd: &mut std::process::Command,
    timeout: Duration,
    abort_on_cancel: bool,
    label: &str,
) -> Result<crate::process::CmdOutput> {
    crate::process::run_command_with_timeout(cmd, timeout, false, abort_on_cancel, label)
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn run_service_cmd(
    cmd: &mut std::process::Command,
    abort_on_cancel: bool,
    label: &str,
) -> Result<crate::process::CmdOutput> {
    run_service_cmd_with_timeout(cmd, SERVICE_CMD_TIMEOUT, abort_on_cancel, label)
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
const OPTIONAL_PROPAGATED_XDG_VARS: &[&str] = &["XDG_STATE_HOME", "XDG_DATA_HOME", "CRYO_HOME"];

/// Collect XDG environment variables to pin into generated OS service files.
///
/// ALWAYS pins an explicit, absolute `XDG_CONFIG_HOME` (including the default
/// `~/.config` case) so the spawned service daemon cannot inherit a different
/// config root from the OS service manager or resolve a relative path against
/// its working directory. Fails installation if no absolute config root can be
/// resolved.
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn collect_xdg_env() -> Result<Vec<(&'static str, String)>> {
    let abs_cfg_root = crate::hub::paths::resolved_config_root_checked()?;
    let mut vars = vec![("XDG_CONFIG_HOME", abs_cfg_root)];
    for &key in OPTIONAL_PROPAGATED_XDG_VARS {
        let val = match std::env::var_os(key) {
            Some(raw) if !raw.is_empty() => {
                let s = raw.into_string().map_err(|_| {
                    anyhow::anyhow!(
                        "{key} environment variable contains non-UTF-8 bytes that cannot be safely \
                         serialized into an OS service definition"
                    )
                })?;
                anyhow::ensure!(
                    Path::new(&s).is_absolute(),
                    "{key} environment variable must be an absolute path (got '{s}'); \
                     set an absolute {key} (or unset it) before installing the OS service"
                );
                s
            }
            // Explicitly pin an empty value (`""`) when absent or empty in the
            // caller so an inherited value from `systemd --user` or `launchd`
            // (including a conflicting state dir or a relative path) cannot
            // override the caller's default XDG/registry semantics (Round 48 P3-5).
            _ => String::new(),
        };
        vars.push((key, val));
    }
    Ok(vars)
}

/// Validate environment variables required before serializing an OS service
/// definition (`PATH`, `XDG_CONFIG_HOME`, `XDG_STATE_HOME`, `XDG_DATA_HOME`).
pub fn preflight_service_env() -> anyhow::Result<()> {
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    {
        let _ = collect_service_path_env()?;
        let _ = collect_xdg_env()?;
        Ok(())
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        crate::hub::paths::validate_xdg_env()
    }
}

/// Read `PATH` for embedding into a generated OS service definition (systemd
/// unit or launchd plist XML). Fails closed if `PATH` contains non-UTF-8 bytes
/// rather than silently dropping the entire `PATH` to `""` (Round 46 P3-3).
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn collect_service_path_env() -> Result<String> {
    match std::env::var_os("PATH") {
        None => Ok(String::new()),
        Some(raw) => raw.into_string().map_err(|_| {
            anyhow::anyhow!(
                "PATH environment variable contains non-UTF-8 bytes that cannot be safely \
                 serialized into an OS service definition; remove non-UTF-8 entries from PATH \
                 and retry"
            )
        }),
    }
}

/// Verified identity and exact published contents of a service unit/plist file
/// written during [`install_transactional`], carried into outer transaction
/// rollback so rollback never overwrites, deletes, or stops a concurrently
/// substituted or in-place edited unit file.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ServiceInstallReceipt {
    #[cfg(all(unix, any(target_os = "macos", target_os = "linux")))]
    pub(crate) unit_path: Option<PathBuf>,
    #[cfg(all(unix, any(target_os = "macos", target_os = "linux")))]
    pub(crate) file_id: Option<fs::FileIdentity>,
    #[cfg(all(unix, any(target_os = "macos", target_os = "linux")))]
    pub(crate) file_bytes: Option<Vec<u8>>,
    /// Legacy unit path intentionally deleted by THIS transaction during Linux
    /// legacy-dir migration (so rollback permits restoring that absent legacy
    /// slot while still refusing to recreate externally deleted unit files).
    #[cfg(target_os = "linux")]
    pub(crate) removed_legacy_path: Option<PathBuf>,
}

/// Expected on-disk `cryohub.toml` state carried into open-mode service
/// restoration (`force_public = false`) so the service layer can re-verify the
/// exact configuration bytes immediately before `enable`/`restart`/`load`
/// (refusing open activation if an external edit arrived during reload or
/// enablement restoration).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OpenRestoreConfigExpectation<'a> {
    pub path: &'a Path,
    pub expected_bytes: Option<&'a [u8]>,
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn verify_open_restore_config_unchanged(expect: &OpenRestoreConfigExpectation<'_>) -> Result<()> {
    let actual = crate::persistence::read_regular_file_bounded(
        expect.path,
        "cryohub.toml",
        crate::persistence::MAX_CONFIG_FILE_BYTES,
    )?
    .map(|(bytes, _)| bytes);
    if actual.as_deref() != expect.expected_bytes {
        anyhow::bail!(
            "cryohub.toml ({}) changed on disk before open-mode service activation",
            expect.path.display()
        );
    }
    Ok(())
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn verify_restore_config_for_activation(
    expect: Option<&OpenRestoreConfigExpectation<'_>>,
    allow_reactivation: bool,
) -> Result<()> {
    if !allow_reactivation {
        anyhow::bail!(
            "refusing to reactivate previous service because cryohub.toml rollback failed or could not be verified"
        );
    }
    if let Some(cfg) = expect {
        verify_open_restore_config_unchanged(cfg)?;
    }
    Ok(())
}

/// One installed service discovered by `list_installed`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstalledService {
    /// The full service label, e.g. `com.cryo.hub.abc1234567890def`.
    pub label: String,
    /// The working directory the service was installed for, parsed from the
    /// unit/plist file. May be `None` if the file is malformed.
    pub dir: Option<PathBuf>,
}

/// Parsed runtime inputs extracted from an installed hub service definition
/// (effective `XDG_CONFIG_HOME` root and optional `cryohub daemon` CLI
/// overrides) so `cryohub restart` validates the exact configuration, XDG
/// environment, and bind policy the restarted daemon will run with (Round 49
/// P2-3, Round 50 P2-4/P2-7).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstalledDaemonConfig {
    pub exe: PathBuf,
    pub config_root: PathBuf,
    pub host_override: Option<String>,
    pub port_override: Option<u16>,
    pub public_override: Option<bool>,
}

/// Effective executable, argv, `PATH`, `WorkingDirectory`, `CRYO_CHAMBER_DIR`,
/// and effective XDG environment variables extracted from an installed OS
/// service definition (plus inherited manager environment where omitted) so
/// `restart_chamber` validates the installed daemon binary, invocation
/// arguments, chamber target directory, XDG invariants, and worker runner
/// BEFORE service activation (Round 62 P2-5, Round 64 P2-2/P2-3, Round 65
/// P2-7/P2-9, Round 66 P2-9/P2-10).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstalledServiceExecEnv {
    pub exe: PathBuf,
    pub args: Vec<String>,
    pub path_env: Option<std::ffi::OsString>,
    pub working_dir: Option<PathBuf>,
    pub chamber_dir_env: Option<PathBuf>,
    pub xdg_state_home: Option<String>,
    pub xdg_data_home: Option<String>,
}

/// Structured outcome of [`restore_snapshot`] so callers never conflate
/// uninstalling a newly created service or restoring a stopped unit with
/// verifying live bearer authentication on a running listener.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServiceRestoreOutcome {
    /// No prior service existed; newly created service was stopped and removed
    /// and confirmed untracked by the OS service manager.
    Removed,
    /// Prior service was restored in a confirmed stopped/unloaded state.
    RestoredInactive,
    /// Prior service was loaded without a running process and its definition
    /// auto-starts on load (e.g. macOS `RunAtLoad=true` or `KeepAlive=true`).
    /// Rollback restored the plist on disk and intentionally left it unloaded
    /// to avoid reactivating the previously stopped/completed job (degraded
    /// restoration outcome) (Round 57 P2-10).
    RestoredUnloadedToPreserveInactivity,
    /// Prior service was loaded into the OS service manager (e.g. macOS
    /// launchd job loaded without a confirmed running PID, or originally
    /// loaded-only); live bearer authentication cannot be claimed verified.
    RestoredLoaded,
    /// Prior service was restored and restarted/reloaded with a confirmed
    /// running PID (caller must still verify live authenticated readiness
    /// before claiming live auth is active).
    RestoredActive,
    /// Prior service definition and enablement were restored and verified
    /// while an operator-initiated shutdown (`ActiveState=deactivating`) was
    /// in progress; neither restart nor a blocking stop was issued so the
    /// shutting-down process could finish cleanly without reactivation.
    RestoredDeactivating,
}

/// Preflight classification of whether an existing OS service snapshot can
/// support fail-closed transactional `--public` restoration without entering
/// quarantine (Round 41 P2-1, Round 42 P2-1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServiceRestorationViability {
    /// No existing service definition, or every snapshotted definition provably
    /// invokes the current `cryohub` executable with valid daemon arguments
    /// (including legacy definitions without explicit `XDG_CONFIG_HOME`).
    Viable,
    /// Existing service definition invokes a valid `cryohub daemon` command at
    /// a different executable identity than the current binary.
    ExecutableMismatch(PathBuf),
    /// Existing service definition cannot be proven safe for transactional
    /// `--public` restoration (e.g., `EnvironmentFile`, unverified drop-ins,
    /// macOS `Program` override, wrapper script, or invalid unit/plist).
    Unverifiable(String),
}

/// Typed error returned when [`install`] aborts cleanly BEFORE activating or
/// leaving residual mutations on any pre-existing OS service (for example,
/// pre-write inspection failure, unsupported linked/symlinked unit, or a
/// pre-activation `FragmentPath` mismatch whose temporary unit write was
/// cleanly reverted).
///
/// Outer transaction rollbacks inspect [`is_clean_install_error`] so they do
/// not rewrite, re-enable, or restart an untouched pre-existing service.
#[derive(Debug)]
pub struct ServiceInstallCleanError(pub anyhow::Error);

impl std::fmt::Display for ServiceInstallCleanError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

impl std::error::Error for ServiceInstallCleanError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(self.0.as_ref())
    }
}

/// Returns `true` when `err` (anywhere in its cause chain) is a
/// [`ServiceInstallCleanError`], proving [`install`] left pre-existing service
/// state untouched.
pub fn is_clean_install_error(err: &anyhow::Error) -> bool {
    err.chain()
        .any(|cause| cause.is::<ServiceInstallCleanError>())
}

/// Typed wrapper marking an installation abort that observed an operator-
/// initiated shutdown (`ActiveState=deactivating`), so outer setup rollback
/// restores the original service definition and enablement WITHOUT reactivating
/// or restarting the shutting-down service (Round 43 P2-2).
#[derive(Debug)]
pub struct ServiceShutdownInProgressError(pub anyhow::Error);

impl std::fmt::Display for ServiceShutdownInProgressError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

impl std::error::Error for ServiceShutdownInProgressError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(self.0.as_ref())
    }
}

/// Returns `true` when `err` (anywhere in its cause chain) is a
/// [`ServiceShutdownInProgressError`].
pub fn is_shutdown_in_progress_error(err: &anyhow::Error) -> bool {
    err.chain()
        .any(|cause| cause.is::<ServiceShutdownInProgressError>())
}

/// Typed error carrying the verified [`ServiceInstallReceipt`] of a unit/plist
/// file published (or reverted to a new inode) during [`install_transactional`]
/// when a subsequent step fails, so outer transaction rollback retains exact
/// file-identity ownership proof through every post-publication failure.
#[derive(Debug)]
pub struct ServiceInstallPartialError {
    pub receipt: ServiceInstallReceipt,
    pub source: anyhow::Error,
}

impl std::fmt::Display for ServiceInstallPartialError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.source.fmt(f)
    }
}

impl std::error::Error for ServiceInstallPartialError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(self.source.as_ref())
    }
}

/// Extract a [`ServiceInstallReceipt`] attached to a post-publication (or
/// reverted-inode) installation error, if present in the error chain.
pub fn partial_install_receipt(err: &anyhow::Error) -> Option<&ServiceInstallReceipt> {
    err.chain()
        .find_map(|cause| cause.downcast_ref::<ServiceInstallPartialError>())
        .map(|e| &e.receipt)
}

/// Derive a short hex hash from a path for unique service naming.
fn path_hash(dir: &Path) -> String {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};
    let mut hasher = DefaultHasher::new();
    dir.hash(&mut hasher);
    format!("{:016x}", hasher.finish())
}

/// Build a unique service label for a given prefix and project directory.
/// e.g. "com.cryo.daemon.abc123..."
pub fn service_label(prefix: &str, dir: &Path) -> String {
    format!("com.cryo.{}.{}", prefix, path_hash(dir))
}

/// Path where the OS service manager will actually write stdout/stderr for
/// the service identified by `(label_prefix, dir)`. On Linux, systemd honors
/// whatever path was passed to `install`, so this returns `fallback` verbatim.
/// On macOS, `install` ignores its `log_file` argument and routes launchd
/// stdio to `~/Library/Logs/cryo/<label>.log` (so xpcproxy doesn't need TCC
/// access to protected chamber dirs); this returns that path.
#[cfg(target_os = "macos")]
pub fn stdio_log_path(label_prefix: &str, dir: &Path, fallback: &Path) -> PathBuf {
    let Some(home) = dirs::home_dir() else {
        return fallback.to_path_buf();
    };
    let label = service_label(label_prefix, dir);
    macos::launchd_stdio_log_path(&home, &label)
}

#[cfg(not(target_os = "macos"))]
pub fn stdio_log_path(_label_prefix: &str, _dir: &Path, fallback: &Path) -> PathBuf {
    fallback.to_path_buf()
}

/// Scan `dir` for files whose name starts with `prefix` and ends with `suffix`,
/// reading each file with `parse_dir` to extract its working directory. Used
/// by both the macOS and Linux implementations of `list_installed`.
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn list_installed_in(
    dir: &Path,
    prefix: &str,
    suffix: &str,
    parse_dir: fn(&str) -> Option<String>,
) -> Vec<InstalledService> {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in rd.flatten() {
        let Some(name) = entry.file_name().to_str().map(str::to_string) else {
            continue;
        };
        if !name.starts_with(prefix) || !name.ends_with(suffix) {
            continue;
        }
        let label = name[..name.len() - suffix.len()].to_string();
        // Skip symlinks, FIFOs, directories, oversized files, or vanished
        // entries rather than presenting them as installed services (P3-4).
        let Ok(Some((bytes, _))) =
            fs::read_regular_file_bounded_no_follow(&entry.path(), "service file")
        else {
            continue;
        };
        let working_dir = String::from_utf8(bytes)
            .ok()
            .and_then(|s| parse_dir(&s))
            .map(PathBuf::from);
        out.push(InstalledService {
            label,
            dir: working_dir,
        });
    }
    out.sort_by(|a, b| a.label.cmp(&b.label));
    out
}

#[cfg(all(test, any(target_os = "macos", target_os = "linux")))]
use daemon_args::extract_daemon_bind_overrides;
#[cfg(all(test, target_os = "macos"))]
use fs::write_file_atomic_no_follow;
#[cfg(all(test, any(target_os = "macos", target_os = "linux")))]
use fs::{
    ensure_path_not_symlink, ensure_regular_or_absent, honest_quarantine_backup_summary,
    read_regular_file_bounded_no_follow, write_file_atomic_no_follow_with_mode,
    write_unique_quarantine_backup, write_unique_quarantine_backup_with_fallback,
};
#[cfg(all(test, target_os = "linux"))]
use plist_xml::verify_launchd_plist_config_dir_matches;
#[cfg(all(test, any(target_os = "macos", target_os = "linux")))]
use plist_xml::{
    extract_launchd_plist_program_args, parse_launchctl_print_info, parse_launchctl_print_path,
    patch_launchd_plist_force_public,
};

#[cfg(all(test, target_os = "macos"))]
pub(crate) use macos::xml_escape;
#[cfg(all(test, target_os = "macos"))]
use macos::*;

#[cfg(all(test, target_os = "linux"))]
use linux::*;
#[cfg(all(test, target_os = "linux"))]
pub(crate) use linux::{systemd_environment_var, systemd_exec_start};

#[cfg(all(test, target_os = "macos"))]
#[path = "../unit_tests/service.rs"]
mod tests;

#[cfg(all(test, target_os = "linux"))]
#[path = "../unit_tests/service_linux.rs"]
mod linux_tests;
