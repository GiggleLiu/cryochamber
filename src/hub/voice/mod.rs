//! Voice gateway module for Cryohub.
//!
//! Bridges browser/Tauri mobile clients over `/api/chambers/{id}/voice` to an
//! extensible [`provider::VoiceProviderFactory`] (Doubao or Qwen),
//! backed by read-only local project context, live web search, visual companion
//! cards, optional chamber-agent task delegation, and shared post-call summaries.

pub mod config;
pub mod context;
pub mod doubao;
pub mod provider;
pub mod push;
pub mod qwen;
mod realtime;
pub mod session;
pub mod summary;
pub mod tools;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, RwLock, Weak};
use std::time::{Duration, Instant};

use anyhow::Result;

use crate::hub::tokens::Role;
use crate::hub::voice::config::{
    OpeningConfig, ResolvedProviderConfig, VoiceAgentInfo, VoiceConfig,
};
use crate::hub::voice::doubao::DoubaoSeedRealtimeFactory;
use crate::hub::voice::provider::VoiceProviderFactory;
use crate::hub::voice::qwen::QwenRealtimeFactory;

/// Lifetime of a single-use WebSocket ticket minted by `POST .../voice/ticket`.
pub const VOICE_TICKET_TTL: Duration = Duration::from_secs(30);

/// Maximum simultaneous live voice sessions allowed per invite credential.
pub const MAX_ACTIVE_SESSIONS_INVITE: usize = 1;
/// Maximum simultaneous live voice sessions allowed for the owner/open mode.
pub const MAX_ACTIVE_SESSIONS_OWNER: usize = 3;
/// Maximum unconsumed voice tickets a single credential may hold concurrently.
pub const MAX_PENDING_TICKETS_PER_CRED: usize = 4;

/// Maximum Unicode characters retained for an initial ticket context note or
/// mid-call pasted note.
pub const MAX_CALL_NOTE_CHARS: usize = 1_000;

/// Request body accepted by both v1 and v2 `POST /api/chambers/{id}/voice/ticket`.
#[derive(Debug, Default, serde::Deserialize)]
pub(crate) struct VoiceTicketBody {
    #[serde(default)]
    pub call_request_id: Option<String>,
    #[serde(default)]
    pub callback: bool,
    #[serde(default)]
    pub agent_id: Option<String>,
    #[serde(default)]
    pub context: Option<String>,
}

/// Trim and bound optional call context / note text, returning `None` if blank.
pub fn normalize_note_text(raw: Option<&str>) -> Option<String> {
    let trimmed = raw?.trim();
    (!trimmed.is_empty()).then(|| context::truncate_chars(trimmed, MAX_CALL_NOTE_CHARS))
}

#[derive(Debug, Clone)]
pub struct VoiceTicket {
    pub chamber_id: String,
    pub chamber_path: PathBuf,
    /// Retained directory identity captured when the ticket was minted so a
    /// same-path directory replacement between ticket issuance and WebSocket
    /// admission is rejected (Round 68 P2-14).
    pub chamber_dir_pin: Option<crate::lifecycle::ChamberDirPin>,
    /// Checked chamber reset generation observed when the ticket was minted
    /// (`Some("")` represents a legitimate initialized chamber that has never
    /// been reset, distinct from `None` for unpinned test tickets)
    /// (Round 68 P2-14).
    pub chamber_generation: Option<String>,
    pub role: Role,
    /// Exact `Role` attached by auth middleware (`None` in loopback open mode).
    pub auth_role: Option<Role>,
    pub caller_name: String,
    pub bearer: Option<String>,
    pub cred_key: String,
    pub expires_at: Instant,
    /// Optional agent-initiated outbound call request reserved when this ticket
    /// was minted.
    pub call_request: Option<crate::call_request::CallRequest>,
    /// Process-lifetime advisory `flock` lease for the reserved call claim,
    /// transferred into `OutboundCallGuard` on WS upgrade and dropped only
    /// after reservation release or finalization completes (Round 79 P2-1..3).
    pub call_claim_lease: Option<crate::call_request::CallClaimLease>,
    /// Selected voice agent ID pinned when this ticket was minted.
    pub agent_id: Option<String>,
    /// Optional call-opening context note passed on `POST /voice/ticket`.
    pub initial_context: Option<String>,
}

/// Injected mock/custom voice agent entry for tests and custom embeds.
#[derive(Clone)]
pub struct InjectedVoiceAgent {
    pub info: VoiceAgentInfo,
    pub factory: Arc<dyn VoiceProviderFactory>,
    pub opening: OpeningConfig,
}

/// Resolved voice agent selection returned by [`VoiceHub::resolve_selection`].
#[derive(Clone)]
pub struct ResolvedVoiceSelection {
    pub factory: Arc<dyn VoiceProviderFactory>,
    pub config: VoiceConfig,
    pub agent: VoiceAgentInfo,
    pub opening: OpeningConfig,
    pub all_agents: Vec<VoiceAgentInfo>,
}

/// Error returned when resolving a requested voice agent.
#[derive(Debug)]
pub enum ResolveVoiceError {
    NotConfigured(anyhow::Error),
    UnknownAgent {
        requested: String,
        available: Vec<VoiceAgentInfo>,
    },
}

impl std::fmt::Display for ResolveVoiceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotConfigured(err) => write!(f, "{err}"),
            Self::UnknownAgent { requested, .. } => {
                write!(f, "unknown voice agent '{requested}'")
            }
        }
    }
}

impl std::error::Error for ResolveVoiceError {}

#[derive(Debug)]
pub enum MintTicketError {
    TooManyActiveSessions,
    TooManyPendingTickets,
    Internal(anyhow::Error),
}

/// RAII permit tracking an active billable voice session for a credential.
/// Released automatically on drop across all exit and panic paths.
pub struct VoiceSessionPermit {
    active_sessions: Arc<Mutex<HashMap<String, usize>>>,
    cred_key: String,
}

impl Drop for VoiceSessionPermit {
    fn drop(&mut self) {
        let mut guard = self
            .active_sessions
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        if let Some(count) = guard.get_mut(&self.cred_key) {
            if *count <= 1 {
                guard.remove(&self.cred_key);
            } else {
                *count -= 1;
            }
        }
    }
}

pub fn credential_key(auth_role: Option<&Role>) -> String {
    match auth_role {
        Some(Role::Invite { name, .. }) => format!("invite:{name}"),
        Some(Role::Owner) => "owner".to_string(),
        None => "open".to_string(),
    }
}

pub fn max_active_sessions_for(role: &Role) -> usize {
    match role {
        Role::Owner => MAX_ACTIVE_SESSIONS_OWNER,
        Role::Invite { .. } => MAX_ACTIVE_SESSIONS_INVITE,
    }
}

/// Global bound on concurrent voice tool tasks across all active calls on this
/// hub so slow web searches / project walks cannot exhaust the blocking pool.
pub const MAX_GLOBAL_VOICE_TOOLS: usize = 16;

/// Shared voice gateway state held inside [`crate::hub::state::AppState`].
pub struct VoiceHub {
    /// Optional explicit config path (defaults to `~/.config/cryo/cryohub-voice.toml`).
    config_path: Option<PathBuf>,
    /// Optional injected voice agent list + static config (used in tests and custom embeds).
    injected: Option<(Vec<InjectedVoiceAgent>, VoiceConfig)>,
    /// Short-lived, single-use WS upgrade tickets so bearer secrets never travel
    /// in WebSocket query strings or reverse-proxy access logs.
    tickets: Mutex<HashMap<String, VoiceTicket>>,
    /// Per-credential count of currently live voice sessions.
    active_sessions: Arc<Mutex<HashMap<String, usize>>>,
    /// Global concurrency cap on executing voice tools across sessions.
    tool_semaphore: Arc<tokio::sync::Semaphore>,
    /// Optional weak reference to the v2 runtime so expired un-upgraded voice
    /// tickets release their SQLite call reservations cleanly.
    v2_runtime: RwLock<Option<Weak<crate::hub::v2::V2Runtime>>>,
}

impl Default for VoiceHub {
    fn default() -> Self {
        Self::new()
    }
}

impl VoiceHub {
    /// Production voice hub backed by `~/.config/cryo/cryohub-voice.toml`.
    pub fn new() -> Self {
        Self {
            config_path: None,
            injected: None,
            tickets: Mutex::new(HashMap::new()),
            active_sessions: Arc::new(Mutex::new(HashMap::new())),
            tool_semaphore: Arc::new(tokio::sync::Semaphore::new(MAX_GLOBAL_VOICE_TOOLS)),
            v2_runtime: RwLock::new(None),
        }
    }

    /// Voice hub pinned to a specific config file path (useful in tests).
    pub fn with_config_path(path: PathBuf) -> Self {
        Self {
            config_path: Some(path),
            injected: None,
            tickets: Mutex::new(HashMap::new()),
            active_sessions: Arc::new(Mutex::new(HashMap::new())),
            tool_semaphore: Arc::new(tokio::sync::Semaphore::new(MAX_GLOBAL_VOICE_TOOLS)),
            v2_runtime: RwLock::new(None),
        }
    }

    /// Test / embedded voice hub backed by an explicit [`VoiceProviderFactory`].
    pub fn with_factory(factory: Arc<dyn VoiceProviderFactory>, config: VoiceConfig) -> Self {
        let name = factory.name().to_string();
        let opening = config.opening.clone();
        Self::with_agents(
            vec![InjectedVoiceAgent {
                info: VoiceAgentInfo {
                    id: name.clone(),
                    name: name.clone(),
                    provider: name,
                    languages: Vec::new(),
                    default: true,
                },
                factory,
                opening,
            }],
            config,
        )
    }

    /// Test / embedded voice hub backed by multiple named [`InjectedVoiceAgent`]s.
    pub fn with_agents(mut agents: Vec<InjectedVoiceAgent>, config: VoiceConfig) -> Self {
        for (idx, agent) in agents.iter_mut().enumerate() {
            agent.info.default = idx == 0;
        }
        Self {
            config_path: None,
            injected: Some((agents, config)),
            tickets: Mutex::new(HashMap::new()),
            active_sessions: Arc::new(Mutex::new(HashMap::new())),
            tool_semaphore: Arc::new(tokio::sync::Semaphore::new(MAX_GLOBAL_VOICE_TOOLS)),
            v2_runtime: RwLock::new(None),
        }
    }

    pub fn attach_v2(&self, v2: &Arc<crate::hub::v2::V2Runtime>) {
        if let Ok(mut slot) = self.v2_runtime.write() {
            *slot = Some(Arc::downgrade(v2));
        }
    }

    fn v2_runtime(&self) -> Option<Arc<crate::hub::v2::V2Runtime>> {
        self.v2_runtime.read().ok()?.as_ref()?.upgrade()
    }

    pub fn tool_semaphore(&self) -> Arc<tokio::sync::Semaphore> {
        Arc::clone(&self.tool_semaphore)
    }

    /// True when a usable voice provider is configured.
    pub fn is_enabled(&self) -> bool {
        if let Some((ref agents, _)) = self.injected {
            return !agents.is_empty();
        }
        self.load_config()
            .ok()
            .flatten()
            .is_some_and(|cfg| cfg.is_configured())
    }

    /// Non-secret list of configured voice agents for discovery.
    pub fn list_agents(&self) -> Vec<VoiceAgentInfo> {
        if let Some((ref agents, _)) = self.injected {
            return agents.iter().map(|a| a.info.clone()).collect();
        }
        self.load_config()
            .ok()
            .flatten()
            .map(|cfg| cfg.list_agent_infos())
            .unwrap_or_default()
    }

    /// Load the current [`VoiceConfig`] (re-read from disk so host config edits
    /// apply without restarting `cryohub`).
    pub fn load_config(&self) -> Result<Option<VoiceConfig>> {
        if let Some((_, ref cfg)) = self.injected {
            return Ok(Some(cfg.clone()));
        }
        match &self.config_path {
            Some(p) => config::load_voice_config_at(p),
            None => config::load_voice_config(),
        }
    }

    /// Resolve a specific voice agent (or the default agent when `agent_id` is
    /// `None` / empty) along with its factory, effective opening, and full
    /// configured agent catalog.
    pub fn resolve_selection(
        &self,
        agent_id: Option<&str>,
    ) -> std::result::Result<ResolvedVoiceSelection, ResolveVoiceError> {
        let requested = agent_id.map(str::trim).filter(|s| !s.is_empty());

        if let Some((ref agents, ref cfg)) = self.injected {
            if agents.is_empty() {
                return Err(ResolveVoiceError::NotConfigured(anyhow::anyhow!(
                    "no voice agents configured"
                )));
            }
            let all_agents: Vec<VoiceAgentInfo> = agents.iter().map(|a| a.info.clone()).collect();
            let chosen = match requested {
                None => agents.first(),
                Some(req) => agents.iter().find(|a| a.info.id == req).or_else(|| {
                    (agents.len() == 1 && agents[0].info.provider == req).then_some(&agents[0])
                }),
            };
            let Some(chosen) = chosen else {
                return Err(ResolveVoiceError::UnknownAgent {
                    requested: requested.unwrap_or_default().to_string(),
                    available: all_agents,
                });
            };
            return Ok(ResolvedVoiceSelection {
                factory: Arc::clone(&chosen.factory),
                config: cfg.clone(),
                agent: chosen.info.clone(),
                opening: chosen.opening.clone(),
                all_agents,
            });
        }

        let cfg = self
            .load_config()
            .map_err(ResolveVoiceError::NotConfigured)?
            .ok_or_else(|| {
                ResolveVoiceError::NotConfigured(anyhow::anyhow!(
                    "voice is not configured (create {})",
                    crate::hub::paths::hub_voice_config_path().display()
                ))
            })?;
        let resolved = cfg
            .resolved_agents()
            .map_err(ResolveVoiceError::NotConfigured)?;
        if resolved.is_empty() {
            return Err(ResolveVoiceError::NotConfigured(anyhow::anyhow!(
                "no voice agents configured in cryohub-voice.toml"
            )));
        }
        let all_agents: Vec<VoiceAgentInfo> = resolved.iter().map(|a| a.info.clone()).collect();
        let chosen = match requested {
            None => resolved.first(),
            Some(req) => resolved.iter().find(|a| a.info.id == req).or_else(|| {
                (cfg.agents.is_empty() && resolved.len() == 1 && resolved[0].info.provider == req)
                    .then_some(&resolved[0])
            }),
        };
        let Some(chosen) = chosen else {
            return Err(ResolveVoiceError::UnknownAgent {
                requested: requested.unwrap_or_default().to_string(),
                available: all_agents,
            });
        };
        let factory: Arc<dyn VoiceProviderFactory> = match &chosen.provider {
            ResolvedProviderConfig::Doubao(c) => {
                Arc::new(DoubaoSeedRealtimeFactory::new(c.clone()))
            }
            ResolvedProviderConfig::Qwen(c) => Arc::new(QwenRealtimeFactory::new(c.clone())),
        };
        Ok(ResolvedVoiceSelection {
            factory,
            config: cfg,
            agent: chosen.info.clone(),
            opening: chosen.opening.clone(),
            all_agents,
        })
    }

    /// Resolve the default active provider factory and effective config for a new call.
    pub fn resolve_factory(&self) -> Result<(Arc<dyn VoiceProviderFactory>, VoiceConfig)> {
        let sel = self
            .resolve_selection(None)
            .map_err(|e| anyhow::anyhow!("{e}"))?;
        Ok((sel.factory, sel.config))
    }

    /// Pre-check admission limits before reserving an external call request so
    /// a guaranteed 429 never even touches `calls/requests/`.
    pub fn check_can_mint(
        &self,
        role: &Role,
        auth_role: Option<&Role>,
    ) -> std::result::Result<(), MintTicketError> {
        let cred_key = credential_key(auth_role);
        let max_active = max_active_sessions_for(role);
        {
            let active = self
                .active_sessions
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            if active.get(&cred_key).copied().unwrap_or(0) >= max_active {
                return Err(MintTicketError::TooManyActiveSessions);
            }
        }
        let now = Instant::now();
        let expired = {
            let mut guard = self.tickets.lock().unwrap_or_else(|p| p.into_inner());
            let expired = drain_expired_tickets(&mut guard, now);
            let pending = guard.values().filter(|t| t.cred_key == cred_key).count();
            if pending >= MAX_PENDING_TICKETS_PER_CRED {
                drop(guard);
                release_expired_ticket_reservations(expired, self.v2_runtime());
                return Err(MintTicketError::TooManyPendingTickets);
            }
            expired
        };
        release_expired_ticket_reservations(expired, self.v2_runtime());
        Ok(())
    }

    /// Mint a single-use WebSocket ticket bound to `chamber_id` (the resolved
    /// encoded chamber ID) and `role`, enforcing per-credential session and
    /// pending-ticket admission limits.
    pub fn mint_ticket(
        &self,
        chamber_id: String,
        role: Role,
        auth_role: Option<Role>,
        caller_name: String,
        bearer: Option<String>,
    ) -> std::result::Result<String, MintTicketError> {
        self.mint_ticket_with_request(
            chamber_id,
            PathBuf::new(),
            None,
            None,
            role,
            auth_role,
            caller_name,
            bearer,
            None,
        )
    }

    /// Mint a single-use WebSocket ticket, optionally bound to a reserved
    /// agent-initiated [`crate::call_request::CallRequest`].
    #[allow(clippy::too_many_arguments)]
    pub fn mint_ticket_with_request(
        &self,
        chamber_id: String,
        chamber_path: PathBuf,
        chamber_dir_pin: Option<crate::lifecycle::ChamberDirPin>,
        chamber_generation: Option<String>,
        role: Role,
        auth_role: Option<Role>,
        caller_name: String,
        bearer: Option<String>,
        call_request: Option<crate::call_request::CallRequest>,
    ) -> std::result::Result<String, MintTicketError> {
        self.mint_ticket_with_leased_request(
            chamber_id,
            chamber_path,
            chamber_dir_pin,
            chamber_generation,
            role,
            auth_role,
            caller_name,
            bearer,
            call_request,
            None,
        )
    }

    /// Mint a single-use WebSocket ticket carrying both a reserved call request
    /// and its kernel-enforced [`crate::call_request::CallClaimLease`]
    /// (Round 79 P2-1..3).
    #[allow(clippy::too_many_arguments)]
    pub fn mint_ticket_with_leased_request(
        &self,
        chamber_id: String,
        chamber_path: PathBuf,
        chamber_dir_pin: Option<crate::lifecycle::ChamberDirPin>,
        chamber_generation: Option<String>,
        role: Role,
        auth_role: Option<Role>,
        caller_name: String,
        bearer: Option<String>,
        call_request: Option<crate::call_request::CallRequest>,
        call_claim_lease: Option<crate::call_request::CallClaimLease>,
    ) -> std::result::Result<String, MintTicketError> {
        self.mint_ticket_with_leased_request_and_agent(
            chamber_id,
            chamber_path,
            chamber_dir_pin,
            chamber_generation,
            role,
            auth_role,
            caller_name,
            bearer,
            call_request,
            call_claim_lease,
            None,
            None,
        )
    }

    /// Mint a single-use WebSocket ticket carrying an optional reserved call
    /// request, its claim lease, a pinned voice `agent_id`, and optional
    /// call-opening `initial_context`.
    #[allow(clippy::too_many_arguments)]
    pub fn mint_ticket_with_leased_request_and_agent(
        &self,
        chamber_id: String,
        chamber_path: PathBuf,
        chamber_dir_pin: Option<crate::lifecycle::ChamberDirPin>,
        chamber_generation: Option<String>,
        role: Role,
        auth_role: Option<Role>,
        caller_name: String,
        bearer: Option<String>,
        call_request: Option<crate::call_request::CallRequest>,
        call_claim_lease: Option<crate::call_request::CallClaimLease>,
        agent_id: Option<String>,
        initial_context: Option<String>,
    ) -> std::result::Result<String, MintTicketError> {
        let cred_key = credential_key(auth_role.as_ref());
        let max_active = max_active_sessions_for(&role);
        {
            let active = self
                .active_sessions
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            if active.get(&cred_key).copied().unwrap_or(0) >= max_active {
                return Err(MintTicketError::TooManyActiveSessions);
            }
        }

        let now = Instant::now();
        let (result, expired) = {
            let mut guard = self.tickets.lock().unwrap_or_else(|p| p.into_inner());
            let expired = drain_expired_tickets(&mut guard, now);
            let pending = guard.values().filter(|t| t.cred_key == cred_key).count();
            if pending >= MAX_PENDING_TICKETS_PER_CRED {
                (Err(MintTicketError::TooManyPendingTickets), expired)
            } else {
                match crate::hub::tokens::generate_token().map_err(MintTicketError::Internal) {
                    Ok(token) => {
                        let ticket = VoiceTicket {
                            chamber_id,
                            chamber_path,
                            chamber_dir_pin,
                            chamber_generation,
                            role,
                            auth_role,
                            caller_name,
                            bearer,
                            cred_key,
                            expires_at: now + VOICE_TICKET_TTL,
                            call_request,
                            call_claim_lease,
                            agent_id,
                            initial_context,
                        };
                        guard.insert(token.clone(), ticket);
                        (Ok(token), expired)
                    }
                    Err(e) => (Err(e), expired),
                }
            }
        };
        release_expired_ticket_reservations(expired, self.v2_runtime());
        result
    }

    /// Test helper: backdate a minted ticket's expiration into the past so
    /// integration tests can deterministically exercise expired-ticket cleanup
    /// without waiting for `VOICE_TICKET_TTL` (Round 70 P2-19).
    #[doc(hidden)]
    pub fn expire_ticket_for_test(&self, token: &str) {
        let mut guard = self.tickets.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(ticket) = guard.get_mut(token) {
            ticket.expires_at = Instant::now() - Duration::from_secs(1);
        }
    }

    /// Atomically consume a ticket, verifying it has not expired and matches
    /// the resolved chamber's encoded ID (`entry.id`) verbatim.
    pub fn take_ticket(&self, token: &str, resolved_chamber_id: &str) -> Option<VoiceTicket> {
        let now = Instant::now();
        let (entry, expired) = {
            let mut guard = self.tickets.lock().unwrap_or_else(|p| p.into_inner());
            let expired = drain_expired_tickets(&mut guard, now);
            let entry = guard.remove(token);
            (entry, expired)
        };
        let v2 = self.v2_runtime();
        release_expired_ticket_reservations(expired, v2.clone());
        let entry = entry?;
        if entry.expires_at <= now {
            release_expired_ticket_reservations(vec![entry], v2);
            return None;
        }
        if entry.chamber_id != resolved_chamber_id {
            release_expired_ticket_reservations(vec![entry], v2);
            return None;
        }
        Some(entry)
    }

    /// Acquire a live-session concurrency permit for `ticket`, or return `None`
    /// if this credential has already reached its active-session cap.
    pub fn acquire_session(&self, ticket: &VoiceTicket) -> Option<VoiceSessionPermit> {
        let max_active = max_active_sessions_for(&ticket.role);
        let mut guard = self
            .active_sessions
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let count = guard.entry(ticket.cred_key.clone()).or_insert(0);
        if *count >= max_active {
            return None;
        }
        *count += 1;
        Some(VoiceSessionPermit {
            active_sessions: Arc::clone(&self.active_sessions),
            cred_key: ticket.cred_key.clone(),
        })
    }
}

fn drain_expired_tickets(map: &mut HashMap<String, VoiceTicket>, now: Instant) -> Vec<VoiceTicket> {
    let expired_keys: Vec<String> = map
        .iter()
        .filter(|(_, t)| t.expires_at <= now)
        .map(|(k, _)| k.clone())
        .collect();
    let mut expired = Vec::with_capacity(expired_keys.len());
    for k in expired_keys {
        if let Some(t) = map.remove(&k) {
            expired.push(t);
        }
    }
    expired
}

fn release_expired_ticket_reservations(
    expired: Vec<VoiceTicket>,
    v2: Option<Arc<crate::hub::v2::V2Runtime>>,
) {
    let to_release: Vec<VoiceTicket> = expired
        .into_iter()
        .filter(|t| {
            t.call_request
                .as_ref()
                .and_then(|r| r.reservation_id.as_deref())
                .is_some()
                && (v2.is_some() || !t.chamber_path.as_os_str().is_empty())
        })
        .collect();
    if to_release.is_empty() {
        return;
    }
    let release_all = move || {
        let now = chrono::Local::now().naive_local();
        for ticket in &to_release {
            if let Some(ref v2) = v2 {
                if let Some(ref req) = ticket.call_request {
                    if let Some(ref res_id) = req.reservation_id {
                        if let Ok(released) =
                            v2.db
                                .release_call_reservation(&ticket.chamber_id, &req.id, res_id, now)
                        {
                            v2.supervisor.events().emit(
                                crate::supervisor::HubEvent::CallRequestChanged {
                                    chamber_id: ticket.chamber_id.clone(),
                                    call_id: released.id,
                                    status: released.status,
                                },
                            );
                        }
                    }
                }
            } else {
                let _ = release_ticket_reservation(ticket);
            }
        }
    };
    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        handle.spawn_blocking(release_all);
    } else {
        release_all();
    }
}

/// Release any outbound call reservation attached to an un-upgraded ticket,
/// strictly conditioned on the ticket's pinned chamber directory identity and
/// checked generation, sampling effective time AFTER lock acquisition so
/// rejecting or expiring a stale ticket can NEVER mutate a replacement or
/// reset chamber or revive an already-expired ringing call (Round 69 P2-13,
/// Round 70 P2-17, Round 70 P2-18).
pub fn release_ticket_reservation(
    ticket: &VoiceTicket,
) -> Option<crate::call_request::ReleaseOutcome> {
    let req = ticket.call_request.as_ref()?;
    let res_id = req.reservation_id.as_deref()?;
    if ticket.chamber_path.as_os_str().is_empty() {
        return None;
    }
    crate::call_request::release_call_request_reservation_checked_with_pin(
        &ticket.chamber_path,
        ticket.chamber_dir_pin.as_ref(),
        &req.id,
        res_id,
        ticket.chamber_generation.as_deref(),
        None,
    )
    .ok()
}
