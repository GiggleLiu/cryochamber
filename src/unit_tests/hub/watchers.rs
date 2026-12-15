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
        if reg.inner.lock().unwrap().len() == 1 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert_eq!(reg.inner.lock().unwrap().len(), 1);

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
    assert_eq!(reg.inner.lock().unwrap().len(), 1);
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
    assert_eq!(reg.inner.lock().unwrap().len(), 1);

    reg.drop_watcher(dir.path());
    assert_eq!(reg.inner.lock().unwrap().len(), 0);

    for _ in 0..10 {
        reg.ensure_watching("x".into(), dir.path(), tx.clone());
        if reg.inner.lock().unwrap().len() == 1 {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    assert_eq!(reg.inner.lock().unwrap().len(), 1);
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
