//! Side-effect boundary (`SetupEnv`) and production implementation
//! (`RealSetupEnv`) for `cryohub setup`.

use std::any::Any;
use std::io::{BufRead, Write};
use std::path::PathBuf;
use std::process::Command;
use std::time::Duration;

use anyhow::{bail, Context, Result};

use crate::hub::config::HubConfig;
use crate::hub::voice::config::VoiceConfig;
use crate::process::{mutation_cancel, run_command_with_timeout};

use super::probe::{
    verify_hub_ready_http_with_check, verify_remote_origin_http,
    verify_remote_origin_http_detailed, RemoteOriginProbe,
};
use super::tailscale::{
    parse_tailscale_identity_checked, parse_tailscale_serve_inspection_for_bind,
    sanitize_terminal_text, TailscaleIdentity, TailscaleIdentityLookup, TailscaleServeInspection,
    TailscaleServeState,
};
#[cfg(unix)]
use super::tty::read_hidden_line_on_fd;

pub(crate) type BoundedConfigRead = crate::persistence::BoundedFileRead;

/// Captured configuration file state pairing exact on-disk bytes with its
/// FD-verified Unix `(dev, ino)` identity and optional Unix permission bits
/// (`mode & 0o777`; `None` on non-Unix, mock envs, or non-mode-pinned files)
/// so publication, announcement, and rollback verify identity, contents, and
/// mode atomically (Round 28 P2-7, Round 63 P3-3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigFileState {
    pub bytes: Vec<u8>,
    pub file_id: Option<(u64, u64)>,
    pub file_mode: Option<u32>,
}

/// Bounded, non-blocking, non-symlink regular-file reader for setup & rollback
/// configuration files. Returns `Ok(None)` when absent, `Err` for symlinks,
/// FIFOs/special files, directories, or files exceeding
/// [`crate::persistence::MAX_CONFIG_FILE_BYTES`].
pub(crate) fn read_regular_config_file_bounded(
    path: &std::path::Path,
    kind: &str,
) -> Result<Option<BoundedConfigRead>> {
    crate::persistence::read_regular_file_bounded(
        path,
        kind,
        crate::persistence::MAX_CONFIG_FILE_BYTES,
    )
}

/// Classify a completed `tailscale status --json` invocation conservatively.
///
/// ONLY a positively parsed JSON `BackendState` in
/// `["Stopped", "NeedsLogin", "NeedsMachineAuth"]` produces `Unavailable`.
/// `NoState`, transport failures (including `"failed to connect to local
/// tailscaled"`), unexpected exit codes, or non-JSON diagnostics return
/// `Uncertain` so rollback never restores open mode when daemon state is
/// ambiguous.
pub(crate) fn classify_tailscale_status_output(
    success: bool,
    exit_code: Option<i32>,
    stdout: &[u8],
    stderr: &[u8],
) -> TailscaleIdentityLookup {
    if !success {
        if let Ok(stdout_text) = std::str::from_utf8(stdout) {
            if matches!(
                parse_tailscale_identity_checked(stdout_text),
                TailscaleIdentityLookup::Unavailable
            ) {
                return TailscaleIdentityLookup::Unavailable;
            }
        }
        let stderr_text = sanitize_terminal_text(String::from_utf8_lossy(stderr).trim());
        return TailscaleIdentityLookup::Uncertain(format!(
            "`tailscale status --json` exited {:?}: {}",
            exit_code, stderr_text
        ));
    }
    let text = match String::from_utf8(stdout.to_vec()) {
        Ok(s) => s,
        Err(e) => {
            return TailscaleIdentityLookup::Uncertain(format!(
                "`tailscale status --json` returned non-UTF-8 output: {e}"
            ));
        }
    };
    parse_tailscale_identity_checked(&text)
}

/// Verifiable cross-process setup transaction guard that retains directory
/// pinning across blocking service/Tailscale inspections so setup fails closed
/// instead of writing into a retargeted configuration directory (Round 57 P2-3).
pub trait SetupTransactionGuard {
    fn verify_dirs_unchanged(&self) -> Result<()> {
        Ok(())
    }
}

impl SetupTransactionGuard for () {}

std::thread_local! {
    static ACTIVE_SETUP_PINNED_CFG_DIR: std::cell::RefCell<Option<PathBuf>> =
        const { std::cell::RefCell::new(None) };
}

struct RealSetupLockGuard {
    lock: crate::hub::config::HubTransactionLock,
    prev_pinned_dir: Option<PathBuf>,
}

impl RealSetupLockGuard {
    fn new(lock: crate::hub::config::HubTransactionLock) -> Self {
        let pinned_dir = lock.pinned_config_dir().to_path_buf();
        let prev_pinned_dir =
            ACTIVE_SETUP_PINNED_CFG_DIR.with(|cell| cell.borrow_mut().replace(pinned_dir));
        Self {
            lock,
            prev_pinned_dir,
        }
    }
}

impl SetupTransactionGuard for RealSetupLockGuard {
    fn verify_dirs_unchanged(&self) -> Result<()> {
        self.lock.verify_config_dir_unchanged()
    }
}

impl Drop for RealSetupLockGuard {
    fn drop(&mut self) {
        let prev = self.prev_pinned_dir.take();
        ACTIVE_SETUP_PINNED_CFG_DIR.with(|cell| {
            *cell.borrow_mut() = prev;
        });
    }
}

/// Side-effect boundary for [`super::run_setup`] so unit tests can exercise
/// every interactive, security, voice, rollback, locking, and remote-access
/// branch deterministically.
pub trait SetupEnv {
    fn acquire_setup_lock(&self) -> Result<Box<dyn SetupTransactionGuard>>;
    /// Read the exact raw bytes of `cryohub.toml` (`Ok(None)` when absent) so
    /// rollback compares exact bytes and restores comments/formatting verbatim.
    fn read_config_bytes(&self) -> Result<Option<Vec<u8>>>;
    /// Read exact bytes plus FD-verified `(dev, ino)` identity of
    /// `cryohub.toml` (`Ok(None)` when absent) (Round 28 P2-7).
    fn read_config_state(&self) -> Result<Option<ConfigFileState>> {
        Ok(self.read_config_bytes()?.map(|bytes| ConfigFileState {
            bytes,
            file_id: None,
            file_mode: None,
        }))
    }
    /// Write raw `cryohub.toml` bytes atomically during rollback.
    fn write_config_bytes(&self, bytes: &[u8]) -> Result<()>;
    /// Checked atomic replacement of `cryohub.toml` verifying that the current
    /// destination matches `expected` (`None` => must be absent; `Some` => must
    /// match exact `(dev, ino)` and bytes) before publishing (Round 28 P2-7).
    fn write_config_bytes_checked(
        &self,
        bytes: &[u8],
        expected: Option<&ConfigFileState>,
    ) -> Result<ConfigFileState> {
        let cur = self.read_config_bytes()?;
        let exp_bytes = expected.map(|s| s.bytes.as_slice());
        if cur.as_deref() != exp_bytes {
            return Err(anyhow::Error::new(
                crate::persistence::FileIdentityMismatchError(format!(
                    "cryohub.toml {} changed concurrently before checked write",
                    self.config_path().display()
                )),
            ));
        }
        self.write_config_bytes(bytes)?;
        Ok(ConfigFileState {
            bytes: bytes.to_vec(),
            file_id: None,
            file_mode: None,
        })
    }
    fn load_config(&self) -> Result<HubConfig>;
    /// Atomically persist `cryohub.toml` and return the exact serialized bytes
    /// written so rollback never races a subsequent read.
    fn save_config(&self, config: &HubConfig) -> Result<Vec<u8>>;
    /// Checked atomic save of `cryohub.toml` verifying destination identity and
    /// exact bytes against `expected` before publishing, returning the newly
    /// published bytes and staging-FD `(dev, ino)` identity (Round 28 P2-7).
    fn save_config_checked(
        &self,
        config: &HubConfig,
        expected: Option<&ConfigFileState>,
    ) -> Result<ConfigFileState> {
        let cur = self.read_config_bytes()?;
        let exp_bytes = expected.map(|s| s.bytes.as_slice());
        if cur.as_deref() != exp_bytes {
            return Err(anyhow::Error::new(
                crate::persistence::FileIdentityMismatchError(format!(
                    "cryohub.toml {} changed concurrently before checked save",
                    self.config_path().display()
                )),
            ));
        }
        let bytes = self.save_config(config)?;
        Ok(ConfigFileState {
            bytes,
            file_id: None,
            file_mode: None,
        })
    }
    fn remove_config(&self) -> Result<()>;
    /// Checked removal of a transaction-created `cryohub.toml` verifying exact
    /// `(dev, ino)` and bytes before deletion (Round 28 P2-7).
    fn remove_config_checked(&self, expected: &ConfigFileState) -> Result<bool> {
        match self.read_config_bytes()? {
            None => Ok(false),
            Some(cur) if cur == expected.bytes => {
                self.remove_config()?;
                Ok(true)
            }
            Some(_) => Err(anyhow::Error::new(
                crate::persistence::FileIdentityMismatchError(format!(
                    "cryohub.toml {} changed concurrently before checked removal",
                    self.config_path().display()
                )),
            )),
        }
    }
    fn config_path(&self) -> PathBuf;
    fn voice_config_path(&self) -> PathBuf;
    fn voice_config_exists(&self) -> bool;
    /// Read exact raw bytes plus FD-verified `(dev, ino)` identity of
    /// `cryohub-voice.toml` (`Ok(None)` when absent) so the final success
    /// barrier never announces a voice configuration that was deleted or
    /// replaced during readiness (Round 62 P3-3).
    fn read_voice_config_state(&self) -> Result<Option<ConfigFileState>>;
    fn load_voice_config(&self) -> Result<Option<VoiceConfig>>;
    /// Atomically create a brand-new `cryohub-voice.toml` ONLY if absent
    /// (returns `Ok(Some(exact_bytes))` if created, or `Ok(None)` if another
    /// process created it concurrently).
    fn create_voice_config_exclusive(&self, config: &VoiceConfig) -> Result<Option<Vec<u8>>>;
    /// Atomically create a brand-new `cryohub-voice.toml` ONLY if absent,
    /// retaining its creation `(dev, ino)` identity alongside exact bytes for
    /// checked rollback removal (Round 28 P2-7).
    fn create_voice_config_exclusive_state(
        &self,
        config: &VoiceConfig,
    ) -> Result<Option<ConfigFileState>> {
        Ok(self
            .create_voice_config_exclusive(config)?
            .map(|bytes| ConfigFileState {
                bytes,
                file_id: None,
                file_mode: None,
            }))
    }
    /// Remove `cryohub-voice.toml` during rollback ONLY if its exact bytes on
    /// disk still match `expected_bytes` (leaving any concurrent external edits
    /// including comments, formatting, or unknown keys untouched).
    fn remove_voice_config_if_unchanged(&self, expected_bytes: &[u8]) -> Result<bool>;
    /// Checked removal of a transaction-created `cryohub-voice.toml` verifying
    /// BOTH retained creation `(dev, ino)` identity AND exact bytes via
    /// isolated move-aside before deletion (Round 28 P2-7).
    fn remove_voice_config_checked(&self, expected: &ConfigFileState) -> Result<bool> {
        self.remove_voice_config_if_unchanged(&expected.bytes)
    }
    /// Checked removal of a leftover staging file from a failed post-publish
    /// cleanup (e.g., `.cryohub-voice.toml.cryo-tmp.*`), verifying exact
    /// `(dev, ino)` identity and bytes before deletion (Round 37 P2-1).
    fn remove_staging_file_checked(
        &self,
        path: &std::path::Path,
        kind: &str,
        expected: &ConfigFileState,
    ) -> Result<bool> {
        crate::persistence::remove_regular_file_checked_with_mode(
            path,
            kind,
            crate::persistence::MAX_CONFIG_FILE_BYTES,
            expected.file_id,
            &expected.bytes,
            expected.file_mode,
        )
    }
    fn read_secret_line(
        &self,
        prompt: &str,
        input: &mut dyn BufRead,
        output: &mut dyn Write,
        stdin_tty: bool,
    ) -> Result<Option<String>>;
    fn ensure_chamber_root(&self, dir: &std::path::Path) -> Result<()>;
    /// Create `dir` (and missing parents) while returning an ownership guard
    /// that rolls back ONLY empty directories actually created by this setup
    /// transaction (Round 54 P2-5).
    fn ensure_chamber_root_tracked(
        &self,
        dir: &std::path::Path,
    ) -> Result<Option<crate::hub::config::OwnedDirGuard>> {
        self.ensure_chamber_root(dir)?;
        Ok(None)
    }
    fn ensure_owner_token(&self) -> Result<String>;
    /// Receipt-bearing owner-token initialization returning the token AND an
    /// optional [`crate::hub::auth::TokenMutationReceipt`] whenever this setup
    /// transaction created or mutated `cryohub-tokens.json`, enabling checked
    /// bounded rollback on clean setup failure/cancellation (Round 54 P2-5).
    fn ensure_owner_token_with_receipt(
        &self,
    ) -> Result<(String, Option<crate::hub::auth::TokenMutationReceipt>)> {
        self.ensure_owner_token().map(|t| (t, None))
    }
    /// Bounded checked rollback of a token mutation recorded by
    /// [`Self::ensure_owner_token_with_receipt`] (Round 54 P2-5).
    fn rollback_owner_token(&self, receipt: &crate::hub::auth::TokenMutationReceipt) -> Result<()> {
        crate::hub::auth::rollback_token_mutation(receipt)
    }
    fn validate_agent(&self, cmd: &str) -> Result<()>;
    fn validate_profile_agent(&self, cmd: &str) -> Result<()> {
        self.validate_agent(cmd)
    }
    fn normalize_agent_command(&self, raw: &str) -> Result<String>;
    fn load_worker_agents_config(&self) -> Result<Option<crate::hub::agents::WorkerAgentsConfig>> {
        Ok(None)
    }
    /// Capture the exact existing OS service definition and runtime state
    /// (`Ok(None)` if no service is installed) so rollback can restore the
    /// original binary, environment, permissions, enablement, and active state.
    fn snapshot_service(&self) -> Result<Option<crate::service::ServiceSnapshot>>;
    fn install_or_restart_service(
        &self,
        config: &HubConfig,
        expected_snapshot: Option<&crate::service::ServiceSnapshot>,
        expected_receipt: Option<&crate::service::ServiceInstallReceipt>,
    ) -> Result<(PathBuf, crate::service::ServiceInstallReceipt)>;
    /// Transactional service installation/restart with a pre-mutation and
    /// pre-activation preflight callback (e.g., cancellation, pinned config
    /// dir, and `cryohub.toml` drift verification) (Round 62 P2-3).
    fn install_or_restart_service_with_preflight(
        &self,
        config: &HubConfig,
        expected_snapshot: Option<&crate::service::ServiceSnapshot>,
        expected_receipt: Option<&crate::service::ServiceInstallReceipt>,
        before_activation: Option<&dyn Fn() -> Result<()>>,
    ) -> Result<(PathBuf, crate::service::ServiceInstallReceipt)> {
        if let Some(preflight) = before_activation {
            preflight()
                .map_err(|e| anyhow::Error::new(crate::service::ServiceInstallCleanError(e)))?;
        }
        self.install_or_restart_service(config, expected_snapshot, expected_receipt)
    }
    /// Restore a previously captured service snapshot (or uninstall if `None`).
    /// When `force_public` is true, keep bearer authentication (`--public`)
    /// enforced on the restored service. When `force_public` is false,
    /// `expected_open_config` carries the exact expected `cryohub.toml` bytes
    /// to revalidate at the actual service-activation boundary.
    fn restore_service(
        &self,
        snapshot: Option<&crate::service::ServiceSnapshot>,
        created_receipt: Option<&crate::service::ServiceInstallReceipt>,
        force_public: bool,
        expected_open_config: Option<&crate::service::OpenRestoreConfigExpectation<'_>>,
    ) -> Result<crate::service::ServiceRestoreOutcome>;
    /// Install process cancellation handling for the mutation phase so
    /// signals terminate running helper process groups and trigger rollback.
    fn install_mutation_cancel_guard(&self) -> Result<Box<dyn Any>>;
    /// Returns true if a cancellation signal was received during mutations.
    fn is_cancelled(&self) -> bool;
    /// Confirm the managed OS service is running and return its live PID.
    fn verify_service_active(&self) -> Result<u32>;
    /// Non-blocking local liveness confirmation for `expected_pid` immediately
    /// after the final blocking Tailscale CLI inspection so local service
    /// termination or PID drift is caught without introducing any new blocking
    /// subprocess window after remote Tailscale verification (Round 74 P2-7).
    fn verify_service_pid_nonblocking(&self, _expected_pid: u32) -> Result<()> {
        Ok(())
    }
    /// Non-blocking local confirmation that `cryohub-tokens.json` still
    /// contains `expected_token` as its active owner token immediately before
    /// printing login links or QR codes so an owner-token rotation during final
    /// Tailscale inspections never emits obsolete credentials (Round 75 P2-7).
    fn verify_owner_token_nonblocking(&self, _expected_token: &str) -> Result<()> {
        Ok(())
    }
    /// Verify Cryohub readiness against the exact managed PID (when given) and
    /// return the exact verified concrete HTTP base URL.
    fn verify_hub_ready(
        &self,
        connect_host: &str,
        port: u16,
        owner_token: &str,
        expected_host_header: Option<&str>,
        expected_pid: Option<u32>,
    ) -> Result<String>;
    /// Verify an explicit remote HTTPS origin reaches THIS exact Cryohub
    /// process via the credential-free HMAC challenge before emitting owner
    /// links or QR codes.
    fn verify_remote_origin(
        &self,
        url: &str,
        owner_token: &str,
        expected_pid: Option<u32>,
    ) -> Result<()>;
    /// Detailed remote HTTPS origin probe distinguishing cryptographic
    /// forwarding proof (`/` PID+HMAC) from complete credential eligibility.
    fn probe_remote_origin(
        &self,
        url: &str,
        owner_token: &str,
        expected_pid: Option<u32>,
    ) -> RemoteOriginProbe {
        match self.verify_remote_origin(url, owner_token, expected_pid) {
            Ok(()) => RemoteOriginProbe {
                forwarding_observed: true,
                verification: Ok(()),
            },
            Err(e) => RemoteOriginProbe {
                forwarding_observed: false,
                verification: Err(e.to_string()),
            },
        }
    }
    fn tailscale_identity(&self) -> Option<TailscaleIdentity>;
    fn tailscale_identity_checked(&self) -> TailscaleIdentityLookup {
        match self.tailscale_identity() {
            Some(id) => TailscaleIdentityLookup::Available(id),
            None => TailscaleIdentityLookup::Unavailable,
        }
    }
    fn tailscale_serve_state(
        &self,
        dns_name: &str,
        hub_host: &str,
        port: u16,
    ) -> TailscaleServeState;
    fn tailscale_serve_inspection(
        &self,
        dns_name: &str,
        hub_host: &str,
        port: u16,
    ) -> TailscaleServeInspection {
        TailscaleServeInspection::from_state(self.tailscale_serve_state(dns_name, hub_host, port))
    }
    fn enable_tailscale_serve(&self, port: u16, interactive: bool) -> Result<()>;
}

/// Production [`SetupEnv`] backed by the real filesystem, cross-process setup
/// lock, OS service manager, direct loopback HMAC challenge-response probe,
/// and timeout-bounded `tailscale` CLI calls.
pub struct RealSetupEnv {
    pub service_label: &'static str,
}

impl RealSetupEnv {
    fn active_config_path(&self) -> PathBuf {
        ACTIVE_SETUP_PINNED_CFG_DIR.with(|cell| {
            if let Some(ref dir) = *cell.borrow() {
                dir.join("cryohub.toml")
            } else {
                crate::hub::paths::hub_config_path()
            }
        })
    }

    fn active_voice_config_path(&self) -> PathBuf {
        ACTIVE_SETUP_PINNED_CFG_DIR.with(|cell| {
            if let Some(ref dir) = *cell.borrow() {
                dir.join("cryohub-voice.toml")
            } else {
                crate::hub::paths::hub_voice_config_path()
            }
        })
    }

    fn active_agents_config_path(&self) -> PathBuf {
        ACTIVE_SETUP_PINNED_CFG_DIR.with(|cell| {
            if let Some(ref dir) = *cell.borrow() {
                dir.join("cryohub-agents.toml")
            } else {
                crate::hub::paths::hub_agents_config_path()
            }
        })
    }

    fn active_tokens_path(&self) -> PathBuf {
        ACTIVE_SETUP_PINNED_CFG_DIR.with(|cell| {
            if let Some(ref dir) = *cell.borrow() {
                dir.join("cryohub-tokens.json")
            } else {
                crate::hub::tokens::default_tokens_path()
            }
        })
    }
}

impl SetupEnv for RealSetupEnv {
    fn acquire_setup_lock(&self) -> Result<Box<dyn SetupTransactionGuard>> {
        let lock = crate::hub::config::try_acquire_hub_lock()?;
        Ok(Box::new(RealSetupLockGuard::new(lock)))
    }

    fn read_config_bytes(&self) -> Result<Option<Vec<u8>>> {
        let path = self.active_config_path();
        Ok(read_regular_config_file_bounded(&path, "cryohub.toml")?.map(|(bytes, _)| bytes))
    }

    fn read_config_state(&self) -> Result<Option<ConfigFileState>> {
        let path = self.active_config_path();
        Ok(
            read_regular_config_file_bounded(&path, "cryohub.toml")?.map(|(bytes, file_id)| {
                ConfigFileState {
                    bytes,
                    file_id,
                    file_mode: None,
                }
            }),
        )
    }

    fn write_config_bytes(&self, bytes: &[u8]) -> Result<()> {
        let path = self.active_config_path();
        if bytes.len() as u64 > crate::persistence::MAX_CONFIG_FILE_BYTES {
            bail!(
                "refusing to write {}: size ({} bytes) exceeds maximum allowed ({} bytes)",
                path.display(),
                bytes.len(),
                crate::persistence::MAX_CONFIG_FILE_BYTES
            );
        }
        crate::persistence::write_durable(&path, bytes)
            .with_context(|| format!("writing {}", path.display()))
    }

    fn write_config_bytes_checked(
        &self,
        bytes: &[u8],
        expected: Option<&ConfigFileState>,
    ) -> Result<ConfigFileState> {
        let path = self.active_config_path();
        let expected_state = match expected {
            None => crate::persistence::ExpectedFileState::MustBeAbsent,
            Some(st) => crate::persistence::ExpectedFileState::MustMatch {
                id: st.file_id,
                bytes: &st.bytes,
            },
        };
        let file_id = crate::persistence::write_file_checked_no_follow(
            &path,
            "cryohub.toml",
            bytes,
            crate::persistence::MAX_CONFIG_FILE_BYTES,
            None,
            expected_state,
        )?;
        Ok(ConfigFileState {
            bytes: bytes.to_vec(),
            file_id,
            file_mode: None,
        })
    }

    fn load_config(&self) -> Result<HubConfig> {
        crate::hub::config::load_config_at(&self.active_config_path())
    }

    fn save_config(&self, config: &HubConfig) -> Result<Vec<u8>> {
        crate::hub::paths::validate_xdg_env()?;
        let path = self.active_config_path();
        let bytes = toml::to_string_pretty(config)?.into_bytes();
        if bytes.len() as u64 > crate::persistence::MAX_CONFIG_FILE_BYTES {
            bail!(
                "serialized {} exceeds {}-byte safety limit ({} bytes); previous file preserved",
                path.display(),
                crate::persistence::MAX_CONFIG_FILE_BYTES,
                bytes.len()
            );
        }
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        crate::persistence::write_atomic(&path, &bytes)?;
        Ok(bytes)
    }

    fn save_config_checked(
        &self,
        config: &HubConfig,
        expected: Option<&ConfigFileState>,
    ) -> Result<ConfigFileState> {
        let path = self.active_config_path();
        let bytes = toml::to_string_pretty(config)
            .with_context(|| format!("serializing {}", path.display()))?
            .into_bytes();
        let expected_state = match expected {
            None => crate::persistence::ExpectedFileState::MustBeAbsent,
            Some(st) => crate::persistence::ExpectedFileState::MustMatch {
                id: st.file_id,
                bytes: &st.bytes,
            },
        };
        let file_id = crate::persistence::write_file_checked_no_follow(
            &path,
            "cryohub.toml",
            &bytes,
            crate::persistence::MAX_CONFIG_FILE_BYTES,
            None,
            expected_state,
        )?;
        Ok(ConfigFileState {
            bytes,
            file_id,
            file_mode: None,
        })
    }

    fn remove_config(&self) -> Result<()> {
        let path = self.active_config_path();
        match std::fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e).with_context(|| format!("removing {}", path.display())),
        }
    }

    fn remove_config_checked(&self, expected: &ConfigFileState) -> Result<bool> {
        let path = self.active_config_path();
        crate::persistence::remove_regular_file_checked(
            &path,
            "cryohub.toml",
            crate::persistence::MAX_CONFIG_FILE_BYTES,
            expected.file_id,
            &expected.bytes,
        )
    }

    fn config_path(&self) -> PathBuf {
        self.active_config_path()
    }

    fn voice_config_path(&self) -> PathBuf {
        self.active_voice_config_path()
    }

    fn voice_config_exists(&self) -> bool {
        std::fs::symlink_metadata(self.active_voice_config_path()).is_ok()
    }

    fn read_voice_config_state(&self) -> Result<Option<ConfigFileState>> {
        let path = self.active_voice_config_path();
        Ok(
            crate::persistence::read_regular_file_bounded_with_id_and_mode(
                &path,
                "cryohub-voice.toml",
                crate::persistence::MAX_CONFIG_FILE_BYTES,
            )?
            .map(|(bytes, file_id, file_mode)| ConfigFileState {
                bytes,
                file_id,
                file_mode,
            }),
        )
    }

    fn load_voice_config(&self) -> Result<Option<VoiceConfig>> {
        crate::hub::voice::config::load_voice_config_at(&self.active_voice_config_path())
    }

    fn create_voice_config_exclusive(&self, config: &VoiceConfig) -> Result<Option<Vec<u8>>> {
        crate::hub::voice::config::create_voice_config_exclusive_at(
            &self.active_voice_config_path(),
            config,
        )
    }

    fn create_voice_config_exclusive_state(
        &self,
        config: &VoiceConfig,
    ) -> Result<Option<ConfigFileState>> {
        #[cfg(unix)]
        let created_mode = Some(0o600);
        #[cfg(not(unix))]
        let created_mode = None;
        Ok(
            crate::hub::voice::config::create_voice_config_exclusive_at_with_id(
                &self.active_voice_config_path(),
                config,
            )?
            .map(|(bytes, file_id)| ConfigFileState {
                bytes,
                file_id,
                file_mode: created_mode,
            }),
        )
    }

    fn remove_voice_config_if_unchanged(&self, expected_bytes: &[u8]) -> Result<bool> {
        let path = self.active_voice_config_path();
        let Some((current, expected_id)) =
            read_regular_config_file_bounded(&path, "cryohub-voice.toml")?
        else {
            return Ok(true);
        };
        if current != expected_bytes {
            return Ok(false);
        }
        match crate::persistence::remove_regular_file_checked(
            &path,
            "cryohub-voice.toml",
            crate::persistence::MAX_CONFIG_FILE_BYTES,
            expected_id,
            expected_bytes,
        ) {
            Ok(_) => Ok(true),
            Err(e) if crate::persistence::is_file_identity_mismatch(&e) => {
                if e.to_string().contains("preserved displaced object") {
                    Err(e)
                } else {
                    Ok(false)
                }
            }
            Err(e) => Err(e),
        }
    }

    fn remove_voice_config_checked(&self, expected: &ConfigFileState) -> Result<bool> {
        let path = self.active_voice_config_path();
        match crate::persistence::remove_regular_file_checked_with_mode(
            &path,
            "cryohub-voice.toml",
            crate::persistence::MAX_CONFIG_FILE_BYTES,
            expected.file_id,
            &expected.bytes,
            expected.file_mode,
        ) {
            Ok(_) => Ok(true),
            Err(e) => Err(e),
        }
    }

    fn read_secret_line(
        &self,
        prompt: &str,
        input: &mut dyn BufRead,
        output: &mut dyn Write,
        stdin_tty: bool,
    ) -> Result<Option<String>> {
        if !stdin_tty {
            bail!(
                "Refusing to prompt for voice API key without an interactive terminal; edit {} manually.",
                self.voice_config_path().display()
            );
        }
        #[cfg(unix)]
        {
            read_hidden_line_on_fd(libc::STDIN_FILENO, prompt, input, output)
        }
        #[cfg(not(unix))]
        {
            let _ = (prompt, input, output);
            bail!(
                "Hidden secret input is not supported on this platform; edit {} manually.",
                self.voice_config_path().display()
            )
        }
    }

    fn ensure_chamber_root(&self, dir: &std::path::Path) -> Result<()> {
        let _ = crate::hub::config::create_owned_dirs(dir)
            .with_context(|| format!("creating chamber root {}", dir.display()))?;
        Ok(())
    }

    fn ensure_chamber_root_tracked(
        &self,
        dir: &std::path::Path,
    ) -> Result<Option<crate::hub::config::OwnedDirGuard>> {
        crate::hub::config::create_owned_dirs(dir)
            .with_context(|| format!("creating chamber root {}", dir.display()))
            .map(Some)
    }

    fn ensure_owner_token(&self) -> Result<String> {
        self.ensure_owner_token_with_receipt().map(|(t, _)| t)
    }

    fn ensure_owner_token_with_receipt(
        &self,
    ) -> Result<(String, Option<crate::hub::auth::TokenMutationReceipt>)> {
        let path = self.active_tokens_path();
        crate::hub::auth::AuthCtx::mutate_at_returning_receipt_cancellable(
            &path,
            Duration::from_secs(10),
            || self.is_cancelled(),
            |store| store.ensure_owner(),
        )
        .map_err(|e| match e {
            crate::hub::auth::MutateError::Rejected(err) => err,
            crate::hub::auth::MutateError::Persist(err) => {
                let ctx = crate::hub::auth::persist_error_context(&err);
                err.context(ctx)
            }
        })
    }

    fn validate_agent(&self, cmd: &str) -> Result<()> {
        crate::hub::lifecycle::validate_agent_command(cmd)
    }

    fn validate_profile_agent(&self, cmd: &str) -> Result<()> {
        let extra = crate::hub::lifecycle::cryo_bin_dir();
        let path_env = std::env::var_os("PATH");
        let exec = crate::lifecycle::resolve_agent_executable_in_path(
            cmd,
            extra.as_deref(),
            path_env.as_deref(),
        )?;
        if exec.cwd_dependent {
            bail!(
                "worker agent profile command '{cmd}' resolves via a relative PATH or working directory; use an absolute path in cryohub-agents.toml"
            );
        }
        Ok(())
    }

    fn normalize_agent_command(&self, raw: &str) -> Result<String> {
        crate::hub::lifecycle::normalize_host_default_agent_command(raw)
    }

    fn load_worker_agents_config(&self) -> Result<Option<crate::hub::agents::WorkerAgentsConfig>> {
        crate::hub::agents::load_worker_agents_config_at(&self.active_agents_config_path())
    }

    fn snapshot_service(&self) -> Result<Option<crate::service::ServiceSnapshot>> {
        let service_dir = crate::hub::paths::hub_service_dir();
        crate::service::snapshot(self.service_label, &service_dir)
    }

    fn install_or_restart_service(
        &self,
        config: &HubConfig,
        expected_snapshot: Option<&crate::service::ServiceSnapshot>,
        expected_receipt: Option<&crate::service::ServiceInstallReceipt>,
    ) -> Result<(PathBuf, crate::service::ServiceInstallReceipt)> {
        self.install_or_restart_service_with_preflight(
            config,
            expected_snapshot,
            expected_receipt,
            None,
        )
    }

    fn install_or_restart_service_with_preflight(
        &self,
        config: &HubConfig,
        expected_snapshot: Option<&crate::service::ServiceSnapshot>,
        expected_receipt: Option<&crate::service::ServiceInstallReceipt>,
        before_activation: Option<&dyn Fn() -> Result<()>>,
    ) -> Result<(PathBuf, crate::service::ServiceInstallReceipt)> {
        if let Some(preflight) = before_activation {
            preflight()
                .map_err(|e| anyhow::Error::new(crate::service::ServiceInstallCleanError(e)))?;
        }
        let exe = std::env::current_exe()
            .context("Failed to resolve cryohub executable path")
            .map_err(|e| anyhow::Error::new(crate::service::ServiceInstallCleanError(e)))?;
        let service_dir = crate::hub::paths::hub_service_dir();
        std::fs::create_dir_all(&service_dir)
            .map_err(|e| anyhow::Error::new(crate::service::ServiceInstallCleanError(e.into())))?;
        let args: &[&str] = if config.public {
            &["daemon", "--public"]
        } else {
            &["daemon"]
        };
        let log_path = crate::hub::paths::hub_log_path();
        if let Some(parent) = log_path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| {
                anyhow::Error::new(crate::service::ServiceInstallCleanError(e.into()))
            })?;
        }
        let receipt = crate::service::install_transactional_with_preflight(
            self.service_label,
            &service_dir,
            &exe,
            args,
            &log_path,
            true,
            expected_snapshot,
            expected_receipt,
            before_activation,
        )?;
        Ok((
            crate::service::stdio_log_path(self.service_label, &service_dir, &log_path),
            receipt,
        ))
    }

    fn restore_service(
        &self,
        snapshot: Option<&crate::service::ServiceSnapshot>,
        created_receipt: Option<&crate::service::ServiceInstallReceipt>,
        force_public: bool,
        expected_open_config: Option<&crate::service::OpenRestoreConfigExpectation<'_>>,
    ) -> Result<crate::service::ServiceRestoreOutcome> {
        let service_dir = crate::hub::paths::hub_service_dir();
        crate::service::restore_snapshot_with_receipt(
            self.service_label,
            &service_dir,
            snapshot,
            created_receipt,
            force_public,
            expected_open_config,
        )
    }

    fn install_mutation_cancel_guard(&self) -> Result<Box<dyn Any>> {
        Ok(Box::new(mutation_cancel::MutationCancelGuard::enter()?))
    }

    fn is_cancelled(&self) -> bool {
        mutation_cancel::is_cancelled()
    }

    fn verify_service_active(&self) -> Result<u32> {
        let service_dir = crate::hub::paths::hub_service_dir();
        for attempt in 0..12 {
            if mutation_cancel::is_forward_cancelled() {
                bail!(
                    "Setup interrupted by {}; rolling back changes.",
                    mutation_cancel::signal_name()
                );
            }
            if let Some(pid) = crate::service::active_pid_checked(self.service_label, &service_dir)?
            {
                return Ok(pid);
            }
            if attempt < 11 {
                std::thread::sleep(Duration::from_millis(250));
            }
        }
        bail!(
            "Managed Cryohub OS service is not active after installation/restart. \
             Another process (such as a foreground `cryohub start --foreground`) may already own the port; \
             check `cryohub status` and the service log."
        )
    }

    fn verify_service_pid_nonblocking(&self, expected_pid: u32) -> Result<()> {
        #[cfg(unix)]
        {
            if expected_pid == 0 || expected_pid > i32::MAX as u32 {
                bail!(
                    "Managed Cryohub OS service changed PID during final Tailscale Serve inspection \
                     (invalid PID {expected_pid}); aborting."
                );
            }
            let rc = unsafe { libc::kill(expected_pid as i32, 0) };
            let alive = if rc == 0 {
                true
            } else {
                std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
            };
            if !alive {
                bail!(
                    "Managed Cryohub OS service changed PID during final Tailscale Serve inspection \
                     (expected {expected_pid}, process is no longer running); aborting."
                );
            }
            #[cfg(target_os = "linux")]
            if let Ok(stat) = std::fs::read_to_string(format!("/proc/{expected_pid}/stat")) {
                if let Some(after_comm) = stat.rsplit_once(')').map(|(_, rest)| rest.trim_start()) {
                    if after_comm.starts_with('Z') {
                        bail!(
                            "Managed Cryohub OS service changed PID during final Tailscale Serve inspection \
                             (expected {expected_pid}, process became zombie); aborting."
                        );
                    }
                }
            }
        }
        #[cfg(not(unix))]
        let _ = expected_pid;
        Ok(())
    }

    fn verify_owner_token_nonblocking(&self, expected_token: &str) -> Result<()> {
        let path = self.active_tokens_path();
        let Some((bytes, _)) = crate::persistence::read_regular_file_bounded(
            &path,
            "cryohub-tokens.json",
            1024 * 1024,
        )?
        else {
            bail!(
                "Owner token file {} was removed before setup completed; \
                 refusing to print obsolete credentials.",
                path.display()
            );
        };
        let token_file: crate::hub::tokens::TokenFile = serde_json::from_slice(&bytes)
            .with_context(|| {
                format!(
                    "Owner token file {} became unreadable before setup completed; \
                     refusing to print obsolete credentials.",
                    path.display()
                )
            })?;
        if token_file.owner.as_deref() != Some(expected_token) {
            bail!(
                "Owner token in {} changed externally before setup completed; \
                 aborting without printing obsolete credentials.",
                path.display()
            );
        }
        Ok(())
    }

    fn verify_hub_ready(
        &self,
        connect_host: &str,
        port: u16,
        owner_token: &str,
        expected_host_header: Option<&str>,
        expected_pid: Option<u32>,
    ) -> Result<String> {
        let service_dir = crate::hub::paths::hub_service_dir();
        let service_label = self.service_label;
        match verify_hub_ready_http_with_check(
            connect_host,
            port,
            owner_token,
            expected_host_header,
            expected_pid,
            12,
            Duration::from_millis(250),
            || {
                if let Err(se) = crate::service::active_pid_checked(service_label, &service_dir) {
                    if crate::service::is_shutdown_in_progress_error(&se) {
                        return Err(se);
                    }
                }
                Ok(())
            },
        ) {
            Ok(url) => {
                if let Some(exp_pid) = expected_pid {
                    let cur_pid = crate::service::active_pid_checked(service_label, &service_dir)?;
                    if cur_pid != Some(exp_pid) {
                        bail!(
                            "Managed Cryohub OS service is no longer running as PID {exp_pid} (observed {cur_pid:?})"
                        );
                    }
                }
                Ok(url)
            }
            Err(e) => {
                // If an operator initiated shutdown (`ActiveState=deactivating`)
                // during an immediate HTTP error (e.g., daemon closed socket
                // mid-request), propagate the typed shutdown marker so outer
                // rollback suppresses reactivation (Round 47 P2-2).
                if !crate::service::is_shutdown_in_progress_error(&e) {
                    if let Err(se) = crate::service::active_pid_checked(service_label, &service_dir)
                    {
                        if crate::service::is_shutdown_in_progress_error(&se) {
                            return Err(se.context(format!("{e:#}")));
                        }
                    }
                }
                Err(e)
            }
        }
    }

    fn verify_remote_origin(
        &self,
        url: &str,
        owner_token: &str,
        expected_pid: Option<u32>,
    ) -> Result<()> {
        verify_remote_origin_http(url, owner_token, expected_pid)
    }

    fn probe_remote_origin(
        &self,
        url: &str,
        owner_token: &str,
        expected_pid: Option<u32>,
    ) -> RemoteOriginProbe {
        verify_remote_origin_http_detailed(url, owner_token, expected_pid)
    }

    fn tailscale_identity(&self) -> Option<TailscaleIdentity> {
        match self.tailscale_identity_checked() {
            TailscaleIdentityLookup::Available(id) => Some(id),
            TailscaleIdentityLookup::Unavailable | TailscaleIdentityLookup::Uncertain(_) => None,
        }
    }

    fn tailscale_identity_checked(&self) -> TailscaleIdentityLookup {
        let mut cmd = Command::new("tailscale");
        cmd.args(["status", "--json"]);
        let out = match run_command_with_timeout(
            &mut cmd,
            Duration::from_secs(10),
            false,
            true,
            "tailscale status --json",
        ) {
            Ok(o) => o,
            Err(e) => {
                // Even `NotFound` cannot positively establish that `tailscaled`
                // is absent (the daemon can run independently of the invoking
                // shell's PATH). Treat all launch/transport failures as Uncertain.
                return TailscaleIdentityLookup::Uncertain(format!(
                    "could not inspect `tailscale status --json`: {e}"
                ));
            }
        };
        classify_tailscale_status_output(
            out.status.success(),
            out.status.code(),
            &out.stdout,
            &out.stderr,
        )
    }

    fn tailscale_serve_state(
        &self,
        dns_name: &str,
        hub_host: &str,
        port: u16,
    ) -> TailscaleServeState {
        self.tailscale_serve_inspection(dns_name, hub_host, port)
            .state
    }

    fn tailscale_serve_inspection(
        &self,
        dns_name: &str,
        hub_host: &str,
        port: u16,
    ) -> TailscaleServeInspection {
        let mut cmd = Command::new("tailscale");
        cmd.args(["serve", "status", "--json"]);
        let out = match run_command_with_timeout(
            &mut cmd,
            Duration::from_secs(10),
            false,
            true,
            "tailscale serve status --json",
        ) {
            Ok(o) => o,
            Err(e) => {
                return TailscaleServeInspection::from_state(TailscaleServeState::Unknown(format!(
                    "could not inspect `tailscale serve status --json`: {e}"
                )))
            }
        };
        if !out.status.success() {
            let detail = sanitize_terminal_text(String::from_utf8_lossy(&out.stderr).trim());
            return TailscaleServeInspection::from_state(TailscaleServeState::Unknown(format!(
                "`tailscale serve status --json` failed{}",
                if detail.is_empty() {
                    String::new()
                } else {
                    format!(": {detail}")
                }
            )));
        }
        let text = match String::from_utf8(out.stdout) {
            Ok(s) => s,
            Err(e) => {
                return TailscaleServeInspection::from_state(TailscaleServeState::Unknown(format!(
                    "`tailscale serve status --json` returned non-UTF-8 output: {e}"
                )))
            }
        };
        parse_tailscale_serve_inspection_for_bind(&text, dns_name, hub_host, port)
    }

    fn enable_tailscale_serve(&self, port: u16, interactive: bool) -> Result<()> {
        let port_str = port.to_string();
        let label = format!("tailscale serve --bg {port}");
        let timeout = if interactive {
            Duration::from_secs(60)
        } else {
            Duration::from_secs(15)
        };
        let mut cmd = Command::new("tailscale");
        cmd.args(["serve", "--bg", &port_str]);
        let out = run_command_with_timeout(&mut cmd, timeout, interactive, true, &label).map_err(
            |e| {
                anyhow::anyhow!(
                    "{e}. If Serve is not enabled on your tailnet yet, run `tailscale serve --bg {port}` directly to approve it."
                )
            },
        )?;
        if out.status.success() {
            return Ok(());
        }
        let err_text = sanitize_terminal_text(String::from_utf8_lossy(&out.stderr).trim());
        let detail = if !err_text.is_empty() {
            err_text
        } else {
            sanitize_terminal_text(String::from_utf8_lossy(&out.stdout).trim())
        };
        bail!(
            "`{label}` failed{}",
            if detail.is_empty() {
                String::new()
            } else {
                format!(": {detail}")
            }
        );
    }
}
