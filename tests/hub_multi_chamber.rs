use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use cryochamber::config;
use cryochamber::db::Db;
use cryochamber::hub::config::HubConfig;
use cryochamber::hub::{build_router_with_config, discovery, state::AppState};
use cryochamber::supervisor::{Supervisor, SupervisorConfig};
use tower::ServiceExt;

/// Build a workspace dir with two chambers. Populate the AppState index
/// *without* calling `registry::list()` so the test is isolated from whatever
/// daemons happen to be running on the developer's or CI machine.
fn setup_app(tmp: &tempfile::TempDir) -> Arc<AppState> {
    for name in ["alpha", "beta"] {
        let d = tmp.path().join(name);
        std::fs::create_dir_all(&d).unwrap();
        let cfg = config::CryoConfig::default();
        config::save_config(&d.join("cryo.toml"), &cfg).unwrap();
    }
    let app = Arc::new(AppState::local_only(tmp.path().to_path_buf()));
    let mut idx = discovery::scan_workspace(tmp.path());
    discovery::populate_runtime(&mut idx);
    *app.chambers.write().unwrap() = idx;
    app.wire_watchers();
    app
}

#[tokio::test]
async fn list_chambers_returns_both() {
    let tmp = tempfile::tempdir().unwrap();
    let app = setup_app(&tmp);
    let router = build_router_with_config(app, HubConfig::default());

    let resp = router
        .oneshot(
            Request::builder()
                .uri("/api/chambers")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let list: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(list.as_array().unwrap().len(), 2);
}

#[tokio::test]
async fn send_message_writes_to_correct_chamber() {
    let tmp = tempfile::tempdir().unwrap();
    let app = setup_app(&tmp);

    let id = {
        let idx = app.chambers.read().unwrap();
        idx.values().find(|e| e.name == "alpha").unwrap().id.clone()
    };

    let router = build_router_with_config(app, HubConfig::default());
    let body = serde_json::json!({"body": "hello alpha"}).to_string();
    let resp = router
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/chambers/{id}/send"))
                .header("content-type", "application/json")
                .body(Body::from(body))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    let alpha_dir = tmp.path().join("alpha").canonicalize().unwrap();
    let msgs = cryochamber::message::read_inbox(&alpha_dir).unwrap();
    assert_eq!(msgs.len(), 1);
    assert_eq!(msgs[0].1.body, "hello alpha");

    let beta_dir = tmp.path().join("beta").canonicalize().unwrap();
    let beta_msgs = cryochamber::message::read_inbox(&beta_dir).unwrap();
    assert_eq!(beta_msgs.len(), 0);
}

#[tokio::test]
async fn unknown_chamber_id_returns_404() {
    let tmp = tempfile::tempdir().unwrap();
    let app = setup_app(&tmp);
    let router = build_router_with_config(app, HubConfig::default());

    let resp = router
        .oneshot(
            Request::builder()
                .uri("/api/chambers/nonexistent/status")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn start_chamber_via_api_starts_v2_supervisor_chamber() {
    let tmp = tempfile::tempdir().unwrap();
    let cryo_home = tmp.path().join("cryo-home");
    std::fs::create_dir_all(&cryo_home).unwrap();
    let db = Arc::new(Db::open(cryo_home.join("cryohub.db")).unwrap());
    let sup_cfg = SupervisorConfig {
        worker_agents: Arc::new(cryochamber::hub::agents::WorkerAgentHub::with_config_path(
            tmp.path().join("no-agents.toml"),
        )),
        ..Default::default()
    };
    let supervisor = Arc::new(
        Supervisor::new(
            Arc::clone(&db),
            cryo_home.clone(),
            cryo_home.join("hub.sock"),
            sup_cfg,
        )
        .unwrap(),
    );
    let hub_config = HubConfig {
        public: false,
        ..Default::default()
    };
    let app = Arc::new(
        AppState::from_v2(Arc::clone(&db), Arc::clone(&supervisor), &hub_config)
            .with_fallback_agent("true"),
    );
    let router = build_router_with_config(app, hub_config);

    // Create stopped first, then start via POST /api/chambers/alpha/start.
    let create_resp = router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/chambers/new")
                .header("content-type", "application/json")
                .body(Body::from(
                    serde_json::json!({"name": "alpha", "start": false}).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(create_resp.status(), StatusCode::CREATED);

    let resp = router
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/chambers/alpha/start")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let v: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(v["ok"], true, "start should succeed: {v:?}");
    assert_eq!(
        db.resolve_chamber("alpha").unwrap().unwrap().status,
        cryochamber::db::chambers::ChamberStatus::Running,
        "alpha should be running in SQLite"
    );

    supervisor.shutdown_all().await;
}

#[tokio::test]
async fn create_and_start_chamber_via_api_starts_v2_supervisor_chamber() {
    let tmp = tempfile::tempdir().unwrap();
    let cryo_home = tmp.path().join("cryo-home");
    std::fs::create_dir_all(&cryo_home).unwrap();
    let db = Arc::new(Db::open(cryo_home.join("cryohub.db")).unwrap());
    let sup_cfg = SupervisorConfig {
        worker_agents: Arc::new(cryochamber::hub::agents::WorkerAgentHub::with_config_path(
            tmp.path().join("no-agents.toml"),
        )),
        ..Default::default()
    };
    let supervisor = Arc::new(
        Supervisor::new(
            Arc::clone(&db),
            cryo_home.clone(),
            cryo_home.join("hub.sock"),
            sup_cfg,
        )
        .unwrap(),
    );
    let hub_config = HubConfig {
        public: false,
        ..Default::default()
    };
    let app = Arc::new(
        AppState::from_v2(Arc::clone(&db), Arc::clone(&supervisor), &hub_config)
            .with_fallback_agent("true"),
    );
    let router = build_router_with_config(app, hub_config);

    let body = serde_json::json!({"name": "alpha", "start": true}).to_string();
    let resp = router
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/chambers/new")
                .header("content-type", "application/json")
                .body(Body::from(body))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(status, StatusCode::CREATED, "create failed: {value}");
    assert_eq!(
        value["started"], true,
        "create-and-start should succeed: {value:?}"
    );
    assert!(value["start_error"].is_null());
    assert_eq!(value["id"], "alpha");
    assert_eq!(
        db.resolve_chamber("alpha").unwrap().unwrap().status,
        cryochamber::db::chambers::ChamberStatus::Running,
        "alpha should be running in SQLite"
    );

    supervisor.shutdown_all().await;
}
