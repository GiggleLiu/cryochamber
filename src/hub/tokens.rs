//! Bearer-token store for public-mode cryohub: one owner token, N named
//! invite tokens scoped to chamber ids. Backing file is JSON at
//! `~/.config/cryo/cryohub-tokens.json`, mode 0600. Revocation tombstones
//! (`revoked_at`) rather than deletes, so the audit trail survives.

use std::io::Read;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TokenFile {
    pub owner: Option<String>,
    #[serde(default)]
    pub invites: Vec<Invite>,
}

/// Access tier for an invite link.
///
/// - `Visitor` ("discuss link"): read room messages/files and start read-only
///   voice calls (project context + web search). Cannot write inbox messages,
///   upload attachments, or ask the voice agent to trigger chamber actions.
/// - `Collaborator` ("action link"): full room participation — voice calls
///   with `delegate_to_agent`, plus text invoke and attachment uploads.
///
/// Defaults to `Collaborator` so invites minted before this field existed keep
/// their previous permissions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InviteAccess {
    Visitor,
    #[default]
    Collaborator,
}

impl InviteAccess {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Visitor => "visitor",
            Self::Collaborator => "collaborator",
        }
    }

    pub fn can_act(self) -> bool {
        matches!(self, Self::Collaborator)
    }
}

impl std::str::FromStr for InviteAccess {
    type Err = anyhow::Error;

    fn from_str(s: &str) -> Result<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "visitor" | "discuss" | "read_only" | "readonly" => Ok(Self::Visitor),
            "collaborator" | "action" | "write" => Ok(Self::Collaborator),
            other => bail!("invalid invite access '{other}': expected 'visitor' or 'collaborator'"),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Invite {
    pub token: String,
    pub name: String,
    pub chambers: Vec<String>,
    #[serde(default)]
    pub access: InviteAccess,
    pub created_at: String,
    #[serde(default)]
    pub revoked_at: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Role {
    Owner,
    Invite {
        name: String,
        chambers: Vec<String>,
        access: InviteAccess,
    },
}

impl Role {
    pub fn access_label(&self) -> &'static str {
        match self {
            Self::Owner => "owner",
            Self::Invite { access, .. } => access.as_str(),
        }
    }

    pub fn can_act(&self) -> bool {
        match self {
            Self::Owner => true,
            Self::Invite { access, .. } => access.can_act(),
        }
    }
}

/// 32 bytes from the OS CSPRNG, hex-encoded. No extra dependency: the hub
/// only runs on unix hosts (it already manages systemd/launchd services).
pub fn generate_token() -> Result<String> {
    let mut buf = [0u8; 32];
    std::fs::File::open("/dev/urandom")
        .context("open /dev/urandom")?
        .read_exact(&mut buf)
        .context("read /dev/urandom")?;
    Ok(buf.iter().map(|b| format!("{b:02x}")).collect())
}

/// Constant-time byte comparison — cheap insurance against timing probes.
fn ct_eq(a: &str, b: &str) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.bytes()
        .zip(b.bytes())
        .fold(0u8, |acc, (x, y)| acc | (x ^ y))
        == 0
}

impl TokenFile {
    pub fn resolve(&self, bearer: &str) -> Option<Role> {
        if let Some(owner) = &self.owner {
            if ct_eq(owner, bearer) {
                return Some(Role::Owner);
            }
        }
        self.invites
            .iter()
            .filter(|i| i.revoked_at.is_none())
            .find(|i| ct_eq(&i.token, bearer))
            .map(|i| Role::Invite {
                name: i.name.clone(),
                chambers: i.chambers.clone(),
                access: i.access,
            })
    }

    /// Create the owner token if absent; return it either way.
    pub fn ensure_owner(&mut self) -> Result<String> {
        if let Some(owner) = &self.owner {
            return Ok(owner.clone());
        }
        let token = generate_token()?;
        self.owner = Some(token.clone());
        Ok(token)
    }

    pub fn create_invite(&mut self, name: &str, chambers: Vec<String>) -> Result<Invite> {
        self.create_invite_with_access(name, chambers, InviteAccess::Collaborator)
    }

    pub fn create_invite_with_access(
        &mut self,
        name: &str,
        chambers: Vec<String>,
        access: InviteAccess,
    ) -> Result<Invite> {
        if name.trim().is_empty() {
            bail!("invite name is empty");
        }
        if self
            .invites
            .iter()
            .any(|i| i.name == name && i.revoked_at.is_none())
        {
            bail!("an active invite named '{name}' already exists");
        }
        // Store scopes in the canonical (encoded) form the chamber index keys
        // on. An operator may type either form on the CLI; normalizing here is
        // what lets the guard, the chamber list and the SSE filter all compare
        // the same string.
        let chambers: Vec<String> = chambers
            .iter()
            .map(|c| crate::hub::discovery::canonical_scope(c))
            .collect();
        let invite = Invite {
            token: generate_token()?,
            name: name.to_string(),
            chambers,
            access,
            created_at: chrono::Utc::now().to_rfc3339(),
            revoked_at: None,
        };
        self.invites.push(invite.clone());
        Ok(invite)
    }

    /// Tombstone the active invite with this name. Returns false if none.
    pub fn revoke(&mut self, name: &str) -> bool {
        for i in &mut self.invites {
            if i.name == name && i.revoked_at.is_none() {
                i.revoked_at = Some(chrono::Utc::now().to_rfc3339());
                return true;
            }
        }
        false
    }
}

/// Tokens live under the config root (honors `XDG_CONFIG_HOME`) rather than
/// `dirs::config_dir()` — see `crate::hub::paths::hub_tokens_path`.
pub fn default_tokens_path() -> PathBuf {
    crate::hub::paths::hub_tokens_path()
}

pub fn load_tokens(path: &Path) -> Result<TokenFile> {
    if !path.exists() {
        return Ok(TokenFile::default());
    }
    let raw = std::fs::read_to_string(path).with_context(|| format!("read {path:?}"))?;
    serde_json::from_str(&raw).with_context(|| format!("parse {path:?}"))
}

/// Sibling lock file serializing cross-process token read-modify-write
/// transactions (CLI + live `cryohub` server).
pub fn tokens_lock_path(path: &Path) -> PathBuf {
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("cryohub-tokens.json");
    path.with_file_name(format!(".{name}.lock"))
}

pub fn save_tokens(path: &Path, tokens: &TokenFile) -> Result<()> {
    let raw = serde_json::to_string_pretty(tokens)?;
    crate::persistence::write_durable(path, raw).with_context(|| format!("write {path:?}"))?;
    Ok(())
}

#[cfg(test)]
#[path = "../unit_tests/hub/tokens.rs"]
mod tests;
