use super::*;
use crate::hub::voice::config::{DoubaoVoiceConfig, QwenVoiceConfig};
use crate::hub::voice::provider::{ProviderToolResult, VoiceProviderFactory, VoiceSessionParams};
use crate::hub::voice::tools::tool_definitions;
use tokio::net::{TcpListener, TcpStream};

#[test]
fn pcm_keeps_the_newest_two_seconds_and_pads_the_last_frame() {
    let mut audio = Uplink::default();
    audio.push(&[7; 4]);
    let mut block = vec![0; MAX_UPLINK_QUEUE_BYTES + 4];
    block[4..6].copy_from_slice(&[15, 17]);
    audio.push(&block);
    assert_eq!(audio.pcm.len(), MAX_UPLINK_QUEUE_BYTES);
    assert_eq!(&audio.frame()[..3], &[15, 17, 0]);
    audio.pcm.clear();
    audio.push(&[3, 4]);
    assert_eq!(&audio.frame()[..4], &[3, 4, 0, 0]);
    audio.muted = true;
    audio.push(&[1, 2]);
    assert_eq!(audio.frame(), [0; FRAME_BYTES]);
}

#[test]
fn qwen_only_dispatches_unique_calls_on_successful_caller_turns() {
    let mut stream = Responses::new(Protocol::Qwen, true);
    let start = json!({"type":"response.created","response":{"id":"hello"}});
    let call = json!({"type":"response.function_call_arguments.done","call_id":"c1","name":"add_todo","arguments":"{}"});
    let done = json!({"type":"response.done","response":{"status":"completed"}});
    // An interrupt before the first response must not lift the opening tool guard.
    assert!(!stream.cancel());
    assert!(stream
        .receive(&json!({"type":"input_audio_buffer.speech_started"}))
        .unwrap()
        .is_empty());
    stream.receive(&start).unwrap();
    assert!(stream.receive(&call).unwrap().is_empty());
    assert!(matches!(
        stream.receive(&done).unwrap().as_slice(),
        [ProviderEvent::SpeakingDone]
    ));
    stream
        .receive(&json!({"type":"response.created","response":{"id":"next"}}))
        .unwrap();
    let mut missing_id = call.clone();
    missing_id["call_id"] = json!("");
    let mut second = call.clone();
    second["call_id"] = json!("c2");
    for item in [&missing_id, &call, &call, &second] {
        assert!(stream.receive(item).unwrap().is_empty());
    }
    let events = stream.receive(&done).unwrap();
    assert!(
        matches!(&events[..], [ProviderEvent::SpeakingDone, ProviderEvent::ToolCalls(calls)]
        if calls.len() == 2 && calls[0].call_id == "c1" && calls[1].call_id == "c2")
    );
    assert!(stream.receive(&done).unwrap().is_empty());
}

#[test]
fn interrupted_turns_drop_late_packets_and_never_complete() {
    let mut stream = Responses::new(Protocol::Qwen, false);
    let audio = json!({"type":"response.audio.delta","response_id":"a","delta":"AAE="});
    let done = json!({"type":"response.done","response":{"id":"a","status":"completed"}});
    let interrupt = json!({"type":"input_audio_buffer.speech_started"});
    stream
        .receive(&json!({"type":"response.created","response":{"id":"a"}}))
        .unwrap();
    stream.receive(&json!({"type":"response.function_call_arguments.done","call_id":"c","name":"add_todo"})).unwrap();
    assert!(matches!(
        &stream.receive(&interrupt).unwrap()[..],
        [ProviderEvent::SpeakingCanceled]
    ));
    assert!(stream.receive(&audio).unwrap().is_empty());
    stream
        .receive(&json!({"type":"response.created","response":{"id":"b"}}))
        .unwrap();
    assert!(stream.receive(&audio).unwrap().is_empty());
    assert!(stream.receive(&done).unwrap().is_empty());
    assert!(matches!(
        &stream
            .receive(&json!({"type":"response.done","response":{"id":"b","status":"cancelled"}}))
            .unwrap()[..],
        [ProviderEvent::SpeakingCanceled]
    ));
    stream.receive(&json!({"type":"response.created"})).unwrap();
    assert!(stream
        .receive(&json!({"type":"response.done","response":{"status":"failed"}}))
        .is_err());
}

#[test]
fn qwen_flushes_buffered_playback_after_generation_and_preserves_asr_previews() {
    let mut stream = Responses::new(Protocol::Qwen, false);
    stream.receive(&json!({"type":"response.created"})).unwrap();
    stream
        .receive(&json!({"type":"response.audio.delta","delta":"AAE="}))
        .unwrap();
    stream.receive(&json!({"type":"response.done"})).unwrap();
    let interrupt = json!({"type":"input_audio_buffer.speech_started"});
    assert!(matches!(
        &stream.receive(&interrupt).unwrap()[..],
        [ProviderEvent::SpeakingCanceled]
    ));
    assert!(stream.receive(&interrupt).unwrap().is_empty());
    let preview = json!({"type":"conversation.item.input_audio_transcription.text","item_id":"u","text":"How","stash":" are you"});
    assert!(
        matches!(&stream.receive(&preview).unwrap()[..], [ProviderEvent::UserTranscript{text, is_final:false, utterance_id:Some(id)}] if text=="How are you" && id=="u")
    );
}

#[test]
fn tool_results_use_provider_specific_batching() {
    let results = ["a", "b"]
        .map(|id| ProviderToolResult {
            call_id: id.into(),
            output: format!("value {id}"),
        })
        .to_vec();
    let doubao = Protocol::Doubao.frames(ProviderCommand::SendToolResults(results.clone()));
    assert_eq!(doubao.len(), 1);
    assert_eq!(doubao[0]["items"][1]["content"][0]["text"], "value b");
    let qwen = Protocol::Qwen.frames(ProviderCommand::SendToolResults(results));
    assert_eq!(qwen.len(), 3);
    assert_eq!(qwen[0]["item"]["call_id"], "a");
    assert_eq!(qwen[1]["item"]["output"], "value b");
    assert_eq!(qwen[2]["type"], "response.create");
}

type Peer = WebSocketStream<TcpStream>;
const PROVIDERS: [Protocol; 2] = [Protocol::Doubao, Protocol::Qwen];

async fn next_json(ws: &mut Peer) -> Value {
    loop {
        let message = ws.next().await.unwrap().unwrap();
        if let Message::Text(text) = message {
            return serde_json::from_str(&text).unwrap();
        }
        assert!(message.is_pong());
    }
}

async fn send_json(ws: &mut Peer, value: Value) {
    ws.send(Message::Text(value.to_string().into()))
        .await
        .unwrap();
}

async fn mock_provider(protocol: Protocol) -> (TcpListener, Box<dyn VoiceProviderFactory>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://{}/rt", listener.local_addr().unwrap());
    let factory: Box<dyn VoiceProviderFactory> = match protocol {
        Protocol::Doubao => {
            let mut cfg = DoubaoVoiceConfig::with_api_key("test-secret".into());
            cfg.ws_url = url;
            Box::new(doubao::DoubaoSeedRealtimeFactory::new(cfg))
        }
        Protocol::Qwen => {
            let mut cfg = QwenVoiceConfig::with_api_key("test-secret".into());
            cfg.ws_url = url;
            Box::new(qwen::QwenRealtimeFactory::new(cfg))
        }
    };
    (listener, factory)
}

fn params(opening: Option<&str>) -> VoiceSessionParams {
    VoiceSessionParams {
        instructions: "test".into(),
        tools: tool_definitions(true, true),
        hotwords: vec![],
        greeting: opening.map(str::to_owned),
    }
}

// Stop immediately before the acknowledgement required by each provider.
async fn accept_init(listener: TcpListener, protocol: Protocol) -> Peer {
    let mut ws = tokio_tungstenite::accept_async(listener.accept().await.unwrap().0)
        .await
        .unwrap();
    if protocol == Protocol::Qwen {
        send_json(
            &mut ws,
            json!({"type":"session.created","session":{"id":"s"}}),
        )
        .await;
    }
    let frame = next_json(&mut ws).await;
    match protocol {
        Protocol::Doubao => {
            assert_eq!(frame["type"], "session.create");
            assert!(frame["session"]["tools"][0]["name"].is_string());
        }
        Protocol::Qwen => {
            assert_eq!(frame["type"], "session.update");
            assert!(frame["session"]["tools"][0]["function"]["name"].is_string());
        }
    }
    ws
}

async fn with_session(
    protocol: Protocol,
    opening: Option<&str>,
    check: impl AsyncFnOnce(ProviderHandle, Peer),
) {
    timeout(Duration::from_secs(5), async {
        let (listener, factory) = mock_provider(protocol).await;
        let server = async {
            let mut ws = accept_init(listener, protocol).await;
            let ack = match protocol {
                Protocol::Doubao => json!({"type":"session.created","session":{"id":"s"}}),
                Protocol::Qwen => json!({"type":"session.updated"}),
            };
            send_json(&mut ws, ack).await;
            ws
        };
        let (mut ws, handle) = tokio::join!(server, factory.connect(params(opening)));
        let mut handle = handle.unwrap();
        assert!(
            matches!(handle.event_rx.recv().await, Some(ProviderEvent::Ready{ session_id: Some(id) }) if id == "s")
        );
        if let Some(line) = opening.filter(|s| !s.trim().is_empty()) {
            let frame = next_json(&mut ws).await;
            if protocol == Protocol::Doubao {
                assert_eq!(frame["type"], "speech_text_buffer.commit");
                assert_eq!(frame["text"], line);
            } else {
                let text = frame["item"]["content"][0]["text"].as_str().unwrap();
                assert!(text.contains("verbatim") && text.ends_with(&json!(line).to_string()));
                assert_eq!(next_json(&mut ws).await["type"], "response.create");
            }
        }
        let frame = next_json(&mut ws).await;
        assert_eq!(frame["type"], "input_audio_buffer.append");
        assert_eq!(frame["audio"], BASE64.encode([0; FRAME_BYTES]));
        check(handle, ws).await;
    }).await.unwrap();
}

#[tokio::test]
async fn both_wire_protocols_negotiate_before_the_opening_or_audio() {
    for protocol in PROVIDERS {
        for opening in [Some(r#"你好 "Voice" \ Welcome!"#), None, Some("  ")] {
            with_session(protocol, opening, async |mut handle, mut ws| {
                let kind = match protocol {
                    Protocol::Doubao => "response.output_audio.delta",
                    Protocol::Qwen => "response.audio.delta",
                };
                ws.send(Message::Ping(vec![7].into())).await.unwrap();
                send_json(&mut ws, json!({"type":"response.created"})).await;
                let audio = json!({"type":kind,"delta":"AQI="});
                ws.send(Message::Binary(serde_json::to_vec(&audio).unwrap().into())).await.unwrap();
                send_json(&mut ws, json!({"type":"response.done","response":{"status":"completed"}})).await;
                assert!(matches!(handle.event_rx.recv().await, Some(ProviderEvent::SpeakingStarted)));
                assert!(matches!(handle.event_rx.recv().await, Some(ProviderEvent::AudioOutPcm24k(pcm)) if pcm == [1,2]));
                assert!(matches!(handle.event_rx.recv().await, Some(ProviderEvent::SpeakingDone)));
                handle.shutdown.unwrap().shutdown_and_wait(Duration::from_secs(2)).await;
                while let Some(Ok(m)) = ws.next().await {
                    if m.is_close() {
                        return;
                    }
                }
                panic!("expected clean shutdown");
            }).await;
        }
    }
}

// Silence frames can race a command. Never skip nonzero microphone audio.
async fn next_non_silent(ws: &mut Peer) -> Value {
    let silence = BASE64.encode([0; FRAME_BYTES]);
    loop {
        let frame = next_json(ws).await;
        if frame["type"] != "input_audio_buffer.append" || frame["audio"] != silence {
            return frame;
        }
    }
}

#[tokio::test]
async fn mute_drops_microphone_audio_until_explicit_unmute() {
    use ProviderCommand::*;
    for protocol in PROVIDERS {
        with_session(protocol, None, async |handle, mut ws| {
            let tx = handle.cmd_tx;
            for cmd in [
                Mute,
                Mute,
                SendAudioPcm16k(vec![1; FRAME_BYTES]),
                InjectContext("note".into()),
            ] {
                tx.send(cmd).await.unwrap();
            }
            let (mute, path) = match protocol {
                Protocol::Doubao => ("input_audio_mute.commit", "/items/0/content/0/text"),
                Protocol::Qwen => ("input_audio_buffer.clear", "/item/content/0/text"),
            };
            assert_eq!(next_non_silent(&mut ws).await["type"], mute);
            let note = next_json(&mut ws).await;
            assert_eq!(note["type"], "conversation.item.create");
            assert_eq!(note.pointer(path).unwrap(), "note");

            for cmd in [Unmute, Unmute, SendAudioPcm16k(vec![2; FRAME_BYTES])] {
                tx.send(cmd).await.unwrap();
            }
            if protocol == Protocol::Doubao {
                assert_eq!(
                    next_json(&mut ws).await["type"],
                    "input_audio_unmute.commit"
                );
            }
            let frame = next_non_silent(&mut ws).await;
            assert_eq!(frame["type"], "input_audio_buffer.append");
            assert_eq!(frame["audio"], BASE64.encode([2; FRAME_BYTES]));
        })
        .await;
    }
}

#[tokio::test]
async fn manual_interruption_is_idempotent_and_the_next_turn_can_start() {
    use ProviderCommand::*;
    for protocol in PROVIDERS {
        with_session(protocol, None, async |mut handle, mut ws| {
            let start = json!({"type":"response.created","response":{"id":"a"}});
            send_json(&mut ws, start.clone()).await;
            send_json(&mut ws, start).await;
            assert!(matches!(
                handle.event_rx.recv().await,
                Some(ProviderEvent::SpeakingStarted)
            ));
            for cmd in [
                CancelResponse,
                CancelResponse,
                InjectContext("continue".into()),
            ] {
                handle.cmd_tx.send(cmd).await.unwrap();
            }
            assert_eq!(next_non_silent(&mut ws).await["type"], "response.cancel");
            assert_eq!(
                next_non_silent(&mut ws).await["type"],
                "conversation.item.create"
            );
            assert!(matches!(
                handle.event_rx.recv().await,
                Some(ProviderEvent::SpeakingCanceled)
            ));
            for msg in [
                json!({"type":"response.canceled","response_id":"a"}),
                json!({"type":"response.audio.delta","response_id":"a","delta":"AQI="}),
                json!({"type":"response.created","response":{"id":"b"}}),
            ] {
                send_json(&mut ws, msg).await;
            }
            assert!(matches!(
                handle.event_rx.recv().await,
                Some(ProviderEvent::SpeakingStarted)
            ));
            handle.cmd_tx.send(Close).await.unwrap();
            assert!(matches!(
                handle.event_rx.recv().await,
                Some(ProviderEvent::Closed)
            ));
            assert!(handle.event_rx.recv().await.is_none());
        })
        .await;
    }
}

#[tokio::test]
async fn malformed_frames_and_lost_connections_report_one_error_then_close() {
    for protocol in PROVIDERS {
        for (message, expected) in [
            (
                Some(Message::Text("test-secret".into())),
                Some("Invalid voice provider message."),
            ),
            (None, Some("Voice provider connection lost.")),
            (Some(Message::Close(None)), None),
            (
                Some(Message::Text(
                    json!({"type":"session.closed"}).to_string().into(),
                )),
                None,
            ),
        ] {
            with_session(protocol, None, async move |mut handle, mut ws| {
                if let Some(msg) = message {
                    ws.send(msg).await.unwrap();
                } else {
                    drop(ws);
                }
                if let Some(expected) = expected {
                    assert!(matches!(handle.event_rx.recv().await, Some(ProviderEvent::Error(e)) if e == expected));
                }
                assert!(matches!(handle.event_rx.recv().await, Some(ProviderEvent::Closed)));
                assert!(handle.event_rx.recv().await.is_none());
                assert!(handle.cmd_tx.is_closed());
            }).await;
        }
    }
}

#[tokio::test]
async fn handshake_errors_do_not_expose_upstream_payloads() {
    for protocol in PROVIDERS {
        for (frame, reason) in [
            (
                json!({"type":"error","error":{"message":"API key test-secret rejected"}}),
                "rejected",
            ),
            (json!({"type":"session.closed"}), "disconnected"),
        ] {
            let (listener, factory) = mock_provider(protocol).await;
            let server = async {
                let mut ws = accept_init(listener, protocol).await;
                send_json(&mut ws, frame).await;
            };
            let (_, result) = tokio::join!(server, factory.connect(params(None)));
            let Err(error) = result else {
                panic!("unexpected session")
            };
            let message = format!("{error:#}");
            assert!(message.contains(reason));
            assert!(!message.contains("test-secret"));
        }
    }
}

#[tokio::test]
async fn stalled_handshake_closes_on_cancel_or_timeout() {
    for protocol in PROVIDERS {
        for expire in [true, false] {
            let (listener, factory) = mock_provider(protocol).await;
            let mut connect = factory.connect(params(Some("Welcome!")));
            let mut server = tokio::select! {
                ws = accept_init(listener, protocol) => ws,
                _ = &mut connect => panic!("ready before handshake completed"),
            };
            if expire {
                // Advance only once the real TCP/WebSocket negotiation is complete.
                tokio::time::pause();
                tokio::time::advance(Duration::from_secs(16)).await;
                let Err(err) = (&mut connect).await else {
                    panic!("missing handshake timeout")
                };
                tokio::time::resume();
                assert!(err.to_string().contains("handshake timed out"));
            }
            drop(connect);
            let closed = timeout(Duration::from_secs(2), server.next())
                .await
                .unwrap();
            assert!(matches!(
                closed,
                None | Some(Err(_)) | Some(Ok(Message::Close(_)))
            ));
        }
    }
}

#[test]
fn transcript_variants_and_invalid_audio_do_not_disrupt_a_turn() {
    use ProviderEvent::*;
    for protocol in PROVIDERS {
        let mut stream = Responses::new(protocol, false);
        let user = json!({"type":"conversation.item.input_audio_transcription.completed",
            "item":{"content":[{"transcript":"hello"}]}});
        assert!(matches!(&stream.receive(&user).unwrap()[..],
            [UserTranscript {text, is_final:true, utterance_id:None}] if text=="hello"));
        stream.receive(&json!({"type":"response.created"})).unwrap();
        let kind = match protocol {
            Protocol::Doubao => "response.output_text",
            Protocol::Qwen => "response.audio_transcript",
        };
        for ignored in [
            json!({"type":format!("{kind}.delta"), "delta":""}),
            json!({"type":"response.audio.delta","delta":"!"}),
            json!({"type":"response.audio.delta","delta":""}),
        ] {
            assert!(stream.receive(&ignored).unwrap().is_empty());
        }
        for (suffix, is_final) in [("delta", false), ("done", true)] {
            let frame = json!({"type":format!("{kind}.{suffix}"), "data":{"text":"hello!"}});
            assert!(matches!(&stream.receive(&frame).unwrap()[..],
                [AgentTranscript {text, is_final:final_flag}] if text=="hello!" && *final_flag==is_final));
        }
        for spelling in ["response.canceled", "response.cancelled"] {
            let canceled = json!({"type":spelling});
            assert!(matches!(
                &stream.receive(&canceled).unwrap()[..],
                [SpeakingCanceled]
            ));
            assert!(stream.receive(&canceled).unwrap().is_empty());
            stream.receive(&json!({"type":"response.created"})).unwrap();
        }
    }
}

#[test]
fn doubao_dispatches_streamed_and_batched_tools_once_even_across_turns() {
    let mut stream = Responses::new(Protocol::Doubao, false);
    for msg in [
        json!({"type":"response.created"}),
        json!({"type":"response.function_call_arguments.delta","delta":"orphan"}),
        json!({"type":"response.function_call_arguments.delta","id":"a","arguments":"{"}),
        json!({"type":"response.function_call_arguments.delta","call_id":"a","delta":"}"}),
        json!({"type":"response.function_call_arguments.done"}),
    ] {
        stream.receive(&msg).unwrap();
    }
    let batch = json!({"type":"response.function_call_arguments.done","items":[
        {"id":"a","function":{"name":"read_project_file"}},
        {"id":"b","function":{"name":"search_files","arguments":"{\"query\":\"audio\"}"}},
        {"id":"c"}, {"id":"a","name":"read_project_file"},
    ]});
    let events = stream.receive(&batch).unwrap();
    let [ProviderEvent::ToolCalls(calls)] = &events[..] else {
        panic!("expected one tool batch")
    };
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0].name, "read_project_file");
    assert_eq!(calls[0].arguments, "{}");
    assert_eq!(calls[1].arguments, r#"{"query":"audio"}"#);
    stream.receive(&json!({"type":"response.done"})).unwrap();
    stream.receive(&json!({"type":"response.created"})).unwrap();
    let replay = json!({"type":"response.function_call_arguments.done","calls":batch["items"]});
    assert!(stream.receive(&replay).unwrap().is_empty());
}
