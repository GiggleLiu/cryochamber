//! Server-configured named worker agent profiles (`~/.config/cryo/cryohub-agents.toml`).
//!
//! Mirrors `hub::voice::config` (`cryohub-voice.toml`) for chamber coding-agent
//! workers: operators can define named `[[agents]]` profiles with custom
//! commands and server-side `[agents.env]` secrets in a `0600` config file so
//! the Agent Console offers curated, host-verified profiles instead of a
//! hardcoded runner list or per-chamber browser secret forms.
//!
//! When `cryohub-agents.toml` is absent (or `[[agents]]` is empty),
//! [`WorkerAgentHub::list_infos`] falls back to auto-discovering installed
//! runners on the hub's session `PATH` (`pi`, `agy`, `opencode`, `codex`, `kimi`).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};

use crate::agent::agent_program;
use crate::persistence::{read_regular_file_bounded, write_durable, MAX_CONFIG_FILE_BYTES};

const MAX_AGENT_ID_CHARS: usize = 64;
const MAX_AGENT_NAME_CHARS: usize = 120;

/// UI display order when synthesizing fallback entries from `PATH` auto-discovery.
const AUTO_DISCOVER_RUNNERS: &[&str] = &["pi", "agy", "opencode", "codex", "kimi"];

/// Reserved Cryochamber runtime environment variables that `[agents.env]`
/// profiles may never override.
const RESERVED_PROFILE_ENV_KEYS: &[&str] = &[
    "PATH",
    crate::CHAMBER_DIR_ENV,
    crate::HUB_SOCK_ENV,
    crate::SESSION_TOKEN_ENV,
];

fn is_false(v: &bool) -> bool {
    !*v
}

/// Non-secret metadata for a worker agent profile exposed to Owner clients
/// over `/api/config` and `/api/whoami`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkerAgentInfo {
    pub id: String,
    pub name: String,
    pub runner: String,
    #[serde(default)]
    pub default: bool,
    #[serde(default)]
    pub configured: bool,
}

/// Single `[[agents]]` entry in `cryohub-agents.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkerAgentProfileConfig {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub command: String,
    #[serde(default, skip_serializing_if = "is_false")]
    pub default: bool,
    /// Optional server-side environment variables injected at worker spawn
    /// time (never exposed over HTTP/SSE or persisted into SQLite).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
}

/// Top-level schema of `~/.config/cryo/cryohub-agents.toml` (mode `0600`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkerAgentsConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_agent: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub agents: Vec<WorkerAgentProfileConfig>,
}

/// Resolved execution command and secret environment for a chamber's `agent_cmd`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedWorkerAgent {
    /// Matched `[[agents]].id` when resolved from `cryohub-agents.toml`, or
    /// `None` when `spec` is a direct raw command string.
    pub profile_id: Option<String>,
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

fn sanitize_toml_parse_error(path: &Path, err: &toml::de::Error) -> anyhow::Error {
    // Strip source snippets so a syntax/type error near `[agents.env]` can
    // never echo API keys into logs or HTTP responses.
    let mut msg = err.message().to_string();
    if msg.len() > 200 {
        msg.truncate(200);
    }
    if msg.contains("sk-") || msg.contains("API_KEY") || msg.contains("SECRET") {
        msg = "invalid value or syntax (details redacted)".to_string();
    }
    anyhow::anyhow!("invalid TOML in {}: {msg}", path.display())
}

impl WorkerAgentsConfig {
    pub fn validate(&self) -> Result<()> {
        let mut seen_ids = HashSet::new();
        let mut flagged_default: Option<String> = None;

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
            if entry.default {
                if flagged_default.is_some() {
                    bail!("multiple [[agents]] entries have default = true in cryohub-agents.toml");
                }
                flagged_default = Some(id);
            }
        }

        if let Some(ref raw_default) = self.default_agent {
            let def = raw_default.trim();
            if def.is_empty() {
                bail!("default_agent in cryohub-agents.toml cannot be empty");
            }
            if !seen_ids.contains(def) {
                bail!(
                    "default_agent '{def}' in cryohub-agents.toml does not match any configured [[agents]] id"
                );
            }
            if let Some(ref flagged) = flagged_default {
                if flagged != def {
                    bail!(
                        "default_agent '{def}' conflicts with [[agents]] entry '{flagged}' having default = true in cryohub-agents.toml"
                    );
                }
            }
        }

        Ok(())
    }

    pub fn default_profile_id(&self) -> Option<&str> {
        if let Some(ref def) = self.default_agent {
            let trimmed = def.trim();
            if !trimmed.is_empty() {
                return Some(trimmed);
            }
        }
        if let Some(flagged) = self.agents.iter().find(|a| a.default) {
            return Some(flagged.id.trim());
        }
        self.agents.first().map(|a| a.id.trim())
    }

    pub fn find_profile(&self, id: &str) -> Option<&WorkerAgentProfileConfig> {
        let trimmed = id.trim();
        self.agents.iter().find(|a| a.id.trim() == trimmed)
    }

    pub fn list_infos(&self, active_default: Option<&str>) -> Vec<WorkerAgentInfo> {
        if self.agents.is_empty() {
            return Vec::new();
        }
        let chosen_default = active_default
            .map(str::trim)
            .filter(|id| !id.is_empty() && self.find_profile(id).is_some())
            .or_else(|| self.default_profile_id());
        self.agents
            .iter()
            .map(|entry| {
                let id = entry.id.trim().to_string();
                let name = entry
                    .name
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .unwrap_or_else(|| id.clone());
                let runner = runner_basename(entry.command.trim())
                    .unwrap_or_else(|_| entry.command.trim().to_string());
                let is_default = chosen_default == Some(id.as_str());
                WorkerAgentInfo {
                    id,
                    name,
                    runner,
                    default: is_default,
                    configured: true,
                }
            })
            .collect()
    }
}

pub fn load_worker_agents_config_at(path: &Path) -> Result<Option<WorkerAgentsConfig>> {
    let Some((bytes, _)) =
        read_regular_file_bounded(path, "cryohub-agents.toml", MAX_CONFIG_FILE_BYTES)
            .with_context(|| format!("reading {}", path.display()))?
    else {
        return Ok(None);
    };
    let text = std::str::from_utf8(&bytes)
        .map_err(|_| anyhow::anyhow!("{} is not valid UTF-8", path.display()))?;
    let cfg: WorkerAgentsConfig =
        toml::from_str(text).map_err(|err| sanitize_toml_parse_error(path, &err))?;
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

    /// Resolve a chamber `agent` value (either a configured profile `id` or a
    /// raw worker command) into its executable command and server-side env.
    pub fn resolve_spec(&self, spec: &str) -> Result<ResolvedWorkerAgent> {
        let trimmed = spec.trim();
        if trimmed.is_empty() {
            bail!("agent command is empty");
        }
        if let Some(cfg) = self.load_config()? {
            if let Some(profile) = cfg.find_profile(trimmed) {
                let env: HashMap<String, String> = profile
                    .env
                    .iter()
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect();
                return Ok(ResolvedWorkerAgent {
                    profile_id: Some(profile.id.trim().to_string()),
                    command: profile.command.trim().to_string(),
                    env,
                });
            }
        }
        Ok(ResolvedWorkerAgent {
            profile_id: None,
            command: trimmed.to_string(),
            env: HashMap::new(),
        })
    }

    /// Effective default worker agent ID/command, honoring `cryohub-agents.toml`'s
    /// configured default when `hub_default_agent` has not been explicitly
    /// overridden away from the built-in default.
    pub fn effective_default_agent(&self, hub_default_agent: &str) -> String {
        let trimmed = hub_default_agent.trim();
        if let Ok(Some(cfg)) = self.load_config() {
            if !cfg.agents.is_empty() {
                if cfg.find_profile(trimmed).is_some() {
                    return trimmed.to_string();
                }
                if trimmed.is_empty() || trimmed == crate::config::DEFAULT_AGENT {
                    if let Some(def_id) = cfg.default_profile_id() {
                        return def_id.to_string();
                    }
                }
            }
        }
        if trimmed.is_empty() {
            crate::config::default_agent()
        } else {
            trimmed.to_string()
        }
    }

    /// Non-secret worker agent catalog for Owner discovery (`/api/config`,
    /// `/api/whoami`). Uses configured `[[agents]]` when present; otherwise
    /// auto-discovers installed runners on `PATH` (falling back to all known
    /// runners if none are installed on `PATH`).
    pub fn list_infos(
        &self,
        hub_default_agent: &str,
        extra_bin_dir: Option<&Path>,
    ) -> Vec<WorkerAgentInfo> {
        let effective_default = self.effective_default_agent(hub_default_agent);
        if let Ok(Some(cfg)) = self.load_config() {
            if !cfg.agents.is_empty() {
                return cfg.list_infos(Some(&effective_default));
            }
        }

        let installed: Vec<&str> = AUTO_DISCOVER_RUNNERS
            .iter()
            .copied()
            .filter(|runner| {
                crate::lifecycle::validate_agent_command(runner, extra_bin_dir).is_ok()
            })
            .collect();
        let base_runners: &[&str] = if installed.is_empty() {
            AUTO_DISCOVER_RUNNERS
        } else {
            &installed
        };

        let mut infos: Vec<WorkerAgentInfo> = base_runners
            .iter()
            .map(|&runner| WorkerAgentInfo {
                id: runner.to_string(),
                name: runner.to_string(),
                runner: runner.to_string(),
                default: runner == effective_default,
                configured: false,
            })
            .collect();

        if !effective_default.is_empty() && !infos.iter().any(|a| a.id == effective_default) {
            let runner =
                runner_basename(&effective_default).unwrap_or_else(|_| effective_default.clone());
            infos.insert(
                0,
                WorkerAgentInfo {
                    id: effective_default.clone(),
                    name: effective_default,
                    runner,
                    default: true,
                    configured: false,
                },
            );
        }

        if !infos.is_empty() && !infos.iter().any(|a| a.default) {
            infos[0].default = true;
        }
        infos
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn worker_agents_config_parses_resolves_profiles_and_hides_secrets() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("cryohub-agents.toml");
        let cfg: WorkerAgentsConfig = toml::from_str(
            r#"
default_agent = "codex-fast"

[[agents]]
id = "codex-fast"
name = "Codex (GPT-5.5)"
command = "codex -m gpt-5.5"
[agents.env]
OPENAI_API_KEY = "sk-super-secret-openai"

[[agents]]
id = "pi-qwen"
name = "Pi (Qwen)"
command = "pi --provider dashscope --model qwen3-coder-plus"
[agents.env]
DASHSCOPE_API_KEY = "sk-super-secret-qwen"
"#,
        )
        .unwrap();
        save_worker_agents_config_at(&path, &cfg).unwrap();

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "cryohub-agents.toml must be written 0600");
        }

        let hub = WorkerAgentHub::with_config_path(path);
        assert_eq!(hub.effective_default_agent("pi"), "codex-fast");
        assert_eq!(hub.effective_default_agent("pi-qwen"), "pi-qwen");

        let resolved = hub.resolve_spec("codex-fast").unwrap();
        assert_eq!(resolved.profile_id.as_deref(), Some("codex-fast"));
        assert_eq!(resolved.command, "codex -m gpt-5.5");
        assert_eq!(
            resolved.env.get("OPENAI_API_KEY").map(String::as_str),
            Some("sk-super-secret-openai")
        );

        // Raw non-profile commands pass through untouched for backwards compatibility.
        let direct = hub.resolve_spec("agy --effort high").unwrap();
        assert_eq!(direct.profile_id, None);
        assert_eq!(direct.command, "agy --effort high");
        assert!(direct.env.is_empty());

        let infos = hub.list_infos("pi", None);
        assert_eq!(infos.len(), 2);
        assert_eq!(infos[0].id, "codex-fast");
        assert_eq!(infos[0].name, "Codex (GPT-5.5)");
        assert_eq!(infos[0].runner, "codex");
        assert!(infos[0].default);
        assert!(infos[0].configured);
        assert_eq!(infos[1].id, "pi-qwen");
        assert!(!infos[1].default);
        let serialized = serde_json::to_string(&infos).unwrap();
        assert!(!serialized.contains("sk-super-secret"));
    }

    #[test]
    fn worker_agents_validation_rejects_bad_entries_and_redacts_secrets() {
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

        // Unknown default_agent rejected
        let bad_default: WorkerAgentsConfig = toml::from_str(
            r#"
default_agent = "missing"
[[agents]]
id = "pi-main"
command = "pi"
"#,
        )
        .unwrap();
        assert!(bad_default.validate().is_err());

        // Syntax error near secret redacts the secret value
        let tmp = tempfile::tempdir().unwrap();
        let bad_path = tmp.path().join("cryohub-agents.toml");
        std::fs::write(
            &bad_path,
            "[[agents]]\nid = \"a\"\ncommand = \"pi\"\n[agents.env]\nOPENAI_API_KEY = \"sk-never-leak-me\" oops\n",
        )
        .unwrap();
        let load_err = load_worker_agents_config_at(&bad_path)
            .unwrap_err()
            .to_string();
        assert!(
            !load_err.contains("sk-never-leak-me"),
            "parse error must never leak secrets: {load_err}"
        );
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
        let infos = hub.list_infos("codex", Some(tmp.path()));
        assert!(infos
            .iter()
            .any(|a| a.id == "codex" && a.default && !a.configured));
    }
}
