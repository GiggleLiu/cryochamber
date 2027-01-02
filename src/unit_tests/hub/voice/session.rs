use super::*;

fn sample_record() -> CallRecord {
    CallRecord {
        call_id: "call-1".into(),
        chamber_id: "cham-1".into(),
        chamber_dir: PathBuf::from("/tmp/cham"),
        chamber_dir_pin: None,
        chamber_name: "fugu".into(),
        chamber_generation: "gen-1".into(),
        caller: "human".into(),
        started_at: Local::now().naive_local(),
        duration_secs: 0,
        turns: Vec::new(),
        cited_files: Vec::new(),
        cited_urls: Vec::new(),
        created_todos: Vec::new(),
        call_request_id: None,
        call_request_subject: None,
    }
}

#[test]
fn voice_instructions_and_greeting_differentiate_owner_and_guest() {
    let owner_inst =
        build_voice_instructions("fugu", "human", true, true, "BRIEF", None, &[], None);
    assert!(owner_inst.contains("add_todo"));
    assert!(owner_inst.contains("cryo-agent call"));
    assert!(owner_inst.contains("Front Desk vs Background Engineer"));
    assert!(owner_inst.contains("NEVER say you queued"));
    assert!(owner_inst.contains("never search a bare short project name like \"fugu\""));

    let collab_inst =
        build_voice_instructions("fugu", "alice", false, true, "BRIEF", None, &[], None);
    assert!(collab_inst.contains("add_todo"));
    assert!(collab_inst.contains("NEVER say you queued"));
    assert!(!collab_inst.contains("cryo-agent call"));
    assert!(collab_inst.contains("never search a bare short project name like \"fugu\""));

    let visitor_inst =
        build_voice_instructions("fugu", "bob", false, false, "BRIEF", None, &[], None);
    assert!(visitor_inst.contains("read-only discuss link"));
    assert!(!visitor_inst.contains("cryo-agent call"));

    let owner_greeting =
        build_voice_greeting(&Default::default(), &[], "fugu", true, None).unwrap();
    assert!(owner_greeting.contains("fugu 房间"));
    assert!(!owner_greeting.contains("想了解哪部分技术细节"));

    let guest_greeting =
        build_voice_greeting(&Default::default(), &[], "fugu", false, None).unwrap();
    assert!(guest_greeting.contains("想了解哪部分技术细节"));
}

#[test]
fn opening_templates_keep_call_scopes_separate_and_do_not_expand_data() {
    let cfg: crate::hub::voice::config::VoiceConfig = toml::from_str(
        r#"
        [opening]
        inbound = "Welcome to {chamber}!"
        owner = "  "
        outbound = "{chamber} / {subject} / {brief}"
    "#,
    )
    .unwrap();
    let opening = &cfg.opening;
    assert_eq!(build_voice_greeting(opening, &[], "fugu", true, None), None);
    assert_eq!(
        build_voice_greeting(opening, &[], "fugu", false, None).unwrap(),
        "Welcome to fugu!"
    );
    let req = serde_json::from_value(serde_json::json!({
        "id": "call", "subject": "{brief}", "brief": "你好 {chamber}",
        "status": "ringing", "created_at": "", "expires_at": ""
    }))
    .unwrap();
    assert_eq!(
        build_voice_greeting(opening, &[], "{subject}", true, Some(&req)).unwrap(),
        "{subject} / {brief} / 你好 {chamber}"
    );

    let mut overrides = cfg.opening;
    overrides.owner = None;
    overrides.guest = Some("Hello {chamber} {unknown}!".into());
    overrides.outbound = Some(String::new());
    assert_eq!(
        build_voice_greeting(&overrides, &[], "fugu", true, None).unwrap(),
        "Welcome to fugu!"
    );
    assert_eq!(
        build_voice_greeting(&overrides, &[], "fugu", false, None).unwrap(),
        "Hello fugu {unknown}!"
    );
    assert_eq!(
        build_voice_greeting(&overrides, &[], "fugu", true, Some(&req)),
        None
    );
}

#[test]
fn language_aware_greetings_and_mid_call_switch_instructions() {
    let en_langs = vec!["en".to_string()];
    let zh_en_langs = vec!["zh".to_string(), "en".to_string()];

    // English voice agent uses natural English default openings when unconfigured.
    let en_owner = build_voice_greeting(&Default::default(), &en_langs, "alpha", true, None)
        .expect("english owner greeting");
    assert!(en_owner.contains("alpha room"));
    assert!(!en_owner.contains("你好"));

    let en_guest = build_voice_greeting(&Default::default(), &en_langs, "alpha", false, None)
        .expect("english guest greeting");
    assert!(en_guest.contains("voice assistant for alpha"));

    // Chinese-primary bilingual agent preserves Chinese default opening.
    let zh_owner = build_voice_greeting(&Default::default(), &zh_en_langs, "alpha", true, None)
        .expect("chinese owner greeting");
    assert!(zh_owner.contains("你好"));

    // Per-agent opening overrides top-level opening while inheriting unset slots.
    let base = crate::hub::voice::config::OpeningConfig {
        inbound: Some("Base inbound {chamber}".into()),
        outbound: Some("Base outbound {subject}".into()),
        ..Default::default()
    };
    let agent = crate::hub::voice::config::OpeningConfig {
        owner: Some("".into()),
        ..Default::default()
    };
    let merged = agent.merged_over(&base);
    assert_eq!(
        build_voice_greeting(&merged, &en_langs, "alpha", true, None),
        None
    );
    assert_eq!(
        build_voice_greeting(&merged, &en_langs, "alpha", false, None).as_deref(),
        Some("Base inbound alpha")
    );

    // Instructions include configured language guidance and prior mid-call turns.
    let switched_inst = build_voice_instructions(
        "alpha",
        "human",
        true,
        true,
        "BRIEF",
        None,
        &en_langs,
        Some("human: Let's discuss tests\nAgent: Sure, checking Cargo.toml."),
    );
    assert!(switched_inst.contains("Configured voice agent language(s): en"));
    assert!(switched_inst.contains("LIVE CALL CONTEXT & NOTES"));
    assert!(switched_inst.contains("Let's discuss tests"));
}

#[test]
fn format_prior_call_context_retains_newest_turns_and_committed_actions() {
    let now = Local::now().naive_local();
    let mut turns = Vec::new();
    for i in 0..12 {
        turns.push(TranscriptTurn {
            speaker: if i % 2 == 0 {
                "human".into()
            } else {
                "Agent".into()
            },
            text: format!("turn-{i:02}: {}", "x".repeat(480)),
            timestamp: now,
        });
    }
    turns.push(TranscriptTurn {
        speaker: "human".into(),
        text: "LATEST_CALLER_QUESTION_BEFORE_SWITCH".into(),
        timestamp: now,
    });
    let actions =
        vec!["[add_todo]: TODO #7 (now) — Added TODO #7 and woke the chamber agent.".to_string()];

    let ctx = format_prior_call_context(&turns, &actions).expect("context");
    assert!(ctx.chars().count() <= MAX_SWITCH_CONTEXT_CHARS);
    assert!(
        ctx.contains("LATEST_CALLER_QUESTION_BEFORE_SWITCH"),
        "truncation must retain the newest turn right before switching"
    );
    assert!(
        !ctx.contains("turn-00:"),
        "oldest turns must be dropped first when exceeding budget"
    );
    assert!(
        ctx.contains("TODO #7"),
        "committed mutating actions must be preserved in handoff context"
    );
    // Live notes & background updates stay isolated from committed actions and
    // survive archival transcript overflow inside `<live_notes_data>`.
    let mut notes = std::collections::VecDeque::new();
    notes.push_back("[Caller note]: Benchmark ab_initio_Sr FAIL".to_string());
    notes.push_back("[Background chamber agent update from worker]: tests passed".to_string());
    let with_notes = format_call_context(&turns, &actions, &notes).expect("context with notes");
    assert!(with_notes.chars().count() <= MAX_SWITCH_CONTEXT_CHARS);
    assert!(with_notes.contains("<live_notes_data>"));
    assert!(with_notes.contains("Benchmark ab_initio_Sr FAIL"));
    assert!(with_notes.contains("TODO #7"));
    assert!(with_notes.contains("LATEST_CALLER_QUESTION_BEFORE_SWITCH"));
    // Remaining turns stay in chronological order (older retained turn precedes newest turn).
    let idx_prev = ctx.find("turn-11:").expect("turn-11 retained");
    let idx_latest = ctx
        .find("LATEST_CALLER_QUESTION_BEFORE_SWITCH")
        .expect("latest retained");
    assert!(idx_prev < idx_latest);
}

#[test]
fn pending_user_transcript_flushes_deltas_without_duplicating_late_final() {
    let mut record = sample_record();
    let mut chars = 0usize;
    let mut pending = PendingUserTranscript::default();

    // Cumulative deltas, then tool call arrives before `is_final: true`.
    pending.on_delta(&mut record, &mut chars, "human", "最近 fugu", None);
    pending.on_delta(
        &mut record,
        &mut chars,
        "human",
        "最近 fugu 有什么进展",
        None,
    );
    assert!(pending.flush_if_pending(&mut record, &mut chars, "human".into()));
    assert_eq!(record.turns.len(), 1);
    assert_eq!(record.turns[0].text, "最近 fugu 有什么进展");

    // Even if one more refining delta arrives before `completed` (exact
    // Doubao ToolCalls -> delta -> completed sequence), `completed` must
    // still refine turn 0 in-place without duplicating it.
    pending.on_delta(
        &mut record,
        &mut chars,
        "human",
        "最近 fugu 有什么进展呀",
        None,
    );
    assert!(pending.on_final(
        &mut record,
        &mut chars,
        "human".into(),
        "最近 fugu 有什么进展？",
        None,
    ));
    assert_eq!(record.turns.len(), 1);
    assert_eq!(record.turns[0].text, "最近 fugu 有什么进展？");
    assert_eq!(chars, "最近 fugu 有什么进展？".chars().count());

    // Agent finishes speaking; next user turn appends cleanly.
    pending.on_agent_turn_finished();
    pending.on_delta(&mut record, &mut chars, "human", "一分钟后给我打电话", None);
    assert!(pending.on_final(
        &mut record,
        &mut chars,
        "human".into(),
        "一分钟后给我打电话。",
        None,
    ));
    assert_eq!(record.turns.len(), 2);
    assert_eq!(record.turns[1].text, "一分钟后给我打电话。");
}

#[test]
fn pending_user_transcript_flushes_delta_only_utterance_at_teardown() {
    let mut record = sample_record();
    let mut chars = 0usize;
    let mut pending = PendingUserTranscript::default();

    pending.on_delta(
        &mut record,
        &mut chars,
        "human",
        "帮我查一下 main 分支",
        None,
    );
    assert!(pending.flush_if_pending(&mut record, &mut chars, "human".into()));
    assert_eq!(record.turns.len(), 1);
    assert_eq!(record.turns[0].text, "帮我查一下 main 分支");
    // Second flush is a no-op.
    assert!(!pending.flush_if_pending(&mut record, &mut chars, "human".into()));
}

#[test]
fn pending_user_transcript_refines_late_final_arriving_after_speaking_done() {
    let mut record = sample_record();
    let mut chars = 0usize;
    let mut pending = PendingUserTranscript::default();

    // Exact production race: fast Doubao response finishes (`SpeakingDone`)
    // BEFORE `input_audio_transcription.completed` arrives with a digit/word refinement.
    pending.on_delta(
        &mut record,
        &mut chars,
        "human",
        "而是和2价原子，对吧？OK",
        None,
    );
    assert!(pending.on_speaking_started(&mut record, &mut chars, "human".into()));
    push_turn(
        &mut record,
        &mut chars,
        "Agent".into(),
        "那你要不要我直接跑一条二价Sr的MQDT示例？",
    );
    pending.on_agent_turn_finished();

    assert!(pending.on_final(
        &mut record,
        &mut chars,
        "human".into(),
        "是是核二价原子，对吧？OK。",
        None,
    ));
    assert_eq!(record.turns.len(), 2);
    assert_eq!(record.turns[0].text, "是是核二价原子，对吧？OK。");
    assert_eq!(record.turns[1].speaker, "Agent");

    // A genuinely new single-shot turn right after is still appended cleanly.
    assert!(pending.on_final(
        &mut record,
        &mut chars,
        "human".into(),
        "好，跑一下吧。",
        None,
    ));
    assert_eq!(record.turns.len(), 3);
    assert_eq!(record.turns[2].text, "好，跑一下吧。");
}

#[test]
fn pending_user_transcript_preserves_distinct_finals_and_handles_substantive_refinements() {
    // P0-1: Unidentified already-finalized caller utterances MUST NEVER be
    // overwritten by a shorter suffix utterance.
    let mut record = sample_record();
    let mut chars = 0usize;
    let mut pending = PendingUserTranscript::default();
    assert!(pending.on_final(
        &mut record,
        &mut chars,
        "human".into(),
        "Do not deploy.",
        None
    ));
    assert!(pending.on_final(&mut record, &mut chars, "human".into(), "Deploy!", None));
    assert_eq!(record.turns.len(), 2);
    assert_eq!(record.turns[0].text, "Do not deploy.");
    assert_eq!(record.turns[1].text, "Deploy!");

    // P0-2a: Provisional "Do not deploy to prod" -> Agent reply -> listening ->
    // "Deploy to prod!" within 4 s must NOT overwrite Turn 0.
    let mut record_dnd = sample_record();
    let mut chars_dnd = 0usize;
    let mut pending_dnd = PendingUserTranscript::default();
    pending_dnd.on_delta(
        &mut record_dnd,
        &mut chars_dnd,
        "human",
        "Do not deploy to prod",
        None,
    );
    assert!(pending_dnd.on_speaking_started(&mut record_dnd, &mut chars_dnd, "human".into()));
    push_turn(
        &mut record_dnd,
        &mut chars_dnd,
        "Agent".into(),
        "Holding off.",
    );
    pending_dnd.on_agent_turn_finished();
    assert!(pending_dnd.on_final(
        &mut record_dnd,
        &mut chars_dnd,
        "human".into(),
        "Deploy to prod!",
        None
    ));
    assert_eq!(record_dnd.turns.len(), 3);
    assert_eq!(record_dnd.turns[0].text, "Do not deploy to prod");
    assert_eq!(record_dnd.turns[2].text, "Deploy to prod!");

    // P1: Negation flip ("Do not deploy to prod" -> reply -> "Do deploy to prod!")
    // must NEVER overwrite Turn 0 despite high character overlap.
    let mut record_flip = sample_record();
    let mut chars_flip = 0usize;
    let mut pending_flip = PendingUserTranscript::default();
    pending_flip.on_delta(
        &mut record_flip,
        &mut chars_flip,
        "human",
        "Do not deploy to prod",
        None,
    );
    assert!(pending_flip.on_speaking_started(&mut record_flip, &mut chars_flip, "human".into()));
    push_turn(
        &mut record_flip,
        &mut chars_flip,
        "Agent".into(),
        "Holding off.",
    );
    pending_flip.on_agent_turn_finished();
    assert!(pending_flip.on_final(
        &mut record_flip,
        &mut chars_flip,
        "human".into(),
        "Do deploy to prod!",
        None
    ));
    assert_eq!(record_flip.turns.len(), 3);
    assert_eq!(record_flip.turns[0].text, "Do not deploy to prod");
    assert_eq!(record_flip.turns[2].text, "Do deploy to prod!");

    // Negation contraction flip (`mustn't` -> `must`) rejected, while
    // polarity-preserving contraction (`Do not deploy` -> `Don't deploy`) accepted.
    assert!(!is_likely_asr_revision(
        "You mustn't deploy to prod",
        "You must deploy to prod!",
        true
    ));
    assert!(is_likely_asr_revision(
        "Do not deploy",
        "Don't deploy",
        true
    ));

    // P0-2b: Barge-in negation ("Do not deploy" -> SpeakingStarted -> partial
    // "Deploy!" -> SpeakingCanceled -> final "Deploy!") must NOT overwrite Turn 0.
    let mut record_barge_neg = sample_record();
    let mut chars_barge_neg = 0usize;
    let mut pending_barge_neg = PendingUserTranscript::default();
    pending_barge_neg.on_delta(
        &mut record_barge_neg,
        &mut chars_barge_neg,
        "human",
        "Do not deploy",
        None,
    );
    assert!(pending_barge_neg.on_speaking_started(
        &mut record_barge_neg,
        &mut chars_barge_neg,
        "human".into()
    ));
    pending_barge_neg.on_delta(
        &mut record_barge_neg,
        &mut chars_barge_neg,
        "human",
        "Deploy!",
        None,
    );
    pending_barge_neg.on_agent_turn_finished();
    assert!(pending_barge_neg.on_final(
        &mut record_barge_neg,
        &mut chars_barge_neg,
        "human".into(),
        "Deploy!",
        None,
    ));
    assert_eq!(record_barge_neg.turns.len(), 2);
    assert_eq!(record_barge_neg.turns[0].text, "Do not deploy");
    assert_eq!(record_barge_neg.turns[1].text, "Deploy!");

    // P1: Interleaved out-of-order finals (`A partial -> B partial -> B final -> A final`)
    // must preserve `[A, B]` arrival chronology matching the Console.
    let mut record_order = sample_record();
    let mut chars_order = 0usize;
    let mut pending_order = PendingUserTranscript::default();
    pending_order.on_delta(
        &mut record_order,
        &mut chars_order,
        "human",
        "Deploy",
        Some("A"),
    );
    pending_order.on_delta(
        &mut record_order,
        &mut chars_order,
        "human",
        "Cancel that",
        Some("B"),
    );
    assert!(pending_order.on_final(
        &mut record_order,
        &mut chars_order,
        "human".into(),
        "Cancel that.",
        Some("B"),
    ));
    assert!(pending_order.on_final(
        &mut record_order,
        &mut chars_order,
        "human".into(),
        "Deploy.",
        Some("A"),
    ));
    assert_eq!(record_order.turns.len(), 2);
    assert_eq!(record_order.turns[0].text, "Deploy.");
    assert_eq!(record_order.turns[1].text, "Cancel that.");

    // P1: Final-only utterance B arriving while A only has a partial (`A partial -> B final -> A final`)
    // must still preserve `[A, B]` chronology.
    let mut record_order2 = sample_record();
    let mut chars_order2 = 0usize;
    let mut pending_order2 = PendingUserTranscript::default();
    pending_order2.on_delta(
        &mut record_order2,
        &mut chars_order2,
        "human",
        "Deploy",
        Some("A"),
    );
    assert!(pending_order2.on_final(
        &mut record_order2,
        &mut chars_order2,
        "human".into(),
        "Cancel that.",
        Some("B"),
    ));
    assert!(pending_order2.on_final(
        &mut record_order2,
        &mut chars_order2,
        "human".into(),
        "Deploy.",
        Some("A"),
    ));
    assert_eq!(record_order2.turns.len(), 2);
    assert_eq!(record_order2.turns[0].text, "Deploy.");
    assert_eq!(record_order2.turns[1].text, "Cancel that.");

    // Mixed identified + unidentified: `A partial -> unidentified B final -> A final` -> `[A, B]`.
    let mut record_order3 = sample_record();
    let mut chars_order3 = 0usize;
    let mut pending_order3 = PendingUserTranscript::default();
    pending_order3.on_delta(
        &mut record_order3,
        &mut chars_order3,
        "human",
        "Deploy to prod",
        Some("A"),
    );
    assert!(pending_order3.on_final(
        &mut record_order3,
        &mut chars_order3,
        "human".into(),
        "Cancel that.",
        None,
    ));
    assert!(pending_order3.on_final(
        &mut record_order3,
        &mut chars_order3,
        "human".into(),
        "Deploy to prod.",
        Some("A"),
    ));
    assert_eq!(record_order3.turns.len(), 2);
    assert_eq!(record_order3.turns[0].text, "Deploy to prod.");
    assert_eq!(record_order3.turns[1].text, "Cancel that.");

    // Mixed unidentified + identified: `unidentified partial -> B final -> unidentified final` -> `[A, B]`.
    let mut record_order4 = sample_record();
    let mut chars_order4 = 0usize;
    let mut pending_order4 = PendingUserTranscript::default();
    pending_order4.on_delta(
        &mut record_order4,
        &mut chars_order4,
        "human",
        "Deploy to prod",
        None,
    );
    assert!(pending_order4.on_final(
        &mut record_order4,
        &mut chars_order4,
        "human".into(),
        "Cancel that.",
        Some("B"),
    ));
    assert!(pending_order4.on_final(
        &mut record_order4,
        &mut chars_order4,
        "human".into(),
        "Deploy to prod.",
        None,
    ));
    assert_eq!(record_order4.turns.len(), 2);
    assert_eq!(record_order4.turns[0].text, "Deploy to prod.");
    assert_eq!(record_order4.turns[1].text, "Cancel that.");

    // Mixed-ID in-order finals AND out-of-order finals AND proactive flush
    // must all preserve `[A, B]` arrival chronology across `(Some("A"), None)`
    // and `(None, Some("B"))`.
    for (id_a, id_b) in [(Some("A"), None), (None, Some("B"))] {
        // In-order finals: `A partial -> B partial -> A final -> B final`.
        let mut rec_in = sample_record();
        let mut ch_in = 0usize;
        let mut p_in = PendingUserTranscript::default();
        p_in.on_delta(&mut rec_in, &mut ch_in, "human", "Deploy to prod", id_a);
        p_in.on_delta(&mut rec_in, &mut ch_in, "human", "Cancel that", id_b);
        assert!(p_in.on_final(
            &mut rec_in,
            &mut ch_in,
            "human".into(),
            "Deploy to prod.",
            id_a
        ));
        assert!(p_in.on_final(
            &mut rec_in,
            &mut ch_in,
            "human".into(),
            "Cancel that.",
            id_b
        ));
        assert_eq!(rec_in.turns.len(), 2);
        assert_eq!(rec_in.turns[0].text, "Deploy to prod.");
        assert_eq!(rec_in.turns[1].text, "Cancel that.");

        // Out-of-order finals: `A partial -> B partial -> B final -> A final`.
        let mut rec_out = sample_record();
        let mut ch_out = 0usize;
        let mut p_out = PendingUserTranscript::default();
        p_out.on_delta(&mut rec_out, &mut ch_out, "human", "Deploy to prod", id_a);
        p_out.on_delta(&mut rec_out, &mut ch_out, "human", "Cancel that", id_b);
        assert!(p_out.on_final(
            &mut rec_out,
            &mut ch_out,
            "human".into(),
            "Cancel that.",
            id_b
        ));
        assert!(p_out.on_final(
            &mut rec_out,
            &mut ch_out,
            "human".into(),
            "Deploy to prod.",
            id_a
        ));
        assert_eq!(rec_out.turns.len(), 2);
        assert_eq!(rec_out.turns[0].text, "Deploy to prod.");
        assert_eq!(rec_out.turns[1].text, "Cancel that.");

        // Proactive flush (`flush_if_pending`): `A partial -> B partial -> flush`.
        let mut rec_fl = sample_record();
        let mut ch_fl = 0usize;
        let mut p_fl = PendingUserTranscript::default();
        p_fl.on_delta(&mut rec_fl, &mut ch_fl, "human", "Deploy to prod", id_a);
        p_fl.on_delta(&mut rec_fl, &mut ch_fl, "human", "Cancel that", id_b);
        assert!(p_fl.flush_if_pending(&mut rec_fl, &mut ch_fl, "human".into()));
        assert_eq!(rec_fl.turns.len(), 2);
        assert_eq!(rec_fl.turns[0].text, "Deploy to prod");
        assert_eq!(rec_fl.turns[1].text, "Cancel that");
    }

    // Delayed Turn-0 final arriving AFTER a barge-in cancellation final must
    // refine Turn 0 in place rather than replaying after the cancellation.
    let mut rec_cancel = sample_record();
    let mut ch_cancel = 0usize;
    let mut p_cancel = PendingUserTranscript::default();
    p_cancel.on_delta(
        &mut rec_cancel,
        &mut ch_cancel,
        "human",
        "Deploy to prod",
        None,
    );
    assert!(p_cancel.on_speaking_started(&mut rec_cancel, &mut ch_cancel, "human".into()));
    p_cancel.on_delta(
        &mut rec_cancel,
        &mut ch_cancel,
        "human",
        "Cancel that",
        None,
    );
    p_cancel.on_agent_turn_finished();
    assert!(p_cancel.on_final(
        &mut rec_cancel,
        &mut ch_cancel,
        "human".into(),
        "Cancel that.",
        None
    ));
    assert!(p_cancel.on_final(
        &mut rec_cancel,
        &mut ch_cancel,
        "human".into(),
        "Deploy to prod.",
        None
    ));
    assert_eq!(rec_cancel.turns.len(), 2);
    assert_eq!(rec_cancel.turns[0].text, "Deploy to prod.");
    assert_eq!(rec_cancel.turns[1].text, "Cancel that.");

    // Final-only barge-in while Turn 0 is locked on speaking, followed by Turn 0's delayed final.
    let mut rec_cancel2 = sample_record();
    let mut ch_cancel2 = 0usize;
    let mut p_cancel2 = PendingUserTranscript::default();
    p_cancel2.on_delta(
        &mut rec_cancel2,
        &mut ch_cancel2,
        "human",
        "Deploy to prod",
        None,
    );
    assert!(p_cancel2.on_speaking_started(&mut rec_cancel2, &mut ch_cancel2, "human".into()));
    assert!(p_cancel2.on_final(
        &mut rec_cancel2,
        &mut ch_cancel2,
        "human".into(),
        "Cancel that.",
        None
    ));
    p_cancel2.on_agent_turn_finished();
    assert!(p_cancel2.on_final(
        &mut rec_cancel2,
        &mut ch_cancel2,
        "human".into(),
        "Deploy to prod.",
        None
    ));
    assert_eq!(rec_cancel2.turns.len(), 2);
    assert_eq!(rec_cancel2.turns[0].text, "Deploy to prod.");
    assert_eq!(rec_cancel2.turns[1].text, "Cancel that.");

    // Reverse order: Turn 0 delayed final arrives before barge-in final.
    let mut rec_cancel3 = sample_record();
    let mut ch_cancel3 = 0usize;
    let mut p_cancel3 = PendingUserTranscript::default();
    p_cancel3.on_delta(
        &mut rec_cancel3,
        &mut ch_cancel3,
        "human",
        "Deploy to prod",
        None,
    );
    assert!(p_cancel3.on_speaking_started(&mut rec_cancel3, &mut ch_cancel3, "human".into()));
    p_cancel3.on_delta(
        &mut rec_cancel3,
        &mut ch_cancel3,
        "human",
        "Cancel that",
        None,
    );
    p_cancel3.on_agent_turn_finished();
    assert!(p_cancel3.on_final(
        &mut rec_cancel3,
        &mut ch_cancel3,
        "human".into(),
        "Deploy to prod.",
        None
    ));
    assert!(p_cancel3.on_final(
        &mut rec_cancel3,
        &mut ch_cancel3,
        "human".into(),
        "Cancel that.",
        None
    ));
    assert_eq!(rec_cancel3.turns.len(), 2);
    assert_eq!(rec_cancel3.turns[0].text, "Deploy to prod.");
    assert_eq!(rec_cancel3.turns[1].text, "Cancel that.");

    // Action-verb substitution, dotted version distinctions, and CJK polarity
    // flips/swaps must all be rejected in strict mode.
    assert!(!is_likely_asr_revision(
        "Start automatic deployment",
        "Stop automatic deployment",
        true
    ));
    assert!(!is_likely_asr_revision(
        "Enable automatic deployment",
        "Disable automatic deployment",
        true
    ));
    assert!(!is_likely_asr_revision("Deploy v1.2", "Deploy v12", true));
    assert!(!is_likely_asr_revision(
        "启用生产环境自动部署",
        "停用生产环境自动部署",
        true
    ));
    assert!(!is_likely_asr_revision(
        "开启测试环境，关闭生产环境",
        "关闭测试环境，开启生产环境",
        true
    ));
    assert!(!is_likely_asr_revision(
        "开启测试环境的自动部署，关闭生产环境的自动部署",
        "开启生产环境的自动部署，关闭测试环境的自动部署",
        true
    ));
    assert!(!is_likely_asr_revision(
        "部署到测试环境的自动化流水线",
        "部署到生产环境的自动化流水线",
        true
    ));
    assert!(!is_likely_asr_revision(
        "请把前门打开然后把后门关闭",
        "请把后门打开然后把前门关闭",
        true
    ));
    assert!(!is_likely_asr_revision(
        "开启自动生产环境部署流程",
        "关闭自动生产环境部署流程",
        true
    ));
    assert!(is_likely_asr_revision(
        "而是和2价原子，对吧？OK",
        "是是核二价原子，对吧？OK。",
        true
    ));

    // Proactive pre-speech flush (e.g. pasted note) during a barge-in must
    // NOT let `SpeakingCanceled` clobber Turn 0's `late_final_turn_idx`, AND
    // a delayed Turn 0 *delta* arriving afterwards must refine Turn 0 rather
    // than overwriting the pre-speech flushed cancellation.
    let mut rec_note_barge = sample_record();
    let mut ch_note_barge = 0usize;
    let mut p_note_barge = PendingUserTranscript::default();
    p_note_barge.on_delta(
        &mut rec_note_barge,
        &mut ch_note_barge,
        "human",
        "Deploy to prod",
        None,
    );
    assert!(p_note_barge.on_speaking_started(
        &mut rec_note_barge,
        &mut ch_note_barge,
        "human".into()
    ));
    p_note_barge.on_delta(
        &mut rec_note_barge,
        &mut ch_note_barge,
        "human",
        "Cancel that",
        None,
    );
    assert!(p_note_barge.flush_if_pending(&mut rec_note_barge, &mut ch_note_barge, "human".into()));
    push_turn(
        &mut rec_note_barge,
        &mut ch_note_barge,
        "human".into(),
        "[note: hold]",
    );
    p_note_barge.on_agent_turn_finished();
    p_note_barge.on_delta(
        &mut rec_note_barge,
        &mut ch_note_barge,
        "human",
        "Deploy to prod!",
        None,
    );
    assert_eq!(rec_note_barge.turns[0].text, "Deploy to prod!");
    assert_eq!(rec_note_barge.turns[1].text, "Cancel that");
    assert!(p_note_barge.on_final(
        &mut rec_note_barge,
        &mut ch_note_barge,
        "human".into(),
        "Deploy to prod.",
        None
    ));
    assert!(p_note_barge.on_final(
        &mut rec_note_barge,
        &mut ch_note_barge,
        "human".into(),
        "Cancel that.",
        None
    ));
    assert_eq!(rec_note_barge.turns.len(), 3);
    assert_eq!(rec_note_barge.turns[0].text, "Deploy to prod.");
    assert_eq!(rec_note_barge.turns[1].text, "Cancel that.");
    assert_eq!(rec_note_barge.turns[2].text, "[note: hold]");

    // Multi-step intermediate ASR partial stepping stones ("改为测试" ->
    // "好的。" -> partial "改为" -> final "改为生产", and 1-char "改为甲" ->
    // partial "改为" -> final "改为乙") must NEVER overwrite Turn 0 or drift
    // its immutable baseline.
    for (turn0, mid, turn2) in [
        (
            "请把默认部署环境改为测试",
            "请把默认部署环境改为",
            "请把默认部署环境改为生产",
        ),
        (
            "请把默认部署环境改为甲",
            "请把默认部署环境改为",
            "请把默认部署环境改为乙",
        ),
    ] {
        let mut rec_step = sample_record();
        let mut ch_step = 0usize;
        let mut p_step = PendingUserTranscript::default();
        p_step.on_delta(&mut rec_step, &mut ch_step, "human", turn0, None);
        assert!(p_step.on_speaking_started(&mut rec_step, &mut ch_step, "human".into()));
        push_turn(&mut rec_step, &mut ch_step, "agent".into(), "好的。");
        p_step.on_agent_turn_finished();
        p_step.on_delta(&mut rec_step, &mut ch_step, "human", mid, None);
        assert!(p_step.on_final(&mut rec_step, &mut ch_step, "human".into(), turn2, None));
        assert_eq!(rec_step.turns.len(), 3);
        assert_eq!(rec_step.turns[0].text, turn0);
        assert_eq!(rec_step.turns[1].text, "好的。");
        assert_eq!(rec_step.turns[2].text, turn2);
    }

    // Interleaved pasted note flushing Turn 2 partial must still preserve
    // Turn 2 priority while retaining the exact-normalized Turn 0 exception.
    let mut rec_note_turn2 = sample_record();
    let mut ch_note_turn2 = 0usize;
    let mut p_note_turn2 = PendingUserTranscript::default();
    p_note_turn2.on_delta(
        &mut rec_note_turn2,
        &mut ch_note_turn2,
        "human",
        "请把默认部署环境改为甲",
        None,
    );
    assert!(p_note_turn2.on_speaking_started(
        &mut rec_note_turn2,
        &mut ch_note_turn2,
        "human".into()
    ));
    push_turn(
        &mut rec_note_turn2,
        &mut ch_note_turn2,
        "agent".into(),
        "好的。",
    );
    p_note_turn2.on_agent_turn_finished();
    p_note_turn2.on_delta(
        &mut rec_note_turn2,
        &mut ch_note_turn2,
        "human",
        "请把默认部署环境改",
        None,
    );
    assert!(p_note_turn2.flush_if_pending(&mut rec_note_turn2, &mut ch_note_turn2, "human".into()));
    push_turn(
        &mut rec_note_turn2,
        &mut ch_note_turn2,
        "human".into(),
        "Cargo.toml",
    );
    // Exact-normalized Turn 0 delayed final still refines Turn 0 in place:
    assert!(p_note_turn2.on_final(
        &mut rec_note_turn2,
        &mut ch_note_turn2,
        "human".into(),
        "请把默认部署环境改为甲。",
        None
    ));
    // Turn 2 final updates Turn 2 (never Turn 0):
    assert!(p_note_turn2.on_final(
        &mut rec_note_turn2,
        &mut ch_note_turn2,
        "human".into(),
        "请把默认部署环境改为乙",
        None
    ));
    assert_eq!(rec_note_turn2.turns.len(), 4);
    assert_eq!(rec_note_turn2.turns[0].text, "请把默认部署环境改为甲。");
    assert_eq!(rec_note_turn2.turns[1].text, "好的。");
    assert_eq!(rec_note_turn2.turns[2].text, "请把默认部署环境改为乙");
    assert_eq!(rec_note_turn2.turns[3].text, "Cargo.toml");

    // Also verify Turn 2 final arriving WITHOUT an exact Turn 0 final:
    let mut rec_note_turn2_only = sample_record();
    let mut ch_note_turn2_only = 0usize;
    let mut p_note_turn2_only = PendingUserTranscript::default();
    p_note_turn2_only.on_delta(
        &mut rec_note_turn2_only,
        &mut ch_note_turn2_only,
        "human",
        "请把默认部署环境改为甲",
        None,
    );
    assert!(p_note_turn2_only.on_speaking_started(
        &mut rec_note_turn2_only,
        &mut ch_note_turn2_only,
        "human".into()
    ));
    push_turn(
        &mut rec_note_turn2_only,
        &mut ch_note_turn2_only,
        "agent".into(),
        "好的。",
    );
    p_note_turn2_only.on_agent_turn_finished();
    p_note_turn2_only.on_delta(
        &mut rec_note_turn2_only,
        &mut ch_note_turn2_only,
        "human",
        "请把默认部署环境改",
        None,
    );
    assert!(p_note_turn2_only.flush_if_pending(
        &mut rec_note_turn2_only,
        &mut ch_note_turn2_only,
        "human".into()
    ));
    push_turn(
        &mut rec_note_turn2_only,
        &mut ch_note_turn2_only,
        "human".into(),
        "Cargo.toml",
    );
    assert!(p_note_turn2_only.on_final(
        &mut rec_note_turn2_only,
        &mut ch_note_turn2_only,
        "human".into(),
        "请把默认部署环境改为乙",
        None
    ));
    assert_eq!(rec_note_turn2_only.turns.len(), 4);
    assert_eq!(rec_note_turn2_only.turns[0].text, "请把默认部署环境改为甲");
    assert_eq!(rec_note_turn2_only.turns[1].text, "好的。");
    assert_eq!(rec_note_turn2_only.turns[2].text, "请把默认部署环境改为乙");
    assert_eq!(rec_note_turn2_only.turns[3].text, "Cargo.toml");

    // During active speech (`flushed_locked_on_speaking`), multi-step partial
    // truncation + replacement must also preserve Turn 0 against its
    // immutable `flushed_baseline`.
    let mut rec_spk_step = sample_record();
    let mut ch_spk_step = 0usize;
    let mut p_spk_step = PendingUserTranscript::default();
    p_spk_step.on_delta(
        &mut rec_spk_step,
        &mut ch_spk_step,
        "human",
        "请把默认部署环境改为测试",
        None,
    );
    assert!(p_spk_step.on_speaking_started(&mut rec_spk_step, &mut ch_spk_step, "human".into()));
    p_spk_step.on_delta(
        &mut rec_spk_step,
        &mut ch_spk_step,
        "human",
        "请把默认部署环境改为测",
        None,
    );
    p_spk_step.on_delta(
        &mut rec_spk_step,
        &mut ch_spk_step,
        "human",
        "请把默认部署环境改为",
        None,
    );
    assert!(p_spk_step.on_final(
        &mut rec_spk_step,
        &mut ch_spk_step,
        "human".into(),
        "请把默认部署环境改为生产",
        None
    ));
    assert_eq!(rec_spk_step.turns.len(), 2);
    assert_eq!(rec_spk_step.turns[0].text, "请把默认部署环境改为测试");
    assert_eq!(rec_spk_step.turns[1].text, "请把默认部署环境改为生产");

    // Eviction beyond 64 concurrent identified drafts flushes oldest in arrival order
    // so late finals for evicted utterances update their original turn slot in place.
    let mut rec_evict = sample_record();
    let mut ch_evict = 0usize;
    let mut p_evict = PendingUserTranscript::default();
    p_evict.on_delta(&mut rec_evict, &mut ch_evict, "human", "first-unid", None);
    for i in 0..65 {
        p_evict.on_delta(
            &mut rec_evict,
            &mut ch_evict,
            "human",
            &format!("utt-draft-{i}"),
            Some(&format!("id-{i}")),
        );
    }
    assert!(p_evict.on_final(
        &mut rec_evict,
        &mut ch_evict,
        "human".into(),
        "utt-final-64",
        Some("id-64")
    ));
    assert!(p_evict.on_final(
        &mut rec_evict,
        &mut ch_evict,
        "human".into(),
        "utt-final-0",
        Some("id-0")
    ));
    assert!(p_evict.on_final(
        &mut rec_evict,
        &mut ch_evict,
        "human".into(),
        "first-unid.",
        None
    ));
    assert_eq!(rec_evict.turns[0].text, "first-unid.");
    assert_eq!(rec_evict.turns[1].text, "utt-final-0");
    assert_eq!(rec_evict.turns.last().unwrap().text, "utt-final-64");

    // P0-2b: Unrelated barge-in ("Explain the project" -> SpeakingStarted ->
    // partial "Stop" -> SpeakingCanceled -> final "Stop") must NOT overwrite
    // the preceding caller question.
    let mut record_barge = sample_record();
    let mut chars_barge = 0usize;
    let mut pending_barge = PendingUserTranscript::default();
    pending_barge.on_delta(
        &mut record_barge,
        &mut chars_barge,
        "human",
        "Explain the project",
        None,
    );
    assert!(pending_barge.on_speaking_started(&mut record_barge, &mut chars_barge, "human".into()));
    pending_barge.on_delta(&mut record_barge, &mut chars_barge, "human", "Stop", None);
    pending_barge.on_agent_turn_finished();
    assert!(pending_barge.on_final(
        &mut record_barge,
        &mut chars_barge,
        "human".into(),
        "Stop",
        None,
    ));
    assert_eq!(record_barge.turns.len(), 2);
    assert_eq!(record_barge.turns[0].text, "Explain the project");
    assert_eq!(record_barge.turns[1].text, "Stop");

    // P0-1 safe echo revision: explicit matching `utterance_id` DOES collapse cleanly.
    let mut record3 = sample_record();
    let mut chars3 = 0usize;
    let mut pending3 = PendingUserTranscript::default();
    assert!(pending3.on_final(
        &mut record3,
        &mut chars3,
        "guest-6".into(),
        "你好，我是 FUGU 项目的，你能看到我们之前对话吗",
        Some("utt-1"),
    ));
    assert!(pending3.on_final(
        &mut record3,
        &mut chars3,
        "guest-6".into(),
        "你能看到我们之前的对话吗？",
        Some("utt-1"),
    ));
    assert_eq!(record3.turns.len(), 1);
    assert_eq!(record3.turns[0].text, "你能看到我们之前的对话吗？");

    // P1-6: Interleaved utterance IDs A and B never lose drafts or duplicate turns.
    let mut record_inter = sample_record();
    let mut chars_inter = 0usize;
    let mut pending_inter = PendingUserTranscript::default();
    pending_inter.on_delta(
        &mut record_inter,
        &mut chars_inter,
        "human",
        "First question",
        Some("utt-A"),
    );
    assert!(pending_inter.on_speaking_started(&mut record_inter, &mut chars_inter, "human".into()));
    push_turn(
        &mut record_inter,
        &mut chars_inter,
        "Agent".into(),
        "Answer A",
    );
    pending_inter.on_agent_turn_finished();
    pending_inter.on_delta(
        &mut record_inter,
        &mut chars_inter,
        "human",
        "Second question",
        Some("utt-B"),
    );
    // Delayed final for A updates Turn 0 in place and preserves B's pending draft.
    assert!(pending_inter.on_final(
        &mut record_inter,
        &mut chars_inter,
        "human".into(),
        "First question?",
        Some("utt-A"),
    ));
    assert!(pending_inter.flush_if_pending(&mut record_inter, &mut chars_inter, "human".into()));
    assert_eq!(record_inter.turns.len(), 3);
    assert_eq!(record_inter.turns[0].text, "First question?");
    assert_eq!(record_inter.turns[2].text, "Second question");

    // P0-2: Unrelated follow-up after `SpeakingDone` ("Show logs" -> "Show costs",
    // "No" -> "Now show me the test results") must NOT overwrite Turn 0.
    let mut record4 = sample_record();
    let mut chars4 = 0usize;
    let mut pending4 = PendingUserTranscript::default();
    pending4.on_delta(&mut record4, &mut chars4, "human", "Show logs", None);
    assert!(pending4.on_speaking_started(&mut record4, &mut chars4, "human".into()));
    push_turn(&mut record4, &mut chars4, "Agent".into(), "Which logs?");
    pending4.on_agent_turn_finished();
    assert!(pending4.on_final(
        &mut record4,
        &mut chars4,
        "human".into(),
        "Show costs",
        None
    ));
    assert_eq!(record4.turns.len(), 3);
    assert_eq!(record4.turns[0].text, "Show logs");
    assert_eq!(record4.turns[2].text, "Show costs");

    let mut record5 = sample_record();
    let mut chars5 = 0usize;
    let mut pending5 = PendingUserTranscript::default();
    pending5.on_delta(&mut record5, &mut chars5, "human", "No", None);
    assert!(pending5.on_speaking_started(&mut record5, &mut chars5, "human".into()));
    push_turn(&mut record5, &mut chars5, "Agent".into(), "Understood.");
    pending5.on_agent_turn_finished();
    assert!(pending5.on_final(
        &mut record5,
        &mut chars5,
        "human".into(),
        "Now show me the test results",
        None,
    ));
    assert_eq!(record5.turns.len(), 3);
    assert_eq!(record5.turns[0].text, "No");
    assert_eq!(record5.turns[2].text, "Now show me the test results");

    // P1-6/P1-7: Substantive pre-speech refinement across ToolCalls or pasted note (`ice` -> note -> `eyes`).
    let mut record6 = sample_record();
    let mut chars6 = 0usize;
    let mut pending6 = PendingUserTranscript::default();
    pending6.on_delta(&mut record6, &mut chars6, "human", "ice", None);
    assert!(pending6.flush_if_pending(&mut record6, &mut chars6, "human".into()));
    push_turn(
        &mut record6,
        &mut chars6,
        "human (note)".into(),
        "Cargo.toml",
    );
    assert!(pending6.on_final(&mut record6, &mut chars6, "human".into(), "eyes", None));
    assert_eq!(record6.turns.len(), 2);
    assert_eq!(record6.turns[0].text, "eyes");
    assert_eq!(record6.turns[1].speaker, "human (note)");

    // P2-6: >200-char + emoji Unicode transcripts compare the actual tail cleanly,
    // and Greek/BOM normalization matches TS character-for-character.
    let long_prefix = "😀".repeat(210);
    let with_echo = format!("{long_prefix}\u{FEFF} 你能看到我们之前对话吗");
    assert!(is_likely_asr_revision(
        &with_echo,
        "你能看到我们之前的对话吗？",
        false
    ));
    assert_eq!(normalize_asr_chars("ΟΣ"), vec!['ο', 'σ']);
}

#[test]
fn align_pcm16_stream_preserves_samples_split_across_odd_chunks() {
    let mut carry = None;
    let a = align_pcm16_stream(&mut carry, &[0x01, 0x02, 0x03]);
    assert_eq!(a, vec![0x01, 0x02]);
    assert_eq!(carry, Some(0x03));
    let b = align_pcm16_stream(&mut carry, &[0x04, 0x05, 0x06]);
    assert_eq!(b, vec![0x03, 0x04, 0x05, 0x06]);
    assert_eq!(carry, None);
}

#[tokio::test]
async fn outbound_client_absorbs_large_tts_burst_orders_audio_end_and_flushes_atomically() {
    use std::pin::Pin;
    use std::task::{Context, Poll, Waker};

    struct GateState {
        paused: bool,
        waker: Option<Waker>,
    }

    struct GatedSink {
        gate: Arc<Mutex<GateState>>,
        parked: Arc<Notify>,
        sent: Arc<Mutex<Vec<AxumWsMessage>>>,
    }

    impl GatedSink {
        fn set_paused(gate: &Mutex<GateState>, paused: bool) {
            let waker = {
                let mut g = gate.lock().unwrap_or_else(|e| e.into_inner());
                g.paused = paused;
                if !paused {
                    g.waker.take()
                } else {
                    None
                }
            };
            if let Some(w) = waker {
                w.wake();
            }
        }
    }

    impl Sink<AxumWsMessage> for GatedSink {
        type Error = ();

        fn poll_ready(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
            let mut g = self.gate.lock().unwrap_or_else(|e| e.into_inner());
            if g.paused {
                // Register waker synchronously BEFORE notifying `parked` so
                // unpausing can never race with waker registration.
                g.waker = Some(cx.waker().clone());
                drop(g);
                self.parked.notify_waiters();
                return Poll::Pending;
            }
            Poll::Ready(Ok(()))
        }

        fn start_send(self: Pin<&mut Self>, item: AxumWsMessage) -> Result<(), Self::Error> {
            self.sent
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(item);
            Ok(())
        }

        fn poll_flush(
            self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
        ) -> Poll<Result<(), Self::Error>> {
            Poll::Ready(Ok(()))
        }

        fn poll_close(
            self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
        ) -> Poll<Result<(), Self::Error>> {
            Poll::Ready(Ok(()))
        }
    }

    // 1. Large 100-chunk burst (~2 MB) + ordered `audio_end`: control preempts
    // PCM, all 100 audio chunks arrive in order with 0 drops, and `audio_end`
    // arrives strictly AFTER the 100th PCM chunk.
    let gate = Arc::new(Mutex::new(GateState {
        paused: true,
        waker: None,
    }));
    let parked = Arc::new(Notify::new());
    let sent = Arc::new(Mutex::new(Vec::new()));
    let client = OutboundClient::spawn_with_sink(GatedSink {
        gate: Arc::clone(&gate),
        parked: Arc::clone(&parked),
        sent: Arc::clone(&sent),
    });

    let parked_wait = parked.notified();
    tokio::pin!(parked_wait);
    parked_wait.as_mut().enable();
    assert!(client.send_json(&json!({ "type": "hold_1" })));
    tokio::time::timeout(Duration::from_secs(1), parked_wait)
        .await
        .expect("writer should park on paused sink");

    for i in 0u16..100 {
        let mut chunk = vec![0u8; 20_000];
        chunk[..2].copy_from_slice(&i.to_le_bytes());
        assert!(client.send_audio(chunk));
    }
    assert!(client.send_audio_end());
    assert!(client.send_critical_json(&json!({ "type": "state", "state": "listening" })));

    GatedSink::set_paused(&gate, false);

    // Wait for hold_1 + state + 100 PCM + audio_end = 103 frames.
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if sent.lock().unwrap().len() >= 103 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("all burst frames and audio_end should drain");

    {
        let frames = sent.lock().unwrap();
        assert!(matches!(frames[0], AxumWsMessage::Text(_)));
        assert!(matches!(frames[1], AxumWsMessage::Text(_)));
        let bin_indices: Vec<u16> = frames
            .iter()
            .filter_map(|m| match m {
                AxumWsMessage::Binary(b) => Some(u16::from_le_bytes([b[0], b[1]])),
                _ => None,
            })
            .collect();
        assert_eq!(bin_indices, (0u16..100).collect::<Vec<_>>());
        assert!(
            matches!(frames.last(), Some(AxumWsMessage::Text(t)) if t.contains("audio_end")),
            "audio_end must follow the final PCM frame"
        );
    }

    // 2. Atomic barge-in flush drops queued stale audio, sends `barge_in` +
    // `state: listening`, and guarantees post-barge-in audio follows `barge_in`.
    GatedSink::set_paused(&gate, true);
    sent.lock().unwrap().clear();
    let parked_wait = parked.notified();
    tokio::pin!(parked_wait);
    parked_wait.as_mut().enable();
    assert!(client.send_json(&json!({ "type": "hold_2" })));
    tokio::time::timeout(Duration::from_secs(1), parked_wait)
        .await
        .expect("writer should park before barge-in flush");

    for i in 0u16..30 {
        assert!(client.send_audio(vec![(i & 0xff) as u8; 10_000]));
    }
    assert!(client.cancel_audio_and_send_barge_in());
    assert!(client.send_audio(vec![0xAB, 0xCD, 0xEF, 0x01]));

    GatedSink::set_paused(&gate, false);

    // hold_2 + barge_in + state:listening + post-barge-in PCM = 4 frames.
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if sent.lock().unwrap().len() >= 4 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("post-barge-in frames should drain");

    tokio::time::sleep(Duration::from_millis(20)).await;
    {
        let frames = sent.lock().unwrap();
        assert_eq!(frames.len(), 4);
        assert!(matches!(&frames[1], AxumWsMessage::Text(t) if t.contains("barge_in")));
        assert!(matches!(&frames[2], AxumWsMessage::Text(t) if t.contains("listening")));
        assert!(
            matches!(&frames[3], AxumWsMessage::Binary(b) if b.as_ref() == [0xAB, 0xCD, 0xEF, 0x01])
        );
    }

    client.close().await;
}

#[test]
fn outbound_queue_enforces_byte_budget_and_flushes_cleanly() {
    let q = OutboundQueue::new();
    // Fill exactly to 4 MiB cap (2048 frames x 2048 B = 4 MiB)
    for _ in 0..2048 {
        assert!(q.push_audio(vec![1u8; 2048]));
    }
    // One more frame exceeds cap -> dropped (returns true, count unchanged)
    assert!(q.push_audio(vec![2u8; 2048]));
    {
        let guard = q.state.lock().unwrap();
        assert_eq!(guard.audio.len(), 2048);
        assert_eq!(guard.audio_bytes, MAX_CLIENT_AUDIO_BYTES_QUEUED);
        assert_eq!(guard.dropped_audio_frames, 1);
    }
    // `push_audio_end()` at the 2048-frame limit must evict the tail PCM
    // frame rather than silently dropping the end marker, and a subsequent
    // `begin_speaking()` must preserve that `AudioEnd` marker while evicting
    // an older PCM chunk instead.
    assert!(q.push_audio_end());
    assert!(q.begin_speaking());
    {
        let guard = q.state.lock().unwrap();
        assert_eq!(guard.audio.len(), 2048);
        let len = guard.audio.len();
        assert!(matches!(
            guard.audio.get(len - 2),
            Some(AudioQueueItem::AudioEnd(0))
        ));
        assert!(matches!(
            guard.audio.get(len - 1),
            Some(AudioQueueItem::AudioStart(1))
        ));
    }
    assert_eq!(q.flush_audio(), 2048);
    assert!(matches!(
        q.pop_next(),
        NextOutbound::Msg(AxumWsMessage::Text(t)) if t.contains("\"speaking\"")
    ));
    assert!(matches!(q.pop_next(), NextOutbound::Empty));
    q.mark_closed();
    assert!(!q.push_audio(vec![3u8; 64]));
}
