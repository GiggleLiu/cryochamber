use cryochamber::zulip_sync::{
    initial_last_message_id, load_sync_state, remember_seen_message_id, save_sync_state,
    ZulipSyncState,
};

#[test]
fn test_zulip_sync_state_roundtrip() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("zulip-sync.json");

    let state = ZulipSyncState {
        site: "https://zulip.example.com".to_string(),
        stream: "cryochamber".to_string(),
        stream_id: 42,
        self_email: "bot@example.com".to_string(),
        topic: Some("my-project".to_string()),
        last_message_id: Some(12345),
        last_pushed_session: Some(3),
        last_pushed_run_id: Some("run-abc".to_string()),
    };
    save_sync_state(&path, &state).unwrap();
    let loaded = load_sync_state(&path).unwrap().unwrap();

    assert_eq!(loaded.site, "https://zulip.example.com");
    assert_eq!(loaded.stream, "cryochamber");
    assert_eq!(loaded.stream_id, 42);
    assert_eq!(loaded.self_email, "bot@example.com");
    assert_eq!(loaded.topic, Some("my-project".to_string()));
    assert_eq!(loaded.last_message_id, Some(12345));
    assert_eq!(loaded.last_pushed_session, Some(3));
    assert_eq!(loaded.last_pushed_run_id.as_deref(), Some("run-abc"));
}

#[test]
fn test_zulip_sync_state_missing_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("zulip-sync.json");
    let loaded = load_sync_state(&path).unwrap();
    assert!(loaded.is_none());
}

#[test]
fn test_zulip_sync_state_defaults() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("zulip-sync.json");

    let state = ZulipSyncState {
        site: "https://z.example.com".to_string(),
        stream: "test".to_string(),
        stream_id: 1,
        self_email: "bot@z.example.com".to_string(),
        topic: None,
        last_message_id: None,
        last_pushed_session: None,
        last_pushed_run_id: None,
    };
    save_sync_state(&path, &state).unwrap();
    let loaded = load_sync_state(&path).unwrap().unwrap();
    assert!(loaded.topic.is_none());
    assert!(loaded.last_message_id.is_none());
    assert!(loaded.last_pushed_session.is_none());
}

#[test]
fn test_zulip_sync_state_legacy_json_compat() {
    // Simulate a zulip-sync.json without optional fields
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("zulip-sync.json");
    std::fs::write(
        &path,
        r#"{"site":"https://z.example.com","stream":"test","stream_id":1,"self_email":"bot@z.example.com"}"#,
    )
    .unwrap();
    let loaded = load_sync_state(&path).unwrap().unwrap();
    assert!(loaded.topic.is_none());
    assert!(loaded.last_message_id.is_none());
    assert!(loaded.last_pushed_session.is_none());
}

#[test]
fn test_initial_last_message_id_defaults_to_new_messages_only() {
    assert_eq!(initial_last_message_id(false, Some(55)), Some(55));
}

#[test]
fn test_initial_last_message_id_history_mode_reads_existing_messages() {
    assert_eq!(initial_last_message_id(true, Some(55)), None);
}

#[test]
fn test_remember_seen_message_id_advances_for_skipped_messages() {
    assert_eq!(remember_seen_message_id(Some(10), Some(12)), Some(12));
}

#[test]
fn test_remember_seen_message_id_keeps_later_existing_value() {
    assert_eq!(remember_seen_message_id(Some(12), Some(10)), Some(12));
}

#[test]
fn test_import_receipt_persists_and_seeds_from_inbox_archive() {
    use cryochamber::channel::store::MessageStore;
    use cryochamber::message::Message;
    use cryochamber::zulip_sync::ZulipImportReceipt;
    use std::collections::BTreeMap;

    let dir = tempfile::tempdir().unwrap();
    let store = MessageStore::new(dir.path().to_path_buf());
    let mut meta = BTreeMap::new();
    meta.insert("zulip_message_id".to_string(), "501".to_string());
    let msg = Message {
        from: "Alice".into(),
        subject: "cryochamber".into(),
        body: "already archived".into(),
        timestamp: chrono::NaiveDateTime::default(),
        metadata: meta,
        is_question: false,
    };
    let path = store.send_in(&msg).unwrap();
    let fname = path.file_name().unwrap().to_string_lossy().into_owned();
    store.archive_inbox(&[fname]).unwrap();

    // First load without a receipt file seeds from inbox/archive/.
    let mut receipt = ZulipImportReceipt::load_or_seed(dir.path()).unwrap();
    assert!(receipt.contains(501));
    assert!(!receipt.contains(502));

    // Recording and saving persists across reloads.
    receipt.record(502);
    receipt.save(dir.path()).unwrap();
    let reloaded = ZulipImportReceipt::load_or_seed(dir.path()).unwrap();
    assert!(reloaded.contains(501));
    assert!(reloaded.contains(502));
}

#[test]
fn test_update_sync_state_merges_without_clobbering_other_fields() {
    use cryochamber::zulip_sync::update_sync_state;

    let dir = tempfile::tempdir().unwrap();
    let initial = ZulipSyncState {
        site: "https://z.example.com".into(),
        stream: "ops".into(),
        stream_id: 7,
        self_email: "bot@z.example.com".into(),
        topic: None,
        last_message_id: Some(10),
        last_pushed_session: Some(1),
        last_pushed_run_id: Some("run-1".into()),
    };
    save_sync_state(&dir.path().join("zulip-sync.json"), &initial).unwrap();

    update_sync_state(dir.path(), |s| {
        s.last_message_id = remember_seen_message_id(s.last_message_id, Some(25));
    })
    .unwrap();
    update_sync_state(dir.path(), |s| {
        s.last_pushed_session = Some(2);
        s.last_pushed_run_id = Some("run-2".into());
    })
    .unwrap();

    let final_state = load_sync_state(&dir.path().join("zulip-sync.json"))
        .unwrap()
        .unwrap();
    assert_eq!(final_state.last_message_id, Some(25));
    assert_eq!(final_state.last_pushed_session, Some(2));
    assert_eq!(final_state.last_pushed_run_id.as_deref(), Some("run-2"));
}

#[test]
fn test_is_session_already_pushed_distinguishes_fresh_runs() {
    use cryochamber::zulip_sync::is_session_already_pushed;

    let state = ZulipSyncState {
        site: "https://z.example.com".into(),
        stream: "ops".into(),
        stream_id: 7,
        self_email: "bot@z.example.com".into(),
        topic: None,
        last_message_id: None,
        last_pushed_session: Some(2),
        last_pushed_run_id: Some("run-1".into()),
    };

    // Same run + same session -> already pushed.
    assert!(is_session_already_pushed(&state, 2, Some("run-1")));
    // Fresh start (new run_id) reaching session 2 -> NOT skipped!
    assert!(!is_session_already_pushed(&state, 2, Some("run-2")));
    // Different session on same run -> NOT skipped.
    assert!(!is_session_already_pushed(&state, 3, Some("run-1")));
}
