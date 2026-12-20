//! Fallback stubs for platforms without launchd or systemd user services.

use anyhow::Result;
use std::path::Path;

use super::{
    InstalledDaemonConfig, InstalledService, InstalledServiceExecEnv, OpenRestoreConfigExpectation,
    ServiceInstallCleanError, ServiceInstallReceipt, ServiceRestorationViability,
    ServiceRestoreOutcome,
};

pub fn install(
    _label_prefix: &str,
    _dir: &Path,
    _exe: &Path,
    _args: &[&str],
    _log_file: &Path,
    _keep_alive: bool,
) -> Result<()> {
    anyhow::bail!("OS service management is not supported on this platform")
}

#[allow(clippy::too_many_arguments)]
pub fn install_with_preflight(
    _label_prefix: &str,
    _dir: &Path,
    _exe: &Path,
    _args: &[&str],
    _log_file: &Path,
    _keep_alive: bool,
    _before_activation: Option<&dyn Fn() -> Result<()>>,
) -> Result<()> {
    Err(anyhow::Error::new(ServiceInstallCleanError(
        anyhow::anyhow!("OS service management is not supported on this platform"),
    )))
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
    _label_prefix: &str,
    _dir: &Path,
    _exe: &Path,
    _args: &[&str],
    _log_file: &Path,
    _keep_alive: bool,
    _expected_snapshot: Option<&ServiceSnapshot>,
    _expected_receipt: Option<&ServiceInstallReceipt>,
    _before_activation: Option<&dyn Fn() -> Result<()>>,
) -> Result<ServiceInstallReceipt> {
    Err(anyhow::Error::new(ServiceInstallCleanError(
        anyhow::anyhow!("OS service management is not supported on this platform"),
    )))
}

pub fn uninstall(_label_prefix: &str, _dir: &Path) -> Result<bool> {
    anyhow::bail!("OS service management is not supported on this platform")
}

pub fn uninstall_with_preflight(
    _label_prefix: &str,
    _dir: &Path,
    _before_destructive: Option<&dyn Fn() -> Result<()>>,
) -> Result<bool> {
    anyhow::bail!("OS service management is not supported on this platform")
}

pub fn preflight_install(_label_prefix: &str, _dir: &Path) -> Result<()> {
    crate::hub::paths::validate_xdg_env()?;
    anyhow::bail!("OS service management is not supported on this platform")
}

pub fn restart(_label_prefix: &str, _dir: &Path) -> Result<bool> {
    anyhow::bail!("OS service management is not supported on this platform")
}

pub fn restart_with_preflight<F>(_label_prefix: &str, _dir: &Path, _preflight: F) -> Result<bool>
where
    F: Fn(&InstalledServiceExecEnv) -> Result<()>,
{
    anyhow::bail!("OS service management is not supported on this platform")
}

pub fn restart_with_config_check<F>(
    _label_prefix: &str,
    _dir: &Path,
    _validate_config_root: F,
) -> Result<bool>
where
    F: Fn(&InstalledDaemonConfig) -> Result<()>,
{
    anyhow::bail!("OS service management is not supported on this platform")
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceSnapshot;

impl ServiceSnapshot {
    pub fn effective_bind_overrides(&self) -> Option<(Option<String>, Option<u16>)> {
        Some((None, None))
    }

    pub fn restoration_viability(&self) -> ServiceRestorationViability {
        ServiceRestorationViability::Viable
    }

    pub fn suppress_reactivation_for_shutdown(&mut self) {}
}

pub fn snapshot(_label_prefix: &str, _dir: &Path) -> Result<Option<ServiceSnapshot>> {
    Ok(None)
}

pub fn restore_snapshot_with_receipt(
    label_prefix: &str,
    dir: &Path,
    snap: Option<&ServiceSnapshot>,
    _created_receipt: Option<&ServiceInstallReceipt>,
    force_public: bool,
    _expected_open_config: Option<&OpenRestoreConfigExpectation<'_>>,
) -> Result<ServiceRestoreOutcome> {
    restore_snapshot(label_prefix, dir, snap, force_public)
}

pub fn restore_snapshot_for_standalone_start(
    label_prefix: &str,
    dir: &Path,
    snap: Option<&ServiceSnapshot>,
    created_receipt: Option<&ServiceInstallReceipt>,
    expected_config: Option<&OpenRestoreConfigExpectation<'_>>,
    _allow_reactivation: bool,
) -> Result<ServiceRestoreOutcome> {
    restore_snapshot_with_receipt(
        label_prefix,
        dir,
        snap,
        created_receipt,
        false,
        expected_config,
    )
}

pub fn restore_snapshot(
    _label_prefix: &str,
    _dir: &Path,
    _snap: Option<&ServiceSnapshot>,
    _force_public: bool,
) -> Result<ServiceRestoreOutcome> {
    anyhow::bail!("OS service management is not supported on this platform")
}

pub fn active_pid_checked(_label_prefix: &str, _dir: &Path) -> Result<Option<u32>> {
    Ok(None)
}

pub fn active_pid(_label_prefix: &str, _dir: &Path) -> Option<u32> {
    None
}

pub fn is_active(_label_prefix: &str, _dir: &Path) -> bool {
    false
}

pub fn is_installed(_label_prefix: &str, _dir: &Path) -> bool {
    false
}

pub fn list_installed(_label_prefix: &str) -> Vec<InstalledService> {
    Vec::new()
}
