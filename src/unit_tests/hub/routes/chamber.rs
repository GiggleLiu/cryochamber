use super::*;

/// Status + JSON body of a handler `Response`, for handlers that answer with
/// `(StatusCode, Json)` rather than `Result<Json, StatusCode>`.
async fn json_of(resp: axum::response::Response) -> (StatusCode, Value) {
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let v = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap()
    };
    (status, v)
}

#[test]
fn status_json_for_missing_state_has_zero_session() {
    let dir = tempfile::tempdir().unwrap();
    let v = status_json(dir.path());
    assert_eq!(v["running"], false);
    assert_eq!(v["session"], 0);
}

#[tokio::test]
async fn post_start_refuses_archived_chamber_without_launching() {
    let workspace = tempfile::tempdir().unwrap();
    let chamber = workspace.path().join("alpha");
    std::fs::create_dir_all(&chamber).unwrap();
    let cfg = crate::config::CryoConfig::default();
    crate::config::save_config(&chamber.join("cryo.toml"), &cfg).unwrap();

    let app = Arc::new(AppState::local_only(workspace.path().to_path_buf()));
    app.refresh();
    let id = {
        let mut idx = app.chambers.write().unwrap();
        let (id, entry) = idx.iter_mut().next().unwrap();
        entry.archived = true;
        id.clone()
    };

    let Json(v) = post_start(State(app), AxumPath(id)).await.unwrap();

    assert_eq!(v["ok"], false);
    assert!(v["message"].as_str().unwrap_or("").contains("Unarchive"));
}

#[tokio::test]
async fn post_archive_sets_registry_flag_for_stopped_chamber() {
    let state_home = tempfile::tempdir().unwrap();
    let _guard = crate::test_support::EnvVarGuard::set_path("XDG_STATE_HOME", state_home.path());
    let workspace = tempfile::tempdir().unwrap();
    let chamber = workspace.path().join("alpha");
    std::fs::create_dir_all(&chamber).unwrap();
    let cfg = crate::config::CryoConfig::default();
    crate::config::save_config(&chamber.join("cryo.toml"), &cfg).unwrap();

    let app = Arc::new(AppState::local_only(workspace.path().to_path_buf()));
    app.refresh();
    let id = app.chambers.read().unwrap().keys().next().unwrap().clone();

    let Json(v) = post_archive(State(app), AxumPath(id)).await.unwrap();

    assert_eq!(v["ok"], true);
    assert!(crate::registry::is_archived(&chamber));
}

#[tokio::test]
async fn post_unarchive_clears_registry_flag() {
    let state_home = tempfile::tempdir().unwrap();
    let _guard = crate::test_support::EnvVarGuard::set_path("XDG_STATE_HOME", state_home.path());
    let workspace = tempfile::tempdir().unwrap();
    let chamber = workspace.path().join("alpha");
    std::fs::create_dir_all(&chamber).unwrap();
    let cfg = crate::config::CryoConfig::default();
    crate::config::save_config(&chamber.join("cryo.toml"), &cfg).unwrap();
    crate::registry::set_archived(&chamber, true).unwrap();

    let app = Arc::new(AppState::local_only(workspace.path().to_path_buf()));
    app.refresh();
    let id = app.chambers.read().unwrap().keys().next().unwrap().clone();

    let Json(v) = post_unarchive(State(app), AxumPath(id)).await.unwrap();

    assert_eq!(v["ok"], true);
    assert!(!crate::registry::is_archived(&chamber));
}

#[test]
fn status_json_includes_notes_content() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("NOTES.md"), "# hello\n- one\n- two\n").unwrap();
    let v = status_json(dir.path());
    assert_eq!(v["notes_content"], "# hello\n- one\n- two\n");
}

#[test]
fn status_json_includes_agent_running_when_session_is_active() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("timer.json"),
        format!(
            r#"{{
                "session_number": 3,
                "pid": {},
                "session_active": true
            }}"#,
            std::process::id()
        ),
    )
    .unwrap();

    let v = status_json(dir.path());
    assert_eq!(v["running"], true);
    assert_eq!(v["agent_running"], true);
}

#[test]
fn status_json_log_tail_spans_last_five_sessions() {
    // The log panel should default to the last 5 sessions, not just the
    // current one, so the operator can scan recent wake/retry history.
    let dir = tempfile::tempdir().unwrap();
    let mut content = String::new();
    for i in 1..=7 {
        content.push_str(&format!(
            "--- CRYO SESSION {i} | 2026-03-01T{:02}:00:00Z ---\n\
             [xx:xx:xx] marker s{i}\n\
             --- CRYO END ---\n",
            9 + i
        ));
    }
    std::fs::write(crate::log::log_path(dir.path()), content).unwrap();
    let v = status_json(dir.path());
    let tail = v["log_tail"].as_str().unwrap_or("");
    for i in 3..=7 {
        assert!(
            tail.contains(&format!("marker s{i}")),
            "session {i} should be visible in log_tail"
        );
    }
    for i in 1..=2 {
        assert!(
            !tail.contains(&format!("marker s{i}")),
            "session {i} should be outside the last-5 window"
        );
    }
}

#[test]
fn status_json_includes_daily_digests() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        crate::log::log_path(dir.path()),
        "--- CRYO SESSION 1 | 2026-03-01T09:00:00Z ---\n\
         [09:00:01] hibernate: wake=2026-03-01T14:00, exit=0\n\
         --- CRYO END ---\n\
         --- CRYO SESSION 2 | 2026-03-02T09:00:00Z ---\n\
         [09:00:01] agent exited without hibernate\n\
         --- CRYO END ---\n",
    )
    .unwrap();

    let v = status_json(dir.path());

    assert_eq!(v["daily_digests"][0]["date"], "2026-03-02");
    assert_eq!(v["daily_digests"][0]["total_sessions"], 1);
    assert_eq!(v["daily_digests"][0]["failed_sessions"], 1);
    assert_eq!(v["daily_digests"][0]["latest_session"], 2);
    assert_eq!(v["daily_digests"][1]["date"], "2026-03-01");
}

#[test]
fn status_json_includes_latest_session_summary() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        crate::log::log_path(dir.path()),
        "--- CRYO SESSION 1 | 2026-03-01T12:00:00Z ---\n\
         [12:05:00] hibernate: wake=2026-03-01T14:00, exit=0, summary=\"Checked disk usage and scheduled the next warning check\"\n\
         --- CRYO END ---\n",
    )
    .unwrap();
    let v = status_json(dir.path());
    assert_eq!(
        v["session_summary"],
        "Checked disk usage and scheduled the next warning check"
    );
}

#[test]
fn status_json_exposes_raw_next_wake_for_browser_formatting() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("todo.json"),
        r#"[{"id":1,"text":"check disk","done":false,"claimed":false,"at":"2099-05-01T10:00","created":"unknown"}]"#,
    )
    .unwrap();
    let v = status_json(dir.path());
    assert_eq!(v["next_wake"], "2099-05-01T10:00");
    assert!(
        !v["next_wake"].as_str().unwrap_or("").contains('('),
        "status API should not pre-format relative wake text"
    );
}

#[test]
fn status_json_notes_content_empty_when_file_missing() {
    let dir = tempfile::tempdir().unwrap();
    let v = status_json(dir.path());
    assert_eq!(v["notes_content"], "");
}

#[test]
fn status_json_includes_plan_and_masked_config() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("plan.md"), "# Plan\n- step one\n").unwrap();
    std::fs::write(
        dir.path().join("cryo.toml"),
        "agent = \"opencode\"\nmax_session_duration = 600\n",
    )
    .unwrap();
    let v = status_json(dir.path());
    assert_eq!(v["plan_content"], "# Plan\n- step one\n");
    // Raw cryo.toml is never shipped to the browser (it can hold an API key).
    // Only a present/absent bool and the masked rows are exposed.
    assert!(
        v.get("config_content").is_none(),
        "raw config must not be in the status payload"
    );
    assert_eq!(v["has_config"], true);
    assert!(v["settings_rows"].is_array());
    let plan_html = v["plan_html"].as_str().expect("plan_html");
    assert!(plan_html.contains("<h1>Plan</h1>"), "got {plan_html}");
    assert!(plan_html.contains("<li>step one</li>"), "got {plan_html}");
}

#[test]
fn status_json_never_leaks_provider_api_key() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("cryo.toml"),
        "agent = \"opencode\"\n\n[provider]\nname = \"openai\"\n\n\
         [provider.env]\nOPENAI_API_KEY = \"sk-secret-should-not-leak\"\n",
    )
    .unwrap();
    let v = status_json(dir.path());
    let serialized = v.to_string();
    assert!(
        !serialized.contains("sk-secret-should-not-leak"),
        "status payload leaked the API key: {serialized}"
    );
    assert!(v.get("config_content").is_none());
    assert_eq!(v["has_config"], true);
    // The env *key name* is still surfaced (masked), just never its value.
    let rows = v["settings_rows"].as_array().expect("settings_rows");
    let joined = rows.iter().map(|r| r.to_string()).collect::<String>();
    assert!(
        joined.contains("OPENAI_API_KEY"),
        "env key name should show: {joined}"
    );
    assert!(!joined.contains("sk-secret-should-not-leak"));
}

#[test]
fn status_json_plan_and_config_empty_when_files_missing() {
    let dir = tempfile::tempdir().unwrap();
    let v = status_json(dir.path());
    assert_eq!(v["plan_content"], "");
    assert_eq!(v["plan_html"], "");
    assert_eq!(v["notes_content"], "");
    assert_eq!(v["notes_html"], "");
    assert_eq!(v["has_config"], false);
    assert!(v.get("config_content").is_none());
}

#[test]
fn status_json_renders_notes_markdown() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("NOTES.md"), "## Notes\n\n- alpha\n- beta\n").unwrap();
    let v = status_json(dir.path());
    assert_eq!(v["notes_content"], "## Notes\n\n- alpha\n- beta\n");
    let html = v["notes_html"].as_str().expect("notes_html");
    assert!(html.contains("<h2>Notes</h2>"), "got {html}");
    assert!(html.contains("<li>alpha</li>"), "got {html}");
}

#[test]
fn todos_json_is_empty_array_when_missing() {
    let dir = tempfile::tempdir().unwrap();
    let v = todos_json(dir.path());
    assert_eq!(v, serde_json::json!([]));
}

#[test]
fn todos_json_returns_items_in_file_order() {
    let dir = tempfile::tempdir().unwrap();
    let todos = crate::todo::TodoFile::new(dir.path().join("todo.json"));
    todos
        .add("first".into(), "2026-05-01T10:00".into())
        .unwrap();
    let id2 = todos
        .add("second".into(), "2026-04-01T10:00".into())
        .unwrap();
    todos.done(id2).unwrap();

    let v = todos_json(dir.path());
    let arr = v.as_array().unwrap();
    assert_eq!(arr.len(), 2);
    assert_eq!(arr[0]["text"], "first");
    assert_eq!(arr[0]["done"], false);
    assert_eq!(arr[0]["at"], "2026-05-01T10:00");
    assert_eq!(arr[1]["text"], "second");
    assert_eq!(arr[1]["done"], true);
}

#[test]
fn messages_json_sorted_by_timestamp() {
    let dir = tempfile::tempdir().unwrap();
    crate::message::ensure_dirs(dir.path()).unwrap();
    let early = crate::message::Message {
        from: "a".into(),
        subject: "".into(),
        body: "first".into(),
        timestamp: chrono::NaiveDate::from_ymd_opt(2026, 1, 1)
            .unwrap()
            .and_hms_opt(0, 0, 0)
            .unwrap(),
        metadata: Default::default(),
        is_question: false,
    };
    let late = crate::message::Message {
        from: "b".into(),
        subject: "".into(),
        body: "second".into(),
        timestamp: chrono::NaiveDate::from_ymd_opt(2026, 1, 2)
            .unwrap()
            .and_hms_opt(0, 0, 0)
            .unwrap(),
        metadata: Default::default(),
        is_question: false,
    };
    crate::message::write_message(dir.path(), "inbox", &late).unwrap();
    crate::message::write_message(dir.path(), "outbox", &early).unwrap();
    let arr = messages_json(dir.path());
    let arr = arr.as_array().unwrap();
    assert_eq!(arr[0]["body"], "first");
    assert_eq!(arr[1]["body"], "second");
}

#[test]
fn messages_json_tags_each_message_with_the_session_that_owns_it() {
    // Each message JSON needs a `session` field so the hub UI can emit a
    // session divider when the number changes. Sessions are parsed out
    // of `cryo.log` headers; a message's session is the latest header
    // whose timestamp does not exceed the message's own timestamp.
    let dir = tempfile::tempdir().unwrap();
    crate::message::ensure_dirs(dir.path()).unwrap();
    let log = dir.path().join("cryo.log");
    std::fs::write(
        &log,
        "--- CRYO SESSION 1 | 2026-04-20T10:00:00Z ---\n\
         hibernate: nap\n\
         --- CRYO END ---\n\
         --- CRYO SESSION 2 | 2026-04-20T12:00:00Z ---\n\
         hibernate: nap\n\
         --- CRYO END ---\n",
    )
    .unwrap();
    // Before any session.
    let pre = crate::message::Message {
        from: "op".into(),
        subject: "".into(),
        body: "pre".into(),
        timestamp: chrono::NaiveDate::from_ymd_opt(2026, 4, 20)
            .unwrap()
            .and_hms_opt(9, 0, 0)
            .unwrap(),
        metadata: Default::default(),
        is_question: false,
    };
    // Inside session 1.
    let s1 = crate::message::Message {
        from: "op".into(),
        subject: "".into(),
        body: "s1".into(),
        timestamp: chrono::NaiveDate::from_ymd_opt(2026, 4, 20)
            .unwrap()
            .and_hms_opt(10, 30, 0)
            .unwrap(),
        metadata: Default::default(),
        is_question: false,
    };
    // Inside session 2.
    let s2 = crate::message::Message {
        from: "op".into(),
        subject: "".into(),
        body: "s2".into(),
        timestamp: chrono::NaiveDate::from_ymd_opt(2026, 4, 20)
            .unwrap()
            .and_hms_opt(13, 0, 0)
            .unwrap(),
        metadata: Default::default(),
        is_question: false,
    };
    crate::message::write_message(dir.path(), "inbox", &pre).unwrap();
    crate::message::write_message(dir.path(), "inbox", &s1).unwrap();
    crate::message::write_message(dir.path(), "inbox", &s2).unwrap();

    let arr = messages_json(dir.path());
    let arr = arr.as_array().unwrap();
    assert_eq!(arr.len(), 3);
    let find = |body: &str| arr.iter().find(|m| m["body"] == body).unwrap();
    assert!(find("pre")["session"].is_null(), "pre-session → null");
    assert_eq!(find("s1")["session"], 1);
    assert_eq!(find("s2")["session"], 2);
}

#[test]
fn messages_json_includes_outbox_archive() {
    let dir = tempfile::tempdir().unwrap();
    crate::message::ensure_dirs(dir.path()).unwrap();
    let msg = crate::message::Message {
        from: "agent".into(),
        subject: "".into(),
        body: "archived outbox body".into(),
        timestamp: chrono::NaiveDate::from_ymd_opt(2026, 1, 1)
            .unwrap()
            .and_hms_opt(9, 0, 0)
            .unwrap(),
        metadata: Default::default(),
        is_question: false,
    };
    let path = crate::message::write_message(dir.path(), "outbox", &msg).unwrap();
    // Simulate sync daemon archiving the delivered outbox message.
    let archive = dir.path().join("messages").join("outbox").join("archive");
    std::fs::create_dir_all(&archive).unwrap();
    std::fs::rename(&path, archive.join(path.file_name().unwrap())).unwrap();

    let arr = messages_json(dir.path());
    let arr = arr.as_array().unwrap();
    assert_eq!(arr.len(), 1);
    assert_eq!(arr[0]["body"], "archived outbox body");
    assert_eq!(arr[0]["direction"], "outbox");
    // The id names the top-level mailbox only: archiving must not renumber a
    // message the client has already seen over SSE.
    let id = arr[0]["id"].as_str().unwrap();
    assert!(id.starts_with("outbox/"), "id was {id}");
    assert!(!id.contains("/archive/"), "id was {id}");
}

#[test]
fn messages_json_includes_unique_stable_ids_for_duplicate_messages() {
    let dir = tempfile::tempdir().unwrap();
    crate::message::ensure_dirs(dir.path()).unwrap();
    let timestamp = chrono::NaiveDate::from_ymd_opt(2026, 1, 1)
        .unwrap()
        .and_hms_opt(12, 0, 0)
        .unwrap();
    let msg = crate::message::Message {
        from: "human".into(),
        subject: "".into(),
        body: "same body".into(),
        timestamp,
        metadata: Default::default(),
        is_question: false,
    };
    crate::message::write_message(dir.path(), "inbox", &msg).unwrap();
    crate::message::write_message(dir.path(), "inbox", &msg).unwrap();

    let arr = messages_json(dir.path());
    let arr = arr.as_array().unwrap();
    assert_eq!(arr.len(), 2);
    let first = arr[0]["id"].as_str().expect("message id");
    let second = arr[1]["id"].as_str().expect("message id");
    assert!(!first.is_empty());
    assert!(!second.is_empty());
    assert_ne!(
        first, second,
        "duplicate timestamp/body messages need distinct ids"
    );
}

/// Workspace with one discoverable chamber. Returns `(tempdir, app, id, dir)`.
fn chamber_app(name: &str) -> (tempfile::TempDir, Arc<AppState>, String, std::path::PathBuf) {
    let workspace = tempfile::tempdir().unwrap();
    let chamber = workspace.path().join(name);
    std::fs::create_dir_all(&chamber).unwrap();
    let cfg = crate::config::CryoConfig::default();
    crate::config::save_config(&chamber.join("cryo.toml"), &cfg).unwrap();

    let app = Arc::new(AppState::local_only(workspace.path().to_path_buf()));
    app.refresh();
    let id = app.chambers.read().unwrap().keys().next().unwrap().clone();
    let dir = chamber.canonicalize().unwrap();
    (workspace, app, id, dir)
}

#[tokio::test]
async fn send_stamps_invite_name_ignoring_client_from() {
    // An invite may not impersonate anyone: whatever `from` the client sends
    // is discarded and the invite's own name is stamped on the message.
    let (_workspace, app, id, dir) = chamber_app("alpha");
    let role = crate::hub::tokens::Role::Invite {
        name: "Alice".into(),
        chambers: vec![id.clone()],
        access: crate::hub::tokens::InviteAccess::Collaborator,
    };
    let payload: SendRequest =
        serde_json::from_value(json!({"body": "hi", "from": "owner-imposter"})).unwrap();

    let (status, v) = json_of(
        post_send(
            State(app),
            AxumPath(id),
            Some(axum::Extension(role)),
            None,
            Json(payload),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(v["ok"], true);

    let inbox = crate::message::read_inbox(&dir).unwrap();
    assert_eq!(inbox.len(), 1);
    assert_eq!(inbox[0].1.from, "Alice");
    assert_eq!(inbox[0].1.body, "hi");
}

#[tokio::test]
async fn send_without_role_keeps_default_human() {
    // Local (open) mode and the owner keep today's behavior.
    let (_workspace, app, id, dir) = chamber_app("alpha");
    let payload: SendRequest = serde_json::from_value(json!({"body": "hi"})).unwrap();

    let (status, v) =
        json_of(post_send(State(app), AxumPath(id), None, None, Json(payload)).await).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(v["ok"], true);

    let inbox = crate::message::read_inbox(&dir).unwrap();
    assert_eq!(inbox.len(), 1);
    assert_eq!(inbox[0].1.from, "human");
}

#[tokio::test]
async fn send_broadcasts_the_mailbox_id_of_the_written_message() {
    // The pushed event and `GET /api/chambers/{id}/messages` must agree on the
    // id, otherwise the client renders the message twice until the next full
    // refetch.
    let (_workspace, app, id, dir) = chamber_app("alpha");
    let mut rx = app.tx.subscribe();
    let payload: SendRequest = serde_json::from_value(json!({"body": "hi"})).unwrap();

    let (status, v) =
        json_of(post_send(State(app.clone()), AxumPath(id), None, None, Json(payload)).await).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(v["ok"], true);

    let expected = messages_json(&dir)[0]["id"].as_str().unwrap().to_string();
    assert!(expected.starts_with("inbox/"), "got {expected}");
    match rx.recv().await.unwrap() {
        SseEvent::NewMessage { id, .. } => assert_eq!(id, expected),
        other => panic!("expected NewMessage, got {other:?}"),
    }
}

#[tokio::test]
async fn send_returns_the_mailbox_id_of_the_written_message() {
    // The console reconciles its optimistic bubble on this id, so it must be
    // the exact id the messages list (and the SSE frame) will use.
    let (_workspace, app, id, dir) = chamber_app("alpha");
    let payload: SendRequest = serde_json::from_value(json!({"body": "hi"})).unwrap();

    let (status, v) =
        json_of(post_send(State(app), AxumPath(id), None, None, Json(payload)).await).await;

    assert_eq!(status, StatusCode::OK);
    assert_eq!(v["ok"], true);
    let expected = messages_json(&dir)[0]["id"].as_str().unwrap().to_string();
    assert_eq!(v["id"].as_str().unwrap(), expected);
    assert!(
        v.get("message").is_none(),
        "the old `message` string is gone: {v}"
    );
}

#[tokio::test]
async fn send_to_unknown_chamber_is_404() {
    let (_workspace, app, _id, _dir) = chamber_app("alpha");
    let payload: SendRequest = serde_json::from_value(json!({"body": "hi"})).unwrap();

    let (status, _) = json_of(
        post_send(
            State(app),
            AxumPath("nope".into()),
            None,
            None,
            Json(payload),
        )
        .await,
    )
    .await;

    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn send_that_cannot_write_is_500_with_an_error_body() {
    // A chamber whose inbox directory is a *file* cannot accept a message;
    // the client must see a real error, not a 200 with ok:false.
    let (_workspace, app, id, dir) = chamber_app("alpha");
    std::fs::create_dir_all(dir.join("messages")).unwrap();
    std::fs::write(dir.join("messages/inbox"), b"not a directory").unwrap();
    let payload: SendRequest = serde_json::from_value(json!({"body": "hi"})).unwrap();

    let (status, v) =
        json_of(post_send(State(app), AxumPath(id), None, None, Json(payload)).await).await;

    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    assert!(
        v["error"].as_str().unwrap().starts_with("Failed: "),
        "got {v}"
    );
}

#[tokio::test]
async fn send_as_owner_stamps_the_configured_owner_name() {
    // In public mode the owner's identity is the server's to decide. Honoring
    // the client's `from` would let anyone holding the owner token sign a
    // message as an invite, or as a person who does not exist.
    let (_workspace, app, id, dir) = chamber_app("alpha");
    let payload: SendRequest =
        serde_json::from_value(json!({"body": "hi", "from": "Mallory"})).unwrap();

    let (status, v) = json_of(
        post_send(
            State(app),
            AxumPath(id),
            Some(axum::Extension(crate::hub::tokens::Role::Owner)),
            Some(axum::Extension(crate::hub::config::OwnerName(
                "ops-desk".into(),
            ))),
            Json(payload),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(v["ok"], true);

    let inbox = crate::message::read_inbox(&dir).unwrap();
    assert_eq!(
        inbox[0].1.from, "ops-desk",
        "the owner must send as the configured owner_name, not as the body's `from`"
    );
}

#[tokio::test]
async fn send_as_owner_falls_back_to_human_without_a_configured_name() {
    let (_workspace, app, id, dir) = chamber_app("alpha");
    let payload: SendRequest =
        serde_json::from_value(json!({"body": "hi", "from": "Mallory"})).unwrap();

    let (status, v) = json_of(
        post_send(
            State(app),
            AxumPath(id),
            Some(axum::Extension(crate::hub::tokens::Role::Owner)),
            None,
            Json(payload),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(v["ok"], true);

    let inbox = crate::message::read_inbox(&dir).unwrap();
    assert_eq!(inbox[0].1.from, "human");
}

#[tokio::test]
async fn send_in_open_mode_still_honors_client_supplied_from() {
    // Loopback mode layers no `Role` at all: the local user already has shell
    // access to the chamber, and `cryo send --from` has always been theirs to
    // set. Only the authenticated surface stamps identity.
    let (_workspace, app, id, dir) = chamber_app("alpha");
    let payload: SendRequest =
        serde_json::from_value(json!({"body": "hi", "from": "operator"})).unwrap();

    let (status, v) = json_of(
        post_send(
            State(app),
            AxumPath(id),
            None,
            Some(axum::Extension(crate::hub::config::OwnerName(
                "ops-desk".into(),
            ))),
            Json(payload),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(v["ok"], true);

    let inbox = crate::message::read_inbox(&dir).unwrap();
    assert_eq!(inbox[0].1.from, "operator");
}

#[test]
fn lifecycle_status_json_reports_success_message() {
    let value = lifecycle_status_json(Ok(()), "Started");

    assert_eq!(
        value,
        serde_json::json!({
            "ok": true,
            "message": "Started",
        })
    );
}

#[test]
fn lifecycle_status_json_reports_error_message() {
    let value = lifecycle_status_json(Err(anyhow::anyhow!("start failed")), "Started");

    assert_eq!(
        value,
        serde_json::json!({
            "ok": false,
            "message": "start failed",
        })
    );
}

#[tokio::test]
async fn open_mode_send_is_never_throttled() {
    // No role layer = loopback operator with shell access; the limiter is for
    // public mode's guests, not for the owner talking to their own machine.
    let (_workspace, app, id, _dir) = chamber_app("alpha");
    for i in 0..20 {
        let payload: SendRequest = serde_json::from_value(json!({"body": "hi"})).unwrap();
        let (status, _) = json_of(
            post_send(
                State(app.clone()),
                AxumPath(id.clone()),
                None,
                None,
                Json(payload),
            )
            .await,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "send {i}");
    }
}

// ---------------------------------------------------------------------------
// post_agent — the owner's per-chamber runner choice
// ---------------------------------------------------------------------------

/// A workspace holding one chamber with a saved `cryo.toml`, plus the app state
/// and the chamber id the routes address it by.
fn one_chamber(agent: &str) -> (tempfile::TempDir, Arc<AppState>, String) {
    chamber_with_config(crate::config::CryoConfig {
        agent: agent.to_string(),
        ..Default::default()
    })
}

fn chamber_with_config(
    cfg: crate::config::CryoConfig,
) -> (tempfile::TempDir, Arc<AppState>, String) {
    let workspace = tempfile::tempdir().unwrap();
    let chamber = workspace.path().join("alpha");
    std::fs::create_dir_all(&chamber).unwrap();
    crate::config::save_config(&chamber.join("cryo.toml"), &cfg).unwrap();

    let app = Arc::new(AppState::local_only(workspace.path().to_path_buf()));
    app.refresh();
    let id = app
        .chambers
        .read()
        .unwrap()
        .iter()
        .next()
        .unwrap()
        .0
        .clone();
    (workspace, app, id)
}

/// `timer.json` for a live daemon — this process's own PID passes `is_locked`
/// — optionally carrying a `cryo start --agent` override.
fn running_state(agent_override: Option<&str>) -> crate::state::CryoState {
    crate::state::CryoState {
        session_number: 1,
        pid: Some(std::process::id()),
        agent_override: agent_override.map(str::to_string),
        max_session_duration_override: None,
        instance_id: None,
        run_id: None,
        session_active: false,
        previous_session_crashed: false,
    }
}

async fn put_agent(app: Arc<AppState>, id: &str, agent: &str) -> (StatusCode, Value) {
    json_of(
        post_agent(
            State(app),
            AxumPath(id.to_string()),
            Json(AgentRequest {
                agent: agent.to_string(),
            }),
        )
        .await,
    )
    .await
}

fn saved_agent(workspace: &tempfile::TempDir) -> String {
    crate::config::load_config(&workspace.path().join("alpha/cryo.toml"))
        .unwrap()
        .unwrap()
        .agent
}

#[tokio::test]
async fn post_agent_writes_the_new_runner_into_the_chambers_own_config() {
    let (workspace, app, id) = one_chamber("/bin/sh -c true");

    let (status, body) = put_agent(app, &id, "  /usr/bin/true  ").await;

    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["agent"], "/usr/bin/true");
    // Nothing is running and no `cryo start --agent` was ever used, so the new
    // runner is simply the one that will wake next.
    assert_eq!(body["restart_required"], false);
    assert_eq!(body["override_active"], false);
    assert_eq!(saved_agent(&workspace), "/usr/bin/true");
}

#[tokio::test]
async fn post_agent_keeps_the_provider_section_the_chamber_already_had() {
    // The runner changes; the API key the chamber was created with does not.
    let workspace = tempfile::tempdir().unwrap();
    let chamber = workspace.path().join("alpha");
    std::fs::create_dir_all(&chamber).unwrap();
    let cfg = crate::config::CryoConfig {
        agent: "/bin/sh -c true".to_string(),
        provider: Some(crate::config::ProviderConfig {
            name: "anthropic".to_string(),
            env: std::collections::HashMap::from([(
                "ANTHROPIC_API_KEY".to_string(),
                "sk-test".to_string(),
            )]),
        }),
        ..Default::default()
    };
    crate::config::save_config(&chamber.join("cryo.toml"), &cfg).unwrap();
    let app = Arc::new(AppState::local_only(workspace.path().to_path_buf()));
    app.refresh();
    let id = app
        .chambers
        .read()
        .unwrap()
        .iter()
        .next()
        .unwrap()
        .0
        .clone();

    let (status, _) = json_of(
        post_agent(
            State(app),
            AxumPath(id),
            Json(AgentRequest {
                agent: "/usr/bin/true".to_string(),
            }),
        )
        .await,
    )
    .await;

    assert_eq!(status, StatusCode::OK);
    let saved = crate::config::load_config(&chamber.join("cryo.toml"))
        .unwrap()
        .unwrap();
    assert_eq!(saved.agent, "/usr/bin/true");
    let provider = saved.provider.expect("provider survives a runner change");
    assert_eq!(provider.name, "anthropic");
    assert_eq!(provider.env.get("ANTHROPIC_API_KEY").unwrap(), "sk-test");
}

#[tokio::test]
async fn post_agent_rejects_a_command_the_daemon_could_not_launch() {
    // Empty, unparseable, and unavailable commands are distinct refusals.
    for (bad, expected) in [
        ("", "agent command is empty"),
        ("   ", "agent command is empty"),
        ("'unterminated", "missing closing quote"),
        ("definitely-not-an-installed-cryo-agent", "not found"),
    ] {
        let (workspace, app, id) = one_chamber("/bin/sh -c true");

        let (status, body) = put_agent(app, &id, bad).await;

        assert_eq!(status, StatusCode::BAD_REQUEST, "agent {bad:?}");
        let error = body["error"].as_str().unwrap_or_default();
        assert!(
            error.contains(expected),
            "agent {bad:?}: expected {expected:?} in {error:?}"
        );
        assert_eq!(
            saved_agent(&workspace),
            "/bin/sh -c true",
            "agent {bad:?} must not stick"
        );
    }
}

#[tokio::test]
async fn post_agent_reports_a_running_chamber_and_a_cli_override() {
    // A chamber started with `cryo start --agent codex` ignores cryo.toml's
    // `agent` entirely, so writing the file is not enough and a restart alone
    // will not help. The response has to say both.
    let (workspace, app, id) = one_chamber("/bin/sh -c true");
    let chamber = workspace.path().join("alpha");
    let state = running_state(Some("codex"));
    crate::state::save_state(&crate::state::state_path(&chamber), &state).unwrap();

    let (status, body) = put_agent(app, &id, "/usr/bin/true").await;

    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["agent"], "/usr/bin/true");
    assert_eq!(body["restart_required"], true);
    assert_eq!(body["override_active"], true);
    // The file is still written: it is where the override lands back when the
    // chamber is next started without the flag.
    assert_eq!(saved_agent(&workspace), "/usr/bin/true");
}

#[tokio::test]
async fn post_agent_reports_the_same_state_when_nothing_changes() {
    // Re-picking the runner already in force is a no-op on disk, but the
    // caller still needs the true restart/override picture back.
    let (workspace, app, id) = one_chamber("/usr/bin/true");
    let chamber = workspace.path().join("alpha");
    let before = std::fs::read_to_string(chamber.join("cryo.toml")).unwrap();
    let state = running_state(None);
    crate::state::save_state(&crate::state::state_path(&chamber), &state).unwrap();

    let (status, body) = put_agent(app, &id, "/usr/bin/true").await;

    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["agent"], "/usr/bin/true");
    assert_eq!(body["restart_required"], true);
    assert_eq!(body["override_active"], false);
    assert_eq!(
        std::fs::read_to_string(chamber.join("cryo.toml")).unwrap(),
        before
    );
}

#[tokio::test]
async fn post_agent_404s_for_a_chamber_the_hub_does_not_know() {
    let workspace = tempfile::tempdir().unwrap();
    let app = Arc::new(AppState::local_only(workspace.path().to_path_buf()));
    app.refresh();

    let (status, _) = json_of(
        post_agent(
            State(app),
            AxumPath("no-such-chamber".to_string()),
            Json(AgentRequest {
                agent: "pi".to_string(),
            }),
        )
        .await,
    )
    .await;

    assert_eq!(status, StatusCode::NOT_FOUND);
}

// ---------------------------------------------------------------------------
// post_plan — the operator's brief, edited from the console
// ---------------------------------------------------------------------------

async fn put_plan(app: Arc<AppState>, id: &str, content: &str) -> (StatusCode, Value) {
    json_of(
        post_plan(
            State(app),
            AxumPath(id.to_string()),
            Json(PlanRequest {
                content: content.to_string(),
            }),
        )
        .await,
    )
    .await
}

#[tokio::test]
async fn post_plan_replaces_the_file_and_normalises_line_endings() {
    let (workspace, app, id) = one_chamber("pi");
    let plan = workspace.path().join("alpha/plan.md");
    std::fs::write(&plan, "# Old plan\n").unwrap();

    // CRLF from a browser textarea, and no trailing newline.
    let (status, body) = put_plan(app, &id, "# New plan\r\n\r\nDo the thing.").await;

    assert_eq!(status, StatusCode::OK);
    let written = std::fs::read_to_string(&plan).unwrap();
    assert_eq!(written, "# New plan\n\nDo the thing.\n");
    assert_eq!(body["bytes"], written.len());
}

#[tokio::test]
async fn post_plan_creates_the_file_when_the_chamber_has_none() {
    let (workspace, app, id) = one_chamber("pi");
    let plan = workspace.path().join("alpha/plan.md");
    assert!(!plan.exists());

    let (status, _) = put_plan(app, &id, "# Brief\n").await;

    assert_eq!(status, StatusCode::OK);
    assert_eq!(std::fs::read_to_string(&plan).unwrap(), "# Brief\n");
}

#[tokio::test]
async fn post_plan_accepts_an_empty_plan_without_inventing_a_newline() {
    // Clearing the plan is a legitimate edit, and an "empty" file that is
    // actually one byte of newline is not what the operator asked for.
    let (workspace, app, id) = one_chamber("pi");
    let plan = workspace.path().join("alpha/plan.md");
    std::fs::write(&plan, "# Old plan\n").unwrap();

    let (status, body) = put_plan(app, &id, "").await;

    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["bytes"], 0);
    assert_eq!(std::fs::read_to_string(&plan).unwrap(), "");
}

#[tokio::test]
async fn post_plan_refuses_a_plan_over_the_cap_without_touching_the_file() {
    let (workspace, app, id) = one_chamber("pi");
    let plan = workspace.path().join("alpha/plan.md");
    std::fs::write(&plan, "# Keep me\n").unwrap();

    let (status, body) = put_plan(app, &id, &"x".repeat(MAX_PLAN_BYTES + 1)).await;

    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
    assert!(
        body["error"].as_str().unwrap().contains("the limit is"),
        "the refusal should name the limit: {body}"
    );
    assert_eq!(std::fs::read_to_string(&plan).unwrap(), "# Keep me\n");
}

#[tokio::test]
async fn post_plan_404s_for_a_chamber_the_hub_does_not_know() {
    let workspace = tempfile::tempdir().unwrap();
    let app = Arc::new(AppState::local_only(workspace.path().to_path_buf()));
    app.refresh();

    let (status, _) = put_plan(app, "no-such-chamber", "# Brief\n").await;

    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn post_restart_refuses_archived_chamber() {
    let (_workspace, app, id) = one_chamber("pi");
    app.chambers.write().unwrap().get_mut(&id).unwrap().archived = true;

    let Json(body) = post_restart(State(app), AxumPath(id)).await.unwrap();
    assert_eq!(body["ok"], false);
    assert!(
        body["message"]
            .as_str()
            .unwrap_or_default()
            .contains("Unarchive"),
        "expected unarchive refusal, got: {body}"
    );
}

#[tokio::test]
async fn post_delete_removes_hub_managed_chamber_dir_and_refreshes_index() {
    let state_home = tempfile::tempdir().unwrap();
    let _state = crate::test_support::EnvVarGuard::set_path("XDG_STATE_HOME", state_home.path());
    let (workspace, app, id) = one_chamber("pi");
    let alpha = workspace.path().join("alpha");
    crate::registry::remember_chamber(&alpha).unwrap();
    assert!(alpha.exists());

    let Json(status_before) = get_status(State(app.clone()), AxumPath(id.clone()))
        .await
        .unwrap();
    assert_eq!(status_before["managed_by_hub"], true);

    let Json(body) = post_delete(State(app.clone()), AxumPath(id.clone()))
        .await
        .unwrap();
    assert_eq!(body["ok"], true);
    assert_eq!(body["deleted_files"], true);
    assert!(
        !alpha.exists(),
        "hub-managed chamber directory should be removed"
    );
    assert!(
        !app.chambers.read().unwrap().contains_key(&id),
        "deleted chamber must leave the hub index"
    );
    assert!(
        crate::registry::list().unwrap().is_empty(),
        "deleted chamber must leave the registry"
    );
}

#[tokio::test]
async fn post_delete_unregisters_external_chamber_without_deleting_files() {
    let state_home = tempfile::tempdir().unwrap();
    let _state = crate::test_support::EnvVarGuard::set_path("XDG_STATE_HOME", state_home.path());
    let workspace = tempfile::tempdir().unwrap();
    let external = tempfile::tempdir().unwrap();
    let ext_dir = external.path().join("my-repo");
    std::fs::create_dir_all(&ext_dir).unwrap();
    crate::config::save_config(
        &crate::config::config_path(&ext_dir),
        &crate::config::CryoConfig::default(),
    )
    .unwrap();
    std::fs::write(ext_dir.join("important.rs"), "fn main() {}\n").unwrap();
    crate::registry::remember_chamber(&ext_dir).unwrap();

    let app = Arc::new(AppState::with_discovery_options(
        workspace.path().to_path_buf(),
        crate::hub::discovery::DiscoveryOptions::all_chambers(),
    ));
    app.refresh();
    let id = crate::hub::discovery::encode_id(&ext_dir.canonicalize().unwrap());

    let Json(status_before) = get_status(State(app.clone()), AxumPath(id.clone()))
        .await
        .unwrap();
    assert_eq!(status_before["managed_by_hub"], false);

    let Json(body) = post_delete(State(app.clone()), AxumPath(id.clone()))
        .await
        .unwrap();
    assert_eq!(body["ok"], true);
    assert_eq!(body["deleted_files"], false);
    assert!(
        ext_dir.join("important.rs").exists(),
        "external chamber files must NEVER be deleted from disk"
    );
    assert!(
        !app.chambers.read().unwrap().contains_key(&id),
        "external chamber must be unregistered from the hub index"
    );
    assert!(crate::registry::list().unwrap().is_empty());
}
