// src/log.rs
use anyhow::Result;
use chrono::NaiveDateTime;
use serde::Serialize;
use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

pub fn log_path(dir: &Path) -> PathBuf {
    dir.join("cryo.log")
}

pub fn agent_log_path(dir: &Path) -> PathBuf {
    dir.join("cryo-agent.log")
}

pub const SESSION_START: &str = "--- CRYO SESSION";
pub const SESSION_END: &str = "--- CRYO END ---";

/// Byte offsets where `marker` begins at the start of a line (offset 0 or right
/// after a `\n`). Session delimiters are only honored line-anchored, so injected
/// text that merely contains a marker mid-line cannot forge a session block.
/// This is defense-in-depth for logs that may predate event sanitization.
fn line_anchored_indices(contents: &str, marker: &str) -> Vec<usize> {
    contents
        .match_indices(marker)
        .filter(|&(i, _)| i == 0 || contents.as_bytes()[i - 1] == b'\n')
        .map(|(i, _)| i)
        .collect()
}

/// Collapse CR/LF in agent- or message-supplied text so a logged event is
/// always exactly one physical line. Without this, multi-line text (e.g. from
/// `cryo-agent send --stdin`) could plant `--- CRYO SESSION/END ---`, `task:`,
/// or `hibernate:` lines and forge session blocks or rewrite the next session's
/// task. Interior line breaks stay visible as the `⏎` glyph; trailing ones
/// carry no information and are dropped.
fn sanitize_event(text: &str) -> String {
    text.trim_end_matches(['\r', '\n'])
        .replace("\r\n", "⏎")
        .replace(['\r', '\n'], "⏎")
}

/// Byte offsets where byte `marker` begins at the start of a line (offset 0 or
/// right after `b'\n'`), operating directly on raw bytes so invalid UTF-8 in
/// ancient sessions never disrupts locating the latest session (Round 68 P2-5).
fn line_anchored_byte_indices(bytes: &[u8], marker: &[u8]) -> Vec<usize> {
    if marker.is_empty() || bytes.len() < marker.len() {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut pos = 0usize;
    loop {
        if bytes[pos..].starts_with(marker) {
            out.push(pos);
        }
        match bytes[pos..].iter().position(|&b| b == b'\n') {
            Some(rel_nl) => {
                pos += rel_nl + 1;
                if pos + marker.len() > bytes.len() {
                    break;
                }
            }
            None => break,
        }
    }
    out
}

/// Open `log_path` non-blockingly without following symlinks and verify it is a
/// regular file (`Ok(None)` iff missing) (Round 67 P2-8, Round 68 P2-5).
fn open_regular_log_file(log_path: &Path) -> Result<Option<fs::File>> {
    use anyhow::Context;

    #[cfg(unix)]
    {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;
        use std::os::unix::io::FromRawFd;

        let c_path = CString::new(log_path.as_os_str().as_bytes())
            .with_context(|| format!("invalid cryo.log path {}", log_path.display()))?;
        let fd = unsafe {
            libc::open(
                c_path.as_ptr(),
                libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC,
            )
        };
        if fd < 0 {
            let err = std::io::Error::last_os_error();
            if err.kind() == std::io::ErrorKind::NotFound {
                return Ok(None);
            }
            return Err(err)
                .with_context(|| format!("failed to open cryo.log {}", log_path.display()));
        }
        let file = unsafe { fs::File::from_raw_fd(fd) };
        let meta = file
            .metadata()
            .with_context(|| format!("failed to stat cryo.log {}", log_path.display()))?;
        if !meta.is_file() {
            anyhow::bail!("cryo.log {} is not a regular file", log_path.display());
        }
        Ok(Some(file))
    }
    #[cfg(not(unix))]
    {
        let meta = match fs::symlink_metadata(log_path) {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => {
                return Err(e)
                    .with_context(|| format!("failed to stat cryo.log {}", log_path.display()))
            }
        };
        if !meta.is_file() {
            anyhow::bail!("cryo.log {} is not a regular file", log_path.display());
        }
        let file = fs::File::open(log_path)
            .with_context(|| format!("failed to open cryo.log {}", log_path.display()))?;
        Ok(Some(file))
    }
}

pub fn read_latest_session(log_path: &Path) -> Result<Option<String>> {
    // Open through a validated nonblocking regular-file descriptor (rejecting
    // FIFOs/symlinks) and scan from the tail in bounded growing windows so
    // large append-only historical logs (> 64 MiB) still work normally while
    // keeping peak memory bounded and strictly decoding the selected session as
    // valid UTF-8 (Round 67 P2-8, Round 68 P2-5, Round 69 P2-6).
    let Some(mut file) = open_regular_log_file(log_path)? else {
        return Ok(None);
    };
    read_latest_session_from_file(&mut file, log_path)
}

/// Read the latest COMPLETED session from an already-opened regular `cryo.log`
/// descriptor using a bounded growing tail scan (64 KiB..64 MiB), enabling
/// FD-pinned callers to read without reopening by pathname (Round 68 P2-5,
/// Round 69 P2-1, Round 69 P2-6).
pub fn read_latest_session_from_file(
    file: &mut std::fs::File,
    display_path: &Path,
) -> Result<Option<String>> {
    use anyhow::Context;
    use std::io::{Read, Seek, SeekFrom};

    const MAX_TAIL_SCAN_BYTES: u64 = 64 * 1024 * 1024;
    let file_len = file
        .metadata()
        .with_context(|| format!("failed to stat cryo.log {}", display_path.display()))?
        .len();
    if file_len == 0 {
        return Ok(None);
    }

    let start_marker = SESSION_START.as_bytes();
    let end_marker = SESSION_END.as_bytes();
    let mut window: u64 = 64 * 1024;
    loop {
        let clamped_window = window.min(MAX_TAIL_SCAN_BYTES);
        let start = file_len.saturating_sub(clamped_window);
        let to_read = file_len.saturating_sub(start);
        file.seek(SeekFrom::Start(start))
            .with_context(|| format!("failed to seek cryo.log {}", display_path.display()))?;
        let mut buf = Vec::with_capacity(to_read as usize);
        std::io::Read::by_ref(file)
            .take(to_read)
            .read_to_end(&mut buf)
            .with_context(|| format!("failed to read cryo.log {}", display_path.display()))?;

        // When reading mid-file (`start > 0`), advance past the first newline so
        // matched delimiters are genuinely line-anchored.
        let slice = if start > 0 {
            match buf.iter().position(|&b| b == b'\n') {
                Some(nl) => &buf[nl + 1..],
                None => &[][..],
            }
        } else {
            &buf[..]
        };

        let last_end = line_anchored_byte_indices(slice, end_marker)
            .last()
            .copied();
        let last_start = line_anchored_byte_indices(slice, start_marker)
            .last()
            .copied();

        match (last_start, last_end) {
            (Some(s), Some(e)) if e > s => {
                let session_bytes = &slice[s..e + end_marker.len()];
                let session_text = std::str::from_utf8(session_bytes).with_context(|| {
                    format!(
                        "latest session in cryo.log {} contains invalid UTF-8",
                        display_path.display()
                    )
                })?;
                return Ok(Some(session_text.to_string()));
            }
            // Latest session started AFTER the previous session ended and has
            // not finished yet (or has no END marker at all) -> return
            // `Ok(None)` immediately without expanding past 64 MiB
            // (Round 69 P2-6).
            (Some(s), Some(e)) if s >= e => return Ok(None),
            (Some(_), None) => return Ok(None),
            (None, Some(_)) if start > 0 && clamped_window < MAX_TAIL_SCAN_BYTES => {
                // Found a session end without its preceding start in this tail
                // window; expand up to MAX_TAIL_SCAN_BYTES.
                window = window.saturating_mul(4);
            }
            (None, Some(_)) if start > 0 => {
                anyhow::bail!(
                    "latest session in cryo.log {} exceeds the {MAX_TAIL_SCAN_BYTES}-byte tail scan limit",
                    display_path.display()
                );
            }
            (None, None) if start > 0 && clamped_window < MAX_TAIL_SCAN_BYTES => {
                window = window.saturating_mul(4);
            }
            _ => return Ok(None),
        }
    }
}

/// Read the most recent session from cryo.log, whether or not it has finished.
/// Returns from the last `SESSION_START` to EOF.
pub fn read_current_session(log_path: &Path) -> Result<Option<String>> {
    if !log_path.exists() {
        return Ok(None);
    }

    let contents = fs::read_to_string(log_path)?;
    Ok(current_session(&contents).map(str::to_owned))
}

pub(crate) fn current_session(contents: &str) -> Option<&str> {
    line_anchored_indices(contents, SESSION_START)
        .last()
        .map(|&start| &contents[start..])
}

/// Read the current (most recent) session from `cryo.log` by scanning from the
/// tail in growing chunks instead of loading the entire log history into memory.
pub(crate) fn read_current_session_tail(log_path: &Path) -> Option<String> {
    use std::io::{Read, Seek, SeekFrom};

    // Open non-following and non-blocking and require a regular file so a
    // planted FIFO or special file at `cryo.log` can never hang overview
    // discovery or `refresh()` (Round 79 P2-13).
    let mut opts = fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC);
    }
    let mut file = opts.open(log_path).ok()?;
    let meta = file.metadata().ok()?;
    if !meta.file_type().is_file() {
        return None;
    }
    let file_len = meta.len();
    if file_len == 0 {
        return None;
    }

    let mut window: u64 = 64 * 1024;
    loop {
        let start = file_len.saturating_sub(window);
        file.seek(SeekFrom::Start(start)).ok()?;
        let mut buf = Vec::with_capacity((file_len - start) as usize);
        file.read_to_end(&mut buf).ok()?;

        // When reading mid-file (`start > 0`), advance past the first newline so
        // we never split a multi-byte UTF-8 sequence and every matched delimiter
        // is genuinely line-anchored.
        let slice = if start > 0 {
            match buf.iter().position(|&b| b == b'\n') {
                Some(nl) => &buf[nl + 1..],
                None => &[][..],
            }
        } else {
            &buf[..]
        };

        let text = String::from_utf8_lossy(slice);
        if let Some(session) = current_session(&text) {
            return Some(session.to_owned());
        }
        if start == 0 {
            return None;
        }
        window = window.saturating_mul(4);
    }
}

/// Read the last `n` sessions from `cryo.log` as a single string, preserving
/// their `--- CRYO SESSION … ---` / `--- CRYO END ---` delimiters. If fewer
/// than `n` sessions exist, returns everything from the first session onwards.
/// Returns `None` for a missing or empty log, or `n == 0`.
pub fn read_recent_sessions(log_path: &Path, n: usize) -> Result<Option<String>> {
    if !log_path.exists() || n == 0 {
        return Ok(None);
    }
    let contents = fs::read_to_string(log_path)?;
    Ok(recent_sessions(&contents, n).map(str::to_owned))
}

pub(crate) fn recent_sessions(contents: &str, n: usize) -> Option<&str> {
    if n == 0 {
        return None;
    }
    let indices: Vec<usize> = line_anchored_indices(contents, SESSION_START);
    if indices.is_empty() {
        return None;
    }
    let start = indices[indices.len().saturating_sub(n)];
    Some(&contents[start..])
}

pub fn session_count(log_path: &Path) -> Result<u32> {
    if !log_path.exists() {
        return Ok(0);
    }
    let contents = fs::read_to_string(log_path)?;
    Ok(line_anchored_indices(&contents, SESSION_START).len() as u32)
}

/// Extract the most recent wake time from the log.
/// Scans the entire log backward so the value survives session restarts.
/// Returns the raw time string (e.g. "2026-03-01T09:00").
pub fn parse_latest_session_wake(log_path: &Path) -> Result<Option<String>> {
    if !log_path.exists() {
        return Ok(None);
    }
    let contents = fs::read_to_string(log_path)?;
    // Lines look like: [HH:MM:SS] hibernate: wake=2026-03-01T09:00, exit=0, ...
    for line in contents.lines().rev() {
        if let Some(pos) = line.find("hibernate: wake=") {
            let after = pos + "hibernate: wake=".len();
            if let Some(rest) = line.get(after..) {
                let wake = rest.split(',').next().unwrap_or("").trim();
                if !wake.is_empty() {
                    return Ok(Some(wake.to_string()));
                }
            }
        }
    }
    Ok(None)
}

/// Extract the plan-complete summary from the latest session, if any.
/// Matches lines like `[HH:MM:SS] hibernate: plan complete, exit=0, summary="..."`.
/// Returns `None` if the latest session did not end with plan completion.
pub fn parse_latest_session_plan_complete(log_path: &Path) -> Result<Option<String>> {
    Ok(read_current_session(log_path)?
        .as_deref()
        .and_then(session_plan_complete))
}

pub(crate) fn session_plan_complete(session: &str) -> Option<String> {
    for line in session.lines() {
        if !line.contains("hibernate: plan complete") {
            continue;
        }
        let summary = line
            .find("summary=\"")
            .and_then(|pos| line.get(pos + "summary=\"".len()..))
            .and_then(|rest| rest.rfind('"').map(|end| rest[..end].to_string()))
            .unwrap_or_default();
        return Some(summary);
    }
    None
}

/// Extract the hibernate summary from the current session, if any.
/// Matches both scheduled and plan-complete hibernate lines with
/// `summary="..."`.
pub fn parse_latest_session_summary(log_path: &Path) -> Result<Option<String>> {
    Ok(read_current_session(log_path)?
        .as_deref()
        .and_then(session_summary))
}

pub(crate) fn session_summary(session: &str) -> Option<String> {
    for line in session.lines().rev() {
        if !line.contains("hibernate:") {
            continue;
        }
        let summary = line
            .find("summary=\"")
            .and_then(|pos| line.get(pos + "summary=\"".len()..))
            .and_then(|rest| rest.rfind('"').map(|end| rest[..end].to_string()));
        if summary.is_some() {
            return summary;
        }
    }
    None
}

/// Extract the task line from the current session in cryo.log.
pub fn parse_latest_session_task(log_path: &Path) -> Result<Option<String>> {
    Ok(read_current_session(log_path)?
        .as_deref()
        .and_then(session_task))
}

pub(crate) fn session_task(session: &str) -> Option<String> {
    for line in session.lines() {
        if let Some(task) = line.strip_prefix("task: ") {
            return Some(task.to_string());
        }
    }
    None
}

/// Outcome of a completed session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionOutcome {
    Success,
    Failed,
    Interrupted,
}

#[derive(Debug, Clone, Copy)]
struct SessionOutcomeRule {
    markers: &'static [&'static str],
    outcome: SessionOutcome,
}

impl SessionOutcomeRule {
    fn matches(&self, block: &str) -> bool {
        self.markers.iter().any(|marker| block.contains(marker))
    }
}

const SESSION_OUTCOME_RULES: &[SessionOutcomeRule] = &[
    SessionOutcomeRule {
        markers: &["--- CRYO INTERRUPTED ---"],
        outcome: SessionOutcome::Interrupted,
    },
    SessionOutcomeRule {
        markers: &["quick exit detected", "agent exited without hibernate"],
        outcome: SessionOutcome::Failed,
    },
    SessionOutcomeRule {
        markers: &["hibernate:", "agent exited (code 0)"],
        outcome: SessionOutcome::Success,
    },
];

fn classify_session_outcome(block: &str) -> SessionOutcome {
    SESSION_OUTCOME_RULES
        .iter()
        .find(|rule| rule.matches(block))
        .map(|rule| rule.outcome)
        .unwrap_or(SessionOutcome::Failed)
}

/// Summary of a single session extracted from cryo.log.
#[derive(Debug, Clone)]
pub struct SessionSummary {
    pub session_number: u32,
    pub timestamp: NaiveDateTime,
    pub outcome: SessionOutcome,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DailyDigest {
    pub date: String,
    pub total_sessions: usize,
    pub failed_sessions: usize,
    pub latest_session: u32,
}

#[derive(Debug, Default)]
struct DailyDigestAccumulator {
    total_sessions: usize,
    failed_sessions: usize,
    latest_session: u32,
}

/// Summarize recent session activity by the local date recorded in `cryo.log`.
/// Results are newest day first. Missing or empty logs return an empty list.
pub fn daily_digests(log_path: &Path, max_days: usize) -> Result<Vec<DailyDigest>> {
    let contents = fs::read_to_string(log_path).or_else(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            Ok(String::new())
        } else {
            Err(e)
        }
    })?;
    Ok(digests_from_text(&contents, max_days))
}

pub(crate) fn digests_from_text(contents: &str, max_days: usize) -> Vec<DailyDigest> {
    let sessions = sessions_since(contents, NaiveDateTime::default());
    let mut by_date: BTreeMap<String, DailyDigestAccumulator> = BTreeMap::new();

    for session in sessions {
        let date = session.timestamp.date().format("%Y-%m-%d").to_string();
        let entry = by_date.entry(date).or_default();
        entry.total_sessions += 1;
        if matches!(
            session.outcome,
            SessionOutcome::Failed | SessionOutcome::Interrupted
        ) {
            entry.failed_sessions += 1;
        }
        entry.latest_session = entry.latest_session.max(session.session_number);
    }

    by_date
        .into_iter()
        .rev()
        .take(max_days)
        .map(|(date, acc)| DailyDigest {
            date,
            total_sessions: acc.total_sessions,
            failed_sessions: acc.failed_sessions,
            latest_session: acc.latest_session,
        })
        .collect()
}

/// Parse all sessions from `cryo.log` whose timestamp is >= `since`.
/// Returns a vec of session summaries sorted chronologically.
pub fn parse_sessions_since(log_path: &Path, since: NaiveDateTime) -> Result<Vec<SessionSummary>> {
    if !log_path.exists() {
        return Ok(Vec::new());
    }

    let contents = fs::read_to_string(log_path)?;
    Ok(sessions_since(&contents, since))
}

pub(crate) fn sessions_since(contents: &str, since: NaiveDateTime) -> Vec<SessionSummary> {
    let mut summaries = Vec::new();

    // Split into session blocks by finding line-anchored SESSION_START markers.
    let starts: Vec<usize> = line_anchored_indices(contents, SESSION_START);

    for (idx, &start) in starts.iter().enumerate() {
        let end = if idx + 1 < starts.len() {
            starts[idx + 1]
        } else {
            contents.len()
        };
        let block = &contents[start..end];

        // Parse header: "--- CRYO SESSION N | 2026-02-28T14:30:45Z ---"
        let header_line = block.lines().next().unwrap_or("");
        let (session_number, timestamp) = match parse_session_header(header_line) {
            Some(v) => v,
            None => continue,
        };

        if timestamp < since {
            continue;
        }

        summaries.push(SessionSummary {
            session_number,
            timestamp,
            outcome: classify_session_outcome(block),
        });
    }

    summaries.sort_by_key(|session| session.timestamp);
    summaries
}

/// Parse a session header line into (session_number, timestamp).
fn parse_session_header(line: &str) -> Option<(u32, NaiveDateTime)> {
    // "--- CRYO SESSION 3 | 2026-02-28T14:30:45Z ---"
    let after_prefix = line.strip_prefix(SESSION_START)?.trim_start();
    let parts: Vec<&str> = after_prefix.splitn(2, '|').collect();
    if parts.len() != 2 {
        return None;
    }
    let session_number: u32 = parts[0].trim().parse().ok()?;
    let ts_str = parts[1].trim().trim_end_matches("---").trim();
    // Session timestamps are local wall-clock time (`%Y-%m-%dT%H:%M:%S`).
    // Tolerate the legacy UTC form (trailing `Z`) written by older versions
    // by stripping the suffix before parsing.
    let ts_str = ts_str.strip_suffix('Z').unwrap_or(ts_str);
    let timestamp = chrono::NaiveDateTime::parse_from_str(ts_str, "%Y-%m-%dT%H:%M:%S").ok()?;
    Some((session_number, timestamp))
}

/// Event-based session logger. Only cryo writes to this log.
pub struct EventLogger {
    file: fs::File,
    finished: bool,
}

impl EventLogger {
    /// Begin a new session in the event log.
    pub fn begin(
        log_path: &Path,
        session_number: u32,
        task: &str,
        agent_cmd: &str,
        inbox_filenames: &[String],
    ) -> Result<Self, anyhow::Error> {
        let mut file = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(log_path)?;

        let now = chrono::Local::now().naive_local();
        writeln!(
            file,
            "--- CRYO SESSION {session_number} | {} ---",
            now.format("%Y-%m-%dT%H:%M:%S")
        )?;
        writeln!(file, "task: {}", sanitize_event(task))?;
        writeln!(file, "agent: {}", sanitize_event(agent_cmd))?;

        if inbox_filenames.is_empty() {
            writeln!(file, "inbox: 0 messages")?;
        } else {
            let sanitized: Vec<String> =
                inbox_filenames.iter().map(|f| sanitize_event(f)).collect();
            writeln!(
                file,
                "inbox: {} messages ({})",
                sanitized.len(),
                sanitized.join(", ")
            )?;
        }

        file.flush()?;
        Ok(Self {
            file,
            finished: false,
        })
    }

    /// Log a timestamped event.
    pub fn log_event(&mut self, event: &str) -> Result<(), anyhow::Error> {
        let now = chrono::Local::now().naive_local();
        writeln!(
            self.file,
            "[{}] {}",
            now.format("%H:%M:%S"),
            sanitize_event(event)
        )?;
        self.file.flush()?;
        Ok(())
    }

    /// Finish the session with a final event.
    pub fn finish(mut self, final_event: &str) -> Result<(), anyhow::Error> {
        self.log_event(final_event)?;
        writeln!(self.file, "{SESSION_END}")?;
        self.file.flush()?;
        self.finished = true;
        Ok(())
    }
}

impl Drop for EventLogger {
    fn drop(&mut self) {
        if !self.finished {
            let _ = writeln!(self.file, "--- CRYO INTERRUPTED ---");
        }
    }
}

#[cfg(test)]
#[path = "unit_tests/log.rs"]
mod tests;
