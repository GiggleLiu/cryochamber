use anyhow::Result;
use chrono::NaiveDateTime;
use std::path::Path;

pub(super) trait SessionEffects {
    fn claim_inbox_batch(&mut self) -> Result<Vec<(String, crate::message::Message)>>;
    fn read_inbox_archive(&self) -> Result<Vec<(String, crate::message::Message)>>;
    fn read_outbox(&self) -> Result<Vec<(String, crate::message::Message)>>;
    fn read_outbox_archive(&self) -> Result<Vec<(String, crate::message::Message)>>;
    fn write_reply(
        &mut self,
        author: ReplyAuthor,
        text: &str,
        timestamp: NaiveDateTime,
        is_question: bool,
    ) -> Result<()>;
    fn request_call(
        &mut self,
        subject: &str,
        brief: &str,
        files: &[String],
        urgency: crate::call_request::CallUrgency,
        timestamp: NaiveDateTime,
    ) -> Result<crate::call_request::CallRequest>;
    fn todo_add(&mut self, text: &str, at: &str) -> Result<u32>;
    fn todo_add_with_op_id(&mut self, text: &str, at: &str, op_id: Option<&str>) -> Result<u32> {
        let _ = op_id;
        self.todo_add(text, at)
    }
    fn todo_done(&mut self, id: u32) -> Result<()>;
    fn todo_remove(&mut self, id: u32) -> Result<()>;
    fn todo_list(&mut self) -> Result<String>;
    /// Returns true iff at least one pending TODO has an `at` time parseable
    /// by the daemon wake-time format. Used to reject hibernate attempts that
    /// would leave the chamber without a scheduled next wake.
    fn has_pending_todo_with_valid_wake(&self) -> bool;
    /// True when unread files exist in `messages/inbox/`. Fails open to
    /// `false` (quiet) so an I/O error degrades to today's behavior
    /// (hibernate accepted) instead of wedging the agent in refusal.
    fn has_unread_inbox(&self) -> bool;
    /// Earliest pending (not done, not claimed) TODO wake time, if any.
    /// Fails open to `None` for the same reason as `has_unread_inbox`.
    fn next_valid_todo_wake(&self) -> Option<chrono::NaiveDateTime>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ReplyAuthor {
    Agent,
    Daemon,
}

impl ReplyAuthor {
    fn from(self) -> &'static str {
        match self {
            Self::Agent => "agent",
            Self::Daemon => "cryochamber",
        }
    }

    fn subject(self) -> &'static str {
        match self {
            Self::Agent => "Reply",
            Self::Daemon => "Daemon Reply",
        }
    }
}

pub(super) struct FsSessionEffects<'a> {
    dir: &'a Path,
    thread: Option<String>,
}

impl<'a> FsSessionEffects<'a> {
    pub(super) fn new(dir: &'a Path) -> Self {
        Self { dir, thread: None }
    }

    fn message_store(&self) -> crate::channel::store::MessageStore {
        crate::channel::store::MessageStore::new(self.dir.to_path_buf())
    }

    fn dialog_rows(
        &self,
        mailbox: &str,
        mut rows: Vec<(String, crate::message::Message)>,
    ) -> Vec<(String, crate::message::Message)> {
        if let Some(thread) = &self.thread {
            rows.retain(|(name, msg)| {
                msg.metadata.get("thread_id") == Some(thread)
                    || format!("{mailbox}/{name}") == *thread
            });
        }
        for (_, msg) in &mut rows {
            msg.body = self.message_store().agent_body(&msg.body);
        }
        rows
    }

    fn todo_file(&self) -> crate::todo::TodoFile {
        crate::todo::TodoFile::new(self.dir.join("todo.json"))
    }
}

impl SessionEffects for FsSessionEffects<'_> {
    fn claim_inbox_batch(&mut self) -> Result<Vec<(String, crate::message::Message)>> {
        let messages = super::inbox::claim(self.dir)?;
        if let Some((_, msg)) = messages.first() {
            self.thread = msg.metadata.get("thread_id").cloned();
        }
        Ok(messages)
    }

    fn read_inbox_archive(&self) -> Result<Vec<(String, crate::message::Message)>> {
        Ok(self.dialog_rows("inbox", self.message_store().read_inbox_archive_named()?))
    }

    fn read_outbox(&self) -> Result<Vec<(String, crate::message::Message)>> {
        Ok(self.dialog_rows("outbox", self.message_store().read_outbox_named()?))
    }

    fn read_outbox_archive(&self) -> Result<Vec<(String, crate::message::Message)>> {
        Ok(self.dialog_rows("outbox", self.message_store().read_outbox_archive_named()?))
    }

    fn write_reply(
        &mut self,
        author: ReplyAuthor,
        text: &str,
        timestamp: NaiveDateTime,
        is_question: bool,
    ) -> Result<()> {
        let msg = crate::message::Message {
            from: author.from().to_string(),
            subject: author.subject().to_string(),
            body: text.to_string(),
            timestamp,
            metadata: self
                .thread
                .iter()
                .map(|id| ("thread_id".into(), id.clone()))
                .collect(),
            is_question,
        };
        super::inbox::send(self.dir, msg)
    }

    fn request_call(
        &mut self,
        subject: &str,
        brief: &str,
        files: &[String],
        urgency: crate::call_request::CallUrgency,
        timestamp: NaiveDateTime,
    ) -> Result<crate::call_request::CallRequest> {
        let voice_cfg = match crate::hub::voice::config::load_voice_config() {
            Ok(cfg) => cfg,
            Err(_) => {
                // Fail closed on malformed cryohub-voice.toml without echoing
                // raw TOML lines (which could contain API keys) to the agent.
                anyhow::bail!(
                    "call request refused: cryohub-voice.toml could not be loaded or has invalid \
                     configuration (check syntax and [outbound_calls].quiet_hours). Send a text \
                     message with `cryo-agent send` instead."
                );
            }
        };
        let Some(voice_cfg) = voice_cfg.filter(|c| c.is_configured()) else {
            anyhow::bail!(
                "call request refused: voice is not configured on this host \
                 (~/.config/cryo/cryohub-voice.toml). Send a text message with `cryo-agent send` instead."
            );
        };
        let staged = crate::call_request::stage_call_request(
            self.dir,
            subject,
            brief,
            files,
            urgency,
            timestamp,
            &voice_cfg.outbound_calls,
        )?;
        let mut metadata = std::collections::BTreeMap::new();
        metadata.insert("kind".into(), "call_request".into());
        metadata.insert("call_request_id".into(), staged.id.clone());
        metadata.insert("call_subject".into(), staged.subject.clone());
        metadata.insert("call_urgency".into(), staged.urgency.as_str().to_string());
        if !staged.files.is_empty() {
            if let Ok(encoded) = serde_json::to_string(&staged.files) {
                metadata.insert("call_files".into(), encoded);
            }
        }
        if let Some(ref thread_id) = self.thread {
            metadata.insert("thread_id".into(), thread_id.clone());
        }
        let msg = crate::message::Message {
            from: ReplyAuthor::Agent.from().to_string(),
            subject: format!("Call request: {}", staged.subject),
            body: staged.brief.clone(),
            timestamp,
            metadata,
            is_question: false,
        };
        // Write directly via MessageStore::send_out (NOT inbox::send) so
        // requesting a call publishes a visible outbox card without consuming
        // any open Invariant 2 reply obligation. Roll back the staged record if
        // outbox publication fails so no orphan ring can fire.
        if let Err(err) = self.message_store().send_out(&msg) {
            crate::call_request::abort_staged_call_request(self.dir, &staged.id);
            return Err(err);
        }
        crate::call_request::activate_call_request(self.dir, &staged.id)
    }

    fn todo_add(&mut self, text: &str, at: &str) -> Result<u32> {
        self.todo_file().add(text.to_string(), at.to_string())
    }

    fn todo_add_with_op_id(&mut self, text: &str, at: &str, op_id: Option<&str>) -> Result<u32> {
        self.todo_file()
            .add_with_op_id(text.to_string(), at.to_string(), op_id.map(str::to_string))
    }

    fn todo_done(&mut self, id: u32) -> Result<()> {
        self.todo_file().done(id)
    }

    fn todo_remove(&mut self, id: u32) -> Result<()> {
        self.todo_file().remove(id)
    }

    fn todo_list(&mut self) -> Result<String> {
        self.todo_file().display()
    }

    fn has_pending_todo_with_valid_wake(&self) -> bool {
        self.todo_file().next_valid_wake().ok().flatten().is_some()
    }

    fn has_unread_inbox(&self) -> bool {
        // Use the same parsing/quarantine eligibility rule as `read_inbox` so a
        // malformed file cannot permanently wedge `cryo-agent hibernate`.
        crate::message::list_valid_inbox(self.dir)
            .map(|files| !files.is_empty())
            .unwrap_or(false)
    }

    fn next_valid_todo_wake(&self) -> Option<chrono::NaiveDateTime> {
        match self.todo_file().next_valid_wake() {
            Ok(wake) => wake,
            Err(e) => {
                // Fail open toward "quiet" so an I/O hiccup can't wedge
                // hibernation — but loudly: `hibernate --complete` is
                // terminal, and a due TODO hidden by this error never runs.
                eprintln!("Daemon: cannot read todo.json, treating the chamber as quiet: {e:#}");
                None
            }
        }
    }
}
