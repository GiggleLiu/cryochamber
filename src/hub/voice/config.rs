//! Host-local configuration for the Cryohub voice gateway.
//!
//! Stored in `~/.config/cryo/cryohub-voice.toml` (mode `0600`), separate from
//! `cryohub.toml` so API keys stay owner-only and never appear in any HTTP
//! payload or chamber config.

use std::collections::HashSet;
use std::path::Path;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

pub const DEFAULT_DOUBAO_WS_URL: &str = "wss://openspeech.bytedance.com/api/v3/seedrealtime";
pub const DEFAULT_DOUBAO_MODEL: &str = "1.3.0.0";
pub const DEFAULT_DOUBAO_VOICE: &str = "zh_female_vv_jupiter_bigtts";
pub const DEFAULT_QWEN_WS_URL: &str = "wss://dashscope.aliyuncs.com/api-ws/v1/realtime";
pub const DEFAULT_QWEN_MODEL: &str = "qwen3.5-omni-plus-realtime";
pub const DEFAULT_QWEN_VOICE: &str = "Jennifer";
pub const DEFAULT_QWEN_TRANSCRIPTION_MODEL: &str = "qwen3-asr-flash-realtime";
pub const DEFAULT_QWEN_VAD_TYPE: &str = "semantic_vad";
pub const DEFAULT_QWEN_VAD_THRESHOLD: &str = "0.5";
pub const DEFAULT_QWEN_SILENCE_MS: u64 = 800;
pub const DEFAULT_VISITOR_CALL_SECS: u64 = 900;
pub const DEFAULT_COLLABORATOR_CALL_SECS: u64 = 3600;
pub const DEFAULT_SEARCH_TIMEOUT_SECS: u64 = 8;
pub const DEFAULT_SUMMARIZER_TIMEOUT_SECS: u64 = 15;
pub const DEFAULT_OUTBOUND_RING_TIMEOUT_SECS: u64 = 90;
pub const DEFAULT_OUTBOUND_MIN_INTERVAL_SECS: u64 = 300;

/// Non-secret metadata for a configured voice agent exposed to clients over
/// `/api/whoami`, `POST .../voice/ticket`, and voice WebSocket `ready` frames.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VoiceAgentInfo {
    pub id: String,
    pub name: String,
    pub provider: String,
    #[serde(default)]
    pub languages: Vec<String>,
    #[serde(default)]
    pub default: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VoiceConfig {
    #[serde(default = "default_provider")]
    pub provider: String,
    /// Optional default voice agent ID when `[[agents]]` is configured.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_agent: Option<String>,
    #[serde(default, skip_serializing_if = "OpeningConfig::is_empty")]
    pub opening: OpeningConfig,
    /// Maximum call duration in seconds for `visitor` invite links (0 = no cap).
    #[serde(default = "default_visitor_call_secs")]
    pub max_visitor_call_secs: u64,
    /// Maximum call duration in seconds for `collaborator` invites (0 = no cap).
    #[serde(default = "default_collaborator_call_secs")]
    pub max_collaborator_call_secs: u64,
    #[serde(default)]
    pub doubao: Option<DoubaoVoiceConfig>,
    #[serde(default)]
    pub qwen: Option<QwenVoiceConfig>,
    /// Optional list of named voice agents and their supported languages.
    /// When empty, Cryohub synthesizes a single agent from `provider` plus
    /// `[doubao]` or `[qwen]` for backwards compatibility.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub agents: Vec<VoiceAgentConfig>,
    #[serde(default)]
    pub search: SearchConfig,
    #[serde(default)]
    pub summarizer: Option<SummarizerConfig>,
    #[serde(default)]
    pub outbound_calls: OutboundCallConfig,
}

impl Default for VoiceConfig {
    fn default() -> Self {
        Self {
            provider: default_provider(),
            default_agent: None,
            opening: OpeningConfig::default(),
            max_visitor_call_secs: default_visitor_call_secs(),
            max_collaborator_call_secs: default_collaborator_call_secs(),
            doubao: None,
            qwen: None,
            agents: Vec::new(),
            search: SearchConfig::default(),
            summarizer: None,
            outbound_calls: OutboundCallConfig::default(),
        }
    }
}

/// Optional host-wide or per-agent opening lines. An explicitly blank line means listen first.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpeningConfig {
    pub inbound: Option<String>,
    pub owner: Option<String>,
    pub guest: Option<String>,
    pub outbound: Option<String>,
}

impl OpeningConfig {
    fn is_empty(&self) -> bool {
        self == &Self::default()
    }

    /// Overlay this opening config on top of `base`: fields explicitly set on
    /// `self` win (including `Some("")` to listen first), while `None` fields
    /// inherit from `base`.
    pub fn merged_over(&self, base: &OpeningConfig) -> OpeningConfig {
        OpeningConfig {
            inbound: self.inbound.clone().or_else(|| base.inbound.clone()),
            owner: self.owner.clone().or_else(|| base.owner.clone()),
            guest: self.guest.clone().or_else(|| base.guest.clone()),
            outbound: self.outbound.clone().or_else(|| base.outbound.clone()),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DoubaoAgentOverrides {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ws_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub voice: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speed: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub loudness: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enable_websearch: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub volc_websearch_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub volc_websearch_api_key: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct QwenAgentOverrides {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ws_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub voice: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transcription_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vad_type: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "read_opt_threshold"
    )]
    pub vad_threshold: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub silence_duration_ms: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VoiceAgentConfig {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub provider: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub languages: Vec<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub default: bool,
    #[serde(default, skip_serializing_if = "OpeningConfig::is_empty")]
    pub opening: OpeningConfig,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ws_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub voice: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub doubao: Option<DoubaoAgentOverrides>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub qwen: Option<QwenAgentOverrides>,
}

fn is_false(v: &bool) -> bool {
    !*v
}

pub(super) enum ActiveProvider<'a> {
    Doubao(&'a DoubaoVoiceConfig),
    Qwen(&'a QwenVoiceConfig),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum ResolvedProviderConfig {
    Doubao(DoubaoVoiceConfig),
    Qwen(QwenVoiceConfig),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ResolvedVoiceAgent {
    pub info: VoiceAgentInfo,
    pub provider: ResolvedProviderConfig,
    pub opening: OpeningConfig,
}

impl VoiceConfig {
    pub fn is_configured(&self) -> bool {
        if !self.agents.is_empty() {
            return self.resolved_agents().is_ok_and(|list| !list.is_empty());
        }
        self.active_provider().is_ok()
    }

    /// Human-readable summary used by `cryohub setup`.
    pub fn summary_label(&self) -> String {
        if self.agents.is_empty() {
            return self.provider.clone();
        }
        self.agents
            .iter()
            .map(|a| a.id.trim())
            .filter(|id| !id.is_empty())
            .collect::<Vec<_>>()
            .join(", ")
    }

    /// Non-secret list of configured voice agents for client discovery.
    pub fn list_agent_infos(&self) -> Vec<VoiceAgentInfo> {
        self.resolved_agents()
            .map(|list| list.into_iter().map(|a| a.info).collect())
            .unwrap_or_default()
    }

    /// Use the same aliases and credential checks for discovery and dialing.
    pub(super) fn active_provider(&self) -> Result<ActiveProvider<'_>> {
        match self.provider.trim().to_ascii_lowercase().as_str() {
            "doubao" | "doubao-seed-realtime" => self
                .doubao
                .as_ref()
                .filter(|cfg| !cfg.api_key.trim().is_empty())
                .map(ActiveProvider::Doubao)
                .ok_or_else(|| anyhow::anyhow!("missing [doubao].api_key in cryohub-voice.toml")),
            "qwen" | "qwen-omni-realtime" | "qwen-realtime" | "dashscope" => self
                .qwen
                .as_ref()
                .filter(|cfg| !cfg.api_key.trim().is_empty())
                .map(ActiveProvider::Qwen)
                .ok_or_else(|| anyhow::anyhow!("missing [qwen].api_key in cryohub-voice.toml")),
            _ => anyhow::bail!("unsupported voice provider in cryohub-voice.toml"),
        }
    }

    /// Resolve all configured voice agents (either explicit `[[agents]]` or the
    /// synthesized single legacy provider entry when `[[agents]]` is omitted).
    pub(super) fn resolved_agents(&self) -> Result<Vec<ResolvedVoiceAgent>> {
        if self.agents.is_empty() {
            let (id, name, provider_name, provider_cfg) = match self.active_provider()? {
                ActiveProvider::Doubao(c) => (
                    "doubao",
                    "Doubao",
                    "doubao-seed-realtime",
                    ResolvedProviderConfig::Doubao(c.clone()),
                ),
                ActiveProvider::Qwen(c) => (
                    "qwen",
                    "Qwen",
                    "qwen-omni-realtime",
                    ResolvedProviderConfig::Qwen(c.clone()),
                ),
            };
            if let Some(ref def) = self.default_agent {
                let target = def.trim();
                if !target.is_empty() && target != id && target != provider_name {
                    anyhow::bail!(
                        "default_agent in cryohub-voice.toml does not match any configured voice agent"
                    );
                }
            }
            return Ok(vec![ResolvedVoiceAgent {
                info: VoiceAgentInfo {
                    id: id.to_string(),
                    name: name.to_string(),
                    provider: provider_name.to_string(),
                    languages: Vec::new(),
                    default: true,
                },
                provider: provider_cfg,
                opening: self.opening.clone(),
            }]);
        }

        let mut seen_ids = HashSet::with_capacity(self.agents.len());
        let mut explicit_default_idx: Option<usize> = None;
        let mut resolved = Vec::with_capacity(self.agents.len());

        for (index, agent) in self.agents.iter().enumerate() {
            let id = validate_agent_id(&agent.id, index)?;
            if !seen_ids.insert(id.clone()) {
                anyhow::bail!("duplicate [[agents]].id at index {index} in cryohub-voice.toml");
            }
            let name = match agent.name.as_deref() {
                Some(raw) => {
                    let trimmed = raw.trim();
                    if trimmed.is_empty()
                        || trimmed.chars().count() > 80
                        || trimmed.chars().any(|c| c.is_control())
                    {
                        anyhow::bail!(
                            "invalid [[agents]].name at index {index} in cryohub-voice.toml"
                        );
                    }
                    trimmed.to_string()
                }
                None => id.clone(),
            };
            let mut languages = Vec::with_capacity(agent.languages.len());
            for raw_lang in &agent.languages {
                let normalized = normalize_language_tag(raw_lang, index)?;
                if !languages
                    .iter()
                    .any(|existing: &String| existing.eq_ignore_ascii_case(&normalized))
                {
                    languages.push(normalized);
                }
            }
            if agent.default {
                if explicit_default_idx.is_some() {
                    anyhow::bail!(
                        "multiple [[agents]] entries set default = true in cryohub-voice.toml"
                    );
                }
                explicit_default_idx = Some(index);
            }

            let (provider_name, provider_cfg) = match agent
                .provider
                .trim()
                .to_ascii_lowercase()
                .as_str()
            {
                "doubao" | "doubao-seed-realtime" => {
                    let mut merged = self
                        .doubao
                        .clone()
                        .unwrap_or_else(|| DoubaoVoiceConfig::with_api_key(String::new()));
                    if let Some(ref ov) = agent.doubao {
                        if let Some(ref v) = ov.api_key {
                            merged.api_key = v.clone();
                        }
                        if let Some(ref v) = ov.ws_url {
                            merged.ws_url = v.clone();
                        }
                        if let Some(ref v) = ov.model {
                            merged.model = v.clone();
                        }
                        if let Some(ref v) = ov.voice {
                            merged.voice = v.clone();
                        }
                        if let Some(v) = ov.speed {
                            merged.speed = v;
                        }
                        if let Some(v) = ov.loudness {
                            merged.loudness = v;
                        }
                        if let Some(v) = ov.enable_websearch {
                            merged.enable_websearch = v;
                        }
                        if let Some(ref v) = ov.volc_websearch_type {
                            merged.volc_websearch_type = Some(v.clone());
                        }
                        if let Some(ref v) = ov.volc_websearch_api_key {
                            merged.volc_websearch_api_key = Some(v.clone());
                        }
                    }
                    if let Some(ref v) = agent.api_key {
                        merged.api_key = v.clone();
                    }
                    if let Some(ref v) = agent.ws_url {
                        merged.ws_url = v.clone();
                    }
                    if let Some(ref v) = agent.model {
                        merged.model = v.clone();
                    }
                    if let Some(ref v) = agent.voice {
                        merged.voice = v.clone();
                    }
                    if merged.api_key.trim().is_empty() {
                        anyhow::bail!(
                            "missing api_key for [[agents]] entry at index {index} in cryohub-voice.toml"
                        );
                    }
                    (
                        "doubao-seed-realtime",
                        ResolvedProviderConfig::Doubao(merged),
                    )
                }
                "qwen" | "qwen-omni-realtime" | "qwen-realtime" | "dashscope" => {
                    let mut merged = self
                        .qwen
                        .clone()
                        .unwrap_or_else(|| QwenVoiceConfig::with_api_key(String::new()));
                    if let Some(ref ov) = agent.qwen {
                        if let Some(ref v) = ov.api_key {
                            merged.api_key = v.clone();
                        }
                        if let Some(ref v) = ov.ws_url {
                            merged.ws_url = v.clone();
                        }
                        if let Some(ref v) = ov.model {
                            merged.model = v.clone();
                        }
                        if let Some(ref v) = ov.voice {
                            merged.voice = v.clone();
                        }
                        if let Some(ref v) = ov.transcription_model {
                            merged.transcription_model = v.clone();
                        }
                        if let Some(ref v) = ov.vad_type {
                            merged.vad_type = v.clone();
                        }
                        if let Some(ref v) = ov.vad_threshold {
                            merged.vad_threshold = v.clone();
                        }
                        if let Some(v) = ov.silence_duration_ms {
                            merged.silence_duration_ms = v;
                        }
                    }
                    if let Some(ref v) = agent.api_key {
                        merged.api_key = v.clone();
                    }
                    if let Some(ref v) = agent.ws_url {
                        merged.ws_url = v.clone();
                    }
                    if let Some(ref v) = agent.model {
                        merged.model = v.clone();
                    }
                    if let Some(ref v) = agent.voice {
                        merged.voice = v.clone();
                    }
                    if merged.api_key.trim().is_empty() {
                        anyhow::bail!(
                            "missing api_key for [[agents]] entry at index {index} in cryohub-voice.toml"
                        );
                    }
                    merged.validated_threshold().with_context(|| {
                        format!("invalid Qwen VAD config for [[agents]] entry at index {index}")
                    })?;
                    ("qwen-omni-realtime", ResolvedProviderConfig::Qwen(merged))
                }
                _ => {
                    anyhow::bail!(
                        "unsupported provider for [[agents]] entry at index {index} in cryohub-voice.toml"
                    );
                }
            };

            let opening = agent.opening.merged_over(&self.opening);
            resolved.push(ResolvedVoiceAgent {
                info: VoiceAgentInfo {
                    id,
                    name,
                    provider: provider_name.to_string(),
                    languages,
                    default: false,
                },
                provider: provider_cfg,
                opening,
            });
        }

        let default_idx = if let Some(ref def) = self.default_agent {
            let target = def.trim();
            if target.is_empty() {
                explicit_default_idx.unwrap_or(0)
            } else {
                let matched = resolved
                    .iter()
                    .position(|a| a.info.id == target)
                    .ok_or_else(|| {
                        anyhow::anyhow!(
                            "default_agent in cryohub-voice.toml does not match any configured voice agent"
                        )
                    })?;
                if let Some(explicit) = explicit_default_idx {
                    if explicit != matched {
                        anyhow::bail!(
                            "default_agent in cryohub-voice.toml conflicts with [[agents]].default"
                        );
                    }
                }
                matched
            }
        } else {
            explicit_default_idx.unwrap_or(0)
        };
        if let Some(entry) = resolved.get_mut(default_idx) {
            entry.info.default = true;
        }
        Ok(resolved)
    }

    pub fn max_call_secs_for_role(&self, role: &crate::hub::tokens::Role) -> Option<u64> {
        let secs = match role {
            crate::hub::tokens::Role::Owner => 0,
            crate::hub::tokens::Role::Invite {
                access: crate::hub::tokens::InviteAccess::Visitor,
                ..
            } => self.max_visitor_call_secs,
            crate::hub::tokens::Role::Invite {
                access: crate::hub::tokens::InviteAccess::Collaborator,
                ..
            } => self.max_collaborator_call_secs,
        };
        (secs > 0).then_some(secs)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DoubaoVoiceConfig {
    #[serde(default)]
    pub api_key: String,
    #[serde(default = "default_doubao_ws_url")]
    pub ws_url: String,
    #[serde(default = "default_doubao_model")]
    pub model: String,
    #[serde(default = "default_doubao_voice")]
    pub voice: String,
    #[serde(default)]
    pub speed: i32,
    #[serde(default)]
    pub loudness: i32,
    /// Built-in Volcengine search. Only forwarded when `volc_websearch_api_key`
    /// is also supplied — without a fusion search key, enabling this causes the
    /// model to emit stale non-live answers while sounding like it searched.
    #[serde(default)]
    pub enable_websearch: bool,
    #[serde(default)]
    pub volc_websearch_type: Option<String>,
    #[serde(default)]
    pub volc_websearch_api_key: Option<String>,
}

impl DoubaoVoiceConfig {
    /// Construct a Doubao-Seed-Realtime config with default endpoint, model, and voice.
    pub fn with_api_key(api_key: String) -> Self {
        Self {
            api_key,
            ws_url: default_doubao_ws_url(),
            model: default_doubao_model(),
            voice: default_doubao_voice(),
            speed: 0,
            loudness: 0,
            enable_websearch: false,
            volc_websearch_type: None,
            volc_websearch_api_key: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QwenVoiceConfig {
    #[serde(default)]
    pub api_key: String,
    /// DashScope realtime endpoint (model goes in the query string).
    #[serde(default = "default_qwen_ws_url")]
    pub ws_url: String,
    #[serde(default = "default_qwen_model")]
    pub model: String,
    #[serde(default = "default_qwen_voice")]
    pub voice: String,
    #[serde(default = "default_qwen_transcription_model")]
    pub transcription_model: String,
    /// Use semantic_vad (recommended for qwen3.5-omni-realtime) or server_vad.
    #[serde(default = "default_qwen_vad_type")]
    pub vad_type: String,
    /// Accept TOML numbers and decimal strings. Keep the serialized form
    /// comparable for setup's atomic config verification.
    #[serde(
        default = "default_qwen_vad_threshold",
        deserialize_with = "read_threshold"
    )]
    pub vad_threshold: String,
    #[serde(default = "default_qwen_silence_ms")]
    pub silence_duration_ms: u64,
}

fn read_threshold<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<String, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Threshold {
        Number(f64),
        Text(String),
    }
    Ok(match Threshold::deserialize(deserializer)? {
        Threshold::Number(n) => n.to_string(),
        Threshold::Text(s) => s,
    })
}

fn read_opt_threshold<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<String>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum OptThreshold {
        Number(f64),
        Text(String),
    }
    Ok(
        Option::<OptThreshold>::deserialize(deserializer)?.map(|v| match v {
            OptThreshold::Number(n) => n.to_string(),
            OptThreshold::Text(s) => s,
        }),
    )
}

fn validate_agent_id(raw: &str, index: usize) -> Result<String> {
    let trimmed = raw.trim();
    let valid = !trimmed.is_empty()
        && trimmed.len() <= 64
        && trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'));
    if !valid {
        anyhow::bail!(
            "invalid [[agents]].id at index {index} in cryohub-voice.toml (must be 1..=64 ASCII alphanumeric, '-', '_', or '.' characters)"
        );
    }
    Ok(trimmed.to_string())
}

fn normalize_language_tag(raw: &str, index: usize) -> Result<String> {
    let normalized = raw.trim().replace('_', "-");
    let valid = !normalized.is_empty()
        && normalized.len() <= 35
        && normalized.is_ascii()
        && normalized.split('-').enumerate().all(|(pos, subtag)| {
            !subtag.is_empty()
                && if pos == 0 {
                    (2..=8).contains(&subtag.len())
                        && subtag.bytes().all(|b| b.is_ascii_alphabetic())
                } else {
                    subtag.len() <= 8 && subtag.bytes().all(|b| b.is_ascii_alphanumeric())
                }
        });
    if !valid {
        anyhow::bail!(
            "invalid [[agents]].languages tag at index {index} in cryohub-voice.toml (expected BCP-47 tag such as \"zh\", \"en\", or \"zh-CN\")"
        );
    }
    Ok(normalized)
}

impl QwenVoiceConfig {
    pub(super) fn validated_threshold(&self) -> Result<f64> {
        if !(200..=6000).contains(&self.silence_duration_ms) {
            anyhow::bail!("[qwen].silence_duration_ms must be between 200 and 6000");
        }
        self.vad_threshold
            .trim()
            .parse::<f64>()
            .ok()
            .filter(|v| (-1.0..=1.0).contains(v))
            .ok_or_else(|| anyhow::anyhow!("[qwen].vad_threshold must be between -1 and 1"))
    }

    /// Construct a Qwen-Omni-Realtime config with default endpoint, model, and voice.
    pub fn with_api_key(api_key: String) -> Self {
        Self {
            api_key,
            ws_url: default_qwen_ws_url(),
            model: default_qwen_model(),
            voice: default_qwen_voice(),
            transcription_model: default_qwen_transcription_model(),
            vad_type: default_qwen_vad_type(),
            vad_threshold: default_qwen_vad_threshold(),
            silence_duration_ms: default_qwen_silence_ms(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchConfig {
    /// `"duckduckgo"` (zero-key default), `"tavily"`, or `"brave"`.
    #[serde(default = "default_search_provider")]
    pub provider: String,
    #[serde(default)]
    pub api_key: Option<String>,
    #[serde(default = "default_search_timeout_secs")]
    pub timeout_secs: u64,
}

impl Default for SearchConfig {
    fn default() -> Self {
        Self {
            provider: default_search_provider(),
            api_key: None,
            timeout_secs: default_search_timeout_secs(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SummarizerConfig {
    /// OpenAI-compatible base URL, e.g. `https://ark.cn-beijing.volces.com/api/v3`.
    pub base_url: String,
    pub api_key: String,
    pub model: String,
    #[serde(default = "default_summarizer_timeout_secs")]
    pub timeout_secs: u64,
}

/// Guardrails for agent-initiated outbound calls (`cryo-agent call`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutboundCallConfig {
    /// Master switch for agent-initiated calls (default: `true`).
    #[serde(default = "default_outbound_enabled")]
    pub enabled: bool,
    /// Seconds an unanswered call request rings before expiring to `missed` (default: 90).
    #[serde(default = "default_outbound_ring_timeout_secs")]
    pub ring_timeout_secs: u64,
    /// Minimum cooldown in seconds between agent-initiated calls in a chamber (default: 300).
    #[serde(default = "default_outbound_min_interval_secs")]
    pub min_interval_secs: u64,
    /// Optional local-time quiet hours window, e.g. `"23:00-08:00"`.
    #[serde(default)]
    pub quiet_hours: Option<String>,
    /// Allow `--urgency urgent` calls to ring during `quiet_hours` (default: `false`).
    #[serde(default)]
    pub urgent_bypasses_quiet_hours: bool,
    /// Optional webhook URL notified on every `call_ring` (e.g. ntfy, Bark, Pushover, Feishu).
    #[serde(default)]
    pub webhook_url: Option<String>,
    /// Optional bearer token sent as `Authorization: Bearer <token>` to `webhook_url`.
    #[serde(default)]
    pub webhook_bearer: Option<String>,
}

impl Default for OutboundCallConfig {
    fn default() -> Self {
        Self {
            enabled: default_outbound_enabled(),
            ring_timeout_secs: default_outbound_ring_timeout_secs(),
            min_interval_secs: default_outbound_min_interval_secs(),
            quiet_hours: None,
            urgent_bypasses_quiet_hours: false,
            webhook_url: None,
            webhook_bearer: None,
        }
    }
}

fn default_provider() -> String {
    "doubao".to_string()
}

fn default_doubao_ws_url() -> String {
    DEFAULT_DOUBAO_WS_URL.to_string()
}

fn default_doubao_model() -> String {
    DEFAULT_DOUBAO_MODEL.to_string()
}

fn default_doubao_voice() -> String {
    DEFAULT_DOUBAO_VOICE.to_string()
}

fn default_qwen_ws_url() -> String {
    DEFAULT_QWEN_WS_URL.to_string()
}

fn default_qwen_model() -> String {
    DEFAULT_QWEN_MODEL.to_string()
}

fn default_qwen_voice() -> String {
    DEFAULT_QWEN_VOICE.to_string()
}

fn default_qwen_transcription_model() -> String {
    DEFAULT_QWEN_TRANSCRIPTION_MODEL.to_string()
}

fn default_qwen_vad_type() -> String {
    DEFAULT_QWEN_VAD_TYPE.to_string()
}

fn default_qwen_vad_threshold() -> String {
    DEFAULT_QWEN_VAD_THRESHOLD.to_string()
}

fn default_qwen_silence_ms() -> u64 {
    DEFAULT_QWEN_SILENCE_MS
}

fn default_visitor_call_secs() -> u64 {
    DEFAULT_VISITOR_CALL_SECS
}

fn default_collaborator_call_secs() -> u64 {
    DEFAULT_COLLABORATOR_CALL_SECS
}

fn default_search_provider() -> String {
    "duckduckgo".to_string()
}

fn default_search_timeout_secs() -> u64 {
    DEFAULT_SEARCH_TIMEOUT_SECS
}

fn default_summarizer_timeout_secs() -> u64 {
    DEFAULT_SUMMARIZER_TIMEOUT_SECS
}

fn default_outbound_enabled() -> bool {
    true
}

fn default_outbound_ring_timeout_secs() -> u64 {
    DEFAULT_OUTBOUND_RING_TIMEOUT_SECS
}

fn default_outbound_min_interval_secs() -> u64 {
    DEFAULT_OUTBOUND_MIN_INTERVAL_SECS
}

/// Load `cryohub-voice.toml` from the default host config path.
/// Returns `Ok(None)` when the file does not exist.
pub fn load_voice_config() -> Result<Option<VoiceConfig>> {
    load_voice_config_at(&crate::hub::paths::hub_voice_config_path())
}

/// Load `cryohub-voice.toml` from an explicit path.
/// Parse errors are sanitized so raw source lines (which may contain API keys)
/// are never echoed into terminal or log output.
pub fn load_voice_config_at(path: &Path) -> Result<Option<VoiceConfig>> {
    let Some((bytes, _)) = crate::persistence::read_regular_file_bounded(
        path,
        "cryohub-voice.toml",
        crate::persistence::MAX_CONFIG_FILE_BYTES,
    )
    .with_context(|| format!("reading voice config {}", path.display()))?
    else {
        return Ok(None);
    };
    warn_if_world_readable(path);
    let raw = String::from_utf8(bytes)
        .with_context(|| format!("reading voice config {}", path.display()))?;
    let cfg: VoiceConfig = toml::from_str(&raw).map_err(|e| {
        let line_hint = e
            .span()
            .map(|span| {
                let line_no = raw[..span.start.min(raw.len())]
                    .bytes()
                    .filter(|&b| b == b'\n')
                    .count()
                    + 1;
                format!(" near line {line_no}")
            })
            .unwrap_or_default();
        // Use a fixed message: serde/toml error messages can echo offending
        // string values (such as API keys on type mismatches).
        anyhow::anyhow!(
            "invalid TOML syntax or field type in {}{} (details omitted to avoid exposing secrets)",
            path.display(),
            line_hint
        )
    })?;
    validate_voice_config(path, &cfg)?;
    Ok(Some(cfg))
}

/// Persist `cryohub-voice.toml` atomically (mode `0600`) at the default host path.
pub fn save_voice_config(cfg: &VoiceConfig) -> Result<()> {
    save_voice_config_at(&crate::hub::paths::hub_voice_config_path(), cfg)
}

/// Persist `cryohub-voice.toml` atomically (mode `0600`) at an explicit path.
pub fn save_voice_config_at(path: &Path, cfg: &VoiceConfig) -> Result<()> {
    validate_voice_config(path, cfg)?;
    let raw = toml::to_string_pretty(cfg)
        .with_context(|| format!("serializing voice config {}", path.display()))?;
    if raw.len() as u64 > crate::persistence::MAX_CONFIG_FILE_BYTES {
        anyhow::bail!(
            "refusing to write voice config {}: serialized size ({} bytes) exceeds maximum allowed ({} bytes)",
            path.display(),
            raw.len(),
            crate::persistence::MAX_CONFIG_FILE_BYTES
        );
    }
    crate::persistence::write_durable(path, raw)
        .with_context(|| format!("writing voice config {}", path.display()))?;
    Ok(())
}

/// Raw serialized bytes plus staging-FD `(dev, ino)` identity (`None` on
/// non-Unix) returned when exclusively creating `cryohub-voice.toml`.
pub type CreatedVoiceConfig = (Vec<u8>, Option<(u64, u64)>);

/// Create a brand-new `cryohub-voice.toml` atomically (mode `0600`) ONLY when
/// no file already exists at the default host path, returning exact bytes plus
/// the staging-FD `(dev, ino)` identity (`None` on non-Unix) so rollback can
/// prove creation ownership before removing it (Round 28 P2-7).
pub fn create_voice_config_exclusive_with_id(
    cfg: &VoiceConfig,
) -> Result<Option<CreatedVoiceConfig>> {
    create_voice_config_exclusive_at_with_id(&crate::hub::paths::hub_voice_config_path(), cfg)
}

/// Create a brand-new `cryohub-voice.toml` atomically (mode `0600`) ONLY when
/// no file already exists at the default host path. Returns `Ok(Some(bytes))`
/// containing the exact bytes published if created, or `Ok(None)` if another
/// process created the file concurrently.
pub fn create_voice_config_exclusive(cfg: &VoiceConfig) -> Result<Option<Vec<u8>>> {
    Ok(create_voice_config_exclusive_with_id(cfg)?.map(|(bytes, _)| bytes))
}

/// Create a brand-new `cryohub-voice.toml` atomically (mode `0600`) ONLY when
/// `path` does not already exist (no-replacement publication via `hard_link`),
/// returning both the exact bytes written and the staging-FD `(dev, ino)`
/// identity (Round 28 P2-7).
pub fn create_voice_config_exclusive_at_with_id(
    path: &Path,
    cfg: &VoiceConfig,
) -> Result<Option<CreatedVoiceConfig>> {
    validate_voice_config(path, cfg)?;
    let raw = toml::to_string_pretty(cfg)
        .with_context(|| format!("serializing voice config {}", path.display()))?;
    if raw.len() as u64 > crate::persistence::MAX_CONFIG_FILE_BYTES {
        anyhow::bail!(
            "refusing to write voice config {}: serialized size ({} bytes) exceeds maximum allowed ({} bytes)",
            path.display(),
            raw.len(),
            crate::persistence::MAX_CONFIG_FILE_BYTES
        );
    }
    match crate::persistence::write_file_checked_no_follow(
        path,
        "cryohub-voice.toml",
        raw.as_bytes(),
        crate::persistence::MAX_CONFIG_FILE_BYTES,
        Some(0o600),
        crate::persistence::ExpectedFileState::MustBeAbsent,
    ) {
        Ok(file_id) => Ok(Some((raw.into_bytes(), file_id))),
        Err(e) if crate::persistence::is_file_identity_mismatch(&e) => Ok(None),
        Err(e) => Err(e).with_context(|| format!("publishing voice config {}", path.display())),
    }
}

/// Create a brand-new `cryohub-voice.toml` atomically (mode `0600`) ONLY when
/// `path` does not already exist (no-replacement publication via `hard_link`).
/// Returns the exact bytes written when created, or `Ok(None)` if already present.
pub fn create_voice_config_exclusive_at(path: &Path, cfg: &VoiceConfig) -> Result<Option<Vec<u8>>> {
    Ok(create_voice_config_exclusive_at_with_id(path, cfg)?.map(|(bytes, _)| bytes))
}

fn validate_voice_config(path: &Path, cfg: &VoiceConfig) -> Result<()> {
    if let Some(qwen) = &cfg.qwen {
        qwen.validated_threshold()?;
    }
    if !cfg.agents.is_empty() {
        cfg.resolved_agents()
            .with_context(|| format!("invalid [[agents]] in {}", path.display()))?;
    } else if cfg
        .default_agent
        .as_deref()
        .is_some_and(|s| !s.trim().is_empty())
        && cfg.active_provider().is_ok()
    {
        cfg.resolved_agents()
            .with_context(|| format!("invalid default_agent in {}", path.display()))?;
    }
    if let Some(ref window) = cfg.outbound_calls.quiet_hours {
        let trimmed = window.trim();
        if !trimmed.is_empty() {
            crate::call_request::validate_quiet_hours(trimmed).with_context(|| {
                format!("invalid [outbound_calls].quiet_hours in {}", path.display())
            })?;
        }
    }
    Ok(())
}

#[cfg(unix)]
fn warn_if_world_readable(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    if let Ok(meta) = std::fs::symlink_metadata(path) {
        let mode = meta.permissions().mode() & 0o777;
        if mode & 0o077 != 0 {
            eprintln!(
                "Warning: {} has mode {:04o}; recommend `chmod 600 {}` to protect voice API keys.",
                path.display(),
                mode,
                path.display()
            );
        }
    }
}

#[cfg(not(unix))]
fn warn_if_world_readable(_path: &Path) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn qwen_settings_round_trip_and_invalid_vad_is_rejected_without_secrets() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("voice.toml");
        let raw = r#"provider = " DashScope "
[opening]
inbound = "Hello {chamber}"
guest = ""
[qwen]
api_key = "test-secret"
vad_threshold = -0.25
"#;
        std::fs::write(&path, raw).unwrap();
        let cfg = load_voice_config_at(&path).unwrap().unwrap();
        assert!(cfg.is_configured());
        assert_eq!(
            cfg.qwen.as_ref().unwrap().validated_threshold().unwrap(),
            -0.25
        );
        save_voice_config_at(&path, &cfg).unwrap();
        let hub = crate::hub::voice::VoiceHub::with_config_path(path.clone());
        let (factory, reread) = hub.resolve_factory().unwrap();
        assert_eq!(reread, cfg);
        assert_eq!(factory.name(), "qwen-omni-realtime");
        for bad in [
            raw.replace("-0.25", "1.01"),
            format!("{raw}silence_duration_ms = 1"),
        ] {
            std::fs::write(&path, bad).unwrap();
            let message = load_voice_config_at(&path).unwrap_err().to_string();
            assert!(message.contains("[qwen]"));
            assert!(!message.contains("test-secret"));
        }
    }

    #[test]
    fn multi_agent_config_inherits_provider_defaults_and_resolves_languages_and_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("voice.toml");
        let raw = r#"
default_agent = "qwen-en"

[opening]
outbound = "Base outbound {chamber}: {subject}"

[doubao]
api_key = "doubao-secret-1"
voice = "zh_female_vv_jupiter_bigtts"

[qwen]
api_key = "qwen-secret-2"
vad_threshold = 0.4

[[agents]]
id = "doubao-zh"
name = "Doubao (中文)"
provider = "doubao"
languages = ["zh_CN", "zh"]

[[agents]]
id = "qwen-en"
name = "Jennifer"
provider = "qwen"
languages = ["en", "en-US"]
voice = "Jennifer"

[agents.opening]
inbound = "Welcome to {chamber}!"

[agents.qwen]
vad_threshold = 0.6
silence_duration_ms = 900
"#;
        std::fs::write(&path, raw).unwrap();
        let cfg = load_voice_config_at(&path).unwrap().unwrap();
        assert!(cfg.is_configured());
        assert_eq!(cfg.summary_label(), "doubao-zh, qwen-en");

        let resolved = cfg.resolved_agents().unwrap();
        assert_eq!(resolved.len(), 2);
        assert_eq!(resolved[0].info.id, "doubao-zh");
        assert_eq!(resolved[0].info.name, "Doubao (中文)");
        assert_eq!(resolved[0].info.provider, "doubao-seed-realtime");
        assert_eq!(resolved[0].info.languages, vec!["zh-CN", "zh"]);
        assert!(!resolved[0].info.default);

        assert_eq!(resolved[1].info.id, "qwen-en");
        assert_eq!(resolved[1].info.name, "Jennifer");
        assert_eq!(resolved[1].info.provider, "qwen-omni-realtime");
        assert_eq!(resolved[1].info.languages, vec!["en", "en-US"]);
        assert!(resolved[1].info.default);
        assert_eq!(
            resolved[1].opening.inbound.as_deref(),
            Some("Welcome to {chamber}!")
        );
        assert_eq!(
            resolved[1].opening.outbound.as_deref(),
            Some("Base outbound {chamber}: {subject}")
        );
        match &resolved[1].provider {
            ResolvedProviderConfig::Qwen(q) => {
                assert_eq!(q.api_key, "qwen-secret-2");
                assert_eq!(q.voice, "Jennifer");
                assert_eq!(q.vad_threshold, "0.6");
                assert_eq!(q.silence_duration_ms, 900);
            }
            _ => panic!("expected qwen provider"),
        }

        // Round-trip save/load preserves all agents and resolves cleanly via VoiceHub.
        save_voice_config_at(&path, &cfg).unwrap();
        let hub = crate::hub::voice::VoiceHub::with_config_path(path.clone());
        let listed = hub.list_agents();
        assert_eq!(listed.len(), 2);
        assert!(listed[1].default);
        let default_sel = hub.resolve_selection(None).unwrap();
        assert_eq!(default_sel.agent.id, "qwen-en");
        assert_eq!(default_sel.factory.name(), "qwen-omni-realtime");
        let zh_sel = hub.resolve_selection(Some("doubao-zh")).unwrap();
        assert_eq!(zh_sel.agent.id, "doubao-zh");
        assert_eq!(zh_sel.factory.name(), "doubao-seed-realtime");
        assert!(matches!(
            hub.resolve_selection(Some("missing")),
            Err(crate::hub::voice::ResolveVoiceError::UnknownAgent { .. })
        ));
    }

    #[test]
    fn multi_agent_validation_rejects_bad_entries_without_leaking_secrets() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("voice.toml");
        let cases = [
            // Invalid ID containing spaces/secret-looking payload must not echo raw ID
            r#"
[qwen]
api_key = "top-secret-key"
[[agents]]
id = "bad id top-secret-key"
provider = "qwen"
"#,
            // Duplicate IDs
            r#"
[qwen]
api_key = "top-secret-key"
[[agents]]
id = "dup"
provider = "qwen"
[[agents]]
id = "dup"
provider = "qwen"
"#,
            // Invalid language tag
            r#"
[qwen]
api_key = "top-secret-key"
[[agents]]
id = "q1"
provider = "qwen"
languages = ["not a tag!"]
"#,
            // Multiple defaults
            r#"
[qwen]
api_key = "top-secret-key"
[[agents]]
id = "q1"
provider = "qwen"
default = true
[[agents]]
id = "q2"
provider = "qwen"
default = true
"#,
            // Missing API key
            r#"
[[agents]]
id = "q1"
provider = "qwen"
"#,
            // Unknown default_agent
            r#"
default_agent = "missing"
[qwen]
api_key = "top-secret-key"
[[agents]]
id = "q1"
provider = "qwen"
"#,
        ];

        for bad in cases {
            std::fs::write(&path, bad).unwrap();
            let err = format!("{:#}", load_voice_config_at(&path).unwrap_err());
            assert!(
                !err.contains("top-secret-key"),
                "validation error must never leak secrets: {err}"
            );
        }
    }
}
