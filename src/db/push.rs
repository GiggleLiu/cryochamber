//! Web Push VAPID keypair (`meta` table) and owner push subscriptions in SQLite.

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use ring::rand::SystemRandom;
use ring::signature::{EcdsaKeyPair, KeyPair, ECDSA_P256_SHA256_FIXED_SIGNING};
use rusqlite::{params, OptionalExtension, Row};
use serde::{Deserialize, Serialize};

use crate::db::{
    checked_i64, decode_u64_col, get_meta_conn, now_timestamp, query_vec, set_meta_conn, Db,
    DbError, DbResult,
};

const META_VAPID_PKCS8: &str = "vapid_pkcs8_b64";
const META_VAPID_PUBLIC: &str = "vapid_public_key_b64";
const META_PUSH_NEXT_REV: &str = "push_next_revision";
const META_V1_PUSH_IMPORTED: &str = "v1_push_imported";
const MAX_SUBSCRIPTIONS: usize = 32;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VapidKeypair {
    pub pkcs8_b64: String,
    pub public_key_b64: String,
}

impl VapidKeypair {
    /// Verify that `pkcs8_b64` decodes to a valid P-256 ECDSA private key and
    /// its derived public key matches `public_key_b64`.
    pub fn validate(&self) -> DbResult<()> {
        let pkcs8 = URL_SAFE_NO_PAD
            .decode(self.pkcs8_b64.as_bytes())
            .map_err(|e| DbError::Validation(format!("invalid VAPID pkcs8 base64: {e}")))?;
        let rng = SystemRandom::new();
        let kp = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &pkcs8, &rng)
            .map_err(|_| DbError::Validation("corrupt VAPID P-256 private key".into()))?;
        let derived_pub = URL_SAFE_NO_PAD.encode(kp.public_key().as_ref());
        if derived_pub != self.public_key_b64 {
            return Err(DbError::Validation(
                "inconsistent VAPID keypair: public key does not match private key".into(),
            ));
        }
        Ok(())
    }

    /// Generate a fresh valid P-256 VAPID keypair.
    pub fn generate() -> DbResult<Self> {
        let rng = SystemRandom::new();
        let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &rng)
            .map_err(|_| DbError::Internal(anyhow::anyhow!("failed to generate VAPID keypair")))?;
        let kp = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, pkcs8.as_ref(), &rng)
            .map_err(|_| {
            DbError::Internal(anyhow::anyhow!("failed to load generated VAPID keypair"))
        })?;
        Ok(Self {
            pkcs8_b64: URL_SAFE_NO_PAD.encode(pkcs8.as_ref()),
            public_key_b64: URL_SAFE_NO_PAD.encode(kp.public_key().as_ref()),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PushSubscriptionRecord {
    pub endpoint: String,
    pub p256dh: String,
    pub auth: String,
    pub label: Option<String>,
    pub revision: u64,
    pub owner_gen: Option<String>,
    pub created_at: String,
}

fn decode_sub(row: &Row<'_>) -> rusqlite::Result<PushSubscriptionRecord> {
    Ok(PushSubscriptionRecord {
        endpoint: row.get(0)?,
        p256dh: row.get(1)?,
        auth: row.get(2)?,
        label: row.get(3)?,
        revision: decode_u64_col(row, 4)?,
        owner_gen: row.get(5)?,
        created_at: row.get(6)?,
    })
}

impl Db {
    /// Atomically load the stored VAPID keypair or generate and persist a fresh
    /// valid P-256 keypair inside one `BEGIN IMMEDIATE` transaction.
    pub fn get_or_init_vapid_keypair(&self) -> DbResult<VapidKeypair> {
        self.write_tx(|tx| {
            let pkcs8 = get_meta_conn(tx, META_VAPID_PKCS8)?;
            let pubk = get_meta_conn(tx, META_VAPID_PUBLIC)?;
            if let (Some(pkcs8_b64), Some(public_key_b64)) = (pkcs8, pubk) {
                let kp = VapidKeypair {
                    pkcs8_b64,
                    public_key_b64,
                };
                kp.validate()?;
                return Ok(kp);
            }
            let fresh = VapidKeypair::generate()?;
            set_meta_conn(tx, META_VAPID_PKCS8, &fresh.pkcs8_b64)?;
            set_meta_conn(tx, META_VAPID_PUBLIC, &fresh.public_key_b64)?;
            Ok(fresh)
        })
    }

    /// Prune push subscriptions belonging to rotated/previous owner generations.
    pub fn prune_push_subscriptions_for_other_owners(
        &self,
        current_owner_gen: &str,
    ) -> DbResult<u64> {
        self.write_tx(|tx| {
            let changed = tx.execute(
                "DELETE FROM push_subscriptions
                 WHERE owner_gen IS NULL OR owner_gen != ?1",
                [current_owner_gen],
            )?;
            Ok(changed as u64)
        })
    }

    /// Load the stored VAPID keypair in a single SQL query (atomic snapshot).
    pub fn get_vapid_keypair(&self) -> DbResult<Option<VapidKeypair>> {
        self.read(|conn| {
            let rows: Vec<(String, String)> = query_vec(
                conn,
                "SELECT key, value FROM meta WHERE key IN (?1, ?2)",
                params![META_VAPID_PKCS8, META_VAPID_PUBLIC],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            let mut pkcs8 = None;
            let mut pubk = None;
            for (k, v) in rows {
                if k == META_VAPID_PKCS8 {
                    pkcs8 = Some(v);
                } else if k == META_VAPID_PUBLIC {
                    pubk = Some(v);
                }
            }
            match (pkcs8, pubk) {
                (Some(pkcs8_b64), Some(public_key_b64)) => Ok(Some(VapidKeypair {
                    pkcs8_b64,
                    public_key_b64,
                })),
                _ => Ok(None),
            }
        })
    }

    /// Validate and store the VAPID keypair atomically.
    pub fn set_vapid_keypair(&self, keypair: &VapidKeypair) -> DbResult<()> {
        keypair.validate()?;
        self.write_tx(|tx| {
            set_meta_conn(tx, META_VAPID_PKCS8, &keypair.pkcs8_b64)?;
            set_meta_conn(tx, META_VAPID_PUBLIC, &keypair.public_key_b64)?;
            Ok(())
        })
    }

    /// Advance the stored `push_next_revision` high-water mark to at least `min_rev`
    /// (preserving v1's persisted revision counter even after deletions).
    pub fn ensure_push_revision_floor(&self, min_rev: u64) -> DbResult<()> {
        let _ = checked_i64(min_rev, "push_next_revision")?;
        self.write_tx(|tx| {
            let prev: u64 = get_meta_conn(tx, META_PUSH_NEXT_REV)?
                .and_then(|s| s.parse::<u64>().ok())
                .unwrap_or(0);
            if min_rev > prev {
                set_meta_conn(tx, META_PUSH_NEXT_REV, &min_rev.to_string())?;
            }
            Ok(())
        })
    }

    /// Upsert a Web Push subscription with a monotonically increasing `revision`,
    /// evicting oldest entries if the store exceeds `MAX_SUBSCRIPTIONS`.
    pub fn upsert_push_subscription(
        &self,
        endpoint: &str,
        p256dh: &str,
        auth: &str,
        label: Option<&str>,
        owner_gen: Option<&str>,
    ) -> DbResult<PushSubscriptionRecord> {
        if endpoint.trim().is_empty() || p256dh.trim().is_empty() || auth.trim().is_empty() {
            return Err(DbError::Validation(
                "push subscription endpoint, p256dh, and auth are required".into(),
            ));
        }
        let created_at = now_timestamp();
        self.write_tx(|tx| {
            let prev_rev: u64 = get_meta_conn(tx, META_PUSH_NEXT_REV)?
                .and_then(|s| s.parse::<u64>().ok())
                .unwrap_or(0);
            let next_rev = prev_rev
                .checked_add(1)
                .ok_or_else(|| DbError::StoreFull("push subscription revision exhausted".into()))?;
            let next_rev_i64 = checked_i64(next_rev, "push revision")?;
            set_meta_conn(tx, META_PUSH_NEXT_REV, &next_rev.to_string())?;

            tx.execute(
                "INSERT INTO push_subscriptions (
                    endpoint, p256dh, auth, label, revision, owner_gen, created_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                 ON CONFLICT(endpoint) DO UPDATE SET
                    p256dh = excluded.p256dh,
                    auth = excluded.auth,
                    label = excluded.label,
                    revision = excluded.revision,
                    owner_gen = excluded.owner_gen,
                    created_at = excluded.created_at",
                params![
                    endpoint,
                    p256dh,
                    auth,
                    label,
                    next_rev_i64,
                    owner_gen,
                    created_at,
                ],
            )?;

            tx.execute(
                "DELETE FROM push_subscriptions WHERE endpoint IN (
                    SELECT endpoint FROM push_subscriptions
                    ORDER BY revision DESC
                    LIMIT -1 OFFSET ?1
                 )",
                [MAX_SUBSCRIPTIONS as i64],
            )?;

            tx.query_row(
                "SELECT endpoint, p256dh, auth, label, revision, owner_gen, created_at
                 FROM push_subscriptions WHERE endpoint = ?1",
                [endpoint],
                decode_sub,
            )
            .map_err(DbError::from)
        })
    }

    /// True if a v1 push store was previously imported into this DB.
    pub fn has_imported_v1_push_state(&self) -> DbResult<bool> {
        self.read(|conn| {
            if get_meta_conn(conn, META_V1_PUSH_IMPORTED)?.is_some() {
                return Ok(true);
            }
            let exists: bool = conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM push_subscriptions WHERE imported_from_v1 = 1)",
                [],
                |r| r.get(0),
            )?;
            Ok(exists)
        })
    }

    /// Atomically reconcile a locked v1 push store snapshot (VAPID keypair,
    /// full subscription set with updates and removals, and `next_revision` floor)
    /// inside ONE SQLite transaction. Returns the number of newly inserted or
    /// updated subscriptions.
    pub fn reconcile_v1_push_store(
        &self,
        keypair: &VapidKeypair,
        subscriptions: &[crate::hub::voice::push::PushSubscription],
        next_revision_floor: u64,
    ) -> DbResult<usize> {
        keypair.validate()?;
        for sub in subscriptions {
            if sub.endpoint.trim().is_empty()
                || sub.p256dh.trim().is_empty()
                || sub.auth.trim().is_empty()
            {
                return Err(DbError::Validation(
                    "push subscription endpoint, p256dh, and auth are required".into(),
                ));
            }
        }
        let floor_i64 = checked_i64(next_revision_floor, "next_revision_floor")?;
        let _ = floor_i64;
        let mut active_endpoints = std::collections::HashSet::with_capacity(subscriptions.len());
        self.write_tx(|tx| {
            set_meta_conn(tx, META_VAPID_PKCS8, &keypair.pkcs8_b64)?;
            set_meta_conn(tx, META_VAPID_PUBLIC, &keypair.public_key_b64)?;
            set_meta_conn(tx, META_V1_PUSH_IMPORTED, "1")?;

            let mut max_rev = get_meta_conn(tx, META_PUSH_NEXT_REV)?
                .and_then(|s| s.parse::<u64>().ok())
                .unwrap_or(0)
                .max(next_revision_floor);

            let mut applied = 0usize;
            for sub in subscriptions {
                active_endpoints.insert(sub.endpoint.as_str());
                let rev = sub.revision.max(1);
                let rev_i64 = checked_i64(rev, "push revision")?;
                let ts = if sub.created_at.trim().is_empty() {
                    now_timestamp()
                } else {
                    sub.created_at.clone()
                };
                tx.execute(
                    "INSERT INTO push_subscriptions (
                        endpoint, p256dh, auth, label, revision, owner_gen, imported_from_v1, created_at
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, 1, ?7)
                     ON CONFLICT(endpoint) DO UPDATE SET
                        p256dh = excluded.p256dh,
                        auth = excluded.auth,
                        label = excluded.label,
                        revision = excluded.revision,
                        owner_gen = excluded.owner_gen,
                        imported_from_v1 = 1,
                        created_at = excluded.created_at",
                    params![
                        sub.endpoint,
                        sub.p256dh,
                        sub.auth,
                        sub.label,
                        rev_i64,
                        sub.owner_gen,
                        ts,
                    ],
                )?;
                max_rev = max_rev.max(rev);
                applied += 1;
            }

            // Remove any previously imported v1 subscription that was unsubscribed before retry.
            let existing_v1: Vec<String> = query_vec(
                tx,
                "SELECT endpoint FROM push_subscriptions WHERE imported_from_v1 = 1",
                [],
                |r| r.get(0),
            )?;
            for ep in existing_v1 {
                if !active_endpoints.contains(ep.as_str()) {
                    tx.execute("DELETE FROM push_subscriptions WHERE endpoint = ?1", [&ep])?;
                }
            }

            if max_rev > 0 {
                set_meta_conn(tx, META_PUSH_NEXT_REV, &max_rev.to_string())?;
            }
            Ok(applied)
        })
    }

    /// Idempotent import of a legacy push subscription preserving its original
    /// `revision` and `created_at` without bumping revisions on replay.
    /// Returns `Ok(true)` if inserted, `Ok(false)` if already present.
    #[allow(clippy::too_many_arguments)]
    pub fn import_push_subscription(
        &self,
        endpoint: &str,
        p256dh: &str,
        auth: &str,
        label: Option<&str>,
        owner_gen: Option<&str>,
        revision: u64,
        created_at: &str,
    ) -> DbResult<bool> {
        if endpoint.trim().is_empty() || p256dh.trim().is_empty() || auth.trim().is_empty() {
            return Err(DbError::Validation(
                "push subscription endpoint, p256dh, and auth are required".into(),
            ));
        }
        let rev = revision.max(1);
        let rev_i64 = checked_i64(rev, "push revision")?;
        let ts = if created_at.trim().is_empty() {
            now_timestamp()
        } else {
            created_at.to_string()
        };
        self.write_tx(|tx| {
            let exists: Option<i64> = tx
                .query_row(
                    "SELECT 1 FROM push_subscriptions WHERE endpoint = ?1",
                    [endpoint],
                    |r| r.get(0),
                )
                .optional()?;
            if exists.is_some() {
                return Ok(false);
            }
            tx.execute(
                "INSERT INTO push_subscriptions (
                    endpoint, p256dh, auth, label, revision, owner_gen, imported_from_v1, created_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, 1, ?7)",
                params![endpoint, p256dh, auth, label, rev_i64, owner_gen, ts],
            )?;
            let prev_rev: u64 = get_meta_conn(tx, META_PUSH_NEXT_REV)?
                .and_then(|s| s.parse::<u64>().ok())
                .unwrap_or(0);
            if rev > prev_rev {
                set_meta_conn(tx, META_PUSH_NEXT_REV, &rev.to_string())?;
            }
            Ok(true)
        })
    }

    /// List all stored push subscriptions (newest revision first).
    pub fn list_push_subscriptions(&self) -> DbResult<Vec<PushSubscriptionRecord>> {
        self.read(|conn| {
            query_vec(
                conn,
                "SELECT endpoint, p256dh, auth, label, revision, owner_gen, created_at
                 FROM push_subscriptions
                 ORDER BY revision DESC",
                [],
                decode_sub,
            )
        })
    }

    /// Remove a push subscription, optionally guarding by `expected_revision` so
    /// stale 404/410 delivery failures never prune a freshly refreshed subscription.
    pub fn delete_push_subscription(
        &self,
        endpoint: &str,
        expected_revision: Option<u64>,
    ) -> DbResult<bool> {
        let rev_i64 = expected_revision
            .map(|r| checked_i64(r, "expected_revision"))
            .transpose()?;
        self.write_tx(|tx| {
            let changed = match rev_i64 {
                Some(rev) => tx.execute(
                    "DELETE FROM push_subscriptions WHERE endpoint = ?1 AND revision = ?2",
                    params![endpoint, rev],
                )?,
                None => tx.execute(
                    "DELETE FROM push_subscriptions WHERE endpoint = ?1",
                    [endpoint],
                )?,
            };
            Ok(changed > 0)
        })
    }
}
