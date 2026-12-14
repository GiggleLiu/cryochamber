//! Voice gateway module for Cryohub.
//!
//! Bridges browser/Tauri mobile clients over `/api/chambers/{id}/voice` to an
//! extensible [`provider::VoiceProviderFactory`] (Doubao-Seed-Realtime first),
//! backed by read-only local project context, live web search, visual companion
//! cards, optional chamber-agent task delegation, and shared post-call summaries.

pub mod config;
pub mod context;
pub mod doubao;
pub mod provider;
pub mod push;
pub mod session;
pub mod summary;
pub mod tools;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{bail, Result};

use crate::hub::tokens::Role;
use crate::hub::voice::config::VoiceConfig;
use crate::hub::voice::doubao::DoubaoSeedRealtimeFactory;
use crate::hub::voice::provider::VoiceProviderFactory;

/// Lifetime of a single-use WebSocket ticket minted by `POST .../voice/ticket`.
pub const VOICE_TICKET_TTL: Duration = Duration::from_secs(30);

/// Maximum simultaneous live voice sessions allowed per invite credential.
pub const MAX_ACTIVE_SESSIONS_INVITE: usize = 1;
/// Maximum simultaneous live voice sessions allowed for the owner/open mode.
pub const MAX_ACTIVE_SESSIONS_OWNER: usize = 3;
/// Maximum unconsumed voice tickets a single credential may hold concurrently.
pub const MAX_PENDING_TICKETS_PER_CRED: usize = 4;

#[derive(Debug, Clone)]
pub struct VoiceTicket {
    pub chamber_id: String,
    pub chamber_path: PathBuf,
    /// Chamber reset generation observed when the ticket was minted.
    pub chamber_generation: String,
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
}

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
    /// Optional injected factory + static config (used in tests and custom embeds).
    injected: Option<(Arc<dyn VoiceProviderFactory>, VoiceConfig)>,
    /// Short-lived, single-use WS upgrade tickets so bearer secrets never travel
    /// in WebSocket query strings or reverse-proxy access logs.
    tickets: Mutex<HashMap<String, VoiceTicket>>,
    /// Per-credential count of currently live voice sessions.
    active_sessions: Arc<Mutex<HashMap<String, usize>>>,
    /// Global concurrency cap on executing voice tools across sessions.
    tool_semaphore: Arc<tokio::sync::Semaphore>,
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
        }
    }

    /// Test / embedded voice hub backed by an explicit [`VoiceProviderFactory`].
    pub fn with_factory(factory: Arc<dyn VoiceProviderFactory>, config: VoiceConfig) -> Self {
        Self {
            config_path: None,
            injected: Some((factory, config)),
            tickets: Mutex::new(HashMap::new()),
            active_sessions: Arc::new(Mutex::new(HashMap::new())),
            tool_semaphore: Arc::new(tokio::sync::Semaphore::new(MAX_GLOBAL_VOICE_TOOLS)),
        }
    }

    pub fn tool_semaphore(&self) -> Arc<tokio::sync::Semaphore> {
        Arc::clone(&self.tool_semaphore)
    }

    /// True when a usable voice provider is configured.
    pub fn is_enabled(&self) -> bool {
        if self.injected.is_some() {
            return true;
        }
        self.load_config()
            .ok()
            .flatten()
            .is_some_and(|cfg| cfg.is_configured())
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

    /// Resolve the active provider factory and effective config for a new call.
    pub fn resolve_factory(&self) -> Result<(Arc<dyn VoiceProviderFactory>, VoiceConfig)> {
        if let Some((ref factory, ref cfg)) = self.injected {
            return Ok((factory.clone(), cfg.clone()));
        }
        let Some(cfg) = self.load_config()? else {
            bail!(
                "voice is not configured (create {})",
                crate::hub::paths::hub_voice_config_path().display()
            );
        };
        if !cfg.is_configured() {
            bail!(
                "voice provider '{}' is missing credentials in cryohub-voice.toml",
                cfg.provider
            );
        }
        let factory: Arc<dyn VoiceProviderFactory> =
            match cfg.provider.trim().to_ascii_lowercase().as_str() {
                "doubao" | "doubao-seed-realtime" => {
                    let doubao = cfg
                        .doubao
                        .clone()
                        .ok_or_else(|| anyhow::anyhow!("missing [doubao] section"))?;
                    Arc::new(DoubaoSeedRealtimeFactory::new(doubao))
                }
                other => bail!("unsupported voice provider '{other}'"),
            };
        Ok((factory, cfg))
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
                release_expired_ticket_reservations(&expired);
                return Err(MintTicketError::TooManyPendingTickets);
            }
            expired
        };
        release_expired_ticket_reservations(&expired);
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
            String::new(),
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
        chamber_generation: String,
        role: Role,
        auth_role: Option<Role>,
        caller_name: String,
        bearer: Option<String>,
        call_request: Option<crate::call_request::CallRequest>,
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
                            chamber_generation,
                            role,
                            auth_role,
                            caller_name,
                            bearer,
                            cred_key,
                            expires_at: now + VOICE_TICKET_TTL,
                            call_request,
                        };
                        guard.insert(token.clone(), ticket);
                        (Ok(token), expired)
                    }
                    Err(e) => (Err(e), expired),
                }
            }
        };
        release_expired_ticket_reservations(&expired);
        result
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
        release_expired_ticket_reservations(&expired);
        let entry = entry?;
        if entry.expires_at <= now {
            release_ticket_reservation(&entry);
            return None;
        }
        if entry.chamber_id != resolved_chamber_id {
            release_ticket_reservation(&entry);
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

fn release_expired_ticket_reservations(expired: &[VoiceTicket]) {
    for ticket in expired {
        release_ticket_reservation(ticket);
    }
}

/// Release any outbound call reservation attached to an un-upgraded ticket.
pub fn release_ticket_reservation(
    ticket: &VoiceTicket,
) -> Option<crate::call_request::ReleaseOutcome> {
    let req = ticket.call_request.as_ref()?;
    let res_id = req.reservation_id.as_deref()?;
    if ticket.chamber_path.as_os_str().is_empty() {
        return None;
    }
    crate::call_request::release_call_request_reservation(
        &ticket.chamber_path,
        &req.id,
        res_id,
        chrono::Local::now().naive_local(),
    )
    .ok()
}
