use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::PathBuf;
use std::sync::{Arc, Barrier};
use std::thread;

use chrono::NaiveDateTime;
use tempfile::TempDir;

use crate::call_request::{CallRequest, CallRequestStatus, CallUrgency, UnansweredReason};
use crate::config::ProviderConfig;
use crate::db::chambers::{ChamberStatus, NewChamber};
use crate::db::messages::{MessageKind, NewMessage};
use crate::db::migrate_v1::{
    clear_migrated_marker, migrate_v1_into_db, V1MigrationSources, META_V1_MIGRATED_AT,
};
use crate::db::push::VapidKeypair;
use crate::db::sessions::{SessionStatus, TriggerKind};
use crate::db::todos::{format_todos_for_prompt, retry_backoff_minutes, TodoStatus};
use crate::db::{Db, DbError, SCHEMA_VERSION};
use crate::feedback::{FeedbackItem, FeedbackSource, FeedbackStatus, MAX_FEEDBACK_ITEMS};
use crate::hub::discovery::encode_id;
use crate::hub::tokens::{Invite, InviteAccess, TokenFile};
use crate::lifecycle::{cas_isolation_dir_name, daemon_lock_path};
use crate::message::{self, Message};
use crate::persistence::FileLock;
use crate::registry::DaemonEntry;
use crate::socket::DialogFilter;
use crate::todo::TodoItem;

fn dt(s: &str) -> NaiveDateTime {
    NaiveDateTime::parse_from_str(s, "%Y-%m-%dT%H:%M:%S").unwrap()
}

fn seed_chamber(db: &Db, slug: &str) -> String {
    let mut spec = NewChamber::new(slug, PathBuf::from(format!("/tmp/cryo/{slug}")));
    spec.legacy_id = Some(format!("%2Flegacy%2F{slug}"));
    db.create_chamber(&spec).unwrap().id
}

#[test]
fn open_file_db_enforces_0600_wal_full_sync_rejects_symlinks_and_handles_repeated_concurrent_init()
{
    for round in 0..3 {
        let tmp = TempDir::new().unwrap();
        let db_path = tmp
            .path()
            .join(format!("nested-{round}"))
            .join("cryohub.db");

        // 6 independent threads racing to initialize a brand-new SQLite WAL DB simultaneously.
        let barrier = Arc::new(Barrier::new(6));
        let mut handles = Vec::new();
        for _ in 0..6 {
            let p = db_path.clone();
            let b = Arc::clone(&barrier);
            handles.push(thread::spawn(move || {
                b.wait();
                let db = Db::open(&p).unwrap();
                assert_eq!(db.schema_version().unwrap(), SCHEMA_VERSION);
            }));
        }
        for h in handles {
            h.join().unwrap();
        }

        let db = Db::open(&db_path).unwrap();
        let mode = fs::metadata(&db_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "SQLite DB file must be mode 0600");
        let parent_mode = fs::metadata(db_path.parent().unwrap())
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(parent_mode, 0o700, "new DB parent dir must be mode 0700");

        let (jm, sync): (String, i64) = db
            .write_tx(|tx| {
                let jm: String = tx.query_row("PRAGMA journal_mode", [], |r| r.get(0))?;
                let sync: i64 = tx.query_row("PRAGMA synchronous", [], |r| r.get(0))?;
                Ok((jm, sync))
            })
            .unwrap();
        assert!(jm.eq_ignore_ascii_case("wal"));
        assert_eq!(sync, 2, "WAL writer must use PRAGMA synchronous = FULL (2)");

        let link_path = tmp.path().join("link.db");
        symlink(&db_path, &link_path).unwrap();
        assert!(Db::open(&link_path)
            .unwrap_err()
            .to_string()
            .contains("symlink"));
    }
}

#[test]
fn schema_directly_rejects_cross_chamber_fks_and_unowned_claimed_todos() {
    let db = Db::open_in_memory().unwrap();
    let a = seed_chamber(&db, "a");
    let b = seed_chamber(&db, "b");
    let now = dt("2026-12-21T10:00:00");

    let msg_a = db
        .insert_message(&NewMessage::outbound(&a, "agent", "from a"))
        .unwrap();
    let todo_b = db.add_todo(&b, "task b", "+1 hours", now, None).unwrap();

    // Cross-chamber `replied_by_msg_id` must be rejected by composite FK.
    let bad_reply = db.write_tx(|tx| {
        tx.execute(
            "INSERT INTO messages (
                id, chamber_id, direction, from_name, body, kind, consumed, replied, replied_by_msg_id, created_at
             ) VALUES ('m-bad', ?1, 'in', 'human', 'hi', 'chat', 1, 1, ?2, '2026-12-21T10:00:00')",
            rusqlite::params![b, msg_a.id],
        )?;
        Ok(())
    });
    assert!(bad_reply.is_err());

    // Cross-chamber `feedback.promoted_todo_id` must be rejected by composite FK.
    let bad_fb = db.write_tx(|tx| {
        tx.execute(
            "INSERT INTO feedback (
                id, chamber_id, author, text, source, status, promoted_todo_id, created_at
             ) VALUES ('fb-bad', ?1, 'g', 'x', 'text', 'promoted', ?2, '2026-12-21T10:00:00')",
            rusqlite::params![a, todo_b.id],
        )?;
        Ok(())
    });
    assert!(bad_fb.is_err());

    // Claimed TODO without an owning `claimed_session_id` must be rejected by CHECK constraint.
    let bad_todo = db.write_tx(|tx| {
        tx.execute(
            "INSERT INTO todos (
                chamber_id, seq_id, text, due_at, status, claimed_session_id, attempts, created_at
             ) VALUES (?1, 9, 'orphan', '2026-12-21T10:00:00', 'claimed', NULL, 0, '2026-12-21T10:00:00')",
            [&a],
        )?;
        Ok(())
    });
    assert!(bad_todo.is_err());
}

#[test]
fn session_finalization_enforces_invariants_atomically_and_blocks_stranding_or_silence() {
    let db = Db::open_in_memory().unwrap();
    let cid = seed_chamber(&db, "fugu");
    let now = dt("2026-12-21T10:00:00");

    let s1 = db
        .start_session(&cid, TriggerKind::Inbox, Some(100))
        .unwrap();
    db.insert_message(&NewMessage::inbound(&cid, "human", "please fix bug"))
        .unwrap();
    db.add_todo(&cid, "check logs", "2026-12-21T09:50:00", now, None)
        .unwrap();

    db.claim_next_conversation(&cid, s1.id).unwrap().unwrap();
    db.claim_due_todos(&cid, now, s1.id).unwrap();

    // Plain `finish_session` MUST refuse stranding either unanswered mail or claimed TODOs!
    assert!(matches!(
        db.finish_session(s1.id, SessionStatus::Completed, Some(0), None),
        Err(DbError::Conflict(_))
    ));
    assert!(matches!(
        db.finish_session_clean(s1.id, Some(0), None, None),
        Err(DbError::Conflict(_))
    ));

    // Atomic crash finalization settles unanswered mail, retries claimed TODOs, and finishes session in ONE tx.
    let crash = db
        .finish_session_crash(
            s1.id,
            SessionStatus::Crashed,
            Some(1),
            Some("oom"),
            "Session crashed before replying.",
            now,
        )
        .unwrap();
    assert_eq!(crash.session.status, SessionStatus::Crashed);
    assert_eq!(crash.retry_todos.len(), 1);
    assert_eq!(crash.retry_todos[0].text, "check logs (attempt 1)");
    assert_eq!(crash.fallback_messages.len(), 1);
    assert!(db.unanswered_claimed_messages(s1.id).unwrap().is_empty());
    assert!(db.session_sent_outbox(s1.id).unwrap());

    // Terminal session cannot be overwritten.
    assert!(matches!(
        db.finish_session(s1.id, SessionStatus::Completed, Some(0), None),
        Err(DbError::Conflict(_))
    ));

    // Chamber Invariant #1: even with ZERO claimed mail and ZERO claimed TODOs,
    // BOTH `finish_session` AND `finish_session_clean(..., None)` MUST refuse silent finalization,
    // AND whitespace-only replies, status sends, or fallbacks MUST be rejected!
    let s2 = db.start_session(&cid, TriggerKind::Manual, None).unwrap();
    assert!(matches!(
        db.send_outbox_reply(NewMessage::outbound(&cid, "agent", "   \n\t "), s2.id),
        Err(DbError::Validation(_))
    ));
    assert!(matches!(
        db.send_outbox_status(NewMessage::outbound(&cid, "agent", "   "), s2.id),
        Err(DbError::Validation(_))
    ));
    assert!(matches!(
        db.finish_session_clean(s2.id, Some(0), None, Some("   \n  ")),
        Err(DbError::Validation(_))
    ));
    assert!(matches!(
        db.finish_session_crash(s2.id, SessionStatus::Crashed, Some(1), None, " \t ", now),
        Err(DbError::Validation(_))
    ));
    // Also verify failed deliveries and blank attachment references are rejected by session APIs!
    let mut failed_reply = NewMessage::outbound(&cid, "agent", "failed body");
    failed_reply.delivery_failed = true;
    assert!(matches!(
        db.send_outbox_reply(failed_reply, s2.id),
        Err(DbError::Validation(_))
    ));
    let mut blank_att = NewMessage::outbound(&cid, "agent", "   ");
    blank_att.attachments = vec!["".into()];
    assert!(matches!(
        db.send_outbox_reply(blank_att, s2.id),
        Err(DbError::Validation(_))
    ));

    // Even if whitespace-only (spaces, tabs/newlines, Unicode em-space) or blank-attachment
    // outbox rows exist directly in SQLite, `session_sent_outbox` and `finish_session` MUST refuse them!
    db.write_tx(|tx| {
        for (id, body, atts) in [
            ("m-blank-sp", "   ", "[]"),
            ("m-blank-tab", "\t\n\r", "[]"),
            ("m-blank-uni", "\u{2003}", "[]"),
            ("m-blank-att", "", "[\"\"]"),
        ] {
            tx.execute(
                "INSERT INTO messages (
                    id, chamber_id, direction, from_name, body, kind, attachments_json, consumed, replied, claimed_session_id, created_at
                 ) VALUES (?1, ?2, 'out', 'agent', ?3, 'chat', ?4, 1, 1, ?5, '2026-12-21T10:00:00')",
                rusqlite::params![id, cid, body, atts, s2.id],
            )?;
        }
        Ok(())
    })
    .unwrap();
    assert!(!db.session_sent_outbox(s2.id).unwrap());
    assert!(matches!(
        db.finish_session(s2.id, SessionStatus::Completed, Some(0), None),
        Err(DbError::Conflict(_))
    ));
    assert!(matches!(
        db.finish_session_clean(s2.id, Some(0), None, None),
        Err(DbError::Conflict(_))
    ));
    // Supplying a non-empty stand-in fallback atomically satisfies Invariant #1 and completes s2.
    let done_s2 = db
        .finish_session_clean(
            s2.id,
            Some(0),
            Some("idle"),
            Some("Session finished with no output."),
        )
        .unwrap();
    assert_eq!(done_s2.status, SessionStatus::Completed);
    assert!(db.session_sent_outbox(s2.id).unwrap());
}

#[test]
fn messages_incremental_claim_extension_thread_guards_and_watermarks() {
    let db = Db::open_in_memory().unwrap();
    let mut spec = NewChamber::new("fugu", PathBuf::from("/tmp/cryo/fugu"));
    let mut env = std::collections::HashMap::new();
    env.insert("ANTHROPIC_API_KEY".into(), "sk-secret-must-not-leak".into());
    spec.provider = Some(ProviderConfig {
        name: "anthropic".into(),
        model: None,
        env,
    });
    let cid = db.create_chamber(&spec).unwrap().id;
    let t_now = dt("2026-12-21T10:05:00");

    // ChamberSummary MUST NOT serialize provider secret env vars!
    let summary_json =
        serde_json::to_string(&db.list_chamber_summaries_at(t_now).unwrap()[0]).unwrap();
    assert!(!summary_json.contains("sk-secret-must-not-leak"));
    assert!(summary_json.contains("anthropic"));

    let s1 = db.start_session(&cid, TriggerKind::Inbox, None).unwrap();

    // Ask a question, then post a normal follow-up status message:
    // v1 watermark rule: a later ordinary outbound message MUST NOT clear `has_open_question`!
    let mut q = NewMessage::outbound(&cid, "agent", "Approve deploying v2?");
    q.is_question = true;
    q.created_at = Some("2026-12-21T10:00:00".into());
    let root = db.send_outbox_reply(q, s1.id).unwrap();

    let mut status_msg = NewMessage::outbound(&cid, "agent", "Still waiting (same second)");
    status_msg.created_at = Some("2026-12-21T10:00:00".into());
    db.send_outbox_reply(status_msg, s1.id).unwrap();
    assert!(db.list_chamber_summaries_at(t_now).unwrap()[0].has_open_question);

    // Same-second human message MUST RETAIN `has_open_question` (matching v1 strict `>` timestamp rule)!
    let mut same_sec_human = NewMessage::inbound(&cid, "human", "crossing message");
    same_sec_human.created_at = Some("2026-12-21T10:00:00".into());
    db.insert_message(&same_sec_human).unwrap();
    assert!(
        db.list_chamber_summaries_at(t_now).unwrap()[0].has_open_question,
        "same-second human message must NOT clear has_open_question"
    );

    // System inbound notice (`from = "cryochamber"`) MUST NOT clear `has_open_question`!
    let mut sys_in = NewMessage::inbound(&cid, "cryochamber", "system notice");
    sys_in.created_at = Some("2026-12-21T10:00:30".into());
    db.insert_message(&sys_in).unwrap();
    assert!(db.list_chamber_summaries_at(t_now).unwrap()[0].has_open_question);

    // Strictly later human inbound message (`from = "human"`) DOES clear `has_open_question`,
    // and stays hidden from `list_dialog` until claimed.
    let mut m1 = NewMessage::inbound(&cid, "human", "msg A");
    m1.created_at = Some("2026-12-21T10:01:00".into());
    db.insert_message(&m1).unwrap();
    assert!(!db.list_chamber_summaries_at(t_now).unwrap()[0].has_open_question);
    assert!(db
        .list_dialog(&cid, None, &DialogFilter::All)
        .unwrap()
        .iter()
        .all(|m| m.body != "msg A"));

    // First claim returns [same_sec_human, sys_in, msg A]; when msg B arrives, second claim returns ONLY [msg B]!
    let c1 = db.claim_next_conversation(&cid, s1.id).unwrap().unwrap();
    assert_eq!(c1.messages.len(), 3);
    let mut m2 = NewMessage::inbound(&cid, "human", "msg B");
    m2.created_at = Some("2026-12-21T10:01:30".into());
    db.insert_message(&m2).unwrap();
    let c2 = db.claim_next_conversation(&cid, s1.id).unwrap().unwrap();
    assert_eq!(c2.messages.len(), 1);
    assert_eq!(c2.messages[0].body, "msg B");
    // Cumulative unanswered obligation holds all 4 messages!
    assert_eq!(db.unanswered_claimed_messages(s1.id).unwrap().len(), 4);

    // Mismatched reply thread rejected; matching reply settles all 4.
    let mut bad = NewMessage::outbound(&cid, "agent", "wrong");
    bad.thread_id = Some("other".into());
    assert!(matches!(
        db.send_outbox_reply(bad, s1.id),
        Err(DbError::Conflict(_))
    ));
    let mut settled = NewMessage::outbound(&cid, "agent", "settled");
    settled.created_at = Some("2026-12-21T10:01:45".into());
    db.send_outbox_reply(settled, s1.id).unwrap();
    assert!(db.unanswered_claimed_messages(s1.id).unwrap().is_empty());

    // Thread follow-up dialog includes thread root + follow-up + reply.
    let mut follow = NewMessage::inbound(&cid, "human", "yes deploy");
    follow.thread_id = Some(root.id.clone());
    follow.created_at = Some("2026-12-21T10:02:00".into());
    db.insert_message(&follow).unwrap();
    db.claim_next_conversation(&cid, s1.id).unwrap().unwrap();
    let mut deploying = NewMessage::outbound(&cid, "agent", "deploying");
    deploying.created_at = Some("2026-12-21T10:02:30".into());
    db.send_outbox_reply(deploying, s1.id).unwrap();
    let thr = db
        .list_dialog(&cid, Some(&root.id), &DialogFilter::All)
        .unwrap();
    assert_eq!(thr.len(), 3);
    assert_eq!(thr[0].id, root.id);
}

#[test]
fn todos_dedup_incremental_claim_and_second_precision() {
    let db = Db::open_in_memory().unwrap();
    let cid = seed_chamber(&db, "alpha");
    let now = dt("2026-12-21T10:00:00");

    // Identical pending `(text, due_at)` deduplicates even without `op_id`!
    let t1 = db
        .add_todo(&cid, "check solver", "2026-12-21T10:00:00", now, None)
        .unwrap();
    let t1_dup = db
        .add_todo(&cid, "check solver", "2026-12-21T10:00:00", now, None)
        .unwrap();
    assert_eq!(t1.id, t1_dup.id);

    db.add_todo(&cid, "later second", "2026-12-21T10:00:30", now, None)
        .unwrap();

    let s1 = db.start_session(&cid, TriggerKind::Todo, None).unwrap();
    let first_claim = db.claim_due_todos(&cid, now, s1.id).unwrap();
    assert_eq!(first_claim.len(), 1);
    // Calling `claim_due_todos` again returns ONLY newly due items (empty here, never repeats t1!).
    assert!(db.claim_due_todos(&cid, now, s1.id).unwrap().is_empty());

    assert_eq!(retry_backoff_minutes(15), 24 * 60);
    assert!(format_todos_for_prompt(&db.list_todos(&cid).unwrap()).contains("[~]"));
}

#[test]
fn call_requests_card_atomicity_deadlines_contention_watermarks_and_lifecycle() {
    let db = Db::open_in_memory().unwrap();
    let cid = seed_chamber(&db, "fugu");
    let t0 = dt("2026-12-21T10:00:00");

    let s1 = db.start_session(&cid, TriggerKind::Inbox, None).unwrap();
    let mut help = NewMessage::inbound(&cid, "human", "help");
    help.thread_id = Some("thr-call".into());
    help.created_at = Some("2026-12-21T09:59:00".into());
    db.insert_message(&help).unwrap();
    db.claim_next_conversation(&cid, s1.id).unwrap().unwrap();

    // Atomic call + outbox card: preserves active thread + v1 metadata, counts as visible output,
    // retains inbox reply obligation, and is EXCLUDED from shared `last_message_preview`!
    let files = vec!["src/main.rs".to_string()];
    let (cr1, card) = db
        .create_call_request_with_card(
            &cid,
            Some(s1.id),
            "Secret brief title",
            "Owner-only brief text",
            &files,
            CallUrgency::Urgent,
            60,
            0,
            t0,
        )
        .unwrap();
    assert_eq!(card.kind, MessageKind::CallRequest);
    assert_eq!(card.subject, "Call request: Secret brief title");
    assert_eq!(card.thread_id.as_deref(), Some("thr-call"));
    assert_eq!(
        card.metadata.get("call_subject").map(String::as_str),
        Some("Secret brief title")
    );
    assert_eq!(
        card.metadata.get("call_urgency").map(String::as_str),
        Some("urgent")
    );
    assert_eq!(
        card.metadata.get("call_files").map(String::as_str),
        Some("[\"src/main.rs\"]")
    );
    assert!(db.session_sent_outbox(s1.id).unwrap());
    assert_eq!(db.unanswered_claimed_messages(s1.id).unwrap().len(), 1);
    assert_ne!(
        db.list_chamber_summaries_at(t0).unwrap()[0]
            .last_message_preview
            .as_deref(),
        Some("Owner-only brief text")
    );

    // Un-swept expired `Ringing` call MUST surface `has_missed_call == true`,
    // reject a late `decline_call_request`, AND persist expiry to `Missed` despite the Err!
    assert!(
        db.list_chamber_summaries_at(dt("2026-12-21T10:01:30"))
            .unwrap()[0]
            .has_missed_call
    );
    assert!(matches!(
        db.decline_call_request(&cid, &cr1.id, dt("2026-12-21T10:01:30")),
        Err(DbError::Conflict(_))
    ));
    let cr1_persisted = db.get_call_request(&cid, &cr1.id).unwrap().unwrap();
    assert_eq!(
        cr1_persisted.status,
        CallRequestStatus::Missed,
        "late decline must persist stale expiry before returning Conflict"
    );
    assert!(db
        .list_unnotified_unanswered_calls(Some(&cid))
        .unwrap()
        .iter()
        .any(|c| c.id == cr1.id));

    // After the session replies and clears its inbox obligation, a follow-up call card
    // in the same session MUST still retain `thr-call` (`active_thread_id`)!
    let mut reply_msg = NewMessage::outbound(&cid, "agent", "Sending follow-up call");
    reply_msg.created_at = Some("2026-12-21T10:01:40".into());
    db.send_outbox_reply(reply_msg, s1.id).unwrap();
    assert!(db.unanswered_claimed_messages(s1.id).unwrap().is_empty());

    let (cr_res, card_after_reply) = db
        .create_call_request_with_card(
            &cid,
            Some(s1.id),
            "Reserve check",
            "Brief res",
            &[],
            CallUrgency::Normal,
            60,
            0,
            dt("2026-12-21T10:02:00"),
        )
        .unwrap();
    assert_eq!(
        card_after_reply.thread_id.as_deref(),
        Some("thr-call"),
        "call card must retain session active_thread_id even after first reply"
    );
    db.reserve_call_request(
        &cid,
        &cr_res.id,
        "res-1",
        20,
        false,
        dt("2026-12-21T10:02:10"),
    )
    .unwrap();
    assert!(matches!(
        db.complete_call_request(&cid, &cr_res.id, "res-1", dt("2026-12-21T10:02:15")),
        Err(DbError::Conflict(_))
    ));
    // Expired reservation commit MUST persist expiry rollback to `Missed` even while returning Conflict!
    assert!(matches!(
        db.commit_call_reservation(&cid, &cr_res.id, "res-1", dt("2026-12-21T10:04:00")),
        Err(DbError::Conflict(_))
    ));
    let cr_res_after = db.get_call_request(&cid, &cr_res.id).unwrap().unwrap();
    assert_eq!(cr_res_after.status, CallRequestStatus::Missed);
    assert_eq!(
        cr_res_after.ended_at.as_deref(),
        Some("2026-12-21T10:03:00")
    );

    // Atomic unanswered-call inbox notification is idempotent AND does NOT clear `has_missed_call`!
    let n1 = db
        .notify_unanswered_call_in_inbox(&cid, &cr_res.id, "Call missed", dt("2026-12-21T10:04:05"))
        .unwrap();
    assert!(n1.is_some());
    assert!(db
        .notify_unanswered_call_in_inbox(&cid, &cr_res.id, "Call missed", dt("2026-12-21T10:04:10"))
        .unwrap()
        .is_none());
    assert!(
        db.list_chamber_summaries_at(dt("2026-12-21T10:04:15"))
            .unwrap()[0]
            .has_missed_call
    );

    // Dismissing the newer missed call (`cr_res`) MUST also dismiss older unhandled `cr1`!
    db.dismiss_call_request(&cid, &cr_res.id, dt("2026-12-21T10:04:20"))
        .unwrap();
    assert!(
        db.get_call_request(&cid, &cr1.id)
            .unwrap()
            .unwrap()
            .dismissed
    );
    assert!(
        !db.list_chamber_summaries_at(dt("2026-12-21T10:04:25"))
            .unwrap()[0]
            .has_missed_call
    );

    // New ringing call -> callback contention blocks reserving `cr_res` while `cr2` rings!
    let cr2 = db
        .create_call_request(
            &cid,
            Some(s1.id),
            "Second call",
            "Brief 2",
            &[],
            CallUrgency::Normal,
            60,
            0,
            dt("2026-12-21T10:05:00"),
        )
        .unwrap();
    assert!(matches!(
        db.reserve_call_request(
            &cid,
            &cr_res.id,
            "res-cb",
            30,
            true,
            dt("2026-12-21T10:05:05")
        ),
        Err(DbError::Conflict(_))
    ));

    // Commit `cr2` -> abandon early as HungUpEarly -> surfaces `has_missed_call`!
    db.reserve_call_request(&cid, &cr2.id, "res-2", 30, false, dt("2026-12-21T10:05:10"))
        .unwrap();
    db.commit_call_reservation(&cid, &cr2.id, "res-2", dt("2026-12-21T10:05:15"))
        .unwrap();
    let abandoned = db
        .abandon_call_request(&cid, &cr2.id, "res-2", dt("2026-12-21T10:05:20"))
        .unwrap();
    assert_eq!(abandoned.status, CallRequestStatus::Missed);
    assert_eq!(
        abandoned.unanswered_reason,
        Some(UnansweredReason::HungUpEarly)
    );
    assert!(
        db.list_chamber_summaries_at(dt("2026-12-21T10:05:25"))
            .unwrap()[0]
            .has_missed_call
    );

    // Calling back `cr2` (previously Missed/HungUpEarly) and completing it MUST clear `unanswered_reason`!
    db.reserve_call_request(
        &cid,
        &cr2.id,
        "res-2-cb",
        30,
        true,
        dt("2026-12-21T10:05:30"),
    )
    .unwrap();
    db.commit_call_reservation(&cid, &cr2.id, "res-2-cb", dt("2026-12-21T10:05:35"))
        .unwrap();
    let cr2_completed = db
        .complete_call_request(&cid, &cr2.id, "res-2-cb", dt("2026-12-21T10:05:40"))
        .unwrap();
    assert_eq!(cr2_completed.status, CallRequestStatus::Completed);
    assert_eq!(cr2_completed.unanswered_reason, None);

    // Active `Claimed` call clears `has_missed_call` BEFORE completion (v1 watermark),
    // and completing it keeps `has_missed_call == false` (injected clock, timezone-independent!).
    let cr3 = db
        .create_call_request(
            &cid,
            Some(s1.id),
            "Third call",
            "Brief 3",
            &[],
            CallUrgency::Normal,
            60,
            0,
            dt("2026-12-21T10:06:00"),
        )
        .unwrap();
    db.reserve_call_request(&cid, &cr3.id, "res-3", 30, false, dt("2026-12-21T10:06:10"))
        .unwrap();
    db.commit_call_reservation(&cid, &cr3.id, "res-3", dt("2026-12-21T10:06:15"))
        .unwrap();
    assert!(
        !db.list_chamber_summaries_at(dt("2026-12-21T10:06:20"))
            .unwrap()[0]
            .has_missed_call,
        "active committed Claimed call must clear has_missed_call"
    );
    let cr3_done = db
        .complete_call_request(&cid, &cr3.id, "res-3", dt("2026-12-21T10:06:30"))
        .unwrap();
    assert!(
        !db.list_chamber_summaries_at(dt("2026-12-21T10:06:35"))
            .unwrap()[0]
            .has_missed_call
    );

    // Reserving a `Completed` call WITHOUT `allow_callback = true` MUST be rejected!
    assert!(matches!(
        db.reserve_call_request(
            &cid,
            &cr3.id,
            "res-no-cb",
            30,
            false,
            dt("2026-12-21T10:06:50")
        ),
        Err(DbError::Conflict(_))
    ));

    // Explicit callback (`allow_callback = true`) on `Completed` -> release MUST restore
    // EXACT original `claimed_at`, `ended_at`, and `dismissed = true`!
    let cb = db
        .reserve_call_request(
            &cid,
            &cr3.id,
            "res-cb-done",
            30,
            true,
            dt("2026-12-21T10:07:00"),
        )
        .unwrap();
    assert_eq!(cb.status, CallRequestStatus::Claimed);
    assert_eq!(cb.prior_status, Some(CallRequestStatus::Completed));
    let released = db
        .release_call_reservation(&cid, &cr3.id, "res-cb-done", dt("2026-12-21T10:07:05"))
        .unwrap();
    assert_eq!(released.status, CallRequestStatus::Completed);
    assert_eq!(released.claimed_at, cr3_done.claimed_at);
    assert_eq!(released.ended_at, cr3_done.ended_at);
    assert!(released.dismissed);

    // Abandoning a committed callback on a previously `Completed` call MUST NOT
    // regress it back to `Missed` — restore its prior `Completed` status,
    // timestamps, and `dismissed = true` so `has_missed_call` stays false.
    db.reserve_call_request(
        &cid,
        &cr3.id,
        "res-cb-abandon",
        30,
        true,
        dt("2026-12-21T10:07:10"),
    )
    .unwrap();
    db.commit_call_reservation(&cid, &cr3.id, "res-cb-abandon", dt("2026-12-21T10:07:15"))
        .unwrap();
    let cb_abandoned = db
        .abandon_call_request(&cid, &cr3.id, "res-cb-abandon", dt("2026-12-21T10:07:20"))
        .unwrap();
    assert_eq!(cb_abandoned.status, CallRequestStatus::Completed);
    assert_eq!(cb_abandoned.unanswered_reason, None);
    assert_eq!(cb_abandoned.claimed_at, cr3_done.claimed_at);
    assert_eq!(cb_abandoned.ended_at, cr3_done.ended_at);
    assert!(cb_abandoned.dismissed);
    assert!(
        !db.list_chamber_summaries_at(dt("2026-12-21T10:07:25"))
            .unwrap()[0]
            .has_missed_call,
        "abandoned callback on previously completed call must preserve completed status"
    );

    // Abandoning a committed callback on a previously `Missed` call still marks
    // it `Missed` with `HungUpEarly` and `dismissed = false`.
    let cr4 = db
        .create_call_request(
            &cid,
            None,
            "Need approval",
            "Brief",
            &[],
            CallUrgency::Normal,
            60,
            0,
            dt("2026-12-21T10:08:00"),
        )
        .unwrap();
    db.reserve_call_request(
        &cid,
        &cr4.id,
        "res-cr4-miss",
        30,
        false,
        dt("2026-12-21T10:08:05"),
    )
    .unwrap();
    db.commit_call_reservation(&cid, &cr4.id, "res-cr4-miss", dt("2026-12-21T10:08:06"))
        .unwrap();
    let cr4_missed = db
        .abandon_call_request(&cid, &cr4.id, "res-cr4-miss", dt("2026-12-21T10:08:10"))
        .unwrap();
    assert_eq!(cr4_missed.status, CallRequestStatus::Missed);
    assert_eq!(
        cr4_missed.unanswered_reason,
        Some(UnansweredReason::HungUpEarly)
    );
    assert!(!cr4_missed.dismissed);
    assert!(
        db.list_chamber_summaries_at(dt("2026-12-21T10:08:15"))
            .unwrap()[0]
            .has_missed_call
    );

    // A failed-delivery call_summary does NOT clear it.
    let mut failed_summary = NewMessage::outbound(&cid, "voice", "failed summary");
    failed_summary.subject = "Voice call".into();
    failed_summary.kind = MessageKind::CallSummary;
    failed_summary.delivery_failed = true;
    failed_summary.created_at = Some("2026-12-21T10:08:20".into());
    db.insert_message(&failed_summary).unwrap();
    assert!(
        db.list_chamber_summaries_at(dt("2026-12-21T10:08:25"))
            .unwrap()[0]
            .has_missed_call
    );
    assert!(db
        .latest_unhandled_missed_call(&cid, dt("2026-12-21T10:08:25"))
        .unwrap()
        .is_some());

    // A delayed call_summary published AFTER the missed call, whose actual call
    // ended BEFORE the missed call (`metadata.ended_at <= cr4.ended_at`), MUST
    // NOT clear the newer missed call.
    let mut delayed_old_summary = NewMessage::outbound(&cid, "voice", "Earlier call summary");
    delayed_old_summary.subject = "Voice call".into();
    delayed_old_summary.kind = MessageKind::CallSummary;
    delayed_old_summary
        .metadata
        .insert("started_at".into(), "2026-12-21T10:07:30".into());
    delayed_old_summary
        .metadata
        .insert("ended_at".into(), "2026-12-21T10:08:05".into());
    delayed_old_summary.created_at = Some("2026-12-21T10:08:22".into());
    db.insert_message(&delayed_old_summary).unwrap();
    assert!(
        db.list_chamber_summaries_at(dt("2026-12-21T10:08:25"))
            .unwrap()[0]
            .has_missed_call,
        "delayed summary of an earlier call must not clear a newer missed call"
    );

    // A delivered room voice call summary (`kind = 'call_summary'`) whose actual
    // call ended AFTER the missed call clears both `has_missed_call` and
    // `latest_unhandled_missed_call`.
    let mut ok_summary = NewMessage::outbound(&cid, "voice", "Discussed approval on call");
    ok_summary.subject = "Voice call".into();
    ok_summary.kind = MessageKind::CallSummary;
    ok_summary
        .metadata
        .insert("started_at".into(), "2026-12-21T10:08:20".into());
    ok_summary
        .metadata
        .insert("ended_at".into(), "2026-12-21T10:08:30".into());
    ok_summary.created_at = Some("2026-12-21T10:08:35".into());
    db.insert_message(&ok_summary).unwrap();
    assert!(
        !db.list_chamber_summaries_at(dt("2026-12-21T10:08:35"))
            .unwrap()[0]
            .has_missed_call,
        "completed room call_summary must clear older missed-call badge"
    );
    assert!(
        db.latest_unhandled_missed_call(&cid, dt("2026-12-21T10:08:35"))
            .unwrap()
            .is_none(),
        "completed room call_summary must clear latest_unhandled_missed_call"
    );
}

#[test]
fn feedback_capacity_promotion_and_revocation() {
    let db = Db::open_in_memory().unwrap();
    let cid = seed_chamber(&db, "rydberg");
    let now = dt("2026-12-21T10:00:00");
    let (inv, raw_tok) = db
        .create_invite(
            "prof-patel",
            std::slice::from_ref(&cid),
            InviteAccess::Visitor,
        )
        .unwrap();

    let fb = db
        .submit_feedback(
            &cid,
            "prof-patel",
            "Expose CSV export",
            FeedbackSource::Voice,
            Some("call-1"),
            Some("op-1"),
            Some(&inv.id),
        )
        .unwrap();
    assert!(db.revoke_invite_by_name("prof-patel").unwrap());
    assert!(db.verify_bearer(&raw_tok).unwrap().is_none());
    assert!(matches!(
        db.submit_feedback(
            &cid,
            "prof-patel",
            "late",
            FeedbackSource::Voice,
            None,
            None,
            Some(&inv.id)
        ),
        Err(DbError::Unauthorized(_))
    ));

    let (promoted, todo) = db
        .promote_feedback_to_todo(&cid, &fb.id, None, now)
        .unwrap();
    assert_eq!(promoted.status, FeedbackStatus::Promoted);
    assert_eq!(promoted.promoted_todo_seq, Some(todo.seq_id));

    for i in 0..MAX_FEEDBACK_ITEMS {
        db.submit_feedback(
            &cid,
            "g",
            &format!("open {i}"),
            FeedbackSource::Text,
            None,
            None,
            None,
        )
        .unwrap();
    }
    assert!(matches!(
        db.submit_feedback(
            &cid,
            "g",
            "overflow",
            FeedbackSource::Text,
            None,
            None,
            None
        ),
        Err(DbError::StoreFull(_))
    ));
}

#[test]
fn push_vapid_validation_and_revision_floor_preservation() {
    let db = Db::open_in_memory().unwrap();

    // Corrupt/invalid VAPID keypair must be rejected!
    assert!(matches!(
        db.set_vapid_keypair(&VapidKeypair {
            pkcs8_b64: "not-valid-pkcs8".into(),
            public_key_b64: "pub".into(),
        }),
        Err(DbError::Validation(_))
    ));

    let valid = VapidKeypair::generate().unwrap();
    db.set_vapid_keypair(&valid).unwrap();
    assert_eq!(db.get_vapid_keypair().unwrap(), Some(valid));

    assert!(db
        .import_push_subscription(
            "https://push.example/1",
            "p1",
            "a1",
            Some("Phone"),
            Some("g1"),
            3,
            "2026-12-19T08:00:00",
        )
        .unwrap());
    // Simulate v1 `next_revision = 12` higher than surviving subscription revision `3`.
    db.ensure_push_revision_floor(12).unwrap();
    let next = db
        .upsert_push_subscription("https://push.example/2", "p2", "a2", None, None)
        .unwrap();
    assert_eq!(next.revision, 13);
}

#[test]
fn v1_migrator_resumes_safely_preserves_threads_excludes_failed_receipts_and_reconciles_compacted_tokens(
) {
    let tmp = TempDir::new().unwrap();
    let reg_dir = tmp.path().join("v1-registry");
    let target_root = tmp.path().join("chambers");
    let managed_foo = target_root.join("foo");
    fs::create_dir_all(&reg_dir).unwrap();
    fs::create_dir_all(managed_foo.join(".cryo")).unwrap();
    fs::create_dir_all(managed_foo.join("messages/outbox/failed")).unwrap();
    fs::create_dir_all(managed_foo.join("messages/inbox/archive")).unwrap();

    fs::write(managed_foo.join("cryo.toml"), "agent = \"codex\"\n").unwrap();
    fs::write(managed_foo.join("plan.md"), "# Foo Mission\n").unwrap();
    fs::write(managed_foo.join("todo.json"), "[]").unwrap();

    // Mailbox-qualified v1 thread ID (`inbox/<parent_fname>`), plus a failed outbox message
    // carrying a `reply_obligation` receipt (which MUST NOT satisfy the obligation!),
    // plus a delegated voice task with `call_id` (must remain `Chat`, NOT `CallSummary`!).
    let parent_path = message::write_message(
        &managed_foo,
        "inbox/archive",
        &Message {
            from: "human".into(),
            subject: "Parent".into(),
            body: "Parent thread message".into(),
            timestamp: dt("2026-12-21T08:00:00"),
            metadata: BTreeMap::new(),
            is_question: false,
        },
    )
    .unwrap();
    let parent_fname = parent_path
        .file_name()
        .unwrap()
        .to_string_lossy()
        .to_string();

    let mut child_meta = BTreeMap::new();
    child_meta.insert("thread_id".into(), format!("inbox/{parent_fname}"));
    child_meta.insert("call_id".into(), "voice-123".into());
    let child_path = message::write_message(
        &managed_foo,
        "inbox",
        &Message {
            from: "human".into(),
            subject: "Child".into(),
            body: "Child follow-up".into(),
            timestamp: dt("2026-12-21T08:05:00"),
            metadata: child_meta,
            is_question: false,
        },
    )
    .unwrap();
    let child_fname = child_path
        .file_name()
        .unwrap()
        .to_string_lossy()
        .to_string();

    // Unresolved reply obligation covering the threaded child message.
    fs::write(
        managed_foo.join(".cryo/reply-obligation.json"),
        serde_json::json!({
            "id": "ob-thr",
            "filenames": [child_fname],
            "delivered": false
        })
        .to_string(),
    )
    .unwrap();

    // Outbox/failed historical message carries `reply_obligation = ob-thr`:
    // MUST be imported as history AND MUST NOT suppress the interruption fallback notice!
    let mut failed_meta = BTreeMap::new();
    failed_meta.insert("reply_obligation".into(), "ob-thr".into());
    message::write_message(
        &managed_foo,
        "outbox/failed",
        &Message {
            from: "agent".into(),
            subject: "Failed".into(),
            body: "Failed delivery history".into(),
            timestamp: dt("2026-12-21T08:02:00"),
            metadata: failed_meta,
            is_question: false,
        },
    )
    .unwrap();

    let foo_canon = managed_foo.canonicalize().unwrap();
    let tokens_path = tmp.path().join("cryohub-tokens.json");
    let push_path = tmp.path().join("cryohub-push.json");
    let valid_kp = VapidKeypair::generate().unwrap();
    fs::write(
        &tokens_path,
        serde_json::to_string(&TokenFile {
            owner: Some("owner-v1".into()),
            invites: vec![
                Invite {
                    token: "guest-v1".into(),
                    name: "guest".into(),
                    chambers: vec![encode_id(&foo_canon)],
                    access: InviteAccess::Visitor,
                    created_at: "2026-12-20T00:00:00".into(),
                    revoked_at: None,
                },
                Invite {
                    token: "scoped-v1".into(),
                    name: "scoped".into(),
                    chambers: vec![encode_id(&foo_canon)],
                    access: InviteAccess::Collaborator,
                    created_at: "2026-12-20T00:00:00".into(),
                    revoked_at: None,
                },
            ],
        })
        .unwrap(),
    )
    .unwrap();
    fs::write(
        &push_path,
        serde_json::json!({
            "vapid_pkcs8_b64": valid_kp.pkcs8_b64,
            "vapid_public_key_b64": valid_kp.public_key_b64,
            "next_revision": 9,
            "subscriptions": [{
                "endpoint": "https://push.example/v1",
                "p256dh": "p",
                "auth": "a",
                "created_at": "2026-12-20T00:00:00",
                "revision": 2
            }]
        })
        .to_string(),
    )
    .unwrap();

    let db = Db::open(tmp.path().join("cryohub.db")).unwrap();
    let sources = V1MigrationSources {
        registry_dir: reg_dir,
        target_chambers_root: target_root.clone(),
        tokens_path: Some(tokens_path.clone()),
        push_path: Some(push_path),
    };

    let report = migrate_v1_into_db(&db, &sources).unwrap();
    assert_eq!(report.chambers_imported, 1);

    let foo = db.resolve_chamber("foo").unwrap().unwrap();
    let msgs = db.list_messages(&foo.id, None).unwrap();
    // Outbox/failed survived, delegated voice child classified as Chat, AND fallback notice
    // WAS posted despite the failed outbox receipt and inherited thread_id!
    assert!(msgs.iter().any(|m| m.body == "Failed delivery history"));
    let parent_msg = msgs
        .iter()
        .find(|m| m.body == "Parent thread message")
        .unwrap();
    let child_msg = msgs.iter().find(|m| m.body == "Child follow-up").unwrap();
    let fallback_msg = msgs
        .iter()
        .find(|m| m.kind == MessageKind::Fallback)
        .expect("outbox/failed receipt must NOT suppress interruption fallback notice");
    assert_eq!(child_msg.kind, MessageKind::Chat);
    assert_eq!(child_msg.thread_id.as_deref(), Some(parent_msg.id.as_str()));
    assert_eq!(
        fallback_msg.thread_id.as_deref(),
        Some(parent_msg.id.as_str())
    );

    // Dialog scoped to parent ID returns full 3-message thread!
    let thread_dialog = db
        .list_dialog(&foo.id, Some(&parent_msg.id), &DialogFilter::All)
        .unwrap();
    assert_eq!(thread_dialog.len(), 3);

    // Push next_revision floor preserved (10 > 9).
    let sub2 = db
        .upsert_push_subscription("https://push.example/new", "p2", "a2", None, None)
        .unwrap();
    assert_eq!(sub2.revision, 10);

    // Simulate crash AFTER `cryo.toml` was moved into backup while `todo.json` was still at source,
    // FIRST mutate `todo.json` post-crash -> resume MUST FAIL CLOSED without archiving unimported TODO!
    clear_migrated_marker(&db).unwrap();
    fs::write(
        managed_foo.join("todo.json"),
        "[{\"id\":99,\"text\":\"unimported\",\"done\":false,\"claimed\":false,\"at\":\"2026-12-22T00:00\",\"created\":\"2026-12-21T11:00:00\"}]",
    )
    .unwrap();
    db.write_tx(|tx| {
        tx.execute(
            "UPDATE v1_migration_journal SET phase = 'imported' WHERE slug = 'foo'",
            [],
        )?;
        Ok(())
    })
    .unwrap();
    assert!(
        migrate_v1_into_db(&db, &sources).is_err(),
        "post-import mutation to todo.json must fail closed before backup"
    );
    assert!(
        managed_foo.join("todo.json").is_file(),
        "unimported todo.json must NOT be moved/removed on failed resume"
    );

    // Now restore the exact imported `todo.json` bytes (simulating genuine crash before moving todo.json),
    // PLUS compact `guest-v1`'s revocation tombstone (`token: ""`) and downgrade `scoped-v1` to 0 valid scopes!
    fs::copy(
        managed_foo.join(".cryo-v1-backup/todo.json"),
        managed_foo.join("todo.json"),
    )
    .unwrap();
    fs::remove_file(managed_foo.join(".cryo-v1-backup/todo.json")).unwrap();
    fs::write(
        &tokens_path,
        serde_json::to_string(&TokenFile {
            owner: Some("owner-v1".into()),
            invites: vec![
                // Compacted v1 revocation tombstone (raw token cleared by v1 compaction):
                Invite {
                    token: "".into(),
                    name: "guest".into(),
                    chambers: vec![],
                    access: InviteAccess::Visitor,
                    created_at: "".into(),
                    revoked_at: Some("2026-12-21T11:00:00".into()),
                },
                // Active invite whose scopes no longer resolve to any migrated chamber:
                Invite {
                    token: "scoped-v1".into(),
                    name: "scoped".into(),
                    chambers: vec![encode_id(PathBuf::from("/nonexistent/chamber").as_path())],
                    access: InviteAccess::Collaborator,
                    created_at: "2026-12-20T00:00:00".into(),
                    revoked_at: None,
                },
            ],
        })
        .unwrap(),
    )
    .unwrap();

    // Retry MUST resume journal even though `cryo.toml` is no longer in `managed_foo/`,
    // finish backup, mark journal `completed`, AND revoke both compacted and zero-scope invites!
    migrate_v1_into_db(&db, &sources).unwrap();
    assert!(!managed_foo.join("todo.json").exists());
    assert!(managed_foo.join(".cryo-v1-backup/todo.json").is_file());
    let phase: String = db
        .read(|conn| {
            Ok(conn.query_row(
                "SELECT phase FROM v1_migration_journal WHERE slug = 'foo'",
                [],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    assert_eq!(phase, "completed");
    assert!(
        db.verify_bearer("guest-v1").unwrap().is_none(),
        "compacted v1 revocation tombstone must revoke previously imported invite"
    );
    assert!(
        db.verify_bearer("scoped-v1").unwrap().is_none(),
        "active invite downgraded to 0 resolved scopes must lose access on retry"
    );
}

#[test]
fn v1_migrator_rejects_real_cas_isolation_live_daemon_lock_ambiguous_token_tx_and_empty_vapid() {
    let tmp = TempDir::new().unwrap();
    let reg_dir = tmp.path().join("reg");
    let target_root = tmp.path().join("chambers");
    let ch = target_root.join("cas");
    fs::create_dir_all(&reg_dir).unwrap();
    fs::create_dir_all(ch.join(".cryo")).unwrap();

    let db = Db::open(tmp.path().join("cryohub.db")).unwrap();
    let tokens_path = tmp.path().join("cryohub-tokens.json");
    let push_path = tmp.path().join("cryohub-push.json");
    let sources = V1MigrationSources {
        registry_dir: reg_dir,
        target_chambers_root: target_root,
        tokens_path: Some(tokens_path.clone()),
        push_path: Some(push_path.clone()),
    };

    // 1. Real v1 CAS isolation of `cryo.toml` (when `cryo.toml` is absent) MUST fail discovery, NOT skip!
    let cfg_iso = ch.join(cas_isolation_dir_name("cryo.toml"));
    fs::create_dir_all(&cfg_iso).unwrap();
    assert!(
        migrate_v1_into_db(&db, &sources).is_err(),
        "isolated cryo.toml must abort migration instead of being skipped"
    );
    assert!(db.get_meta(META_V1_MIGRATED_AT).unwrap().is_none());
    fs::remove_dir_all(&cfg_iso).unwrap();

    // Write valid `cryo.toml`, then test real v1 CAS isolation of `todo.json` in chamber root.
    fs::write(ch.join("cryo.toml"), "agent = \"pi\"\n").unwrap();
    let todo_iso = ch.join(cas_isolation_dir_name("todo.json"));
    fs::create_dir_all(&todo_iso).unwrap();
    assert!(
        migrate_v1_into_db(&db, &sources).is_err(),
        "isolated todo.json must abort migration"
    );
    fs::remove_dir_all(&todo_iso).unwrap();

    // 2. Real v1 CAS isolation of `.cryo/feedback.json` inside `.cryo/`.
    let fb_iso = ch
        .join(".cryo")
        .join(cas_isolation_dir_name("feedback.json"));
    fs::create_dir_all(&fb_iso).unwrap();
    assert!(migrate_v1_into_db(&db, &sources).is_err());
    fs::remove_dir_all(&fb_iso).unwrap();

    // 3. Held v1 `.cryo/.daemon.lock` (even without PID in timer.json!) MUST block migration.
    {
        let _daemon_lock =
            FileLock::try_lock_exclusive_in_existing_dir(&ch, &daemon_lock_path(&ch))
                .unwrap()
                .unwrap();
        assert!(
            migrate_v1_into_db(&db, &sources).is_err(),
            "held .daemon.lock must fail migration"
        );
    }

    // 4. Symlinked backup destination MUST fail closed without unlinking the source file!
    let decoy = tmp.path().join("decoy-toml");
    fs::write(&decoy, "agent = \"pi\"\n").unwrap();
    fs::create_dir_all(ch.join(".cryo-v1-backup")).unwrap();
    symlink(&decoy, ch.join(".cryo-v1-backup/cryo.toml")).unwrap();
    assert!(
        migrate_v1_into_db(&db, &sources).is_err(),
        "symlinked backup destination must fail closed even when target bytes match"
    );
    assert!(
        ch.join("cryo.toml").is_file(),
        "source cryo.toml must NOT be unlinked when backup destination is a symlink"
    );
    fs::remove_file(ch.join(".cryo-v1-backup/cryo.toml")).unwrap();

    // 5. Unresolved `.cryohub-tokens.json.cryo-tx` alongside an EXISTING `cryohub-tokens.json` MUST fail!
    fs::write(
        &tokens_path,
        serde_json::to_string(&TokenFile {
            owner: Some("owner-tok".into()),
            invites: vec![],
        })
        .unwrap(),
    )
    .unwrap();
    let tok_tx = tmp.path().join(".cryohub-tokens.json.cryo-tx");
    fs::create_dir_all(&tok_tx).unwrap();
    assert!(
        migrate_v1_into_db(&db, &sources).is_err(),
        "existing token file with sibling .cryo-tx must fail closed"
    );
    fs::remove_dir_all(&tok_tx).unwrap();

    // 6. Empty VAPID keypair in an existing `cryohub-push.json` MUST fail closed!
    fs::write(
        &push_path,
        serde_json::json!({
            "vapid_pkcs8_b64": "",
            "vapid_public_key_b64": "",
            "next_revision": 1,
            "subscriptions": [{
                "endpoint": "https://push.example/bad",
                "p256dh": "p",
                "auth": "a",
                "created_at": "2026-12-20T00:00:00",
                "revision": 1
            }]
        })
        .to_string(),
    )
    .unwrap();
    assert!(
        migrate_v1_into_db(&db, &sources).is_err(),
        "empty VAPID keypair in existing push store must fail closed"
    );
    fs::remove_file(&push_path).unwrap();

    // Once all hazards are resolved, migration succeeds cleanly!
    migrate_v1_into_db(&db, &sources).unwrap();
    assert!(db.get_meta(META_V1_MIGRATED_AT).unwrap().is_some());
}

#[test]
fn v1_migrator_recovers_claimed_todos_concurrent_calls_unanswered_notices_and_prepared_status() {
    let tmp = TempDir::new().unwrap();
    let reg_dir = tmp.path().join("reg");
    let target_root = tmp.path().join("chambers");
    let ext_repo = tmp.path().join("user-repo");
    fs::create_dir_all(&reg_dir).unwrap();
    fs::create_dir_all(ext_repo.join(".cryo")).unwrap();
    fs::create_dir_all(ext_repo.join("data/in")).unwrap();
    fs::create_dir_all(ext_repo.join("calls/requests")).unwrap();
    fs::create_dir_all(ext_repo.join("messages/inbox/archive")).unwrap();

    fs::write(
        ext_repo.join("cryo.toml"),
        "agent = \"codex\"\nwatch_dirs = [\"./messages/inbox\", \"data/in\"]\n",
    )
    .unwrap();
    fs::write(ext_repo.join("plan.md"), "# Ext Mission\n").unwrap();

    // Two orphaned claimed TODOs with identical base text & different original deadlines ->
    // MUST deduplicate into ONE pending retry row!
    fs::write(
        ext_repo.join("todo.json"),
        serde_json::to_string_pretty(&vec![
            TodoItem {
                id: 1,
                text: "Run solver (attempt 1)".into(),
                done: false,
                claimed: true,
                claim_owner: Some("s1".into()),
                at: "2026-12-21T08:00".into(),
                created: "2026-12-21T07:00:00".into(),
                op_id: None,
            },
            TodoItem {
                id: 2,
                text: "Run solver (attempt 1)".into(),
                done: false,
                claimed: true,
                claim_owner: Some("s1".into()),
                at: "2026-12-21T09:00".into(),
                created: "2026-12-21T07:05:00".into(),
                op_id: None,
            },
            TodoItem {
                id: 3,
                text: "[Feedback fb-123456789abc from g] Fix".into(),
                done: false,
                claimed: false,
                claim_owner: None,
                at: "2026-12-21T15:00".into(),
                created: "2026-12-21T08:00:00".into(),
                op_id: Some("feedback-promote-fb-123456789abc".into()),
            },
        ])
        .unwrap(),
    )
    .unwrap();
    fs::write(
        ext_repo.join(".cryo/feedback.json"),
        serde_json::to_string_pretty(&vec![FeedbackItem {
            id: "fb-123456789abc".into(),
            author: "g".into(),
            text: "Fix".into(),
            source: FeedbackSource::Text,
            status: FeedbackStatus::Open,
            created: "2026-12-21T07:55:00".into(),
            call_id: None,
            op_id: None,
            promoting_op_id: Some("feedback-promote-fb-123456789abc".into()),
            promoted_todo_id: None,
            promoted_at: None,
        }])
        .unwrap(),
    )
    .unwrap();

    // Valid v1 call history with BOTH a committed `Claimed` call AND an unexpired `Ringing` call,
    // PLUS a missed call with `unanswered_notified = false` whose inbox receipt ALREADY exists!
    let claimed_call = CallRequest {
        id: "call-legacy-claimed".into(),
        subject: "Old live call".into(),
        brief: "Was active".into(),
        files: vec![],
        urgency: CallUrgency::Normal,
        status: CallRequestStatus::Claimed,
        created_at: "2026-12-21T08:00:00".into(),
        expires_at: "2026-12-21T08:05:00".into(),
        claimed_at: Some("2026-12-21T08:00:10".into()),
        ended_at: None,
        unanswered_reason: None,
        unanswered_notified: false,
        dismissed: false,
        reservation_id: Some("r-old".into()),
        reservation_expires_at: None,
        prior_status: None,
        claim_leased: false,
    };
    let ringing_call = CallRequest {
        id: "call-legacy-ringing".into(),
        subject: "Active ring".into(),
        brief: "Still ringing".into(),
        files: vec![],
        urgency: CallUrgency::Urgent,
        status: CallRequestStatus::Ringing,
        created_at: "2099-01-01T00:00:00".into(),
        expires_at: "2099-01-01T00:05:00".into(),
        claimed_at: None,
        ended_at: None,
        unanswered_reason: None,
        unanswered_notified: false,
        dismissed: false,
        reservation_id: None,
        reservation_expires_at: None,
        prior_status: None,
        claim_leased: false,
    };
    let missed_call = CallRequest {
        id: "call-already-notified".into(),
        subject: "Already notified".into(),
        brief: "Receipt exists in inbox".into(),
        files: vec![],
        urgency: CallUrgency::Normal,
        status: CallRequestStatus::Missed,
        created_at: "2026-12-20T08:00:00".into(),
        expires_at: "2026-12-20T08:05:00".into(),
        claimed_at: None,
        ended_at: Some("2026-12-20T08:05:00".into()),
        unanswered_reason: Some(UnansweredReason::Missed),
        unanswered_notified: false,
        dismissed: false,
        reservation_id: None,
        reservation_expires_at: None,
        prior_status: None,
        claim_leased: false,
    };
    for cr in [&claimed_call, &ringing_call, &missed_call] {
        fs::write(
            ext_repo
                .join("calls/requests")
                .join(format!("{}.json", cr.id)),
            serde_json::to_string_pretty(cr).unwrap(),
        )
        .unwrap();
    }
    let mut notice_meta = BTreeMap::new();
    notice_meta.insert("kind".into(), "call_unanswered".into());
    notice_meta.insert("call_request_id".into(), "call-already-notified".into());
    message::write_message(
        &ext_repo,
        "inbox/archive",
        &Message {
            from: "cryochamber".into(),
            subject: "Unanswered call".into(),
            body: "Owner missed your call".into(),
            timestamp: dt("2026-12-20T08:05:05"),
            metadata: notice_meta,
            is_question: false,
        },
    )
    .unwrap();

    let ext_canon = ext_repo.canonicalize().unwrap();
    fs::write(
        reg_dir.join("ext.json"),
        serde_json::to_string(&DaemonEntry {
            pid: None,
            dir: ext_canon.to_string_lossy().into(),
            socket_path: None,
            archived: true,
        })
        .unwrap(),
    )
    .unwrap();

    let db = Db::open(tmp.path().join("cryohub.db")).unwrap();
    let sources = V1MigrationSources {
        registry_dir: reg_dir,
        target_chambers_root: target_root.clone(),
        tokens_path: None,
        push_path: None,
    };

    // Pre-seed a `prepared` journal row with `archived = 1, agents_md_owned = 1` (simulating crash
    // right after Phase 1 before Phase 2!) to verify Phase 1 -> Phase 2 resume preserves `archived`!
    let legacy_id = encode_id(&ext_canon);
    let pre_target = target_root.join("user-repo");
    db.write_tx(|tx| {
        tx.execute(
            "INSERT INTO v1_migration_journal (
                legacy_id, src_dir, slug, target_dir, chamber_id,
                is_managed_in_place, agents_md_owned,
                archived, intended_running, source_fingerprint, phase, updated_at
             ) VALUES (?1, ?2, 'user-repo', ?3, NULL, 0, 1, 1, 0, NULL, 'prepared', '2026-12-21T09:00:00')",
            rusqlite::params![
                legacy_id,
                ext_canon.to_string_lossy().as_ref(),
                pre_target.to_string_lossy().as_ref(),
            ],
        )?;
        Ok(())
    })
    .unwrap();

    // If a conflicting pre-existing AGENTS.md exists in external target dir, migration MUST fail closed!
    fs::create_dir_all(&pre_target).unwrap();
    fs::write(pre_target.join("AGENTS.md"), "# Conflicting content\n").unwrap();
    assert!(
        migrate_v1_into_db(&db, &sources).is_err(),
        "differing destination AGENTS.md must fail closed rather than silently overwrite"
    );
    fs::remove_file(pre_target.join("AGENTS.md")).unwrap();

    migrate_v1_into_db(&db, &sources).unwrap();

    let ch = db.resolve_chamber("user-repo").unwrap().unwrap();
    assert_eq!(
        ch.status,
        ChamberStatus::Archived,
        "resuming prepared journal row must preserve archived status"
    );
    assert_eq!(ch.watch_dirs, vec![ext_canon.join("data/in")]);
    assert!(ch.project_dirs.contains(&ext_canon));
    assert!(ch.dir_path.starts_with(&target_root));
    assert!(ch.dir_path.join("AGENTS.md").is_file());
    assert!(ext_repo.join("cryo.toml").is_file());

    // Two orphaned claims with same base text + attempt deduplicated into ONE retry (total = 4: 2 done + 1 pending fb + 1 retry).
    let todos = db.list_todos(&ch.id).unwrap();
    assert_eq!(todos.len(), 4);
    assert_eq!(todos[0].status, TodoStatus::Done);
    assert_eq!(todos[1].status, TodoStatus::Done);
    assert_eq!(todos[3].text, "Run solver (attempt 2)");
    assert_eq!(todos[3].attempts, 2);

    let fb = &db.list_feedback(&ch.id).unwrap()[0];
    assert_eq!(fb.status, FeedbackStatus::Promoted);
    assert_eq!(fb.promoted_todo_seq, Some(3));

    // Concurrent Claimed + Ringing v1 calls migrated cleanly without UNIQUE error!
    let c_claimed = db
        .get_call_request(&ch.id, "call-legacy-claimed")
        .unwrap()
        .unwrap();
    assert_eq!(c_claimed.status, CallRequestStatus::Missed);
    assert_eq!(
        c_claimed.unanswered_reason,
        Some(UnansweredReason::HungUpEarly)
    );
    let c_ringing = db
        .get_call_request(&ch.id, "call-legacy-ringing")
        .unwrap()
        .unwrap();
    assert_eq!(c_ringing.status, CallRequestStatus::Ringing);
    // Existing inbox receipt reconciled `unanswered_notified = true`!
    let c_notified = db
        .get_call_request(&ch.id, "call-already-notified")
        .unwrap()
        .unwrap();
    assert!(
        c_notified.unanswered_notified,
        "migrator must reconcile unanswered_notified from existing inbox receipts"
    );

    // Also verify startup reconciliation of an orphaned committed call transitions to HungUpEarly.
    let c2 = seed_chamber(&db, "orphan-call");
    let cr = db
        .create_call_request(
            &c2,
            None,
            "Active",
            "In progress",
            &[],
            CallUrgency::Normal,
            60,
            0,
            dt("2026-12-21T10:00:00"),
        )
        .unwrap();
    db.reserve_call_request(&c2, &cr.id, "r1", 30, false, dt("2026-12-21T10:00:05"))
        .unwrap();
    db.commit_call_reservation(&c2, &cr.id, "r1", dt("2026-12-21T10:00:10"))
        .unwrap();
    let recovered = db
        .reconcile_orphaned_active_calls(dt("2026-12-21T10:05:00"))
        .unwrap();
    assert_eq!(recovered.len(), 1);
    assert_eq!(
        recovered[0].unanswered_reason,
        Some(UnansweredReason::HungUpEarly)
    );
}

#[test]
fn v1_migrator_enforces_journal_integrity_partial_global_retry_and_workspace_security() {
    let tmp = TempDir::new().unwrap();
    let reg_dir = tmp.path().join("reg");
    let target_root = tmp.path().join("chambers");
    let ext_repo = tmp.path().join("ext-a");
    fs::create_dir_all(&reg_dir).unwrap();
    fs::create_dir_all(ext_repo.join("messages/attachments")).unwrap();
    fs::write(ext_repo.join("cryo.toml"), "agent = \"pi\"\n").unwrap();
    fs::write(ext_repo.join("plan.md"), "# Ext A\n").unwrap();
    fs::write(
        ext_repo.join("messages/attachments/secret.txt"),
        "top-secret",
    )
    .unwrap();

    let ext_canon = ext_repo.canonicalize().unwrap();
    fs::write(
        reg_dir.join("ext-a.json"),
        serde_json::to_string(&DaemonEntry {
            pid: None,
            dir: ext_canon.to_string_lossy().into(),
            socket_path: None,
            archived: false,
        })
        .unwrap(),
    )
    .unwrap();

    // Inject a push-store failure AFTER Chamber A completes so global migration stays incomplete.
    let push_path = tmp.path().join("cryohub-push.json");
    fs::write(
        &push_path,
        "{\"vapid_pkcs8_b64\":\"\",\"vapid_public_key_b64\":\"\"}",
    )
    .unwrap();

    let db = Db::open(tmp.path().join("cryohub.db")).unwrap();
    let sources = V1MigrationSources {
        registry_dir: reg_dir.clone(),
        target_chambers_root: target_root.clone(),
        tokens_path: None,
        push_path: Some(push_path.clone()),
    };

    // Run 1: ext-a reaches `completed`, push fails -> `v1_migrated_at` NOT published!
    assert!(migrate_v1_into_db(&db, &sources).is_err());
    assert!(db.get_meta(META_V1_MIGRATED_AT).unwrap().is_none());

    // Attachment copied into migrated workspace MUST have restrictive 0o600 permissions!
    let ch = db.resolve_chamber("ext-a").unwrap().unwrap();
    let att_mode = fs::metadata(ch.dir_path.join("attachments/secret.txt"))
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(
        att_mode, 0o600,
        "migrated attachments must preserve 0o600 mode"
    );

    // Unfinished global migration MUST prevent deleting or resetting the imported chamber!
    assert!(matches!(
        db.delete_chamber(&ch.id),
        Err(DbError::Conflict(_))
    ));
    assert!(matches!(
        db.reset_chamber_state(&ch.id),
        Err(DbError::Conflict(_))
    ));

    // Fix push store, then mutate ext-a (add a new TODO after ext-a was marked `completed`)!
    // Run 2 MUST detect the post-import mutation and refuse to publish `v1_migrated_at`!
    fs::remove_file(&push_path).unwrap();
    fs::write(
        ext_repo.join("todo.json"),
        "[{\"id\":1,\"text\":\"late todo\",\"done\":false,\"claimed\":false,\"at\":\"2026-12-22T10:00\",\"created\":\"2026-12-21T12:00:00\"}]",
    )
    .unwrap();
    assert!(
        migrate_v1_into_db(&db, &sources).is_err(),
        "new TODO added to completed external chamber before global completion must fail retry"
    );
    assert!(db.get_meta(META_V1_MIGRATED_AT).unwrap().is_none());
    fs::remove_file(ext_repo.join("todo.json")).unwrap();

    // Corrupt a copied workspace attachment -> global pre-completion audit MUST fail closed!
    fs::write(ch.dir_path.join("attachments/secret.txt"), "tampered").unwrap();
    assert!(migrate_v1_into_db(&db, &sources).is_err());
    fs::write(ch.dir_path.join("attachments/secret.txt"), "top-secret").unwrap();

    // Missing `prepared` chamber directory MUST fail closed without recreating it!
    let ghost = target_root.join("ghost-managed");
    db.write_tx(|tx| {
        tx.execute(
            "INSERT INTO v1_migration_journal (
                legacy_id, src_dir, slug, target_dir, chamber_id,
                archived, intended_running, source_fingerprint, phase, updated_at
             ) VALUES ('%2Fghost', ?1, 'ghost-managed', ?1, NULL, 0, 1, NULL, 'prepared', '2026-12-21T10:00:00')",
            [ghost.to_string_lossy().as_ref()],
        )?;
        Ok(())
    })
    .unwrap();
    assert!(migrate_v1_into_db(&db, &sources).is_err());
    assert!(
        !ghost.exists(),
        "prepared recovery must NEVER recreate a missing managed chamber directory"
    );
    db.write_tx(|tx| {
        tx.execute(
            "DELETE FROM v1_migration_journal WHERE legacy_id = '%2Fghost'",
            [],
        )?;
        Ok(())
    })
    .unwrap();

    // Symlinked intermediate `messages/` directory MUST fail closed!
    let outside = tmp.path().join("outside-msgs");
    fs::create_dir_all(outside.join("attachments")).unwrap();
    fs::write(outside.join("attachments/leak.txt"), "escaped").unwrap();
    let sym_ch = target_root.join("sym-ch");
    fs::create_dir_all(&sym_ch).unwrap();
    fs::write(sym_ch.join("cryo.toml"), "agent = \"pi\"\n").unwrap();
    symlink(&outside, sym_ch.join("messages")).unwrap();
    assert!(
        migrate_v1_into_db(&db, &sources).is_err(),
        "symlinked intermediate messages/ dir must be rejected"
    );
    fs::remove_dir_all(&sym_ch).unwrap();

    // Once clean, migration completes and publishes `v1_migrated_at`!
    migrate_v1_into_db(&db, &sources).unwrap();
    assert!(db.get_meta(META_V1_MIGRATED_AT).unwrap().is_some());
}

#[test]
fn v1_migrator_rejects_unsettled_call_journals_live_claim_leases_and_bad_call_ids() {
    let tmp = TempDir::new().unwrap();
    let reg_dir = tmp.path().join("reg");
    let target_root = tmp.path().join("chambers");
    let ch = target_root.join("calls-ch");
    fs::create_dir_all(&reg_dir).unwrap();
    fs::create_dir_all(ch.join("calls/requests")).unwrap();
    fs::create_dir_all(ch.join(".cryo/claims")).unwrap();
    fs::write(ch.join("cryo.toml"), "agent = \"pi\"\n").unwrap();

    let db = Db::open(tmp.path().join("cryohub.db")).unwrap();
    let sources = V1MigrationSources {
        registry_dir: reg_dir,
        target_chambers_root: target_root,
        tokens_path: None,
        push_path: None,
    };

    // 1. Unsettled `.cryo-displaced-*` marker in `calls/requests/` MUST fail migration.
    let disp = ch.join("calls/requests/.cryo-displaced-call-1.json");
    fs::write(&disp, "{}").unwrap();
    assert!(migrate_v1_into_db(&db, &sources).is_err());
    fs::remove_file(&disp).unwrap();

    // 2. Unsettled `.cryo-restore-*` marker in `calls/requests/` MUST fail migration.
    let rest = ch.join("calls/requests/.cryo-restore-call-1.json");
    fs::write(&rest, "{}").unwrap();
    assert!(migrate_v1_into_db(&db, &sources).is_err());
    fs::remove_file(&rest).unwrap();

    // 3. Call JSON whose internal `id` mismatches its filename stem MUST fail migration.
    let bad_call = CallRequest {
        id: "call-other".into(),
        subject: "Mismatch".into(),
        brief: "Wrong id".into(),
        files: vec![],
        urgency: CallUrgency::Normal,
        status: CallRequestStatus::Missed,
        created_at: "2026-12-21T08:00:00".into(),
        expires_at: "2026-12-21T08:05:00".into(),
        claimed_at: None,
        ended_at: Some("2026-12-21T08:05:00".into()),
        unanswered_reason: Some(UnansweredReason::Missed),
        unanswered_notified: false,
        dismissed: false,
        reservation_id: None,
        reservation_expires_at: None,
        prior_status: None,
        claim_leased: false,
    };
    let bad_call_path = ch.join("calls/requests/call-stem.json");
    fs::write(&bad_call_path, serde_json::to_string(&bad_call).unwrap()).unwrap();
    assert!(migrate_v1_into_db(&db, &sources).is_err());
    fs::remove_file(&bad_call_path).unwrap();

    // 4. Held voice-session claim lease (`.cryo/claims/<rid>.lock`) MUST fail migration.
    {
        let lease_path = ch.join(".cryo/claims/res-live-1.lock");
        let _lease =
            FileLock::try_lock_exclusive_in_existing_dir(&ch.join(".cryo/claims"), &lease_path)
                .unwrap()
                .unwrap();
        assert!(
            migrate_v1_into_db(&db, &sources).is_err(),
            "live voice-session claim lease must block migration"
        );
    }

    migrate_v1_into_db(&db, &sources).unwrap();
    assert!(db.get_meta(META_V1_MIGRATED_AT).unwrap().is_some());
}

#[test]
fn v1_migrator_enforces_strict_token_scopes_owner_removal_and_push_reconciliation() {
    let tmp = TempDir::new().unwrap();
    let reg_dir = tmp.path().join("reg");
    let target_root = tmp.path().join("chambers");
    let ch = target_root.join("alpha");
    fs::create_dir_all(&reg_dir).unwrap();
    fs::create_dir_all(&ch).unwrap();
    fs::write(ch.join("cryo.toml"), "agent = \"pi\"\n").unwrap();

    let ch_canon = ch.canonicalize().unwrap();
    let tokens_path = tmp.path().join("cryohub-tokens.json");
    let push_path = tmp.path().join("cryohub-push.json");
    let kp = VapidKeypair::generate().unwrap();

    // 1. Invalid v1 owner token (contains whitespace) MUST be rejected!
    fs::write(
        &tokens_path,
        serde_json::to_string(&TokenFile {
            owner: Some("invalid owner token".into()),
            invites: vec![],
        })
        .unwrap(),
    )
    .unwrap();
    let db = Db::open(tmp.path().join("cryohub.db")).unwrap();
    let sources = V1MigrationSources {
        registry_dir: reg_dir,
        target_chambers_root: target_root,
        tokens_path: Some(tokens_path.clone()),
        push_path: Some(push_path.clone()),
    };
    assert!(migrate_v1_into_db(&db, &sources).is_err());

    // 2. Scope `"alpha"` (generated v2 slug, NOT encoded legacy path!) MUST NOT grant access!
    //    Also inject a failing push store so migration stops after token import.
    fs::write(
        &tokens_path,
        serde_json::to_string(&TokenFile {
            owner: Some("owner-valid-1".into()),
            invites: vec![
                Invite {
                    token: "slug-spoof-tok".into(),
                    name: "spoof".into(),
                    chambers: vec!["alpha".into()],
                    access: InviteAccess::Visitor,
                    created_at: "2026-12-20T00:00:00".into(),
                    revoked_at: None,
                },
                Invite {
                    token: "legit-tok".into(),
                    name: "legit".into(),
                    chambers: vec![encode_id(&ch_canon)],
                    access: InviteAccess::Visitor,
                    created_at: "2026-12-20T00:00:00".into(),
                    revoked_at: None,
                },
            ],
        })
        .unwrap(),
    )
    .unwrap();
    fs::write(&push_path, "not-json").unwrap();
    assert!(migrate_v1_into_db(&db, &sources).is_err());
    assert!(
        db.verify_bearer("slug-spoof-tok").unwrap().is_none(),
        "raw v2 slug must NOT match legacy chamber scope"
    );
    assert!(db.verify_bearer("legit-tok").unwrap().is_some());
    assert!(db.verify_bearer("owner-valid-1").unwrap().is_some());

    // 3. Removing a previously imported token store before retry MUST fail closed!
    fs::remove_file(&tokens_path).unwrap();
    fs::write(
        &push_path,
        serde_json::json!({
            "vapid_pkcs8_b64": kp.pkcs8_b64,
            "vapid_public_key_b64": kp.public_key_b64,
            "next_revision": 5,
            "subscriptions": [
                {"endpoint": "https://push.example/a", "p256dh": "p1", "auth": "a1", "owner_gen": "g1", "created_at": "2026-12-20T00:00:00", "revision": 2},
                {"endpoint": "https://push.example/b", "p256dh": "p2", "auth": "a2", "owner_gen": "g1", "created_at": "2026-12-20T00:00:00", "revision": 3}
            ]
        })
        .to_string(),
    )
    .unwrap();
    assert!(
        migrate_v1_into_db(&db, &sources).is_err(),
        "disappearing previously imported token store must fail closed"
    );

    // 4. Restore token store with `owner: None` -> MUST revoke previously imported owner!
    fs::write(
        &tokens_path,
        serde_json::to_string(&TokenFile {
            owner: None,
            invites: vec![Invite {
                token: "legit-tok".into(),
                name: "legit".into(),
                chambers: vec![encode_id(&ch_canon)],
                access: InviteAccess::Visitor,
                created_at: "2026-12-20T00:00:00".into(),
                revoked_at: None,
            }],
        })
        .unwrap(),
    )
    .unwrap();
    migrate_v1_into_db(&db, &sources).unwrap();
    assert!(
        db.verify_bearer("owner-valid-1").unwrap().is_none(),
        "removed owner in v1 token store must revoke previously imported owner"
    );

    // 5. Simulate retry after push subscription `/a` refreshed (`revision=7, owner_gen=g2`)
    //    and `/b` unsubscribed -> replay MUST update `/a` AND delete `/b`!
    clear_migrated_marker(&db).unwrap();
    fs::write(
        &push_path,
        serde_json::json!({
            "vapid_pkcs8_b64": kp.pkcs8_b64,
            "vapid_public_key_b64": kp.public_key_b64,
            "next_revision": 8,
            "subscriptions": [
                {"endpoint": "https://push.example/a", "p256dh": "p1-new", "auth": "a1-new", "owner_gen": "g2", "created_at": "2026-12-20T00:00:00", "revision": 7}
            ]
        })
        .to_string(),
    )
    .unwrap();
    migrate_v1_into_db(&db, &sources).unwrap();
    let subs = db.list_push_subscriptions().unwrap();
    assert_eq!(subs.len(), 1);
    assert_eq!(subs[0].endpoint, "https://push.example/a");
    assert_eq!(subs[0].revision, 7);
    assert_eq!(subs[0].owner_gen.as_deref(), Some("g2"));
    assert_eq!(subs[0].p256dh, "p1-new");
}

#[test]
fn v1_migrator_handles_v1_todo_grammar_failed_outbox_isolation_and_copied_chamber_ids() {
    let tmp = TempDir::new().unwrap();
    let reg_dir = tmp.path().join("reg");
    let target_root = tmp.path().join("chambers");
    let ch_a = tmp.path().join("copy-a");
    let ch_b = tmp.path().join("copy-b");
    fs::create_dir_all(&reg_dir).unwrap();

    // Seed two independently registered chambers with IDENTICAL feedback & call IDs (copied history)!
    for ch in [&ch_a, &ch_b] {
        fs::create_dir_all(ch.join(".cryo")).unwrap();
        fs::create_dir_all(ch.join("calls/requests")).unwrap();
        fs::create_dir_all(ch.join("messages/outbox/failed")).unwrap();
        fs::create_dir_all(ch.join("messages/inbox/archive")).unwrap();
        fs::write(ch.join("cryo.toml"), "agent = \"pi\"\n").unwrap();
        fs::write(
            ch.join(".cryo/feedback.json"),
            serde_json::to_string(&vec![FeedbackItem {
                id: "fb-shared-id".into(),
                author: "guest".into(),
                text: "Shared feedback".into(),
                source: FeedbackSource::Text,
                status: FeedbackStatus::Open,
                created: "2026-12-21T08:00:00".into(),
                call_id: None,
                op_id: None,
                promoting_op_id: None,
                promoted_todo_id: None,
                promoted_at: None,
            }])
            .unwrap(),
        )
        .unwrap();
        let cr = CallRequest {
            id: "call-shared-id".into(),
            subject: "Shared call".into(),
            brief: "Brief".into(),
            files: vec![],
            urgency: CallUrgency::Normal,
            status: CallRequestStatus::Completed,
            created_at: "2026-12-21T08:00:00".into(),
            expires_at: "2026-12-21T08:05:00".into(),
            claimed_at: Some("2026-12-21T08:00:10".into()),
            ended_at: Some("2026-12-21T08:01:00".into()),
            unanswered_reason: None,
            unanswered_notified: false,
            dismissed: true,
            reservation_id: None,
            reservation_expires_at: None,
            prior_status: None,
            claim_leased: false,
        };
        fs::write(
            ch.join("calls/requests/call-shared-id.json"),
            serde_json::to_string(&cr).unwrap(),
        )
        .unwrap();
    }

    // Chamber A: v1 TODO scheduling grammar (`2026-03-02 10:00` must stay unscheduled!)
    // + failed outbound question (must NOT set `has_open_question`, preview, or appear in dialog,
    //   yet thread reference `outbox/<failed_fname>` MUST resolve!).
    fs::write(
        ch_a.join("todo.json"),
        serde_json::to_string(&vec![
            TodoItem {
                id: 1,
                text: "space separated invalid in v1".into(),
                done: false,
                claimed: false,
                claim_owner: None,
                at: "2026-03-02 10:00".into(),
                created: "2026-03-01T00:00:00".into(),
                op_id: None,
            },
            TodoItem {
                id: 2,
                text: "valid T timestamp".into(),
                done: false,
                claimed: false,
                claim_owner: None,
                at: "2026-03-02T14:00".into(),
                created: "2026-03-01T00:00:00".into(),
                op_id: None,
            },
            TodoItem {
                id: 3,
                text: "trailing space invalid in v1".into(),
                done: false,
                claimed: false,
                claim_owner: None,
                at: "2026-03-02T10:00 ".into(),
                created: "2026-03-01T00:00:00".into(),
                op_id: None,
            },
        ])
        .unwrap(),
    )
    .unwrap();

    // Legacy message WITHOUT a frontmatter timestamp -> must use pinned FD mtime fallback, NOT 1970 epoch!
    fs::write(
        ch_a.join("messages/inbox/archive/no_ts.md"),
        "---\nfrom: human\nsubject: No TS\n---\n\nFallback mtime message\n",
    )
    .unwrap();

    let failed_path = message::write_message(
        &ch_a,
        "outbox/failed",
        &Message {
            from: "agent".into(),
            subject: "Failed Q".into(),
            body: "Did this failed question leak?".into(),
            timestamp: dt("2026-12-21T08:00:00"),
            metadata: BTreeMap::new(),
            is_question: true,
        },
    )
    .unwrap();
    let failed_fname = failed_path
        .file_name()
        .unwrap()
        .to_string_lossy()
        .to_string();
    let mut follow_meta = BTreeMap::new();
    follow_meta.insert("thread_id".into(), format!("outbox/{failed_fname}"));
    message::write_message(
        &ch_a,
        "inbox/archive",
        &Message {
            from: "human".into(),
            subject: "Follow".into(),
            body: "Follow-up on failed root".into(),
            timestamp: dt("2026-12-21T08:05:00"),
            metadata: follow_meta,
            is_question: false,
        },
    )
    .unwrap();

    // Chamber B: blank whitespace-only `todo.json` (valid empty list in v1!).
    fs::write(ch_b.join("todo.json"), "   \n  ").unwrap();

    for (name, ch) in [("a.json", &ch_a), ("b.json", &ch_b)] {
        let canon = ch.canonicalize().unwrap();
        fs::write(
            reg_dir.join(name),
            serde_json::to_string(&DaemonEntry {
                pid: None,
                dir: canon.to_string_lossy().into(),
                socket_path: None,
                archived: false,
            })
            .unwrap(),
        )
        .unwrap();
    }

    let db = Db::open(tmp.path().join("cryohub.db")).unwrap();
    let sources = V1MigrationSources {
        registry_dir: reg_dir,
        target_chambers_root: target_root,
        tokens_path: None,
        push_path: None,
    };

    // Both copied chambers MUST migrate cleanly with ZERO UNIQUE constraint failures!
    migrate_v1_into_db(&db, &sources).unwrap();

    let rec_a = db.resolve_chamber("copy-a").unwrap().unwrap();
    let rec_b = db.resolve_chamber("copy-b").unwrap().unwrap();
    assert_eq!(db.list_feedback(&rec_a.id).unwrap().len(), 1);
    assert_eq!(db.list_feedback(&rec_b.id).unwrap().len(), 1);
    assert!(db
        .get_call_request(&rec_a.id, "call-shared-id")
        .unwrap()
        .is_some());
    assert!(db
        .get_call_request(&rec_b.id, "call-shared-id")
        .unwrap()
        .is_some());

    // Verify v1 TODO grammar: space-separated AND trailing-space stay unscheduled (`due_at == None`)!
    let todos_a = db.list_todos(&rec_a.id).unwrap();
    assert_eq!(todos_a[0].due_at, None);
    assert_eq!(todos_a[1].due_at.as_deref(), Some("2026-03-02T14:00:00"));
    assert_eq!(todos_a[2].due_at, None);
    assert!(db.list_todos(&rec_b.id).unwrap().is_empty());

    // Verify failed outbound question is excluded from summaries & dialog, yet thread alias works!
    let sum_a = db
        .list_chamber_summaries_at(dt("2026-12-21T09:00:00"))
        .unwrap()
        .into_iter()
        .find(|s| s.chamber.id == rec_a.id)
        .unwrap();
    assert!(!sum_a.has_open_question);
    assert_eq!(sum_a.unread_outbox_count, 0);
    assert_ne!(
        sum_a.last_message_preview.as_deref(),
        Some("Did this failed question leak?")
    );
    let dialog_a = db.list_dialog(&rec_a.id, None, &DialogFilter::All).unwrap();
    assert!(dialog_a
        .iter()
        .all(|m| m.body != "Did this failed question leak?"));

    // Querying `list_dialog` by the LEGACY alias (`outbox/<failed_fname>`) MUST still resolve
    // the surviving follow-up (even while omitting the failed root)!
    let alias_dialog = db
        .list_dialog(
            &rec_a.id,
            Some(&format!("outbox/{failed_fname}")),
            &DialogFilter::All,
        )
        .unwrap();
    assert_eq!(alias_dialog.len(), 1);
    assert_eq!(alias_dialog[0].body, "Follow-up on failed root");

    let all_msgs_a = db.list_messages(&rec_a.id, None).unwrap();
    let failed_msg = all_msgs_a
        .iter()
        .find(|m| m.body == "Did this failed question leak?")
        .unwrap();
    assert!(failed_msg.delivery_failed);
    let no_ts_msg = all_msgs_a
        .iter()
        .find(|m| m.body == "Fallback mtime message")
        .unwrap();
    assert!(
        !no_ts_msg.created_at.starts_with("1970-01-01"),
        "legacy message without frontmatter timestamp must use file mtime fallback, not epoch"
    );
    let follow_msg = all_msgs_a
        .iter()
        .find(|m| m.body == "Follow-up on failed root")
        .unwrap();
    assert_eq!(
        follow_msg.thread_id.as_deref(),
        Some(failed_msg.id.as_str()),
        "stable outbox/<failed_fname> thread reference must resolve to failed root ID"
    );

    // Cross-chamber capacity eviction with overlapping feedback ID (`fb-shared-id`):
    // dismissing & evicting `fb-shared-id` in `copy-a` MUST NOT delete `copy-b`'s `fb-shared-id`!
    db.dismiss_feedback(&rec_a.id, "fb-shared-id").unwrap();
    for i in 0..MAX_FEEDBACK_ITEMS {
        db.submit_feedback(
            &rec_a.id,
            "g",
            &format!("fill-{i}"),
            FeedbackSource::Text,
            None,
            None,
            None,
        )
        .unwrap();
    }
    assert!(
        db.list_feedback(&rec_a.id)
            .unwrap()
            .iter()
            .all(|f| f.id != "fb-shared-id"),
        "copy-a should have evicted its dismissed fb-shared-id"
    );
    assert!(
        db.list_feedback(&rec_b.id)
            .unwrap()
            .iter()
            .any(|f| f.id == "fb-shared-id" && f.status == FeedbackStatus::Open),
        "copy-a capacity eviction must NEVER delete copy-b's overlapping fb-shared-id"
    );
}

#[test]
fn v1_migrator_round5_source_identity_cutover_obligation_dead_lease_and_call_rules() {
    let tmp = TempDir::new().unwrap();
    let reg_dir = tmp.path().join("reg");
    let target_root = tmp.path().join("chambers");
    fs::create_dir_all(&reg_dir).unwrap();
    fs::create_dir_all(&target_root).unwrap();

    // 1. Call repository enforces v1 multiline subject/file validation, file normalization,
    //    ring timeout clamping [15..=600], and minimum 5s reservation TTL!
    let mem_db = Db::open_in_memory().unwrap();
    let cid = seed_chamber(&mem_db, "rules");
    let t0 = dt("2026-12-21T10:00:00");
    assert!(matches!(
        mem_db.create_call_request(
            &cid,
            None,
            "Line 1\nLine 2",
            "Brief",
            &[],
            CallUrgency::Normal,
            60,
            0,
            t0
        ),
        Err(DbError::Validation(_))
    ));
    assert!(matches!(
        mem_db.create_call_request(
            &cid,
            None,
            "Good",
            "Brief",
            &["bad\npath.rs".into()],
            CallUrgency::Normal,
            60,
            0,
            t0
        ),
        Err(DbError::Validation(_))
    ));
    let clamped = mem_db
        .create_call_request(
            &cid,
            None,
            "Clamped",
            "Brief",
            &["  a.rs ".into(), "a.rs".into(), "".into()],
            CallUrgency::Normal,
            0, // clamped to 15s
            0,
            t0,
        )
        .unwrap();
    assert_eq!(clamped.files, vec!["a.rs".to_string()]);
    assert_eq!(clamped.expires_at, "2026-12-21T10:00:15");
    let res = mem_db
        .reserve_call_request(&cid, &clamped.id, "r-clamp", 0, false, t0)
        .unwrap();
    assert_eq!(
        res.reservation_expires_at.as_deref(),
        Some("2026-12-21T10:00:05")
    );

    // 2. Replacing a `prepared` managed source dir with a symlink to an external chamber
    //    MUST fail closed without locking or archiving the external chamber!
    let ext_victim = tmp.path().join("external-victim");
    fs::create_dir_all(&ext_victim).unwrap();
    fs::write(ext_victim.join("cryo.toml"), "agent = \"pi\"\n").unwrap();
    let managed_ch = target_root.join("managed-swap");
    fs::create_dir_all(&managed_ch).unwrap();
    fs::write(managed_ch.join("cryo.toml"), "agent = \"pi\"\n").unwrap();
    fs::write(managed_ch.join("plan.md"), "# Plan A\n").unwrap();

    // Seed a failing `.cryo-rmiso.*` artifact first -> must fail closed!
    let rmiso = managed_ch.join(".cryo-rmiso.999.0.abcd");
    fs::create_dir_all(&rmiso).unwrap();
    let db = Db::open(tmp.path().join("cryohub.db")).unwrap();
    let sources = V1MigrationSources {
        registry_dir: reg_dir.clone(),
        target_chambers_root: target_root.clone(),
        tokens_path: None,
        push_path: None,
    };
    assert!(
        migrate_v1_into_db(&db, &sources).is_err(),
        "interrupted .cryo-rmiso.* artifact must fail closed"
    );
    fs::remove_dir_all(&rmiso).unwrap();

    // Corrupt reply-obligation.json (non-boolean `delivered` and path-traversal filename) MUST fail closed!
    fs::create_dir_all(managed_ch.join(".cryo")).unwrap();
    fs::write(
        managed_ch.join(".cryo/reply-obligation.json"),
        "{\"id\":\"ob1\",\"filenames\":[\"a.md\"],\"delivered\":\"not-a-bool\"}",
    )
    .unwrap();
    assert!(migrate_v1_into_db(&db, &sources).is_err());
    fs::write(
        managed_ch.join(".cryo/reply-obligation.json"),
        "{\"id\":\"ob1\",\"filenames\":[\"../escape.md\"],\"delivered\":true}",
    )
    .unwrap();
    assert!(migrate_v1_into_db(&db, &sources).is_err());
    fs::remove_file(managed_ch.join(".cryo/reply-obligation.json")).unwrap();

    // The failed attempt above left `managed-swap` in real `phase = 'prepared'` with
    // `agents_md_owned = 1`, real `(src_dev, src_ino)`, and `# Plan A` copied to `AGENTS.md`.
    // Editing `plan.md` to `# Plan B` MUST fail closed on retry instead of keeping stale AGENTS.md!
    let managed_canon = managed_ch.canonicalize().unwrap();
    let managed_legacy = encode_id(&managed_canon);
    assert_eq!(
        fs::read_to_string(managed_canon.join("AGENTS.md")).unwrap(),
        "# Plan A\n"
    );
    fs::write(managed_canon.join("plan.md"), "# Plan B\n").unwrap();
    assert!(
        migrate_v1_into_db(&db, &sources).is_err(),
        "stale managed AGENTS.md when plan.md changed must fail closed"
    );

    // Replace `managed-swap` directory with a symlink pointing to `external-victim`!
    fs::remove_dir_all(&managed_canon).unwrap();
    symlink(&ext_victim, &managed_canon).unwrap();
    assert!(
        migrate_v1_into_db(&db, &sources).is_err(),
        "replaced managed directory symlink must fail closed"
    );
    assert!(
        ext_victim.join("cryo.toml").is_file(),
        "external victim must NEVER be archived when managed source was replaced by a symlink"
    );
    assert!(!ext_victim.join(".cryo-v1-backup").exists());
    fs::remove_file(&managed_canon).unwrap();
    db.write_tx(|tx| {
        tx.execute(
            "DELETE FROM v1_migration_journal WHERE legacy_id = ?1",
            [&managed_legacy],
        )?;
        Ok(())
    })
    .unwrap();

    // 3. Changed `target_chambers_root` between attempts MUST fail closed!
    let other_root = tmp.path().join("other-chambers");
    let bad_root_sources = V1MigrationSources {
        registry_dir: reg_dir.clone(),
        target_chambers_root: other_root,
        tokens_path: None,
        push_path: None,
    };
    assert!(
        migrate_v1_into_db(&db, &bad_root_sources).is_err(),
        "changing target_chambers_root between migration attempts must fail closed"
    );

    // 4. Registered symlink alias + dead leased committed call returning to `Ringing`
    //    + unverified non-migrated DB chamber excluded from token scope map
    //    + omitting previously configured `tokens_path` fails closed!
    let real_ext = tmp.path().join("real-ext");
    fs::create_dir_all(real_ext.join("calls/requests")).unwrap();
    fs::write(real_ext.join("cryo.toml"), "agent = \"pi\"\n").unwrap();
    let dead_leased = CallRequest {
        id: "call-dead-lease".into(),
        subject: "Leased ring".into(),
        brief: "Dead hub lease".into(),
        files: vec![],
        urgency: CallUrgency::Normal,
        status: CallRequestStatus::Claimed,
        created_at: "2099-01-01T00:00:00".into(),
        expires_at: "2099-01-01T00:05:00".into(),
        claimed_at: Some("2099-01-01T00:00:10".into()),
        ended_at: None,
        unanswered_reason: None,
        unanswered_notified: false,
        dismissed: false,
        reservation_id: Some("res-dead".into()),
        reservation_expires_at: None,
        prior_status: Some(CallRequestStatus::Ringing),
        claim_leased: true,
    };
    fs::write(
        real_ext.join("calls/requests/call-dead-lease.json"),
        serde_json::to_string(&dead_leased).unwrap(),
    )
    .unwrap();
    let alias_link = tmp.path().join("alias-ext");
    symlink(&real_ext, &alias_link).unwrap();
    fs::write(
        reg_dir.join("alias.json"),
        serde_json::to_string(&DaemonEntry {
            pid: None,
            dir: alias_link.to_string_lossy().into(),
            socket_path: None,
            archived: false,
        })
        .unwrap(),
    )
    .unwrap();

    // Unverified pre-existing v2 chamber with a populated `legacy_id` (no journal entry):
    let unverified_path = tmp.path().join("unverified");
    let mut unverified_spec = NewChamber::new("unverified", unverified_path.clone());
    unverified_spec.legacy_id = Some(encode_id(&unverified_path));
    db.create_chamber(&unverified_spec).unwrap();

    let tokens_path = tmp.path().join("cryohub-tokens.json");
    let real_canon = real_ext.canonicalize().unwrap();
    fs::write(
        &tokens_path,
        serde_json::to_string(&TokenFile {
            owner: Some("owner-tok-r5".into()),
            invites: vec![
                Invite {
                    token: "unverified-invite".into(),
                    name: "unverified".into(),
                    chambers: vec![encode_id(&unverified_path)],
                    access: InviteAccess::Visitor,
                    created_at: "2026-12-20T00:00:00".into(),
                    revoked_at: None,
                },
                Invite {
                    token: "verified-invite".into(),
                    name: "verified".into(),
                    chambers: vec![encode_id(&real_canon)],
                    access: InviteAccess::Visitor,
                    created_at: "2026-12-20T00:00:00".into(),
                    revoked_at: None,
                },
            ],
        })
        .unwrap(),
    )
    .unwrap();

    let push_path = tmp.path().join("cryohub-push.json");
    fs::write(&push_path, "invalid-json").unwrap();
    let sources_with_stores = V1MigrationSources {
        registry_dir: reg_dir.clone(),
        target_chambers_root: target_root.clone(),
        tokens_path: Some(tokens_path.clone()),
        push_path: Some(push_path.clone()),
    };
    // Fails at push store AFTER importing tokens + registered alias chamber.
    assert!(migrate_v1_into_db(&db, &sources_with_stores).is_err());

    // Omitting `tokens_path` on retry MUST fail closed!
    let omit_tokens_sources = V1MigrationSources {
        registry_dir: reg_dir,
        target_chambers_root: target_root,
        tokens_path: None,
        push_path: Some(push_path.clone()),
    };
    assert!(
        migrate_v1_into_db(&db, &omit_tokens_sources).is_err(),
        "omitting previously configured tokens_path on retry must fail closed"
    );

    // Fix push store -> complete cleanly!
    let kp = VapidKeypair::generate().unwrap();
    fs::write(
        &push_path,
        serde_json::json!({
            "vapid_pkcs8_b64": kp.pkcs8_b64,
            "vapid_public_key_b64": kp.public_key_b64,
            "next_revision": 1,
            "subscriptions": []
        })
        .to_string(),
    )
    .unwrap();
    migrate_v1_into_db(&db, &sources_with_stores).unwrap();

    // Verify registered symlink alias resolved to `real-ext`, dead leased call returned to `Ringing`,
    // verified invite works, AND unverified chamber's invite was NOT granted access!
    let migrated_ext = db.resolve_chamber("real-ext").unwrap().unwrap();
    let dead_call = db
        .get_call_request(&migrated_ext.id, "call-dead-lease")
        .unwrap()
        .unwrap();
    assert_eq!(
        dead_call.status,
        CallRequestStatus::Ringing,
        "unexpired dead leased claim must restore to Ringing (v1 semantics)"
    );
    assert!(db.verify_bearer("verified-invite").unwrap().is_some());
    assert!(
        db.verify_bearer("unverified-invite").unwrap().is_none(),
        "unverified non-migrated DB chamber must NOT be authorized by legacy scope map"
    );
}
