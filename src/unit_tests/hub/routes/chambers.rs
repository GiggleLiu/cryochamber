use super::*;

#[tokio::test]
async fn get_chambers_lists_workspace_scans() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("alpha")).unwrap();
    let cfg = crate::config::CryoConfig::default();
    crate::config::save_config(&dir.path().join("alpha").join("cryo.toml"), &cfg).unwrap();

    let app = Arc::new(AppState::local_only(dir.path().to_path_buf()));
    app.refresh();

    let Json(v) = get_chambers(State(app), None).await;
    let arr = v.as_array().unwrap();
    assert_eq!(arr.len(), 1);
    assert_eq!(arr[0]["name"], "alpha");
}

#[tokio::test]
async fn refresh_picks_up_new_chamber() {
    let dir = tempfile::tempdir().unwrap();
    let app = Arc::new(AppState::local_only(dir.path().to_path_buf()));
    let Json(initial) = get_chambers(State(app.clone()), None).await;
    assert_eq!(initial.as_array().unwrap().len(), 0);

    let new_dir = dir.path().join("beta");
    std::fs::create_dir_all(&new_dir).unwrap();
    let cfg = crate::config::CryoConfig::default();
    crate::config::save_config(&new_dir.join("cryo.toml"), &cfg).unwrap();

    let Json(after) = post_refresh(State(app)).await;
    let arr = after.as_array().unwrap();
    assert_eq!(arr.len(), 1);
    assert_eq!(arr[0]["name"], "beta");
}

#[tokio::test]
async fn get_chambers_refreshes_runtime_fields_from_disk() {
    let dir = tempfile::tempdir().unwrap();
    let alpha = dir.path().join("alpha");
    std::fs::create_dir_all(&alpha).unwrap();
    let cfg = crate::config::CryoConfig::default();
    crate::config::save_config(&alpha.join("cryo.toml"), &cfg).unwrap();
    crate::state::save_state(
        &crate::state::state_path(&alpha),
        &crate::state::CryoState {
            session_number: 5,
            pid: None,
            agent_override: None,
            max_session_duration_override: None,
            instance_id: None,
            run_id: None,
            session_active: false,
            previous_session_crashed: false,
        },
    )
    .unwrap();
    std::fs::write(
        alpha.join("cryo.log"),
        "--- CRYO SESSION 5 | 2026-04-20T16:32:59Z ---\n\
         task: Continue the plan\n\
         agent: opencode\n\
         [16:33:52] hibernate: plan complete, exit=0, summary=\"done\"\n\
         --- CRYO END ---\n",
    )
    .unwrap();

    let app = Arc::new(AppState::local_only(dir.path().to_path_buf()));
    let mut stale = crate::hub::discovery::scan_workspace(dir.path());
    for entry in stale.values_mut() {
        entry.running = true;
        entry.completed = false;
    }
    *app.chambers.write().unwrap() = stale;

    let Json(v) = get_chambers(State(app), None).await;
    let arr = v.as_array().unwrap();
    assert_eq!(arr.len(), 1);
    assert_eq!(arr[0]["running"], false);
    assert_eq!(arr[0]["completed"], true);
    assert_eq!(arr[0]["session"], 5);
}

#[tokio::test]
async fn get_chambers_includes_agent_running_from_disk() {
    let dir = tempfile::tempdir().unwrap();
    let alpha = dir.path().join("alpha");
    std::fs::create_dir_all(&alpha).unwrap();
    let cfg = crate::config::CryoConfig::default();
    crate::config::save_config(&alpha.join("cryo.toml"), &cfg).unwrap();
    std::fs::write(
        alpha.join("timer.json"),
        format!(
            r#"{{
                "session_number": 6,
                "pid": {},
                "session_active": true
            }}"#,
            std::process::id()
        ),
    )
    .unwrap();

    let app = Arc::new(AppState::local_only(dir.path().to_path_buf()));
    app.refresh();

    let Json(v) = get_chambers(State(app), None).await;
    let arr = v.as_array().unwrap();
    assert_eq!(arr.len(), 1);
    assert_eq!(arr[0]["running"], true);
    assert_eq!(arr[0]["agent_running"], true);
}

#[tokio::test]
async fn chamber_list_is_filtered_for_invites() {
    // An invite must not learn that chambers outside its scope exist.
    let dir = tempfile::tempdir().unwrap();
    for name in ["alpha", "beta"] {
        let d = dir.path().join(name);
        std::fs::create_dir_all(&d).unwrap();
        let cfg = crate::config::CryoConfig::default();
        crate::config::save_config(&d.join("cryo.toml"), &cfg).unwrap();
    }
    let app = Arc::new(AppState::local_only(dir.path().to_path_buf()));
    app.refresh();
    let beta_id = app
        .chambers
        .read()
        .unwrap()
        .iter()
        .find(|(_, c)| c.name == "beta")
        .map(|(id, _)| id.clone())
        .expect("beta in index");

    let ids_of = |v: &serde_json::Value| -> Vec<String> {
        v.as_array()
            .unwrap()
            .iter()
            .map(|c| c["id"].as_str().unwrap().to_string())
            .collect()
    };

    let role = crate::hub::tokens::Role::Invite {
        name: "Alice".into(),
        chambers: vec![beta_id.clone()],
        access: crate::hub::tokens::InviteAccess::Collaborator,
    };
    let Json(scoped) = get_chambers(State(app.clone()), Some(axum::Extension(role))).await;
    assert_eq!(ids_of(&scoped), vec![beta_id]);

    // Owner and open mode still see both chambers.
    let Json(as_owner) = get_chambers(
        State(app.clone()),
        Some(axum::Extension(crate::hub::tokens::Role::Owner)),
    )
    .await;
    assert_eq!(ids_of(&as_owner).len(), 2);
    let Json(open) = get_chambers(State(app), None).await;
    assert_eq!(ids_of(&open).len(), 2);
}

mod validate_name {
    use crate::hub::routes::chambers::validate_chamber_name as v;

    #[test]
    fn accepts_simple_name() {
        assert!(v("alpha").is_ok());
        assert!(v("interstellar-traveler").is_ok());
        assert!(v("a_b_c-1").is_ok());
    }

    #[test]
    fn rejects_empty() {
        let err = v("").unwrap_err();
        assert!(err.contains("empty"));
    }

    #[test]
    fn rejects_too_long() {
        let n = "x".repeat(65);
        let err = v(&n).unwrap_err();
        assert!(err.contains("too long"));
    }

    #[test]
    fn rejects_slash_or_backslash() {
        assert!(v("a/b").is_err());
        assert!(v("a\\b").is_err());
    }

    #[test]
    fn rejects_dotdot_and_leading_dot() {
        assert!(v("..").is_err());
        assert!(v(".alpha").is_err());
    }

    #[test]
    fn rejects_whitespace() {
        assert!(v(" alpha").is_err());
        assert!(v("alpha beta").is_err());
        assert!(v("alpha\t").is_err());
    }

    #[test]
    fn rejects_control_chars() {
        assert!(v("alpha\nbeta").is_err());
        assert!(v("alpha\u{0007}").is_err());
    }
}

mod post_new {
    use crate::hub::routes::chambers::{
        post_new, post_new_with_cloner, validate_git_url, NewChamberPayload,
    };
    use crate::hub::state::AppState;
    use crate::test_support::EnvVarGuard;
    use axum::{extract::State, response::Json};
    use serde_json::json;
    use std::sync::Arc;

    #[tokio::test]
    async fn creates_new_chamber_returns_201_and_id() {
        let dir = tempfile::tempdir().unwrap();
        let app = Arc::new(AppState::local_only(dir.path().to_path_buf()));
        app.refresh();

        let resp = post_new(
            State(app.clone()),
            Json(NewChamberPayload {
                name: "alpha".into(),
                api_key_provider: None,
                api_key: None,
                model: None,
                start: false,
                ..Default::default()
            }),
        )
        .await;

        let (status, Json(body)) = resp;
        assert_eq!(status, axum::http::StatusCode::CREATED);
        assert!(body.get("id").is_some());
        assert_eq!(body["started"], false);
        assert_eq!(body["start_error"], serde_json::Value::Null);

        let alpha = dir.path().join("alpha");
        assert!(alpha.join("cryo.toml").exists());
        assert!(!alpha.join("AGENTS.md").exists());
        assert!(!alpha.join("AGENTS.md").exists());
        assert!(alpha.join("plan.md").exists());
        assert!(alpha.join("README.md").exists());
        assert!(alpha.join("NOTES.md").exists());
        assert!(alpha.join("messages/inbox").exists());
        assert!(alpha.join("messages/outbox").exists());

        let idx = app.chambers.read().unwrap();
        assert!(idx.values().any(|c| c.name == "alpha"));
    }

    #[tokio::test]
    async fn global_create_remembers_new_chamber_in_registry() {
        let state_home = tempfile::tempdir().unwrap();
        let _state = EnvVarGuard::set_path("XDG_STATE_HOME", state_home.path());
        let dir = tempfile::tempdir().unwrap();
        let app = Arc::new(AppState::with_discovery_options(
            dir.path().to_path_buf(),
            crate::hub::discovery::DiscoveryOptions::all_chambers(),
        ));

        let (status, Json(_body)) = post_new(
            State(app.clone()),
            Json(NewChamberPayload {
                name: "alpha".into(),
                api_key_provider: None,
                api_key: None,
                model: None,
                start: false,
                ..Default::default()
            }),
        )
        .await;

        assert_eq!(status, axum::http::StatusCode::CREATED);
        let alpha = dir.path().join("alpha");
        assert!(alpha.join("cryo.toml").exists());
        let alpha_canon = alpha.canonicalize().unwrap();
        assert!(app
            .chambers
            .read()
            .unwrap()
            .values()
            .any(|c| { c.name == "alpha" && c.path == alpha_canon }));
        assert!(crate::registry::list()
            .unwrap()
            .iter()
            .any(|entry| entry.dir == alpha_canon.display().to_string()));
    }

    #[tokio::test]
    async fn creates_new_chamber_without_api_key_provider() {
        let dir = tempfile::tempdir().unwrap();
        let app = Arc::new(
            AppState::with_discovery_options_and_agent(
                dir.path().to_path_buf(),
                crate::hub::discovery::DiscoveryOptions::local_only(),
                "pi".to_string(),
            )
            .with_worker_agents(Arc::new(
                crate::hub::agents::WorkerAgentHub::with_config_path(
                    dir.path().join("no-agents.toml"),
                ),
            )),
        );

        let (status, Json(_body)) = post_new(
            State(app),
            Json(NewChamberPayload {
                name: "alpha".into(),
                api_key_provider: None,
                api_key: None,
                model: None,
                start: false,
                ..Default::default()
            }),
        )
        .await;

        assert_eq!(status, axum::http::StatusCode::CREATED);
        let cfg = crate::config::load_config(&dir.path().join("alpha").join("cryo.toml"))
            .unwrap()
            .unwrap();
        assert_eq!(cfg.agent, "pi");
        assert!(
            cfg.provider.is_none(),
            "folded provider section should be optional unless filled in"
        );
        assert!(cfg.providers.is_empty());
    }

    #[tokio::test]
    async fn creates_new_chamber_with_configured_host_agent() {
        let dir = tempfile::tempdir().unwrap();
        let app = Arc::new(
            AppState::with_discovery_options_and_agent(
                dir.path().to_path_buf(),
                crate::hub::discovery::DiscoveryOptions::local_only(),
                "codex --model gpt-5".to_string(),
            )
            .with_worker_agents(Arc::new(
                crate::hub::agents::WorkerAgentHub::with_config_path(
                    dir.path().join("no-agents.toml"),
                ),
            )),
        );

        let (status, Json(_body)) = post_new(
            State(app),
            Json(NewChamberPayload {
                name: "alpha".into(),
                api_key_provider: None,
                api_key: None,
                model: None,
                start: false,
                ..Default::default()
            }),
        )
        .await;

        assert_eq!(status, axum::http::StatusCode::CREATED);
        let cfg = crate::config::load_config(&dir.path().join("alpha/cryo.toml"))
            .unwrap()
            .unwrap();
        assert_eq!(cfg.agent, "codex --model gpt-5");
    }

    #[tokio::test]
    async fn create_and_start_rejects_missing_agent_before_scaffolding() {
        let dir = tempfile::tempdir().unwrap();
        let app = Arc::new(
            AppState::with_discovery_options_and_agent(
                dir.path().to_path_buf(),
                crate::hub::discovery::DiscoveryOptions::local_only(),
                "definitely-not-an-installed-cryo-agent".to_string(),
            )
            .with_worker_agents(Arc::new(
                crate::hub::agents::WorkerAgentHub::with_config_path(
                    dir.path().join("no-agents.toml"),
                ),
            )),
        );

        let (status, Json(body)) = post_new(
            State(app),
            Json(NewChamberPayload {
                name: "alpha".into(),
                api_key_provider: None,
                api_key: None,
                model: None,
                start: true,
                ..Default::default()
            }),
        )
        .await;

        assert_eq!(status, axum::http::StatusCode::BAD_REQUEST);
        assert!(body["error"].as_str().unwrap().contains("not found"));
        assert!(
            !dir.path().join("alpha").exists(),
            "a failed preflight must not leave a half-created chamber"
        );
    }

    #[tokio::test]
    async fn opencode_host_default_keeps_opencode_provider_environment() {
        let dir = tempfile::tempdir().unwrap();
        let app = Arc::new(
            AppState::with_discovery_options_and_agent(
                dir.path().to_path_buf(),
                crate::hub::discovery::DiscoveryOptions::local_only(),
                "opencode".to_string(),
            )
            .with_worker_agents(Arc::new(
                crate::hub::agents::WorkerAgentHub::with_config_path(
                    dir.path().join("no-agents.toml"),
                ),
            )),
        );

        let (status, Json(_body)) = post_new(
            State(app),
            Json(NewChamberPayload {
                name: "alpha".into(),
                api_key_provider: Some("openai".into()),
                api_key: Some("sk-test".into()),
                model: Some("gpt-5.4".into()),
                start: false,
                ..Default::default()
            }),
        )
        .await;

        assert_eq!(status, axum::http::StatusCode::CREATED);
        let cfg = crate::config::load_config(&dir.path().join("alpha/cryo.toml"))
            .unwrap()
            .unwrap();
        assert_eq!(cfg.agent, "opencode");
        let env = &cfg.provider.unwrap().env;
        assert_eq!(env.get("OPENCODE_PROVIDER").unwrap(), "openai");
        assert_eq!(env.get("OPENCODE_MODEL").unwrap(), "gpt-5.4");
    }

    #[tokio::test]
    async fn refuses_a_model_the_host_agent_would_silently_ignore() {
        // Codex takes its model from its own command line. Accepting the
        // owner's model and writing it nowhere would scaffold a chamber that
        // quietly runs a different model than the one they picked.
        let dir = tempfile::tempdir().unwrap();
        let app = Arc::new(
            AppState::with_discovery_options_and_agent(
                dir.path().to_path_buf(),
                crate::hub::discovery::DiscoveryOptions::local_only(),
                "codex".to_string(),
            )
            .with_worker_agents(Arc::new(
                crate::hub::agents::WorkerAgentHub::with_config_path(
                    dir.path().join("no-agents.toml"),
                ),
            )),
        );

        let (status, Json(body)) = post_new(
            State(app),
            Json(NewChamberPayload {
                name: "alpha".into(),
                api_key_provider: Some("openai".into()),
                api_key: Some("sk-test".into()),
                model: Some("gpt-5.4".into()),
                start: false,
                ..Default::default()
            }),
        )
        .await;

        assert_eq!(status, axum::http::StatusCode::BAD_REQUEST);
        assert!(
            body["error"].as_str().unwrap().contains("codex"),
            "the error should name the host agent: {body}"
        );
        assert!(
            !dir.path().join("alpha").exists(),
            "a rejected request must not leave a half-made chamber behind"
        );
    }

    #[tokio::test]
    async fn accepts_a_provider_without_a_model_on_any_host_agent() {
        // The API key is universal, so provider-only setup still works for a
        // runner Cryohub has no model wiring for.
        let dir = tempfile::tempdir().unwrap();
        let app = Arc::new(
            AppState::with_discovery_options_and_agent(
                dir.path().to_path_buf(),
                crate::hub::discovery::DiscoveryOptions::local_only(),
                "codex".to_string(),
            )
            .with_worker_agents(Arc::new(
                crate::hub::agents::WorkerAgentHub::with_config_path(
                    dir.path().join("no-agents.toml"),
                ),
            )),
        );

        let (status, Json(_body)) = post_new(
            State(app),
            Json(NewChamberPayload {
                name: "alpha".into(),
                api_key_provider: Some("openai".into()),
                api_key: Some("sk-test".into()),
                model: None,
                start: false,
                ..Default::default()
            }),
        )
        .await;

        assert_eq!(status, axum::http::StatusCode::CREATED);
        let cfg = crate::config::load_config(&dir.path().join("alpha/cryo.toml"))
            .unwrap()
            .unwrap();
        assert_eq!(cfg.agent, "codex");
        let env = &cfg.provider.unwrap().env;
        assert_eq!(env.get("OPENAI_API_KEY").unwrap(), "sk-test");
    }

    #[tokio::test]
    async fn creates_new_chamber_with_selected_api_key_provider() {
        let dir = tempfile::tempdir().unwrap();
        let app = Arc::new(
            AppState::with_discovery_options_and_agent(
                dir.path().to_path_buf(),
                crate::hub::discovery::DiscoveryOptions::local_only(),
                "pi".to_string(),
            )
            .with_worker_agents(Arc::new(
                crate::hub::agents::WorkerAgentHub::with_config_path(
                    dir.path().join("no-agents.toml"),
                ),
            )),
        );

        let (status, Json(_body)) = post_new(
            State(app),
            Json(NewChamberPayload {
                name: "alpha".into(),
                api_key_provider: Some("openai".into()),
                api_key: Some("sk-openai-test".into()),
                model: Some("gpt-5".into()),
                start: false,
                ..Default::default()
            }),
        )
        .await;

        assert_eq!(status, axum::http::StatusCode::CREATED);
        let cfg = crate::config::load_config(&dir.path().join("alpha").join("cryo.toml"))
            .unwrap()
            .unwrap();
        assert_eq!(cfg.agent, "pi --provider openai --model gpt-5");
        let provider = cfg
            .provider
            .as_ref()
            .expect("provider should be configured");
        assert_eq!(provider.name, "openai");
        assert!(cfg.providers.is_empty());
        assert!(!provider.env.contains_key("OPENCODE_PROVIDER"));
        assert!(!provider.env.contains_key("OPENCODE_MODEL"));
        assert_eq!(
            provider.env.get("OPENAI_API_KEY").unwrap(),
            "sk-openai-test"
        );
    }

    #[tokio::test]
    async fn creates_new_chamber_with_custom_api_key_provider() {
        let dir = tempfile::tempdir().unwrap();
        let app = Arc::new(
            AppState::with_discovery_options_and_agent(
                dir.path().to_path_buf(),
                crate::hub::discovery::DiscoveryOptions::local_only(),
                "pi".to_string(),
            )
            .with_worker_agents(Arc::new(
                crate::hub::agents::WorkerAgentHub::with_config_path(
                    dir.path().join("no-agents.toml"),
                ),
            )),
        );

        let (status, Json(_body)) = post_new(
            State(app),
            Json(NewChamberPayload {
                name: "alpha".into(),
                api_key_provider: Some("my-provider".into()),
                api_key: Some("sk-custom-test".into()),
                model: Some("my-model".into()),
                start: false,
                ..Default::default()
            }),
        )
        .await;

        assert_eq!(status, axum::http::StatusCode::CREATED);
        let cfg = crate::config::load_config(&dir.path().join("alpha").join("cryo.toml"))
            .unwrap()
            .unwrap();
        let provider = cfg.provider.as_ref().expect("provider");
        assert_eq!(cfg.agent, "pi --provider my-provider --model my-model");
        assert_eq!(provider.name, "my-provider");
        assert!(!provider.env.contains_key("OPENCODE_PROVIDER"));
        assert!(!provider.env.contains_key("OPENCODE_MODEL"));
        assert_eq!(
            provider.env.get("MY_PROVIDER_API_KEY").unwrap(),
            "sk-custom-test"
        );
    }

    #[tokio::test]
    async fn empty_name_rejected_400() {
        let dir = tempfile::tempdir().unwrap();
        let app = Arc::new(AppState::local_only(dir.path().to_path_buf()));
        let (status, Json(body)) = post_new(
            State(app),
            Json(NewChamberPayload {
                name: "".into(),
                api_key_provider: None,
                api_key: None,
                model: None,
                start: false,
                ..Default::default()
            }),
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::BAD_REQUEST);
        assert_eq!(body["error"], "name is empty");
    }

    #[tokio::test]
    async fn name_with_slash_rejected_400() {
        let dir = tempfile::tempdir().unwrap();
        let app = Arc::new(AppState::local_only(dir.path().to_path_buf()));
        let (status, Json(body)) = post_new(
            State(app),
            Json(NewChamberPayload {
                name: "a/b".into(),
                api_key_provider: None,
                api_key: None,
                model: None,
                start: false,
                ..Default::default()
            }),
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::BAD_REQUEST);
        assert_eq!(body["error"], "name contains illegal characters");
    }

    #[tokio::test]
    async fn empty_api_key_rejected_400() {
        let dir = tempfile::tempdir().unwrap();
        let app = Arc::new(AppState::local_only(dir.path().to_path_buf()));
        let (status, Json(body)) = post_new(
            State(app),
            Json(NewChamberPayload {
                name: "alpha".into(),
                api_key_provider: Some("anthropic".into()),
                api_key: Some("   ".into()),
                model: None,
                start: false,
                ..Default::default()
            }),
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::BAD_REQUEST);
        assert_eq!(body["error"], "api key is empty");
    }

    #[tokio::test]
    async fn invalid_api_key_provider_rejected_400() {
        let dir = tempfile::tempdir().unwrap();
        let app = Arc::new(AppState::local_only(dir.path().to_path_buf()));
        let (status, Json(body)) = post_new(
            State(app),
            Json(NewChamberPayload {
                name: "alpha".into(),
                api_key_provider: Some("../escape".into()),
                api_key: Some("sk-test".into()),
                model: None,
                start: false,
                ..Default::default()
            }),
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::BAD_REQUEST);
        assert_eq!(
            body["error"],
            "api key provider contains illegal characters"
        );
    }

    #[tokio::test]
    async fn collision_with_existing_chamber_rejected_400() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("alpha")).unwrap();
        let cfg = crate::config::CryoConfig::default();
        crate::config::save_config(&dir.path().join("alpha").join("cryo.toml"), &cfg).unwrap();

        let app = Arc::new(AppState::local_only(dir.path().to_path_buf()));
        app.refresh();
        let (status, Json(body)) = post_new(
            State(app),
            Json(NewChamberPayload {
                name: "alpha".into(),
                api_key_provider: None,
                api_key: None,
                model: None,
                start: false,
                ..Default::default()
            }),
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::BAD_REQUEST);
        assert_eq!(body["error"], "chamber already exists");
    }

    #[tokio::test]
    async fn scaffold_parity_with_cryo_init() {
        let cli_dir = tempfile::tempdir().unwrap();
        crate::protocol::scaffold_chamber(cli_dir.path(), "opencode").unwrap();

        let hub_dir = tempfile::tempdir().unwrap();
        let app = Arc::new(AppState::local_only(hub_dir.path().to_path_buf()));
        let _ = post_new(
            State(app),
            Json(NewChamberPayload {
                name: "x".into(),
                api_key_provider: None,
                api_key: None,
                model: None,
                start: false,
                ..Default::default()
            }),
        )
        .await;

        for file in ["plan.md", "README.md", "NOTES.md"] {
            let cli_bytes = std::fs::read(cli_dir.path().join(file)).unwrap();
            let hub_bytes = std::fs::read(hub_dir.path().join("x").join(file)).unwrap();
            if file == "README.md" {
                assert_eq!(!cli_bytes.is_empty(), !hub_bytes.is_empty());
            } else {
                assert_eq!(
                    cli_bytes, hub_bytes,
                    "scaffold drift: {file} differs between cli and hub paths"
                );
            }
        }

        let _ = json!({});
    }

    #[tokio::test]
    async fn create_dir_failure_returns_500() {
        let dir = tempfile::tempdir().unwrap();
        let workspace_file = dir.path().join("workspace-file");
        std::fs::write(&workspace_file, "not a directory").unwrap();

        let app = Arc::new(AppState::local_only(workspace_file));
        let (status, Json(body)) = post_new(
            State(app),
            Json(NewChamberPayload {
                name: "alpha".into(),
                api_key_provider: None,
                api_key: None,
                model: None,
                start: false,
                ..Default::default()
            }),
        )
        .await;

        assert_eq!(status, axum::http::StatusCode::INTERNAL_SERVER_ERROR);
        assert!(body["error"]
            .as_str()
            .unwrap_or_default()
            .contains("failed to create chamber root"));
    }

    #[test]
    fn validate_git_url_accepts_safe_remotes_and_rejects_local_or_option_injection() {
        assert!(validate_git_url("https://github.com/org/repo.git").is_ok());
        assert!(validate_git_url("http://git.local:3000/team/app.git").is_ok());
        assert!(validate_git_url("ssh://git@github.com/org/repo.git").is_ok());
        assert!(validate_git_url("git@github.com:org/repo.git").is_ok());

        for bad in [
            "",
            "   ",
            "-u/evil",
            "--upload-pack=sh",
            "file:///etc/passwd",
            "/home/user/local-repo",
            "ext::sh -c id",
            "git@github.com:../escape",
            "https://github.com/org/repo\n--evil",
            "https://github.com/org/repo with spaces",
            "https://github.com",
        ] {
            assert!(
                validate_git_url(bad).is_err(),
                "expected validate_git_url({bad:?}) to reject"
            );
        }
    }

    #[tokio::test]
    async fn explicit_agent_overrides_host_default_and_invalid_agent_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let app = Arc::new(AppState::local_only(dir.path().to_path_buf()));

        let (bad_status, Json(bad_body)) = post_new(
            State(app.clone()),
            Json(NewChamberPayload {
                name: "bad-agent".into(),
                agent: Some("definitely-not-an-installed-cryo-agent".into()),
                ..Default::default()
            }),
        )
        .await;
        assert_eq!(bad_status, axum::http::StatusCode::BAD_REQUEST);
        assert!(bad_body["error"].as_str().unwrap().contains("not found"));
        assert!(!dir.path().join("bad-agent").exists());

        // `sh` is always present on Unix PATH so command validation succeeds cleanly.
        let (ok_status, Json(_body)) = post_new(
            State(app),
            Json(NewChamberPayload {
                name: "custom-agent".into(),
                agent: Some("sh".into()),
                ..Default::default()
            }),
        )
        .await;
        assert_eq!(ok_status, axum::http::StatusCode::CREATED);
        let cfg = crate::config::load_config(&dir.path().join("custom-agent/cryo.toml"))
            .unwrap()
            .unwrap();
        assert_eq!(cfg.agent, "sh");
    }

    #[tokio::test]
    async fn git_url_clones_into_repo_subdir_attaches_project_dirs_and_rolls_back_on_error() {
        let dir = tempfile::tempdir().unwrap();
        let app = Arc::new(AppState::local_only(dir.path().to_path_buf()));

        // Invalid git URL rejected before directory creation.
        let (bad_status, Json(bad_body)) = post_new_with_cloner(
            app.clone(),
            NewChamberPayload {
                name: "bad-git".into(),
                git_url: Some("file:///tmp/secret".into()),
                ..Default::default()
            },
            |_url, _dest| async { panic!("cloner must not run on invalid URL") },
        )
        .await;
        assert_eq!(bad_status, axum::http::StatusCode::BAD_REQUEST);
        assert!(bad_body["error"].as_str().unwrap().contains("https://"));
        assert!(!dir.path().join("bad-git").exists());

        // Clone failure rolls back the chamber directory so the name can be retried.
        let (fail_status, Json(fail_body)) = post_new_with_cloner(
            app.clone(),
            NewChamberPayload {
                name: "fugu".into(),
                git_url: Some("https://github.com/org/fugu.git".into()),
                ..Default::default()
            },
            |_url, dest| async move {
                std::fs::create_dir_all(&dest).unwrap();
                Err("git clone failed: repository not found".to_string())
            },
        )
        .await;
        assert_eq!(fail_status, axum::http::StatusCode::BAD_REQUEST);
        assert!(fail_body["error"]
            .as_str()
            .unwrap()
            .contains("repository not found"));
        assert!(!dir.path().join("fugu").exists());

        // Successful clone writes canonical `<chamber>/repo` into `cryo.toml`'s `project_dirs`.
        let (ok_status, Json(_ok_body)) = post_new_with_cloner(
            app,
            NewChamberPayload {
                name: "fugu".into(),
                git_url: Some("https://github.com/org/fugu.git".into()),
                ..Default::default()
            },
            |url, dest| async move {
                assert_eq!(url, "https://github.com/org/fugu.git");
                std::fs::create_dir_all(&dest).unwrap();
                std::fs::write(dest.join("README.md"), "# Fugu\n").unwrap();
                Ok(())
            },
        )
        .await;
        assert_eq!(ok_status, axum::http::StatusCode::CREATED);
        let repo = dir.path().join("fugu/repo").canonicalize().unwrap();
        let cfg = crate::config::load_config(&dir.path().join("fugu/cryo.toml"))
            .unwrap()
            .unwrap();
        assert_eq!(cfg.project_dirs, vec![repo]);
    }
}

mod path_under {
    use std::path::Path;

    use super::super::path_under as p;

    #[test]
    fn accepts_child_path() {
        assert!(p(
            Path::new("/tmp/workspace"),
            Path::new("/tmp/workspace/alpha")
        ));
    }

    #[test]
    fn rejects_same_path_and_parent_components() {
        assert!(!p(Path::new("/tmp/workspace"), Path::new("/tmp/workspace")));
        assert!(!p(
            Path::new("/tmp/workspace"),
            Path::new("/tmp/workspace/../escape")
        ));
    }
}

#[tokio::test]
async fn invite_redacts_config_error_diagnostics() {
    let dir = tempfile::tempdir().unwrap();
    let alpha = dir.path().join("alpha");
    std::fs::create_dir_all(&alpha).unwrap();
    // Invalid TOML containing a secret-looking value.
    std::fs::write(
        alpha.join("cryo.toml"),
        "agent = \"codex\"\n[provider.env]\nAPI_KEY = \"sk-super-secret-value\" bad syntax\n",
    )
    .unwrap();

    let app = Arc::new(AppState::local_only(dir.path().to_path_buf()));
    app.refresh();
    let alpha_id = crate::hub::discovery::encode_id(&alpha.canonicalize().unwrap());

    // Owner sees full diagnostic.
    let Json(owner_val) = get_chambers(State(app.clone()), None).await;
    let owner_err = owner_val.as_array().unwrap()[0]["config_error"]
        .as_str()
        .unwrap();
    assert!(owner_err.contains("bad syntax") || owner_err.contains("TOML"));

    // Invite sees generic redacted error with no raw TOML contents.
    let invite_role = crate::hub::tokens::Role::Invite {
        name: "Guest".into(),
        chambers: vec![alpha_id],
        access: crate::hub::tokens::InviteAccess::Visitor,
    };
    let Json(invite_val) = get_chambers(State(app), Some(axum::Extension(invite_role))).await;
    let invite_err = invite_val.as_array().unwrap()[0]["config_error"]
        .as_str()
        .unwrap();
    assert_eq!(invite_err, "Configuration error in chamber config");
    assert!(!invite_err.contains("sk-super-secret-value"));
}

/// Round 61 P2-10 & P3-1:
/// - Creating a chamber with a missing chamber-relative runner (`./missing-worker`)
///   MUST fail with 400 BEFORE disarming creation rollback (zero partial dir left!).
/// - Creating/stopping/deleting a chamber under a symlinked workspace root MUST
///   derive the exact same canonical service label across start, stop, and delete.
#[cfg(unix)]
#[tokio::test]
async fn round61_p2_10_and_p3_1_symlinked_workspace_and_relative_runner_rollback() {
    let tmp = tempfile::tempdir().unwrap();
    let real_ws = tmp.path().join("real-workspace");
    let sym_ws = tmp.path().join("sym-workspace");
    std::fs::create_dir_all(&real_ws).unwrap();
    std::os::unix::fs::symlink(&real_ws, &sym_ws).unwrap();

    let app = Arc::new(AppState::local_only(sym_ws.clone()));

    // 1. R61-P3-1: Missing chamber-relative runner rolls back the partial chamber cleanly.
    let (status, Json(body)) = post_new(
        State(app.clone()),
        Json(NewChamberPayload {
            name: "bad-rel-runner".into(),
            agent: Some("./missing-worker".into()),
            git_url: None,
            api_key_provider: None,
            api_key: None,
            model: None,
            start: true,
        }),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "R61-P3-1: missing relative runner must fail with 400, got: {body}"
    );
    assert!(
        !real_ws.join("bad-rel-runner").exists(),
        "R61-P3-1: failed chamber-relative runner validation must roll back and leave zero partial directory!"
    );

    // 2. R61-P2-10: Create chamber via symlinked workspace root, verify the
    //    discovered canonical path matches the service label derived by
    //    `hub::lifecycle::start_chamber` / `stop_chamber` / `delete_chamber`.
    let (status_ok, Json(created)) = post_new(
        State(app.clone()),
        Json(NewChamberPayload {
            name: "sym-ch".into(),
            agent: Some("/bin/sh -c true".into()),
            git_url: None,
            api_key_provider: None,
            api_key: None,
            model: None,
            start: false,
        }),
    )
    .await;
    assert_eq!(
        status_ok,
        StatusCode::CREATED,
        "R61-P2-10: creating chamber under symlinked workspace must succeed: {created}"
    );
    let raw_child = sym_ws.join("sym-ch");
    let canon_child = real_ws.join("sym-ch").canonicalize().unwrap();
    assert_ne!(
        crate::service::service_label("daemon", &raw_child),
        crate::service::service_label("daemon", &canon_child),
        "precondition: raw symlinked path and canonical path hash to different service labels"
    );
    let created_id = created["id"].as_str().unwrap().to_string();
    let (resolved_path, _) = app.resolve(&created_id).unwrap();
    assert_eq!(
        resolved_path, canon_child,
        "R61-P2-10: discovered chamber path must be canonical"
    );

    // Stop and delete via symlinked workspace path must both operate cleanly on the canonical chamber.
    let empty_bin = tmp.path().join("empty-bin");
    let cfg_home = tmp.path().join("cfg");
    let state_home = tmp.path().join("state");
    std::fs::create_dir_all(&empty_bin).unwrap();
    std::fs::create_dir_all(&cfg_home).unwrap();
    std::fs::create_dir_all(&state_home).unwrap();
    let _env = crate::test_support::EnvVarGuard::set_paths(&[
        ("PATH", &empty_bin),
        ("XDG_CONFIG_HOME", &cfg_home),
        ("XDG_STATE_HOME", &state_home),
    ]);
    crate::hub::lifecycle::stop_chamber(&raw_child).unwrap();
    let outcome = crate::hub::lifecycle::delete_chamber(&sym_ws, &raw_child).unwrap();
    assert!(
        outcome.deleted_files && !canon_child.exists(),
        "R61-P2-10: delete via symlinked workspace must cleanly remove canonical chamber"
    );
}

/// Round 62 P1-1 & P3-1:
/// 1. Retargeting a symlinked workspace during async Git cloning MUST NOT allow
///    rollback (`RemoveDirOnDrop`) to delete an unrelated same-named directory
///    under the new symlink target (both on clone failure AND on post-clone
///    validation failure), while still cleaning up the originally created dir.
/// 2. Missing ordinary (non-chamber-relative) worker runners MUST be rejected
///    BEFORE creating directories or invoking the Git cloner.
#[cfg(unix)]
#[tokio::test]
async fn round62_p1_1_and_p3_1_retargeted_workspace_rollback_and_early_runner_validation() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let tmp = tempfile::tempdir().unwrap();
    let dir_a = tmp.path().join("ws-a");
    let dir_b = tmp.path().join("ws-b");
    std::fs::create_dir_all(&dir_a).unwrap();
    std::fs::create_dir_all(dir_b.join("alpha")).unwrap();
    std::fs::create_dir_all(dir_b.join("beta")).unwrap();
    let sentinel_alpha = dir_b.join("alpha/SENTINEL.txt");
    let sentinel_beta = dir_b.join("beta/SENTINEL.txt");
    std::fs::write(&sentinel_alpha, "unrelated-alpha-data").unwrap();
    std::fs::write(&sentinel_beta, "unrelated-beta-data").unwrap();

    let ws_link = tmp.path().join("ws-link");
    std::os::unix::fs::symlink(&dir_a, &ws_link).unwrap();
    let app = Arc::new(AppState::local_only(ws_link.clone()));

    // 1. Retarget workspace symlink during clone, then fail clone -> B/alpha survives, A/alpha cleaned.
    let ws_link_clone1 = ws_link.clone();
    let dir_b_clone1 = dir_b.clone();
    let swap1 = tmp.path().join("ws-swap-1");
    let (status1, Json(body1)) = super::post_new_with_cloner(
        app.clone(),
        NewChamberPayload {
            name: "alpha".into(),
            agent: Some("/bin/sh -c true".into()),
            git_url: Some("https://example.com/repo.git".into()),
            api_key_provider: None,
            api_key: None,
            model: None,
            start: false,
        },
        move |_url, _target| {
            let ws_link = ws_link_clone1.clone();
            let dir_b = dir_b_clone1.clone();
            let swap = swap1.clone();
            async move {
                std::os::unix::fs::symlink(&dir_b, &swap).unwrap();
                std::fs::rename(&swap, &ws_link).unwrap();
                Err("simulated clone failure".to_string())
            }
        },
    )
    .await;
    assert_eq!(
        status1,
        StatusCode::BAD_REQUEST,
        "R62-P1-1: failed clone must fail cleanly, got {body1}"
    );
    assert_eq!(
        std::fs::read_to_string(&sentinel_alpha).unwrap(),
        "unrelated-alpha-data",
        "R62-P1-1: unrelated B/alpha sentinel MUST survive clone-failure rollback!"
    );
    assert!(
        !dir_a.join("alpha").exists(),
        "R62-P1-1: originally created A/alpha directory must be rolled back"
    );

    // Point ws_link back to dir_a for Case 2.
    let reset_swap = tmp.path().join("ws-reset");
    std::os::unix::fs::symlink(&dir_a, &reset_swap).unwrap();
    std::fs::rename(&reset_swap, &ws_link).unwrap();

    // 2. Retarget workspace symlink during clone, clone succeeds, then chamber-relative
    //    runner validation / workspace pin check fails -> B/beta survives, A/beta cleaned.
    let ws_link_clone2 = ws_link.clone();
    let dir_b_clone2 = dir_b.clone();
    let swap2 = tmp.path().join("ws-swap-2");
    let (status2, Json(body2)) = super::post_new_with_cloner(
        app.clone(),
        NewChamberPayload {
            name: "beta".into(),
            agent: Some("./missing-chamber-worker".into()),
            git_url: Some("https://example.com/repo.git".into()),
            api_key_provider: None,
            api_key: None,
            model: None,
            start: true,
        },
        move |_url, _target| {
            let ws_link = ws_link_clone2.clone();
            let dir_b = dir_b_clone2.clone();
            let swap = swap2.clone();
            async move {
                std::os::unix::fs::symlink(&dir_b, &swap).unwrap();
                std::fs::rename(&swap, &ws_link).unwrap();
                Ok(())
            }
        },
    )
    .await;
    assert!(
        status2.is_client_error(),
        "R62-P1-1: retargeted post-clone validation failure must fail cleanly, got {status2}: {body2}"
    );
    assert_eq!(
        std::fs::read_to_string(&sentinel_beta).unwrap(),
        "unrelated-beta-data",
        "R62-P1-1: unrelated B/beta sentinel MUST survive runner-validation rollback!"
    );
    assert!(
        !dir_a.join("beta").exists(),
        "R62-P1-1: originally created A/beta directory must be rolled back"
    );

    // 3. R62-P3-1: Missing ordinary runner (absolute path OR cwd-independent bare command)
    //    must fail BEFORE creating any directory or invoking the Git cloner.
    let reset_swap2 = tmp.path().join("ws-reset-2");
    std::os::unix::fs::symlink(&dir_a, &reset_swap2).unwrap();
    std::fs::rename(&reset_swap2, &ws_link).unwrap();
    let clone_calls = Arc::new(AtomicUsize::new(0));
    for (name, bad_agent) in [
        ("gamma", "/definitely-nonexistent/r62-worker-bin"),
        ("delta", "definitely-nonexistent-r62-worker-bin"),
    ] {
        let calls = Arc::clone(&clone_calls);
        let (st, Json(b)) = super::post_new_with_cloner(
            app.clone(),
            NewChamberPayload {
                name: name.into(),
                agent: Some(bad_agent.into()),
                git_url: Some("https://example.com/repo.git".into()),
                api_key_provider: None,
                api_key: None,
                model: None,
                start: true,
            },
            move |_url, _target| {
                let calls = Arc::clone(&calls);
                async move {
                    calls.fetch_add(1, Ordering::SeqCst);
                    Ok(())
                }
            },
        )
        .await;
        assert_eq!(
            st,
            StatusCode::BAD_REQUEST,
            "R62-P3-1: missing ordinary runner `{bad_agent}` must return 400, got {b}"
        );
        assert!(
            !dir_a.join(name).exists(),
            "R62-P3-1: rejected ordinary runner `{bad_agent}` must not create directory `{name}`"
        );
    }
    assert_eq!(
        clone_calls.load(Ordering::SeqCst),
        0,
        "R62-P3-1: missing ordinary runner must fail BEFORE invoking git clone!"
    );
}

/// Round 63 P1-1: Replacing the newly created chamber entry with either a
/// symlink to an unrelated directory OR a pre-existing non-empty directory
/// between `mkdirat` and `openat` MUST fail ownership capture immediately
/// WITHOUT arming recursive rollback or touching unrelated user data!
#[cfg(unix)]
#[tokio::test]
async fn round63_p1_1_post_mkdir_symlink_and_nonempty_swap_never_adopted_by_rollback() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let tmp = tempfile::tempdir().unwrap();
    let ws = tmp.path().join("workspace");
    let unrelated = tmp.path().join("unrelated-target");
    let preexisting = tmp.path().join("preexisting-dir");
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::create_dir_all(&unrelated).unwrap();
    std::fs::create_dir_all(&preexisting).unwrap();
    let secret = unrelated.join("SECRET.txt");
    let pre_file = preexisting.join("PREEXISTING.txt");
    std::fs::write(&secret, "do-not-delete-me").unwrap();
    std::fs::write(&pre_file, "preexisting-user-data").unwrap();

    let app = Arc::new(AppState::local_only(ws.clone()));
    let clone_calls = Arc::new(AtomicUsize::new(0));

    // Case 1: Between `mkdirat` and `openat`, replace created empty dir with a
    // symlink to `unrelated`. Ownership pin MUST reject via O_NOFOLLOW and
    // NEVER touch `unrelated/SECRET.txt`.
    let unrelated_for_hook = unrelated.clone();
    let calls1 = Arc::clone(&clone_calls);
    let swap_to_symlink = move |created: &std::path::Path| {
        std::fs::remove_dir(created).unwrap();
        std::os::unix::fs::symlink(&unrelated_for_hook, created).unwrap();
    };
    let (st1, Json(body1)) = super::post_new_with_hooks(
        app.clone(),
        NewChamberPayload {
            name: "sym-swap".into(),
            agent: Some("/bin/sh -c true".into()),
            git_url: Some("https://example.com/repo.git".into()),
            api_key_provider: None,
            api_key: None,
            model: None,
            start: false,
        },
        Some(&swap_to_symlink),
        move |_url, _dest| {
            let calls = Arc::clone(&calls1);
            async move {
                calls.fetch_add(1, Ordering::SeqCst);
                Err("clone failure".to_string())
            }
        },
    )
    .await;
    assert_eq!(
        st1,
        StatusCode::INTERNAL_SERVER_ERROR,
        "R63-P1-1: post-mkdir symlink swap must be rejected, got {body1}"
    );
    assert_eq!(
        std::fs::read_to_string(&secret).unwrap(),
        "do-not-delete-me",
        "R63-P1-1: unrelated symlink destination MUST survive untouched!"
    );

    // Case 2: Between `mkdirat` and `openat`, replace created empty dir with a
    // pre-existing non-empty directory. Empty-dir FD proof MUST reject ownership
    // and preserve `PREEXISTING.txt`.
    let preexisting_for_hook = preexisting.clone();
    let calls2 = Arc::clone(&clone_calls);
    let swap_to_nonempty = move |created: &std::path::Path| {
        std::fs::remove_dir(created).unwrap();
        std::fs::rename(&preexisting_for_hook, created).unwrap();
    };
    let (st2, Json(body2)) = super::post_new_with_hooks(
        app.clone(),
        NewChamberPayload {
            name: "nonempty-swap".into(),
            agent: Some("/bin/sh -c true".into()),
            git_url: Some("https://example.com/repo.git".into()),
            api_key_provider: None,
            api_key: None,
            model: None,
            start: false,
        },
        Some(&swap_to_nonempty),
        move |_url, _dest| {
            let calls = Arc::clone(&calls2);
            async move {
                calls.fetch_add(1, Ordering::SeqCst);
                Err("clone failure".to_string())
            }
        },
    )
    .await;
    assert_eq!(
        st2,
        StatusCode::INTERNAL_SERVER_ERROR,
        "R63-P1-1: post-mkdir non-empty directory swap must be rejected, got {body2}"
    );
    assert_eq!(
        std::fs::read_to_string(ws.join("nonempty-swap/PREEXISTING.txt")).unwrap(),
        "preexisting-user-data",
        "R63-P1-1: pre-existing non-empty directory contents MUST survive untouched!"
    );
    assert_eq!(
        clone_calls.load(Ordering::SeqCst),
        0,
        "R63-P1-1: clone must never start after ownership pin rejection"
    );

    // Case 3 (R64-P1-1): Immediately after publication (in `after_mkdir`),
    // replace the published empty directory with a brand-new EMPTY directory.
    // Because staging pins our original directory's FD and `(dev, ino)` BEFORE
    // `renameat_dir_noreplace`, even an empty replacement directory has a
    // distinct inode and MUST be rejected without arming rollback or deleting
    // any files subsequently placed inside it!
    let empty_swap_target = ws.join("empty-swap");
    let calls3 = Arc::clone(&clone_calls);
    let swap_to_empty = move |created: &std::path::Path| {
        std::fs::remove_dir(created).unwrap();
        std::fs::create_dir(created).unwrap();
    };
    let (st3, Json(body3)) = super::post_new_with_hooks(
        app.clone(),
        NewChamberPayload {
            name: "empty-swap".into(),
            agent: Some("/bin/sh -c true".into()),
            git_url: Some("https://example.com/repo.git".into()),
            api_key_provider: None,
            api_key: None,
            model: None,
            start: false,
        },
        Some(&swap_to_empty),
        move |_url, dest| {
            let calls = Arc::clone(&calls3);
            async move {
                calls.fetch_add(1, Ordering::SeqCst);
                let _ = std::fs::write(dest.parent().unwrap().join("LATE_USER_DATA.txt"), "keep");
                Err("clone failure".to_string())
            }
        },
    )
    .await;
    assert_eq!(
        st3,
        StatusCode::INTERNAL_SERVER_ERROR,
        "R64-P1-1: post-publication empty replacement directory must be rejected, got {body3}"
    );
    assert!(
        empty_swap_target.is_dir(),
        "R64-P1-1: empty replacement directory must NOT be deleted when rejected"
    );
    assert_eq!(
        clone_calls.load(Ordering::SeqCst),
        0,
        "R64-P1-1: clone must never run after rejecting an empty replacement directory"
    );

    // Case 4 (R64-P1-1): Replacement arrives DURING an asynchronous failing
    // clone and receives a user file before the clone fails. `RemoveDirOnDrop`
    // MUST check `(dev, ino)` against the pre-publication staged pin and leave
    // the replacement and its newly added file completely intact!
    let mid_clone_dir = ws.join("mid-clone-empty-swap");
    let mid_clone_dir_for_fn = mid_clone_dir.clone();
    let (st4, Json(body4)) = super::post_new_with_hooks(
        app.clone(),
        NewChamberPayload {
            name: "mid-clone-empty-swap".into(),
            agent: Some("/bin/sh -c true".into()),
            git_url: Some("https://example.com/repo.git".into()),
            api_key_provider: None,
            api_key: None,
            model: None,
            start: false,
        },
        None,
        move |_url, _dest| {
            let target = mid_clone_dir_for_fn.clone();
            async move {
                std::fs::remove_dir(&target).unwrap();
                std::fs::create_dir(&target).unwrap();
                std::fs::write(target.join("CREATED_DURING_CLONE.txt"), "precious-data").unwrap();
                Err("simulated clone failure".to_string())
            }
        },
    )
    .await;
    assert_eq!(
        st4,
        StatusCode::BAD_REQUEST,
        "R64-P1-1: failing clone should return BAD_REQUEST, got {body4}"
    );
    assert_eq!(
        std::fs::read_to_string(mid_clone_dir.join("CREATED_DURING_CLONE.txt")).unwrap(),
        "precious-data",
        "R64-P1-1: rollback MUST NOT delete files created inside a replacement directory during failing clone"
    );

    // Case 5 (R65-P2-12): Directory is replaced BETWEEN creation finalization
    // (after `rollback.disarm()`) and queued automatic `start_chamber_with_pin`.
    // The create request MUST NOT launch the replacement directory!
    let auto_start_dir = ws.join("auto-start-swap");
    let moved_aside = tmp.path().join("auto-start-moved");
    let moved_for_hook = moved_aside.clone();
    let swap_before_start = move |created: &std::path::Path| {
        std::fs::rename(created, &moved_for_hook).unwrap();
        std::fs::create_dir(created).unwrap();
        std::fs::write(created.join("cryo.toml"), "agent = \"/bin/sh -c true\"\n").unwrap();
        std::fs::write(created.join("plan.md"), "# Replacement chamber\n").unwrap();
    };
    let (st5, Json(body5)) = super::post_new_with_all_hooks(
        app.clone(),
        NewChamberPayload {
            name: "auto-start-swap".into(),
            agent: Some("/bin/sh -c true".into()),
            git_url: None,
            api_key_provider: None,
            api_key: None,
            model: None,
            start: true,
        },
        None,
        Some(&swap_before_start),
        |_url, _dest| async { Ok(()) },
    )
    .await;
    assert_eq!(
        st5,
        StatusCode::CONFLICT,
        "R66-P2-12: post-finalization swap must return 409 CONFLICT, got: {body5}"
    );
    assert!(
        body5.get("id").is_none(),
        "R66-P2-12: post-finalization swap MUST NOT return the replacement chamber's ID: {body5}"
    );
    let start_err = body5
        .get("start_error")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    assert!(
        start_err.contains("changed identity"),
        "R65-P2-12: auto-start after post-finalization swap must fail with identity change, got: {body5}"
    );
    assert!(
        !auto_start_dir.join("timer.json").exists() && !auto_start_dir.join("messages").exists(),
        "R65-P2-12: replacement directory must NOT be started or mutated by queued auto-start!"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn round84_p2_10_create_auto_start_rejects_in_place_reset_before_start() {
    let state_home = tempfile::tempdir().unwrap();
    let _env = crate::test_support::EnvVarGuard::set_paths(&[
        ("CRYO_NO_SERVICE", std::path::Path::new("1")),
        ("XDG_STATE_HOME", state_home.path()),
    ]);
    let ws = tempfile::tempdir().unwrap();
    let app = Arc::new(AppState::with_discovery_options(
        ws.path().to_path_buf(),
        crate::hub::discovery::DiscoveryOptions::all_chambers(),
    ));

    let reset_before_start = |dir: &std::path::Path| {
        crate::lifecycle::reset_chamber(dir).unwrap();
    };
    let (status, Json(body)) = super::post_new_with_all_hooks(
        app,
        NewChamberPayload {
            name: "auto-start-reset".into(),
            agent: Some("/bin/sh -c true".into()),
            git_url: None,
            api_key_provider: None,
            api_key: None,
            model: None,
            start: true,
        },
        None,
        Some(&reset_before_start),
        |_url, _dest| async { Ok(()) },
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "unexpected response: {body}");
    let start_err = body
        .get("start_error")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    assert!(
        start_err.to_lowercase().contains("reset")
            || start_err.to_lowercase().contains("generation"),
        "auto-start after in-place reset must refuse to launch rotated generation, got: {body}"
    );
    assert!(
        !ws.path()
            .join("auto-start-reset")
            .join("timer.json")
            .exists(),
        "rejected auto-start must not publish timer.json into the reset generation"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn round85_p2_16_creation_captures_generation_before_registration() {
    let state_home = tempfile::tempdir().unwrap();
    let _env = crate::test_support::EnvVarGuard::set_paths(&[
        ("CRYO_NO_SERVICE", std::path::Path::new("1")),
        ("XDG_STATE_HOME", state_home.path()),
    ]);
    let ws = tempfile::tempdir().unwrap();
    let app = Arc::new(AppState::with_discovery_options(
        ws.path().to_path_buf(),
        crate::hub::discovery::DiscoveryOptions::all_chambers(),
    ));

    // Inject an in-place reset IMMEDIATELY after `remember_chamber` publishes
    // the chamber to the registry (and after `rollback.disarm()`). Because
    // `created_generation` was already captured BEFORE `remember_chamber`,
    // auto-start MUST reject the rotated G1 generation AND the registered
    // chamber MUST NOT be rolled back!
    let hook_ran = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let hook_ran_cb = hook_ran.clone();
    super::TEST_AFTER_CREATE_REMEMBER_HOOK.with(|cell| {
        *cell.borrow_mut() = Some(Box::new(move |dir| {
            hook_ran_cb.store(true, std::sync::atomic::Ordering::SeqCst);
            crate::lifecycle::reset_chamber(dir).unwrap();
        }));
    });

    let (status, Json(body)) = super::post_new_with_all_hooks(
        app,
        NewChamberPayload {
            name: "r85-gen-before-reg".into(),
            agent: Some("/bin/sh -c true".into()),
            git_url: None,
            api_key_provider: None,
            api_key: None,
            model: None,
            start: true,
        },
        None,
        None,
        |_url, _dest| async { Ok(()) },
    )
    .await;

    assert!(
        hook_ran.load(std::sync::atomic::Ordering::SeqCst),
        "post-remember hook must have executed"
    );
    assert_eq!(status, StatusCode::CREATED, "unexpected response: {body}");
    let created_dir = ws.path().join("r85-gen-before-reg");
    assert!(
        created_dir.join("cryo.toml").is_file(),
        "registered chamber must NOT be deleted by rollback"
    );
    let start_err = body
        .get("start_error")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    assert!(
        start_err.to_lowercase().contains("reset")
            || start_err.to_lowercase().contains("generation"),
        "R85-P2-16: auto-start must reject generation rotated right after remember_chamber, got: {body}"
    );
    assert!(
        !created_dir.join("timer.json").exists(),
        "rejected auto-start must not launch rotated generation"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn round86_p1_2_pre_registration_reset_does_not_delete_newer_generation() {
    let state_home = tempfile::tempdir().unwrap();
    let _env = crate::test_support::EnvVarGuard::set_paths(&[
        ("CRYO_NO_SERVICE", std::path::Path::new("1")),
        ("XDG_STATE_HOME", state_home.path()),
    ]);
    let ws = tempfile::tempdir().unwrap();
    let app = Arc::new(AppState::with_discovery_options(
        ws.path().to_path_buf(),
        crate::hub::discovery::DiscoveryOptions::all_chambers(),
    ));

    // Simulate an external `cryo clean`/reset adopting the newly scaffolded
    // directory BEFORE `created_generation` is checked, rotating generation
    // and writing a user-owned file into the newer generation.
    super::TEST_BEFORE_CREATE_GEN_CHECK_HOOK.with(|cell| {
        *cell.borrow_mut() = Some(Box::new(|dir| {
            crate::lifecycle::reset_chamber(dir).unwrap();
            std::fs::write(dir.join("user-owned.txt"), b"must-survive-rollback").unwrap();
        }));
    });

    let (status, Json(body)) = super::post_new_with_all_hooks(
        app,
        NewChamberPayload {
            name: "r86-pre-reg-reset".into(),
            agent: Some("/bin/sh -c true".into()),
            git_url: None,
            api_key_provider: None,
            api_key: None,
            model: None,
            start: true,
        },
        None,
        None,
        |_url, _dest| async { Ok(()) },
    )
    .await;

    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "expected 409 Conflict: {body}"
    );
    let ch_dir = ws.path().join("r86-pre-reg-reset");
    assert!(
        ch_dir.is_dir(),
        "R86-P1-2: creation rollback must NOT delete a newer generation directory"
    );
    assert_eq!(
        std::fs::read(ch_dir.join("user-owned.txt")).unwrap(),
        b"must-survive-rollback",
        "R86-P1-2: user-owned file written into rotated generation must survive rollback"
    );
    assert!(
        !crate::lifecycle::chamber_generation_checked(&ch_dir)
            .unwrap()
            .is_empty(),
        "rotated generation must remain intact"
    );
}
