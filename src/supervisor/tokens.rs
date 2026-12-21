//! Per-session 256-bit capability token registry for `cryo-agent` IPC.
//!
//! Each spawned worker attempt receives a fresh cryptographically random
//! `CRYO_SESSION_TOKEN` bound to one `(chamber_id, session_id)` and its active
//! command channel. The token is automatically revoked via [`SessionTokenGuard`]
//! when the attempt ends, crashes, times out, or panics — preventing cross-chamber
//! access or stale late writes from orphaned subprocesses.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, RwLock};

use anyhow::{Context, Result};
use ring::rand::{SecureRandom, SystemRandom};
use tokio::sync::{mpsc, oneshot};

/// Response returned from a session loop back to the `hub.sock` connection task.
///
/// When `delivered_tx` is `Some`, the socket writer reports `true` ONLY after
/// flushing the serialized response bytes to the client socket, or `false` on
/// peer EOF / write failure. Used by linger inbox-rejection so `ChamberRuntime`
/// never clears an accepted hibernate unless the worker actually received the
/// rejection.
pub struct SessionIpcReply {
    pub response: crate::socket::Response,
    pub delivered_tx: Option<oneshot::Sender<bool>>,
}

impl SessionIpcReply {
    pub fn immediate(response: crate::socket::Response) -> Self {
        Self {
            response,
            delivered_tx: None,
        }
    }

    pub fn tracked(response: crate::socket::Response) -> (Self, oneshot::Receiver<bool>) {
        let (tx, rx) = oneshot::channel();
        (
            Self {
                response,
                delivered_tx: Some(tx),
            },
            rx,
        )
    }
}

/// One authenticated `cryo-agent` IPC call forwarded from `hub.sock` to the
/// owning session loop.
pub struct SessionIpcCall {
    pub request: crate::socket::Request,
    pub reply_tx: oneshot::Sender<SessionIpcReply>,
}

/// Active routing target registered for one live `CRYO_SESSION_TOKEN`.
#[derive(Clone)]
pub struct ActiveSessionEntry {
    pub chamber_id: String,
    pub session_id: i64,
    pub session_num: u32,
    pub chamber_dir: PathBuf,
    pub cmd_tx: mpsc::Sender<SessionIpcCall>,
}

/// Thread-safe registry mapping active `CRYO_SESSION_TOKEN` strings to their
/// running session command channels.
#[derive(Clone, Default)]
pub struct SessionTokenRegistry {
    inner: Arc<RwLock<HashMap<String, ActiveSessionEntry>>>,
}

impl std::fmt::Debug for SessionTokenRegistry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let count = self.inner.read().map(|m| m.len()).unwrap_or(0);
        f.debug_struct("SessionTokenRegistry")
            .field("active_tokens", &count)
            .finish()
    }
}

impl SessionTokenRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Generate a fresh 256-bit random token, bind it to `entry`, and return
    /// `(token, guard)` where dropping `guard` immediately revokes the token.
    pub fn register(&self, entry: ActiveSessionEntry) -> Result<(String, SessionTokenGuard)> {
        let token = generate_session_token()?;
        {
            let mut map = self
                .inner
                .write()
                .unwrap_or_else(|poison| poison.into_inner());
            map.insert(token.clone(), entry);
        }
        let guard = SessionTokenGuard {
            registry: self.clone(),
            token: Some(token.clone()),
        };
        Ok((token, guard))
    }

    /// Look up the active session bound to `token`.
    pub fn lookup(&self, token: &str) -> Option<ActiveSessionEntry> {
        if token.is_empty() {
            return None;
        }
        let map = self
            .inner
            .read()
            .unwrap_or_else(|poison| poison.into_inner());
        map.get(token).cloned()
    }

    /// Explicitly revoke a token.
    pub fn revoke(&self, token: &str) {
        let mut map = self
            .inner
            .write()
            .unwrap_or_else(|poison| poison.into_inner());
        map.remove(token);
    }

    /// Number of currently registered live session tokens.
    pub fn active_count(&self) -> usize {
        self.inner.read().map(|m| m.len()).unwrap_or(0)
    }
}

/// RAII guard that revokes a session token as soon as the attempt ends or unwinds.
pub struct SessionTokenGuard {
    registry: SessionTokenRegistry,
    token: Option<String>,
}

impl SessionTokenGuard {
    pub fn revoke_now(mut self) {
        if let Some(tok) = self.token.take() {
            self.registry.revoke(&tok);
        }
    }
}

impl Drop for SessionTokenGuard {
    fn drop(&mut self) {
        if let Some(tok) = self.token.take() {
            self.registry.revoke(&tok);
        }
    }
}

fn generate_session_token() -> Result<String> {
    let rng = SystemRandom::new();
    let mut bytes = [0u8; 32];
    rng.fill(&mut bytes)
        .map_err(|_| anyhow::anyhow!("CSPRNG failed while generating CRYO_SESSION_TOKEN"))
        .context("session token generation")?;
    let mut hex = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write;
        let _ = write!(&mut hex, "{b:02x}");
    }
    Ok(hex)
}
