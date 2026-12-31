//! End-to-end integration tests for Cryohub v2 (Stage 3 + Stage 4):
//! - SQLite + Supervisor HTTP routes (chambers, instructions, messages pagination,
//!   lifecycle, uploads/downloads under `attachments/`, push, tokens)
//! - Zero-latency EventBus → SSE bridge, guest scope isolation & live revocation
//! - Atomic visitor feedback submit / promote-to-TODO / dismiss & open counts
//! - Outbound call HTTP lifecycle, expired ticket reservation release & voice tools
//! - `cryohub ch` CLI end-to-end over `hub.sock` including `$PWD` auto-resolution

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::{to_bytes, Body};
use axum::http::{Method, Request, StatusCode};
use serde_json::{json, Value};
use tempfile::TempDir;
use tower::ServiceExt;

use cryochamber::call_request::{CallRequestStatus, CallUrgency};
use cryochamber::db::Db;
use cryochamber::hub::auth::AuthCtx;
use cryochamber::hub::config::HubConfig;
use cryochamber::hub::ipc::HubIpcServer;
use cryochamber::hub::voice::config::{SearchConfig, VoiceConfig};
use cryochamber::hub::voice::context::ProjectContext;
use cryochamber::hub::voice::provider::{
    BoxFuture, ProviderCommand, ProviderEvent, ProviderHandle, VoiceProviderFactory,
    VoiceSessionParams,
};
use cryochamber::hub::voice::tools::{execute_tool, ToolExecCtx, VoiceMutationTracker};
use cryochamber::hub::{build_router_public_with_config, AppState};
use cryochamber::supervisor::{Supervisor, SupervisorConfig};

struct DummyVoiceFactory;

impl VoiceProviderFactory for DummyVoiceFactory {
    fn name(&self) -> &'static str {
        "dummy"
    }

    fn connect(
        &self,
        _params: VoiceSessionParams,
    ) -> BoxFuture<'_, anyhow::Result<ProviderHandle>> {
        Box::pin(async {
            let (cmd_tx, mut cmd_rx) = tokio::sync::mpsc::channel::<ProviderCommand>(8);
            let (ev_tx, event_rx) = tokio::sync::mpsc::channel::<ProviderEvent>(8);
            tokio::spawn(async move {
                let _ = ev_tx
                    .send(ProviderEvent::Ready {
                        session_id: Some("dummy".to_string()),
                    })
                    .await;
                let _keep_open = ev_tx;
                while let Some(cmd) = cmd_rx.recv().await {
                    if matches!(cmd, ProviderCommand::Close) {
                        break;
                    }
                }
            });
            Ok(ProviderHandle {
                cmd_tx,
                event_rx,
                shutdown: None,
            })
        })
    }
}

struct V2TestHarness {
    _tmp: TempDir,
    cryo_home: PathBuf,
    hub_sock: PathBuf,
    db: Arc<Db>,
    supervisor: Arc<Supervisor>,
    app: Arc<AppState>,
    auth_ctx: Arc<AuthCtx>,
    owner_token: String,
    router: axum::Router,
    ipc: Option<HubIpcServer>,
}

impl V2TestHarness {
    fn new(with_voice: bool) -> Self {
        Self::new_with_worker_agents(
            with_voice,
            Arc::new(cryochamber::hub::agents::WorkerAgentHub::disabled()),
        )
    }

    fn new_with_worker_agents(
        with_voice: bool,
        worker_agents: Arc<cryochamber::hub::agents::WorkerAgentHub>,
    ) -> Self {
        let tmp = TempDir::new().expect("tempdir");
        let cryo_home = tmp.path().join("cryo-home");
        std::fs::create_dir_all(&cryo_home).unwrap();
        let db_path = cryo_home.join("cryohub.db");
        let hub_sock = cryo_home.join("hub.sock");
        let db = Arc::new(Db::open(&db_path).expect("open db"));
        let owner_token = db.ensure_owner_token().expect("owner token");

        let mock_bin_dir = PathBuf::from(env!("CARGO_BIN_EXE_cryo-agent"))
            .parent()
            .unwrap()
            .to_path_buf();
        let sup_cfg = SupervisorConfig {
            extra_bin_dir: Some(mock_bin_dir),
            worker_agents,
            ..Default::default()
        };
        let supervisor = Arc::new(
            Supervisor::new(
                Arc::clone(&db),
                cryo_home.clone(),
                hub_sock.clone(),
                sup_cfg,
            )
            .expect("supervisor"),
        );

        let hub_cfg = HubConfig {
            chamber_root: cryo_home.join("chambers"),
            default_agent: mock_agent_cmd(),
            public: true,
            ..Default::default()
        };

        let mut app_state = AppState::from_v2(Arc::clone(&db), Arc::clone(&supervisor), &hub_cfg);
        if with_voice {
            let voice_cfg = VoiceConfig {
                provider: "dummy".into(),
                ..Default::default()
            };
            let voice = Arc::new(cryochamber::hub::voice::VoiceHub::with_factory(
                Arc::new(DummyVoiceFactory),
                voice_cfg,
            ));
            if let Some(ref v2) = app_state.v2 {
                voice.attach_v2(v2);
            }
            app_state.voice = voice;
        }
        let app = Arc::new(app_state);
        let auth_ctx = AuthCtx::from_db(Arc::clone(&db));
        let router =
            build_router_public_with_config(Arc::clone(&app), Arc::clone(&auth_ctx), hub_cfg);

        Self {
            _tmp: tmp,
            cryo_home,
            hub_sock,
            db,
            supervisor,
            app,
            auth_ctx,
            owner_token,
            router,
            ipc: None,
        }
    }

    fn start_ipc(&mut self) {
        let server =
            HubIpcServer::start(self.hub_sock.clone(), Arc::clone(&self.supervisor)).unwrap();
        self.ipc = Some(server);
    }

    async fn shutdown(mut self) {
        if let Some(ipc) = self.ipc.take() {
            ipc.shutdown().await;
        }
        self.supervisor.shutdown_all().await;
    }

    async fn req_json(
        &self,
        method: Method,
        uri: &str,
        token: &str,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let mut builder = Request::builder()
            .method(method.clone())
            .uri(uri)
            .header("host", "127.0.0.1:8765")
            .header("authorization", format!("Bearer {token}"));
        if method != Method::GET && method != Method::HEAD {
            builder = builder.header("x-cryo-csrf", "1");
        }
        let req = match body {
            Some(v) => builder
                .header("content-type", "application/json")
                .body(Body::from(v.to_string()))
                .unwrap(),
            None => builder.body(Body::empty()).unwrap(),
        };
        let resp = self.router.clone().oneshot(req).await.unwrap();
        let status = resp.status();
        let bytes = to_bytes(resp.into_body(), 10 * 1024 * 1024).await.unwrap();
        let json = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        (status, json)
    }

    async fn req_bytes(&self, method: Method, uri: &str, token: &str) -> (StatusCode, Vec<u8>) {
        let req = Request::builder()
            .method(method)
            .uri(uri)
            .header("host", "127.0.0.1:8765")
            .header("authorization", format!("Bearer {token}"))
            .body(Body::empty())
            .unwrap();
        let resp = self.router.clone().oneshot(req).await.unwrap();
        let status = resp.status();
        let bytes = to_bytes(resp.into_body(), 10 * 1024 * 1024).await.unwrap();
        (status, bytes.to_vec())
    }
}

fn mock_agent_cmd() -> String {
    let bin = env!("CARGO_BIN_EXE_cryo-mock");
    format!("\"{bin}\"")
}

fn write_mock_scenario(chamber_dir: &Path, toml: &str) {
    std::fs::write(chamber_dir.join("scenario.toml"), toml).unwrap();
}

#[tokio::test]
async fn v2_http_chamber_lifecycle_instructions_uploads_and_pagination() {
    let mut h = V2TestHarness::new(false);
    h.start_ipc();

    // 1. whoami
    let (st, who) = h
        .req_json(Method::GET, "/api/whoami", &h.owner_token, None)
        .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(who["role"], "owner");

    // 2. Create chamber via HTTP
    let (st, created) = h
        .req_json(
            Method::POST,
            "/api/chambers/new",
            &h.owner_token,
            Some(json!({ "name": "alpha", "start": false })),
        )
        .await;
    assert_eq!(st, StatusCode::CREATED, "created={created}");
    assert_eq!(created["id"], "alpha");
    assert_eq!(created["started"], false);

    // 3. List chambers
    let (st, list) = h
        .req_json(Method::GET, "/api/chambers", &h.owner_token, None)
        .await;
    assert_eq!(st, StatusCode::OK);
    let arr = list.as_array().unwrap();
    assert_eq!(arr.len(), 1);
    assert_eq!(arr[0]["id"], "alpha");
    assert_eq!(arr[0]["open_feedback_count"], 0);
    assert_eq!(arr[0]["running"], false);

    // 4. Instructions GET/PUT and legacy POST /plan alias
    let (st, put_res) = h
        .req_json(
            Method::PUT,
            "/api/chambers/alpha/instructions",
            &h.owner_token,
            Some(json!({ "content": "# Mission\r\nShip v2" })),
        )
        .await;
    assert_eq!(st, StatusCode::OK, "put={put_res}");
    let (st, got_inst) = h
        .req_json(
            Method::GET,
            "/api/chambers/alpha/instructions",
            &h.owner_token,
            None,
        )
        .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(got_inst["content"], "# Mission\nShip v2\n");
    assert!(got_inst["html"].as_str().unwrap().contains("Mission"));

    let (st, _) = h
        .req_json(
            Method::POST,
            "/api/chambers/alpha/plan",
            &h.owner_token,
            Some(json!({ "content": "# Updated via alias" })),
        )
        .await;
    assert_eq!(st, StatusCode::OK);
    let (st, status_json) = h
        .req_json(
            Method::GET,
            "/api/chambers/alpha/status",
            &h.owner_token,
            None,
        )
        .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(status_json["instructions_content"], "# Updated via alias\n");
    assert_eq!(status_json["plan_content"], "# Updated via alias\n");
    assert_eq!(status_json["managed_by_hub"], true);

    // 5. Update project_dirs + agent
    let extra_proj = h._tmp.path().join("proj-a");
    std::fs::create_dir_all(&extra_proj).unwrap();
    let (st, pd) = h
        .req_json(
            Method::POST,
            "/api/chambers/alpha/project-dirs",
            &h.owner_token,
            Some(json!({ "project_dirs": [extra_proj.to_string_lossy()] })),
        )
        .await;
    assert_eq!(st, StatusCode::OK, "pd={pd}");
    let (st, _) = h
        .req_json(
            Method::POST,
            "/api/chambers/alpha/project-dirs",
            &h.owner_token,
            Some(json!({ "project_dirs": ["relative/bad"] })),
        )
        .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    // 6. Multipart upload → stored under `<chamber>/attachments/`
    let boundary = "----cryo-test-boundary";
    let multipart_body = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"note.txt\"\r\nContent-Type: text/plain\r\n\r\nhello attachment\r\n--{boundary}--\r\n"
    );
    let req = Request::builder()
        .method(Method::POST)
        .uri("/api/chambers/alpha/uploads")
        .header("host", "127.0.0.1:8765")
        .header("authorization", format!("Bearer {}", h.owner_token))
        .header("x-cryo-csrf", "1")
        .header(
            "content-type",
            format!("multipart/form-data; boundary={boundary}"),
        )
        .body(Body::from(multipart_body))
        .unwrap();
    let resp = h.router.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let upload_json: Value =
        serde_json::from_slice(&to_bytes(resp.into_body(), 10 * 1024 * 1024).await.unwrap())
            .unwrap();
    let stored = upload_json["name"].as_str().unwrap();
    let ch = h.db.resolve_chamber("alpha").unwrap().unwrap();
    assert!(ch.dir_path.join("attachments").join(stored).is_file());

    let (st, dl_bytes) = h
        .req_bytes(
            Method::GET,
            &format!("/api/chambers/alpha/files/{stored}"),
            &h.owner_token,
        )
        .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(dl_bytes, b"hello attachment");

    let (st, _) = h
        .req_bytes(
            Method::GET,
            "/api/chambers/alpha/file?path=AGENTS.md",
            &h.owner_token,
        )
        .await;
    assert_eq!(st, StatusCode::NOT_FOUND);

    // 6b. Oversized AGENTS.md must fail closed (413 on GET /instructions, instructions_editable=false on /status)
    let agents_path = ch.dir_path.join("AGENTS.md");
    std::fs::write(&agents_path, "x".repeat(1024 * 1024 + 32)).unwrap();
    let (st, over_instr) = h
        .req_json(
            Method::GET,
            "/api/chambers/alpha/instructions",
            &h.owner_token,
            None,
        )
        .await;
    assert_eq!(st, StatusCode::PAYLOAD_TOO_LARGE, "over_instr={over_instr}");
    let (st, over_status) = h
        .req_json(
            Method::GET,
            "/api/chambers/alpha/status",
            &h.owner_token,
            None,
        )
        .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(over_status["instructions_editable"], false);
    assert!(over_status["instructions_error"].as_str().is_some());
    assert_eq!(over_status["instructions_content"], "");
    // Restore valid instructions before running worker.
    let (st, _) = h
        .req_json(
            Method::PUT,
            "/api/chambers/alpha/instructions",
            &h.owner_token,
            Some(json!({ "content": "# Alpha Brief\n\nFollow instructions.\n" })),
        )
        .await;
    assert_eq!(st, StatusCode::OK);

    // 7. Start live chamber with cryo-mock, send message, verify worker reply & keyset pagination
    write_mock_scenario(
        &ch.dir_path,
        r#"
[[actions]]
kind = "receive"

[[actions]]
kind = "send"
message = "Ack from mock worker!"

[[actions]]
kind = "todo_add"
text = "Follow-up task"
at = "+1h"

[[actions]]
kind = "hibernate"
summary = "Handled inbound message"
linger = 0
"#,
    );
    let (st, start_res) = h
        .req_json(
            Method::POST,
            "/api/chambers/alpha/start",
            &h.owner_token,
            None,
        )
        .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(start_res["ok"], true, "start={start_res}");

    let (st, send_res) = h
        .req_json(
            Method::POST,
            "/api/chambers/alpha/send",
            &h.owner_token,
            Some(json!({ "body": "Please reply!" })),
        )
        .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(send_res["ok"], true);

    // Wait for mock worker to post its outbox reply into SQLite
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let (_, msgs) = h
            .req_json(
                Method::GET,
                "/api/chambers/alpha/messages",
                &h.owner_token,
                None,
            )
            .await;
        let arr = msgs.as_array().unwrap();
        if arr
            .iter()
            .any(|m| m["body"].as_str() == Some("Ack from mock worker!"))
        {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for mock worker reply; messages={msgs}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    // Keyset pagination with `?limit=1`
    let (st, page1) = h
        .req_json(
            Method::GET,
            "/api/chambers/alpha/messages?limit=1",
            &h.owner_token,
            None,
        )
        .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(page1["messages"].as_array().unwrap().len(), 1);
    let next_cursor = page1["next"].as_str().expect("next cursor").to_string();
    let (st, page2) = h
        .req_json(
            Method::GET,
            &format!("/api/chambers/alpha/messages?limit=1&before={next_cursor}"),
            &h.owner_token,
            None,
        )
        .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(page2["messages"].as_array().unwrap().len(), 1);
    assert_ne!(page1["messages"][0]["id"], page2["messages"][0]["id"]);

    // Verify TODO was recorded in SQLite and returned via HTTP (poll briefly
    // because the mock worker executes `todo add` right after `send`).
    let todo_deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let (st, todos) = h
            .req_json(
                Method::GET,
                "/api/chambers/alpha/todos",
                &h.owner_token,
                None,
            )
            .await;
        assert_eq!(st, StatusCode::OK);
        if todos
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["text"] == "Follow-up task")
        {
            break;
        }
        assert!(
            tokio::time::Instant::now() < todo_deadline,
            "timed out waiting for mock worker TODO; todos={todos}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    // 8. Stop → Archive → Start refused → Unarchive → Reset → Delete
    let (_, stop_res) = h
        .req_json(
            Method::POST,
            "/api/chambers/alpha/stop",
            &h.owner_token,
            None,
        )
        .await;
    assert_eq!(stop_res["ok"], true);

    let (_, arch_res) = h
        .req_json(
            Method::POST,
            "/api/chambers/alpha/archive",
            &h.owner_token,
            None,
        )
        .await;
    assert_eq!(arch_res["ok"], true);

    let (_, start_archived) = h
        .req_json(
            Method::POST,
            "/api/chambers/alpha/start",
            &h.owner_token,
            None,
        )
        .await;
    assert_eq!(start_archived["ok"], false);

    let (_, unarch_res) = h
        .req_json(
            Method::POST,
            "/api/chambers/alpha/unarchive",
            &h.owner_token,
            None,
        )
        .await;
    assert_eq!(unarch_res["ok"], true);

    let (_, reset_res) = h
        .req_json(
            Method::POST,
            "/api/chambers/alpha/reset",
            &h.owner_token,
            None,
        )
        .await;
    assert_eq!(reset_res["ok"], true);
    let (_, after_reset) = h
        .req_json(
            Method::GET,
            "/api/chambers/alpha/messages",
            &h.owner_token,
            None,
        )
        .await;
    assert_eq!(after_reset.as_array().unwrap().len(), 0);

    let (_, del_res) = h
        .req_json(
            Method::POST,
            "/api/chambers/alpha/delete",
            &h.owner_token,
            None,
        )
        .await;
    assert_eq!(del_res["ok"], true);
    assert!(!ch.dir_path.exists());

    h.shutdown().await;
}

#[tokio::test]
async fn v2_atomic_feedback_promote_dismiss_and_guest_isolation() {
    let h = V2TestHarness::new(false);

    let (st, _) = h
        .req_json(
            Method::POST,
            "/api/chambers/new",
            &h.owner_token,
            Some(json!({ "name": "alpha", "start": false })),
        )
        .await;
    assert_eq!(st, StatusCode::CREATED);
    let (st, _) = h
        .req_json(
            Method::POST,
            "/api/chambers/new",
            &h.owner_token,
            Some(json!({ "name": "beta", "start": false })),
        )
        .await;
    assert_eq!(st, StatusCode::CREATED);

    // Create a visitor invite scoped ONLY to alpha
    let (st, tok_res) = h
        .req_json(
            Method::POST,
            "/api/tokens",
            &h.owner_token,
            Some(json!({
                "name": "alice",
                "chambers": ["alpha"],
                "access": "visitor"
            })),
        )
        .await;
    assert_eq!(st, StatusCode::OK, "tok={tok_res}");
    let visitor_tok = tok_res["token"].as_str().unwrap().to_string();

    // Visitor cannot probe beta (404), read internal messages of alpha (403), or send messages (403)
    let (st, _) = h
        .req_json(
            Method::GET,
            "/api/chambers/beta/messages",
            &visitor_tok,
            None,
        )
        .await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    let (st, _) = h
        .req_json(
            Method::GET,
            "/api/chambers/alpha/messages",
            &visitor_tok,
            None,
        )
        .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    let (st, _) = h
        .req_json(
            Method::POST,
            "/api/chambers/alpha/send",
            &visitor_tok,
            Some(json!({ "body": "blocked" })),
        )
        .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // Visitor submits feedback #1 & #2
    let (st, fb1) = h
        .req_json(
            Method::POST,
            "/api/chambers/alpha/feedback",
            &visitor_tok,
            Some(json!({ "text": "Please export CSV plots" })),
        )
        .await;
    assert_eq!(st, StatusCode::CREATED, "fb1={fb1}");
    let fb1_id = fb1["item"]["id"].as_str().unwrap().to_string();
    assert_eq!(fb1["item"]["author"], "alice");

    let (st, fb2) = h
        .req_json(
            Method::POST,
            "/api/chambers/alpha/feedback",
            &visitor_tok,
            Some(json!({ "text": "Typo on page 3" })),
        )
        .await;
    assert_eq!(st, StatusCode::CREATED);
    let fb2_id = fb2["item"]["id"].as_str().unwrap().to_string();

    // Owner sees open_feedback_count == 2; visitor sees 0 & only alpha
    let (_, owner_list) = h
        .req_json(Method::GET, "/api/chambers", &h.owner_token, None)
        .await;
    let alpha_owner = owner_list
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["id"] == "alpha")
        .unwrap();
    assert_eq!(alpha_owner["open_feedback_count"], 2);

    let (_, guest_list) = h
        .req_json(Method::GET, "/api/chambers", &visitor_tok, None)
        .await;
    assert_eq!(guest_list.as_array().unwrap().len(), 1);
    assert_eq!(guest_list[0]["id"], "alpha");
    assert_eq!(guest_list[0]["open_feedback_count"], 0);
    assert!(
        guest_list[0]["last_message_preview"].is_null(),
        "Discuss visitor must not see internal dev message previews: {}",
        guest_list[0]
    );

    // Visitor cannot read GET /feedback (owner-only)
    let (st, _) = h
        .req_json(
            Method::GET,
            "/api/chambers/alpha/feedback",
            &visitor_tok,
            None,
        )
        .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // Owner promotes fb1 atomically → TODO created + feedback promoted
    let (st, promoted) = h
        .req_json(
            Method::POST,
            &format!("/api/chambers/alpha/feedback/{fb1_id}/promote"),
            &h.owner_token,
            Some(json!({ "at": "+2 hours" })),
        )
        .await;
    assert_eq!(st, StatusCode::OK, "promoted={promoted}");
    assert_eq!(promoted["item"]["status"], "promoted");
    let todo_seq = promoted["todo_id"].as_u64().unwrap();
    assert_eq!(todo_seq, 1);

    // Double-promoting returns 409 Conflict
    let (st, _) = h
        .req_json(
            Method::POST,
            &format!("/api/chambers/alpha/feedback/{fb1_id}/promote"),
            &h.owner_token,
            None,
        )
        .await;
    assert_eq!(st, StatusCode::CONFLICT);

    // Owner dismisses fb2
    let (st, dismissed) = h
        .req_json(
            Method::POST,
            &format!("/api/chambers/alpha/feedback/{fb2_id}/dismiss"),
            &h.owner_token,
            None,
        )
        .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(dismissed["item"]["status"], "dismissed");

    // Revoking visitor immediately blocks further feedback submissions
    let (st, _) = h
        .req_json(
            Method::POST,
            "/api/tokens/alice/revoke",
            &h.owner_token,
            None,
        )
        .await;
    assert_eq!(st, StatusCode::OK);
    let (st, _) = h
        .req_json(
            Method::POST,
            "/api/chambers/alpha/feedback",
            &visitor_tok,
            Some(json!({ "text": "after revoke" })),
        )
        .await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);

    h.shutdown().await;
}

#[tokio::test]
async fn v2_sse_bridge_routes_events_and_filters_guest_private_cards() {
    let h = V2TestHarness::new(false);
    let (_, _) = h
        .req_json(
            Method::POST,
            "/api/chambers/new",
            &h.owner_token,
            Some(json!({ "name": "alpha", "start": false })),
        )
        .await;
    let (_, _) = h
        .req_json(
            Method::POST,
            "/api/chambers/new",
            &h.owner_token,
            Some(json!({ "name": "beta", "start": false })),
        )
        .await;
    let (_, tok) = h
        .req_json(
            Method::POST,
            "/api/tokens",
            &h.owner_token,
            Some(json!({
                "name": "bob",
                "chambers": ["alpha"],
                "access": "collaborator"
            })),
        )
        .await;
    let collab_tok = tok["token"].as_str().unwrap().to_string();

    let (_, vtok) = h
        .req_json(
            Method::POST,
            "/api/tokens",
            &h.owner_token,
            Some(json!({
                "name": "carol",
                "chambers": ["alpha"],
                "access": "visitor"
            })),
        )
        .await;
    let visitor_tok = vtok["token"].as_str().unwrap().to_string();

    // Subscribe directly to app.tx to verify HubEvent → SseEvent translation
    let mut sse_rx = h.app.tx.subscribe();

    // Send a message into alpha via supervisor → SSE bridge emits NewMessage
    let _ = h
        .supervisor
        .send_inbound_message("alpha", "owner", "SSE hello", None)
        .await
        .unwrap();

    let got_msg = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if let Ok(cryochamber::hub::SseEvent::NewMessage {
                chamber_id, body, ..
            }) = sse_rx.recv().await
            {
                if chamber_id == "alpha" && body == "SSE hello" {
                    return true;
                }
            }
        }
    })
    .await
    .unwrap_or(false);
    assert!(
        got_msg,
        "HubEvent::MessageAdded should emit SseEvent::NewMessage"
    );

    // Create a ringing call request in alpha → guest GET /messages hides call_request card
    let now = chrono::Local::now().naive_local();
    let (call, _) =
        h.db.create_call_request_with_card(
            "alpha",
            None,
            "Need deployment approval",
            "Ready to deploy release v0.6.0",
            &[],
            CallUrgency::Urgent,
            120,
            0,
            now,
        )
        .unwrap();
    h.supervisor
        .events()
        .emit(cryochamber::supervisor::HubEvent::CallRequestChanged {
            chamber_id: "alpha".into(),
            call_id: call.id.clone(),
            status: CallRequestStatus::Ringing,
        });

    let got_ring = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if let Ok(cryochamber::hub::SseEvent::CallRing {
                chamber_id,
                request_id,
                ..
            }) = sse_rx.recv().await
            {
                if chamber_id == "alpha" && request_id == call.id {
                    return true;
                }
            }
        }
    })
    .await
    .unwrap_or(false);
    assert!(got_ring, "CallRequestChanged(Ringing) should emit CallRing");

    let (_, owner_msgs) = h
        .req_json(
            Method::GET,
            "/api/chambers/alpha/messages",
            &h.owner_token,
            None,
        )
        .await;
    assert!(owner_msgs
        .as_array()
        .unwrap()
        .iter()
        .any(|m| m["kind"] == "call_request"));

    let (collab_st, collab_msgs) = h
        .req_json(
            Method::GET,
            "/api/chambers/alpha/messages",
            &collab_tok,
            None,
        )
        .await;
    assert_eq!(collab_st, StatusCode::OK);
    assert!(
        !collab_msgs
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["kind"] == "call_request"),
        "collaborator must never receive owner-only call_request cards"
    );

    // Discuss Visitor is blocked from reading dev messages altogether (403) and
    // sees no dev preview on GET /api/chambers.
    let (vis_st, _) = h
        .req_json(
            Method::GET,
            "/api/chambers/alpha/messages",
            &visitor_tok,
            None,
        )
        .await;
    assert_eq!(vis_st, StatusCode::FORBIDDEN);
    let (_, vis_chambers) = h
        .req_json(Method::GET, "/api/chambers", &visitor_tok, None)
        .await;
    assert!(vis_chambers[0]["last_message_preview"].is_null());

    // Verify real HTTP SSE stream drops NewMessage for Discuss Visitor while
    // still delivering StatusChange.
    let sse_resp = h
        .router
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/api/events")
                .header("authorization", format!("Bearer {visitor_tok}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(sse_resp.status(), StatusCode::OK);
    let _ = h.app.tx.send(cryochamber::hub::SseEvent::NewMessage {
        chamber_id: "alpha".into(),
        id: "m-secret".into(),
        direction: "outbox".into(),
        from: "owner".into(),
        subject: String::new(),
        body: "INTERNAL_DEV_SECRET_SSE".into(),
        timestamp: "2026-12-22T00:00:00".into(),
        is_question: false,
        thread_id: None,
        shared_from: None,
        kind: None,
        call_meta: None,
        call_request: None,
    });
    let _ = h.app.tx.send(cryochamber::hub::SseEvent::StatusChange {
        chamber_id: "alpha".into(),
    });
    use futures_util::StreamExt as _;
    let mut sse_stream = sse_resp.into_body().into_data_stream();
    let chunk = tokio::time::timeout(Duration::from_secs(3), sse_stream.next())
        .await
        .expect("visitor SSE should receive StatusChange")
        .expect("sse chunk")
        .expect("valid data chunk");
    let text = String::from_utf8_lossy(&chunk).into_owned();
    assert!(
        text.contains("event: status"),
        "expected status event for visitor, got: {text}"
    );
    assert!(
        !text.contains("INTERNAL_DEV_SECRET_SSE"),
        "visitor SSE stream must NEVER leak NewMessage bodies: {text}"
    );

    h.shutdown().await;
}

#[tokio::test]
async fn v2_outbound_call_http_ticket_release_voice_tools_and_guest_blocklist() {
    let h = V2TestHarness::new(true);
    let (_, _) = h
        .req_json(
            Method::POST,
            "/api/chambers/new",
            &h.owner_token,
            Some(json!({ "name": "alpha", "start": false })),
        )
        .await;
    let (_, _) = h
        .req_json(
            Method::PUT,
            "/api/chambers/alpha/instructions",
            &h.owner_token,
            Some(json!({ "content": "SECRET_OWNER_INSTRUCTIONS" })),
        )
        .await;
    let (_, tok) = h
        .req_json(
            Method::POST,
            "/api/tokens",
            &h.owner_token,
            Some(json!({
                "name": "guest1",
                "chambers": ["alpha"],
                "access": "visitor"
            })),
        )
        .await;
    let guest_tok = tok["token"].as_str().unwrap().to_string();

    // 1. Create ringing call → GET /api/calls/ringing returns it
    let now = chrono::Local::now().naive_local();
    let (call, _) =
        h.db.create_call_request_with_card(
            "alpha",
            None,
            "Review results",
            "Benchmark finished",
            &[],
            CallUrgency::Normal,
            180,
            0,
            now,
        )
        .unwrap();

    let (st, ringing) = h
        .req_json(Method::GET, "/api/calls/ringing", &h.owner_token, None)
        .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(ringing["calls"].as_array().unwrap().len(), 1);
    assert_eq!(ringing["calls"][0]["request_id"], call.id);

    // 2. Reserve via POST /voice/ticket → DB transitions to Claimed; second reserve 409s
    let (st, ticket_res) = h
        .req_json(
            Method::POST,
            "/api/chambers/alpha/voice/ticket",
            &h.owner_token,
            Some(json!({ "call_request_id": call.id })),
        )
        .await;
    assert_eq!(st, StatusCode::OK, "ticket={ticket_res}");
    let ticket_str = ticket_res["ticket"].as_str().unwrap().to_string();
    let rec = h.db.get_call_request("alpha", &call.id).unwrap().unwrap();
    assert_eq!(rec.status, CallRequestStatus::Claimed);
    assert!(!rec.committed);

    let (st, _) = h
        .req_json(
            Method::POST,
            "/api/chambers/alpha/voice/ticket",
            &h.owner_token,
            Some(json!({ "call_request_id": call.id })),
        )
        .await;
    assert_eq!(st, StatusCode::CONFLICT);

    // 3. Expire un-upgraded ticket → reservation auto-releases back to Ringing
    h.app.voice.expire_ticket_for_test(&ticket_str);
    let _ = h.app.voice.take_ticket(&ticket_str, "alpha");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    loop {
        let cur = h.db.get_call_request("alpha", &call.id).unwrap().unwrap();
        if cur.status == CallRequestStatus::Ringing {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "expired v2 ticket did not release call reservation"
        );
        tokio::time::sleep(Duration::from_millis(30)).await;
    }

    // 4. Decline → inbox notice created; Dismiss → clears missed flag
    let (st, _) = h
        .req_json(
            Method::POST,
            &format!("/api/chambers/alpha/calls/requests/{}/decline", call.id),
            &h.owner_token,
            None,
        )
        .await;
    assert_eq!(st, StatusCode::OK);
    let rec = h.db.get_call_request("alpha", &call.id).unwrap().unwrap();
    assert_eq!(rec.status, CallRequestStatus::Declined);
    assert!(rec.unanswered_notified);

    let (st, _) = h
        .req_json(
            Method::POST,
            &format!("/api/chambers/alpha/calls/requests/{}/dismiss", call.id),
            &h.owner_token,
            None,
        )
        .await;
    assert_eq!(st, StatusCode::OK);
    let rec = h.db.get_call_request("alpha", &call.id).unwrap().unwrap();
    assert!(rec.dismissed);

    // 5. Voice tools against v2 DB + Guest blocklist on overlapping project_dir
    let ch = h.db.resolve_chamber("alpha").unwrap().unwrap();
    std::fs::write(ch.dir_path.join("agent.log"), "INTERNAL_LOG_LINE").unwrap();

    // Owner context + tools
    let owner_project = Arc::new(
        ProjectContext::with_project_dirs(
            ch.dir_path.clone(),
            ch.name.clone(),
            vec![ch.dir_path.clone()],
        )
        .with_owner_access(true),
    );
    let hot_owner = owner_project.build_hot_brief_v2(&h.db, "alpha", true, true);
    assert!(hot_owner.contains("SECRET_OWNER_INSTRUCTIONS"));

    let owner_ctx = ToolExecCtx {
        chamber_id: "alpha".into(),
        chamber_dir_pin: None,
        chamber_generation: ch.generation.to_string(),
        caller_name: "owner".into(),
        call_id: "call-owner-1".into(),
        is_owner: true,
        can_act: true,
        auth_role: Some(cryochamber::hub::tokens::Role::Owner),
        auth_ctx: Some(Arc::clone(&h.auth_ctx)),
        bearer: Some(h.owner_token.clone()),
        created_todos_log: Arc::new(Mutex::new(Vec::new())),
        mutation_tracker: Arc::new(VoiceMutationTracker::new()),
        project: owner_project,
        search: SearchConfig::default(),
        app: Arc::clone(&h.app),
    };
    let todo_out = execute_tool(
        &owner_ctx,
        "add_todo",
        &json!({ "text": "Check nightly run", "at": "+1 hours" }).to_string(),
    )
    .await;
    assert!(
        todo_out.output.contains("TODO #1"),
        "out={}",
        todo_out.output
    );
    assert_eq!(h.db.list_todos("alpha").unwrap().len(), 1);

    let ctx_out = execute_tool(
        &owner_ctx,
        "read_chamber_context",
        &json!({ "kind": "plan" }).to_string(),
    )
    .await;
    assert!(ctx_out.output.contains("SECRET_OWNER_INSTRUCTIONS"));

    // Owner immediate `add_todo` (omitting `at` or passing `"now"`) queues immediately.
    let now_out = execute_tool(
        &owner_ctx,
        "add_todo",
        &json!({ "text": "Fix flaky test and ring owner via cryo-agent call", "at": "now" })
            .to_string(),
    )
    .await;
    assert!(
        now_out.output.contains("TODO #2"),
        "expected immediate TODO #2, got: {}",
        now_out.output
    );
    assert_eq!(h.db.list_todos("alpha").unwrap().len(), 2);

    // Guest (Discuss Visitor) context + blocklist (including attachments/,
    // articles/, .knowledge/) + submit_feedback
    std::fs::create_dir_all(ch.dir_path.join("attachments")).unwrap();
    std::fs::create_dir_all(ch.dir_path.join("articles")).unwrap();
    std::fs::create_dir_all(ch.dir_path.join(".knowledge")).unwrap();
    std::fs::write(
        ch.dir_path.join("attachments/secret_attach.txt"),
        "PRIVATE_ATTACHMENT_TOKEN",
    )
    .unwrap();
    std::fs::write(
        ch.dir_path.join("articles/draft.md"),
        "PRIVATE_ARTICLE_TOKEN",
    )
    .unwrap();
    std::fs::write(
        ch.dir_path.join(".knowledge/memo.md"),
        "PRIVATE_KNOWLEDGE_TOKEN",
    )
    .unwrap();
    let guest_project = Arc::new(
        ProjectContext::with_project_dirs(
            ch.dir_path.clone(),
            ch.name.clone(),
            vec![ch.dir_path.clone(), h.cryo_home.clone()],
        )
        .with_access(false, false),
    );
    let hot_guest = guest_project.build_hot_brief_v2(&h.db, "alpha", false, false);
    assert!(!hot_guest.contains("SECRET_OWNER_INSTRUCTIONS"));
    assert!(!hot_guest.contains("## Recent Room Timeline"));
    assert!(!hot_guest.contains("Check nightly run"));
    assert!(!hot_guest.contains("secret_attach.txt"));
    assert!(!hot_guest.contains("draft.md"));
    assert!(!hot_guest.contains("memo.md"));
    assert!(guest_project.read_file("AGENTS.md", None, None).is_err());
    assert!(guest_project.read_file("agent.log", None, None).is_err());
    assert!(guest_project.read_file("cryohub.db", None, None).is_err());
    assert!(guest_project
        .read_file("attachments/secret_attach.txt", None, None)
        .is_err());
    assert!(guest_project
        .read_file("articles/draft.md", None, None)
        .is_err());
    assert!(guest_project
        .read_file(".knowledge/memo.md", None, None)
        .is_err());
    assert!(guest_project
        .search_files("PRIVATE_ATTACHMENT_TOKEN", None)
        .unwrap()
        .is_empty());
    assert!(guest_project
        .search_files("PRIVATE_ARTICLE_TOKEN", None)
        .unwrap()
        .is_empty());
    assert!(guest_project
        .search_files("PRIVATE_KNOWLEDGE_TOKEN", None)
        .unwrap()
        .is_empty());
    assert!(guest_project.list_files(Some("attachments"), 2).is_err());
    assert!(guest_project.list_files(Some("articles"), 2).is_err());
    assert!(guest_project.list_files(Some(".knowledge"), 2).is_err());
    let guest_listing = guest_project.list_files(None, 3).unwrap();
    assert!(!guest_listing.contains("secret_attach.txt"));
    assert!(!guest_listing.contains("draft.md"));
    assert!(!guest_listing.contains("memo.md"));

    // Collaborator context sees worker status & open TODOs, can call
    // read_chamber_context("todos") and GET /todos, while plan/notes remain denied.
    let collab_project = Arc::new(
        ProjectContext::with_project_dirs(
            ch.dir_path.clone(),
            ch.name.clone(),
            vec![ch.dir_path.clone()],
        )
        .with_access(false, true),
    );
    let hot_collab = collab_project.build_hot_brief_v2(&h.db, "alpha", false, true);
    assert!(!hot_collab.contains("SECRET_OWNER_INSTRUCTIONS"));
    assert!(hot_collab.contains("## Worker Status & Open TODOs"));
    assert!(hot_collab.contains("Check nightly run"));

    let (st, collab_tok_res) = h
        .req_json(
            Method::POST,
            "/api/tokens",
            &h.owner_token,
            Some(json!({ "name": "collab_ctx", "chambers": ["alpha"], "access": "collaborator" })),
        )
        .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(collab_tok_res["visitor_isolated"], true);
    let collab_tok = collab_tok_res["token"].as_str().unwrap().to_string();

    let (st, who_collab) = h
        .req_json(Method::GET, "/api/whoami", &collab_tok, None)
        .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(who_collab["capabilities"]["visitor_isolated"], true);
    assert_eq!(who_collab["capabilities"]["collaborator_todos"], true);

    // Collaborator CAN read GET /todos; Visitor gets 403.
    let (st, collab_todos) = h
        .req_json(Method::GET, "/api/chambers/alpha/todos", &collab_tok, None)
        .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(collab_todos.as_array().unwrap().len(), 2);
    assert_eq!(collab_todos[0]["text"], "Check nightly run");

    let (st, _) = h
        .req_json(Method::GET, "/api/chambers/alpha/todos", &guest_tok, None)
        .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    let collab_ctx = ToolExecCtx {
        chamber_id: "alpha".into(),
        chamber_dir_pin: None,
        chamber_generation: ch.generation.to_string(),
        caller_name: "collab_ctx".into(),
        call_id: "call-collab-1".into(),
        is_owner: false,
        can_act: true,
        auth_role: h.auth_ctx.resolve(&collab_tok),
        auth_ctx: Some(Arc::clone(&h.auth_ctx)),
        bearer: Some(collab_tok),
        created_todos_log: Arc::new(Mutex::new(Vec::new())),
        mutation_tracker: Arc::new(VoiceMutationTracker::new()),
        project: collab_project,
        search: SearchConfig::default(),
        app: Arc::clone(&h.app),
    };
    let collab_todo_tool = execute_tool(
        &collab_ctx,
        "read_chamber_context",
        &json!({ "kind": "todos" }).to_string(),
    )
    .await;
    assert!(collab_todo_tool.output.contains("Check nightly run"));
    // Collaborator can queue immediate work via `add_todo` (any future `at` is ignored).
    let collab_add = execute_tool(
        &collab_ctx,
        "add_todo",
        &json!({ "text": "Run benchmark suite", "at": "+5 days" }).to_string(),
    )
    .await;
    assert!(
        collab_add.output.contains("TODO #3"),
        "expected collaborator immediate TODO #3, got: {}",
        collab_add.output
    );
    let collab_plan_tool = execute_tool(
        &collab_ctx,
        "read_chamber_context",
        &json!({ "kind": "plan" }).to_string(),
    )
    .await;
    assert!(collab_plan_tool.output.contains("Permission denied"));

    let guest_ctx = ToolExecCtx {
        chamber_id: "alpha".into(),
        chamber_dir_pin: None,
        chamber_generation: ch.generation.to_string(),
        caller_name: "guest1".into(),
        call_id: "call-guest-1".into(),
        is_owner: false,
        can_act: false,
        auth_role: h.auth_ctx.resolve(&guest_tok),
        auth_ctx: Some(Arc::clone(&h.auth_ctx)),
        bearer: Some(guest_tok.clone()),
        created_todos_log: Arc::new(Mutex::new(Vec::new())),
        mutation_tracker: Arc::new(VoiceMutationTracker::new()),
        project: guest_project,
        search: SearchConfig::default(),
        app: Arc::clone(&h.app),
    };
    let fb_out = execute_tool(
        &guest_ctx,
        "submit_feedback",
        &json!({ "text": "Voice note for owner" }).to_string(),
    )
    .await;
    assert!(
        fb_out.output.contains("Recorded feedback"),
        "out={}",
        fb_out.output
    );
    assert_eq!(h.db.count_open_feedback("alpha").unwrap(), 1);

    h.shutdown().await;
}

#[tokio::test]
async fn v2_push_sqlite_and_cryohub_ch_cli_end_to_end() {
    let mut h = V2TestHarness::new(false);
    h.start_ipc();

    // 1. Push VAPID key + subscribe/unsubscribe persisted in SQLite
    let (st, vapid) = h
        .req_json(Method::GET, "/api/push/vapid-key", &h.owner_token, None)
        .await;
    assert_eq!(st, StatusCode::OK);
    assert!(!vapid["public_key"].as_str().unwrap().is_empty());
    assert_eq!(vapid["subscription_count"], 0);

    let fake_p256 = {
        let mut raw = vec![0x04u8];
        raw.extend_from_slice(&[7u8; 64]);
        use base64::Engine as _;
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(raw)
    };
    let fake_auth = {
        use base64::Engine as _;
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode([9u8; 16])
    };
    let (st, sub) = h
        .req_json(
            Method::POST,
            "/api/push/subscribe",
            &h.owner_token,
            Some(json!({
                "endpoint": "https://push.example.com/sub/123",
                "keys": { "p256dh": fake_p256, "auth": fake_auth },
                "label": "Test Phone"
            })),
        )
        .await;
    assert_eq!(st, StatusCode::OK, "sub={sub}");
    assert_eq!(sub["subscription_count"], 1);

    let (st, unsub) = h
        .req_json(
            Method::POST,
            "/api/push/unsubscribe",
            &h.owner_token,
            Some(json!({ "endpoint": "https://push.example.com/sub/123" })),
        )
        .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(unsub["subscription_count"], 0);

    // 2. End-to-end `cryohub ch` CLI over `hub.sock`
    let proj_dir = h._tmp.path().join("attached-repo");
    std::fs::create_dir_all(&proj_dir).unwrap();
    let iso_home = h._tmp.path().join("cli-home");
    let iso_cfg = h._tmp.path().join("cli-xdg-config");
    let iso_data = h._tmp.path().join("cli-xdg-data");
    std::fs::create_dir_all(&iso_home).unwrap();
    std::fs::create_dir_all(&iso_cfg).unwrap();
    std::fs::create_dir_all(&iso_data).unwrap();
    let cryohub_bin = env!("CARGO_BIN_EXE_cryohub");
    let cryo_home = h.cryo_home.clone();
    let proj_for_cli = proj_dir.clone();
    let agent_cmd = mock_agent_cmd();

    let run_cli = move |args: &[&str], cwd: Option<&Path>| {
        let mut cmd = Command::new(cryohub_bin);
        cmd.env("CRYO_HOME", &cryo_home)
            .env("HOME", &iso_home)
            .env("XDG_CONFIG_HOME", &iso_cfg)
            .env("XDG_DATA_HOME", &iso_data)
            .args(args);
        if let Some(dir) = cwd {
            cmd.current_dir(dir);
        }
        cmd.output().expect("run cryohub")
    };

    let cli_res = tokio::task::spawn_blocking(move || {
        // create (explicit --agent so tests never depend on host agent binaries)
        let out = run_cli(
            &[
                "ch",
                "create",
                "cli-room",
                "--agent",
                &agent_cmd,
                "--attach",
                proj_for_cli.to_str().unwrap(),
                "--no-start",
            ],
            None,
        );
        assert!(
            out.status.success(),
            "create failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );

        // ls
        let out = run_cli(&["ch", "ls"], None);
        assert!(out.status.success());
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(stdout.contains("cli-room"), "ls stdout={stdout}");

        // status via $PWD auto-resolution (no chamber argument!)
        let out = run_cli(&["ch", "status"], Some(&proj_for_cli));
        assert!(
            out.status.success(),
            "pwd status failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(String::from_utf8_lossy(&out.stdout).contains("Chamber: cli-room"));

        // send via $PWD auto-resolution (single arg = message!)
        let out = run_cli(&["ch", "send", "hello from cwd"], Some(&proj_for_cli));
        assert!(
            out.status.success(),
            "pwd send failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );

        // receive
        let out = run_cli(&["ch", "receive", "cli-room"], None);
        assert!(out.status.success());
        assert!(String::from_utf8_lossy(&out.stdout).contains("hello from cwd"));

        // export json
        let out = run_cli(&["ch", "export", "cli-room", "--format", "json"], None);
        assert!(out.status.success());
        let exported: Value = serde_json::from_slice(&out.stdout).expect("valid json export");
        assert!(exported.to_string().contains("hello from cwd"));

        // blank chamber name rejected
        let out = run_cli(&["ch", "status", "   "], Some(&proj_for_cli));
        assert!(!out.status.success(), "blank chamber name must be rejected");

        // destructive reset/delete require explicit chamber name
        let out = run_cli(&["ch", "delete"], Some(&proj_for_cli));
        assert!(!out.status.success(), "implicit delete must be rejected");

        // reset & delete
        let out = run_cli(&["ch", "reset", "cli-room"], None);
        assert!(out.status.success());
        let out = run_cli(&["ch", "delete", "cli-room"], None);
        assert!(out.status.success());
    })
    .await;
    cli_res.unwrap();

    // 3. Helpful hint when hub.sock is absent
    let empty_home = TempDir::new().unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_cryohub"))
        .env("CRYO_HOME", empty_home.path())
        .args(["ch", "ls"])
        .output()
        .unwrap();
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("cryohub is not running"),
        "expected helpful offline hint, got: {stderr}"
    );

    h.shutdown().await;
}

#[tokio::test]
async fn v2_voice_always_on_summary_and_private_visitor_call_history() {
    use futures_util::{SinkExt, StreamExt};
    use tokio_tungstenite::tungstenite::Message as WsMsg;

    let h = V2TestHarness::new(true);
    let (st, _) = h
        .req_json(
            Method::POST,
            "/api/chambers/new",
            &h.owner_token,
            Some(json!({ "name": "alpha", "start": false })),
        )
        .await;
    assert_eq!(st, StatusCode::CREATED);

    // Mint Collaborator + two distinct Discuss Visitors scoped to alpha.
    let (st, collab_res) = h
        .req_json(
            Method::POST,
            "/api/tokens",
            &h.owner_token,
            Some(json!({ "name": "collab1", "chambers": ["alpha"], "access": "collaborator" })),
        )
        .await;
    assert_eq!(st, StatusCode::OK);
    let collab_tok = collab_res["token"].as_str().unwrap().to_string();

    let (st, visitor1_res) = h
        .req_json(
            Method::POST,
            "/api/tokens",
            &h.owner_token,
            Some(json!({ "name": "visitor1", "chambers": ["alpha"], "access": "visitor" })),
        )
        .await;
    assert_eq!(st, StatusCode::OK);
    let visitor1_tok = visitor1_res["token"].as_str().unwrap().to_string();

    let (st, visitor2_res) = h
        .req_json(
            Method::POST,
            "/api/tokens",
            &h.owner_token,
            Some(json!({ "name": "visitor2", "chambers": ["alpha"], "access": "visitor" })),
        )
        .await;
    assert_eq!(st, StatusCode::OK);
    let visitor2_tok = visitor2_res["token"].as_str().unwrap().to_string();

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = h.router.clone();
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });

    async fn read_until_type(
        ws: &mut tokio_tungstenite::WebSocketStream<
            tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
        >,
        want: &str,
    ) -> Value {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        loop {
            let frame = tokio::time::timeout_at(deadline, ws.next())
                .await
                .expect("ws read timed out")
                .expect("ws closed unexpectedly")
                .expect("ws error");
            if let WsMsg::Text(txt) = frame {
                if let Ok(val) = serde_json::from_str::<Value>(&txt) {
                    if val.get("type").and_then(Value::as_str) == Some(want) {
                        return val;
                    }
                }
            }
        }
    }

    // 1. Visitor 1 makes a private call -> saved ONLY to visitor_calls for visitor1_tok,
    //    NEVER to shared `messages` or `<chamber>/calls/`, and invisible to visitor2.
    let (st, v1_ticket) = h
        .req_json(
            Method::POST,
            "/api/chambers/alpha/voice/ticket",
            &visitor1_tok,
            None,
        )
        .await;
    assert_eq!(st, StatusCode::OK);
    let v1_url = format!("ws://{addr}{}", v1_ticket["ws_path"].as_str().unwrap());
    let (mut v1_ws, _) = tokio_tungstenite::connect_async(&v1_url).await.unwrap();
    let v1_ready = read_until_type(&mut v1_ws, "ready").await;
    assert_eq!(v1_ready["can_act"], false);
    assert_eq!(v1_ready["recorded"], true);
    assert_eq!(v1_ready["private_history"], true);

    v1_ws
        .send(WsMsg::Text(
            json!({ "type": "note", "text": "Visitor 1 private architectural question" })
                .to_string()
                .into(),
        ))
        .await
        .unwrap();
    v1_ws
        .send(WsMsg::Text(json!({ "type": "hangup" }).to_string().into()))
        .await
        .unwrap();
    let v1_summary = read_until_type(&mut v1_ws, "summary_ready").await;
    let v1_call_id = v1_summary["message_id"].as_str().unwrap().to_string();
    assert!(
        !v1_call_id.is_empty(),
        "visitor call must save private history"
    );

    // Shared room messages & `<chamber>/calls/` remain untouched!
    let ch = h.db.resolve_chamber("alpha").unwrap().unwrap();
    assert!(!ch.dir_path.join("calls").exists());
    assert!(h.db.list_messages("alpha", None).unwrap().is_empty());

    // Visitor 1 sees their own call & transcript via `/my-calls`.
    let (st, v1_calls) = h
        .req_json(
            Method::GET,
            "/api/chambers/alpha/my-calls",
            &visitor1_tok,
            None,
        )
        .await;
    assert_eq!(st, StatusCode::OK);
    let calls_arr = v1_calls["calls"].as_array().unwrap();
    assert_eq!(calls_arr.len(), 1);
    assert_eq!(calls_arr[0]["call_id"], v1_call_id);
    assert!(calls_arr[0]["body"]
        .as_str()
        .unwrap()
        .contains("Visitor 1 private architectural question"));

    let (st, v1_tx) = h
        .req_bytes(
            Method::GET,
            &format!("/api/chambers/alpha/my-calls/{v1_call_id}/transcript"),
            &visitor1_tok,
        )
        .await;
    assert_eq!(st, StatusCode::OK);
    assert!(String::from_utf8_lossy(&v1_tx).contains("Visitor 1 private architectural question"));

    // Visitor 2 gets an empty list and 404 on Visitor 1's transcript!
    let (st, v2_calls) = h
        .req_json(
            Method::GET,
            "/api/chambers/alpha/my-calls",
            &visitor2_tok,
            None,
        )
        .await;
    assert_eq!(st, StatusCode::OK);
    assert!(v2_calls["calls"].as_array().unwrap().is_empty());
    let (st, _) = h
        .req_bytes(
            Method::GET,
            &format!("/api/chambers/alpha/my-calls/{v1_call_id}/transcript"),
            &visitor2_tok,
        )
        .await;
    assert_eq!(st, StatusCode::NOT_FOUND);

    // 2. Collaborator call always saves shared summary + transcript (no toggle).
    let (st, c_ticket) = h
        .req_json(
            Method::POST,
            "/api/chambers/alpha/voice/ticket",
            &collab_tok,
            None,
        )
        .await;
    assert_eq!(st, StatusCode::OK);
    let c_url = format!("ws://{addr}{}", c_ticket["ws_path"].as_str().unwrap());
    let (mut c_ws, _) = tokio_tungstenite::connect_async(&c_url).await.unwrap();
    let c_ready = read_until_type(&mut c_ws, "ready").await;
    assert_eq!(c_ready["can_act"], true);
    assert_eq!(c_ready["recorded"], true);
    assert_eq!(c_ready["private_history"], false);

    c_ws.send(WsMsg::Text(
        json!({ "type": "note", "text": "Always-on summary note" })
            .to_string()
            .into(),
    ))
    .await
    .unwrap();
    c_ws.send(WsMsg::Text(json!({ "type": "hangup" }).to_string().into()))
        .await
        .unwrap();
    let c_summary = read_until_type(&mut c_ws, "summary_ready").await;
    assert!(
        !c_summary["message_id"].as_str().unwrap().is_empty(),
        "collaborator call must save summary: {c_summary}"
    );
    let msgs = h.db.list_messages("alpha", None).unwrap();
    assert_eq!(msgs.len(), 1);
    assert_eq!(
        msgs[0].kind,
        cryochamber::db::messages::MessageKind::CallSummary
    );
    assert!(msgs[0].metadata.contains_key("started_at"));
    assert_eq!(
        msgs[0]
            .metadata
            .get("created_todos_count")
            .map(String::as_str),
        Some("0")
    );
    assert!(ch.dir_path.join("calls").is_dir());

    // 3. Resetting the chamber wipes `visitor_calls` too.
    let (st, _) = h
        .req_json(
            Method::POST,
            "/api/chambers/alpha/reset",
            &h.owner_token,
            None,
        )
        .await;
    assert_eq!(st, StatusCode::OK);
    let (st, after_reset) = h
        .req_json(
            Method::GET,
            "/api/chambers/alpha/my-calls",
            &visitor1_tok,
            None,
        )
        .await;
    assert_eq!(st, StatusCode::OK);
    assert!(after_reset["calls"].as_array().unwrap().is_empty());

    server.abort();
    h.shutdown().await;
}

#[tokio::test]
async fn worker_agent_profiles_resolve_at_wake_and_inject_server_only_env() {
    let cfg_tmp = TempDir::new().expect("cfg tempdir");
    let agents_path = cfg_tmp.path().join("cryohub-agents.toml");
    let mock_cmd = mock_agent_cmd();

    // Fake `pi` wrapper script so we can verify Pi profile + per-chamber provider
    // overrides keep `profile:pi-mock` in SQLite and pass both CLI flags and
    // server-side `[agents.env]` at wake time.
    let bin_dir = cfg_tmp.path().join("bin");
    std::fs::create_dir_all(&bin_dir).unwrap();
    let fake_pi = bin_dir.join("pi");
    std::fs::write(
        &fake_pi,
        "#!/bin/sh\nprintf '%s|%s|%s' \"$*\" \"$WORKER_PROFILE_SECRET\" \"$OPENROUTER_API_KEY\" > pi-seen.txt\nexec cryo-agent hibernate --complete --summary \"pi ok\"\n",
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&fake_pi, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let fake_pi_cmd = format!("\"{}\"", fake_pi.display());

    let write_agents = |content: &str| {
        std::fs::write(&agents_path, content).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&agents_path, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
    };

    write_agents(&format!(
        r#"
default_agent = "mock-fast"

[[agents]]
id = "mock-fast"
name = "Mock Fast"
command = {mock_cmd}

[agents.env]
WORKER_PROFILE_SECRET = "top-secret-42"

[[agents]]
id = "mock-alt"
name = "Mock Alt"
command = {mock_cmd}

[agents.env]
WORKER_PROFILE_SECRET = "alt-secret-99"

[[agents]]
id = "pi-mock"
name = "Pi Mock"
command = {fake_pi_cmd}

[agents.env]
WORKER_PROFILE_SECRET = "pi-profile-secret-77"
"#
    ));

    let worker_agents = Arc::new(cryochamber::hub::agents::WorkerAgentHub::with_config_path(
        agents_path.clone(),
    ));
    let mut h = V2TestHarness::new_with_worker_agents(false, worker_agents);
    h.start_ipc();

    // 1. Owner discovery exposes non-secret canonical `profile:<id>` entries via /api/whoami and /api/config.
    let (st, who) = h
        .req_json(Method::GET, "/api/whoami", &h.owner_token, None)
        .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(who["capabilities"]["worker_agent_profiles"], true);
    let who_str = who.to_string();
    assert!(!who_str.contains("top-secret-42"));
    assert!(!who_str.contains("alt-secret-99"));
    assert!(who["worker_agents"]
        .as_array()
        .unwrap()
        .iter()
        .any(|a| a["id"] == "profile:mock-fast"));
    assert!(who["worker_agents"]
        .as_array()
        .unwrap()
        .iter()
        .any(|a| a["id"] == "profile:mock-alt"));

    let (st, cfg_json) = h
        .req_json(Method::GET, "/api/config", &h.owner_token, None)
        .await;
    assert_eq!(st, StatusCode::OK);
    let cfg_str = cfg_json.to_string();
    assert!(!cfg_str.contains("top-secret-42"));
    assert!(!cfg_str.contains("alt-secret-99"));

    // 2. Create chamber with profile ID "mock-fast"; SQLite stores canonical "profile:mock-fast", never secrets.
    let (st, created) = h
        .req_json(
            Method::POST,
            "/api/chambers/new",
            &h.owner_token,
            Some(json!({ "name": "prof-room", "agent": "mock-fast", "start": false })),
        )
        .await;
    assert_eq!(st, StatusCode::CREATED, "created={created}");
    let ch = h.db.resolve_chamber("prof-room").unwrap().unwrap();
    assert_eq!(ch.agent_cmd, "profile:mock-fast");
    assert!(ch.provider.is_none());

    // 3. Switch chamber to profile ID "profile:mock-alt" via POST /api/chambers/{id}/agent.
    let (st, updated) = h
        .req_json(
            Method::POST,
            "/api/chambers/prof-room/agent",
            &h.owner_token,
            Some(json!({ "agent": "profile:mock-alt" })),
        )
        .await;
    assert_eq!(st, StatusCode::OK, "updated={updated}");
    assert_eq!(updated["agent"], "profile:mock-alt");
    let ch = h.db.resolve_chamber("prof-room").unwrap().unwrap();
    assert_eq!(ch.agent_cmd, "profile:mock-alt");
    assert!(ch.provider.is_none());

    // 4. Wake the chamber and verify cryo-mock receives WORKER_PROFILE_SECRET from "profile:mock-alt".
    write_mock_scenario(
        &ch.dir_path,
        r#"
[[actions]]
kind = "write_file"
path = "env-seen.txt"
content = "$WORKER_PROFILE_SECRET"

[[actions]]
kind = "hibernate"
complete = true
summary = "checked profile env"
"#,
    );
    let (st, started) = h
        .req_json(
            Method::POST,
            "/api/chambers/prof-room/start",
            &h.owner_token,
            None,
        )
        .await;
    assert_eq!(st, StatusCode::OK, "started={started}");

    let marker = ch.dir_path.join("env-seen.txt");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(8);
    loop {
        if let Ok(content) = std::fs::read_to_string(&marker) {
            if !content.is_empty() {
                assert_eq!(content, "alt-secret-99");
                break;
            }
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for worker to write env-seen.txt"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    // 5. Status endpoint must not leak server-side profile env secrets.
    let (st, status_json) = h
        .req_json(
            Method::GET,
            "/api/chambers/prof-room/status",
            &h.owner_token,
            None,
        )
        .await;
    assert_eq!(st, StatusCode::OK);
    let status_str = status_json.to_string();
    assert!(!status_str.contains("alt-secret-99"));
    assert!(!status_str.contains("top-secret-42"));

    // 6. Pi profile + per-chamber provider override preserves `profile:pi-mock`
    //    in SQLite and applies `--provider` / `--model` + both env layers at wake!
    let (st, pi_created) = h
        .req_json(
            Method::POST,
            "/api/chambers/new",
            &h.owner_token,
            Some(json!({
                "name": "pi-prof",
                "agent": "profile:pi-mock",
                "api_key_provider": "openrouter",
                "model": "qwen/qwen3-coder",
                "api_key": "sk-or-chamber-key",
                "start": true
            })),
        )
        .await;
    assert_eq!(st, StatusCode::CREATED, "pi_created={pi_created}");
    let pi_ch = h.db.resolve_chamber("pi-prof").unwrap().unwrap();
    assert_eq!(pi_ch.agent_cmd, "profile:pi-mock");
    let pi_marker = pi_ch.dir_path.join("pi-seen.txt");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(8);
    loop {
        if let Ok(content) = std::fs::read_to_string(&pi_marker) {
            if !content.is_empty() {
                assert!(content.contains("--provider openrouter"), "got: {content}");
                assert!(
                    content.contains("--model qwen/qwen3-coder"),
                    "got: {content}"
                );
                assert!(content.contains("pi-profile-secret-77"), "got: {content}");
                assert!(content.contains("sk-or-chamber-key"), "got: {content}");
                break;
            }
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for pi-mock to write pi-seen.txt"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    // 7. Watch delivery while a referenced profile becomes invalid must back off
    //    instead of spinning an unbounded crash loop (P1 #1).
    let watch_dir = cfg_tmp.path().join("ext-watch");
    std::fs::create_dir_all(&watch_dir).unwrap();
    let watch_ch = h
        .supervisor
        .create_chamber(cryochamber::supervisor::CreateChamberInput {
            slug: "watch-prof".into(),
            name: Some("watch-prof".into()),
            agent_cmd: Some("profile:mock-fast".into()),
            max_session_duration: Some(30),
            project_dirs: vec![],
            watch_dirs: vec![watch_dir.clone()],
            provider: None,
            instructions: None,
            start: false,
        })
        .await
        .unwrap();
    write_mock_scenario(
        &watch_ch.dir_path,
        r#"
[[actions]]
kind = "send"
message = "bootstrapped"

[[actions]]
kind = "todo_add"
text = "Later check"
at = "+1h"

[[actions]]
kind = "hibernate"
summary = "bootstrapped"
linger = 0
"#,
    );
    h.supervisor.start_chamber("watch-prof").await.unwrap();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(8);
    loop {
        if let Some(sess) = h.db.latest_session(&watch_ch.id).unwrap() {
            if sess.status == cryochamber::db::sessions::SessionStatus::Completed {
                break;
            }
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for watch-prof bootstrap"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    // Break cryohub-agents.toml while watch-prof is running, then emit one watch event.
    write_agents("[[agents]]\nid = \"bad\"\ncommand = \"/bin/sh\"\n[agents.env]\nOPENAI_API_KEY = 999888777\n");
    std::fs::write(watch_dir.join("trigger.txt"), "ping").unwrap();
    tokio::time::sleep(Duration::from_millis(450)).await;

    let sessions = h.db.list_recent_sessions(&watch_ch.id, 50).unwrap();
    let crashed_sessions: Vec<_> = sessions
        .iter()
        .filter(|s| s.status == cryochamber::db::sessions::SessionStatus::Crashed)
        .collect();
    assert!(
        !crashed_sessions.is_empty() && crashed_sessions.len() <= 2,
        "watch crash must back off instead of tight-looping; saw {} crashed sessions in 450ms",
        crashed_sessions.len()
    );
    // Crash summary must never leak the unquoted numeric secret!
    for s in &crashed_sessions {
        assert!(
            !s.summary.as_deref().unwrap_or("").contains("999888777"),
            "session summary leaked secret: {:?}",
            s.summary
        );
    }

    h.shutdown().await;
}
