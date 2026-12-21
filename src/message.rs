// src/message.rs
use anyhow::{Context, Result};
use chrono::{Local, NaiveDateTime};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static MESSAGE_SEQ: AtomicU64 = AtomicU64::new(0);
#[derive(Debug, Clone)]
pub struct Message {
    pub from: String,
    pub subject: String,
    pub body: String,
    pub timestamp: NaiveDateTime,
    pub metadata: BTreeMap<String, String>,
    pub is_question: bool,
}

/// Create the messages directory structure: inbox/, outbox/, inbox/archive/.
pub fn ensure_dirs(dir: &Path) -> Result<()> {
    std::fs::create_dir_all(inbox_archive_dir(dir))?;
    std::fs::create_dir_all(message_box_dir(dir, "outbox"))?;
    Ok(())
}

/// Descriptor-anchored variant of [`ensure_dirs`] that creates `messages/`,
/// `messages/inbox/`, `messages/inbox/archive/`, and `messages/outbox/`
/// strictly through `dir_pin`'s retained directory descriptor, revalidating
/// ownership at each level so a concurrent same-path chamber replacement or
/// deletion can never be populated or recreated (Round 78 P2-1, P2-3).
pub fn ensure_dirs_in_pin(dir_pin: &crate::lifecycle::ChamberDirPin) -> Result<()> {
    dir_pin.verify("before initializing chamber message directories")?;
    let messages_pin = dir_pin.open_or_create_child_dir_pin("messages")?;
    dir_pin.verify_child_dir_pin(
        &messages_pin,
        "messages",
        "initializing chamber message directories",
    )?;
    let inbox_pin = messages_pin.open_or_create_child_dir_pin("inbox")?;
    messages_pin.verify_child_dir_pin(
        &inbox_pin,
        "inbox",
        "initializing chamber message directories",
    )?;
    let archive_pin = inbox_pin.open_or_create_child_dir_pin("archive")?;
    inbox_pin.verify_child_dir_pin(
        &archive_pin,
        "archive",
        "initializing chamber message directories",
    )?;
    let outbox_pin = messages_pin.open_or_create_child_dir_pin("outbox")?;
    messages_pin.verify_child_dir_pin(
        &outbox_pin,
        "outbox",
        "initializing chamber message directories",
    )?;
    dir_pin.verify("after initializing chamber message directories")?;
    Ok(())
}

/// Write a message to the given box (e.g. "inbox" or "outbox").
/// Returns the path of the written file.
pub fn write_message(dir: &Path, box_name: &str, msg: &Message) -> Result<PathBuf> {
    let box_dir = message_box_dir(dir, box_name);
    std::fs::create_dir_all(&box_dir)?;

    let ts = msg.timestamp.format("%Y-%m-%dT%H-%M-%S");
    let base = message_filename_base(msg);
    let filename = format!("{ts}_{}_{}.md", base.as_str(), unique_suffix());
    let path = box_dir.join(&filename);

    crate::persistence::write_durable(&path, message_to_markdown(msg))?;

    Ok(path)
}

/// Like [`write_message`], but anchored strictly to `dir_pin`'s retained
/// directory descriptor (`messages/<box_name>/<filename>`) so a deleted or
/// replaced chamber can never be recreated or mutated by a late commit
/// (Round 66 P1-3).
pub fn write_message_in_pinned_dir(
    dir_pin: &crate::lifecycle::ChamberDirPin,
    box_name: &str,
    msg: &Message,
) -> Result<PathBuf> {
    let messages_pin = dir_pin.open_or_create_child_dir_pin("messages")?;
    let box_pin = messages_pin.open_or_create_child_dir_pin(box_name)?;
    dir_pin.verify_child_dir_pin(&messages_pin, "messages", "before writing pinned message")?;
    messages_pin.verify_child_dir_pin(&box_pin, box_name, "before writing pinned message")?;

    let ts = msg.timestamp.format("%Y-%m-%dT%H-%M-%S");
    let base = message_filename_base(msg);
    let filename = format!("{ts}_{}_{}.md", base.as_str(), unique_suffix());
    let markdown = message_to_markdown(msg);
    let _ = box_pin.write_child_file_atomic_with_id(&filename, markdown.as_bytes(), 0o600)?;

    // Re-verify BOTH retained mailbox directory identities AFTER atomic
    // publication so a concurrent replacement of `messages/` or
    // `messages/<box_name>/` during staging/fsync cannot silently land the
    // message in a detached directory before receipt/cursor updates
    // (Round 71 P2-10).
    dir_pin.verify_child_dir_pin(&messages_pin, "messages", "after writing pinned message")?;
    messages_pin.verify_child_dir_pin(&box_pin, box_name, "after writing pinned message")?;

    Ok(box_pin.canonical_path().join(&filename))
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum MessageFilenameBase {
    Slug(String),
    Hash(String),
}

impl MessageFilenameBase {
    fn as_str(&self) -> &str {
        match self {
            Self::Slug(value) | Self::Hash(value) => value,
        }
    }
}

fn message_filename_base(msg: &Message) -> MessageFilenameBase {
    let slug = slugify(&msg.subject);
    // Leave room for the timestamp, unique suffix and staging extension on
    // filesystems with a 255-byte filename limit. Preserve the full subject
    // in frontmatter, including multibyte text.
    if slug.is_empty() || slug.len() > 128 {
        MessageFilenameBase::Hash(message_hash(msg))
    } else {
        MessageFilenameBase::Slug(slug)
    }
}

fn message_hash(msg: &Message) -> String {
    use std::hash::{Hash, Hasher};

    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    msg.body.hash(&mut hasher);
    msg.from.hash(&mut hasher);
    msg.subject.hash(&mut hasher);
    format!("{:08x}", hasher.finish() as u32)
}

fn unique_suffix() -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let seq = MESSAGE_SEQ.fetch_add(1, Ordering::Relaxed);
    format!("{nanos:032x}_{:08x}_{seq:04x}", std::process::id())
}

/// Read all unread messages from inbox/, sorted by filename (timestamp order).
/// Confirmed malformed `.md` files are quarantined into `messages/inbox/malformed/`
/// with an operator-visible diagnostic so they cannot accumulate or wedge recovery.
/// Transient filesystem read errors are never quarantined, and brand-new empty or
/// partially written frontmatter files (< 2s old) are skipped so a concurrent
/// non-atomic writer cannot have its file moved mid-write.
/// Returns (filename, Message) pairs.
pub fn read_inbox(dir: &Path) -> Result<Vec<(String, Message)>> {
    let inbox_dir = message_box_dir(dir, "inbox");
    let mut messages = Vec::new();
    let mut malformed = Vec::new();
    for file in list_message_files(&inbox_dir)? {
        let content = match std::fs::read_to_string(&file.path) {
            Ok(c) => c,
            Err(e) => {
                // Separate transient I/O errors from confirmed syntax errors:
                // never quarantine a file we couldn't even read.
                eprintln!(
                    "Warning: transient error reading inbox message {} (skipping without quarantine): {e}",
                    file.path.display()
                );
                continue;
            }
        };
        match parse_message_with_fallback(&content, file_mtime_fallback(&file.path)) {
            Ok(message) => messages.push((file.filename, message)),
            Err(e) => {
                if is_fresh_incomplete_file(&file.path, &content) {
                    continue;
                }
                eprintln!(
                    "Warning: quarantining malformed inbox message {}: {e}",
                    file.path.display()
                );
                malformed.push(file.filename);
            }
        }
    }
    if !malformed.is_empty() {
        let _ = move_messages(
            &inbox_dir,
            &inbox_dir.join("malformed"),
            &malformed,
            "quarantine malformed",
        );
    }
    Ok(messages)
}

/// Side-effect-free read of unread inbox messages. Never quarantines or moves
/// files on disk — intended for status/overview/API readers.
pub fn read_inbox_readonly(dir: &Path) -> Result<Vec<(String, Message)>> {
    read_message_dir(&message_box_dir(dir, "inbox"), "inbox message")
}

fn is_fresh_incomplete_file(path: &Path, content: &str) -> bool {
    let trimmed = content.trim();
    // Treat empty files and files that started writing YAML frontmatter (`---`)
    // without finishing the closing delimiter yet as potentially in-flight when
    // modified within the last 2 seconds.
    let looks_in_progress = trimmed.is_empty() || trimmed.starts_with("---");
    if !looks_in_progress {
        return false;
    }
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    meta.modified()
        .ok()
        .and_then(|m| m.elapsed().ok())
        .is_some_and(|age| age < std::time::Duration::from_secs(2))
}

/// Read-only list of valid (parseable) inbox filenames. Never moves files on
/// disk, so polling loops (e.g. the 100ms linger tick) cannot race with a
/// concurrent non-atomic writer, while still sharing `read_inbox`'s exact
/// validity rule so malformed files never wedge `cryo-agent hibernate`.
/// Files experiencing transient I/O errors are retained so the daemon retries
/// instead of treating unreadable mail as absent.
pub fn list_valid_inbox(dir: &Path) -> Result<Vec<String>> {
    let inbox_dir = message_box_dir(dir, "inbox");
    let mut valid = Vec::new();
    for file in list_message_files(&inbox_dir)? {
        match std::fs::read_to_string(&file.path) {
            Ok(content) => {
                if parse_message_with_fallback(&content, file_mtime_fallback(&file.path)).is_ok()
                    || is_fresh_incomplete_file(&file.path, &content)
                {
                    valid.push(file.filename);
                }
            }
            Err(_) => {
                // Transient I/O failure: fail conservative so the daemon does
                // not mistake unreadable mail for an empty inbox.
                valid.push(file.filename);
            }
        }
    }
    Ok(valid)
}

/// List inbox filenames without parsing message bodies.
pub fn list_inbox(dir: &Path) -> Result<Vec<String>> {
    Ok(list_message_files(&message_box_dir(dir, "inbox"))?
        .into_iter()
        .map(|file| file.filename)
        .collect())
}

/// Read all messages from outbox/, sorted by filename (timestamp order).
pub fn read_outbox(dir: &Path) -> Result<Vec<(String, Message)>> {
    read_message_dir(&message_box_dir(dir, "outbox"), "message")
}

/// Read all archived inbox messages from inbox/archive/, sorted by filename.
pub fn read_inbox_archive(dir: &Path) -> Result<Vec<(String, Message)>> {
    read_message_dir(&inbox_archive_dir(dir), "archived message")
}

/// Read all archived outbox messages from outbox/archive/, sorted by filename.
pub fn read_outbox_archive(dir: &Path) -> Result<Vec<(String, Message)>> {
    read_message_dir(
        &message_box_dir(dir, "outbox").join("archive"),
        "archived message",
    )
}

/// Read all permanently failed outbox messages from outbox/failed/, sorted by filename.
pub fn read_outbox_failed(dir: &Path) -> Result<Vec<(String, Message)>> {
    read_message_dir(
        &message_box_dir(dir, "outbox").join("failed"),
        "failed message",
    )
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct MessageFile {
    pub(crate) filename: String,
    pub(crate) path: PathBuf,
}

pub(crate) fn list_message_files(message_dir: &Path) -> Result<Vec<MessageFile>> {
    if !message_dir.exists() {
        return Ok(Vec::new());
    }

    let mut files: Vec<_> = std::fs::read_dir(message_dir)?
        .filter_map(|entry| entry.ok())
        .filter(|entry| {
            // Skip dot-prefixed files (staging temps, hidden files) so a
            // half-written message is never listed as deliverable.
            !entry.file_name().to_string_lossy().starts_with('.')
                && entry.path().extension().is_some_and(|ext| ext == "md")
                && entry.file_type().is_ok_and(|file_type| file_type.is_file())
        })
        .map(|entry| MessageFile {
            filename: entry.file_name().to_string_lossy().to_string(),
            path: entry.path(),
        })
        .collect();

    files.sort_by(|left, right| left.filename.cmp(&right.filename));
    Ok(files)
}

fn read_message_dir(message_dir: &Path, malformed_label: &str) -> Result<Vec<(String, Message)>> {
    let mut messages = Vec::new();
    for file in list_message_files(message_dir)? {
        match parse_message_file(&file.path) {
            Ok(message) => messages.push((file.filename, message)),
            Err(e) => {
                eprintln!(
                    "Warning: skipping malformed {malformed_label} {}: {e}",
                    file.path.display()
                );
            }
        }
    }
    Ok(messages)
}

pub fn format_inbox(messages: &[(String, Message)]) -> String {
    if messages.is_empty() {
        return "No messages.\n".to_string();
    }
    let mut body = String::new();
    for (filename, msg) in messages {
        body.push_str(&format!("--- {filename} ---\n"));
        if !msg.from.is_empty() {
            body.push_str(&format!("From: {}\n", msg.from));
        }
        if !msg.subject.is_empty() {
            body.push_str(&format!("Subject: {}\n", msg.subject));
        }
        body.push('\n');
        body.push_str(&msg.body);
        body.push('\n');
        body.push('\n');
    }
    body
}

/// Move processed messages from inbox/ to inbox/archive/.
pub fn archive_messages(dir: &Path, filenames: &[String]) -> Result<()> {
    move_messages(
        &message_box_dir(dir, "inbox"),
        &inbox_archive_dir(dir),
        filenames,
        "archive",
    )
}

fn move_messages(
    source_dir: &Path,
    destination_dir: &Path,
    filenames: &[String],
    action: &str,
) -> Result<()> {
    std::fs::create_dir_all(destination_dir)?;

    for filename in filenames {
        let src = source_dir.join(filename);
        let dst = destination_dir.join(filename);
        if src.exists() {
            std::fs::File::open(&src)?.sync_all()?;
            std::fs::rename(&src, &dst)
                .with_context(|| format!("Failed to {action} {filename}"))?;
        }
    }
    std::fs::File::open(destination_dir)?.sync_all()?;
    if source_dir.exists() {
        std::fs::File::open(source_dir)?.sync_all()?;
    }
    Ok(())
}

fn message_box_dir(dir: &Path, box_name: &str) -> PathBuf {
    dir.join("messages").join(box_name)
}

fn inbox_archive_dir(dir: &Path) -> PathBuf {
    message_box_dir(dir, "inbox").join("archive")
}

/// Force a frontmatter header value onto a single line. A `\n`/`\r` in `from`
/// or `subject` would otherwise inject extra frontmatter lines; a later `from:`
/// line overrides the earlier one and forges the sender identity (which drives
/// the agent/daemon/human distinction and the question badge). Collapsing to a
/// space and trimming guarantees a header value can never open a new line.
fn sanitize_header(value: &str) -> String {
    value.replace(['\r', '\n'], " ").trim().to_string()
}

/// Render a message as markdown with frontmatter.
pub fn message_to_markdown(msg: &Message) -> String {
    let mut lines = Vec::new();
    lines.push("---".to_string());
    lines.push(format!("from: {}", sanitize_header(&msg.from)));
    lines.push(format!("subject: {}", sanitize_header(&msg.subject)));
    lines.push(format!(
        "timestamp: {}",
        msg.timestamp.format("%Y-%m-%dT%H:%M:%S")
    ));
    if msg.is_question {
        lines.push("question: true".to_string());
    }
    for (key, value) in &msg.metadata {
        let clean_key = sanitize_header(key).replace(':', "");
        if clean_key.is_empty() {
            continue;
        }
        lines.push(format!("{clean_key}: {}", sanitize_header(value)));
    }
    lines.push("---".to_string());
    lines.push(String::new());
    lines.push(msg.body.clone());
    lines.push(String::new());
    lines.join("\n")
}

/// Parse a markdown message with frontmatter.
pub fn parse_message(content: &str) -> Result<Message> {
    // Content-only helper: no file context, so the timestamp fallback is a
    // fixed epoch — stable across reads, never "now" (a per-read value would
    // make an old message resurface as new on every refetch). File-based
    // readers must use [`parse_message_file`], whose fallback is the file's
    // mtime.
    parse_message_with_fallback(content, NaiveDateTime::default())
}

/// Parse a message file, falling back to the file's modification time when
/// the frontmatter lacks a timestamp or its format is unrecognized. The
/// fallback is stable per file, so the same message always displays at the
/// same time — unlike [`parse_message`], which has no file to ask.
pub fn parse_message_file(path: &Path) -> Result<Message> {
    let content = std::fs::read_to_string(path)
        .with_context(|| format!("Failed to read {}", path.display()))?;
    parse_message_with_fallback(&content, file_mtime_fallback(path))
}

/// The file's modification time as the message timestamp fallback; the UNIX
/// epoch if even the metadata is unavailable. Never "now".
fn file_mtime_fallback(path: &Path) -> NaiveDateTime {
    match std::fs::metadata(path).and_then(|m| m.modified()) {
        Ok(time) => {
            let dt: chrono::DateTime<Local> = time.into();
            dt.naive_local()
        }
        Err(_) => NaiveDateTime::default(),
    }
}

pub(crate) fn parse_message_with_fallback(
    content: &str,
    fallback: NaiveDateTime,
) -> Result<Message> {
    let content = content.trim();
    let sections = split_message_markdown(content)?;
    let fields = parse_frontmatter_fields(sections.frontmatter, fallback);

    Ok(Message {
        from: fields.from,
        subject: fields.subject,
        body: sections.body.to_string(),
        timestamp: fields.timestamp,
        metadata: fields.metadata,
        is_question: fields.is_question,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct MessageMarkdownSections<'a> {
    frontmatter: &'a str,
    body: &'a str,
}

fn split_message_markdown(content: &str) -> Result<MessageMarkdownSections<'_>> {
    let content = content.trim();
    if !content.starts_with("---") {
        anyhow::bail!("Message missing frontmatter delimiter");
    }

    let rest = &content[3..];
    let end = rest
        .find("\n---")
        .context("Message missing closing frontmatter delimiter")?;

    Ok(MessageMarkdownSections {
        frontmatter: &rest[..end],
        body: rest[end + 4..].trim(),
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct FrontmatterFields {
    from: String,
    subject: String,
    timestamp: NaiveDateTime,
    metadata: BTreeMap<String, String>,
    is_question: bool,
}

fn parse_frontmatter_fields(
    frontmatter: &str,
    fallback_timestamp: NaiveDateTime,
) -> FrontmatterFields {
    let mut fields = FrontmatterFields {
        from: String::new(),
        subject: String::new(),
        timestamp: fallback_timestamp,
        metadata: BTreeMap::new(),
        is_question: false,
    };

    for line in frontmatter.lines() {
        match parse_frontmatter_line(line) {
            FrontmatterLine::From(value) => fields.from = value,
            FrontmatterLine::Subject(value) => fields.subject = value,
            FrontmatterLine::Timestamp(value) => {
                // Canonical form is `%Y-%m-%dT%H:%M:%S`, but older records
                // used `%Y-%m-%dT%H-%M-%S` (dashes, matching the
                // filename style). Accept both, so old archive messages keep
                // their true time instead of falling back to `now` and
                // resurfacing as "new" on every refetch.
                if let Ok(ts) = NaiveDateTime::parse_from_str(&value, "%Y-%m-%dT%H:%M:%S") {
                    fields.timestamp = ts;
                } else if let Ok(ts) = NaiveDateTime::parse_from_str(&value, "%Y-%m-%dT%H-%M-%S") {
                    fields.timestamp = ts;
                }
            }
            FrontmatterLine::Question(value) => fields.is_question = value,
            FrontmatterLine::Metadata { key, value } => {
                fields.metadata.insert(key, value);
            }
            FrontmatterLine::Skip => {}
        }
    }

    fields
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum FrontmatterLine {
    From(String),
    Subject(String),
    Timestamp(String),
    Question(bool),
    Metadata { key: String, value: String },
    Skip,
}

fn parse_frontmatter_line(line: &str) -> FrontmatterLine {
    let line = line.trim();
    let Some((key, value)) = line.split_once(':') else {
        return FrontmatterLine::Skip;
    };

    let key = key.trim();
    let value = value.trim().to_string();
    match key {
        "" => FrontmatterLine::Skip,
        "from" => FrontmatterLine::From(value),
        "subject" => FrontmatterLine::Subject(value),
        "timestamp" => FrontmatterLine::Timestamp(value),
        "question" => FrontmatterLine::Question(value.eq_ignore_ascii_case("true")),
        _ => FrontmatterLine::Metadata {
            key: key.to_string(),
            value,
        },
    }
}

/// Parse a message directly from raw UTF-8 bytes with a fallback timestamp
/// (e.g. when reading messages through a pinned directory).
pub fn parse_message_bytes_with_fallback(
    bytes: &[u8],
    fallback_timestamp: NaiveDateTime,
) -> Result<Message> {
    let content = std::str::from_utf8(bytes).context("message is not valid UTF-8")?;
    parse_message_with_fallback(content, fallback_timestamp)
}

fn slugify(text: &str) -> String {
    text.to_lowercase()
        .chars()
        .map(slug_char)
        .collect::<String>()
        .trim_matches('-')
        .to_string()
}

fn slug_char(c: char) -> char {
    match c.is_alphanumeric() {
        true => c,
        false => '-',
    }
}

#[cfg(test)]
#[path = "unit_tests/message.rs"]
mod tests;
