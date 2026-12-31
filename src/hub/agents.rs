//! Server-configured named worker agent profiles (`~/.config/cryo/cryohub-agents.toml`).
//!
//! Mirrors `hub::voice::config` (`cryohub-voice.toml`) for chamber coding-agent
//! workers: operators can define named `[[agents]]` profiles with custom
//! commands and server-side `[agents.env]` secrets in a `0600` config file so
//! the Agent Console offers curated, host-verified profiles instead of a
//! hardcoded runner list or per-chamber browser secret forms.
//!
//! Persisted chamber and host references to configured profiles use the
//! canonical `profile:<id>` prefix so deleting a profile fails closed instead
//! of falling back to an unrelated raw executable, and adding a profile never
//! hijacks existing raw-command chambers.
//!
//! When `cryohub-agents.toml` is absent (or `[[agents]]` is empty),
//! [`WorkerAgentHub::discover`] falls back to auto-discovering installed
//! runners on the hub's session `PATH` (`pi`, `agy`, `opencode`, `codex`, `kimi`).
//! When `cryohub-agents.toml` exists but fails to parse or validate, discovery
//! surfaces a sanitized error instead of advertising misleading fallback choices.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};

use crate::agent::agent_program;
use crate::persistence::{
    read_regular_file_bounded_with_id_and_mode, write_durable, MAX_CONFIG_FILE_BYTES,
};

const MAX_AGENT_ID_CHARS: usize = 64;
const MAX_AGENT_NAME_CHARS: usize = 120;

/// Canonical wire and storage prefix distinguishing a configured worker profile
/// reference (`profile:<id>`) from a raw worker command string.
pub const WORKER_PROFILE_PREFIX: &str = "profile:";

/// UI display order when synthesizing fallback entries from `PATH` auto-discovery.
pub(crate) const AUTO_DISCOVER_RUNNERS: &[&str] = &["pi", "agy", "opencode", "codex", "kimi"];

/// Reserved Cryochamber runtime environment variables that `[agents.env]`
/// profiles may never override.
const RESERVED_PROFILE_ENV_KEYS: &[&str] = &[
    "PATH",
    crate::CHAMBER_DIR_ENV,
    crate::HUB_SOCK_ENV,
    crate::SESSION_TOKEN_ENV,
];

/// Format a configured profile `id` into its canonical wire/storage spec (`profile:<id>`).
pub fn format_profile_spec(id: &str) -> String {
    format!("{WORKER_PROFILE_PREFIX}{}", id.trim())
}

/// Extract the bare profile `id` when `spec` uses the canonical `profile:<id>` prefix.
pub fn parse_profile_spec(spec: &str) -> Option<&str> {
    spec.trim().strip_prefix(WORKER_PROFILE_PREFIX)
}

/// Non-secret metadata for a worker agent profile exposed to Owner clients
/// over `/api/whoami`. List order defines priority.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkerAgentInfo {
    /// Canonical selection value (`profile:<id>` for configured profiles; raw
    /// executable/command for auto-discovered runners).
    pub id: String,
    pub name: String,
    pub runner: String,
    #[serde(default)]
    pub configured: bool,
}

/// Result of Owner-facing worker agent discovery (`/api/whoami`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkerAgentCatalog {
    pub agents: Vec<WorkerAgentInfo>,
    /// Sanitized error when `cryohub-agents.toml` exists on disk but could not
    /// be loaded or validated. When `Some`, `agents` is empty rather than
    /// advertising misleading fallback runners.
    pub error: Option<String>,
}

/// Single `[[agents]]` entry in `cryohub-agents.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkerAgentProfileConfig {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub command: String,
    /// Ignored legacy flag accepted on deserialize so existing configs stay valid.
    #[serde(default, skip_serializing, rename = "default")]
    pub legacy_default: bool,
    /// Optional server-side environment variables injected at worker spawn
    /// time (never exposed over HTTP/SSE or persisted into SQLite).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
}

/// Top-level schema of `~/.config/cryo/cryohub-agents.toml` (mode `0600`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkerAgentsConfig {
    /// Ignored legacy key accepted on deserialize so existing configs stay valid.
    #[serde(default, skip_serializing, rename = "default_agent")]
    pub legacy_default_agent: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub agents: Vec<WorkerAgentProfileConfig>,
}

/// Resolved execution command, canonical storage spec, and secret environment
/// for a chamber's `agent_cmd` or host default.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedWorkerAgent {
    /// Matched `[[agents]].id` when resolved from `cryohub-agents.toml`, or
    /// `None` when the spec is a direct raw command string.
    pub profile_id: Option<String>,
    /// Canonical value to persist (`profile:<id>` for profiles; raw command otherwise).
    pub canonical_spec: String,
    pub command: String,
    pub env: HashMap<String, String>,
}

fn validate_profile_id(raw: &str) -> Result<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        bail!("worker agent id in cryohub-agents.toml cannot be empty");
    }
    if trimmed.len() > MAX_AGENT_ID_CHARS {
        bail!("worker agent id in cryohub-agents.toml exceeds {MAX_AGENT_ID_CHARS} characters");
    }
    if !trimmed
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    {
        bail!(
            "worker agent id '{trimmed}' in cryohub-agents.toml may only contain ASCII letters, digits, '.', '_', and '-'"
        );
    }
    Ok(trimmed.to_string())
}

fn runner_basename(command: &str) -> Result<String> {
    let program = agent_program(command)?;
    let base = program.rsplit('/').next().unwrap_or(&program).trim();
    if base.is_empty() {
        bail!("worker agent command executable is empty");
    }
    Ok(base.to_string())
}

fn is_cwd_relative_program(program: &str) -> bool {
    (program.contains('/') || program.contains(std::path::MAIN_SEPARATOR))
        && !Path::new(program).is_absolute()
}

fn resolved_from_profile(profile: &WorkerAgentProfileConfig) -> ResolvedWorkerAgent {
    let id = profile.id.trim().to_string();
    let env: HashMap<String, String> = profile
        .env
        .iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    ResolvedWorkerAgent {
        canonical_spec: format_profile_spec(&id),
        profile_id: Some(id),
        command: profile.command.trim().to_string(),
        env,
    }
}

/// Validate that a resolved worker agent's executable exists and—for host-wide
/// configured profiles—does not depend on the invoking process's working
/// directory or a relative `PATH` entry.
pub fn validate_resolved_executable(
    resolved: &ResolvedWorkerAgent,
    chamber_dir: Option<&Path>,
    extra_bin_dir: Option<&Path>,
    path_env: Option<&OsStr>,
) -> Result<()> {
    if let Some(ref pid) = resolved.profile_id {
        let exec = crate::lifecycle::resolve_agent_executable_in_path(
            &resolved.command,
            extra_bin_dir,
            path_env,
        )?;
        if exec.cwd_dependent {
            bail!(
                "worker agent profile '{pid}' command '{}' resolves via a relative PATH or working directory; use an absolute path in cryohub-agents.toml",
                resolved.command
            );
        }
        return Ok(());
    }
    match chamber_dir {
        Some(dir) => {
            crate::lifecycle::validate_agent_command_in_dir(dir, &resolved.command, extra_bin_dir)
        }
        None => crate::lifecycle::validate_agent_command(&resolved.command, extra_bin_dir),
    }
}

/// Apply per-chamber [`crate::config::ProviderConfig`] CLI flags (such as
/// `pi --provider <name> [--model <model>]`) onto a resolved profile command
/// at wake time without losing the saved `profile:<id>` reference in SQLite.
pub fn apply_provider_cli_args_to_command(
    base_cmd: &str,
    provider: &crate::config::ProviderConfig,
) -> Result<String> {
    let mut cmd = base_cmd.trim().to_string();
    let runner = runner_basename(&cmd)?;
    if runner == "pi" && !provider.name.trim().is_empty() {
        cmd.push_str(" --provider ");
        cmd.push_str(&shell_words::quote(provider.name.trim()));
        if let Some(ref model) = provider.model {
            let trimmed_model = model.trim();
            if !trimmed_model.is_empty() {
                cmd.push_str(" --model ");
                cmd.push_str(&shell_words::quote(trimmed_model));
            }
        }
    }
    Ok(cmd)
}

impl WorkerAgentsConfig {
    pub fn validate(&self) -> Result<()> {
        let mut seen_ids = HashSet::new();

        for entry in &self.agents {
            let id = validate_profile_id(&entry.id)?;
            if !seen_ids.insert(id.clone()) {
                bail!("duplicate worker agent id '{id}' in cryohub-agents.toml");
            }
            if let Some(ref name) = entry.name {
                if name.trim().chars().count() > MAX_AGENT_NAME_CHARS {
                    bail!(
                        "worker agent '{id}' display name exceeds {MAX_AGENT_NAME_CHARS} characters"
                    );
                }
            }
            let cmd = entry.command.trim();
            if cmd.is_empty() {
                bail!("worker agent '{id}' in cryohub-agents.toml has an empty command");
            }
            let program = agent_program(cmd).with_context(|| {
                format!("worker agent '{id}' in cryohub-agents.toml has an invalid command")
            })?;
            if is_cwd_relative_program(&program) {
                bail!(
                    "worker agent '{id}' command '{program}' in cryohub-agents.toml must be an absolute path or a bare executable name on PATH"
                );
            }
            runner_basename(cmd).with_context(|| {
                format!("worker agent '{id}' in cryohub-agents.toml has an invalid command")
            })?;
            for key in entry.env.keys() {
                if key.is_empty() || key.contains('=') || key.contains('\0') {
                    bail!(
                        "worker agent '{id}' in cryohub-agents.toml contains an invalid env variable name"
                    );
                }
                if RESERVED_PROFILE_ENV_KEYS.contains(&key.as_str()) {
                    bail!(
                        "worker agent '{id}' in cryohub-agents.toml may not override reserved env variable '{key}'"
                    );
                }
            }
        }

        Ok(())
    }

    pub fn find_profile(&self, id: &str) -> Option<&WorkerAgentProfileConfig> {
        let trimmed = id.trim();
        self.agents.iter().find(|a| a.id.trim() == trimmed)
    }

    /// Build non-secret [`WorkerAgentInfo`] entries in config list order.
    pub fn list_infos(&self) -> Vec<WorkerAgentInfo> {
        self.agents
            .iter()
            .map(|entry| {
                let raw_id = entry.id.trim();
                let name = entry
                    .name
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .unwrap_or_else(|| raw_id.to_string());
                let runner = runner_basename(entry.command.trim())
                    .unwrap_or_else(|_| entry.command.trim().to_string());
                WorkerAgentInfo {
                    id: format_profile_spec(raw_id),
                    name,
                    runner,
                    configured: true,
                }
            })
            .collect()
    }
}

pub fn load_worker_agents_config_at(path: &Path) -> Result<Option<WorkerAgentsConfig>> {
    let Some((bytes, _id, mode)) = read_regular_file_bounded_with_id_and_mode(
        path,
        "cryohub-agents.toml",
        MAX_CONFIG_FILE_BYTES,
    )
    .with_context(|| format!("reading {}", path.display()))?
    else {
        return Ok(None);
    };
    #[cfg(unix)]
    if let Some(mode) = mode {
        if mode & 0o022 != 0 {
            bail!(
                "refusing to load {}: file mode {:04o} is group/world-writable; run `chmod 600 {}`",
                path.display(),
                mode,
                path.display()
            );
        }
        if mode & 0o044 != 0 {
            eprintln!(
                "Warning: {} has mode {:04o}; recommend `chmod 600 {}` to protect worker agent API keys.",
                path.display(),
                mode,
                path.display()
            );
        }
    }
    #[cfg(not(unix))]
    let _ = mode;

    let text = std::str::from_utf8(&bytes)
        .map_err(|_| anyhow::anyhow!("{} is not valid UTF-8", path.display()))?;
    let cfg: WorkerAgentsConfig = toml::from_str(text).map_err(|e| {
        let line_hint = e
            .span()
            .map(|span| {
                let line_no = text[..span.start.min(text.len())]
                    .bytes()
                    .filter(|&b| b == b'\n')
                    .count()
                    + 1;
                format!(" near line {line_no}")
            })
            .unwrap_or_default();
        // Fixed diagnostic: serde/toml error messages can echo offending raw
        // values (e.g. unquoted numeric credentials in `[agents.env]`).
        anyhow::anyhow!(
            "invalid TOML syntax or field type in {}{} (details omitted to avoid exposing secrets)",
            path.display(),
            line_hint
        )
    })?;
    cfg.validate()
        .with_context(|| format!("validating {}", path.display()))?;
    Ok(Some(cfg))
}

pub fn save_worker_agents_config_at(path: &Path, cfg: &WorkerAgentsConfig) -> Result<()> {
    cfg.validate()?;
    let serialized = toml::to_string_pretty(cfg)?;
    if serialized.len() as u64 > MAX_CONFIG_FILE_BYTES {
        bail!(
            "refusing to write worker agent config {}: serialized size ({} bytes) exceeds maximum allowed ({} bytes)",
            path.display(),
            serialized.len(),
            MAX_CONFIG_FILE_BYTES
        );
    }
    write_durable(path, serialized).with_context(|| format!("writing {}", path.display()))?;
    Ok(())
}

#[derive(Debug, Clone)]
enum WorkerAgentSource {
    HostDefaultPath,
    ExplicitPath(PathBuf),
    Static(WorkerAgentsConfig),
    Disabled,
}

/// Shared registry for resolving server-configured worker agent profiles and
/// advertising non-secret profile metadata to Owner clients.
#[derive(Debug, Clone)]
pub struct WorkerAgentHub {
    source: WorkerAgentSource,
}

impl Default for WorkerAgentHub {
    fn default() -> Self {
        Self::new()
    }
}

impl WorkerAgentHub {
    /// Dynamically read `~/.config/cryo/cryohub-agents.toml` (respecting `XDG_CONFIG_HOME`).
    pub fn new() -> Self {
        Self {
            source: WorkerAgentSource::HostDefaultPath,
        }
    }

    /// Isolated mode that never reads host config files (useful in unit tests).
    pub fn disabled() -> Self {
        Self {
            source: WorkerAgentSource::Disabled,
        }
    }

    /// Read profiles from an explicit `cryohub-agents.toml` path.
    pub fn with_config_path(path: PathBuf) -> Self {
        Self {
            source: WorkerAgentSource::ExplicitPath(path),
        }
    }

    /// Use an in-memory [`WorkerAgentsConfig`] directly (deterministic tests).
    pub fn with_static_config(cfg: WorkerAgentsConfig) -> Self {
        Self {
            source: WorkerAgentSource::Static(cfg),
        }
    }

    pub fn load_config(&self) -> Result<Option<WorkerAgentsConfig>> {
        match &self.source {
            WorkerAgentSource::HostDefaultPath => {
                let path = crate::hub::paths::hub_agents_config_path();
                load_worker_agents_config_at(&path)
            }
            WorkerAgentSource::ExplicitPath(path) => load_worker_agents_config_at(path),
            WorkerAgentSource::Static(cfg) => {
                cfg.validate()?;
                Ok(Some(cfg.clone()))
            }
            WorkerAgentSource::Disabled => Ok(None),
        }
    }

    /// Resolve a user/API/CLI worker agent selection at creation or update time.
    ///
    /// - `profile:<id>` requires `<id>` to exist in `cryohub-agents.toml`.
    /// - A bare `<id>` matching a configured profile resolves to that profile
    ///   and canonicalizes to `profile:<id>` for persistence.
    /// - Anything else passes through as a raw command (`profile_id: None`).
    pub fn resolve_input_spec(&self, spec: &str) -> Result<ResolvedWorkerAgent> {
        let trimmed = spec.trim();
        if trimmed.is_empty() {
            bail!("agent command is empty");
        }
        let cfg = self.load_config()?;
        if let Some(id_part) = parse_profile_spec(trimmed) {
            let id_trimmed = id_part.trim();
            if id_trimmed.is_empty() {
                bail!("worker agent profile reference '{trimmed}' is missing a profile id");
            }
            if let Some(profile) = cfg.as_ref().and_then(|c| c.find_profile(id_trimmed)) {
                return Ok(resolved_from_profile(profile));
            }
            bail!("worker agent profile '{id_trimmed}' is not defined in cryohub-agents.toml");
        }
        if let Some(profile) = cfg.as_ref().and_then(|c| c.find_profile(trimmed)) {
            return Ok(resolved_from_profile(profile));
        }
        Ok(ResolvedWorkerAgent {
            profile_id: None,
            canonical_spec: trimmed.to_string(),
            command: trimmed.to_string(),
            env: HashMap::new(),
        })
    }

    /// Resolve an already-persisted chamber `agent_cmd` or host `default_agent`.
    ///
    /// - `profile:<id>` MUST resolve against `cryohub-agents.toml` and fails
    ///   closed if the profile was removed or renamed (never falling back to
    ///   executing `<id>` as a raw binary).
    /// - Unprefixed strings are treated strictly as raw commands without
    ///   consulting `cryohub-agents.toml` (so adding a profile named `agy` or
    ///   `pi` never hijacks existing raw-command chambers).
    pub fn resolve_persisted_spec(&self, saved: &str) -> Result<ResolvedWorkerAgent> {
        let trimmed = saved.trim();
        if trimmed.is_empty() {
            bail!("agent command is empty");
        }
        if let Some(id_part) = parse_profile_spec(trimmed) {
            let id_trimmed = id_part.trim();
            if id_trimmed.is_empty() {
                bail!("worker agent profile reference '{trimmed}' is missing a profile id");
            }
            let cfg = self.load_config()?;
            if let Some(profile) = cfg.as_ref().and_then(|c| c.find_profile(id_trimmed)) {
                return Ok(resolved_from_profile(profile));
            }
            bail!("worker agent profile '{id_trimmed}' is not defined in cryohub-agents.toml");
        }
        Ok(ResolvedWorkerAgent {
            profile_id: None,
            canonical_spec: trimmed.to_string(),
            command: trimmed.to_string(),
            env: HashMap::new(),
        })
    }

    /// Whether a built-in runner is executable from an absolute `PATH` (or
    /// absolute `extra_bin_dir`) entry, excluding cwd-relative entries such as
    /// `.` so auto-discovered runners stay valid inside every chamber dir.
    fn is_discoverable_runner(runner: &str, extra_bin_dir: Option<&Path>) -> bool {
        let abs_extra = extra_bin_dir.filter(|p| p.is_absolute());
        let abs_path = std::env::var_os("PATH").and_then(|raw| {
            let dirs: Vec<PathBuf> = std::env::split_paths(&raw)
                .filter(|d| d.is_absolute())
                .collect();
            (!dirs.is_empty())
                .then(|| std::env::join_paths(dirs).ok())
                .flatten()
        });
        crate::lifecycle::resolve_agent_executable_in_path(runner, abs_extra, abs_path.as_deref())
            .is_ok()
    }

    /// Initial worker agent spec for a newly created chamber when the caller
    /// does not specify an agent: first entry in `cryohub-agents.toml`, else
    /// optional test fallback override, else first installed runner on `PATH`
    /// (`pi`, `agy`, `opencode`, `codex`, `kimi`), else `"pi"`. Fails closed
    /// when `cryohub-agents.toml` exists on disk but fails to load/validate.
    pub fn initial_agent_spec(
        &self,
        extra_bin_dir: Option<&Path>,
        fallback_override: Option<&str>,
    ) -> Result<String> {
        if let Some(cfg) = self.load_config()? {
            if let Some(first) = cfg.agents.first() {
                return Ok(format_profile_spec(&first.id));
            }
        }
        if let Some(fallback) = fallback_override.map(str::trim).filter(|s| !s.is_empty()) {
            return Ok(fallback.to_string());
        }
        if let Some(&runner) = AUTO_DISCOVER_RUNNERS
            .iter()
            .find(|runner| Self::is_discoverable_runner(runner, extra_bin_dir))
        {
            return Ok(runner.to_string());
        }
        Ok(crate::config::default_agent())
    }

    /// Non-secret worker agent discovery for Owner clients (`/api/whoami`).
    ///
    /// - Configured `cryohub-agents.toml` with `[[agents]]`: returns configured
    ///   profiles (`profile:<id>`) in list order.
    /// - Absent (or empty) `cryohub-agents.toml`: auto-discovers installed
    ///   runners on `PATH`.
    /// - Invalid `cryohub-agents.toml`: returns an empty list plus a sanitized
    ///   `error` instead of advertising misleading fallback runners.
    pub fn discover(&self, extra_bin_dir: Option<&Path>) -> WorkerAgentCatalog {
        match self.load_config() {
            Ok(Some(cfg)) if !cfg.agents.is_empty() => WorkerAgentCatalog {
                agents: cfg.list_infos(),
                error: None,
            },
            Ok(_) => {
                let installed: Vec<&str> = AUTO_DISCOVER_RUNNERS
                    .iter()
                    .copied()
                    .filter(|runner| Self::is_discoverable_runner(runner, extra_bin_dir))
                    .collect();
                let base_runners: &[&str] = if installed.is_empty() {
                    AUTO_DISCOVER_RUNNERS
                } else {
                    &installed
                };
                let infos = base_runners
                    .iter()
                    .map(|&runner| WorkerAgentInfo {
                        id: runner.to_string(),
                        name: runner.to_string(),
                        runner: runner.to_string(),
                        configured: false,
                    })
                    .collect();
                WorkerAgentCatalog {
                    agents: infos,
                    error: None,
                }
            }
            Err(err) => WorkerAgentCatalog {
                agents: Vec::new(),
                error: Some(format!("{err:#}")),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn worker_agents_config_parses_resolves_profiles_and_hides_secrets() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("cryohub-agents.toml");
        // Legacy `default_agent` / `default` keys are tolerated on deserialize and never written back.
        let cfg: WorkerAgentsConfig = toml::from_str(
            r#"
default_agent = "pi"

[[agents]]
id = "codex-fast"
name = "Codex (GPT-5.5)"
command = "codex -m gpt-5.5"
[agents.env]
OPENAI_API_KEY = "sk-super-secret-openai"

[[agents]]
id = "pi"
name = "Pi Custom"
command = "pi --provider dashscope --model qwen3-coder-plus"
default = true
[agents.env]
DASHSCOPE_API_KEY = "sk-super-secret-qwen"
"#,
        )
        .unwrap();
        save_worker_agents_config_at(&path, &cfg).unwrap();
        let saved_text = std::fs::read_to_string(&path).unwrap();
        assert!(!saved_text.contains("default_agent"));
        assert!(!saved_text.contains("default ="));

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "cryohub-agents.toml must be written 0600");
        }

        let hub = WorkerAgentHub::with_config_path(path);
        // First configured entry wins by list order (ignores legacy default_agent/default).
        assert_eq!(
            hub.initial_agent_spec(None, None).unwrap(),
            "profile:codex-fast"
        );

        // Input selection canonicalizes bare profile IDs to profile:<id>.
        let resolved = hub.resolve_input_spec("codex-fast").unwrap();
        assert_eq!(resolved.profile_id.as_deref(), Some("codex-fast"));
        assert_eq!(resolved.canonical_spec, "profile:codex-fast");
        assert_eq!(resolved.command, "codex -m gpt-5.5");
        assert_eq!(
            resolved.env.get("OPENAI_API_KEY").map(String::as_str),
            Some("sk-super-secret-openai")
        );

        // Persisted profile:<id> resolves profile; missing profile fails closed!
        let persisted = hub.resolve_persisted_spec("profile:codex-fast").unwrap();
        assert_eq!(persisted.profile_id.as_deref(), Some("codex-fast"));
        let missing_err = hub
            .resolve_persisted_spec("profile:deleted-agy")
            .unwrap_err()
            .to_string();
        assert!(missing_err.contains("deleted-agy"));

        // Persisted raw command ("pi") is NEVER hijacked by a profile named "pi".
        let raw_pi = hub.resolve_persisted_spec("pi").unwrap();
        assert_eq!(raw_pi.profile_id, None);
        assert_eq!(raw_pi.canonical_spec, "pi");
        assert_eq!(raw_pi.command, "pi");
        assert!(raw_pi.env.is_empty());

        // Discovery preserves list order and never exposes secrets.
        let catalog = hub.discover(None);
        assert_eq!(catalog.error, None);
        assert_eq!(catalog.agents.len(), 2);
        assert_eq!(catalog.agents[0].id, "profile:codex-fast");
        assert_eq!(catalog.agents[0].name, "Codex (GPT-5.5)");
        assert_eq!(catalog.agents[0].runner, "codex");
        assert!(catalog.agents[0].configured);
        assert_eq!(catalog.agents[1].id, "profile:pi");
        let serialized = serde_json::to_string(&catalog.agents).unwrap();
        assert!(!serialized.contains("sk-super-secret"));
    }

    #[test]
    fn worker_agents_validation_rejects_bad_entries_permissions_and_omits_values() {
        // Duplicate IDs rejected
        let dup: WorkerAgentsConfig = toml::from_str(
            r#"
[[agents]]
id = "a"
command = "pi"
[[agents]]
id = "a"
command = "codex"
"#,
        )
        .unwrap();
        assert!(dup.validate().is_err());

        // Relative command path rejected
        let rel: WorkerAgentsConfig = toml::from_str(
            r#"
[[agents]]
id = "rel"
command = "./worker --flag"
"#,
        )
        .unwrap();
        assert!(rel
            .validate()
            .unwrap_err()
            .to_string()
            .contains("absolute path"));

        // Reserved env keys rejected
        let reserved: WorkerAgentsConfig = toml::from_str(
            r#"
[[agents]]
id = "bad-env"
command = "pi"
[agents.env]
CRYO_SESSION_TOKEN = "forged"
"#,
        )
        .unwrap();
        let err = reserved.validate().unwrap_err().to_string();
        assert!(err.contains("CRYO_SESSION_TOKEN"));
        assert!(!err.contains("forged"));

        // Unquoted numeric credential & multi-byte UTF-8 never leak or panic
        let tmp = tempfile::tempdir().unwrap();
        let bad_path = tmp.path().join("cryohub-agents.toml");
        let utf8_pad = "中文".repeat(80);
        write_durable(
            &bad_path,
            format!(
                "# {utf8_pad}\n[[agents]]\nid = \"a\"\ncommand = \"pi\"\n[agents.env]\nOPENAI_API_KEY = 98765432101234\n"
            ),
        )
        .unwrap();
        let load_err = load_worker_agents_config_at(&bad_path)
            .unwrap_err()
            .to_string();
        assert!(
            !load_err.contains("98765432101234"),
            "parse error must never leak offending numeric credentials: {load_err}"
        );
        assert!(
            load_err.contains("near line"),
            "expected line hint: {load_err}"
        );

        // Invalid catalog reports error instead of advertising fallback PATH runners
        let bad_hub = WorkerAgentHub::with_config_path(bad_path.clone());
        let bad_catalog = bad_hub.discover(None);
        assert!(bad_catalog.agents.is_empty());
        assert!(bad_catalog
            .error
            .as_deref()
            .is_some_and(|msg| msg.contains("invalid TOML") && !msg.contains("98765432101234")));
        // initial_agent_spec also fails closed on invalid cryohub-agents.toml
        assert!(bad_hub.initial_agent_spec(None, None).is_err());

        // Group/world-writable file rejected on Unix
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let writable_path = tmp.path().join("writable-agents.toml");
            write_durable(
                &writable_path,
                "[[agents]]\nid = \"ok\"\ncommand = \"pi\"\n",
            )
            .unwrap();
            std::fs::set_permissions(&writable_path, std::fs::Permissions::from_mode(0o664))
                .unwrap();
            let perm_err = load_worker_agents_config_at(&writable_path)
                .unwrap_err()
                .to_string();
            assert!(
                perm_err.contains("group/world-writable"),
                "expected writable-mode rejection: {perm_err}"
            );
            std::fs::set_permissions(&writable_path, std::fs::Permissions::from_mode(0o600))
                .unwrap();
            assert!(load_worker_agents_config_at(&writable_path)
                .unwrap()
                .is_some());
        }
    }

    #[test]
    fn disabled_or_absent_config_auto_discovers_installed_path_runners() {
        let tmp = tempfile::tempdir().unwrap();
        let fake_codex = tmp.path().join("codex");
        std::fs::write(&fake_codex, "#!/bin/sh\nexit 0\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&fake_codex, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let hub = WorkerAgentHub::disabled();
        let catalog = hub.discover(Some(tmp.path()));
        assert_eq!(catalog.error, None);
        assert!(catalog
            .agents
            .iter()
            .any(|a| a.id == "codex" && !a.configured));
        // Relative extra_bin_dir must NOT be treated as a cwd-independent runner.
        assert!(!WorkerAgentHub::is_discoverable_runner(
            "definitely-not-a-real-runner",
            Some(Path::new("."))
        ));
    }

    #[test]
    fn voice_and_worker_priority_order_matches_setup() {
        assert_eq!(
            crate::hub::setup::KNOWN_AGENT_RUNNERS,
            AUTO_DISCOVER_RUNNERS
        );
    }
}
