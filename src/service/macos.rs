//! macOS LaunchAgent (`launchd`) service lifecycle, provenance verification,
//! and fail-closed quarantine recovery.

use anyhow::{Context, Result};
use std::path::{Path, PathBuf};

use super::daemon_args::{
    extract_daemon_bind_overrides, mismatched_daemon_executable, unit_config_env_matches_cli,
    unit_config_env_matches_dir,
};
use super::fs::{
    finalize_restore_result, honest_quarantine_backup_summary, is_dest_identity_mismatch,
    is_post_removal_finalization_error, partial_publish_mismatch,
    read_regular_file_bounded_no_follow, read_regular_file_bounded_no_follow_with_id,
    remove_regular_file_if_owned, same_config_dir_identity, same_executable_identity,
    same_existing_service_file_no_follow, same_service_path_location,
    write_file_atomic_checked_no_follow_with_mode, write_unique_quarantine_backup_with_fallback,
    ExpectedDestIdentity, FileIdentity, PinnedDirSnapshot,
};
use super::plist_xml::{
    check_launchd_plist_config_dir, extract_launchd_plist_expected_job,
    extract_launchd_plist_expected_job_with_working_dir,
    extract_launchd_plist_installed_daemon_config, extract_launchd_plist_label,
    extract_launchd_plist_program_args, extract_launchd_plist_program_args_raw,
    launchd_plist_auto_starts_on_load, parse_launchctl_print_info,
    patch_launchd_plist_force_public, LaunchctlPrintInfo, LaunchdPlistConfigDirCheck,
};
use super::{
    collect_service_path_env, collect_xdg_env, list_installed_in, run_service_cmd,
    run_service_cmd_with_timeout, service_label, verify_restore_config_for_activation,
    InstalledDaemonConfig, InstalledService, InstalledServiceExecEnv, OpenRestoreConfigExpectation,
    ServiceInstallCleanError, ServiceInstallPartialError, ServiceInstallReceipt,
    ServiceRestorationViability, ServiceRestoreOutcome, SERVICE_CMD_TIMEOUT,
};

pub(crate) fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

pub(super) fn launchd_stdio_log_path(home: &Path, label: &str) -> PathBuf {
    home.join("Library")
        .join("Logs")
        .join("cryo")
        .join(format!("{label}.log"))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum LaunchctlInstallAction {
    WritePlistAndLoad { unload_first: bool },
    LoadExistingPlist,
    Kickstart,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum LaunchctlRestartAction {
    NotInstalled,
    LoadExistingPlist,
    Kickstart,
}

pub(super) fn launchctl_install_action(
    plist_changed: bool,
    label_loaded: bool,
) -> LaunchctlInstallAction {
    match (plist_changed, label_loaded) {
        (true, label_loaded) => LaunchctlInstallAction::WritePlistAndLoad {
            unload_first: label_loaded,
        },
        (false, false) => LaunchctlInstallAction::LoadExistingPlist,
        (false, true) => LaunchctlInstallAction::Kickstart,
    }
}

pub(super) fn launchctl_restart_action(
    plist_exists: bool,
    label_loaded: bool,
) -> LaunchctlRestartAction {
    match (plist_exists, label_loaded) {
        (false, _) => LaunchctlRestartAction::NotInstalled,
        (true, false) => LaunchctlRestartAction::LoadExistingPlist,
        (true, true) => LaunchctlRestartAction::Kickstart,
    }
}

pub(super) fn launchd_environment_xml(path_env: &str, extra_env: &[(&str, String)]) -> String {
    let mut entries = vec![format!(
        "    <key>PATH</key>\n    <string>{}</string>",
        xml_escape(path_env)
    )];
    for (key, value) in extra_env {
        entries.push(format!(
            "    <key>{}</key>\n    <string>{}</string>",
            xml_escape(key),
            xml_escape(value)
        ));
    }
    entries.join("\n")
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum LaunchdProvenance {
    Unloaded,
    Owned,
    Foreign(String),
}

fn remaining_launchd_cmd_timeout(
    deadline: Option<std::time::Instant>,
    action: &str,
) -> Result<std::time::Duration> {
    match deadline {
        None => Ok(SERVICE_CMD_TIMEOUT),
        Some(dl) => {
            let now = std::time::Instant::now();
            if now >= dl {
                anyhow::bail!("timed out before running {action} within convergence deadline");
            }
            Ok(dl.saturating_duration_since(now).min(SERVICE_CMD_TIMEOUT))
        }
    }
}

fn check_launchd_plist_provenance_with_info_deadline(
    label: &str,
    plist_path: &Path,
    deadline: Option<std::time::Instant>,
    abort_on_cancel: bool,
) -> Result<(LaunchdProvenance, Option<u32>, Option<LaunchctlPrintInfo>)> {
    let list_timeout = remaining_launchd_cmd_timeout(deadline, "launchctl list")?;
    let pid = match launchd_job_liveness_checked_with_timeout(label, list_timeout, abort_on_cancel)?
    {
        LaunchdJobLiveness::Absent => return Ok((LaunchdProvenance::Unloaded, None, None)),
        LaunchdJobLiveness::Loaded { pid } => pid,
    };
    let print_timeout = remaining_launchd_cmd_timeout(deadline, "launchctl print")?;
    let print_info =
        launchctl_loaded_plist_info_with_timeout(label, print_timeout, abort_on_cancel)?;
    // Reconcile the `launchctl list` PID with the subsequent `launchctl print`
    // state so a process that exited between `list` and `print` cannot report
    // an active PID (Round 41 P2-2, Round 54 P2-1).
    let effective_pid = if print_info.reports_not_running() {
        None
    } else {
        pid
    };
    let loaded_path = print_info.path.clone();
    if loaded_path
        .as_deref()
        .is_some_and(|p| same_existing_service_file_no_follow(p, plist_path))
    {
        Ok((LaunchdProvenance::Owned, effective_pid, Some(print_info)))
    } else {
        Ok((
            LaunchdProvenance::Foreign(
                loaded_path
                    .as_deref()
                    .map(|p| p.display().to_string())
                    .unwrap_or_else(|| "<unknown>".to_string()),
            ),
            effective_pid,
            Some(print_info),
        ))
    }
}

fn check_launchd_plist_provenance_with_info(
    label: &str,
    plist_path: &Path,
    abort_on_cancel: bool,
) -> Result<(LaunchdProvenance, Option<u32>, Option<LaunchctlPrintInfo>)> {
    check_launchd_plist_provenance_with_info_deadline(label, plist_path, None, abort_on_cancel)
}

fn check_launchd_plist_provenance(
    label: &str,
    plist_path: &Path,
    abort_on_cancel: bool,
) -> Result<LaunchdProvenance> {
    Ok(check_launchd_plist_provenance_with_info(label, plist_path, abort_on_cancel)?.0)
}

#[derive(Debug)]
struct LaunchdForeignOwnershipError(String);

impl std::fmt::Display for LaunchdForeignOwnershipError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for LaunchdForeignOwnershipError {}

#[derive(Debug)]
struct LaunchdLocalTamperError(String);

impl std::fmt::Display for LaunchdLocalTamperError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for LaunchdLocalTamperError {}

fn is_launchd_foreign_ownership(err: &anyhow::Error) -> bool {
    err.chain().any(|c| c.is::<LaunchdForeignOwnershipError>())
}

fn is_launchd_local_tamper(err: &anyhow::Error) -> bool {
    err.chain().any(|c| c.is::<LaunchdLocalTamperError>())
}

/// Verify that a launchd plist's strict top-level `<key>Label</key>` equals
/// `expected_label` before any path-based `launchctl load` or `unload` call so
/// a copied or edited plist can never mutate an unrelated launchd job (Round 27 P2-7).
fn verify_launchd_plist_label_matches(
    plist_path: &Path,
    bytes: &[u8],
    expected_label: &str,
    action: &str,
) -> Result<()> {
    match extract_launchd_plist_label(bytes) {
        Some(actual) if actual == expected_label => Ok(()),
        Some(actual) => Err(anyhow::Error::new(LaunchdLocalTamperError(format!(
            "refusing to run {action} because LaunchAgent plist {} declares Label '{actual}' instead of expected '{expected_label}'",
            plist_path.display()
        )))),
        None => Err(anyhow::Error::new(LaunchdLocalTamperError(format!(
            "refusing to run {action} because LaunchAgent plist {} has a missing, duplicate, or invalid top-level Label (expected '{expected_label}')",
            plist_path.display()
        )))),
    }
}

/// Preserve `orig_plist_bytes` in a recovery backup whenever an open-mode
/// restoration fails and the original snapshot bytes are not confirmed intact
/// on disk (Round 27 P2-4).
fn preserve_launchd_snapshot_if_missing_on_disk(
    plist_path: &Path,
    orig_plist_bytes: &[u8],
    err: anyhow::Error,
) -> anyhow::Error {
    let intact = matches!(
        read_regular_file_bounded_no_follow(plist_path, "LaunchAgent plist"),
        Ok(Some((ref disk_bytes, _))) if disk_bytes.as_slice() == orig_plist_bytes
    );
    if intact {
        return err;
    }
    match write_unique_quarantine_backup_with_fallback(plist_path, orig_plist_bytes) {
        Ok(bp) => err.context(format!("original snapshot preserved at {}", bp.display())),
        Err(be) => err.context(format!(
            "also failed to preserve original snapshot backup: {be}"
        )),
    }
}

/// Validate that `plist_path` is a regular file with exact expected `(dev, ino)`
/// AND (when `expected_bytes` is `Some`) exact on-disk bytes read from the SAME
/// open `O_NOFOLLOW | O_NONBLOCK` file descriptor, so an in-place modification
/// preserving inode during blocking `launchctl` queries can never be loaded or
/// accepted as an auto-enabled inactive restoration (P1-3).
fn verify_launchd_local_plist_id_and_bytes(
    plist_path: &Path,
    expected_local_id: Option<FileIdentity>,
    expected_bytes: Option<&[u8]>,
    allow_absent: bool,
    action: &str,
) -> Result<Option<FileIdentity>> {
    match read_regular_file_bounded_no_follow_with_id(plist_path, "LaunchAgent plist")? {
        Some((disk_bytes, _, cur_id)) => {
            if expected_local_id != Some(cur_id) {
                return Err(anyhow::Error::new(LaunchdLocalTamperError(format!(
                    "refusing to run {action} because LaunchAgent plist {} was replaced or is not proven owned by this transaction",
                    plist_path.display()
                ))));
            }
            if let Some(exp_bytes) = expected_bytes {
                if disk_bytes != exp_bytes {
                    return Err(anyhow::Error::new(LaunchdLocalTamperError(format!(
                        "refusing to run {action} because LaunchAgent plist {} was modified in place on disk",
                        plist_path.display()
                    ))));
                }
            }
            Ok(Some(cur_id))
        }
        None => {
            if !allow_absent {
                return Err(anyhow::Error::new(LaunchdLocalTamperError(format!(
                    "refusing to run {action} because LaunchAgent plist {} disappeared",
                    plist_path.display()
                ))));
            }
            Ok(None)
        }
    }
}

/// Centralized authorization immediately before an independent `launchctl`
/// mutation: validates the expected local plist identity AND exact on-disk
/// bytes (via one `O_NOFOLLOW | O_NONBLOCK` FD) BEFORE AND AGAIN AFTER the
/// blocking `launchctl list`/`print` provenance queries (including when launchd
/// reports `Unloaded`!), so a replacement or in-place edit arriving during the
/// query cannot be loaded, unloaded, kickstarted, or have its disabled override
/// mutated (Round 20 P2-2).
#[allow(clippy::too_many_arguments)]
fn verify_launchd_owned_and_local_id_with_info_deadline(
    label: &str,
    plist_path: &Path,
    expected_local_id: Option<FileIdentity>,
    expected_bytes: Option<&[u8]>,
    allow_absent: bool,
    deadline: Option<std::time::Instant>,
    abort_on_cancel: bool,
    action: &str,
) -> Result<(LaunchdProvenance, Option<u32>, Option<LaunchctlPrintInfo>)> {
    verify_launchd_local_plist_id_and_bytes(
        plist_path,
        expected_local_id,
        expected_bytes,
        allow_absent,
        action,
    )?;
    let (prov, pid, print_info) = match check_launchd_plist_provenance_with_info_deadline(
        label,
        plist_path,
        deadline,
        abort_on_cancel,
    )? {
        (LaunchdProvenance::Foreign(loaded_desc), _, _) => {
            return Err(anyhow::Error::new(LaunchdForeignOwnershipError(format!(
                    "refusing to run {action} on {label} because launchd tracks external plist '{loaded_desc}' instead of '{}'",
                    plist_path.display()
                ))));
        }
        other => other,
    };
    verify_launchd_local_plist_id_and_bytes(
        plist_path,
        expected_local_id,
        expected_bytes,
        allow_absent,
        action,
    )?;
    Ok((prov, pid, print_info))
}

fn verify_launchd_owned_and_local_id_with_info(
    label: &str,
    plist_path: &Path,
    expected_local_id: Option<FileIdentity>,
    expected_bytes: Option<&[u8]>,
    allow_absent: bool,
    abort_on_cancel: bool,
    action: &str,
) -> Result<(LaunchdProvenance, Option<u32>, Option<LaunchctlPrintInfo>)> {
    verify_launchd_owned_and_local_id_with_info_deadline(
        label,
        plist_path,
        expected_local_id,
        expected_bytes,
        allow_absent,
        None,
        abort_on_cancel,
        action,
    )
}

fn verify_launchd_owned_and_local_id(
    label: &str,
    plist_path: &Path,
    expected_local_id: Option<FileIdentity>,
    expected_bytes: Option<&[u8]>,
    allow_absent: bool,
    abort_on_cancel: bool,
    action: &str,
) -> Result<LaunchdProvenance> {
    Ok(verify_launchd_owned_and_local_id_with_info(
        label,
        plist_path,
        expected_local_id,
        expected_bytes,
        allow_absent,
        abort_on_cancel,
        action,
    )?
    .0)
}

fn ensure_launchd_plist_provenance(
    label: &str,
    plist_path: &Path,
    expected_local_id: Option<FileIdentity>,
    expected_bytes: Option<&[u8]>,
    abort_on_cancel: bool,
    action: &str,
) -> Result<bool> {
    match verify_launchd_owned_and_local_id(
        label,
        plist_path,
        expected_local_id,
        expected_bytes,
        false,
        abort_on_cancel,
        action,
    )? {
        LaunchdProvenance::Unloaded => Ok(false),
        LaunchdProvenance::Owned => Ok(true),
        LaunchdProvenance::Foreign(_) => {
            unreachable!("handled in verify_launchd_owned_and_local_id")
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn install_inner(
    label_prefix: &str,
    dir: &Path,
    exe: &Path,
    args: &[&str],
    _log_file: &Path,
    keep_alive: bool,
    expected_tx: Option<(Option<&ServiceSnapshot>, Option<&ServiceInstallReceipt>)>,
    before_activation: Option<&dyn Fn() -> Result<()>>,
) -> Result<ServiceInstallReceipt> {
    let label = service_label(label_prefix, dir);
    let home = dirs::home_dir()
        .context("Cannot determine home directory")
        .map_err(|e| anyhow::Error::new(ServiceInstallCleanError(e)))?;
    let agents_dir = home.join("Library/LaunchAgents");
    std::fs::create_dir_all(&agents_dir)
        .map_err(|e| anyhow::Error::new(ServiceInstallCleanError(e.into())))?;
    let plist_path = agents_dir.join(format!("{label}.plist"));
    let launchd_log_file = launchd_stdio_log_path(&home, &label);
    if let Some(parent) = launchd_log_file.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| anyhow::Error::new(ServiceInstallCleanError(e.into())))?;
    }

    let args_xml: String = std::iter::once(format!(
        "    <string>{}</string>",
        xml_escape(&exe.display().to_string())
    ))
    .chain(
        args.iter()
            .map(|a| format!("    <string>{}</string>", xml_escape(a))),
    )
    .collect::<Vec<_>>()
    .join("\n");

    let keep_alive_xml = if keep_alive {
        "  <key>KeepAlive</key>\n  <true/>".to_string()
    } else {
        "  <key>KeepAlive</key>\n  <dict>\n    <key>SuccessfulExit</key>\n    <false/>\n  </dict>"
            .to_string()
    };

    let path_env =
        collect_service_path_env().map_err(|e| anyhow::Error::new(ServiceInstallCleanError(e)))?;
    let mut service_env =
        collect_xdg_env().map_err(|e| anyhow::Error::new(ServiceInstallCleanError(e)))?;
    if label_prefix != "hub" {
        let canonical_dir = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
        let chamber_dir_str = canonical_dir.to_str().ok_or_else(|| {
            anyhow::Error::new(ServiceInstallCleanError(anyhow::anyhow!(
                "Chamber directory '{}' contains non-UTF-8 bytes and cannot be serialized into a LaunchAgent plist",
                canonical_dir.display()
            )))
        })?;
        service_env.push((crate::CHAMBER_DIR_ENV, chamber_dir_str.to_string()));
    }
    let env_xml = launchd_environment_xml(&path_env, &service_env);
    let mut expected_args = Vec::with_capacity(args.len() + 1);
    expected_args.push(exe.display().to_string());
    expected_args.extend(args.iter().map(|a| (*a).to_string()));
    let mut expected_env = std::collections::BTreeMap::new();
    expected_env.insert("PATH".to_string(), path_env.clone());
    for (k, v) in &service_env {
        expected_env.insert((*k).to_string(), v.clone());
    }

    let plist = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN"
  "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key>
  <string>{label}</string>
  <key>ProgramArguments</key>
  <array>
{args_xml}
  </array>
  <key>WorkingDirectory</key>
  <string>{dir}</string>
  <key>EnvironmentVariables</key>
  <dict>
{env_xml}
  </dict>
  <key>RunAtLoad</key>
  <true/>
{keep_alive_xml}
  <key>StandardOutPath</key>
  <string>{log}</string>
  <key>StandardErrorPath</key>
  <string>{log}</string>
</dict>
</plist>"#,
        label = xml_escape(&label),
        args_xml = args_xml,
        dir = xml_escape(&dir.display().to_string()),
        env_xml = env_xml,
        keep_alive_xml = keep_alive_xml,
        log = xml_escape(&launchd_log_file.display().to_string()),
    );

    // Reject symlinks and special files (FIFOs/dirs) BEFORE reading or writing,
    // capturing the existing regular file's exact FD-verified `(dev, ino)` and bytes.
    let existing = read_regular_file_bounded_no_follow_with_id(&plist_path, "LaunchAgent plist")
        .map_err(|e| anyhow::Error::new(ServiceInstallCleanError(e)))?;
    // Refuse to adopt or overwrite an existing plist declaring a different
    // top-level `<key>Label</key>` before invoking any `launchctl` command
    // (Round 28 P2-4).
    if let Some((ref bytes, _, _)) = existing {
        verify_launchd_plist_label_matches(&plist_path, bytes, &label, "install")
            .map_err(|e| anyhow::Error::new(ServiceInstallCleanError(e)))?;
    }
    let plist_exists = existing.is_some();
    let existing_mode = existing.as_ref().map(|(_, mode, _)| *mode);
    let existing_id = existing.as_ref().map(|(_, _, id)| *id);
    let existing_bytes = existing.as_ref().map(|(bytes, _, _)| bytes.clone());
    let plist_changed = match existing.as_ref() {
        Some((bytes, _, _)) => bytes.as_slice() != plist.as_bytes(),
        None => true,
    };

    // For transactional installs, verify BOTH the observed plist `(dev, ino)`
    // AND exact bytes against the transaction's captured snapshot or preceding
    // install receipt so a concurrently created, replaced, or in-place edited
    // plist can NEVER be adopted or overwritten (even on Kickstart / LoadExistingPlist!) (P2-3).
    let expected_dest = if let Some((exp_snap, exp_receipt)) = expected_tx {
        let expected_plist: Option<(FileIdentity, &[u8])> = if let Some(r) = exp_receipt {
            let matches_path = r
                .unit_path
                .as_deref()
                .is_some_and(|rp| same_service_path_location(rp, &plist_path));
            if matches_path {
                match (r.file_id, r.file_bytes.as_deref()) {
                    (Some(id), Some(bytes)) => Some((id, bytes)),
                    _ => {
                        return Err(anyhow::Error::new(ServiceInstallCleanError(
                            anyhow::anyhow!(
                                "previous transaction receipt for {} lacks verified file identity or contents; refusing to adopt or overwrite",
                                plist_path.display()
                            ),
                        )));
                    }
                }
            } else {
                None
            }
        } else {
            exp_snap.and_then(|snap| {
                if same_service_path_location(&snap.plist_path, &plist_path) {
                    Some((snap.plist_identity?, snap.plist_bytes.as_deref()?))
                } else {
                    None
                }
            })
        };
        match (expected_plist, existing.as_ref()) {
            (Some((exp_id, exp_bytes)), Some((cur_bytes, _, cur_id)))
                if exp_id == *cur_id && exp_bytes == cur_bytes.as_slice() =>
            {
                ExpectedDestIdentity::MustMatch(exp_id, exp_bytes)
            }
            (None, None) => ExpectedDestIdentity::MustBeAbsent,
            (Some(_), _) => {
                return Err(anyhow::Error::new(ServiceInstallCleanError(
                    anyhow::anyhow!(
                        "LaunchAgent plist {} changed, was edited in place, or disappeared since transaction snapshot/previous install; refusing to adopt or overwrite",
                        plist_path.display()
                    ),
                )));
            }
            (None, Some(_)) => {
                return Err(anyhow::Error::new(ServiceInstallCleanError(
                    anyhow::anyhow!(
                        "unexpected LaunchAgent plist {} appeared after absent snapshot; refusing to take ownership or overwrite",
                        plist_path.display()
                    ),
                )));
            }
        }
    } else {
        existing
            .as_ref()
            .map(|(bytes, _, id)| ExpectedDestIdentity::MustMatch(*id, bytes.as_slice()))
            .unwrap_or(ExpectedDestIdentity::MustBeAbsent)
    };

    // Query `print-disabled` BEFORE the final provenance check so no separate
    // launchctl invocation sits between provenance verification and mutation.
    let disabled_override = launchctl_disabled_override(&label, true)
        .map_err(|e| anyhow::Error::new(ServiceInstallCleanError(e)))?;
    let (provenance, reconciled_pid, _) =
        check_launchd_plist_provenance_with_info(&label, &plist_path, true)
            .map_err(|e| anyhow::Error::new(ServiceInstallCleanError(e)))?;

    let label_loaded = match provenance {
        LaunchdProvenance::Unloaded => false,
        LaunchdProvenance::Owned => {
            if !plist_exists {
                return Err(anyhow::Error::new(ServiceInstallCleanError(
                    anyhow::anyhow!(
                        "launchd already tracks {label}, but no plist exists at {}; \
                         refusing to overwrite or unload a pre-existing service that cannot be captured and restored safely",
                        plist_path.display()
                    ),
                )));
            }
            true
        }
        LaunchdProvenance::Foreign(loaded_desc) => {
            return Err(anyhow::Error::new(ServiceInstallCleanError(
                anyhow::anyhow!(
                    "launchd tracks {label} from '{loaded_desc}' instead of '{}'; \
                     refusing to overwrite or unload an externally managed service",
                    plist_path.display()
                ),
            )));
        }
    };

    let need_write_override = disabled_override == Some(true);

    let standalone_snap: Option<ServiceSnapshot> =
        if expected_tx.is_none() && (existing.is_some() || disabled_override.is_some()) {
            // Derive `was_active` from the SAME reconciled provenance+print
            // inspection so a stale `launchctl list` PID with `state = not
            // running` in `launchctl print` is never captured as active (Round 55 P2-2).
            let was_active = label_loaded && reconciled_pid.is_some();
            Some(ServiceSnapshot {
                plist_path: plist_path.clone(),
                plist_bytes: existing_bytes.clone(),
                plist_mode: existing_mode,
                plist_identity: existing_id,
                was_loaded: label_loaded,
                was_active,
                disabled_override,
            })
        } else {
            None
        };

    let recover_or_wrap_partial_inner = |err: anyhow::Error,
                                         receipt: ServiceInstallReceipt,
                                         allow_clean_if_restored: bool|
     -> anyhow::Error {
        if expected_tx.is_some() {
            return anyhow::Error::new(ServiceInstallPartialError {
                receipt,
                source: err,
            });
        }
        let _suppress = crate::process::enter_rollback_cancel_suppress();
        // Standalone `cryohub start` / `cryo start` has no outer transactional
        // rollback: attempt guarded restoration of the captured pre-install
        // plist, mode, loaded state, and disabled override, and guarantee a
        // recovery backup whenever original bytes are not confirmed intact
        // back on disk (Round 28 P2-6). When activation was NEVER attempted
        // and rollback positively restores the pre-install state (or removes
        // a newly staged plist with launchd untracked), classify as
        // `ServiceInstallCleanError` so callers like `cryo start` cleanly roll
        // back `timer.json` (Round 53 P2-6).
        let mut notes: Vec<String> = Vec::new();
        let mut degraded_inactivity_note: Option<String> = None;
        let restore_outcome = match restore_snapshot_with_receipt(
            label_prefix,
            dir,
            standalone_snap.as_ref(),
            Some(&receipt),
            false,
            None,
        ) {
            Ok(outcome) => {
                if outcome == ServiceRestoreOutcome::RestoredUnloadedToPreserveInactivity {
                    degraded_inactivity_note = Some(format!(
                        "degraded rollback: restored LaunchAgent plist {} and left {label} unloaded \
                         to avoid reactivating a previously stopped auto-starting service",
                        plist_path.display()
                    ));
                }
                Some(outcome)
            }
            Err(re) => {
                notes.push(format!("standalone rollback failed: {re:#}"));
                None
            }
        };
        let mut restored_intact = false;
        if let Some(ref orig_bytes) = existing_bytes {
            restored_intact = read_regular_file_bounded_no_follow(&plist_path, "LaunchAgent plist")
                .ok()
                .flatten()
                .is_some_and(|(disk_bytes, _)| disk_bytes == *orig_bytes);
            let already_backed_up = notes.iter().any(|n| {
                n.contains("backup saved to")
                    || n.contains("backup(s) saved to")
                    || n.contains("original snapshot preserved at")
            });
            if !restored_intact && !already_backed_up {
                match write_unique_quarantine_backup_with_fallback(&plist_path, orig_bytes) {
                    Ok(bp) => notes.push(format!(
                        "original LaunchAgent plist backup saved to {}",
                        bp.display()
                    )),
                    Err(be) => notes.push(format!(
                        "also failed to write original LaunchAgent plist recovery backup: {be}"
                    )),
                }
            }
        }
        if notes.is_empty() {
            let final_err = if let Some(ref deg) = degraded_inactivity_note {
                anyhow::anyhow!("{err:#} ({deg})")
            } else {
                err
            };
            if allow_clean_if_restored {
                let verified_clean = if existing_bytes.is_some() {
                    let inactivity_verified = match restore_outcome {
                        Some(ServiceRestoreOutcome::RestoredUnloadedToPreserveInactivity) => {
                            matches!(launchctl_tracks_checked(&label, false), Ok(false))
                        }
                        Some(ServiceRestoreOutcome::RestoredInactive) => {
                            if standalone_snap.as_ref().is_some_and(|s| s.was_loaded) {
                                matches!(
                                    check_launchd_plist_provenance_with_info(
                                        &label,
                                        &plist_path,
                                        false,
                                    ),
                                    Ok((LaunchdProvenance::Owned, None, _))
                                )
                            } else {
                                matches!(launchctl_tracks_checked(&label, false), Ok(false))
                            }
                        }
                        _ => false,
                    };
                    restored_intact && inactivity_verified
                } else {
                    let expected_outcome = if standalone_snap.is_some() {
                        ServiceRestoreOutcome::RestoredInactive
                    } else {
                        ServiceRestoreOutcome::Removed
                    };
                    restore_outcome == Some(expected_outcome)
                        && verify_launchd_local_plist_id_and_bytes(
                            &plist_path,
                            None,
                            None,
                            true,
                            "confirm pre-load rollback left plist absent",
                        )
                        .is_ok()
                        && matches!(launchctl_tracks_checked(&label, false), Ok(false))
                };
                if verified_clean {
                    return anyhow::Error::new(ServiceInstallCleanError(final_err));
                }
            }
            final_err
        } else {
            if let Some(deg) = degraded_inactivity_note {
                notes.push(deg);
            }
            anyhow::anyhow!("{err:#} ({})", notes.join("; "))
        }
    };
    let recover_or_wrap_partial = |err: anyhow::Error, receipt: ServiceInstallReceipt| {
        recover_or_wrap_partial_inner(err, receipt, false)
    };
    // When no replacement activation was attempted AND the prior service was
    // inactive (either unloaded or loaded with no running PID), verified
    // inactivity restoration qualifies for guarded caller state rollback
    // (preserving any degraded-rollback warning) (Round 58 P2-7).
    let pre_load_clean_eligible = !label_loaded || reconciled_pid.is_none();

    if let Some(preflight) = before_activation {
        preflight().map_err(|e| anyhow::Error::new(ServiceInstallCleanError(e)))?;
    }

    match launchctl_install_action(plist_changed, label_loaded) {
        LaunchctlInstallAction::WritePlistAndLoad { unload_first } => {
            if unload_first {
                let prov = verify_launchd_owned_and_local_id(
                    &label,
                    &plist_path,
                    existing_id,
                    existing_bytes.as_deref(),
                    false,
                    true,
                    "pre-install unload",
                )
                .map_err(|e| anyhow::Error::new(ServiceInstallCleanError(e)))?;
                if !matches!(prov, LaunchdProvenance::Owned) {
                    return Err(anyhow::Error::new(ServiceInstallCleanError(
                        anyhow::anyhow!(
                            "launchd state for {label} changed before pre-install unload"
                        ),
                    )));
                }
                if let Some(preflight) = before_activation {
                    preflight().map_err(|e| anyhow::Error::new(ServiceInstallCleanError(e)))?;
                }
                if let Err(e) = launchctl_unload_and_verify_with_preflight(
                    &label,
                    &plist_path,
                    existing_id,
                    existing_bytes.as_deref(),
                    false,
                    true,
                    before_activation,
                ) {
                    if is_launchd_preflight_before_mutate(&e) {
                        return Err(anyhow::Error::new(ServiceInstallCleanError(e)));
                    }
                    return Err(recover_or_wrap_partial_inner(
                        e,
                        ServiceInstallReceipt {
                            unit_path: Some(plist_path.clone()),
                            file_id: existing_id,
                            file_bytes: existing_bytes.clone(),
                        },
                        pre_load_clean_eligible,
                    ));
                }
            }
            let pre_write_check = verify_launchd_owned_and_local_id(
                &label,
                &plist_path,
                existing_id,
                existing_bytes.as_deref(),
                !plist_exists,
                true,
                "write plist",
            )
            .and_then(|prov| {
                if matches!(prov, LaunchdProvenance::Unloaded) {
                    Ok(())
                } else {
                    anyhow::bail!("launchd unexpectedly loaded {label} before plist replacement")
                }
            });
            if let Err(e) = pre_write_check {
                if unload_first {
                    return Err(recover_or_wrap_partial_inner(
                        e,
                        ServiceInstallReceipt {
                            unit_path: Some(plist_path.clone()),
                            file_id: existing_id,
                            file_bytes: existing_bytes.clone(),
                        },
                        pre_load_clean_eligible,
                    ));
                }
                return Err(anyhow::Error::new(ServiceInstallCleanError(e)));
            }
            if let Some(preflight) = before_activation {
                if let Err(e) = preflight() {
                    if unload_first {
                        return Err(recover_or_wrap_partial_inner(
                            e,
                            ServiceInstallReceipt {
                                unit_path: Some(plist_path.clone()),
                                file_id: existing_id,
                                file_bytes: existing_bytes.clone(),
                            },
                            pre_load_clean_eligible,
                        ));
                    }
                    return Err(anyhow::Error::new(ServiceInstallCleanError(e)));
                }
            }

            // Capture exact staged-FD `(dev, ino)` BEFORE rename(2) AND verify
            // `expected_dest` (identity + bytes) immediately before rename(2)
            // so a replacement or in-place edit arriving during staging is never
            // overwritten. Distinguish failed atomic swap-back
            // (`PartialPublishMismatchError`) from confirmed clean pre-write
            // rejections (Round 28 P2-8).
            let staged_id = match write_file_atomic_checked_no_follow_with_mode(
                &plist_path,
                plist.as_bytes(),
                existing_mode,
                expected_dest,
            ) {
                Ok(id) => id,
                Err(e) => {
                    if let Some(pm) = partial_publish_mismatch(&e) {
                        let staged_id = pm.staged_still_at_dest;
                        let leftover_staging = pm.leftover_staging_path.clone();
                        let mut err = e;
                        if let (Some(ref staging_path), Some(sid)) = (leftover_staging, staged_id) {
                            if let Err(se) = remove_regular_file_if_owned(
                                staging_path,
                                "LaunchAgent plist staging file",
                                sid,
                                plist.as_bytes(),
                            ) {
                                err = err.context(format!(
                                    "also failed to remove plist staging file {}: {se}",
                                    staging_path.display()
                                ));
                            }
                        }
                        let partial_receipt = ServiceInstallReceipt {
                            unit_path: Some(plist_path.clone()),
                            file_id: staged_id,
                            file_bytes: staged_id.map(|_| plist.as_bytes().to_vec()),
                        };
                        return Err(recover_or_wrap_partial_inner(
                            err,
                            partial_receipt,
                            pre_load_clean_eligible,
                        ));
                    }
                    if unload_first {
                        return Err(recover_or_wrap_partial_inner(
                            e,
                            ServiceInstallReceipt {
                                unit_path: Some(plist_path.clone()),
                                file_id: existing_id,
                                file_bytes: existing_bytes.clone(),
                            },
                            pre_load_clean_eligible,
                        ));
                    }
                    return Err(anyhow::Error::new(ServiceInstallCleanError(e)));
                }
            };
            let receipt = ServiceInstallReceipt {
                unit_path: Some(plist_path.clone()),
                file_id: staged_id,
                file_bytes: Some(plist.as_bytes().to_vec()),
            };
            let pre_load = verify_launchd_owned_and_local_id(
                &label,
                &plist_path,
                staged_id,
                Some(plist.as_bytes()),
                false,
                true,
                "launchctl load",
            )
            .and_then(|prov| {
                if matches!(prov, LaunchdProvenance::Unloaded) {
                    Ok(())
                } else {
                    anyhow::bail!(
                        "launchd unexpectedly loaded {label} before newly written plist was loaded"
                    )
                }
            });
            if let Err(e) = pre_load {
                return Err(recover_or_wrap_partial_inner(
                    e,
                    receipt,
                    pre_load_clean_eligible,
                ));
            }
            if let Some(preflight) = before_activation {
                if let Err(e) = preflight() {
                    return Err(recover_or_wrap_partial_inner(
                        e,
                        receipt,
                        pre_load_clean_eligible,
                    ));
                }
            }
            if let Err(e) =
                launchctl_load_plist(&plist_path, need_write_override, true).and_then(|()| {
                    verify_launchd_post_install_loaded(
                        &label,
                        &plist_path,
                        staged_id,
                        plist.as_bytes(),
                        Some((&expected_args, &expected_env)),
                        keep_alive,
                        true,
                    )
                })
            {
                return Err(recover_or_wrap_partial(e, receipt));
            }
            Ok(receipt)
        }
        LaunchctlInstallAction::LoadExistingPlist => {
            let prov = verify_launchd_owned_and_local_id(
                &label,
                &plist_path,
                existing_id,
                Some(plist.as_bytes()),
                false,
                true,
                "launchctl load",
            )
            .map_err(|e| anyhow::Error::new(ServiceInstallCleanError(e)))?;
            if !matches!(prov, LaunchdProvenance::Unloaded) {
                return Err(anyhow::Error::new(ServiceInstallCleanError(
                    anyhow::anyhow!(
                        "launchd state for {label} changed before loading existing plist"
                    ),
                )));
            }
            let receipt = ServiceInstallReceipt {
                unit_path: Some(plist_path.clone()),
                file_id: existing_id,
                file_bytes: Some(plist.as_bytes().to_vec()),
            };
            if let Some(preflight) = before_activation {
                if let Err(e) = preflight() {
                    return Err(anyhow::Error::new(ServiceInstallCleanError(e)));
                }
            }
            if let Err(e) =
                launchctl_load_plist(&plist_path, need_write_override, true).and_then(|()| {
                    verify_launchd_post_install_loaded(
                        &label,
                        &plist_path,
                        existing_id,
                        plist.as_bytes(),
                        Some((&expected_args, &expected_env)),
                        keep_alive,
                        true,
                    )
                })
            {
                return Err(recover_or_wrap_partial(e, receipt));
            }
            Ok(receipt)
        }
        LaunchctlInstallAction::Kickstart => {
            // Reuse `verify_launchd_owned_and_local_id_with_info` so provenance,
            // exact local identity/bytes, AND launchd's cached job definition
            // are verified together in one inspection without a separate
            // unverified `launchctl print` (Round 57 P2-11).
            let (prov, _, pre_info) = verify_launchd_owned_and_local_id_with_info(
                &label,
                &plist_path,
                existing_id,
                Some(plist.as_bytes()),
                false,
                true,
                "launchctl kickstart",
            )
            .map_err(|e| anyhow::Error::new(ServiceInstallCleanError(e)))?;
            if !matches!(prov, LaunchdProvenance::Owned) {
                return Err(anyhow::Error::new(ServiceInstallCleanError(
                    anyhow::anyhow!("launchd state for {label} changed before kickstart"),
                )));
            }
            let cached_print = pre_info.ok_or_else(|| {
                anyhow::Error::new(ServiceInstallCleanError(anyhow::anyhow!(
                    "missing launchctl print metadata for {label} before kickstart"
                )))
            })?;
            let cached_matches = verify_launchd_loaded_job_matches_expected(
                &label,
                &plist_path,
                &cached_print,
                &expected_args,
                &expected_env,
            )
            .is_ok();
            let receipt = ServiceInstallReceipt {
                unit_path: Some(plist_path.clone()),
                file_id: existing_id,
                file_bytes: Some(plist.as_bytes().to_vec()),
            };
            if !cached_matches {
                // On-disk plist already matches the desired bytes, but launchd's
                // cached job definition is stale or unverifiable (e.g., edited
                // on disk without reloading). Revalidate caller preflight right
                // before unloading so invalid chamber inputs cannot disrupt an
                // existing service (Round 61 P2-6), then unload and reload
                // (Round 51 P2-5).
                if let Some(preflight) = before_activation {
                    preflight().map_err(|e| anyhow::Error::new(ServiceInstallCleanError(e)))?;
                }
                if let Err(e) = launchctl_unload_and_verify_with_preflight(
                    &label,
                    &plist_path,
                    existing_id,
                    Some(plist.as_bytes()),
                    false,
                    true,
                    before_activation,
                ) {
                    if is_launchd_preflight_before_mutate(&e) {
                        return Err(anyhow::Error::new(ServiceInstallCleanError(e)));
                    }
                    return Err(recover_or_wrap_partial(e, receipt));
                }
                let pre_reload = verify_launchd_owned_and_local_id(
                    &label,
                    &plist_path,
                    existing_id,
                    Some(plist.as_bytes()),
                    false,
                    true,
                    "launchctl reload stale cached job",
                )
                .and_then(|p| {
                    if matches!(p, LaunchdProvenance::Unloaded) {
                        Ok(())
                    } else {
                        anyhow::bail!(
                            "launchd unexpectedly reloaded {label} before refreshing stale cached job"
                        )
                    }
                });
                if let Err(e) = pre_reload {
                    return Err(recover_or_wrap_partial(e, receipt));
                }
                if let Some(preflight) = before_activation {
                    if let Err(e) = preflight() {
                        return Err(recover_or_wrap_partial_inner(
                            e,
                            receipt,
                            pre_load_clean_eligible,
                        ));
                    }
                }
                if let Err(e) = launchctl_load_plist(&plist_path, need_write_override, true)
                    .and_then(|()| {
                        verify_launchd_post_install_loaded(
                            &label,
                            &plist_path,
                            existing_id,
                            plist.as_bytes(),
                            Some((&expected_args, &expected_env)),
                            keep_alive,
                            true,
                        )
                    })
                {
                    return Err(recover_or_wrap_partial(e, receipt));
                }
                return Ok(receipt);
            }
            // An unchanged, already-loaded plist can still carry a persistent
            // launchd Disabled override; clear and confirm it (revalidating
            // provenance, cached job settings, AND exact local plist identity +
            // bytes together) before kickstarting (Round 22 P2-5, Round 57 P2-11).
            if need_write_override {
                let uid = unsafe { libc::getuid() };
                let target = format!("gui/{uid}/{label}");
                verify_launchd_local_plist_id_and_bytes(
                    &plist_path,
                    existing_id,
                    Some(plist.as_bytes()),
                    false,
                    "launchctl enable before kickstart",
                )
                .map_err(|e| anyhow::Error::new(ServiceInstallCleanError(e)))?;
                if let Some(preflight) = before_activation {
                    preflight().map_err(|e| anyhow::Error::new(ServiceInstallCleanError(e)))?;
                }
                let clear_res: Result<()> = (|| {
                    let mut enable_cmd = std::process::Command::new("launchctl");
                    enable_cmd.args(["enable", &target]);
                    let out = run_service_cmd(&mut enable_cmd, true, "launchctl enable")?;
                    if !out.status.success() {
                        anyhow::bail!(
                            "launchctl enable failed for {label} (exit {:?})",
                            out.status.code()
                        );
                    }
                    let observed = launchctl_disabled_override(&label, true)?;
                    if observed == Some(true) {
                        anyhow::bail!(
                            "launchd Disabled override for {label} remained true after launchctl enable"
                        );
                    }
                    let (post_enable_prov, _, post_enable_info) =
                        verify_launchd_owned_and_local_id_with_info(
                            &label,
                            &plist_path,
                            existing_id,
                            Some(plist.as_bytes()),
                            false,
                            true,
                            "launchctl kickstart after enable",
                        )?;
                    if !matches!(post_enable_prov, LaunchdProvenance::Owned) {
                        anyhow::bail!(
                            "launchd state for {label} changed after clearing Disabled override before kickstart"
                        );
                    }
                    let post_info = post_enable_info.ok_or_else(|| {
                        anyhow::anyhow!(
                            "missing launchctl print metadata for {label} after clearing Disabled override"
                        )
                    })?;
                    verify_launchd_loaded_job_matches_expected(
                        &label,
                        &plist_path,
                        &post_info,
                        &expected_args,
                        &expected_env,
                    )?;
                    Ok(())
                })();
                if let Err(e) = clear_res {
                    return Err(recover_or_wrap_partial(e, receipt));
                }
            }
            if let Err(e) = verify_launchd_local_plist_id_and_bytes(
                &plist_path,
                existing_id,
                Some(plist.as_bytes()),
                false,
                "immediately before launchctl kickstart",
            ) {
                return Err(if need_write_override {
                    recover_or_wrap_partial(e, receipt)
                } else {
                    anyhow::Error::new(ServiceInstallCleanError(e))
                });
            }
            if let Some(preflight) = before_activation {
                if let Err(e) = preflight() {
                    return Err(if need_write_override {
                        recover_or_wrap_partial(e, receipt)
                    } else {
                        anyhow::Error::new(ServiceInstallCleanError(e))
                    });
                }
            }
            if let Err(e) = launchctl_kickstart(&label, true, true).and_then(|()| {
                verify_launchd_post_install_loaded(
                    &label,
                    &plist_path,
                    existing_id,
                    plist.as_bytes(),
                    Some((&expected_args, &expected_env)),
                    keep_alive,
                    true,
                )
            }) {
                return Err(recover_or_wrap_partial(e, receipt));
            }
            Ok(receipt)
        }
    }
}

pub fn install(
    label_prefix: &str,
    dir: &Path,
    exe: &Path,
    args: &[&str],
    log_file: &Path,
    keep_alive: bool,
) -> Result<()> {
    install_with_preflight(label_prefix, dir, exe, args, log_file, keep_alive, None)
}

#[allow(clippy::too_many_arguments)]
pub fn install_with_preflight(
    label_prefix: &str,
    dir: &Path,
    exe: &Path,
    args: &[&str],
    log_file: &Path,
    keep_alive: bool,
    before_activation: Option<&dyn Fn() -> Result<()>>,
) -> Result<()> {
    let _ = install_inner(
        label_prefix,
        dir,
        exe,
        args,
        log_file,
        keep_alive,
        None,
        before_activation,
    )?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub fn install_transactional(
    label_prefix: &str,
    dir: &Path,
    exe: &Path,
    args: &[&str],
    log_file: &Path,
    keep_alive: bool,
    expected_snapshot: Option<&ServiceSnapshot>,
    expected_receipt: Option<&ServiceInstallReceipt>,
) -> Result<ServiceInstallReceipt> {
    install_transactional_with_preflight(
        label_prefix,
        dir,
        exe,
        args,
        log_file,
        keep_alive,
        expected_snapshot,
        expected_receipt,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn install_transactional_with_preflight(
    label_prefix: &str,
    dir: &Path,
    exe: &Path,
    args: &[&str],
    log_file: &Path,
    keep_alive: bool,
    expected_snapshot: Option<&ServiceSnapshot>,
    expected_receipt: Option<&ServiceInstallReceipt>,
    before_activation: Option<&dyn Fn() -> Result<()>>,
) -> Result<ServiceInstallReceipt> {
    install_inner(
        label_prefix,
        dir,
        exe,
        args,
        log_file,
        keep_alive,
        Some((expected_snapshot, expected_receipt)),
        before_activation,
    )
}

type ExpectedLaunchdJob<'a> = (&'a [String], &'a std::collections::BTreeMap<String, String>);

/// Confirm after `launchctl load` or `kickstart` that the persistent Disabled
/// override is NOT true, launchd actually tracks `label` as owned by
/// `plist_path`, the cached job definition matches `expected_job` (when
/// provided), the plist identity & exact bytes remain intact, and (when
/// `require_running_pid` is true, e.g. `KeepAlive` hub activation) launchd
/// converges to a live running PID within a bounded window (Round 23 P2-7,
/// Round 24 P2-2, Round 51 P2-5, Round 61 P2-7).
fn verify_launchd_post_install_loaded(
    label: &str,
    plist_path: &Path,
    expected_id: Option<FileIdentity>,
    expected_bytes: &[u8],
    expected_job: Option<ExpectedLaunchdJob<'_>>,
    require_running_pid: bool,
    abort_on_cancel: bool,
) -> Result<()> {
    verify_launchd_post_install_loaded_deadline(
        label,
        plist_path,
        expected_id,
        expected_bytes,
        expected_job,
        require_running_pid,
        None,
        abort_on_cancel,
    )
}

#[allow(clippy::too_many_arguments)]
fn verify_launchd_post_install_loaded_deadline(
    label: &str,
    plist_path: &Path,
    expected_id: Option<FileIdentity>,
    expected_bytes: &[u8],
    expected_job: Option<ExpectedLaunchdJob<'_>>,
    require_running_pid: bool,
    deadline: Option<std::time::Instant>,
    abort_on_cancel: bool,
) -> Result<()> {
    #[cfg(test)]
    let convergence_timeout = std::time::Duration::from_millis(1000);
    #[cfg(not(test))]
    let convergence_timeout = std::time::Duration::from_secs(3);
    let pid_deadline = if require_running_pid {
        Some(deadline.unwrap_or_else(|| std::time::Instant::now() + convergence_timeout))
    } else {
        deadline
    };

    loop {
        if abort_on_cancel && crate::process::is_mutation_cancelled() {
            anyhow::bail!(
                "Interrupted by {} during post-install verification of {label}",
                crate::process::mutation_cancel_signal_name()
            );
        }
        if require_running_pid && pid_deadline.is_some_and(|dl| std::time::Instant::now() >= dl) {
            anyhow::bail!(
                "launchctl loaded {label} from '{}', but no running process was confirmed within {:?} (state = not running or missing PID)",
                plist_path.display(),
                convergence_timeout
            );
        }
        // Query `print-disabled` BEFORE the final provenance + exact-byte check so
        // a label becoming unloaded or foreign during `print-disabled` is always
        // caught, sharing `deadline` across every inspection (Round 24 P2-2,
        // Round 57 P3-4).
        let dis_timeout = remaining_launchd_cmd_timeout(pid_deadline, "launchctl print-disabled")?;
        let observed_disabled = match launchctl_disabled_override_with_timeout(
            label,
            dis_timeout,
            abort_on_cancel,
        ) {
            Ok(v) => v,
            Err(e)
                if require_running_pid
                    && pid_deadline.is_some_and(|dl| std::time::Instant::now() >= dl) =>
            {
                anyhow::bail!(
                    "launchctl loaded {label} from '{}', but no running process was confirmed within {:?} (timed out during launchd inspection: {e:#})",
                    plist_path.display(),
                    convergence_timeout
                );
            }
            Err(e) => return Err(e),
        };
        if observed_disabled == Some(true) {
            anyhow::bail!("launchd Disabled override for {label} remained true after installation");
        }
        let (prov, effective_pid, print_info) =
            match verify_launchd_owned_and_local_id_with_info_deadline(
                label,
                plist_path,
                expected_id,
                Some(expected_bytes),
                false,
                pid_deadline,
                abort_on_cancel,
                "post-install verification",
            ) {
                Ok(v) => v,
                Err(e)
                    if require_running_pid
                        && !is_launchd_foreign_ownership(&e)
                        && !is_launchd_local_tamper(&e)
                        && pid_deadline.is_some_and(|dl| std::time::Instant::now() >= dl) =>
                {
                    anyhow::bail!(
                        "launchctl loaded {label} from '{}', but no running process was confirmed within {:?} (timed out during launchd inspection: {e:#})",
                        plist_path.display(),
                        convergence_timeout
                    );
                }
                Err(e) => return Err(e),
            };
        if !matches!(prov, LaunchdProvenance::Owned) {
            anyhow::bail!(
                "launchctl exited 0 for {label}, but launchd is not tracking the service from '{}'",
                plist_path.display()
            );
        }
        if let Some((expected_args, expected_env)) = expected_job {
            let info = print_info.ok_or_else(|| {
                anyhow::anyhow!("missing launchctl print metadata for {label} after installation")
            })?;
            verify_launchd_loaded_job_matches_expected(
                label,
                plist_path,
                &info,
                expected_args,
                expected_env,
            )?;
            verify_launchd_local_plist_id_and_bytes(
                plist_path,
                expected_id,
                Some(expected_bytes),
                false,
                "post-install cached job verification",
            )?;
        }
        if !require_running_pid {
            return Ok(());
        }
        if effective_pid.is_some() {
            return Ok(());
        }
        let dl = pid_deadline.unwrap();
        let now = std::time::Instant::now();
        if now >= dl {
            anyhow::bail!(
                "launchctl loaded {label} from '{}', but no running process was confirmed within {:?} (state = not running or missing PID)",
                plist_path.display(),
                convergence_timeout
            );
        }
        let sleep_for = std::time::Duration::from_millis(50).min(dl.saturating_duration_since(now));
        std::thread::sleep(sleep_for);
    }
}

fn launchctl_load_plist(
    plist_path: &Path,
    write_override: bool,
    abort_on_cancel: bool,
) -> Result<()> {
    let mut cmd = std::process::Command::new("launchctl");
    if write_override {
        cmd.args(["load", "-w"]);
    } else {
        cmd.arg("load");
    }
    cmd.arg(plist_path);
    let out = run_service_cmd(&mut cmd, abort_on_cancel, "launchctl load")?;
    if !out.status.success() {
        anyhow::bail!(
            "launchctl load failed (exit {:?}): {}",
            out.status.code(),
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(())
}

fn launchctl_kickstart_with_timeout(
    label: &str,
    kill_existing: bool,
    timeout: std::time::Duration,
    abort_on_cancel: bool,
) -> Result<()> {
    let uid = unsafe { libc::getuid() };
    let target = format!("gui/{uid}/{label}");
    let mut cmd = std::process::Command::new("launchctl");
    if kill_existing {
        cmd.args(["kickstart", "-k", &target]);
    } else {
        cmd.args(["kickstart", &target]);
    }
    let out =
        run_service_cmd_with_timeout(&mut cmd, timeout, abort_on_cancel, "launchctl kickstart")?;
    if !out.status.success() {
        anyhow::bail!(
            "launchctl kickstart failed (exit {:?}): {}",
            out.status.code(),
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(())
}

fn launchctl_kickstart(label: &str, kill_existing: bool, abort_on_cancel: bool) -> Result<()> {
    launchctl_kickstart_with_timeout(label, kill_existing, SERVICE_CMD_TIMEOUT, abort_on_cancel)
}

pub(super) fn classify_launchctl_list(status_code: Option<i32>, stderr: &str) -> Result<bool> {
    if status_code == Some(0) {
        return Ok(true);
    }
    if status_code == Some(113) || stderr.contains("Could not find service") {
        return Ok(false);
    }
    anyhow::bail!(
        "launchctl list inspection failed (exit {status_code:?}): {}",
        stderr.trim()
    )
}

pub(super) fn parse_launchctl_disabled_override(output: &str, label: &str) -> Option<bool> {
    let needle = format!("\"{label}\"");
    for line in output.lines() {
        let trimmed = line.trim();
        if let Some((lhs, rhs)) = trimmed.split_once("=>") {
            if lhs.trim() == needle {
                let val = rhs.trim();
                if val.eq_ignore_ascii_case("true") || val.eq_ignore_ascii_case("disabled") {
                    return Some(true);
                }
                if val.eq_ignore_ascii_case("false") || val.eq_ignore_ascii_case("enabled") {
                    return Some(false);
                }
            }
        }
    }
    None
}

fn launchctl_disabled_override_with_timeout(
    label: &str,
    timeout: std::time::Duration,
    abort_on_cancel: bool,
) -> Result<Option<bool>> {
    let uid = unsafe { libc::getuid() };
    let mut cmd = std::process::Command::new("launchctl");
    cmd.args(["print-disabled", &format!("gui/{uid}")]);
    let out = run_service_cmd_with_timeout(
        &mut cmd,
        timeout,
        abort_on_cancel,
        "launchctl print-disabled",
    )?;
    if !out.status.success() {
        anyhow::bail!(
            "launchctl print-disabled failed (exit {:?}): {}",
            out.status.code(),
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(parse_launchctl_disabled_override(
        &String::from_utf8_lossy(&out.stdout),
        label,
    ))
}

fn launchctl_disabled_override(label: &str, abort_on_cancel: bool) -> Result<Option<bool>> {
    launchctl_disabled_override_with_timeout(label, SERVICE_CMD_TIMEOUT, abort_on_cancel)
}

fn launchctl_tracks_checked(label: &str, abort_on_cancel: bool) -> Result<bool> {
    let mut cmd = std::process::Command::new("launchctl");
    cmd.args(["list", label]);
    let out = run_service_cmd(&mut cmd, abort_on_cancel, "launchctl list")?;
    classify_launchctl_list(out.status.code(), &String::from_utf8_lossy(&out.stderr))
}

fn launchctl_unload_and_verify(
    label: &str,
    plist_path: &Path,
    expected_local_id: Option<FileIdentity>,
    expected_bytes: Option<&[u8]>,
    write_disabled_override: bool,
    abort_on_cancel: bool,
) -> Result<()> {
    launchctl_unload_and_verify_with_preflight(
        label,
        plist_path,
        expected_local_id,
        expected_bytes,
        write_disabled_override,
        abort_on_cancel,
        None,
    )
}

#[derive(Debug)]
struct LaunchdPreflightBeforeMutateError(anyhow::Error);

impl std::fmt::Display for LaunchdPreflightBeforeMutateError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:#}", self.0)
    }
}

impl std::error::Error for LaunchdPreflightBeforeMutateError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(self.0.as_ref())
    }
}

fn is_launchd_preflight_before_mutate(err: &anyhow::Error) -> bool {
    err.chain()
        .any(|cause| cause.is::<LaunchdPreflightBeforeMutateError>())
}

fn launchctl_unload_and_verify_with_preflight(
    label: &str,
    plist_path: &Path,
    expected_local_id: Option<FileIdentity>,
    expected_bytes: Option<&[u8]>,
    write_disabled_override: bool,
    abort_on_cancel: bool,
    before_destructive: Option<&dyn Fn() -> Result<()>>,
) -> Result<()> {
    let _ = verify_launchd_owned_and_local_id(
        label,
        plist_path,
        expected_local_id,
        expected_bytes,
        false,
        abort_on_cancel,
        "launchctl unload",
    )?;
    // Confirm the plist's top-level `<key>Label</key>` matches `label` (from a
    // single FD read matching `expected_local_id`/`expected_bytes`) BEFORE any
    // path-based `launchctl unload [-w]` so another job can never be unloaded (Round 27 P2-7).
    let Some((live_bytes, _, live_id)) =
        read_regular_file_bounded_no_follow_with_id(plist_path, "LaunchAgent plist")?
    else {
        return Err(anyhow::Error::new(LaunchdLocalTamperError(format!(
            "refusing to run launchctl unload because LaunchAgent plist {} disappeared",
            plist_path.display()
        ))));
    };
    if expected_local_id != Some(live_id)
        || expected_bytes.is_some_and(|exp| live_bytes.as_slice() != exp)
    {
        return Err(anyhow::Error::new(LaunchdLocalTamperError(format!(
            "refusing to run launchctl unload because LaunchAgent plist {} changed on disk",
            plist_path.display()
        ))));
    }
    verify_launchd_plist_label_matches(plist_path, &live_bytes, label, "launchctl unload")?;
    // Revalidate caller-provided preflight (e.g. cryo.toml + timer.json during
    // direct-spawn restart or chamber install) AFTER provenance checks and
    // immediately BEFORE destructive `launchctl unload` (Round 58 P2-3, Round 61 P2-6).
    if let Some(preflight) = before_destructive {
        preflight().map_err(|e| anyhow::Error::new(LaunchdPreflightBeforeMutateError(e)))?;
    }
    let mut unload_cmd = std::process::Command::new("launchctl");
    if write_disabled_override {
        unload_cmd.args(["unload", "-w"]);
    } else {
        unload_cmd.arg("unload");
    }
    unload_cmd.arg(plist_path);
    let unload_out = run_service_cmd(&mut unload_cmd, abort_on_cancel, "launchctl unload")?;
    match check_launchd_plist_provenance(label, plist_path, abort_on_cancel)? {
        LaunchdProvenance::Unloaded => Ok(()),
        LaunchdProvenance::Foreign(desc) => {
            anyhow::bail!(
                "refusing fallback launchctl bootout for {label} because launchd now tracks external plist '{desc}'"
            );
        }
        LaunchdProvenance::Owned => {
            verify_launchd_local_plist_id_and_bytes(
                plist_path,
                expected_local_id,
                expected_bytes,
                false,
                "fallback launchctl bootout",
            )?;
            // Revalidate caller preflight immediately BEFORE the fallback
            // destructive `launchctl bootout` command (Round 59 P2-2).
            if let Some(preflight) = before_destructive {
                preflight()?;
            }
            let uid = unsafe { libc::getuid() };
            let mut bootout_cmd = std::process::Command::new("launchctl");
            bootout_cmd.args(["bootout", &format!("gui/{uid}/{label}")]);
            let bootout_out =
                run_service_cmd(&mut bootout_cmd, abort_on_cancel, "launchctl bootout")?;
            if launchctl_tracks_checked(label, abort_on_cancel)? {
                anyhow::bail!(
                    "launchd still tracks {label} after unload (exit {:?}) and bootout (exit {:?}); plist left in place",
                    unload_out.status.code(),
                    bootout_out.status.code()
                );
            }
            Ok(())
        }
    }
}

/// Snapshot of an existing macOS launchd service definition, permissions,
/// FD-verified `(dev, ino)` identity, runtime state, and domain-level
/// `Disabled` override captured before a transaction so rollback restores the
/// exact original plist and mode.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceSnapshot {
    pub plist_path: PathBuf,
    pub plist_bytes: Option<Vec<u8>>,
    pub plist_mode: Option<u32>,
    pub plist_identity: Option<FileIdentity>,
    pub was_loaded: bool,
    pub was_active: bool,
    pub disabled_override: Option<bool>,
}

/// Validate effective `XDG_CONFIG_HOME`, `XDG_STATE_HOME`, and `XDG_DATA_HOME`
/// independently for a LaunchAgent plist (checking explicit
/// `EnvironmentVariables` and, when `query_launchd` is true, resolving each
/// omitted XDG variable independently via `launchctl getenv`) so legacy and
/// partially-pinned plists inheriting relative XDG paths fail closed during
/// snapshot, viability, and open/forced-public restoration (Round 68 P2-23).
fn validate_launchd_effective_xdg_env(
    plist_bytes: &[u8],
    query_launchd: bool,
    abort_on_cancel: bool,
) -> Result<()> {
    let (_, env_vars) = extract_launchd_plist_expected_job(plist_bytes)?;
    for key in ["XDG_CONFIG_HOME", "XDG_STATE_HOME", "XDG_DATA_HOME"] {
        let effective = match env_vars.get(key) {
            Some(v) => Some(v.clone()),
            None if query_launchd => launchctl_getenv(key, abort_on_cancel)?,
            None => None,
        };
        if let Some(val) = effective.as_deref().filter(|s| !s.is_empty()) {
            if !Path::new(val).is_absolute() {
                anyhow::bail!(
                    "effective launchd service {key} ('{val}') is a relative path; \
                     fix launchd environment or reinstall service with explicit absolute XDG paths"
                );
            }
        }
    }
    Ok(())
}

impl ServiceSnapshot {
    /// Extract effective `--host` / `--port` CLI overrides from the snapshotted
    /// LaunchAgent plist (`None` when the plist cannot be strictly parsed so
    /// callers treat the restored binding conservatively as uncertain).
    pub fn effective_bind_overrides(&self) -> Option<(Option<String>, Option<u16>)> {
        let Some(ref bytes) = self.plist_bytes else {
            return Some((None, None));
        };
        let expected_exe = std::env::current_exe().ok()?;
        let args = extract_launchd_plist_program_args(bytes)?;
        extract_daemon_bind_overrides(&args, &expected_exe)
    }

    /// Preflight whether this snapshot supports fail-closed transactional
    /// `--public` restoration without entering quarantine, distinguishing
    /// viable plists (including legacy plists without explicit
    /// `XDG_CONFIG_HOME`), distinct executable identities, and unverifiable
    /// custom plists such as those specifying a `Program` key (Round 41 P2-1,
    /// Round 42 P2-1).
    pub fn restoration_viability(&self) -> ServiceRestorationViability {
        let Some(ref bytes) = self.plist_bytes else {
            return ServiceRestorationViability::Viable;
        };
        let Ok(expected_exe) = std::env::current_exe() else {
            return ServiceRestorationViability::Unverifiable(
                "could not resolve current cryohub executable".to_string(),
            );
        };
        if let Some(patched) = patch_launchd_plist_force_public(bytes, &expected_exe) {
            if let Err(xdg_err) = validate_launchd_effective_xdg_env(&patched, false, true) {
                return ServiceRestorationViability::Unverifiable(format!(
                    "LaunchAgent plist {} has invalid XDG environment for rollback: {xdg_err:#}",
                    self.plist_path.display()
                ));
            }
            return ServiceRestorationViability::Viable;
        }
        if let Some(args) = extract_launchd_plist_program_args_raw(bytes) {
            if let Some(old_exe) = mismatched_daemon_executable(&args, &expected_exe) {
                return ServiceRestorationViability::ExecutableMismatch(old_exe);
            }
        }
        ServiceRestorationViability::Unverifiable(format!(
            "LaunchAgent plist {} contains unsupported keys (such as a Program override), wrapper commands, or invalid ProgramArguments that cannot be verified for safe transactional rollback",
            self.plist_path.display()
        ))
    }

    pub fn suppress_reactivation_for_shutdown(&mut self) {
        self.was_active = false;
    }
}

fn launchctl_loaded_plist_info_with_timeout(
    label: &str,
    timeout: std::time::Duration,
    abort_on_cancel: bool,
) -> Result<LaunchctlPrintInfo> {
    let uid = unsafe { libc::getuid() };
    let mut cmd = std::process::Command::new("launchctl");
    cmd.args(["print", &format!("gui/{uid}/{label}")]);
    let out = run_service_cmd_with_timeout(&mut cmd, timeout, abort_on_cancel, "launchctl print")?;
    if !out.status.success() {
        anyhow::bail!(
            "launchctl print failed for {label} (exit {:?}): {}",
            out.status.code(),
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(parse_launchctl_print_info(&String::from_utf8_lossy(
        &out.stdout,
    )))
}

fn launchctl_loaded_plist_info(label: &str, abort_on_cancel: bool) -> Result<LaunchctlPrintInfo> {
    launchctl_loaded_plist_info_with_timeout(label, SERVICE_CMD_TIMEOUT, abort_on_cancel)
}

pub fn snapshot(label_prefix: &str, dir: &Path) -> Result<Option<ServiceSnapshot>> {
    // Preflight that PATH and XDG variables are UTF-8 representable in a
    // generated launchd plist XML BEFORE setup mutates config or tokens (Round 46 P3-3).
    let _ = collect_service_path_env()?;
    let _ = collect_xdg_env()?;
    let label = service_label(label_prefix, dir);
    let plist_path = dirs::home_dir()
        .context("Cannot determine home directory")?
        .join("Library/LaunchAgents")
        .join(format!("{label}.plist"));
    let existing = read_regular_file_bounded_no_follow_with_id(&plist_path, "LaunchAgent plist")?;
    // Refuse to snapshot or adopt an existing plist declaring a different
    // top-level `<key>Label</key>` before invoking `launchctl` (Round 28 P2-4),
    // and for hub plists validate ALL explicit and launchd-inherited XDG paths
    // (`XDG_CONFIG_HOME`, `XDG_STATE_HOME`, `XDG_DATA_HOME`) independently
    // BEFORE setup mutates config or tokens (Round 68 P2-23).
    if let Some((ref plist_bytes, _, _)) = existing {
        verify_launchd_plist_label_matches(&plist_path, plist_bytes, &label, "snapshot")?;
        if label_prefix == "hub" {
            validate_launchd_effective_xdg_env(plist_bytes, true, true)?;
        }
    }
    let (provenance, reconciled_pid, _) =
        check_launchd_plist_provenance_with_info(&label, &plist_path, true)?;
    let disabled_override = launchctl_disabled_override(&label, true)?;

    let Some((plist_bytes, plist_mode, plist_id)) = existing else {
        if !matches!(provenance, LaunchdProvenance::Unloaded) {
            anyhow::bail!(
                "launchd already tracks {label}, but no plist exists at {}; \
                 refusing to mutate a pre-existing service that cannot be captured and restored safely",
                plist_path.display()
            );
        }
        verify_launchd_local_plist_id_and_bytes(&plist_path, None, None, true, "snapshot")?;
        if disabled_override.is_none() {
            return Ok(None);
        }
        return Ok(Some(ServiceSnapshot {
            plist_path,
            plist_bytes: None,
            plist_mode: None,
            plist_identity: None,
            was_loaded: false,
            was_active: false,
            disabled_override,
        }));
    };

    let was_loaded = match provenance {
        LaunchdProvenance::Unloaded => false,
        LaunchdProvenance::Owned => true,
        LaunchdProvenance::Foreign(loaded_desc) => {
            anyhow::bail!(
                "launchd tracks {label} from '{loaded_desc}' instead of '{}'; \
                 refusing to snapshot or mutate an externally managed service",
                plist_path.display()
            );
        }
    };

    // Derive `was_active` from the SAME reconciled provenance+print inspection
    // so a stale `launchctl list` PID with `state = not running` in `launchctl
    // print` never records a stopped job as active (Round 55 P2-2).
    let was_active = was_loaded && reconciled_pid.is_some();
    verify_launchd_local_plist_id_and_bytes(
        &plist_path,
        Some(plist_id),
        Some(&plist_bytes),
        false,
        "snapshot",
    )?;
    Ok(Some(ServiceSnapshot {
        plist_path,
        plist_bytes: Some(plist_bytes),
        plist_mode: Some(plist_mode),
        plist_identity: Some(plist_id),
        was_loaded,
        was_active,
        disabled_override,
    }))
}

fn restore_launchctl_disabled_override(label: &str, desired: Option<bool>) -> Result<()> {
    let uid = unsafe { libc::getuid() };
    let target = format!("gui/{uid}/{label}");
    match desired {
        Some(true) => {
            let mut cmd = std::process::Command::new("launchctl");
            cmd.args(["disable", &target]);
            let out = run_service_cmd(&mut cmd, false, "launchctl disable")?;
            if !out.status.success() {
                anyhow::bail!("launchctl disable failed during restore of {label}");
            }
        }
        Some(false) => {
            let mut cmd = std::process::Command::new("launchctl");
            cmd.args(["enable", &target]);
            let out = run_service_cmd(&mut cmd, false, "launchctl enable")?;
            if !out.status.success() {
                anyhow::bail!("launchctl enable failed during restore of {label}");
            }
        }
        None => {}
    }
    let observed = launchctl_disabled_override(label, false)?;
    if observed != desired {
        anyhow::bail!(
            "domain Disabled override for {label} after restore was {observed:?} (expected {desired:?})"
        );
    }
    Ok(())
}

fn preserve_snapshot_on_foreign_ownership(
    label: &str,
    plist_path: &Path,
    orig_plist_bytes: &[u8],
    foreign_desc: &str,
) -> anyhow::Error {
    let backup = write_unique_quarantine_backup_with_fallback(plist_path, orig_plist_bytes);
    let note = match backup {
        Ok(p) => format!("original snapshot preserved at {}", p.display()),
        Err(e) => format!("failed to write recovery backup: {e}"),
    };
    anyhow::anyhow!(
        "Refusing to stop, disable, or overwrite launchd job {label} during rollback because launchd now tracks \
         an external plist '{foreign_desc}' instead of '{}' ({note}). Inspect `launchctl print` and `tailscale serve status` manually.",
        plist_path.display()
    )
}

fn preserve_snapshot_on_unverified_ownership(
    label: &str,
    plist_path: &Path,
    orig_plist_bytes: &[u8],
    context_reason: &str,
    err: &anyhow::Error,
) -> anyhow::Error {
    let backup = write_unique_quarantine_backup_with_fallback(plist_path, orig_plist_bytes);
    let note = match backup {
        Ok(p) => format!("original snapshot preserved at {}", p.display()),
        Err(be) => format!("failed to write recovery backup: {be}"),
    };
    anyhow::anyhow!(
        "Refused to mutate launchd job {label} ({context_reason}) because ownership could not be verified ({err}; {note}). \
         Inspect `launchctl print` and `tailscale serve status` manually."
    )
}

fn quarantine_unprovable_launchd_plist(
    label: &str,
    plist_path: &Path,
    orig_plist_bytes: &[u8],
    trusted_id: Option<FileIdentity>,
    trusted_live_bytes: Option<&[u8]>,
    reason: &str,
) -> anyhow::Error {
    // Re-check BOTH launchd provenance AND the trusted local plist identity +
    // exact live bytes BEFORE sending unload/bootout/disable so quarantine can
    // NEVER disrupt a foreign, concurrently replaced, or in-place edited plist.
    match check_launchd_plist_provenance(label, plist_path, false) {
        Ok(LaunchdProvenance::Foreign(foreign_desc)) => {
            return preserve_snapshot_on_foreign_ownership(
                label,
                plist_path,
                orig_plist_bytes,
                &foreign_desc,
            );
        }
        Err(e) => {
            return preserve_snapshot_on_unverified_ownership(
                label,
                plist_path,
                orig_plist_bytes,
                &format!("during quarantine: {reason}"),
                &e,
            );
        }
        Ok(LaunchdProvenance::Owned | LaunchdProvenance::Unloaded) => {}
    }
    if let Err(e) = verify_launchd_local_plist_id_and_bytes(
        plist_path,
        trusted_id,
        trusted_live_bytes,
        trusted_id.is_none(),
        "quarantine",
    ) {
        return preserve_snapshot_on_unverified_ownership(
            label,
            plist_path,
            orig_plist_bytes,
            &format!("during quarantine: {reason}"),
            &e,
        );
    }

    let mut errs = Vec::new();
    let backup_path =
        match write_unique_quarantine_backup_with_fallback(plist_path, orig_plist_bytes) {
            Ok(p) => Some(p),
            Err(e) => {
                errs.push(format!("backup creation failed: {e}"));
                None
            }
        };

    // Re-authorize AFTER backup creation and immediately BEFORE initial
    // destructive launchctl mutation so a replacement, in-place edit, or
    // takeover occurring during backup creation aborts quarantine without
    // mutating the job.
    if let Err(e) = verify_launchd_owned_and_local_id(
        label,
        plist_path,
        trusted_id,
        trusted_live_bytes,
        trusted_id.is_none(),
        false,
        "quarantine unload/disable",
    ) {
        let orig_slice = [(plist_path.to_path_buf(), orig_plist_bytes.to_vec())];
        let backup_opt = [backup_path];
        let backup_note = honest_quarantine_backup_summary(&orig_slice, &backup_opt);
        let err_suffix = if errs.is_empty() {
            String::new()
        } else {
            format!("; backup errors: {}", errs.join("; "))
        };
        return anyhow::anyhow!(
            "Refused to mutate launchd job {label} (during quarantine: {reason}) because ownership changed before unload/disable ({e}; {backup_note}{err_suffix}). \
             Inspect `launchctl print` and `tailscale serve status` manually."
        );
    }

    // Independently attempt unload, bootout, and disable while re-verifying
    // BOTH launchd provenance AND trusted local plist identity (checking local
    // identity AFTER launchctl inspection!) before each step. Only issue
    // path-based `launchctl unload <plist_path>` when the plist's top-level
    // `Label` provably matches `label`; otherwise rely on label-scoped
    // `bootout` + `disable` so another job can never be unloaded (Round 27 P2-7).
    let live_label_matches = trusted_live_bytes
        .is_some_and(|b| extract_launchd_plist_label(b).as_deref() == Some(label));
    if trusted_id.is_some() && live_label_matches {
        let mut unload_cmd = std::process::Command::new("launchctl");
        unload_cmd.args(["unload"]);
        unload_cmd.arg(plist_path);
        match run_service_cmd(&mut unload_cmd, false, "launchctl unload") {
            Ok(out) if out.status.success() => {}
            Ok(out) => errs.push(format!("launchctl unload exited {:?}", out.status.code())),
            Err(e) => errs.push(format!("launchctl unload failed: {e}")),
        }
    }

    let uid = unsafe { libc::getuid() };
    let target = format!("gui/{uid}/{label}");
    let mut ownership_lost = false;
    let mut need_bootout = false;
    match check_launchd_plist_provenance(label, plist_path, false) {
        Ok(LaunchdProvenance::Owned) => {
            if let Err(e) = verify_launchd_local_plist_id_and_bytes(
                plist_path,
                trusted_id,
                trusted_live_bytes,
                trusted_id.is_none(),
                "quarantine continue",
            ) {
                ownership_lost = true;
                errs.push(format!(
                    "stopped quarantine mutations after unload because local plist identity or contents changed: {e}"
                ));
            } else {
                need_bootout = true;
            }
        }
        Ok(LaunchdProvenance::Unloaded) => {
            if let Err(e) = verify_launchd_local_plist_id_and_bytes(
                plist_path,
                trusted_id,
                trusted_live_bytes,
                trusted_id.is_none(),
                "quarantine continue",
            ) {
                ownership_lost = true;
                errs.push(format!(
                    "stopped quarantine mutations after unload because local plist identity or contents changed: {e}"
                ));
            }
        }
        Ok(LaunchdProvenance::Foreign(desc)) => {
            ownership_lost = true;
            errs.push(format!(
                "stopped quarantine mutations after unload because launchd now tracks external plist '{desc}'"
            ));
        }
        Err(e) => {
            ownership_lost = true;
            errs.push(format!(
                "stopped quarantine mutations after unload because ownership inspection failed: {e}"
            ));
        }
    }
    if !ownership_lost && need_bootout {
        let mut bootout_cmd = std::process::Command::new("launchctl");
        bootout_cmd.args(["bootout", &target]);
        match run_service_cmd(&mut bootout_cmd, false, "launchctl bootout") {
            Ok(out) if out.status.success() => {}
            Ok(out) => errs.push(format!("launchctl bootout exited {:?}", out.status.code())),
            Err(e) => errs.push(format!("launchctl bootout failed: {e}")),
        }
        match check_launchd_plist_provenance(label, plist_path, false) {
            Ok(LaunchdProvenance::Owned | LaunchdProvenance::Unloaded) => {
                if let Err(e) = verify_launchd_local_plist_id_and_bytes(
                    plist_path,
                    trusted_id,
                    trusted_live_bytes,
                    trusted_id.is_none(),
                    "quarantine disable",
                ) {
                    ownership_lost = true;
                    errs.push(format!(
                        "stopped quarantine mutations before disable because local plist identity or contents changed: {e}"
                    ));
                }
            }
            Ok(LaunchdProvenance::Foreign(desc)) => {
                ownership_lost = true;
                errs.push(format!(
                    "stopped quarantine mutations before disable because launchd now tracks external plist '{desc}'"
                ));
            }
            Err(e) => {
                ownership_lost = true;
                errs.push(format!(
                    "stopped quarantine mutations before disable because ownership inspection failed: {e}"
                ));
            }
        }
    }

    if !ownership_lost {
        let mut dis_cmd = std::process::Command::new("launchctl");
        dis_cmd.args(["disable", &target]);
        match run_service_cmd(&mut dis_cmd, false, "launchctl disable") {
            Ok(out) if out.status.success() => {}
            Ok(out) => errs.push(format!("launchctl disable exited {:?}", out.status.code())),
            Err(e) => errs.push(format!("launchctl disable failed: {e}")),
        }
    }

    let unloaded_ok = if ownership_lost {
        false
    } else {
        match launchctl_tracks_checked(label, false) {
            Ok(false) => true,
            Ok(true) => {
                errs.push(format!("{label} remained loaded in launchd"));
                false
            }
            Err(e) => {
                errs.push(format!(
                    "post-quarantine launchctl tracking check failed: {e}"
                ));
                false
            }
        }
    };
    let disabled_ok = if ownership_lost {
        false
    } else {
        match launchctl_disabled_override(label, false) {
            Ok(Some(true)) => true,
            Ok(other) => {
                errs.push(format!(
                    "domain Disabled override for {label} remained {other:?} after quarantine"
                ));
                false
            }
            Err(e) => {
                errs.push(format!(
                    "post-quarantine launchctl print-disabled check failed: {e}"
                ));
                false
            }
        }
    };

    if !ownership_lost && backup_path.is_some() && unloaded_ok && disabled_ok {
        if let Some(expected_id) = trusted_id {
            if let Some(expected_bytes) = trusted_live_bytes {
                if let Err(e) = remove_regular_file_if_owned(
                    plist_path,
                    "LaunchAgent plist",
                    expected_id,
                    expected_bytes,
                ) {
                    errs.push(format!("failed to remove active plist: {e}"));
                }
            } else {
                errs.push(format!(
                    "refused to remove active plist {} without verified expected contents",
                    plist_path.display()
                ));
            }
        }
    }

    let orig_slice = [(plist_path.to_path_buf(), orig_plist_bytes.to_vec())];
    let backup_opt = [backup_path];
    let backup_note = honest_quarantine_backup_summary(&orig_slice, &backup_opt);
    if !errs.is_empty() {
        return anyhow::anyhow!(
            "Could not prove --public on {label} ({reason}; {backup_note}; containment issues: {}). \
             Inspect `tailscale serve status` and remove forwarding routes immediately.",
            errs.join("; ")
        );
    }
    anyhow::anyhow!(
        "Quarantined original launchd plist for {label} ({backup_note}) and disabled automatic loading \
         because bearer authentication (--public) could not be proven while remote Serve may remain active ({reason}). \
         Inspect `tailscale serve status` and remove forwarding routes before restoring the plist or running `cryohub start --public`."
    )
}

pub fn restore_snapshot(
    label_prefix: &str,
    dir: &Path,
    snap: Option<&ServiceSnapshot>,
    force_public: bool,
) -> Result<ServiceRestoreOutcome> {
    restore_snapshot_with_receipt(label_prefix, dir, snap, None, force_public, None)
}

fn launchctl_getenv(var: &str, abort_on_cancel: bool) -> Result<Option<String>> {
    let mut cmd = std::process::Command::new("launchctl");
    cmd.args(["getenv", var]);
    let out = run_service_cmd(&mut cmd, abort_on_cancel, "launchctl getenv")?;
    if !out.status.success() {
        anyhow::bail!(
            "launchctl getenv {var} failed (exit {:?}): {}",
            out.status.code(),
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    let val = String::from_utf8(out.stdout)
        .with_context(|| format!("launchctl getenv {var} produced non-UTF-8 output"))?;
    let trimmed = val.trim_end_matches(['\r', '\n']);
    if trimmed.is_empty() {
        Ok(None)
    } else {
        Ok(Some(trimmed.to_string()))
    }
}

/// Establish launchd's effective inherited configuration directory for a
/// legacy `main`-format plist that omits `XDG_CONFIG_HOME`, ensuring it
/// resolves to BOTH the inspected `expected_cfg_dir` AND the CLI configuration
/// root before allowing legacy rollback reactivation (Round 53 P2-8).
fn verify_launchd_legacy_inherited_config_dir(
    expected_cfg_dir: &Path,
    abort_on_cancel: bool,
) -> Result<()> {
    let inherited_root = if let Some(mgr_xdg) =
        launchctl_getenv("XDG_CONFIG_HOME", abort_on_cancel)?
    {
        if !Path::new(&mgr_xdg).is_absolute() {
            anyhow::bail!(
                "launchd GUI domain defines relative XDG_CONFIG_HOME='{mgr_xdg}'; \
                 cannot verify inherited configuration directory for legacy plist"
            );
        }
        mgr_xdg
    } else {
        let mgr_home = match launchctl_getenv("HOME", abort_on_cancel)? {
            Some(h) => {
                if !Path::new(&h).is_absolute() {
                    anyhow::bail!(
                        "launchd GUI domain defines relative HOME='{h}'; \
                         cannot verify inherited configuration directory for legacy plist"
                    );
                }
                PathBuf::from(h)
            }
            None => dirs::home_dir()
                .context("cannot determine home directory for legacy launchd plist verification")?,
        };
        mgr_home.join(".config").to_string_lossy().into_owned()
    };
    if !unit_config_env_matches_cli(Some(&inherited_root))
        || !unit_config_env_matches_dir(Some(&inherited_root), expected_cfg_dir)
    {
        anyhow::bail!(
            "launchd inherited configuration root '{inherited_root}' does not match \
             inspected configuration directory '{}' for legacy unpinned plist",
            expected_cfg_dir.display()
        );
    }
    Ok(())
}

/// Verify both that the inspected `cryohub.toml` bytes are unchanged AND that
/// the restored launchd plist's effective `XDG_CONFIG_HOME` (or verified
/// launchd-inherited config root for genuine legacy `main`-format plists during
/// standalone `cryohub start` rollback) still resolves to that exact inspected
/// configuration directory (Round 31 P1-2, Round 32 P2-9, Round 53 P2-8).
fn verify_launchd_open_restore_config(
    plist_bytes: &[u8],
    cfg_expect: Option<&OpenRestoreConfigExpectation<'_>>,
    allow_legacy_unpinned_xdg: bool,
    allow_reactivation: bool,
) -> Result<()> {
    verify_restore_config_for_activation(cfg_expect, allow_reactivation)?;
    let Some(cfg_expect) = cfg_expect else {
        return Ok(());
    };
    let raw_cfg_dir = cfg_expect.path.parent().ok_or_else(|| {
        anyhow::anyhow!(
            "expected open-mode config path '{}' has no parent directory",
            cfg_expect.path.display()
        )
    })?;
    let expected_cfg_dir: std::borrow::Cow<'_, Path> = if raw_cfg_dir.is_absolute() {
        std::borrow::Cow::Borrowed(raw_cfg_dir)
    } else {
        let cwd = std::env::current_dir().context(
            "failed to resolve current working directory for relative open-mode config path",
        )?;
        std::borrow::Cow::Owned(cwd.join(raw_cfg_dir))
    };
    match check_launchd_plist_config_dir(plist_bytes, expected_cfg_dir.as_ref()) {
        LaunchdPlistConfigDirCheck::Matched => Ok(()),
        LaunchdPlistConfigDirCheck::LegacyUnpinned if allow_legacy_unpinned_xdg => {
            verify_launchd_legacy_inherited_config_dir(expected_cfg_dir.as_ref(), false)?;
            // Re-verify `cryohub.toml` bytes after blocking `launchctl getenv`
            // so concurrent config drift during the query is always caught (Round 54 P2-3).
            verify_restore_config_for_activation(Some(cfg_expect), allow_reactivation)
        }
        LaunchdPlistConfigDirCheck::LegacyUnpinned | LaunchdPlistConfigDirCheck::Mismatched => {
            anyhow::bail!(
                "launchd plist effective XDG_CONFIG_HOME no longer resolves to the inspected configuration directory '{}'",
                expected_cfg_dir.display()
            );
        }
    }
}

/// Annotate an ownership/tamper failure when an originally `Disabled = true`
/// override could not be safely restored so callers never lose visibility into
/// the unresolved disabled state (Round 31 P2-4).
fn annotate_refused_disabled_override(
    label: &str,
    orig_was_disabled: bool,
    base_err: anyhow::Error,
    reason: &anyhow::Error,
) -> anyhow::Error {
    if !orig_was_disabled {
        return base_err;
    }
    base_err.context(format!(
        "refused to restore Disabled=true override for {label} because ownership/integrity could not be confirmed ({reason:#})"
    ))
}

/// Guarded recovery of an originally `Disabled = true` launchd override on any
/// restore failure after pre-restore unload, reporting any failure to reapply
/// the override or re-verify ownership in the returned error (Round 29 P2-5,
/// Round 30 P2-6, Round 31 P2-4).
fn try_reapply_launchd_disabled_on_failure(
    label: &str,
    plist_path: &Path,
    trusted_id: Option<FileIdentity>,
    trusted_bytes: Option<&[u8]>,
    orig_was_disabled: bool,
    base_err: anyhow::Error,
) -> anyhow::Error {
    if !orig_was_disabled {
        return base_err;
    }
    let allow_absent = trusted_id.is_none();
    match verify_launchd_owned_and_local_id(
        label,
        plist_path,
        trusted_id,
        trusted_bytes,
        allow_absent,
        false,
        "reapply disabled override after restore failure",
    ) {
        Ok(prov) if !allow_absent || matches!(prov, LaunchdProvenance::Unloaded) => {
            match restore_launchctl_disabled_override(label, Some(true)) {
                Ok(()) => base_err,
                Err(de) => base_err.context(format!(
                    "also failed to restore Disabled=true override for {label}: {de:#}"
                )),
            }
        }
        Ok(_) => base_err.context(format!(
            "refused to restore Disabled=true override for {label} because launchd still tracks {label} without an expected local plist"
        )),
        Err(ve) if is_launchd_foreign_ownership(&ve) || is_launchd_local_tamper(&ve) => {
            annotate_refused_disabled_override(label, orig_was_disabled, base_err, &ve)
        }
        Err(ve) => base_err.context(format!(
            "could not re-verify ownership to restore Disabled=true override for {label}: {ve:#}"
        )),
    }
}

pub fn restore_snapshot_with_receipt(
    label_prefix: &str,
    dir: &Path,
    snap: Option<&ServiceSnapshot>,
    created_receipt: Option<&ServiceInstallReceipt>,
    force_public: bool,
    expected_open_config: Option<&OpenRestoreConfigExpectation<'_>>,
) -> Result<ServiceRestoreOutcome> {
    restore_snapshot_inner(
        label_prefix,
        dir,
        snap,
        created_receipt,
        force_public,
        expected_open_config,
        false,
        true,
    )
}

/// Restore a service snapshot for standalone `cryohub start` rollback:
/// enforces config verification / reactivation gating while permitting genuine
/// legacy `main`-format plists that omit `XDG_CONFIG_HOME` (Round 52 P2-1/P2-2).
pub fn restore_snapshot_for_standalone_start(
    label_prefix: &str,
    dir: &Path,
    snap: Option<&ServiceSnapshot>,
    created_receipt: Option<&ServiceInstallReceipt>,
    expected_config: Option<&OpenRestoreConfigExpectation<'_>>,
    allow_reactivation: bool,
) -> Result<ServiceRestoreOutcome> {
    restore_snapshot_inner(
        label_prefix,
        dir,
        snap,
        created_receipt,
        false,
        expected_config,
        true,
        allow_reactivation,
    )
}

#[allow(clippy::too_many_arguments)]
fn restore_snapshot_inner(
    label_prefix: &str,
    dir: &Path,
    snap: Option<&ServiceSnapshot>,
    created_receipt: Option<&ServiceInstallReceipt>,
    force_public: bool,
    expected_open_config: Option<&OpenRestoreConfigExpectation<'_>>,
    allow_legacy_unpinned_xdg: bool,
    allow_reactivation: bool,
) -> Result<ServiceRestoreOutcome> {
    let label = service_label(label_prefix, dir);
    let Some(snap) = snap else {
        // Rollback cleanup with no previous snapshot REQUIRES transaction
        // ownership evidence (`created_receipt`) whenever a local plist exists.
        let _ = uninstall_inner(label_prefix, dir, false, false, created_receipt, true, None)?;
        // Positively verify launchd no longer tracks the label (even when the
        // local plist was already absent so `uninstall_inner` returned `Ok(false)`).
        if launchctl_tracks_checked(&label, false)? {
            anyhow::bail!(
                "launchd still tracks {label} after rollback removal; cannot confirm no managed service is running"
            );
        }
        let observed = launchctl_disabled_override(&label, false)?;
        if observed.is_some() {
            anyhow::bail!(
                "domain Disabled override for {label} unexpectedly became {observed:?} after rollback"
            );
        }
        return Ok(ServiceRestoreOutcome::Removed);
    };

    let orig_was_disabled = snap.disabled_override == Some(true);

    // 1. Verify the local plist path is regular-or-absent AND matches the exact
    //    expected presence + identity + exact bytes from this transaction's
    //    `ServiceInstallReceipt` (if present for this path) or the captured
    //    original snapshot BEFORE any unload/overwrite/override change/quarantine.
    //    External deletion or in-place editing of an expected file MUST abort
    //    non-destructively instead of recreating or overwriting it (P2-1, P2-3,
    //    Round 32 P3-2: consistently report unresolved Disabled=true overrides).
    let expected_live: Option<(FileIdentity, &[u8])> = if let Some(r) = created_receipt {
        let matches_path = r
            .unit_path
            .as_deref()
            .is_some_and(|rp| same_service_path_location(rp, &snap.plist_path));
        if matches_path {
            match (r.file_id, r.file_bytes.as_deref()) {
                (Some(id), Some(bytes)) => Some((id, bytes)),
                _ => {
                    let err = anyhow::anyhow!(
                        "transaction receipt for LaunchAgent plist {} lacks verified file identity or contents; refusing to mutate or recreate",
                        snap.plist_path.display()
                    );
                    let base = if let Some(ref orig_bytes) = snap.plist_bytes {
                        preserve_snapshot_on_unverified_ownership(
                            &label,
                            &snap.plist_path,
                            orig_bytes,
                            "during pre-restore receipt check",
                            &err,
                        )
                    } else {
                        err
                    };
                    return Err(annotate_refused_disabled_override(
                        &label,
                        orig_was_disabled,
                        base,
                        &anyhow::anyhow!("unverified transaction receipt"),
                    ));
                }
            }
        } else {
            snap.plist_identity.zip(snap.plist_bytes.as_deref())
        }
    } else {
        snap.plist_identity.zip(snap.plist_bytes.as_deref())
    };
    let (mut trusted_id, mut trusted_live_bytes): (Option<FileIdentity>, Option<Vec<u8>>) =
        match read_regular_file_bounded_no_follow_with_id(&snap.plist_path, "LaunchAgent plist") {
            Ok(Some((cur_bytes, _, cur_id))) => {
                let matches = expected_live.is_some_and(|(exp_id, exp_bytes)| {
                    exp_id == cur_id && exp_bytes == cur_bytes.as_slice()
                });
                if !matches {
                    let err = anyhow::anyhow!(
                        "LaunchAgent plist {} was replaced, modified in place, or is not proven owned by this setup transaction",
                        snap.plist_path.display()
                    );
                    let base = if let Some(ref orig_bytes) = snap.plist_bytes {
                        preserve_snapshot_on_unverified_ownership(
                            &label,
                            &snap.plist_path,
                            orig_bytes,
                            "during pre-restore local file ownership check",
                            &err,
                        )
                    } else {
                        err
                    };
                    return Err(annotate_refused_disabled_override(
                        &label,
                        orig_was_disabled,
                        base,
                        &anyhow::anyhow!("local plist identity/contents mismatch"),
                    ));
                }
                (Some(cur_id), Some(cur_bytes))
            }
            Ok(None) => {
                if expected_live.is_some() {
                    let err = anyhow::anyhow!(
                        "LaunchAgent plist {} disappeared externally; refusing to recreate or mutate",
                        snap.plist_path.display()
                    );
                    let base = if let Some(ref orig_bytes) = snap.plist_bytes {
                        preserve_snapshot_on_unverified_ownership(
                            &label,
                            &snap.plist_path,
                            orig_bytes,
                            "during pre-restore presence check",
                            &err,
                        )
                    } else {
                        err
                    };
                    return Err(annotate_refused_disabled_override(
                        &label,
                        orig_was_disabled,
                        base,
                        &anyhow::anyhow!("local plist disappeared externally"),
                    ));
                }
                (None, None)
            }
            Err(e) => {
                let reason_msg = format!("{e:#}");
                let base = if let Some(ref orig_bytes) = snap.plist_bytes {
                    preserve_snapshot_on_unverified_ownership(
                        &label,
                        &snap.plist_path,
                        orig_bytes,
                        "during pre-restore local file inspection",
                        &e,
                    )
                } else {
                    e
                };
                return Err(annotate_refused_disabled_override(
                    &label,
                    orig_was_disabled,
                    base,
                    &anyhow::anyhow!("{reason_msg}"),
                ));
            }
        };

    // 2. Separate ownership loss from authentication failures BEFORE unloading
    //    or entering quarantine so a foreign job taking over the label is NEVER mutated.
    let provenance = match check_launchd_plist_provenance(&label, &snap.plist_path, false) {
        Ok(p) => p,
        Err(e) => {
            let reason_msg = format!("{e:#}");
            let base = if let Some(ref orig_bytes) = snap.plist_bytes {
                preserve_snapshot_on_unverified_ownership(
                    &label,
                    &snap.plist_path,
                    orig_bytes,
                    "during pre-restore ownership check",
                    &e,
                )
            } else {
                e.context(format!(
                    "could not verify launchd ownership of {label} during rollback; refusing to mutate unverified job"
                ))
            };
            return Err(annotate_refused_disabled_override(
                &label,
                orig_was_disabled,
                base,
                &anyhow::anyhow!("{reason_msg}"),
            ));
        }
    };
    if let LaunchdProvenance::Foreign(foreign_desc) = provenance {
        let base = if let Some(ref orig_bytes) = snap.plist_bytes {
            preserve_snapshot_on_foreign_ownership(
                &label,
                &snap.plist_path,
                orig_bytes,
                &foreign_desc,
            )
        } else {
            anyhow::anyhow!(
                "Refusing to unload or overwrite launchd job {label} during rollback because launchd now tracks external plist '{foreign_desc}'"
            )
        };
        return Err(annotate_refused_disabled_override(
            &label,
            orig_was_disabled,
            base,
            &anyhow::anyhow!("launchd tracks external plist '{foreign_desc}'"),
        ));
    }

    // Re-verify local plist identity AND exact bytes AFTER the blocking launchctl
    // provenance query so a replacement or in-place edit arriving during
    // `launchctl list`/`print` aborts non-destructively instead of entering
    // unload or quarantine.
    if let Err(e) = verify_launchd_local_plist_id_and_bytes(
        &snap.plist_path,
        trusted_id,
        trusted_live_bytes.as_deref(),
        trusted_id.is_none(),
        "pre-restore ownership check",
    ) {
        let reason_msg = format!("{e:#}");
        let base = if let Some(ref orig_bytes) = snap.plist_bytes {
            preserve_snapshot_on_unverified_ownership(
                &label,
                &snap.plist_path,
                orig_bytes,
                "after pre-restore ownership check",
                &e,
            )
        } else {
            e
        };
        return Err(annotate_refused_disabled_override(
            &label,
            orig_was_disabled,
            base,
            &anyhow::anyhow!("{reason_msg}"),
        ));
    }

    if matches!(provenance, LaunchdProvenance::Owned) {
        if let Err(e) = launchctl_unload_and_verify(
            &label,
            &snap.plist_path,
            trusted_id,
            trusted_live_bytes.as_deref(),
            false,
            false,
        ) {
            if force_public {
                if let Some(ref orig_plist_bytes) = snap.plist_bytes {
                    return Err(quarantine_unprovable_launchd_plist(
                        &label,
                        &snap.plist_path,
                        orig_plist_bytes,
                        trusted_id,
                        trusted_live_bytes.as_deref(),
                        &format!("pre-restore launchctl unload failed: {e}"),
                    ));
                }
            }
            let base = if let Some(ref orig_plist_bytes) = snap.plist_bytes {
                preserve_launchd_snapshot_if_missing_on_disk(&snap.plist_path, orig_plist_bytes, e)
            } else {
                e
            };
            return Err(try_reapply_launchd_disabled_on_failure(
                &label,
                &snap.plist_path,
                trusted_id,
                trusted_live_bytes.as_deref(),
                orig_was_disabled,
                base,
            ));
        }
    }

    let Some(ref orig_plist_bytes) = snap.plist_bytes else {
        let mut post_removal_errs: Vec<anyhow::Error> = Vec::new();
        if let Some(expected_id) = trusted_id {
            let expected_bytes = match trusted_live_bytes.as_deref() {
                Some(b) => b,
                None => {
                    return Err(try_reapply_launchd_disabled_on_failure(
                        &label,
                        &snap.plist_path,
                        trusted_id,
                        trusted_live_bytes.as_deref(),
                        orig_was_disabled,
                        anyhow::anyhow!(
                            "refusing to remove LaunchAgent plist {} without verified expected contents",
                            snap.plist_path.display()
                        ),
                    ));
                }
            };
            if let Err(e) = remove_regular_file_if_owned(
                &snap.plist_path,
                "LaunchAgent plist",
                expected_id,
                expected_bytes,
            ) {
                if is_post_removal_finalization_error(&e) {
                    // The newly created plist WAS removed cleanly before
                    // post-removal finalization failed: continue the guarded
                    // absence/unloaded verification and override restoration
                    // below, then combine the preserved error on exit
                    // (Round 37 P3-1, Round 38 P2-3, Round 39 P3-1).
                    post_removal_errs.push(e);
                } else {
                    return Err(try_reapply_launchd_disabled_on_failure(
                        &label,
                        &snap.plist_path,
                        trusted_id,
                        trusted_live_bytes.as_deref(),
                        orig_was_disabled,
                        e,
                    ));
                }
            }
        }
        let no_plist_restore_res: Result<ServiceRestoreOutcome> = (|| {
            // Re-verify BOTH that no unexpected local plist appeared AND launchd
            // reports Unloaded immediately before mutating the domain disabled override.
            let prov = match verify_launchd_owned_and_local_id(
                &label,
                &snap.plist_path,
                None,
                None,
                true,
                false,
                "restore disabled override",
            ) {
                Ok(p) => p,
                Err(e) => {
                    return Err(try_reapply_launchd_disabled_on_failure(
                        &label,
                        &snap.plist_path,
                        None,
                        None,
                        orig_was_disabled,
                        e,
                    ));
                }
            };
            if !matches!(prov, LaunchdProvenance::Unloaded) {
                return Err(try_reapply_launchd_disabled_on_failure(
                &label,
                &snap.plist_path,
                None,
                None,
                orig_was_disabled,
                anyhow::anyhow!(
                    "refusing to restore disabled override for {label} because launchd unexpectedly tracks the service"
                ),
            ));
            }
            if !force_public
                && snap.disabled_override == Some(false)
                && (expected_open_config.is_some() || !allow_reactivation)
            {
                verify_restore_config_for_activation(expected_open_config, allow_reactivation)?;
            }
            if let Err(e) = restore_launchctl_disabled_override(&label, snap.disabled_override) {
                return Err(try_reapply_launchd_disabled_on_failure(
                    &label,
                    &snap.plist_path,
                    None,
                    None,
                    orig_was_disabled,
                    e,
                ));
            }
            match launchctl_tracks_checked(&label, false) {
                Ok(true) => {
                    return Err(try_reapply_launchd_disabled_on_failure(
                    &label,
                    &snap.plist_path,
                    None,
                    None,
                    orig_was_disabled,
                    anyhow::anyhow!(
                        "restored launchd service {label} remained loaded when no plist existed before"
                    ),
                ));
                }
                Ok(false) => {}
                Err(e) => {
                    return Err(try_reapply_launchd_disabled_on_failure(
                        &label,
                        &snap.plist_path,
                        None,
                        None,
                        orig_was_disabled,
                        e,
                    ));
                }
            }
            // Re-verify that no unexpected plist appeared during `launchctl enable`
            // AND re-verify open-mode config before accepting RestoredInactive (P2-6).
            if let Err(e) = verify_launchd_local_plist_id_and_bytes(
                &snap.plist_path,
                None,
                None,
                true,
                "confirm absent plist after restoring disabled override",
            ) {
                return Err(try_reapply_launchd_disabled_on_failure(
                    &label,
                    &snap.plist_path,
                    None,
                    None,
                    orig_was_disabled,
                    e,
                ));
            }
            if !force_public
                && snap.disabled_override != Some(true)
                && (expected_open_config.is_some() || !allow_reactivation)
            {
                verify_restore_config_for_activation(expected_open_config, allow_reactivation)?;
            }
            Ok(ServiceRestoreOutcome::RestoredInactive)
        })();
        return finalize_restore_result(no_plist_restore_res, post_removal_errs);
    };

    if let Some(parent) = snap.plist_path.parent() {
        if let Err(e) = std::fs::create_dir_all(parent) {
            if force_public {
                return Err(quarantine_unprovable_launchd_plist(
                    &label,
                    &snap.plist_path,
                    orig_plist_bytes,
                    trusted_id,
                    trusted_live_bytes.as_deref(),
                    &format!("failed to create LaunchAgents dir: {e}"),
                ));
            }
            let base = preserve_launchd_snapshot_if_missing_on_disk(
                &snap.plist_path,
                orig_plist_bytes,
                e.into(),
            );
            return Err(try_reapply_launchd_disabled_on_failure(
                &label,
                &snap.plist_path,
                trusted_id,
                trusted_live_bytes.as_deref(),
                orig_was_disabled,
                base,
            ));
        }
    }

    let bytes = if force_public {
        if let Err(e) = verify_launchd_plist_label_matches(
            &snap.plist_path,
            orig_plist_bytes,
            &label,
            "restore LaunchAgent plist",
        ) {
            return Err(quarantine_unprovable_launchd_plist(
                &label,
                &snap.plist_path,
                orig_plist_bytes,
                trusted_id,
                trusted_live_bytes.as_deref(),
                &e.to_string(),
            ));
        }
        let expected_exe = std::env::current_exe().ok();
        let patched = expected_exe
            .as_deref()
            .and_then(|exe| patch_launchd_plist_force_public(orig_plist_bytes, exe));
        match patched {
            Some(p) => p,
            None => {
                return Err(quarantine_unprovable_launchd_plist(
                    &label,
                    &snap.plist_path,
                    orig_plist_bytes,
                    trusted_id,
                    trusted_live_bytes.as_deref(),
                    "plist executable or ProgramArguments could not be proven",
                ));
            }
        }
    } else {
        orig_plist_bytes.clone()
    };

    // Re-verify local plist identity AND exact live bytes immediately before AND
    // inside atomic publication so an external replacement or in-place edit
    // aborts recovery without entering quarantine (P2-3).
    let expected_dest = match (trusted_id, trusted_live_bytes.as_deref()) {
        (Some(id), Some(live_bytes)) => ExpectedDestIdentity::MustMatch(id, live_bytes),
        (None, None) => ExpectedDestIdentity::MustBeAbsent,
        _ => {
            let err = anyhow::anyhow!(
                "refusing to overwrite LaunchAgent plist {} without verified live identity and contents",
                snap.plist_path.display()
            );
            let base = preserve_snapshot_on_unverified_ownership(
                &label,
                &snap.plist_path,
                orig_plist_bytes,
                "before writing restored plist",
                &err,
            );
            return Err(try_reapply_launchd_disabled_on_failure(
                &label,
                &snap.plist_path,
                trusted_id,
                trusted_live_bytes.as_deref(),
                orig_was_disabled,
                base,
            ));
        }
    };
    let mut post_write_finalization_errs: Vec<anyhow::Error> = Vec::new();
    let restored_id = match write_file_atomic_checked_no_follow_with_mode(
        &snap.plist_path,
        &bytes,
        snap.plist_mode,
        expected_dest,
    ) {
        Ok(id) => id,
        Err(e) if is_dest_identity_mismatch(&e) || partial_publish_mismatch(&e).is_some() => {
            if let Some(pm) = partial_publish_mismatch(&e) {
                if pm.published_cleanly_before_finalization_failure
                    && pm.staged_still_at_dest.is_some()
                {
                    // Restored plist was published cleanly with verified
                    // identity and only post-publication cleanup/sync failed:
                    // clean up any leftover staging link, preserve the
                    // finalization error, and continue the guarded override
                    // and load/verification sequence (Round 38 P2-3).
                    let staged_id = pm.staged_still_at_dest;
                    let leftover_staging = pm.leftover_staging_path.clone();
                    post_write_finalization_errs.push(e);
                    if let (Some(ref staging_path), Some(sid)) = (leftover_staging, staged_id) {
                        if let Err(se) = remove_regular_file_if_owned(
                            staging_path,
                            "LaunchAgent plist staging file",
                            sid,
                            &bytes,
                        ) {
                            post_write_finalization_errs.push(se.context(format!(
                                "also failed to remove plist staging file {}",
                                staging_path.display()
                            )));
                        }
                    }
                    staged_id
                } else {
                    let base = preserve_snapshot_on_unverified_ownership(
                        &label,
                        &snap.plist_path,
                        orig_plist_bytes,
                        "before writing restored plist",
                        &e,
                    );
                    // When persistence proves our restored staged plist remained at the
                    // destination with its verified identity, recover the original
                    // Disabled=true override using that verified identity; otherwise
                    // re-check against the previously trusted identity so any refusal
                    // is reported explicitly (Round 31 P2-4).
                    let (rec_id, rec_bytes): (Option<FileIdentity>, Option<&[u8]>) =
                        if let Some(staged_id) = pm.staged_still_at_dest {
                            (Some(staged_id), Some(bytes.as_slice()))
                        } else {
                            (trusted_id, trusted_live_bytes.as_deref())
                        };
                    return Err(try_reapply_launchd_disabled_on_failure(
                        &label,
                        &snap.plist_path,
                        rec_id,
                        rec_bytes,
                        orig_was_disabled,
                        base,
                    ));
                }
            } else {
                let base = preserve_snapshot_on_unverified_ownership(
                    &label,
                    &snap.plist_path,
                    orig_plist_bytes,
                    "before writing restored plist",
                    &e,
                );
                return Err(try_reapply_launchd_disabled_on_failure(
                    &label,
                    &snap.plist_path,
                    trusted_id,
                    trusted_live_bytes.as_deref(),
                    orig_was_disabled,
                    base,
                ));
            }
        }
        Err(e) => {
            if force_public {
                return Err(quarantine_unprovable_launchd_plist(
                    &label,
                    &snap.plist_path,
                    orig_plist_bytes,
                    trusted_id,
                    trusted_live_bytes.as_deref(),
                    &format!("failed to write restored plist: {e}"),
                ));
            }
            let base =
                preserve_launchd_snapshot_if_missing_on_disk(&snap.plist_path, orig_plist_bytes, e);
            return Err(try_reapply_launchd_disabled_on_failure(
                &label,
                &snap.plist_path,
                trusted_id,
                trusted_live_bytes.as_deref(),
                orig_was_disabled,
                base,
            ));
        }
    };
    trusted_id = restored_id;
    trusted_live_bytes = Some(bytes.clone());

    let restore_res: Result<ServiceRestoreOutcome> = (|| {
        // Never reload a previously loaded-but-stopped plist that declares
        // `RunAtLoad=true` or `KeepAlive=true` (such as a completed chamber
        // plist), because `launchctl load` would automatically reactivate the
        // stopped process. Leave it unloaded and report the degraded outcome
        // explicitly (Round 57 P2-10).
        let preserve_stopped_auto_start = snap.was_loaded
            && !snap.was_active
            && launchd_plist_auto_starts_on_load(&bytes).unwrap_or(true);
        let should_load = (snap.was_loaded || snap.was_active) && !preserve_stopped_auto_start;
        let defer_disable_until_loaded = should_load && snap.disabled_override == Some(true);

        let reapply_disabled_on_err = |base_err: anyhow::Error| -> anyhow::Error {
            try_reapply_launchd_disabled_on_failure(
                &label,
                &snap.plist_path,
                trusted_id,
                Some(&bytes),
                orig_was_disabled,
                base_err,
            )
        };
        let check_open_config_or_quarantine =
            |context_err: Option<&anyhow::Error>| -> Option<anyhow::Error> {
                if force_public {
                    return None;
                }
                if expected_open_config.is_none() && allow_reactivation {
                    return None;
                }
                match verify_launchd_open_restore_config(
                    &bytes,
                    expected_open_config,
                    allow_legacy_unpinned_xdg,
                    allow_reactivation,
                ) {
                    Ok(()) => None,
                    Err(ce) => {
                        let reason = match context_err {
                            Some(orig) => format!("{ce} (while handling: {orig:#})"),
                            None => ce.to_string(),
                        };
                        Some(quarantine_unprovable_launchd_plist(
                            &label,
                            &snap.plist_path,
                            orig_plist_bytes,
                            trusted_id,
                            trusted_live_bytes.as_deref(),
                            &reason,
                        ))
                    }
                }
            };
        // Check open-mode config drift quarantine BEFORE writing a separate
        // `preserve_snapshot_on_unverified_ownership` backup so transient
        // inspection errors with open-config drift write exactly one backup.
        let handle_verify_err = |phase: &str, e: anyhow::Error| -> anyhow::Error {
            if !is_launchd_foreign_ownership(&e) && !is_launchd_local_tamper(&e) {
                if let Some(qerr) = check_open_config_or_quarantine(Some(&e)) {
                    return qerr;
                }
            }
            let base = preserve_snapshot_on_unverified_ownership(
                &label,
                &snap.plist_path,
                orig_plist_bytes,
                phase,
                &e,
            );
            if !is_launchd_foreign_ownership(&e) && !is_launchd_local_tamper(&e) {
                return reapply_disabled_on_err(base);
            }
            annotate_refused_disabled_override(&label, orig_was_disabled, base, &e)
        };

        // Query `print-disabled` BEFORE the final provenance + exact-byte check so
        // a foreign takeover during `print-disabled` can never receive
        // `launchctl enable` (Round 24 P2-2).
        let need_temp_enable = if defer_disable_until_loaded {
            match launchctl_disabled_override(&label, false) {
                Ok(ov) => ov == Some(true),
                Err(e) => {
                    if let Some(qerr) = check_open_config_or_quarantine(Some(&e)) {
                        return Err(qerr);
                    }
                    return Err(reapply_disabled_on_err(e));
                }
            }
        } else {
            false
        };

        // Re-verify launchd provenance (must still be Unloaded after pre-restore
        // unload), local plist identity AND exact expected bytes immediately before
        // changing the disabled override (Round 29 P2-4).
        let pre_override_prov = match verify_launchd_owned_and_local_id(
            &label,
            &snap.plist_path,
            trusted_id,
            Some(&bytes),
            false,
            false,
            "restore disabled override",
        ) {
            Ok(prov) => prov,
            Err(e) => return Err(handle_verify_err("before restoring disabled override", e)),
        };
        if !matches!(pre_override_prov, LaunchdProvenance::Unloaded) {
            let err = anyhow::anyhow!(
            "launchd unexpectedly reloaded {label} from '{}' before restoring disabled override; \
             refusing to proceed without replacing the active job cleanly",
            snap.plist_path.display()
        );
            if let Some(qerr) = check_open_config_or_quarantine(Some(&err)) {
                return Err(qerr);
            }
            return Err(reapply_disabled_on_err(err));
        }
        if !force_public
            && (should_load || snap.disabled_override != Some(true))
            && (expected_open_config.is_some() || !allow_reactivation)
        {
            if let Err(e) = verify_launchd_open_restore_config(
                &bytes,
                expected_open_config,
                allow_legacy_unpinned_xdg,
                allow_reactivation,
            ) {
                return Err(quarantine_unprovable_launchd_plist(
                    &label,
                    &snap.plist_path,
                    orig_plist_bytes,
                    trusted_id,
                    trusted_live_bytes.as_deref(),
                    &e.to_string(),
                ));
            }
        }
        if defer_disable_until_loaded {
            // Real macOS `launchctl load` refuses to load a disabled job until
            // enabled; temporarily enable so the originally loaded job can be
            // restored first, then reapply `Disabled = true` afterward (Round 23 P2-6).
            if need_temp_enable {
                if let Err(e) = restore_launchctl_disabled_override(&label, Some(false)) {
                    if let Some(qerr) = check_open_config_or_quarantine(Some(&e)) {
                        return Err(qerr);
                    }
                    return Err(reapply_disabled_on_err(e));
                }
            }
        } else if let Err(e) = restore_launchctl_disabled_override(&label, snap.disabled_override) {
            // If `launchctl enable` mutated the override before a subsequent
            // `print-disabled` confirmation failed while `cryohub.toml` drifted in
            // open mode, quarantine the restored plist instead of leaving it
            // enabled with unverified config (Round 27 P2-5).
            if let Some(qerr) = check_open_config_or_quarantine(Some(&e)) {
                return Err(qerr);
            }
            return Err(reapply_disabled_on_err(e));
        }

        if should_load {
            let expected_restored_job = match extract_launchd_plist_expected_job(&bytes) {
                Ok(spec) => spec,
                Err(e) => {
                    if force_public || expected_open_config.is_some() {
                        return Err(quarantine_unprovable_launchd_plist(
                            &label,
                            &snap.plist_path,
                            orig_plist_bytes,
                            trusted_id,
                            trusted_live_bytes.as_deref(),
                            &format!("cannot parse restored plist expected job definition: {e}"),
                        ));
                    }
                    let base = preserve_snapshot_on_unverified_ownership(
                        &label,
                        &snap.plist_path,
                        orig_plist_bytes,
                        "before launchctl load (unparseable plist job spec)",
                        &e,
                    );
                    return Err(reapply_disabled_on_err(base));
                }
            };
            let verify_restored_cached_job_info = |phase: &str,
                                                   print_info: Option<&LaunchctlPrintInfo>|
             -> Result<()> {
                let info = print_info
                    .ok_or_else(|| anyhow::anyhow!("missing launchctl print metadata {phase}"))?;
                verify_launchd_loaded_job_matches_expected(
                    &label,
                    &snap.plist_path,
                    info,
                    &expected_restored_job.0,
                    &expected_restored_job.1,
                )
                .with_context(|| format!("cached job verification {phase}"))
            };
            if let Err(e) = verify_launchd_plist_label_matches(
                &snap.plist_path,
                &bytes,
                &label,
                "launchctl load",
            ) {
                let base = preserve_snapshot_on_unverified_ownership(
                    &label,
                    &snap.plist_path,
                    orig_plist_bytes,
                    "before launchctl load (plist Label mismatch)",
                    &e,
                );
                return Err(reapply_disabled_on_err(base));
            }
            // Re-verify launchd provenance (strictly requiring `Unloaded` so a
            // concurrently reloaded same-path job cannot make legacy `launchctl
            // load` exit 0 while keeping stale cached ProgramArguments!), local
            // plist identity + exact expected bytes, AND exact `cryohub.toml` bytes
            // + effective `XDG_CONFIG_HOME` immediately before calling `launchctl
            // load` (Round 29 P2-4, Round 31 P1-2).
            let pre_load_prov = match verify_launchd_owned_and_local_id(
                &label,
                &snap.plist_path,
                trusted_id,
                Some(&bytes),
                false,
                false,
                "launchctl load",
            ) {
                Ok(prov) => prov,
                Err(e) => return Err(handle_verify_err("before launchctl load", e)),
            };
            if !matches!(pre_load_prov, LaunchdProvenance::Unloaded) {
                let err = anyhow::anyhow!(
                    "launchd unexpectedly reloaded {label} from '{}' before restoration load; \
                 refusing legacy `launchctl load` that could leave stale cached arguments active",
                    snap.plist_path.display()
                );
                if let Some(qerr) = check_open_config_or_quarantine(Some(&err)) {
                    return Err(qerr);
                }
                return Err(reapply_disabled_on_err(err));
            }
            // Validate effective XDG environment (`XDG_CONFIG_HOME`,
            // `XDG_STATE_HOME`, `XDG_DATA_HOME` explicit + launchd-inherited
            // independently) on BOTH open-mode AND forced-public restoration
            // BEFORE `launchctl load` (Round 68 P2-23).
            if let Err(e) = validate_launchd_effective_xdg_env(&bytes, true, false) {
                return Err(quarantine_unprovable_launchd_plist(
                    &label,
                    &snap.plist_path,
                    orig_plist_bytes,
                    trusted_id,
                    trusted_live_bytes.as_deref(),
                    &format!("{e:#}"),
                ));
            }
            if !force_public && (expected_open_config.is_some() || !allow_reactivation) {
                if let Err(e) = verify_launchd_open_restore_config(
                    &bytes,
                    expected_open_config,
                    allow_legacy_unpinned_xdg,
                    allow_reactivation,
                ) {
                    return Err(quarantine_unprovable_launchd_plist(
                        &label,
                        &snap.plist_path,
                        orig_plist_bytes,
                        trusted_id,
                        trusted_live_bytes.as_deref(),
                        &format!("{e:#}"),
                    ));
                }
            }
            // Final FD-verified identity + exact-byte check immediately before load
            // so an in-place modification during open-config check cannot be loaded.
            // On transient I/O errors after temporary enablement, still apply
            // open-config quarantine / Disabled=true recovery (Round 31 P2-4).
            if let Err(e) = verify_launchd_local_plist_id_and_bytes(
                &snap.plist_path,
                trusted_id,
                Some(&bytes),
                false,
                "launchctl load",
            ) {
                return Err(handle_verify_err("immediately before launchctl load", e));
            }
            if let Err(e) = launchctl_load_plist(&snap.plist_path, false, false) {
                if let Some(qerr) = check_open_config_or_quarantine(Some(&e)) {
                    return Err(qerr);
                }
                return Err(reapply_disabled_on_err(e));
            }
            // Verify loaded ownership, cached job definition, and exact plist
            // identity + bytes from the SAME `launchctl print` inspection after load.
            let (post_load_prov, _, post_load_info) =
                match verify_launchd_owned_and_local_id_with_info(
                    &label,
                    &snap.plist_path,
                    trusted_id,
                    Some(&bytes),
                    false,
                    false,
                    "verify restored launchctl load",
                ) {
                    Ok(p) => p,
                    Err(e) => {
                        return Err(handle_verify_err("after launchctl load during restore", e))
                    }
                };
            if !matches!(post_load_prov, LaunchdProvenance::Owned) {
                let err = anyhow::anyhow!(
                "launchctl load succeeded during restore of {label}, but launchd is not tracking the service from '{}'",
                snap.plist_path.display()
            );
                if let Some(qerr) = check_open_config_or_quarantine(Some(&err)) {
                    return Err(qerr);
                }
                return Err(reapply_disabled_on_err(err));
            }
            if let Err(e) = verify_restored_cached_job_info(
                "after launchctl load during restore",
                post_load_info.as_ref(),
            ) {
                if force_public || expected_open_config.is_some() {
                    return Err(quarantine_unprovable_launchd_plist(
                        &label,
                        &snap.plist_path,
                        orig_plist_bytes,
                        trusted_id,
                        trusted_live_bytes.as_deref(),
                        &format!("{e:#}"),
                    ));
                }
                return Err(reapply_disabled_on_err(e));
            }
            if defer_disable_until_loaded {
                // Reapply and confirm `Disabled = true` while the restored job is
                // loaded, re-verifying ownership + exact bytes immediately before.
                if let Err(e) = verify_launchd_owned_and_local_id(
                    &label,
                    &snap.plist_path,
                    trusted_id,
                    Some(&bytes),
                    false,
                    false,
                    "reapply disabled override after load",
                ) {
                    return Err(handle_verify_err(
                        "before reapplying disabled override after load",
                        e,
                    ));
                }
                if let Err(e) = restore_launchctl_disabled_override(&label, Some(true)) {
                    if let Some(qerr) = check_open_config_or_quarantine(Some(&e)) {
                        return Err(qerr);
                    }
                    return Err(reapply_disabled_on_err(e));
                }
            }
            // Distinguish an absent job from a loaded job without a PID, then run
            // the final ownership + exact-byte check AFTER the PID query so a job
            // disappearing during PID inspection can never report `RestoredLoaded`
            // (Round 25 P2-6).
            let live_pid = match launchd_job_liveness_checked(&label, false) {
                Ok(LaunchdJobLiveness::Loaded { pid }) => pid,
                Ok(LaunchdJobLiveness::Absent) => {
                    let err = anyhow::anyhow!(
                    "restored launchd service {label} disappeared during final liveness verification"
                );
                    if let Some(qerr) = check_open_config_or_quarantine(Some(&err)) {
                        return Err(qerr);
                    }
                    return Err(reapply_disabled_on_err(err));
                }
                Err(e) => {
                    if let Some(qerr) = check_open_config_or_quarantine(Some(&e)) {
                        return Err(qerr);
                    }
                    return Err(reapply_disabled_on_err(e));
                }
            };
            // An originally active job without `RunAtLoad` or `KeepAlive` can load
            // without starting a process. Re-verify launchd ownership + latest
            // liveness: if launchd has already started the job, skip kickstart so
            // we never interrupt a newly started daemon; otherwise re-verify
            // open-mode config and local plist identity + exact bytes immediately
            // before issuing a non-killing `launchctl kickstart` (Round 39 P2-1,
            // Round 40 P2-1, Round 41 P2-3).
            if snap.was_active && live_pid.is_none() {
                let (pre_kickstart_prov, pre_kickstart_pid, pre_kickstart_info) =
                    match verify_launchd_owned_and_local_id_with_info(
                        &label,
                        &snap.plist_path,
                        trusted_id,
                        Some(&bytes),
                        false,
                        false,
                        "kickstart restored launchd service",
                    ) {
                        Ok(p) => p,
                        Err(e) => {
                            return Err(handle_verify_err(
                                "before kickstarting restored launchd service",
                                e,
                            ))
                        }
                    };
                if !matches!(pre_kickstart_prov, LaunchdProvenance::Owned) {
                    let err = anyhow::anyhow!(
                        "restored launchd service {label} is not loaded from '{}' before kickstart",
                        snap.plist_path.display()
                    );
                    if let Some(qerr) = check_open_config_or_quarantine(Some(&err)) {
                        return Err(qerr);
                    }
                    return Err(reapply_disabled_on_err(err));
                }
                if pre_kickstart_pid.is_none() {
                    if let Err(e) = verify_restored_cached_job_info(
                        "before recovery kickstart during restore",
                        pre_kickstart_info.as_ref(),
                    ) {
                        if force_public || expected_open_config.is_some() {
                            return Err(quarantine_unprovable_launchd_plist(
                                &label,
                                &snap.plist_path,
                                orig_plist_bytes,
                                trusted_id,
                                trusted_live_bytes.as_deref(),
                                &format!("{e:#}"),
                            ));
                        }
                        return Err(reapply_disabled_on_err(e));
                    }
                    // Verify config bytes & effective root AFTER blocking
                    // `launchctl print` immediately before `kickstart` (Round 54 P2-3).
                    if let Some(qerr) = check_open_config_or_quarantine(None) {
                        return Err(qerr);
                    }
                    if let Err(e) = verify_launchd_local_plist_id_and_bytes(
                        &snap.plist_path,
                        trusted_id,
                        Some(&bytes),
                        false,
                        "kickstart restored launchd service",
                    ) {
                        return Err(handle_verify_err(
                            "immediately before kickstarting restored launchd service",
                            e,
                        ));
                    }
                    if let Err(e) = launchctl_kickstart(&label, false, false) {
                        if let Some(qerr) = check_open_config_or_quarantine(Some(&e)) {
                            return Err(qerr);
                        }
                        return Err(reapply_disabled_on_err(e));
                    }
                    let post_kickstart_pid = match launchd_job_liveness_checked(&label, false) {
                        Ok(LaunchdJobLiveness::Loaded { pid }) => pid,
                        Ok(LaunchdJobLiveness::Absent) => {
                            let err = anyhow::anyhow!(
                            "restored launchd service {label} disappeared after launchctl kickstart"
                        );
                            if let Some(qerr) = check_open_config_or_quarantine(Some(&err)) {
                                return Err(qerr);
                            }
                            return Err(reapply_disabled_on_err(err));
                        }
                        Err(e) => {
                            if let Some(qerr) = check_open_config_or_quarantine(Some(&e)) {
                                return Err(qerr);
                            }
                            return Err(reapply_disabled_on_err(e));
                        }
                    };
                    if post_kickstart_pid.is_none() {
                        let err = anyhow::anyhow!(
                        "restored launchd service {label} remained loaded without a running PID after launchctl kickstart"
                    );
                        if let Some(qerr) = check_open_config_or_quarantine(Some(&err)) {
                            return Err(qerr);
                        }
                        return Err(reapply_disabled_on_err(err));
                    }
                }
            }
            // Obtain final ownership, reconciled liveness, AND cached job
            // definition from the SAME `launchctl print` inspection so a late
            // process exit cannot slip past final liveness verification
            // (Round 41 P2-2, Round 54 P2-1), then re-check config bytes and
            // local plist bytes right before accepting (Round 54 P2-3).
            let (final_prov, final_pid, final_info) =
                match verify_launchd_owned_and_local_id_with_info(
                    &label,
                    &snap.plist_path,
                    trusted_id,
                    Some(&bytes),
                    false,
                    false,
                    "confirm final restored launchd ownership",
                ) {
                    Ok(p) => p,
                    Err(e) => {
                        return Err(handle_verify_err("after final liveness verification", e))
                    }
                };
            if !matches!(final_prov, LaunchdProvenance::Owned) {
                let err = anyhow::anyhow!(
                "restored launchd service {label} did not remain loaded after final liveness verification"
            );
                if let Some(qerr) = check_open_config_or_quarantine(Some(&err)) {
                    return Err(qerr);
                }
                return Err(reapply_disabled_on_err(err));
            }
            if snap.was_active && final_pid.is_none() {
                let err = anyhow::anyhow!(
                    "restored launchd service {label} exited before final ownership verification completed (loaded without a running PID)"
                );
                if let Some(qerr) = check_open_config_or_quarantine(Some(&err)) {
                    return Err(qerr);
                }
                return Err(reapply_disabled_on_err(err));
            }
            if let Err(e) = verify_restored_cached_job_info(
                "before accepting restored launchd service",
                final_info.as_ref(),
            ) {
                if force_public || expected_open_config.is_some() {
                    return Err(quarantine_unprovable_launchd_plist(
                        &label,
                        &snap.plist_path,
                        orig_plist_bytes,
                        trusted_id,
                        trusted_live_bytes.as_deref(),
                        &format!("{e:#}"),
                    ));
                }
                return Err(reapply_disabled_on_err(e));
            }
            // Revalidate exact open-mode `cryohub.toml` bytes AND effective
            // `XDG_CONFIG_HOME` resolution AFTER final launchd ownership +
            // liveness + cached-job verification so a concurrent config edit or
            // symlink repointing during `launchctl load` or `launchctl print`
            // cannot leave an uninspected open-mode daemon running (Round 26
            // P1-1, Round 31 P1-2, Round 54 P2-3).
            if let Some(qerr) = check_open_config_or_quarantine(None) {
                return Err(qerr);
            }
            if let Err(e) = verify_launchd_local_plist_id_and_bytes(
                &snap.plist_path,
                trusted_id,
                Some(&bytes),
                false,
                "accept restored launchd service",
            ) {
                let base = preserve_snapshot_on_unverified_ownership(
                    &label,
                    &snap.plist_path,
                    orig_plist_bytes,
                    "after final open-mode config verification",
                    &e,
                );
                if !is_launchd_local_tamper(&e) {
                    return Err(reapply_disabled_on_err(base));
                }
                return Err(annotate_refused_disabled_override(
                    &label,
                    orig_was_disabled,
                    base,
                    &e,
                ));
            }
            if snap.was_active && final_pid.is_some() {
                Ok(ServiceRestoreOutcome::RestoredActive)
            } else if !snap.was_active && final_pid.is_some() {
                let err = anyhow::anyhow!(
                    "reloading previously inactive launchd service {label} unexpectedly started PID {:?}; \
                     refusing to report inactive loaded restoration",
                    final_pid
                );
                if let Some(qerr) = check_open_config_or_quarantine(Some(&err)) {
                    return Err(qerr);
                }
                Err(reapply_disabled_on_err(err))
            } else {
                Ok(ServiceRestoreOutcome::RestoredLoaded)
            }
        } else {
            match launchctl_tracks_checked(&label, false) {
                Ok(true) => {
                    let err = anyhow::anyhow!(
                    "restored launchd service {label} remained loaded when the original snapshot was unloaded"
                );
                    if let Some(qerr) = check_open_config_or_quarantine(Some(&err)) {
                        return Err(qerr);
                    }
                    return Err(reapply_disabled_on_err(err));
                }
                Ok(false) => {}
                Err(e) => {
                    if let Err(fe) = verify_launchd_local_plist_id_and_bytes(
                        &snap.plist_path,
                        trusted_id,
                        Some(&bytes),
                        false,
                        "verify unloaded launchd restore",
                    ) {
                        return Err(handle_verify_err(
                            &format!("after launchctl tracking inspection failed ({e:#})"),
                            fe,
                        ));
                    }
                    if let Some(qerr) = check_open_config_or_quarantine(Some(&e)) {
                        return Err(qerr);
                    }
                    return Err(reapply_disabled_on_err(e));
                }
            }
            if let Err(e) = verify_launchd_local_plist_id_and_bytes(
                &snap.plist_path,
                trusted_id,
                Some(&bytes),
                false,
                "accept inactive restore",
            ) {
                return Err(handle_verify_err("before accepting inactive restore", e));
            }
            if snap.disabled_override != Some(true)
                && !force_public
                && (expected_open_config.is_some() || !allow_reactivation)
            {
                if let Err(e) = verify_launchd_open_restore_config(
                    &bytes,
                    expected_open_config,
                    allow_legacy_unpinned_xdg,
                    allow_reactivation,
                ) {
                    return Err(quarantine_unprovable_launchd_plist(
                        &label,
                        &snap.plist_path,
                        orig_plist_bytes,
                        trusted_id,
                        trusted_live_bytes.as_deref(),
                        &e.to_string(),
                    ));
                }
            }
            if preserve_stopped_auto_start {
                Ok(ServiceRestoreOutcome::RestoredUnloadedToPreserveInactivity)
            } else {
                Ok(ServiceRestoreOutcome::RestoredInactive)
            }
        }
    })();
    finalize_restore_result(restore_res, post_write_finalization_errs)
}

/// Non-mutating installation preflight for macOS launchd services (environment
/// serialization, home directory, existing plist label, `launchctl` availability,
/// GUI-domain access, and loaded-job provenance) so callers can reject missing
/// service tooling or foreign ownership BEFORE mutating config, tokens, or
/// stopping a healthy daemon (Round 49 P2-2/P3-5, Round 50 P2-2/P3-1).
pub fn preflight_install(label_prefix: &str, dir: &Path) -> Result<()> {
    let _ = collect_service_path_env()?;
    let _ = collect_xdg_env()?;
    let label = service_label(label_prefix, dir);
    let plist_path = dirs::home_dir()
        .context("Cannot determine home directory")?
        .join("Library/LaunchAgents")
        .join(format!("{label}.plist"));
    let existing = read_regular_file_bounded_no_follow_with_id(&plist_path, "LaunchAgent plist")?;
    if let Some((ref orig_bytes, _, _)) = existing {
        verify_launchd_plist_label_matches(&plist_path, orig_bytes, &label, "preflight")?;
    }
    let _ = launchctl_disabled_override(&label, true)?;
    match check_launchd_plist_provenance(&label, &plist_path, true)? {
        LaunchdProvenance::Unloaded => Ok(()),
        LaunchdProvenance::Owned => {
            if existing.is_none() {
                anyhow::bail!(
                    "launchd already tracks {label}, but no plist exists at {}; \
                     refusing to mutate a pre-existing service that cannot be captured and restored safely",
                    plist_path.display()
                );
            }
            Ok(())
        }
        LaunchdProvenance::Foreign(loaded_desc) => {
            anyhow::bail!(
                "launchd tracks {label} from '{loaded_desc}' instead of '{}'; \
                 refusing to mutate an externally managed service",
                plist_path.display()
            );
        }
    }
}

/// Verify that launchd's cached job definition (from `launchctl print`) still
/// matches the expected `program`, `arguments`, and ALL plist-declared
/// `EnvironmentVariables` (`PATH`, `XDG_CONFIG_HOME`, `XDG_STATE_HOME`,
/// `XDG_DATA_HOME`, etc.) so editing a plist on disk without reloading launchd
/// can never silently restart a stale cached environment, `PATH`, program, or
/// arguments (Round 50 P2-5, Round 51 P2-5/P2-6).
fn verify_launchd_loaded_job_matches_expected(
    label: &str,
    plist_path: &Path,
    print_info: &LaunchctlPrintInfo,
    expected_args: &[String],
    expected_env: &std::collections::BTreeMap<String, String>,
) -> Result<()> {
    if !print_info
        .path
        .as_deref()
        .is_some_and(|p| same_existing_service_file_no_follow(p, plist_path))
    {
        anyhow::bail!(
            "launchd no longer tracks {label} from '{}' (reported path: {:?}); \
             refusing to kickstart",
            plist_path.display(),
            print_info.path
        );
    }
    let expected_prog = expected_args
        .first()
        .ok_or_else(|| anyhow::anyhow!("expected launchd ProgramArguments for {label} is empty"))?;
    let loaded_prog = print_info.program.as_deref().ok_or_else(|| {
        anyhow::anyhow!(
            "cannot verify launchd's cached program for {label} before kickstart \
             (missing or ambiguous `program = ...` in `launchctl print`); run `cryohub start` to reinstall"
        )
    })?;
    if loaded_prog != expected_prog
        && !same_executable_identity(Path::new(loaded_prog), Path::new(expected_prog))
    {
        anyhow::bail!(
            "launchd's cached program for {label} ('{loaded_prog}') does not match \
             on-disk plist ('{expected_prog}') (stale cached job); run `cryohub start` to reinstall"
        );
    }
    let loaded_args = print_info.arguments.as_ref().ok_or_else(|| {
        anyhow::anyhow!(
            "cannot verify launchd's cached arguments for {label} before kickstart \
             (no parseable arguments block in `launchctl print`); run `cryohub start` to reinstall"
        )
    })?;
    if loaded_args.as_slice() != expected_args {
        anyhow::bail!(
            "launchd's cached job arguments for {label} ({loaded_args:?}) do not match \
             on-disk plist ({expected_args:?}) (stale cached job); run `cryohub start` to reinstall"
        );
    }
    let loaded_env = print_info.environment.as_ref().ok_or_else(|| {
        anyhow::anyhow!(
            "cannot verify launchd's cached environment for {label} before kickstart \
             (no parseable environment block in `launchctl print`); run `cryohub start` to reinstall"
        )
    })?;
    for (key, expected_val) in expected_env {
        let Some(loaded_val) = loaded_env.get(key).map(String::as_str) else {
            anyhow::bail!(
                "launchd's cached job definition for {label} is missing {key}; \
                 run `cryohub start` to reinstall"
            );
        };
        match key.as_str() {
            "XDG_CONFIG_HOME" => {
                if loaded_val.is_empty()
                    || !Path::new(loaded_val).is_absolute()
                    || !same_config_dir_identity(
                        &Path::new(loaded_val).join("cryo"),
                        &Path::new(expected_val).join("cryo"),
                    )
                {
                    anyhow::bail!(
                        "launchd's cached job definition for {label} has mismatched XDG_CONFIG_HOME \
                         compared to on-disk plist (stale cached job); run `cryohub start` to reinstall"
                    );
                }
            }
            "XDG_STATE_HOME" | "XDG_DATA_HOME" => {
                if expected_val.is_empty() {
                    if !loaded_val.is_empty() {
                        anyhow::bail!(
                            "launchd's cached job definition for {label} has mismatched {key} \
                             compared to on-disk plist (stale cached job); run `cryohub start` to reinstall"
                        );
                    }
                } else if !Path::new(loaded_val).is_absolute()
                    || !same_config_dir_identity(Path::new(loaded_val), Path::new(expected_val))
                {
                    anyhow::bail!(
                        "launchd's cached job definition for {label} has mismatched {key} \
                         compared to on-disk plist (stale cached job); run `cryohub start` to reinstall"
                    );
                }
            }
            _ => {
                if loaded_val != expected_val {
                    // Never interpolate arbitrary environment variable values
                    // into diagnostics so user-configured credentials/tokens in
                    // custom plists cannot leak into error logs (Round 54 P2-9).
                    anyhow::bail!(
                        "launchd's cached job definition for {label} has mismatched {key} \
                         compared to on-disk plist (stale cached job); run `cryohub start` to reinstall"
                    );
                }
            }
        }
    }
    // Reject unexpected config/state-affecting environment overrides present in
    // launchd's cached job but NOT declared by the on-disk plist (e.g., a
    // legacy plist without XDG_CONFIG_HOME whose cached job pins a conflicting
    // XDG_CONFIG_HOME override) (Round 54 P2-2).
    for &cfg_key in &[
        "XDG_CONFIG_HOME",
        "XDG_STATE_HOME",
        "XDG_DATA_HOME",
        crate::CHAMBER_DIR_ENV,
    ] {
        if !expected_env.contains_key(cfg_key) && loaded_env.contains_key(cfg_key) {
            anyhow::bail!(
                "launchd's cached job definition for {label} unexpectedly overrides {cfg_key} \
                 not declared in on-disk plist (stale cached job); run `cryohub start` to reinstall"
            );
        }
    }
    if !expected_env.contains_key("HOME") {
        if let Some(loaded_home) = loaded_env.get("HOME") {
            let matches_home = dirs::home_dir()
                .is_some_and(|h| same_config_dir_identity(Path::new(loaded_home), &h));
            if !matches_home {
                anyhow::bail!(
                    "launchd's cached job definition for {label} overrides HOME \
                     with a mismatched directory (stale cached job); run `cryohub start` to reinstall"
                );
            }
        }
    }
    Ok(())
}

/// Resolve effective launchd-inherited chamber/XDG environment variables for a
/// LaunchAgent plist when omitted from `EnvironmentVariables`, checking both
/// `launchctl print`'s `inherited environment = { ... }` block (when loaded)
/// and `launchctl getenv <VAR>` (for both unloaded and loaded jobs) so a
/// conflicting `CRYO_CHAMBER_DIR` or relative `XDG_STATE_HOME`/`XDG_DATA_HOME`
/// inherited from launchd cannot bypass restart preflight (Round 66 P2-9,
/// Round 66 P2-10).
fn resolve_launchd_inherited_chamber_env(
    base: &InstalledServiceExecEnv,
    print_info: Option<&LaunchctlPrintInfo>,
    label: &str,
) -> Result<InstalledServiceExecEnv> {
    if let Some(info) = print_info {
        if info.inherited_environment_invalid {
            anyhow::bail!(
                "launchd reported a duplicate or malformed `inherited environment` block for {label}; \
                 refusing restart (reinstall service with `cryo start`)"
            );
        }
    }
    let resolve_var = |key: &str| -> Result<Option<String>> {
        let cached = print_info
            .and_then(|info| info.inherited_environment.as_ref())
            .and_then(|map| map.get(key))
            .cloned();
        let domain = launchctl_getenv(key, true).with_context(|| {
            format!(
                "failed to inspect launchd GUI domain environment ({key}) before restarting {label}"
            )
        })?;
        match (cached, domain) {
            (Some(a), Some(b)) if a != b => anyhow::bail!(
                "launchd's cached inherited {key} ('{a}') for {label} disagrees with current \
                 GUI domain {key} ('{b}'); refusing restart (reinstall service with `cryo start`)"
            ),
            (Some(a), _) => Ok(Some(a)),
            (None, b) => Ok(b),
        }
    };

    let mut eff = base.clone();
    if eff.chamber_dir_env.is_none() {
        if let Some(val) = resolve_var(crate::CHAMBER_DIR_ENV)? {
            eff.chamber_dir_env = Some(PathBuf::from(val));
        }
    }
    if eff.xdg_state_home.is_none() {
        eff.xdg_state_home = resolve_var("XDG_STATE_HOME")?;
    }
    if eff.xdg_data_home.is_none() {
        eff.xdg_data_home = resolve_var("XDG_DATA_HOME")?;
    }
    Ok(eff)
}

pub fn restart(label_prefix: &str, dir: &Path) -> Result<bool> {
    restart_inner(label_prefix, dir, None, None)
}

pub fn restart_with_preflight<F>(label_prefix: &str, dir: &Path, preflight: F) -> Result<bool>
where
    F: Fn(&InstalledServiceExecEnv) -> Result<()>,
{
    restart_inner(label_prefix, dir, None, Some(&preflight))
}

pub fn restart_with_config_check<F>(
    label_prefix: &str,
    dir: &Path,
    validate_config_root: F,
) -> Result<bool>
where
    F: Fn(&InstalledDaemonConfig) -> Result<()>,
{
    restart_inner(label_prefix, dir, Some(&validate_config_root), None)
}

type ConfigRootValidator<'a> = &'a dyn Fn(&InstalledDaemonConfig) -> Result<()>;
type RestartPreflightFn<'a> = &'a dyn Fn(&InstalledServiceExecEnv) -> Result<()>;

fn restart_inner(
    label_prefix: &str,
    dir: &Path,
    validate_config_root: Option<ConfigRootValidator<'_>>,
    before_activate: Option<RestartPreflightFn<'_>>,
) -> Result<bool> {
    let label = service_label(label_prefix, dir);
    let plist_path = dirs::home_dir()
        .context("Cannot determine home directory")?
        .join("Library/LaunchAgents")
        .join(format!("{label}.plist"));

    let Some((orig_bytes, _, expected_id)) =
        read_regular_file_bounded_no_follow_with_id(&plist_path, "LaunchAgent plist")?
    else {
        return Ok(false);
    };
    verify_launchd_plist_label_matches(&plist_path, &orig_bytes, &label, "restart")?;
    let plist_expected_job = if before_activate.is_some() {
        let (args, env_vars, working_dir) = extract_launchd_plist_expected_job_with_working_dir(
            &orig_bytes,
        )
        .with_context(|| {
            format!(
                "Failed to strictly parse LaunchAgent plist {} for restart verification",
                plist_path.display()
            )
        })?;
        let exe = PathBuf::from(args.first().ok_or_else(|| {
            anyhow::anyhow!(
                "LaunchAgent plist {} has empty ProgramArguments",
                plist_path.display()
            )
        })?);
        let exec_env = InstalledServiceExecEnv {
            exe,
            args: args.clone(),
            path_env: env_vars.get("PATH").map(std::ffi::OsString::from),
            working_dir,
            chamber_dir_env: env_vars.get(crate::CHAMBER_DIR_ENV).map(PathBuf::from),
            xdg_state_home: env_vars.get("XDG_STATE_HOME").cloned(),
            xdg_data_home: env_vars.get("XDG_DATA_HOME").cloned(),
        };
        Some((args, env_vars, exec_env))
    } else {
        None
    };
    let installed_spec = if let Some(validate) = validate_config_root {
        let spec = extract_launchd_plist_installed_daemon_config(&orig_bytes)?;
        let effective_cfg_dir = spec.daemon_config.config_root.join("cryo");
        let caller_cfg_dir =
            PathBuf::from(crate::hub::paths::resolved_config_root_checked()?).join("cryo");
        // Establish configuration-directory agreement BEFORE capturing or
        // invoking `validate(&spec.daemon_config)` so a mismatched service root
        // can NEVER run synchronized token-transaction recovery against an
        // unrelated configuration root (Round 68 P2-21).
        if !same_config_dir_identity(&effective_cfg_dir, &caller_cfg_dir) {
            anyhow::bail!(
                "Installed {label_prefix} service ({label}) uses configuration directory '{}' \
                 instead of current '{}'; align XDG_CONFIG_HOME or run `cryohub start` to update the service",
                effective_cfg_dir.display(),
                caller_cfg_dir.display()
            );
        }
        // Pin the effective configuration directory FD and initial
        // `cryohub.toml` bytes BEFORE invoking `validate(&spec.daemon_config)`
        // so retargeting or content drift during initial validation is
        // detected and rejected (Round 55 P2-4/P3-2, Round 56 P2-4).
        let pinned_cfg_dir = PinnedDirSnapshot::capture(&effective_cfg_dir)?;
        let cfg_file = effective_cfg_dir.join("cryohub.toml");
        let pre_validate_snapshot = crate::persistence::read_regular_file_bounded(
            &cfg_file,
            "cryohub.toml",
            crate::persistence::MAX_CONFIG_FILE_BYTES,
        )?;
        validate(&spec.daemon_config)?;
        pinned_cfg_dir.verify_unchanged(&caller_cfg_dir)?;
        let validated_cfg_snapshot = crate::persistence::read_regular_file_bounded(
            &cfg_file,
            "cryohub.toml",
            crate::persistence::MAX_CONFIG_FILE_BYTES,
        )?;
        if validated_cfg_snapshot != pre_validate_snapshot {
            anyhow::bail!(
                "Configuration file {} changed during initial restart validation; retry `cryohub restart`",
                cfg_file.display()
            );
        }
        Some((spec, pinned_cfg_dir, cfg_file, validated_cfg_snapshot))
    } else {
        None
    };
    let recheck_restart_config_files = || -> Result<()> {
        if let Some((_, ref pinned_cfg_dir, ref cfg_file, ref exp_snapshot)) =
            installed_spec.as_ref()
        {
            let caller_cfg_dir =
                PathBuf::from(crate::hub::paths::resolved_config_root_checked()?).join("cryo");
            pinned_cfg_dir.verify_unchanged(&caller_cfg_dir)?;
            let cur_snapshot = crate::persistence::read_regular_file_bounded(
                cfg_file,
                "cryohub.toml",
                crate::persistence::MAX_CONFIG_FILE_BYTES,
            )?;
            if cur_snapshot != *exp_snapshot {
                anyhow::bail!(
                    "Configuration file {} changed during restart verification; retry `cryohub restart`",
                    cfg_file.display()
                );
            }
        }
        Ok(())
    };
    let revalidate_restart_config = || -> Result<()> {
        if let (Some(validate), Some((ref spec, _, _, _))) =
            (validate_config_root, installed_spec.as_ref())
        {
            recheck_restart_config_files()?;
            validate(&spec.daemon_config)?;
            // Repeat cheap config identity + byte check AFTER `validate`
            // completes (since `validate` can wait up to 5s in token
            // synchronization) (Round 68 P2-20).
            recheck_restart_config_files()?;
        }
        Ok(())
    };
    #[cfg(test)]
    let convergence_timeout = std::time::Duration::from_millis(1000);
    #[cfg(not(test))]
    let convergence_timeout = std::time::Duration::from_secs(3);
    let confirm_restarted_running_until = |spec: &super::plist_xml::LaunchdInstalledDaemonSpec,
                                           deadline: std::time::Instant|
     -> Result<()> {
        loop {
            if crate::process::is_mutation_cancelled() {
                anyhow::bail!(
                    "Interrupted by {} while waiting for restarted service {label} to run",
                    crate::process::mutation_cancel_signal_name()
                );
            }
            if std::time::Instant::now() >= deadline {
                anyhow::bail!(
                        "launchctl restart loaded {label} from '{}', but no running process was confirmed within {:?} (state = not running or missing PID)",
                        plist_path.display(),
                        convergence_timeout
                    );
            }
            let (prov, pid, post_info) = match verify_launchd_owned_and_local_id_with_info_deadline(
                &label,
                &plist_path,
                Some(expected_id),
                Some(&orig_bytes),
                false,
                Some(deadline),
                true,
                "post-restart verification",
            ) {
                Ok(res) => res,
                Err(e) => {
                    if crate::process::is_mutation_cancelled() {
                        anyhow::bail!(
                            "Interrupted by {} while waiting for restarted service {label} to run",
                            crate::process::mutation_cancel_signal_name()
                        );
                    }
                    if !is_launchd_foreign_ownership(&e)
                        && !is_launchd_local_tamper(&e)
                        && std::time::Instant::now() >= deadline
                    {
                        anyhow::bail!(
                                "launchctl restart loaded {label} from '{}', but no running process was confirmed within {:?} \
                                 (timed out during launchd inspection: {e:#})",
                                plist_path.display(),
                                convergence_timeout
                            );
                    }
                    return Err(e);
                }
            };
            if !matches!(prov, LaunchdProvenance::Owned) {
                anyhow::bail!(
                    "launchctl restart succeeded for {label}, but launchd is not tracking the service from '{}'",
                    plist_path.display()
                );
            }
            let post_print = post_info.ok_or_else(|| {
                anyhow::anyhow!("missing launchctl print metadata for {label} after restart")
            })?;
            verify_launchd_loaded_job_matches_expected(
                &label,
                &plist_path,
                &post_print,
                &spec.program_args,
                &spec.env_vars,
            )?;
            verify_launchd_local_plist_id_and_bytes(
                &plist_path,
                Some(expected_id),
                Some(&orig_bytes),
                false,
                "post-restart cached job verification",
            )?;
            if crate::process::is_mutation_cancelled() {
                anyhow::bail!(
                    "Interrupted by {} while waiting for restarted service {label} to run",
                    crate::process::mutation_cancel_signal_name()
                );
            }
            if pid.is_some() {
                if std::time::Instant::now() > deadline {
                    anyhow::bail!(
                        "launchctl restart loaded {label} from '{}', but post-restart verification exceeded {:?}",
                        plist_path.display(),
                        convergence_timeout
                    );
                }
                return Ok(());
            }
            let now_after = std::time::Instant::now();
            if now_after >= deadline {
                anyhow::bail!(
                    "launchctl restart loaded {label} from '{}', but no running process was confirmed within {:?} (state = not running or missing PID)",
                    plist_path.display(),
                    convergence_timeout
                );
            }
            let sleep_for = std::time::Duration::from_millis(50)
                .min(deadline.saturating_duration_since(now_after));
            std::thread::sleep(sleep_for);
        }
    };
    let loaded = ensure_launchd_plist_provenance(
        &label,
        &plist_path,
        Some(expected_id),
        Some(&orig_bytes),
        true,
        "restart",
    )?;
    match launchctl_restart_action(true, loaded) {
        LaunchctlRestartAction::NotInstalled => Ok(false),
        LaunchctlRestartAction::LoadExistingPlist => {
            let pre_load_prov = verify_launchd_owned_and_local_id(
                &label,
                &plist_path,
                Some(expected_id),
                Some(&orig_bytes),
                false,
                true,
                "launchctl load",
            )?;
            if !matches!(pre_load_prov, LaunchdProvenance::Unloaded) {
                anyhow::bail!(
                    "launchd unexpectedly reloaded {label} from '{}' before restart load; \
                     refusing legacy `launchctl load -w` that could leave stale cached arguments active",
                    plist_path.display()
                );
            }
            // Re-verify validated config bytes & pinned directory identity AFTER
            // blocking launchd queries, then refresh launchd provenance after
            // potentially blocking validation/getenv callbacks and repeat cheap
            // local checks right before `launchctl load` (Round 54 P2-3, Round
            // 55 P2-4, Round 67 P2-14, Round 68 P2-20, Round 68 P2-22).
            revalidate_restart_config()?;
            if installed_spec.is_some() {
                let post_val_prov = verify_launchd_owned_and_local_id(
                    &label,
                    &plist_path,
                    Some(expected_id),
                    Some(&orig_bytes),
                    false,
                    true,
                    "launchctl load after config validation",
                )?;
                if !matches!(post_val_prov, LaunchdProvenance::Unloaded) {
                    anyhow::bail!(
                        "launchd unexpectedly loaded {label} from '{}' during config validation; \
                         refusing legacy `launchctl load -w`",
                        plist_path.display()
                    );
                }
                recheck_restart_config_files()?;
            }
            if let Some(preflight) = before_activate {
                let (_, _, ref exec_env) = plist_expected_job.as_ref().ok_or_else(|| {
                    anyhow::anyhow!("missing parsed LaunchAgent execution environment for {label}")
                })?;
                let effective_env = resolve_launchd_inherited_chamber_env(exec_env, None, &label)?;
                preflight(&effective_env)?;
                // Refresh launchd provenance AFTER blocking `launchctl getenv`
                // and preflight callbacks, re-resolve omitted inherited
                // variables to detect drift during the ownership check, then
                // repeat fast local preflight so no stale environment or
                // runner window sits before `launchctl load` (Round 67 P2-14,
                // Round 68 P2-22, Round 69 P2-17).
                let post_env_prov = verify_launchd_owned_and_local_id(
                    &label,
                    &plist_path,
                    Some(expected_id),
                    Some(&orig_bytes),
                    false,
                    true,
                    "launchctl load after inherited-environment verification",
                )?;
                if !matches!(post_env_prov, LaunchdProvenance::Unloaded) {
                    anyhow::bail!(
                        "launchd unexpectedly loaded {label} from '{}' during inherited-environment verification; \
                         refusing legacy `launchctl load -w`",
                        plist_path.display()
                    );
                }
                let has_omitted_env = exec_env.chamber_dir_env.is_none()
                    || exec_env.path_env.is_none()
                    || exec_env.xdg_state_home.is_none()
                    || exec_env.xdg_data_home.is_none();
                if has_omitted_env {
                    let refreshed_env =
                        resolve_launchd_inherited_chamber_env(exec_env, None, &label)?;
                    if refreshed_env != effective_env {
                        anyhow::bail!(
                            "launchd inherited environment for {label} changed during restart verification; \
                             refusing legacy `launchctl load -w`"
                        );
                    }
                    let final_prov = verify_launchd_owned_and_local_id(
                        &label,
                        &plist_path,
                        Some(expected_id),
                        Some(&orig_bytes),
                        false,
                        true,
                        "launchctl load after final inherited-environment check",
                    )?;
                    if !matches!(final_prov, LaunchdProvenance::Unloaded) {
                        anyhow::bail!(
                            "launchd unexpectedly loaded {label} from '{}' during final inherited-environment check; \
                             refusing legacy `launchctl load -w`",
                            plist_path.display()
                        );
                    }
                    preflight(&refreshed_env)?;
                } else {
                    preflight(&effective_env)?;
                }
            }
            verify_launchd_local_plist_id_and_bytes(
                &plist_path,
                Some(expected_id),
                Some(&orig_bytes),
                false,
                "launchctl load after config recheck",
            )?;
            launchctl_load_plist(&plist_path, true, true)?;
            // Establish the single post-activation convergence deadline
            // immediately after `launchctl load` and share it across ALL
            // post-load inspections, optional non-killing kickstart, and
            // liveness confirmation (Round 57 P3-4).
            let convergence_deadline = installed_spec
                .as_ref()
                .map(|_| std::time::Instant::now() + convergence_timeout);
            verify_launchd_post_install_loaded_deadline(
                &label,
                &plist_path,
                Some(expected_id),
                &orig_bytes,
                installed_spec
                    .as_ref()
                    .map(|(s, _, _, _)| (s.program_args.as_slice(), &s.env_vars)),
                false,
                convergence_deadline,
                true,
            )?;
            // For hub restarts, confirm the loaded plist actually started a
            // running process (issuing a guarded non-killing kickstart when an
            // unloaded plist lacks RunAtLoad/KeepAlive) (Round 55 P2-3,
            // Round 57 P3-4).
            if let Some((ref spec, _, _, _)) = installed_spec {
                let deadline = convergence_deadline
                    .unwrap_or_else(|| std::time::Instant::now() + convergence_timeout);
                let (post_load_prov, post_load_pid, post_load_info) =
                    verify_launchd_owned_and_local_id_with_info_deadline(
                        &label,
                        &plist_path,
                        Some(expected_id),
                        Some(&orig_bytes),
                        false,
                        Some(deadline),
                        true,
                        "confirm loaded service started",
                    )?;
                if !matches!(post_load_prov, LaunchdProvenance::Owned) {
                    anyhow::bail!(
                        "launchctl load succeeded for {label}, but launchd is not tracking the service from '{}'",
                        plist_path.display()
                    );
                }
                if post_load_pid.is_none() {
                    let info = post_load_info.ok_or_else(|| {
                        anyhow::anyhow!(
                            "missing launchctl print metadata for {label} before restart kickstart"
                        )
                    })?;
                    verify_launchd_loaded_job_matches_expected(
                        &label,
                        &plist_path,
                        &info,
                        &spec.program_args,
                        &spec.env_vars,
                    )?;
                    revalidate_restart_config()?;
                    verify_launchd_local_plist_id_and_bytes(
                        &plist_path,
                        Some(expected_id),
                        Some(&orig_bytes),
                        false,
                        "non-killing kickstart after restart load",
                    )?;
                    let ks_timeout =
                        remaining_launchd_cmd_timeout(Some(deadline), "launchctl kickstart")?;
                    launchctl_kickstart_with_timeout(&label, false, ks_timeout, true)?;
                }
                confirm_restarted_running_until(spec, deadline)?;
            }
            Ok(true)
        }
        LaunchctlRestartAction::Kickstart => {
            let (pre_prov, _, pre_info) = verify_launchd_owned_and_local_id_with_info(
                &label,
                &plist_path,
                Some(expected_id),
                Some(&orig_bytes),
                false,
                true,
                "launchctl kickstart",
            )?;
            if !matches!(pre_prov, LaunchdProvenance::Owned) {
                anyhow::bail!(
                    "launchd is no longer tracking {label} from '{}' before restart kickstart",
                    plist_path.display()
                );
            }
            if let Some((ref spec, _, _, _)) = installed_spec {
                let print_info = pre_info.as_ref().ok_or_else(|| {
                    anyhow::anyhow!("missing launchctl print metadata for {label} before kickstart")
                })?;
                verify_launchd_loaded_job_matches_expected(
                    &label,
                    &plist_path,
                    print_info,
                    &spec.program_args,
                    &spec.env_vars,
                )?;
            }
            // Re-verify validated config bytes & pinned directory identity AFTER
            // blocking launchd queries, then refresh launchd provenance/cached
            // job after potentially blocking validation/getenv callbacks and
            // repeat cheap local checks immediately before kickstart
            // (Round 54 P2-3, Round 55 P2-4, Round 68 P2-20, Round 68 P2-22).
            revalidate_restart_config()?;
            if let Some((ref spec, _, _, _)) = installed_spec {
                let (post_val_prov, _, post_val_info) =
                    verify_launchd_owned_and_local_id_with_info(
                        &label,
                        &plist_path,
                        Some(expected_id),
                        Some(&orig_bytes),
                        false,
                        true,
                        "launchctl kickstart after config validation",
                    )?;
                if !matches!(post_val_prov, LaunchdProvenance::Owned) {
                    anyhow::bail!(
                        "launchd stopped tracking {label} from '{}' during config validation; \
                         refusing kickstart",
                        plist_path.display()
                    );
                }
                let post_val_print = post_val_info.ok_or_else(|| {
                    anyhow::anyhow!(
                        "missing launchctl print metadata for {label} after config validation"
                    )
                })?;
                verify_launchd_loaded_job_matches_expected(
                    &label,
                    &plist_path,
                    &post_val_print,
                    &spec.program_args,
                    &spec.env_vars,
                )?;
                recheck_restart_config_files()?;
            }
            if let Some(preflight) = before_activate {
                let (ref plist_args, ref plist_env, ref exec_env) =
                    plist_expected_job.as_ref().ok_or_else(|| {
                        anyhow::anyhow!(
                            "missing parsed LaunchAgent execution environment for {label}"
                        )
                    })?;
                let verify_loaded_chamber_print = |info: &LaunchctlPrintInfo| -> Result<()> {
                    verify_launchd_loaded_job_matches_expected(
                        &label,
                        &plist_path,
                        info,
                        plist_args,
                        plist_env,
                    )?;
                    if info.working_directory_invalid {
                        anyhow::bail!(
                            "launchd reported a null, empty, duplicate, or malformed cached working directory for {label}; \
                             refusing kickstart (reinstall service with `cryo start`)"
                        );
                    }
                    match info.working_directory.as_deref() {
                        Some(loaded_wd) => {
                            let wd_matches =
                                exec_env.working_dir.as_deref().is_some_and(|exp_wd| {
                                    loaded_wd == exp_wd
                                        || same_config_dir_identity(loaded_wd, exp_wd)
                                });
                            if !wd_matches {
                                anyhow::bail!(
                                    "launchd's cached working directory for {label} ('{}') does not match \
                                     on-disk plist ({:?}) (stale cached job); reinstall service with `cryo start`",
                                    loaded_wd.display(),
                                    exec_env.working_dir
                                );
                            }
                        }
                        None if exec_env.chamber_dir_env.is_none() => {
                            anyhow::bail!(
                                "cannot verify launchd's cached working directory for {label} before kickstart \
                                 (missing `working directory = ...` in `launchctl print` for job without {}); \
                                 reinstall service with `cryo start`",
                                crate::CHAMBER_DIR_ENV
                            );
                        }
                        None => {}
                    }
                    Ok(())
                };
                let print_info = pre_info.as_ref().ok_or_else(|| {
                    anyhow::anyhow!("missing launchctl print metadata for {label} before kickstart")
                })?;
                verify_loaded_chamber_print(print_info)?;
                let effective_env =
                    resolve_launchd_inherited_chamber_env(exec_env, Some(print_info), &label)?;
                preflight(&effective_env)?;
                // Refresh launchd ownership, cached job definition, and
                // inherited-environment metadata AFTER blocking `launchctl
                // getenv` and preflight checks, then repeat fast local
                // preflight so no runner/chamber drift window sits before
                // `launchctl kickstart` (Round 67 P2-14, Round 68 P2-22).
                let (post_env_prov, _, post_env_info) =
                    verify_launchd_owned_and_local_id_with_info(
                        &label,
                        &plist_path,
                        Some(expected_id),
                        Some(&orig_bytes),
                        false,
                        true,
                        "launchctl kickstart after inherited-environment verification",
                    )?;
                if !matches!(post_env_prov, LaunchdProvenance::Owned) {
                    anyhow::bail!(
                        "launchd stopped tracking {label} from '{}' during inherited-environment verification; \
                         refusing kickstart",
                        plist_path.display()
                    );
                }
                let post_print = post_env_info.ok_or_else(|| {
                    anyhow::anyhow!(
                        "missing launchctl print metadata for {label} after inherited-environment verification"
                    )
                })?;
                verify_loaded_chamber_print(&post_print)?;
                if post_print.inherited_environment_invalid
                    || post_print.inherited_environment != print_info.inherited_environment
                {
                    anyhow::bail!(
                        "launchd's inherited environment for {label} changed during restart verification; \
                         refusing kickstart"
                    );
                }
                preflight(&effective_env)?;
            }
            verify_launchd_local_plist_id_and_bytes(
                &plist_path,
                Some(expected_id),
                Some(&orig_bytes),
                false,
                "launchctl kickstart after cached job and config verification",
            )?;
            launchctl_kickstart(&label, true, true)?;
            if let Some((ref spec, _, _, _)) = installed_spec {
                let deadline = std::time::Instant::now() + convergence_timeout;
                confirm_restarted_running_until(spec, deadline)?;
            } else {
                let prov = verify_launchd_owned_and_local_id(
                    &label,
                    &plist_path,
                    Some(expected_id),
                    Some(&orig_bytes),
                    false,
                    true,
                    "post-restart verification",
                )?;
                if !matches!(prov, LaunchdProvenance::Owned) {
                    anyhow::bail!(
                        "launchctl kickstart succeeded for {label}, but launchd is not tracking the service from '{}'",
                        plist_path.display()
                    );
                }
            }
            Ok(true)
        }
    }
}

fn uninstall_inner(
    label_prefix: &str,
    dir: &Path,
    write_disabled_override: bool,
    abort_on_cancel: bool,
    created_receipt: Option<&ServiceInstallReceipt>,
    require_receipt: bool,
    before_destructive: Option<&dyn Fn() -> Result<()>>,
) -> Result<bool> {
    let label = service_label(label_prefix, dir);
    let plist_path = dirs::home_dir()
        .context("Cannot determine home directory")?
        .join("Library/LaunchAgents")
        .join(format!("{label}.plist"));

    let Some((existing_bytes, _, expected_id)) =
        read_regular_file_bounded_no_follow_with_id(&plist_path, "LaunchAgent plist")?
    else {
        // For ordinary cleanup (when no local plist exists), verify launchd
        // does not still track a surviving cached job under this label while
        // still permitting direct-spawn hosts where `launchctl` is unavailable
        // (Round 54 P2-8).
        if !require_receipt && created_receipt.is_none() {
            match launchctl_tracks_checked(&label, abort_on_cancel) {
                Ok(false) => {}
                Ok(true) => {
                    anyhow::bail!(
                        "Refusing to continue cleanup: no local LaunchAgent plist exists at {}, \
                         but launchd still tracks {label}; unload or bootout the service before retrying",
                        plist_path.display()
                    );
                }
                Err(e) => {
                    let missing_binary = !crate::process::is_mutation_cancelled()
                        && e.chain().any(|c| {
                            c.downcast_ref::<std::io::Error>()
                                .is_some_and(|io| io.kind() == std::io::ErrorKind::NotFound)
                        });
                    if !missing_binary {
                        return Err(e.context(format!(
                            "cannot confirm launchd is not tracking {label} while local plist {} is absent",
                            plist_path.display()
                        )));
                    }
                }
            }
        }
        return Ok(false);
    };
    if require_receipt || created_receipt.is_some() {
        let matches_receipt = created_receipt.is_some_and(|receipt| {
            receipt.unit_path.as_deref().is_some_and(|rp| {
                same_service_path_location(rp, &plist_path)
                    && receipt.file_id == Some(expected_id)
                    && receipt.file_bytes.as_deref() == Some(existing_bytes.as_slice())
            })
        });
        if !matches_receipt {
            anyhow::bail!(
                "Refusing to unload or remove LaunchAgent plist {} because it was replaced, modified in place, or not created by this setup transaction",
                plist_path.display()
            );
        }
    }
    verify_launchd_plist_label_matches(&plist_path, &existing_bytes, &label, "uninstall")?;
    let _ = ensure_launchd_plist_provenance(
        &label,
        &plist_path,
        Some(expected_id),
        Some(&existing_bytes),
        abort_on_cancel,
        "uninstall",
    )?;

    launchctl_unload_and_verify_with_preflight(
        &label,
        &plist_path,
        Some(expected_id),
        Some(&existing_bytes),
        write_disabled_override,
        abort_on_cancel,
        before_destructive,
    )?;
    remove_regular_file_if_owned(
        &plist_path,
        "LaunchAgent plist",
        expected_id,
        &existing_bytes,
    )?;
    Ok(true)
}

pub fn uninstall(label_prefix: &str, dir: &Path) -> Result<bool> {
    uninstall_with_preflight(label_prefix, dir, None)
}

pub fn uninstall_with_preflight(
    label_prefix: &str,
    dir: &Path,
    before_destructive: Option<&dyn Fn() -> Result<()>>,
) -> Result<bool> {
    uninstall_inner(
        label_prefix,
        dir,
        true,
        true,
        None,
        false,
        before_destructive,
    )
}

pub(super) fn launchctl_list_pid(output: &str) -> Option<u32> {
    output.lines().find_map(|line| {
        let trimmed = line.trim();
        if !trimmed.starts_with("\"PID\"") {
            return None;
        }
        let digits = trimmed
            .split_once('=')?
            .1
            .trim()
            .trim_end_matches(';')
            .trim();
        digits.parse::<u32>().ok().filter(|&pid| pid > 0)
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LaunchdJobLiveness {
    Absent,
    Loaded { pid: Option<u32> },
}

fn launchd_job_liveness_checked_with_timeout(
    label: &str,
    timeout: std::time::Duration,
    abort_on_cancel: bool,
) -> Result<LaunchdJobLiveness> {
    let mut cmd = std::process::Command::new("launchctl");
    cmd.args(["list", label]);
    let out = run_service_cmd_with_timeout(&mut cmd, timeout, abort_on_cancel, "launchctl list")?;
    if !classify_launchctl_list(out.status.code(), &String::from_utf8_lossy(&out.stderr))? {
        return Ok(LaunchdJobLiveness::Absent);
    }
    Ok(LaunchdJobLiveness::Loaded {
        pid: launchctl_list_pid(&String::from_utf8_lossy(&out.stdout)),
    })
}

fn launchd_job_liveness_checked(label: &str, abort_on_cancel: bool) -> Result<LaunchdJobLiveness> {
    launchd_job_liveness_checked_with_timeout(label, SERVICE_CMD_TIMEOUT, abort_on_cancel)
}

fn active_pid_checked_inner(label: &str, abort_on_cancel: bool) -> Result<Option<u32>> {
    match launchd_job_liveness_checked(label, abort_on_cancel)? {
        LaunchdJobLiveness::Absent => Ok(None),
        LaunchdJobLiveness::Loaded { pid: None } => Ok(None),
        LaunchdJobLiveness::Loaded { pid: Some(pid) } => {
            let print_info = launchctl_loaded_plist_info(label, abort_on_cancel)?;
            if print_info.reports_not_running() {
                Ok(None)
            } else {
                Ok(Some(pid))
            }
        }
    }
}

pub fn active_pid_checked(label_prefix: &str, dir: &Path) -> Result<Option<u32>> {
    let label = service_label(label_prefix, dir);
    active_pid_checked_inner(&label, true)
}

pub fn active_pid(label_prefix: &str, dir: &Path) -> Option<u32> {
    active_pid_checked(label_prefix, dir).ok().flatten()
}

pub fn is_active(label_prefix: &str, dir: &Path) -> bool {
    active_pid(label_prefix, dir).is_some()
}

pub fn is_installed(label_prefix: &str, dir: &Path) -> bool {
    let label = service_label(label_prefix, dir);
    dirs::home_dir()
        .map(|h| {
            h.join("Library/LaunchAgents")
                .join(format!("{label}.plist"))
                .exists()
        })
        .unwrap_or(false)
}

pub fn list_installed(label_prefix: &str) -> Vec<InstalledService> {
    let Some(home) = dirs::home_dir() else {
        return Vec::new();
    };
    let agents = home.join("Library/LaunchAgents");
    let prefix = format!("com.cryo.{label_prefix}.");
    let suffix = ".plist";
    list_installed_in(&agents, &prefix, suffix, parse_plist_working_directory)
}

fn parse_plist_working_directory(text: &str) -> Option<String> {
    let key_end = text.find("<key>WorkingDirectory</key>")?;
    let after = &text[key_end..];
    let str_open = after.find("<string>")?;
    let str_start = str_open + "<string>".len();
    let str_end_rel = after[str_start..].find("</string>")?;
    Some(after[str_start..str_start + str_end_rel].to_string())
}
