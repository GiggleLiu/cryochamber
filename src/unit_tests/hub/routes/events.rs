use super::*;

use axum::response::IntoResponse;

/// The mailbox id every helper-built event carries — same shape as the ids
/// `GET /api/chambers/{id}/messages` returns (`<source>/<filename>`).
const MESSAGE_ID: &str = "inbox/2026-08-15T10-00-00_hi_0001.md";

fn new_message(chamber_id: &str, body: &str) -> SseEvent {
    SseEvent::NewMessage {
        id: MESSAGE_ID.into(),
        chamber_id: chamber_id.into(),
        direction: "inbox".into(),
        from: "x".into(),
        subject: "".into(),
        body: body.into(),
        timestamp: "t".into(),
        is_question: false,
        thread_id: None,
        shared_from: None,
        kind: None,
        call_meta: None,
        call_request: None,
    }
}

/// Drain the SSE response body until `events` `\n\n`-terminated frames have
/// arrived (or 2s elapse), returning the raw wire text.
async fn drain(response: axum::response::Response, events: usize) -> String {
    let mut stream = response.into_body().into_data_stream();
    let mut text = String::new();
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(2);
    while text.matches("\n\n").count() < events {
        let chunk = tokio::time::timeout_at(deadline, stream.next()).await;
        match chunk {
            Ok(Some(Ok(bytes))) => text.push_str(&String::from_utf8_lossy(&bytes)),
            Ok(Some(Err(e))) => panic!("stream error: {e}"),
            Ok(None) => break,
            Err(_) => break, // timed out: return what we have
        }
    }
    text
}

#[tokio::test]
async fn invite_stream_only_carries_scoped_chambers() {
    let dir = tempfile::tempdir().unwrap();
    let app = Arc::new(AppState::local_only(dir.path().to_path_buf()));
    let role = crate::hub::tokens::Role::Invite {
        name: "Alice".into(),
        chambers: vec!["mine".into()],
        access: crate::hub::tokens::InviteAccess::Collaborator,
    };

    let sse = get_events(State(app.clone()), Some(axum::Extension(role)), None, None).await;
    let response = sse.into_response();

    app.tx.send(new_message("mine", "visible")).unwrap();
    app.tx.send(new_message("other", "SECRET")).unwrap();
    app.tx.send(SseEvent::IndexChanged).unwrap();

    let text = drain(response, 2).await;

    assert!(text.contains("visible"), "scoped message missing: {text}");
    assert!(
        text.contains("event: index"),
        "index event must reach every client: {text}"
    );
    assert!(
        !text.contains("SECRET"),
        "out-of-scope chamber leaked into the invite stream: {text}"
    );
    assert!(!text.contains("\"chamber_id\":\"other\""), "got {text}");
}

#[tokio::test]
async fn owner_and_open_mode_streams_are_unfiltered() {
    let dir = tempfile::tempdir().unwrap();
    let app = Arc::new(AppState::local_only(dir.path().to_path_buf()));

    for role in [Some(axum::Extension(crate::hub::tokens::Role::Owner)), None] {
        let response = get_events(State(app.clone()), role, None, None)
            .await
            .into_response();
        app.tx.send(new_message("mine", "visible")).unwrap();
        app.tx.send(new_message("other", "also-visible")).unwrap();

        let text = drain(response, 2).await;
        assert!(text.contains("visible"), "got {text}");
        assert!(text.contains("also-visible"), "got {text}");
    }
}

#[tokio::test]
async fn message_frames_carry_the_mailbox_message_id() {
    // The client dedupes a pushed message against the fetched messages list by
    // id, so the wire frame must carry the real mailbox id, not a synthetic one.
    let dir = tempfile::tempdir().unwrap();
    let app = Arc::new(AppState::local_only(dir.path().to_path_buf()));

    let response = get_events(State(app.clone()), None, None, None)
        .await
        .into_response();
    app.tx.send(new_message("mine", "visible")).unwrap();

    let text = drain(response, 1).await;
    assert!(
        text.contains(&format!("\"id\":\"{MESSAGE_ID}\"")),
        "message frame must carry the mailbox id: {text}"
    );
}

#[tokio::test]
async fn invite_stream_filters_status_and_log_events_too() {
    let dir = tempfile::tempdir().unwrap();
    let app = Arc::new(AppState::local_only(dir.path().to_path_buf()));
    let role = crate::hub::tokens::Role::Invite {
        name: "Alice".into(),
        chambers: vec!["mine".into()],
        access: crate::hub::tokens::InviteAccess::Collaborator,
    };

    let response = get_events(State(app.clone()), Some(axum::Extension(role)), None, None)
        .await
        .into_response();

    app.tx
        .send(SseEvent::LogLine {
            chamber_id: "other".into(),
            line: "SECRET-LOG".into(),
        })
        .unwrap();
    app.tx
        .send(SseEvent::StatusChange {
            chamber_id: "other".into(),
        })
        .unwrap();
    app.tx
        .send(SseEvent::StatusChange {
            chamber_id: "mine".into(),
        })
        .unwrap();

    let text = drain(response, 1).await;
    assert!(!text.contains("SECRET-LOG"), "log line leaked: {text}");
    assert!(!text.contains("\"chamber_id\":\"other\""), "got {text}");
    assert!(text.contains("\"chamber_id\":\"mine\""), "got {text}");
}

#[tokio::test]
async fn revoking_an_invite_silences_its_live_stream() {
    // An SSE stream is long-lived: the guard only runs once, at connect time.
    // Revocation must therefore be enforced per event against the live store,
    // otherwise a revoked guest keeps receiving chamber traffic indefinitely.
    let dir = tempfile::tempdir().unwrap();
    let app = Arc::new(AppState::local_only(dir.path().to_path_buf()));

    let mut tf = crate::hub::tokens::TokenFile::default();
    tf.ensure_owner().unwrap();
    let alice = tf
        .create_invite("Alice", vec!["mine".into()])
        .unwrap()
        .token;
    let path = dir.path().join("tokens.json");
    crate::hub::tokens::save_tokens(&path, &tf).unwrap();
    let ctx = crate::hub::auth::AuthCtx::load(&path).unwrap();

    let role = crate::hub::tokens::Role::Invite {
        name: "Alice".into(),
        chambers: vec!["mine".into()],
        access: crate::hub::tokens::InviteAccess::Collaborator,
    };
    let response = get_events(
        State(app.clone()),
        Some(axum::Extension(role)),
        Some(axum::Extension(ctx.clone())),
        Some(axum::Extension(crate::hub::auth::BearerToken(alice))),
    )
    .await
    .into_response();
    let mut stream = response.into_body().into_data_stream();

    // Positive path first: the stream really is delivering before revocation.
    app.tx.send(new_message("mine", "before-revoke")).unwrap();
    let first = tokio::time::timeout(std::time::Duration::from_secs(2), stream.next())
        .await
        .expect("first event should arrive")
        .expect("stream open")
        .unwrap();
    let first = String::from_utf8_lossy(&first).into_owned();
    assert!(first.contains("before-revoke"), "got {first}");

    // Revoke through the shared store the guard reads from.
    ctx.mutate(|store| {
        anyhow::ensure!(store.revoke("Alice"), "Alice should have been active");
        Ok(())
    })
    .expect("revoke should persist");

    app.tx.send(new_message("mine", "AFTER-REVOKE")).unwrap();
    let mut tail = String::new();
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_millis(500);
    while let Ok(Some(Ok(bytes))) = tokio::time::timeout_at(deadline, stream.next()).await {
        tail.push_str(&String::from_utf8_lossy(&bytes));
    }
    assert!(
        !tail.contains("AFTER-REVOKE"),
        "revoked invite kept receiving events: {tail}"
    );
}

#[tokio::test]
async fn broadcast_multiplexes_by_chamber_id() {
    let (tx, mut rx_a) = tokio::sync::broadcast::channel::<SseEvent>(16);
    let mut rx_b = tx.subscribe();
    tx.send(SseEvent::StatusChange {
        chamber_id: "alpha".into(),
    })
    .unwrap();
    let a = rx_a.recv().await.unwrap();
    let b = rx_b.recv().await.unwrap();
    match (a, b) {
        (SseEvent::StatusChange { chamber_id: ca }, SseEvent::StatusChange { chamber_id: cb }) => {
            assert_eq!(ca, "alpha");
            assert_eq!(cb, "alpha");
        }
        _ => panic!("expected StatusChange"),
    }
}

#[tokio::test]
async fn a_lagging_client_is_told_to_resync_instead_of_losing_events_silently() {
    // The broadcast channel holds 256 events. A slow phone behind a chatty log
    // tail gets `Lagged` on its receiver; dropping that error would silently
    // discard whatever was evicted (possibly a NewMessage). The client must be
    // told, so it can refetch.
    let dir = tempfile::tempdir().unwrap();
    let app = Arc::new(AppState::local_only(dir.path().to_path_buf()));

    // Subscribe first (get_events subscribes at call time), then overflow.
    let response = get_events(State(app.clone()), None, None, None)
        .await
        .into_response();
    for i in 0..300 {
        app.tx.send(new_message("mine", &format!("m{i}"))).unwrap();
    }

    let text = drain(response, 1).await;
    assert!(
        text.starts_with("event: resync\ndata: {}"),
        "first frame after an overflow must be resync, got: {}",
        &text[..text.len().min(120)]
    );
}

/// Owner token + live store, the way the public-mode guard hands them over.
fn owner_live(dir: &std::path::Path) -> (Arc<crate::hub::auth::AuthCtx>, String) {
    let mut tf = crate::hub::tokens::TokenFile::default();
    let owner = tf.ensure_owner().unwrap();
    let path = dir.join("tokens.json");
    crate::hub::tokens::save_tokens(&path, &tf).unwrap();
    (crate::hub::auth::AuthCtx::load(&path).unwrap(), owner)
}

#[tokio::test]
async fn rotating_the_owner_token_ends_the_owner_stream() {
    // The owner's stream is as long-lived as a guest's. If the owner token is
    // replaced (rotation after a leak, say), the old credential's stream must
    // end, not keep delivering every chamber's traffic to whoever holds it.
    let dir = tempfile::tempdir().unwrap();
    let app = Arc::new(AppState::local_only(dir.path().to_path_buf()));
    let (ctx, owner) = owner_live(dir.path());

    let response = get_events(
        State(app.clone()),
        Some(axum::Extension(crate::hub::tokens::Role::Owner)),
        Some(axum::Extension(ctx.clone())),
        Some(axum::Extension(crate::hub::auth::BearerToken(owner))),
    )
    .await
    .into_response();
    let mut stream = response.into_body().into_data_stream();

    app.tx.send(new_message("mine", "before-rotate")).unwrap();
    let first = tokio::time::timeout(std::time::Duration::from_secs(2), stream.next())
        .await
        .expect("first event should arrive")
        .expect("stream open")
        .unwrap();
    assert!(String::from_utf8_lossy(&first).contains("before-rotate"));

    ctx.mutate(|store| {
        store.owner = Some(crate::hub::tokens::generate_token()?);
        Ok(())
    })
    .expect("rotation should persist");

    app.tx.send(new_message("mine", "AFTER-ROTATE")).unwrap();
    let mut tail = String::new();
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_millis(500);
    let mut ended = false;
    loop {
        match tokio::time::timeout_at(deadline, stream.next()).await {
            Ok(Some(Ok(bytes))) => tail.push_str(&String::from_utf8_lossy(&bytes)),
            Ok(Some(Err(e))) => panic!("stream error: {e}"),
            Ok(None) => {
                ended = true;
                break;
            }
            Err(_) => break,
        }
    }
    assert!(
        !tail.contains("AFTER-ROTATE"),
        "old owner token kept receiving: {tail}"
    );
    assert!(ended, "the stream must END (EOF), not merely fall silent");
}

#[tokio::test]
async fn a_live_owner_stream_still_receives_log_lines() {
    // Guests never get log lines. Making the owner's scope live must not turn
    // the owner into a guest by accident.
    let dir = tempfile::tempdir().unwrap();
    let app = Arc::new(AppState::local_only(dir.path().to_path_buf()));
    let (ctx, owner) = owner_live(dir.path());

    let response = get_events(
        State(app.clone()),
        Some(axum::Extension(crate::hub::tokens::Role::Owner)),
        Some(axum::Extension(ctx)),
        Some(axum::Extension(crate::hub::auth::BearerToken(owner))),
    )
    .await
    .into_response();
    app.tx
        .send(SseEvent::LogLine {
            chamber_id: "mine".into(),
            line: "OWNER-LOG".into(),
        })
        .unwrap();

    let text = drain(response, 1).await;
    assert!(text.contains("OWNER-LOG"), "owner lost log lines: {text}");
}

#[tokio::test]
async fn call_ring_and_claimed_events_are_owner_only() {
    let dir = tempfile::tempdir().unwrap();
    let mine_dir = dir.path().join("mine");
    std::fs::create_dir_all(mine_dir.join(".cryo")).unwrap();
    std::fs::write(mine_dir.join("cryo.toml"), "agent = \"/bin/sh\"\n").unwrap();
    let mine_canon = mine_dir.canonicalize().unwrap();
    let mine_id = crate::hub::discovery::encode_id(&mine_canon);
    let now = chrono::Local::now().naive_local();
    let req = crate::call_request::create_call_request(
        &mine_canon,
        "Owner secret topic",
        "Private brief",
        &[],
        crate::call_request::CallUrgency::Urgent,
        now,
        &crate::hub::voice::config::OutboundCallConfig::default(),
    )
    .unwrap();
    let app = Arc::new(AppState::local_only(dir.path().to_path_buf()));
    app.refresh();
    let (ctx, owner) = owner_live(dir.path());
    let guest_response = get_events(
        State(app.clone()),
        Some(axum::Extension(crate::hub::tokens::Role::Invite {
            name: "guest".into(),
            chambers: vec![mine_id.clone()],
            access: crate::hub::tokens::InviteAccess::Collaborator,
        })),
        None,
        None,
    )
    .await
    .into_response();
    let owner_response = get_events(
        State(app.clone()),
        Some(axum::Extension(crate::hub::tokens::Role::Owner)),
        Some(axum::Extension(ctx)),
        Some(axum::Extension(crate::hub::auth::BearerToken(owner))),
    )
    .await
    .into_response();

    app.tx
        .send(SseEvent::CallRing {
            chamber_id: mine_id.clone(),
            chamber_name: "mine".into(),
            request_id: req.id.clone(),
            subject: req.subject.clone(),
            brief: req.brief.clone(),
            files: vec![],
            urgency: "urgent".into(),
            created_at: req.created_at.clone(),
            expires_at: req.expires_at.clone(),
            expires_at_ms: chrono::Utc::now().timestamp_millis() + 90_000,
        })
        .unwrap();
    app.tx
        .send(SseEvent::CallClaimed {
            chamber_id: mine_id.clone(),
            request_id: req.id.clone(),
            reason: "answered".into(),
        })
        .unwrap();
    app.tx.send(new_message(&mine_id, "PUBLIC-MSG")).unwrap();

    let guest_text = drain(guest_response, 1).await;
    assert!(guest_text.contains("PUBLIC-MSG"));
    assert!(!guest_text.contains("call_ring"));
    assert!(!guest_text.contains("call_claimed"));
    assert!(!guest_text.contains("Owner secret topic"));

    let owner_text = drain(owner_response, 2).await;
    assert!(owner_text.contains("event: call_ring"));
    assert!(owner_text.contains("Owner secret topic"));
    assert!(owner_text.contains("event: call_claimed"));
}

#[tokio::test]
async fn owner_sse_connect_immediately_receives_already_ringing_calls() {
    let dir = tempfile::tempdir().unwrap();
    let chamber_dir = dir.path().join("alpha");
    std::fs::create_dir_all(&chamber_dir).unwrap();
    std::fs::write(chamber_dir.join("plan.md"), "# alpha\n").unwrap();
    std::fs::write(chamber_dir.join("cryo.toml"), "").unwrap();
    let req = crate::call_request::create_call_request(
        &chamber_dir,
        "Mid-ring reconnect",
        "Still waiting for your call.",
        &[],
        crate::call_request::CallUrgency::Normal,
        chrono::Local::now().naive_local(),
        &crate::hub::voice::config::OutboundCallConfig::default(),
    )
    .unwrap();

    let app = Arc::new(AppState::local_only(dir.path().to_path_buf()));
    app.refresh();
    let (ctx, owner) = owner_live(dir.path());
    let response = get_events(
        State(app),
        Some(axum::Extension(crate::hub::tokens::Role::Owner)),
        Some(axum::Extension(ctx)),
        Some(axum::Extension(crate::hub::auth::BearerToken(owner))),
    )
    .await
    .into_response();

    let text = drain(response, 1).await;
    assert!(
        text.contains("event: call_ring") && text.contains(&req.id),
        "owner SSE connect should snapshot active ring: {text}"
    );
}

#[tokio::test]
async fn round81_p3_1_expired_sse_ring_dropped_without_poisoning_dedup() {
    let dir = tempfile::tempdir().unwrap();
    let ch = dir.path().join("mine");
    std::fs::create_dir_all(ch.join(".cryo")).unwrap();
    std::fs::write(ch.join("cryo.toml"), "agent = \"/bin/sh\"\n").unwrap();
    let canon = ch.canonicalize().unwrap();
    let now = chrono::Local::now().naive_local();
    let req = crate::call_request::create_call_request(
        &canon,
        "LIVE-ACTIVE-RING",
        "Should be delivered",
        &[],
        crate::call_request::CallUrgency::Urgent,
        now,
        &crate::hub::voice::config::OutboundCallConfig::default(),
    )
    .unwrap();
    let chamber_id = crate::hub::discovery::encode_id(&canon);
    let app = Arc::new(AppState::local_only(dir.path().to_path_buf()));
    app.refresh();
    let (ctx, owner) = owner_live(dir.path());
    let response = get_events(
        State(app.clone()),
        Some(axum::Extension(crate::hub::tokens::Role::Owner)),
        Some(axum::Extension(ctx)),
        Some(axum::Extension(crate::hub::auth::BearerToken(owner))),
    )
    .await
    .into_response();

    app.tx
        .send(SseEvent::CallClaimed {
            chamber_id: chamber_id.clone(),
            request_id: req.id.clone(),
            reason: "released".into(),
        })
        .unwrap();

    let now_ms = chrono::Utc::now().timestamp_millis();
    // 1. Send an already-expired ring for `req.id` -> MUST be dropped AND
    //    must NOT insert `req.id` into the per-connection dedup set.
    app.tx
        .send(SseEvent::CallRing {
            chamber_id: chamber_id.clone(),
            chamber_name: "mine".into(),
            request_id: req.id.clone(),
            subject: "STALE-EXPIRED-RING".into(),
            brief: "Should be dropped".into(),
            files: vec![],
            urgency: "urgent".into(),
            created_at: req.created_at.clone(),
            expires_at: req.expires_at.clone(),
            expires_at_ms: now_ms - 5_000,
        })
        .unwrap();

    // 2. Follow with a live ring for the same `req.id` -> MUST be delivered!
    app.tx
        .send(SseEvent::CallRing {
            chamber_id,
            chamber_name: "mine".into(),
            request_id: req.id.clone(),
            subject: "LIVE-ACTIVE-RING-2".into(),
            brief: "Should be delivered".into(),
            files: vec![],
            urgency: "urgent".into(),
            created_at: req.created_at,
            expires_at: req.expires_at,
            expires_at_ms: now_ms + 90_000,
        })
        .unwrap();

    let text = drain(response, 3).await;
    assert!(
        !text.contains("STALE-EXPIRED-RING"),
        "already-expired SSE ring must be dropped: {text}"
    );
    assert!(
        text.contains("LIVE-ACTIVE-RING-2"),
        "live ring with same request_id must not be poisoned by dropped expired ring: {text}"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn round84_p2_8_sse_initial_snapshot_revalidates_before_emitting_queued_ring() {
    let dir = tempfile::tempdir().unwrap();
    let ch_a = dir.path().join("alpha");
    let ch_b = dir.path().join("beta");
    for ch in [&ch_a, &ch_b] {
        std::fs::create_dir_all(ch.join(".cryo")).unwrap();
        std::fs::write(ch.join("cryo.toml"), "agent = \"/bin/sh\"\n").unwrap();
    }
    let canon_a = ch_a.canonicalize().unwrap();
    let canon_b = ch_b.canonicalize().unwrap();
    let now = chrono::Local::now().naive_local();
    let req_a = crate::call_request::create_call_request(
        &canon_a,
        "PRE-RESET-ALPHA-RING",
        "Should be suppressed after reset starts mid-scan",
        &[],
        crate::call_request::CallUrgency::Urgent,
        now,
        &crate::hub::voice::config::OutboundCallConfig::default(),
    )
    .unwrap();
    let req_b = crate::call_request::create_call_request(
        &canon_b,
        "LIVE-BETA-RING",
        "Must still be emitted",
        &[],
        crate::call_request::CallUrgency::Urgent,
        now,
        &crate::hub::voice::config::OutboundCallConfig::default(),
    )
    .unwrap();

    let app = Arc::new(AppState::local_only(dir.path().to_path_buf()));
    app.refresh();

    // Pause right after collecting `alpha` (first in sorted order) and start a
    // reset on `alpha` BEFORE `beta` is collected and BEFORE queued rings emit!
    let alpha_for_hook = canon_a.clone();
    super::TEST_AFTER_COLLECT_ONE_CHAMBER_HOOKS
        .lock()
        .unwrap()
        .insert(
            canon_a.clone(),
            Box::new(move |collected| {
                assert_eq!(collected, alpha_for_hook.as_path());
                std::fs::write(
                    alpha_for_hook.join(".cryo/reset-in-progress.json"),
                    r#"{"archive_name":"2026-06-01_12-00-00","generation_rotated":false}"#,
                )
                .unwrap();
            }),
        );

    let response = get_events(State(app.clone()), None, None, None)
        .await
        .into_response();
    let text = drain(response, 1).await;

    assert!(
        text.contains(&req_b.id) && text.contains("LIVE-BETA-RING"),
        "active chamber B ring must be emitted: {text}"
    );
    assert!(
        !text.contains(&req_a.id) && !text.contains("PRE-RESET-ALPHA-RING"),
        "queued initial SSE ring for chamber A must be suppressed once reset begins: {text}"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn round85_p2_12_p2_13_live_sse_revalidates_reset_and_archive() {
    let state_home = tempfile::tempdir().unwrap();
    let _state = crate::test_support::EnvVarGuard::set_path("XDG_STATE_HOME", state_home.path());
    let ws = tempfile::tempdir().unwrap();

    let ch_reset = ws.path().join("live-reset");
    let ch_arch = ws.path().join("live-archive");
    let ch_ok = ws.path().join("live-active");
    for ch in [&ch_reset, &ch_arch, &ch_ok] {
        std::fs::create_dir_all(ch.join(".cryo")).unwrap();
        std::fs::write(ch.join("cryo.toml"), "agent = \"/bin/sh\"\n").unwrap();
        crate::registry::remember_chamber(ch).unwrap();
    }
    let canon_reset = ch_reset.canonicalize().unwrap();
    let canon_arch = ch_arch.canonicalize().unwrap();
    let canon_ok = ch_ok.canonicalize().unwrap();

    let app = Arc::new(AppState::with_discovery_options(
        ws.path().to_path_buf(),
        crate::hub::discovery::DiscoveryOptions::all_chambers(),
    ));
    app.refresh();

    // Open owner SSE stream BEFORE any rings exist so initial snapshot is empty
    // and all subsequent `CallRing` broadcasts enter the live broadcast stream.
    let response = get_events(State(app.clone()), None, None, None)
        .await
        .into_response();

    let now = chrono::Local::now().naive_local();
    let future_ms = chrono::Utc::now().timestamp_millis() + 60_000;
    let req_reset = crate::call_request::create_call_request(
        &canon_reset,
        "STALE-LIVE-RESET-RING",
        "Must be suppressed after completed reset",
        &[],
        crate::call_request::CallUrgency::Urgent,
        now,
        &crate::hub::voice::config::OutboundCallConfig::default(),
    )
    .unwrap();
    let req_arch = crate::call_request::create_call_request(
        &canon_arch,
        "STALE-LIVE-ARCHIVE-RING",
        "Must be suppressed after archive",
        &[],
        crate::call_request::CallUrgency::Urgent,
        now,
        &crate::hub::voice::config::OutboundCallConfig::default(),
    )
    .unwrap();
    let req_ok = crate::call_request::create_call_request(
        &canon_ok,
        "VALID-LIVE-ACTIVE-RING",
        "Must still be emitted",
        &[],
        crate::call_request::CallUrgency::Urgent,
        now,
        &crate::hub::voice::config::OutboundCallConfig::default(),
    )
    .unwrap();

    for (canon, name, req) in [
        (&canon_reset, "live-reset", &req_reset),
        (&canon_arch, "live-archive", &req_arch),
        (&canon_ok, "live-active", &req_ok),
    ] {
        let _ = app.tx.send(SseEvent::CallRing {
            chamber_id: crate::hub::discovery::encode_id(canon),
            chamber_name: name.into(),
            request_id: req.id.clone(),
            subject: req.subject.clone(),
            brief: req.brief.clone(),
            files: vec![],
            urgency: "urgent".into(),
            created_at: req.created_at.clone(),
            expires_at: req.expires_at.clone(),
            expires_at_ms: future_ms,
        });
    }

    // BEFORE polling the response stream:
    // (a) complete a full chamber reset on `live-reset`, and
    // (b) archive `live-archive` and refresh the index!
    crate::lifecycle::reset_chamber(&canon_reset).unwrap();
    crate::hub::lifecycle::archive_chamber(&canon_arch).unwrap();
    app.refresh();

    // Drain until the valid active ring arrives (1 emitted event).
    let text = drain(response, 1).await;
    assert!(
        text.contains(&req_ok.id) && text.contains("VALID-LIVE-ACTIVE-RING"),
        "active chamber's live CallRing must be emitted: {text}"
    );
    assert!(
        !text.contains(&req_reset.id) && !text.contains("STALE-LIVE-RESET-RING"),
        "R85-P2-12: queued live CallRing for reset chamber must be suppressed: {text}"
    );
    assert!(
        !text.contains(&req_arch.id) && !text.contains("STALE-LIVE-ARCHIVE-RING"),
        "R85-P2-13: queued live CallRing for archived chamber must be suppressed: {text}"
    );
}
