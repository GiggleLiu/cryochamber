use super::*;
use crate::call_request::{CallUrgency, ClaimOutcome};
use crate::hub::voice::config::OutboundCallConfig;

fn committed_call() -> (tempfile::TempDir, Arc<AppState>, OutboundCallGuard) {
    let chamber = tempfile::tempdir().unwrap();
    let dir = chamber.path();
    std::fs::write(dir.join("cryo.toml"), "agent = \"/bin/sh\"").unwrap();
    let pin = ChamberDirPin::capture(dir).unwrap();
    let now = chrono::Local::now().naive_local();
    let request = call_request::create_call_request(
        dir,
        "Call",
        "Details",
        &[],
        CallUrgency::Normal,
        now,
        &OutboundCallConfig::default(),
    )
    .unwrap();
    let ClaimOutcome::Claimed(reserved) =
        call_request::reserve_call_request(dir, &request.id, now, 60, false).unwrap()
    else {
        panic!("expected reserved call");
    };
    assert!(call_request::commit_call_request_claim_at(
        dir,
        &reserved.id,
        reserved.reservation_id.as_deref().unwrap(),
        now
    )
    .unwrap());
    let generation = crate::lifecycle::chamber_generation_checked(dir).unwrap();
    let app = Arc::new(AppState::local_only(dir.to_path_buf()));
    let guard = OutboundCallGuard::new(&app, "chamber", &pin, &generation, &reserved);
    (chamber, app, guard)
}

async fn wait_for_recovery_to_stop(app: &AppState) {
    tokio::time::timeout(Duration::from_secs(5), async {
        while !app.deferred_call_finalizations.lock().unwrap().is_empty() {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    })
    .await
    .unwrap();
}

async fn assert_completion_events(
    rx: &mut tokio::sync::broadcast::Receiver<SseEvent>,
    request_id: &str,
    reason: &str,
) {
    let event = tokio::time::timeout(Duration::from_secs(5), rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(
        matches!(event, SseEvent::CallClaimed { chamber_id, request_id: id, reason: why }
        if chamber_id == "chamber" && id == request_id && why == reason)
    );
    assert!(
        matches!(rx.recv().await.unwrap(), SseEvent::StatusChange { chamber_id } if chamber_id == "chamber")
    );
}

fn request_on_disk(chamber: &std::path::Path, id: &str) -> CallRequest {
    serde_json::from_slice(
        &std::fs::read(chamber.join("calls/requests").join(format!("{id}.json"))).unwrap(),
    )
    .unwrap()
}

#[tokio::test]
async fn round76_drop_recovers_after_all_immediate_attempts_fail() {
    let (chamber, app, mut guard) = committed_call();
    guard.mark_operator_responded();
    let mut rx = app.tx.subscribe();
    let id = guard.pending.as_ref().unwrap().request_id.clone();
    let generation = chamber.path().join(".cryo/generation");
    // Every immediate attempt sees a generation inspection error.
    std::fs::create_dir(&generation).unwrap();
    drop(guard);
    assert_eq!(app.deferred_call_finalizations.lock().unwrap().len(), 1);
    assert_eq!(
        request_on_disk(chamber.path(), &id).status,
        CallRequestStatus::Claimed
    );
    assert!(rx.try_recv().is_err());

    std::fs::remove_dir(&generation).unwrap();
    assert_completion_events(&mut rx, &id, "completed").await;
    wait_for_recovery_to_stop(&app).await;
    assert_eq!(
        request_on_disk(chamber.path(), &id).status,
        CallRequestStatus::Completed
    );
    assert!(rx.try_recv().is_err());
}

#[tokio::test]
async fn round76_deferred_finalization_stops_on_replacement_or_generation_change() {
    for replace in [false, true] {
        let (chamber, app, mut guard) = committed_call();
        guard.mark_operator_responded();
        let pending = guard.pending.take().unwrap();
        let id = pending.request_id.clone();
        let mut rx = app.tx.subscribe();
        let generation = chamber.path().join(".cryo/generation");
        std::fs::create_dir(&generation).unwrap();
        pending.finish_or_defer(Duration::ZERO, Duration::ZERO);
        assert_eq!(app.deferred_call_finalizations.lock().unwrap().len(), 1);
        std::fs::remove_dir(&generation).unwrap();
        let detached = tempfile::tempdir().unwrap();
        let path = if replace {
            let original = detached.path().join("original");
            std::fs::rename(chamber.path(), &original).unwrap();
            std::fs::create_dir(chamber.path()).unwrap();
            std::fs::write(chamber.path().join("cryo.toml"), "replacement").unwrap();
            original
        } else {
            let pin = ChamberDirPin::capture(chamber.path()).unwrap();
            let _locks = crate::lifecycle::lock_call_runtime_for_reset(&pin).unwrap();
            crate::lifecycle::rotate_chamber_generation(chamber.path()).unwrap();
            chamber.path().to_path_buf()
        };
        wait_for_recovery_to_stop(&app).await;
        assert_eq!(
            request_on_disk(&path, &id).status,
            CallRequestStatus::Claimed
        );
        if replace {
            assert!(!chamber.path().join("calls").exists());
        }
        assert!(rx.try_recv().is_err());
    }
}

#[cfg(unix)]
#[tokio::test]
async fn round76_terminal_publish_errors_reconcile_sync_notification_and_sse() {
    for rename_sync_error in [true, false] {
        let (chamber, app, mut guard) = committed_call();
        let mut pending = guard.pending.take().unwrap();
        let mut rx = app.tx.subscribe();
        if rename_sync_error {
            crate::lifecycle::TEST_FORCE_POST_RENAME_SYNC_EIO.with(|fault| fault.set(true));
        } else {
            call_request::TEST_AFTER_PINNED_SAVE_BEFORE_VERIFY_HOOK.with(|hook| {
                *hook.borrow_mut() = Some(Box::new(|_| {
                    crate::lifecycle::TEST_FORCE_NEXT_PIN_VERIFY_EIO.with(|fault| fault.set(true));
                }));
            });
        }

        // Fail the reconciliation fsync once, then make notice delivery fail.
        call_request::TEST_FINALIZATION_SYNC_FAILURES.with(|count| count.set(1));
        let messages = chamber.path().join("messages");
        std::fs::create_dir(&messages).unwrap();
        std::fs::write(messages.join("inbox"), b"obstruction").unwrap();
        let err = pending.attempt(1, Duration::ZERO).unwrap_err();
        assert!(
            format!("{err:#}").contains("sync terminal call publication"),
            "{err:#}"
        );
        assert!(pending.attempt(1, Duration::ZERO).is_err());
        let state = request_on_disk(chamber.path(), &pending.request_id);
        assert_eq!(state.status, CallRequestStatus::Missed);
        assert!(!state.unanswered_notified);
        assert!(rx.try_recv().is_err());
        std::fs::remove_file(messages.join("inbox")).unwrap();

        let outcome = pending.attempt(1, Duration::ZERO).unwrap();
        assert!(matches!(
            outcome,
            FinishCallRequestOutcome::Finalized(Some(_))
        ));
        pending.emit(outcome);
        assert!(
            matches!(rx.recv().await.unwrap(), SseEvent::NewMessage { chamber_id, .. } if chamber_id == "chamber")
        );
        assert_completion_events(&mut rx, &pending.request_id, "missed").await;
        let delivered = crate::message::read_inbox_readonly(chamber.path()).unwrap();
        assert_eq!(delivered.len(), 1);
        assert_eq!(
            delivered[0].1.metadata.get("call_request_id"),
            Some(&pending.request_id)
        );
        call_request::list_ringing(chamber.path(), chrono::Local::now().naive_local()).unwrap();
        assert_eq!(
            crate::message::read_inbox_readonly(chamber.path())
                .unwrap()
                .len(),
            1
        );
        assert!(request_on_disk(chamber.path(), &pending.request_id).unanswered_notified);
        assert!(rx.try_recv().is_err());
    }
}

#[tokio::test]
async fn round76_deferred_retry_keeps_terminal_publication_receipt() {
    let (chamber, app, mut guard) = committed_call();
    guard.mark_operator_responded();
    let mut rx = app.tx.subscribe();
    let pending = guard.pending.take().unwrap();
    let id = pending.request_id.clone();
    call_request::TEST_FINALIZATION_SYNC_FAILURES.with(|count| count.set(4));
    pending.finish_or_defer(Duration::ZERO, Duration::ZERO);
    call_request::TEST_FINALIZATION_SYNC_FAILURES.with(|count| assert_eq!(count.get(), 0));
    assert_eq!(
        request_on_disk(chamber.path(), &id).status,
        CallRequestStatus::Completed
    );
    assert_eq!(app.deferred_call_finalizations.lock().unwrap().len(), 1);
    assert!(rx.try_recv().is_err());
    assert_completion_events(&mut rx, &id, "completed").await;
    wait_for_recovery_to_stop(&app).await;
    assert!(rx.try_recv().is_err());
}

#[tokio::test]
async fn round77_p2_5_guard_drop_does_not_block_async_worker_when_reset_lock_held() {
    let (chamber, app, mut guard) = committed_call();
    guard.mark_operator_responded();
    let mut rx = app.tx.subscribe();
    let id = guard.pending.as_ref().unwrap().request_id.clone();

    // Hold `.cryo/.reset.lock` so any synchronous lock acquisition in `Drop`
    // would deadlock/block this task indefinitely.
    let reset_lock = crate::lifecycle::chamber_reset_lock(chamber.path()).unwrap();
    let started = std::time::Instant::now();
    drop(guard);
    assert!(
        started.elapsed() < Duration::from_millis(250),
        "OutboundCallGuard::drop must hand off without blocking async worker"
    );
    assert_eq!(app.deferred_call_finalizations.lock().unwrap().len(), 1);
    assert_eq!(
        request_on_disk(chamber.path(), &id).status,
        CallRequestStatus::Claimed
    );

    drop(reset_lock);
    assert_completion_events(&mut rx, &id, "completed").await;
    wait_for_recovery_to_stop(&app).await;
    assert_eq!(
        request_on_disk(chamber.path(), &id).status,
        CallRequestStatus::Completed
    );
    assert!(rx.try_recv().is_err());
}

#[cfg(unix)]
#[tokio::test]
async fn round77_p2_6_unanswered_notice_requires_mailbox_dir_sync_before_marking_notified() {
    for archived in [false, true] {
        let (chamber, app, mut guard) = committed_call();
        let mut pending = guard.pending.take().unwrap();
        let mut rx = app.tx.subscribe();

        // First attempt: terminal request write succeeds, then inbox message
        // rename succeeds followed by a PostRenameSyncError on `messages/inbox/`.
        // Inject via `TEST_BEFORE_PINNED_SAVE_HOOK`? No, arm
        // `TEST_FORCE_POST_RENAME_SYNC_EIO` right after terminal save succeeds
        // using `TEST_AFTER_PINNED_SAVE_BEFORE_VERIFY_HOOK`!
        call_request::TEST_AFTER_PINNED_SAVE_BEFORE_VERIFY_HOOK.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(|_| {
                crate::lifecycle::TEST_FORCE_POST_RENAME_SYNC_EIO.with(|f| f.set(true));
            }));
        });
        let first_err = pending.attempt(1, Duration::ZERO).unwrap_err();
        assert!(
            first_err.chain().any(|c| c
                .downcast_ref::<crate::lifecycle::PostRenameSyncError>()
                .is_some()),
            "expected mailbox PostRenameSyncError, got: {first_err:#}"
        );
        // The inbox message is visible on disk, but `unanswered_notified` must
        // STILL be false because inbox directory sync failed.
        let inbox_msgs = crate::message::read_inbox_readonly(chamber.path()).unwrap();
        assert_eq!(inbox_msgs.len(), 1);
        assert!(!request_on_disk(chamber.path(), &pending.request_id).unanswered_notified);

        if archived {
            let archive_dir = chamber.path().join("messages/inbox/archive");
            std::fs::create_dir_all(&archive_dir).unwrap();
            let filename = &inbox_msgs[0].0;
            let src = chamber.path().join("messages/inbox").join(filename);
            let dst = archive_dir.join(filename);
            std::fs::rename(src, dst).unwrap();
        }

        // Next retry: mailbox reconciliation sync fails once -> must still fail
        // and leave `unanswered_notified == false`.
        call_request::TEST_MAILBOX_SYNC_FAILURES.with(|count| count.set(1));
        assert!(pending.attempt(1, Duration::ZERO).is_err());
        assert!(!request_on_disk(chamber.path(), &pending.request_id).unanswered_notified);
        assert!(rx.try_recv().is_err());

        // Subsequent retry: mailbox sync succeeds -> `unanswered_notified` is
        // marked true without writing a duplicate notice, and completion SSE
        // fires cleanly.
        let outcome = pending.attempt(1, Duration::ZERO).unwrap();
        assert!(matches!(outcome, FinishCallRequestOutcome::Finalized(None)));
        pending.emit(outcome);
        assert_completion_events(&mut rx, &pending.request_id, "missed").await;
        assert!(request_on_disk(chamber.path(), &pending.request_id).unanswered_notified);
        let live_count = crate::message::read_inbox_readonly(chamber.path())
            .unwrap()
            .len();
        assert_eq!(live_count, usize::from(!archived));
    }
}

#[tokio::test]
async fn round77_p3_1_concurrent_dismissal_during_reconciliation_still_emits_completion_sse() {
    // 1. Concurrent dismissal delivers the pending unanswered notice (R78-P2-11)
    //    and sets both `dismissed = true` and `unanswered_notified = true`.
    //    Retry must still recognize its monotonic terminal publication without
    //    writing a duplicate inbox notice, and still emit completion SSE.
    {
        let (chamber, app, mut guard) = committed_call();
        crate::message::ensure_dirs(chamber.path()).unwrap();
        let mut pending = guard.pending.take().unwrap();
        let mut rx = app.tx.subscribe();

        call_request::TEST_FINALIZATION_SYNC_FAILURES.with(|count| count.set(1));
        assert!(pending.attempt(1, Duration::ZERO).is_err());
        let mid = request_on_disk(chamber.path(), &pending.request_id);
        assert_eq!(mid.status, CallRequestStatus::Missed);
        assert!(!mid.dismissed);

        let now = chrono::Local::now().naive_local();
        assert!(
            call_request::dismiss_call_request(chamber.path(), &pending.request_id, now).unwrap()
        );
        let after_dismiss = request_on_disk(chamber.path(), &pending.request_id);
        assert!(after_dismiss.dismissed);
        assert!(after_dismiss.unanswered_notified);

        let outcome = pending.attempt(1, Duration::ZERO).unwrap();
        assert!(matches!(outcome, FinishCallRequestOutcome::Finalized(None)));
        pending.emit(outcome);
        assert_completion_events(&mut rx, &pending.request_id, "missed").await;
        let final_state = request_on_disk(chamber.path(), &pending.request_id);
        assert!(final_state.dismissed);
        assert!(final_state.unanswered_notified);
        assert_eq!(
            crate::message::read_inbox_readonly(chamber.path())
                .unwrap()
                .len(),
            1,
            "reconciliation retry must not write a duplicate inbox notice"
        );
    }

    // 2. Concurrent dismissal sets `dismissed = true` while its own notice
    //    delivery fails transiently (`unanswered_notified` stays `false`).
    //    Retry must recognize `dismissed = true`, deliver the notice once, and
    //    emit `NewMessage` + completion SSE.
    {
        let (chamber, app, mut guard) = committed_call();
        crate::message::ensure_dirs(chamber.path()).unwrap();
        let mut pending = guard.pending.take().unwrap();
        let mut rx = app.tx.subscribe();

        call_request::TEST_FINALIZATION_SYNC_FAILURES.with(|count| count.set(1));
        assert!(pending.attempt(1, Duration::ZERO).is_err());

        crate::lifecycle::TEST_FORCE_LIST_DIR_EIO.with(|flag| flag.set(true));
        let now = chrono::Local::now().naive_local();
        assert!(
            call_request::dismiss_call_request(chamber.path(), &pending.request_id, now).unwrap()
        );
        let after_dismiss = request_on_disk(chamber.path(), &pending.request_id);
        assert!(after_dismiss.dismissed);
        assert!(!after_dismiss.unanswered_notified);

        let outcome = pending.attempt(1, Duration::ZERO).unwrap();
        assert!(matches!(
            outcome,
            FinishCallRequestOutcome::Finalized(Some(_))
        ));
        pending.emit(outcome);
        assert!(
            matches!(rx.recv().await.unwrap(), SseEvent::NewMessage { chamber_id, .. } if chamber_id == "chamber")
        );
        assert_completion_events(&mut rx, &pending.request_id, "missed").await;
        let final_state = request_on_disk(chamber.path(), &pending.request_id);
        assert!(final_state.dismissed);
        assert!(final_state.unanswered_notified);
    }
}

#[cfg(unix)]
#[tokio::test]
async fn round79_p2_7_emergency_cleanup_restores_displaced_completed_edit_without_missed_notice() {
    let chamber = tempfile::tempdir().unwrap();
    let dir = chamber.path();
    std::fs::write(dir.join("cryo.toml"), "agent = \"/bin/sh\"\n").unwrap();
    let pin = ChamberDirPin::capture(dir).unwrap();
    let now = chrono::Local::now().naive_local();
    let req = call_request::create_call_request(
        dir,
        "Ring",
        "Details",
        &[],
        call_request::CallUrgency::Normal,
        now,
        &crate::hub::voice::config::OutboundCallConfig::default(),
    )
    .unwrap();
    let generation = crate::lifecycle::chamber_generation_checked(dir).unwrap();
    let (call_request::ClaimOutcome::Claimed(reserved), lease) =
        call_request::reserve_call_request_leased_checked_with_pin(
            dir,
            &pin,
            &req.id,
            Some(&generation),
            60,
            false,
        )
        .unwrap()
    else {
        panic!("expected leased reservation");
    };
    let res_id = reserved.reservation_id.as_deref().unwrap().to_string();

    // Concurrent in-place `Completed` transition right before `RENAME_EXCHANGE`
    // + failed undo exchange leaves `Claimed` live on disk and `Completed` in
    // the recovery temp file.
    let mut completed = *reserved.clone();
    completed.status = CallRequestStatus::Completed;
    completed.reservation_id = None;
    completed.reservation_expires_at = None;
    completed.claim_leased = false;
    completed.ended_at = Some(now.format(call_request::CALL_TIMESTAMP_FMT).to_string());
    let completed_json = serde_json::to_string_pretty(&completed).unwrap();
    let req_id_hook = req.id.clone();
    crate::lifecycle::TEST_BEFORE_PINNED_RENAME_HOOK.with(|hook| {
        *hook.borrow_mut() = Some(Box::new(move |req_dir, _fname| {
            std::fs::write(req_dir.join(format!("{req_id_hook}.json")), &completed_json).unwrap();
            crate::lifecycle::TEST_FORCE_EXCHANGE_UNDO_EIO.with(|f| f.set(true));
        }));
    });
    let err = call_request::commit_call_request_claim_checked_with_pin(
        dir,
        Some(&pin),
        &req.id,
        &res_id,
        Some(&generation),
    )
    .unwrap_err();
    let unrec = err
        .downcast_ref::<call_request::CallClaimUnreconciledError>()
        .expect("expected CallClaimUnreconciledError");
    assert!(unrec.was_concurrent_modification);
    let displaced_path = unrec
        .displaced_recovery_path
        .clone()
        .expect("expected preserved displaced_recovery_path");
    assert!(displaced_path.exists());

    // Now run the ACTUAL `OutboundCallGuard` emergency cleanup (defaulting to
    // `Missed`): it MUST restore the concurrent `Completed` transition, clean
    // up the recovery file, write ZERO missed-call inbox notice, and emit ZERO
    // `missed` SSE events!
    let app = Arc::new(AppState::local_only(dir.to_path_buf()));
    let mut rx = app.tx.subscribe();
    let mut cleanup_guard = OutboundCallGuard::new_with_lease_and_recovery(
        &app,
        "chamber",
        &pin,
        &generation,
        &reserved,
        lease,
        Some(displaced_path.clone()),
    );
    cleanup_guard.finalize_now().await;

    let final_req = request_on_disk(dir, &req.id);
    assert_eq!(
        final_req.status,
        CallRequestStatus::Completed,
        "emergency cleanup must restore the concurrent Completed transition instead of publishing Missed"
    );
    assert!(
        !displaced_path.exists(),
        "restored recovery temp file should be cleaned up"
    );
    assert!(
        rx.try_recv().is_err(),
        "restoring a concurrent Completed transition must not emit a false missed SSE event"
    );
    assert!(
        crate::message::read_inbox_readonly(dir)
            .unwrap_or_default()
            .is_empty(),
        "no false missed-call inbox notice may be written"
    );
}

#[tokio::test]
async fn round79_p2_14_and_p2_15_startup_push_reconciles_existing_ring_once_with_paired_deadline() {
    use axum::routing::post;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let ws = tempfile::tempdir().unwrap();
    let chamber = ws.path().join("alpha");
    std::fs::create_dir_all(&chamber).unwrap();
    crate::config::save_config(
        &chamber.join("cryo.toml"),
        &crate::config::CryoConfig::default(),
    )
    .unwrap();
    let now = chrono::Local::now().naive_local();
    let req = call_request::create_call_request(
        &chamber,
        "Urgent ring",
        "Check results",
        &[],
        call_request::CallUrgency::Urgent,
        now,
        &crate::hub::voice::config::OutboundCallConfig::default(),
    )
    .unwrap();

    // Start a tiny local HTTP server to capture webhook deliveries and count
    // exact dispatch attempts (must be exactly 1 even across reconcile + SSE!).
    let hits = Arc::new(AtomicUsize::new(0));
    let seen_deadline = Arc::new(Mutex::new(None::<i64>));
    let hits_srv = hits.clone();
    let deadline_srv = seen_deadline.clone();
    let webhook_app = axum::Router::new().route(
        "/hook",
        post(move |axum::Json(body): axum::Json<serde_json::Value>| {
            let hits_srv = hits_srv.clone();
            let deadline_srv = deadline_srv.clone();
            async move {
                hits_srv.fetch_add(1, Ordering::SeqCst);
                *deadline_srv.lock().unwrap() = body["expires_at_ms"].as_i64();
                axum::http::StatusCode::OK
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv_handle = tokio::spawn(async move {
        let _ = axum::serve(listener, webhook_app).await;
    });

    let voice_cfg = crate::hub::voice::config::VoiceConfig {
        outbound_calls: crate::hub::voice::config::OutboundCallConfig {
            webhook_url: Some(format!("http://{addr}/hook")),
            ..Default::default()
        },
        ..Default::default()
    };
    let cfg_path = ws.path().join("cryohub-voice.toml");
    std::fs::write(&cfg_path, toml::to_string(&voice_cfg).unwrap()).unwrap();
    let app = Arc::new(
        AppState::local_only(ws.path().to_path_buf()).with_voice(Arc::new(
            crate::hub::voice::VoiceHub::with_config_path(cfg_path),
        )),
    );

    // Subscribe push dispatcher BEFORE refresh + trigger reconcile_now() AFTER
    // refresh (mirroring `serve_inner`), PLUS send a duplicate `CallRing` SSE.
    let push_handle = crate::hub::voice::push::spawn_call_ring_dispatcher(app.clone());
    app.refresh_async().await;
    push_handle.reconcile_now();
    let clock = call_request::ClockPair::now();
    let dup_deadline = req.expires_at_utc_ms_pair(clock);
    let _ = app.tx.send(SseEvent::CallRing {
        chamber_id: crate::hub::discovery::encode_id(&chamber.canonicalize().unwrap()),
        chamber_name: "alpha".into(),
        request_id: req.id.clone(),
        subject: req.subject.clone(),
        brief: req.brief.clone(),
        files: vec![],
        urgency: "urgent".into(),
        created_at: req.created_at.clone(),
        expires_at: req.expires_at.clone(),
        expires_at_ms: dup_deadline,
    });

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    while std::time::Instant::now() < deadline && hits.load(Ordering::SeqCst) == 0 {
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    tokio::time::sleep(std::time::Duration::from_millis(150)).await;
    srv_handle.abort();

    assert_eq!(
        hits.load(Ordering::SeqCst),
        1,
        "startup push reconciliation + duplicate CallRing SSE must deliver exactly ONCE"
    );
    let pushed_ms = seen_deadline.lock().unwrap().expect("expires_at_ms");
    assert!(
        (pushed_ms - dup_deadline).abs() <= 5_000,
        "pushed deadline must match paired clock deadline within 5s (got {pushed_ms} vs {dup_deadline})"
    );
}

#[cfg(unix)]
#[test]
fn round80_p2_8_terminal_exchange_undo_failure_restores_competing_completed_edit() {
    let ws = tempfile::tempdir().unwrap();
    let chamber = ws.path().join("alpha");
    std::fs::create_dir_all(&chamber).unwrap();
    crate::config::save_config(
        &chamber.join("cryo.toml"),
        &crate::config::CryoConfig::default(),
    )
    .unwrap();
    let now = chrono::Local::now().naive_local();
    let req = call_request::create_call_request(
        &chamber,
        "Terminal undo race",
        "Competing completed transition",
        &[],
        call_request::CallUrgency::Normal,
        now,
        &crate::hub::voice::config::OutboundCallConfig::default(),
    )
    .unwrap();
    let pin = crate::lifecycle::ChamberDirPin::capture(&chamber).unwrap();
    let generation = crate::lifecycle::chamber_generation_checked(&chamber).unwrap();
    let call_request::ClaimOutcome::Claimed(reserved) =
        call_request::reserve_call_request(&chamber, &req.id, now, 60, false).unwrap()
    else {
        panic!("expected Claimed");
    };
    let res_id = reserved.reservation_id.clone().unwrap();
    assert!(call_request::commit_call_request_claim_checked_with_pin(
        &chamber,
        Some(&pin),
        &req.id,
        &res_id,
        Some(&generation),
    )
    .unwrap());

    // Prepare a competing `Completed` record and inject it right before the
    // terminal `Missed` CAS exchange, while simultaneously forcing exchange
    // undo to fail with EIO (`TEST_FORCE_EXCHANGE_UNDO_EIO`).
    let mut competing =
        call_request::load_request_from_path(&call_request::request_path(&chamber, &req.id))
            .unwrap();
    competing.status = call_request::CallRequestStatus::Completed;
    competing.reservation_id = None;
    competing.claim_leased = false;
    competing.ended_at = Some(now.format("%Y-%m-%dT%H:%M:%S").to_string());
    let competing_json = serde_json::to_string_pretty(&competing).unwrap();
    let req_path = call_request::request_path(&chamber, &req.id);
    let tmp_comp = chamber.join("calls/requests/.r80-competing.tmp");
    let target_name = format!("{}.json", req.id);
    crate::lifecycle::TEST_BEFORE_PINNED_RENAME_HOOK.with(|hook| {
        *hook.borrow_mut() = Some(Box::new(move |_, fname| {
            if fname == target_name {
                std::fs::write(&tmp_comp, &competing_json).unwrap();
                std::fs::rename(&tmp_comp, &req_path).unwrap();
                crate::lifecycle::TEST_FORCE_EXCHANGE_UNDO_EIO.with(|f| f.set(true));
            }
        }));
    });

    let outcome = call_request::finish_call_request_with_progress(
        &chamber,
        Some(&pin),
        &req.id,
        Some(&res_id),
        call_request::CallRequestStatus::Missed,
        Some(&generation),
        now,
        &mut call_request::FinalizationProgress::default(),
    )
    .unwrap();
    crate::lifecycle::TEST_FORCE_EXCHANGE_UNDO_EIO.with(|f| f.set(false));

    assert!(
        matches!(outcome, call_request::FinishCallRequestOutcome::Skipped),
        "terminal exchange-undo failure with competing Completed edit must return Skipped (zero missed notice/SSE), got {outcome:?}"
    );
    let final_req =
        call_request::load_request_from_path(&call_request::request_path(&chamber, &req.id))
            .unwrap();
    assert_eq!(
        final_req.status,
        call_request::CallRequestStatus::Completed,
        "competing Completed transition must be restored on disk"
    );
    let inbox_msgs = crate::channel::MessageStore::new(chamber)
        .read_inbox_readonly_named()
        .unwrap_or_default();
    assert!(
        inbox_msgs.is_empty(),
        "no false missed-call inbox notice may be written when Completed won"
    );
}

#[tokio::test]
async fn round80_p2_12_push_dedup_retries_after_temporary_claim_suppression() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let ws = tempfile::tempdir().unwrap();
    let chamber = ws.path().join("alpha");
    std::fs::create_dir_all(&chamber).unwrap();
    crate::config::save_config(
        &chamber.join("cryo.toml"),
        &crate::config::CryoConfig::default(),
    )
    .unwrap();
    let now = chrono::Local::now().naive_local();
    let req = call_request::create_call_request(
        &chamber,
        "Retry after claim release",
        "Suppressed attempt must not poison dedup",
        &[],
        call_request::CallUrgency::Urgent,
        now,
        &crate::hub::voice::config::OutboundCallConfig::default(),
    )
    .unwrap();

    // Reserve the request so it is temporarily `Claimed`.
    let call_request::ClaimOutcome::Claimed(reserved) =
        call_request::reserve_call_request(&chamber, &req.id, now, 60, false).unwrap()
    else {
        panic!("expected Claimed");
    };
    let res_id = reserved.reservation_id.clone().unwrap();

    let hits = Arc::new(AtomicUsize::new(0));
    let hits_srv = hits.clone();
    let webhook_app = axum::Router::new().route(
        "/hook",
        axum::routing::post(move || {
            let hits_srv = hits_srv.clone();
            async move {
                hits_srv.fetch_add(1, Ordering::SeqCst);
                axum::http::StatusCode::OK
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv_handle = tokio::spawn(async move {
        let _ = axum::serve(listener, webhook_app).await;
    });

    let voice_cfg = crate::hub::voice::config::VoiceConfig {
        outbound_calls: crate::hub::voice::config::OutboundCallConfig {
            webhook_url: Some(format!("http://{addr}/hook")),
            ..Default::default()
        },
        ..Default::default()
    };
    let cfg_path = ws.path().join("cryohub-voice.toml");
    std::fs::write(&cfg_path, toml::to_string(&voice_cfg).unwrap()).unwrap();
    let app = Arc::new(
        AppState::local_only(ws.path().to_path_buf()).with_voice(Arc::new(
            crate::hub::voice::VoiceHub::with_config_path(cfg_path),
        )),
    );
    app.refresh_async().await;
    let _push_handle = crate::hub::voice::push::spawn_call_ring_dispatcher(app.clone());
    let chamber_id = crate::hub::discovery::encode_id(&chamber.canonicalize().unwrap());
    let deadline_ms = req.expires_at_utc_ms_pair(call_request::ClockPair::now());

    let make_ring = || SseEvent::CallRing {
        chamber_id: chamber_id.clone(),
        chamber_name: "alpha".into(),
        request_id: req.id.clone(),
        subject: req.subject.clone(),
        brief: req.brief.clone(),
        files: vec![],
        urgency: "urgent".into(),
        created_at: req.created_at.clone(),
        expires_at: req.expires_at.clone(),
        expires_at_ms: deadline_ms,
    };

    // 1. Broadcast while temporarily `Claimed`: dispatcher must suppress it
    //    WITHOUT poisoning `dispatched`.
    let _ = app.tx.send(make_ring());
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    assert_eq!(hits.load(Ordering::SeqCst), 0);

    // 2. Release reservation back to `Ringing` and broadcast restored `CallRing`.
    call_request::release_call_request_reservation(&chamber, &req.id, &res_id, now).unwrap();
    let _ = app.tx.send(make_ring());
    let wait_until = std::time::Instant::now() + std::time::Duration::from_secs(3);
    while std::time::Instant::now() < wait_until && hits.load(Ordering::SeqCst) == 0 {
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }

    // 3. A subsequent duplicate `CallRing` for the already-dispatched request
    //    must be deduplicated.
    let _ = app.tx.send(make_ring());
    tokio::time::sleep(std::time::Duration::from_millis(150)).await;
    srv_handle.abort();
    assert_eq!(
        hits.load(Ordering::SeqCst),
        1,
        "restored ring after temporary claim suppression must fire exactly once"
    );
}

#[cfg(unix)]
#[test]
fn round81_p2_10_terminal_displacement_survives_intervening_sweep_on_read_eio() {
    let ws = tempfile::tempdir().unwrap();
    let chamber = ws.path().join("alpha");
    std::fs::create_dir_all(&chamber).unwrap();
    crate::config::save_config(
        &chamber.join("cryo.toml"),
        &crate::config::CryoConfig::default(),
    )
    .unwrap();
    let now = chrono::Local::now().naive_local();
    let req = call_request::create_call_request(
        &chamber,
        "Terminal undo + read EIO",
        "Must survive intervening sweep",
        &[],
        call_request::CallUrgency::Normal,
        now,
        &crate::hub::voice::config::OutboundCallConfig::default(),
    )
    .unwrap();
    let pin = crate::lifecycle::ChamberDirPin::capture(&chamber).unwrap();
    let generation = crate::lifecycle::chamber_generation_checked(&chamber).unwrap();
    let call_request::ClaimOutcome::Claimed(reserved) =
        call_request::reserve_call_request(&chamber, &req.id, now, 60, false).unwrap()
    else {
        panic!("expected Claimed");
    };
    let res_id = reserved.reservation_id.clone().unwrap();
    assert!(call_request::commit_call_request_claim_checked_with_pin(
        &chamber,
        Some(&pin),
        &req.id,
        &res_id,
        Some(&generation),
    )
    .unwrap());

    // Competing `Completed` arrives right before terminal `Missed` exchange;
    // force BOTH exchange undo EIO AND displaced recovery read EIO so the
    // first finalization attempt fails and releases locks with the durable
    // `.cryo-displaced-<id>.json` journal on disk!
    let mut competing =
        call_request::load_request_from_path(&call_request::request_path(&chamber, &req.id))
            .unwrap();
    competing.status = call_request::CallRequestStatus::Completed;
    competing.reservation_id = None;
    competing.claim_leased = false;
    competing.ended_at = Some(now.format("%Y-%m-%dT%H:%M:%S").to_string());
    let competing_json = serde_json::to_string_pretty(&competing).unwrap();
    let req_path = call_request::request_path(&chamber, &req.id);
    let target_name = format!("{}.json", req.id);
    crate::lifecycle::TEST_BEFORE_PINNED_RENAME_HOOK.with(|hook| {
        *hook.borrow_mut() = Some(Box::new(move |_, fname| {
            if fname == target_name {
                // Overwrite in place so `(dev, ino)` stays identical past the
                // pre-exchange `fstatat`, causing `renameat_dir_exchange` to
                // swap and `verify_displaced` to detect content modification,
                // then hit forced exchange-undo EIO!
                std::fs::write(&req_path, &competing_json).unwrap();
                crate::lifecycle::TEST_FORCE_EXCHANGE_UNDO_EIO.with(|f| f.set(true));
                call_request::TEST_FORCE_NEXT_DISPLACED_READ_EIO.with(|f| f.set(true));
            }
        }));
    });

    let mut progress = call_request::FinalizationProgress::default();
    let first_err = call_request::finish_call_request_with_progress(
        &chamber,
        Some(&pin),
        &req.id,
        Some(&res_id),
        call_request::CallRequestStatus::Missed,
        Some(&generation),
        now,
        &mut progress,
    )
    .unwrap_err();
    crate::lifecycle::TEST_FORCE_EXCHANGE_UNDO_EIO.with(|f| f.set(false));
    call_request::TEST_FORCE_NEXT_DISPLACED_READ_EIO.with(|f| f.set(false));
    assert!(
        format!("{first_err:#}").contains("displaced recovery"),
        "expected displaced recovery read EIO, got: {first_err:#}"
    );
    let marker_path = chamber.join(format!("calls/requests/.cryo-displaced-{}.json", req.id));
    assert!(
        marker_path.is_file(),
        "durable displacement marker must exist"
    );

    // Intervening sweep while displaced read STILL errors MUST fail closed
    // without delivering a false missed-call notice or modifying `<id>.json`!
    call_request::TEST_FORCE_NEXT_DISPLACED_READ_EIO.with(|f| f.set(true));
    assert!(call_request::sweep_call_requests(&chamber, now).is_err());
    assert!(crate::channel::MessageStore::new(chamber.clone())
        .read_inbox_readonly_named()
        .unwrap_or_default()
        .is_empty());

    // Once transient EIO clears, an intervening sweep reconciles the marker
    // and restores the competing `Completed` record cleanly (still zero notice!).
    let _ = call_request::sweep_call_requests(&chamber, now).unwrap();
    assert!(!marker_path.exists());
    assert_eq!(
        call_request::load_request_from_path(&call_request::request_path(&chamber, &req.id))
            .unwrap()
            .status,
        call_request::CallRequestStatus::Completed
    );
    assert!(crate::channel::MessageStore::new(chamber.clone())
        .read_inbox_readonly_named()
        .unwrap_or_default()
        .is_empty());

    // Retrying finalization with the retained `progress` observes the
    // reconciled `Completed` state and returns `Skipped` cleanly!
    let retry_outcome = call_request::finish_call_request_with_progress(
        &chamber,
        Some(&pin),
        &req.id,
        Some(&res_id),
        call_request::CallRequestStatus::Missed,
        Some(&generation),
        now,
        &mut progress,
    )
    .unwrap();
    assert!(matches!(
        retry_outcome,
        call_request::FinishCallRequestOutcome::Skipped
    ));
}

#[tokio::test]
async fn round81_p2_12_stalled_ws_writer_does_not_record_pcm_delivery() {
    use std::pin::Pin;
    use std::task::{Context, Poll};

    struct StalledSink;
    impl futures_util::Sink<axum::extract::ws::Message> for StalledSink {
        type Error = std::io::Error;
        fn poll_ready(
            self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
        ) -> Poll<Result<(), Self::Error>> {
            Poll::Pending
        }
        fn start_send(
            self: Pin<&mut Self>,
            _item: axum::extract::ws::Message,
        ) -> Result<(), Self::Error> {
            Ok(())
        }
        fn poll_flush(
            self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
        ) -> Poll<Result<(), Self::Error>> {
            Poll::Pending
        }
        fn poll_close(
            self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
        ) -> Poll<Result<(), Self::Error>> {
            Poll::Ready(Ok(()))
        }
    }

    // 1. Stalled WebSocket writer: `send_audio` admits frames to the queue,
    //    but `has_delivered_pcm_for_gen` MUST remain `false`!
    let stalled = OutboundClient::spawn_with_sink(StalledSink);
    assert!(stalled.begin_speaking());
    let gen = stalled.current_audio_gen();
    assert!(stalled.send_audio(vec![0u8; 4096]));
    assert!(stalled.send_audio_end());
    tokio::time::sleep(std::time::Duration::from_millis(60)).await;
    assert!(
        !stalled.has_delivered_pcm_for_gen(gen),
        "queued PCM that never reached the WebSocket sink must NOT count as delivered"
    );
    stalled.flush_audio();
    assert!(!stalled.has_delivered_pcm_for_gen(gen));

    // 2. Healthy sink: once writer actually sends PCM, `has_delivered_pcm_for_gen`
    //    becomes `true`.
    struct RecordingSink(tokio::sync::mpsc::UnboundedSender<axum::extract::ws::Message>);
    impl futures_util::Sink<axum::extract::ws::Message> for RecordingSink {
        type Error = std::io::Error;
        fn poll_ready(
            self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
        ) -> Poll<Result<(), Self::Error>> {
            Poll::Ready(Ok(()))
        }
        fn start_send(
            self: Pin<&mut Self>,
            item: axum::extract::ws::Message,
        ) -> Result<(), Self::Error> {
            self.0
                .send(item)
                .map_err(|_| std::io::Error::new(std::io::ErrorKind::BrokenPipe, "closed"))
        }
        fn poll_flush(
            self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
        ) -> Poll<Result<(), Self::Error>> {
            Poll::Ready(Ok(()))
        }
        fn poll_close(
            self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
        ) -> Poll<Result<(), Self::Error>> {
            Poll::Ready(Ok(()))
        }
    }

    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let healthy = OutboundClient::spawn_with_sink(RecordingSink(tx));
    assert!(healthy.begin_speaking());
    let healthy_gen = healthy.current_audio_gen();
    assert!(healthy.send_audio(vec![1u8; 512]));
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    while std::time::Instant::now() < deadline && !healthy.has_delivered_pcm_for_gen(healthy_gen) {
        let _ = rx.try_recv();
        tokio::time::sleep(std::time::Duration::from_millis(15)).await;
    }
    assert!(
        healthy.has_delivered_pcm_for_gen(healthy_gen),
        "PCM successfully transmitted by writer must be recorded for its response generation"
    );
    healthy.close().await;
}

#[tokio::test]
async fn round81_p2_13_expired_ring_aborts_push_and_webhook_dispatch() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let ws = tempfile::tempdir().unwrap();
    let chamber = ws.path().join("alpha");
    std::fs::create_dir_all(&chamber).unwrap();
    crate::config::save_config(
        &chamber.join("cryo.toml"),
        &crate::config::CryoConfig::default(),
    )
    .unwrap();
    let now = chrono::Local::now().naive_local();
    let req = call_request::create_call_request(
        &chamber,
        "Expiring ring",
        "Must not fire after expiry",
        &[],
        call_request::CallUrgency::Urgent,
        now,
        &crate::hub::voice::config::OutboundCallConfig::default(),
    )
    .unwrap();

    let hits = Arc::new(AtomicUsize::new(0));
    let hits_srv = hits.clone();
    let webhook_app = axum::Router::new().route(
        "/hook",
        axum::routing::post(move || {
            let hits_srv = hits_srv.clone();
            async move {
                hits_srv.fetch_add(1, Ordering::SeqCst);
                axum::http::StatusCode::OK
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv_handle = tokio::spawn(async move {
        let _ = axum::serve(listener, webhook_app).await;
    });

    let voice_cfg = crate::hub::voice::config::VoiceConfig {
        outbound_calls: crate::hub::voice::config::OutboundCallConfig {
            webhook_url: Some(format!("http://{addr}/hook")),
            ..Default::default()
        },
        ..Default::default()
    };
    let cfg_path = ws.path().join("cryohub-voice.toml");
    std::fs::write(&cfg_path, toml::to_string(&voice_cfg).unwrap()).unwrap();
    let app = Arc::new(
        AppState::local_only(ws.path().to_path_buf()).with_voice(Arc::new(
            crate::hub::voice::VoiceHub::with_config_path(cfg_path),
        )),
    );
    app.refresh_async().await;
    // Per-dispatcher controlled clock + post-peek & worker-done barriers
    // (zero global hooks, zero timing sleeps — Round 82 P3-2, Round 83 P3-2).
    let clock_ms = Arc::new(std::sync::atomic::AtomicI64::new(1_000_000));
    let post_peek_reached = Arc::new(tokio::sync::Notify::new());
    let post_peek_release = Arc::new(tokio::sync::Notify::new());
    let worker_done = Arc::new(tokio::sync::Notify::new());
    let clock_for_hook = clock_ms.clone();
    let _push_handle = crate::hub::voice::push::spawn_call_ring_dispatcher_with_hooks(
        app.clone(),
        crate::hub::voice::push::PushDispatcherTestHooks {
            now_ms: Arc::new(move || clock_for_hook.load(Ordering::SeqCst)),
            post_peek_reached: Some(post_peek_reached.clone()),
            post_peek_release: Some(post_peek_release.clone()),
            worker_done: Some(worker_done.clone()),
        },
    );
    let chamber_id = crate::hub::discovery::encode_id(&chamber.canonicalize().unwrap());

    // 1. Already-expired ring -> dropped before eligibility inspection.
    let _ = app.tx.send(SseEvent::CallRing {
        chamber_id: chamber_id.clone(),
        chamber_name: "alpha".into(),
        request_id: req.id.clone(),
        subject: req.subject.clone(),
        brief: req.brief.clone(),
        files: vec![],
        urgency: "urgent".into(),
        created_at: req.created_at.clone(),
        expires_at: req.expires_at.clone(),
        expires_at_ms: 999_500,
    });

    // 2. Ring valid at arrival (`expires_at_ms = 1_005_000`), deterministically
    //    paused AFTER `peek_call_request` returns `still_ringing = true`;
    //    advance controlled clock PAST `expires_at_ms` before releasing ->
    //    worker MUST exit cleanly before webhook dispatch (`hits == 0`)!
    let _ = app.tx.send(SseEvent::CallRing {
        chamber_id,
        chamber_name: "alpha".into(),
        request_id: req.id.clone(),
        subject: req.subject.clone(),
        brief: req.brief.clone(),
        files: vec![],
        urgency: "urgent".into(),
        created_at: req.created_at.clone(),
        expires_at: req.expires_at.clone(),
        expires_at_ms: 1_005_000,
    });
    tokio::time::timeout(Duration::from_secs(3), post_peek_reached.notified())
        .await
        .expect("worker must deterministically reach post-peek branch before expiry");
    clock_ms.store(1_006_000, Ordering::SeqCst);
    let done_fut = worker_done.notified();
    post_peek_release.notify_one();
    tokio::time::timeout(Duration::from_secs(3), done_fut)
        .await
        .expect("dispatch worker must exit deterministically after expiry");
    srv_handle.abort();

    assert_eq!(
        hits.load(Ordering::SeqCst),
        0,
        "ring that expired during eligibility inspection must never dispatch webhook"
    );
}

#[test]
fn round82_p2_13_web_push_batch_stops_when_deadline_expires_mid_batch() {
    use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
    use std::sync::atomic::{AtomicI64, Ordering};

    let dir = tempfile::tempdir().unwrap();
    let store_path = dir.path().join("web-push.json");
    let push_hub = crate::hub::voice::push::PushHub::with_store_path(store_path);

    let mut fake_pub = vec![0x04u8; 65];
    fake_pub[1] = 0x11;
    let p256dh = URL_SAFE_NO_PAD.encode(&fake_pub);
    let auth = URL_SAFE_NO_PAD.encode([0x22u8; 16]);
    push_hub
        .subscribe("https://push.example.com/sub-1", &p256dh, &auth, None)
        .unwrap();
    push_hub
        .subscribe("https://push.example.com/sub-2", &p256dh, &auth, None)
        .unwrap();

    // Start 2_000ms before `expires_at_ms`; inside subscription #1's delivery,
    // advance the controlled clock by 3_000ms (past expiry) -> subscription #2
    // MUST NOT be sent!
    let clock_ms = AtomicI64::new(10_000);
    let expires_at_ms = 12_000;
    let delivered_log = std::sync::Mutex::new(Vec::<(String, u64)>::new());

    let (delivered, pruned) = push_hub
        .send_to_all_for_owner_until_with_test_hooks(
            &serde_json::json!({"type": "call_ring", "subject": "Batch deadline"}),
            expires_at_ms,
            None,
            &|| clock_ms.load(Ordering::SeqCst),
            &|_, _, _, sub, _, ttl_secs| {
                delivered_log
                    .lock()
                    .unwrap()
                    .push((sub.endpoint.clone(), ttl_secs));
                // First subscription consumes 3 seconds, pushing clock past deadline.
                clock_ms.fetch_add(3_000, Ordering::SeqCst);
                Ok(crate::hub::voice::push::PushSendOutcome::Delivered)
            },
        )
        .unwrap();

    assert_eq!(delivered, 1);
    assert_eq!(pruned, 0);
    let log = delivered_log.lock().unwrap();
    assert_eq!(
        log.len(),
        1,
        "second subscription must not send after expiry"
    );
    assert_eq!(log[0].0, "https://push.example.com/sub-1");
    assert_eq!(log[0].1, 2, "first subscription must receive live 2s TTL");
}

#[cfg(unix)]
#[tokio::test]
async fn round83_p2_5_deferred_voice_summary_retries_contended_config_and_is_idempotent() {
    let ws = tempfile::tempdir().unwrap();
    let ch = ws.path().join("summary-retry");
    std::fs::create_dir_all(ch.join(".cryo")).unwrap();
    std::fs::write(ch.join("cryo.toml"), "agent = \"/bin/sh\"\n").unwrap();
    let app = Arc::new(AppState::local_only(ws.path().to_path_buf()));
    app.refresh();
    let canon = ch.canonicalize().unwrap();
    let pin = ChamberDirPin::capture(&canon).unwrap();
    let cur_gen = crate::lifecycle::chamber_generation_checked(&canon).unwrap();
    let chamber_id = crate::hub::discovery::encode_id(&canon);

    // Hold `.cryo/.config.lock` + isolate `cryo.toml` so immediate summary
    // finalization fails with retryable contention.
    let cfg_lock = crate::persistence::FileLock::lock_exclusive_in_existing_dir(
        &canon,
        &canon.join(".cryo").join(".config.lock"),
    )
    .unwrap();
    let iso = canon.join(crate::lifecycle::cas_isolation_dir_name("cryo.toml"));
    std::fs::create_dir_all(&iso).unwrap();
    std::fs::rename(canon.join("cryo.toml"), iso.join("item")).unwrap();

    let record = crate::hub::voice::summary::CallRecord {
        call_id: "call-r83-p2-5".into(),
        chamber_id,
        chamber_dir: canon.clone(),
        chamber_dir_pin: Some(pin),
        chamber_name: "summary-retry".into(),
        chamber_generation: cur_gen,
        caller: "Owner".into(),
        started_at: chrono::Local::now().naive_local(),
        duration_secs: 20,
        turns: vec![crate::hub::voice::summary::TranscriptTurn {
            speaker: "Owner".into(),
            text: "Deferred retry must preserve transcript".into(),
            timestamp: chrono::Local::now().naive_local(),
        }],
        cited_files: vec![],
        cited_urls: vec![],
        created_todos: vec![],
        call_request_id: None,
        call_request_subject: None,
    };

    // Spawn deferred retry task while `.config.lock` is still held, and wait
    // deterministically for attempt #1 to ACTUALLY FAIL (past the 250ms config
    // lock contention timeout) before releasing `.config.lock` (Round 84 P3-5).
    crate::hub::voice::summary::TEST_DEFERRED_FINALIZE_ATTEMPTS
        .lock()
        .unwrap()
        .remove(&record.call_id);
    let first_failure = Arc::new(tokio::sync::Notify::new());
    crate::hub::voice::summary::TEST_DEFERRED_FINALIZE_FIRST_FAILURE
        .lock()
        .unwrap()
        .insert(record.call_id.clone(), first_failure.clone());
    let retry_handle = crate::hub::voice::summary::spawn_deferred_finalize_call(
        record.clone(),
        None,
        app.tx.clone(),
        vec![
            Duration::from_millis(10),
            Duration::from_millis(20),
            Duration::from_millis(20),
            Duration::from_millis(20),
        ],
    );
    tokio::time::timeout(Duration::from_secs(3), first_failure.notified())
        .await
        .expect("attempt #1 must deterministically fail while .config.lock is held");
    let attempts_after_fail = crate::hub::voice::summary::TEST_DEFERRED_FINALIZE_ATTEMPTS
        .lock()
        .unwrap()
        .get(&record.call_id)
        .copied()
        .unwrap_or(0);
    assert_eq!(
        attempts_after_fail, 1,
        "exactly one failed attempt must have run before releasing .config.lock"
    );
    drop(cfg_lock);

    let published_id = tokio::time::timeout(Duration::from_secs(3), retry_handle)
        .await
        .unwrap()
        .unwrap();
    assert!(
        published_id.is_some(),
        "deferred retry must publish transcript and summary once .config.lock releases"
    );
    let total_attempts = crate::hub::voice::summary::TEST_DEFERRED_FINALIZE_ATTEMPTS
        .lock()
        .unwrap()
        .remove(&record.call_id)
        .unwrap_or(0);
    assert!(
        total_attempts >= 2,
        "recovery must occur on a subsequent retry after attempt #1 failed (got {total_attempts})"
    );
    assert!(canon.join("cryo.toml").is_file());
    assert_eq!(
        crate::channel::MessageStore::new(canon.clone())
            .read_outbox_named()
            .unwrap()
            .len(),
        1
    );

    // Calling `finalize_call` again with the same `call_id` MUST be idempotent!
    let idemp = crate::hub::voice::summary::finalize_call(record, None, app.tx.clone())
        .await
        .unwrap();
    assert_eq!(idemp, published_id);
    assert_eq!(
        crate::channel::MessageStore::new(canon)
            .read_outbox_named()
            .unwrap()
            .len(),
        1,
        "idempotent retry on call_id must never write a duplicate outbox summary"
    );
}

#[tokio::test]
async fn round83_p2_7_real_web_push_sender_aborts_when_prep_crosses_deadline() {
    use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
    use ring::agreement::{EphemeralPrivateKey, ECDH_P256};
    use ring::rand::SystemRandom;
    use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};

    let hits = Arc::new(AtomicUsize::new(0));
    let hits_srv = hits.clone();
    let app = axum::Router::new().route(
        "/push",
        axum::routing::post(move || {
            let hits_srv = hits_srv.clone();
            async move {
                hits_srv.fetch_add(1, Ordering::SeqCst);
                axum::http::StatusCode::CREATED
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    // Build a real P-256 subscriber keypair so real AES-128-GCM encryption &
    // VAPID ES256 signing run end-to-end inside `send_one_web_push_inner`!
    let rng = SystemRandom::new();
    let ua_priv = EphemeralPrivateKey::generate(&ECDH_P256, &rng).unwrap();
    let ua_pub = ua_priv.compute_public_key().unwrap();
    let p256dh = URL_SAFE_NO_PAD.encode(ua_pub.as_ref());
    let auth = URL_SAFE_NO_PAD.encode([0x33u8; 16]);

    let dir = tempfile::tempdir().unwrap();
    let store_path = dir.path().join("web-push.json");
    let push_hub = crate::hub::voice::push::PushHub::with_store_path(store_path.clone());
    // Seed VAPID keys via `vapid_public_info`, then insert our local test URL.
    let _ = push_hub.vapid_public_info().unwrap();
    let mut store: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&store_path).unwrap()).unwrap();
    store["subscriptions"] = serde_json::json!([{
        "endpoint": format!("http://{addr}/push"),
        "p256dh": p256dh,
        "auth": auth,
        "created_at": "2026-06-01T10:00:00",
        "revision": 1
    }]);
    std::fs::write(&store_path, serde_json::to_string(&store).unwrap()).unwrap();

    // Start 100ms before `expires_at_ms`; inside `after_prep` (AFTER real
    // encryption + VAPID signing, right before `agent.post().send()`), advance
    // the controlled clock by 300ms (past expiry) -> HTTP POST MUST NOT begin!
    let clock_ms = Arc::new(AtomicI64::new(50_000));
    let clock_for_prep = clock_ms.clone();
    let clock_for_read = clock_ms.clone();
    let push_hub_control = crate::hub::voice::push::PushHub::with_store_path(store_path);
    let (delivered, pruned) = tokio::task::spawn_blocking(move || {
        push_hub.send_to_all_for_owner_until_real_sender_for_test(
            &serde_json::json!({"type": "call_ring", "subject": "Prep deadline"}),
            50_100,
            &move || clock_for_read.load(Ordering::SeqCst),
            Some(&move || {
                clock_for_prep.fetch_add(300, Ordering::SeqCst);
            }),
        )
    })
    .await
    .unwrap()
    .unwrap();

    assert_eq!(
        clock_ms.load(Ordering::SeqCst),
        50_300,
        "after_prep hook must have executed after real crypto + VAPID signing (Round 84 P3-5)"
    );
    assert_eq!(delivered, 0);
    assert_eq!(pruned, 0);
    assert_eq!(
        hits.load(Ordering::SeqCst),
        0,
        "real Web Push sender must abort BEFORE HTTP POST when prep crosses expires_at_ms"
    );

    // Positive control using the exact same fixture while clock stays below
    // `expires_at_ms`: proves the real sender delivers HTTP POST cleanly!
    let (ctrl_delivered, ctrl_pruned) = tokio::task::spawn_blocking(move || {
        push_hub_control.send_to_all_for_owner_until_real_sender_for_test(
            &serde_json::json!({"type": "call_ring", "subject": "Prep positive control"}),
            50_100,
            &|| 50_000,
            None,
        )
    })
    .await
    .unwrap()
    .unwrap();
    srv.abort();

    assert_eq!(ctrl_delivered, 1);
    assert_eq!(ctrl_pruned, 0);
    assert_eq!(
        hits.load(Ordering::SeqCst),
        1,
        "positive control with unexpired clock must deliver exactly one HTTP POST"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn round84_p2_5_p2_6_p2_7_summary_pin_error_outbox_receipt_and_reuse_sync() {
    let make_record = |canon: &std::path::Path,
                       pin: &crate::lifecycle::ChamberDirPin,
                       gen: &str,
                       call_id: &str| {
        crate::hub::voice::summary::CallRecord {
            call_id: call_id.into(),
            chamber_id: crate::hub::discovery::encode_id(canon),
            chamber_dir: canon.to_path_buf(),
            chamber_dir_pin: Some(pin.clone()),
            chamber_name: "summary-r84".into(),
            chamber_generation: gen.into(),
            caller: "Owner".into(),
            started_at: chrono::NaiveDate::from_ymd_opt(2026, 6, 1)
                .unwrap()
                .and_hms_opt(12, 0, 0)
                .unwrap(),
            duration_secs: 15,
            turns: vec![crate::hub::voice::summary::TranscriptTurn {
                speaker: "Owner".into(),
                text: "Verify durability and idempotency".into(),
                timestamp: chrono::Local::now().naive_local(),
            }],
            cited_files: vec![],
            cited_urls: vec![],
            created_todos: vec![],
            call_request_id: None,
            call_request_subject: None,
        }
    };

    // 1. R84-P2-5: Transient pin verification EIO before reset lock AND after
    //    transcript write MUST return `Err` (never `Ok(None)`) so deferred
    //    retry completes publication cleanly!
    {
        let ws = tempfile::tempdir().unwrap();
        let ch = ws.path().join("pin-eio-retry");
        std::fs::create_dir_all(ch.join(".cryo")).unwrap();
        std::fs::write(ch.join("cryo.toml"), "agent = \"/bin/sh\"\n").unwrap();
        let canon = ch.canonicalize().unwrap();
        let pin = crate::lifecycle::ChamberDirPin::capture(&canon).unwrap();
        let gen = crate::lifecycle::chamber_generation_checked(&canon).unwrap();
        let app = Arc::new(AppState::local_only(ws.path().to_path_buf()));
        let rec = make_record(&canon, &pin, &gen, "call-r84-p2-5-full-uuid");

        // Fault before reset lock -> Err (retryable!)
        crate::lifecycle::TEST_FORCE_PIN_VERIFY_EIO_FOR_PATH
            .lock()
            .unwrap()
            .insert(
                (
                    canon.clone(),
                    "before acquiring reset lock for voice summary".into(),
                ),
                1,
            );
        assert!(
            crate::hub::voice::summary::finalize_call(rec.clone(), None, app.tx.clone())
                .await
                .is_err(),
            "transient pin verify EIO before reset lock must return Err, not Ok(None)"
        );

        // Fault after transcript write -> Err (retryable!), then deferred retry
        // reuses the transcript and publishes the summary cleanly!
        crate::lifecycle::TEST_FORCE_PIN_VERIFY_EIO_FOR_PATH
            .lock()
            .unwrap()
            .insert(
                (
                    canon.clone(),
                    "before publishing voice call summary message".into(),
                ),
                1,
            );
        assert!(
            crate::hub::voice::summary::finalize_call(rec.clone(), None, app.tx.clone())
                .await
                .is_err(),
            "transient pin verify EIO after transcript write must return Err, not Ok(None)"
        );
        let published = crate::hub::voice::summary::spawn_deferred_finalize_call(
            rec,
            None,
            app.tx.clone(),
            vec![Duration::from_millis(10), Duration::from_millis(20)],
        )
        .await
        .unwrap();
        assert!(
            published.is_some(),
            "deferred retry must recover after transient pin verification EIO"
        );
        assert_eq!(
            crate::channel::MessageStore::new(canon)
                .read_outbox_named()
                .unwrap()
                .len(),
            1
        );
    }

    // 2. R84-P2-6: Checked pinned outbox lookup ignores non-call_summary
    //    messages with same `call_id`, detects archived summaries, and fails
    //    closed (returns `Err`) on unreadable outbox entries!
    {
        let ws = tempfile::tempdir().unwrap();
        let ch = ws.path().join("outbox-checked");
        std::fs::create_dir_all(ch.join(".cryo")).unwrap();
        std::fs::write(ch.join("cryo.toml"), "agent = \"/bin/sh\"\n").unwrap();
        let canon = ch.canonicalize().unwrap();
        let pin = crate::lifecycle::ChamberDirPin::capture(&canon).unwrap();
        let gen = crate::lifecycle::chamber_generation_checked(&canon).unwrap();
        let app = Arc::new(AppState::local_only(ws.path().to_path_buf()));
        let rec = make_record(&canon, &pin, &gen, "call-r84-p2-6-full-uuid");

        // Write a non-call_summary message carrying the same `call_id` -> must
        // NOT be mistaken for an existing call summary!
        let mut non_summary_meta = std::collections::BTreeMap::new();
        non_summary_meta.insert("kind".into(), "status".into());
        non_summary_meta.insert("call_id".into(), rec.call_id.clone());
        let non_summary = crate::message::Message {
            from: "agent".into(),
            subject: "Unrelated status".into(),
            body: "Not a summary".into(),
            timestamp: chrono::Local::now().naive_local(),
            metadata: non_summary_meta,
            is_question: false,
        };
        crate::channel::MessageStore::write_outbox_in_pin(&pin, &non_summary).unwrap();

        let published_id =
            crate::hub::voice::summary::finalize_call(rec.clone(), None, app.tx.clone())
                .await
                .unwrap()
                .expect("must publish real call_summary despite non-summary with same call_id");
        let outbox = crate::channel::MessageStore::new(canon.clone())
            .read_outbox_named()
            .unwrap();
        assert_eq!(outbox.len(), 2);

        // Move the published call_summary into `messages/outbox/archive/` ->
        // retry MUST detect the archived summary and NOT create a duplicate!
        let (summary_name, _) = outbox
            .iter()
            .find(|(_, m)| m.metadata.get("kind").map(String::as_str) == Some("call_summary"))
            .unwrap();
        let archive_dir = canon.join("messages/outbox/archive");
        std::fs::create_dir_all(&archive_dir).unwrap();
        std::fs::rename(
            canon.join("messages/outbox").join(summary_name),
            archive_dir.join(summary_name),
        )
        .unwrap();
        let archived_reuse =
            crate::hub::voice::summary::finalize_call(rec.clone(), None, app.tx.clone())
                .await
                .unwrap();
        assert_eq!(
            archived_reuse.as_deref(),
            Some(published_id.as_str()),
            "retry must detect archived call_summary instead of publishing duplicate"
        );
        assert_eq!(
            crate::channel::MessageStore::new(canon.clone())
                .read_outbox_named()
                .unwrap()
                .len(),
            1,
            "no duplicate outbox summary may be created when summary is in archive"
        );

        // Make the existing summary temporarily unreadable (`0o000` when
        // non-root) AND/OR place a dangling symlink `bad.md` in `outbox/`:
        // inspection MUST fail closed with `Err` instead of failing open and
        // publishing a duplicate summary!
        let archived_summary_path = archive_dir.join(summary_name);
        let is_root = unsafe { libc::geteuid() == 0 };
        if !is_root {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(
                &archived_summary_path,
                std::fs::Permissions::from_mode(0o000),
            )
            .unwrap();
            let err_res =
                crate::hub::voice::summary::finalize_call(rec.clone(), None, app.tx.clone()).await;
            std::fs::set_permissions(
                &archived_summary_path,
                std::fs::Permissions::from_mode(0o644),
            )
            .unwrap();
            assert!(
                err_res.is_err(),
                "unreadable existing summary must return Err instead of publishing a duplicate"
            );
            assert_eq!(
                crate::channel::MessageStore::new(canon.clone())
                    .read_outbox_named()
                    .unwrap()
                    .len(),
                1,
                "no duplicate summary may be created when existing summary is unreadable"
            );
        }
        // Also verify directory-iteration failure (`messages/outbox/` mode
        // `0o000`) fails closed with `Err` instead of publishing a duplicate!
        if !is_root {
            use std::os::unix::fs::PermissionsExt;
            let outbox_dir = canon.join("messages/outbox");
            std::fs::set_permissions(&outbox_dir, std::fs::Permissions::from_mode(0o000)).unwrap();
            let dir_err =
                crate::hub::voice::summary::finalize_call(rec, None, app.tx.clone()).await;
            std::fs::set_permissions(&outbox_dir, std::fs::Permissions::from_mode(0o755)).unwrap();
            assert!(
                dir_err.is_err(),
                "outbox directory-iteration error must return Err instead of failing open into duplicate summary"
            );
            assert_eq!(
                crate::channel::MessageStore::new(canon)
                    .read_outbox_named()
                    .unwrap()
                    .len(),
                1
            );
        }
    }

    // 3. R84-P2-7: Retry after `PostRenameSyncError` on transcript or outbox
    //    MUST sync the parent directory on reuse (and fail if reuse sync fails),
    //    and MUST verify full `call_id` instead of blindly reusing an 8-char
    //    prefix collision!
    {
        let ws = tempfile::tempdir().unwrap();
        let ch = ws.path().join("reuse-sync-durability");
        std::fs::create_dir_all(ch.join(".cryo")).unwrap();
        std::fs::write(ch.join("cryo.toml"), "agent = \"/bin/sh\"\n").unwrap();
        let canon = ch.canonicalize().unwrap();
        let pin = crate::lifecycle::ChamberDirPin::capture(&canon).unwrap();
        let gen = crate::lifecycle::chamber_generation_checked(&canon).unwrap();
        let app = Arc::new(AppState::local_only(ws.path().to_path_buf()));

        // Seed an 8-char prefix collision file at `calls/2026-06-01T12-00-00_owner_abcd1234.md`
        // belonging to a DIFFERENT full call_id!
        let calls_dir = canon.join("calls");
        std::fs::create_dir_all(&calls_dir).unwrap();
        let collision_file = calls_dir.join("2026-06-01T12-00-00_owner_abcd1234.md");
        std::fs::write(
            &collision_file,
            "# Voice Call Transcript\n\n- **Call ID:** abcd1234-OTHER-CALL\n",
        )
        .unwrap();

        let rec = make_record(&canon, &pin, &gen, "abcd1234-REAL-CALL-9999");

        // Fail post-rename sync on `calls/` during transcript write!
        crate::lifecycle::TEST_FORCE_POST_RENAME_SYNC_EIO_FOR_DIR
            .lock()
            .unwrap()
            .insert(calls_dir.clone(), 1);
        assert!(
            crate::hub::voice::summary::finalize_call(rec.clone(), None, app.tx.clone())
                .await
                .is_err(),
            "post-rename sync failure on transcript must return Err"
        );
        // Full-id transcript file exists (collision file was NOT overwritten!).
        assert!(std::fs::read_to_string(&collision_file)
            .unwrap()
            .contains("abcd1234-OTHER-CALL"));
        let full_transcript = calls_dir.join("2026-06-01T12-00-00_owner_abcd1234REALCALL9999.md");
        assert!(
            full_transcript.is_file(),
            "8-char prefix collision must fall back to full call_id filename"
        );

        // Fail reuse `sync_dir` on `calls/` once -> retry MUST still fail!
        crate::hub::voice::summary::TEST_SUMMARY_REUSE_SYNC_FAILURES
            .lock()
            .unwrap()
            .insert(calls_dir.clone(), 1);
        assert!(
            crate::hub::voice::summary::finalize_call(rec.clone(), None, app.tx.clone())
                .await
                .is_err(),
            "reused transcript must not report success when calls/ dir sync fails"
        );

        // Now fail post-rename sync on `messages/outbox/`!
        let outbox_dir = canon.join("messages/outbox");
        crate::lifecycle::TEST_FORCE_POST_RENAME_SYNC_EIO_FOR_DIR
            .lock()
            .unwrap()
            .insert(outbox_dir.clone(), 1);
        assert!(
            crate::hub::voice::summary::finalize_call(rec.clone(), None, app.tx.clone())
                .await
                .is_err(),
            "post-rename sync failure on outbox summary must return Err"
        );

        // Fail reuse `sync_dir` on `messages/outbox/` once -> MUST still fail!
        crate::hub::voice::summary::TEST_SUMMARY_REUSE_SYNC_FAILURES
            .lock()
            .unwrap()
            .insert(outbox_dir.clone(), 1);
        assert!(
            crate::hub::voice::summary::finalize_call(rec.clone(), None, app.tx.clone())
                .await
                .is_err(),
            "reused outbox summary must not report success when outbox dir sync fails"
        );

        // Next retry succeeds, syncing BOTH `calls/` and `messages/outbox/`
        // without duplicating the summary!
        let final_id = crate::hub::voice::summary::finalize_call(rec, None, app.tx.clone())
            .await
            .unwrap();
        assert!(final_id.is_some());
        let calls_syncs = crate::hub::voice::summary::TEST_SUMMARY_REUSE_SYNC_CALLS
            .lock()
            .unwrap()
            .get(&calls_dir)
            .copied()
            .unwrap_or(0);
        let outbox_syncs = crate::hub::voice::summary::TEST_SUMMARY_REUSE_SYNC_CALLS
            .lock()
            .unwrap()
            .get(&outbox_dir)
            .copied()
            .unwrap_or(0);
        assert!(calls_syncs >= 2, "calls/ reuse sync must have run");
        assert!(outbox_syncs >= 2, "outbox/ reuse sync must have run");
        assert_eq!(
            crate::channel::MessageStore::new(canon)
                .read_outbox_named()
                .unwrap()
                .len(),
            1
        );
    }
}

#[cfg(unix)]
#[tokio::test]
async fn round84_p2_8_web_push_and_webhook_revalidate_live_reset_and_ringing_boundaries() {
    use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
    use ring::agreement::{EphemeralPrivateKey, ECDH_P256};
    use ring::rand::SystemRandom;
    use std::sync::atomic::{AtomicUsize, Ordering};

    // 1. Web Push single endpoint: pause in `after_prep`, write reset marker
    //    while TTL stays positive -> ZERO HTTP POST!
    {
        let ws = tempfile::tempdir().unwrap();
        let ch = ws.path().join("push-reset-single");
        std::fs::create_dir_all(ch.join(".cryo")).unwrap();
        std::fs::write(ch.join("cryo.toml"), "agent = \"/bin/sh\"\n").unwrap();
        let canon = ch.canonicalize().unwrap();
        let now = chrono::Local::now().naive_local();
        let req = call_request::create_call_request(
            &canon,
            "Single reset",
            "Reset mid-prep",
            &[],
            call_request::CallUrgency::Urgent,
            now,
            &OutboundCallConfig::default(),
        )
        .unwrap();
        let target = crate::hub::voice::push::RingNotificationTarget::capture(&canon, &req.id)
            .expect("captured target");

        let hits = Arc::new(AtomicUsize::new(0));
        let hits_srv = hits.clone();
        let router = axum::Router::new().route(
            "/push",
            axum::routing::post(move || {
                let hits_srv = hits_srv.clone();
                async move {
                    hits_srv.fetch_add(1, Ordering::SeqCst);
                    axum::http::StatusCode::CREATED
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });

        let rng = SystemRandom::new();
        let ua_priv = EphemeralPrivateKey::generate(&ECDH_P256, &rng).unwrap();
        let p256dh = URL_SAFE_NO_PAD.encode(ua_priv.compute_public_key().unwrap().as_ref());
        let auth = URL_SAFE_NO_PAD.encode([0x44u8; 16]);
        let store_path = ws.path().join("web-push-1.json");
        let push_hub = crate::hub::voice::push::PushHub::with_store_path(store_path.clone());
        let _ = push_hub.vapid_public_info().unwrap();
        let mut store: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&store_path).unwrap()).unwrap();
        store["subscriptions"] = serde_json::json!([{
            "endpoint": format!("http://{addr}/push"),
            "p256dh": p256dh,
            "auth": auth,
            "created_at": "2026-06-01T10:00:00",
            "revision": 1
        }]);
        std::fs::write(&store_path, serde_json::to_string(&store).unwrap()).unwrap();

        // Positive control first: without a reset, the exact same fixture
        // delivers 1 Web Push HTTP request (Round 85 P3-4).
        let target_ctrl = target.clone();
        let push_hub_ctrl = crate::hub::voice::push::PushHub::with_store_path(store_path.clone());
        let (ctrl_delivered, _) = tokio::task::spawn_blocking(move || {
            let eligible = || target_ctrl.is_still_ringing();
            push_hub_ctrl.send_to_all_for_owner_until_real_sender_with_eligibility_for_test(
                &serde_json::json!({"type": "call_ring", "subject": "Positive control"}),
                99_000,
                &|| 50_000,
                Some(&eligible),
                None,
            )
        })
        .await
        .unwrap()
        .unwrap();
        assert_eq!(ctrl_delivered, 1, "positive control must deliver 1 push");
        assert_eq!(hits.load(Ordering::SeqCst), 1);

        // Now inject reset-in-progress during `after_prep` and verify both
        // that `after_prep` actually executed AND that HTTP POST was aborted.
        let prep_ran = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let prep_ran_cb = prep_ran.clone();
        let canon_for_prep = canon.clone();
        let (delivered, _) = tokio::task::spawn_blocking(move || {
            let eligible = || target.is_still_ringing();
            push_hub.send_to_all_for_owner_until_real_sender_with_eligibility_for_test(
                &serde_json::json!({"type": "call_ring", "subject": "Reset mid-prep"}),
                99_000,
                &|| 50_000,
                Some(&eligible),
                Some(&move || {
                    prep_ran_cb.store(true, Ordering::SeqCst);
                    std::fs::write(
                        canon_for_prep.join(".cryo/reset-in-progress.json"),
                        r#"{"archive_name":"2026-06-01_12-00-00","generation_rotated":false}"#,
                    )
                    .unwrap();
                }),
            )
        })
        .await
        .unwrap()
        .unwrap();
        srv.abort();
        assert!(
            prep_ran.load(Ordering::SeqCst),
            "after_prep hook must actually execute during Web Push preparation"
        );
        assert!(
            canon.join(".cryo/reset-in-progress.json").is_file(),
            "reset marker written by after_prep must exist on disk"
        );
        assert_eq!(delivered, 0);
        assert_eq!(
            hits.load(Ordering::SeqCst),
            1,
            "Web Push must abort BEFORE HTTP POST when reset begins during prep"
        );
    }

    // 2. Multiple endpoints: reset begins while endpoint #1 is delivering ->
    //    endpoint #2 MUST NOT receive the pre-reset notification!
    {
        let ws = tempfile::tempdir().unwrap();
        let ch = ws.path().join("push-reset-multi");
        std::fs::create_dir_all(ch.join(".cryo")).unwrap();
        std::fs::write(ch.join("cryo.toml"), "agent = \"/bin/sh\"\n").unwrap();
        let canon = ch.canonicalize().unwrap();
        let now = chrono::Local::now().naive_local();
        let req = call_request::create_call_request(
            &canon,
            "Multi reset",
            "Reset between endpoints",
            &[],
            call_request::CallUrgency::Urgent,
            now,
            &OutboundCallConfig::default(),
        )
        .unwrap();
        let target = crate::hub::voice::push::RingNotificationTarget::capture(&canon, &req.id)
            .expect("captured target");

        let hits = Arc::new(AtomicUsize::new(0));
        let hits_srv = hits.clone();
        let canon_srv = canon.clone();
        let router = axum::Router::new().route(
            "/push",
            axum::routing::post(move || {
                let hits_srv = hits_srv.clone();
                let canon_srv = canon_srv.clone();
                async move {
                    let n = hits_srv.fetch_add(1, Ordering::SeqCst);
                    if n == 0 {
                        std::fs::write(
                            canon_srv.join(".cryo/reset-in-progress.json"),
                            r#"{"archive_name":"2026-06-01_12-00-00","generation_rotated":false}"#,
                        )
                        .unwrap();
                    }
                    axum::http::StatusCode::CREATED
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });

        let rng = SystemRandom::new();
        let ua_priv = EphemeralPrivateKey::generate(&ECDH_P256, &rng).unwrap();
        let p256dh = URL_SAFE_NO_PAD.encode(ua_priv.compute_public_key().unwrap().as_ref());
        let auth = URL_SAFE_NO_PAD.encode([0x55u8; 16]);
        let store_path = ws.path().join("web-push-2.json");
        let push_hub = crate::hub::voice::push::PushHub::with_store_path(store_path.clone());
        let _ = push_hub.vapid_public_info().unwrap();
        let mut store: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&store_path).unwrap()).unwrap();
        store["subscriptions"] = serde_json::json!([
            {
                "endpoint": format!("http://{addr}/push?sub=1"),
                "p256dh": p256dh,
                "auth": auth,
                "created_at": "2026-06-01T10:00:00",
                "revision": 1
            },
            {
                "endpoint": format!("http://{addr}/push?sub=2"),
                "p256dh": p256dh,
                "auth": auth,
                "created_at": "2026-06-01T10:00:01",
                "revision": 2
            }
        ]);
        std::fs::write(&store_path, serde_json::to_string(&store).unwrap()).unwrap();

        let (delivered, _) = tokio::task::spawn_blocking(move || {
            let eligible = || target.is_still_ringing();
            push_hub.send_to_all_for_owner_until_real_sender_with_eligibility_for_test(
                &serde_json::json!({"type": "call_ring", "subject": "Reset mid-batch"}),
                99_000,
                &|| 50_000,
                Some(&eligible),
                None,
            )
        })
        .await
        .unwrap()
        .unwrap();
        srv.abort();
        assert_eq!(delivered, 1);
        assert_eq!(
            hits.load(Ordering::SeqCst),
            1,
            "second Web Push endpoint must not fire after reset starts during first endpoint"
        );
    }

    // 3. Webhook completed reset: complete an ENTIRE reset (so marker is GONE
    //    and generation rotated) between initial peek and webhook dispatch ->
    //    ZERO webhook POST!
    {
        let ws = tempfile::tempdir().unwrap();
        let ch = ws.path().join("webhook-completed-reset");
        std::fs::create_dir_all(&ch).unwrap();
        crate::config::save_config(&ch.join("cryo.toml"), &crate::config::CryoConfig::default())
            .unwrap();
        let canon = ch.canonicalize().unwrap();
        let now = chrono::Local::now().naive_local();
        let req = call_request::create_call_request(
            &canon,
            "Completed reset webhook",
            "Entire reset completes before webhook dispatch",
            &[],
            call_request::CallUrgency::Urgent,
            now,
            &OutboundCallConfig::default(),
        )
        .unwrap();

        let hits = Arc::new(AtomicUsize::new(0));
        let hits_srv = hits.clone();
        let router = axum::Router::new().route(
            "/hook",
            axum::routing::post(move || {
                let hits_srv = hits_srv.clone();
                async move {
                    hits_srv.fetch_add(1, Ordering::SeqCst);
                    axum::http::StatusCode::OK
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });

        let voice_cfg_path = ws.path().join("voice.toml");
        std::fs::write(
            &voice_cfg_path,
            format!("[outbound_calls]\nwebhook_url = \"http://{addr}/hook\"\n"),
        )
        .unwrap();
        let app = Arc::new(
            AppState::local_only(ws.path().to_path_buf())
                .with_voice(Arc::new(crate::hub::voice::VoiceHub::with_config_path(
                    voice_cfg_path,
                )))
                .with_push(Arc::new(crate::hub::voice::push::PushHub::with_store_path(
                    ws.path().join("empty-push.json"),
                ))),
        );
        app.refresh();

        let post_peek_reached = Arc::new(tokio::sync::Notify::new());
        let post_peek_release = Arc::new(tokio::sync::Notify::new());
        let worker_done = Arc::new(tokio::sync::Notify::new());
        let _handle = crate::hub::voice::push::spawn_call_ring_dispatcher_with_hooks(
            app.clone(),
            crate::hub::voice::push::PushDispatcherTestHooks {
                now_ms: Arc::new(|| 1_000_000),
                post_peek_reached: Some(post_peek_reached.clone()),
                post_peek_release: Some(post_peek_release.clone()),
                worker_done: Some(worker_done.clone()),
            },
        );
        let chamber_id = crate::hub::discovery::encode_id(&canon);
        let _ = app.tx.send(SseEvent::CallRing {
            chamber_id,
            chamber_name: "webhook-completed-reset".into(),
            request_id: req.id.clone(),
            subject: req.subject.clone(),
            brief: req.brief.clone(),
            files: vec![],
            urgency: "urgent".into(),
            created_at: req.created_at.clone(),
            expires_at: req.expires_at.clone(),
            expires_at_ms: 1_090_000,
        });
        tokio::time::timeout(Duration::from_secs(3), post_peek_reached.notified())
            .await
            .expect("dispatcher must reach post-peek hook");

        // Complete an ENTIRE chamber reset so `.cryo/reset-in-progress.json`
        // is already GONE, generation rotated, and the original ring was archived!
        crate::lifecycle::reset_chamber(&canon).unwrap();
        assert!(!canon.join(".cryo/reset-in-progress.json").exists());

        let done_fut = worker_done.notified();
        post_peek_release.notify_one();
        tokio::time::timeout(Duration::from_secs(3), done_fut)
            .await
            .expect("dispatcher must finish");
        srv.abort();

        assert_eq!(
            hits.load(Ordering::SeqCst),
            0,
            "completed reset between peek and dispatch must suppress webhook even after reset marker is removed"
        );
    }
}

#[cfg(unix)]
#[tokio::test]
async fn round85_p2_9_p2_10_p2_11_p2_13_p2_14_receipts_cas_archive_and_push_suppression() {
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    use base64::Engine as _;
    use ring::agreement::{EphemeralPrivateKey, ECDH_P256};
    use ring::rand::SystemRandom;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    let make_record = |canon: &std::path::Path,
                       pin: &crate::lifecycle::ChamberDirPin,
                       gen: &str,
                       call_id: &str| {
        crate::hub::voice::summary::CallRecord {
            call_id: call_id.into(),
            chamber_id: crate::hub::discovery::encode_id(canon),
            chamber_dir: canon.to_path_buf(),
            chamber_dir_pin: Some(pin.clone()),
            chamber_name: "summary-r85".into(),
            chamber_generation: gen.into(),
            caller: "Owner".into(),
            started_at: chrono::NaiveDate::from_ymd_opt(2026, 6, 1)
                .unwrap()
                .and_hms_opt(12, 0, 0)
                .unwrap(),
            duration_secs: 45,
            turns: vec![crate::hub::voice::summary::TranscriptTurn {
                speaker: "Owner".into(),
                text: "Verify large transcript and summary durability".into(),
                timestamp: chrono::Local::now().naive_local(),
            }],
            cited_files: vec![],
            cited_urls: vec![],
            created_todos: vec![],
            call_request_id: None,
            call_request_subject: None,
        }
    };

    // 1. R85-P2-9: Oversized delegated tasks (> 1 MiB) and oversized transcript
    //    (> 4 MiB, with multi-byte UTF-8 across the 8 KiB prefix boundary) MUST
    //    write a bounded summary + full transcript AND retry `finalize_call`
    //    idempotently without duplicating either file!
    {
        let ws = tempfile::tempdir().unwrap();
        let ch = ws.path().join("r85-p2-9-oversized");
        std::fs::create_dir_all(ch.join(".cryo")).unwrap();
        std::fs::write(ch.join("cryo.toml"), "agent = \"/bin/sh\"\n").unwrap();
        let canon = ch.canonicalize().unwrap();
        let pin = crate::lifecycle::ChamberDirPin::capture(&canon).unwrap();
        let gen = crate::lifecycle::chamber_generation_checked(&canon).unwrap();
        let app = Arc::new(AppState::local_only(ws.path().to_path_buf()));

        let mut rec = make_record(&canon, &pin, &gen, "call-r85-p2-9-oversized-full-id");
        // > 1.2 MiB of created TODOs would previously exceed 1 MiB summary receipt limit.
        rec.created_todos = (0..120)
            .map(|i| crate::hub::voice::summary::CreatedTodo {
                id: i + 1,
                at: "2026-06-01T12:00".into(),
                text: format!("task-{i}: {}", "x".repeat(11_000)),
            })
            .collect();
        // > 4.2 MiB transcript with CJK characters spanning the 8 KiB prefix boundary.
        rec.turns = vec![crate::hub::voice::summary::TranscriptTurn {
            speaker: "Owner".into(),
            text: "测".repeat(1_500_000), // 4.5 MiB UTF-8
            timestamp: chrono::Local::now().naive_local(),
        }];

        let first_id = crate::hub::voice::summary::finalize_call(rec.clone(), None, app.tx.clone())
            .await
            .unwrap()
            .expect("first finalize_call must publish summary");
        let second_id =
            crate::hub::voice::summary::finalize_call(rec.clone(), None, app.tx.clone())
                .await
                .unwrap()
                .expect("retry finalize_call must reuse summary and >4MiB transcript");
        assert_eq!(
            first_id, second_id,
            "retry must reuse exact summary message"
        );

        let outbox_files: Vec<_> = std::fs::read_dir(canon.join("messages/outbox"))
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.path().extension().is_some_and(|x| x == "md"))
            .collect();
        assert_eq!(
            outbox_files.len(),
            1,
            "R85-P2-9: oversized summary retry must NOT create a duplicate outbox file"
        );
        assert!(
            outbox_files[0].metadata().unwrap().len() < 1024 * 1024,
            "bounded summary must fit strictly below MAX_SUMMARY_RECEIPT_BYTES"
        );

        let transcript_files: Vec<_> = std::fs::read_dir(canon.join("calls"))
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.path().extension().is_some_and(|x| x == "md"))
            .collect();
        assert_eq!(
            transcript_files.len(),
            1,
            "R85-P2-9: >4MiB transcript retry must reuse existing transcript, not create fallback duplicate"
        );
        assert!(
            transcript_files[0].metadata().unwrap().len() > 4 * 1024 * 1024,
            "transcript fixture must exceed 4 MiB"
        );
    }

    // 2. R85-P2-10: Concurrent unrelated transcript inserted at the absent
    //    short-ID filename right before rename MUST NOT be overwritten;
    //    expected-absence CAS must advance to the full-ID fallback filename!
    {
        let ws = tempfile::tempdir().unwrap();
        let ch = ws.path().join("r85-p2-10-transcript-race");
        std::fs::create_dir_all(ch.join(".cryo")).unwrap();
        std::fs::write(ch.join("cryo.toml"), "agent = \"/bin/sh\"\n").unwrap();
        let canon = ch.canonicalize().unwrap();
        let pin = crate::lifecycle::ChamberDirPin::capture(&canon).unwrap();
        let gen = crate::lifecycle::chamber_generation_checked(&canon).unwrap();
        let app = Arc::new(AppState::local_only(ws.path().to_path_buf()));

        let rec = make_record(&canon, &pin, &gen, "ab12cd34-r85-p2-10-full-unique-id");
        let short_name = "2026-06-01T12-00-00_owner_ab12cd34.md".to_string();
        let calls_dir = canon.join("calls");
        std::fs::create_dir_all(&calls_dir).unwrap();
        let calls_canon = calls_dir.canonicalize().unwrap();
        let foreign_content =
            "# Voice Call Transcript — other\n\n- **Call ID:** ab12cd34-unrelated-other-call\n";
        let short_name_cb = short_name.clone();
        let calls_dir_cb = calls_canon.clone();
        let hook_ran = Arc::new(AtomicBool::new(false));
        let hook_ran_cb = hook_ran.clone();
        crate::lifecycle::TEST_BEFORE_PINNED_RENAME_HOOKS_FOR_PATH
            .lock()
            .unwrap()
            .insert(
                (calls_canon.clone(), short_name.clone()),
                Box::new(move |_, fname| {
                    if fname == short_name_cb {
                        hook_ran_cb.store(true, Ordering::SeqCst);
                        std::fs::write(calls_dir_cb.join(&short_name_cb), foreign_content).unwrap();
                    }
                }),
            );

        let published =
            crate::hub::voice::summary::finalize_call(rec.clone(), None, app.tx.clone())
                .await
                .unwrap();
        assert!(
            hook_ran.load(Ordering::SeqCst),
            "pre-rename collision hook must have executed inside spawn_blocking"
        );
        assert!(published.is_some());
        assert_eq!(
            std::fs::read_to_string(calls_dir.join(&short_name)).unwrap(),
            foreign_content,
            "R85-P2-10: unrelated short-ID transcript must NOT be overwritten"
        );
        let fallback_name = "2026-06-01T12-00-00_owner_ab12cd34r85p210fulluniqueid.md";
        assert!(
            calls_dir.join(fallback_name).is_file(),
            "R85-P2-10: transcript must publish to full-ID fallback filename on short-ID CAS conflict"
        );
    }

    // 3. R85-P2-11: In-place content rewrite (same inode, changed metadata/
    //    header) during durability sync MUST be rejected by BOTH
    //    `find_outbox_receipt_in_pin` AND transcript reuse verification!
    {
        let ws = tempfile::tempdir().unwrap();
        let ch = ws.path().join("r85-p2-11-inplace-rewrite");
        std::fs::create_dir_all(ch.join(".cryo")).unwrap();
        std::fs::write(ch.join("cryo.toml"), "agent = \"/bin/sh\"\n").unwrap();
        let canon = ch.canonicalize().unwrap();
        let pin = crate::lifecycle::ChamberDirPin::capture(&canon).unwrap();
        let gen = crate::lifecycle::chamber_generation_checked(&canon).unwrap();
        let app = Arc::new(AppState::local_only(ws.path().to_path_buf()));

        // (a) Outbox receipt rewritten in place (same inode via `fs::write`!)
        //     during `sync_fn` -> MUST NOT return stale parsed summary!
        let mut meta = std::collections::BTreeMap::new();
        meta.insert("kind".into(), "call_summary".into());
        meta.insert("call_id".into(), "r85-p2-11-outbox-id".into());
        let msg = crate::message::Message {
            from: "voice".into(),
            subject: "Original summary".into(),
            body: "Original body".into(),
            timestamp: chrono::Local::now().naive_local(),
            metadata: meta,
            is_question: false,
        };
        let written_path = crate::channel::MessageStore::write_outbox_in_pin(&pin, &msg).unwrap();
        let rewrite_path = written_path.clone();
        let sync_rewrites = Arc::new(AtomicBool::new(false));
        let sync_flag = sync_rewrites.clone();
        let found = crate::channel::MessageStore::find_outbox_receipt_in_pin(
            &pin,
            1024 * 1024,
            Some(move |dir_pin: &crate::lifecycle::ChamberDirPin| {
                if !sync_flag.swap(true, Ordering::SeqCst) {
                    // Rewrite SAME inode in place with a different call_id!
                    let mut altered = msg.clone();
                    altered
                        .metadata
                        .insert("call_id".into(), "different-call-id".into());
                    std::fs::write(&rewrite_path, crate::message::message_to_markdown(&altered))?;
                }
                dir_pin.sync_dir()
            }),
            |m| m.metadata.get("call_id").map(String::as_str) == Some("r85-p2-11-outbox-id"),
        )
        .unwrap();
        assert!(sync_rewrites.load(Ordering::SeqCst));
        assert!(
            found.is_none(),
            "R85-P2-11: find_outbox_receipt_in_pin must reject stale match when file was rewritten in place"
        );

        // (b) Transcript rewritten in place (same inode) during `calls/` sync
        //     -> `finalize_call` MUST NOT reuse the rewritten short-ID file!
        let rec = make_record(&canon, &pin, &gen, "cd34ef56-r85-p2-11-transcript-id");
        let calls_dir = canon.join("calls");
        std::fs::create_dir_all(&calls_dir).unwrap();
        let short_path = calls_dir.join("2026-06-01T12-00-00_owner_cd34ef56.md");
        std::fs::write(
            &short_path,
            "# Voice Call Transcript — summary-r85\n\n- **Call ID:** cd34ef56-r85-p2-11-transcript-id\n",
        )
        .unwrap();
        let short_path_cb = short_path.clone();
        let calls_canon = calls_dir.canonicalize().unwrap();
        crate::hub::voice::summary::TEST_ON_SUMMARY_REUSE_SYNC_HOOKS
            .lock()
            .unwrap()
            .insert(
                calls_canon,
                Box::new(move |_| {
                    // Rewrite SAME inode in place with a different Call ID!
                    std::fs::write(
                        &short_path_cb,
                        "# Voice Call Transcript — summary-r85\n\n- **Call ID:** rewritten-other-id\n",
                    )
                    .unwrap();
                }),
            );
        let published =
            crate::hub::voice::summary::finalize_call(rec.clone(), None, app.tx.clone())
                .await
                .unwrap();
        assert!(published.is_some());
        let fallback_path =
            calls_dir.join("2026-06-01T12-00-00_owner_cd34ef56r85p211transcriptid.md");
        assert!(
            fallback_path.is_file(),
            "R85-P2-11: in-place transcript rewrite during sync must refuse reuse and publish to fallback filename"
        );
    }

    // 4. R85-P2-13: Archiving a chamber after target capture MUST suppress BOTH
    //    Web Push and Webhook delivery!
    {
        let state_home = tempfile::tempdir().unwrap();
        let _state =
            crate::test_support::EnvVarGuard::set_path("XDG_STATE_HOME", state_home.path());
        let ws = tempfile::tempdir().unwrap();
        let ch = ws.path().join("r85-p2-13-archive-suppress");
        std::fs::create_dir_all(ch.join(".cryo")).unwrap();
        std::fs::write(ch.join("cryo.toml"), "agent = \"/bin/sh\"\n").unwrap();
        crate::registry::remember_chamber(&ch).unwrap();
        let canon = ch.canonicalize().unwrap();
        let now = chrono::Local::now().naive_local();
        let req = call_request::create_call_request(
            &canon,
            "Archived ring",
            "Must be suppressed once chamber is archived",
            &[],
            call_request::CallUrgency::Urgent,
            now,
            &OutboundCallConfig::default(),
        )
        .unwrap();

        let hits = Arc::new(AtomicUsize::new(0));
        let hits_srv = hits.clone();
        let router = axum::Router::new().route(
            "/hook",
            axum::routing::post(move || {
                let hits_srv = hits_srv.clone();
                async move {
                    hits_srv.fetch_add(1, Ordering::SeqCst);
                    axum::http::StatusCode::OK
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });

        let voice_cfg_path = ws.path().join("voice.toml");
        std::fs::write(
            &voice_cfg_path,
            format!("[outbound_calls]\nwebhook_url = \"http://{addr}/hook\"\n"),
        )
        .unwrap();
        let app = Arc::new(
            AppState::with_discovery_options(
                ws.path().to_path_buf(),
                crate::hub::discovery::DiscoveryOptions::all_chambers(),
            )
            .with_voice(Arc::new(crate::hub::voice::VoiceHub::with_config_path(
                voice_cfg_path,
            )))
            .with_push(Arc::new(crate::hub::voice::push::PushHub::with_store_path(
                ws.path().join("empty-push.json"),
            ))),
        );
        app.refresh();

        let post_peek_reached = Arc::new(tokio::sync::Notify::new());
        let post_peek_release = Arc::new(tokio::sync::Notify::new());
        let worker_done = Arc::new(tokio::sync::Notify::new());
        let _handle = crate::hub::voice::push::spawn_call_ring_dispatcher_with_hooks(
            app.clone(),
            crate::hub::voice::push::PushDispatcherTestHooks {
                now_ms: Arc::new(|| 1_000_000),
                post_peek_reached: Some(post_peek_reached.clone()),
                post_peek_release: Some(post_peek_release.clone()),
                worker_done: Some(worker_done.clone()),
            },
        );
        let _ = app.tx.send(SseEvent::CallRing {
            chamber_id: crate::hub::discovery::encode_id(&canon),
            chamber_name: "r85-p2-13-archive-suppress".into(),
            request_id: req.id.clone(),
            subject: req.subject.clone(),
            brief: req.brief.clone(),
            files: vec![],
            urgency: "urgent".into(),
            created_at: req.created_at.clone(),
            expires_at: req.expires_at.clone(),
            expires_at_ms: 1_090_000,
        });
        tokio::time::timeout(Duration::from_secs(3), post_peek_reached.notified())
            .await
            .expect("dispatcher must pause at post-peek hook");

        crate::hub::lifecycle::archive_chamber(&canon).unwrap();
        app.refresh();

        let done_fut = worker_done.notified();
        post_peek_release.notify_one();
        tokio::time::timeout(Duration::from_secs(3), done_fut)
            .await
            .expect("dispatcher must finish");
        srv.abort();
        assert_eq!(
            hits.load(Ordering::SeqCst),
            0,
            "R85-P2-13: archiving chamber after target capture must suppress webhook delivery"
        );
    }

    // 5. R85-P2-14: Late claim suppression while waiting on the Web Push store
    //    lock MUST NOT poison `dispatched`; releasing the claim and
    //    re-broadcasting `CallRing` MUST deliver the push!
    {
        let ws = tempfile::tempdir().unwrap();
        let ch = ws.path().join("r85-p2-14-late-claim");
        std::fs::create_dir_all(ch.join(".cryo")).unwrap();
        std::fs::write(ch.join("cryo.toml"), "agent = \"/bin/sh\"\n").unwrap();
        let canon = ch.canonicalize().unwrap();
        let now = chrono::Local::now().naive_local();
        let req = call_request::create_call_request(
            &canon,
            "Retryable push after temporary claim",
            "Must not poison dedup",
            &[],
            call_request::CallUrgency::Urgent,
            now,
            &OutboundCallConfig::default(),
        )
        .unwrap();

        let hits = Arc::new(AtomicUsize::new(0));
        let hits_srv = hits.clone();
        let router = axum::Router::new().route(
            "/push",
            axum::routing::post(move || {
                let hits_srv = hits_srv.clone();
                async move {
                    hits_srv.fetch_add(1, Ordering::SeqCst);
                    axum::http::StatusCode::CREATED
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });

        let rng = SystemRandom::new();
        let ua_priv = EphemeralPrivateKey::generate(&ECDH_P256, &rng).unwrap();
        let p256dh = URL_SAFE_NO_PAD.encode(ua_priv.compute_public_key().unwrap().as_ref());
        let auth = URL_SAFE_NO_PAD.encode([0x55u8; 16]);
        let store_path = ws.path().join("web-push-r85-p2-14.json");
        let push_hub = Arc::new(
            crate::hub::voice::push::PushHub::with_store_path_allowing_http_for_test(
                store_path.clone(),
            ),
        );
        let _ = push_hub.vapid_public_info().unwrap();
        let mut store: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&store_path).unwrap()).unwrap();
        store["subscriptions"] = serde_json::json!([{
            "endpoint": format!("http://{addr}/push"),
            "p256dh": p256dh,
            "auth": auth,
            "created_at": "2026-06-01T10:00:00",
            "revision": 1
        }]);
        std::fs::write(&store_path, serde_json::to_string(&store).unwrap()).unwrap();

        let app = Arc::new(
            AppState::local_only(ws.path().to_path_buf())
                .with_voice(Arc::new(crate::hub::voice::VoiceHub::with_config_path(
                    ws.path().join("voice-empty.toml"),
                )))
                .with_push(push_hub),
        );
        app.refresh();

        let post_peek_reached = Arc::new(tokio::sync::Notify::new());
        let post_peek_release = Arc::new(tokio::sync::Notify::new());
        let worker_done = Arc::new(tokio::sync::Notify::new());
        let _handle = crate::hub::voice::push::spawn_call_ring_dispatcher_with_hooks(
            app.clone(),
            crate::hub::voice::push::PushDispatcherTestHooks {
                now_ms: Arc::new(|| 1_000_000),
                post_peek_reached: Some(post_peek_reached.clone()),
                post_peek_release: Some(post_peek_release.clone()),
                worker_done: Some(worker_done.clone()),
            },
        );
        let emit_ring = || {
            let _ = app.tx.send(SseEvent::CallRing {
                chamber_id: crate::hub::discovery::encode_id(&canon),
                chamber_name: "r85-p2-14-late-claim".into(),
                request_id: req.id.clone(),
                subject: req.subject.clone(),
                brief: req.brief.clone(),
                files: vec![],
                urgency: "urgent".into(),
                created_at: req.created_at.clone(),
                expires_at: req.expires_at.clone(),
                expires_at_ms: 1_090_000,
            });
        };

        // Hold the push store lock while the dispatcher enters delivery so
        // `snapshot_for_delivery` waits; while it waits, temporarily reserve
        // the call request so the late pre-POST eligibility check suppresses!
        let store_lock_path = ws.path().join("web-push-r85-p2-14.json.lock");
        let store_lock = crate::persistence::FileLock::lock_exclusive(&store_lock_path).unwrap();
        emit_ring();
        tokio::time::timeout(Duration::from_secs(3), post_peek_reached.notified())
            .await
            .expect("dispatcher must reach post-peek hook");

        let done_first = worker_done.notified();
        post_peek_release.notify_one();
        // Let the worker advance past initial check and block on `store_lock`.
        tokio::time::sleep(Duration::from_millis(80)).await;
        let call_request::ClaimOutcome::Claimed(reserved) =
            call_request::reserve_call_request(&canon, &req.id, now, 60, false).unwrap()
        else {
            panic!("expected Claimed");
        };
        let res_id = reserved.reservation_id.clone().unwrap();
        drop(store_lock);
        tokio::time::timeout(Duration::from_secs(3), done_first)
            .await
            .expect("first suppressed attempt must finish");
        assert_eq!(
            hits.load(Ordering::SeqCst),
            0,
            "temporary claim during push store lock wait must suppress first push"
        );

        // Release the reservation back to `Ringing` and re-broadcast the ring!
        call_request::release_call_request_reservation(&canon, &req.id, &res_id, now).unwrap();
        let reached_second = post_peek_reached.notified();
        emit_ring();
        tokio::time::timeout(Duration::from_secs(3), reached_second)
            .await
            .expect("R85-P2-14: restored ring must NOT be rejected by poisoned dispatched dedup");
        let done_second = worker_done.notified();
        post_peek_release.notify_one();
        tokio::time::timeout(Duration::from_secs(3), done_second)
            .await
            .expect("second delivery must complete");
        srv.abort();
        assert_eq!(
            hits.load(Ordering::SeqCst),
            1,
            "R85-P2-14: restored ring after temporary claim suppression must deliver Web Push"
        );
    }
}
