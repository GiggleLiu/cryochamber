use anyhow::Context;

pub mod agent;
pub mod attachments;
pub mod call_request;
pub mod chamber_status;
pub mod channel;
pub mod config;
pub mod daemon;
pub mod daemon_client;
pub mod db;
pub mod feedback;
pub mod hub;
pub mod lifecycle;
pub mod log;
pub mod message;
pub mod persistence;
pub mod process;
pub mod protocol;
pub mod registry;
pub mod service;
pub mod session;
pub mod socket;
pub mod state;
pub mod supervisor;
pub mod todo;

/// Environment variable naming the chamber directory. The daemon/supervisor
/// injects it into every spawned agent session, so `cryo-agent` resolves the
/// right chamber no matter what cwd the agent's shell tool happens to use.
pub const CHAMBER_DIR_ENV: &str = "CRYO_CHAMBER_DIR";

/// Environment variable naming the v2 Cryohub Unix domain socket (`hub.sock`).
/// Set by the in-process `Supervisor` on every spawned v2 agent session so
/// `cryo-agent` talks to the hub over `hub.sock` instead of a per-chamber v1 socket.
pub const HUB_SOCK_ENV: &str = "CRYO_HUB_SOCK";

/// Environment variable carrying the per-session 256-bit random capability token
/// injected by the v2 `Supervisor`. Scopes every `cryo-agent` IPC request to
/// exactly one live `(chamber_id, session_id)` and is revoked on session end.
pub const SESSION_TOKEN_ENV: &str = "CRYO_SESSION_TOKEN";

/// Resolve the chamber directory: `CRYO_CHAMBER_DIR` when set, else cwd.
pub fn work_dir() -> anyhow::Result<std::path::PathBuf> {
    let dir = match std::env::var_os(CHAMBER_DIR_ENV) {
        Some(dir) => std::path::PathBuf::from(dir),
        None => std::env::current_dir().context("Failed to get current directory")?,
    };
    dir.canonicalize().or_else(|_| Ok(dir))
}

/// Fail fast, with the real reason, when `dir` is not a chamber. Without
/// this, a wrong cwd surfaces downstream as "Daemon instance mismatch" or a
/// connect error against some other chamber's socket — red herrings that have
/// cost entire agent sessions of debugging.
pub fn ensure_chamber_dir(dir: &std::path::Path) -> anyhow::Result<()> {
    if dir.join("cryo.toml").exists() {
        return Ok(());
    }
    anyhow::bail!(
        "Not a cryochamber directory: {} (no cryo.toml found). \
         Run this command from the chamber root, or set CRYO_CHAMBER_DIR to it.",
        dir.display()
    )
}

#[cfg(test)]
#[path = "unit_tests/lib.rs"]
mod lib_tests;

#[cfg(test)]
pub(crate) mod test_support {
    use std::ffi::OsString;
    use std::path::Path;
    use std::sync::{Mutex, MutexGuard};

    static ENV_LOCK: Mutex<()> = Mutex::new(());

    pub(crate) struct EnvVarGuard<'a> {
        _lock: MutexGuard<'a, ()>,
        saved: Vec<(&'static str, Option<OsString>)>,
    }

    impl<'a> EnvVarGuard<'a> {
        /// Acquire the process-wide environment lock without modifying any
        /// variables so tests that read `XDG_CONFIG_HOME` / `HOME` never race
        /// with parallel tests mutating those variables.
        pub(crate) fn hold() -> Self {
            let lock = ENV_LOCK.lock().unwrap_or_else(|poison| poison.into_inner());
            Self {
                _lock: lock,
                saved: Vec::new(),
            }
        }

        pub(crate) fn set_path(key: &'static str, value: &Path) -> Self {
            Self::set_paths(&[(key, value)])
        }

        pub(crate) fn set_paths(entries: &[(&'static str, &Path)]) -> Self {
            let lock = ENV_LOCK.lock().unwrap_or_else(|poison| poison.into_inner());
            let mut saved = Vec::with_capacity(entries.len());
            for &(key, value) in entries {
                saved.push((key, std::env::var_os(key)));
                std::env::set_var(key, value);
            }
            Self { _lock: lock, saved }
        }

        /// Acquire `ENV_LOCK`, read the current `PATH` while holding the lock,
        /// prepend `bin_dir`, and set `PATH` plus any additional `(key, path)`
        /// entries atomically so parallel tests never capture another test's
        /// temporary stub directory.
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        pub(crate) fn prepend_path_and_set(
            bin_dir: &Path,
            extra: &[(&'static str, &Path)],
        ) -> Self {
            let lock = ENV_LOCK.lock().unwrap_or_else(|poison| poison.into_inner());
            let mut saved = Vec::with_capacity(extra.len() + 1);
            let prev_path = std::env::var_os("PATH");
            let mut paths = vec![bin_dir.to_path_buf()];
            match &prev_path {
                Some(existing) if !existing.is_empty() => {
                    paths.extend(std::env::split_paths(existing));
                }
                _ => {
                    paths.push(std::path::PathBuf::from("/usr/bin"));
                    paths.push(std::path::PathBuf::from("/bin"));
                }
            }
            let new_path = std::env::join_paths(paths).expect("join PATH entries");
            saved.push(("PATH", prev_path));
            std::env::set_var("PATH", &new_path);
            for &(key, value) in extra {
                saved.push((key, std::env::var_os(key)));
                std::env::set_var(key, value);
            }
            Self { _lock: lock, saved }
        }
    }

    impl Drop for EnvVarGuard<'_> {
        fn drop(&mut self) {
            for (key, previous) in self.saved.iter().rev() {
                match previous {
                    Some(value) => std::env::set_var(key, value),
                    None => std::env::remove_var(key),
                }
            }
        }
    }
}
