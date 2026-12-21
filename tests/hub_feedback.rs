//! End-to-end HTTP + voice-tool + CLI integration tests for visitor feedback:
//! - Auth matrix: Visitor/Collaborator/Owner can `POST /feedback` for scoped chambers;
//!   out-of-scope invite gets 404; `GET /feedback`, `POST /promote`, `POST /dismiss`
//!   are strictly Owner-only (403 for guests).
//! - Submitting feedback (text or voice `submit_feedback`) NEVER writes to
//!   `messages/inbox/` or `todo.json` (never wakes the coding agent).
//! - `feedback.json` is excluded from guest `ProjectContext` (private doc policy)
//!   and removed by `cryo clean`.
//! - Owner `POST /promote` reserves promotion under `.reset.lock`, creates a
//!   scheduled TODO idempotently (preserving feedback ID in text and reconciling
//!   the persisted TODO schedule), and rejects concurrent/post-promotion dismiss.
//! - Voice `submit_feedback` enforces Visitor-only dispatch, validates length,
//!   and revalidates token revocation while waiting on `.reset.lock`.

use std::path::PathBuf;
use std::process::Command;
use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::http::{Request, StatusCode};
use cryochamber::config;
use cryochamber::feedback::{
    FeedbackFile, FeedbackSource, FeedbackStatus, MAX_FEEDBACK_TEXT_CHARS,
};
use cryochamber::hub::auth::AuthCtx;
use cryochamber::hub::config::HubConfig;
use cryochamber::hub::state::AppState;
use cryochamber::hub::tokens::{save_tokens, InviteAccess, Role, TokenFile};
use cryochamber::hub::voice::config::SearchConfig;
use cryochamber::hub::voice::context::ProjectContext;
use cryochamber::hub::voice::summary::{finalize_call, CallRecord, TranscriptTurn};
use cryochamber::hub::voice::tools::{
    execute_tool, tool_definitions, ToolExecCtx, VoiceMutationTracker,
};
use cryochamber::hub::{build_router_public_with_config, discovery};
use cryochamber::todo::TodoFile;
use serde_json::{json, Value};
use tower::ServiceExt;

struct Fixture {
    _tmp: tempfile::TempDir,
    workspace: PathBuf,
    app: Arc<AppState>,
    ctx: Arc<AuthCtx>,
    router: axum::Router,
    owner: String,
    visitor: String,
    collaborator: String,
    alpha: String,
    beta: String,
}

fn setup() -> Fixture {
    let tmp = tempfile::tempdir().unwrap();
    for name in ["alpha", "beta"] {
        let d = tmp.path().join(name);
        std::fs::create_dir_all(&d).unwrap();
        config::save_config(&d.join("cryo.toml"), &config::CryoConfig::default()).unwrap();
    }

    let app = Arc::new(AppState::local_only(tmp.path().to_path_buf()));
    let mut idx = discovery::scan_workspace(tmp.path());
    discovery::populate_runtime(&mut idx);
    *app.chambers.write().unwrap() = idx;

    let id_of = |name: &str| -> String {
        app.chambers
            .read()
            .unwrap()
            .values()
            .find(|e| e.name == name)
            .unwrap()
            .id
            .clone()
    };
    let alpha = id_of("alpha");
    let beta = id_of("beta");

    let tokens_path = tmp.path().join("tokens.json");
    let mut tf = TokenFile::default();
    let owner = tf.ensure_owner().unwrap();
    let visitor = tf
        .create_invite_with_access("guest-visitor", vec![alpha.clone()], InviteAccess::Visitor)
        .unwrap()
        .token;
    let collaborator = tf
        .create_invite_with_access(
            "guest-collab",
            vec![alpha.clone()],
            InviteAccess::Collaborator,
        )
        .unwrap()
        .token;
    save_tokens(&tokens_path, &tf).unwrap();

    let ctx = AuthCtx::load(&tokens_path).unwrap();
    let router = build_router_public_with_config(
        app.clone(),
        ctx.clone(),
        HubConfig {
            owner_name: "Alice".into(),
            ..HubConfig::default()
        },
    );

    let workspace = tmp.path().to_path_buf();
    Fixture {
        _tmp: tmp,
        workspace,
        app,
        ctx,
        router,
        owner,
        visitor,
        collaborator,
        alpha,
        beta,
    }
}

async fn send_req(
    router: &axum::Router,
    method: &str,
    uri: &str,
    token: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut builder = Request::builder()
        .method(method)
        .uri(uri)
        .header("host", "127.0.0.1:8765")
        .header("x-cryo-csrf", "1");
    if let Some(tok) = token {
        builder = builder.header("authorization", format!("Bearer {tok}"));
    }
    let req = match body {
        Some(json_body) => builder
            .header("content-type", "application/json")
            .body(Body::from(json_body.to_string()))
            .unwrap(),
        None => builder.body(Body::empty()).unwrap(),
    };
    let resp = router.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), 1024 * 1024)
        .await
        .unwrap();
    let parsed = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, parsed)
}

#[tokio::test]
async fn visitor_feedback_http_auth_matrix_triage_and_no_agent_wake() {
    let f = setup();
    let alpha_dir = f.workspace.join("alpha");

    // 1. Visitor cannot POST /send (403) — confirms read-only Discuss link.
    let (status, _) = send_req(
        &f.router,
        "POST",
        &format!("/api/chambers/{}/send", f.alpha),
        Some(&f.visitor),
        Some(json!({ "body": "should be blocked" })),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // 2. Unauthenticated POST /feedback -> 401; out-of-scope beta -> 404.
    let (status, _) = send_req(
        &f.router,
        "POST",
        &format!("/api/chambers/{}/feedback", f.alpha),
        None,
        Some(json!({ "text": "unauth" })),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let (status, _) = send_req(
        &f.router,
        "POST",
        &format!("/api/chambers/{}/feedback", f.beta),
        Some(&f.visitor),
        Some(json!({ "text": "wrong chamber" })),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // 3. Embedded NUL bytes are rejected with 400 Bad Request so promoted TODOs
    //    can never poison agent subprocess argv.
    let (st_nul, _) = send_req(
        &f.router,
        "POST",
        &format!("/api/chambers/{}/feedback", f.alpha),
        Some(&f.visitor),
        Some(json!({ "text": "bad\u{0000}input" })),
    )
    .await;
    assert_eq!(st_nul, StatusCode::BAD_REQUEST);

    // 4. Scoped Visitor submits text feedback -> 201 Created, author derived
    //    strictly from token ("guest-visitor"), NEVER writes to inbox or todo.json!
    let (status, body) = send_req(
        &f.router,
        "POST",
        &format!("/api/chambers/{}/feedback", f.alpha),
        Some(&f.visitor),
        Some(json!({ "text": "Please add a calibration chart", "author": "spoofed" })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "unexpected body: {body}");
    assert_eq!(body["ok"], true);
    let fb1_id = body["item"]["id"].as_str().unwrap().to_string();
    assert!(fb1_id.starts_with("fb-"));
    assert_eq!(body["item"]["author"], "guest-visitor");
    assert_eq!(body["item"]["source"], "text");
    assert_eq!(body["item"]["status"], "open");

    assert!(
        cryochamber::message::read_inbox_readonly(&alpha_dir)
            .unwrap_or_default()
            .is_empty(),
        "submitting feedback must NEVER write to messages/inbox/"
    );
    assert!(
        !alpha_dir.join("todo.json").exists(),
        "submitting feedback must NEVER touch todo.json"
    );

    // 4. Collaborator can also submit feedback on scoped chamber.
    let (status, body) = send_req(
        &f.router,
        "POST",
        &format!("/api/chambers/{}/feedback", f.alpha),
        Some(&f.collaborator),
        Some(json!({ "text": "Link the arXiv preprint in README" })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "unexpected body: {body}");
    let fb2_id = body["item"]["id"].as_str().unwrap().to_string();
    assert_ne!(fb2_id, fb1_id);
    assert_eq!(body["item"]["author"], "guest-collab");

    // 5. GET /feedback, POST /promote, POST /dismiss are strictly Owner-only (403 for guests).
    for token in [&f.visitor, &f.collaborator] {
        let (st_get, _) = send_req(
            &f.router,
            "GET",
            &format!("/api/chambers/{}/feedback", f.alpha),
            Some(token),
            None,
        )
        .await;
        assert_eq!(st_get, StatusCode::FORBIDDEN);

        let (st_prom, _) = send_req(
            &f.router,
            "POST",
            &format!("/api/chambers/{}/feedback/{fb1_id}/promote", f.alpha),
            Some(token),
            Some(json!({})),
        )
        .await;
        assert_eq!(st_prom, StatusCode::FORBIDDEN);

        let (st_dis, _) = send_req(
            &f.router,
            "POST",
            &format!("/api/chambers/{}/feedback/{fb1_id}/dismiss", f.alpha),
            Some(token),
            None,
        )
        .await;
        assert_eq!(st_dis, StatusCode::FORBIDDEN);
    }

    // 6. Owner lists feedback -> sees both open items.
    let (status, list) = send_req(
        &f.router,
        "GET",
        &format!("/api/chambers/{}/feedback", f.alpha),
        Some(&f.owner),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(list.as_array().unwrap().len(), 2);

    // 7. Owner promotes item #1 to TODO -> creates TODO #1 in todo.json with
    //    feedback ID embedded in text, marks promoted, and retry preserves
    //    the original persisted schedule idempotently!
    let (status, promoted) = send_req(
        &f.router,
        "POST",
        &format!("/api/chambers/{}/feedback/{fb1_id}/promote", f.alpha),
        Some(&f.owner),
        Some(json!({ "at": "+2 hours" })),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "unexpected promote body: {promoted}"
    );
    assert_eq!(promoted["item"]["status"], "promoted");
    let todo_id = promoted["todo_id"].as_u64().unwrap() as u32;
    let promoted_at = promoted["at"].as_str().unwrap().to_string();
    assert_eq!(todo_id, 1);

    // Repeat promote with a different `at` -> idempotent (still 1 TODO, same todo_id & schedule).
    let (status2, promoted2) = send_req(
        &f.router,
        "POST",
        &format!("/api/chambers/{}/feedback/{fb1_id}/promote", f.alpha),
        Some(&f.owner),
        Some(json!({ "at": "+5 hours" })),
    )
    .await;
    assert_eq!(status2, StatusCode::OK);
    assert_eq!(promoted2["todo_id"].as_u64().unwrap() as u32, todo_id);
    assert_eq!(promoted2["at"].as_str().unwrap(), promoted_at);
    let todos = TodoFile::new(alpha_dir.join("todo.json")).items().unwrap();
    assert_eq!(todos.len(), 1);
    assert!(todos[0].text.contains(&fb1_id));
    assert!(todos[0].text.contains("guest-visitor"));
    assert!(todos[0].text.contains("calibration chart"));

    // Cannot dismiss an already promoted item (409).
    let (status, _) = send_req(
        &f.router,
        "POST",
        &format!("/api/chambers/{}/feedback/{fb1_id}/dismiss", f.alpha),
        Some(&f.owner),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);

    // 8. Owner dismisses item #2 -> status becomes dismissed; cannot promote afterward (409).
    let (status, dismissed) = send_req(
        &f.router,
        "POST",
        &format!("/api/chambers/{}/feedback/{fb2_id}/dismiss", f.alpha),
        Some(&f.owner),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(dismissed["item"]["status"], "dismissed");

    let (status, _) = send_req(
        &f.router,
        "POST",
        &format!("/api/chambers/{}/feedback/{fb2_id}/promote", f.alpha),
        Some(&f.owner),
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);

    // 9. Corrupt or truncated 0-byte `.cryo/feedback.json` surfaces as 500 on
    //    Owner GET instead of silently returning [].
    let store_path = cryochamber::feedback::feedback_path(&alpha_dir);
    std::fs::write(&store_path, "{corrupt").unwrap();
    let (st_corrupt, _) = send_req(
        &f.router,
        "GET",
        &format!("/api/chambers/{}/feedback", f.alpha),
        Some(&f.owner),
        None,
    )
    .await;
    assert_eq!(st_corrupt, StatusCode::INTERNAL_SERVER_ERROR);

    std::fs::write(&store_path, "").unwrap();
    let (st_empty, _) = send_req(
        &f.router,
        "GET",
        &format!("/api/chambers/{}/feedback", f.alpha),
        Some(&f.owner),
        None,
    )
    .await;
    assert_eq!(st_empty, StatusCode::INTERNAL_SERVER_ERROR);
}

#[tokio::test]
async fn pre_commit_promotion_failure_releases_reservation_so_item_stays_dismissible() {
    let f = setup();
    let alpha_dir = f.workspace.join("alpha");

    let (st, body) = send_req(
        &f.router,
        "POST",
        &format!("/api/chambers/{}/feedback", f.alpha),
        Some(&f.visitor),
        Some(json!({ "text": "Retryable feedback item" })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let fb_id = body["item"]["id"].as_str().unwrap().to_string();

    // Hold `.daemon.lock` with no daemon IPC socket -> `add_chamber_todo_with_op_id`
    // fails cleanly pre-commit (`daemon is running or starting`).
    let daemon_lock = cryochamber::persistence::FileLock::try_lock_exclusive_in_existing_dir(
        &alpha_dir,
        &cryochamber::lifecycle::daemon_lock_path(&alpha_dir),
    )
    .unwrap()
    .expect("acquire daemon lock");

    let (st_prom, _) = send_req(
        &f.router,
        "POST",
        &format!("/api/chambers/{}/feedback/{fb_id}/promote", f.alpha),
        Some(&f.owner),
        Some(json!({})),
    )
    .await;
    assert_eq!(st_prom, StatusCode::INTERNAL_SERVER_ERROR);
    drop(daemon_lock);

    // Reservation must have been released so owner can still dismiss cleanly!
    let (st_dis, dis_body) = send_req(
        &f.router,
        "POST",
        &format!("/api/chambers/{}/feedback/{fb_id}/dismiss", f.alpha),
        Some(&f.owner),
        None,
    )
    .await;
    assert_eq!(
        st_dis,
        StatusCode::OK,
        "dismiss after pre-commit promote failure: {dis_body}"
    );
    assert_eq!(dis_body["item"]["status"], "dismissed");
}

#[tokio::test]
async fn cryo_feedback_is_private_in_overlapping_project_dirs_and_clean_preserves_user_root_file() {
    let f = setup();
    let alpha_dir = f.workspace.join("alpha").canonicalize().unwrap();
    std::fs::write(alpha_dir.join("lib.rs"), "pub fn ok() {}\n").unwrap();
    // Unrelated user project file at chamber root MUST NOT be removed by `cryo clean`.
    let user_root_file = alpha_dir.join("feedback.json");
    std::fs::write(&user_root_file, r#"{"keep":true}"#).unwrap();

    let pin = cryochamber::lifecycle::ChamberDirPin::capture(&alpha_dir).unwrap();
    FeedbackFile::add_in_pin(
        &pin,
        "secret-author",
        "private visitor suggestion SECRET_FEEDBACK_MARKER",
        FeedbackSource::Text,
        None,
        chrono::Local::now().naive_local(),
    )
    .unwrap();

    // Non-owner guest ProjectContext overlapping chamber dir MUST NOT list,
    // search, or read `.cryo/feedback.json` (private `.cryo` policy).
    let mut guest_ctx = ProjectContext::with_project_dirs(
        alpha_dir.clone(),
        "alpha".into(),
        vec![alpha_dir.clone()],
    );
    guest_ctx.include_private_chamber_docs = false;
    let listed = guest_ctx.list_files(None, 200);
    assert!(
        !listed.iter().any(|p| p.contains(".cryo")),
        "guest list_files must hide .cryo/feedback.json: {listed:?}"
    );
    let hits = guest_ctx
        .search_files("SECRET_FEEDBACK_MARKER", None)
        .unwrap();
    assert!(
        hits.is_empty(),
        "guest search must not leak .cryo/feedback.json: {hits:?}"
    );
    let read_res = guest_ctx.read_file(".cryo/feedback.json", Some(1), Some(50));
    assert!(
        read_res.is_err(),
        "guest read_file must reject .cryo/feedback.json: {read_res:?}"
    );

    // `cryo clean --force` removes `.cryo/feedback.json` and leaves the user's
    // root `feedback.json` untouched!
    let cryo_bin = env!("CARGO_BIN_EXE_cryo");
    let out = Command::new(cryo_bin)
        .args(["clean", "--force"])
        .current_dir(&alpha_dir)
        .env("CRYO_NO_SERVICE", "1")
        .output()
        .expect("run cryo clean");
    assert!(
        out.status.success(),
        "cryo clean failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("Removed .cryo/feedback.json"),
        "expected stdout to confirm .cryo/feedback.json removal: {}",
        String::from_utf8_lossy(&out.stdout)
    );
    assert!(
        !cryochamber::feedback::feedback_path(&alpha_dir).exists(),
        "cryo clean must remove .cryo/feedback.json"
    );
    assert_eq!(
        std::fs::read_to_string(&user_root_file).unwrap(),
        r#"{"keep":true}"#,
        "cryo clean must NEVER delete unrelated project root feedback.json"
    );
}

#[tokio::test]
async fn visitor_voice_tool_exposes_submit_feedback_enforces_roles_and_revalidates_under_lock() {
    let f = setup();
    let alpha_dir = f.workspace.join("alpha").canonicalize().unwrap();
    let pin = cryochamber::lifecycle::ChamberDirPin::capture(&alpha_dir).unwrap();
    let gen = cryochamber::lifecycle::chamber_generation_checked(&alpha_dir).unwrap();

    // Tool visibility matrix:
    let visitor_tools: Vec<String> = tool_definitions(false, false)
        .into_iter()
        .map(|t| t.name)
        .collect();
    assert!(visitor_tools.contains(&"submit_feedback".to_string()));
    assert!(!visitor_tools.contains(&"add_todo".to_string()));
    assert!(!visitor_tools.contains(&"delegate_to_agent".to_string()));

    let owner_tools: Vec<String> = tool_definitions(true, true)
        .into_iter()
        .map(|t| t.name)
        .collect();
    assert!(owner_tools.contains(&"add_todo".to_string()));
    assert!(owner_tools.contains(&"delegate_to_agent".to_string()));
    assert!(!owner_tools.contains(&"submit_feedback".to_string()));

    let call_id = "visitor-call-feedback-001".to_string();
    let make_ctx =
        |is_owner: bool, can_act: bool, auth_role: Role, bearer: String| -> ToolExecCtx {
            ToolExecCtx {
                chamber_id: f.alpha.clone(),
                chamber_dir_pin: Some(pin.clone()),
                chamber_generation: gen.clone(),
                caller_name: "guest-visitor".into(),
                call_id: call_id.clone(),
                is_owner,
                can_act,
                auth_role: Some(auth_role),
                auth_ctx: Some(f.ctx.clone()),
                bearer: Some(bearer),
                delegated_log: Arc::new(Mutex::new(Vec::new())),
                created_todos_log: Arc::new(Mutex::new(Vec::new())),
                mutation_tracker: Arc::new(VoiceMutationTracker::new()),
                project: Arc::new(ProjectContext::load(alpha_dir.clone(), "alpha".into())),
                search: SearchConfig::default(),
                app: f.app.clone(),
            }
        };
    let visitor_role = || Role::Invite {
        name: "guest-visitor".into(),
        chambers: vec![f.alpha.clone()],
        access: InviteAccess::Visitor,
    };
    let tool_ctx = make_ctx(false, false, visitor_role(), f.visitor.clone());

    // Collaborator/Owner dispatcher refuses `submit_feedback`.
    let owner_ctx = make_ctx(true, true, Role::Owner, f.owner.clone());
    let owner_denied = execute_tool(&owner_ctx, "submit_feedback", r#"{"text":"owner"}"#).await;
    assert!(
        owner_denied.output.contains("Permission denied"),
        "can_act caller must not invoke submit_feedback: {}",
        owner_denied.output
    );

    // Oversized text (> MAX_FEEDBACK_TEXT_CHARS) is rejected cleanly before dispatch.
    let huge = "x".repeat(MAX_FEEDBACK_TEXT_CHARS + 10);
    let oversized_out = execute_tool(
        &tool_ctx,
        "submit_feedback",
        &json!({ "text": huge }).to_string(),
    )
    .await;
    assert!(
        oversized_out.output.contains("too long"),
        "oversized voice feedback must be rejected: {}",
        oversized_out.output
    );

    // Normal visitor submission succeeds and writes ONLY feedback.json.
    let outcome = execute_tool(
        &tool_ctx,
        "submit_feedback",
        r#"{"text":"Expose temperature scaling in the plotting script"}"#,
    )
    .await;
    assert!(
        outcome.output.contains("Recorded feedback fb-"),
        "unexpected voice tool output: {}",
        outcome.output
    );
    assert_eq!(outcome.cards.len(), 1);
    assert!(outcome.cards[0].title.starts_with("Feedback (fb-"));

    let stored = FeedbackFile::load_readonly(&alpha_dir);
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].source, FeedbackSource::Voice);
    assert_eq!(stored[0].status, FeedbackStatus::Open);
    assert_eq!(stored[0].author, "guest-visitor");
    assert_eq!(stored[0].call_id.as_deref(), Some(call_id.as_str()));
    assert!(!alpha_dir.join("todo.json").exists());
    assert!(cryochamber::message::read_inbox_readonly(&alpha_dir)
        .unwrap_or_default()
        .is_empty());

    // Finalize the voice call -> both transcript AND outbox summary include the recorded feedback.
    let now = chrono::Local::now().naive_local();
    let record = CallRecord {
        call_id: call_id.clone(),
        chamber_id: f.alpha.clone(),
        chamber_dir: alpha_dir.clone(),
        chamber_dir_pin: Some(pin.clone()),
        chamber_name: "alpha".into(),
        chamber_generation: gen.clone(),
        caller: "guest-visitor".into(),
        started_at: now,
        duration_secs: 30,
        turns: vec![TranscriptTurn {
            speaker: "guest-visitor".into(),
            text: "Please expose temperature scaling in the plotting script.".into(),
            timestamp: now,
        }],
        cited_files: vec![],
        cited_urls: vec![],
        delegated_tasks: vec![],
        created_todos: vec![],
        call_request_id: None,
        call_request_subject: None,
    };
    let summary_id = finalize_call(record, None, f.app.tx.clone())
        .await
        .unwrap()
        .expect("call summary must be published");
    assert!(!summary_id.is_empty());

    let outbox_msgs = cryochamber::chamber_status::messages(&alpha_dir);
    assert_eq!(outbox_msgs.len(), 1);
    assert!(
        outbox_msgs[0].body.contains("Feedback recorded for owner")
            && outbox_msgs[0]
                .body
                .contains("Expose temperature scaling in the plotting script"),
        "call summary must mention recorded feedback: {}",
        outbox_msgs[0].body
    );

    // Token revoked WHILE the blocking worker waits on `.reset.lock` MUST be
    // refused at commit time (no write to feedback.json!).
    let reset_lock =
        cryochamber::lifecycle::chamber_reset_lock(&alpha_dir).expect("acquire reset lock");
    let ctx_for_task = make_ctx(false, false, visitor_role(), f.visitor.clone());
    let handle = tokio::spawn(async move {
        execute_tool(
            &ctx_for_task,
            "submit_feedback",
            r#"{"text":"revoked while waiting on lock"}"#,
        )
        .await
    });
    tokio::time::sleep(std::time::Duration::from_millis(80)).await;
    f.ctx.mutate(|tf| Ok(tf.revoke("guest-visitor"))).unwrap();
    drop(reset_lock);
    let late_out = handle.await.unwrap();
    assert!(
        late_out.output.contains("Permission denied"),
        "revocation during lock wait must refuse commit: {}",
        late_out.output
    );
    assert_eq!(
        FeedbackFile::load_readonly(&alpha_dir).len(),
        1,
        "revoked submission must not persist"
    );
}

#[tokio::test]
async fn visitor_feedback_rate_limit_and_etag_304() {
    let f = setup();
    let alpha_uri = format!("/api/chambers/{}/feedback", f.alpha);
    let beta_uri = format!("/api/chambers/{}/feedback", f.beta);

    // Exhaust the visitor's write burst (5 allowed, 6th returns 429 + Retry-After).
    for i in 0..5 {
        let (st, body) = send_req(
            &f.router,
            "POST",
            &alpha_uri,
            Some(&f.visitor),
            Some(json!({ "text": format!("feedback #{i}") })),
        )
        .await;
        assert_eq!(st, StatusCode::CREATED, "burst #{i}: {body}");
    }
    let req6 = Request::builder()
        .method("POST")
        .uri(&alpha_uri)
        .header("host", "127.0.0.1:8765")
        .header("x-cryo-csrf", "1")
        .header("authorization", format!("Bearer {}", f.visitor))
        .header("content-type", "application/json")
        .body(Body::from(json!({ "text": "burst overflow" }).to_string()))
        .unwrap();
    let resp6 = f.router.clone().oneshot(req6).await.unwrap();
    assert_eq!(resp6.status(), StatusCode::TOO_MANY_REQUESTS);
    assert!(
        resp6
            .headers()
            .get(axum::http::header::RETRY_AFTER)
            .is_some(),
        "429 response must include Retry-After"
    );

    // Out-of-scope chamber still returns 404 (not 429) even when bucket is spent.
    let (st_beta, _) = send_req(
        &f.router,
        "POST",
        &beta_uri,
        Some(&f.visitor),
        Some(json!({ "text": "probe beta" })),
    )
    .await;
    assert_eq!(st_beta, StatusCode::NOT_FOUND);

    // Owner GET /feedback emits ETag and honors If-None-Match -> 304.
    let get1 = Request::builder()
        .method("GET")
        .uri(&alpha_uri)
        .header("host", "127.0.0.1:8765")
        .header("authorization", format!("Bearer {}", f.owner))
        .body(Body::empty())
        .unwrap();
    let resp1 = f.router.clone().oneshot(get1).await.unwrap();
    assert_eq!(resp1.status(), StatusCode::OK);
    let etag = resp1
        .headers()
        .get(axum::http::header::ETAG)
        .expect("ETag header present")
        .to_str()
        .unwrap()
        .to_string();

    let get2 = Request::builder()
        .method("GET")
        .uri(&alpha_uri)
        .header("host", "127.0.0.1:8765")
        .header("authorization", format!("Bearer {}", f.owner))
        .header("if-none-match", &etag)
        .body(Body::empty())
        .unwrap();
    let resp2 = f.router.clone().oneshot(get2).await.unwrap();
    assert_eq!(resp2.status(), StatusCode::NOT_MODIFIED);
}
