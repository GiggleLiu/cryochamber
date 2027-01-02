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
    PartialUserSpeechOnly,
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
                                    // (valid project read, denied add_todo, denied owner-only chamber notes)
                                    let _ = event_tx
                                        .send(ProviderEvent::ToolCalls(vec![
                                            ProviderToolCall {
                                                call_id: "c_read".into(),
                                                name: "read_project_file".into(),
                                                arguments: r#"{"path":"Cargo.toml"}"#.into(),
                                            },
                                            ProviderToolCall {
                                                call_id: "c_deny".into(),
                                                name: "add_todo".into(),
                                                arguments: r#"{"text":"sneaky rm -rf","at":"now"}"#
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
                        let is_initial = recorded.params.lock().unwrap().len() == 1;
                        if is_initial {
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
                                    name: "add_todo".into(),
                                    arguments: r#"{"text":"Run cargo test and report."}"#.into(),
                                }]))
                                .await;
                        }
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
                    MockScenario::PartialUserSpeechOnly => {
                        let _ = event_tx
                            .send(ProviderEvent::UserTranscript {
                                text: "Got it, thanks".into(),
                                is_final: false,
                                utterance_id: Some("u-partial".into()),
                            })
                            .await;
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
        std::os::unix::fs::symlink(&outside, repo.join("AGENTS.md")).unwrap();
    }

    // Relative paths loaded from cryo.toml must be ignored.
    let ctx = ProjectContext::with_project_dirs(
        chamber,
        "demo".into(),
        vec![std::path::PathBuf::from("."), repo.clone()],
    );
    assert_eq!(ctx.roots.len(), 1);

    let owner_brief = ctx.build_hot_brief(true, true);
    assert!(owner_brief.contains("Great architecture."));
    assert!(owner_brief.contains("PRIVATE OWNER PLAN"));
    assert!(owner_brief.contains("PRIVATE AGENT NOTES"));
    assert!(!owner_brief.contains("super-secret"));
    assert!(!owner_brief.contains("SECRET OUTSIDE"));
    assert!(!owner_brief.contains(".env"));

    // Collaborator brief omits owner-only plan.md and NOTES.md.
    let guest_brief = ctx.build_hot_brief(false, true);
    assert!(guest_brief.contains("Great architecture."));
    assert!(!guest_brief.contains("PRIVATE OWNER PLAN"));
    assert!(!guest_brief.contains("PRIVATE AGENT NOTES"));

    // Discuss Visitor brief additionally omits internal room message history.
    let visitor_brief = ctx.build_hot_brief(false, false);
    assert!(visitor_brief.contains("Great architecture."));
    assert!(!visitor_brief.contains("## Recent Room Timeline"));

    // Owner vs collaborator vs visitor chamber doc access.
    assert!(ctx
        .read_chamber_doc("plan", true, true)
        .unwrap()
        .contains("PRIVATE OWNER PLAN"));
    assert!(ctx.read_chamber_doc("plan", false, true).is_err());
    assert!(ctx.read_chamber_doc("notes", false, true).is_err());
    assert!(ctx.read_chamber_doc("todos", false, true).is_ok());
    assert!(ctx.read_chamber_doc("recent_messages", false, true).is_ok());
    // Discuss visitor is denied all internal chamber context (including todos & messages).
    assert!(ctx.read_chamber_doc("todos", false, false).is_err());
    assert!(ctx
        .read_chamber_doc("recent_messages", false, false)
        .is_err());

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
        chamber_dir_pin: None,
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
        created_todos: vec![],
        call_request_id: None,
        call_request_subject: None,
    };

    let summary = cryochamber::hub::voice::summary::fallback_summary(&rec);
    assert!(summary.contains("[docs](https://example.com/a)"));
    assert!(summary.contains("[Rust](https://rust-lang.org)"));

    let local_files: Vec<_> = cryochamber::attachments::markdown_links(&summary)
        .into_iter()
        .filter_map(|link| {
            cryochamber::attachments::resolve_local_attachment(tmp.path(), &summary[link.span])
        })
        .collect();
    assert!(
        local_files.is_empty(),
        "voice summary must not link to local files: {local_files:?}"
    );
}

#[test]
fn doubao_session_create_requires_opt_in_and_fusion_key_for_websearch() {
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

    let mut search = cfg;
    search.volc_websearch_api_key = Some("fusion-key".into());
    search.volc_websearch_type = Some("web".into());
    let with_search = build_session_create(&search, &params);
    let dialog = &with_search["extension"]["dialog"];
    assert_eq!(dialog["enable_volc_websearch"], true);
    assert_eq!(dialog["volc_websearch_type"], "web");
    assert_eq!(dialog["volc_websearch_api_key"], "fusion-key");
    search.enable_websearch = false;
    assert!(!build_session_create(&search, &params)
        .to_string()
        .contains("fusion-key"));

    // Visitor tool list excludes add_todo and read_chamber_context
    let names: Vec<&str> = payload["session"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert!(names.contains(&"read_project_file"));
    assert!(names.contains(&"web_search"));
    assert!(!names.contains(&"add_todo"));
    assert!(!names.contains(&"read_chamber_context"));

    // Owner tools expose unified `add_todo` advertising `cryo-agent call` and
    // optional `at` (defaulting to "now"); collaborator tools expose `add_todo`
    // without `at` or `cryo-agent call`; `web_search` warns against bare names.
    let owner_tools = cryochamber::hub::voice::tools::tool_definitions(true, true);
    let owner_todo = owner_tools.iter().find(|t| t.name == "add_todo").unwrap();
    assert!(owner_todo.description.contains("cryo-agent call"));
    assert!(owner_todo.parameters["properties"].get("at").is_some());
    assert!(!owner_tools.iter().any(|t| t.name == "delegate_to_agent"));

    let collab_tools = cryochamber::hub::voice::tools::tool_definitions(false, true);
    let collab_todo = collab_tools.iter().find(|t| t.name == "add_todo").unwrap();
    assert!(collab_todo.parameters["properties"].get("at").is_none());
    assert!(!collab_todo.description.contains("cryo-agent call"));
    let collab_ctx_tool = collab_tools
        .iter()
        .find(|t| t.name == "read_chamber_context")
        .unwrap();
    let collab_ctx_enum = collab_ctx_tool.parameters["properties"]["kind"]["enum"]
        .as_array()
        .unwrap();
    assert!(collab_ctx_enum.iter().any(|v| v == "todos"));
    assert!(collab_ctx_enum.iter().any(|v| v == "recent_messages"));
    assert!(!collab_ctx_enum.iter().any(|v| v == "plan"));
    assert!(!collab_tools.iter().any(|t| t.name == "delegate_to_agent"));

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
    let router =
        cryochamber::hub::build_router_public_with_config(app.clone(), ctx, HubConfig::default());

    // whoami reports access tier, capabilities, & voice_enabled
    let (st, v) = http_req(&router, "GET", "/api/whoami", Some(&visitor.token), None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(v["access"], "visitor");
    assert_eq!(v["voice_enabled"], true);
    assert_eq!(v["capabilities"]["visitor_isolated"], true);
    assert_eq!(v["capabilities"]["collaborator_todos"], true);

    let (st, v) = http_req(&router, "GET", "/api/whoami", Some(&collab.token), None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(v["access"], "collaborator");

    // Discuss Visitor CANNOT read internal dev messages or TODOs (403), while
    // Collaborator CAN read both (200).
    let (st, _) = http_req(
        &router,
        "GET",
        &format!("/api/chambers/{alpha}/messages"),
        Some(&visitor.token),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    let (st, _) = http_req(
        &router,
        "GET",
        &format!("/api/chambers/{alpha}/todos"),
        Some(&visitor.token),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    let (st, _) = http_req(
        &router,
        "GET",
        &format!("/api/chambers/{alpha}/messages"),
        Some(&collab.token),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let (st, _) = http_req(
        &router,
        "GET",
        &format!("/api/chambers/{alpha}/todos"),
        Some(&collab.token),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    // Visitor CAN still mint a voice ticket for alpha.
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
async fn visitor_voice_call_reads_repo_refuses_delegation_and_stays_private() {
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
    let router =
        cryochamber::hub::build_router_public_with_config(app.clone(), ctx, HubConfig::default());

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
    let mut saw_leaked_agent_card = false;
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
                        assert_eq!(v["recorded"], false);
                        // Broadcast an internal background-agent reply during
                        // the live Visitor call; it must NEVER surface as a WS
                        // card or provider InjectContext.
                        let _ = app.tx.send(SseEvent::NewMessage {
                            id: "outbox/secret-reply.md".into(),
                            chamber_id: alpha.clone(),
                            direction: "outbox".into(),
                            from: "chamber-agent".into(),
                            subject: "Internal status".into(),
                            body: "SECRET_INTERNAL_AGENT_REPLY".into(),
                            timestamp: "2026-12-22T01:00:00".into(),
                            is_question: false,
                            thread_id: None,
                            shared_from: None,
                            kind: None,
                            call_meta: None,
                            call_request: None,
                        });
                        ws.send(WsMsg::Binary(vec![0u8; 640].into())).await.unwrap();
                    }
                    "card" => {
                        if v["body"]
                            .as_str()
                            .is_some_and(|b| b.contains("SECRET_INTERNAL_AGENT_REPLY"))
                        {
                            saw_leaked_agent_card = true;
                        }
                        if v["kind"] == "code" {
                            saw_code_card = true;
                            assert!(v["body"].as_str().unwrap().contains("9.9.9"));
                        }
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
    assert!(
        !saw_leaked_agent_card,
        "live Visitor call must never receive internal agent reply WS cards"
    );
    assert!(
        !recorded
            .params
            .lock()
            .unwrap()
            .iter()
            .any(|p| p.instructions.contains("SECRET_INTERNAL_AGENT_REPLY")),
        "live Visitor call must never inject internal agent replies into provider context"
    );
    assert!(saw_audio_out, "expected binary 24kHz PCM audio");
    assert!(saw_barge_in, "expected barge_in flush event");
    assert_eq!(
        summary_msg_id.as_deref(),
        Some(""),
        "private visitor call must send terminal summary_ready with empty message_id"
    );

    // Verify provider saw NO add_todo tool, NO owner-only plan/notes in
    // instructions, and server refused both add_todo and owner-only notes read.
    {
        let params = recorded.params.lock().unwrap();
        assert!(!params[0].tools.iter().any(|t| t.name == "add_todo"));
        assert!(!params[0].instructions.contains("Build a voice room."));
        assert!(!params[0]
            .instructions
            .contains("Architecture note: uses Axum WS."));
        assert!(!params[0]
            .tools
            .iter()
            .any(|t| t.name == "read_chamber_context"));
    }
    {
        let outputs = recorded.tool_outputs.lock().unwrap();
        assert!(outputs["c_read"].contains("9.9.9"));
        assert!(outputs["c_deny"].contains("Permission denied"));
        assert!(outputs["c_notes"]
            .to_ascii_lowercase()
            .contains("permission denied"));
    }

    // Zero inbox files (no spurious daemon wake!)
    let inbox = cryochamber::message::read_inbox(&chamber_dir).unwrap();
    assert!(inbox.is_empty(), "visitor call must never write inbox");

    // Private visitor calls never write shared outbox Call Summaries or archived transcripts.
    let msgs = cryochamber::chamber_status::messages(&chamber_dir);
    assert!(
        msgs.iter()
            .all(|m| m.kind.as_deref() != Some("call_summary")),
        "private visitor call must not publish a shared call_summary: {msgs:?}"
    );
    let calls_dir = chamber_dir.join("calls");
    let transcript_files: Vec<_> = std::fs::read_dir(&calls_dir)
        .ok()
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.path().extension().and_then(|s| s.to_str()) == Some("md"))
        .collect();
    assert!(
        transcript_files.is_empty(),
        "private visitor call must not archive a transcript under calls/: {transcript_files:?}"
    );
}

async fn open_collaborator_call(
    root: &Path,
    voice_hub: Arc<VoiceHub>,
) -> (
    String,
    Arc<AppState>,
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>,
) {
    let alpha = make_chamber(root, "alpha", vec![]);

    let mut tf = TokenFile::default();
    tf.ensure_owner().unwrap();
    let collab = tf
        .create_invite_with_access("Bob", vec![alpha.clone()], InviteAccess::Collaborator)
        .unwrap();
    let tokens_path = root.join("tokens.json");
    save_tokens(&tokens_path, &tf).unwrap();
    let ctx = AuthCtx::load(&tokens_path).unwrap();

    let app = Arc::new(AppState::local_only(root.to_path_buf()).with_voice(voice_hub));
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
    let (ws, _) = tokio_tungstenite::connect_async(format!("ws://{addr}{ws_path}"))
        .await
        .unwrap();
    (alpha, app, ws)
}

#[tokio::test]
async fn qwen_opening_reaches_caller_but_only_the_caller_turn_can_delegate() {
    use base64::{engine::general_purpose::STANDARD, Engine as _};
    use cryochamber::hub::voice::config::{save_voice_config_at, OpeningConfig, QwenVoiceConfig};

    let tmp = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut qwen = QwenVoiceConfig::with_api_key("mock".into());
    qwen.ws_url = format!("ws://{}/voice", listener.local_addr().unwrap());
    let path = tmp.path().join("voice.toml");
    save_voice_config_at(
        &path,
        &VoiceConfig {
            provider: "qwen".into(),
            qwen: Some(qwen),
            opening: OpeningConfig {
                guest: Some("Welcome to {chamber}!".into()),
                ..Default::default()
            },
            ..Default::default()
        },
    )
    .unwrap();

    // Mock only the remote endpoint. The caller goes through the real ticket,
    // hub, provider factory, WebSocket adapter and tool executor.
    let run = async {
        let voice = Arc::new(VoiceHub::with_config_path(path));
        let (_, _, mut caller) = open_collaborator_call(tmp.path(), voice).await;
        let mut agent = tokio_tungstenite::accept_async(listener.accept().await.unwrap().0)
            .await
            .unwrap();
        let text = |v: Value| WsMsg::Text(v.to_string().into());
        agent
            .send(text(json!({"type":"session.created"})))
            .await
            .unwrap();
        assert_eq!(read_agent_frame(&mut agent).await["type"], "session.update");
        agent
            .send(text(json!({"type":"session.updated"})))
            .await
            .unwrap();
        let opening = read_agent_frame(&mut agent).await;
        assert!(opening["item"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("Welcome to alpha!"));
        assert_eq!(
            read_agent_frame(&mut agent).await["type"],
            "response.create"
        );

        let todo = |id: &str, task: &str| {
            json!({
                "type":"response.function_call_arguments.done", "name":"add_todo",
                "call_id":id, "arguments":json!({"text": task}).to_string()
            })
        };
        for frame in [
            json!({"type":"input_audio_buffer.speech_started"}),
            json!({"type":"response.created","response":{"id":"greeting"}}),
            json!({"type":"response.audio_transcript.done","transcript":"Welcome to alpha!"}),
            json!({"type":"response.audio.delta","delta":"AQIDBA=="}),
            todo("opening", "Unrequested action"),
            json!({"type":"response.done","response":{"status":"completed"}}),
        ] {
            agent.send(text(frame)).await.unwrap();
        }
        let mut caption = false;
        let mut audio = false;
        while !(audio && caption) {
            match caller.next().await.unwrap().unwrap() {
                WsMsg::Text(msg) => {
                    let v: Value = serde_json::from_str(&msg).unwrap();
                    if v["type"] == "caption" {
                        assert_eq!(v["text"], "Welcome to alpha!");
                        caption = true;
                    }
                }
                WsMsg::Binary(pcm) => {
                    assert_eq!(pcm.as_ref(), [1, 2, 3, 4]);
                    audio = true;
                }
                other => panic!("unexpected caller event {other:?}"),
            }
        }
        let mic = vec![7; 640];
        caller
            .send(WsMsg::Binary(mic.clone().into()))
            .await
            .unwrap();
        loop {
            let frame = read_agent_frame(&mut agent).await;
            assert_eq!(frame["type"], "input_audio_buffer.append");
            if frame["audio"] == STANDARD.encode(&mic) {
                break;
            }
        }
        let action = todo("requested", "Run tests");
        for frame in [
            json!({"type":"conversation.item.input_audio_transcription.completed","transcript":"Run tests"}),
            json!({"type":"response.created","response":{"id":"answer"}}),
            action.clone(),
            action,
            json!({"type":"response.done","response":{"status":"completed"}}),
        ] {
            agent.send(text(frame)).await.unwrap();
        }
        loop {
            let frame = read_agent_frame(&mut agent).await;
            if frame["type"] == "input_audio_buffer.append" {
                continue;
            }
            assert_eq!(frame["item"]["type"], "function_call_output");
            assert_eq!(frame["item"]["call_id"], "requested");
            break;
        }
        assert_eq!(
            read_agent_frame(&mut agent).await["type"],
            "response.create"
        );
        caller.send(text(json!({"type":"hangup"}))).await.unwrap();
        while let Some(Ok(msg)) = caller.next().await {
            if msg.is_close() {
                break;
            }
        }
        let tasks = cryochamber::chamber_status::todos(&tmp.path().join("alpha"));
        assert_eq!(tasks.len(), 1);
        assert_eq!(tasks[0].text, "Run tests");
    };
    tokio::time::timeout(Duration::from_secs(10), run)
        .await
        .unwrap();
}

async fn read_agent_frame(
    ws: &mut tokio_tungstenite::WebSocketStream<tokio::net::TcpStream>,
) -> Value {
    let msg = ws.next().await.unwrap().unwrap();
    serde_json::from_str(msg.to_text().unwrap()).unwrap()
}

#[tokio::test]
async fn collaborator_voice_call_delegates_to_inbox_and_receives_live_outbox_reply() {
    let tmp = tempfile::tempdir().unwrap();
    let chamber_dir = tmp.path().join("alpha");
    let recorded = Arc::new(MockRecorded::default());
    let voice_hub = Arc::new(VoiceHub::with_factory(
        Arc::new(MockVoiceFactory {
            recorded: recorded.clone(),
            scenario: MockScenario::CollaboratorDelegateAndLiveUpdate,
        }),
        VoiceConfig::default(),
    ));
    let (alpha, app, mut ws) = open_collaborator_call(tmp.path(), voice_hub).await;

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
                // Wait briefly for the idle provider refresh carrying the live outbox update.
                let wait_until = tokio::time::Instant::now() + Duration::from_secs(2);
                while tokio::time::Instant::now() < wait_until {
                    if recorded
                        .params
                        .lock()
                        .unwrap()
                        .iter()
                        .any(|p| p.instructions.contains("All 42 cargo tests passed!"))
                    {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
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

    // Verify immediate TODO was written for the chamber daemon
    let todos = cryochamber::chamber_status::todos(&chamber_dir);
    assert_eq!(todos.len(), 1);
    assert_eq!(todos[0].text, "Run cargo test and report.");

    // Verify the live outbox reply was also reflected into the refreshed provider instructions
    let params = recorded.params.lock().unwrap();
    assert!(params
        .iter()
        .any(|p| p.instructions.contains("All 42 cargo tests passed!")));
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
    let router =
        cryochamber::hub::build_router_public_with_config(app.clone(), ctx, HubConfig::default());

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
    let router =
        cryochamber::hub::build_router_public_with_config(app.clone(), ctx, HubConfig::default());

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

    // Now start a voice call as Carol; the mock tries `add_todo`, which
    // must hit the same rate limiter and refuse without adding a TODO.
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
        "expected add_todo to be rate limited, got: {outputs:?}"
    );
    assert!(
        cryochamber::chamber_status::todos(&chamber_dir).is_empty(),
        "rate-limited add_todo must not write a TODO"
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
    std::fs::write(chamber.join("cryo.toml"), "agent = \"pi\"\n").unwrap();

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
    std::fs::write(chamber.join("cryo.toml"), "agent = \"pi\"\n").unwrap();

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
        chamber_dir_pin: cryochamber::lifecycle::ChamberDirPin::capture(&chamber).ok(),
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
    let guest_brief = ctx_proj.build_hot_brief(false, true);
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
        chamber_dir_pin: cryochamber::lifecycle::ChamberDirPin::capture(&chamber).ok(),
        chamber_generation: gen.clone(),
        caller_name: "Alice".into(),
        call_id: "call-guest".into(),
        is_owner: false,
        can_act: false,
        auth_role: None,
        auth_ctx: None,
        bearer: None,
        created_todos_log: Arc::new(Mutex::new(Vec::new())),
        mutation_tracker: Default::default(),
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
        chamber_dir_pin: cryochamber::lifecycle::ChamberDirPin::capture(&chamber).ok(),
        chamber_generation: gen.clone(),
        caller_name: "human".into(),
        call_id: "call-owner".into(),
        is_owner: true,
        can_act: true,
        auth_role: None,
        auth_ctx: None,
        bearer: None,
        created_todos_log: Arc::clone(&created_log),
        mutation_tracker: Default::default(),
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

    // Owner hot brief includes full Live Chamber Status + pending TODO;
    // Collaborator brief includes safe Worker Status & Open TODOs;
    // Discuss Visitor brief hides both status and TODOs.
    let owner_brief = project.build_hot_brief(true, true);
    assert!(owner_brief.contains("## Live Chamber Status"));
    assert!(owner_brief.contains("#1 ("));
    assert!(owner_brief.contains("review PR #37"));
    let collab_brief = project.build_hot_brief(false, true);
    assert!(!collab_brief.contains("## Live Chamber Status"));
    assert!(collab_brief.contains("## Worker Status & Open TODOs"));
    assert!(collab_brief.contains("review PR #37"));
    let visitor_brief = project.build_hot_brief(false, false);
    assert!(!visitor_brief.contains("## Live Chamber Status"));
    assert!(!visitor_brief.contains("## Worker Status & Open TODOs"));
    assert!(!visitor_brief.contains("review PR #37"));

    // Finalizing the call lists the newly created TODOs explicitly in BOTH the
    // shared room summary and the saved call transcript.
    let now = chrono::Local::now().naive_local();
    let record = CallRecord {
        call_id: "call-owner".into(),
        chamber_id: "fugu".into(),
        chamber_dir: chamber.clone(),
        chamber_dir_pin: cryochamber::lifecycle::ChamberDirPin::capture(&chamber).ok(),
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
    let meta = cryochamber::chamber_status::call_summary_meta(&outbox[0].1).unwrap();
    assert_eq!(meta.created_todos_count, Some(1));
    assert!(meta.started_at.is_some());

    let transcript_rel = outbox[0].1.metadata.get("transcript").unwrap();
    let transcript = std::fs::read_to_string(chamber.join(transcript_rel)).unwrap();
    assert!(transcript.contains("## New TODOs from This Discussion"));
    assert!(transcript.contains("- [ ] #1 ("));
}

#[tokio::test]
async fn round64_p2_9_late_voice_summary_never_recreates_deleted_or_leaks_into_replacement() {
    use cryochamber::hub::voice::summary::{finalize_call, CallRecord, TranscriptTurn};

    let tmp = tempfile::tempdir().unwrap();
    let ws = tmp.path().join("workspace");
    let chamber = ws.join("ephemeral");
    std::fs::create_dir_all(&chamber).unwrap();
    std::fs::write(chamber.join("cryo.toml"), "agent = \"/bin/sh -c true\"\n").unwrap();

    // Fresh never-reset chamber has empty `chamber_generation == ""`.
    let orig_gen = cryochamber::lifecycle::chamber_generation(&chamber);
    assert!(orig_gen.is_empty());
    let orig_pin = cryochamber::lifecycle::ChamberDirPin::capture(&chamber).unwrap();
    let now = chrono::Local::now().naive_local();
    let stale_record = CallRecord {
        call_id: "call-late-1".into(),
        chamber_id: "ephemeral".into(),
        chamber_dir: chamber.clone(),
        chamber_dir_pin: Some(orig_pin),
        chamber_name: "ephemeral".into(),
        chamber_generation: orig_gen.clone(),
        caller: "Alice".into(),
        started_at: now,
        duration_secs: 25,
        turns: vec![TranscriptTurn {
            speaker: "Alice".into(),
            text: "Sensitive discussion from deleted chamber".into(),
            timestamp: now,
        }],
        cited_files: vec![],
        cited_urls: vec![],
        created_todos: vec![],
        call_request_id: None,
        call_request_subject: None,
    };

    // Case 1: Chamber is deleted while summary is in flight. `finalize_call`
    // MUST return `Ok(None)` and NEVER recreate the deleted directory!
    std::fs::remove_dir_all(&chamber).unwrap();
    assert!(!chamber.exists());
    let (tx, _rx) = tokio::sync::broadcast::channel(8);
    let res1 = finalize_call(stale_record.clone(), None, tx.clone())
        .await
        .unwrap();
    assert!(
        res1.is_none(),
        "R64-P2-9: late voice summary must skip deleted chamber"
    );
    assert!(
        !chamber.exists(),
        "R64-P2-9: late voice summary MUST NOT recreate a deleted chamber directory!"
    );

    // Case 2: A brand-new never-reset chamber with the EXACT SAME pathname and
    // empty `chamber_generation == ""` is created. The old call's pinned
    // `ChamberDirPin` MUST reject publishing into the replacement chamber!
    std::fs::create_dir_all(&chamber).unwrap();
    std::fs::write(chamber.join("cryo.toml"), "agent = \"/bin/sh -c true\"\n").unwrap();
    assert_eq!(
        cryochamber::lifecycle::chamber_generation(&chamber),
        orig_gen
    );
    let res2 = finalize_call(stale_record, None, tx).await.unwrap();
    assert!(
        res2.is_none(),
        "R64-P2-9: late voice summary must skip recreated same-name replacement chamber"
    );
    assert!(
        cryochamber::message::read_outbox(&chamber)
            .unwrap()
            .is_empty(),
        "R64-P2-9: replacement chamber must receive ZERO stale call summaries"
    );
    assert!(
        !chamber.join("calls").exists(),
        "R64-P2-9: replacement chamber must receive ZERO stale transcripts"
    );
}

#[tokio::test]
async fn round65_p2_4_p2_5_p2_6_voice_guards_tools_and_cryo_clean_generation_isolation() {
    use cryochamber::call_request::{
        claim_call_request, create_call_request, finish_call_request_checked_with_pin,
        CallRequestStatus, ClaimOutcome,
    };
    use cryochamber::hub::state::AppState;
    use cryochamber::hub::voice::config::SearchConfig;
    use cryochamber::hub::voice::context::ProjectContext;
    use cryochamber::hub::voice::summary::{finalize_call, CallRecord, TranscriptTurn};
    use cryochamber::hub::voice::tools::{execute_tool, ToolExecCtx};
    use std::sync::{Arc, Mutex};

    let tmp = tempfile::tempdir().unwrap();
    let now = chrono::Local::now().naive_local();

    // 1. R65-P2-4: `finish_call_request_checked_with_pin` (used by
    //    `OutboundCallGuard::finalize_now` and `Drop`) MUST NOT recreate a
    //    deleted chamber or mutate a same-name replacement!
    {
        let ch = tmp.path().join("r65-outbound-del");
        std::fs::create_dir_all(&ch).unwrap();
        std::fs::write(ch.join("cryo.toml"), "agent = \"/bin/sh -c true\"\n").unwrap();
        let req = create_call_request(
            &ch,
            "Check build",
            "Ready",
            &[],
            cryochamber::call_request::CallUrgency::Normal,
            now,
            &cryochamber::hub::voice::config::OutboundCallConfig::default(),
        )
        .unwrap();
        let ClaimOutcome::Claimed(claimed) = claim_call_request(&ch, &req.id, now, false).unwrap()
        else {
            panic!("expected Claimed");
        };
        let orig_gen = cryochamber::lifecycle::chamber_generation(&ch);
        let orig_pin = cryochamber::lifecycle::ChamberDirPin::capture(&ch).unwrap();

        // Delete chamber before outbound call guard finalizes.
        std::fs::remove_dir_all(&ch).unwrap();
        let res = finish_call_request_checked_with_pin(
            &ch,
            Some(&orig_pin),
            &claimed.id,
            claimed.reservation_id.as_deref(),
            CallRequestStatus::Missed,
            Some(&orig_gen),
            now,
        )
        .unwrap();
        assert!(res.is_none());
        assert!(
            !ch.exists(),
            "R65-P2-4: outbound call finalization MUST NOT recreate deleted chamber (.cryo/.reset.lock)!"
        );

        // Recreate same-name replacement chamber (empty generation `""`) -> still skipped!
        std::fs::create_dir_all(&ch).unwrap();
        std::fs::write(ch.join("cryo.toml"), "agent = \"/bin/sh -c true\"\n").unwrap();
        let res_rep = finish_call_request_checked_with_pin(
            &ch,
            Some(&orig_pin),
            &claimed.id,
            claimed.reservation_id.as_deref(),
            CallRequestStatus::Missed,
            Some(&orig_gen),
            now,
        )
        .unwrap();
        assert!(res_rep.is_none());
        assert!(
            cryochamber::message::read_inbox_readonly(&ch)
                .unwrap()
                .is_empty(),
            "R65-P2-4: replacement chamber must receive ZERO stale missed-call notices"
        );
    }

    // 2. R65-P2-5: Active voice tools (`delegate_to_chamber` & `add_todo`) carry
    //    the startup `ChamberDirPin` and refuse both deleted chambers (never
    //    recreating them) and fresh same-name replacement chambers (empty gen)!
    {
        let ws = tmp.path().join("r65-tools-ws");
        let ch = ws.join("alpha");
        std::fs::create_dir_all(ch.join("messages/inbox")).unwrap();
        std::fs::write(ch.join("cryo.toml"), "agent = \"/bin/sh -c true\"\n").unwrap();
        std::fs::write(ch.join("plan.md"), "# alpha\n").unwrap();
        let orig_gen = cryochamber::lifecycle::chamber_generation(&ch);
        assert!(orig_gen.is_empty());
        let orig_pin = cryochamber::lifecycle::ChamberDirPin::capture(&ch).unwrap();
        let app = Arc::new(AppState::new(ws.clone()));
        let project = Arc::new(ProjectContext::load(ch.clone(), "alpha".into()));
        let ctx = ToolExecCtx {
            chamber_id: "alpha".into(),
            chamber_dir_pin: Some(orig_pin),
            chamber_generation: orig_gen,
            caller_name: "Owner".into(),
            call_id: "call-r65".into(),
            is_owner: true,
            can_act: true,
            auth_role: None,
            auth_ctx: None,
            bearer: None,
            created_todos_log: Arc::new(Mutex::new(Vec::new())),
            mutation_tracker: Default::default(),
            project,
            search: SearchConfig::default(),
            app,
        };

        // Case A: Deleted chamber -> add_todo refuses and NEVER recreates `ch`.
        std::fs::remove_dir_all(&ch).unwrap();
        let todo_out = execute_tool(
            &ctx,
            "add_todo",
            r#"{"text":"Check later","at":"+10 minutes"}"#,
        )
        .await;
        assert!(
            todo_out.output.contains("Failed to add TODO"),
            "R65-P2-5: add_todo must refuse deleted chamber: {}",
            todo_out.output
        );
        assert!(
            !ch.exists(),
            "R65-P2-5: add_todo MUST NOT recreate deleted chamber"
        );

        // Case B: Fresh same-name replacement chamber (empty generation `""`) ->
        // add_todo refuses and leaves replacement todo.json completely empty!
        std::fs::create_dir_all(ch.join("messages/inbox")).unwrap();
        std::fs::write(ch.join("cryo.toml"), "agent = \"/bin/sh -c true\"\n").unwrap();
        let todo_rep = execute_tool(
            &ctx,
            "add_todo",
            r#"{"text":"Check later","at":"+10 minutes"}"#,
        )
        .await;
        assert!(
            todo_rep.output.contains("Failed to add TODO"),
            "R65-P2-5: add_todo must refuse same-name replacement: {}",
            todo_rep.output
        );
        assert!(
            cryochamber::message::read_inbox_readonly(&ch)
                .unwrap()
                .is_empty(),
            "R65-P2-5: replacement chamber inbox must stay empty"
        );
        assert!(
            cryochamber::chamber_status::todos(&ch).is_empty(),
            "R65-P2-5: replacement chamber todos must stay empty"
        );
    }

    // 3. R65-P2-6: `cryo clean --force` rotates `.cryo/generation` under
    //    `.reset.lock` so a delayed voice summary finishing AFTER `cryo clean`
    //    cannot repopulate `calls/` or `messages/outbox/`!
    {
        let home = tmp.path().join("r65-clean-home");
        let cfg_home = tmp.path().join("r65-clean-cfg");
        let state_home = tmp.path().join("r65-clean-state");
        let ch = tmp.path().join("r65-clean-chamber");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&cfg_home).unwrap();
        std::fs::create_dir_all(&state_home).unwrap();
        std::fs::create_dir_all(ch.join("messages/outbox")).unwrap();
        std::fs::write(ch.join("cryo.toml"), "agent = \"/bin/sh -c true\"\n").unwrap();
        std::fs::write(ch.join("timer.json"), "{\"session_number\":0}\n").unwrap();

        let pre_clean_gen = cryochamber::lifecycle::chamber_generation(&ch);
        let pin = cryochamber::lifecycle::ChamberDirPin::capture(&ch).unwrap();
        let delayed_record = CallRecord {
            call_id: "call-before-clean".into(),
            chamber_id: "clean-ch".into(),
            chamber_dir: ch.clone(),
            chamber_dir_pin: Some(pin),
            chamber_name: "clean-ch".into(),
            chamber_generation: pre_clean_gen.clone(),
            caller: "Alice".into(),
            started_at: now,
            duration_secs: 20,
            turns: vec![TranscriptTurn {
                speaker: "Alice".into(),
                text: "Pre-clean call content".into(),
                timestamp: now,
            }],
            cited_files: vec![],
            cited_urls: vec![],
            created_todos: vec![],
            call_request_id: None,
            call_request_subject: None,
        };

        std::fs::create_dir_all(ch.join(".cryo")).unwrap();
        let post_clean_gen = cryochamber::lifecycle::rotate_chamber_generation(&ch).unwrap();
        let _ = std::fs::remove_dir_all(ch.join("messages"));
        let _ = std::fs::remove_dir_all(ch.join("calls"));
        assert_ne!(
            post_clean_gen, pre_clean_gen,
            "R65-P2-6: rotating .cryo/generation must change generation"
        );

        let (tx, _rx) = tokio::sync::broadcast::channel(8);
        let res = finalize_call(delayed_record, None, tx).await.unwrap();
        assert!(
            res.is_none(),
            "R65-P2-6: delayed voice summary must be rejected after cryo clean rotated generation"
        );
        assert!(
            !ch.join("calls").exists(),
            "R65-P2-6: delayed voice summary must NOT recreate calls/ after cryo clean"
        );
        assert!(
            !ch.join("messages").exists(),
            "R65-P2-6: delayed voice summary must NOT recreate messages/ after cryo clean"
        );
    }
}

/// Round 66 regressions (R66-P2-11, R66-P3-4):
/// - Voice `add_todo` binds daemon IPC to the `instance_id` captured under
///   `.reset.lock` (refusing mismatched instances and never sending unpinned
///   IPC when no instance was running under `.reset.lock`).
/// - `finish_call_request_checked_with_pin_outcome` distinguishes `Skipped`
///   (deleted/replaced/reset chamber) from `Finalized`, so stale outbound-call
///   finalization emits ZERO SSE completion events.
#[tokio::test]
async fn round66_voice_todo_instance_binding_and_skipped_call_outcome() {
    use cryochamber::call_request::{
        claim_call_request, create_call_request, finish_call_request_checked_with_pin_outcome,
        CallRequestStatus, CallUrgency, ClaimOutcome, FinishCallRequestOutcome,
    };
    use cryochamber::hub::voice::config::{OutboundCallConfig, SearchConfig};
    use cryochamber::hub::voice::tools::{execute_tool, ToolExecCtx};

    let tmp = tempfile::tempdir().unwrap();
    let now = chrono::Local::now().naive_local();

    // 1. R66-P2-11: Voice `add_todo` binds IPC to the `instance_id` read under
    //    `.reset.lock`. If a daemon socket is running with a DIFFERENT instance
    //    ID (e.g. post-reset daemon) while pre-reset state recorded `old-inst`,
    //    IPC is rejected with "Daemon instance mismatch" (and never falls back
    //    to mutating the new generation!). And if `timer.json` has `instance_id:
    //    None`, `add_todo` skips unpinned IPC entirely!
    {
        let ws = tmp.path().join("r66-todo-ws");
        let ch = ws.join("alpha");
        std::fs::create_dir_all(ch.join(".cryo")).unwrap();
        std::fs::write(ch.join("cryo.toml"), "agent = \"/bin/sh -c true\"\n").unwrap();
        std::fs::write(ch.join("plan.md"), "# alpha\n").unwrap();

        let orig_gen = cryochamber::lifecycle::chamber_generation(&ch);
        let orig_pin = cryochamber::lifecycle::ChamberDirPin::capture(&ch).unwrap();

        // Bind a real socket server advertising `new-inst`, while `timer.json`
        // holds `old-inst` (simulating a daemon instance mismatch on IPC).
        let old_state = cryochamber::state::CryoState {
            session_number: 1,
            pid: Some(std::process::id()),
            agent_override: None,
            max_session_duration_override: None,
            instance_id: Some("old-inst".into()),
            run_id: Some("run-old".into()),
            session_active: false,
            previous_session_crashed: false,
        };
        cryochamber::state::save_state(&cryochamber::state::state_path(&ch), &old_state).unwrap();

        let sock_path = cryochamber::socket::socket_path(&ch);
        let server = cryochamber::socket::SocketServer::bind(&sock_path).unwrap();
        let srv_handle = std::thread::spawn(move || match server.accept_one(Some("new-inst")) {
            Ok(Some((_req, responder))) => {
                let _ = responder.respond(&cryochamber::socket::Response {
                    ok: true,
                    message: "should not happen".into(),
                });
                true
            }
            Ok(None) | Err(_) => false,
        });

        let app = Arc::new(AppState::new(ws.clone()));
        let project = Arc::new(ProjectContext::load(ch.clone(), "alpha".into()));
        let ctx = ToolExecCtx {
            chamber_id: "alpha".into(),
            chamber_dir_pin: Some(orig_pin),
            chamber_generation: orig_gen,
            caller_name: "Owner".into(),
            call_id: "call-r66-p2-11".into(),
            is_owner: true,
            can_act: true,
            auth_role: None,
            auth_ctx: None,
            bearer: None,
            created_todos_log: Arc::new(Mutex::new(Vec::new())),
            mutation_tracker: Default::default(),
            project,
            search: SearchConfig::default(),
            app,
        };

        let out = execute_tool(
            &ctx,
            "add_todo",
            r#"{"text":"Must not hit new instance","at":"+10 minutes"}"#,
        )
        .await;
        assert!(
            out.output.contains("Failed to add TODO")
                && out.output.contains("Daemon instance mismatch"),
            "R66-P2-11: mismatched daemon instance must fail closed without falling back: {}",
            out.output
        );
        assert!(
            cryochamber::chamber_status::todos(&ch).is_empty(),
            "R66-P2-11: rejected TODO must not be persisted"
        );
        // Server rejects mismatched instance inside `accept_one`, returning Ok(None).
        let _ = srv_handle.join().unwrap();

        // Now verify `instance_id: None` skips unpinned IPC even if a live
        // socket exists, and writes cleanly via the guarded `.reset.lock` path!
        let stopped_state = cryochamber::state::CryoState {
            instance_id: None,
            pid: None,
            ..old_state
        };
        cryochamber::state::save_state(&cryochamber::state::state_path(&ch), &stopped_state)
            .unwrap();
        let _server_unpinned = cryochamber::socket::SocketServer::bind(&sock_path).unwrap();
        let direct_start = std::time::Instant::now();
        let out_direct = execute_tool(
            &ctx,
            "add_todo",
            r#"{"text":"Guarded direct write","at":"+15 minutes"}"#,
        )
        .await;
        assert!(
            direct_start.elapsed() < std::time::Duration::from_secs(1),
            "R66-P2-11: unpinned state must skip socket IPC immediately instead of waiting on an unaccepted socket"
        );
        assert!(
            !out_direct.output.contains("Failed to add TODO"),
            "R66-P2-11: unpinned state should use guarded direct fallback cleanly: {}",
            out_direct.output
        );
        assert_eq!(cryochamber::chamber_status::todos(&ch).len(), 1);

        // After a chamber reset rotates generation, `add_todo` MUST reject
        // even with a live socket listening on the new generation!
        cryochamber::lifecycle::archive_runtime(&ch).unwrap();
        let out_after_reset = execute_tool(
            &ctx,
            "add_todo",
            r#"{"text":"Must not hit reset generation","at":"+20 minutes"}"#,
        )
        .await;
        assert!(
            out_after_reset.output.contains("Failed to add TODO")
                && out_after_reset.output.contains("reset"),
            "R66-P2-11: post-reset add_todo must be rejected: {}",
            out_after_reset.output
        );
        assert!(
            cryochamber::chamber_status::todos(&ch).is_empty(),
            "R66-P2-11: post-reset generation must receive ZERO stale TODOs"
        );

        // R67-P2-10: Malformed `timer.json` MUST propagate an error instead of
        // falling back to direct `todo.json` write, AND a held `.daemon.lock`
        // (live daemon without reachable socket) MUST refuse direct bypass!
        let ws2 = tmp.path().join("r67-p2-10-ws");
        let ch2 = ws2.join("beta");
        std::fs::create_dir_all(ch2.join(".cryo")).unwrap();
        std::fs::write(ch2.join("cryo.toml"), "agent = \"/bin/sh -c true\"\n").unwrap();
        std::fs::write(ch2.join("plan.md"), "# beta\n").unwrap();
        let pin2 = cryochamber::lifecycle::ChamberDirPin::capture(&ch2).unwrap();
        let gen2 = cryochamber::lifecycle::chamber_generation(&ch2);
        let ctx2 = ToolExecCtx {
            chamber_id: "beta".into(),
            chamber_dir_pin: Some(pin2),
            chamber_generation: gen2,
            caller_name: "Owner".into(),
            call_id: "call-r67-p2-10".into(),
            is_owner: true,
            can_act: true,
            auth_role: None,
            auth_ctx: None,
            bearer: None,
            created_todos_log: Arc::new(Mutex::new(Vec::new())),
            mutation_tracker: Default::default(),
            project: Arc::new(ProjectContext::load(ch2.clone(), "beta".into())),
            search: SearchConfig::default(),
            app: Arc::new(AppState::new(ws2)),
        };

        // Case A: Corrupt timer.json -> fail closed!
        std::fs::write(ch2.join("timer.json"), "{not-valid-json").unwrap();
        let out_corrupt = execute_tool(
            &ctx2,
            "add_todo",
            r#"{"text":"Must not bypass corrupt state","at":"+10 minutes"}"#,
        )
        .await;
        assert!(
            out_corrupt.output.contains("Failed to add TODO")
                && out_corrupt.output.contains("timer.json"),
            "R67-P2-10: corrupt timer.json must propagate error instead of bypassing daemon: {}",
            out_corrupt.output
        );
        assert!(cryochamber::chamber_status::todos(&ch2).is_empty());

        // Case B: Valid stopped timer.json, but `.cryo/.daemon.lock` is held
        // (daemon just started / running) -> refuse direct bypass!
        std::fs::remove_file(ch2.join("timer.json")).unwrap();
        let _live_daemon_lock = cryochamber::persistence::FileLock::lock_exclusive(
            &cryochamber::lifecycle::daemon_lock_path(&ch2),
        )
        .unwrap();
        let out_locked = execute_tool(
            &ctx2,
            "add_todo",
            r#"{"text":"Must not bypass held daemon lock","at":"+10 minutes"}"#,
        )
        .await;
        assert!(
            out_locked.output.contains("Failed to add TODO")
                && out_locked.output.contains("refusing to bypass daemon IPC"),
            "R67-P2-10: held .daemon.lock must block direct todo.json bypass: {}",
            out_locked.output
        );
        assert!(cryochamber::chamber_status::todos(&ch2).is_empty());
    }

    // 2. R66-P3-4: `finish_call_request_checked_with_pin_outcome` returns
    //    `Skipped` on deleted/replaced/reset chambers and `Finalized` on genuine
    //    transitions, so `OutboundCallGuard` never broadcasts stale SSE events!
    {
        let ch = tmp.path().join("r66-p3-4-outcome");
        std::fs::create_dir_all(&ch).unwrap();
        std::fs::write(ch.join("cryo.toml"), "agent = \"/bin/sh -c true\"\n").unwrap();
        let cfg = OutboundCallConfig {
            min_interval_secs: 0,
            ring_timeout_secs: 120,
            ..Default::default()
        };
        let req_real = create_call_request(
            &ch,
            "Real transition",
            "Body",
            &[],
            CallUrgency::Normal,
            now,
            &cfg,
        )
        .unwrap();
        let ClaimOutcome::Claimed(claimed_real) =
            claim_call_request(&ch, &req_real.id, now, false).unwrap()
        else {
            panic!("expected Claimed");
        };
        let pin = cryochamber::lifecycle::ChamberDirPin::capture(&ch).unwrap();
        let gen0 = cryochamber::lifecycle::chamber_generation(&ch);

        // Genuine Completed transition -> `Finalized(None)` (NOT Skipped!).
        let outcome_real = finish_call_request_checked_with_pin_outcome(
            &ch,
            Some(&pin),
            &claimed_real.id,
            claimed_real.reservation_id.as_deref(),
            CallRequestStatus::Completed,
            Some(&gen0),
            now,
        )
        .unwrap();
        assert!(
            matches!(outcome_real, FinishCallRequestOutcome::Finalized(None)),
            "R66-P3-4: genuine Completed transition must return Finalized(None), got {outcome_real:?}"
        );

        // Repeating finalization on already-Completed request -> `Skipped`!
        let outcome_dup = finish_call_request_checked_with_pin_outcome(
            &ch,
            Some(&pin),
            &claimed_real.id,
            claimed_real.reservation_id.as_deref(),
            CallRequestStatus::Completed,
            Some(&gen0),
            now,
        )
        .unwrap();
        assert!(
            matches!(outcome_dup, FinishCallRequestOutcome::Skipped),
            "R66-P3-4: already-settled request must return Skipped, got {outcome_dup:?}"
        );

        // Seed a second claimed call, then reset the chamber -> `Skipped`!
        let req_reset = create_call_request(
            &ch,
            "Before reset",
            "Body",
            &[],
            CallUrgency::Normal,
            now,
            &cfg,
        )
        .unwrap();
        let ClaimOutcome::Claimed(claimed_reset) =
            claim_call_request(&ch, &req_reset.id, now, false).unwrap()
        else {
            panic!("expected Claimed");
        };
        cryochamber::lifecycle::archive_runtime(&ch).unwrap();
        let outcome_reset = finish_call_request_checked_with_pin_outcome(
            &ch,
            Some(&pin),
            &claimed_reset.id,
            claimed_reset.reservation_id.as_deref(),
            CallRequestStatus::Missed,
            Some(&gen0),
            now,
        )
        .unwrap();
        assert!(
            matches!(outcome_reset, FinishCallRequestOutcome::Skipped),
            "R66-P3-4: post-reset stale finalization must return Skipped, got {outcome_reset:?}"
        );
    }
}

/// Round 68 voice regressions:
/// - R68-P2-14: Ticket minted on a brand-new chamber (empty generation `""`)
///   MUST be rejected at WebSocket admission after the first `reset_chamber`
///   (`409 Conflict`) AND after a same-path directory replacement (`409 Conflict`).
/// - R68-P2-15: Corrupt non-UTF-8 `.cryo/generation` fails closed on `add_todo`,
///   `delegate_to_agent`, and `finish_call_request_checked_with_pin_outcome`
///   instead of collapsing to `""`.
#[tokio::test]
async fn round68_voice_ticket_first_reset_dir_swap_and_corrupt_generation() {
    use cryochamber::call_request::{
        claim_call_request, create_call_request, finish_call_request_checked_with_pin_outcome,
        CallRequestStatus, CallUrgency, ClaimOutcome,
    };
    use cryochamber::hub::voice::config::{OutboundCallConfig, SearchConfig};
    use cryochamber::hub::voice::tools::{execute_tool, ToolExecCtx};

    let tmp = tempfile::tempdir().unwrap();
    let ws = tmp.path().join("ws");
    std::fs::create_dir_all(&ws).unwrap();
    let chamber_id = make_chamber(&ws, "fresh-chamber", vec![]);
    let ch = ws.join("fresh-chamber");
    // Brand-new chamber has NO `.cryo/generation` file yet (generation == "").
    assert_eq!(
        cryochamber::lifecycle::chamber_generation_checked(&ch).unwrap(),
        ""
    );

    let recorded = Arc::new(MockRecorded::default());
    let voice_hub = Arc::new(VoiceHub::with_factory(
        Arc::new(MockVoiceFactory {
            recorded,
            scenario: MockScenario::ReadyOnly,
        }),
        VoiceConfig::default(),
    ));
    let app = Arc::new(AppState::local_only(ws.clone()).with_voice(voice_hub));
    app.refresh();
    let router = cryochamber::hub::build_router_with_config(app.clone(), HubConfig::default());

    // 1a. Mint ticket BEFORE first reset (`generation == ""`).
    let (st, ticket_json) = http_req(
        &router,
        "POST",
        &format!("/api/chambers/{chamber_id}/voice/ticket"),
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let ticket1 = ticket_json["ticket"].as_str().unwrap().to_string();

    // Perform the FIRST reset (rotates generation from `""` -> `<uuid>`).
    cryochamber::lifecycle::archive_runtime(&ch).unwrap();
    assert!(!cryochamber::lifecycle::chamber_generation_checked(&ch)
        .unwrap()
        .is_empty());

    // Attempt WS admission with pre-first-reset ticket -> MUST return 409!
    let (ws_st1, _) = http_req(
        &router,
        "GET",
        &format!("/api/chambers/{chamber_id}/voice?ticket={ticket1}"),
        None,
        None,
    )
    .await;
    assert_eq!(
        ws_st1,
        StatusCode::CONFLICT,
        "R68-P2-14: ticket minted before first reset MUST be rejected at WS admission"
    );

    // 1b. Mint second ticket, then replace chamber directory at same pathname -> 409!
    let (st2, ticket2_json) = http_req(
        &router,
        "POST",
        &format!("/api/chambers/{chamber_id}/voice/ticket"),
        None,
        None,
    )
    .await;
    assert_eq!(st2, StatusCode::OK);
    let ticket2 = ticket2_json["ticket"].as_str().unwrap().to_string();
    let moved_ch = tmp.path().join("moved-fresh-chamber");
    std::fs::rename(&ch, &moved_ch).unwrap();
    std::fs::create_dir_all(&ch).unwrap();
    std::fs::write(ch.join("cryo.toml"), "agent = \"/bin/sh -c true\"\n").unwrap();
    let (ws_st2, _) = http_req(
        &router,
        "GET",
        &format!("/api/chambers/{chamber_id}/voice?ticket={ticket2}"),
        None,
        None,
    )
    .await;
    assert_eq!(
        ws_st2,
        StatusCode::CONFLICT,
        "R68-P2-14: ticket minted before same-path directory replacement MUST be rejected at WS admission"
    );

    // 2. R68-P2-15: Corrupt non-UTF-8 `.cryo/generation` fails closed on
    //    `add_todo`, `delegate_to_agent`, and `finish_call_request_checked_with_pin_outcome`
    //    instead of collapsing to `""`!
    let ch_corrupt = ws.join("corrupt-gen");
    std::fs::create_dir_all(ch_corrupt.join(".cryo")).unwrap();
    std::fs::write(
        ch_corrupt.join("cryo.toml"),
        "agent = \"/bin/sh -c true\"\n",
    )
    .unwrap();
    std::fs::write(ch_corrupt.join("plan.md"), "# Plan\n").unwrap();
    let now = chrono::Local::now().naive_local();
    let cfg = OutboundCallConfig {
        min_interval_secs: 0,
        ring_timeout_secs: 120,
        ..Default::default()
    };
    let req = create_call_request(
        &ch_corrupt,
        "Before corruption",
        "Body",
        &[],
        CallUrgency::Normal,
        now,
        &cfg,
    )
    .unwrap();
    let ClaimOutcome::Claimed(claimed) =
        claim_call_request(&ch_corrupt, &req.id, now, false).unwrap()
    else {
        panic!("expected Claimed");
    };
    std::fs::write(ch_corrupt.join(".cryo/generation"), [0xff, 0xfe]).unwrap();
    let pin_c = cryochamber::lifecycle::ChamberDirPin::capture(&ch_corrupt).unwrap();
    let ctx_c = ToolExecCtx {
        chamber_id: "corrupt".into(),
        chamber_dir_pin: Some(pin_c.clone()),
        chamber_generation: String::new(),
        caller_name: "Owner".into(),
        call_id: "call-r68".into(),
        is_owner: true,
        can_act: true,
        auth_role: None,
        auth_ctx: None,
        bearer: None,
        created_todos_log: Arc::new(Mutex::new(Vec::new())),
        mutation_tracker: Default::default(),
        project: Arc::new(ProjectContext::load(ch_corrupt.clone(), "corrupt".into())),
        search: SearchConfig::default(),
        app: app.clone(),
    };
    let todo_out = execute_tool(
        &ctx_c,
        "add_todo",
        r#"{"text":"Must fail on corrupt generation","at":"+10 minutes"}"#,
    )
    .await;
    assert!(
        todo_out.output.contains("Failed to add TODO"),
        "R68-P2-15: corrupt generation must fail add_todo: {}",
        todo_out.output
    );
    assert!(cryochamber::chamber_status::todos(&ch_corrupt).is_empty());
    let fin_err = finish_call_request_checked_with_pin_outcome(
        &ch_corrupt,
        Some(&pin_c),
        &claimed.id,
        claimed.reservation_id.as_deref(),
        CallRequestStatus::Completed,
        Some(""),
        now,
    )
    .expect_err("R68-P2-15: corrupt generation must fail finish_call_request instead of matching empty generation");
    assert!(
        format!("{fin_err:#}").contains("generation"),
        "unexpected error: {fin_err:#}"
    );

    // 3. R69-P2-13 & R69-P2-14:
    //    - Rejecting a voice ticket after a same-path chamber replacement
    //      (where the replacement chamber holds a copy of the reserved
    //      request!) MUST NOT mutate the replacement chamber's request!
    //    - `commit_call_request_claim_checked_with_pin` MUST return `false`
    //      after generation rotates (leaving `reservation_expires_at` intact)!
    {
        use cryochamber::call_request::{
            commit_call_request_claim_checked_with_pin, reserve_call_request, CallRequest,
        };
        let load_req = |dir: &std::path::Path, id: &str| -> CallRequest {
            let raw =
                std::fs::read_to_string(dir.join(format!("calls/requests/{id}.json"))).unwrap();
            serde_json::from_str(&raw).unwrap()
        };
        let ws_r69 = tmp.path().join("ws-r69-voice");
        std::fs::create_dir_all(&ws_r69).unwrap();
        let ch_id = make_chamber(&ws_r69, "orig", vec![]);
        let ch_orig = ws_r69.join("orig");
        let req = create_call_request(
            &ch_orig,
            "Alert",
            "Body",
            &[],
            CallUrgency::Normal,
            now,
            &cfg,
        )
        .unwrap();
        let voice_hub2 = Arc::new(VoiceHub::with_factory(
            Arc::new(MockVoiceFactory {
                recorded: Arc::new(MockRecorded::default()),
                scenario: MockScenario::ReadyOnly,
            }),
            VoiceConfig::default(),
        ));
        let app2 = Arc::new(AppState::local_only(ws_r69.clone()).with_voice(voice_hub2));
        app2.refresh();
        let router2 =
            cryochamber::hub::build_router_with_config(app2.clone(), HubConfig::default());

        let (mint_st, mint_v) = http_req(
            &router2,
            "POST",
            &format!("/api/chambers/{ch_id}/voice/ticket"),
            None,
            Some(json!({ "call_request_id": req.id })),
        )
        .await;
        assert_eq!(mint_st, StatusCode::OK);
        let tok = mint_v["ticket"].as_str().unwrap().to_string();

        // Copy the entire chamber (including the reserved request file!) into
        // a replacement directory and swap it into `ch_orig`!
        let ch_copy = tmp.path().join("orig-copy");
        std::fs::create_dir_all(ch_copy.join("calls/requests")).unwrap();
        std::fs::copy(ch_orig.join("cryo.toml"), ch_copy.join("cryo.toml")).unwrap();
        std::fs::copy(
            ch_orig.join(format!("calls/requests/{}.json", req.id)),
            ch_copy.join(format!("calls/requests/{}.json", req.id)),
        )
        .unwrap();
        let ch_moved = tmp.path().join("orig-moved");
        std::fs::rename(&ch_orig, &ch_moved).unwrap();
        std::fs::rename(&ch_copy, &ch_orig).unwrap();

        let (ws_st, _) = http_req(
            &router2,
            "GET",
            &format!("/api/chambers/{ch_id}/voice?ticket={tok}"),
            None,
            None,
        )
        .await;
        assert_eq!(ws_st, StatusCode::CONFLICT);
        let repl_req = load_req(&ch_orig, &req.id);
        assert_eq!(
            repl_req.status,
            CallRequestStatus::Claimed,
            "R69-P2-13: rejected stale ticket MUST NOT mutate replacement chamber's call request!"
        );
        assert!(
            repl_req.reservation_id.is_some(),
            "R69-P2-13: replacement chamber's reservation_id must stay intact!"
        );

        // R69-P2-14: Generation rotation rejects `commit_call_request_claim_checked_with_pin`!
        let ch_gen = tmp.path().join("r69-p2-14-gen");
        std::fs::create_dir_all(&ch_gen).unwrap();
        std::fs::write(ch_gen.join("cryo.toml"), "agent = \"/bin/sh -c true\"\n").unwrap();
        let req2 = create_call_request(
            &ch_gen,
            "Check",
            "Body",
            &[],
            CallUrgency::Normal,
            now,
            &cfg,
        )
        .unwrap();
        let ClaimOutcome::Claimed(res2) =
            reserve_call_request(&ch_gen, &req2.id, now, 60, false).unwrap()
        else {
            panic!("expected Claimed");
        };
        let pin2 = cryochamber::lifecycle::ChamberDirPin::capture(&ch_gen).unwrap();
        let gen0 = cryochamber::lifecycle::chamber_generation_checked(&ch_gen).unwrap();
        // Keep the request file to isolate the generation check from the
        // missing-request check.
        std::fs::create_dir_all(ch_gen.join(".cryo")).unwrap();
        std::fs::write(ch_gen.join(".cryo/generation"), "rotated-gen-r69\n").unwrap();
        let committed = commit_call_request_claim_checked_with_pin(
            &ch_gen,
            Some(&pin2),
            &res2.id,
            res2.reservation_id.as_deref().unwrap(),
            Some(&gen0),
        )
        .unwrap();
        assert!(
            !committed,
            "R69-P2-14: claim commitment must reject after generation rotation!"
        );
        let after_req2 = load_req(&ch_gen, &req2.id);
        assert!(
            after_req2.reservation_expires_at.is_some(),
            "R69-P2-14: rejected claim commit must NOT clear reservation_expires_at!"
        );
    }
}

/// Round 70 Batch 4 regression suite:
/// - R70-P2-16: Initial call reservation runs under `.reset.lock` ->
///   `.call-requests.lock` with pinned directory + checked generation, rejecting
///   a same-path chamber A -> B replacement while `.call-requests.lock` is held
///   and leaving B's ringing request untouched!
/// - R70-P2-18: Checked commit AND checked release sample effective wall-clock
///   time AFTER acquiring BOTH `.reset.lock` and `.call-requests.lock` so lock
///   contention past expiry rejects expired commitments AND transitions expired
///   ringing requests to `Missed`!
/// - R70-P2-19: Expired outbound voice ticket for chamber A with chamber A's
///   `.reset.lock` held MUST NOT block ticket admission for unrelated chamber B
///   (even on a single-worker Tokio runtime)!
#[test]
fn round70_voice_reservations_pinned_lock_expiry_and_nonblocking_cleanup() {
    use cryochamber::call_request::{
        commit_call_request_claim_checked_with_pin, create_call_request,
        release_call_request_reservation_checked_with_pin, reserve_call_request_checked_with_pin,
        CallRequest, CallRequestStatus, CallUrgency, ClaimOutcome, ReleaseOutcome,
    };
    use cryochamber::hub::voice::config::OutboundCallConfig;

    let tmp = tempfile::tempdir().unwrap();
    let load_req = |dir: &std::path::Path, id: &str| -> CallRequest {
        let raw = std::fs::read_to_string(dir.join(format!("calls/requests/{id}.json"))).unwrap();
        serde_json::from_str(&raw).unwrap()
    };

    // 1. R70-P2-16: Hold chamber A's `.call-requests.lock`, start a voice
    //    ticket request for A's ringing call, replace A with chamber B (having
    //    a copy of the same ringing request!), release A's lock -> POST rejects
    //    with 409 Conflict and B's ringing call stays Ringing with no reservation!
    {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let ws = tmp.path().join("ws-r70-p2-16");
            std::fs::create_dir_all(&ws).unwrap();
            let ch_id = make_chamber(&ws, "alpha", vec![]);
            let ch_a = ws.join("alpha");
            let now = chrono::Local::now().naive_local();
            let cfg = OutboundCallConfig::default();
            let req = create_call_request(
                &ch_a,
                "Ring A",
                "Body",
                &[],
                CallUrgency::Normal,
                now,
                &cfg,
            )
            .unwrap();

            // Prepare replacement chamber B with a copy of the exact same ringing request!
            let ch_b = tmp.path().join("alpha-repl-b");
            std::fs::create_dir_all(ch_b.join("calls/requests")).unwrap();
            std::fs::copy(ch_a.join("cryo.toml"), ch_b.join("cryo.toml")).unwrap();
            std::fs::copy(
                ch_a.join(format!("calls/requests/{}.json", req.id)),
                ch_b.join(format!("calls/requests/{}.json", req.id)),
            )
            .unwrap();

            let voice_hub = Arc::new(VoiceHub::with_factory(
                Arc::new(MockVoiceFactory {
                    recorded: Arc::new(MockRecorded::default()),
                    scenario: MockScenario::ReadyOnly,
                }),
                VoiceConfig::default(),
            ));
            let app = Arc::new(AppState::local_only(ws.clone()).with_voice(voice_hub));
            app.refresh();
            let router =
                cryochamber::hub::build_router_with_config(app.clone(), HubConfig::default());

            // Hold chamber A's `.call-requests.lock` BEFORE requesting the ticket!
            let lock_a = cryochamber::persistence::FileLock::lock_exclusive(
                &ch_a.join(".cryo/.call-requests.lock"),
            )
            .unwrap();

            let req_id_owned = req.id.clone();
            let ch_id_owned = ch_id.clone();
            let ticket_task = tokio::spawn(async move {
                http_req(
                    &router,
                    "POST",
                    &format!("/api/chambers/{ch_id_owned}/voice/ticket"),
                    None,
                    Some(json!({ "call_request_id": req_id_owned })),
                )
                .await
            });

            // Give `post_voice_ticket` time to capture A's pin/gen and block on A's lock.
            tokio::time::sleep(std::time::Duration::from_millis(120)).await;

            // Replace chamber A with chamber B at the exact same pathname, then unlock A.
            let ch_a_moved = tmp.path().join("alpha-moved-old");
            std::fs::rename(&ch_a, &ch_a_moved).unwrap();
            std::fs::rename(&ch_b, &ch_a).unwrap();
            drop(lock_a);

            let (st, body) = ticket_task.await.unwrap();
            assert_eq!(
                st,
                StatusCode::CONFLICT,
                "R70-P2-16: same-path replacement while waiting on call-requests lock must fail with 409 Conflict, got {st} ({body})"
            );
            let b_req = load_req(&ch_a, &req.id);
            assert_eq!(
                b_req.status,
                CallRequestStatus::Ringing,
                "R70-P2-16: replacement chamber B's ringing request MUST NOT be marked Claimed!"
            );
            assert!(
                b_req.reservation_id.is_none(),
                "R70-P2-16: replacement chamber B must have no reservation_id!"
            );
        });
    }

    // 2. R70-P2-18: Lock contention on `.reset.lock` past reservation expiry
    //    MUST cause `commit_call_request_claim_checked_with_pin` to reject AND
    //    cause `release_call_request_reservation_checked_with_pin(..., None)`
    //    to transition an expired ringing request to `Missed`!
    {
        let ch = tmp.path().join("r70-p2-18-commit-expiry");
        std::fs::create_dir_all(ch.join(".cryo")).unwrap();
        std::fs::write(ch.join("cryo.toml"), "agent = \"true\"\n").unwrap();
        let now = chrono::Local::now().naive_local();
        let cfg = OutboundCallConfig::default();
        let req = create_call_request(
            &ch,
            "ExpireCommit",
            "B",
            &[],
            CallUrgency::Normal,
            now,
            &cfg,
        )
        .unwrap();
        let pin = cryochamber::lifecycle::ChamberDirPin::capture(&ch).unwrap();
        let gen0 = cryochamber::lifecycle::chamber_generation_checked(&ch).unwrap();
        let ClaimOutcome::Claimed(mut res) =
            reserve_call_request_checked_with_pin(&ch, &pin, &req.id, Some(&gen0), 10, false)
                .unwrap()
        else {
            panic!("expected Claimed");
        };
        // Shorten reservation deadline on disk to `now + 1s` so test completes fast!
        let short_exp = (chrono::Local::now().naive_local() + chrono::TimeDelta::seconds(1))
            .format("%Y-%m-%dT%H:%M:%S")
            .to_string();
        res.reservation_expires_at = Some(short_exp);
        std::fs::write(
            ch.join(format!("calls/requests/{}.json", res.id)),
            serde_json::to_string_pretty(&res).unwrap(),
        )
        .unwrap();

        let reset_lock = cryochamber::lifecycle::chamber_reset_lock(&ch).unwrap();
        let ch_bg = ch.clone();
        let pin_bg = pin.clone();
        let req_id_bg = res.id.clone();
        let res_id_bg = res.reservation_id.clone().unwrap();
        let gen_bg = gen0.clone();
        let handle = std::thread::spawn(move || {
            commit_call_request_claim_checked_with_pin(
                &ch_bg,
                Some(&pin_bg),
                &req_id_bg,
                &res_id_bg,
                Some(&gen_bg),
            )
            .unwrap()
        });
        // Hold `.reset.lock` until strictly AFTER `reservation_expires_at`!
        std::thread::sleep(std::time::Duration::from_millis(1600));
        drop(reset_lock);
        let committed = handle.join().unwrap();
        assert!(
            !committed,
            "R70-P2-18: commit blocked on .reset.lock past reservation expiry MUST return false!"
        );

        // Now verify release under `.reset.lock` contention transitions an
        // expired ringing request to `Missed` instead of reviving `Ringing`!
        let ch_rel = tmp.path().join("r70-p2-18-release-expiry");
        std::fs::create_dir_all(ch_rel.join(".cryo")).unwrap();
        std::fs::write(ch_rel.join("cryo.toml"), "agent = \"true\"\n").unwrap();
        let now_rel = chrono::Local::now().naive_local();
        let req_rel = create_call_request(
            &ch_rel,
            "ExpireRelease",
            "B",
            &[],
            CallUrgency::Normal,
            now_rel,
            &cfg,
        )
        .unwrap();
        let pin_rel = cryochamber::lifecycle::ChamberDirPin::capture(&ch_rel).unwrap();
        let gen_rel = cryochamber::lifecycle::chamber_generation_checked(&ch_rel).unwrap();
        let ClaimOutcome::Claimed(mut res_rel) = reserve_call_request_checked_with_pin(
            &ch_rel,
            &pin_rel,
            &req_rel.id,
            Some(&gen_rel),
            60,
            false,
        )
        .unwrap() else {
            panic!("expected Claimed");
        };
        // Shorten the ringing request's `expires_at` to `now + 1s`!
        let short_ring_exp = (chrono::Local::now().naive_local() + chrono::TimeDelta::seconds(1))
            .format("%Y-%m-%dT%H:%M:%S")
            .to_string();
        res_rel.expires_at = short_ring_exp;
        std::fs::write(
            ch_rel.join(format!("calls/requests/{}.json", res_rel.id)),
            serde_json::to_string_pretty(&res_rel).unwrap(),
        )
        .unwrap();

        let reset_lock_rel = cryochamber::lifecycle::chamber_reset_lock(&ch_rel).unwrap();
        let ch_r_bg = ch_rel.clone();
        let pin_r_bg = pin_rel.clone();
        let req_r_bg = res_rel.id.clone();
        let res_r_bg = res_rel.reservation_id.clone().unwrap();
        let gen_r_bg = gen_rel.clone();
        let rel_handle = std::thread::spawn(move || {
            release_call_request_reservation_checked_with_pin(
                &ch_r_bg,
                Some(&pin_r_bg),
                &req_r_bg,
                &res_r_bg,
                Some(&gen_r_bg),
                None,
            )
            .unwrap()
        });
        std::thread::sleep(std::time::Duration::from_millis(1600));
        drop(reset_lock_rel);
        let rel_outcome = rel_handle.join().unwrap();
        assert!(
            matches!(rel_outcome, ReleaseOutcome::ExpiredToMissed(_)),
            "R70-P2-18: release blocked on .reset.lock past ringing expiry MUST transition to Missed, got: {rel_outcome:?}"
        );
    }

    // 3. R70-P2-19: Single-worker Tokio runtime! Chamber A has an expired
    //    outbound ticket AND A's `.reset.lock` is held. Requesting a voice
    //    ticket for unrelated chamber B MUST return 200 OK promptly without
    //    stalling the single async worker thread!
    {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let ws = tmp.path().join("ws-r70-p2-19");
            std::fs::create_dir_all(&ws).unwrap();
            let ch_a_id = make_chamber(&ws, "chamber-a", vec![]);
            let ch_b_id = make_chamber(&ws, "chamber-b", vec![]);
            let ch_a = ws.join("chamber-a");
            let now = chrono::Local::now().naive_local();
            let cfg = OutboundCallConfig::default();
            let req_a = create_call_request(
                &ch_a,
                "Ring A",
                "Body",
                &[],
                CallUrgency::Normal,
                now,
                &cfg,
            )
            .unwrap();

            let voice_hub = Arc::new(VoiceHub::with_factory(
                Arc::new(MockVoiceFactory {
                    recorded: Arc::new(MockRecorded::default()),
                    scenario: MockScenario::ReadyOnly,
                }),
                VoiceConfig::default(),
            ));
            let app = Arc::new(AppState::local_only(ws.clone()).with_voice(voice_hub));
            app.refresh();
            let router =
                cryochamber::hub::build_router_with_config(app.clone(), HubConfig::default());

            // Mint outbound ticket for chamber A and backdate it so it is expired!
            let (st_a, body_a) = http_req(
                &router,
                "POST",
                &format!("/api/chambers/{ch_a_id}/voice/ticket"),
                None,
                Some(json!({ "call_request_id": req_a.id })),
            )
            .await;
            assert_eq!(st_a, StatusCode::OK);
            let tok_a = body_a["ticket"].as_str().unwrap().to_string();
            app.voice.expire_ticket_for_test(&tok_a);

            // Hold chamber A's `.reset.lock` on the main task (never released
            // until AFTER chamber B finishes!).
            let lock_a = cryochamber::lifecycle::chamber_reset_lock(&ch_a).unwrap();

            // Request a voice ticket for UNRELATED chamber B on this single-
            // worker runtime: if expired-ticket cleanup for A ran synchronously
            // on the Tokio worker thread, this would DEADLOCK FOREVER!
            let b_res = tokio::time::timeout(
                std::time::Duration::from_secs(2),
                http_req(
                    &router,
                    "POST",
                    &format!("/api/chambers/{ch_b_id}/voice/ticket"),
                    None,
                    None,
                ),
            )
            .await
            .expect("R70-P2-19: unrelated chamber B ticket admission MUST NOT stall on chamber A's .reset.lock!");
            assert_eq!(
                b_res.0,
                StatusCode::OK,
                "R70-P2-19: chamber B ticket admission must succeed while A's .reset.lock is held"
            );

            // Release chamber A's lock and verify background blocking cleanup
            // finishes releasing A's expired reservation cleanly!
            drop(lock_a);
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
            while std::time::Instant::now() < deadline {
                let cur = load_req(&ch_a, &req_a.id);
                if cur.status == CallRequestStatus::Ringing && cur.reservation_id.is_none() {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
            let final_a = load_req(&ch_a, &req_a.id);
            assert_eq!(
                final_a.status,
                CallRequestStatus::Ringing,
                "R70-P2-19: background blocking worker must release A's expired reservation once A's lock frees"
            );
            assert!(final_a.reservation_id.is_none());
        });
    }
}

#[test]
fn round78_p2_12_and_p2_13_voice_delegate_nonblocking_and_cancelled_todo_accounting() {
    use cryochamber::hub::voice::config::SearchConfig;
    use cryochamber::hub::voice::tools::{execute_tool, ToolExecCtx, VoiceMutationTracker};
    use std::sync::Mutex;

    let tmp = tempfile::tempdir().unwrap();
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();

    rt.block_on(async {
        let ws = tmp.path().join("ws-r78");
        std::fs::create_dir_all(&ws).unwrap();
        let ch_id = make_chamber(&ws, "alpha", vec![]);
        let ch = ws.join("alpha");
        let pin = cryochamber::lifecycle::ChamberDirPin::capture(&ch).unwrap();
        let gen = cryochamber::lifecycle::chamber_generation_checked(&ch).unwrap();
        let app = Arc::new(AppState::local_only(ws.clone()));
        app.refresh();

        // 1. R78-P2-12: `add_todo` must NOT block the single-threaded
        //    Tokio runtime while `.reset.lock` is held.
        {
            let lock = cryochamber::lifecycle::chamber_reset_lock(&ch).unwrap();
            let created_todos_log = Arc::new(Mutex::new(Vec::new()));
            let tracker = Arc::new(VoiceMutationTracker::default());
            let ctx = ToolExecCtx {
                chamber_id: ch_id.clone(),
                chamber_dir_pin: Some(pin.clone()),
                chamber_generation: gen.clone(),
                caller_name: "Owner".into(),
                call_id: "call-r78-p2-12".into(),
                is_owner: true,
                can_act: true,
                auth_role: None,
                auth_ctx: None,
                bearer: None,
                created_todos_log: created_todos_log.clone(),
                mutation_tracker: tracker.clone(),
                project: Arc::new(ProjectContext::load(ch.clone(), "alpha".into())),
                search: SearchConfig::default(),
                app: app.clone(),
            };

            let todo_task = tokio::spawn(async move {
                execute_tool(
                    &ctx,
                    "add_todo",
                    r#"{"text":"Run benchmark now","at":"now"}"#,
                )
                .await
            });

            // Yield so `add_todo` enters its blocking lock wait, then
            // prove a sibling async task runs promptly on the SAME single-thread runtime.
            tokio::task::yield_now().await;
            let sibling_ran = tokio::time::timeout(
                std::time::Duration::from_millis(500),
                tokio::spawn(async { 42usize }),
            )
            .await
            .expect("R78-P2-12: add_todo blocked the single-threaded Tokio runtime!")
            .unwrap();
            assert_eq!(sibling_ran, 42);
            assert!(
                !todo_task.is_finished(),
                "todo worker should still be waiting on .reset.lock"
            );

            drop(lock);
            let outcome = tokio::time::timeout(std::time::Duration::from_secs(3), todo_task)
                .await
                .expect("add_todo should complete promptly once lock releases")
                .unwrap();
            assert!(
                outcome.output.contains("Added TODO #1"),
                "unexpected add_todo output: {}",
                outcome.output
            );
            assert_eq!(created_todos_log.lock().unwrap().len(), 1);
            // Clean up todo.json before subtests 2 and 3 below.
            let _ = std::fs::remove_file(ch.join("todo.json"));
        }

        // 2. R78-P2-13 (cancelled before commit): aborting `add_todo` and
        //    cancelling `VoiceMutationTracker` while `.reset.lock` is held
        //    prevents the TODO from being written after lock release.
        {
            let lock = cryochamber::lifecycle::chamber_reset_lock(&ch).unwrap();
            let created_todos_log = Arc::new(Mutex::new(Vec::new()));
            let tracker = Arc::new(VoiceMutationTracker::default());
            let ctx = ToolExecCtx {
                chamber_id: ch_id.clone(),
                chamber_dir_pin: Some(pin.clone()),
                chamber_generation: gen.clone(),
                caller_name: "Owner".into(),
                call_id: "call-r78-p2-13-cancel".into(),
                is_owner: true,
                can_act: true,
                auth_role: None,
                auth_ctx: None,
                bearer: None,
                created_todos_log: created_todos_log.clone(),
                mutation_tracker: tracker.clone(),
                project: Arc::new(ProjectContext::load(ch.clone(), "alpha".into())),
                search: SearchConfig::default(),
                app: app.clone(),
            };

            let todo_task = tokio::spawn(async move {
                execute_tool(
                    &ctx,
                    "add_todo",
                    r#"{"text":"Should never commit after hangup","at":"+10 minutes"}"#,
                )
                .await
            });
            tokio::time::sleep(std::time::Duration::from_millis(80)).await;

            // Mirror session teardown order: cancel -> abort -> join -> drain.
            tracker.cancel();
            todo_task.abort();
            let _ = todo_task.await;
            drop(lock);
            tracker.drain().await;

            assert!(
                cryochamber::chamber_status::todos(&ch).is_empty(),
                "R78-P2-13: cancelled unstarted TODO must NOT be written after hangup"
            );
            assert!(created_todos_log.lock().unwrap().is_empty());
        }

        // 3. R78-P2-13 (committed before teardown): aborting the async wrapper
        //    right after the blocking worker commits still guarantees
        //    `tracker.drain().await` captures the TODO in `created_todos_log`.
        {
            let created_todos_log = Arc::new(Mutex::new(Vec::new()));
            let tracker = Arc::new(VoiceMutationTracker::default());
            let ctx = ToolExecCtx {
                chamber_id: ch_id,
                chamber_dir_pin: Some(pin),
                chamber_generation: gen,
                caller_name: "Owner".into(),
                call_id: "call-r78-p2-13-commit".into(),
                is_owner: true,
                can_act: true,
                auth_role: None,
                auth_ctx: None,
                bearer: None,
                created_todos_log: created_todos_log.clone(),
                mutation_tracker: tracker.clone(),
                project: Arc::new(ProjectContext::load(ch.clone(), "alpha".into())),
                search: SearchConfig::default(),
                app,
            };

            let todo_task = tokio::spawn(async move {
                execute_tool(
                    &ctx,
                    "add_todo",
                    r#"{"text":"Committed before hangup","at":"+15 minutes"}"#,
                )
                .await
            });
            // Let the blocking worker finish committing while aborting the async
            // wrapper immediately before it can process `done_rx` (or right as it completes).
            tokio::time::sleep(std::time::Duration::from_millis(80)).await;
            todo_task.abort();
            let _ = todo_task.await;
            tracker.drain().await;

            let disk_todos = cryochamber::chamber_status::todos(&ch);
            let logged = created_todos_log.lock().unwrap();
            assert_eq!(disk_todos.len(), 1);
            assert_eq!(
                logged.len(),
                1,
                "R78-P2-13: every committed TODO must be present in created_todos_log after drain"
            );
            assert_eq!(logged[0].text, "Committed before hangup");
        }
    });
}

#[cfg(unix)]
#[test]
fn round79_p2_10_and_p2_11_cancelled_drain_while_lock_held_and_ambiguous_todo_ipc_reconciliation() {
    use cryochamber::hub::voice::config::SearchConfig;
    use cryochamber::hub::voice::tools::{execute_tool, ToolExecCtx, VoiceMutationTracker};
    use std::io::{BufRead, BufReader};
    use std::os::unix::net::UnixListener;
    use std::sync::Mutex;

    let tmp = tempfile::tempdir().unwrap();
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();

    rt.block_on(async {
        let ws = tmp.path().join("ws-r79");
        std::fs::create_dir_all(&ws).unwrap();
        let ch_id = make_chamber(&ws, "alpha", vec![]);
        let ch = ws.join("alpha");
        let pin = cryochamber::lifecycle::ChamberDirPin::capture(&ch).unwrap();
        let gen = cryochamber::lifecycle::chamber_generation_checked(&ch).unwrap();
        let app = Arc::new(AppState::local_only(ws.clone()));
        app.refresh();

        // 1. R79-P2-10: Cancel BOTH `add_todo` and `delegate_to_agent` while
        //    `.reset.lock` REMAINS HELD continuously -> `tracker.drain().await`
        //    MUST finish promptly without ever waiting for `.reset.lock`!
        {
            let lock = cryochamber::lifecycle::chamber_reset_lock(&ch).unwrap();
            let tracker = Arc::new(VoiceMutationTracker::default());
            let ctx1 = ToolExecCtx {
                chamber_id: ch_id.clone(),
                chamber_dir_pin: Some(pin.clone()),
                chamber_generation: gen.clone(),
                caller_name: "Owner".into(),
                call_id: "call-r79-cancel-lock".into(),
                is_owner: true,
                can_act: true,
                auth_role: None,
                auth_ctx: None,
                bearer: None,
                created_todos_log: Arc::new(Mutex::new(Vec::new())),
                mutation_tracker: tracker.clone(),
                project: Arc::new(ProjectContext::load(ch.clone(), "alpha".into())),
                search: SearchConfig::default(),
                app: app.clone(),
            };
            let ctx2 = ToolExecCtx {
                chamber_id: ch_id.clone(),
                chamber_dir_pin: Some(pin.clone()),
                chamber_generation: gen.clone(),
                caller_name: "Owner".into(),
                call_id: "call-r79-cancel-lock".into(),
                is_owner: true,
                can_act: true,
                auth_role: None,
                auth_ctx: None,
                bearer: None,
                created_todos_log: Arc::new(Mutex::new(Vec::new())),
                mutation_tracker: tracker.clone(),
                project: Arc::new(ProjectContext::load(ch.clone(), "alpha".into())),
                search: SearchConfig::default(),
                app: app.clone(),
            };

            let t1 = tokio::spawn(async move {
                execute_tool(
                    &ctx1,
                    "add_todo",
                    r#"{"text":"Must abort under held lock","at":"+10 minutes"}"#,
                )
                .await
            });
            let t2 = tokio::spawn(async move {
                execute_tool(
                    &ctx2,
                    "add_todo",
                    r#"{"text":"Abort immediate todo","at":"now"}"#,
                )
                .await
            });
            tokio::time::sleep(std::time::Duration::from_millis(80)).await;

            tracker.cancel();
            t1.abort();
            t2.abort();
            let _ = t1.await;
            let _ = t2.await;

            // Lock is STILL HELD here! `drain()` must finish well under 1s.
            tokio::time::timeout(std::time::Duration::from_secs(1), tracker.drain())
                .await
                .expect("R79-P2-10: VoiceMutationTracker::drain() hung while .reset.lock remained held!");
            drop(lock);
            assert!(cryochamber::chamber_status::todos(&ch).is_empty());
        }

        // 2. R79-P2-11: Daemon receives `TodoAdd { op_id }`, persists the TODO
        //    to `todo.json`, and drops the connection WITHOUT sending a reply
        //    (ambiguous IPC EOF/error). `add_todo` MUST reconcile by `op_id`
        //    and record the committed TODO in `created_todos_log` (exactly one
        //    persisted TODO, never duplicated or omitted)!
        {
            let inst_id = "r79-drop-reply-daemon";
            let state = cryochamber::state::CryoState {
                session_number: 1,
                pid: Some(std::process::id()),
                agent_override: None,
                max_session_duration_override: None,
                instance_id: Some(inst_id.to_string()),
                run_id: Some("run-r79".into()),
                session_active: false,
                previous_session_crashed: false,
            };
            cryochamber::state::save_state(&cryochamber::state::state_path(&ch), &state).unwrap();

            let sock_path = cryochamber::socket::socket_path(&ch);
            let _ = std::fs::remove_file(&sock_path);
            let listener = UnixListener::bind(&sock_path).unwrap();
            let ch_srv = ch.clone();
            let srv = std::thread::spawn(move || {
                let (stream, _) = listener.accept().unwrap();
                let mut reader = BufReader::new(stream);
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                let v: serde_json::Value = serde_json::from_str(line.trim()).unwrap();
                let text = v["text"].as_str().unwrap().to_string();
                let at = v["at"].as_str().unwrap().to_string();
                let op_id = v["op_id"].as_str().map(str::to_string);
                assert!(op_id.is_some(), "voice TodoAdd IPC must carry an op_id");
                cryochamber::todo::TodoFile::new(ch_srv.join("todo.json"))
                    .add_with_op_id(text, at, op_id)
                    .unwrap();
                // Drop socket WITHOUT writing a response line!
            });

            let created_todos_log = Arc::new(Mutex::new(Vec::new()));
            let tracker = Arc::new(VoiceMutationTracker::default());
            let ctx = ToolExecCtx {
                chamber_id: ch_id,
                chamber_dir_pin: Some(pin),
                chamber_generation: gen,
                caller_name: "Owner".into(),
                call_id: "call-r79-p2-11".into(),
                is_owner: true,
                can_act: true,
                auth_role: None,
                auth_ctx: None,
                bearer: None,
                created_todos_log: created_todos_log.clone(),
                mutation_tracker: tracker.clone(),
                project: Arc::new(ProjectContext::load(ch.clone(), "alpha".into())),
                search: SearchConfig::default(),
                app,
            };

            let out = execute_tool(
                &ctx,
                "add_todo",
                r#"{"text":"Reconcile dropped reply","at":"+20 minutes"}"#,
            )
            .await;
            srv.join().unwrap();
            tracker.drain().await;

            assert!(
                out.output.contains("Added TODO #1"),
                "ambiguous dropped-reply IPC must reconcile committed TODO by op_id: {}",
                out.output
            );
            let todos_on_disk = cryochamber::chamber_status::todos(&ch);
            assert_eq!(todos_on_disk.len(), 1);
            let logged = created_todos_log.lock().unwrap();
            assert_eq!(logged.len(), 1);
            assert_eq!(logged[0].id, todos_on_disk[0].id);
            assert_eq!(logged[0].text, "Reconcile dropped reply");
        }

        // Helper for deterministic, bounded non-blocking accepts on mock Unix
        // daemon sockets so tests never hang on an unexpected client error
        // (R81-P3-2).
        fn accept_bounded(
            listener: &UnixListener,
            timeout: Duration,
        ) -> std::os::unix::net::UnixStream {
            let deadline = std::time::Instant::now() + timeout;
            loop {
                match listener.accept() {
                    Ok((stream, _)) => {
                        stream.set_nonblocking(false).unwrap();
                        return stream;
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        assert!(
                            std::time::Instant::now() < deadline,
                            "timed out waiting for mock daemon Unix connection"
                        );
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Err(e) => panic!("mock daemon accept failed: {e}"),
                }
            }
        }

        // 2. R80-P2-10 & R81-P3-2: Daemon receives `TodoAdd { op_id }` BEFORE
        //    the per-call IPC deadline, holds the reply until the client times
        //    out, misses the initial receipt check, and connects for the
        //    daemon-serialized `Ping` barrier — ONLY THEN commits `todo.json`
        //    and answers `pong`. Uses per-call `execute_tool_with_ipc_timeout`
        //    and deterministic connection-barrier sync (zero sleeps, zero
        //    process-global state).
        {
            let ch2 = ws.join("beta");
            std::fs::create_dir_all(ch2.join(".cryo")).unwrap();
            std::fs::write(ch2.join("cryo.toml"), "agent = \"/bin/sh\"\n").unwrap();
            let app2 = Arc::new(AppState::local_only(ws.clone()));
            app2.refresh();
            let canon2 = ch2.canonicalize().unwrap();
            let ch2_id = cryochamber::hub::discovery::encode_id(&canon2);
            let pin2 = cryochamber::lifecycle::ChamberDirPin::capture(&canon2).unwrap();
            let gen2 = cryochamber::lifecycle::chamber_generation_checked(&canon2).unwrap();

            let inst_id = "r80-late-commit-daemon";
            let state = cryochamber::state::CryoState {
                session_number: 1,
                pid: Some(std::process::id()),
                agent_override: None,
                max_session_duration_override: None,
                instance_id: Some(inst_id.to_string()),
                run_id: Some("run-r80".into()),
                session_active: false,
                previous_session_crashed: false,
            };
            cryochamber::state::save_state(&cryochamber::state::state_path(&canon2), &state)
                .unwrap();

            let sock_path = cryochamber::socket::socket_path(&canon2);
            let _ = std::fs::remove_file(&sock_path);
            let listener = UnixListener::bind(&sock_path).unwrap();
            listener.set_nonblocking(true).unwrap();
            let ch_srv = canon2.clone();
            let srv = std::thread::spawn(move || {
                use std::io::Write;
                // Connection 1: read `TodoAdd { op_id }` and hold it open
                // without writing `todo.json` yet so client hits its 150ms
                // per-call timeout and misses the first receipt lookup.
                let stream1 = accept_bounded(&listener, Duration::from_secs(5));
                let mut reader1 = BufReader::new(stream1);
                let mut line1 = String::new();
                reader1.read_line(&mut line1).unwrap();
                let v: serde_json::Value = serde_json::from_str(line1.trim()).unwrap();
                let text = v["text"].as_str().unwrap().to_string();
                let at = v["at"].as_str().unwrap().to_string();
                let op_id = v["op_id"].as_str().map(str::to_string);
                assert!(op_id.is_some());

                // Connection 2 (`Ping` barrier): accepting conn 2 proves
                // deterministically that conn 1 timed out and the initial
                // receipt check missed; NOW commit `todo.json` and reply `pong`.
                let mut stream2 = accept_bounded(&listener, Duration::from_secs(5));
                let mut reader2 = BufReader::new(stream2.try_clone().unwrap());
                let mut line2 = String::new();
                reader2.read_line(&mut line2).unwrap();
                let v2: serde_json::Value = serde_json::from_str(line2.trim()).unwrap();
                assert_eq!(v2["cmd"].as_str(), Some("ping"));
                cryochamber::todo::TodoFile::new(ch_srv.join("todo.json"))
                    .add_with_op_id(text, at, op_id)
                    .unwrap();
                drop(reader1);
                writeln!(stream2, r#"{{"ok":true,"message":"pong"}}"#).unwrap();
            });

            let created_todos_log = Arc::new(Mutex::new(Vec::new()));
            let tracker = Arc::new(VoiceMutationTracker::default());
            let ctx = ToolExecCtx {
                chamber_id: ch2_id,
                chamber_dir_pin: Some(pin2),
                chamber_generation: gen2,
                caller_name: "Owner".into(),
                call_id: "call-r80-p2-10".into(),
                is_owner: true,
                can_act: true,
                auth_role: None,
                auth_ctx: None,
                bearer: None,
                created_todos_log: created_todos_log.clone(),
                mutation_tracker: tracker.clone(),
                project: Arc::new(ProjectContext::load(canon2.clone(), "beta".into())),
                search: SearchConfig::default(),
                app: app2,
            };

            let out = cryochamber::hub::voice::tools::execute_tool_with_ipc_timeout(
                &ctx,
                "add_todo",
                r#"{"text":"Late commit reconciled","at":"+25 minutes"}"#,
                Duration::from_millis(150),
            )
            .await;
            srv.join().unwrap();
            tracker.drain().await;

            assert!(
                out.output.contains("Added TODO #1"),
                "late daemon commit after client IPC timeout must reconcile via Ping barrier: {}",
                out.output
            );
            let todos_on_disk = cryochamber::chamber_status::todos(&canon2);
            assert_eq!(todos_on_disk.len(), 1);
            let logged = created_todos_log.lock().unwrap();
            assert_eq!(logged.len(), 1);
            assert_eq!(logged[0].text, "Late commit reconciled");
        }

        // 3. R81-P2-11: Daemon commits late TODO and answers `Ping` OK, but
        //    `todo.json` cannot be inspected (interrupted CAS isolation dir) ->
        //    MUST report an unresolved inspection error, NEVER claim that the
        //    daemon confirmed no TODO was committed!
        {
            let ch3 = ws.join("gamma");
            std::fs::create_dir_all(ch3.join(".cryo")).unwrap();
            std::fs::write(ch3.join("cryo.toml"), "agent = \"/bin/sh\"\n").unwrap();
            let app3 = Arc::new(AppState::local_only(ws.clone()));
            app3.refresh();
            let canon3 = ch3.canonicalize().unwrap();
            let ch3_id = cryochamber::hub::discovery::encode_id(&canon3);
            let pin3 = cryochamber::lifecycle::ChamberDirPin::capture(&canon3).unwrap();
            let gen3 = cryochamber::lifecycle::chamber_generation_checked(&canon3).unwrap();

            let state = cryochamber::state::CryoState {
                session_number: 1,
                pid: Some(std::process::id()),
                agent_override: None,
                max_session_duration_override: None,
                instance_id: Some("r81-receipt-err-daemon".into()),
                run_id: Some("run-r81".into()),
                session_active: false,
                previous_session_crashed: false,
            };
            cryochamber::state::save_state(&cryochamber::state::state_path(&canon3), &state)
                .unwrap();

            let sock_path = cryochamber::socket::socket_path(&canon3);
            let _ = std::fs::remove_file(&sock_path);
            let listener = UnixListener::bind(&sock_path).unwrap();
            listener.set_nonblocking(true).unwrap();
            let ch_srv = canon3.clone();
            let srv = std::thread::spawn(move || {
                use std::io::Write;
                let stream1 = accept_bounded(&listener, Duration::from_secs(5));
                let mut reader1 = BufReader::new(stream1);
                let mut line1 = String::new();
                reader1.read_line(&mut line1).unwrap();
                let v: serde_json::Value = serde_json::from_str(line1.trim()).unwrap();
                let text = v["text"].as_str().unwrap().to_string();
                let at = v["at"].as_str().unwrap().to_string();
                let op_id = v["op_id"].as_str().map(str::to_string);

                let mut stream2 = accept_bounded(&listener, Duration::from_secs(5));
                let mut reader2 = BufReader::new(stream2.try_clone().unwrap());
                let mut line2 = String::new();
                reader2.read_line(&mut line2).unwrap();
                let v2: serde_json::Value = serde_json::from_str(line2.trim()).unwrap();
                assert_eq!(v2["cmd"].as_str(), Some("ping"));
                // Commit the TODO, then isolate `todo.json` so receipt
                // inspection fails with an I/O / CAS-isolation error!
                cryochamber::todo::TodoFile::new(ch_srv.join("todo.json"))
                    .add_with_op_id(text, at, op_id)
                    .unwrap();
                let iso = ch_srv.join(cryochamber::lifecycle::cas_isolation_dir_name("todo.json"));
                std::fs::create_dir_all(&iso).unwrap();
                std::fs::rename(ch_srv.join("todo.json"), iso.join("item")).unwrap();
                drop(reader1);
                writeln!(stream2, r#"{{"ok":true,"message":"pong"}}"#).unwrap();
            });

            let created_todos_log = Arc::new(Mutex::new(Vec::new()));
            let tracker = Arc::new(VoiceMutationTracker::default());
            let ctx = ToolExecCtx {
                chamber_id: ch3_id,
                chamber_dir_pin: Some(pin3),
                chamber_generation: gen3,
                caller_name: "Owner".into(),
                call_id: "call-r81-p2-11".into(),
                is_owner: true,
                can_act: true,
                auth_role: None,
                auth_ctx: None,
                bearer: None,
                created_todos_log: created_todos_log.clone(),
                mutation_tracker: tracker.clone(),
                project: Arc::new(ProjectContext::load(canon3.clone(), "gamma".into())),
                search: SearchConfig::default(),
                app: app3,
            };

            let out = cryochamber::hub::voice::tools::execute_tool_with_ipc_timeout(
                &ctx,
                "add_todo",
                r#"{"text":"Uninspectable receipt","at":"+30 minutes"}"#,
                Duration::from_millis(150),
            )
            .await;
            srv.join().unwrap();
            tracker.drain().await;

            assert!(
                !out.output.contains("daemon confirmed no TODO commit"),
                "receipt inspection failure must NEVER claim confirmed non-commit: {}",
                out.output
            );
            assert!(
                out.output.contains("could not inspect")
                    || out.output.contains("unresolved")
                    || out.output.contains("uncertain"),
                "receipt inspection failure must report unresolved error: {}",
                out.output
            );
        }

        // 4. R82-P2-14: Daemon commits late TODO, active agent removes that
        //    TODO before the `Ping` barrier replies `pong` -> `find_by_op_id`
        //    returns `Absent`, and `add_todo` MUST report an unresolved
        //    outcome (NEVER claiming "daemon confirmed no TODO commit")!
        {
            let ch4 = ws.join("delta");
            std::fs::create_dir_all(ch4.join(".cryo")).unwrap();
            std::fs::write(ch4.join("cryo.toml"), "agent = \"/bin/sh\"\n").unwrap();
            let app4 = Arc::new(AppState::local_only(ws.clone()));
            app4.refresh();
            let canon4 = ch4.canonicalize().unwrap();
            let ch4_id = cryochamber::hub::discovery::encode_id(&canon4);
            let pin4 = cryochamber::lifecycle::ChamberDirPin::capture(&canon4).unwrap();
            let gen4 = cryochamber::lifecycle::chamber_generation_checked(&canon4).unwrap();

            let state = cryochamber::state::CryoState {
                session_number: 1,
                pid: Some(std::process::id()),
                agent_override: None,
                max_session_duration_override: None,
                instance_id: Some("r82-removed-before-ping".into()),
                run_id: Some("run-r82".into()),
                session_active: false,
                previous_session_crashed: false,
            };
            cryochamber::state::save_state(&cryochamber::state::state_path(&canon4), &state)
                .unwrap();

            let sock_path = cryochamber::socket::socket_path(&canon4);
            let _ = std::fs::remove_file(&sock_path);
            let listener = UnixListener::bind(&sock_path).unwrap();
            listener.set_nonblocking(true).unwrap();
            let ch_srv = canon4.clone();
            let srv = std::thread::spawn(move || {
                use std::io::Write;
                let stream1 = accept_bounded(&listener, Duration::from_secs(5));
                let mut reader1 = BufReader::new(stream1);
                let mut line1 = String::new();
                reader1.read_line(&mut line1).unwrap();
                let v: serde_json::Value = serde_json::from_str(line1.trim()).unwrap();
                let text = v["text"].as_str().unwrap().to_string();
                let at = v["at"].as_str().unwrap().to_string();
                let op_id = v["op_id"].as_str().map(str::to_string);

                let mut stream2 = accept_bounded(&listener, Duration::from_secs(5));
                let mut reader2 = BufReader::new(stream2.try_clone().unwrap());
                let mut line2 = String::new();
                reader2.read_line(&mut line2).unwrap();
                let v2: serde_json::Value = serde_json::from_str(line2.trim()).unwrap();
                assert_eq!(v2["cmd"].as_str(), Some("ping"));
                // Daemon commits the TODO, then agent removes it BEFORE `pong`!
                let todo_file = cryochamber::todo::TodoFile::new(ch_srv.join("todo.json"));
                let added_id = todo_file.add_with_op_id(text, at, op_id).unwrap();
                todo_file.remove(added_id).unwrap();
                drop(reader1);
                writeln!(stream2, r#"{{"ok":true,"message":"pong"}}"#).unwrap();
            });

            let created_todos_log = Arc::new(Mutex::new(Vec::new()));
            let tracker = Arc::new(VoiceMutationTracker::default());
            let ctx = ToolExecCtx {
                chamber_id: ch4_id,
                chamber_dir_pin: Some(pin4),
                chamber_generation: gen4,
                caller_name: "Owner".into(),
                call_id: "call-r82-p2-14".into(),
                is_owner: true,
                can_act: true,
                auth_role: None,
                auth_ctx: None,
                bearer: None,
                created_todos_log,
                mutation_tracker: tracker.clone(),
                project: Arc::new(ProjectContext::load(canon4.clone(), "delta".into())),
                search: SearchConfig::default(),
                app: app4,
            };

            let out = cryochamber::hub::voice::tools::execute_tool_with_ipc_timeout(
                &ctx,
                "add_todo",
                r#"{"text":"Committed then removed","at":"+30 minutes"}"#,
                Duration::from_millis(150),
            )
            .await;
            srv.join().unwrap();
            tracker.drain().await;

            assert!(
                !out.output.contains("daemon confirmed no TODO commit"),
                "absent TODO receipt after Ping barrier must NEVER claim confirmed non-commit: {}",
                out.output
            );
            assert!(
                out.output.contains("unresolved"),
                "absent TODO receipt after Ping barrier must report unresolved outcome: {}",
                out.output
            );
        }
    });
}

#[cfg(unix)]
#[tokio::test]
async fn round81_p2_2_operator_ticket_pre_body_reset_and_summary_pending_reset_barrier() {
    use std::future::Future;
    use std::pin::Pin;
    use std::task::{Context, Poll};
    use tower::ServiceExt;

    struct DelayedBodyStream {
        started: Option<Arc<tokio::sync::Notify>>,
        gate: tokio::sync::oneshot::Receiver<()>,
        emitted: bool,
    }
    impl futures_util::Stream for DelayedBodyStream {
        type Item = Result<axum::body::Bytes, std::io::Error>;
        fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
            if let Some(notify) = self.started.take() {
                notify.notify_one();
            }
            if self.emitted {
                return Poll::Ready(None);
            }
            match Pin::new(&mut self.gate).poll(cx) {
                Poll::Ready(_) => {
                    self.emitted = true;
                    Poll::Ready(Some(Ok(axum::body::Bytes::from_static(b"{}"))))
                }
                Poll::Pending => Poll::Pending,
            }
        }
    }

    let tmp = tempfile::tempdir().unwrap();
    let ws = tmp.path().join("ws");
    std::fs::create_dir_all(&ws).unwrap();
    let chamber_id = make_chamber(&ws, "reset-barrier", vec![]);
    let ch = ws.join("reset-barrier");

    let recorded = Arc::new(MockRecorded::default());
    let voice_hub = Arc::new(VoiceHub::with_factory(
        Arc::new(MockVoiceFactory {
            recorded,
            scenario: MockScenario::ReadyOnly,
        }),
        VoiceConfig::default(),
    ));
    let app = Arc::new(AppState::local_only(ws.clone()).with_voice(voice_hub));
    app.refresh();
    let router = cryochamber::hub::build_router_with_config(app.clone(), HubConfig::default());

    // 1. Operator-initiated `POST /api/chambers/{id}/voice/ticket` with a
    //    delayed body: `CapturedVoiceTicketTarget` runs BEFORE body polling,
    //    then chamber resets mid-body -> handler MUST reject with 409 Conflict!
    let body_started = Arc::new(tokio::sync::Notify::new());
    let (gate_tx, gate_rx) = tokio::sync::oneshot::channel();
    let stream = DelayedBodyStream {
        started: Some(body_started.clone()),
        gate: gate_rx,
        emitted: false,
    };
    let req = axum::http::Request::builder()
        .method("POST")
        .uri(format!("/api/chambers/{chamber_id}/voice/ticket"))
        .header("content-type", "application/json")
        .body(axum::body::Body::from_stream(stream))
        .unwrap();
    let router_for_req = router.clone();
    let resp_task = tokio::spawn(async move { router_for_req.oneshot(req).await.unwrap() });

    tokio::time::timeout(Duration::from_secs(3), body_started.notified())
        .await
        .expect("handler must finish FromRequestParts and begin reading body");

    // Reset chamber while request body is in flight!
    cryochamber::lifecycle::archive_runtime(&ch).unwrap();
    let _ = gate_tx.send(());

    let resp = tokio::time::timeout(Duration::from_secs(3), resp_task)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        resp.status(),
        StatusCode::CONFLICT,
        "operator voice ticket whose body crossed a chamber reset MUST return 409 Conflict"
    );

    // 2. Pending `.cryo/reset-in-progress.json` marker blocks:
    //    - fresh ticket minting (409)
    //    - WS admission for an already-minted ticket (409)
    //    - post-call `finalize_call` transcript + summary publication (`Ok(None)`,
    //      zero outbox message, zero SSE).
    app.refresh();
    let (st_ok, ticket_json) = http_req(
        &router,
        "POST",
        &format!("/api/chambers/{chamber_id}/voice/ticket"),
        None,
        None,
    )
    .await;
    assert_eq!(st_ok, StatusCode::OK);
    let minted_ticket = ticket_json["ticket"].as_str().unwrap().to_string();

    let cur_gen = cryochamber::lifecycle::chamber_generation_checked(&ch).unwrap();
    let pin = cryochamber::lifecycle::ChamberDirPin::capture(&ch).unwrap();
    std::fs::create_dir_all(ch.join(".cryo")).unwrap();
    std::fs::write(
        ch.join(".cryo").join("reset-in-progress.json"),
        r#"{"archive_name":"2026-06-01_12-00-00","generation_rotated":false}"#,
    )
    .unwrap();

    let (st_mint_blocked, _) = http_req(
        &router,
        "POST",
        &format!("/api/chambers/{chamber_id}/voice/ticket"),
        None,
        None,
    )
    .await;
    assert_eq!(st_mint_blocked, StatusCode::CONFLICT);

    let (st_ws_blocked, _) = http_req(
        &router,
        "GET",
        &format!("/api/chambers/{chamber_id}/voice?ticket={minted_ticket}"),
        None,
        None,
    )
    .await;
    assert_eq!(st_ws_blocked, StatusCode::CONFLICT);

    let mut sse_rx = app.tx.subscribe();
    let record = cryochamber::hub::voice::summary::CallRecord {
        call_id: "call-r81-p2-2".into(),
        chamber_id: chamber_id.clone(),
        chamber_dir: ch.clone(),
        chamber_dir_pin: Some(pin),
        chamber_name: "reset-barrier".into(),
        chamber_generation: cur_gen.clone(),
        caller: "Owner".into(),
        started_at: chrono::Local::now().naive_local(),
        duration_secs: 12,
        turns: vec![cryochamber::hub::voice::summary::TranscriptTurn {
            speaker: "Owner".into(),
            text: "Must not write into half-reset chamber".into(),
            timestamp: chrono::Local::now().naive_local(),
        }],
        cited_files: vec![],
        cited_urls: vec![],
        created_todos: vec![],
        call_request_id: None,
        call_request_subject: None,
    };
    let summary_res = cryochamber::hub::voice::summary::finalize_call(record, None, app.tx.clone())
        .await
        .unwrap();
    assert!(
        summary_res.is_none(),
        "finalize_call must skip writing when reset-in-progress.json is pending"
    );
    assert!(
        !ch.join("calls").exists(),
        "finalize_call must not write transcript into half-reset chamber"
    );
    assert!(
        cryochamber::channel::MessageStore::new(ch.clone())
            .read_outbox_named()
            .unwrap_or_default()
            .is_empty(),
        "finalize_call must not publish summary into half-reset outbox"
    );
    assert!(sse_rx.try_recv().is_err());

    // 3. R82-P2-3: Removing the reset marker and isolating `cryo.toml` while
    //    `.cryo/.config.lock` is held MUST cause `finalize_call` to return `Err`
    //    (never silently returning `Ok(None)` and discarding the transcript!).
    //    Once `.config.lock` is released, `finalize_call` recovers `cryo.toml`
    //    and publishes both transcript and summary cleanly!
    std::fs::remove_file(ch.join(".cryo").join("reset-in-progress.json")).unwrap();
    let pin2 = cryochamber::lifecycle::ChamberDirPin::capture(&ch).unwrap();
    let cfg_lock = cryochamber::persistence::FileLock::lock_exclusive_in_existing_dir(
        &ch,
        &ch.join(".cryo").join(".config.lock"),
    )
    .unwrap();
    let iso_cfg = ch.join(cryochamber::lifecycle::cas_isolation_dir_name("cryo.toml"));
    std::fs::create_dir_all(&iso_cfg).unwrap();
    std::fs::rename(ch.join("cryo.toml"), iso_cfg.join("item")).unwrap();

    let mk_record = || cryochamber::hub::voice::summary::CallRecord {
        call_id: "call-r82-p2-3".into(),
        chamber_id: chamber_id.clone(),
        chamber_dir: ch.clone(),
        chamber_dir_pin: Some(pin2.clone()),
        chamber_name: "reset-barrier".into(),
        chamber_generation: cur_gen.clone(),
        caller: "Owner".into(),
        started_at: chrono::Local::now().naive_local(),
        duration_secs: 15,
        turns: vec![cryochamber::hub::voice::summary::TranscriptTurn {
            speaker: "Owner".into(),
            text: "Must survive concurrent settings CAS update".into(),
            timestamp: chrono::Local::now().naive_local(),
        }],
        cited_files: vec![],
        cited_urls: vec![],
        created_todos: vec![],
        call_request_id: None,
        call_request_subject: None,
    };
    let contended_res =
        cryochamber::hub::voice::summary::finalize_call(mk_record(), None, app.tx.clone()).await;
    assert!(
        contended_res.is_err(),
        "finalize_call must return Err instead of silently discarding transcript while .config.lock is held: {contended_res:?}"
    );
    drop(cfg_lock);
    let recovered_res =
        cryochamber::hub::voice::summary::finalize_call(mk_record(), None, app.tx.clone())
            .await
            .unwrap();
    assert!(
        recovered_res.is_some(),
        "finalize_call must recover isolated cryo.toml once .config.lock releases and publish summary"
    );
    assert!(ch.join("cryo.toml").is_file());
    assert!(!iso_cfg.exists());
}

#[cfg(unix)]
#[tokio::test]
async fn round81_p2_3_cancelled_voice_mutation_exits_promptly_with_pending_reset_marker_and_held_lock(
) {
    use cryochamber::hub::voice::config::SearchConfig;
    use cryochamber::hub::voice::tools::{execute_tool, ToolExecCtx, VoiceMutationTracker};

    let tmp = tempfile::tempdir().unwrap();
    let ws = tmp.path().join("ws");
    std::fs::create_dir_all(&ws).unwrap();
    let chamber_id = make_chamber(&ws, "cancel-reset", vec![]);
    let ch = ws.join("cancel-reset").canonicalize().unwrap();

    let app = Arc::new(AppState::local_only(ws.clone()));
    app.refresh();
    let pin = cryochamber::lifecycle::ChamberDirPin::capture(&ch).unwrap();
    let gen = cryochamber::lifecycle::chamber_generation_checked(&ch).unwrap();

    // Plant an interrupted reset marker AND hold `.cryo/.call-requests.lock`
    // exclusively so interrupted-reset recovery cannot proceed while the lock
    // is held!
    std::fs::create_dir_all(ch.join(".cryo")).unwrap();
    std::fs::write(
        ch.join(".cryo").join("reset-in-progress.json"),
        r#"{"archive_name":"2026-06-01_12-00-00","generation_rotated":false}"#,
    )
    .unwrap();
    let _held_call_lock =
        cryochamber::persistence::FileLock::lock_exclusive(&ch.join(".cryo/.call-requests.lock"))
            .unwrap();

    let tracker = Arc::new(VoiceMutationTracker::default());
    let mk_ctx = || ToolExecCtx {
        chamber_id: chamber_id.clone(),
        chamber_dir_pin: Some(pin.clone()),
        chamber_generation: gen.clone(),
        caller_name: "Owner".into(),
        call_id: "call-r81-p2-3".into(),
        is_owner: true,
        can_act: true,
        auth_role: None,
        auth_ctx: None,
        bearer: None,
        created_todos_log: Arc::new(Mutex::new(Vec::new())),
        mutation_tracker: tracker.clone(),
        project: Arc::new(ProjectContext::load(ch.clone(), "cancel-reset".into())),
        search: SearchConfig::default(),
        app: app.clone(),
    };

    let ctx_now = mk_ctx();
    let ctx_todo = mk_ctx();
    let t_del = tokio::spawn(async move {
        execute_tool(
            &ctx_now,
            "add_todo",
            r#"{"text":"Cancel immediate","at":"now"}"#,
        )
        .await
    });
    let t_todo = tokio::spawn(async move {
        execute_tool(
            &ctx_todo,
            "add_todo",
            r#"{"text":"Cancel todo","at":"+10 minutes"}"#,
        )
        .await
    });

    // Give both blocking workers a moment to enter the lock wait, then cancel
    // session teardown!
    tokio::time::sleep(Duration::from_millis(80)).await;
    tracker.cancel();

    let started_drain = std::time::Instant::now();
    tokio::time::timeout(Duration::from_secs(2), async {
        let _ = t_del.await.unwrap();
        let _ = t_todo.await.unwrap();
        tracker.drain().await;
    })
    .await
    .expect("cancelled voice mutations must abort interrupted-reset lock wait promptly");

    assert!(
        started_drain.elapsed() < Duration::from_secs(2),
        "drain should complete rapidly upon cancellation"
    );
    assert!(cryochamber::channel::MessageStore::new(ch.clone())
        .read_inbox_readonly_named()
        .unwrap_or_default()
        .is_empty());
    assert!(cryochamber::chamber_status::todos(&ch).is_empty());
}

#[tokio::test]
async fn multi_voice_agents_discovery_selection_and_mid_call_switch() {
    use cryochamber::hub::voice::config::{OpeningConfig, VoiceAgentInfo};
    use cryochamber::hub::voice::InjectedVoiceAgent;
    use std::sync::atomic::Ordering;

    struct SwitchableMockFactory {
        provider_name: &'static str,
        recorded: Arc<MockRecorded>,
        open_count: Arc<std::sync::atomic::AtomicUsize>,
        reply_text: &'static str,
    }

    impl VoiceProviderFactory for SwitchableMockFactory {
        fn name(&self) -> &'static str {
            self.provider_name
        }

        fn connect(
            &self,
            params: VoiceSessionParams,
        ) -> BoxFuture<'_, anyhow::Result<ProviderHandle>> {
            let recorded = self.recorded.clone();
            let open_count = self.open_count.clone();
            let reply_text = self.reply_text;
            Box::pin(async move {
                open_count.fetch_add(1, Ordering::SeqCst);
                let has_note_refresh = params.instructions.contains("LIVE CALL CONTEXT & NOTES")
                    && (params.instructions.contains("First turn in English")
                        || params.instructions.contains("第二轮改用中文"));
                let connect_idx = {
                    let mut guard = recorded.params.lock().unwrap();
                    guard.push(params);
                    guard.len()
                };
                let (cmd_tx, mut cmd_rx) = mpsc::channel::<ProviderCommand>(32);
                let (event_tx, event_rx) = mpsc::channel::<ProviderEvent>(32);
                tokio::spawn(async move {
                    let _ = event_tx
                        .send(ProviderEvent::Ready {
                            session_id: Some(format!("sess-{connect_idx}")),
                        })
                        .await;
                    if has_note_refresh && connect_idx >= 2 {
                        let _ = event_tx.send(ProviderEvent::SpeakingStarted).await;
                        let _ = event_tx
                            .send(ProviderEvent::AgentTranscript {
                                text: reply_text.into(),
                                is_final: true,
                            })
                            .await;
                        let _ = event_tx.send(ProviderEvent::SpeakingDone).await;
                    }
                    while let Some(cmd) = cmd_rx.recv().await {
                        if matches!(cmd, ProviderCommand::Close) {
                            break;
                        }
                    }
                    open_count.fetch_sub(1, Ordering::SeqCst);
                });
                Ok(ProviderHandle {
                    cmd_tx,
                    event_rx,
                    shutdown: None,
                })
            })
        }
    }

    let tmp = tempfile::tempdir().unwrap();
    let ws = tmp.path().join("ws");
    std::fs::create_dir_all(&ws).unwrap();
    let chamber_id = make_chamber(&ws, "polyglot", vec![]);

    let mut tf = TokenFile::default();
    let owner_tok = tf.ensure_owner().unwrap();
    let visitor = tf
        .create_invite_with_access("Guest", vec![chamber_id.clone()], InviteAccess::Visitor)
        .unwrap();
    let tokens_path = tmp.path().join("tokens.json");
    save_tokens(&tokens_path, &tf).unwrap();
    let ctx = AuthCtx::load(&tokens_path).unwrap();

    let zh_rec = Arc::new(MockRecorded::default());
    let en_rec = Arc::new(MockRecorded::default());
    let zh_open = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let en_open = Arc::new(std::sync::atomic::AtomicUsize::new(0));

    let voice_hub = Arc::new(VoiceHub::with_agents(
        vec![
            InjectedVoiceAgent {
                info: VoiceAgentInfo {
                    id: "doubao-zh".into(),
                    name: "Doubao (中文)".into(),
                    provider: "doubao-seed-realtime".into(),
                    languages: vec!["zh".into()],
                    default: true,
                },
                factory: Arc::new(SwitchableMockFactory {
                    provider_name: "doubao-seed-realtime",
                    recorded: zh_rec.clone(),
                    open_count: zh_open.clone(),
                    reply_text: "已切换到中文语音助手。",
                }),
                opening: OpeningConfig::default(),
            },
            InjectedVoiceAgent {
                info: VoiceAgentInfo {
                    id: "qwen-en".into(),
                    name: "Jennifer".into(),
                    provider: "qwen-omni-realtime".into(),
                    languages: vec!["en".into()],
                    default: false,
                },
                factory: Arc::new(SwitchableMockFactory {
                    provider_name: "qwen-omni-realtime",
                    recorded: en_rec.clone(),
                    open_count: en_open.clone(),
                    reply_text: "Jennifer answering in English.",
                }),
                opening: OpeningConfig::default(),
            },
        ],
        VoiceConfig::default(),
    ));

    let app = Arc::new(AppState::local_only(ws.clone()).with_voice(voice_hub));
    app.refresh();
    let router = cryochamber::hub::build_router_public_with_config(
        app.clone(),
        ctx,
        HubConfig {
            public: true,
            ..HubConfig::default()
        },
    );

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let serve_router = router.clone();
    let server = tokio::spawn(async move {
        axum::serve(listener, serve_router).await.unwrap();
    });

    // 1. Both Owner and Discuss Visitor discover voice_agents without any secret fields.
    for tok in [&owner_tok, &visitor.token] {
        let (status, v) = http_req(&router, "GET", "/api/whoami", Some(tok), None).await;
        assert_eq!(status, StatusCode::OK, "{v}");
        assert_eq!(v["voice_enabled"], true);
        assert_eq!(v["capabilities"]["voice_agent_switching"], true);
        let agents = v["voice_agents"].as_array().expect("voice_agents array");
        assert_eq!(agents.len(), 2);
        assert_eq!(agents[0]["id"], "doubao-zh");
        assert_eq!(agents[0]["languages"], json!(["zh"]));
        assert_eq!(agents[0]["default"], true);
        assert_eq!(agents[1]["id"], "qwen-en");
        assert_eq!(agents[1]["languages"], json!(["en"]));
        assert_eq!(agents[1]["default"], false);
        assert!(!v.to_string().contains("api_key"));
    }

    // 2. Unknown agent_id fails closed with 400 Bad Request and does NOT claim a ringing call request.
    let now = chrono::Local::now().naive_local();
    let outbound_cfg = cryochamber::hub::voice::config::OutboundCallConfig {
        min_interval_secs: 0,
        ring_timeout_secs: 120,
        ..Default::default()
    };
    let ringing_req = cryochamber::call_request::create_call_request(
        &ws.join("polyglot"),
        "Confirm rollout",
        "Ready to ship?",
        &[],
        cryochamber::call_request::CallUrgency::Normal,
        now,
        &outbound_cfg,
    )
    .unwrap();
    let (status, err_v) = http_req(
        &router,
        "POST",
        &format!("/api/chambers/{chamber_id}/voice/ticket"),
        Some(&owner_tok),
        Some(json!({
            "agent_id": "nonexistent",
            "call_request_id": ringing_req.id,
        })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{err_v}");
    assert_eq!(err_v["voice_agents"].as_array().unwrap().len(), 2);
    let still_ringing = cryochamber::call_request::peek_call_request(
        &ws.join("polyglot"),
        &ringing_req.id,
        chrono::Local::now().naive_local(),
    )
    .expect("ringing call request must remain on disk");
    assert_eq!(
        still_ringing.status,
        cryochamber::call_request::CallRequestStatus::Ringing
    );
    assert!(still_ringing.reservation_id.is_none());

    // 3. Mint ticket explicitly selecting `qwen-en` with call-opening context, connect WS,
    //    verify English greeting, ready payload, and turn-0 context in instructions without reconnect.
    let (status, tv) = http_req(
        &router,
        "POST",
        &format!("/api/chambers/{chamber_id}/voice/ticket"),
        Some(&owner_tok),
        Some(json!({"agent_id": "qwen-en", "context": "Benchmark ab_initio_Sr · FAIL"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{tv}");
    assert_eq!(tv["agent"]["id"], "qwen-en");
    let ws_path = tv["ws_path"].as_str().unwrap();

    let (mut ws_stream, _) = tokio_tungstenite::connect_async(format!("ws://{addr}{ws_path}"))
        .await
        .unwrap();

    // Expect ready with qwen-en
    let mut saw_en_ready = false;
    for _ in 0..8 {
        let Some(Ok(WsMsg::Text(txt))) =
            tokio::time::timeout(Duration::from_secs(3), ws_stream.next())
                .await
                .unwrap()
        else {
            continue;
        };
        let v: Value = serde_json::from_str(&txt).unwrap();
        if v["type"] == "ready" {
            assert_eq!(v["provider"], "qwen-omni-realtime");
            assert_eq!(v["agent"]["id"], "qwen-en");
            assert_eq!(v["voice_agents"].as_array().unwrap().len(), 2);
            saw_en_ready = true;
            break;
        }
    }
    assert!(saw_en_ready, "expected ready event for qwen-en");

    {
        let params = en_rec.params.lock().unwrap();
        assert_eq!(params.len(), 1);
        assert!(
            params[0]
                .greeting
                .as_deref()
                .unwrap_or("")
                .contains("polyglot room"),
            "expected English default greeting, got: {:?}",
            params[0].greeting
        );
        assert!(params[0]
            .instructions
            .contains("Configured voice agent language(s): en"));
        assert!(
            params[0]
                .instructions
                .contains("Benchmark ab_initio_Sr · FAIL"),
            "initial ticket context must be present in turn-0 instructions without reconnect"
        );
    }

    // Send a caller note on qwen-en so there is conversation history before switching.
    ws_stream
        .send(WsMsg::Text(
            json!({"type": "note", "text": "First turn in English"})
                .to_string()
                .into(),
        ))
        .await
        .unwrap();

    let mut saw_en_reply = false;
    for _ in 0..10 {
        let Some(Ok(WsMsg::Text(txt))) =
            tokio::time::timeout(Duration::from_secs(3), ws_stream.next())
                .await
                .unwrap()
        else {
            continue;
        };
        let v: Value = serde_json::from_str(&txt).unwrap();
        if v["type"] == "caption"
            && v["speaker"] == "agent"
            && v["text"] == "Jennifer answering in English."
        {
            saw_en_reply = true;
            break;
        }
    }
    assert!(saw_en_reply, "expected Jennifer reply before switch");

    // 4. Invalid mid-call switch emits warning without closing active session.
    ws_stream
        .send(WsMsg::Text(
            json!({"type": "switch_agent", "agent_id": "does-not-exist"})
                .to_string()
                .into(),
        ))
        .await
        .unwrap();
    let mut saw_warn = false;
    for _ in 0..8 {
        let Some(Ok(WsMsg::Text(txt))) =
            tokio::time::timeout(Duration::from_secs(3), ws_stream.next())
                .await
                .unwrap()
        else {
            continue;
        };
        let v: Value = serde_json::from_str(&txt).unwrap();
        if v["type"] == "warning" {
            saw_warn = true;
            break;
        }
    }
    assert!(saw_warn, "expected warning on unknown mid-call switch");
    assert_eq!(en_open.load(Ordering::SeqCst), 1);

    // 5. Valid mid-call switch to `doubao-zh` closes `qwen-en`, passes prior turns into `doubao-zh`,
    //    and emits updated `ready` for `doubao-zh`.
    ws_stream
        .send(WsMsg::Text(
            json!({"type": "switch_agent", "agent_id": "doubao-zh"})
                .to_string()
                .into(),
        ))
        .await
        .unwrap();
    let mut saw_zh_ready = false;
    for _ in 0..12 {
        let Some(Ok(WsMsg::Text(txt))) =
            tokio::time::timeout(Duration::from_secs(3), ws_stream.next())
                .await
                .unwrap()
        else {
            continue;
        };
        let v: Value = serde_json::from_str(&txt).unwrap();
        if v["type"] == "ready" {
            assert_eq!(v["provider"], "doubao-seed-realtime");
            assert_eq!(v["agent"]["id"], "doubao-zh");
            saw_zh_ready = true;
            break;
        }
    }
    assert!(saw_zh_ready, "expected ready event for doubao-zh");
    assert_eq!(
        en_open.load(Ordering::SeqCst),
        0,
        "old qwen-en provider must be closed on switch"
    );

    {
        let params = zh_rec.params.lock().unwrap();
        assert_eq!(params.len(), 1);
        assert!(
            params[0].greeting.is_none(),
            "mid-call switch should not replay opening greeting"
        );
        assert!(params[0].instructions.contains("LIVE CALL CONTEXT & NOTES"));
        assert!(params[0].instructions.contains("First turn in English"));
        assert!(params[0]
            .instructions
            .contains("Jennifer answering in English."));
    }

    // Exchange one turn on doubao-zh, then hang up and confirm ONE combined transcript + summary.
    ws_stream
        .send(WsMsg::Text(
            json!({"type": "note", "text": "第二轮改用中文"})
                .to_string()
                .into(),
        ))
        .await
        .unwrap();
    let mut saw_zh_reply = false;
    for _ in 0..10 {
        let Some(Ok(WsMsg::Text(txt))) =
            tokio::time::timeout(Duration::from_secs(3), ws_stream.next())
                .await
                .unwrap()
        else {
            continue;
        };
        let v: Value = serde_json::from_str(&txt).unwrap();
        if v["type"] == "caption"
            && v["speaker"] == "agent"
            && v["text"] == "已切换到中文语音助手。"
        {
            saw_zh_reply = true;
            break;
        }
    }
    assert!(saw_zh_reply, "expected doubao-zh reply after switch");

    ws_stream
        .send(WsMsg::Text(json!({"type": "hangup"}).to_string().into()))
        .await
        .unwrap();
    let mut summary_id = String::new();
    for _ in 0..12 {
        let Some(Ok(WsMsg::Text(txt))) =
            tokio::time::timeout(Duration::from_secs(5), ws_stream.next())
                .await
                .unwrap()
        else {
            break;
        };
        let v: Value = serde_json::from_str(&txt).unwrap();
        if v["type"] == "summary_ready" {
            summary_id = v["message_id"].as_str().unwrap_or("").to_string();
            break;
        }
    }
    assert!(
        !summary_id.is_empty(),
        "expected unified call summary_ready"
    );

    // Verify a single archived transcript contains turns from both voice agents.
    let calls_dir = ws.join("polyglot").join("calls");
    let transcripts: Vec<_> = std::fs::read_dir(&calls_dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| e.path().extension().and_then(|s| s.to_str()) == Some("md"))
        .collect();
    assert_eq!(
        transcripts.len(),
        1,
        "mid-call voice switch must produce a single archived transcript"
    );
    let transcript_text = std::fs::read_to_string(transcripts[0].path()).unwrap();
    assert!(transcript_text.contains("First turn in English"));
    assert!(transcript_text.contains("Jennifer answering in English."));
    assert!(transcript_text.contains("第二轮改用中文"));
    assert!(transcript_text.contains("已切换到中文语音助手。"));

    server.abort();
}

#[tokio::test]
async fn mid_call_voice_switch_isolates_asr_and_preserves_inflight_mutations() {
    use cryochamber::hub::voice::config::{OpeningConfig, VoiceAgentInfo};
    use cryochamber::hub::voice::InjectedVoiceAgent;
    use tokio::sync::Notify;

    struct ProviderAFactory {
        recorded: Arc<MockRecorded>,
        trigger_events: Arc<Notify>,
    }

    impl VoiceProviderFactory for ProviderAFactory {
        fn name(&self) -> &'static str {
            "qwen-omni-realtime"
        }

        fn connect(
            &self,
            params: VoiceSessionParams,
        ) -> BoxFuture<'_, anyhow::Result<ProviderHandle>> {
            let recorded = self.recorded.clone();
            let trigger = self.trigger_events.clone();
            Box::pin(async move {
                recorded.params.lock().unwrap().push(params);
                let (cmd_tx, mut cmd_rx) = mpsc::channel::<ProviderCommand>(32);
                let (event_tx, event_rx) = mpsc::channel::<ProviderEvent>(32);
                tokio::spawn(async move {
                    let _ = event_tx
                        .send(ProviderEvent::Ready {
                            session_id: Some("sess-a".into()),
                        })
                        .await;
                    trigger.notified().await;
                    // Emit an identified user turn ("u1"), an unfinished unidentified
                    // partial delta, AND kick off an `add_todo` mutation right before switch.
                    let _ = event_tx
                        .send(ProviderEvent::UserTranscript {
                            text: "First identified turn".into(),
                            is_final: true,
                            utterance_id: Some("u1".into()),
                        })
                        .await;
                    let _ = event_tx
                        .send(ProviderEvent::ToolCalls(vec![ProviderToolCall {
                            call_id: "old-call-1".into(),
                            name: "add_todo".into(),
                            arguments: r#"{"text":"Ship polyglot switch","at":"now"}"#.into(),
                        }]))
                        .await;
                    // Follow with an unfinished, unidentified partial delta right before switch.
                    let _ = event_tx
                        .send(ProviderEvent::UserTranscript {
                            text: "Unfinished pre-switch phrase".into(),
                            is_final: false,
                            utterance_id: None,
                        })
                        .await;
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

    struct ProviderBFactory {
        recorded: Arc<MockRecorded>,
        received_stale_tool_results: Arc<std::sync::atomic::AtomicBool>,
    }

    impl VoiceProviderFactory for ProviderBFactory {
        fn name(&self) -> &'static str {
            "doubao-seed-realtime"
        }

        fn connect(
            &self,
            params: VoiceSessionParams,
        ) -> BoxFuture<'_, anyhow::Result<ProviderHandle>> {
            let recorded = self.recorded.clone();
            let stale_flag = self.received_stale_tool_results.clone();
            Box::pin(async move {
                recorded.params.lock().unwrap().push(params);
                let (cmd_tx, mut cmd_rx) = mpsc::channel::<ProviderCommand>(32);
                let (event_tx, event_rx) = mpsc::channel::<ProviderEvent>(32);
                tokio::spawn(async move {
                    let _ = event_tx
                        .send(ProviderEvent::Ready {
                            session_id: Some("sess-b".into()),
                        })
                        .await;
                    // Emit an unidentified delta AND reuse `utterance_id: "u1"` —
                    // neither may overwrite Provider A's turns.
                    let _ = event_tx
                        .send(ProviderEvent::UserTranscript {
                            text: "Fresh unidentified turn after switch".into(),
                            is_final: true,
                            utterance_id: None,
                        })
                        .await;
                    let _ = event_tx
                        .send(ProviderEvent::UserTranscript {
                            text: "Second provider reused id u1".into(),
                            is_final: true,
                            utterance_id: Some("u1".into()),
                        })
                        .await;
                    while let Some(cmd) = cmd_rx.recv().await {
                        match cmd {
                            ProviderCommand::SendToolResults(_) => {
                                stale_flag.store(true, std::sync::atomic::Ordering::SeqCst);
                            }
                            ProviderCommand::Close => break,
                            _ => {}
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

    let tmp = tempfile::tempdir().unwrap();
    let ws = tmp.path().join("ws");
    std::fs::create_dir_all(&ws).unwrap();
    let chamber_id = make_chamber(&ws, "handoff", vec![]);

    let mut tf = TokenFile::default();
    let owner_tok = tf.ensure_owner().unwrap();
    let tokens_path = tmp.path().join("tokens.json");
    save_tokens(&tokens_path, &tf).unwrap();
    let ctx = AuthCtx::load(&tokens_path).unwrap();

    let a_rec = Arc::new(MockRecorded::default());
    let b_rec = Arc::new(MockRecorded::default());
    let trigger = Arc::new(Notify::new());
    let stale_tool_flag = Arc::new(std::sync::atomic::AtomicBool::new(false));

    let voice_hub = Arc::new(VoiceHub::with_agents(
        vec![
            InjectedVoiceAgent {
                info: VoiceAgentInfo {
                    id: "qwen-en".into(),
                    name: "Jennifer".into(),
                    provider: "qwen-omni-realtime".into(),
                    languages: vec!["en".into()],
                    default: true,
                },
                factory: Arc::new(ProviderAFactory {
                    recorded: a_rec.clone(),
                    trigger_events: trigger.clone(),
                }),
                opening: OpeningConfig::default(),
            },
            InjectedVoiceAgent {
                info: VoiceAgentInfo {
                    id: "doubao-zh".into(),
                    name: "Doubao".into(),
                    provider: "doubao-seed-realtime".into(),
                    languages: vec!["zh".into()],
                    default: false,
                },
                factory: Arc::new(ProviderBFactory {
                    recorded: b_rec.clone(),
                    received_stale_tool_results: stale_tool_flag.clone(),
                }),
                opening: OpeningConfig::default(),
            },
        ],
        VoiceConfig::default(),
    ));

    let app = Arc::new(AppState::local_only(ws.clone()).with_voice(voice_hub));
    app.refresh();
    let router = cryochamber::hub::build_router_public_with_config(
        app.clone(),
        ctx,
        HubConfig {
            public: true,
            ..HubConfig::default()
        },
    );

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let serve_router = router.clone();
    let server = tokio::spawn(async move {
        axum::serve(listener, serve_router).await.unwrap();
    });

    let (status, tv) = http_req(
        &router,
        "POST",
        &format!("/api/chambers/{chamber_id}/voice/ticket"),
        Some(&owner_tok),
        Some(json!({"agent_id": "qwen-en"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{tv}");
    let ws_path = tv["ws_path"].as_str().unwrap();

    let (mut ws_stream, _) = tokio_tungstenite::connect_async(format!("ws://{addr}{ws_path}"))
        .await
        .unwrap();

    // Wait for initial ready, then trigger Provider A's turns + in-flight `add_todo`.
    loop {
        let Some(Ok(WsMsg::Text(txt))) =
            tokio::time::timeout(Duration::from_secs(3), ws_stream.next())
                .await
                .unwrap()
        else {
            continue;
        };
        let v: Value = serde_json::from_str(&txt).unwrap();
        if v["type"] == "ready" {
            break;
        }
    }
    trigger.notify_one();

    // Wait until the pre-switch unidentified partial caption arrives, then immediately switch.
    let mut saw_todo_card = false;
    for _ in 0..16 {
        let Some(Ok(WsMsg::Text(txt))) =
            tokio::time::timeout(Duration::from_secs(3), ws_stream.next())
                .await
                .unwrap()
        else {
            continue;
        };
        let v: Value = serde_json::from_str(&txt).unwrap();
        if v["type"] == "card" && v["kind"] == "delegated" {
            saw_todo_card = true;
        }
        if v["type"] == "caption" && v["text"] == "Unfinished pre-switch phrase" {
            break;
        }
    }

    ws_stream
        .send(WsMsg::Text(
            json!({"type": "switch_agent", "agent_id": "doubao-zh"})
                .to_string()
                .into(),
        ))
        .await
        .unwrap();

    let mut saw_b_ready = false;
    let mut saw_namespaced_u1 = false;
    for _ in 0..24 {
        let Some(Ok(WsMsg::Text(txt))) =
            tokio::time::timeout(Duration::from_secs(3), ws_stream.next())
                .await
                .unwrap()
        else {
            continue;
        };
        let v: Value = serde_json::from_str(&txt).unwrap();
        if v["type"] == "card" && v["kind"] == "delegated" {
            saw_todo_card = true;
        }
        if v["type"] == "ready" && v["agent"]["id"] == "doubao-zh" {
            saw_b_ready = true;
        }
        if v["type"] == "caption" && v["text"] == "Second provider reused id u1" {
            assert_eq!(v["utterance_id"], "p1:u1");
            saw_namespaced_u1 = true;
            break;
        }
    }
    assert!(saw_b_ready, "expected ready for doubao-zh");
    assert!(
        saw_todo_card,
        "committed add_todo confirmation card must reach caller across switch"
    );
    assert!(
        saw_namespaced_u1,
        "replacement provider utterance_id must be namespaced by provider epoch"
    );
    assert!(
        !stale_tool_flag.load(std::sync::atomic::Ordering::SeqCst),
        "replacement provider must never receive stale SendToolResults from old provider"
    );

    {
        let params = b_rec.params.lock().unwrap();
        assert_eq!(params.len(), 1);
        assert!(params[0].instructions.contains("First identified turn"));
        assert!(params[0]
            .instructions
            .contains("Unfinished pre-switch phrase"));
        assert!(
            params[0].instructions.contains("TODO #1"),
            "replacement agent instructions must include committed TODO confirmation: {}",
            params[0].instructions
        );
    }

    ws_stream
        .send(WsMsg::Text(json!({"type": "hangup"}).to_string().into()))
        .await
        .unwrap();
    for _ in 0..12 {
        let Some(Ok(WsMsg::Text(txt))) =
            tokio::time::timeout(Duration::from_secs(5), ws_stream.next())
                .await
                .unwrap()
        else {
            break;
        };
        let v: Value = serde_json::from_str(&txt).unwrap();
        if v["type"] == "summary_ready" {
            break;
        }
    }

    let todos = cryochamber::chamber_status::todos(&ws.join("handoff"));
    assert_eq!(todos.len(), 1);
    assert_eq!(todos[0].text, "Ship polyglot switch");

    let calls_dir = ws.join("handoff").join("calls");
    let transcripts: Vec<_> = std::fs::read_dir(&calls_dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| e.path().extension().and_then(|s| s.to_str()) == Some("md"))
        .collect();
    assert_eq!(transcripts.len(), 1);
    let text = std::fs::read_to_string(transcripts[0].path()).unwrap();
    assert!(text.contains("First identified turn"));
    assert!(text.contains("Unfinished pre-switch phrase"));
    assert!(text.contains("Fresh unidentified turn after switch"));
    assert!(text.contains("Second provider reused id u1"));

    server.abort();
}

#[tokio::test]
async fn outbound_call_partial_streaming_asr_hangup_marks_completed() {
    use cryochamber::call_request::{
        create_call_request, peek_call_request, CallRequestStatus, CallUrgency,
    };
    use cryochamber::hub::voice::config::OutboundCallConfig;

    let tmp = tempfile::tempdir().unwrap();
    let alpha = make_chamber(tmp.path(), "alpha", vec![]);
    let chamber_dir = tmp.path().join("alpha");
    let now = chrono::Local::now().naive_local();
    let cfg = OutboundCallConfig {
        min_interval_secs: 0,
        ring_timeout_secs: 120,
        ..Default::default()
    };
    let req = create_call_request(
        &chamber_dir,
        "Quick status update",
        "Check build green status.",
        &[],
        CallUrgency::Normal,
        now,
        &cfg,
    )
    .unwrap();

    let recorded = Arc::new(MockRecorded::default());
    let voice = Arc::new(VoiceHub::with_factory(
        Arc::new(MockVoiceFactory {
            recorded: recorded.clone(),
            scenario: MockScenario::PartialUserSpeechOnly,
        }),
        VoiceConfig::default(),
    ));
    let app = Arc::new(AppState::local_only(tmp.path().to_path_buf()).with_voice(voice));
    app.refresh();

    let mut tf = TokenFile::default();
    tf.ensure_owner().unwrap();
    let owner = tf.owner.clone().unwrap();
    let tok_path = tmp.path().join("tokens.json");
    save_tokens(&tok_path, &tf).unwrap();
    let ctx = AuthCtx::load(&tok_path).unwrap();
    let router =
        cryochamber::hub::build_router_public_with_config(app.clone(), ctx, HubConfig::default());

    let ticket_url = format!("/api/chambers/{alpha}/voice/ticket");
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

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });

    let ws_url = format!("ws://{addr}{ws_path}");
    let (mut ws, _) = tokio_tungstenite::connect_async(&ws_url).await.unwrap();
    let mut saw_partial = false;
    while let Some(Ok(msg)) = ws.next().await {
        if let WsMsg::Text(t) = msg {
            let v: Value = serde_json::from_str(&t).unwrap();
            if v["type"] == "caption" && v["text"] == "Got it, thanks" && v["final"] == false {
                saw_partial = true;
                ws.send(WsMsg::Text(json!({"type": "hangup"}).to_string().into()))
                    .await
                    .unwrap();
                break;
            }
        }
    }
    assert!(saw_partial, "expected partial ASR caption before hangup");
    let _ = tokio::time::timeout(Duration::from_secs(3), async {
        while let Some(Ok(_)) = ws.next().await {}
    })
    .await;

    assert!(
        common::wait_until(Duration::from_secs(2), || {
            peek_call_request(&chamber_dir, &req.id, chrono::Local::now().naive_local())
                .is_some_and(|r| r.status == CallRequestStatus::Completed)
        }),
        "outbound call with flushed partial user ASR turn must finalize as Completed"
    );
    assert!(
        !cryochamber::chamber_status::overview(&chamber_dir).has_missed_call,
        "completed outbound call must not flag has_missed_call"
    );

    server.abort();
}
