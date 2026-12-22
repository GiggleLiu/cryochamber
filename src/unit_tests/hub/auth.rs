use crate::hub::auth::{classify, Access};
use axum::http::Method;

#[test]
fn classification_matches_spec_matrix() {
    use Access::*;
    let cases = [
        (Method::GET, "/", Public),
        (Method::GET, "/c/abc", Public),
        (Method::GET, "/assets/index-abc123.js", Public),
        (Method::GET, "/api/chambers", AnyToken),
        (Method::GET, "/api/events", AnyToken),
        (Method::GET, "/api/whoami", AnyToken),
        (
            Method::GET,
            "/api/chambers/x1/messages",
            ChamberCollaborate("x1".into()),
        ),
        (
            Method::GET,
            "/api/chambers/x1/todos",
            ChamberCollaborate("x1".into()),
        ),
        (
            Method::POST,
            "/api/chambers/x1/feedback",
            ChamberDiscuss("x1".into()),
        ),
        (
            Method::GET,
            "/api/chambers/x1/my-calls",
            ChamberDiscuss("x1".into()),
        ),
        (
            Method::GET,
            "/api/chambers/x1/my-calls/call-1/transcript",
            ChamberDiscuss("x1".into()),
        ),
        (
            Method::POST,
            "/api/chambers/x1/voice/ticket",
            ChamberDiscuss("x1".into()),
        ),
        (Method::GET, "/api/chambers/x1/voice", Public),
        (
            Method::POST,
            "/api/chambers/x1/send",
            ChamberCollaborate("x1".into()),
        ),
        (
            Method::POST,
            "/api/chambers/x1/uploads",
            ChamberCollaborate("x1".into()),
        ),
        (
            Method::GET,
            "/api/chambers/x1/files/a.pdf",
            ChamberCollaborate("x1".into()),
        ),
        // Chamber-local artifacts require Collaborator/Owner like messages.
        (
            Method::GET,
            "/api/chambers/x1/file",
            ChamberCollaborate("x1".into()),
        ),
        // owner-only by default
        (Method::POST, "/api/chambers/refresh", OwnerOnly),
        (Method::POST, "/api/chambers/new", OwnerOnly),
        (Method::GET, "/api/config", OwnerOnly),
        (Method::POST, "/api/config", OwnerOnly),
        (Method::POST, "/api/chambers/x1/agent", OwnerOnly),
        (Method::POST, "/api/chambers/x1/project-dirs", OwnerOnly),
        (Method::POST, "/api/chambers/x1/plan", OwnerOnly),
        (Method::POST, "/api/chambers/x1/start", OwnerOnly),
        (Method::POST, "/api/chambers/x1/stop", OwnerOnly),
        (Method::POST, "/api/chambers/x1/reset", OwnerOnly),
        (Method::POST, "/api/chambers/x1/delete", OwnerOnly),
        // Working state, not conversation: owner-only even in scope.
        (Method::GET, "/api/chambers/x1/status", OwnerOnly),
        (Method::POST, "/api/tokens", OwnerOnly),
        (Method::GET, "/api/anything-new", OwnerOnly),
    ];
    for (method, path, want) in cases {
        assert_eq!(classify(&method, path), want, "{method} {path}");
    }
}

#[test]
fn api_prefix_matches_on_segment_boundary_only() {
    use Access::*;
    // `/api` and anything under `/api/` is guarded; a path that merely *starts
    // with* the letters "api" is an ordinary public page.
    let cases = [
        (Method::GET, "/api", OwnerOnly),
        (Method::GET, "/api/", OwnerOnly),
        (Method::GET, "/apiary", Public),
        (Method::GET, "/apiary/chambers", Public),
        (Method::GET, "/api-v2/chambers", Public),
        (Method::POST, "/apiary", Public),
    ];
    for (method, path, want) in cases {
        assert_eq!(classify(&method, path), want, "{method} {path}");
    }
}

use crate::hub::auth::{apply_auth, AuthCtx};
use crate::hub::state::AppState;
use crate::hub::tokens::{save_tokens, Role, TokenFile};
use axum::body::Body;
use axum::http::{Request, StatusCode};
use std::sync::Arc;
use tower::ServiceExt;

/// Build a public-mode router over `tmp` whose single invite is scoped to
/// `scope`. Returns `(router, owner_token, invite_token)`.
fn router_with_scope(
    tmp: &tempfile::TempDir,
    scope: Vec<String>,
) -> (axum::Router, String, String) {
    let mut tf = TokenFile::default();
    let owner = tf.ensure_owner().unwrap();
    let invite = tf.create_invite("Alice", scope).unwrap();
    let path = tmp.path().join("tokens.json");
    save_tokens(&path, &tf).unwrap();
    let ctx = AuthCtx::load(&path).unwrap();
    let app = Arc::new(AppState::local_only(tmp.path().to_path_buf()));
    app.refresh();
    // An empty console root, so page routes answer the same way on every
    // machine: the embedded source is populated only if the developer built
    // the console, so `console_dir` is pinned to make the test deterministic
    // either way.
    let config = crate::hub::config::HubConfig {
        console_dir: Some(tmp.path().join("console")),
        ..crate::hub::config::HubConfig::default()
    };
    let router = crate::hub::build_router_with_config(app.clone(), config);
    (apply_auth(router, app, ctx), owner, invite.token)
}

fn public_router(tmp: &tempfile::TempDir) -> (axum::Router, String, String) {
    router_with_scope(tmp, vec!["scoped-id".into()])
}

/// Create a discoverable chamber under `tmp` and return its index id (the
/// percent-encoded absolute path that the hub routes on).
fn chamber_id(tmp: &tempfile::TempDir, name: &str) -> String {
    let dir = tmp.path().join(name);
    std::fs::create_dir_all(&dir).unwrap();
    let cfg = crate::config::CryoConfig::default();
    crate::config::save_config(&dir.join("cryo.toml"), &cfg).unwrap();
    crate::hub::discovery::encode_id(&dir.canonicalize().unwrap())
}

async fn status_for(
    router: &axum::Router,
    method: &str,
    uri: &str,
    token: Option<&str>,
) -> StatusCode {
    let mut req = Request::builder().method(method).uri(uri);
    if let Some(t) = token {
        req = req.header("authorization", format!("Bearer {t}"));
    }
    let req = req.header("host", "127.0.0.1").body(Body::empty()).unwrap();
    router.clone().oneshot(req).await.unwrap().status()
}

#[tokio::test]
async fn guard_enforces_401_403_404() {
    let tmp = tempfile::tempdir().unwrap();
    let (router, owner, invite) = public_router(&tmp);
    // no token → 401 on any /api route
    assert_eq!(
        status_for(&router, "GET", "/api/chambers", None).await,
        StatusCode::UNAUTHORIZED
    );
    // bad token → 401
    assert_eq!(
        status_for(&router, "GET", "/api/chambers", Some("ffff")).await,
        StatusCode::UNAUTHORIZED
    );
    // invite on owner-only → 403
    assert_eq!(
        status_for(&router, "POST", "/api/chambers/refresh", Some(&invite)).await,
        StatusCode::FORBIDDEN
    );
    // invite on out-of-scope chamber → 404 (never 403)
    assert_eq!(
        status_for(
            &router,
            "GET",
            "/api/chambers/other-id/messages",
            Some(&invite)
        )
        .await,
        StatusCode::NOT_FOUND
    );
    // owner passes the guard (404 here only because the chamber doesn't exist)
    assert_eq!(
        status_for(
            &router,
            "GET",
            "/api/chambers/other-id/messages",
            Some(&owner)
        )
        .await,
        StatusCode::NOT_FOUND
    );
    // Pages stay public: the guard hands `/` straight to the console fallback
    // instead of 401ing it. No console is installed under this temp root, so
    // that fallback answers with the setup page — which is the point, since an
    // auth failure would be 401/403 no matter what is installed.
    assert_eq!(
        status_for(&router, "GET", "/", None).await,
        StatusCode::SERVICE_UNAVAILABLE
    );
}

#[tokio::test]
async fn guard_lets_an_in_scope_invite_reach_a_real_chamber_route() {
    // Regression: the guard must not 404 a chamber the invite legitimately
    // owns. The scope stores the id in the same (encoded) form the index uses.
    let tmp = tempfile::tempdir().unwrap();
    let id = chamber_id(&tmp, "alpha");
    let (router, _owner, invite) = router_with_scope(&tmp, vec![id.clone()]);

    let status = status_for(
        &router,
        "GET",
        &format!("/api/chambers/{id}/messages"),
        Some(&invite),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "in-scope invite should be served");
}

#[tokio::test]
async fn guard_matches_a_scope_stored_in_decoded_path_form() {
    // Regression: a percent-encoded id in the URL must be decoded once before
    // the scope comparison, otherwise a scope holding the plain path form
    // (`/tmp/alpha`) never matches and the invite gets a bogus 404.
    let tmp = tempfile::tempdir().unwrap();
    let id = chamber_id(&tmp, "alpha");
    let decoded = crate::hub::discovery::decode_id(&id)
        .unwrap()
        .to_string_lossy()
        .into_owned();
    assert_ne!(decoded, id, "test needs an id that actually gets encoded");
    let (router, _owner, invite) = router_with_scope(&tmp, vec![decoded]);

    let status = status_for(
        &router,
        "GET",
        &format!("/api/chambers/{id}/messages"),
        Some(&invite),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "decoded-form scope should cover the encoded request id"
    );
}

#[test]
fn auth_ctx_picks_up_out_of_band_token_file_edits() {
    // `cryohub token create/revoke` runs in a *separate process* and only
    // rewrites the store file. A running server has to see those edits without
    // a restart, otherwise CLI revocation is not the immediate kill switch the
    // CLI reference promises, and CLI-minted invites are unusable until the
    // next restart.
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("tokens.json");
    let mut tf = TokenFile::default();
    tf.ensure_owner().unwrap();
    save_tokens(&path, &tf).unwrap();
    let ctx = AuthCtx::load(&path).unwrap();

    // Created out of band → live immediately.
    let bob = tf.create_invite("Bob", vec!["c1".into()]).unwrap().token;
    save_tokens(&path, &tf).unwrap();
    assert!(
        matches!(ctx.resolve(&bob), Some(Role::Invite { .. })),
        "an invite created by the CLI must resolve without a server restart"
    );

    // Revoked out of band → dead immediately.
    assert!(tf.revoke("Bob"));
    save_tokens(&path, &tf).unwrap();
    assert_eq!(
        ctx.resolve(&bob),
        None,
        "an invite revoked by the CLI must stop resolving without a restart"
    );
}

/// Make `dir` unwritable and report whether that actually took effect. Running
/// as root ignores the mode bits, in which case the caller must skip.
#[cfg(unix)]
fn make_unwritable(dir: &std::path::Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o500)).unwrap();
    let probe = dir.join(".write-probe");
    match std::fs::write(&probe, b"x") {
        Ok(()) => {
            let _ = std::fs::remove_file(&probe);
            false
        }
        Err(_) => true,
    }
}

#[cfg(unix)]
fn make_writable(dir: &std::path::Path) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)).unwrap();
}

#[test]
#[cfg(unix)]
fn a_mutation_that_cannot_be_persisted_does_not_take_effect() {
    // Mutation and persistence are one transaction: the change is published in
    // memory only after it reaches disk. Otherwise a failed revoke returns 500,
    // 404s on retry ("already revoked"), and the token comes back after the
    // next restart because the tombstone never landed.
    let tmp = tempfile::tempdir().unwrap();
    let store_dir = tmp.path().join("store");
    std::fs::create_dir(&store_dir).unwrap();
    let path = store_dir.join("tokens.json");

    let mut tf = TokenFile::default();
    tf.ensure_owner().unwrap();
    let alice = tf.create_invite("Alice", vec!["c1".into()]).unwrap().token;
    save_tokens(&path, &tf).unwrap();
    let ctx = AuthCtx::load(&path).unwrap();

    if !make_unwritable(&store_dir) {
        return; // running as root: the mode bits prove nothing
    }
    let outcome = ctx.mutate(|store| {
        anyhow::ensure!(store.revoke("Alice"), "no active invite named 'Alice'");
        Ok(())
    });
    assert!(
        matches!(outcome, Err(crate::hub::auth::MutateError::Persist(_))),
        "an unpersistable mutation must report a persistence failure"
    );
    assert!(
        matches!(ctx.resolve(&alice), Some(Role::Invite { .. })),
        "a mutation that could not be persisted must not take effect in memory"
    );

    // Control: once the store is writable again the very same call succeeds,
    // so the failure above was the save and not a broken revoke.
    make_writable(&store_dir);
    assert!(ctx
        .mutate(|store| {
            anyhow::ensure!(store.revoke("Alice"), "no active invite named 'Alice'");
            Ok(())
        })
        .is_ok());
    assert_eq!(ctx.resolve(&alice), None);
    assert!(
        crate::hub::tokens::load_tokens(&path).unwrap().invites[0]
            .revoked_at
            .is_some(),
        "the successful revoke must reach disk"
    );
}

#[tokio::test]
async fn guard_leaves_non_api_paths_public_even_when_they_start_with_api() {
    let tmp = tempfile::tempdir().unwrap();
    let (router, _owner, _invite) = public_router(&tmp);
    // `/apiary` is not under `/api/`: it is an ordinary page, so the guard must
    // let it through to the console fallback rather than 401 it. With no
    // console installed here, the fallback's answer is the setup page — the
    // point being that auth never entered into it.
    assert_eq!(
        status_for(&router, "GET", "/apiary", None).await,
        StatusCode::SERVICE_UNAVAILABLE
    );
    // `/api` itself stays guarded.
    assert_eq!(
        status_for(&router, "GET", "/api", None).await,
        StatusCode::UNAUTHORIZED
    );
}

#[tokio::test]
async fn an_in_scope_invite_can_fetch_a_chamber_file() {
    // The guest sees the conversation, and the conversation links chamber-local
    // artifacts (articles/, .knowledge/) — so the guest must be able to fetch
    // them through the chamber-file route, not just the owner.
    let tmp = tempfile::tempdir().unwrap();
    let id = chamber_id(&tmp, "alpha");
    let (router, _owner, invite) = router_with_scope(&tmp, vec![id.clone()]);
    let chamber = tmp.path().join("alpha");
    std::fs::create_dir_all(chamber.join("articles")).unwrap();
    std::fs::write(chamber.join("articles/review.pdf"), b"%PDF-fake").unwrap();

    let req = Request::builder()
        .method("GET")
        .uri(format!("/api/chambers/{id}/file?path=articles/review.pdf"))
        .header("authorization", format!("Bearer {invite}"))
        .header("host", "127.0.0.1")
        .body(Body::empty())
        .unwrap();
    let resp = router.clone().oneshot(req).await.unwrap();
    assert_eq!(
        resp.status(),
        StatusCode::OK,
        "guest fetch of a chamber file"
    );
    assert_eq!(
        resp.headers()
            .get("content-disposition")
            .and_then(|v| v.to_str().ok()),
        Some("attachment; filename=\"review.pdf\"")
    );
    let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    assert_eq!(body.to_vec(), b"%PDF-fake");
}

#[cfg(unix)]
#[test]
fn round52_p2_5_ensure_owner_token_with_receipt_finalization_rollback() {
    use std::sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    };

    let tmp = tempfile::tempdir().unwrap();

    // (a) Previously absent token store + parent-dir sync EIO -> immediate
    //     rollback removes the newly published owner WHILE the exclusive token
    //     lock is still held!
    {
        let dir = tmp.path().join("absent");
        std::fs::create_dir_all(&dir).unwrap();
        let tokens_path = dir.join("cryohub-tokens.json");
        let lock_path = crate::hub::tokens::tokens_lock_path(&tokens_path);
        let lock_observed_held = Arc::new(AtomicBool::new(false));
        let flag = lock_observed_held.clone();
        let tp_hook = tokens_path.clone();
        crate::persistence::set_test_fail_parent_dir_sync(true);
        crate::persistence::set_test_pre_mutate_hook(Some(Box::new(move |p| {
            if p == tp_hook {
                assert!(
                    crate::persistence::FileLock::try_lock_exclusive(&lock_path)
                        .unwrap()
                        .is_none(),
                    "Round 52 P2-5 (absent): token lock MUST still be held during immediate finalization rollback"
                );
                flag.store(true, Ordering::SeqCst);
            }
        })));
        let err = crate::hub::ensure_owner_token_with_receipt_at(&tokens_path).unwrap_err();
        crate::persistence::set_test_pre_mutate_hook(None);
        crate::persistence::set_test_fail_parent_dir_sync(false);
        assert!(
            format!("{err:#}").contains("failed to sync parent directory"),
            "Round 52 P2-5 (absent): expected parent-dir sync error, got: {err:#}"
        );
        assert!(
            lock_observed_held.load(Ordering::SeqCst),
            "Round 52 P2-5 (absent): immediate finalization rollback hook must have fired under lock"
        );
        assert!(
            !tokens_path.exists(),
            "Round 52 P2-5 (absent): newly published owner must be removed on finalization failure"
        );
    }

    // (b) Recovered invite-only store (from `.cryohub-tokens.json.cryo-tx/orig`)
    //     + parent-dir sync EIO -> immediate rollback restores the recovered
    //     invite-only store WHILE the exclusive token lock is still held!
    {
        let dir = tmp.path().join("recovered");
        std::fs::create_dir_all(&dir).unwrap();
        let tokens_path = dir.join("cryohub-tokens.json");
        let lock_path = crate::hub::tokens::tokens_lock_path(&tokens_path);
        let tx_dir = crate::hub::tokens::tokens_tx_dir(&tokens_path);
        std::fs::create_dir_all(&tx_dir).unwrap();
        let invite_only = r#"{"owner":null,"invites":[{"name":"alice","token":"inv-r52","chambers":["lab"],"access":"collaborator"}]}"#;
        std::fs::write(tx_dir.join("orig"), invite_only).unwrap();

        let lock_observed_held = Arc::new(AtomicBool::new(false));
        let flag = lock_observed_held.clone();
        let tp_hook = tokens_path.clone();
        // First hook fires on `save_tokens_checked_returning_receipt` (AFTER
        // interrupted-tx recovery succeeded): inject one-shot parent-dir sync
        // EIO AND arm second hook for immediate finalization rollback!
        crate::persistence::set_test_pre_mutate_hook(Some(Box::new(move |p| {
            if p == tp_hook {
                crate::persistence::set_test_fail_parent_dir_sync(true);
                let tp2 = tp_hook.clone();
                let lp2 = lock_path.clone();
                let f2 = flag.clone();
                crate::persistence::set_test_pre_mutate_hook(Some(Box::new(move |q| {
                    if q == tp2 {
                        assert!(
                            crate::persistence::FileLock::try_lock_exclusive(&lp2)
                                .unwrap()
                                .is_none(),
                            "Round 52 P2-5 (recovered): token lock MUST still be held during immediate finalization rollback"
                        );
                        f2.store(true, Ordering::SeqCst);
                    }
                })));
            }
        })));
        let err = crate::hub::ensure_owner_token_with_receipt_at(&tokens_path).unwrap_err();
        crate::persistence::set_test_pre_mutate_hook(None);
        crate::persistence::set_test_fail_parent_dir_sync(false);
        assert!(
            format!("{err:#}").contains("failed to sync parent directory"),
            "Round 52 P2-5 (recovered): expected parent-dir sync error, got: {err:#}"
        );
        assert!(
            lock_observed_held.load(Ordering::SeqCst),
            "Round 52 P2-5 (recovered): immediate rollback hook must have fired under lock"
        );
        let restored = crate::hub::tokens::load_tokens(&tokens_path).unwrap();
        assert!(
            restored.owner.is_none(),
            "Round 52 P2-5 (recovered): newly published owner must be rolled back"
        );
        assert_eq!(restored.invites.len(), 1);
        assert_eq!(restored.invites[0].name, "alice");
    }

    // (c) Concurrent replacement arriving before immediate finalization rollback
    //     MUST be preserved untouched (never overwritten or deleted)!
    {
        let dir = tmp.path().join("concurrent");
        std::fs::create_dir_all(&dir).unwrap();
        let tokens_path = dir.join("cryohub-tokens.json");
        let external_store = r#"{"owner":"external-owner-keep","invites":[{"name":"carol","token":"inv-carol","chambers":["lab"],"access":"visitor"}]}"#;
        let tp_hook = tokens_path.clone();
        crate::persistence::set_test_fail_parent_dir_sync(true);
        crate::persistence::set_test_pre_mutate_hook(Some(Box::new(move |p| {
            if p == tp_hook {
                // Simulate concurrent replacement before immediate finalization
                // rollback removes the newly published file.
                let fresh = tp_hook.with_extension("ext");
                std::fs::write(&fresh, external_store).unwrap();
                std::fs::rename(&fresh, &tp_hook).unwrap();
            }
        })));
        let err = crate::hub::ensure_owner_token_with_receipt_at(&tokens_path).unwrap_err();
        crate::persistence::set_test_pre_mutate_hook(None);
        crate::persistence::set_test_fail_parent_dir_sync(false);
        assert!(
            format!("{err:#}").contains("also failed to roll back published token store"),
            "Round 52 P2-5 (concurrent): expected refused rollback error, got: {err:#}"
        );
        let preserved = crate::hub::tokens::load_tokens(&tokens_path).unwrap();
        assert_eq!(preserved.owner.as_deref(), Some("external-owner-keep"));
        assert!(preserved.invites.iter().any(|i| i.name == "carol"));
    }

    // (d) & (e) Round 53 P2-1: `set_test_fail_aside_file_remove` AND
    //     `set_test_fail_aside_dir_remove` against an existing invite-only
    //     store leave `.cryohub-tokens.json.cryo-tx/` present after clean
    //     publication -> immediate rollback MUST clear the verified leftover
    //     transaction artifacts first (avoiding `ScopedAsideDir::create_at_exact`
    //     EEXIST collision!) and restore the invite-only store cleanly with
    //     zero leftover `.cryohub-tokens.json.cryo-tx/`!
    for (case_name, fail_file) in [("aside_file_remove", true), ("aside_dir_remove", false)] {
        let dir = tmp.path().join(case_name);
        std::fs::create_dir_all(&dir).unwrap();
        let tokens_path = dir.join("cryohub-tokens.json");
        let tx_dir = crate::hub::tokens::tokens_tx_dir(&tokens_path);
        let invite_only = r#"{"owner":null,"invites":[{"name":"alice","token":"inv-r53","chambers":["lab"],"access":"collaborator"}]}"#;
        std::fs::write(&tokens_path, invite_only).unwrap();

        if fail_file {
            crate::persistence::set_test_fail_aside_file_remove(true);
        } else {
            crate::persistence::set_test_fail_aside_dir_remove(true);
        }
        let err = crate::hub::ensure_owner_token_with_receipt_at(&tokens_path).unwrap_err();
        crate::persistence::set_test_fail_aside_file_remove(false);
        crate::persistence::set_test_fail_aside_dir_remove(false);
        let msg = format!("{err:#}");
        assert!(
            !msg.contains("also failed to roll back published token store"),
            "Round 53 P2-1 ({case_name}): immediate rollback must not collide with leftover tx_dir:\n{msg}"
        );
        assert!(
            !tx_dir.exists(),
            "Round 53 P2-1 ({case_name}): leftover tx_dir must be cleaned up"
        );
        let restored = crate::hub::tokens::load_tokens(&tokens_path).unwrap();
        assert!(
            restored.owner.is_none(),
            "Round 53 P2-1 ({case_name}): newly published owner must be rolled back"
        );
        assert_eq!(restored.invites.len(), 1);
        assert_eq!(restored.invites[0].name, "alice");
    }
}

/// Round 54 P2-4: Two independent `AuthCtx` instances on the same token file —
/// an interrupted publication from one writer (leaving BOTH the live file AND
/// nonempty `.cryo-tx/orig`) MUST cause the second live `AuthCtx` to fail
/// closed on reload (rejecting BOTH old and new tokens, matching startup
/// rejection), and recover automatically once `.cryo-tx` is cleared!
#[test]
fn round54_p2_4_live_auth_ctx_rejects_interrupted_tx_from_peer_writer() {
    let tmp = tempfile::tempdir().unwrap();
    let tokens_path = tmp.path().join("cryohub-tokens.json");
    let tx_dir = crate::hub::tokens::tokens_tx_dir(&tokens_path);
    std::fs::write(
        &tokens_path,
        r#"{"owner":"owner-old","invites":[{"name":"alice","token":"inv-old","chambers":["lab"],"access":"collaborator"}]}"#,
    )
    .unwrap();

    let ctx_writer = AuthCtx::load(&tokens_path).unwrap();
    let ctx_reader = AuthCtx::load(&tokens_path).unwrap();
    assert_eq!(ctx_reader.resolve("owner-old"), Some(Role::Owner));

    // Simulate an interrupted publication from `ctx_writer` where the new file
    // published cleanly but removing `.cryo-tx/orig` failed, leaving BOTH the
    // regular destination AND nonempty `.cryo-tx/orig` on disk.
    crate::persistence::set_test_fail_aside_file_remove(true);
    let mut_err = ctx_writer
        .mutate(|store| {
            store.owner = Some("owner-new".to_string());
            Ok(())
        })
        .unwrap_err();
    crate::persistence::set_test_fail_aside_file_remove(false);
    assert!(
        matches!(mut_err, crate::hub::auth::MutateError::Persist(_)),
        "expected Persist error on aside file removal failure"
    );
    assert!(
        tx_dir.join("orig").exists() && tokens_path.exists(),
        "test setup must leave both live file and nonempty .cryo-tx/orig"
    );

    // Startup rejects this ambiguous store...
    assert!(
        AuthCtx::load(&tokens_path).is_err(),
        "fresh startup AuthCtx::load must reject ambiguous interrupted tx"
    );
    // ...and the independent live `ctx_reader` MUST ALSO fail closed!
    assert_eq!(
        ctx_reader.resolve("owner-old"),
        None,
        "Round 54 P2-4: live AuthCtx must fail closed for old owner token on ambiguous interrupted tx"
    );
    assert_eq!(
        ctx_reader.resolve("owner-new"),
        None,
        "Round 54 P2-4: live AuthCtx must fail closed for new owner token on ambiguous interrupted tx"
    );
    assert_eq!(
        ctx_reader.resolve("inv-old"),
        None,
        "Round 54 P2-4: live AuthCtx must fail closed for invite token on ambiguous interrupted tx"
    );

    // Round 55 P2-5: Even if `ctx_reader` ALSO attempts a mutation while the
    // peer's `.cryo-tx/orig` is present (failing pre-publication recovery),
    // clearing `.cryo-tx` WITHOUT rewriting the live file MUST allow `ctx_reader`
    // to recover automatically instead of staying permanently locked in Conflict!
    let peer_mut_err = ctx_reader
        .mutate(|store| {
            store.owner = Some("bob-attempt".to_string());
            Ok(())
        })
        .unwrap_err();
    assert!(
        matches!(peer_mut_err, crate::hub::auth::MutateError::Persist(_)),
        "Round 55 P2-5: peer mutation during unresolved .cryo-tx must fail with Persist"
    );
    assert_eq!(
        ctx_reader.resolve("owner-new"),
        None,
        "Round 55 P2-5: ctx_reader must remain failed closed while .cryo-tx persists"
    );

    // Once the operator resolves the interrupted transaction marker WITHOUT
    // modifying the live file, `ctx_reader` automatically recovers on next sync!
    std::fs::remove_dir_all(&tx_dir).unwrap();
    assert_eq!(
        ctx_reader.resolve("owner-new"),
        Some(Role::Owner),
        "Round 54 P2-4 & Round 55 P2-5: live AuthCtx must recover cleanly once .cryo-tx is resolved"
    );
}
