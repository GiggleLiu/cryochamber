use super::*;

#[test]
fn message_direction_for_path_classifies_inbox_and_outbox_paths() {
    let dir = tempfile::tempdir().unwrap();
    let inbox = dir.path().join("messages").join("inbox");
    let outbox = dir.path().join("messages").join("outbox");

    assert_eq!(
        message_direction_for_path(&inbox.join("incoming.md"), &inbox, &outbox),
        Some(MessageDirection::Inbox)
    );
    assert_eq!(
        message_direction_for_path(&outbox.join("reply.md"), &inbox, &outbox),
        Some(MessageDirection::Outbox)
    );
    assert_eq!(
        message_direction_for_path(&dir.path().join("elsewhere.md"), &inbox, &outbox),
        None
    );
}

#[test]
fn classify_message_event_paths_filters_kind_extension_and_direction() {
    let dir = tempfile::tempdir().unwrap();
    let inbox = dir.path().join("messages").join("inbox");
    let outbox = dir.path().join("messages").join("outbox");
    let event = NotifyEvent {
        kind: EventKind::Create(notify::event::CreateKind::File),
        paths: vec![
            inbox.join("incoming.md"),
            outbox.join("reply.md"),
            inbox.join("ignore.txt"),
            dir.path().join("elsewhere.md"),
        ],
        attrs: Default::default(),
    };

    let classified = classify_message_event_paths(&event, &inbox, &outbox);

    assert_eq!(
        classified,
        vec![
            MessageEventPath {
                path: inbox.join("incoming.md"),
                direction: MessageDirection::Inbox,
            },
            MessageEventPath {
                path: outbox.join("reply.md"),
                direction: MessageDirection::Outbox,
            },
        ]
    );
}

#[tokio::test]
async fn watcher_emits_new_message_event_with_chamber_id_and_mailbox_id() {
    let dir = tempfile::tempdir().unwrap();
    crate::message::ensure_dirs(dir.path()).unwrap();

    let (tx, mut rx) = tokio::sync::broadcast::channel::<SseEvent>(16);
    let reg = WatcherRegistry::new();
    for _ in 0..20 {
        reg.ensure_watching("cham-1".into(), dir.path(), tx.clone());
        if reg.active_count() == 1 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert_eq!(reg.active_count(), 1);

    // Give the OS watcher a moment to register before writing the file.
    tokio::time::sleep(std::time::Duration::from_millis(250)).await;

    let msg = crate::message::Message {
        from: "tester".into(),
        subject: "hi".into(),
        body: "yo".into(),
        timestamp: chrono::Local::now().naive_local(),
        metadata: Default::default(),
        is_question: false,
    };
    crate::message::write_message(dir.path(), "inbox", &msg).unwrap();

    // Wait up to 3 seconds for the event (notify + fs flush is racy)
    let event = tokio::time::timeout(std::time::Duration::from_secs(3), rx.recv())
        .await
        .expect("timed out waiting for watcher event")
        .expect("channel closed");

    // The id must be the one the messages list reports for the same file, so
    // the client can dedupe the pushed message against a later refetch.
    let listed = crate::chamber_status::messages(dir.path());
    assert_eq!(listed.len(), 1);

    match event {
        SseEvent::NewMessage {
            id,
            chamber_id,
            direction,
            ..
        } => {
            assert_eq!(chamber_id, "cham-1");
            assert_eq!(direction, "inbox");
            assert!(!id.is_empty(), "watcher must emit a mailbox id");
            assert_eq!(id, listed[0].id);
        }
        other => panic!("expected NewMessage, got {:?}", other),
    }
}

#[test]
fn ensure_watching_is_idempotent() {
    let dir = tempfile::tempdir().unwrap();
    crate::message::ensure_dirs(dir.path()).unwrap();
    let (tx, _rx) = tokio::sync::broadcast::channel::<SseEvent>(16);
    let reg = WatcherRegistry::new();
    reg.ensure_watching("x".into(), dir.path(), tx.clone());
    reg.ensure_watching("x".into(), dir.path(), tx);
    assert_eq!(reg.active_count(), 1);
}

#[test]
fn drop_watcher_allows_ensure_watching_to_rebuild() {
    // Reset archives `messages/` and then re-creates it; the stale notify
    // handle is left watching the moved directory. `drop_watcher` lets the
    // refresh pass rebuild the watcher for the fresh path.
    let dir = tempfile::tempdir().unwrap();
    crate::message::ensure_dirs(dir.path()).unwrap();
    let (tx, _rx) = tokio::sync::broadcast::channel::<SseEvent>(16);
    let reg = WatcherRegistry::new();
    reg.ensure_watching("x".into(), dir.path(), tx.clone());
    assert_eq!(reg.active_count(), 1);

    reg.drop_watcher(dir.path());
    assert_eq!(reg.active_count(), 0);

    for _ in 0..10 {
        reg.ensure_watching("x".into(), dir.path(), tx.clone());
        if reg.active_count() == 1 {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    assert_eq!(reg.active_count(), 1);
}

#[test]
fn log_tailer_handles_appends_split_utf8_and_equal_size_replacement() {
    use std::io::Write;
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("cryo.log");
    std::fs::write(&log, "line 1\n").unwrap();
    let mut tailer = LogTailer::from_existing(&log);

    // Unchanged file yields no rotation and no lines.
    assert_eq!(tailer.poll_delta(&log), (false, Vec::new()));

    // Split multibyte UTF-8 character across two polls (no trailing newline yet).
    let utf8_line = "你好世界\n".as_bytes();
    {
        let mut f = std::fs::OpenOptions::new().append(true).open(&log).unwrap();
        f.write_all(&utf8_line[..4]).unwrap();
    }
    assert_eq!(tailer.poll_delta(&log), (false, Vec::new()));
    {
        let mut f = std::fs::OpenOptions::new().append(true).open(&log).unwrap();
        f.write_all(&utf8_line[4..]).unwrap();
    }
    assert_eq!(
        tailer.poll_delta(&log),
        (false, vec!["你好世界".to_string()])
    );

    // Truncating / shrinking reports rotated=true and reads from start.
    std::fs::write(&log, "fresh\n").unwrap();
    assert_eq!(tailer.poll_delta(&log), (true, vec!["fresh".to_string()]));

    // Atomic file replacement with equal or larger length is still detected via inode.
    let tmp = dir.path().join("cryo.log.new");
    std::fs::write(&tmp, "replacement line one\nreplacement line two\n").unwrap();
    std::fs::rename(&tmp, &log).unwrap();
    assert_eq!(
        tailer.poll_delta(&log),
        (
            true,
            vec![
                "replacement line one".to_string(),
                "replacement line two".to_string()
            ]
        )
    );
}

#[test]
fn log_tailer_handles_large_batch_and_oversized_split_utf8() {
    use std::io::Write;
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("cryo.log");
    std::fs::write(&log, "").unwrap();
    let mut tailer = LogTailer::from_existing(&log);

    // Large multi-line append is drained in a single linear pass.
    let mut batch = String::new();
    for i in 0..2000 {
        batch.push_str(&format!("entry-{i}\r\n"));
    }
    std::fs::write(&log, &batch).unwrap();
    let (_, lines) = tailer.poll_delta(&log);
    assert_eq!(lines.len(), 2000);
    assert_eq!(lines[0], "entry-0");
    assert_eq!(lines[1999], "entry-1999");

    // Oversized unterminated line ending mid-3-byte UTF-8 char preserves the
    // trailing partial character instead of corrupting it with U+FFFD.
    let mut oversized = vec![b'a'; MAX_PENDING_LOG_LINE_BYTES];
    let cjk = "中".as_bytes(); // 3 bytes: E4 B8 AD
    oversized.extend_from_slice(&cjk[..2]);
    {
        let mut f = std::fs::OpenOptions::new().append(true).open(&log).unwrap();
        f.write_all(&oversized).unwrap();
    }
    let (_, flushed) = tailer.poll_delta(&log);
    assert_eq!(flushed.len(), 1);
    assert_eq!(flushed[0].len(), MAX_PENDING_LOG_LINE_BYTES);
    assert!(!flushed[0].contains('\u{FFFD}'));

    // Remaining byte plus newline completes the CJK character cleanly.
    {
        let mut f = std::fs::OpenOptions::new().append(true).open(&log).unwrap();
        f.write_all(&[cjk[2], b'\n']).unwrap();
    }
    assert_eq!(tailer.poll_delta(&log), (false, vec!["中".to_string()]));
}

#[tokio::test]
async fn round77_p2_4_watcher_quiesced_before_delete_leaves_no_stray_lock_dir() {
    let ws = tempfile::tempdir().unwrap();
    let chamber = ws.path().join("managed-chamber");
    std::fs::create_dir_all(&chamber).unwrap();
    std::fs::write(chamber.join("cryo.toml"), "agent = \"/bin/sh\"\n").unwrap();
    crate::message::ensure_dirs(&chamber).unwrap();

    let (tx, _rx) = tokio::sync::broadcast::channel::<SseEvent>(16);
    let reg = WatcherRegistry::new();
    reg.ensure_watching("managed-chamber".into(), &chamber, tx);

    let started = std::time::Instant::now();
    reg.drop_watcher_quiesced(&chamber).await;
    assert!(
        started.elapsed() < std::time::Duration::from_millis(250),
        "drop_watcher_quiesced should wake and join poll thread promptly via Condvar"
    );
    assert!(
        !chamber.join(".cryo").exists(),
        "watcher polling a chamber with no calls/requests must not create .cryo/"
    );

    let outcome = crate::hub::lifecycle::delete_chamber(ws.path(), &chamber).unwrap();
    assert!(outcome.deleted_files);
    assert!(
        !chamber.exists(),
        "managed chamber directory must be removed completely without stray lock files"
    );
}

#[tokio::test]
async fn round78_p2_3_suppress_and_quiesce_blocks_overlapping_watcher_recreation() {
    let ws = tempfile::tempdir().unwrap();
    let chamber = ws.path().join("managed-chamber");
    std::fs::create_dir_all(&chamber).unwrap();
    std::fs::write(chamber.join("cryo.toml"), "agent = \"/bin/sh\"\n").unwrap();
    crate::message::ensure_dirs(&chamber).unwrap();

    let (tx, _rx) = tokio::sync::broadcast::channel::<SseEvent>(16);
    let reg = WatcherRegistry::new();
    reg.ensure_watching("managed-chamber".into(), &chamber, tx.clone());
    assert_eq!(reg.active_count(), 1);

    let guard = reg.suppress_and_quiesce(&chamber).await;
    assert_eq!(reg.active_count(), 0);

    // An overlapping refresh attempting to re-register while suppressed is ignored.
    reg.ensure_watching("managed-chamber".into(), &chamber, tx.clone());
    assert_eq!(reg.active_count(), 0);

    let outcome = crate::hub::lifecycle::delete_chamber(ws.path(), &chamber).unwrap();
    assert!(outcome.deleted_files);
    assert!(!chamber.exists());

    // Even after the guard drops, a stale refresh snapshot for the deleted path
    // must NOT recreate the chamber directory via pathname `create_dir_all`.
    drop(guard);
    reg.ensure_watching("managed-chamber".into(), &chamber, tx);
    assert_eq!(reg.active_count(), 0);
    assert!(
        !chamber.exists(),
        "stale watcher registration must never recreate a deleted chamber directory"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn round78_p3_2_fifo_at_timer_json_does_not_block_watcher_quiesce() {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    let ws = tempfile::tempdir().unwrap();
    let chamber = ws.path().join("fifo-chamber");
    std::fs::create_dir_all(&chamber).unwrap();
    crate::message::ensure_dirs(&chamber).unwrap();

    let fifo_path = chamber.join("timer.json");
    let c_fifo = CString::new(fifo_path.as_os_str().as_bytes()).unwrap();
    assert_eq!(
        unsafe { libc::mkfifo(c_fifo.as_ptr(), 0o600) },
        0,
        "mkfifo at timer.json should succeed"
    );

    let (tx, _rx) = tokio::sync::broadcast::channel::<SseEvent>(16);
    let reg = WatcherRegistry::new();
    reg.ensure_watching("fifo-chamber".into(), &chamber, tx);
    assert_eq!(reg.active_count(), 1);

    // Let the poll loop tick at least once against the FIFO.
    tokio::time::sleep(std::time::Duration::from_millis(600)).await;

    tokio::time::timeout(
        std::time::Duration::from_secs(1),
        reg.drop_watcher_quiesced(&chamber),
    )
    .await
    .expect("watcher quiesce must not hang on a FIFO at timer.json");
    assert_eq!(reg.active_count(), 0);
}

#[cfg(unix)]
#[tokio::test]
async fn round79_p2_4_overlapping_suppressors_share_quiescence_and_restore_watcher_on_survival() {
    let ws = tempfile::tempdir().unwrap();
    let chamber = ws.path().join("alpha");
    std::fs::create_dir_all(&chamber).unwrap();
    crate::config::save_config(
        &chamber.join("cryo.toml"),
        &crate::config::CryoConfig::default(),
    )
    .unwrap();
    let now = chrono::Local::now().naive_local();
    let _req = crate::call_request::create_call_request(
        &chamber,
        "Ring",
        "Body",
        &[],
        crate::call_request::CallUrgency::Normal,
        now,
        &crate::hub::voice::config::OutboundCallConfig::default(),
    )
    .unwrap();

    let app = std::sync::Arc::new(crate::hub::state::AppState::local_only(
        ws.path().to_path_buf(),
    ));
    app.refresh();
    let canon = chamber.canonicalize().unwrap();
    app.wire_watchers_real_for_test();
    assert_eq!(app.watchers.active_count(), 1);

    // Hold `.reset.lock` so the watcher poll thread blocks inside `list_ringing_now`.
    let reset_lock = crate::lifecycle::chamber_reset_lock(&canon).unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(650)).await;

    // Launch TWO overlapping suppressors on the same path; NEITHER may return
    // before the single watcher poll thread exits!
    let w1 = app.watchers.clone();
    let p1 = canon.clone();
    let sup1 = tokio::spawn(async move { w1.suppress_and_quiesce(&p1).await });
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    let w2 = app.watchers.clone();
    let p2 = canon.clone();
    let sup2 = tokio::spawn(async move { w2.suppress_and_quiesce(&p2).await });
    tokio::time::sleep(std::time::Duration::from_millis(80)).await;

    assert!(
        !sup1.is_finished(),
        "first suppressor must await poll thread"
    );
    assert!(
        !sup2.is_finished(),
        "second overlapping suppressor must also await the shared poll-thread exit"
    );

    drop(reset_lock);
    let g1 = tokio::time::timeout(std::time::Duration::from_secs(3), sup1)
        .await
        .unwrap()
        .unwrap();
    let g2 = tokio::time::timeout(std::time::Duration::from_secs(3), sup2)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(app.watchers.active_count(), 0);

    // While either guard is held, reconciliation keeps the chamber suppressed.
    drop(g1);
    app.wire_watchers_real_for_test();
    assert_eq!(app.watchers.active_count(), 0);

    // Once the final suppression guard drops (simulating a surviving chamber
    // after failed delete), reconciliation restores exactly one watcher.
    drop(g2);
    app.wire_watchers_real_for_test();
    assert_eq!(
        app.watchers.active_count(),
        1,
        "surviving eligible chamber must have its watcher restored after final suppression drop"
    );
    app.watchers.drop_watcher_quiesced(&canon).await;
}

#[cfg(unix)]
#[tokio::test]
async fn round80_p2_7_external_reset_drifts_and_replaces_stale_watcher() {
    let state_home = tempfile::tempdir().unwrap();
    let _state = crate::test_support::EnvVarGuard::set_path("XDG_STATE_HOME", state_home.path());
    let ws = tempfile::tempdir().unwrap();
    let chamber = ws.path().join("alpha");
    std::fs::create_dir_all(&chamber).unwrap();
    crate::config::save_config(
        &chamber.join("cryo.toml"),
        &crate::config::CryoConfig::default(),
    )
    .unwrap();
    crate::registry::remember_chamber(&chamber).unwrap();

    let app = std::sync::Arc::new(crate::hub::state::AppState::with_discovery_options(
        ws.path().to_path_buf(),
        crate::hub::discovery::DiscoveryOptions::all_chambers(),
    ));
    let mut last = 0u64;
    app.registry_poll_once(&mut last);
    app.wire_watchers_real_for_test();
    let canon = chamber.canonicalize().unwrap();
    let before_id = app
        .watchers
        .watched_identity(&canon)
        .expect("initial watcher must be installed");
    assert!(before_id.inbox_id.is_some());

    // Simulate external `cryo reset` / `cryo clean` (without touching registry).
    crate::lifecycle::archive_runtime(&canon).unwrap();
    crate::channel::MessageStore::new(canon.clone())
        .ensure_dirs()
        .unwrap();

    // Registry poll MUST detect external generation/mailbox drift and refresh
    // cached generation even though registry `.json` files did not change.
    app.registry_poll_once(&mut last);
    app.wire_watchers_real_for_test();

    let after_id = app
        .watchers
        .watched_identity(&canon)
        .expect("replacement watcher must be installed");
    assert_ne!(
        before_id.generation, after_id.generation,
        "watcher must be replaced with the new generation after external reset"
    );
    assert_ne!(
        before_id.inbox_id, after_id.inbox_id,
        "watcher must reattach to the new messages/inbox directory inode"
    );
    let id = crate::hub::discovery::encode_id(&canon);
    let (_, entry) = app.resolve(&id).unwrap();
    assert_eq!(
        entry.generation.as_deref(),
        Some(after_id.generation.as_str())
    );
    app.watchers.drop_watcher_quiesced(&canon).await;
}

#[cfg(unix)]
#[tokio::test]
async fn round81_p2_9_failed_watcher_replacement_self_heals_without_registry_change() {
    struct ResetWatcherFailGuard;
    impl Drop for ResetWatcherFailGuard {
        fn drop(&mut self) {
            TEST_FAIL_NEXT_WATCHER_SPAWN.with(|f| f.set(false));
        }
    }
    let _reset = ResetWatcherFailGuard;

    let state_home = tempfile::tempdir().unwrap();
    let _state = crate::test_support::EnvVarGuard::set_path("XDG_STATE_HOME", state_home.path());
    let ws = tempfile::tempdir().unwrap();
    let chamber = ws.path().join("alpha");
    std::fs::create_dir_all(&chamber).unwrap();
    crate::config::save_config(
        &chamber.join("cryo.toml"),
        &crate::config::CryoConfig::default(),
    )
    .unwrap();
    crate::registry::remember_chamber(&chamber).unwrap();

    let app = std::sync::Arc::new(crate::hub::state::AppState::with_discovery_options(
        ws.path().to_path_buf(),
        crate::hub::discovery::DiscoveryOptions::all_chambers(),
    ));
    let mut last = 0u64;
    app.registry_poll_once(&mut last);
    assert!(!app.wire_watchers_real_for_test());
    let canon = chamber.canonicalize().unwrap();
    let before_id = app
        .watchers
        .watched_identity(&canon)
        .expect("initial watcher must be installed");
    assert_eq!(app.watchers.active_count(), 1);

    // Simulate external reset + recreate mailboxes (registry untouched).
    crate::lifecycle::archive_runtime(&canon).unwrap();
    crate::channel::MessageStore::new(canon.clone())
        .ensure_dirs()
        .unwrap();

    // Inject transient watcher replacement failure: stale watcher is torn down
    // and replacement fails -> active_count drops to 0.
    TEST_FAIL_NEXT_WATCHER_SPAWN.with(|f| f.set(true));
    app.registry_poll_once(&mut last);
    assert_eq!(
        app.watchers.active_count(),
        0,
        "failed watcher replacement leaves chamber temporarily unwatched"
    );

    // Next registry poll (with ZERO registry modifications!) MUST detect the
    // missing watcher / armed failure flag and reinstall the fresh watcher!
    app.registry_poll_once(&mut last);
    let after_id = app
        .watchers
        .watched_identity(&canon)
        .expect("next poll must self-heal and reinstall replacement watcher");
    assert_eq!(app.watchers.active_count(), 1);
    assert_ne!(before_id.generation, after_id.generation);
    assert_ne!(before_id.inbox_id, after_id.inbox_id);
    app.watchers.drop_watcher_quiesced(&canon).await;
}
