use std::path::{Path, PathBuf};

pub const HUB_LOG_FILENAME: &str = "cryohub.log";

pub fn hub_log_path() -> PathBuf {
    hub_state_dir().join(HUB_LOG_FILENAME)
}

pub fn hub_state_dir() -> PathBuf {
    hub_service_dir_for_state_home(&state_root())
}

pub fn hub_service_dir() -> PathBuf {
    hub_state_dir()
}

pub fn hub_service_dir_for_state_home(state_home: &Path) -> PathBuf {
    state_home.join("cryo").join("hub")
}

pub fn hub_config_dir() -> PathBuf {
    config_root().join("cryo")
}

/// Validate XDG environment variables before reading config or serializing OS
/// service definitions:
/// - Reject non-UTF-8 `XDG_CONFIG_HOME`, `XDG_STATE_HOME`, and `XDG_DATA_HOME`
///   rather than silently falling back to `~/.config` or lossy paths (Round 47 P3-5).
/// - Reject relative `XDG_STATE_HOME` / `XDG_DATA_HOME` so invoking shell, hub
///   service, and chamber processes never disagree on state/registry locations
///   (Round 47 P3-6).
pub fn validate_xdg_env() -> anyhow::Result<()> {
    if let Some(raw) = std::env::var_os("XDG_CONFIG_HOME") {
        if !raw.is_empty() && raw.to_str().is_none() {
            anyhow::bail!(
                "XDG_CONFIG_HOME contains non-UTF-8 bytes; set a valid UTF-8 XDG_CONFIG_HOME path and retry"
            );
        }
    }
    for key in ["XDG_STATE_HOME", "XDG_DATA_HOME"] {
        if let Some(raw) = std::env::var_os(key) {
            if !raw.is_empty() {
                let s = raw.into_string().map_err(|_| {
                    anyhow::anyhow!(
                        "{key} contains non-UTF-8 bytes; set a valid UTF-8 absolute path and retry"
                    )
                })?;
                if !Path::new(&s).is_absolute() {
                    anyhow::bail!(
                        "{key} must be an absolute path (got '{s}'); set an absolute {key} (or unset it) and retry"
                    );
                }
            }
        }
    }
    Ok(())
}

/// Resolve an absolute, strictly UTF-8 `XDG_CONFIG_HOME` root suitable for
/// pinning into generated OS service definitions (systemd units / launchd
/// plists) so the spawned daemon cannot inherit a different config root from
/// the service manager or suffer lossy UTF-8 conversion (Round 47 P3-5).
#[cfg(any(target_os = "macos", target_os = "linux"))]
pub(crate) fn resolved_config_root_checked() -> anyhow::Result<String> {
    validate_xdg_env()?;
    let root = resolved_config_root().ok_or_else(|| {
        anyhow::anyhow!(
            "Cannot resolve an absolute XDG_CONFIG_HOME directory for the OS service \
             (set an absolute XDG_CONFIG_HOME or ensure the current working directory is accessible)"
        )
    })?;
    root.into_os_string().into_string().map_err(|_| {
        anyhow::anyhow!(
            "Resolved XDG_CONFIG_HOME path contains non-UTF-8 bytes and cannot be safely \
             serialized into an OS service definition"
        )
    })
}

/// Resolve an absolute `XDG_CONFIG_HOME` root suitable for pinning into
/// generated OS service definitions (systemd units / launchd plists) so the
/// spawned daemon cannot inherit a different config root from the service
/// manager or resolve relative paths against its working directory.
#[cfg(any(target_os = "macos", target_os = "linux"))]
pub(crate) fn resolved_config_root() -> Option<PathBuf> {
    let root = config_root();
    if root.is_absolute() {
        Some(root)
    } else {
        std::env::current_dir()
            .ok()
            .filter(|cwd| cwd.is_absolute())
            .map(|cwd| cwd.join(root))
    }
}

pub fn hub_config_path() -> PathBuf {
    hub_config_dir().join("cryohub.toml")
}

pub fn hub_tokens_path() -> PathBuf {
    hub_config_dir().join("cryohub-tokens.json")
}

pub fn hub_agents_config_path() -> PathBuf {
    hub_config_dir().join("cryohub-agents.toml")
}

pub fn hub_voice_config_path() -> PathBuf {
    hub_config_dir().join("cryohub-voice.toml")
}

pub fn hub_push_store_path() -> PathBuf {
    hub_config_dir().join("cryohub-push.json")
}

pub fn global_chambers_dir() -> PathBuf {
    if let Some(home) = dirs::home_dir() {
        return home.join(".cryo").join("chambers");
    }

    std::env::temp_dir().join(".cryo").join("chambers")
}

/// Global registry-domain advisory serving lock path derived directly from the
/// resolved chamber registry directory (`crate::registry::registry_dir_path()`)
/// so explicit and implicit `XDG_STATE_HOME` configurations addressing the
/// same chamber registry ALWAYS share one global serve lock (Round 79 P2-1,
/// Round 80 P2-6).
pub fn hub_global_serve_lock_path() -> PathBuf {
    crate::registry::registry_dir_path()
        .map(|reg| reg.join("cryohub-serve.lock"))
        .unwrap_or_else(|_| state_root().join("cryo").join("cryohub-serve.lock"))
}

/// Per-workspace advisory lock path held for the lifetime of a live `cryohub`
/// server so a second hub instance sharing the same workspace cannot run
/// startup orphan recovery against the first hub's active call claims
/// (Round 78 P2-9).
pub fn hub_workspace_serve_lock_path(workspace_dir: &std::path::Path) -> PathBuf {
    let canonical = workspace_dir
        .canonicalize()
        .unwrap_or_else(|_| workspace_dir.to_path_buf());
    let label = crate::service::service_label("serve", &canonical);
    state_root().join("cryo").join(format!("{label}.lock"))
}

fn state_root() -> PathBuf {
    if let Ok(dir) = std::env::var("XDG_STATE_HOME") {
        if !dir.is_empty() {
            return PathBuf::from(dir);
        }
    }

    if let Some(home) = dirs::home_dir() {
        #[cfg(target_os = "macos")]
        {
            return home.join("Library").join("Logs");
        }

        #[cfg(not(target_os = "macos"))]
        {
            return home.join(".local").join("state");
        }
    }

    std::env::temp_dir()
}

fn config_root() -> PathBuf {
    if let Ok(dir) = std::env::var("XDG_CONFIG_HOME") {
        if !dir.is_empty() {
            return PathBuf::from(dir);
        }
    }

    if let Some(home) = dirs::home_dir() {
        return home.join(".config");
    }

    std::env::temp_dir()
}
