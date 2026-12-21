//! Interactive TTY capability detection, prompt helpers, and fail-closed
//! hidden secret input with async-signal-safe `termios` + `sigaction` cleanup.

use std::io::{BufRead, Write};

use anyhow::{bail, Context, Result};

/// Terminal capabilities checked independently so redirected stdout never
/// prompts invisibly or leaks owner credentials even when stdin is a TTY.
#[derive(Debug, Clone, Copy, Default)]
pub struct TerminalCaps {
    pub stdin_tty: bool,
    pub stdout_tty: bool,
}

#[cfg(unix)]
mod tty_secret {
    use std::os::unix::io::RawFd;
    use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
    use std::sync::{Mutex, MutexGuard};

    use anyhow::{bail, Result};

    const HANDLED_SIGNALS: [libc::c_int; 4] =
        [libc::SIGINT, libc::SIGTERM, libc::SIGHUP, libc::SIGQUIT];

    static GUARD_LOCK: Mutex<()> = Mutex::new(());
    static ECHO_RESTORE_ACTIVE: AtomicBool = AtomicBool::new(false);
    static ECHO_INTERRUPTED: AtomicBool = AtomicBool::new(false);
    static ECHO_RESTORE_FD: AtomicI32 = AtomicI32::new(-1);
    static mut ECHO_RESTORE_TERMIOS: libc::termios = unsafe { std::mem::zeroed() };
    static mut PREV_SIGACTIONS: [libc::sigaction; 4] = unsafe { std::mem::zeroed() };

    /// Async-signal-safe handler: marks interruption, keeps restoration armed
    /// through `tcsetattr` completion, restores the exact prior signal
    /// disposition, and re-raises `sig` (Round 57 P3-5).
    extern "C" fn restore_echo_signal_handler(sig: libc::c_int) {
        ECHO_INTERRUPTED.store(true, Ordering::Release);
        if ECHO_RESTORE_ACTIVE.load(Ordering::Acquire) {
            let fd = ECHO_RESTORE_FD.load(Ordering::Relaxed);
            if fd >= 0 {
                for _ in 0..8 {
                    let rc = unsafe {
                        libc::tcsetattr(fd, libc::TCSANOW, &raw const ECHO_RESTORE_TERMIOS)
                    };
                    if rc == 0 {
                        ECHO_RESTORE_ACTIVE.store(false, Ordering::Release);
                        break;
                    }
                }
            }
        }
        if let Some(idx) = HANDLED_SIGNALS.iter().position(|&s| s == sig) {
            unsafe {
                let prev = (&raw const PREV_SIGACTIONS)
                    .cast::<libc::sigaction>()
                    .add(idx);
                let _ = libc::sigaction(sig, prev, std::ptr::null_mut());
                let _ = libc::raise(sig);
            }
        }
    }

    pub(super) fn was_interrupted() -> bool {
        ECHO_INTERRUPTED.load(Ordering::Acquire)
    }

    /// Fail-closed RAII guard that disables terminal `ECHO` on `fd` and
    /// installs direct `sigaction` handlers for `SIGINT`/`SIGTERM`/`SIGHUP`/
    /// `SIGQUIT` (leaving inherited `SIG_IGN` untouched so ignored signals
    /// never prematurely re-enable echo), restoring BOTH `termios` and the
    /// exact previous signal dispositions on drop or signal delivery.
    pub(super) struct TermiosEchoGuard {
        fd: RawFd,
        orig: libc::termios,
        installed: [Option<(libc::c_int, libc::sigaction)>; 4],
        _lock: MutexGuard<'static, ()>,
    }

    impl TermiosEchoGuard {
        pub(super) fn disable_echo(fd: RawFd) -> Result<Self> {
            let lock = GUARD_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            let mut orig: libc::termios = unsafe { std::mem::zeroed() };
            if unsafe { libc::tcgetattr(fd, &mut orig) } != 0 {
                bail!("failed to read terminal attributes (tcgetattr) for hidden input");
            }

            ECHO_INTERRUPTED.store(false, Ordering::Release);
            ECHO_RESTORE_FD.store(fd, Ordering::Relaxed);
            unsafe {
                ECHO_RESTORE_TERMIOS = orig;
            }

            let mut sa: libc::sigaction = unsafe { std::mem::zeroed() };
            sa.sa_sigaction = restore_echo_signal_handler as *const () as usize;
            unsafe {
                libc::sigemptyset(&mut sa.sa_mask);
                for &sig in &HANDLED_SIGNALS {
                    let _ = libc::sigaddset(&mut sa.sa_mask, sig);
                }
            }
            sa.sa_flags = 0;

            ECHO_RESTORE_ACTIVE.store(true, Ordering::Release);

            // Preserve inherited SIG_IGN untouched so an ignored signal cannot
            // trip our cleanup handler and leave the prompt reading visibly.
            let mut installed: [Option<(libc::c_int, libc::sigaction)>; 4] = [None; 4];
            for (idx, &sig) in HANDLED_SIGNALS.iter().enumerate() {
                let mut cur: libc::sigaction = unsafe { std::mem::zeroed() };
                if unsafe { libc::sigaction(sig, std::ptr::null(), &mut cur) } != 0 {
                    ECHO_RESTORE_ACTIVE.store(false, Ordering::Release);
                    for slot in installed.iter().flatten() {
                        unsafe {
                            let _ = libc::sigaction(slot.0, &slot.1, std::ptr::null_mut());
                        }
                    }
                    bail!("failed to query signal disposition for hidden input");
                }
                if cur.sa_sigaction != libc::SIG_IGN {
                    unsafe {
                        let dst = (&raw mut PREV_SIGACTIONS)
                            .cast::<libc::sigaction>()
                            .add(idx);
                        *dst = cur;
                    }
                    if unsafe { libc::sigaction(sig, &sa, std::ptr::null_mut()) } != 0 {
                        ECHO_RESTORE_ACTIVE.store(false, Ordering::Release);
                        for slot in installed.iter().flatten() {
                            unsafe {
                                let _ = libc::sigaction(slot.0, &slot.1, std::ptr::null_mut());
                            }
                        }
                        bail!("failed to install signal cleanup handler for hidden input");
                    }
                    installed[idx] = Some((sig, cur));
                }
            }

            let mut no_echo = orig;
            no_echo.c_lflag &= !libc::ECHO;
            if unsafe { libc::tcsetattr(fd, libc::TCSANOW, &no_echo) } != 0 {
                ECHO_RESTORE_ACTIVE.store(false, Ordering::Release);
                for slot in installed.iter().flatten() {
                    unsafe {
                        let _ = libc::sigaction(slot.0, &slot.1, std::ptr::null_mut());
                    }
                }
                bail!("failed to disable terminal echo (tcsetattr) for hidden input");
            }

            Ok(Self {
                fd,
                orig,
                installed,
                _lock: lock,
            })
        }
    }

    impl Drop for TermiosEchoGuard {
        fn drop(&mut self) {
            // Keep `ECHO_RESTORE_ACTIVE` armed until `tcsetattr` actually
            // succeeds (retrying on `EINTR`) so a signal arriving during drop
            // still restores terminal ECHO before exiting (Round 57 P3-5).
            if ECHO_RESTORE_ACTIVE.load(Ordering::Acquire) {
                for _ in 0..8 {
                    let rc = unsafe { libc::tcsetattr(self.fd, libc::TCSANOW, &self.orig) };
                    if rc == 0 {
                        ECHO_RESTORE_ACTIVE.store(false, Ordering::Release);
                        break;
                    }
                    if std::io::Error::last_os_error().raw_os_error() != Some(libc::EINTR) {
                        break;
                    }
                }
            }
            ECHO_RESTORE_ACTIVE.store(false, Ordering::Release);
            for slot in self.installed.iter().flatten() {
                unsafe {
                    let _ = libc::sigaction(slot.0, &slot.1, std::ptr::null_mut());
                }
            }
        }
    }
}

/// Read one hidden line directly from `fd` via `libc::read` (never swallowing
/// `EINTR`): disables terminal echo BEFORE printing `prompt`, fails closed if
/// echo cannot be disabled, and immediately aborts if interrupted.
#[cfg(unix)]
pub(crate) fn read_hidden_line_on_fd(
    fd: std::os::unix::io::RawFd,
    prompt: &str,
    _input: &mut dyn BufRead,
    output: &mut dyn Write,
) -> Result<Option<String>> {
    let _echo_guard = tty_secret::TermiosEchoGuard::disable_echo(fd).with_context(|| {
        "Cannot disable terminal echo for hidden secret entry; configure cryohub-voice.toml manually instead"
    })?;
    write!(output, "{prompt}")?;
    output.flush()?;

    let mut raw = Vec::new();
    let mut byte = [0u8; 1];
    loop {
        if tty_secret::was_interrupted() {
            bail!("Voice API key entry interrupted.");
        }
        let rc = unsafe { libc::read(fd, byte.as_mut_ptr().cast(), 1) };
        if rc > 0 {
            if byte[0] == b'\n' {
                break;
            }
            if byte[0] != b'\r' {
                if raw.len() >= 4096 {
                    bail!("Voice API key input exceeded maximum length");
                }
                raw.push(byte[0]);
            }
        } else if rc == 0 {
            // Propagate EOF cleanly as cancellation (`Ok(None)`) even if some
            // bytes were typed before EOF, so EOF never skips or accepts a
            // truncated secret.
            writeln!(output)?;
            output.flush()?;
            return Ok(None);
        } else {
            let err = std::io::Error::last_os_error();
            if err.kind() == std::io::ErrorKind::Interrupted || tty_secret::was_interrupted() {
                bail!("Voice API key entry interrupted.");
            }
            return Err(err.into());
        }
    }
    writeln!(output)?;
    output.flush()?;
    let line = String::from_utf8(raw).context("Voice API key must be valid UTF-8")?;
    Ok(Some(line.trim().to_string()))
}

pub(super) fn prompt_line(
    input: &mut dyn BufRead,
    output: &mut dyn Write,
    prompt: &str,
) -> Result<Option<String>> {
    write!(output, "{prompt}")?;
    output.flush()?;
    let mut line = String::new();
    let n = input.read_line(&mut line)?;
    if n == 0 {
        return Ok(None);
    }
    Ok(Some(line.trim().to_string()))
}

pub(super) fn prompt_yes_no(
    input: &mut dyn BufRead,
    output: &mut dyn Write,
    prompt: &str,
    default_yes: bool,
) -> Result<bool> {
    let suffix = if default_yes { "[Y/n]" } else { "[y/N]" };
    let Some(answer) = prompt_line(input, output, &format!("{prompt} {suffix}: "))? else {
        bail!("Setup cancelled (EOF on input). No configuration was modified.");
    };
    if answer.is_empty() {
        return Ok(default_yes);
    }
    Ok(matches!(answer.to_ascii_lowercase().as_str(), "y" | "yes"))
}
