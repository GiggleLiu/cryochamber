//! Shared scaffolding helpers for Cryochamber & Cryohub integration tests.
#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::http::{Request, StatusCode};
use cryochamber::config::{save_config, CryoConfig};
use cryochamber::hub::discovery::encode_id;
use serde_json::Value;
use tower::ServiceExt;

/// Create a minimal chamber directory under `root` with `plan.md`, `NOTES.md`,
/// and `cryo.toml`, returning its canonical encoded chamber ID.
pub fn make_test_chamber(root: &Path, name: &str, project_dirs: Vec<PathBuf>) -> String {
    let dir = root.join(name);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("plan.md"),
        format!("# {name}\nBuild a voice room.\n"),
    )
    .unwrap();
    std::fs::write(dir.join("NOTES.md"), "Architecture note: uses Axum WS.\n").unwrap();
    let cfg = CryoConfig {
        project_dirs,
        ..Default::default()
    };
    save_config(&dir.join("cryo.toml"), &cfg).unwrap();
    encode_id(&dir.canonicalize().unwrap())
}

/// Send an HTTP request through an Axum `Router` with optional bearer auth and
/// JSON body, returning `(StatusCode, serde_json::Value)`.
pub async fn http_json_req(
    router: &axum::Router,
    method: &str,
    uri: &str,
    token: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut b = Request::builder()
        .method(method)
        .uri(uri)
        .header("host", "127.0.0.1")
        .header("x-cryo-csrf", "1");
    if let Some(t) = token {
        b = b.header("authorization", format!("Bearer {t}"));
    }
    let req = match body {
        Some(v) => b
            .header("content-type", "application/json")
            .body(Body::from(v.to_string()))
            .unwrap(),
        None => b.body(Body::empty()).unwrap(),
    };
    let resp = router.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let val = serde_json::from_slice(&bytes)
        .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).into_owned()));
    (status, val)
}

/// Bounded polling helper replacing fixed `sleep()` waits in integration tests.
pub fn wait_until(timeout: Duration, mut pred: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if pred() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    pred()
}
