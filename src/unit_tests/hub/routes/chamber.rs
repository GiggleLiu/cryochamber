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
    // Move the outbox message to the archive to exercise stable IDs.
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
            model: None,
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

#[cfg(unix)]
#[tokio::test]
async fn round78_p1_1_post_delete_and_reset_reject_directory_swap_during_watcher_quiescence() {
    let state_home = tempfile::tempdir().unwrap();
    let _state = crate::test_support::EnvVarGuard::set_path("XDG_STATE_HOME", state_home.path());

    // 1. `post_delete`: hold chamber A's watcher inside a `.reset.lock` wait,
    //    swap chamber B into A's pathname while `post_delete` awaits watcher
    //    quiescence, then release `.reset.lock`. Chamber B MUST survive untouched.
    {
        let (workspace, app, id) = one_chamber("pi");
        let chamber_a = workspace.path().join("alpha");
        let chamber_b = workspace.path().join("beta-replacement");
        let displaced_a = workspace.path().join("alpha-displaced");
        std::fs::create_dir_all(&chamber_b).unwrap();
        crate::config::save_config(
            &chamber_b.join("cryo.toml"),
            &crate::config::CryoConfig::default(),
        )
        .unwrap();
        std::fs::write(chamber_b.join("KEEP_ME.txt"), "precious chamber B").unwrap();

        let now = chrono::Local::now().naive_local();
        let _req = crate::call_request::create_call_request(
            &chamber_a,
            "Ring",
            "Body",
            &[],
            crate::call_request::CallUrgency::Normal,
            now,
            &crate::hub::voice::config::OutboundCallConfig::default(),
        )
        .unwrap();

        // Start a real watcher on chamber A and hold `.reset.lock` so the poll
        // thread blocks inside `list_ringing_now`.
        let reset_lock = crate::lifecycle::chamber_reset_lock(&chamber_a).unwrap();
        app.watchers
            .ensure_watching(id.clone(), &chamber_a, app.tx.clone());
        tokio::time::sleep(std::time::Duration::from_millis(650)).await;

        let app_del = app.clone();
        let id_del = id.clone();
        let del_task =
            tokio::spawn(
                async move { post_delete(State(app_del), AxumPath(id_del)).await.unwrap() },
            );

        // Give `post_delete` time to capture chamber A's `DeleteTargetPin` and
        // enter `suppress_and_quiesce(&path).await` waiting for the poll thread.
        tokio::time::sleep(std::time::Duration::from_millis(150)).await;
        assert!(
            !del_task.is_finished(),
            "post_delete should still be awaiting watcher quiescence while .reset.lock is held"
        );

        // Swap chamber A out and move replacement chamber B into A's pathname.
        std::fs::rename(&chamber_a, &displaced_a).unwrap();
        std::fs::rename(&chamber_b, &chamber_a).unwrap();
        drop(reset_lock);

        let Json(body) = tokio::time::timeout(std::time::Duration::from_secs(5), del_task)
            .await
            .expect("post_delete must finish promptly once lock releases")
            .unwrap();
        assert_eq!(
            body["ok"], false,
            "post_delete must reject directory swap during watcher quiescence: {body}"
        );
        assert!(
            chamber_a.join("cryo.toml").is_file(),
            "replacement chamber B's cryo.toml must NOT be removed"
        );
        assert_eq!(
            std::fs::read_to_string(chamber_a.join("KEEP_ME.txt")).unwrap(),
            "precious chamber B"
        );
    }

    // 2. `post_reset`: same swap-during-quiescence sequence must reject reset
    //    and leave replacement chamber B untouched (no history/ archive created).
    {
        let (workspace, app, id) = one_chamber("pi");
        let chamber_a = workspace.path().join("alpha");
        let chamber_b = workspace.path().join("beta-replacement");
        let displaced_a = workspace.path().join("alpha-displaced");
        std::fs::create_dir_all(&chamber_b).unwrap();
        crate::config::save_config(
            &chamber_b.join("cryo.toml"),
            &crate::config::CryoConfig::default(),
        )
        .unwrap();
        std::fs::write(chamber_b.join("cryo.log"), "keep B log\n").unwrap();

        let now = chrono::Local::now().naive_local();
        let _req = crate::call_request::create_call_request(
            &chamber_a,
            "Ring",
            "Body",
            &[],
            crate::call_request::CallUrgency::Normal,
            now,
            &crate::hub::voice::config::OutboundCallConfig::default(),
        )
        .unwrap();

        let reset_lock = crate::lifecycle::chamber_reset_lock(&chamber_a).unwrap();
        app.watchers
            .ensure_watching(id.clone(), &chamber_a, app.tx.clone());
        tokio::time::sleep(std::time::Duration::from_millis(650)).await;

        let app_rst = app.clone();
        let id_rst = id.clone();
        let rst_task =
            tokio::spawn(
                async move { post_reset(State(app_rst), AxumPath(id_rst)).await.unwrap() },
            );
        tokio::time::sleep(std::time::Duration::from_millis(150)).await;
        assert!(
            !rst_task.is_finished(),
            "post_reset should still be awaiting watcher quiescence while .reset.lock is held"
        );

        std::fs::rename(&chamber_a, &displaced_a).unwrap();
        std::fs::rename(&chamber_b, &chamber_a).unwrap();
        drop(reset_lock);

        let Json(body) = tokio::time::timeout(std::time::Duration::from_secs(5), rst_task)
            .await
            .expect("post_reset must finish promptly once lock releases")
            .unwrap();
        assert_eq!(
            body["ok"], false,
            "post_reset must reject directory swap during watcher quiescence: {body}"
        );
        assert_eq!(
            std::fs::read_to_string(chamber_a.join("cryo.log")).unwrap(),
            "keep B log\n"
        );
        assert!(
            !chamber_a.join("history").exists(),
            "replacement chamber B must not be archived by A's reset"
        );
    }
}

#[tokio::test]
async fn round78_p2_4_post_send_after_delete_returns_conflict_without_recreating() {
    let (workspace, app, id) = one_chamber("pi");
    let alpha = workspace.path().join("alpha");
    std::fs::remove_dir_all(&alpha).unwrap();

    let resp = post_send(
        State(app),
        AxumPath(id),
        None,
        None,
        Json(SendRequest {
            body: "hello deleted chamber".into(),
            from: Some("operator".into()),
            subject: Some("test".into()),
        }),
    )
    .await;
    let (status, _) = json_of(resp).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert!(
        !alpha.exists(),
        "post_send on a deleted chamber must never recreate its directory"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn round79_p1_1_queued_delete_and_reset_reject_swap_before_pin_capture() {
    let state_home = tempfile::tempdir().unwrap();
    let _state = crate::test_support::EnvVarGuard::set_path("XDG_STATE_HOME", state_home.path());

    // 1. `post_delete`: chamber A is indexed (`entry.dir_id = ino_A`), then A
    //    is replaced by chamber B BEFORE `post_delete` captures its pin (as
    //    happens when the blocking pool is occupied). Chamber B MUST survive!
    {
        let (workspace, app, id) = one_chamber("pi");
        let chamber_a = workspace.path().join("alpha");
        let chamber_b = workspace.path().join("beta-replacement");
        let displaced_a = workspace.path().join("alpha-displaced");
        std::fs::create_dir_all(&chamber_b).unwrap();
        crate::config::save_config(
            &chamber_b.join("cryo.toml"),
            &crate::config::CryoConfig::default(),
        )
        .unwrap();
        std::fs::write(chamber_b.join("PRECIOUS.txt"), "chamber B survives").unwrap();

        // Replace A with B BEFORE calling `post_delete` (simulating a swap
        // while `post_delete`'s initial `spawn_blocking` capture is queued).
        std::fs::rename(&chamber_a, &displaced_a).unwrap();
        std::fs::rename(&chamber_b, &chamber_a).unwrap();

        let Json(body) = post_delete(State(app), AxumPath(id)).await.unwrap();
        assert_eq!(
            body["ok"], false,
            "queued post_delete must reject directory replaced since discovery: {body}"
        );
        assert!(chamber_a.join("cryo.toml").is_file());
        assert_eq!(
            std::fs::read_to_string(chamber_a.join("PRECIOUS.txt")).unwrap(),
            "chamber B survives"
        );
    }

    // 2. `post_reset`: same swap before pin capture rejects reset and leaves
    //    replacement chamber B untouched.
    {
        let (workspace, app, id) = one_chamber("pi");
        let chamber_a = workspace.path().join("alpha");
        let chamber_b = workspace.path().join("beta-replacement");
        let displaced_a = workspace.path().join("alpha-displaced");
        std::fs::create_dir_all(&chamber_b).unwrap();
        crate::config::save_config(
            &chamber_b.join("cryo.toml"),
            &crate::config::CryoConfig::default(),
        )
        .unwrap();
        std::fs::write(chamber_b.join("cryo.log"), "keep B log\n").unwrap();

        std::fs::rename(&chamber_a, &displaced_a).unwrap();
        std::fs::rename(&chamber_b, &chamber_a).unwrap();

        let Json(body) = post_reset(State(app), AxumPath(id)).await.unwrap();
        assert_eq!(
            body["ok"], false,
            "queued post_reset must reject directory replaced since discovery: {body}"
        );
        assert_eq!(
            std::fs::read_to_string(chamber_a.join("cryo.log")).unwrap(),
            "keep B log\n"
        );
        assert!(!chamber_a.join("history").exists());
    }
}

#[tokio::test]
async fn round79_p2_16_plan_and_settings_reject_deleted_or_reset_chamber_without_recreating() {
    let (workspace, app, id) = one_chamber("pi");
    let alpha = workspace.path().join("alpha");

    // Rotate generation on disk without refreshing index: queued writes with
    // stale generation must fail with 409 Conflict instead of crossing reset.
    crate::lifecycle::archive_runtime(&alpha).unwrap();
    let (plan_status, _) = json_of(
        post_plan(
            State(app.clone()),
            AxumPath(id.clone()),
            Json(PlanRequest {
                content: "# stale gen plan".into(),
            }),
        )
        .await,
    )
    .await;
    assert_eq!(plan_status, StatusCode::CONFLICT);
    assert!(!alpha.join("plan.md").exists());

    // Delete chamber completely: `post_agent` and `post_project_dirs` must
    // return 409 Conflict and NEVER recreate `alpha/` or `cryo.toml`.
    std::fs::remove_dir_all(&alpha).unwrap();
    let extra = tempfile::tempdir().unwrap();
    let (proj_status, _) = json_of(
        post_project_dirs(
            State(app.clone()),
            AxumPath(id.clone()),
            Json(ProjectDirsRequest {
                project_dirs: vec![extra.path().display().to_string()],
            }),
        )
        .await,
    )
    .await;
    assert_eq!(proj_status, StatusCode::CONFLICT);
    assert!(
        !alpha.exists(),
        "post_project_dirs must not recreate deleted chamber"
    );

    let (agent_status, _) = json_of(
        post_agent(
            State(app),
            AxumPath(id),
            Json(AgentRequest {
                agent: "/bin/sh".into(),
            }),
        )
        .await,
    )
    .await;
    assert_eq!(agent_status, StatusCode::CONFLICT);
    assert!(
        !alpha.exists(),
        "post_agent must not recreate deleted chamber"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn round80_p1_1_and_p2_2_missing_discovery_pin_and_delete_recreate_replacement_rejected() {
    let state_home = tempfile::tempdir().unwrap();
    let _state = crate::test_support::EnvVarGuard::set_path("XDG_STATE_HOME", state_home.path());

    // 1. R80-P1-1: Missing discovery pin/generation MUST fail closed (409) for
    //    both content writes and destructive lifecycle actions without touching disk.
    {
        let (workspace, app, id) = one_chamber("pi");
        let alpha = workspace.path().join("alpha");
        std::fs::write(alpha.join("PRECIOUS.txt"), "must not be deleted").unwrap();
        {
            let mut idx = app.chambers.write().unwrap();
            let entry = idx.get_mut(&id).unwrap();
            entry.dir_pin = None;
            entry.generation = None;
        }

        assert_eq!(
            post_delete(State(app.clone()), AxumPath(id.clone()))
                .await
                .unwrap_err(),
            StatusCode::CONFLICT
        );
        assert_eq!(
            post_reset(State(app.clone()), AxumPath(id.clone()))
                .await
                .unwrap_err(),
            StatusCode::CONFLICT
        );
        assert_eq!(
            post_archive(State(app.clone()), AxumPath(id.clone()))
                .await
                .unwrap_err(),
            StatusCode::CONFLICT
        );
        let (send_status, _) = json_of(
            post_send(
                State(app.clone()),
                AxumPath(id.clone()),
                None,
                None,
                Json(SendRequest {
                    body: "blocked".into(),
                    from: Some("op".into()),
                    subject: None,
                }),
            )
            .await,
        )
        .await;
        assert_eq!(send_status, StatusCode::CONFLICT);
        assert!(alpha.join("PRECIOUS.txt").is_file());
    }

    // 2. R80-P1-1 & R80-P2-2: Actual deletion + brand-new recreation at the
    //    exact same pathname (where an unpinned `(dev, ino)` could suffer
    //    inode reuse) MUST be rejected by `post_delete`, `post_reset`, and
    //    `post_archive` because discovery retains chamber A's open `dir_fd`.
    {
        let (workspace, app, id) = one_chamber("pi");
        let alpha = workspace.path().join("alpha");
        std::fs::remove_dir_all(&alpha).unwrap();
        std::fs::create_dir_all(&alpha).unwrap();
        crate::config::save_config(
            &alpha.join("cryo.toml"),
            &crate::config::CryoConfig::default(),
        )
        .unwrap();
        std::fs::write(alpha.join("PRECIOUS.txt"), "chamber B recreated").unwrap();

        let Json(del_body) = post_delete(State(app.clone()), AxumPath(id.clone()))
            .await
            .unwrap();
        assert_eq!(
            del_body["ok"], false,
            "post_delete must reject recreated replacement chamber: {del_body}"
        );
        assert_eq!(
            std::fs::read_to_string(alpha.join("PRECIOUS.txt")).unwrap(),
            "chamber B recreated"
        );

        let Json(rst_body) = post_reset(State(app.clone()), AxumPath(id.clone()))
            .await
            .unwrap();
        assert_eq!(
            rst_body["ok"], false,
            "post_reset must reject recreated replacement chamber: {rst_body}"
        );
        assert!(!alpha.join("history").exists());

        let Json(arch_body) = post_archive(State(app), AxumPath(id)).await.unwrap();
        assert_eq!(
            arch_body["ok"], false,
            "post_archive must reject recreated replacement chamber: {arch_body}"
        );
    }
}

#[cfg(unix)]
#[tokio::test]
async fn round81_p1_1_isolated_config_and_timer_through_init_start_and_settings() {
    let ws = tempfile::tempdir().unwrap();
    let chamber = ws.path().join("alpha");
    std::fs::create_dir_all(&chamber).unwrap();
    let orig_cfg = "agent = \"/bin/sh -c custom-keep\"\n";
    std::fs::write(chamber.join("cryo.toml"), orig_cfg).unwrap();
    std::fs::write(chamber.join("plan.md"), "# Plan\n").unwrap();

    // 1. Isolate `cryo.toml` into `.cryo-cas-iso-cryo.toml/item` (canonical absent).
    let cfg_iso = chamber.join(crate::lifecycle::cas_isolation_dir_name("cryo.toml"));
    std::fs::create_dir_all(&cfg_iso).unwrap();
    std::fs::rename(chamber.join("cryo.toml"), cfg_iso.join("item")).unwrap();

    // `cryo init` (`scaffold_chamber`) MUST refuse to overwrite isolated config!
    let init_err = crate::protocol::scaffold_chamber(&chamber, "/bin/sh").unwrap_err();
    assert!(
        format!("{init_err:#}").contains("interrupted CAS"),
        "scaffold_chamber must fail closed over interrupted cryo.toml CAS: {init_err:#}"
    );
    assert!(!chamber.join("cryo.toml").exists());

    // `cryo start` (`prepare_start`) MUST auto-recover `cryo.toml` and preserve
    // the original operator configuration!
    let prepared =
        crate::lifecycle::prepare_start(&chamber, crate::lifecycle::StartOptions::default())
            .unwrap();
    assert_eq!(prepared.effective_agent, "/bin/sh -c custom-keep");
    assert_eq!(
        std::fs::read_to_string(chamber.join("cryo.toml")).unwrap(),
        orig_cfg
    );
    assert!(!cfg_iso.exists());

    // 2. Hub settings update (`post_project_dirs`) on a chamber whose `cryo.toml`
    //    was subsequently isolated MUST auto-recover `cryo.toml` under
    //    `.reset.lock -> .config.lock` and apply the update cleanly!
    let app = Arc::new(AppState::local_only(ws.path().to_path_buf()));
    app.refresh();
    let id = crate::hub::discovery::encode_id(&chamber.canonicalize().unwrap());
    let extra = tempfile::tempdir().unwrap();

    std::fs::create_dir_all(&cfg_iso).unwrap();
    std::fs::rename(chamber.join("cryo.toml"), cfg_iso.join("item")).unwrap();
    let (st, body) = json_of(
        post_project_dirs(
            State(app),
            AxumPath(id),
            Json(ProjectDirsRequest {
                project_dirs: vec![extra.path().display().to_string()],
            }),
        )
        .await,
    )
    .await;
    assert_eq!(
        st,
        StatusCode::OK,
        "post_project_dirs must auto-recover isolated cryo.toml: {body}"
    );
    assert!(!cfg_iso.exists());
    let saved_cfg = crate::config::load_config(&chamber.join("cryo.toml"))
        .unwrap()
        .unwrap();
    assert_eq!(saved_cfg.agent, "/bin/sh -c custom-keep");
    assert_eq!(saved_cfg.project_dirs, vec![extra.path().to_path_buf()]);

    // 3. Isolate `timer.json` into `.cryo-cas-iso-timer.json/item`: `prepare_start`
    //    MUST auto-recover `timer.json` under `.daemon.lock` and succeed!
    let timer_state = crate::state::CryoState {
        session_number: 2,
        pid: None,
        agent_override: None,
        max_session_duration_override: None,
        instance_id: None,
        run_id: None,
        session_active: false,
        previous_session_crashed: false,
    };
    let timer_iso = chamber.join(crate::lifecycle::cas_isolation_dir_name("timer.json"));
    std::fs::create_dir_all(&timer_iso).unwrap();
    std::fs::write(
        timer_iso.join("item"),
        serde_json::to_vec_pretty(&timer_state).unwrap(),
    )
    .unwrap();
    let _prepared2 =
        crate::lifecycle::prepare_start(&chamber, crate::lifecycle::StartOptions::default())
            .unwrap();
    assert!(chamber.join("timer.json").is_file());
    assert!(!timer_iso.exists());
}

#[cfg(unix)]
#[tokio::test]
async fn round81_p2_1_captured_pin_and_gen_survive_replacement_across_decline_dismiss_archive_reset_delete(
) {
    let state_home = tempfile::tempdir().unwrap();
    let _state = crate::test_support::EnvVarGuard::set_path("XDG_STATE_HOME", state_home.path());
    let ws = tempfile::tempdir().unwrap();
    let ch_a = ws.path().join("alpha");
    let ch_b = ws.path().join("beta");
    let displaced = ws.path().join("alpha-displaced");
    std::fs::create_dir_all(&ch_a).unwrap();
    std::fs::create_dir_all(&ch_b).unwrap();
    crate::config::save_config(
        &ch_a.join("cryo.toml"),
        &crate::config::CryoConfig::default(),
    )
    .unwrap();
    crate::config::save_config(
        &ch_b.join("cryo.toml"),
        &crate::config::CryoConfig::default(),
    )
    .unwrap();

    // Seed identical call request ID in both A and B.
    let now = chrono::Local::now().naive_local();
    let req_a = crate::call_request::create_call_request(
        &ch_a,
        "Ring A",
        "Brief",
        &[],
        crate::call_request::CallUrgency::Normal,
        now,
        &crate::hub::voice::config::OutboundCallConfig::default(),
    )
    .unwrap();
    std::fs::create_dir_all(ch_b.join("calls/requests")).unwrap();
    std::fs::copy(
        crate::call_request::request_path(&ch_a, &req_a.id),
        crate::call_request::request_path(&ch_b, &req_a.id),
    )
    .unwrap();

    let pin_a = crate::lifecycle::ChamberDirPin::capture(&ch_a).unwrap();
    let gen_a = crate::lifecycle::chamber_generation_checked(&ch_a).unwrap();

    // Swap A -> B at A's pathname!
    std::fs::rename(&ch_a, &displaced).unwrap();
    std::fs::rename(&ch_b, &ch_a).unwrap();

    // 1. Pinned decline & dismiss reject B despite matching pathname + req_id.
    let (dec_outcome, _) = crate::call_request::decline_call_request_with_notify_checked_with_pin(
        &ch_a, &pin_a, &req_a.id, &gen_a,
    )
    .unwrap();
    assert_eq!(dec_outcome, crate::call_request::DeclineOutcome::NotRinging);
    assert_eq!(
        crate::call_request::load_request_from_path(&crate::call_request::request_path(
            &ch_a, &req_a.id
        ))
        .unwrap()
        .status,
        crate::call_request::CallRequestStatus::Ringing
    );
    assert!(!crate::call_request::dismiss_call_request_checked_with_pin(
        &ch_a, &pin_a, &req_a.id, &gen_a
    )
    .unwrap());

    // 2. `set_archived_with_pin` rejects replaced B under `.registry.lock`.
    assert!(crate::registry::set_archived_with_pin(&pin_a, true).is_err());
    assert!(!crate::registry::is_archived(&ch_a));

    // 3. Stale generation rejects `post_reset` and `post_delete`.
    let (ws2, app, id) = one_chamber("pi");
    let gamma = ws2.path().join("alpha");
    std::fs::write(gamma.join("PRECIOUS.txt"), "post-reset survivor").unwrap();
    crate::lifecycle::archive_runtime(&gamma).unwrap();

    let Json(rst_body) = post_reset(State(app.clone()), AxumPath(id.clone()))
        .await
        .unwrap();
    assert_eq!(
        rst_body["ok"], false,
        "stale-generation post_reset must fail: {rst_body}"
    );
    let Json(del_body) = post_delete(State(app), AxumPath(id)).await.unwrap();
    assert_eq!(
        del_body["ok"], false,
        "stale-generation post_delete must fail: {del_body}"
    );
    assert!(gamma.join("PRECIOUS.txt").is_file());
}

#[cfg(unix)]
#[test]
fn round82_p1_1_concurrent_init_serialized_with_config_cas_fallback() {
    let ws = tempfile::tempdir().unwrap();
    let chamber = ws.path().join("alpha");
    std::fs::create_dir_all(chamber.join(".cryo")).unwrap();
    let orig = "agent = \"/bin/operator-original\"\n";
    let updated = "agent = \"/bin/operator-updated\"\n";
    std::fs::write(chamber.join("cryo.toml"), orig).unwrap();

    // Simulate a live `ENOSYS` CAS settings writer holding `.cryo/.config.lock`
    // after isolating `cryo.toml` into `.cryo-cas-iso-cryo.toml/item` and
    // BEFORE publishing `updated`.
    let cfg_lock = crate::persistence::FileLock::lock_exclusive_in_existing_dir(
        &chamber,
        &chamber.join(".cryo").join(".config.lock"),
    )
    .unwrap();
    let iso_dir = chamber.join(crate::lifecycle::cas_isolation_dir_name("cryo.toml"));
    std::fs::create_dir_all(&iso_dir).unwrap();
    std::fs::rename(chamber.join("cryo.toml"), iso_dir.join("item")).unwrap();
    assert!(!chamber.join("cryo.toml").exists());

    // Concurrently run `cryo init` (`scaffold_chamber`) in another thread: it
    // MUST block on `.config.lock` instead of writing default template!
    let ch_bg = chamber.clone();
    let init_handle =
        std::thread::spawn(move || crate::protocol::scaffold_chamber(&ch_bg, "default-agent"));
    std::thread::sleep(std::time::Duration::from_millis(80));
    assert!(
        !chamber.join("cryo.toml").exists(),
        "concurrent cryo init must wait on .config.lock while settings writer holds isolated config"
    );

    // Settings writer finishes publication, removes isolation dir, and unlocks.
    std::fs::write(chamber.join("cryo.toml"), updated).unwrap();
    std::fs::remove_file(iso_dir.join("item")).unwrap();
    std::fs::remove_dir(&iso_dir).unwrap();
    drop(cfg_lock);

    let report = init_handle.join().unwrap().unwrap();
    assert!(
        !report.cryo_toml_created,
        "cryo init must observe the published operator config and not overwrite it"
    );
    assert_eq!(
        std::fs::read_to_string(chamber.join("cryo.toml")).unwrap(),
        updated
    );
}

#[cfg(unix)]
#[test]
fn round82_p2_2_cold_hub_discovery_recovers_isolated_config_without_prior_index() {
    let state_home = tempfile::tempdir().unwrap();
    let _state = crate::test_support::EnvVarGuard::set_path("XDG_STATE_HOME", state_home.path());
    let ws = tempfile::tempdir().unwrap();
    let ext = tempfile::tempdir().unwrap();

    // 1. Registry-backed cold Hub restart with only `.cryo-cas-iso-cryo.toml/item`.
    let reg_ch = ext.path().join("cold-reg");
    std::fs::create_dir_all(reg_ch.join(".cryo")).unwrap();
    crate::config::save_config(
        &reg_ch.join("cryo.toml"),
        &crate::config::CryoConfig::default(),
    )
    .unwrap();
    crate::registry::remember_chamber(&reg_ch).unwrap();
    let iso_reg = reg_ch.join(crate::lifecycle::cas_isolation_dir_name("cryo.toml"));
    std::fs::create_dir_all(&iso_reg).unwrap();
    std::fs::rename(reg_ch.join("cryo.toml"), iso_reg.join("item")).unwrap();

    // Fresh AppState (empty index — cold start!).
    let cold_app = AppState::with_discovery_options(
        ws.path().to_path_buf(),
        crate::hub::discovery::DiscoveryOptions::all_chambers(),
    );
    let had_err = cold_app.refresh_checked();
    assert!(
        !had_err,
        "cold Hub discovery must auto-recover uncontended crashed cryo.toml isolation"
    );
    assert!(reg_ch.join("cryo.toml").is_file());
    assert!(!iso_reg.exists());
    assert_eq!(cold_app.chambers.read().unwrap().len(), 1);

    // 2. Workspace-local cold start with crashed isolation also self-heals.
    let ws_ch = ws.path().join("cold-ws");
    std::fs::create_dir_all(ws_ch.join(".cryo")).unwrap();
    crate::config::save_config(
        &ws_ch.join("cryo.toml"),
        &crate::config::CryoConfig::default(),
    )
    .unwrap();
    let iso_ws = ws_ch.join(crate::lifecycle::cas_isolation_dir_name("cryo.toml"));
    std::fs::create_dir_all(&iso_ws).unwrap();
    std::fs::rename(ws_ch.join("cryo.toml"), iso_ws.join("item")).unwrap();

    let local_app = AppState::local_only(ws.path().to_path_buf());
    assert!(!local_app.refresh_checked());
    assert!(ws_ch.join("cryo.toml").is_file());
    assert_eq!(local_app.chambers.read().unwrap().len(), 1);

    // 3. When `.cryo/.config.lock` IS actively held (live settings write),
    //    cold discovery preserves uncertainty without clobbering or pruning.
    let _cfg_lock = crate::persistence::FileLock::lock_exclusive_in_existing_dir(
        &reg_ch,
        &reg_ch.join(".cryo").join(".config.lock"),
    )
    .unwrap();
    std::fs::create_dir_all(&iso_reg).unwrap();
    std::fs::rename(reg_ch.join("cryo.toml"), iso_reg.join("item")).unwrap();
    let contended_outcome = crate::hub::discovery::discover_with_options_detailed(
        ws.path(),
        crate::hub::discovery::DiscoveryOptions::all_chambers(),
    );
    assert!(contended_outcome.had_error);
    assert!(contended_outcome
        .uncertain_paths
        .contains(&reg_ch.canonicalize().unwrap()));
    assert!(iso_reg.join("item").is_file());
}

#[cfg(unix)]
#[tokio::test]
async fn round82_p2_4_archive_and_unarchive_reject_stale_generation_and_forgotten_external_chamber()
{
    let state_home = tempfile::tempdir().unwrap();
    let _state = crate::test_support::EnvVarGuard::set_path("XDG_STATE_HOME", state_home.path());
    let ws = tempfile::tempdir().unwrap();
    let ext = tempfile::tempdir().unwrap();
    let ch = ext.path().join("ext-archive");
    std::fs::create_dir_all(&ch).unwrap();
    crate::config::save_config(&ch.join("cryo.toml"), &crate::config::CryoConfig::default())
        .unwrap();
    crate::registry::remember_chamber(&ch).unwrap();

    let app = Arc::new(AppState::with_discovery_options(
        ws.path().to_path_buf(),
        crate::hub::discovery::DiscoveryOptions::all_chambers(),
    ));
    app.refresh();
    let canon = ch.canonicalize().unwrap();
    let id = crate::hub::discovery::encode_id(&canon);

    // 1. Reset chamber to G1 without refreshing index (index still holds G0):
    //    `post_archive` MUST fail and leave chamber unarchived!
    crate::lifecycle::archive_runtime(&canon).unwrap();
    let Json(stale_arch) = post_archive(State(app.clone()), AxumPath(id.clone()))
        .await
        .unwrap();
    assert_eq!(
        stale_arch["ok"], false,
        "stale-generation post_archive must fail: {stale_arch}"
    );
    assert!(!crate::registry::is_archived(&canon));

    // 2. Refresh to G1 (and capture a second AppState with G1 cached before
    //    forgetting so BOTH `post_archive` and `post_unarchive` exercise the
    //    delayed-worker-after-forget path!), then forget the external chamber
    //    from the registry (leaving files on disk): BOTH MUST fail and MUST NOT
    //    resurrect the forgotten registry entry!
    app.refresh();
    let app_unarch = Arc::new(AppState::with_discovery_options(
        ws.path().to_path_buf(),
        crate::hub::discovery::DiscoveryOptions::all_chambers(),
    ));
    app_unarch.refresh();
    crate::registry::forget_chamber(&canon).unwrap();
    let Json(forgotten_arch) = post_archive(State(app.clone()), AxumPath(id.clone()))
        .await
        .unwrap();
    assert_eq!(
        forgotten_arch["ok"], false,
        "post_archive must reject forgotten external chamber: {forgotten_arch}"
    );
    let Json(forgotten_unarch) = post_unarchive(State(app_unarch), AxumPath(id))
        .await
        .unwrap();
    assert_eq!(
        forgotten_unarch["ok"], false,
        "post_unarchive must reject forgotten external chamber: {forgotten_unarch}"
    );
    assert!(
        crate::registry::list().unwrap().is_empty(),
        "stale archive/unarchive must NEVER resurrect a forgotten external chamber"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn round83_p2_8_p2_9_p2_10_p2_11_p3_4_coordinated_config_delete_lifecycle_and_restart_timer()
{
    let state_home = tempfile::tempdir().unwrap();
    let _state = crate::test_support::EnvVarGuard::set_path("XDG_STATE_HOME", state_home.path());
    let ws = tempfile::tempdir().unwrap();
    let ch = ws.path().join("managed-alpha");
    std::fs::create_dir_all(ch.join(".cryo")).unwrap();
    std::fs::write(ch.join("cryo.toml"), "agent = \"/bin/custom-runner\"\n").unwrap();
    std::fs::write(ch.join("plan.md"), "# Plan\n").unwrap();
    crate::registry::remember_chamber(&ch).unwrap();
    let canon = ch.canonicalize().unwrap();

    // 1. R83-P2-8: Blocking `load_chamber_config_coordinated(&pin, true)` holds
    //    `.config.lock` across recovery + read so concurrent settings isolation
    //    NEVER causes daemon startup to silently fall back to default config!
    {
        let pin = crate::lifecycle::ChamberDirPin::capture(&canon).unwrap();
        let cfg_lock = crate::persistence::FileLock::lock_exclusive_in_existing_dir(
            &canon,
            &canon.join(".cryo").join(".config.lock"),
        )
        .unwrap();
        let iso = canon.join(crate::lifecycle::cas_isolation_dir_name("cryo.toml"));
        std::fs::create_dir_all(&iso).unwrap();
        std::fs::rename(canon.join("cryo.toml"), iso.join("item")).unwrap();

        let pin_bg = pin.clone();
        let reader = std::thread::spawn(move || {
            crate::lifecycle::load_chamber_config_coordinated(&pin_bg, true)
        });
        std::thread::sleep(std::time::Duration::from_millis(60));
        // Settings writer publishes updated runner and unlocks.
        std::fs::write(canon.join("cryo.toml"), "agent = \"/bin/updated-runner\"\n").unwrap();
        std::fs::remove_file(iso.join("item")).unwrap();
        std::fs::remove_dir(&iso).unwrap();
        drop(cfg_lock);

        let loaded = reader.join().unwrap().unwrap();
        match loaded {
            crate::lifecycle::CoordinatedConfigRead::Loaded(cfg) => {
                assert_eq!(cfg.agent, "/bin/updated-runner");
            }
            _ => panic!("blocking coordinated config load must wait and load updated config"),
        }
    }

    // 2. R83-P2-9 & R83-P2-10: While `.config.lock` is held and `cryo.toml` is
    //    isolated, non-blocking discovery classifies as `ContendedOrUncertain`
    //    (NOT `ConfigError`) AND managed deletion returns retryable conflict
    //    instead of downgrading to external removal!
    {
        let pin = crate::lifecycle::ChamberDirPin::capture(&canon).unwrap();
        let ws_pin = crate::lifecycle::ChamberDirPin::capture(ws.path()).unwrap();
        let cfg_lock = crate::persistence::FileLock::lock_exclusive_in_existing_dir(
            &canon,
            &canon.join(".cryo").join(".config.lock"),
        )
        .unwrap();
        let iso = canon.join(crate::lifecycle::cas_isolation_dir_name("cryo.toml"));
        std::fs::create_dir_all(&iso).unwrap();
        std::fs::rename(canon.join("cryo.toml"), iso.join("item")).unwrap();

        assert!(matches!(
            crate::lifecycle::load_chamber_config_coordinated(&pin, false).unwrap(),
            crate::lifecycle::CoordinatedConfigRead::ContendedOrUncertain
        ));
        let del_err = crate::hub::lifecycle::delete_target_from_captured(
            ws.path(),
            pin.clone(),
            Some(ws_pin),
            None,
        )
        .err()
        .expect("managed deletion must return retryable conflict during config isolation");
        assert!(
            format!("{del_err:#}").contains("config update"),
            "unexpected delete conflict error: {del_err:#}"
        );

        // Restore cleanly.
        std::fs::rename(iso.join("item"), canon.join("cryo.toml")).unwrap();
        std::fs::remove_dir(&iso).unwrap();
        drop(cfg_lock);
    }

    // 3. R83-P2-11: Stale generation G0 and forgotten external membership reject
    //    `post_start`, `post_stop`, and `post_restart` under `.lifecycle.lock`!
    {
        let ext = tempfile::tempdir().unwrap();
        let ext_ch = ext.path().join("ext-lifecycle");
        std::fs::create_dir_all(&ext_ch).unwrap();
        std::fs::write(ext_ch.join("cryo.toml"), "agent = \"/bin/sh\"\n").unwrap();
        std::fs::write(ext_ch.join("plan.md"), "# Plan\n").unwrap();
        crate::registry::remember_chamber(&ext_ch).unwrap();
        let ext_canon = ext_ch.canonicalize().unwrap();
        let id = crate::hub::discovery::encode_id(&ext_canon);

        // Stale generation G0 -> rotate to G1 -> start/stop/restart all fail!
        let app_stale = Arc::new(AppState::with_discovery_options(
            ws.path().to_path_buf(),
            crate::hub::discovery::DiscoveryOptions::all_chambers(),
        ));
        app_stale.refresh();
        crate::lifecycle::archive_runtime(&ext_canon).unwrap();

        let Json(stop_res) = post_stop(State(app_stale.clone()), AxumPath(id.clone()))
            .await
            .unwrap();
        assert_eq!(
            stop_res["ok"], false,
            "stale G0 post_stop must fail: {stop_res}"
        );

        let app_stale2 = Arc::new(AppState::with_discovery_options(
            ws.path().to_path_buf(),
            crate::hub::discovery::DiscoveryOptions::all_chambers(),
        ));
        app_stale2.refresh();
        crate::registry::forget_chamber(&ext_canon).unwrap();
        let Json(start_res) = post_start(State(app_stale2.clone()), AxumPath(id.clone()))
            .await
            .unwrap();
        assert_eq!(
            start_res["ok"], false,
            "post_start must reject forgotten external chamber: {start_res}"
        );
        // Verify forgotten external chamber was NEVER resurrected in registry!
        let remaining: Vec<_> = crate::registry::list()
            .unwrap()
            .into_iter()
            .filter(|e| std::path::Path::new(&e.dir) == ext_canon)
            .collect();
        assert!(remaining.is_empty());

        // Archived concurrently before restart acquires `.lifecycle.lock`:
        crate::registry::remember_chamber(&ext_canon).unwrap();
        let app_restart = Arc::new(AppState::with_discovery_options(
            ws.path().to_path_buf(),
            crate::hub::discovery::DiscoveryOptions::all_chambers(),
        ));
        app_restart.refresh();
        crate::registry::set_archived(&ext_canon, true).unwrap();
        let Json(restart_res) = post_restart(State(app_restart), AxumPath(id))
            .await
            .unwrap();
        assert_eq!(
            restart_res["ok"], false,
            "post_restart must reject concurrently archived chamber under lifecycle lock: {restart_res}"
        );
    }

    // 4. R83-P3-4: Stopped chamber with isolated `timer.json` recovers
    //    `.cryo-cas-iso-timer.json` BEFORE initial restart validation!
    {
        let timer_ch = ws.path().join("restart-isolated-timer");
        std::fs::create_dir_all(&timer_ch).unwrap();
        std::fs::write(timer_ch.join("cryo.toml"), "agent = \"/bin/sh\"\n").unwrap();
        std::fs::write(timer_ch.join("plan.md"), "# Plan\n").unwrap();
        let timer_iso = timer_ch.join(crate::lifecycle::cas_isolation_dir_name("timer.json"));
        std::fs::create_dir_all(&timer_iso).unwrap();
        std::fs::write(timer_iso.join("item"), r#"{"session_number":2,"pid":null}"#).unwrap();

        let pin = crate::lifecycle::ChamberDirPin::capture(&timer_ch).unwrap();
        // Call `restart_chamber_with_pin` with a nonexistent exe so it fails
        // AFTER initial timer recovery & validation (never failing before
        // recovering `.cryo-cas-iso-timer.json`)!
        let _ = crate::lifecycle::restart_chamber_with_pin(
            &pin,
            std::path::Path::new("/nonexistent/cryo"),
        );
        assert!(
            timer_ch.join("timer.json").is_file(),
            "restart must recover isolated timer.json before initial validation"
        );
        assert!(!timer_iso.exists());
    }
}

#[cfg(unix)]
#[tokio::test]
async fn round84_p2_9_p2_10_p2_11_p2_12_p3_1_config_first_writer_start_reset_and_staged_delete() {
    let state_home = tempfile::tempdir().unwrap();
    let _state = crate::test_support::EnvVarGuard::set_path("XDG_STATE_HOME", state_home.path());
    let ws = tempfile::tempdir().unwrap();

    // 1. R84-P2-9: Discovery observing no `.config.lock` yet MUST acquire
    //    non-blocking `.config.lock` before touching `.cryo-cas-iso-cryo.toml`
    //    when a first settings writer starts mid-discovery!
    {
        let ch = ws.path().join("first-writer-race");
        std::fs::create_dir_all(&ch).unwrap();
        std::fs::write(ch.join("cryo.toml"), "agent = \"/bin/sh\"\n").unwrap();
        let canon = ch.canonicalize().unwrap();
        let pin = crate::lifecycle::ChamberDirPin::capture(&canon).unwrap();
        assert!(!canon.join(".cryo/.config.lock").exists());

        let held_lock = std::sync::Arc::new(std::sync::Mutex::new(None));
        let held_for_hook = held_lock.clone();
        crate::lifecycle::TEST_AFTER_CONFIG_LOCK_CHECK_HOOK.with(|slot| {
            *slot.borrow_mut() = Some(Box::new(move |dir| {
                let lock = crate::persistence::FileLock::lock_exclusive_in_existing_dir(
                    dir,
                    &dir.join(".cryo/.config.lock"),
                )
                .unwrap();
                let iso = dir.join(crate::lifecycle::cas_isolation_dir_name("cryo.toml"));
                std::fs::create_dir_all(&iso).unwrap();
                std::fs::rename(dir.join("cryo.toml"), iso.join("item")).unwrap();
                *held_for_hook.lock().unwrap() = Some(lock);
            }));
        });

        let read = crate::lifecycle::load_chamber_config_coordinated(&pin, false).unwrap();
        assert!(
            matches!(read, crate::lifecycle::CoordinatedConfigRead::ContendedOrUncertain),
            "discovery must return ContendedOrUncertain instead of recovering active first writer unlocked"
        );
        let iso = canon.join(crate::lifecycle::cas_isolation_dir_name("cryo.toml"));
        assert!(
            iso.join("item").is_file() && !canon.join("cryo.toml").exists(),
            "active first settings writer's isolation directory must remain untouched"
        );
        // Clean up writer lock and restore.
        std::fs::rename(iso.join("item"), canon.join("cryo.toml")).unwrap();
        std::fs::remove_dir(&iso).unwrap();
        drop(held_lock);
    }

    // 2. R84-P3-1: Transient read `EIO` on a valid regular `cryo.toml` MUST map
    //    to `ContendedOrUncertain` (setting `had_error = true` in discovery),
    //    NOT `ConfigError`!
    {
        let ch = ws.path().join("config-read-eio");
        std::fs::create_dir_all(&ch).unwrap();
        std::fs::write(ch.join("cryo.toml"), "agent = \"/bin/sh\"\n").unwrap();
        let canon = ch.canonicalize().unwrap();
        let pin = crate::lifecycle::ChamberDirPin::capture(&canon).unwrap();

        crate::config::TEST_FORCE_NEXT_CONFIG_READ_EIO.with(|f| f.set(true));
        let res = crate::lifecycle::load_chamber_config_coordinated(&pin, false).unwrap();
        crate::config::TEST_FORCE_NEXT_CONFIG_READ_EIO.with(|f| f.set(false));
        assert!(
            matches!(res, crate::lifecycle::CoordinatedConfigRead::ContendedOrUncertain),
            "transient read EIO on valid regular cryo.toml must be ContendedOrUncertain, not ConfigError"
        );
    }

    // 3. R84-P2-10: Start queued for generation G0 with an interrupted reset
    //    marker (`generation_rotated: false`) completes the reset (creating G1)
    //    and MUST refuse to launch G1!
    {
        let ch = ws.path().join("start-gen-after-reset-recovery");
        std::fs::create_dir_all(ch.join(".cryo")).unwrap();
        std::fs::write(ch.join("cryo.toml"), "agent = \"/bin/sh\"\n").unwrap();
        std::fs::write(ch.join("plan.md"), "# Plan\n").unwrap();
        let canon = ch.canonicalize().unwrap();
        let pin = crate::lifecycle::ChamberDirPin::capture(&canon).unwrap();
        let gen0 = crate::lifecycle::chamber_generation_checked(&canon).unwrap();
        std::fs::write(
            canon.join(".cryo/reset-in-progress.json"),
            r#"{"archive_name":"2026-06-01_12-00-00","generation_rotated":false}"#,
        )
        .unwrap();

        let err = crate::hub::lifecycle::start_chamber_with_pin_checked(&pin, Some(&gen0), false)
            .unwrap_err();
        assert!(
            format!("{err:#}").to_lowercase().contains("generation"),
            "start must reject newly rotated G1 after interrupted reset recovery, got: {err:#}"
        );
        let gen1 = crate::lifecycle::chamber_generation_checked(&canon).unwrap();
        assert_ne!(
            gen0, gen1,
            "interrupted reset should have rotated generation"
        );
        assert!(
            !canon.join("timer.json").exists(),
            "stale G0 start must NOT publish timer.json into G1"
        );
    }

    // 4. R84-P2-11: Queued `post_reset` MUST verify live registry membership
    //    under `.lifecycle.lock` and refuse to stop or archive a forgotten
    //    external chamber!
    {
        let ext = tempfile::tempdir().unwrap();
        let ext_ch = ext.path().join("ext-forgotten-reset");
        std::fs::create_dir_all(&ext_ch).unwrap();
        std::fs::write(ext_ch.join("cryo.toml"), "agent = \"/bin/sh\"\n").unwrap();
        std::fs::write(ext_ch.join("plan.md"), "# Plan\n").unwrap();
        std::fs::write(ext_ch.join("NOTES.md"), "keep-me\n").unwrap();
        crate::registry::remember_chamber(&ext_ch).unwrap();
        let ext_canon = ext_ch.canonicalize().unwrap();
        let id = crate::hub::discovery::encode_id(&ext_canon);
        let gen0 = crate::lifecycle::chamber_generation_checked(&ext_canon).unwrap();

        let app = Arc::new(AppState::with_discovery_options(
            ws.path().to_path_buf(),
            crate::hub::discovery::DiscoveryOptions::all_chambers(),
        ));
        app.refresh();

        // Concurrently remove external chamber from registry before reset runs.
        crate::registry::forget_chamber(&ext_canon).unwrap();

        let Json(reset_res) = post_reset(State(app), AxumPath(id)).await.unwrap();
        assert_eq!(
            reset_res["ok"], false,
            "queued post_reset must reject forgotten external chamber: {reset_res}"
        );
        assert!(
            ext_canon.join("NOTES.md").is_file(),
            "rejected reset must not archive external chamber's NOTES.md"
        );
        assert_eq!(
            crate::lifecycle::chamber_generation_checked(&ext_canon).unwrap(),
            gen0,
            "rejected reset must not rotate external chamber generation"
        );
    }

    // 5. R84-P2-12: Managed deletion encountering a registry error (directory
    //    named `bad.json` in registry) MUST fail BEFORE removing `cryo.toml`,
    //    `calls/`, or the primary registry entry!
    {
        let managed_ch = ws.path().join("managed-bad-registry");
        std::fs::create_dir_all(&managed_ch).unwrap();
        std::fs::write(managed_ch.join("cryo.toml"), "agent = \"/bin/sh\"\n").unwrap();
        std::fs::write(managed_ch.join("plan.md"), "# Plan\n").unwrap();
        let canon = managed_ch.canonicalize().unwrap();
        let now = chrono::Local::now().naive_local();
        let req = crate::call_request::create_call_request(
            &canon,
            "Preserve call history",
            "Must survive registry failure",
            &[],
            crate::call_request::CallUrgency::Normal,
            now,
            &crate::hub::voice::config::OutboundCallConfig::default(),
        )
        .unwrap();
        crate::registry::remember_chamber(&canon).unwrap();
        let reg_dir = crate::registry::registry_dir_path().unwrap();
        let bad_entry = reg_dir.join("bad.json");
        std::fs::create_dir_all(&bad_entry).unwrap();

        let target = crate::hub::lifecycle::capture_delete_target(ws.path(), &canon).unwrap();
        let del_err = crate::hub::lifecycle::delete_chamber_with_pin(ws.path(), &target);
        std::fs::remove_dir(&bad_entry).unwrap();
        assert!(
            del_err.is_err(),
            "managed deletion must propagate bad.json registry read error"
        );
        assert!(
            canon.join("cryo.toml").is_file(),
            "cryo.toml must remain intact when registry preparation fails"
        );
        assert!(
            crate::call_request::request_path(&canon, &req.id).is_file(),
            "calls/ history must remain intact when registry preparation fails"
        );
        assert!(
            crate::registry::list()
                .unwrap()
                .iter()
                .any(|e| std::path::Path::new(&e.dir) == canon),
            "primary registry entry must remain intact when registry enumeration fails"
        );
    }
}

#[cfg(unix)]
#[tokio::test]
async fn round85_p1_1_p2_1_p2_2_p2_3_p2_4_p2_15_deletion_tombstone_rollback_and_config_lock_identity(
) {
    use std::os::unix::fs::PermissionsExt;

    let state_home = tempfile::tempdir().unwrap();
    let _state = crate::test_support::EnvVarGuard::set_path("XDG_STATE_HOME", state_home.path());
    let ws = tempfile::tempdir().unwrap();
    let is_root = unsafe { libc::geteuid() } == 0;

    // 1. R85-P1-1: Moving chamber A outside workspace and placing a regular
    //    file at A's old pathname right before detach MUST fail, restore the
    //    foreign regular file, and NEVER drain A's `cryo.toml` or `calls/`!
    {
        let outside = tempfile::tempdir().unwrap();
        let ch = ws.path().join("r85-p1-1-moved");
        std::fs::create_dir_all(&ch).unwrap();
        std::fs::write(ch.join("cryo.toml"), "agent = \"/bin/sh\"\n").unwrap();
        std::fs::write(ch.join("plan.md"), "# Plan\n").unwrap();
        let canon = ch.canonicalize().unwrap();
        let now = chrono::Local::now().naive_local();
        let req = crate::call_request::create_call_request(
            &canon,
            "Preserve moved chamber",
            "Must not be drained",
            &[],
            crate::call_request::CallUrgency::Normal,
            now,
            &crate::hub::voice::config::OutboundCallConfig::default(),
        )
        .unwrap();
        crate::registry::remember_chamber(&canon).unwrap();
        let target = crate::hub::lifecycle::capture_delete_target(ws.path(), &canon).unwrap();

        let moved_dest = outside.path().join("safely-moved-chamber");
        let moved_dest_cb = moved_dest.clone();
        crate::lifecycle::TEST_BEFORE_DETACH_RENAME_HOOK.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(move |parent, name| {
                let src = parent.join(name);
                std::fs::rename(&src, &moved_dest_cb).unwrap();
                std::fs::write(&src, b"foreign-regular-file-payload").unwrap();
            }));
        });

        let err = crate::hub::lifecycle::delete_chamber_with_pin(ws.path(), &target).unwrap_err();
        assert!(
            format!("{err:#}").contains("non-directory") || format!("{err:#}").contains("restored"),
            "unexpected detach failure error: {err:#}"
        );
        // Foreign regular file was restored intact at old pathname.
        assert_eq!(
            std::fs::read(&canon).unwrap(),
            b"foreign-regular-file-payload"
        );
        // Moved-aside chamber A still has its `cryo.toml` and `calls/` 100% intact!
        assert!(
            moved_dest.join("cryo.toml").is_file(),
            "R85-P1-1: moved chamber's cryo.toml must NOT be drained"
        );
        assert!(
            crate::call_request::request_path(&moved_dest, &req.id).is_file(),
            "R85-P1-1: moved chamber's calls/ must NOT be drained"
        );
        // Clean up registry entry rolled back for `canon`.
        let _ = crate::registry::forget_chamber(&canon);
    }

    // 2. R85-P2-1: Phase-2 unlink error on the 2nd registry entry MUST roll
    //    back the 1st unlinked entry on disk under the held `.registry.lock`!
    {
        let ext = tempfile::tempdir().unwrap();
        let ch = ext.path().join("r85-p2-1-rollback");
        std::fs::create_dir_all(&ch).unwrap();
        std::fs::write(ch.join("cryo.toml"), "agent = \"/bin/sh\"\n").unwrap();
        let canon = ch.canonicalize().unwrap();
        crate::registry::remember_chamber(&canon).unwrap();

        let alias_link = ext.path().join("z-alias-link");
        std::os::unix::fs::symlink(&canon, &alias_link).unwrap();
        let reg_dir = crate::registry::registry_dir_path().unwrap();
        let alias_json = reg_dir.join("zzzzzzzzzzzzalias.json");
        std::fs::write(
            &alias_json,
            serde_json::to_vec(&serde_json::json!({
                "pid": null,
                "dir": alias_link.to_string_lossy(),
                "socket_path": null,
                "archived": true
            }))
            .unwrap(),
        )
        .unwrap();

        let mut all_jsons: Vec<std::path::PathBuf> = std::fs::read_dir(&reg_dir)
            .unwrap()
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.extension().is_some_and(|e| e == "json"))
            .collect();
        all_jsons.sort();
        assert_eq!(all_jsons.len(), 2);
        let first_file = all_jsons[0].clone();
        let first_bytes = std::fs::read(&first_file).unwrap();

        crate::registry::TEST_FAIL_FORGET_UNLINK_INDEX.with(|f| f.set(Some(1)));
        let res = crate::registry::forget_chamber_returning_backups(&canon);
        crate::registry::TEST_FAIL_FORGET_UNLINK_INDEX.with(|f| f.set(None));
        assert!(
            res.is_err(),
            "Phase-2 unlink failure on 2nd entry must propagate Err"
        );
        // Inspect raw file bytes directly BEFORE any registry repair API!
        assert!(
            first_file.is_file(),
            "first unlinked registry file must be rolled back on disk"
        );
        assert_eq!(
            std::fs::read(&first_file).unwrap(),
            first_bytes,
            "rolled-back first registry file must preserve exact original bytes"
        );
        assert!(alias_json.is_file(), "second registry file must remain");
        crate::registry::forget_chamber(&canon).unwrap();
    }

    // 3. R85-P2-2: Failure in `verify_pins("before deleting chamber directory")`
    //    between `forget_chamber_returning_backups` and `detach_owned_child_dir`
    //    MUST roll back the registry entry!
    {
        let ch = ws.path().join("r85-p2-2-verify-rollback");
        std::fs::create_dir_all(&ch).unwrap();
        std::fs::write(ch.join("cryo.toml"), "agent = \"/bin/sh\"\n").unwrap();
        std::fs::write(ch.join("plan.md"), "# Plan\n").unwrap();
        let canon = ch.canonicalize().unwrap();
        crate::registry::remember_chamber(&canon).unwrap();
        let target = crate::hub::lifecycle::capture_delete_target(ws.path(), &canon).unwrap();

        crate::lifecycle::TEST_FORCE_PIN_VERIFY_EIO_FOR_PATH
            .lock()
            .unwrap()
            .insert(
                (canon.clone(), "before deleting chamber directory".into()),
                1,
            );
        let err = crate::hub::lifecycle::delete_chamber_with_pin(ws.path(), &target);
        crate::lifecycle::TEST_FORCE_PIN_VERIFY_EIO_FOR_PATH
            .lock()
            .unwrap()
            .remove(&(canon.clone(), "before deleting chamber directory".into()));
        assert!(err.is_err(), "injected pin verify EIO must fail deletion");
        assert!(
            canon.join("cryo.toml").is_file(),
            "chamber must stay intact"
        );
        assert!(
            crate::registry::list()
                .unwrap()
                .iter()
                .any(|e| std::path::Path::new(&e.dir) == canon),
            "R85-P2-2: registry entry must be rolled back after pre-detach verify failure"
        );
        crate::registry::forget_chamber(&canon).unwrap();
    }

    // 4. R85-P2-3: Post-detach drain failure on a non-writable nested dir leaves
    //    a verified `.cryo-del-*` tombstone transaction hidden from discovery,
    //    which automatically reaps on subsequent Hub discovery once permissions
    //    are restored!
    if !is_root {
        let ch = ws.path().join("r85-p2-3-tombstone-reap");
        let locked_dir = ch.join("locked-subdir");
        std::fs::create_dir_all(&locked_dir).unwrap();
        std::fs::write(ch.join("cryo.toml"), "agent = \"/bin/sh\"\n").unwrap();
        std::fs::write(locked_dir.join("stuck.txt"), "cannot unlink yet").unwrap();
        let canon = ch.canonicalize().unwrap();
        crate::registry::remember_chamber(&canon).unwrap();
        let target = crate::hub::lifecycle::capture_delete_target(ws.path(), &canon).unwrap();

        std::fs::set_permissions(&locked_dir, std::fs::Permissions::from_mode(0o555)).unwrap();
        let err = crate::hub::lifecycle::delete_chamber_with_pin(ws.path(), &target).unwrap_err();
        assert!(
            format!("{err:#}").contains("preserved for automatic cleanup"),
            "post-detach drain failure must report recoverable tombstone context: {err:#}"
        );
        assert!(
            !canon.exists(),
            "original chamber pathname should be detached"
        );

        let ws_canon = ws.path().canonicalize().unwrap();
        let find_tombstones = || -> Vec<std::path::PathBuf> {
            std::fs::read_dir(&ws_canon)
                .unwrap()
                .filter_map(|e| e.ok().map(|e| e.path()))
                .filter(|p| {
                    p.file_name()
                        .and_then(|n| n.to_str())
                        .is_some_and(|n| n.starts_with(".cryo-del-"))
                })
                .collect()
        };
        let tomb_entries = find_tombstones();
        assert_eq!(
            tomb_entries.len(),
            2,
            "expected tombstone directory + .cryo-del-*.json tx marker: {tomb_entries:?}"
        );
        let tomb_dir = tomb_entries
            .iter()
            .find(|p| p.is_dir())
            .expect("tombstone directory must exist")
            .clone();

        // While still blocked, workspace discovery hides tombstones cleanly.
        let disc = crate::hub::discovery::discover_with_options_detailed(
            ws.path(),
            crate::hub::discovery::DiscoveryOptions::local_only(),
        );
        assert!(
            !disc
                .index
                .values()
                .any(|e| e.name.starts_with(".cryo-del-")),
            "tombstones must never surface as chambers in discovery"
        );

        // Restore write permission -> next workspace discovery automatically reaps!
        std::fs::set_permissions(
            tomb_dir.join("locked-subdir"),
            std::fs::Permissions::from_mode(0o755),
        )
        .unwrap();
        let _ = crate::hub::discovery::discover_with_options_detailed(
            ws.path(),
            crate::hub::discovery::DiscoveryOptions::local_only(),
        );
        assert!(
            find_tombstones().is_empty(),
            "R85-P2-3: next discovery pass must automatically reap verified tombstone and marker"
        );
    }

    // 5. R85-P2-4: Transient managed-directory check EIO MUST NOT downgrade an
    //    initially managed chamber to external removal!
    {
        let ch = ws.path().join("r85-p2-4-managed-eio");
        std::fs::create_dir_all(&ch).unwrap();
        std::fs::write(ch.join("cryo.toml"), "agent = \"/bin/sh\"\n").unwrap();
        let canon = ch.canonicalize().unwrap();
        crate::registry::remember_chamber(&canon).unwrap();
        let target = crate::hub::lifecycle::capture_delete_target(ws.path(), &canon).unwrap();

        crate::hub::lifecycle::TEST_FORCE_NEXT_MANAGED_CHECK_EIO.with(|f| f.set(true));
        let res = crate::hub::lifecycle::delete_chamber_with_pin(ws.path(), &target);
        crate::hub::lifecycle::TEST_FORCE_NEXT_MANAGED_CHECK_EIO.with(|f| f.set(false));
        assert!(
            res.is_err(),
            "R85-P2-4: transient managed-dir inspection EIO must fail instead of downgrading to external removal"
        );
        assert!(canon.join("cryo.toml").is_file());
        assert!(
            crate::registry::list()
                .unwrap()
                .iter()
                .any(|e| std::path::Path::new(&e.dir) == canon),
            "chamber must remain registered after aborted managed-dir check"
        );
        crate::registry::forget_chamber(&canon).unwrap();
    }

    // 6. R85-P2-15: Locking replacement chamber B at chamber A's old pathname
    //    MUST NOT recover A's isolated `cryo.toml` through A's retained pin!
    {
        let ch_a = ws.path().join("r85-p2-15-config-swap");
        let ch_a_moved = ws.path().join("r85-p2-15-moved-aside");
        std::fs::create_dir_all(ch_a.join(".cryo")).unwrap();
        std::fs::write(ch_a.join("cryo.toml"), "agent = \"/bin/sh\"\n").unwrap();
        let canon_a = ch_a.canonicalize().unwrap();
        let pin_a = crate::lifecycle::ChamberDirPin::capture(&canon_a).unwrap();

        let moved_for_hook = ch_a_moved.clone();
        let held_lock_slot: Arc<std::sync::Mutex<Option<crate::persistence::FileLock>>> =
            Arc::new(std::sync::Mutex::new(None));
        let held_lock_cb = held_lock_slot.clone();
        crate::lifecycle::TEST_AFTER_CONFIG_LOCK_CHECK_HOOK.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(move |dir| {
                // Acquire A's `.config.lock` and isolate A's `cryo.toml`.
                let lock = crate::persistence::FileLock::lock_exclusive_in_existing_dir(
                    dir,
                    &dir.join(".cryo/.config.lock"),
                )
                .unwrap();
                let iso = dir.join(crate::lifecycle::cas_isolation_dir_name("cryo.toml"));
                std::fs::create_dir_all(&iso).unwrap();
                std::fs::rename(dir.join("cryo.toml"), iso.join("item")).unwrap();
                // Rename A aside while retaining A's lock, then create chamber B
                // at A's old pathname!
                std::fs::rename(dir, &moved_for_hook).unwrap();
                std::fs::create_dir_all(dir.join(".cryo")).unwrap();
                std::fs::write(dir.join("cryo.toml"), "agent = \"/bin/sh\"\n").unwrap();
                *held_lock_cb.lock().unwrap() = Some(lock);
            }));
        });

        let read = crate::lifecycle::load_chamber_config_coordinated(&pin_a, false).unwrap();
        assert!(
            matches!(
                read,
                crate::lifecycle::CoordinatedConfigRead::ContendedOrUncertain
            ),
            "R85-P2-15: swapped chamber lock must return ContendedOrUncertain"
        );
        let iso_in_moved = ch_a_moved.join(crate::lifecycle::cas_isolation_dir_name("cryo.toml"));
        assert!(
            iso_in_moved.join("item").is_file(),
            "R85-P2-15: A's isolated cryo.toml must remain untouched while A's writer holds A's lock"
        );
        assert!(
            !ch_a_moved.join("cryo.toml").exists(),
            "R85-P2-15: discovery locking B must NOT recover A's isolated cryo.toml"
        );
        drop(held_lock_slot);
    }
}

#[cfg(unix)]
#[tokio::test]
async fn round86_p1_1_p2_1_p2_2_p2_18_non_utf8_detach_production_reap_and_contended_poll() {
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt;
    use std::os::unix::fs::PermissionsExt;

    let state_home = tempfile::tempdir().unwrap();
    let _state = crate::test_support::EnvVarGuard::set_path("XDG_STATE_HOME", state_home.path());
    let ws = tempfile::tempdir().unwrap();
    let is_root = unsafe { libc::geteuid() } == 0;

    // 1. R86-P1-1: Non-UTF-8 managed directory name uses native `OsStr`
    //    verified tombstone detachment (never falling back to pathname
    //    `remove_dir_all`), protecting both moved chamber A and unrelated
    //    replacement directory B! (Skip only on filesystems like APFS that
    //    reject invalid UTF-8 filenames at creation time.)
    {
        let non_utf8_name = OsString::from_vec(b"r86-nonutf8-\xff-chamber".to_vec());
        let ch = ws.path().join(&non_utf8_name);
        if std::fs::create_dir_all(&ch).is_ok() {
            let outside = tempfile::tempdir().unwrap();
            std::fs::write(ch.join("cryo.toml"), "agent = \"/bin/sh\"\n").unwrap();
            let canon = ch.canonicalize().unwrap();
            let now = chrono::Local::now().naive_local();
            let req = crate::call_request::create_call_request(
                &canon,
                "Non-UTF-8 call",
                "Must not be drained",
                &[],
                crate::call_request::CallUrgency::Normal,
                now,
                &crate::hub::voice::config::OutboundCallConfig::default(),
            )
            .unwrap();
            let target = crate::hub::lifecycle::capture_delete_target(ws.path(), &canon).unwrap();
            let moved_a = outside.path().join("moved-nonutf8-a");
            let moved_a_cb = moved_a.clone();
            crate::lifecycle::TEST_BEFORE_DETACH_RENAME_HOOK.with(|hook| {
                *hook.borrow_mut() = Some(Box::new(move |parent, name| {
                    let src = parent.join(name);
                    std::fs::rename(&src, &moved_a_cb).unwrap();
                    std::fs::create_dir_all(&src).unwrap();
                    std::fs::write(src.join("unrelated-user.txt"), b"keep-b").unwrap();
                }));
            });
            let err = crate::hub::lifecycle::delete_chamber_with_pin(ws.path(), &target);
            assert!(
                err.is_err(),
                "R86-P1-1: swapped non-UTF-8 directory must be rejected by verified detach"
            );
            assert_eq!(
                std::fs::read(canon.join("unrelated-user.txt")).unwrap(),
                b"keep-b",
                "R86-P1-1: unrelated replacement directory B must remain intact"
            );
            assert!(
                moved_a.join("cryo.toml").is_file()
                    && crate::call_request::request_path(&moved_a, &req.id).is_file(),
                "R86-P1-1: moved non-UTF-8 chamber A must NOT be drained"
            );
        }
    }

    // 2. R86-P2-2: Source directory vanishing before detach MUST return `Err`
    //    and roll back registry entries instead of reporting `deleted_files: true`!
    {
        let outside = tempfile::tempdir().unwrap();
        let ch = ws.path().join("r86-p2-2-vanished");
        std::fs::create_dir_all(&ch).unwrap();
        std::fs::write(ch.join("cryo.toml"), "agent = \"/bin/sh\"\n").unwrap();
        let canon = ch.canonicalize().unwrap();
        crate::registry::remember_chamber(&canon).unwrap();
        let target = crate::hub::lifecycle::capture_delete_target(ws.path(), &canon).unwrap();

        let moved_dest = outside.path().join("moved-elsewhere");
        let moved_cb = moved_dest.clone();
        crate::lifecycle::TEST_BEFORE_DETACH_RENAME_HOOK.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(move |parent, name| {
                std::fs::rename(parent.join(name), &moved_cb).unwrap();
            }));
        });
        let err = crate::hub::lifecycle::delete_chamber_with_pin(ws.path(), &target);
        assert!(
            err.is_err(),
            "R86-P2-2: vanished managed directory must return pre-commit Err, not Ok(deleted_files: true)"
        );
        assert!(moved_dest.join("cryo.toml").is_file());
        // Restore moved directory to verify registry rollback kept the entry!
        std::fs::rename(&moved_dest, &canon).unwrap();
        assert!(
            crate::registry::list()
                .unwrap()
                .iter()
                .any(|e| std::path::Path::new(&e.dir) == canon),
            "R86-P2-2: registry entry must be rolled back when source vanishes before detach"
        );
        crate::registry::forget_chamber(&canon).unwrap();
    }

    // 3. R86-P2-1: Production `DiscoveryOptions::all_chambers()` (`scan_workspace:
    //    false`) MUST still reap verified `.cryo-del-*` tombstones once
    //    permissions are restored!
    if !is_root {
        let ch = ws.path().join("r86-p2-1-prod-reap");
        let locked = ch.join("blocked");
        std::fs::create_dir_all(&locked).unwrap();
        std::fs::write(ch.join("cryo.toml"), "agent = \"/bin/sh\"\n").unwrap();
        std::fs::write(locked.join("file.txt"), "stuck").unwrap();
        let canon = ch.canonicalize().unwrap();
        crate::registry::remember_chamber(&canon).unwrap();
        let target = crate::hub::lifecycle::capture_delete_target(ws.path(), &canon).unwrap();
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o555)).unwrap();
        assert!(crate::hub::lifecycle::delete_chamber_with_pin(ws.path(), &target).is_err());

        let ws_canon = ws.path().canonicalize().unwrap();
        let tomb_dir = std::fs::read_dir(&ws_canon)
            .unwrap()
            .filter_map(|e| e.ok().map(|e| e.path()))
            .find(|p| {
                p.is_dir()
                    && p.file_name()
                        .and_then(|n| n.to_str())
                        .is_some_and(|n| n.starts_with(".cryo-del-"))
            })
            .expect("expected tombstone directory");
        std::fs::set_permissions(
            tomb_dir.join("blocked"),
            std::fs::Permissions::from_mode(0o755),
        )
        .unwrap();

        let _ = crate::hub::discovery::discover_with_options_detailed(
            ws.path(),
            crate::hub::discovery::DiscoveryOptions::all_chambers(),
        );
        let remaining: Vec<_> = std::fs::read_dir(&ws_canon)
            .unwrap()
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with(".cryo-del-"))
            })
            .collect();
        assert!(
            remaining.is_empty(),
            "R86-P2-1: production all_chambers() discovery must reap verified tombstones: {remaining:?}"
        );
    }

    // 4. R86-P2-18: Contended `.lifecycle.lock` returns `Ok(None)` (skipped
    //    sweep) rather than an authoritative empty list so watchers never
    //    falsely dismiss live ringing calls!
    {
        let ch = ws.path().join("r86-p2-18-contended-poll");
        std::fs::create_dir_all(ch.join(".cryo")).unwrap();
        std::fs::write(ch.join("cryo.toml"), "agent = \"/bin/sh\"\n").unwrap();
        let canon = ch.canonicalize().unwrap();
        let now = chrono::Local::now().naive_local();
        let req = crate::call_request::create_call_request(
            &canon,
            "Live ring during lifecycle lock",
            "Must not be falsely dismissed",
            &[],
            crate::call_request::CallUrgency::Urgent,
            now,
            &crate::hub::voice::config::OutboundCallConfig::default(),
        )
        .unwrap();
        let pin = crate::lifecycle::ChamberDirPin::capture(&canon).unwrap();
        let gen = crate::lifecycle::chamber_generation_checked(&canon).unwrap();
        let _lifecycle_lock = crate::lifecycle::acquire_lifecycle_lock(&canon).unwrap();
        let always_ok = || Ok(true);
        let polled = crate::call_request::list_ringing_now_with_utc_checked_with_pin(
            &canon,
            Some(&pin),
            Some(gen.as_str()),
            Some(&always_ok),
        )
        .unwrap();
        assert!(
            polled.is_none(),
            "R86-P2-18: contended .lifecycle.lock must return Ok(None), not empty list"
        );
        drop(_lifecycle_lock);
        let polled_after = crate::call_request::list_ringing_now_with_utc_checked_with_pin(
            &canon,
            Some(&pin),
            Some(gen.as_str()),
            Some(&always_ok),
        )
        .unwrap()
        .expect("uncontended sweep must return Some");
        assert_eq!(polled_after.0.len(), 1);
        assert_eq!(polled_after.0[0].id, req.id);
    }
}
