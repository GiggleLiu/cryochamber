//! Daemon runtime startup platform abstraction and watch-directory resolution.

use anyhow::{Context, Result};
use signal_hook::consts::{SIGINT, SIGTERM};
use signal_hook::flag;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{mpsc, Arc};

use super::watcher::{DaemonEvent, InboxWatcher};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct StartupDiagnostics {
    pub(super) registry_warning: Option<String>,
    pub(super) watcher_warning: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum WatcherStartupNotice<'a> {
    Warning(&'a str),
    Started,
    Silent,
}

/// Resolve the configured watch directories into absolute filesystem paths.
/// Relative entries are interpreted against the chamber directory. Paths that
/// do not currently exist are filtered out; the daemon does not auto-create
/// arbitrary watch targets (other than the canonical `messages/inbox` already
/// scaffolded by `cryo init`).
pub(super) fn resolve_watch_dirs(chamber_dir: &Path, configured: &[PathBuf]) -> Vec<PathBuf> {
    configured
        .iter()
        .map(|p| {
            if p.is_absolute() {
                p.clone()
            } else {
                chamber_dir.join(p)
            }
        })
        .filter(|p| p.exists())
        .collect()
}

pub(super) fn watcher_startup_notice(
    watcher_warning: Option<&str>,
    watcher_started: bool,
) -> WatcherStartupNotice<'_> {
    match (watcher_warning, watcher_started) {
        (Some(warning), _) => WatcherStartupNotice::Warning(warning),
        (None, true) => WatcherStartupNotice::Started,
        (None, false) => WatcherStartupNotice::Silent,
    }
}

#[derive(Debug)]
pub(super) struct StartupResources<S, W> {
    pub(super) sock_path: PathBuf,
    pub(super) server: S,
    pub(super) watcher: Option<W>,
    pub(super) diagnostics: StartupDiagnostics,
}

pub(super) trait StartupPlatform {
    type Server;
    type Watcher;

    fn register_signal_handlers(&self, shutdown: &Arc<AtomicBool>) -> Result<()>;
    fn bind_socket_server(&self, sock_path: &Path) -> Result<Self::Server>;
    fn register_registry(&self, dir: &Path, sock_path: &Path) -> Result<()>;
    fn start_inbox_watcher(
        &self,
        paths: &[PathBuf],
        tx: mpsc::Sender<DaemonEvent>,
    ) -> Result<Self::Watcher>;
}

pub(super) struct SystemStartupPlatform;

impl StartupPlatform for SystemStartupPlatform {
    type Server = crate::socket::SocketServer;
    type Watcher = InboxWatcher;

    fn register_signal_handlers(&self, shutdown: &Arc<AtomicBool>) -> Result<()> {
        flag::register(SIGTERM, Arc::clone(shutdown))
            .context("Failed to register SIGTERM handler")?;
        flag::register(SIGINT, Arc::clone(shutdown))
            .context("Failed to register SIGINT handler")?;
        Ok(())
    }

    fn bind_socket_server(&self, sock_path: &Path) -> Result<Self::Server> {
        let server = crate::socket::SocketServer::bind(sock_path)?;
        server.set_nonblocking(true)?;
        Ok(server)
    }

    fn register_registry(&self, dir: &Path, sock_path: &Path) -> Result<()> {
        crate::registry::register(dir, Some(sock_path))?;
        Ok(())
    }

    fn start_inbox_watcher(
        &self,
        paths: &[PathBuf],
        tx: mpsc::Sender<DaemonEvent>,
    ) -> Result<Self::Watcher> {
        InboxWatcher::start(paths, tx)
    }
}
