// src/process.rs
use anyhow::{Context, Result};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

static STARTUP_EXE: OnceLock<Option<PathBuf>> = OnceLock::new();

/// Capture the process's original executable path once at startup so
/// long-lived daemons (`cryo`, `cryohub`) retain their install
/// directory across in-place Linux binary upgrades (where renaming and
/// unlinking the old binary causes `/proc/self/exe` to resolve into a deleted
/// staging directory) (Round 44 P2-5).
pub fn init_startup_exe() {
    let _ = STARTUP_EXE.get_or_init(|| {
        std::env::current_exe()
            .ok()
            .map(|p| std::fs::canonicalize(&p).unwrap_or(p))
    });
}

/// Return the cached startup executable path (initializing lazily on first
/// call if [`init_startup_exe`] was not invoked in `main`).
pub fn startup_exe() -> Option<&'static Path> {
    STARTUP_EXE
        .get_or_init(|| {
            std::env::current_exe()
                .ok()
                .map(|p| std::fs::canonicalize(&p).unwrap_or(p))
        })
        .as_deref()
}

/// Return the cached parent directory of the startup executable.
pub fn startup_exe_dir() -> Option<&'static Path> {
    startup_exe().and_then(Path::parent)
}

/// Send a signal to a process. Returns true if delivered, false on failure.
pub fn send_signal(pid: u32, signal: i32) -> bool {
    if pid == 0 || pid > i32::MAX as u32 {
        return false;
    }
    let ret = unsafe { libc::kill(pid as i32, signal) };
    if ret != 0 {
        let err = std::io::Error::last_os_error();
        eprintln!("Warning: failed to send signal {signal} to PID {pid}: {err}");
        false
    } else {
        true
    }
}

/// Send a signal to an entire process group. `pgid` is the positive group id
/// (equal to the group leader's pid); the kernel call targets `-pgid` so every
/// member of the group receives the signal. This is how a session-timeout kill
/// reaches an agent's whole subprocess tree rather than just the direct child.
/// Returns true if delivered, false on failure.
pub fn send_signal_group(pgid: u32, signal: i32) -> bool {
    // -1 broadcasts to every permitted process; zero targets our own group.
    if pgid <= 1 || pgid > i32::MAX as u32 {
        return false;
    }
    let ret = unsafe { libc::kill(-(pgid as i32), signal) };
    if ret != 0 {
        let err = std::io::Error::last_os_error();
        eprintln!("Warning: failed to send signal {signal} to process group {pgid}: {err}");
        false
    } else {
        true
    }
}

pub(crate) fn pid_probe_indicates_alive(ret: i32, errno: i32) -> bool {
    ret == 0 || errno == libc::EPERM
}

pub(crate) fn is_pid_alive(pid: u32) -> bool {
    if pid == 0 || pid > i32::MAX as u32 {
        return false;
    }
    let ret = unsafe { libc::kill(pid as i32, 0) };
    let errno = std::io::Error::last_os_error().raw_os_error().unwrap_or(0);
    pid_probe_indicates_alive(ret, errno)
}

/// Returns true when at least one process in process group `pgid` still exists.
pub(crate) fn is_process_group_alive(pgid: u32) -> bool {
    if pgid <= 1 || pgid > i32::MAX as u32 {
        return false;
    }
    let ret = unsafe { libc::kill(-(pgid as i32), 0) };
    let errno = std::io::Error::last_os_error().raw_os_error().unwrap_or(0);
    pid_probe_indicates_alive(ret, errno)
}

/// Send SIGTERM to a process, wait for it to exit, escalate to SIGKILL if needed.
pub fn terminate_pid(pid: u32) -> Result<()> {
    terminate_pid_checked(pid, false)
}

/// Send SIGTERM to `pid` and wait up to 5 seconds before escalating to SIGKILL.
///
/// When `abort_on_cancel` is true, cooperative mutation cancellation is checked
/// throughout the 5-second grace period AND immediately before `SIGKILL`
/// escalation so an interrupted guarded shutdown/restart never escalates to
/// `SIGKILL` after cancellation and returns an explicit partial-shutdown error
/// without letting callers clear uncertain runtime state (Round 57 P2-8).
pub fn terminate_pid_checked(pid: u32, abort_on_cancel: bool) -> Result<()> {
    anyhow::ensure!(
        pid > 0 && pid <= i32::MAX as u32,
        "Invalid process ID: {pid}"
    );
    if abort_on_cancel && is_mutation_cancelled() {
        anyhow::bail!(
            "Interrupted by {} before sending SIGTERM to process {pid}",
            mutation_cancel_signal_name()
        );
    }
    println!("Sending SIGTERM to process {pid}...");
    // Recheck cancellation IMMEDIATELY before sending SIGTERM in case stdout
    // blocked while a cancellation signal arrived (Round 58 P3-4).
    if abort_on_cancel && is_mutation_cancelled() {
        anyhow::bail!(
            "Interrupted by {} before sending SIGTERM to process {pid}",
            mutation_cancel_signal_name()
        );
    }
    send_signal(pid, libc::SIGTERM);

    // Poll for up to 5 seconds
    for _ in 0..50 {
        if abort_on_cancel && is_mutation_cancelled() {
            anyhow::bail!(
                "Interrupted by {} after sending SIGTERM to process {pid} (partial shutdown: skipped SIGKILL escalation; inspect process state before retrying)",
                mutation_cancel_signal_name()
            );
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
        if !is_pid_alive(pid) {
            return Ok(()); // process is gone
        }
        if abort_on_cancel && is_mutation_cancelled() {
            anyhow::bail!(
                "Interrupted by {} after sending SIGTERM to process {pid} (partial shutdown: skipped SIGKILL escalation; inspect process state before retrying)",
                mutation_cancel_signal_name()
            );
        }
    }

    if abort_on_cancel && is_mutation_cancelled() {
        anyhow::bail!(
            "Interrupted by {} before escalating process {pid} to SIGKILL (partial shutdown: inspect process state before retrying)",
            mutation_cancel_signal_name()
        );
    }

    // Escalate to SIGKILL
    println!("Process {pid} did not exit, sending SIGKILL...");
    // Recheck cancellation IMMEDIATELY before sending SIGKILL in case stdout
    // blocked while a cancellation signal arrived (Round 58 P3-4).
    if abort_on_cancel && is_mutation_cancelled() {
        anyhow::bail!(
            "Interrupted by {} before escalating process {pid} to SIGKILL (partial shutdown: inspect process state before retrying)",
            mutation_cancel_signal_name()
        );
    }
    send_signal(pid, libc::SIGKILL);
    std::thread::sleep(std::time::Duration::from_millis(200));
    Ok(())
}

/// Open `cryo.log` non-blockingly without following symlinks and verify it is a
/// regular file so a FIFO or symlink at `cryo.log` can never hang direct-spawn
/// start/restart (and so restart preflight can open and retain the validated
/// descriptor BEFORE stopping a healthy daemon) (Round 60 P3-5, Round 67 P2-12).
pub fn open_daemon_log_file(dir: &Path) -> Result<std::fs::File> {
    let log_path = dir.join("cryo.log");
    #[cfg(unix)]
    let log_file = {
        use std::os::unix::fs::OpenOptionsExt;
        use std::os::unix::io::AsRawFd;
        let file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
            .open(&log_path)
            .with_context(|| format!("Failed to open {}", log_path.display()))?;
        let meta = file
            .metadata()
            .with_context(|| format!("Failed to inspect {}", log_path.display()))?;
        if !meta.file_type().is_file() {
            anyhow::bail!(
                "Refusing to spawn daemon: {} is not a regular file",
                log_path.display()
            );
        }
        let fd = file.as_raw_fd();
        let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
        if flags >= 0 {
            let _ = unsafe { libc::fcntl(fd, libc::F_SETFL, flags & !libc::O_NONBLOCK) };
        }
        file
    };
    #[cfg(not(unix))]
    let log_file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)
        .with_context(|| format!("Failed to open {}", log_path.display()))?;
    Ok(log_file)
}

/// Spawn the `cryo daemon` subprocess in the background.
///
/// Backoff schedule when `execve` transiently fails with `ETXTBSY` (Linux os error 26).
///
/// In a multi-threaded process on Linux, a concurrent `fork()`/`spawn()` on
/// another thread briefly inherits writable file descriptors (even `O_CLOEXEC`
/// ones) until the forked child reaches its own `execve()`. If this thread just
/// wrote an executable script or binary and immediately spawns it, the kernel
/// can return `ETXTBSY` for a few milliseconds until the sibling child finishes
/// `execve()`.
#[cfg(unix)]
const ETXTBSY_RETRY_DELAYS_MS: &[u64] = &[5, 10, 20, 40, 80, 160];

fn is_text_file_busy(err: &std::io::Error) -> bool {
    #[cfg(unix)]
    {
        err.kind() == std::io::ErrorKind::ExecutableFileBusy
            || err.raw_os_error() == Some(libc::ETXTBSY)
    }
    #[cfg(not(unix))]
    {
        err.kind() == std::io::ErrorKind::ExecutableFileBusy
    }
}

fn spawn_sync_with_retry<T>(
    mut spawn_fn: impl FnMut() -> std::io::Result<T>,
) -> std::io::Result<T> {
    #[cfg(unix)]
    let delays = ETXTBSY_RETRY_DELAYS_MS;
    #[cfg(not(unix))]
    let delays: &[u64] = &[];

    let mut attempt = 0;
    loop {
        match spawn_fn() {
            Ok(child) => return Ok(child),
            Err(err) if is_text_file_busy(&err) && attempt < delays.len() => {
                std::thread::sleep(std::time::Duration::from_millis(delays[attempt]));
                attempt += 1;
            }
            Err(err) => return Err(err),
        }
    }
}

async fn spawn_async_with_retry<T>(
    mut spawn_fn: impl FnMut() -> std::io::Result<T>,
) -> std::io::Result<T> {
    #[cfg(unix)]
    let delays = ETXTBSY_RETRY_DELAYS_MS;
    #[cfg(not(unix))]
    let delays: &[u64] = &[];

    let mut attempt = 0;
    loop {
        match spawn_fn() {
            Ok(child) => return Ok(child),
            Err(err) if is_text_file_busy(&err) && attempt < delays.len() => {
                tokio::time::sleep(std::time::Duration::from_millis(delays[attempt])).await;
                attempt += 1;
            }
            Err(err) => return Err(err),
        }
    }
}

/// Spawn a `std::process::Command`, retrying briefly on transient `ETXTBSY`.
pub(crate) fn spawn_with_etxtbsy_retry(
    cmd: &mut std::process::Command,
) -> std::io::Result<std::process::Child> {
    spawn_sync_with_retry(|| cmd.spawn())
}

/// Spawn a `tokio::process::Command`, retrying briefly on transient `ETXTBSY`.
pub(crate) async fn spawn_tokio_with_etxtbsy_retry(
    cmd: &mut tokio::process::Command,
) -> std::io::Result<tokio::process::Child> {
    spawn_async_with_retry(|| cmd.spawn()).await
}

/// `exe` must be the path to the `cryo` binary. Callers are responsible for
/// resolving it — when the caller is itself `cryo`, `std::env::current_exe()`
/// works; from another binary (e.g. `cryohub`), use a sibling/PATH lookup.
pub fn spawn_daemon(dir: &Path, exe: &Path) -> Result<()> {
    let log_file = open_daemon_log_file(dir)?;
    spawn_daemon_with_log_file(dir, exe, log_file)
}

/// Like [`spawn_daemon`], using a pre-opened validated `cryo.log` descriptor
/// captured before stopping an existing daemon (Round 67 P2-12).
pub fn spawn_daemon_with_log_file(dir: &Path, exe: &Path, log_file: std::fs::File) -> Result<()> {
    let err_file = log_file.try_clone().context("Failed to clone log handle")?;
    if is_mutation_cancelled() {
        anyhow::bail!(
            "Interrupted by {} before spawning daemon process",
            mutation_cancel_signal_name()
        );
    }
    // Explicitly pin `CRYO_CHAMBER_DIR` to the canonical chamber directory so
    // an inherited `CRYO_CHAMBER_DIR` from the caller's environment (for
    // example, a foreground hub launched from another chamber's shell) can
    // never redirect `cryo daemon` to a different chamber (Round 61 P2-11).
    let canonical_dir = dir.canonicalize().unwrap_or_else(|_| dir.to_path_buf());
    let mut cmd = std::process::Command::new(exe);
    cmd.arg("daemon")
        .current_dir(&canonical_dir)
        .env("CRYO_CHAMBER_DIR", &canonical_dir)
        .stdin(std::process::Stdio::null())
        .stdout(log_file)
        .stderr(err_file);
    let mut child = spawn_with_etxtbsy_retry(&mut cmd).context("Failed to spawn daemon process")?;
    // Reap exited children in long-lived callers (e.g. `cryohub` under
    // `CRYO_NO_SERVICE`) so finished daemons do not linger as zombies.
    let _ = std::thread::Builder::new()
        .name("cryo-daemon-reaper".into())
        .spawn(move || {
            let _ = child.wait();
        });
    Ok(())
}

/// Hard upper bound (1 MiB) for captured stdout/stderr from bounded helper
/// commands (`systemctl`, `busctl`, `launchctl`, `tailscale`).
pub(crate) const MAX_CMD_OUTPUT_BYTES: u64 = 1024 * 1024;

pub(crate) struct CmdOutput {
    pub(crate) status: std::process::ExitStatus,
    pub(crate) stdout: Vec<u8>,
    pub(crate) stderr: Vec<u8>,
}

#[cfg(unix)]
pub(crate) mod mutation_cancel {
    use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
    use std::sync::{Mutex, MutexGuard};

    use anyhow::{bail, Result};

    const CANCEL_SIGNALS: [libc::c_int; 3] = [libc::SIGINT, libc::SIGTERM, libc::SIGHUP];

    static SCOPE_LOCK: Mutex<()> = Mutex::new(());
    static CANCELLED: AtomicBool = AtomicBool::new(false);
    static IN_ROLLBACK: AtomicBool = AtomicBool::new(false);
    static CANCEL_SIGNAL: AtomicI32 = AtomicI32::new(0);
    static ACTIVE_CHILD_PGID: AtomicI32 = AtomicI32::new(0);

    extern "C" fn cancel_signal_handler(sig: libc::c_int) {
        CANCEL_SIGNAL.store(sig, Ordering::Relaxed);
        CANCELLED.store(true, Ordering::Release);
        if !IN_ROLLBACK.load(Ordering::Acquire) {
            let pgid = ACTIVE_CHILD_PGID.load(Ordering::Acquire);
            if pgid > 0 {
                unsafe {
                    let _ = libc::kill(-pgid, libc::SIGTERM);
                }
            }
        }
    }

    pub(crate) fn is_cancelled() -> bool {
        CANCELLED.load(Ordering::Acquire)
    }

    /// True when cancellation is active AND we are NOT currently inside a
    /// rollback guard, so forward helpers abort immediately while rollback
    /// helpers remain independently timeout-bounded.
    pub(crate) fn is_forward_cancelled() -> bool {
        CANCELLED.load(Ordering::Acquire) && !IN_ROLLBACK.load(Ordering::Acquire)
    }

    pub(crate) struct RollbackCancelSuppressGuard {
        prev: bool,
    }

    impl RollbackCancelSuppressGuard {
        pub(crate) fn enter() -> Self {
            let prev = IN_ROLLBACK.swap(true, Ordering::AcqRel);
            Self { prev }
        }
    }

    impl Drop for RollbackCancelSuppressGuard {
        fn drop(&mut self) {
            IN_ROLLBACK.store(self.prev, Ordering::Release);
        }
    }

    pub(crate) fn signal_name() -> &'static str {
        match CANCEL_SIGNAL.load(Ordering::Relaxed) {
            libc::SIGINT => "SIGINT",
            libc::SIGTERM => "SIGTERM",
            libc::SIGHUP => "SIGHUP",
            _ => "signal",
        }
    }

    pub(crate) struct ActiveChildGroupGuard;

    impl ActiveChildGroupGuard {
        pub(crate) fn register(pgid: i32) -> Self {
            ACTIVE_CHILD_PGID.store(pgid, Ordering::Release);
            Self
        }
    }

    impl Drop for ActiveChildGroupGuard {
        fn drop(&mut self) {
            ACTIVE_CHILD_PGID.store(0, Ordering::Release);
        }
    }

    /// Captures `SIGINT`, `SIGTERM`, and `SIGHUP` (preserving inherited
    /// `SIG_IGN`) for the duration of a mutation transaction so an interrupt
    /// terminates running helper process groups and runs rollback.
    pub(crate) struct MutationCancelGuard {
        installed: [Option<(libc::c_int, libc::sigaction)>; 3],
        _lock: MutexGuard<'static, ()>,
    }

    impl MutationCancelGuard {
        pub(crate) fn enter() -> Result<Self> {
            let lock = SCOPE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            CANCELLED.store(false, Ordering::Release);
            IN_ROLLBACK.store(false, Ordering::Release);
            CANCEL_SIGNAL.store(0, Ordering::Relaxed);
            ACTIVE_CHILD_PGID.store(0, Ordering::Release);

            let mut sa: libc::sigaction = unsafe { std::mem::zeroed() };
            sa.sa_sigaction = cancel_signal_handler as *const () as usize;
            unsafe {
                libc::sigemptyset(&mut sa.sa_mask);
            }
            sa.sa_flags = 0;

            let mut installed: [Option<(libc::c_int, libc::sigaction)>; 3] = [None; 3];
            for (idx, &sig) in CANCEL_SIGNALS.iter().enumerate() {
                let mut cur: libc::sigaction = unsafe { std::mem::zeroed() };
                if unsafe { libc::sigaction(sig, std::ptr::null(), &mut cur) } != 0 {
                    for slot in installed.iter().flatten() {
                        unsafe {
                            let _ = libc::sigaction(slot.0, &slot.1, std::ptr::null_mut());
                        }
                    }
                    bail!("failed to query signal disposition for mutation cancellation");
                }
                if cur.sa_sigaction != libc::SIG_IGN {
                    if unsafe { libc::sigaction(sig, &sa, std::ptr::null_mut()) } != 0 {
                        for slot in installed.iter().flatten() {
                            unsafe {
                                let _ = libc::sigaction(slot.0, &slot.1, std::ptr::null_mut());
                            }
                        }
                        bail!("failed to install cancellation handler for setup mutations");
                    }
                    installed[idx] = Some((sig, cur));
                }
            }

            Ok(Self {
                installed,
                _lock: lock,
            })
        }
    }

    impl Drop for MutationCancelGuard {
        fn drop(&mut self) {
            ACTIVE_CHILD_PGID.store(0, Ordering::Release);
            IN_ROLLBACK.store(false, Ordering::Release);
            for slot in self.installed.iter().flatten() {
                unsafe {
                    let _ = libc::sigaction(slot.0, &slot.1, std::ptr::null_mut());
                }
            }
            CANCELLED.store(false, Ordering::Release);
            CANCEL_SIGNAL.store(0, Ordering::Relaxed);
        }
    }
}

#[cfg(not(unix))]
pub(crate) mod mutation_cancel {
    use anyhow::Result;

    pub(crate) fn is_cancelled() -> bool {
        false
    }

    pub(crate) fn is_forward_cancelled() -> bool {
        false
    }

    pub(crate) struct RollbackCancelSuppressGuard;

    impl RollbackCancelSuppressGuard {
        pub(crate) fn enter() -> Self {
            Self
        }
    }

    pub(crate) fn signal_name() -> &'static str {
        "signal"
    }

    pub(crate) struct MutationCancelGuard;

    impl MutationCancelGuard {
        pub(crate) fn enter() -> Result<Self> {
            Ok(Self)
        }
    }
}

/// Public RAII guard capturing `SIGINT`, `SIGTERM`, and `SIGHUP` across
/// standalone CLI service mutation transactions (`cryohub start/stop/restart`,
/// `cryo start/restart`) so interrupting a blocked service helper kills its
/// process group and runs explicit rollback (Round 52 P2-6).
pub struct MutationCancelGuard {
    _inner: mutation_cancel::MutationCancelGuard,
}

pub fn enter_mutation_cancel_guard() -> Result<MutationCancelGuard> {
    Ok(MutationCancelGuard {
        _inner: mutation_cancel::MutationCancelGuard::enter()?,
    })
}

/// Public RAII guard suppressing forward cancellation during bounded rollback
/// so cleanup helpers finish even after `SIGINT` / `SIGTERM` (Round 52 P2-6).
pub struct RollbackCancelSuppressGuard {
    _inner: mutation_cancel::RollbackCancelSuppressGuard,
}

pub fn enter_rollback_cancel_suppress() -> RollbackCancelSuppressGuard {
    RollbackCancelSuppressGuard {
        _inner: mutation_cancel::RollbackCancelSuppressGuard::enter(),
    }
}

pub fn is_mutation_cancelled() -> bool {
    mutation_cancel::is_cancelled()
}

pub fn mutation_cancel_signal_name() -> &'static str {
    mutation_cancel::signal_name()
}

/// Spawn `cmd` in its own process group (on Unix) with a hard wall-clock
/// deadline, bounded output size (`MAX_CMD_OUTPUT_BYTES`), bounded pipe
/// collection, and cancellation handling (when `abort_on_cancel` is true and
/// not suppressed by rollback) so neither slow commands, leaked descendant FDs,
/// nor Ctrl+C interrupts can hang or orphan helper processes.
pub(crate) fn run_command_with_timeout(
    cmd: &mut std::process::Command,
    timeout: std::time::Duration,
    inherit_stdio: bool,
    abort_on_cancel: bool,
    label: &str,
) -> Result<CmdOutput> {
    use anyhow::bail;
    use std::io::Read;
    use std::process::Stdio;
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    if abort_on_cancel && mutation_cancel::is_forward_cancelled() {
        bail!(
            "`{label}` cancelled by {} before launch",
            mutation_cancel::signal_name()
        );
    }

    cmd.stdin(Stdio::null());
    if inherit_stdio {
        cmd.stdout(Stdio::inherit()).stderr(Stdio::inherit());
    } else {
        cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    }

    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }

    let mut child =
        spawn_with_etxtbsy_retry(cmd).with_context(|| format!("Failed to invoke `{label}`"))?;
    let child_pid = child.id();

    #[cfg(unix)]
    let _active_pgid_guard = if abort_on_cancel {
        i32::try_from(child_pid)
            .ok()
            .map(mutation_cancel::ActiveChildGroupGuard::register)
    } else {
        None
    };

    let stdout_rx = child.stdout.take().map(|pipe| {
        let (tx, rx) = mpsc::sync_channel::<std::io::Result<Vec<u8>>>(1);
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let res = pipe
                .take(MAX_CMD_OUTPUT_BYTES + 1)
                .read_to_end(&mut buf)
                .map(|_| buf);
            let _ = tx.send(res);
        });
        rx
    });
    let stderr_rx = child.stderr.take().map(|pipe| {
        let (tx, rx) = mpsc::sync_channel::<std::io::Result<Vec<u8>>>(1);
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let res = pipe
                .take(MAX_CMD_OUTPUT_BYTES + 1)
                .read_to_end(&mut buf)
                .map(|_| buf);
            let _ = tx.send(res);
        });
        rx
    });

    let kill_and_reap = |child: &mut std::process::Child| {
        #[cfg(unix)]
        if let Ok(pgid) = i32::try_from(child_pid) {
            unsafe {
                let _ = libc::kill(-pgid, libc::SIGTERM);
            }
            let grace = Instant::now() + Duration::from_millis(250);
            while Instant::now() < grace {
                if matches!(child.try_wait(), Ok(Some(_))) {
                    unsafe {
                        let _ = libc::kill(-pgid, libc::SIGKILL);
                    }
                    return;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            unsafe {
                let _ = libc::kill(-pgid, libc::SIGKILL);
            }
        }
        let _ = child.kill();
        let _ = child.wait();
    };

    let deadline = Instant::now() + timeout;
    let status = loop {
        if abort_on_cancel && mutation_cancel::is_forward_cancelled() {
            kill_and_reap(&mut child);
            bail!(
                "`{label}` interrupted by {}; rolling back setup changes",
                mutation_cancel::signal_name()
            );
        }
        match child.try_wait()? {
            Some(status) => {
                if abort_on_cancel && mutation_cancel::is_forward_cancelled() {
                    #[cfg(unix)]
                    if let Ok(pgid) = i32::try_from(child_pid) {
                        unsafe {
                            let _ = libc::kill(-pgid, libc::SIGKILL);
                        }
                    }
                    bail!(
                        "`{label}` interrupted by {}; rolling back setup changes",
                        mutation_cancel::signal_name()
                    );
                }
                break status;
            }
            None => {
                if Instant::now() >= deadline {
                    kill_and_reap(&mut child);
                    bail!("`{label}` timed out after {}s", timeout.as_secs());
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        }
    };

    let kill_process_group = || {
        #[cfg(unix)]
        if let Ok(pgid) = i32::try_from(child_pid) {
            unsafe {
                let _ = libc::kill(-pgid, libc::SIGKILL);
            }
        }
    };
    // Share the SAME absolute `deadline` and cancellation checks while draining
    // stdout/stderr after child exit so a descendant holding an inherited pipe
    // open can never stretch a bounded convergence timeout or ignore SIGINT
    // (Round 57 P3-3).
    let drain_pipe = |rx_opt: Option<mpsc::Receiver<std::io::Result<Vec<u8>>>>,
                      stream_name: &str|
     -> Result<Vec<u8>> {
        let Some(rx) = rx_opt else {
            return Ok(Vec::new());
        };
        loop {
            if abort_on_cancel && mutation_cancel::is_forward_cancelled() {
                kill_process_group();
                bail!(
                    "`{label}` interrupted by {} while draining {stream_name}; rolling back setup changes",
                    mutation_cancel::signal_name()
                );
            }
            let now = Instant::now();
            if now >= deadline {
                // One non-blocking check in case the reader already delivered
                // EOF right before the deadline ticked over.
                match rx.try_recv() {
                    Ok(Ok(buf)) => {
                        if buf.len() as u64 > MAX_CMD_OUTPUT_BYTES {
                            kill_process_group();
                            bail!(
                                "`{label}` {stream_name} exceeded {MAX_CMD_OUTPUT_BYTES}-byte capture limit"
                            );
                        }
                        return Ok(buf);
                    }
                    Ok(Err(e)) => {
                        kill_process_group();
                        bail!("`{label}` failed reading {stream_name}: {e}");
                    }
                    Err(_) => {
                        kill_process_group();
                        bail!(
                            "`{label}` timed out draining {stream_name} after {}s",
                            timeout.as_secs()
                        );
                    }
                }
            }
            let step = deadline
                .saturating_duration_since(now)
                .min(Duration::from_millis(50));
            match rx.recv_timeout(step) {
                Ok(Ok(buf)) => {
                    if buf.len() as u64 > MAX_CMD_OUTPUT_BYTES {
                        kill_process_group();
                        bail!(
                            "`{label}` {stream_name} exceeded {MAX_CMD_OUTPUT_BYTES}-byte capture limit"
                        );
                    }
                    return Ok(buf);
                }
                Ok(Err(e)) => {
                    kill_process_group();
                    bail!("`{label}` failed reading {stream_name}: {e}");
                }
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    kill_process_group();
                    bail!("`{label}` failed to drain {stream_name} after exit: channel closed");
                }
            }
        }
    };
    let stdout = drain_pipe(stdout_rx, "stdout")?;
    let stderr = drain_pipe(stderr_rx, "stderr")?;

    Ok(CmdOutput {
        status,
        stdout,
        stderr,
    })
}

#[cfg(test)]
#[path = "unit_tests/process.rs"]
mod tests;
