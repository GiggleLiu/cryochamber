use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};

pub const IPC_PROTOCOL_VERSION: u32 = 11;

/// Read/write timeout applied to each accepted client connection. Bounds how
/// long a single request poll may block on a slow or silent client so the
/// single-threaded daemon never wedges on one connection.
const ACCEPT_IO_TIMEOUT: Duration = Duration::from_secs(5);

/// Default IPC client read/write timeout for ordinary commands (`send`,
/// `receive`, `dialog`, `todo`, `hello`, `ping`). Prevents callers from hanging
/// indefinitely if the daemon is stalled.
pub const DEFAULT_CLIENT_IO_TIMEOUT: Duration = Duration::from_secs(10);

/// Tighter IPC client timeout for liveness probes (`daemon_responding`), so
/// lifecycle commands (`stop`, `restart`, `wait_for_live_daemon`) always honor
/// their outer deadlines.
pub const PROBE_CLIENT_IO_TIMEOUT: Duration = Duration::from_secs(2);

/// Upper bound on the bytes read for one request line. A client that streams
/// without ever sending a newline cannot grow daemon memory without bound;
/// once the cap is hit the connection is dropped if the bytes don't parse.
const MAX_REQUEST_BYTES: u64 = 1024 * 1024;

/// Filter for `cryo-agent dialog`. Matches the CLI flags
/// `--last N` (default 20), `--all`, `--since <iso>`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum DialogFilter {
    LastN { count: u32 },
    All,
    Since { iso: String },
}

/// Request from CLI to daemon via Unix socket.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum Request {
    Ping,
    Hello {
        protocol_version: u32,
    },
    Hibernate {
        complete: bool,
        exit_code: u8,
        summary: Option<String>,
        /// Agent-requested reply window in seconds. `None` = daemon default;
        /// `Some(0)` = sleep immediately. Only meaningful for a plain
        /// hibernate (never with `complete` or a nonzero `exit_code`).
        #[serde(default)]
        linger: Option<u64>,
    },
    Send {
        text: String,
        #[serde(default)]
        question: bool,
    },
    Call {
        subject: String,
        brief: String,
        #[serde(default)]
        files: Vec<String>,
        #[serde(default)]
        urgency: String,
    },
    Receive,
    Dialog {
        filter: DialogFilter,
    },
    TodoAdd {
        text: String,
        at: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        op_id: Option<String>,
    },
    TodoDone {
        id: u32,
    },
    TodoRemove {
        id: u32,
    },
    TodoList,
}

/// Response from daemon to CLI.
#[derive(Debug, Serialize, Deserialize)]
pub struct Response {
    pub ok: bool,
    pub message: String,
}

#[derive(Debug, Serialize, Deserialize)]
struct SocketEnvelope {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    instance_id: Option<String>,
    #[serde(flatten)]
    request: Request,
}

/// Returns the socket path for a project directory.
pub fn socket_path(dir: &Path) -> PathBuf {
    dir.join(".cryo").join("cryo.sock")
}

/// Send a request to the daemon and return the response.
pub fn send_request(dir: &Path, request: &Request) -> anyhow::Result<Response> {
    send_request_with_instance_id(dir, request, None)
}

/// Send a request to the daemon with an explicit daemon instance ID.
///
/// Ordinary requests use [`DEFAULT_CLIENT_IO_TIMEOUT`] for both write and read.
/// `Request::Hibernate` uses a bounded write timeout but an unbounded read
/// timeout because the daemon intentionally parks the connection during the
/// post-hibernate linger window.
pub fn send_request_with_instance_id(
    dir: &Path,
    request: &Request,
    instance_id: Option<&str>,
) -> anyhow::Result<Response> {
    let read_timeout = match request {
        Request::Hibernate { .. } => None,
        _ => Some(DEFAULT_CLIENT_IO_TIMEOUT),
    };
    send_request_with_timeouts(
        dir,
        request,
        instance_id,
        Some(DEFAULT_CLIENT_IO_TIMEOUT),
        read_timeout,
    )
}

/// Send a request to the daemon with explicit client write/read timeouts.
pub fn send_request_with_timeouts(
    dir: &Path,
    request: &Request,
    instance_id: Option<&str>,
    write_timeout: Option<Duration>,
    read_timeout: Option<Duration>,
) -> anyhow::Result<Response> {
    let path = socket_path(dir);
    let mut stream = UnixStream::connect(&path).map_err(|e| {
        anyhow::anyhow!("Cannot connect to daemon socket at {}: {e}", path.display())
    })?;
    let _ = stream.set_write_timeout(write_timeout);
    let _ = stream.set_read_timeout(read_timeout);

    let envelope = SocketEnvelope {
        instance_id: instance_id.map(str::to_string),
        request: request.clone(),
    };

    let mut payload = serde_json::to_string(&envelope)?;
    payload.push('\n');
    stream.write_all(payload.as_bytes())?;
    stream.flush()?;

    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    reader.read_line(&mut line)?;
    let response: Response = serde_json::from_str(line.trim())?;
    Ok(response)
}

/// Maximum response size accepted by deadline-bounded daemon readiness probes.
const MAX_PROBE_RESPONSE_BYTES: usize = 64 * 1024;

#[cfg(unix)]
fn poll_unix_fd_until(
    fd: std::os::unix::io::RawFd,
    events: libc::c_short,
    deadline: std::time::Instant,
    is_cancelled: &impl Fn() -> bool,
) -> anyhow::Result<()> {
    loop {
        if is_cancelled() {
            anyhow::bail!("daemon socket probe cancelled");
        }
        let now = std::time::Instant::now();
        if now >= deadline {
            anyhow::bail!("daemon socket probe timed out");
        }
        let rem_ms = deadline
            .saturating_duration_since(now)
            .min(Duration::from_millis(50))
            .as_millis()
            .max(1) as libc::c_int;
        let mut pfd = libc::pollfd {
            fd,
            events,
            revents: 0,
        };
        let rc = unsafe { libc::poll(&mut pfd, 1, rem_ms) };
        if rc > 0 {
            return Ok(());
        }
        if rc < 0 {
            let err = std::io::Error::last_os_error();
            if err.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return Err(err.into());
        }
    }
}

/// Send an IPC request to the daemon with an absolute wall-clock `deadline`
/// covering non-blocking `connect`, payload write, and response read while
/// polling `is_cancelled` so guarded readiness probes can neither hang beyond
/// their outer deadline nor ignore `SIGINT`/`SIGTERM` (Round 55 P2-6).
pub fn send_request_with_deadline(
    dir: &Path,
    request: &Request,
    instance_id: Option<&str>,
    deadline: std::time::Instant,
    is_cancelled: impl Fn() -> bool,
) -> anyhow::Result<Response> {
    send_request_with_deadline_inner(dir, request, instance_id, deadline, is_cancelled, true)
}

/// Like [`send_request_with_deadline`], for mutating RPCs (such as `TodoAdd`):
/// honours `is_cancelled()` during connect and before the first request byte is
/// written, then waits up to `deadline` for the daemon's response once bytes
/// are in flight so a committed mutation is never omitted from caller
/// accounting (Round 78 P2-13).
pub fn send_mutating_request_with_deadline(
    dir: &Path,
    request: &Request,
    instance_id: Option<&str>,
    deadline: std::time::Instant,
    is_cancelled: impl Fn() -> bool,
) -> anyhow::Result<Response> {
    send_request_with_deadline_inner(dir, request, instance_id, deadline, is_cancelled, false)
}

fn send_request_with_deadline_inner(
    dir: &Path,
    request: &Request,
    instance_id: Option<&str>,
    deadline: std::time::Instant,
    is_cancelled: impl Fn() -> bool,
    cancel_after_write: bool,
) -> anyhow::Result<Response> {
    if is_cancelled() {
        anyhow::bail!("daemon socket probe cancelled");
    }
    if std::time::Instant::now() >= deadline {
        anyhow::bail!("daemon socket probe timed out");
    }
    let path = socket_path(dir);

    #[cfg(unix)]
    let mut stream = {
        use std::os::unix::ffi::OsStrExt;
        use std::os::unix::io::{AsRawFd, FromRawFd};

        let raw_fd = unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_STREAM, 0) };
        if raw_fd < 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        let stream = unsafe { UnixStream::from_raw_fd(raw_fd) };
        let fd = stream.as_raw_fd();
        unsafe {
            let cur_flags = libc::fcntl(fd, libc::F_GETFD);
            if cur_flags >= 0 {
                let _ = libc::fcntl(fd, libc::F_SETFD, cur_flags | libc::FD_CLOEXEC);
            }
        }
        stream.set_nonblocking(true)?;

        let path_bytes = path.as_os_str().as_bytes();
        let mut addr: libc::sockaddr_un = unsafe { std::mem::zeroed() };
        if path_bytes.is_empty()
            || path_bytes.contains(&0)
            || path_bytes.len() >= addr.sun_path.len()
        {
            anyhow::bail!("Invalid daemon socket path {}", path.display());
        }
        #[allow(clippy::unnecessary_cast)]
        {
            addr.sun_family = libc::AF_UNIX as libc::sa_family_t;
        }
        for (dst_b, &src_b) in addr.sun_path.iter_mut().zip(path_bytes.iter()) {
            *dst_b = src_b as libc::c_char;
        }
        let rc = unsafe {
            libc::connect(
                fd,
                (&addr as *const libc::sockaddr_un).cast::<libc::sockaddr>(),
                std::mem::size_of::<libc::sockaddr_un>() as libc::socklen_t,
            )
        };
        if rc < 0 {
            let err = std::io::Error::last_os_error();
            if err.raw_os_error() == Some(libc::EINPROGRESS)
                || err.kind() == std::io::ErrorKind::WouldBlock
            {
                poll_unix_fd_until(fd, libc::POLLOUT, deadline, &is_cancelled)?;
                let mut so_err: libc::c_int = 0;
                let mut len = std::mem::size_of::<libc::c_int>() as libc::socklen_t;
                let g_rc = unsafe {
                    libc::getsockopt(
                        fd,
                        libc::SOL_SOCKET,
                        libc::SO_ERROR,
                        (&mut so_err as *mut libc::c_int).cast::<libc::c_void>(),
                        &mut len,
                    )
                };
                if g_rc < 0 {
                    return Err(std::io::Error::last_os_error().into());
                }
                if so_err != 0 {
                    anyhow::bail!(
                        "Cannot connect to daemon socket at {}: {}",
                        path.display(),
                        std::io::Error::from_raw_os_error(so_err)
                    );
                }
            } else {
                anyhow::bail!(
                    "Cannot connect to daemon socket at {}: {err}",
                    path.display()
                );
            }
        }
        stream
    };

    #[cfg(not(unix))]
    {
        let rem = deadline.saturating_duration_since(std::time::Instant::now());
        if rem.is_zero() {
            anyhow::bail!("daemon socket probe timed out");
        }
        let resp = send_request_with_timeouts(dir, request, instance_id, Some(rem), Some(rem))?;
        if cancel_after_write && is_cancelled() {
            anyhow::bail!("daemon socket probe cancelled");
        }
        if std::time::Instant::now() > deadline {
            anyhow::bail!("daemon socket probe timed out");
        }
        return Ok(resp);
    }

    #[cfg(unix)]
    {
        use std::io::Read;
        use std::os::unix::io::AsRawFd;

        let envelope = SocketEnvelope {
            instance_id: instance_id.map(str::to_string),
            request: request.clone(),
        };
        let mut payload = serde_json::to_string(&envelope)?;
        payload.push('\n');
        let payload_bytes = payload.as_bytes();
        let fd = stream.as_raw_fd();

        let wrap_post_write = |written: usize, err: anyhow::Error| -> anyhow::Error {
            if written > 0 {
                anyhow::Error::new(AmbiguousAfterWriteError { source: err })
            } else {
                err
            }
        };

        let mut written = 0usize;
        while written < payload_bytes.len() {
            if (written == 0 || cancel_after_write) && is_cancelled() {
                return Err(wrap_post_write(
                    written,
                    anyhow::anyhow!("daemon socket probe cancelled"),
                ));
            }
            if std::time::Instant::now() >= deadline {
                return Err(wrap_post_write(
                    written,
                    anyhow::anyhow!("daemon socket probe timed out"),
                ));
            }
            match stream.write(&payload_bytes[written..]) {
                Ok(0) => {
                    return Err(wrap_post_write(
                        written,
                        anyhow::anyhow!("daemon closed socket during probe write"),
                    ));
                }
                Ok(n) => written += n,
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    let allow_cancel = written == 0 || cancel_after_write;
                    if let Err(poll_err) = poll_unix_fd_until(fd, libc::POLLOUT, deadline, &|| {
                        allow_cancel && is_cancelled()
                    }) {
                        return Err(wrap_post_write(written, poll_err));
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(wrap_post_write(written, e.into())),
            }
        }

        let mut buf = Vec::with_capacity(256);
        let mut chunk = [0u8; 512];
        loop {
            if cancel_after_write && is_cancelled() {
                return Err(wrap_post_write(
                    written,
                    anyhow::anyhow!("daemon socket probe cancelled"),
                ));
            }
            if std::time::Instant::now() >= deadline {
                return Err(wrap_post_write(
                    written,
                    anyhow::anyhow!("daemon socket probe timed out"),
                ));
            }
            match stream.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => {
                    if buf.len() + n > MAX_PROBE_RESPONSE_BYTES {
                        return Err(wrap_post_write(
                            written,
                            anyhow::anyhow!("daemon socket probe response exceeded size limit"),
                        ));
                    }
                    buf.extend_from_slice(&chunk[..n]);
                    if chunk[..n].contains(&b'\n') {
                        break;
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    if let Err(poll_err) = poll_unix_fd_until(fd, libc::POLLIN, deadline, &|| {
                        cancel_after_write && is_cancelled()
                    }) {
                        return Err(wrap_post_write(written, poll_err));
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(wrap_post_write(written, e.into())),
            }
        }
        if cancel_after_write && is_cancelled() {
            return Err(wrap_post_write(
                written,
                anyhow::anyhow!("daemon socket probe cancelled"),
            ));
        }
        if std::time::Instant::now() > deadline {
            return Err(wrap_post_write(
                written,
                anyhow::anyhow!("daemon socket probe timed out"),
            ));
        }
        let text = std::str::from_utf8(&buf).map_err(|e| wrap_post_write(written, e.into()))?;
        let line = text.lines().next().unwrap_or("");
        let response: Response =
            serde_json::from_str(line.trim()).map_err(|e| wrap_post_write(written, e.into()))?;
        Ok(response)
    }
}

/// Marker error attached when a socket IPC call failed AFTER writing request
/// bytes to the daemon socket so callers know the daemon may still execute and
/// commit the mutation asynchronously (Round 80 P2-10).
#[derive(Debug)]
pub struct AmbiguousAfterWriteError {
    source: anyhow::Error,
}

impl std::fmt::Display for AmbiguousAfterWriteError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:#}", self.source)
    }
}

impl std::error::Error for AmbiguousAfterWriteError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(self.source.as_ref())
    }
}

/// Server side of the Unix socket. Daemon creates this on startup.
pub struct SocketServer {
    listener: UnixListener,
}

/// Handle to send a response back to the client.
pub struct Responder {
    stream: UnixStream,
}

impl Responder {
    /// Best-effort liveness probe: true when the peer has closed its end of
    /// the connection. A parked `cryo-agent hibernate` client blocks on
    /// its response and never writes again, so a readable stream that yields
    /// EOF (or a hard error) means the client process is gone. `WouldBlock`
    /// means the peer is alive with nothing to say. Errors arming the probe
    /// report "alive" — the safe default, since a false "gone" would drop a
    /// live client's response.
    pub fn peer_disconnected(&self) -> bool {
        use std::os::fd::AsRawFd;
        let mut buf = [0u8; 1];
        // MSG_PEEK: don't consume; MSG_DONTWAIT: never block, regardless of
        // the stream's blocking mode. (`UnixStream::peek` is still unstable.)
        let n = unsafe {
            libc::recv(
                self.stream.as_raw_fd(),
                buf.as_mut_ptr() as *mut libc::c_void,
                1,
                libc::MSG_PEEK | libc::MSG_DONTWAIT,
            )
        };
        match n {
            0 => true,    // orderly EOF: peer closed
            1.. => false, // stray bytes: peer alive
            _ => {
                let err = std::io::Error::last_os_error();
                !matches!(
                    err.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted
                )
            }
        }
    }

    pub fn respond(mut self, response: &Response) -> anyhow::Result<()> {
        let mut payload = serde_json::to_string(response)?;
        payload.push('\n');
        self.stream.write_all(payload.as_bytes())?;
        self.stream.flush()?;
        Ok(())
    }
}

impl SocketServer {
    /// Bind to the given socket path. Removes stale socket if present.
    pub fn bind(path: &Path) -> anyhow::Result<Self> {
        if path.exists() {
            std::fs::remove_file(path)?;
        }
        let listener = UnixListener::bind(path)?;
        Ok(Self { listener })
    }

    /// Accept one connection, parse the request, return it with a responder.
    pub fn accept_one(
        &self,
        expected_instance_id: Option<&str>,
    ) -> anyhow::Result<Option<(Request, Responder)>> {
        self.accept_one_with_timeout(expected_instance_id, ACCEPT_IO_TIMEOUT)
    }

    /// Like [`accept_one`], but with an explicit per-connection read/write
    /// timeout. Exposed for tests that cannot afford the production default.
    pub fn accept_one_with_timeout(
        &self,
        expected_instance_id: Option<&str>,
        io_timeout: Duration,
    ) -> anyhow::Result<Option<(Request, Responder)>> {
        // Let the listener's own WouldBlock propagate: callers rely on it to
        // mean "no pending connection".
        let (stream, _) = self.listener.accept()?;

        // On macOS the accepted stream inherits the listener's O_NONBLOCK, so a
        // client whose bytes lag the accept would surface WouldBlock and the
        // request would be silently dropped. On Linux the accepted stream is
        // blocking with no timeout, so a client that connects and never sends a
        // newline wedges the whole single-threaded daemon. Force blocking with
        // a bounded timeout on both. Socket options are shared across the
        // `try_clone` below, and the write timeout also governs `respond`.
        stream.set_nonblocking(false)?;
        // Setting SO_RCVTIMEO/SO_SNDTIMEO can fail with EINVAL on macOS when the
        // peer has already closed the connection. That only happens for clients
        // that hang up without waiting for a reply; the read below then returns
        // promptly (buffered bytes or EOF) rather than wedging, so a failure to
        // arm the timeout here is best-effort and safe to ignore. On a live peer
        // both calls succeed and the timeout is active.
        let _ = stream.set_read_timeout(Some(io_timeout));
        let _ = stream.set_write_timeout(Some(io_timeout));

        // Cap the request line so a client streaming without a newline can't
        // grow memory unbounded.
        let mut reader = BufReader::new(stream.try_clone()?).take(MAX_REQUEST_BYTES);
        let mut line = String::new();
        if let Err(e) = reader.read_line(&mut line) {
            if e.kind() == std::io::ErrorKind::WouldBlock
                || e.kind() == std::io::ErrorKind::TimedOut
            {
                // Read timed out: no complete request this poll — drop the
                // connection instead of propagating an error.
                return Ok(None);
            }
            return Err(e.into());
        }
        if line.trim().is_empty() {
            return Ok(None);
        }
        let envelope: SocketEnvelope = match serde_json::from_str(line.trim()) {
            Ok(envelope) => envelope,
            Err(e) => {
                // If the size cap was hit (no newline within
                // MAX_REQUEST_BYTES), a parse failure means a truncated line —
                // drop the connection rather than surfacing a hard error.
                if reader.limit() == 0 {
                    return Ok(None);
                }
                return Err(e.into());
            }
        };
        let responder = Responder { stream };
        if let Some(expected) = expected_instance_id {
            if envelope.instance_id.as_deref() != Some(expected) {
                responder.respond(&Response {
                    ok: false,
                    message: "Daemon instance mismatch. The state file is stale; reload and retry."
                        .to_string(),
                })?;
                return Ok(None);
            }
        }
        Ok(Some((envelope.request, responder)))
    }

    /// Set the listener to non-blocking mode.
    pub fn set_nonblocking(&self, nonblocking: bool) -> anyhow::Result<()> {
        self.listener.set_nonblocking(nonblocking)?;
        Ok(())
    }

    /// Get a reference to the raw listener (for polling in daemon event loop).
    pub fn listener(&self) -> &UnixListener {
        &self.listener
    }

    /// Remove the socket file.
    pub fn cleanup(path: &Path) {
        let _ = std::fs::remove_file(path);
    }
}

#[cfg(test)]
#[path = "unit_tests/socket.rs"]
mod tests;
