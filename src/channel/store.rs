use anyhow::Result;
use chrono::Local;
use std::collections::BTreeMap;
use std::path::PathBuf;

use crate::channel::MessageChannel;
use crate::message::{self, Message};

/// Local filesystem-backed message store. Reads from `messages/inbox/` and
/// writes to `messages/outbox/`.
type PageRow = (String, String, Message);

pub struct MessageStore {
    dir: PathBuf,
}

impl MessageStore {
    pub fn new(dir: PathBuf) -> Self {
        Self { dir }
    }

    pub fn ensure_dirs(&self) -> Result<()> {
        message::ensure_dirs(&self.dir)
    }

    pub fn ensure_dirs_in_pin(dir_pin: &crate::lifecycle::ChamberDirPin) -> Result<()> {
        message::ensure_dirs_in_pin(dir_pin)
    }

    /// Publish an inbox message strictly anchored to a pinned chamber directory
    /// descriptor so concurrent deletion or directory replacement can never
    /// recreate or redirect mailbox writes (Round 79 P3-4).
    pub fn write_inbox_in_pin(
        dir_pin: &crate::lifecycle::ChamberDirPin,
        msg: &Message,
    ) -> Result<PathBuf> {
        Self::send_in_pin(dir_pin, "inbox", msg)
    }

    /// Publish an outbox message strictly anchored to a pinned chamber
    /// directory descriptor (Round 79 P3-4).
    pub fn write_outbox_in_pin(
        dir_pin: &crate::lifecycle::ChamberDirPin,
        msg: &Message,
    ) -> Result<PathBuf> {
        Self::send_in_pin(dir_pin, "outbox", msg)
    }

    pub fn send_in_pin(
        dir_pin: &crate::lifecycle::ChamberDirPin,
        box_name: &str,
        msg: &Message,
    ) -> Result<PathBuf> {
        message::write_message_in_pinned_dir(dir_pin, box_name, msg)
    }

    /// Parse a single mailbox Markdown file through `MessageStore` so callers
    /// outside `crate::message` compose mailbox reads through the store API
    /// (Round 80 P3-1).
    pub fn parse_message_file(path: &std::path::Path) -> Result<Message> {
        message::parse_message_file(path)
    }

    /// Scan `messages/inbox/` and `messages/inbox/archive/` strictly relative
    /// to `dir_pin` for a regular `.md` message matching `predicate`,
    /// propagating directory verification, enumeration, and non-oversize read
    /// errors. When `sync_fn` is supplied, durably syncs the containing pinned
    /// mailbox directory and revalidates the directory chain and matched file
    /// identity before confirming receipt (Round 77 P2-6, Round 80 P3-1).
    pub fn find_inbox_receipt_in_pin<F, S>(
        dir_pin: &crate::lifecycle::ChamberDirPin,
        max_bytes: u64,
        sync_fn: Option<S>,
        predicate: F,
    ) -> Result<Option<PathBuf>>
    where
        F: FnMut(&Message) -> bool,
        S: Fn(&crate::lifecycle::ChamberDirPin) -> Result<()>,
    {
        Ok(
            Self::find_mailbox_receipt_in_pin(dir_pin, "inbox", max_bytes, sync_fn, predicate)?
                .map(|(path, _)| path),
        )
    }

    /// Scan `messages/outbox/` and `messages/outbox/archive/` strictly relative
    /// to `dir_pin` for a regular `.md` message matching `predicate`,
    /// propagating directory verification, enumeration, and non-oversize read
    /// errors. When `sync_fn` is supplied, durably syncs the containing pinned
    /// mailbox directory and revalidates the directory chain and matched file
    /// identity before confirming receipt (Round 84 P2-6, P2-7).
    pub fn find_outbox_receipt_in_pin<F, S>(
        dir_pin: &crate::lifecycle::ChamberDirPin,
        max_bytes: u64,
        sync_fn: Option<S>,
        predicate: F,
    ) -> Result<Option<(PathBuf, Message)>>
    where
        F: FnMut(&Message) -> bool,
        S: Fn(&crate::lifecycle::ChamberDirPin) -> Result<()>,
    {
        Self::find_mailbox_receipt_in_pin(dir_pin, "outbox", max_bytes, sync_fn, predicate)
    }

    fn find_mailbox_receipt_in_pin<F, S>(
        dir_pin: &crate::lifecycle::ChamberDirPin,
        box_name: &str,
        max_bytes: u64,
        sync_fn: Option<S>,
        mut predicate: F,
    ) -> Result<Option<(PathBuf, Message)>>
    where
        F: FnMut(&Message) -> bool,
        S: Fn(&crate::lifecycle::ChamberDirPin) -> Result<()>,
    {
        let stage = format!("checking pinned {box_name} receipt");
        let after_sync_stage = format!("after syncing pinned {box_name} receipt");
        let Some(messages_pin) = dir_pin.open_existing_child_dir_pin("messages")? else {
            return Ok(None);
        };
        dir_pin.verify_child_dir_pin(&messages_pin, "messages", &stage)?;
        let Some(box_pin) = messages_pin.open_existing_child_dir_pin(box_name)? else {
            return Ok(None);
        };
        messages_pin.verify_child_dir_pin(&box_pin, box_name, &stage)?;

        let fallback_ts = chrono::NaiveDateTime::default();
        type ReceiptMatch = (String, Option<(u64, u64)>, Message);
        let find_match = |dir: &crate::lifecycle::ChamberDirPin,
                          pred: &mut F|
         -> Result<Option<ReceiptMatch>> {
            for name in dir.list_md_filenames()? {
                let (bytes, file_id) = match dir
                    .read_child_file_with_id_and_mode_bounded(&name, max_bytes)
                {
                    Ok(Some((bytes, file_id, _))) => (bytes, file_id),
                    Ok(None) => continue,
                    Err(err) if err.is::<crate::lifecycle::ChildFileTooLargeError>() => continue,
                    Err(err) => return Err(err),
                };
                if let Ok(msg) = message::parse_message_bytes_with_fallback(&bytes, fallback_ts) {
                    if pred(&msg) {
                        return Ok(Some((name, file_id, msg)));
                    }
                }
            }
            Ok(None)
        };

        enum ConfirmOutcome {
            Confirmed(PathBuf, Message),
            Vanished,
            ChangedInPlace,
        }

        let confirm_synced = |dir: &crate::lifecycle::ChamberDirPin,
                              name: &str,
                              expected_id: Option<(u64, u64)>,
                              msg: Message,
                              is_archive: bool,
                              pred: &mut F|
         -> Result<ConfirmOutcome> {
            if let Some(ref sync) = sync_fn {
                sync(dir)?;
                dir_pin.verify_child_dir_pin(&messages_pin, "messages", &after_sync_stage)?;
                messages_pin.verify_child_dir_pin(&box_pin, box_name, &after_sync_stage)?;
                if is_archive {
                    box_pin.verify_child_dir_pin(dir, "archive", &after_sync_stage)?;
                }
                let Some((current_bytes, current_id, _)) =
                    dir.read_child_file_with_id_and_mode_bounded(name, max_bytes)?
                else {
                    return Ok(ConfirmOutcome::Vanished);
                };
                if current_id != expected_id {
                    return Ok(ConfirmOutcome::ChangedInPlace);
                }
                // Re-parse the post-sync bytes and re-verify the receipt
                // predicate so an in-place rewrite preserving `(dev, ino)` can
                // never confirm a stale pre-sync receipt (Round 85 P2-11).
                let Ok(reparsed) =
                    message::parse_message_bytes_with_fallback(&current_bytes, fallback_ts)
                else {
                    return Ok(ConfirmOutcome::ChangedInPlace);
                };
                if !pred(&reparsed) {
                    return Ok(ConfirmOutcome::ChangedInPlace);
                }
                return Ok(ConfirmOutcome::Confirmed(
                    dir.canonical_path().join(name),
                    reparsed,
                ));
            }
            Ok(ConfirmOutcome::Confirmed(
                dir.canonical_path().join(name),
                msg,
            ))
        };

        for attempt in 0..2 {
            let mut saw_in_place_change = false;
            if let Some((name, file_id, msg)) = find_match(&box_pin, &mut predicate)? {
                match confirm_synced(&box_pin, &name, file_id, msg, false, &mut predicate)? {
                    ConfirmOutcome::Confirmed(path, confirmed_msg) => {
                        return Ok(Some((path, confirmed_msg)));
                    }
                    ConfirmOutcome::ChangedInPlace => {
                        saw_in_place_change = true;
                    }
                    ConfirmOutcome::Vanished => {
                        // Receipt may have been archived concurrently before sync
                        // revalidation; fall through to verify + sync `<box>/archive/`.
                    }
                }
            }
            if !saw_in_place_change {
                if let Some(archive_pin) = box_pin.open_existing_child_dir_pin("archive")? {
                    box_pin.verify_child_dir_pin(
                        &archive_pin,
                        "archive",
                        &format!("checking pinned {box_name} archive receipt"),
                    )?;
                    if let Some((name, file_id, msg)) = find_match(&archive_pin, &mut predicate)? {
                        match confirm_synced(
                            &archive_pin,
                            &name,
                            file_id,
                            msg,
                            true,
                            &mut predicate,
                        )? {
                            ConfirmOutcome::Confirmed(path, confirmed_msg) => {
                                return Ok(Some((path, confirmed_msg)));
                            }
                            ConfirmOutcome::ChangedInPlace => {
                                saw_in_place_change = true;
                            }
                            ConfirmOutcome::Vanished => {}
                        }
                    }
                }
            }
            if !saw_in_place_change {
                return Ok(None);
            }
            if attempt == 1 {
                anyhow::bail!(
                    "{box_name} receipt file changed concurrently during durability confirmation"
                );
            }
        }
        Ok(None)
    }

    pub fn list_inbox_filenames(&self) -> Result<Vec<String>> {
        message::list_inbox(&self.dir)
    }

    pub fn read_inbox_named(&self) -> Result<Vec<(String, Message)>> {
        message::read_inbox(&self.dir)
    }

    pub fn read_inbox_readonly_named(&self) -> Result<Vec<(String, Message)>> {
        message::read_inbox_readonly(&self.dir)
    }

    pub fn read_inbox_archive_named(&self) -> Result<Vec<(String, Message)>> {
        message::read_inbox_archive(&self.dir)
    }

    pub fn read_outbox_named(&self) -> Result<Vec<(String, Message)>> {
        message::read_outbox(&self.dir)
    }

    pub fn read_outbox_archive_named(&self) -> Result<Vec<(String, Message)>> {
        message::read_outbox_archive(&self.dir)
    }

    pub fn read_outbox_failed_named(&self) -> Result<Vec<(String, Message)>> {
        message::read_outbox_failed(&self.dir)
    }

    pub fn read_and_archive_inbox(&self) -> Result<Vec<(String, Message)>> {
        let messages = self.read_inbox_named()?;
        if messages.is_empty() {
            return Ok(messages);
        }

        let filenames: Vec<String> = messages.iter().map(|(name, _)| name.clone()).collect();
        self.archive_inbox(&filenames)?;
        Ok(messages)
    }

    pub fn archive_inbox(&self, filenames: &[String]) -> Result<()> {
        message::archive_messages(&self.dir, filenames)
    }

    /// Resolve an archive-stable mailbox id without allowing path traversal.
    pub fn get(&self, id: &str) -> Result<Message> {
        let (mailbox, name) = id
            .split_once('/')
            .ok_or_else(|| anyhow::anyhow!("Invalid message id"))?;
        anyhow::ensure!(
            matches!(mailbox, "inbox" | "outbox")
                && !name.starts_with('.')
                && !name.contains(['/', '\\'])
                && name.ends_with(".md"),
            "Invalid message id"
        );
        for folder in [
            mailbox.to_string(),
            format!("{mailbox}/archive"),
            format!("{mailbox}/failed"),
        ] {
            let path = self.dir.join("messages").join(folder).join(name);
            if path.exists() {
                let root = self.dir.join("messages").canonicalize()?;
                anyhow::ensure!(
                    path.canonicalize()?.starts_with(root),
                    "Message escapes mailbox"
                );
                return message::parse_message_file(&path);
            }
        }
        anyhow::bail!("Message not found")
    }

    /// Historical context must never expose inbox work that has not been claimed.
    pub fn history_named(&self) -> Result<Vec<(String, Message)>> {
        let mut all = Vec::new();
        for (mailbox, rows) in [
            ("inbox", self.read_inbox_archive_named()?),
            ("outbox", self.read_outbox_named()?),
            ("outbox", self.read_outbox_archive_named()?),
            ("outbox", self.read_outbox_failed_named()?),
        ] {
            all.extend(
                rows.into_iter()
                    .map(|(name, msg)| (format!("{mailbox}/{name}"), msg)),
            );
        }
        all.sort_by(|a, b| a.1.timestamp.cmp(&b.1.timestamp).then(a.0.cmp(&b.0)));
        Ok(all)
    }

    /// Render stored links as chamber-local paths for an agent reading files.
    pub fn agent_body(&self, body: &str) -> String {
        let id = crate::hub::discovery::encode_id(&self.dir);
        body.replace(
            &format!("/api/chambers/{id}/files/"),
            "messages/attachments/",
        )
    }

    pub fn thread_context(&self, root: &str, claimed: &[String]) -> Result<String> {
        let parent = self.get(root)?;
        let mut text = format!(
            "Thread: {root}\nParent from {}:\n{}\n",
            parent.from,
            self.agent_body(&parent.body)
        );
        // ponytail: scan on explicit thread reads; add an index if large histories make this slow.
        for (id, msg) in self.history_named()? {
            if id
                .strip_prefix("inbox/")
                .is_some_and(|name| claimed.iter().any(|f| f == name))
            {
                continue;
            }
            if msg.metadata.get("thread_id").map(String::as_str) == Some(root) {
                text.push_str(&format!("\n{}: {}\n", msg.from, self.agent_body(&msg.body)));
            }
        }
        Ok(text)
    }

    pub fn send_in(&self, msg: &Message) -> Result<PathBuf> {
        self.write_message("inbox", msg)
    }

    pub fn send_out(&self, msg: &Message) -> Result<PathBuf> {
        self.write_message("outbox", msg)
    }

    fn write_message(&self, box_name: &str, msg: &Message) -> Result<PathBuf> {
        self.ensure_dirs()?;
        message::write_message(&self.dir, box_name, msg)
    }
}

impl MessageChannel for MessageStore {
    fn read_inbox(&self) -> Result<Vec<Message>> {
        let inbox = self.read_inbox_named()?;
        Ok(inbox.into_iter().map(|(_, msg)| msg).collect())
    }

    fn post_reply(&self, body: &str) -> Result<()> {
        let msg = Message {
            from: "cryochamber".to_string(),
            subject: "Session Reply".to_string(),
            body: body.to_string(),
            timestamp: Local::now().naive_local(),
            metadata: BTreeMap::new(),
            is_question: false,
        };
        self.send_out(&msg)?;
        Ok(())
    }
}

impl MessageStore {
    /// Page by immutable mailbox filename, whose prefix is the persisted send
    /// timestamp. Archive moves preserve the cursor. Bodies outside this window
    /// are never opened; legacy nonstandard names retain lexical ordering.
    pub(crate) fn page(
        &self,
        before: Option<&str>,
        limit: usize,
    ) -> Result<(Vec<PageRow>, Option<String>)> {
        let mut files = std::collections::BTreeMap::new();
        for source in [
            "inbox",
            "inbox/archive",
            "outbox",
            "outbox/archive",
            "outbox/failed",
        ] {
            let top = source.split('/').next().unwrap();
            for file in message::list_message_files(&self.dir.join("messages").join(source))? {
                let cursor = format!("{}|{top}", file.filename);
                if before.is_none_or(|before| cursor.as_str() < before) {
                    files.insert(cursor, (source.to_string(), file));
                }
            }
        }
        let mut page = Vec::new();
        let mut next = None;
        let mut files = files.into_iter().rev().peekable();
        while let Some((cursor, (source, file))) = files.next() {
            // An inbox claim can move the file after listing. Also resolve legacy
            // outbox history for previously archived or failed messages.
            let parsed = message::parse_message_file(&file.path).or_else(|error| {
                if source.contains('/') {
                    return Err(error);
                }
                let base = self.dir.join("messages").join(&source);
                message::parse_message_file(&base.join("archive").join(&file.filename)).or_else(
                    |_| message::parse_message_file(&base.join("failed").join(&file.filename)),
                )
            });
            match parsed {
                Ok(msg) => page.push((source, file.filename, msg)),
                Err(error) => {
                    eprintln!("Skipping message while paging: {error}");
                    continue;
                }
            }
            if page.len() == limit {
                if files.peek().is_some() {
                    next = Some(cursor);
                }
                break;
            }
        }
        page.reverse();
        Ok((page, next))
    }
}
