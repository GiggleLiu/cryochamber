//! Self-hosted background push delivery for Agent-Initiated Calls.
//!
//! Implements two zero-cloud-vendor delivery mechanisms:
//! 1. **Web Push (RFC 8291 `aes128gcm` + RFC 8292 VAPID ES256)** using `ring`
//!    (already in the dependency tree) — works out of the box on Android Chrome,
//!    iOS 16.4+ Safari Home Screen PWAs, and desktop browsers with an
//!    auto-generated P-256 VAPID keypair stored at `cryohub-push.json` (0600).
//! 2. **Optional Webhook** (`[outbound_calls].webhook_url` in
//!    `cryohub-voice.toml`) for Bark, ntfy, Pushover, Feishu, or custom hooks.

use std::net::{IpAddr, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{bail, Context, Result};
use axum::http::Uri;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use chrono::Local;
use ring::aead::{Aad, LessSafeKey, Nonce, UnboundKey, AES_128_GCM};
use ring::agreement::{self, EphemeralPrivateKey, UnparsedPublicKey, ECDH_P256};
use ring::hkdf::{KeyType, Prk, Salt, HKDF_SHA256};
use ring::rand::{SecureRandom, SystemRandom};
use ring::signature::{EcdsaKeyPair, KeyPair, ECDSA_P256_SHA256_FIXED_SIGNING};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::hub::state::{AppState, SseEvent};
use crate::persistence::{write_durable, FileLock};

const MAX_SUBSCRIPTIONS: usize = 32;
const MAX_ENDPOINT_LEN: usize = 2048;
const MAX_LABEL_CHARS: usize = 80;
const PUSH_HTTP_TIMEOUT_SECS: u64 = 10;
const WEBHOOK_HTTP_TIMEOUT_SECS: u64 = 5;
const VAPID_SUBJECT: &str = "mailto:cryochamber@localhost";
const VAPID_TTL_SECS: u64 = 12 * 3600;
const RECORD_SIZE: u32 = 4096;
/// RFC 8291 §4 / RFC 8188 single-record maximum plaintext budget:
/// 4096 - 86 (header) - 16 (GCM tag) - 1 (0x02 delimiter) = 3993 bytes.
pub const MAX_PUSH_PLAINTEXT_BYTES: usize = 3993;
const MAX_CONCURRENT_PUSH_DISPATCHES: usize = 4;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PushSubscription {
    pub endpoint: String,
    pub p256dh: String,
    pub auth: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    pub created_at: String,
    /// Monotonic revision assigned on every subscribe/refresh so stale 404/410
    /// prunes from an earlier delivery never remove a freshly refreshed entry.
    #[serde(default)]
    pub revision: u64,
    /// SHA-256 fingerprint of the owner token active when subscribed (`None`
    /// in loopback open mode). Subscriptions bound to a rotated/previous owner
    /// credential are ignored and pruned automatically.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_gen: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PushStoreFile {
    vapid_pkcs8_b64: String,
    vapid_public_key_b64: String,
    #[serde(default)]
    next_revision: u64,
    #[serde(default)]
    subscriptions: Vec<PushSubscription>,
}

struct DeliverySnapshot {
    pkcs8: Vec<u8>,
    vapid_pub_b64: String,
    subs: Vec<PushSubscription>,
}

/// Manages VAPID keys, owner push subscriptions, and background delivery.
pub struct PushHub {
    store_path: Option<PathBuf>,
    #[cfg(test)]
    allow_http_for_test: bool,
}

impl Default for PushHub {
    fn default() -> Self {
        Self::new()
    }
}

impl PushHub {
    pub fn new() -> Self {
        Self {
            store_path: None,
            #[cfg(test)]
            allow_http_for_test: false,
        }
    }

    pub fn with_store_path(path: PathBuf) -> Self {
        Self {
            store_path: Some(path),
            #[cfg(test)]
            allow_http_for_test: false,
        }
    }

    #[cfg(test)]
    pub(crate) fn with_store_path_allowing_http_for_test(path: PathBuf) -> Self {
        Self {
            store_path: Some(path),
            allow_http_for_test: true,
        }
    }

    fn path(&self) -> PathBuf {
        self.store_path
            .clone()
            .unwrap_or_else(crate::hub::paths::hub_push_store_path)
    }

    fn lock_path(store: &Path) -> PathBuf {
        let mut os = store.as_os_str().to_os_string();
        os.push(".lock");
        PathBuf::from(os)
    }

    fn load_or_init_unlocked(path: &Path) -> Result<PushStoreFile> {
        if path.exists() {
            let raw = std::fs::read_to_string(path)
                .with_context(|| format!("read push store {}", path.display()))?;
            let parsed: PushStoreFile = serde_json::from_str(&raw)
                .with_context(|| format!("parse push store {}", path.display()))?;
            // Sanity-verify keypair parses cleanly and its derived public key
            // matches the stored `vapid_public_key_b64`.
            let pkcs8 = URL_SAFE_NO_PAD
                .decode(parsed.vapid_pkcs8_b64.as_bytes())
                .context("decode vapid pkcs8")?;
            let rng = SystemRandom::new();
            let key_pair = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &pkcs8, &rng)
                .map_err(|_| anyhow::anyhow!("corrupt VAPID private key in {}", path.display()))?;
            let derived_pub = URL_SAFE_NO_PAD.encode(key_pair.public_key().as_ref());
            if derived_pub != parsed.vapid_public_key_b64 {
                bail!(
                    "inconsistent VAPID keypair in {}: stored public key does not match private key",
                    path.display()
                );
            }
            return Ok(parsed);
        }

        let rng = SystemRandom::new();
        let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &rng)
            .map_err(|_| anyhow::anyhow!("failed to generate VAPID P-256 keypair"))?;
        let key_pair =
            EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, pkcs8.as_ref(), &rng)
                .map_err(|_| anyhow::anyhow!("failed to load generated VAPID keypair"))?;
        let public_bytes = key_pair.public_key().as_ref();
        if public_bytes.len() != 65 || public_bytes[0] != 0x04 {
            bail!("unexpected VAPID P-256 public key format");
        }
        let store = PushStoreFile {
            vapid_pkcs8_b64: URL_SAFE_NO_PAD.encode(pkcs8.as_ref()),
            vapid_public_key_b64: URL_SAFE_NO_PAD.encode(public_bytes),
            next_revision: 1,
            subscriptions: Vec::new(),
        };
        save_store_unlocked(path, &store)?;
        Ok(store)
    }

    /// Return `(vapid_public_key_b64url, subscription_count)`, creating and
    /// persisting a fresh VAPID keypair on first call.
    pub fn vapid_public_info(&self) -> Result<(String, usize)> {
        self.vapid_public_info_for_owner(None)
    }

    /// Like [`vapid_public_info`], counting only subscriptions matching
    /// `owner_gen` when public-mode owner auth is active.
    pub fn vapid_public_info_for_owner(&self, owner_gen: Option<&str>) -> Result<(String, usize)> {
        let path = self.path();
        let _lock = FileLock::lock_exclusive(&Self::lock_path(&path)).context("lock push store")?;
        let store = Self::load_or_init_unlocked(&path)?;
        let count = store
            .subscriptions
            .iter()
            .filter(|s| subscription_matches_owner(s, owner_gen))
            .count();
        Ok((store.vapid_public_key_b64, count))
    }

    /// Validate and upsert an owner Web Push subscription.
    pub fn subscribe(
        &self,
        endpoint: &str,
        p256dh: &str,
        auth: &str,
        label: Option<String>,
    ) -> Result<usize> {
        self.subscribe_for_owner(endpoint, p256dh, auth, label, None)
    }

    /// Validate and upsert an owner Web Push subscription bound to `owner_gen`.
    pub fn subscribe_for_owner(
        &self,
        endpoint: &str,
        p256dh: &str,
        auth: &str,
        label: Option<String>,
        owner_gen: Option<String>,
    ) -> Result<usize> {
        let endpoint = endpoint.trim();
        validate_push_endpoint(endpoint)?;
        let ua_pub = decode_base64url(p256dh.trim()).context("invalid p256dh key")?;
        if ua_pub.len() != 65 || ua_pub[0] != 0x04 {
            bail!("p256dh must be a 65-byte uncompressed P-256 public key");
        }
        let auth_bytes = decode_base64url(auth.trim()).context("invalid auth secret")?;
        if auth_bytes.len() != 16 {
            bail!("auth secret must be 16 bytes");
        }

        let clean_label = label.and_then(|s| {
            let trimmed: String = s.trim().chars().take(MAX_LABEL_CHARS).collect();
            (!trimmed.is_empty()).then_some(trimmed)
        });

        let path = self.path();
        let _lock = FileLock::lock_exclusive(&Self::lock_path(&path)).context("lock push store")?;
        let mut store = Self::load_or_init_unlocked(&path)?;
        // Prune any subscriptions belonging to a rotated/stale owner token.
        if let Some(ref current_gen) = owner_gen {
            store
                .subscriptions
                .retain(|s| s.owner_gen.as_deref() == Some(current_gen.as_str()));
        }
        let max_existing = store
            .subscriptions
            .iter()
            .map(|s| s.revision)
            .max()
            .unwrap_or(0);
        let rev = store.next_revision.max(max_existing.saturating_add(1));
        store.next_revision = rev.saturating_add(1);
        let sub = PushSubscription {
            endpoint: endpoint.to_string(),
            p256dh: URL_SAFE_NO_PAD.encode(&ua_pub),
            auth: URL_SAFE_NO_PAD.encode(&auth_bytes),
            label: clean_label,
            created_at: Local::now().format("%Y-%m-%dT%H:%M:%S").to_string(),
            revision: rev,
            owner_gen,
        };
        if let Some(existing) = store
            .subscriptions
            .iter_mut()
            .find(|s| s.endpoint == endpoint)
        {
            *existing = sub;
        } else {
            if store.subscriptions.len() >= MAX_SUBSCRIPTIONS {
                store.subscriptions.remove(0);
            }
            store.subscriptions.push(sub);
        }
        let count = store.subscriptions.len();
        save_store_unlocked(&path, &store)?;
        Ok(count)
    }

    /// Remove a push subscription by endpoint. Returns remaining count.
    pub fn unsubscribe(&self, endpoint: &str) -> Result<usize> {
        let endpoint = endpoint.trim();
        let path = self.path();
        if !path.exists() {
            return Ok(0);
        }
        let _lock = FileLock::lock_exclusive(&Self::lock_path(&path)).context("lock push store")?;
        let mut store = Self::load_or_init_unlocked(&path)?;
        let before = store.subscriptions.len();
        store.subscriptions.retain(|s| s.endpoint != endpoint);
        if store.subscriptions.len() != before {
            save_store_unlocked(&path, &store)?;
        }
        Ok(store.subscriptions.len())
    }

    /// Remove a stale subscription ONLY if its persisted revision still matches
    /// the failed delivery snapshot, preventing races with a fresh re-subscribe.
    pub fn unsubscribe_if_revision(&self, endpoint: &str, expected_revision: u64) -> Result<bool> {
        let endpoint = endpoint.trim();
        let path = self.path();
        if !path.exists() {
            return Ok(false);
        }
        let _lock = FileLock::lock_exclusive(&Self::lock_path(&path)).context("lock push store")?;
        let mut store = Self::load_or_init_unlocked(&path)?;
        let before = store.subscriptions.len();
        store
            .subscriptions
            .retain(|s| !(s.endpoint == endpoint && s.revision == expected_revision));
        let removed = store.subscriptions.len() != before;
        if removed {
            save_store_unlocked(&path, &store)?;
        }
        Ok(removed)
    }

    fn snapshot_for_delivery(&self, owner_gen: Option<&str>) -> Result<Option<DeliverySnapshot>> {
        let path = self.path();
        if !path.exists() {
            return Ok(None);
        }
        let _lock = FileLock::lock_exclusive(&Self::lock_path(&path)).context("lock push store")?;
        let mut store = Self::load_or_init_unlocked(&path)?;
        if let Some(current_gen) = owner_gen {
            let before = store.subscriptions.len();
            store
                .subscriptions
                .retain(|s| s.owner_gen.as_deref() == Some(current_gen));
            if store.subscriptions.len() != before {
                let _ = save_store_unlocked(&path, &store);
            }
        }
        if store.subscriptions.is_empty() {
            return Ok(None);
        }
        let pkcs8 = URL_SAFE_NO_PAD
            .decode(store.vapid_pkcs8_b64.as_bytes())
            .context("decode vapid pkcs8")?;
        Ok(Some(DeliverySnapshot {
            pkcs8,
            vapid_pub_b64: store.vapid_public_key_b64,
            subs: store.subscriptions,
        }))
    }

    /// Deliver a JSON push payload to all SQLite-stored owner push subscriptions
    /// matching `owner_gen` (Cryohub v2), pruning rotated/404/410 entries safely
    /// by revision. Returns `(delivered_count, pruned_count)`.
    pub fn send_to_db_for_owner(
        &self,
        db: &crate::db::Db,
        payload: &Value,
        ttl_secs: u64,
        owner_gen: Option<&str>,
    ) -> Result<(usize, usize)> {
        let (delivered, pruned, _) = self.send_to_db_for_owner_detailed(
            db,
            payload,
            PushDeliveryTtl::FixedSecs(ttl_secs),
            owner_gen,
            &|| chrono::Utc::now().timestamp_millis(),
            None,
        )?;
        Ok((delivered, pruned))
    }

    fn send_to_db_for_owner_detailed(
        &self,
        db: &crate::db::Db,
        payload: &Value,
        ttl_mode: PushDeliveryTtl,
        owner_gen: Option<&str>,
        now_ms: &(dyn Fn() -> i64 + Sync),
        still_eligible: Option<&(dyn Fn() -> bool + Sync)>,
    ) -> Result<(usize, usize, PushBatchOutcome)> {
        if still_eligible.is_some_and(|ok| !ok())
            || resolve_live_ttl_secs(ttl_mode, now_ms).is_none()
        {
            return Ok((0, 0, PushBatchOutcome::Suppressed));
        }
        let Some(kp) = db.get_vapid_keypair()? else {
            return Ok((0, 0, PushBatchOutcome::NoTargets));
        };
        if let Some(current_gen) = owner_gen {
            let _ = db.prune_push_subscriptions_for_other_owners(current_gen);
        }
        let db_subs = db.list_push_subscriptions()?;
        let subs: Vec<PushSubscription> = db_subs
            .into_iter()
            .filter(|s| match owner_gen {
                Some(expected) => s.owner_gen.as_deref() == Some(expected),
                None => true,
            })
            .map(|s| PushSubscription {
                endpoint: s.endpoint,
                p256dh: s.p256dh,
                auth: s.auth,
                label: s.label,
                created_at: s.created_at,
                revision: s.revision,
                owner_gen: s.owner_gen,
            })
            .collect();
        if subs.is_empty() {
            return Ok((0, 0, PushBatchOutcome::NoTargets));
        }
        let pkcs8 = URL_SAFE_NO_PAD
            .decode(kp.pkcs8_b64.as_bytes())
            .context("decode vapid pkcs8")?;
        let rng = SystemRandom::new();
        let key_pair = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &pkcs8, &rng)
            .map_err(|_| anyhow::anyhow!("corrupt VAPID private key in SQLite"))?;
        let plaintext = encode_bounded_push_payload(payload)?;
        let agent = ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(PUSH_HTTP_TIMEOUT_SECS)))
            .max_redirects(0)
            .http_status_as_error(false)
            .build()
            .new_agent();

        #[cfg(test)]
        let allow_http = self.allow_http_for_test;
        #[cfg(not(test))]
        let allow_http = false;

        let mut delivered = 0usize;
        let mut attempted = 0usize;
        let mut suppressed = false;
        let mut stale: Vec<(String, u64)> = Vec::new();
        for sub in &subs {
            if still_eligible.is_some_and(|ok| !ok())
                || resolve_live_ttl_secs(ttl_mode, now_ms).is_none()
            {
                suppressed = true;
                break;
            }
            match send_one_web_push_inner(
                &agent,
                &key_pair,
                &kp.public_key_b64,
                sub,
                &plaintext,
                ttl_mode,
                now_ms,
                still_eligible,
                allow_http,
                None,
            ) {
                Ok(PushSendOutcome::Delivered) => {
                    attempted += 1;
                    delivered += 1;
                }
                Ok(PushSendOutcome::Gone) => {
                    attempted += 1;
                    stale.push((sub.endpoint.clone(), sub.revision));
                }
                Ok(PushSendOutcome::Expired) => {
                    suppressed = true;
                    break;
                }
                Err(err) => {
                    attempted += 1;
                    eprintln!("[push] web push delivery failed: {err:#}");
                }
            }
        }
        let mut pruned = 0usize;
        for (gone, rev) in stale {
            if db
                .delete_push_subscription(&gone, Some(rev))
                .unwrap_or(false)
            {
                pruned += 1;
            }
        }
        let outcome = if attempted > 0 {
            PushBatchOutcome::DeliveredOrAttempted
        } else if suppressed {
            PushBatchOutcome::Suppressed
        } else {
            PushBatchOutcome::NoTargets
        };
        Ok((delivered, pruned, outcome))
    }

    /// Deliver a JSON push payload to all subscribed owner browsers/PWAs.
    /// Returns `(delivered_count, pruned_count)`.
    pub fn send_to_all(&self, payload: &Value, ttl_secs: u64) -> Result<(usize, usize)> {
        self.send_to_all_for_owner(payload, ttl_secs, None)
    }

    /// Deliver a JSON push payload only to subscriptions authorized under the
    /// live `owner_gen` (if public mode is active), pruning rotated or gone
    /// subscriptions safely by revision.
    pub fn send_to_all_for_owner(
        &self,
        payload: &Value,
        ttl_secs: u64,
        owner_gen: Option<&str>,
    ) -> Result<(usize, usize)> {
        self.send_to_all_for_owner_inner(
            payload,
            PushDeliveryTtl::FixedSecs(ttl_secs),
            owner_gen,
            &|| chrono::Utc::now().timestamp_millis(),
            None,
            &send_one_web_push,
        )
    }

    /// Deadline-aware variant of [`send_to_all_for_owner`] that carries
    /// `expires_at_ms` through push-store lock release, batch iteration, AND
    /// individual HTTP request preparation so expired rings never begin an HTTP
    /// POST even if DNS resolution or crypto prep crosses the deadline
    /// (Round 82 P2-13, Round 83 P2-7).
    pub fn send_to_all_for_owner_until(
        &self,
        payload: &Value,
        expires_at_ms: i64,
        owner_gen: Option<&str>,
    ) -> Result<(usize, usize)> {
        self.send_to_all_for_owner_inner(
            payload,
            PushDeliveryTtl::UntilUtcMs(expires_at_ms),
            owner_gen,
            &|| chrono::Utc::now().timestamp_millis(),
            None,
            &send_one_web_push,
        )
    }

    #[cfg(test)]
    #[allow(clippy::type_complexity)]
    pub(crate) fn send_to_all_for_owner_until_with_test_hooks(
        &self,
        payload: &Value,
        expires_at_ms: i64,
        owner_gen: Option<&str>,
        now_ms: &(dyn Fn() -> i64 + Sync),
        sender: &(dyn Fn(
            &ureq::Agent,
            &EcdsaKeyPair,
            &str,
            &PushSubscription,
            &[u8],
            u64,
        ) -> Result<PushSendOutcome>
              + Sync),
    ) -> Result<(usize, usize)> {
        let adapter = |agent: &ureq::Agent,
                       kp: &EcdsaKeyPair,
                       pub_b64: &str,
                       sub: &PushSubscription,
                       body: &[u8],
                       ttl_mode: PushDeliveryTtl,
                       clock: &(dyn Fn() -> i64 + Sync),
                       still_eligible: Option<&(dyn Fn() -> bool + Sync)>|
         -> Result<PushSendOutcome> {
            if still_eligible.is_some_and(|ok| !ok()) {
                return Ok(PushSendOutcome::Expired);
            }
            let Some(live_ttl) = resolve_live_ttl_secs(ttl_mode, clock) else {
                return Ok(PushSendOutcome::Expired);
            };
            sender(agent, kp, pub_b64, sub, body, live_ttl)
        };
        self.send_to_all_for_owner_inner(
            payload,
            PushDeliveryTtl::UntilUtcMs(expires_at_ms),
            owner_gen,
            now_ms,
            None,
            &adapter,
        )
    }

    #[cfg(test)]
    pub(crate) fn send_to_all_for_owner_until_real_sender_for_test(
        &self,
        payload: &Value,
        expires_at_ms: i64,
        now_ms: &(dyn Fn() -> i64 + Sync),
        after_prep: Option<&(dyn Fn() + Sync)>,
    ) -> Result<(usize, usize)> {
        self.send_to_all_for_owner_until_real_sender_with_eligibility_for_test(
            payload,
            expires_at_ms,
            now_ms,
            None,
            after_prep,
        )
    }

    #[cfg(test)]
    pub(crate) fn send_to_all_for_owner_until_real_sender_with_eligibility_for_test(
        &self,
        payload: &Value,
        expires_at_ms: i64,
        now_ms: &(dyn Fn() -> i64 + Sync),
        still_eligible: Option<&(dyn Fn() -> bool + Sync)>,
        after_prep: Option<&(dyn Fn() + Sync)>,
    ) -> Result<(usize, usize)> {
        let adapter = |agent: &ureq::Agent,
                       kp: &EcdsaKeyPair,
                       pub_b64: &str,
                       sub: &PushSubscription,
                       body: &[u8],
                       ttl_mode: PushDeliveryTtl,
                       clock: &(dyn Fn() -> i64 + Sync),
                       eligible: Option<&(dyn Fn() -> bool + Sync)>|
         -> Result<PushSendOutcome> {
            send_one_web_push_inner(
                agent, kp, pub_b64, sub, body, ttl_mode, clock, eligible, true, after_prep,
            )
        };
        self.send_to_all_for_owner_inner(
            payload,
            PushDeliveryTtl::UntilUtcMs(expires_at_ms),
            None,
            now_ms,
            still_eligible,
            &adapter,
        )
    }

    #[allow(clippy::type_complexity)]
    fn send_to_all_for_owner_inner(
        &self,
        payload: &Value,
        ttl_mode: PushDeliveryTtl,
        owner_gen: Option<&str>,
        now_ms: &(dyn Fn() -> i64 + Sync),
        still_eligible: Option<&(dyn Fn() -> bool + Sync)>,
        sender: &(dyn Fn(
            &ureq::Agent,
            &EcdsaKeyPair,
            &str,
            &PushSubscription,
            &[u8],
            PushDeliveryTtl,
            &(dyn Fn() -> i64 + Sync),
            Option<&(dyn Fn() -> bool + Sync)>,
        ) -> Result<PushSendOutcome>
              + Sync),
    ) -> Result<(usize, usize)> {
        let (delivered, pruned, _) = self.send_to_all_for_owner_inner_detailed(
            payload,
            ttl_mode,
            owner_gen,
            now_ms,
            still_eligible,
            sender,
        )?;
        Ok((delivered, pruned))
    }

    #[allow(clippy::type_complexity)]
    fn send_to_all_for_owner_inner_detailed(
        &self,
        payload: &Value,
        ttl_mode: PushDeliveryTtl,
        owner_gen: Option<&str>,
        now_ms: &(dyn Fn() -> i64 + Sync),
        still_eligible: Option<&(dyn Fn() -> bool + Sync)>,
        sender: &(dyn Fn(
            &ureq::Agent,
            &EcdsaKeyPair,
            &str,
            &PushSubscription,
            &[u8],
            PushDeliveryTtl,
            &(dyn Fn() -> i64 + Sync),
            Option<&(dyn Fn() -> bool + Sync)>,
        ) -> Result<PushSendOutcome>
              + Sync),
    ) -> Result<(usize, usize, PushBatchOutcome)> {
        if still_eligible.is_some_and(|ok| !ok())
            || resolve_live_ttl_secs(ttl_mode, now_ms).is_none()
        {
            return Ok((0, 0, PushBatchOutcome::Suppressed));
        }
        let Some(DeliverySnapshot {
            pkcs8,
            vapid_pub_b64,
            subs,
        }) = self.snapshot_for_delivery(owner_gen)?
        else {
            return Ok((0, 0, PushBatchOutcome::NoTargets));
        };
        if still_eligible.is_some_and(|ok| !ok())
            || resolve_live_ttl_secs(ttl_mode, now_ms).is_none()
        {
            return Ok((0, 0, PushBatchOutcome::Suppressed));
        }
        let rng = SystemRandom::new();
        let key_pair = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &pkcs8, &rng)
            .map_err(|_| anyhow::anyhow!("invalid VAPID private key"))?;
        let payload_bytes = encode_bounded_push_payload(payload)?;
        let agent = ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(PUSH_HTTP_TIMEOUT_SECS)))
            .max_redirects(0)
            .http_status_as_error(false)
            .build()
            .new_agent();

        let mut delivered = 0usize;
        let mut attempted = 0usize;
        let mut suppressed = false;
        let mut stale: Vec<(String, u64)> = Vec::new();
        for sub in &subs {
            if still_eligible.is_some_and(|ok| !ok())
                || resolve_live_ttl_secs(ttl_mode, now_ms).is_none()
            {
                suppressed = true;
                break;
            }
            match sender(
                &agent,
                &key_pair,
                &vapid_pub_b64,
                sub,
                &payload_bytes,
                ttl_mode,
                now_ms,
                still_eligible,
            ) {
                Ok(PushSendOutcome::Delivered) => {
                    attempted += 1;
                    delivered += 1;
                }
                Ok(PushSendOutcome::Gone) => {
                    attempted += 1;
                    stale.push((sub.endpoint.clone(), sub.revision));
                }
                Ok(PushSendOutcome::Expired) => {
                    suppressed = true;
                    break;
                }
                Err(err) => {
                    attempted += 1;
                    eprintln!("[push] web push delivery failed: {err:#}");
                }
            }
        }
        let mut pruned = 0usize;
        for (gone, rev) in stale {
            if self.unsubscribe_if_revision(&gone, rev).unwrap_or(false) {
                pruned += 1;
            }
        }
        let outcome = if attempted > 0 {
            PushBatchOutcome::DeliveredOrAttempted
        } else if suppressed {
            PushBatchOutcome::Suppressed
        } else {
            PushBatchOutcome::NoTargets
        };
        Ok((delivered, pruned, outcome))
    }
}

fn subscription_matches_owner(sub: &PushSubscription, owner_gen: Option<&str>) -> bool {
    match owner_gen {
        Some(expected) => sub.owner_gen.as_deref() == Some(expected),
        None => true,
    }
}

/// Serialize a push payload within RFC 8291's 3993-byte single-record limit,
/// falling back to a compact payload when long paths/briefs would overflow.
pub fn encode_bounded_push_payload(payload: &Value) -> Result<Vec<u8>> {
    let raw = serde_json::to_vec(payload)?;
    if raw.len() <= MAX_PUSH_PLAINTEXT_BYTES {
        return Ok(raw);
    }
    let compact = json!({
        "type": payload.get("type").and_then(Value::as_str).unwrap_or("call_ring"),
        "chamber_id": payload.get("chamber_id").and_then(Value::as_str).unwrap_or(""),
        "chamber_name": crate::hub::voice::context::truncate_chars(
            payload.get("chamber_name").and_then(Value::as_str).unwrap_or("Cryochamber"),
            64,
        ),
        "request_id": payload.get("request_id").and_then(Value::as_str).unwrap_or(""),
        "subject": crate::hub::voice::context::truncate_chars(
            payload.get("subject").and_then(Value::as_str).unwrap_or("Incoming call"),
            96,
        ),
        "brief": "",
        "urgency": payload.get("urgency").and_then(Value::as_str).unwrap_or("normal"),
        "expires_at": payload.get("expires_at").and_then(Value::as_str).unwrap_or(""),
        "expires_at_ms": payload.get("expires_at_ms").and_then(Value::as_i64).unwrap_or(0),
    });
    let bytes = serde_json::to_vec(&compact)?;
    if bytes.len() <= MAX_PUSH_PLAINTEXT_BYTES {
        return Ok(bytes);
    }
    // Ultra-compact fallback if chamber_id itself is abnormally huge.
    let minimal = json!({
        "type": payload.get("type").and_then(Value::as_str).unwrap_or("call_ring"),
        "request_id": payload.get("request_id").and_then(Value::as_str).unwrap_or(""),
        "subject": "Incoming call",
        "urgency": payload.get("urgency").and_then(Value::as_str).unwrap_or("normal"),
    });
    let min_bytes = serde_json::to_vec(&minimal)?;
    if min_bytes.len() > MAX_PUSH_PLAINTEXT_BYTES {
        bail!("push payload exceeds RFC 8291 single-record limit");
    }
    Ok(min_bytes)
}

fn save_store_unlocked(path: &Path, store: &PushStoreFile) -> Result<()> {
    let json = serde_json::to_string_pretty(store).context("serialize push store")?;
    write_durable(path, &json)?;
    Ok(())
}

/// Validate that a browser-provided Web Push endpoint is a public HTTPS URL
/// and return its canonical VAPID `aud` origin (`https://host[:port]`).
pub fn validate_push_endpoint(endpoint: &str) -> Result<String> {
    if endpoint.is_empty() || endpoint.len() > MAX_ENDPOINT_LEN {
        bail!("invalid push endpoint length");
    }
    let uri: Uri = endpoint.parse().context("invalid push endpoint URL")?;
    if uri.scheme_str() != Some("https") {
        bail!("push endpoint must use https://");
    }
    let host = uri
        .host()
        .filter(|h| !h.is_empty())
        .ok_or_else(|| anyhow::anyhow!("push endpoint is missing host"))?;
    let host_lower = host.to_ascii_lowercase();
    if host_lower == "localhost"
        || host_lower.ends_with(".localhost")
        || host_lower.ends_with(".local")
    {
        bail!("push endpoint host cannot be local");
    }
    let bare_host = host_lower.trim_start_matches('[').trim_end_matches(']');
    if let Ok(ip) = bare_host.parse::<IpAddr>() {
        if is_non_public_ip(ip) {
            bail!("push endpoint cannot target private or loopback IP");
        }
    }
    let aud = match uri.port_u16() {
        Some(port) if port != 443 => format!("https://{host_lower}:{port}"),
        _ => format!("https://{host_lower}"),
    };
    Ok(aud)
}

fn verify_endpoint_resolves_public(endpoint: &str) -> Result<()> {
    let uri: Uri = endpoint.parse().context("invalid push endpoint URL")?;
    let host = uri
        .host()
        .ok_or_else(|| anyhow::anyhow!("push endpoint missing host"))?;
    let bare_host = host.trim_start_matches('[').trim_end_matches(']');
    let port = uri.port_u16().unwrap_or(443);
    let addrs: Vec<_> = (bare_host, port)
        .to_socket_addrs()
        .context("resolve push endpoint DNS")?
        .collect();
    if addrs.is_empty() {
        bail!("push endpoint resolved to no addresses");
    }
    for addr in addrs {
        if is_non_public_ip(addr.ip()) {
            bail!("push endpoint resolved to non-public address {}", addr.ip());
        }
    }
    Ok(())
}

fn is_non_public_ip(ip: IpAddr) -> bool {
    let canonical = match ip {
        IpAddr::V6(v6) => v6.to_canonical(),
        v4 => v4,
    };
    match canonical {
        IpAddr::V4(v4) => {
            let [a, b, c, _] = v4.octets();
            v4.is_loopback()
                || v4.is_private()
                || v4.is_link_local()
                || v4.is_unspecified()
                || v4.is_broadcast()
                || v4.is_multicast()
                // RFC 6598 CGNAT (100.64.0.0/10)
                || (a == 100 && (64..=127).contains(&b))
                // IETF protocol / TEST-NET / benchmark / reserved
                || (a == 192 && b == 0 && (c == 0 || c == 2))
                || (a == 198 && (b == 18 || b == 19))
                || (a == 198 && b == 51 && c == 100)
                || (a == 203 && b == 0 && c == 113)
                || a >= 240
        }
        IpAddr::V6(v6) => {
            let segs = v6.segments();
            v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_multicast()
                // Unique local (fc00::/7)
                || (segs[0] & 0xfe00) == 0xfc00
                // Link-local (fe80::/10) & deprecated site-local (fec0::/10)
                || (segs[0] & 0xffc0) == 0xfe80
                || (segs[0] & 0xffc0) == 0xfec0
                // Documentation (2001:db8::/32)
                || (segs[0] == 0x2001 && segs[1] == 0x0db8)
        }
    }
}

pub(crate) fn decode_base64url_checked(raw: &str) -> Result<Vec<u8>> {
    decode_base64url(raw)
}

fn decode_base64url(raw: &str) -> Result<Vec<u8>> {
    let trimmed = raw.trim().trim_end_matches('=');
    URL_SAFE_NO_PAD
        .decode(trimmed.as_bytes())
        .or_else(|_| base64::engine::general_purpose::STANDARD_NO_PAD.decode(trimmed.as_bytes()))
        .context("base64url decode")
}

/// Build an RFC 8292 VAPID `Authorization` header value (`vapid t=<jwt>, k=<pub>`).
pub fn build_vapid_auth_header(
    key_pair: &EcdsaKeyPair,
    vapid_public_b64: &str,
    aud: &str,
    now_unix_secs: u64,
) -> Result<String> {
    let header = URL_SAFE_NO_PAD.encode(br#"{"typ":"JWT","alg":"ES256"}"#);
    let claims_json = json!({
        "aud": aud,
        "exp": now_unix_secs + VAPID_TTL_SECS,
        "sub": VAPID_SUBJECT,
    })
    .to_string();
    let claims = URL_SAFE_NO_PAD.encode(claims_json.as_bytes());
    let signing_input = format!("{header}.{claims}");
    let rng = SystemRandom::new();
    let sig = key_pair
        .sign(&rng, signing_input.as_bytes())
        .map_err(|_| anyhow::anyhow!("VAPID ES256 signing failed"))?;
    let sig_b64 = URL_SAFE_NO_PAD.encode(sig.as_ref());
    Ok(format!(
        "vapid t={signing_input}.{sig_b64}, k={vapid_public_b64}"
    ))
}

struct ExactLen(usize);

impl KeyType for ExactLen {
    fn len(&self) -> usize {
        self.0
    }
}

fn hkdf_expand_bytes(prk: &Prk, info: &[u8], len: usize) -> Result<Vec<u8>> {
    let info_slices = [info];
    let okm = prk
        .expand(&info_slices, ExactLen(len))
        .map_err(|_| anyhow::anyhow!("HKDF expand failed"))?;
    let mut out = vec![0u8; len];
    okm.fill(&mut out)
        .map_err(|_| anyhow::anyhow!("HKDF fill failed"))?;
    Ok(out)
}

/// Encrypt `plaintext` using RFC 8291 (`aes128gcm`) with a fresh ephemeral
/// P-256 keypair and random 16-byte salt.
pub fn encrypt_aes128gcm(
    ua_public_bytes: &[u8],
    auth_secret: &[u8],
    plaintext: &[u8],
) -> Result<Vec<u8>> {
    let rng = SystemRandom::new();
    let as_private = EphemeralPrivateKey::generate(&ECDH_P256, &rng)
        .map_err(|_| anyhow::anyhow!("ephemeral P-256 keygen failed"))?;
    let as_public = as_private
        .compute_public_key()
        .map_err(|_| anyhow::anyhow!("compute ephemeral P-256 public key failed"))?;
    let mut salt = [0u8; 16];
    rng.fill(&mut salt)
        .map_err(|_| anyhow::anyhow!("random salt failed"))?;

    let peer_key = UnparsedPublicKey::new(&ECDH_P256, ua_public_bytes);
    let ecdh_secret = agreement::agree_ephemeral(as_private, &peer_key, |shared| {
        Ok::<Vec<u8>, anyhow::Error>(shared.to_vec())
    })
    .map_err(|_| anyhow::anyhow!("ECDH P-256 key agreement failed"))??;

    seal_aes128gcm(
        &ecdh_secret,
        ua_public_bytes,
        as_public.as_ref(),
        auth_secret,
        &salt,
        plaintext,
    )
}

/// Deterministic core of RFC 8291 (`aes128gcm`) given the ECDH shared secret,
/// public keys, auth secret, salt, and plaintext. Exposed for RFC 8291 Appendix
/// A vector verification.
fn seal_aes128gcm(
    ecdh_secret: &[u8],
    ua_public: &[u8],
    as_public: &[u8],
    auth_secret: &[u8],
    salt: &[u8; 16],
    plaintext: &[u8],
) -> Result<Vec<u8>> {
    if ua_public.len() != 65 || as_public.len() != 65 || auth_secret.len() != 16 {
        bail!("invalid RFC 8291 key/auth lengths");
    }
    if plaintext.len() > MAX_PUSH_PLAINTEXT_BYTES {
        bail!(
            "Web Push plaintext ({} bytes) exceeds RFC 8291 single-record limit ({MAX_PUSH_PLAINTEXT_BYTES} bytes)",
            plaintext.len()
        );
    }

    // 1. IKM = HKDF-Expand(HKDF-Extract(auth_secret, ecdh_secret), "WebPush: info\0" || ua_pub || as_pub, 32)
    let prk_key = Salt::new(HKDF_SHA256, auth_secret).extract(ecdh_secret);
    let mut key_info = Vec::with_capacity(14 + 65 + 65);
    key_info.extend_from_slice(b"WebPush: info\0");
    key_info.extend_from_slice(ua_public);
    key_info.extend_from_slice(as_public);
    let ikm = hkdf_expand_bytes(&prk_key, &key_info, 32)?;

    // 2. CEK (16) and NONCE (12) from PRK = HKDF-Extract(salt, IKM)
    let prk = Salt::new(HKDF_SHA256, salt).extract(&ikm);
    let cek = hkdf_expand_bytes(&prk, b"Content-Encoding: aes128gcm\0", 16)?;
    let nonce_bytes = hkdf_expand_bytes(&prk, b"Content-Encoding: nonce\0", 12)?;

    // 3. AES-128-GCM encrypt (plaintext || 0x02) with empty AAD
    let unbound = UnboundKey::new(&AES_128_GCM, &cek)
        .map_err(|_| anyhow::anyhow!("AES-128-GCM key init failed"))?;
    let sealing_key = LessSafeKey::new(unbound);
    let nonce = Nonce::try_assume_unique_for_key(&nonce_bytes)
        .map_err(|_| anyhow::anyhow!("invalid 12-byte GCM nonce"))?;

    let mut in_out = Vec::with_capacity(plaintext.len() + 1 + AES_128_GCM.tag_len());
    in_out.extend_from_slice(plaintext);
    in_out.push(0x02); // RFC 8188 final record delimiter
    sealing_key
        .seal_in_place_append_tag(nonce, Aad::empty(), &mut in_out)
        .map_err(|_| anyhow::anyhow!("AES-128-GCM seal failed"))?;

    // 4. Prepend 86-byte RFC 8188 header: salt(16) || rs(4) || idlen(1=65) || as_public(65)
    let mut body = Vec::with_capacity(86 + in_out.len());
    body.extend_from_slice(salt);
    body.extend_from_slice(&RECORD_SIZE.to_be_bytes());
    body.push(as_public.len() as u8);
    body.extend_from_slice(as_public);
    body.extend_from_slice(&in_out);
    Ok(body)
}

pub(crate) enum PushSendOutcome {
    Delivered,
    Gone,
    Expired,
}

fn resolve_live_ttl_secs(
    ttl_mode: PushDeliveryTtl,
    now_ms: &(dyn Fn() -> i64 + Sync),
) -> Option<u64> {
    match ttl_mode {
        PushDeliveryTtl::FixedSecs(secs) => Some(secs),
        PushDeliveryTtl::UntilUtcMs(exp_ms) => {
            let remaining_ms = exp_ms - now_ms();
            (remaining_ms > 0).then(|| ((remaining_ms + 999) / 1000).clamp(1, 600) as u64)
        }
    }
}

/// Captured chamber identity, generation, and request ID carried through
/// notification delivery so Web Push, webhooks, and deferred SSE emission can
/// revalidate live ringing and reset eligibility right at each final boundary
/// without holding filesystem locks during network I/O (Round 84 P2-8).
#[derive(Clone)]
pub(crate) struct RingNotificationTarget {
    pub(crate) chamber_dir: PathBuf,
    dir_pin: crate::lifecycle::ChamberDirPin,
    expected_generation: String,
    request_id: String,
}

impl RingNotificationTarget {
    pub(crate) fn capture(chamber_dir: &Path, request_id: &str) -> Option<Self> {
        if crate::call_request::has_pending_reset_marker_readonly(chamber_dir) {
            return None;
        }
        let dir_pin = crate::lifecycle::ChamberDirPin::capture(chamber_dir).ok()?;
        let path = dir_pin.canonical_path();
        let expected_generation = crate::lifecycle::chamber_generation_checked(path).ok()?;
        if !crate::call_request::peek_call_request(path, request_id, Local::now().naive_local())
            .is_some_and(|r| r.status == crate::call_request::CallRequestStatus::Ringing)
        {
            return None;
        }
        if crate::call_request::has_pending_reset_marker_readonly(chamber_dir)
            || crate::call_request::has_pending_reset_marker_readonly(path)
            || !dir_pin
                .verify_checked("capturing ring notification target")
                .unwrap_or(false)
            || crate::lifecycle::chamber_generation_checked(path)
                .ok()
                .as_deref()
                != Some(expected_generation.as_str())
        {
            return None;
        }
        Some(Self {
            chamber_dir: chamber_dir.to_path_buf(),
            dir_pin,
            expected_generation,
            request_id: request_id.to_string(),
        })
    }

    pub(crate) fn is_still_ringing(&self) -> bool {
        let path = self.dir_pin.canonical_path();
        if crate::call_request::has_pending_reset_marker_readonly(&self.chamber_dir)
            || crate::call_request::has_pending_reset_marker_readonly(path)
        {
            return false;
        }
        if !self
            .dir_pin
            .verify_checked("revalidating ring notification target")
            .unwrap_or(false)
        {
            return false;
        }
        if crate::lifecycle::chamber_generation_checked(path)
            .ok()
            .as_deref()
            != Some(self.expected_generation.as_str())
        {
            return false;
        }
        crate::call_request::peek_call_request(path, &self.request_id, Local::now().naive_local())
            .is_some_and(|r| r.status == crate::call_request::CallRequestStatus::Ringing)
    }

    /// Revalidate active, unarchived index membership matching this target's
    /// captured `(path, dir_id, generation)` AND live disk ringing/reset state
    /// (Round 85 P2-12, P2-13).
    pub(crate) fn is_eligible_in_app(&self, app: &AppState, chamber_id: &str) -> bool {
        app.is_active_unarchived_chamber(
            chamber_id,
            &self.chamber_dir,
            &self.dir_pin,
            &self.expected_generation,
        ) && self.is_still_ringing()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PushBatchOutcome {
    DeliveredOrAttempted,
    Suppressed,
    NoTargets,
}

#[allow(clippy::too_many_arguments)]
fn send_one_web_push(
    agent: &ureq::Agent,
    key_pair: &EcdsaKeyPair,
    vapid_pub_b64: &str,
    sub: &PushSubscription,
    plaintext: &[u8],
    ttl_mode: PushDeliveryTtl,
    now_ms: &(dyn Fn() -> i64 + Sync),
    still_eligible: Option<&(dyn Fn() -> bool + Sync)>,
) -> Result<PushSendOutcome> {
    send_one_web_push_inner(
        agent,
        key_pair,
        vapid_pub_b64,
        sub,
        plaintext,
        ttl_mode,
        now_ms,
        still_eligible,
        false,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
fn send_one_web_push_inner(
    agent: &ureq::Agent,
    key_pair: &EcdsaKeyPair,
    vapid_pub_b64: &str,
    sub: &PushSubscription,
    plaintext: &[u8],
    ttl_mode: PushDeliveryTtl,
    now_ms: &(dyn Fn() -> i64 + Sync),
    still_eligible: Option<&(dyn Fn() -> bool + Sync)>,
    skip_public_endpoint_check: bool,
    after_prep: Option<&(dyn Fn() + Sync)>,
) -> Result<PushSendOutcome> {
    if still_eligible.is_some_and(|ok| !ok()) || resolve_live_ttl_secs(ttl_mode, now_ms).is_none() {
        return Ok(PushSendOutcome::Expired);
    }
    let aud = if skip_public_endpoint_check {
        "http://127.0.0.1".to_string()
    } else {
        let a = validate_push_endpoint(&sub.endpoint)?;
        verify_endpoint_resolves_public(&sub.endpoint)?;
        a
    };
    let ua_pub = decode_base64url(&sub.p256dh)?;
    let auth = decode_base64url(&sub.auth)?;
    let encrypted = encrypt_aes128gcm(&ua_pub, &auth, plaintext)?;

    let now_unix = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let vapid_header = build_vapid_auth_header(key_pair, vapid_pub_b64, &aud, now_unix)?;

    if let Some(hook) = after_prep {
        hook();
    }
    // Revalidate chamber reset/ringing eligibility AND recompute live remaining
    // TTL immediately BEFORE beginning the HTTP POST (keeping TTL last and
    // holding zero filesystem locks during network I/O) (Round 83 P2-7,
    // Round 84 P2-8).
    if still_eligible.is_some_and(|ok| !ok()) {
        return Ok(PushSendOutcome::Expired);
    }
    let Some(live_ttl_secs) = resolve_live_ttl_secs(ttl_mode, now_ms) else {
        return Ok(PushSendOutcome::Expired);
    };

    let resp = agent
        .post(&sub.endpoint)
        .header("Authorization", &vapid_header)
        .header("Content-Encoding", "aes128gcm")
        .header("Content-Type", "application/octet-stream")
        .header("TTL", &live_ttl_secs.to_string())
        .header("Urgency", "high")
        .send(encrypted.as_slice())
        .context("send web push HTTP request")?;

    let status = resp.status().as_u16();
    if (200..300).contains(&status) {
        Ok(PushSendOutcome::Delivered)
    } else if status == 404 || status == 410 {
        Ok(PushSendOutcome::Gone)
    } else {
        bail!("push service rejected notification with HTTP {status}");
    }
}

/// Optional operator webhook dispatch for Bark, ntfy, Pushover, Feishu, etc.
pub fn send_webhook(url: &str, bearer: Option<&str>, payload: &Value) -> Result<()> {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return Ok(());
    }
    let uri: Uri = trimmed.parse().context("invalid outbound webhook_url")?;
    let scheme = uri.scheme_str().unwrap_or("");
    if !matches!(scheme, "http" | "https") {
        bail!("outbound webhook_url must start with http:// or https://");
    }
    let bearer_token = bearer.map(str::trim).filter(|s| !s.is_empty());
    if bearer_token.is_some() && scheme == "http" {
        let host = uri
            .host()
            .unwrap_or("")
            .trim_start_matches('[')
            .trim_end_matches(']')
            .to_ascii_lowercase();
        let is_loopback =
            host == "localhost" || host.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback());
        if !is_loopback {
            bail!(
                "outbound webhook_url with webhook_bearer must use https:// (plaintext http:// is only allowed for loopback)"
            );
        }
    }
    let agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(WEBHOOK_HTTP_TIMEOUT_SECS)))
        .max_redirects(0)
        .http_status_as_error(false)
        .build()
        .new_agent();
    let mut req = agent
        .post(trimmed)
        .header("Content-Type", "application/json");
    if let Some(tok) = bearer_token {
        req = req.header("Authorization", &format!("Bearer {tok}"));
    }
    let resp = req
        .send(payload.to_string().as_bytes())
        .context("POST outbound call webhook")?;
    let status = resp.status().as_u16();
    if !(200..300).contains(&status) {
        bail!("outbound webhook returned HTTP {status}");
    }
    Ok(())
}

/// Handle for triggering explicit deduplicated ringing-call reconciliation on
/// the background push dispatcher (used at startup AFTER orphan recovery so
/// active rings are pushed exactly once without pre-subscription gaps)
/// (Round 79 P2-14).
#[derive(Clone)]
pub struct PushDispatcherHandle {
    reconcile_tx: tokio::sync::mpsc::UnboundedSender<()>,
}

#[derive(Debug, Clone, Copy)]
enum PushDeliveryTtl {
    FixedSecs(u64),
    UntilUtcMs(i64),
}

#[cfg(test)]
pub(crate) struct PushDispatcherTestHooks {
    pub now_ms: Arc<dyn Fn() -> i64 + Send + Sync>,
    pub post_peek_reached: Option<Arc<tokio::sync::Notify>>,
    pub post_peek_release: Option<Arc<tokio::sync::Notify>>,
    pub worker_done: Option<Arc<tokio::sync::Notify>>,
}

impl PushDispatcherHandle {
    pub fn reconcile_now(&self) {
        let _ = self.reconcile_tx.send(());
    }
}

/// Push deduplication state separating in-flight pending checks from confirmed
/// dispatches, expiring dispatched entries individually by their UTC deadline
/// instead of clearing active requests in bulk (Round 80 P2-12).
#[derive(Default)]
struct PushDispatchDedup {
    /// Request IDs currently queued/in-flight -> whether a newer `CallRing`
    /// arrived while eligibility was being checked (triggers one race-safe
    /// recheck before retiring an unsuccessful pending entry).
    pending: std::collections::HashMap<String, bool>,
    /// Request IDs confirmed eligible and dispatched -> UTC epoch-ms expiry.
    dispatched: std::collections::HashMap<String, i64>,
}

struct PendingDispatchGuard {
    dedup: Arc<Mutex<PushDispatchDedup>>,
    request_id: String,
    armed: bool,
}

impl PendingDispatchGuard {
    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for PendingDispatchGuard {
    fn drop(&mut self) {
        if self.armed {
            let mut st = self.dedup.lock().unwrap_or_else(|e| e.into_inner());
            st.pending.remove(&self.request_id);
        }
    }
}

/// Spawn a single hub-lifetime background task that forwards every
/// `SseEvent::CallRing` to registered Web Push subscriptions and any configured
/// `[outbound_calls].webhook_url`.
///
/// Subscribes to `app.tx` synchronously BEFORE returning so callers can start
/// watchers afterward without missing early rings (Round 79 P2-14). Uses a
/// bounded concurrency semaphore, tracks pending vs confirmed dispatches so a
/// temporary `Claimed` suppression never poisons future retries after claim
/// release, expires dispatched records individually by deadline, verifies the
/// request is still `Ringing` before delivering, computes TTL from remaining
/// lifetime, runs webhooks independently of slow Web Push loops, and reconciles
/// active calls on lag or explicit startup trigger using paired clock samples
/// (Round 79 P2-15, Round 80 P2-12).
pub fn spawn_call_ring_dispatcher(app: Arc<AppState>) -> PushDispatcherHandle {
    spawn_call_ring_dispatcher_inner(
        app,
        Arc::new(|| chrono::Utc::now().timestamp_millis()),
        #[cfg(test)]
        None,
    )
}

#[cfg(test)]
pub(crate) fn spawn_call_ring_dispatcher_with_hooks(
    app: Arc<AppState>,
    hooks: PushDispatcherTestHooks,
) -> PushDispatcherHandle {
    let now_ms = hooks.now_ms.clone();
    spawn_call_ring_dispatcher_inner(app, now_ms, Some(Arc::new(hooks)))
}

fn spawn_call_ring_dispatcher_inner(
    app: Arc<AppState>,
    now_ms_fn: Arc<dyn Fn() -> i64 + Send + Sync>,
    #[cfg(test)] test_hooks: Option<Arc<PushDispatcherTestHooks>>,
) -> PushDispatcherHandle {
    let mut rx = app.tx.subscribe();
    let (reconcile_tx, mut reconcile_rx) = tokio::sync::mpsc::unbounded_channel();
    let sem = Arc::new(tokio::sync::Semaphore::new(MAX_CONCURRENT_PUSH_DISPATCHES));
    let dedup: Arc<Mutex<PushDispatchDedup>> = Arc::new(Mutex::new(PushDispatchDedup::default()));

    tokio::spawn(async move {
        let dispatch_one = |app: Arc<AppState>,
                            sem: Arc<tokio::sync::Semaphore>,
                            dedup: Arc<Mutex<PushDispatchDedup>>,
                            now_ms: Arc<dyn Fn() -> i64 + Send + Sync>,
                            #[cfg(test)] hooks: Option<Arc<PushDispatcherTestHooks>>,
                            chamber_id: String,
                            chamber_name: String,
                            request_id: String,
                            subject: String,
                            brief: String,
                            urgency: String,
                            expires_at: String,
                            expires_at_ms: i64| {
            let now_utc_ms = now_ms();
            if expires_at_ms <= now_utc_ms {
                return;
            }
            {
                let mut st = dedup.lock().unwrap_or_else(|e| e.into_inner());
                st.dispatched.retain(|_, exp_ms| *exp_ms > now_utc_ms);
                if st.dispatched.contains_key(&request_id) {
                    return;
                }
                if let Some(recheck) = st.pending.get_mut(&request_id) {
                    // Another `CallRing` arrived while a worker is checking
                    // eligibility; ask that worker to recheck before retiring.
                    *recheck = true;
                    return;
                }
                st.pending.insert(request_id.clone(), false);
            }
            let payload = json!({
                "type": "call_ring",
                "chamber_id": chamber_id,
                "chamber_name": chamber_name,
                "request_id": request_id,
                "subject": subject,
                "brief": crate::hub::voice::context::truncate_chars(&brief, 240),
                "urgency": urgency,
                "expires_at": expires_at,
                "expires_at_ms": expires_at_ms,
            });
            tokio::spawn(async move {
                #[cfg(test)]
                struct WorkerDoneGuard(Option<Arc<tokio::sync::Notify>>);
                #[cfg(test)]
                impl Drop for WorkerDoneGuard {
                    fn drop(&mut self) {
                        if let Some(ref notify) = self.0 {
                            notify.notify_waiters();
                        }
                    }
                }
                #[cfg(test)]
                let _worker_done_guard =
                    WorkerDoneGuard(hooks.as_ref().and_then(|h| h.worker_done.clone()));

                let mut pending_guard = PendingDispatchGuard {
                    dedup: dedup.clone(),
                    request_id: request_id.clone(),
                    armed: true,
                };
                let Ok(_permit) = sem.acquire_owned().await else {
                    return;
                };
                // Race-safe eligibility & dispatch loop: keep `request_id` in
                // `pending` (NEVER poisoning `dispatched` prematurely!) until
                // actual push/webhook transmission occurs so late claim
                // suppression allows a subsequent restored-ring retry, and
                // honor queued `recheck` flags on every suppression path
                // (Round 85 P2-13, P2-14).
                loop {
                    if let Some(v2) = app.v2() {
                        let cid_check = chamber_id.clone();
                        let rid_check = request_id.clone();
                        let still_ok = if expires_at_ms <= now_ms() {
                            false
                        } else {
                            v2.db
                                .run_blocking(move |db| {
                                    Ok(crate::hub::v2::is_call_still_ringing_v2(
                                        db, &cid_check, &rid_check,
                                    ))
                                })
                                .await
                                .unwrap_or(false)
                        };
                        if still_ok && expires_at_ms > now_ms() {
                            let outbound = app
                                .voice
                                .load_config()
                                .ok()
                                .flatten()
                                .map(|c| c.outbound_calls)
                                .unwrap_or_default();
                            let owner_gen = app.owner_generation();
                            let app_for_push = app.clone();
                            let db_for_push = v2.db.clone();
                            let payload_for_push = payload.clone();
                            let now_for_push = now_ms.clone();
                            let cid_for_push = chamber_id.clone();
                            let rid_for_push = request_id.clone();
                            let push_task = tokio::task::spawn_blocking(move || {
                                let still_eligible = || {
                                    crate::hub::v2::is_call_still_ringing_v2(
                                        &db_for_push,
                                        &cid_for_push,
                                        &rid_for_push,
                                    )
                                };
                                match app_for_push.push.send_to_db_for_owner_detailed(
                                    &db_for_push,
                                    &payload_for_push,
                                    PushDeliveryTtl::UntilUtcMs(expires_at_ms),
                                    owner_gen.as_deref(),
                                    now_for_push.as_ref(),
                                    Some(&still_eligible),
                                ) {
                                    Ok((_, _, outcome)) => outcome,
                                    Err(err) => {
                                        eprintln!(
                                            "[push] failed sending v2 call_ring web push: {err:#}"
                                        );
                                        PushBatchOutcome::DeliveredOrAttempted
                                    }
                                }
                            });
                            let webhook_task = outbound.webhook_url.map(|url| {
                                let bearer = outbound.webhook_bearer;
                                let payload_for_hook = payload.clone();
                                let now_for_hook = now_ms.clone();
                                let db_for_hook = v2.db.clone();
                                let cid_for_hook = chamber_id.clone();
                                let rid_for_hook = request_id.clone();
                                tokio::task::spawn_blocking(move || {
                                    if !crate::hub::v2::is_call_still_ringing_v2(
                                        &db_for_hook,
                                        &cid_for_hook,
                                        &rid_for_hook,
                                    ) || expires_at_ms <= now_for_hook()
                                    {
                                        return PushBatchOutcome::Suppressed;
                                    }
                                    if let Err(err) =
                                        send_webhook(&url, bearer.as_deref(), &payload_for_hook)
                                    {
                                        eprintln!(
                                            "[push] failed sending call_ring webhook: {err:#}"
                                        );
                                    }
                                    PushBatchOutcome::DeliveredOrAttempted
                                })
                            });
                            let push_outcome =
                                push_task.await.unwrap_or(PushBatchOutcome::Suppressed);
                            let hook_outcome = match webhook_task {
                                Some(hook) => hook.await.unwrap_or(PushBatchOutcome::Suppressed),
                                None => PushBatchOutcome::NoTargets,
                            };
                            let transmitted = push_outcome
                                == PushBatchOutcome::DeliveredOrAttempted
                                || hook_outcome == PushBatchOutcome::DeliveredOrAttempted;
                            let any_suppressed = push_outcome == PushBatchOutcome::Suppressed
                                || hook_outcome == PushBatchOutcome::Suppressed;
                            if transmitted {
                                let mut st = dedup.lock().unwrap_or_else(|e| e.into_inner());
                                st.pending.remove(&request_id);
                                pending_guard.disarm();
                                st.dispatched.insert(request_id.clone(), expires_at_ms);
                                return;
                            }
                            if !any_suppressed {
                                let mut st = dedup.lock().unwrap_or_else(|e| e.into_inner());
                                st.pending.remove(&request_id);
                                pending_guard.disarm();
                                return;
                            }
                        }
                    } else {
                        let check_utc_ms = now_ms();
                        let candidate = if expires_at_ms <= check_utc_ms {
                            None
                        } else if let Some((path, entry)) = app.resolve(&chamber_id) {
                            if entry.archived {
                                None
                            } else {
                                let req_id_for_check = request_id.clone();
                                let expected_dir_id = entry.dir_id();
                                let expected_gen = entry.generation.clone();
                                tokio::task::spawn_blocking(move || {
                                    let captured =
                                        RingNotificationTarget::capture(&path, &req_id_for_check)?;
                                    if captured.dir_pin.dir_id() != expected_dir_id
                                        || expected_gen.as_deref()
                                            != Some(captured.expected_generation.as_str())
                                    {
                                        return None;
                                    }
                                    Some(captured)
                                })
                                .await
                                .ok()
                                .flatten()
                            }
                        } else {
                            None
                        };
                        if let Some(captured) = candidate {
                            #[cfg(test)]
                            if let Some(ref h) = hooks {
                                if let Some(ref notify) = h.post_peek_reached {
                                    notify.notify_one();
                                }
                                if let Some(ref gate) = h.post_peek_release {
                                    gate.notified().await;
                                }
                            }
                            let still_ok = if expires_at_ms <= now_ms() {
                                false
                            } else {
                                let check_target = captured.clone();
                                let app_check = app.clone();
                                let cid_check = chamber_id.clone();
                                tokio::task::spawn_blocking(move || {
                                    check_target.is_eligible_in_app(&app_check, &cid_check)
                                })
                                .await
                                .unwrap_or(false)
                            };
                            if still_ok && expires_at_ms > now_ms() {
                                let outbound = app
                                    .voice
                                    .load_config()
                                    .ok()
                                    .flatten()
                                    .map(|c| c.outbound_calls)
                                    .unwrap_or_default();
                                let owner_gen = app.owner_generation();

                                let app_for_push = app.clone();
                                let payload_for_push = payload.clone();
                                let now_for_push = now_ms.clone();
                                let target_for_push = captured.clone();
                                let chamber_id_for_push = chamber_id.clone();
                                let push_task = tokio::task::spawn_blocking(move || {
                                    let still_eligible = || {
                                        target_for_push
                                            .is_eligible_in_app(&app_for_push, &chamber_id_for_push)
                                    };
                                    if !still_eligible() || expires_at_ms <= now_for_push() {
                                        return PushBatchOutcome::Suppressed;
                                    }
                                    #[cfg(test)]
                                    let allow_http = app_for_push.push.allow_http_for_test;
                                    #[cfg(not(test))]
                                    let allow_http = false;
                                    let sender = |agent: &ureq::Agent,
                                                  kp: &EcdsaKeyPair,
                                                  pub_b64: &str,
                                                  sub: &PushSubscription,
                                                  body: &[u8],
                                                  ttl_mode: PushDeliveryTtl,
                                                  clock: &(dyn Fn() -> i64 + Sync),
                                                  eligible: Option<&(dyn Fn() -> bool + Sync)>|
                                     -> Result<PushSendOutcome> {
                                        send_one_web_push_inner(
                                            agent, kp, pub_b64, sub, body, ttl_mode, clock,
                                            eligible, allow_http, None,
                                        )
                                    };
                                    match app_for_push.push.send_to_all_for_owner_inner_detailed(
                                        &payload_for_push,
                                        PushDeliveryTtl::UntilUtcMs(expires_at_ms),
                                        owner_gen.as_deref(),
                                        now_for_push.as_ref(),
                                        Some(&still_eligible),
                                        &sender,
                                    ) {
                                        Ok((_, _, outcome)) => outcome,
                                        Err(err) => {
                                            eprintln!(
                                                "[push] failed sending call_ring web push: {err:#}"
                                            );
                                            PushBatchOutcome::DeliveredOrAttempted
                                        }
                                    }
                                });

                                let webhook_task = outbound.webhook_url.map(|url| {
                                    let bearer = outbound.webhook_bearer;
                                    let payload_for_hook = payload.clone();
                                    let now_for_hook = now_ms.clone();
                                    let target_for_hook = captured;
                                    let app_for_hook = app.clone();
                                    let chamber_id_for_hook = chamber_id.clone();
                                    tokio::task::spawn_blocking(move || {
                                        if !target_for_hook
                                            .is_eligible_in_app(&app_for_hook, &chamber_id_for_hook)
                                            || expires_at_ms <= now_for_hook()
                                        {
                                            return PushBatchOutcome::Suppressed;
                                        }
                                        if let Err(err) =
                                            send_webhook(&url, bearer.as_deref(), &payload_for_hook)
                                        {
                                            eprintln!(
                                                "[push] failed sending call_ring webhook: {err:#}"
                                            );
                                        }
                                        PushBatchOutcome::DeliveredOrAttempted
                                    })
                                });

                                let push_outcome =
                                    push_task.await.unwrap_or(PushBatchOutcome::Suppressed);
                                let hook_outcome = match webhook_task {
                                    Some(hook) => {
                                        hook.await.unwrap_or(PushBatchOutcome::Suppressed)
                                    }
                                    None => PushBatchOutcome::NoTargets,
                                };
                                let transmitted = push_outcome
                                    == PushBatchOutcome::DeliveredOrAttempted
                                    || hook_outcome == PushBatchOutcome::DeliveredOrAttempted;
                                let any_suppressed = push_outcome == PushBatchOutcome::Suppressed
                                    || hook_outcome == PushBatchOutcome::Suppressed;

                                if transmitted {
                                    let mut st = dedup.lock().unwrap_or_else(|e| e.into_inner());
                                    st.pending.remove(&request_id);
                                    pending_guard.disarm();
                                    st.dispatched.insert(request_id.clone(), expires_at_ms);
                                    return;
                                }
                                if !any_suppressed {
                                    let mut st = dedup.lock().unwrap_or_else(|e| e.into_inner());
                                    st.pending.remove(&request_id);
                                    pending_guard.disarm();
                                    return;
                                }
                            }
                        }
                    }
                    let should_recheck = {
                        let mut st = dedup.lock().unwrap_or_else(|e| e.into_inner());
                        if let Some(flag) = st.pending.get_mut(&request_id) {
                            if *flag {
                                *flag = false;
                                true
                            } else {
                                st.pending.remove(&request_id);
                                pending_guard.disarm();
                                false
                            }
                        } else {
                            pending_guard.disarm();
                            false
                        }
                    };
                    if !should_recheck {
                        return;
                    }
                }
            });
        };

        let reconcile_snapshot =
            |app: Arc<AppState>,
             sem: Arc<tokio::sync::Semaphore>,
             dedup: Arc<Mutex<PushDispatchDedup>>,
             now_ms: Arc<dyn Fn() -> i64 + Send + Sync>,
             #[cfg(test)] hooks: Option<Arc<PushDispatcherTestHooks>>| async move {
                let collected = if let Some(v2) = app.v2() {
                    v2.db
                        .run_blocking(|db| {
                            let clock = crate::call_request::ClockPair::now();
                            let rows = db.list_ringing_calls_readonly(clock.local)?;
                            let mut out = Vec::with_capacity(rows.len());
                            for (cid, cname, rec) in rows {
                                let expires_at_ms =
                                    crate::hub::v2::call_expires_at_utc_ms(&rec.expires_at, clock);
                                let v1_req = crate::hub::v2::call_request_record_to_v1(&rec);
                                out.push((cid, cname, v1_req, expires_at_ms));
                            }
                            Ok(out)
                        })
                        .await
                        .unwrap_or_default()
                } else {
                    let entries: Vec<_> = {
                        let idx = app.chambers.read().unwrap_or_else(|e| e.into_inner());
                        idx.values()
                            .filter(|e| !e.archived)
                            .map(|e| (e.id.clone(), e.name.clone(), e.path.clone()))
                            .collect()
                    };
                    tokio::task::spawn_blocking(move || {
                        let mut out = Vec::new();
                        for (chamber_id, chamber_name, path) in entries {
                            let (ringing, clock) =
                                crate::call_request::list_ringing_readonly_with_utc(&path);
                            for req in ringing {
                                let expires_at_ms = req.expires_at_utc_ms_pair(clock);
                                out.push((
                                    chamber_id.clone(),
                                    chamber_name.clone(),
                                    req,
                                    expires_at_ms,
                                ));
                            }
                        }
                        out
                    })
                    .await
                    .unwrap_or_default()
                };
                let emit_utc_ms = now_ms();
                for (chamber_id, chamber_name, req, expires_at_ms) in collected {
                    if expires_at_ms <= emit_utc_ms {
                        continue;
                    }
                    dispatch_one(
                        app.clone(),
                        sem.clone(),
                        dedup.clone(),
                        now_ms.clone(),
                        #[cfg(test)]
                        hooks.clone(),
                        chamber_id,
                        chamber_name,
                        req.id,
                        req.subject,
                        req.brief,
                        req.urgency.as_str().to_string(),
                        req.expires_at,
                        expires_at_ms,
                    );
                }
            };

        loop {
            tokio::select! {
                Some(()) = reconcile_rx.recv() => {
                    reconcile_snapshot(
                        app.clone(),
                        sem.clone(),
                        dedup.clone(),
                        now_ms_fn.clone(),
                        #[cfg(test)]
                        test_hooks.clone(),
                    ).await;
                }
                recv = rx.recv() => match recv {
                    Ok(SseEvent::CallRing {
                        chamber_id,
                        chamber_name,
                        request_id,
                        subject,
                        brief,
                        urgency,
                        expires_at,
                        expires_at_ms,
                        ..
                    }) => {
                        dispatch_one(
                            app.clone(),
                            sem.clone(),
                            dedup.clone(),
                            now_ms_fn.clone(),
                            #[cfg(test)]
                            test_hooks.clone(),
                            chamber_id,
                            chamber_name,
                            request_id,
                            subject,
                            brief,
                            urgency,
                            expires_at,
                            expires_at_ms,
                        );
                    }
                    Ok(SseEvent::IndexChanged) => {
                        reconcile_snapshot(
                            app.clone(),
                            sem.clone(),
                            dedup.clone(),
                            now_ms_fn.clone(),
                            #[cfg(test)]
                            test_hooks.clone(),
                        )
                        .await;
                    }
                    Ok(_) => {}
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                        reconcile_snapshot(
                            app.clone(),
                            sem.clone(),
                            dedup.clone(),
                            now_ms_fn.clone(),
                            #[cfg(test)]
                            test_hooks.clone(),
                        ).await;
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                }
            }
        }
    });

    PushDispatcherHandle { reconcile_tx }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Decrypt an RFC 8291 `aes128gcm` message using the recipient private key
    /// to verify end-to-end cryptographic compatibility.
    fn decrypt_aes128gcm_for_test(
        ua_private: EphemeralPrivateKey,
        ua_public: &[u8],
        auth_secret: &[u8],
        body: &[u8],
    ) -> Vec<u8> {
        assert!(body.len() > 86);
        let salt = &body[0..16];
        let rs = u32::from_be_bytes(body[16..20].try_into().unwrap());
        assert_eq!(rs, RECORD_SIZE);
        assert_eq!(body[20], 65);
        let as_public = &body[21..86];
        let mut ciphertext = body[86..].to_vec();

        let peer = UnparsedPublicKey::new(&ECDH_P256, as_public);
        let ecdh_secret = agreement::agree_ephemeral(ua_private, &peer, |s| s.to_vec()).unwrap();

        let prk_key = Salt::new(HKDF_SHA256, auth_secret).extract(&ecdh_secret);
        let mut key_info = Vec::with_capacity(14 + 65 + 65);
        key_info.extend_from_slice(b"WebPush: info\0");
        key_info.extend_from_slice(ua_public);
        key_info.extend_from_slice(as_public);
        let ikm = hkdf_expand_bytes(&prk_key, &key_info, 32).unwrap();

        let prk = Salt::new(HKDF_SHA256, salt).extract(&ikm);
        let cek = hkdf_expand_bytes(&prk, b"Content-Encoding: aes128gcm\0", 16).unwrap();
        let nonce_bytes = hkdf_expand_bytes(&prk, b"Content-Encoding: nonce\0", 12).unwrap();

        let key = LessSafeKey::new(UnboundKey::new(&AES_128_GCM, &cek).unwrap());
        let nonce = Nonce::try_assume_unique_for_key(&nonce_bytes).unwrap();
        let plain = key
            .open_in_place(nonce, Aad::empty(), &mut ciphertext)
            .unwrap();
        assert_eq!(*plain.last().unwrap(), 0x02);
        plain[..plain.len() - 1].to_vec()
    }

    #[test]
    fn rfc8291_appendix_a_exact_vector() {
        // Official RFC 8291 Appendix A intermediate values (base64url).
        let ua_public = URL_SAFE_NO_PAD
            .decode("BCVxsr7N_eNgVRqvHtD0zTZsEc6-VV-JvLexhqUzORcxaOzi6-AYWXvTBHm4bjyPjs7Vd8pZGH6SRpkNtoIAiw4")
            .unwrap();
        let as_public = URL_SAFE_NO_PAD
            .decode("BP4z9KsN6nGRTbVYI_c7VJSPQTBtkgcy27mlmlMoZIIgDll6e3vCYLocInmYWAmS6TlzAC8wEqKK6PBru3jl7A8")
            .unwrap();
        let auth_secret = URL_SAFE_NO_PAD.decode("BTBZMqHH6r4Tts7J_aSIgg").unwrap();
        let salt: [u8; 16] = URL_SAFE_NO_PAD
            .decode("DGv6ra1nlYgDCS1FRnbzlw")
            .unwrap()
            .try_into()
            .unwrap();
        let ecdh_secret = URL_SAFE_NO_PAD
            .decode("kyrL1jIIOHEzg3sM2ZWRHDRB62YACZhhSlknJ672kSs")
            .unwrap();
        let plaintext = b"When I grow up, I want to be a watermelon";

        let prk_key = Salt::new(HKDF_SHA256, &auth_secret).extract(&ecdh_secret);
        let mut key_info = Vec::with_capacity(14 + 65 + 65);
        key_info.extend_from_slice(b"WebPush: info\0");
        key_info.extend_from_slice(&ua_public);
        key_info.extend_from_slice(&as_public);
        let ikm = hkdf_expand_bytes(&prk_key, &key_info, 32).unwrap();
        assert_eq!(
            URL_SAFE_NO_PAD.encode(&ikm),
            "S4lYMb_L0FxCeq0WhDx813KgSYqU26kOyzWUdsXYyrg"
        );

        let prk = Salt::new(HKDF_SHA256, &salt).extract(&ikm);
        let cek = hkdf_expand_bytes(&prk, b"Content-Encoding: aes128gcm\0", 16).unwrap();
        let nonce_bytes = hkdf_expand_bytes(&prk, b"Content-Encoding: nonce\0", 12).unwrap();
        assert_eq!(URL_SAFE_NO_PAD.encode(&cek), "oIhVW04MRdy2XN9CiKLxTg");
        assert_eq!(URL_SAFE_NO_PAD.encode(&nonce_bytes), "4h_95klXJ5E_qnoN");

        let body = seal_aes128gcm(
            &ecdh_secret,
            &ua_public,
            &as_public,
            &auth_secret,
            &salt,
            plaintext,
        )
        .unwrap();
        assert_eq!(&body[..16], &salt);
        assert_eq!(u32::from_be_bytes(body[16..20].try_into().unwrap()), 4096);
        assert_eq!(body[20], 65);
        assert_eq!(&body[21..86], as_public.as_slice());

        // Open ciphertext directly with the RFC-published CEK & NONCE.
        let mut ct = body[86..].to_vec();
        let key = LessSafeKey::new(UnboundKey::new(&AES_128_GCM, &cek).unwrap());
        let nonce = Nonce::try_assume_unique_for_key(&nonce_bytes).unwrap();
        let opened = key.open_in_place(nonce, Aad::empty(), &mut ct).unwrap();
        assert_eq!(&opened[..opened.len() - 1], plaintext);
        assert_eq!(*opened.last().unwrap(), 0x02);
    }

    #[test]
    fn aes128gcm_roundtrip_and_vapid_jwt_verify() {
        let rng = SystemRandom::new();
        let ua_priv = EphemeralPrivateKey::generate(&ECDH_P256, &rng).unwrap();
        let ua_pub = ua_priv.compute_public_key().unwrap();
        let mut auth = [0u8; 16];
        rng.fill(&mut auth).unwrap();

        let msg = br#"{"type":"call_ring","subject":"Test"}"#;
        let encrypted = encrypt_aes128gcm(ua_pub.as_ref(), &auth, msg).unwrap();
        let decrypted = decrypt_aes128gcm_for_test(ua_priv, ua_pub.as_ref(), &auth, &encrypted);
        assert_eq!(decrypted, msg);

        // Verify VAPID JWT signature verifies against the exported public key.
        let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &rng).unwrap();
        let kp = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, pkcs8.as_ref(), &rng)
            .unwrap();
        let pub_b64 = URL_SAFE_NO_PAD.encode(kp.public_key().as_ref());
        let header =
            build_vapid_auth_header(&kp, &pub_b64, "https://web.push.apple.com", 1_700_000_000)
                .unwrap();
        assert!(header.starts_with("vapid t="));
        let token = header
            .strip_prefix("vapid t=")
            .unwrap()
            .split(", k=")
            .next()
            .unwrap();
        let parts: Vec<&str> = token.split('.').collect();
        assert_eq!(parts.len(), 3);
        let signing_input = format!("{}.{}", parts[0], parts[1]);
        let sig_bytes = URL_SAFE_NO_PAD.decode(parts[2]).unwrap();
        assert_eq!(sig_bytes.len(), 64);
        let verifier = ring::signature::UnparsedPublicKey::new(
            &ring::signature::ECDSA_P256_SHA256_FIXED,
            kp.public_key().as_ref(),
        );
        assert!(verifier
            .verify(signing_input.as_bytes(), &sig_bytes)
            .is_ok());
    }

    #[test]
    fn push_store_persists_vapid_and_dedupes_subscriptions() {
        let dir = tempfile::tempdir().unwrap();
        let hub = PushHub::with_store_path(dir.path().join("push.json"));
        let (k1, c1) = hub.vapid_public_info().unwrap();
        assert_eq!(c1, 0);
        let (k2, _) = hub.vapid_public_info().unwrap();
        assert_eq!(k1, k2, "VAPID keypair must remain stable across loads");

        let rng = SystemRandom::new();
        let ua = EphemeralPrivateKey::generate(&ECDH_P256, &rng).unwrap();
        let pub_b64 = URL_SAFE_NO_PAD.encode(ua.compute_public_key().unwrap().as_ref());
        let auth_b64 = URL_SAFE_NO_PAD.encode([7u8; 16]);

        assert!(hub
            .subscribe("http://insecure.example/push", &pub_b64, &auth_b64, None)
            .is_err());
        assert!(hub
            .subscribe("https://127.0.0.1/push", &pub_b64, &auth_b64, None)
            .is_err());

        assert_eq!(
            hub.subscribe(
                "https://web.push.apple.com/QTest1",
                &pub_b64,
                &auth_b64,
                Some("iPhone".into()),
            )
            .unwrap(),
            1
        );
        // Upsert same endpoint keeps count at 1.
        assert_eq!(
            hub.subscribe(
                "https://web.push.apple.com/QTest1",
                &pub_b64,
                &auth_b64,
                Some("iPhone 16".into()),
            )
            .unwrap(),
            1
        );
        assert_eq!(
            hub.unsubscribe("https://web.push.apple.com/QTest1")
                .unwrap(),
            0
        );
    }

    #[test]
    fn hardening_checks_ssrf_owner_gen_revision_prune_budget_and_vapid_mismatch() {
        // 1. SSRF: IPv4-mapped IPv6, CGNAT, and mixed-case aud canonicalization.
        assert!(validate_push_endpoint("https://[::ffff:127.0.0.1]/push").is_err());
        assert!(validate_push_endpoint("https://100.64.0.1/push").is_err());
        assert_eq!(
            validate_push_endpoint("https://Web.Push.Apple.COM:8443/abc").unwrap(),
            "https://web.push.apple.com:8443"
        );

        // 2. Plaintext HTTP webhook with bearer token rejected for remote hosts.
        assert!(send_webhook(
            "http://hooks.example.com/ring",
            Some("secret-bearer"),
            &json!({"type": "test"}),
        )
        .is_err());

        // 3. RFC 8291 single-record 3993-byte plaintext budget enforced.
        let huge = json!({
            "type": "call_ring",
            "chamber_id": "cham",
            "chamber_name": "Alpha",
            "request_id": "req-1",
            "subject": "S".repeat(500),
            "brief": "B".repeat(5000),
            "urgency": "urgent",
            "expires_at": "2026-06-01T10:01:30",
            "expires_at_ms": 1_800_000_000_000_i64,
        });
        let bounded = encode_bounded_push_payload(&huge).unwrap();
        assert!(bounded.len() <= MAX_PUSH_PLAINTEXT_BYTES);

        // 4. Owner credential rotation invalidates old subscriptions & revision
        //    check protects refreshed endpoints from stale 404/410 pruning.
        let dir = tempfile::tempdir().unwrap();
        let store_path = dir.path().join("push.json");
        let hub = PushHub::with_store_path(store_path.clone());
        let rng = SystemRandom::new();
        let ua = EphemeralPrivateKey::generate(&ECDH_P256, &rng).unwrap();
        let pub_b64 = URL_SAFE_NO_PAD.encode(ua.compute_public_key().unwrap().as_ref());
        let auth_b64 = URL_SAFE_NO_PAD.encode([3u8; 16]);
        let ep = "https://fcm.googleapis.com/fcm/send/token-1";

        hub.subscribe_for_owner(ep, &pub_b64, &auth_b64, None, Some("gen-1".into()))
            .unwrap();
        assert_eq!(hub.vapid_public_info_for_owner(Some("gen-1")).unwrap().1, 1);
        assert_eq!(hub.vapid_public_info_for_owner(Some("gen-2")).unwrap().1, 0);

        // Refresh bumps revision (from 1 -> 2); stale rev-1 prune must NOT delete it.
        hub.subscribe_for_owner(ep, &pub_b64, &auth_b64, None, Some("gen-1".into()))
            .unwrap();
        assert!(!hub.unsubscribe_if_revision(ep, 1).unwrap());
        assert_eq!(hub.vapid_public_info_for_owner(Some("gen-1")).unwrap().1, 1);
        assert!(hub.unsubscribe_if_revision(ep, 2).unwrap());
        assert_eq!(hub.vapid_public_info_for_owner(Some("gen-1")).unwrap().1, 0);

        // 5. Corrupted/mismatched stored VAPID public key vs PKCS#8 is rejected.
        let mut parsed: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&store_path).unwrap()).unwrap();
        parsed["vapid_public_key_b64"] = json!("AAAA_wrong_public_key");
        std::fs::write(&store_path, serde_json::to_string(&parsed).unwrap()).unwrap();
        assert!(hub.vapid_public_info().is_err());
    }
}
