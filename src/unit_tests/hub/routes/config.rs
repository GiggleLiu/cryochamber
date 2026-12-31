use std::sync::Arc;

use axum::{extract::State, response::Json};

use super::{get_config, post_config, UpdateHostConfig};
use crate::hub::state::AppState;

#[tokio::test]
async fn host_default_agent_round_trips_to_disk_and_live_state() {
    let config_home = tempfile::tempdir().unwrap();
    let state_home = tempfile::tempdir().unwrap();
    let _env = crate::test_support::EnvVarGuard::set_paths(&[
        ("XDG_CONFIG_HOME", config_home.path()),
        ("XDG_STATE_HOME", state_home.path()),
    ]);
    let workspace = tempfile::tempdir().unwrap();
    let app = Arc::new(AppState::local_only(workspace.path().to_path_buf()));

    let (status, Json(body)) = post_config(
        State(app.clone()),
        Json(UpdateHostConfig {
            default_agent: "/bin/sh -c true".to_string(),
        }),
    )
    .await;

    assert_eq!(status, axum::http::StatusCode::OK);
    assert_eq!(body["default_agent"], "/bin/sh -c true");
    assert_eq!(
        get_config(State(app)).await.0.default_agent,
        "/bin/sh -c true"
    );
    assert_eq!(
        crate::hub::config::load_config().unwrap().default_agent,
        "/bin/sh -c true"
    );
}

#[tokio::test]
async fn host_default_agent_rejects_empty_or_invalid_commands() {
    let config_home = tempfile::tempdir().unwrap();
    let state_home = tempfile::tempdir().unwrap();
    let _env = crate::test_support::EnvVarGuard::set_paths(&[
        ("XDG_CONFIG_HOME", config_home.path()),
        ("XDG_STATE_HOME", state_home.path()),
    ]);
    let workspace = tempfile::tempdir().unwrap();
    let app = Arc::new(AppState::local_only(workspace.path().to_path_buf()));

    for value in [
        "   ",
        "'unterminated",
        "definitely-not-an-installed-cryo-agent",
    ] {
        let (status, _) = post_config(
            State(app.clone()),
            Json(UpdateHostConfig {
                default_agent: value.to_string(),
            }),
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::BAD_REQUEST);
    }
    assert!(!crate::hub::paths::hub_config_path().exists());
}

#[tokio::test]
async fn host_default_agent_returns_conflict_while_hub_transaction_lock_is_held() {
    let config_home = tempfile::tempdir().unwrap();
    let state_home = tempfile::tempdir().unwrap();
    let _env = crate::test_support::EnvVarGuard::set_paths(&[
        ("XDG_CONFIG_HOME", config_home.path()),
        ("XDG_STATE_HOME", state_home.path()),
    ]);
    let workspace = tempfile::tempdir().unwrap();
    let app = Arc::new(AppState::local_only(workspace.path().to_path_buf()));

    let _held_lock = crate::hub::config::acquire_hub_lock().unwrap();
    let (status, Json(body)) = super::post_config_with_lock_timeout(
        app,
        UpdateHostConfig {
            default_agent: "/bin/sh -c true".to_string(),
        },
        std::time::Duration::from_millis(60),
    )
    .await;

    assert_eq!(status, axum::http::StatusCode::CONFLICT);
    assert!(body["error"]
        .as_str()
        .unwrap_or("")
        .contains("currently locked"));
}

#[test]
fn hub_transaction_lock_serializes_shared_service_across_distinct_xdg_config_homes() {
    let cfg_a = tempfile::tempdir().unwrap();
    let cfg_b = tempfile::tempdir().unwrap();
    let shared_state = tempfile::tempdir().unwrap();

    let held_lock = {
        let _env = crate::test_support::EnvVarGuard::set_paths(&[
            ("XDG_STATE_HOME", shared_state.path()),
            ("XDG_CONFIG_HOME", cfg_a.path()),
        ]);
        crate::hub::config::try_acquire_hub_lock().unwrap()
    };

    // A second caller with a DIFFERENT XDG_CONFIG_HOME but the SAME XDG_STATE_HOME
    // (same OS service label) must still see contention on the service-identity lock.
    {
        let _env = crate::test_support::EnvVarGuard::set_paths(&[
            ("XDG_STATE_HOME", shared_state.path()),
            ("XDG_CONFIG_HOME", cfg_b.path()),
        ]);
        assert!(
            crate::hub::config::try_acquire_hub_lock().is_err(),
            "service-identity lock must serialize commands across differing XDG_CONFIG_HOME dirs"
        );
    }

    drop(held_lock);
    let _env = crate::test_support::EnvVarGuard::set_paths(&[
        ("XDG_STATE_HOME", shared_state.path()),
        ("XDG_CONFIG_HOME", cfg_b.path()),
    ]);
    assert!(crate::hub::config::try_acquire_hub_lock().is_ok());
}

#[cfg(unix)]
#[test]
fn round57_p3_2_and_p3_8_lock_dedup_symlink_rejection_and_checked_config_save() {
    // 1. R57-P3-2: Hard-linked lock files referencing the same inode must
    //    deduplicate cleanly instead of self-deadlocking `acquire_hub_lock`,
    //    while a symlink leaf at `cryohub.lock` must be rejected!
    let cfg_home = tempfile::tempdir().unwrap();
    let state_home = tempfile::tempdir().unwrap();
    let cfg_dir = cfg_home.path().join("cryo");
    let svc_dir = crate::hub::paths::hub_service_dir_for_state_home(state_home.path());
    std::fs::create_dir_all(&cfg_dir).unwrap();
    std::fs::create_dir_all(&svc_dir).unwrap();
    let cfg_lock = cfg_dir.join("cryohub.lock");
    let svc_lock = svc_dir.join("cryohub-service.lock");
    std::fs::write(&cfg_lock, "").unwrap();
    std::fs::hard_link(&cfg_lock, &svc_lock).unwrap();
    {
        let _env = crate::test_support::EnvVarGuard::set_paths(&[
            ("XDG_CONFIG_HOME", cfg_home.path()),
            ("XDG_STATE_HOME", state_home.path()),
        ]);
        let lock = crate::hub::config::acquire_hub_lock().expect(
            "R57-P3-2: hard-linked lock files must deduplicate by (dev, ino) without self-deadlock",
        );
        drop(lock);
    }

    // Replace cfg_lock with a symlink leaf -> must be rejected!
    let target = cfg_home.path().join("outside.lock");
    std::fs::write(&target, "").unwrap();
    std::fs::remove_file(&cfg_lock).unwrap();
    std::os::unix::fs::symlink(&target, &cfg_lock).unwrap();
    {
        let _env = crate::test_support::EnvVarGuard::set_paths(&[
            ("XDG_CONFIG_HOME", cfg_home.path()),
            ("XDG_STATE_HOME", state_home.path()),
        ]);
        assert!(
            crate::hub::config::acquire_hub_lock().is_err(),
            "R57-P3-2: symlink lock leaf must be rejected via O_NOFOLLOW"
        );
    }

    // 2. R57-P3-8: `save_config_checked_at` must reject an intervening external
    //    edit to `cryohub.toml` and preserve the external edit intact!
    let cfg_path = cfg_dir.join("cryohub.toml");
    let initial =
        "host = \"127.0.0.1\"\nport = 8765\npublic = true\ndefault_agent = \"/bin/sh -c first\"\n";
    std::fs::write(&cfg_path, initial).unwrap();
    let (mut cfg, snapshot) = crate::hub::config::load_config_with_snapshot_at(&cfg_path).unwrap();
    let external_edit = "host = \"127.0.0.1\"\nport = 9999\npublic = true\ndefault_agent = \"/bin/sh -c external\"\n";
    std::fs::write(&cfg_path, external_edit).unwrap();
    cfg.default_agent = "/bin/sh -c console".to_string();
    let err =
        crate::hub::config::save_config_checked_at(&cfg_path, &cfg, snapshot.as_ref()).unwrap_err();
    assert!(
        crate::persistence::is_file_identity_mismatch(&err),
        "R57-P3-8: intervening external edit must return FileIdentityMismatchError, got: {err:#}"
    );
    assert_eq!(
        std::fs::read_to_string(&cfg_path).unwrap(),
        external_edit,
        "R57-P3-8: intervening external edit must be preserved untouched"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn round59_p2_5_post_config_rejects_retargeted_config_dir() {
    let tmp = tempfile::tempdir().unwrap();
    let cfg_home = tmp.path().join("cfg-home");
    let state_home = tmp.path().join("state-home");
    let dir_a = tmp.path().join("dir-a");
    let dir_b = tmp.path().join("dir-b");
    std::fs::create_dir_all(&cfg_home).unwrap();
    std::fs::create_dir_all(&state_home).unwrap();
    std::fs::create_dir_all(&dir_a).unwrap();
    std::fs::create_dir_all(&dir_b).unwrap();
    let cryo_link = cfg_home.join("cryo");
    std::os::unix::fs::symlink(&dir_a, &cryo_link).unwrap();

    let _env = crate::test_support::EnvVarGuard::set_paths(&[
        ("XDG_CONFIG_HOME", &cfg_home),
        ("XDG_STATE_HOME", &state_home),
    ]);
    let workspace = tempfile::tempdir().unwrap();
    let app = Arc::new(AppState::local_only(workspace.path().to_path_buf()));
    let pinned_a = crate::hub::config::PinnedConfigDirId::capture_existing(&dir_a)
        .unwrap()
        .unwrap();
    app.set_pinned_config_dir_id(pinned_a);
    let initial_agent = get_config(State(app.clone())).await.0.default_agent;

    // Atomically retarget `$XDG_CONFIG_HOME/cryo` symlink from `dir_a` -> `dir_b`.
    let next_link = cfg_home.join(".cryo-next");
    std::os::unix::fs::symlink(&dir_b, &next_link).unwrap();
    std::fs::rename(&next_link, &cryo_link).unwrap();

    let (status, Json(body)) = post_config(
        State(app.clone()),
        Json(UpdateHostConfig {
            default_agent: "/bin/sh -c retargeted".to_string(),
        }),
    )
    .await;

    assert_eq!(
        status,
        axum::http::StatusCode::CONFLICT,
        "R59-P2-5: POST /api/config must return 409 CONFLICT when config dir was retargeted after startup, got {body}"
    );
    assert!(
        !dir_b.join("cryohub.toml").exists() && !dir_a.join("cryohub.toml").exists(),
        "R59-P2-5: retargeted POST /api/config must NOT write cryohub.toml to dir B or dir A"
    );
    assert_eq!(
        get_config(State(app)).await.0.default_agent,
        initial_agent,
        "R59-P2-5: rejected POST /api/config must NOT mutate in-memory default_agent"
    );
}

/// Round 60 P2-3: Service-mode hub startup (`prepare_hub_startup_with_hook`)
/// MUST capture `PinnedConfigDirId` BEFORE reading `cryohub.toml`, use
/// canonical config/token paths throughout startup, and fail closed if the
/// configuration directory is retargeted between initial read and token init.
#[cfg(unix)]
#[tokio::test]
async fn round60_p2_3_startup_pins_identity_before_read_and_rejects_mid_startup_retarget() {
    let tmp = tempfile::tempdir().unwrap();
    let cfg_home = tmp.path().join("cfg-home");
    let state_home = tmp.path().join("state-home");
    let dir_a = tmp.path().join("dir-a");
    let dir_b = tmp.path().join("dir-b");
    let ws_a = tmp.path().join("ws-a");
    std::fs::create_dir_all(&cfg_home).unwrap();
    std::fs::create_dir_all(&state_home).unwrap();
    std::fs::create_dir_all(&dir_a).unwrap();
    std::fs::create_dir_all(&dir_b).unwrap();
    std::fs::create_dir_all(&ws_a).unwrap();
    std::fs::write(
        dir_a.join("cryohub.toml"),
        format!(
            "host = \"127.0.0.1\"\nport = 8765\npublic = true\nchamber_root = \"{}\"\ndefault_agent = \"/bin/sh -c dir-a\"\n",
            ws_a.display()
        ),
    )
    .unwrap();
    let cryo_link = cfg_home.join("cryo");
    std::os::unix::fs::symlink(&dir_a, &cryo_link).unwrap();

    let _env = crate::test_support::EnvVarGuard::set_paths(&[
        ("XDG_CONFIG_HOME", &cfg_home),
        ("XDG_STATE_HOME", &state_home),
    ]);

    // 1. Retargeting `$XDG_CONFIG_HOME/cryo` from `dir_a` -> `dir_b` after the
    //    config read and before DNS/token init MUST abort startup and NEVER
    //    create `cryohub-tokens.json` in `dir_b`!
    let cfg_home_hook = cfg_home.clone();
    let dir_b_hook = dir_b.clone();
    let cryo_link_hook = cryo_link.clone();
    let err = crate::hub::prepare_hub_startup_with_hook(
        None,
        None,
        None,
        None,
        None,
        None,
        Some(&move || {
            let next = cfg_home_hook.join(".cryo-next");
            std::os::unix::fs::symlink(&dir_b_hook, &next).unwrap();
            std::fs::rename(&next, &cryo_link_hook).unwrap();
        }),
    )
    .await
    .err()
    .expect("R60-P2-3: retargeting config dir mid-startup MUST fail startup");
    assert!(
        format!("{err:#}").contains("retargeted"),
        "R60-P2-3: expected retargeted startup error, got: {err:#}"
    );
    assert!(
        !dir_b.join("cryohub-tokens.json").exists(),
        "R60-P2-3: retargeted mid-startup must NOT touch or create tokens in dir B"
    );

    // 2. Restore link to `dir_a` and run a normal startup; verify it pins
    //    `dir_a` automatically so a post-startup retarget to `dir_b` is
    //    rejected by `POST /api/config`.
    let restore = cfg_home.join(".cryo-restore");
    std::os::unix::fs::symlink(&dir_a, &restore).unwrap();
    std::fs::rename(&restore, &cryo_link).unwrap();

    let (app, cfg, ctx, _addrs) =
        crate::hub::prepare_hub_startup_with_hook(None, None, None, None, None, None, None)
            .await
            .expect("R60-P2-3: non-retargeted startup should succeed");
    assert!(ctx.is_some());
    assert_eq!(cfg.default_agent, "/bin/sh -c dir-a");
    assert!(dir_a.join("cryohub-tokens.json").is_file());

    // Now retarget to `dir_b` AFTER startup and confirm POST /api/config rejects.
    let next2 = cfg_home.join(".cryo-next2");
    std::os::unix::fs::symlink(&dir_b, &next2).unwrap();
    std::fs::rename(&next2, &cryo_link).unwrap();

    let (status, Json(body)) = post_config(
        State(app.clone()),
        Json(UpdateHostConfig {
            default_agent: "/bin/sh -c retargeted-after-startup".to_string(),
        }),
    )
    .await;
    assert_eq!(
        status,
        axum::http::StatusCode::CONFLICT,
        "R60-P2-3: POST /api/config must return 409 CONFLICT using startup-captured PinnedConfigDirId, got {body}"
    );
    assert!(
        !dir_b.join("cryohub.toml").exists(),
        "R60-P2-3: rejected POST /api/config must NOT persist into dir B"
    );

    // 3. Round 61 P2-8: Foreground startup passes its pre-verified
    //    `PinnedConfigDirId` into `prepare_hub_startup_with_hook`. Replacing
    //    the directory at the EXACT SAME canonical pathname between lock
    //    release and server startup MUST be rejected!
    let orig_pinned_a = crate::hub::config::PinnedConfigDirId::capture_existing(&dir_a)
        .unwrap()
        .unwrap();
    let dir_a_moved = tmp.path().join("dir-a-moved");
    std::fs::rename(&dir_a, &dir_a_moved).unwrap();
    std::fs::create_dir_all(&dir_a).unwrap();
    std::fs::write(
        dir_a.join("cryohub.toml"),
        format!(
            "host = \"127.0.0.1\"\nport = 8765\npublic = true\nchamber_root = \"{}\"\ndefault_agent = \"/bin/sh -c replacement\"\n",
            ws_a.display()
        ),
    )
    .unwrap();
    let fg_cfg_path = dir_a.join("cryohub.toml");
    let fg_tok_path = dir_a.join("cryohub-tokens.json");
    let err_p28 = crate::hub::prepare_hub_startup_with_hook(
        Some("127.0.0.1".into()),
        Some(8765),
        Some(true),
        Some(&fg_cfg_path),
        Some(&fg_tok_path),
        Some(orig_pinned_a),
        None,
    )
    .await
    .err()
    .expect("R61-P2-8: same-pathname directory replacement before foreground startup MUST fail");
    assert!(
        format!("{err_p28:#}").contains("changed identity"),
        "R61-P2-8: expected changed-identity error, got: {err_p28:#}"
    );
    assert!(
        !fg_tok_path.exists(),
        "R61-P2-8: rejected foreground startup must NOT create tokens in the replacement directory"
    );
}

/// Round 62 P2-6: `POST /api/config` MUST normalize working-directory-dependent
/// `default_agent` commands (such as relative paths like `../.../worker --flag`)
/// to canonical absolute paths so newly created chambers can actually launch them.
#[cfg(unix)]
#[tokio::test]
async fn round62_p2_6_post_config_normalizes_relative_default_agent() {
    use std::os::unix::fs::PermissionsExt;

    let tmp = tempfile::tempdir().unwrap();
    let config_home = tmp.path().join("cfg");
    let state_home = tmp.path().join("state");
    let workspace = tmp.path().join("ws");
    let chamber_dir = workspace.join("fresh-chamber");
    std::fs::create_dir_all(&config_home).unwrap();
    std::fs::create_dir_all(&state_home).unwrap();
    std::fs::create_dir_all(&chamber_dir).unwrap();
    let _env = crate::test_support::EnvVarGuard::set_paths(&[
        ("XDG_CONFIG_HOME", &config_home),
        ("XDG_STATE_HOME", &state_home),
    ]);

    let worker = tmp.path().join("r62-rel-worker");
    std::fs::write(&worker, "#!/bin/sh\nexit 0\n").unwrap();
    std::fs::set_permissions(&worker, std::fs::Permissions::from_mode(0o755)).unwrap();
    let canon_worker = worker.canonicalize().unwrap();

    // Construct a relative path from `current_dir()` to `canon_worker` without
    // creating any file inside the repo or mutating the process cwd.
    let cwd = std::env::current_dir().unwrap().canonicalize().unwrap();
    let mut rel = std::path::PathBuf::new();
    for comp in cwd.components() {
        if matches!(comp, std::path::Component::Normal(_)) {
            rel.push("..");
        }
    }
    for comp in canon_worker.components() {
        if let std::path::Component::Normal(seg) = comp {
            rel.push(seg);
        }
    }
    assert!(!rel.is_absolute(), "precondition: path must be relative");

    let app = Arc::new(AppState::local_only(workspace));
    let (status, Json(body)) = post_config(
        State(app.clone()),
        Json(UpdateHostConfig {
            default_agent: format!("{} --flag", rel.display()),
        }),
    )
    .await;

    assert_eq!(status, axum::http::StatusCode::OK, "got: {body}");
    let expected = format!("{} --flag", canon_worker.display());
    assert_eq!(
        body["default_agent"].as_str().unwrap(),
        expected,
        "R62-P2-6: POST /api/config must normalize relative host default_agent to absolute path"
    );
    assert_eq!(
        crate::hub::config::load_config().unwrap().default_agent,
        expected,
        "R62-P2-6: persisted cryohub.toml must store normalized absolute path"
    );
    crate::hub::lifecycle::validate_agent_command_in_dir(&chamber_dir, &expected).expect(
        "R62-P2-6: normalized host default_agent must resolve inside a newly created chamber",
    );
}

/// Round 67 P2-11 / P3-3 + Round 68 P3-8 regressions:
/// - Exercises the ACTUAL HTTP `POST /api/config` handler under a simulated
///   post-publication parent-directory fsync failure (`spawn_blocking` thread),
///   verifying BOTH disk rollback AND live in-memory `get_config` consistency.
/// - Verifies `PinnedConfigDirId` retains its directory FD across directory
///   rename + same-path replacement (detecting the swap reliably!).
#[cfg(unix)]
#[tokio::test]
async fn round67_p2_11_post_config_rolls_back_partial_publish_and_p3_3_pins_fd() {
    let tmp = tempfile::tempdir().unwrap();
    let config_home = tmp.path().join("cfg");
    let state_home = tmp.path().join("state");
    let workspace = tmp.path().join("ws");
    std::fs::create_dir_all(config_home.join("cryo")).unwrap();
    std::fs::create_dir_all(&state_home).unwrap();
    std::fs::create_dir_all(&workspace).unwrap();
    let _env = crate::test_support::EnvVarGuard::set_paths(&[
        ("XDG_CONFIG_HOME", &config_home),
        ("XDG_STATE_HOME", &state_home),
    ]);

    let cryo_dir = config_home.join("cryo");
    let cfg_path = cryo_dir.join("cryohub.toml");
    let orig_toml = "host = \"127.0.0.1\"\nport = 8765\ndefault_agent = \"/bin/sh\"\n";
    std::fs::write(&cfg_path, orig_toml).unwrap();

    // R67-P3-3 / R68-P3-8: Captured PinnedConfigDirId retains its open dir FD
    // across clones/AppState lifetime and rejects same-path directory swap!
    let pinned = crate::hub::config::PinnedConfigDirId::capture_existing(&cryo_dir)
        .unwrap()
        .expect("config dir exists");
    let app = Arc::new(AppState::local_only(workspace));
    app.set_pinned_config_dir_id(pinned.clone());

    // First verify normal HTTP POST /api/config sets live default_agent = "/bin/sh".
    let (ok_status, _) = post_config(
        State(app.clone()),
        Json(UpdateHostConfig {
            default_agent: "/bin/sh".into(),
        }),
    )
    .await;
    assert_eq!(ok_status, axum::http::StatusCode::OK);
    let baseline_toml = std::fs::read_to_string(&cfg_path).unwrap();

    // Inject parent-dir sync EIO on the actual HTTP `POST /api/config` handler
    // (`spawn_blocking` writer thread): must return 500, roll back
    // `cryohub.toml` cleanly to `baseline_toml`, AND keep live `get_config`
    // `default_agent == "/bin/sh"`!
    crate::persistence::set_test_fail_parent_dir_sync_once_any_thread(true);
    let (err_status, Json(err_body)) = post_config(
        State(app.clone()),
        Json(UpdateHostConfig {
            default_agent: "/bin/echo".into(),
        }),
    )
    .await;
    crate::persistence::set_test_fail_parent_dir_sync_once_any_thread(false);
    assert_eq!(
        err_status,
        axum::http::StatusCode::INTERNAL_SERVER_ERROR,
        "R68-P3-8: HTTP POST /api/config must fail on post-publish sync EIO: {err_body}"
    );
    assert_eq!(
        std::fs::read_to_string(&cfg_path).unwrap(),
        baseline_toml,
        "R68-P3-8: HTTP POST /api/config must roll back cryohub.toml to prior bytes!"
    );
    assert_eq!(
        get_config(State(app.clone())).await.0.default_agent,
        "/bin/sh",
        "R68-P3-8: live in-memory default_agent must stay consistent with rolled-back disk state!"
    );

    // Swap `cryo/` with a replacement directory at the exact same pathname:
    // because `pinned` retains the original open dir FD, the replacement MUST
    // get a distinct `(dev, ino)` and `POST /api/config` MUST reject it!
    let moved = tmp.path().join("moved-cryo");
    std::fs::rename(&cryo_dir, &moved).unwrap();
    std::fs::create_dir_all(&cryo_dir).unwrap();
    let replacement = crate::hub::config::PinnedConfigDirId::capture_existing(&cryo_dir)
        .unwrap()
        .expect("replacement dir exists");
    assert_ne!(
        pinned, replacement,
        "R68-P3-8: retained FD prevents inode recycling across same-path directory swap"
    );
    let (swap_status, _) = post_config(
        State(app.clone()),
        Json(UpdateHostConfig {
            default_agent: "/bin/echo".into(),
        }),
    )
    .await;
    assert_eq!(
        swap_status,
        axum::http::StatusCode::CONFLICT,
        "R68-P3-8: HTTP POST /api/config must reject retargeted config dir"
    );
    drop(app);
}

#[tokio::test]
async fn worker_agent_profiles_appear_in_config_and_save_by_profile_id() {
    let config_home = tempfile::tempdir().unwrap();
    let state_home = tempfile::tempdir().unwrap();
    let _env = crate::test_support::EnvVarGuard::set_paths(&[
        ("XDG_CONFIG_HOME", config_home.path()),
        ("XDG_STATE_HOME", state_home.path()),
    ]);
    let workspace = tempfile::tempdir().unwrap();
    let agents_path = config_home.path().join("cryo").join("cryohub-agents.toml");
    std::fs::create_dir_all(agents_path.parent().unwrap()).unwrap();
    crate::persistence::write_durable(
        &agents_path,
        r#"
default_agent = "codex-fast"

[[agents]]
id = "codex-fast"
name = "Codex Fast"
command = "/bin/sh -c true"

[agents.env]
OPENAI_API_KEY = "sk-top-secret-999"

[[agents]]
id = "sh-echo"
name = "Shell Echo"
command = "/bin/echo ok"
"#,
    )
    .unwrap();

    let worker_agents = Arc::new(crate::hub::agents::WorkerAgentHub::with_config_path(
        agents_path,
    ));
    let app = Arc::new(
        AppState::local_only(workspace.path().to_path_buf()).with_worker_agents(worker_agents),
    );

    let initial = get_config(State(app.clone())).await.0;
    assert_eq!(initial.default_agent, "profile:codex-fast");
    assert_eq!(initial.worker_agents_error, None);
    assert_eq!(initial.worker_agents.len(), 2);
    assert_eq!(initial.worker_agents[0].id, "profile:codex-fast");
    assert_eq!(initial.worker_agents[0].name, "Codex Fast");
    assert!(initial.worker_agents[0].default);
    assert!(initial.worker_agents[0].configured);
    let initial_json = serde_json::to_string(&initial).unwrap();
    assert!(!initial_json.contains("sk-top-secret-999"));
    assert!(!initial_json.contains("OPENAI_API_KEY"));

    let (status, Json(body)) = post_config(
        State(app.clone()),
        Json(UpdateHostConfig {
            default_agent: "sh-echo".to_string(),
        }),
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::OK, "body={body}");
    assert_eq!(body["default_agent"], "profile:sh-echo");
    let body_str = body.to_string();
    assert!(!body_str.contains("sk-top-secret-999"));
    assert!(!body_str.contains("OPENAI_API_KEY"));
    assert_eq!(
        get_config(State(app.clone())).await.0.default_agent,
        "profile:sh-echo"
    );
    assert_eq!(
        crate::hub::config::load_config().unwrap().default_agent,
        "profile:sh-echo"
    );

    // Explicitly saving a raw command outside configured profiles persists it
    // without being shadowed back to the profile default, and marks only that
    // raw command as default in `worker_agents`.
    let (status, Json(raw_body)) = post_config(
        State(app.clone()),
        Json(UpdateHostConfig {
            default_agent: "/bin/sh -c raw".to_string(),
        }),
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::OK, "raw_body={raw_body}");
    assert_eq!(raw_body["default_agent"], "/bin/sh -c raw");
    let after_raw = get_config(State(app)).await.0;
    assert_eq!(after_raw.default_agent, "/bin/sh -c raw");
    assert_eq!(after_raw.worker_agents[0].id, "/bin/sh -c raw");
    assert!(after_raw.worker_agents[0].default);
    assert!(!after_raw.worker_agents[0].configured);
    assert!(after_raw.worker_agents[1..].iter().all(|a| !a.default));
}
