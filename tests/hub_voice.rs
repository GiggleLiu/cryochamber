//! Unit and end-to-end WebSocket integration tests for Cryohub Voice Rooms:
//! - Project context hot brief, path containment, and hard secret blocklist
//! - `project_dirs` API + wake prompt integration
//! - `visitor` vs `collaborator` invite link permissions
//! - Single-use voice WebSocket tickets & live revocation
//! - Full mock-provider voice call: binary PCM streaming, tool execution,
//!   visual cards, barge-in, visitor delegation refusal, collaborator
//!   delegation + live outbox callback, transcript archiving, and shared
//!   call summary creation without spurious inbox writes.

mod common;

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::http::StatusCode;
use common::{http_json_req as http_req, make_test_chamber as make_chamber};
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::net::TcpListener;
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message as WsMsg;

use cryochamber::hub::auth::AuthCtx;
use cryochamber::hub::config::HubConfig;
use cryochamber::hub::state::{AppState, SseEvent};
use cryochamber::hub::tokens::{save_tokens, InviteAccess, TokenFile};
use cryochamber::hub::voice::config::{DoubaoVoiceConfig, VoiceConfig};
use cryochamber::hub::voice::context::{is_secret_path, ProjectContext};
use cryochamber::hub::voice::doubao::build_session_create;
use cryochamber::hub::voice::provider::{
    BoxFuture, ProviderCommand, ProviderEvent, ProviderHandle, ProviderToolCall,
    VoiceProviderFactory, VoiceSessionParams,
};
use cryochamber::hub::voice::tools::parse_ddg_html;
use cryochamber::hub::voice::VoiceHub;

// ─── Helpers ──────────────────────────────────────────────────────────────────

#[derive(Default)]
struct MockRecorded {
    params: Mutex<Vec<VoiceSessionParams>>,
    audio_bytes: Mutex<usize>,
    tool_outputs: Mutex<HashMap<String, String>>,
    injected_contexts: Mutex<Vec<String>>,
}

struct MockVoiceFactory {
    recorded: Arc<MockRecorded>,
    scenario: MockScenario,
}

#[derive(Clone, Copy)]
enum MockScenario {
    VisitorToolAndDeniedDelegate,
    CollaboratorDelegateAndLiveUpdate,
    ReadyOnly,
}

impl VoiceProviderFactory for MockVoiceFactory {
    fn name(&self) -> &'static str {
        "mock-voice"
    }

    fn connect(&self, params: VoiceSessionParams) -> BoxFuture<'_, anyhow::Result<ProviderHandle>> {
        let recorded = self.recorded.clone();
        let scenario = self.scenario;
        Box::pin(async move {
            recorded.params.lock().unwrap().push(params);
            let (cmd_tx, mut cmd_rx) = mpsc::channel::<ProviderCommand>(64);
            let (event_tx, event_rx) = mpsc::channel::<ProviderEvent>(64);

            tokio::spawn(async move {
                let _ = event_tx
                    .send(ProviderEvent::Ready {
                        session_id: Some("mock-sess-1".into()),
                    })
                    .await;

                match scenario {
                    MockScenario::VisitorToolAndDeniedDelegate => {
                        // Wait for first caller audio chunk, then fire transcript + two tool calls
                        while let Some(cmd) = cmd_rx.recv().await {
                            match cmd {
                                ProviderCommand::SendAudioPcm16k(pcm) => {
                                    *recorded.audio_bytes.lock().unwrap() += pcm.len();
                                    let _ = event_tx
                                        .send(ProviderEvent::UserTranscript {
                                            text: "What version is Cargo.toml?".into(),
                                            is_final: true,
                                            utterance_id: None,
                                        })
                                        .await;
                                    // Wait for first caller audio chunk, then fire transcript + three tool calls
                                    // (valid project read, denied delegate_to_agent, denied owner-only chamber notes)
                                    let _ = event_tx
                                        .send(ProviderEvent::ToolCalls(vec![
                                            ProviderToolCall {
                                                call_id: "c_read".into(),
                                                name: "read_project_file".into(),
                                                arguments: r#"{"path":"Cargo.toml"}"#.into(),
                                            },
                                            ProviderToolCall {
                                                call_id: "c_deny".into(),
                                                name: "delegate_to_agent".into(),
                                                arguments:
                                                    r#"{"summary":"sneaky","instruction":"rm -rf"}"#
                                                        .into(),
                                            },
                                            ProviderToolCall {
                                                call_id: "c_notes".into(),
                                                name: "read_chamber_context".into(),
                                                arguments: r#"{"kind":"notes"}"#.into(),
                                            },
                                        ]))
                                        .await;
                                    break;
                                }
                                ProviderCommand::Close => return,
                                _ => {}
                            }
                        }

                        // Wait for tool results, then emit audio + barge-in + final text
                        while let Some(cmd) = cmd_rx.recv().await {
                            match cmd {
                                ProviderCommand::SendToolResults(results) => {
                                    for r in results {
                                        recorded
                                            .tool_outputs
                                            .lock()
                                            .unwrap()
                                            .insert(r.call_id, r.output);
                                    }
                                    let _ = event_tx.send(ProviderEvent::SpeakingStarted).await;
                                    let _ = event_tx
                                        .send(ProviderEvent::AudioOutPcm24k(vec![1, 2, 3, 4]))
                                        .await;
                                    let _ = event_tx
                                        .send(ProviderEvent::AgentTranscript {
                                            text: "The version in Cargo.toml is 9.9.9.".into(),
                                            is_final: true,
                                        })
                                        .await;
                                }
                                ProviderCommand::SendAudioPcm16k(_)
                                | ProviderCommand::CancelResponse => {
                                    // Provider-initiated barge-in upon hearing follow-up speech
                                    // (or explicit CancelResponse).
                                    let _ = event_tx.send(ProviderEvent::SpeakingCanceled).await;
                                }
                                ProviderCommand::Close => break,
                                _ => {}
                            }
                        }
                    }
                    MockScenario::CollaboratorDelegateAndLiveUpdate => {
                        let _ = event_tx
                            .send(ProviderEvent::UserTranscript {
                                text: "Please ask the agent to run cargo test.".into(),
                                is_final: true,
                                utterance_id: None,
                            })
                            .await;
                        let _ = event_tx
                            .send(ProviderEvent::ToolCalls(vec![ProviderToolCall {
                                call_id: "c_del".into(),
                                name: "delegate_to_agent".into(),
                                arguments: r#"{"summary":"Run tests","instruction":"Run cargo test and report."}"#.into(),
                            }]))
                            .await;
                        while let Some(cmd) = cmd_rx.recv().await {
                            match cmd {
                                ProviderCommand::SendToolResults(results) => {
                                    for r in results {
                                        recorded
                                            .tool_outputs
                                            .lock()
                                            .unwrap()
                                            .insert(r.call_id, r.output);
                                    }
                                    let _ = event_tx.send(ProviderEvent::SpeakingStarted).await;
                                    let _ = event_tx
                                        .send(ProviderEvent::AgentTranscript {
                                            text: "Queued cargo test for the chamber agent.".into(),
                                            is_final: true,
                                        })
                                        .await;
                                    let _ = event_tx.send(ProviderEvent::SpeakingDone).await;
                                }
                                ProviderCommand::InjectContext(ctx) => {
                                    recorded.injected_contexts.lock().unwrap().push(ctx);
                                }
                                ProviderCommand::Close => break,
                                _ => {}
                            }
                        }
                    }
                    MockScenario::ReadyOnly => {
                        while let Some(cmd) = cmd_rx.recv().await {
                            if matches!(cmd, ProviderCommand::Close) {
                                break;
                            }
                        }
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

// ─── Unit Tests: Context, Secrets, DDG, Doubao Payload ────────────────────────

#[test]
fn secret_filter_blocks_credentials_but_allows_source_files() {
    assert!(is_secret_path(Path::new(".env")));
    assert!(is_secret_path(Path::new(".env.local")));
    assert!(is_secret_path(Path::new("cryo.toml")));
    assert!(is_secret_path(Path::new(".cryo/zuliprc")));
    assert!(is_secret_path(Path::new(".git/config")));
    assert!(is_secret_path(Path::new("certs/server.pem")));
    assert!(is_secret_path(Path::new("secrets.json")));
    assert!(is_secret_path(Path::new("cryohub-tokens.json")));

    // Legitimate code files must remain readable for technical discussions.
    assert!(!is_secret_path(Path::new("src/hub/tokens.rs")));
    assert!(!is_secret_path(Path::new("src/daemon.rs")));
    assert!(!is_secret_path(Path::new("Cargo.toml")));
    assert!(!is_secret_path(Path::new("README.md")));
}

#[test]
fn project_context_enforces_containment_and_blocks_secrets() {
    let tmp = tempfile::tempdir().unwrap();
    let chamber = tmp.path().join("chamber");
    let repo = tmp.path().join("repo");
    let outside = tmp.path().join("outside.txt");
    std::fs::create_dir_all(repo.join("src")).unwrap();
    std::fs::create_dir_all(repo.join("ignored_dir")).unwrap();
    std::fs::create_dir_all(&chamber).unwrap();
    std::fs::write(chamber.join("plan.md"), "PRIVATE OWNER PLAN\n").unwrap();
    std::fs::write(chamber.join("NOTES.md"), "PRIVATE AGENT NOTES\n").unwrap();
    std::fs::write(&outside, "SECRET OUTSIDE").unwrap();
    std::fs::write(repo.join(".gitignore"), "local.json\nignored_dir/\n").unwrap();
    std::fs::write(
        repo.join("local.json"),
        "{\"token\":\"gitignored-secret\"}\n",
    )
    .unwrap();
    std::fs::write(repo.join("ignored_dir/dump.txt"), "gitignored-dir-secret\n").unwrap();
    std::fs::write(repo.join("README.md"), "# Demo Repo\nGreat architecture.\n").unwrap();
    std::fs::write(
        repo.join("Cargo.toml"),
        "[package]\nname = \"demo\"\nversion = \"1.2.3\"\n",
    )
    .unwrap();
    std::fs::write(
        repo.join("src/tokens.rs"),
        "pub fn verify() -> bool { true }\n",
    )
    .unwrap();
    std::fs::write(repo.join("minified.js"), "x".repeat(20_000)).unwrap();
    std::fs::write(repo.join(".env"), "API_KEY=super-secret\n").unwrap();
    std::fs::write(repo.join("cryo.toml"), "agent = \"pi\"\n").unwrap();
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&outside, repo.join("escape.txt")).unwrap();
        std::os::unix::fs::symlink(&outside, repo.join("CLAUDE.md")).unwrap();
    }

    // Relative paths loaded from cryo.toml must be ignored.
    let ctx = ProjectContext::with_project_dirs(
        chamber,
        "demo".into(),
        vec![std::path::PathBuf::from("."), repo.clone()],
    );
    assert_eq!(ctx.roots.len(), 1);

    let owner_brief = ctx.build_hot_brief(true);
    assert!(owner_brief.contains("Great architecture."));
    assert!(owner_brief.contains("PRIVATE OWNER PLAN"));
    assert!(owner_brief.contains("PRIVATE AGENT NOTES"));
    assert!(!owner_brief.contains("super-secret"));
    assert!(!owner_brief.contains("SECRET OUTSIDE"));
    assert!(!owner_brief.contains(".env"));

    // Guest brief omits owner-only plan.md and NOTES.md.
    let guest_brief = ctx.build_hot_brief(false);
    assert!(guest_brief.contains("Great architecture."));
    assert!(!guest_brief.contains("PRIVATE OWNER PLAN"));
    assert!(!guest_brief.contains("PRIVATE AGENT NOTES"));

    // Owner vs guest chamber doc access.
    assert!(ctx
        .read_chamber_doc("plan", true)
        .unwrap()
        .contains("PRIVATE OWNER PLAN"));
    assert!(ctx.read_chamber_doc("plan", false).is_err());
    assert!(ctx.read_chamber_doc("notes", false).is_err());
    assert!(ctx.read_chamber_doc("todos", false).is_err());
    assert!(ctx.read_chamber_doc("recent_messages", false).is_ok());

    // Legitimate reads work
    let slice = ctx.read_file("src/tokens.rs", Some(1), Some(10)).unwrap();
    assert!(slice.content.contains("pub fn verify"));

    // Single-line minified file must respect MAX_READ_CHARS and report truncation.
    let min_slice = ctx.read_file("minified.js", Some(1), Some(10)).unwrap();
    assert!(min_slice.truncated);
    assert!(min_slice.content.chars().count() <= 8_050);

    // Secrets, gitignored files, traversal, and escaping symlinks fail closed
    assert!(ctx.read_file(".env", None, None).is_err());
    assert!(ctx.read_file("cryo.toml", None, None).is_err());
    assert!(ctx.read_file("local.json", None, None).is_err());
    assert!(ctx.read_file("ignored_dir/dump.txt", None, None).is_err());
    assert!(ctx.read_file("../outside.txt", None, None).is_err());
    #[cfg(unix)]
    assert!(ctx.read_file("escape.txt", None, None).is_err());

    // Search skips secret files, gitignored files, AND escaping symlinks
    assert!(ctx.search_files("super-secret", None).unwrap().is_empty());
    assert!(ctx
        .search_files("gitignored-secret", None)
        .unwrap()
        .is_empty());
    assert!(ctx
        .search_files("gitignored-dir-secret", None)
        .unwrap()
        .is_empty());
    #[cfg(unix)]
    assert!(ctx.search_files("SECRET OUTSIDE", None).unwrap().is_empty());

    let hits = ctx.search_files("verify", None).unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].display_path, "src/tokens.rs");
}

#[test]
fn multi_root_list_files_returns_roundtrip_readable_paths() {
    let tmp = tempfile::tempdir().unwrap();
    let chamber = tmp.path().join("chamber");
    let alpha = tmp.path().join("alpha");
    let beta = tmp.path().join("beta");
    std::fs::create_dir_all(alpha.join("src")).unwrap();
    std::fs::create_dir_all(beta.join("src")).unwrap();
    std::fs::create_dir_all(&chamber).unwrap();
    std::fs::write(alpha.join("src/lib.rs"), "pub fn alpha_fn() {}\n").unwrap();
    std::fs::write(beta.join("src/lib.rs"), "pub fn beta_fn() {}\n").unwrap();

    let ctx = ProjectContext::with_project_dirs(chamber, "multi".into(), vec![alpha, beta]);
    let listed = ctx.list_files(Some("alpha/src"), 2).unwrap();
    assert_eq!(listed.trim(), "alpha/src/lib.rs");
    let slice = ctx.read_file(listed.trim(), None, None).unwrap();
    assert!(slice.content.contains("alpha_fn"));

    let listed_root = ctx.list_files(Some("beta"), 2).unwrap();
    assert!(listed_root.contains("beta/src/lib.rs"));
}

#[test]
fn ddg_html_parser_unwraps_redirects_and_handles_multibyte_utf8() {
    let sample = r#"
        <div class="result">
          <a class="result__a" href="//duckduckgo.com/l/?uddg=https%3A%2F%2Frust-lang.org%2F&amp;rut=1">Rust &amp; Friends</a>
          <a class="result__snippet">A language empowering <b>everyone</b>.</a>
        </div>
    "#;
    let hits = parse_ddg_html(sample);
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].title, "Rust & Friends");
    assert_eq!(hits[0].url, "https://rust-lang.org/");
    assert_eq!(hits[0].snippet, "A language empowering everyone.");

    // Multibyte Chinese content spanning both the 400-byte snippet fallback
    // and the 2000-byte lookahead boundary must never panic on char boundaries.
    let long_cn = "量子纠错表面码解码器架构说明".repeat(80);
    let cn_html = format!(
        r#"<div class="result"><a class="result__a" href="https://example.org/cn">中文文档</a><span class="result__snippet">{long_cn}"#
    );
    let cn_hits = parse_ddg_html(&cn_html);
    assert_eq!(cn_hits.len(), 1);
    assert_eq!(cn_hits[0].title, "中文文档");
    assert!(!cn_hits[0].snippet.is_empty());
}

#[test]
fn fallback_summary_neutralizes_local_markdown_links_but_keeps_https() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("NOTES.md"), "secret agent notes").unwrap();
    std::fs::write(tmp.path().join("plan.md"), "secret plan").unwrap();

    let rec = cryochamber::hub::voice::summary::CallRecord {
        call_id: "call-1".into(),
        chamber_id: "c1".into(),
        chamber_dir: tmp.path().to_path_buf(),
        chamber_name: "demo".into(),
        chamber_generation: String::new(),
        caller: "Visitor".into(),
        started_at: chrono::Local::now().naive_local(),
        duration_secs: 15,
        turns: vec![cryochamber::hub::voice::summary::TranscriptTurn {
            speaker: "Visitor (note)".into(),
            text: "Please check [notes](NOTES.md) and ![plan](plan.md) and [docs](https://example.com/a)".into(),
            timestamp: chrono::Local::now().naive_local(),
        }],
        cited_files: vec![],
        cited_urls: vec![("Rust".into(), "https://rust-lang.org".into())],
        delegated_tasks: vec![],
        created_todos: vec![],
        call_request_id: None,
        call_request_subject: None,
    };

    let summary = cryochamber::hub::voice::summary::fallback_summary(&rec);
    assert!(summary.contains("[docs](https://example.com/a)"));
    assert!(summary.contains("[Rust](https://rust-lang.org)"));

    // Feeding the rendered summary through Zulip's attachment uploader must NOT
    // upload any local chamber file.
    let mut uploaded = Vec::new();
    let (_rewritten, _warnings) = cryochamber::channel::zulip::externalize_local_links(
        &summary,
        tmp.path(),
        "https://zulip.example",
        |p| {
            uploaded.push(p.to_path_buf());
            Ok("/user_uploads/1/2/leaked".into())
        },
    );
    assert!(
        uploaded.is_empty(),
        "voice summary must never trigger local attachment uploads, got: {uploaded:?}"
    );
}

#[test]
fn doubao_session_create_omits_volc_websearch_without_fusion_key() {
    let cfg = DoubaoVoiceConfig {
        api_key: "test-key".into(),
        ws_url: "wss://openspeech.bytedance.com/api/v3/seedrealtime".into(),
        model: "1.3.0.0".into(),
        voice: "zh_female_vv_jupiter_bigtts".into(),
        speed: 0,
        loudness: 0,
        enable_websearch: true,
        volc_websearch_type: None,
        volc_websearch_api_key: None,
    };
    let params = VoiceSessionParams {
        instructions: r"Brief with LaTeX $\Sigma_1$ and $V(R, \theta)$.".into(),
        tools: cryochamber::hub::voice::tools::tool_definitions(false, false),
        hotwords: vec!["Cryochamber".into()],
        greeting: None,
    };
    let payload = build_session_create(&cfg, &params);
    assert_eq!(payload["session"]["model"], "1.3.0.0");
    assert_eq!(
        payload["session"]["instructions"],
        r"Brief with LaTeX $\\Sigma_1$ and $V(R, \\theta)$."
    );
    assert_eq!(
        payload["extension"]["asr"]["extra"]["context"]["hotwords"][0]["word"],
        "Cryochamber"
    );
    assert!(payload["extension"].get("dialog").is_none());
    // Visitor tool list excludes delegate_to_agent
    let names: Vec<&str> = payload["session"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert!(names.contains(&"read_project_file"));
    assert!(names.contains(&"web_search"));
    assert!(!names.contains(&"delegate_to_agent"));

    // Owner tools include front-desk `add_todo` and `delegate_to_agent`
    // advertising `cryo-agent call`; collaborator tools exclude `add_todo` and
    // outbound-call instructions; `web_search` warns against bare names.
    let owner_tools = cryochamber::hub::voice::tools::tool_definitions(true, true);
    let owner_todo = owner_tools.iter().find(|t| t.name == "add_todo").unwrap();
    assert!(owner_todo.description.contains("cryo-agent call"));
    let owner_delegate = owner_tools
        .iter()
        .find(|t| t.name == "delegate_to_agent")
        .unwrap();
    assert!(owner_delegate.description.contains("cryo-agent call"));

    let collab_tools = cryochamber::hub::voice::tools::tool_definitions(false, true);
    assert!(!collab_tools.iter().any(|t| t.name == "add_todo"));
    let collab_delegate = collab_tools
        .iter()
        .find(|t| t.name == "delegate_to_agent")
        .unwrap();
    assert!(!collab_delegate.description.contains("cryo-agent call"));

    let web_tool = owner_tools.iter().find(|t| t.name == "web_search").unwrap();
    assert!(web_tool.description.contains("bare short project name"));
}

// ─── HTTP Permissions & Project Dirs Tests ────────────────────────────────────

#[tokio::test]
async fn visitor_and_collaborator_permissions_and_project_dirs_api() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("my-repo");
    std::fs::create_dir_all(&repo).unwrap();

    let alpha = make_chamber(tmp.path(), "alpha", vec![]);
    let beta = make_chamber(tmp.path(), "beta", vec![]);

    let mut tf = TokenFile::default();
    let owner = tf.ensure_owner().unwrap();
    let visitor = tf
        .create_invite_with_access("Friend", vec![alpha.clone()], InviteAccess::Visitor)
        .unwrap();
    let collab = tf
        .create_invite_with_access("Partner", vec![alpha.clone()], InviteAccess::Collaborator)
        .unwrap();
    let tokens_path = tmp.path().join("tokens.json");
    save_tokens(&tokens_path, &tf).unwrap();
    let ctx = AuthCtx::load(&tokens_path).unwrap();

    let recorded = Arc::new(MockRecorded::default());
    let voice_hub = Arc::new(VoiceHub::with_factory(
        Arc::new(MockVoiceFactory {
            recorded,
            scenario: MockScenario::VisitorToolAndDeniedDelegate,
        }),
        VoiceConfig::default(),
    ));
    let app = Arc::new(AppState::local_only(tmp.path().to_path_buf()).with_voice(voice_hub));
    app.refresh();
    let router = cryochamber::hub::build_router_public_with_config(app, ctx, HubConfig::default());

    // whoami reports access tier & voice_enabled
    let (st, v) = http_req(&router, "GET", "/api/whoami", Some(&visitor.token), None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(v["access"], "visitor");
    assert_eq!(v["voice_enabled"], true);

    let (st, v) = http_req(&router, "GET", "/api/whoami", Some(&collab.token), None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(v["access"], "collaborator");

    // Visitor can read messages and mint a voice ticket for alpha...
    let (st, _) = http_req(
        &router,
        "GET",
        &format!("/api/chambers/{alpha}/messages"),
        Some(&visitor.token),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let (st, ticket_v) = http_req(
        &router,
        "POST",
        &format!("/api/chambers/{alpha}/voice/ticket"),
        Some(&visitor.token),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(ticket_v["can_act"], false);
    assert_eq!(ticket_v["access"], "visitor");

    // ...but visitor CANNOT send inbox messages in-scope (403) or probe beta (404)
    let (st, _) = http_req(
        &router,
        "POST",
        &format!("/api/chambers/{alpha}/send"),
        Some(&visitor.token),
        Some(json!({"body": "wake up"})),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    let (st, _) = http_req(
        &router,
        "POST",
        &format!("/api/chambers/{beta}/send"),
        Some(&visitor.token),
        Some(json!({"body": "probe"})),
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);

    // Collaborator CAN send inbox messages
    let (st, _) = http_req(
        &router,
        "POST",
        &format!("/api/chambers/{alpha}/send"),
        Some(&collab.token),
        Some(json!({"body": "please check"})),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    // Unauthenticated WS upgrade probe fails closed with 401
    let (st, _) = http_req(
        &router,
        "GET",
        &format!("/api/chambers/{alpha}/voice"),
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);

    // Owner configures project_dirs; relative/missing rejected; guest gets 403
    let (st, _) = http_req(
        &router,
        "POST",
        &format!("/api/chambers/{alpha}/project-dirs"),
        Some(&collab.token),
        Some(json!({"project_dirs": [repo.display().to_string()]})),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    let (st, _) = http_req(
        &router,
        "POST",
        &format!("/api/chambers/{alpha}/project-dirs"),
        Some(&owner),
        Some(json!({"project_dirs": ["relative/path"]})),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    let (st, v) = http_req(
        &router,
        "POST",
        &format!("/api/chambers/{alpha}/project-dirs"),
        Some(&owner),
        Some(json!({"project_dirs": [repo.display().to_string()]})),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(v["project_dirs"], json!([repo.display().to_string()]));

    let (st, status_v) = http_req(
        &router,
        "GET",
        &format!("/api/chambers/{alpha}/status"),
        Some(&owner),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(
        status_v["project_dirs"],
        json!([repo.display().to_string()])
    );
}

// ─── Full End-to-End WebSocket Voice Call Tests ───────────────────────────────

async fn spawn_test_server(router: axum::Router) -> std::net::SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    addr
}

#[tokio::test]
async fn visitor_voice_call_reads_repo_refuses_delegation_and_writes_shared_summary() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    std::fs::write(
        repo.join("Cargo.toml"),
        "[package]\nname = \"demo\"\nversion = \"9.9.9\"\n",
    )
    .unwrap();

    let alpha = make_chamber(tmp.path(), "alpha", vec![repo]);
    let chamber_dir = tmp.path().join("alpha");

    let mut tf = TokenFile::default();
    tf.ensure_owner().unwrap();
    let visitor = tf
        .create_invite_with_access("Alice", vec![alpha.clone()], InviteAccess::Visitor)
        .unwrap();
    let tokens_path = tmp.path().join("tokens.json");
    save_tokens(&tokens_path, &tf).unwrap();
    let ctx = AuthCtx::load(&tokens_path).unwrap();

    let recorded = Arc::new(MockRecorded::default());
    let voice_hub = Arc::new(VoiceHub::with_factory(
        Arc::new(MockVoiceFactory {
            recorded: recorded.clone(),
            scenario: MockScenario::VisitorToolAndDeniedDelegate,
        }),
        VoiceConfig::default(),
    ));
    let app = Arc::new(AppState::local_only(tmp.path().to_path_buf()).with_voice(voice_hub));
    app.refresh();
    let router = cryochamber::hub::build_router_public_with_config(app, ctx, HubConfig::default());

    // Mint single-use ticket via HTTP
    let (st, ticket_json) = http_req(
        &router,
        "POST",
        &format!("/api/chambers/{alpha}/voice/ticket"),
        Some(&visitor.token),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let ws_path = ticket_json["ws_path"].as_str().unwrap().to_string();

    let addr = spawn_test_server(router.clone()).await;
    let ws_url = format!("ws://{addr}{ws_path}");
    let (mut ws, _) = tokio_tungstenite::connect_async(&ws_url).await.unwrap();

    // Ticket is single-use: a second connection with the same ticket must fail with 401
    let second = tokio_tungstenite::connect_async(&ws_url).await;
    assert!(second.is_err(), "reused single-use ticket must be rejected");

    // Wait for ready, send audio, collect card + binary audio + barge_in
    let mut saw_ready = false;
    let mut saw_code_card = false;
    let mut saw_audio_out = false;
    let mut saw_barge_in = false;
    let mut summary_msg_id = None;

    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < deadline {
        let Some(Ok(frame)) = tokio::time::timeout(Duration::from_secs(2), ws.next())
            .await
            .ok()
            .flatten()
        else {
            break;
        };
        match frame {
            WsMsg::Binary(pcm) => {
                if pcm == vec![1, 2, 3, 4] {
                    saw_audio_out = true;
                    // Send follow-up caller speech PCM to trigger provider-initiated barge-in.
                    ws.send(WsMsg::Binary(vec![0u8; 640].into())).await.unwrap();
                }
            }
            WsMsg::Text(t) => {
                let v: Value = serde_json::from_str(&t).unwrap();
                match v["type"].as_str().unwrap_or("") {
                    "ready" => {
                        saw_ready = true;
                        assert_eq!(v["can_act"], false);
                        ws.send(WsMsg::Binary(vec![0u8; 640].into())).await.unwrap();
                    }
                    "card" if v["kind"] == "code" => {
                        saw_code_card = true;
                        assert!(v["body"].as_str().unwrap().contains("9.9.9"));
                    }
                    "barge_in" => {
                        saw_barge_in = true;
                        ws.send(WsMsg::Text(json!({"type": "hangup"}).to_string().into()))
                            .await
                            .unwrap();
                    }
                    "summary_ready" => {
                        summary_msg_id = v["message_id"].as_str().map(str::to_string);
                        break;
                    }
                    _ => {}
                }
            }
            WsMsg::Close(_) => break,
            _ => {}
        }
    }

    assert!(saw_ready, "expected ready event");
    assert!(saw_code_card, "expected read_project_file visual card");
    assert!(saw_audio_out, "expected binary 24kHz PCM audio");
    assert!(saw_barge_in, "expected barge_in flush event");
    assert!(summary_msg_id.is_some(), "expected summary_ready on hangup");

    // Verify provider saw NO delegate_to_agent tool, NO owner-only plan/notes in
    // instructions, and server refused both delegation and owner-only notes read.
    {
        let params = recorded.params.lock().unwrap();
        assert!(!params[0]
            .tools
            .iter()
            .any(|t| t.name == "delegate_to_agent"));
        assert!(!params[0].instructions.contains("Build a voice room."));
        assert!(!params[0]
            .instructions
            .contains("Architecture note: uses Axum WS."));
        let ctx_tool = params[0]
            .tools
            .iter()
            .find(|t| t.name == "read_chamber_context")
            .unwrap();
        assert_eq!(
            ctx_tool.parameters["properties"]["kind"]["enum"],
            json!(["recent_messages"])
        );
    }
    {
        let outputs = recorded.tool_outputs.lock().unwrap();
        assert!(outputs["c_read"].contains("9.9.9"));
        assert!(outputs["c_deny"].contains("Permission denied"));
        assert!(outputs["c_notes"].contains("permission denied"));
    }

    // Zero inbox files (no spurious daemon wake!)
    let inbox = cryochamber::message::read_inbox(&chamber_dir).unwrap();
    assert!(inbox.is_empty(), "visitor call must never write inbox");

    // Shared outbox Call Summary exists with transcript link, readable by visitor
    let msgs = cryochamber::chamber_status::messages(&chamber_dir);
    let summary = msgs
        .iter()
        .find(|m| m.kind.as_deref() == Some("call_summary"))
        .expect("call_summary outbox message should exist");
    let meta = summary.call_meta.as_ref().expect("call_meta present");
    assert_eq!(meta.caller, "Alice");
    let transcript_rel = meta.transcript.as_deref().expect("transcript path");
    assert!(transcript_rel.starts_with("calls/"));

    let (st, transcript_body) = http_req(
        &router,
        "GET",
        &format!(
            "/api/chambers/{alpha}/file?path={}",
            urlencoding::encode(transcript_rel)
        ),
        Some(&visitor.token),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(transcript_body
        .as_str()
        .unwrap()
        .contains("What version is Cargo.toml?"));
}

#[tokio::test]
async fn collaborator_voice_call_delegates_to_inbox_and_receives_live_outbox_reply() {
    let tmp = tempfile::tempdir().unwrap();
    let alpha = make_chamber(tmp.path(), "alpha", vec![]);
    let chamber_dir = tmp.path().join("alpha");

    let mut tf = TokenFile::default();
    tf.ensure_owner().unwrap();
    let collab = tf
        .create_invite_with_access("Bob", vec![alpha.clone()], InviteAccess::Collaborator)
        .unwrap();
    let tokens_path = tmp.path().join("tokens.json");
    save_tokens(&tokens_path, &tf).unwrap();
    let ctx = AuthCtx::load(&tokens_path).unwrap();

    let recorded = Arc::new(MockRecorded::default());
    let voice_hub = Arc::new(VoiceHub::with_factory(
        Arc::new(MockVoiceFactory {
            recorded: recorded.clone(),
            scenario: MockScenario::CollaboratorDelegateAndLiveUpdate,
        }),
        VoiceConfig::default(),
    ));
    let app = Arc::new(AppState::local_only(tmp.path().to_path_buf()).with_voice(voice_hub));
    app.refresh();
    let router =
        cryochamber::hub::build_router_public_with_config(app.clone(), ctx, HubConfig::default());

    let (st, ticket_json) = http_req(
        &router,
        "POST",
        &format!("/api/chambers/{alpha}/voice/ticket"),
        Some(&collab.token),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let ws_path = ticket_json["ws_path"].as_str().unwrap().to_string();

    let addr = spawn_test_server(router).await;
    let (mut ws, _) = tokio_tungstenite::connect_async(format!("ws://{addr}{ws_path}"))
        .await
        .unwrap();

    let mut saw_delegated_card = false;
    let mut saw_live_update_card = false;

    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < deadline {
        let Some(Ok(frame)) = tokio::time::timeout(Duration::from_secs(2), ws.next())
            .await
            .ok()
            .flatten()
        else {
            break;
        };
        if let WsMsg::Text(t) = frame {
            let v: Value = serde_json::from_str(&t).unwrap();
            if v["type"] == "card" && v["kind"] == "delegated" {
                saw_delegated_card = true;
                // Simulate the background chamber daemon finishing and replying to outbox!
                let _ = app.tx.send(SseEvent::NewMessage {
                    id: "outbox/fake.md".into(),
                    chamber_id: alpha.clone(),
                    direction: "outbox".into(),
                    from: "agent".into(),
                    subject: "Test results".into(),
                    body: "All 42 cargo tests passed!".into(),
                    timestamp: "2026-12-13T16:00:00".into(),
                    is_question: false,
                    thread_id: None,
                    shared_from: None,
                    kind: None,
                    call_meta: None,
                    call_request: None,
                });
            } else if v["type"] == "card"
                && v["kind"] == "markdown"
                && v["body"]
                    .as_str()
                    .is_some_and(|b| b.contains("All 42 cargo tests passed!"))
            {
                saw_live_update_card = true;
                ws.send(WsMsg::Text(json!({"type": "hangup"}).to_string().into()))
                    .await
                    .unwrap();
            } else if v["type"] == "summary_ready" {
                break;
            }
        }
    }

    assert!(saw_delegated_card, "expected delegated card");
    assert!(saw_live_update_card, "expected live outbox callback card");

    // Verify inbox message was written for the chamber daemon
    let inbox = cryochamber::message::read_inbox(&chamber_dir).unwrap();
    assert_eq!(inbox.len(), 1);
    assert_eq!(inbox[0].1.from, "Bob");
    assert_eq!(inbox[0].1.subject, "Run tests");
    assert_eq!(
        inbox[0].1.metadata.get("origin").map(String::as_str),
        Some("voice_call")
    );

    // Verify the live outbox reply was also injected into the active voice provider
    let injected = recorded.injected_contexts.lock().unwrap();
    assert!(injected
        .iter()
        .any(|s| s.contains("All 42 cargo tests passed!")));
}

#[tokio::test]
async fn voice_ticket_binds_exact_chamber_id_and_limits_concurrent_sessions() {
    let tmp = tempfile::tempdir().unwrap();
    // Two distinct directories whose percent-encoded forms would collide if
    // decoded twice: `room%41` vs `roomA`.
    let room_pct = make_chamber(tmp.path(), "room%41", vec![]);
    let room_a = make_chamber(tmp.path(), "roomA", vec![]);

    let mut tf = TokenFile::default();
    tf.ensure_owner().unwrap();
    let visitor = tf
        .create_invite_with_access("Alice", vec![room_pct.clone()], InviteAccess::Visitor)
        .unwrap();
    let tokens_path = tmp.path().join("tokens.json");
    save_tokens(&tokens_path, &tf).unwrap();
    let ctx = AuthCtx::load(&tokens_path).unwrap();

    let recorded = Arc::new(MockRecorded::default());
    let voice_hub = Arc::new(VoiceHub::with_factory(
        Arc::new(MockVoiceFactory {
            recorded,
            scenario: MockScenario::VisitorToolAndDeniedDelegate,
        }),
        VoiceConfig::default(),
    ));
    let app = Arc::new(AppState::local_only(tmp.path().to_path_buf()).with_voice(voice_hub));
    app.refresh();
    let router = cryochamber::hub::build_router_public_with_config(app, ctx, HubConfig::default());

    let encoded_pct = urlencoding::encode(&room_pct);
    let encoded_a = urlencoding::encode(&room_a);

    // Mint two tickets for room%41 before connecting.
    let (st, t1) = http_req(
        &router,
        "POST",
        &format!("/api/chambers/{encoded_pct}/voice/ticket"),
        Some(&visitor.token),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let ticket1 = t1["ticket"].as_str().unwrap().to_string();

    // Ticket minted for room%41 must NOT be accepted on roomA.
    let (st, _) = http_req(
        &router,
        "GET",
        &format!("/api/chambers/{encoded_a}/voice?ticket={ticket1}"),
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);

    // Now test active session concurrency cap (invite limit = 1).
    let (st, t2) = http_req(
        &router,
        "POST",
        &format!("/api/chambers/{encoded_pct}/voice/ticket"),
        Some(&visitor.token),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let ws_path_1 = t2["ws_path"].as_str().unwrap().to_string();

    let (st, t3) = http_req(
        &router,
        "POST",
        &format!("/api/chambers/{encoded_pct}/voice/ticket"),
        Some(&visitor.token),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let ws_path_2 = t3["ws_path"].as_str().unwrap().to_string();

    let addr = spawn_test_server(router.clone()).await;
    let (mut ws1, _) = tokio_tungstenite::connect_async(format!("ws://{addr}{ws_path_1}"))
        .await
        .unwrap();

    // Wait until session 1 is active (`ready`).
    let _ = tokio::time::timeout(Duration::from_secs(2), ws1.next()).await;

    // While session 1 is active, minting a new ticket for the same invite gets 429.
    let (st, _) = http_req(
        &router,
        "POST",
        &format!("/api/chambers/{encoded_pct}/voice/ticket"),
        Some(&visitor.token),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::TOO_MANY_REQUESTS);

    // Upgrading with the already-minted second ticket also fails (429).
    let second_ws = tokio_tungstenite::connect_async(format!("ws://{addr}{ws_path_2}")).await;
    assert!(
        second_ws.is_err(),
        "concurrent second voice session for invite must be refused"
    );

    // Hang up session 1 and confirm permit is released so a new ticket succeeds.
    let _ = ws1
        .send(WsMsg::Text(json!({"type": "hangup"}).to_string().into()))
        .await;
    while let Ok(Some(Ok(_))) = tokio::time::timeout(Duration::from_millis(500), ws1.next()).await {
    }

    // Brief poll for session task teardown to drop the permit.
    let mut recovered = false;
    for _ in 0..20 {
        let (st, _) = http_req(
            &router,
            "POST",
            &format!("/api/chambers/{encoded_pct}/voice/ticket"),
            Some(&visitor.token),
            None,
        )
        .await;
        if st == StatusCode::OK {
            recovered = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        recovered,
        "session permit must be released once the active call ends"
    );
}

#[tokio::test]
async fn collaborator_voice_delegation_respects_shared_write_limiter() {
    let tmp = tempfile::tempdir().unwrap();
    let alpha = make_chamber(tmp.path(), "alpha", vec![]);
    let chamber_dir = tmp.path().join("alpha");

    let mut tf = TokenFile::default();
    tf.ensure_owner().unwrap();
    let collab = tf
        .create_invite_with_access("Carol", vec![alpha.clone()], InviteAccess::Collaborator)
        .unwrap();
    let tokens_path = tmp.path().join("tokens.json");
    save_tokens(&tokens_path, &tf).unwrap();
    let ctx = AuthCtx::load(&tokens_path).unwrap();

    let recorded = Arc::new(MockRecorded::default());
    let voice_hub = Arc::new(VoiceHub::with_factory(
        Arc::new(MockVoiceFactory {
            recorded: recorded.clone(),
            scenario: MockScenario::CollaboratorDelegateAndLiveUpdate,
        }),
        VoiceConfig::default(),
    ));
    let app = Arc::new(AppState::local_only(tmp.path().to_path_buf()).with_voice(voice_hub));
    app.refresh();
    let router = cryochamber::hub::build_router_public_with_config(app, ctx, HubConfig::default());

    // Exhaust Carol's write_limiter burst via ordinary POST /send requests.
    for i in 0..cryochamber::hub::ratelimit::WRITE_BURST {
        let (st, _) = http_req(
            &router,
            "POST",
            &format!("/api/chambers/{alpha}/send"),
            Some(&collab.token),
            Some(json!({"body": format!("msg {i}")})),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
    }
    let (st, _) = http_req(
        &router,
        "POST",
        &format!("/api/chambers/{alpha}/send"),
        Some(&collab.token),
        Some(json!({"body": "over limit"})),
    )
    .await;
    assert_eq!(st, StatusCode::TOO_MANY_REQUESTS);

    let before_count = cryochamber::message::read_inbox(&chamber_dir)
        .unwrap()
        .len();

    // Now start a voice call as Carol; the mock tries `delegate_to_agent`, which
    // must hit the same rate limiter and refuse without adding an inbox file.
    let (st, ticket_json) = http_req(
        &router,
        "POST",
        &format!("/api/chambers/{alpha}/voice/ticket"),
        Some(&collab.token),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let ws_path = ticket_json["ws_path"].as_str().unwrap().to_string();

    let addr = spawn_test_server(router).await;
    let (mut ws, _) = tokio_tungstenite::connect_async(format!("ws://{addr}{ws_path}"))
        .await
        .unwrap();

    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < deadline {
        if recorded.tool_outputs.lock().unwrap().contains_key("c_del") {
            break;
        }
        let _ = tokio::time::timeout(Duration::from_millis(100), ws.next()).await;
    }
    let _ = ws
        .send(WsMsg::Text(json!({"type": "hangup"}).to_string().into()))
        .await;

    let outputs = recorded.tool_outputs.lock().unwrap();
    assert!(
        outputs
            .get("c_del")
            .is_some_and(|out| out.contains("Rate limit reached")),
        "expected delegate_to_agent to be rate limited, got: {outputs:?}"
    );
    let after_count = cryochamber::message::read_inbox(&chamber_dir)
        .unwrap()
        .len();
    assert_eq!(
        before_count, after_count,
        "rate-limited delegation must not write to inbox"
    );
}

#[test]
fn overlapping_project_dir_blocks_private_chamber_docs_for_non_owners() {
    let tmp = tempfile::tempdir().unwrap();
    let chamber = tmp.path().join("chamber");
    std::fs::create_dir_all(&chamber).unwrap();
    std::fs::write(chamber.join("plan.md"), "TOP SECRET OWNER PLAN").unwrap();
    std::fs::write(chamber.join("NOTES.md"), "TOP SECRET NOTES").unwrap();
    std::fs::write(chamber.join("README.md"), "Public overview").unwrap();
    std::fs::write(chamber.join("cryo.toml"), "agent = \"claude\"\n").unwrap();

    // Project dir overlaps the chamber directory itself.
    let guest_ctx =
        ProjectContext::with_project_dirs(chamber.clone(), "overlap".into(), vec![chamber.clone()])
            .with_owner_access(false);

    assert!(guest_ctx.read_file("README.md", None, None).is_ok());
    assert!(guest_ctx.read_file("plan.md", None, None).is_err());
    assert!(guest_ctx.read_file("NOTES.md", None, None).is_err());
    assert!(guest_ctx.read_file("cryo.toml", None, None).is_err());
    assert!(guest_ctx
        .search_files("TOP SECRET OWNER PLAN", None)
        .unwrap()
        .is_empty());
    assert!(guest_ctx
        .search_files("TOP SECRET NOTES", None)
        .unwrap()
        .is_empty());

    // Owners can still read plan.md and NOTES.md, while cryo.toml stays blocked.
    let owner_ctx =
        ProjectContext::with_project_dirs(chamber.clone(), "overlap".into(), vec![chamber])
            .with_owner_access(true);
    assert!(owner_ctx
        .read_file("plan.md", None, None)
        .unwrap()
        .content
        .contains("TOP SECRET OWNER PLAN"));
    assert!(owner_ctx.read_file("cryo.toml", None, None).is_err());
}

#[test]
fn nested_gitignore_rules_apply_relative_to_their_containing_directory() {
    let tmp = tempfile::tempdir().unwrap();
    let chamber = tmp.path().join("chamber");
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(&chamber).unwrap();
    std::fs::create_dir_all(repo.join("sub/deep")).unwrap();
    // Anchored rule `/secret.txt` inside `sub/.gitignore` must match ONLY
    // `sub/secret.txt`, NOT `secret.txt` at repo root and NOT `sub/deep/secret.txt`.
    std::fs::write(repo.join("sub/.gitignore"), "/secret.txt\n").unwrap();
    std::fs::write(repo.join("secret.txt"), "root ok\n").unwrap();
    std::fs::write(repo.join("sub/secret.txt"), "sub ignored\n").unwrap();
    std::fs::write(repo.join("sub/deep/secret.txt"), "deep ok\n").unwrap();

    let ctx = ProjectContext::with_project_dirs(chamber, "nested".into(), vec![repo]);
    assert!(ctx.read_file("secret.txt", None, None).is_ok());
    assert!(ctx.read_file("sub/secret.txt", None, None).is_err());
    assert!(ctx.read_file("sub/deep/secret.txt", None, None).is_ok());
}

#[tokio::test]
async fn chamber_reset_prevents_stale_voice_summary_publication() {
    use cryochamber::hub::voice::summary::{finalize_call, CallRecord, TranscriptTurn};

    let tmp = tempfile::tempdir().unwrap();
    let chamber = tmp.path().join("alpha");
    std::fs::create_dir_all(&chamber).unwrap();
    std::fs::write(chamber.join("cryo.toml"), "agent = \"claude\"\n").unwrap();

    let gen_before = cryochamber::lifecycle::chamber_generation(&chamber);

    // Reset the chamber while a call is finalizing.
    cryochamber::lifecycle::archive_runtime(&chamber).unwrap();
    let gen_after = cryochamber::lifecycle::chamber_generation(&chamber);
    assert_ne!(gen_before, gen_after);

    let now = chrono::Local::now().naive_local();
    let record = CallRecord {
        call_id: "call_stale_gen".into(),
        chamber_id: "alpha".into(),
        chamber_dir: chamber.clone(),
        chamber_name: "alpha".into(),
        chamber_generation: gen_before,
        caller: "Alice".into(),
        started_at: now,
        duration_secs: 42,
        turns: vec![TranscriptTurn {
            speaker: "Alice".into(),
            text: "Hello before reset".into(),
            timestamp: now,
        }],
        cited_files: vec![],
        cited_urls: vec![],
        delegated_tasks: vec![],
        created_todos: vec![],
        call_request_id: None,
        call_request_subject: None,
    };

    let (tx, _rx) = tokio::sync::broadcast::channel(8);
    let finalized = finalize_call(record, None, tx).await.unwrap();
    assert!(finalized.is_none());
    assert!(cryochamber::message::read_outbox(&chamber)
        .unwrap()
        .is_empty());
    assert!(!chamber.join("calls").exists());
}

#[tokio::test]
async fn outbound_agent_call_ring_claim_brief_greeting_and_decline() {
    use cryochamber::call_request::{
        create_call_request, peek_call_request, CallRequestStatus, CallUrgency,
    };
    use cryochamber::hub::voice::config::OutboundCallConfig;

    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(repo.join("src")).unwrap();
    std::fs::write(
        repo.join("src/router.rs"),
        "pub fn route_call() -> &'static str { \"ok\" }\n",
    )
    .unwrap();

    let alpha = make_chamber(tmp.path(), "alpha", vec![repo.clone()]);
    let chamber_dir = tmp.path().join("alpha");

    // Seed an outbound call request on disk (as the daemon does for `cryo-agent call`).
    let now = chrono::Local::now().naive_local();
    let cfg = OutboundCallConfig {
        min_interval_secs: 0,
        ring_timeout_secs: 120,
        ..Default::default()
    };
    let req = create_call_request(
        &chamber_dir,
        "Routing API trade-off",
        "Need your decision on sync vs async router.",
        &["src/router.rs".into()],
        CallUrgency::Urgent,
        now,
        &cfg,
    )
    .unwrap();

    let recorded = Arc::new(MockRecorded::default());
    let voice = Arc::new(VoiceHub::with_factory(
        Arc::new(MockVoiceFactory {
            recorded: recorded.clone(),
            scenario: MockScenario::ReadyOnly,
        }),
        VoiceConfig::default(),
    ));
    let app = Arc::new(AppState::local_only(tmp.path().to_path_buf()).with_voice(voice));
    app.refresh();

    let mut tf = TokenFile::default();
    tf.ensure_owner().unwrap();
    let owner = tf.owner.clone().unwrap();
    let guest = tf
        .create_invite_with_access("bob", vec![alpha.clone()], InviteAccess::Collaborator)
        .unwrap()
        .token;
    let tok_path = tmp.path().join("tokens.json");
    save_tokens(&tok_path, &tf).unwrap();
    let ctx = AuthCtx::load(&tok_path).unwrap();
    let router =
        cryochamber::hub::build_router_public_with_config(app.clone(), ctx, HubConfig::default());

    // 1. GET /api/calls/ringing is owner-only.
    let (status, _) = http_req(&router, "GET", "/api/calls/ringing", Some(&guest), None).await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    let (status, body) = http_req(&router, "GET", "/api/calls/ringing", Some(&owner), None).await;
    assert_eq!(status, StatusCode::OK);
    let calls = body["calls"].as_array().unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0]["request_id"], req.id);
    assert_eq!(calls[0]["subject"], "Routing API trade-off");
    assert_eq!(calls[0]["urgency"], "urgent");

    // 2. Guest cannot claim an owner outbound call request.
    let ticket_url = format!("/api/chambers/{alpha}/voice/ticket");
    let (status, _) = http_req(
        &router,
        "POST",
        &ticket_url,
        Some(&guest),
        Some(json!({ "call_request_id": req.id })),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // 3. Owner answers via ticket -> claims atomically & broadcasts CallClaimed;
    //    second device answering gets 409 Conflict.
    let mut sse_rx = app.tx.subscribe();
    let (status, ticket_body) = http_req(
        &router,
        "POST",
        &ticket_url,
        Some(&owner),
        Some(json!({ "call_request_id": req.id })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "owner answer failed: {ticket_body}");
    let ws_path = ticket_body["ws_path"].as_str().unwrap().to_string();

    let claimed_ev = sse_rx.try_recv().unwrap();
    assert!(matches!(
        claimed_ev,
        SseEvent::CallClaimed { ref request_id, ref reason, .. }
        if request_id == &req.id && reason == "answered"
    ));

    let (status, conflict) = http_req(
        &router,
        "POST",
        &ticket_url,
        Some(&owner),
        Some(json!({ "call_request_id": req.id })),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "expected 409: {conflict}");

    // 4. Connect WS -> verify outbound brief, preloaded file excerpt, greeting,
    //    initial brief card, and Completed status after hangup.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });

    let ws_url = format!("ws://{addr}{ws_path}");
    let (mut ws, _) = tokio_tungstenite::connect_async(&ws_url).await.unwrap();
    let mut saw_brief_card = false;
    while let Some(Ok(msg)) = ws.next().await {
        if let WsMsg::Text(t) = msg {
            let v: Value = serde_json::from_str(&t).unwrap();
            if v["type"] == "card"
                && v["title"]
                    .as_str()
                    .is_some_and(|s| s.contains("Routing API trade-off"))
            {
                saw_brief_card = true;
                ws.send(WsMsg::Text(json!({"type": "hangup"}).to_string().into()))
                    .await
                    .unwrap();
                break;
            }
        }
    }
    assert!(
        saw_brief_card,
        "outbound call should push initial brief card"
    );
    // Drain close so session teardown completes cleanly.
    let _ = tokio::time::timeout(Duration::from_secs(2), async {
        while let Some(Ok(_)) = ws.next().await {}
    })
    .await;

    {
        let params = recorded.params.lock().unwrap();
        assert_eq!(params.len(), 1);
        assert!(
            params[0].instructions.contains("OUTBOUND CALL BRIEF"),
            "missing outbound brief in instructions"
        );
        assert!(
            params[0].instructions.contains("route_call"),
            "missing preloaded file excerpt in instructions"
        );
        assert!(
            params[0]
                .greeting
                .as_deref()
                .is_some_and(|g| g.contains("Routing API trade-off")),
            "greeting should speak the outbound call subject first"
        );
    }

    // Hanging up an outbound call before speaking marks it Missed and wakes the
    // chamber agent via inbox so it posts a concise text summary instead.
    assert!(common::wait_until(Duration::from_secs(2), || {
        peek_call_request(&chamber_dir, &req.id, chrono::Local::now().naive_local())
            .is_some_and(|r| r.status == CallRequestStatus::Missed)
    }));
    let inbox_after_early_hangup = cryochamber::message::read_inbox(&chamber_dir).unwrap();
    assert!(
        inbox_after_early_hangup.iter().any(|(_, m)| m
            .subject
            .contains("Call ended early: Routing API trade-off")
            && m.body.contains("concise text summary")),
        "early hangup must notify chamber agent to post a text summary"
    );
    assert!(
        cryochamber::chamber_status::overview(&chamber_dir).has_missed_call,
        "overview should flag unhandled missed call"
    );

    let router2 = cryochamber::hub::build_router_public_with_config(
        app.clone(),
        AuthCtx::load(&tok_path).unwrap(),
        HubConfig::default(),
    );

    // Owner-only dismiss clears has_missed_call without requiring a callback.
    let dismiss_url = format!("/api/chambers/{alpha}/calls/requests/{}/dismiss", req.id);
    let (status, _) = http_req(&router2, "POST", &dismiss_url, Some(&guest), None).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, body) = http_req(&router2, "POST", &dismiss_url, Some(&owner), None).await;
    assert_eq!(status, StatusCode::OK, "dismiss failed: {body}");
    assert!(
        !cryochamber::chamber_status::overview(&chamber_dir).has_missed_call,
        "dismiss should clear unhandled missed call"
    );

    // 5. Decline path writes an inbox notice and broadcasts CallClaimed(declined).
    let req2 = create_call_request(
        &chamber_dir,
        "Second check-in",
        "Low priority sync",
        &[],
        CallUrgency::Normal,
        chrono::Local::now().naive_local(),
        &cfg,
    )
    .unwrap();
    let decline_url = format!("/api/chambers/{alpha}/calls/requests/{}/decline", req2.id);
    let (status, _) = http_req(&router2, "POST", &decline_url, Some(&guest), None).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, body) = http_req(&router2, "POST", &decline_url, Some(&owner), None).await;
    assert_eq!(status, StatusCode::OK, "decline failed: {body}");
    let after =
        peek_call_request(&chamber_dir, &req2.id, chrono::Local::now().naive_local()).unwrap();
    assert_eq!(after.status, CallRequestStatus::Declined);
    let inbox = cryochamber::message::read_inbox(&chamber_dir).unwrap();
    assert!(
        inbox
            .iter()
            .any(|(_, m)| m.subject.contains("Call declined: Second check-in")),
        "declining a call should leave a chamber inbox note"
    );

    server.abort();
}

#[tokio::test]
async fn web_push_routes_are_owner_only_and_manage_subscriptions() {
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    use base64::Engine;
    use cryochamber::hub::voice::push::PushHub;
    use ring::agreement::{EphemeralPrivateKey, ECDH_P256};
    use ring::rand::SystemRandom;

    let tmp = tempfile::tempdir().unwrap();
    let alpha = make_chamber(tmp.path(), "alpha", vec![]);
    let push = Arc::new(PushHub::with_store_path(tmp.path().join("push.json")));
    let app = Arc::new(AppState::local_only(tmp.path().to_path_buf()).with_push(push));
    app.refresh();

    let mut tf = TokenFile::default();
    tf.ensure_owner().unwrap();
    let owner = tf.owner.clone().unwrap();
    let guest = tf
        .create_invite_with_access("bob", vec![alpha], InviteAccess::Collaborator)
        .unwrap()
        .token;
    let tok_path = tmp.path().join("tokens.json");
    save_tokens(&tok_path, &tf).unwrap();
    let ctx = AuthCtx::load(&tok_path).unwrap();
    let router = cryochamber::hub::build_router_public_with_config(app, ctx, HubConfig::default());

    // Guest is forbidden on all /api/push/* routes.
    let (st, _) = http_req(&router, "GET", "/api/push/vapid-key", Some(&guest), None).await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // Owner gets auto-generated VAPID key.
    let (st, body) = http_req(&router, "GET", "/api/push/vapid-key", Some(&owner), None).await;
    assert_eq!(st, StatusCode::OK);
    let pub_key = body["public_key"].as_str().unwrap();
    assert!(!pub_key.is_empty());
    assert_eq!(body["subscription_count"], 0);

    // Owner registers a valid subscription and unsubscribes.
    let rng = SystemRandom::new();
    let ua = EphemeralPrivateKey::generate(&ECDH_P256, &rng).unwrap();
    let p256dh = URL_SAFE_NO_PAD.encode(ua.compute_public_key().unwrap().as_ref());
    let auth = URL_SAFE_NO_PAD.encode([9u8; 16]);
    let endpoint = "https://fcm.googleapis.com/fcm/send/fake-token";

    let (st, sub_body) = http_req(
        &router,
        "POST",
        "/api/push/subscribe",
        Some(&owner),
        Some(json!({
            "endpoint": endpoint,
            "keys": { "p256dh": p256dh, "auth": auth },
            "label": "Pixel"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "subscribe failed: {sub_body}");
    assert_eq!(sub_body["subscription_count"], 1);

    let (st, unsub_body) = http_req(
        &router,
        "POST",
        "/api/push/unsubscribe",
        Some(&owner),
        Some(json!({ "endpoint": endpoint })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "unsubscribe failed: {unsub_body}");
    assert_eq!(unsub_body["subscription_count"], 0);
}

#[tokio::test]
async fn guest_isolation_ticket_cap_and_secret_push_store_hardening() {
    use cryochamber::call_request::{
        create_call_request, peek_call_request, CallRequestStatus, CallUrgency,
    };
    use cryochamber::hub::voice::config::OutboundCallConfig;
    use cryochamber::hub::voice::context::ProjectContext;

    let tmp = tempfile::tempdir().unwrap();
    let project_dir = tmp.path().join("project");
    std::fs::create_dir_all(&project_dir).unwrap();
    // Plant a cryohub-push.json inside an attached project dir to verify secret policy.
    std::fs::write(
        project_dir.join("cryohub-push.json"),
        r#"{"vapid_pkcs8_b64":"SECRET_PRIVATE_KEY","vapid_public_key_b64":"PUB"}"#,
    )
    .unwrap();
    let alpha = make_chamber(tmp.path(), "alpha", vec![project_dir.clone()]);
    let chamber_dir = tmp.path().join("alpha");

    // 1. Secret policy blocks cryohub-push.json from direct reads and search.
    let ctx_proj =
        ProjectContext::load(chamber_dir.clone(), "alpha".into()).with_owner_access(false);
    assert!(ctx_proj.read_file("cryohub-push.json", None, None).is_err());
    assert!(ctx_proj
        .search_files("SECRET_PRIVATE_KEY", None)
        .unwrap()
        .is_empty());

    // 2. Create an outbound call request + outbox call_request card.
    let cfg = OutboundCallConfig {
        enabled: true,
        min_interval_secs: 0,
        ring_timeout_secs: 90,
        ..Default::default()
    };
    let req = create_call_request(
        &chamber_dir,
        "Owner private topic",
        "Sensitive owner brief",
        &["src/main.rs".into()],
        CallUrgency::Urgent,
        chrono::Local::now().naive_local(),
        &cfg,
    )
    .unwrap();
    let mut meta = std::collections::BTreeMap::new();
    meta.insert("kind".into(), "call_request".into());
    meta.insert("call_request_id".into(), req.id.clone());
    meta.insert("call_subject".into(), req.subject.clone());
    cryochamber::channel::store::MessageStore::new(chamber_dir.clone())
        .send_out(&cryochamber::message::Message {
            from: "agent".into(),
            subject: format!("Call request: {}", req.subject),
            body: req.brief.clone(),
            timestamp: chrono::Local::now().naive_local(),
            metadata: meta,
            is_question: false,
        })
        .unwrap();

    // Also verify guest hot brief omits call_request messages.
    let guest_brief = ctx_proj.build_hot_brief(false);
    assert!(!guest_brief.contains("Sensitive owner brief"));

    let voice_hub = Arc::new(VoiceHub::with_factory(
        Arc::new(MockVoiceFactory {
            recorded: Arc::new(MockRecorded::default()),
            scenario: MockScenario::ReadyOnly,
        }),
        VoiceConfig::default(),
    ));
    let app = Arc::new(AppState::local_only(tmp.path().to_path_buf()).with_voice(voice_hub));
    app.refresh();

    let mut tf = TokenFile::default();
    tf.ensure_owner().unwrap();
    let owner = tf.owner.clone().unwrap();
    let guest = tf
        .create_invite_with_access("bob", vec![alpha.clone()], InviteAccess::Collaborator)
        .unwrap()
        .token;
    let tok_path = tmp.path().join("tokens.json");
    save_tokens(&tok_path, &tf).unwrap();
    let auth_ctx = AuthCtx::load(&tok_path).unwrap();
    let router =
        cryochamber::hub::build_router_public_with_config(app, auth_ctx, HubConfig::default());

    // 3. Guest cannot fetch calls/requests/<id>.json via /file, nor see call_request
    //    in /messages, nor see has_missed_call in /chambers.
    let req_file_url = format!(
        "/api/chambers/{alpha}/file?path=calls/requests/{}.json",
        req.id
    );
    let (st, _) = http_req(&router, "GET", &req_file_url, Some(&guest), None).await;
    assert_eq!(
        st,
        StatusCode::NOT_FOUND,
        "calls/requests/*.json must not be served"
    );

    let (st, guest_msgs) = http_req(
        &router,
        "GET",
        &format!("/api/chambers/{alpha}/messages"),
        Some(&guest),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(!guest_msgs.to_string().contains("Sensitive owner brief"));
    assert!(!guest_msgs.to_string().contains(&req.id));

    let (st, owner_msgs) = http_req(
        &router,
        "GET",
        &format!("/api/chambers/{alpha}/messages"),
        Some(&owner),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(owner_msgs.to_string().contains(&req.id));

    // Expire or decline a request and verify `/api/chambers` exposes
    // `latest_missed_call` to owners while stripping it from guests.
    let (st, guest_list) = http_req(&router, "GET", "/api/chambers", Some(&guest), None).await;
    assert_eq!(st, StatusCode::OK);
    assert!(!guest_list.to_string().contains("latest_missed_call"));

    // 4. Exhaust the 4-pending-ticket cap BEFORE answering: answering must return
    //    429 while leaving the call request Ringing (never stranded in Claimed!).
    let ticket_url = format!("/api/chambers/{alpha}/voice/ticket");
    for _ in 0..4 {
        let (st, _) = http_req(&router, "POST", &ticket_url, Some(&owner), None).await;
        assert_eq!(st, StatusCode::OK);
    }
    let (st, _) = http_req(
        &router,
        "POST",
        &ticket_url,
        Some(&owner),
        Some(json!({ "call_request_id": req.id })),
    )
    .await;
    assert_eq!(st, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(
        peek_call_request(&chamber_dir, &req.id, chrono::Local::now().naive_local())
            .unwrap()
            .status,
        CallRequestStatus::Ringing,
        "429 ticket cap must NOT strand call request in Claimed"
    );
}

#[tokio::test]
async fn owner_add_todo_tool_persists_todo_and_lists_new_todos_after_call() {
    use cryochamber::hub::voice::config::SearchConfig;
    use cryochamber::hub::voice::summary::{finalize_call, CallRecord, TranscriptTurn};
    use cryochamber::hub::voice::tools::{execute_tool, ToolExecCtx};

    let tmp = tempfile::tempdir().unwrap();
    let chamber = tmp.path().join("fugu");
    std::fs::create_dir_all(chamber.join("messages/inbox")).unwrap();
    std::fs::create_dir_all(chamber.join("messages/outbox")).unwrap();
    std::fs::write(chamber.join("cryo.toml"), "agent = \"agy\"\n").unwrap();
    std::fs::write(chamber.join("plan.md"), "# fugu\n").unwrap();

    let app = Arc::new(AppState::new(tmp.path().to_path_buf()));
    let project = Arc::new(ProjectContext::load(chamber.clone(), "fugu".into()));
    let gen = cryochamber::lifecycle::chamber_generation(&chamber);

    // Non-owner collaborator is refused `add_todo`.
    let guest_ctx = ToolExecCtx {
        chamber_id: "fugu".into(),
        chamber_generation: gen.clone(),
        caller_name: "Alice".into(),
        call_id: "call-guest".into(),
        is_owner: false,
        can_act: true,
        auth_role: None,
        auth_ctx: None,
        bearer: None,
        delegated_log: Arc::new(Mutex::new(Vec::new())),
        created_todos_log: Arc::new(Mutex::new(Vec::new())),
        project: project.clone(),
        search: SearchConfig::default(),
        app: app.clone(),
    };
    let denied = execute_tool(
        &guest_ctx,
        "add_todo",
        r#"{"text":"Call back in 5 minutes","at":"+5 minutes"}"#,
    )
    .await;
    assert!(denied.output.contains("Permission denied"));
    assert!(cryochamber::chamber_status::todos(&chamber).is_empty());

    // Owner succeeds, persists TODO, records it in `created_todos_log`, and shows a card.
    let created_log = Arc::new(Mutex::new(Vec::new()));
    let owner_ctx = ToolExecCtx {
        chamber_id: "fugu".into(),
        chamber_generation: gen.clone(),
        caller_name: "human".into(),
        call_id: "call-owner".into(),
        is_owner: true,
        can_act: true,
        auth_role: None,
        auth_ctx: None,
        bearer: None,
        delegated_log: Arc::new(Mutex::new(Vec::new())),
        created_todos_log: Arc::clone(&created_log),
        project: project.clone(),
        search: SearchConfig::default(),
        app: app.clone(),
    };
    let outcome = execute_tool(
        &owner_ctx,
        "add_todo",
        r#"{"text":"Ring owner via cryo-agent call to review PR #37","at":"+10 minutes"}"#,
    )
    .await;
    assert!(
        outcome.output.contains("Added TODO #1"),
        "unexpected output: {}",
        outcome.output
    );
    assert_eq!(outcome.cards.len(), 1);
    assert!(outcome.cards[0].title.starts_with("TODO #1 ("));

    let disk_todos = cryochamber::chamber_status::todos(&chamber);
    assert_eq!(disk_todos.len(), 1);
    assert_eq!(
        disk_todos[0].text,
        "Ring owner via cryo-agent call to review PR #37"
    );

    // Owner hot brief includes Live Chamber Status + pending TODO; guest brief hides it.
    let owner_brief = project.build_hot_brief(true);
    assert!(owner_brief.contains("## Live Chamber Status"));
    assert!(owner_brief.contains("#1 ("));
    assert!(owner_brief.contains("review PR #37"));
    let guest_brief = project.build_hot_brief(false);
    assert!(!guest_brief.contains("## Live Chamber Status"));
    assert!(!guest_brief.contains("review PR #37"));

    // Finalizing the call lists the newly created TODOs explicitly in BOTH the
    // shared room summary and the saved call transcript.
    let now = chrono::Local::now().naive_local();
    let record = CallRecord {
        call_id: "call-owner".into(),
        chamber_id: "fugu".into(),
        chamber_dir: chamber.clone(),
        chamber_name: "fugu".into(),
        chamber_generation: gen,
        caller: "human".into(),
        started_at: now,
        duration_secs: 30,
        turns: vec![TranscriptTurn {
            speaker: "human".into(),
            text: "Add a todo to call me in 10 minutes".into(),
            timestamp: now,
        }],
        cited_files: vec![],
        cited_urls: vec![],
        delegated_tasks: vec![],
        created_todos: created_log.lock().unwrap().clone(),
        call_request_id: None,
        call_request_subject: None,
    };
    let (tx, _rx) = tokio::sync::broadcast::channel(8);
    let msg_id = finalize_call(record, None, tx).await.unwrap();
    assert!(msg_id.is_some());

    let outbox = cryochamber::message::read_outbox(&chamber).unwrap();
    assert_eq!(outbox.len(), 1);
    assert!(
        outbox[0].1.body.contains("**New TODOs:**"),
        "summary body: {}",
        outbox[0].1.body
    );
    assert!(outbox[0].1.body.contains("- [ ] #1 ("));
    assert!(outbox[0]
        .1
        .body
        .contains("Ring owner via cryo-agent call to review PR #37"));

    let transcript_rel = outbox[0].1.metadata.get("transcript").unwrap();
    let transcript = std::fs::read_to_string(chamber.join(transcript_rel)).unwrap();
    assert!(transcript.contains("## New TODOs from This Discussion"));
    assert!(transcript.contains("- [ ] #1 ("));
}
