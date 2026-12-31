// src/config.rs
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

use crate::state::CryoState;

pub const LEGACY_PROVIDERS_DEPRECATION_WARNING: &str = "Warning: [[providers]] is deprecated; use [provider] instead. Provider rotation has been removed; only one provider is used.";
pub const DEFAULT_MAX_SESSION_DURATION_SECS: u64 = 3600;
pub const DEFAULT_AGENT: &str = "pi";

/// Default list of directories the daemon watches for reactive wake.
pub fn default_watch_dirs() -> Vec<PathBuf> {
    vec![PathBuf::from("messages/inbox")]
}

/// A named provider profile with environment variables to inject.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderConfig {
    /// Display name for logging (e.g. "openai", "openrouter")
    pub name: String,
    /// Optional model override for runners that accept `--model` (e.g. `pi`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Environment variables to set when spawning the agent
    #[serde(default)]
    pub env: HashMap<String, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CryoConfig {
    /// Agent command (e.g. "opencode", "codex", "pi", "kimi", "agy")
    #[serde(default = "default_agent")]
    pub agent: String,

    /// Session timeout in seconds (0 = no timeout)
    #[serde(default = "default_max_session_duration")]
    pub max_session_duration: u64,

    /// Directories (relative to the chamber root, or absolute) that the
    /// daemon watches for reactive wake. Defaults to just `messages/inbox`.
    #[serde(default = "default_watch_dirs")]
    pub watch_dirs: Vec<PathBuf>,

    /// External project/repository directories associated with this chamber.
    /// The voice agent gets strictly read-only access to these directories
    /// (with .gitignore + secret-file filtering), and the chamber agent sees
    /// them in its session prompt when delegated work.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub project_dirs: Vec<PathBuf>,

    /// Provider environment profile injected when spawning the agent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<ProviderConfig>,

    /// Legacy provider environment profiles. `[[providers]]` is accepted for
    /// backwards compatibility but is not written by new configs.
    #[serde(default, skip_serializing)]
    pub providers: Vec<ProviderConfig>,
}

pub fn default_agent() -> String {
    DEFAULT_AGENT.to_string()
}

fn default_max_session_duration() -> u64 {
    DEFAULT_MAX_SESSION_DURATION_SECS
}

impl Default for CryoConfig {
    fn default() -> Self {
        Self {
            agent: default_agent(),
            max_session_duration: default_max_session_duration(),
            watch_dirs: default_watch_dirs(),
            project_dirs: Vec::new(),
            provider: None,
            providers: Vec::new(),
        }
    }
}

impl CryoConfig {
    /// Return the single provider profile used for all agent sessions.
    pub fn active_provider(&self) -> Option<&ProviderConfig> {
        self.provider.as_ref().or_else(|| self.providers.first())
    }

    /// True when the config used the deprecated `[[providers]]` array.
    pub fn uses_legacy_providers(&self) -> bool {
        !self.providers.is_empty()
    }

    fn normalize_legacy_provider(&mut self) {
        if self.provider.is_none() {
            self.provider = self.providers.first().cloned();
        }
    }

    /// Merge CLI overrides from timer.json into this config.
    /// Only overrides fields that were explicitly set (Some).
    pub fn apply_overrides(&mut self, state: &CryoState) {
        apply_optional_override(&mut self.agent, &state.agent_override);
        apply_optional_override(
            &mut self.max_session_duration,
            &state.max_session_duration_override,
        );
    }
}

fn apply_optional_override<T: Clone>(target: &mut T, override_value: &Option<T>) {
    if let Some(value) = override_value {
        *target = value.clone();
    }
}

pub fn config_path(dir: &Path) -> PathBuf {
    dir.join("cryo.toml")
}

pub fn load_config(path: &Path) -> Result<Option<CryoConfig>> {
    // Use bounded, non-blocking, non-symlink regular-file reads so a FIFO or
    // special file at `cryo.toml` cannot block guarded CLI startup (Round 54 P2-6).
    let Some((bytes, _id)) = crate::persistence::read_regular_file_bounded(
        path,
        "cryo.toml",
        crate::persistence::MAX_CONFIG_FILE_BYTES,
    )?
    else {
        return Ok(None);
    };
    let contents = std::str::from_utf8(&bytes)
        .map_err(|e| anyhow::anyhow!("cryo.toml {} is not valid UTF-8: {e}", path.display()))?;
    let mut config: CryoConfig = toml::from_str(contents)?;
    if config.uses_legacy_providers() {
        eprintln!("{LEGACY_PROVIDERS_DEPRECATION_WARNING}");
        config.normalize_legacy_provider();
    }
    Ok(Some(config))
}

pub type PinnedConfigSnapshot = (CryoConfig, Vec<u8>, Option<(u64, u64)>, u32);

/// Deterministic `cryo.toml` UTF-8 or TOML parse failure, distinct from
/// transient filesystem I/O errors encountered while reading the file
/// (Round 84 P3-1).
#[derive(Debug)]
pub(crate) struct ConfigParseError(pub String);

impl std::fmt::Display for ConfigParseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ConfigParseError {}

#[cfg(test)]
thread_local! {
    /// One-shot fault injection forcing the next `load_config_in_pin` file read
    /// to fail with `EIO` even though `cryo.toml` is a valid regular file
    /// (Round 84 P3-1).
    pub(crate) static TEST_FORCE_NEXT_CONFIG_READ_EIO: std::cell::Cell<bool> =
        const { std::cell::Cell::new(false) };
}

/// Load `cryo.toml` strictly relative to a pinned chamber directory descriptor,
/// returning `(config, raw_bytes, file_id, mode)` or `Ok(None)` if absent
/// (Round 79 P2-16).
pub fn load_config_in_pin(
    dir_pin: &crate::lifecycle::ChamberDirPin,
) -> Result<Option<PinnedConfigSnapshot>> {
    #[cfg(test)]
    if TEST_FORCE_NEXT_CONFIG_READ_EIO.with(|f| f.replace(false)) {
        #[cfg(unix)]
        return Err(std::io::Error::from_raw_os_error(libc::EIO).into());
        #[cfg(not(unix))]
        return Err(std::io::Error::other("injected config read EIO").into());
    }
    let Some((bytes, file_id, mode)) = dir_pin.read_child_file_with_id_and_mode_bounded(
        "cryo.toml",
        crate::persistence::MAX_CONFIG_FILE_BYTES,
    )?
    else {
        return Ok(None);
    };
    let contents = std::str::from_utf8(&bytes).map_err(|e| {
        anyhow::Error::new(ConfigParseError(format!(
            "cryo.toml {} is not valid UTF-8: {e}",
            dir_pin.canonical_path().join("cryo.toml").display()
        )))
    })?;
    let mut config: CryoConfig = toml::from_str(contents)
        .map_err(|e| anyhow::Error::new(ConfigParseError(e.to_string())))?;
    if config.uses_legacy_providers() {
        eprintln!("{LEGACY_PROVIDERS_DEPRECATION_WARNING}");
        config.normalize_legacy_provider();
    }
    Ok(Some((config, bytes, file_id, mode)))
}

/// Atomically publish `cryo.toml` relative to a pinned chamber directory
/// descriptor via CAS against `prior` so concurrent edits or directory swaps
/// cannot be overwritten (Round 79 P2-16).
pub fn save_config_in_pin(
    dir_pin: &crate::lifecycle::ChamberDirPin,
    config: &CryoConfig,
    prior: crate::lifecycle::PinnedExpectedPrior<'_>,
    mode: u32,
) -> Result<bool> {
    let mut config = config.clone();
    config.normalize_legacy_provider();
    let toml = toml::to_string_pretty(&config)?;
    let max_bytes = crate::persistence::MAX_CONFIG_FILE_BYTES;
    if toml.len() as u64 > max_bytes {
        anyhow::bail!(
            "cryo.toml {} serialized size ({} bytes) exceeds {max_bytes}-byte safety limit; preserving previous file",
            dir_pin.canonical_path().join("cryo.toml").display(),
            toml.len()
        );
    }
    let published = dir_pin.publish_child_file_if_matches_with_sync(
        "cryo.toml",
        prior,
        toml.as_bytes(),
        mode,
        &crate::lifecycle::ChamberDirPin::sync_dir,
    )?;
    Ok(published.is_some())
}

pub fn save_config(path: &Path, config: &CryoConfig) -> Result<()> {
    let mut config = config.clone();
    config.normalize_legacy_provider();
    let toml = toml::to_string_pretty(&config)?;
    let max_bytes = crate::persistence::MAX_CONFIG_FILE_BYTES;
    if toml.len() as u64 > max_bytes {
        anyhow::bail!(
            "cryo.toml {} serialized size ({} bytes) exceeds {max_bytes}-byte safety limit; preserving previous file",
            path.display(),
            toml.len()
        );
    }
    crate::persistence::write_atomic(path, toml)?;
    Ok(())
}

#[cfg(test)]
#[path = "unit_tests/config.rs"]
mod tests;
