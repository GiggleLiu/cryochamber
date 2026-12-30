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

async fn next_json(ws: &mut WebSocketStream<TcpStream>) -> Value {
    loop {
        let message = ws.next().await.unwrap().unwrap();
        if let Message::Text(text) = message {
            return serde_json::from_str(&text).unwrap();
        }
    }
}

async fn exercise(protocol: Protocol, opening: Option<&str>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://{}/rt", listener.local_addr().unwrap());
    let factory: Box<dyn VoiceProviderFactory> = match protocol {
        Protocol::Doubao => {
            let mut cfg = DoubaoVoiceConfig::with_api_key("test".into());
            cfg.ws_url = url;
            Box::new(doubao::DoubaoSeedRealtimeFactory::new(cfg))
        }
        Protocol::Qwen => {
            let mut cfg = QwenVoiceConfig::with_api_key("test".into());
            cfg.ws_url = url;
            Box::new(qwen::QwenRealtimeFactory::new(cfg))
        }
    };
    let params = VoiceSessionParams {
        instructions: "test".into(),
        tools: tool_definitions(true, true),
        hotwords: vec![],
        greeting: opening.map(str::to_owned),
    };
    let server = async {
        let mut ws = tokio_tungstenite::accept_async(listener.accept().await.unwrap().0)
            .await
            .unwrap();
        if protocol == Protocol::Doubao {
            let frame = next_json(&mut ws).await;
            assert_eq!(frame["type"], "session.create");
            assert!(frame["session"]["tools"][0]["name"].is_string());
        }
        ws.send(Message::Text(
            json!({"type":"session.created","session":{"id":"s"}})
                .to_string()
                .into(),
        ))
        .await
        .unwrap();
        if protocol == Protocol::Qwen {
            let frame = next_json(&mut ws).await;
            assert_eq!(frame["type"], "session.update");
            assert!(frame["session"]["tools"][0]["function"]["name"].is_string());
            ws.send(Message::Text(
                json!({"type":"session.updated"}).to_string().into(),
            ))
            .await
            .unwrap();
        }
        if let Some(line) = opening {
            let frame = next_json(&mut ws).await;
            if protocol == Protocol::Doubao {
                assert_eq!(frame["type"], "speech_text_buffer.commit");
                assert_eq!(frame["text"], line);
            } else {
                let text = frame["item"]["content"][0]["text"].as_str().unwrap();
                assert!(text.contains("verbatim") && text.contains(line));
                assert_eq!(next_json(&mut ws).await["type"], "response.create");
            }
        }
        let frame = next_json(&mut ws).await;
        assert_eq!(frame["type"], "input_audio_buffer.append");
        assert_eq!(
            BASE64.decode(frame["audio"].as_str().unwrap()).unwrap(),
            [0; FRAME_BYTES]
        );
        let kind = if protocol == Protocol::Doubao {
            "response.output_audio.delta"
        } else {
            "response.audio.delta"
        };
        for event in [
            json!({"type":"response.created"}),
            json!({"type":kind,"delta":"AQI="}),
            json!({"type":"response.done","response":{"status":"completed"}}),
        ] {
            ws.send(Message::Text(event.to_string().into()))
                .await
                .unwrap();
        }
        while let Some(Ok(m)) = ws.next().await {
            if m.is_close() {
                return;
            }
        }
        panic!("expected clean shutdown");
    };
    let client = async {
        let mut handle = factory.connect(params).await.unwrap();
        assert!(
            matches!(handle.event_rx.recv().await, Some(ProviderEvent::Ready{ session_id: Some(id) }) if id == "s")
        );
        assert!(matches!(
            handle.event_rx.recv().await,
            Some(ProviderEvent::SpeakingStarted)
        ));
        assert!(
            matches!(handle.event_rx.recv().await, Some(ProviderEvent::AudioOutPcm24k(pcm)) if pcm == [1,2])
        );
        assert!(matches!(
            handle.event_rx.recv().await,
            Some(ProviderEvent::SpeakingDone)
        ));
        handle
            .shutdown
            .unwrap()
            .shutdown_and_wait(Duration::from_secs(2))
            .await;
    };
    timeout(Duration::from_secs(5), async {
        tokio::join!(server, client)
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn both_wire_protocols_negotiate_before_the_opening_or_audio() {
    for protocol in [Protocol::Doubao, Protocol::Qwen] {
        exercise(protocol, Some("Welcome!")).await;
        exercise(protocol, None).await;
    }
}

#[tokio::test]
async fn handshake_errors_do_not_expose_upstream_payloads() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut cfg = QwenVoiceConfig::with_api_key("test-secret".into());
    cfg.ws_url = format!("ws://{}/rt", listener.local_addr().unwrap());
    let factory = qwen::QwenRealtimeFactory::new(cfg);
    let server = async {
        let mut ws = tokio_tungstenite::accept_async(listener.accept().await.unwrap().0)
            .await
            .unwrap();
        let error = json!({"type":"error", "error":{"message":"API key test-secret rejected"}});
        ws.send(Message::Text(error.to_string().into()))
            .await
            .unwrap();
    };
    let client = factory.connect(VoiceSessionParams {
        instructions: String::new(),
        tools: vec![],
        hotwords: vec![],
        greeting: None,
    });
    let (_, result) = tokio::join!(server, client);
    let Err(error) = result else {
        panic!("unexpected session")
    };
    let message = format!("{error:#}");
    assert!(message.contains("rejected"));
    assert!(!message.contains("test-secret"));
}

#[tokio::test]
async fn dropping_the_connect_future_closes_a_stalled_handshake() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut cfg = QwenVoiceConfig::with_api_key("test".into());
    cfg.ws_url = format!("ws://{}/rt", listener.local_addr().unwrap());
    let factory = qwen::QwenRealtimeFactory::new(cfg);
    let mut connect = factory.connect(VoiceSessionParams {
        instructions: String::new(),
        tools: vec![],
        hotwords: vec![],
        greeting: None,
    });
    let mut server = tokio::select! {
        ws = async { tokio_tungstenite::accept_async(listener.accept().await.unwrap().0).await.unwrap() } => ws,
        _ = &mut connect => panic!("ready before session.created"),
    };
    drop(connect);
    let closed = timeout(Duration::from_secs(2), server.next())
        .await
        .unwrap();
    assert!(matches!(
        closed,
        None | Some(Err(_)) | Some(Ok(Message::Close(_)))
    ));
}
