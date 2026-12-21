//! Bearer token store (owner + scoped collaborator/visitor invites) in SQLite.
//!
//! Security properties:
//! - Every token is indexed by its SHA-256 hex digest (`token_hash`).
//! - Invite tokens NEVER store plaintext in SQLite (enforced by a DB `CHECK`
//!   constraint: `role = 'owner' OR token_plain IS NULL`).
//! - Revocation sets `revoked_at` (terminal; never un-revoked on replay) and is
//!   visible atomically inside other SQLite transactions (e.g., `submit_feedback`).

use std::fmt::Write as _;

use rusqlite::{params, Connection, OptionalExtension, Row};
use serde::{Deserialize, Serialize};

use crate::db::chambers::is_unique_violation;
use crate::db::{now_timestamp, query_vec, Db, DbError, DbResult};
use crate::hub::tokens::{generate_token, InviteAccess, Role, TokenFile};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenRecord {
    pub id: String,
    pub role: String,
    pub name: String,
    pub chambers: Vec<String>,
    pub created_at: String,
    pub revoked_at: Option<String>,
}

/// Verified caller identity returned on bearer authentication.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedToken {
    pub token_id: String,
    pub role: Role,
}

/// Normalized legacy v1 invite entry passed to [`Db::reconcile_v1_token_snapshot`].
#[derive(Debug, Clone)]
pub(crate) struct V1InviteImport<'a> {
    pub name: &'a str,
    pub raw_token: &'a str,
    pub chambers: &'a [String],
    pub access: InviteAccess,
    pub created_at: &'a str,
    pub revoked_at: Option<&'a str>,
}

/// Hash a raw bearer token using SHA-256 (lowercase hex).
pub fn hash_token(raw: &str) -> String {
    let digest = ring::digest::digest(&ring::digest::SHA256, raw.as_bytes());
    let mut out = String::with_capacity(64);
    for b in digest.as_ref() {
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

fn new_token_id() -> String {
    format!("tok-{}", &uuid::Uuid::new_v4().simple().to_string()[..12])
}

fn load_token_chambers(conn: &Connection, token_id: &str) -> DbResult<Vec<String>> {
    query_vec(
        conn,
        "SELECT chamber_id FROM token_chambers WHERE token_id = ?1 ORDER BY chamber_id ASC",
        [token_id],
        |r| r.get(0),
    )
}

fn sync_token_chambers(conn: &Connection, token_id: &str, chamber_ids: &[String]) -> DbResult<()> {
    conn.execute("DELETE FROM token_chambers WHERE token_id = ?1", [token_id])?;
    for cid in chamber_ids {
        conn.execute(
            "INSERT OR IGNORE INTO token_chambers (token_id, chamber_id) VALUES (?1, ?2)",
            params![token_id, cid],
        )?;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn insert_invite_tx(
    tx: &Connection,
    name: &str,
    hash: &str,
    chamber_ids: &[String],
    access: InviteAccess,
    created_at: &str,
    revoked_at: Option<&str>,
    imported_from_v1: bool,
) -> DbResult<TokenRecord> {
    let id = new_token_id();
    let res = tx.execute(
        "INSERT INTO tokens (
            id, token_hash, token_plain, role, name, imported_from_v1, created_at, revoked_at
         ) VALUES (?1, ?2, NULL, ?3, ?4, ?5, ?6, ?7)",
        params![
            id,
            hash,
            access.as_str(),
            name,
            i64::from(imported_from_v1),
            created_at,
            revoked_at
        ],
    );
    if let Err(err) = res {
        if is_unique_violation(&err) {
            return Err(DbError::Conflict(format!(
                "an active invite named '{name}' already exists"
            )));
        }
        return Err(DbError::from(err));
    }
    sync_token_chambers(tx, &id, chamber_ids)?;
    let chambers = load_token_chambers(tx, &id)?;
    Ok(TokenRecord {
        id,
        role: access.as_str().to_string(),
        name: name.to_string(),
        chambers,
        created_at: created_at.to_string(),
        revoked_at: revoked_at.map(str::to_string),
    })
}

fn decode_token_meta(
    row: &Row<'_>,
) -> rusqlite::Result<(String, String, String, String, Option<String>)> {
    Ok((
        row.get(0)?,
        row.get(1)?,
        row.get(2)?,
        row.get(3)?,
        row.get(4)?,
    ))
}

fn import_invite_in_tx(
    tx: &Connection,
    name: &str,
    raw_token: &str,
    chamber_ids: &[String],
    access: InviteAccess,
    created_at: &str,
    revoked_at: Option<&str>,
) -> DbResult<(TokenRecord, bool)> {
    let hash = hash_token(raw_token);
    let existing = tx
        .query_row(
            "SELECT id, role, name, created_at, revoked_at FROM tokens
             WHERE token_hash = ?1 LIMIT 1",
            [&hash],
            decode_token_meta,
        )
        .optional()?;

    if let Some((id, role, existing_name, existing_created, existing_revoked)) = existing {
        if role != access.as_str() || existing_name != name {
            return Err(DbError::Conflict(format!(
                "imported invite '{name}' ({}) conflicts with existing token '{existing_name}' ({role})",
                access.as_str()
            )));
        }
        let effective_revoked = match (existing_revoked, revoked_at) {
            (Some(r), _) => Some(r),
            (None, Some(r)) => {
                tx.execute(
                    "UPDATE tokens SET revoked_at = ?1 WHERE id = ?2",
                    params![r, id],
                )?;
                Some(r.to_string())
            }
            (None, None) => None,
        };
        sync_token_chambers(tx, &id, chamber_ids)?;
        let chambers = load_token_chambers(tx, &id)?;
        return Ok((
            TokenRecord {
                id,
                role,
                name: existing_name,
                chambers,
                created_at: existing_created,
                revoked_at: effective_revoked,
            },
            false,
        ));
    }

    let rec = insert_invite_tx(
        tx,
        name,
        &hash,
        chamber_ids,
        access,
        created_at,
        revoked_at,
        true,
    )?;
    Ok((rec, true))
}

impl Db {
    /// Return the active owner plaintext token if one exists without minting one.
    pub fn get_active_owner_token(&self) -> DbResult<Option<String>> {
        self.read(|conn| {
            let existing: Option<Option<String>> = conn
                .query_row(
                    "SELECT token_plain FROM tokens
                     WHERE role = 'owner' AND revoked_at IS NULL
                     LIMIT 1",
                    [],
                    |row| row.get(0),
                )
                .optional()?;
            Ok(existing.flatten())
        })
    }

    /// Return the active owner token string, creating one atomically if absent.
    pub fn ensure_owner_token(&self) -> DbResult<String> {
        let now = now_timestamp();
        self.write_tx(|tx| {
            let existing: Option<Option<String>> = tx
                .query_row(
                    "SELECT token_plain FROM tokens
                     WHERE role = 'owner' AND revoked_at IS NULL
                     LIMIT 1",
                    [],
                    |row| row.get(0),
                )
                .optional()?;
            if let Some(Some(plain)) = existing {
                return Ok(plain);
            }
            let plain = generate_token().map_err(DbError::Internal)?;
            let hash = hash_token(&plain);
            let id = new_token_id();
            tx.execute(
                "INSERT INTO tokens (id, token_hash, token_plain, role, name, created_at)
                 VALUES (?1, ?2, ?3, 'owner', 'owner', ?4)",
                params![id, hash, plain, now],
            )?;
            Ok(plain)
        })
    }

    /// Delete an active owner token ONLY if its plaintext matches `expected_plain`
    /// (used to cleanly roll back a freshly minted SQLite owner token if OS
    /// service installation fails during `cryohub start --public`).
    pub fn delete_owner_token_if_matches(&self, expected_plain: &str) -> DbResult<bool> {
        let hash = hash_token(expected_plain);
        self.write_tx(|tx| {
            let deleted = tx.execute(
                "DELETE FROM tokens
                 WHERE role = 'owner'
                   AND revoked_at IS NULL
                   AND token_hash = ?1
                   AND token_plain = ?2",
                params![hash, expected_plain],
            )?;
            Ok(deleted > 0)
        })
    }

    /// Import an explicit owner token idempotently (returns `(token_id, inserted)`).
    /// Enforces v1's exact `TokenFile::is_valid_owner_token` grammar.
    pub fn import_owner_token(&self, plain: &str, created_at: &str) -> DbResult<(String, bool)> {
        if !TokenFile::is_valid_owner_token(plain) {
            return Err(DbError::Validation(
                "owner token must be non-empty visible ASCII without whitespace or control characters".into(),
            ));
        }
        let hash = hash_token(plain);
        self.write_tx(|tx| {
            if let Some((existing_id, existing_role, revoked)) = tx
                .query_row(
                    "SELECT id, role, revoked_at FROM tokens WHERE token_hash = ?1",
                    [&hash],
                    |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, String>(1)?,
                            r.get::<_, Option<String>>(2)?,
                        ))
                    },
                )
                .optional()?
            {
                if existing_role != "owner" || revoked.is_some() {
                    return Err(DbError::Conflict(
                        "imported owner token conflicts with an existing non-owner or revoked token"
                            .into(),
                    ));
                }
                return Ok((existing_id, false));
            }
            tx.execute(
                "UPDATE tokens SET revoked_at = ?1, token_plain = NULL
                 WHERE role = 'owner' AND revoked_at IS NULL",
                [created_at],
            )?;
            let id = new_token_id();
            tx.execute(
                "INSERT INTO tokens (id, token_hash, token_plain, role, name, imported_from_v1, created_at)
                 VALUES (?1, ?2, ?3, 'owner', 'owner', 1, ?4)",
                params![id, hash, plain, created_at],
            )?;
            Ok((id, true))
        })
    }

    /// Create a named invite scoped to `chamber_ids`, returning `(TokenRecord, raw_token)`.
    /// The raw token is returned ONCE here and never stored in plaintext in SQLite.
    pub fn create_invite(
        &self,
        name: &str,
        chamber_ids: &[String],
        access: InviteAccess,
    ) -> DbResult<(TokenRecord, String)> {
        let trimmed = name.trim();
        if trimmed.is_empty() || trimmed.len() > 64 {
            return Err(DbError::Validation(
                "invite name must be 1..=64 characters".into(),
            ));
        }
        if chamber_ids.is_empty() {
            return Err(DbError::Validation(
                "invite must grant access to at least one chamber".into(),
            ));
        }
        let plain = generate_token().map_err(DbError::Internal)?;
        let now = now_timestamp();
        let rec = self.insert_invite_with_raw(trimmed, &plain, chamber_ids, access, &now, None)?;
        Ok((rec, plain))
    }

    /// Insert a new invite with an explicit raw token (hashed immediately before DB write).
    pub fn insert_invite_with_raw(
        &self,
        name: &str,
        raw_token: &str,
        chamber_ids: &[String],
        access: InviteAccess,
        created_at: &str,
        revoked_at: Option<&str>,
    ) -> DbResult<TokenRecord> {
        let hash = hash_token(raw_token);
        self.write_tx(|tx| {
            insert_invite_tx(
                tx,
                name,
                &hash,
                chamber_ids,
                access,
                created_at,
                revoked_at,
                false,
            )
        })
    }

    /// Idempotently import an invite by `token_hash`:
    /// - Rejects inconsistent `(role, name)` identity mismatches on replay.
    /// - Applies incoming `revoked_at` (revocation is terminal; never un-revokes).
    /// - Synchronizes `token_chambers` to the exact resolved chamber list.
    ///
    /// Returns `(TokenRecord, inserted)`.
    pub fn import_invite_with_raw(
        &self,
        name: &str,
        raw_token: &str,
        chamber_ids: &[String],
        access: InviteAccess,
        created_at: &str,
        revoked_at: Option<&str>,
    ) -> DbResult<(TokenRecord, bool)> {
        self.write_tx(|tx| {
            import_invite_in_tx(
                tx,
                name,
                raw_token,
                chamber_ids,
                access,
                created_at,
                revoked_at,
            )
        })
    }

    /// True if any token (owner or invite) was previously imported from v1.
    pub fn has_imported_v1_tokens(&self) -> DbResult<bool> {
        self.read(|conn| {
            let exists: bool = conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM tokens WHERE imported_from_v1 = 1 AND revoked_at IS NULL)",
                [],
                |r| r.get(0),
            )?;
            Ok(exists)
        })
    }

    /// Atomically reconcile the complete v1 token store snapshot (owner + revoked
    /// invites + compacted/dropped tombstones + active invites) inside ONE SQLite
    /// transaction. Returns `(owner_inserted, invites_inserted)`.
    pub(crate) fn reconcile_v1_token_snapshot(
        &self,
        owner: Option<&str>,
        revoked_invites: &[V1InviteImport<'_>],
        active_invites: &[V1InviteImport<'_>],
        now: &str,
    ) -> DbResult<(bool, usize)> {
        let active_owner_hash = match owner {
            Some(plain) => {
                if !TokenFile::is_valid_owner_token(plain) {
                    return Err(DbError::Validation(
                        "owner token must be non-empty visible ASCII without whitespace or control characters".into(),
                    ));
                }
                Some(hash_token(plain))
            }
            None => None,
        };
        let active_invite_hashes: std::collections::HashSet<String> = active_invites
            .iter()
            .map(|inv| hash_token(inv.raw_token))
            .collect();

        self.write_tx(|tx| {
            let mut invites_inserted = 0usize;

            // Pass 1: Explicit revoked invites (preserves exact v1 `revoked_at` timestamps
            // and frees active names before same-name re-creations).
            for inv in revoked_invites {
                let (_, inserted) = import_invite_in_tx(
                    tx,
                    inv.name,
                    inv.raw_token,
                    inv.chambers,
                    inv.access,
                    inv.created_at,
                    inv.revoked_at,
                )?;
                if inserted {
                    invites_inserted += 1;
                }
            }

            // Pass 2: Revoke any previously imported v1 token (owner or invite) that is no
            // longer active in the snapshot (handles removed/rotated owners, compacted or
            // dropped tombstones, and zero-scope invites).
            let existing_v1: Vec<(String, String, String)> = query_vec(
                tx,
                "SELECT id, role, token_hash FROM tokens
                 WHERE imported_from_v1 = 1 AND revoked_at IS NULL",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )?;
            for (id, role, hash) in existing_v1 {
                let keep = if role == "owner" {
                    active_owner_hash.as_deref() == Some(hash.as_str())
                } else {
                    active_invite_hashes.contains(&hash)
                };
                if !keep {
                    tx.execute(
                        "UPDATE tokens SET revoked_at = ?1, token_plain = NULL
                         WHERE id = ?2 AND revoked_at IS NULL",
                        params![now, id],
                    )?;
                    tx.execute("DELETE FROM token_chambers WHERE token_id = ?1", [&id])?;
                }
            }

            // Pass 3: Import/keep active owner and upsert/sync all active invites.
            let mut owner_inserted = false;
            if let (Some(plain), Some(hash)) = (owner, active_owner_hash.as_deref()) {
                if let Some((_existing_id, existing_role, revoked)) = tx
                    .query_row(
                        "SELECT id, role, revoked_at FROM tokens WHERE token_hash = ?1",
                        [hash],
                        |r| {
                            Ok((
                                r.get::<_, String>(0)?,
                                r.get::<_, String>(1)?,
                                r.get::<_, Option<String>>(2)?,
                            ))
                        },
                    )
                    .optional()?
                {
                    if existing_role != "owner" || revoked.is_some() {
                        return Err(DbError::Conflict(
                            "imported owner token conflicts with an existing non-owner or revoked token"
                                .into(),
                        ));
                    }
                } else {
                    tx.execute(
                        "UPDATE tokens SET revoked_at = ?1, token_plain = NULL
                         WHERE role = 'owner' AND revoked_at IS NULL",
                        [now],
                    )?;
                    let id = new_token_id();
                    tx.execute(
                        "INSERT INTO tokens (id, token_hash, token_plain, role, name, imported_from_v1, created_at)
                         VALUES (?1, ?2, ?3, 'owner', 'owner', 1, ?4)",
                        params![id, hash, plain, now],
                    )?;
                    owner_inserted = true;
                }
            }

            for inv in active_invites {
                let (_, inserted) = import_invite_in_tx(
                    tx,
                    inv.name,
                    inv.raw_token,
                    inv.chambers,
                    inv.access,
                    inv.created_at,
                    None,
                )?;
                if inserted {
                    invites_inserted += 1;
                }
            }

            Ok((owner_inserted, invites_inserted))
        })
    }

    /// Authenticate a raw bearer token, returning its active [`VerifiedToken`] if valid.
    pub fn verify_bearer(&self, raw_token: &str) -> DbResult<Option<VerifiedToken>> {
        if raw_token.is_empty() {
            return Ok(None);
        }
        let hash = hash_token(raw_token);
        self.read(|conn| {
            let row = conn
                .query_row(
                    "SELECT id, role, name FROM tokens
                     WHERE token_hash = ?1 AND revoked_at IS NULL
                     LIMIT 1",
                    [&hash],
                    |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, String>(1)?,
                            r.get::<_, String>(2)?,
                        ))
                    },
                )
                .optional()?;
            let Some((id, role_raw, name)) = row else {
                return Ok(None);
            };
            let role = match role_raw.as_str() {
                "owner" => Role::Owner,
                "collaborator" => Role::Invite {
                    name,
                    chambers: load_token_chambers(conn, &id)?,
                    access: InviteAccess::Collaborator,
                },
                "visitor" => Role::Invite {
                    name,
                    chambers: load_token_chambers(conn, &id)?,
                    access: InviteAccess::Visitor,
                },
                other => {
                    return Err(DbError::Internal(anyhow::anyhow!(
                        "invalid token role in DB: '{other}'"
                    )))
                }
            };
            Ok(Some(VerifiedToken { token_id: id, role }))
        })
    }

    /// List all invite tokens (never returns plaintext tokens).
    pub fn list_invites(&self, include_revoked: bool) -> DbResult<Vec<TokenRecord>> {
        self.read(|conn| {
            let sql = if include_revoked {
                "SELECT id, role, name, created_at, revoked_at FROM tokens
                 WHERE role != 'owner' ORDER BY created_at DESC, rowid DESC"
            } else {
                "SELECT id, role, name, created_at, revoked_at FROM tokens
                 WHERE role != 'owner' AND revoked_at IS NULL ORDER BY created_at DESC, rowid DESC"
            };
            let meta_rows = query_vec(conn, sql, [], decode_token_meta)?;
            let mut out = Vec::with_capacity(meta_rows.len());
            for (id, role, name, created_at, revoked_at) in meta_rows {
                let chambers = load_token_chambers(conn, &id)?;
                out.push(TokenRecord {
                    id,
                    role,
                    name,
                    chambers,
                    created_at,
                    revoked_at,
                });
            }
            Ok(out)
        })
    }

    /// Revoke an active invite by name (tombstones `revoked_at`).
    pub fn revoke_invite_by_name(&self, name: &str) -> DbResult<bool> {
        let now = now_timestamp();
        self.write_tx(|tx| {
            let changed = tx.execute(
                "UPDATE tokens SET revoked_at = ?1
                 WHERE role != 'owner' AND name = ?2 AND revoked_at IS NULL",
                params![now, name],
            )?;
            Ok(changed > 0)
        })
    }
}
