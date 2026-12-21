use super::*;
use chrono::NaiveDate;

fn sample_now() -> NaiveDateTime {
    NaiveDate::from_ymd_opt(2026, 12, 21)
        .unwrap()
        .and_hms_opt(10, 30, 0)
        .unwrap()
}

#[test]
fn add_load_dismiss_reserve_clear_and_promote_roundtrip_in_pin() {
    let dir = tempfile::tempdir().unwrap();
    let pin = ChamberDirPin::capture(dir.path()).unwrap();

    assert!(FeedbackFile::load_in_pin(&pin).unwrap().is_empty());

    let first = FeedbackFile::add_in_pin(
        &pin,
        "  Alice  ",
        "  Add dark mode toggle  ",
        FeedbackSource::Text,
        None,
        sample_now(),
    )
    .unwrap();
    assert!(first.id.starts_with("fb-"));
    assert_eq!(first.author, "Alice");
    assert_eq!(first.text, "Add dark mode toggle");
    assert_eq!(first.source, FeedbackSource::Text);
    assert_eq!(first.status, FeedbackStatus::Open);
    assert_eq!(first.created, "2026-12-21T10:30:00");
    assert_eq!(first.call_id, None);
    assert!(feedback_path(dir.path()).is_file());

    let second = FeedbackFile::add_in_pin(
        &pin,
        "Bob",
        "Clarify benchmark table",
        FeedbackSource::Voice,
        Some("call-123".into()),
        sample_now(),
    )
    .unwrap();
    assert_ne!(second.id, first.id);
    assert_eq!(second.source, FeedbackSource::Voice);
    assert_eq!(second.call_id.as_deref(), Some("call-123"));

    // Reserve promotion for #1, verify dismiss is blocked, then release
    // reservation (simulating a definite pre-commit failure) and verify
    // #1 can be dismissed cleanly afterward.
    let (reserved1, op1, newly1) = FeedbackFile::reserve_promotion_in_pin(&pin, &first.id)
        .unwrap()
        .unwrap();
    assert!(newly1);
    assert_eq!(reserved1.promoting_op_id.as_deref(), Some(op1.as_str()));
    assert!(FeedbackFile::dismiss_in_pin(&pin, &first.id).is_err());
    assert!(FeedbackFile::clear_promotion_reservation_in_pin(&pin, &first.id, &op1).unwrap());

    // Dismiss #1 (idempotent on repeat; cannot reserve promotion once dismissed)
    let dismissed = FeedbackFile::dismiss_in_pin(&pin, &first.id)
        .unwrap()
        .unwrap();
    assert_eq!(dismissed.status, FeedbackStatus::Dismissed);
    let dismissed_again = FeedbackFile::dismiss_in_pin(&pin, &first.id)
        .unwrap()
        .unwrap();
    assert_eq!(dismissed_again.status, FeedbackStatus::Dismissed);
    assert!(FeedbackFile::reserve_promotion_in_pin(&pin, &first.id)
        .unwrap_err()
        .downcast_ref::<FeedbackValidationError>()
        .is_some());

    // Reserve promotion for #2 -> concurrent dismiss must be rejected (409)!
    let (reserved, op_id, newly) = FeedbackFile::reserve_promotion_in_pin(&pin, &second.id)
        .unwrap()
        .unwrap();
    assert!(newly);
    assert_eq!(reserved.promoting_op_id.as_deref(), Some(op_id.as_str()));
    let dismiss_while_promoting = FeedbackFile::dismiss_in_pin(&pin, &second.id).unwrap_err();
    assert!(dismiss_while_promoting
        .downcast_ref::<FeedbackValidationError>()
        .is_some());

    // Re-reserving returns the same `op_id` with `newly_reserved = false`.
    let (_, op_id_retry, newly_retry) = FeedbackFile::reserve_promotion_in_pin(&pin, &second.id)
        .unwrap()
        .unwrap();
    assert_eq!(op_id_retry, op_id);
    assert!(!newly_retry);

    // Promote #2 (idempotent on repeat; clears promoting_op_id; cannot dismiss once promoted)
    let promoted = FeedbackFile::mark_promoted_in_pin(&pin, &second.id, 7, "2026-12-21T11:30")
        .unwrap()
        .unwrap();
    assert_eq!(promoted.status, FeedbackStatus::Promoted);
    assert_eq!(promoted.promoting_op_id, None);
    assert_eq!(promoted.promoted_todo_id, Some(7));
    assert_eq!(promoted.promoted_at.as_deref(), Some("2026-12-21T11:30"));

    let dismiss_promoted = FeedbackFile::dismiss_in_pin(&pin, &second.id).unwrap_err();
    assert!(dismiss_promoted
        .downcast_ref::<FeedbackValidationError>()
        .is_some());

    // Missing id returns Ok(None)
    assert!(FeedbackFile::dismiss_in_pin(&pin, "fb-missing")
        .unwrap()
        .is_none());
    assert!(
        FeedbackFile::mark_promoted_in_pin(&pin, "fb-missing", 1, "2026-12-21T11:30")
            .unwrap()
            .is_none()
    );

    let loaded = FeedbackFile::load_readonly(dir.path());
    assert_eq!(loaded.len(), 2);
    assert_eq!(loaded[0].status, FeedbackStatus::Dismissed);
    assert_eq!(loaded[1].status, FeedbackStatus::Promoted);
}

#[test]
fn add_validates_empty_length_nul_truncated_store_and_op_id_dedupe() {
    let dir = tempfile::tempdir().unwrap();
    let pin = ChamberDirPin::capture(dir.path()).unwrap();

    let empty = FeedbackFile::add_in_pin(
        &pin,
        "Alice",
        "   \n\t  ",
        FeedbackSource::Text,
        None,
        sample_now(),
    )
    .unwrap_err();
    assert_eq!(
        empty.downcast_ref::<FeedbackValidationError>(),
        Some(&FeedbackValidationError::EmptyText)
    );

    let nul = FeedbackFile::add_in_pin(
        &pin,
        "Alice",
        "hello\0world",
        FeedbackSource::Text,
        None,
        sample_now(),
    )
    .unwrap_err();
    assert_eq!(
        nul.downcast_ref::<FeedbackValidationError>(),
        Some(&FeedbackValidationError::InvalidCharacters)
    );

    let too_long_text = "a".repeat(MAX_FEEDBACK_TEXT_CHARS + 1);
    let too_long = FeedbackFile::add_in_pin(
        &pin,
        "Alice",
        &too_long_text,
        FeedbackSource::Text,
        None,
        sample_now(),
    )
    .unwrap_err();
    assert_eq!(
        too_long.downcast_ref::<FeedbackValidationError>(),
        Some(&FeedbackValidationError::TextTooLong {
            max_chars: MAX_FEEDBACK_TEXT_CHARS
        })
    );

    // Explicit `op_id` deduplicates retries cleanly.
    let a = FeedbackFile::add_with_op_id_in_pin(
        &pin,
        "   ",
        "Nice project",
        FeedbackSource::Text,
        None,
        Some("op-dedupe-1".into()),
        sample_now(),
    )
    .unwrap();
    assert_eq!(a.author, "visitor");
    let b = FeedbackFile::add_with_op_id_in_pin(
        &pin,
        "   ",
        "Nice project",
        FeedbackSource::Text,
        None,
        Some("op-dedupe-1".into()),
        sample_now(),
    )
    .unwrap();
    assert_eq!(a.id, b.id);
    assert_eq!(FeedbackFile::load_in_pin(&pin).unwrap().len(), 1);

    // Truncated 0-byte `.cryo/feedback.json` must fail strict reads instead of
    // masquerading as an empty list or allowing silent clobbering.
    std::fs::write(feedback_path(dir.path()), "").unwrap();
    assert!(
        FeedbackFile::load_in_pin(&pin).is_err(),
        "truncated 0-byte feedback store must fail strict load"
    );
    assert!(FeedbackFile::add_in_pin(
        &pin,
        "Bob",
        "Must not clobber truncated store",
        FeedbackSource::Text,
        None,
        sample_now(),
    )
    .is_err());
}

#[test]
fn reviewed_items_evict_at_capacity_and_admitted_store_stays_triageable() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join(".cryo")).unwrap();
    let pin = ChamberDirPin::capture(dir.path()).unwrap();

    // Seed 500 items directly (499 open + 1 dismissed) so we test eviction at
    // MAX_FEEDBACK_ITEMS without 500 slow fsyncs.
    let mut seed: Vec<FeedbackItem> = (0..MAX_FEEDBACK_ITEMS)
        .map(|i| FeedbackItem {
            id: format!("fb-seed-{i:04}"),
            author: "visitor".into(),
            text: format!("item {i}"),
            source: FeedbackSource::Text,
            status: if i == 0 {
                FeedbackStatus::Dismissed
            } else {
                FeedbackStatus::Open
            },
            created: "2026-12-21T10:30:00".into(),
            call_id: None,
            op_id: None,
            promoting_op_id: None,
            promoted_todo_id: None,
            promoted_at: None,
        })
        .collect();
    std::fs::write(
        feedback_path(dir.path()),
        serde_json::to_string_pretty(&seed).unwrap(),
    )
    .unwrap();

    // Adding a 501st item prunes the oldest reviewed item (`fb-seed-0000`) and succeeds!
    let added = FeedbackFile::add_in_pin(
        &pin,
        "Bob",
        "Fits after pruning dismissed",
        FeedbackSource::Text,
        None,
        sample_now(),
    )
    .unwrap();
    let after = FeedbackFile::load_in_pin(&pin).unwrap();
    assert_eq!(after.len(), MAX_FEEDBACK_ITEMS);
    assert!(!after.iter().any(|i| i.id == "fb-seed-0000"));
    assert!(after.iter().any(|i| i.id == added.id));

    // Now all 500 items are Open -> another submission must return StoreFull.
    let err = FeedbackFile::add_in_pin(
        &pin,
        "Bob",
        "Should be rejected when all 500 are open",
        FeedbackSource::Text,
        None,
        sample_now(),
    )
    .unwrap_err();
    assert_eq!(
        err.downcast_ref::<FeedbackValidationError>(),
        Some(&FeedbackValidationError::StoreFull {
            max_items: MAX_FEEDBACK_ITEMS
        })
    );

    // Verify admitted byte-cap headroom: an admitted store near MAX_FEEDBACK_ADMIT_BYTES
    // can ALWAYS still transition an open item to promoted without hitting MAX_FEEDBACK_FILE_BYTES!
    let big_text = "汉".repeat(MAX_FEEDBACK_TEXT_CHARS); // 6,000 UTF-8 bytes
    seed.clear();
    for i in 0..310 {
        seed.push(FeedbackItem {
            id: format!("fb-big-{i:04}"),
            author: "visitor".into(),
            text: big_text.clone(),
            source: FeedbackSource::Text,
            status: FeedbackStatus::Open,
            created: "2026-12-21T10:30:00".into(),
            call_id: None,
            op_id: None,
            promoting_op_id: None,
            promoted_todo_id: None,
            promoted_at: None,
        });
    }
    let big_bytes = serde_json::to_string_pretty(&seed).unwrap();
    assert!(
        (big_bytes.len() as u64) < MAX_FEEDBACK_ADMIT_BYTES,
        "seeded store {} bytes should sit below admit cap {}",
        big_bytes.len(),
        MAX_FEEDBACK_ADMIT_BYTES
    );
    std::fs::write(feedback_path(dir.path()), big_bytes).unwrap();
    let (reserved, _, _) = FeedbackFile::reserve_promotion_in_pin(&pin, "fb-big-0000")
        .unwrap()
        .unwrap();
    assert!(reserved.promoting_op_id.is_some());
    let promoted = FeedbackFile::mark_promoted_in_pin(&pin, "fb-big-0000", 42, "2026-12-21T11:30")
        .unwrap()
        .unwrap();
    assert_eq!(promoted.status, FeedbackStatus::Promoted);
}

#[test]
fn archive_runtime_moves_cryo_feedback_and_preserves_unrelated_root_feedback_json() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("cryo.toml"), "agent = \"/bin/sh\"\n").unwrap();
    // Unrelated project file named `feedback.json` in the chamber root MUST NOT
    // be touched by chamber reset!
    let user_root_file = dir.path().join("feedback.json");
    std::fs::write(&user_root_file, r#"{"user_project_data":true}"#).unwrap();

    let pin = ChamberDirPin::capture(dir.path()).unwrap();
    let before = FeedbackFile::add_in_pin(
        &pin,
        "Visitor",
        "Reset should archive this",
        FeedbackSource::Text,
        None,
        sample_now(),
    )
    .unwrap();
    assert!(feedback_path(dir.path()).is_file());

    let archive = crate::lifecycle::archive_runtime(dir.path()).unwrap();
    assert!(
        !feedback_path(dir.path()).exists(),
        ".cryo/feedback.json must be moved out of active chamber on reset"
    );
    assert!(
        archive.join(FEEDBACK_FILENAME).is_file(),
        "feedback.json must be preserved in history archive on reset"
    );
    assert_eq!(
        std::fs::read_to_string(&user_root_file).unwrap(),
        r#"{"user_project_data":true}"#,
        "unrelated user root feedback.json must never be moved or overwritten by reset"
    );

    let after = FeedbackFile::add_in_pin(
        &pin,
        "Visitor",
        "Fresh generation feedback",
        FeedbackSource::Text,
        None,
        sample_now(),
    )
    .unwrap();
    assert_ne!(
        before.id, after.id,
        "IDs across chamber generations must not collide"
    );
}
