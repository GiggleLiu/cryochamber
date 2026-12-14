//! Self-hosted background push delivery for Agent-Initiated Calls.
//!
//! Implements two zero-cloud-vendor delivery mechanisms:
//! 1. **Web Push (RFC 8291 `aes128gcm` + RFC 8292 VAPID ES256)** using `ring`
//!    (already in the dependency tree) — works out of the box on Android Chrome,
//!    iOS 16.4+ Safari Home Screen PWAs, and desktop browsers with an
//!    auto-generated P-256 VAPID keypair stored at `cryohub-push.json` (0600).
//! 2. **Optional Webhook** (`[outbound_calls].webhook_url` in
//!    `cryohub-voice.toml`) for Bark, ntfy, Pushover, Feishu, or custom hooks.

use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PushSubscription {
    pub endpoint: String,
    pub p256dh: String,
    pub auth: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PushStoreFile {
    vapid_pkcs8_b64: String,
    vapid_public_key_b64: String,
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
}

impl Default for PushHub {
    fn default() -> Self {
        Self::new()
    }
}

impl PushHub {
    pub fn new() -> Self {
        Self { store_path: None }
    }

    pub fn with_store_path(path: PathBuf) -> Self {
        Self {
            store_path: Some(path),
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
            // Sanity-verify keypair parses cleanly.
            let pkcs8 = URL_SAFE_NO_PAD
                .decode(parsed.vapid_pkcs8_b64.as_bytes())
                .context("decode vapid pkcs8")?;
            let rng = SystemRandom::new();
            let _ = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &pkcs8, &rng)
                .map_err(|_| anyhow::anyhow!("corrupt VAPID private key in {}", path.display()))?;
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
            subscriptions: Vec::new(),
        };
        save_store_unlocked(path, &store)?;
        Ok(store)
    }

    /// Return `(vapid_public_key_b64url, subscription_count)`, creating and
    /// persisting a fresh VAPID keypair on first call.
    pub fn vapid_public_info(&self) -> Result<(String, usize)> {
        let path = self.path();
        let _lock = FileLock::lock_exclusive(&Self::lock_path(&path)).context("lock push store")?;
        let store = Self::load_or_init_unlocked(&path)?;
        Ok((store.vapid_public_key_b64, store.subscriptions.len()))
    }

    /// Validate and upsert an owner Web Push subscription.
    pub fn subscribe(
        &self,
        endpoint: &str,
        p256dh: &str,
        auth: &str,
        label: Option<String>,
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
        let sub = PushSubscription {
            endpoint: endpoint.to_string(),
            p256dh: URL_SAFE_NO_PAD.encode(&ua_pub),
            auth: URL_SAFE_NO_PAD.encode(&auth_bytes),
            label: clean_label,
            created_at: Local::now().format("%Y-%m-%dT%H:%M:%S").to_string(),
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

    fn snapshot_for_delivery(&self) -> Result<Option<DeliverySnapshot>> {
        let path = self.path();
        if !path.exists() {
            return Ok(None);
        }
        let _lock = FileLock::lock_exclusive(&Self::lock_path(&path)).context("lock push store")?;
        let store = Self::load_or_init_unlocked(&path)?;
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

    /// Deliver a JSON push payload to all subscribed owner browsers/PWAs.
    /// Returns `(delivered_count, pruned_count)`.
    pub fn send_to_all(&self, payload: &Value, ttl_secs: u64) -> Result<(usize, usize)> {
        let Some(DeliverySnapshot {
            pkcs8,
            vapid_pub_b64,
            subs,
        }) = self.snapshot_for_delivery()?
        else {
            return Ok((0, 0));
        };
        let rng = SystemRandom::new();
        let key_pair = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &pkcs8, &rng)
            .map_err(|_| anyhow::anyhow!("invalid VAPID private key"))?;
        let payload_bytes = serde_json::to_vec(payload)?;
        let agent = ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(PUSH_HTTP_TIMEOUT_SECS)))
            .http_status_as_error(false)
            .build()
            .new_agent();

        let mut delivered = 0usize;
        let mut stale_endpoints = Vec::new();
        for sub in &subs {
            match send_one_web_push(
                &agent,
                &key_pair,
                &vapid_pub_b64,
                sub,
                &payload_bytes,
                ttl_secs,
            ) {
                Ok(PushSendOutcome::Delivered) => delivered += 1,
                Ok(PushSendOutcome::Gone) => stale_endpoints.push(sub.endpoint.clone()),
                Err(err) => {
                    eprintln!("[push] web push delivery failed: {err:#}");
                }
            }
        }
        let pruned = stale_endpoints.len();
        for gone in stale_endpoints {
            let _ = self.unsubscribe(&gone);
        }
        Ok((delivered, pruned))
    }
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
    let bare_host = host.trim_start_matches('[').trim_end_matches(']');
    if let Ok(ip) = bare_host.parse::<IpAddr>() {
        if is_non_public_ip(ip) {
            bail!("push endpoint cannot target private or loopback IP");
        }
    }
    let aud = match uri.port_u16() {
        Some(port) if port != 443 => format!("https://{host}:{port}"),
        _ => format!("https://{host}"),
    };
    Ok(aud)
}

fn is_non_public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            v4.is_loopback()
                || v4.is_private()
                || v4.is_link_local()
                || v4.is_unspecified()
                || v4.is_broadcast()
                || v4.is_multicast()
        }
        IpAddr::V6(v6) => {
            v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_multicast()
                || (v6.segments()[0] & 0xfe00) == 0xfc00
                || (v6.segments()[0] & 0xffc0) == 0xfe80
        }
    }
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

enum PushSendOutcome {
    Delivered,
    Gone,
}

fn send_one_web_push(
    agent: &ureq::Agent,
    key_pair: &EcdsaKeyPair,
    vapid_pub_b64: &str,
    sub: &PushSubscription,
    plaintext: &[u8],
    ttl_secs: u64,
) -> Result<PushSendOutcome> {
    let aud = validate_push_endpoint(&sub.endpoint)?;
    let ua_pub = decode_base64url(&sub.p256dh)?;
    let auth = decode_base64url(&sub.auth)?;
    let encrypted = encrypt_aes128gcm(&ua_pub, &auth, plaintext)?;

    let now_unix = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let vapid_header = build_vapid_auth_header(key_pair, vapid_pub_b64, &aud, now_unix)?;

    let resp = agent
        .post(&sub.endpoint)
        .header("Authorization", &vapid_header)
        .header("Content-Encoding", "aes128gcm")
        .header("Content-Type", "application/octet-stream")
        .header("TTL", &ttl_secs.to_string())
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
    if !matches!(uri.scheme_str(), Some("http" | "https")) {
        bail!("outbound webhook_url must start with http:// or https://");
    }
    let agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(WEBHOOK_HTTP_TIMEOUT_SECS)))
        .http_status_as_error(false)
        .build()
        .new_agent();
    let mut req = agent
        .post(trimmed)
        .header("Content-Type", "application/json");
    if let Some(tok) = bearer.map(str::trim).filter(|s| !s.is_empty()) {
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

/// Spawn a single hub-lifetime background task that forwards every
/// `SseEvent::CallRing` to registered Web Push subscriptions and any configured
/// `[outbound_calls].webhook_url`.
pub fn spawn_call_ring_dispatcher(app: Arc<AppState>) {
    let mut rx = app.tx.subscribe();
    tokio::spawn(async move {
        loop {
            match rx.recv().await {
                Ok(SseEvent::CallRing {
                    chamber_id,
                    chamber_name,
                    request_id,
                    subject,
                    brief,
                    urgency,
                    expires_at,
                    ..
                }) => {
                    let app_clone = app.clone();
                    let payload = json!({
                        "type": "call_ring",
                        "chamber_id": chamber_id,
                        "chamber_name": chamber_name,
                        "request_id": request_id,
                        "subject": subject,
                        "brief": crate::hub::voice::context::truncate_chars(&brief, 240),
                        "urgency": urgency,
                        "expires_at": expires_at,
                    });
                    tokio::task::spawn_blocking(move || {
                        let outbound = app_clone
                            .voice
                            .load_config()
                            .ok()
                            .flatten()
                            .map(|c| c.outbound_calls)
                            .unwrap_or_default();
                        let ttl = outbound.ring_timeout_secs.clamp(30, 600);
                        if let Err(err) = app_clone.push.send_to_all(&payload, ttl) {
                            eprintln!("[push] failed sending call_ring web push: {err:#}");
                        }
                        if let Some(ref url) = outbound.webhook_url {
                            if let Err(err) =
                                send_webhook(url, outbound.webhook_bearer.as_deref(), &payload)
                            {
                                eprintln!("[push] failed sending call_ring webhook: {err:#}");
                            }
                        }
                    });
                }
                Ok(_) => {}
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
            }
        }
    });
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
}
