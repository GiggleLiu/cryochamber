//! Normalize speech, transcript and tool events at the provider boundary.

use std::collections::{HashMap, HashSet, VecDeque};

use anyhow::{bail, Result};
use base64::{engine::general_purpose::STANDARD as BASE64, Engine as _};
use serde_json::Value;

use super::Protocol;
use crate::hub::voice::provider::{ProviderEvent, ProviderToolCall};

pub(super) struct Responses {
    batch_tool_calls: bool,
    active: bool,
    response_id: Option<String>,
    buffered_audio: bool,
    opening: bool,
    tracker: CallTracker,
    pending_calls: Vec<ProviderToolCall>,
}

impl Responses {
    pub(super) fn new(protocol: Protocol, greeting: bool) -> Self {
        Self {
            batch_tool_calls: protocol == Protocol::Qwen,
            active: false,
            response_id: None,
            buffered_audio: false,
            opening: greeting,
            tracker: CallTracker::default(),
            pending_calls: Vec::new(),
        }
    }

    pub(super) fn cancel(&mut self) -> bool {
        self.buffered_audio = false;
        // No cancel frame is sent before response.created. The requested
        // opening can still arrive, so it must retain its tool restriction.
        if !self.active {
            return false;
        }
        self.active = false;
        self.opening = false;
        self.pending_calls.clear();
        self.tracker.reset_deltas();
        true
    }

    pub(super) fn receive(&mut self, val: &Value) -> Result<Vec<ProviderEvent>> {
        use ProviderEvent::*;
        let kind = val["type"].as_str().unwrap_or_default();
        let id = val["response_id"]
            .as_str()
            .or_else(|| val.pointer("/response/id").and_then(Value::as_str));
        match kind {
            "input_audio_buffer.speech_started" => {
                // PCM can still be queued in the client after response.done.
                if self.active || self.buffered_audio {
                    self.cancel();
                    return Ok(vec![SpeakingCanceled]);
                }
            }
            "conversation.item.input_audio_transcription.delta"
            | "conversation.item.input_audio_transcription.text"
            | "conversation.item.input_audio_transcription.completed" => {
                let is_final = kind.ends_with(".completed");
                let mut text = extract_text(val);
                if !is_final {
                    text.push_str(val["stash"].as_str().unwrap_or_default());
                }
                if !text.is_empty() {
                    return Ok(vec![UserTranscript {
                        text,
                        is_final,
                        utterance_id: extract_utterance_id(val),
                    }]);
                }
            }
            "response.created" => {
                if id.is_some() && id == self.response_id.as_deref() {
                    return Ok(vec![]);
                }
                self.active = true;
                self.response_id = id.map(str::to_owned);
                self.pending_calls.clear();
                self.tracker.reset_deltas();
                return Ok(vec![SpeakingStarted]);
            }
            // Ignore delayed packets for interrupted or superseded responses.
            _ if !self.active
                || matches!((&self.response_id, id), (Some(current), Some(id)) if current != id) => {
            }
            "response.canceled" | "response.cancelled" => {
                self.cancel();
                return Ok(vec![SpeakingCanceled]);
            }
            "response.done" => {
                self.opening = false;
                match val.pointer("/response/status").and_then(Value::as_str) {
                    Some("canceled" | "cancelled" | "incomplete") => {
                        self.cancel();
                        return Ok(vec![SpeakingCanceled]);
                    }
                    Some("failed") => bail!("Voice response failed."),
                    _ => {}
                }
                self.active = false;
                self.tracker.reset_deltas();
                let mut events = Vec::with_capacity(2);
                // Dispatch Qwen's batched tool calls BEFORE `SpeakingDone` so the
                // session loop always sees active tool tasks before the turn settles.
                if !self.pending_calls.is_empty() {
                    events.push(ToolCalls(std::mem::take(&mut self.pending_calls)));
                }
                events.push(SpeakingDone);
                return Ok(events);
            }
            "response.output_text.delta"
            | "response.output_text.done"
            | "response.audio_transcript.delta"
            | "response.audio_transcript.done"
            | "response.text.delta"
            | "response.text.done" => {
                let text = extract_text(val);
                if !text.is_empty() {
                    return Ok(vec![AgentTranscript {
                        text,
                        is_final: kind.ends_with(".done"),
                    }]);
                }
            }
            "response.output_audio.delta" | "response.audio.delta" => {
                if let Some(pcm) = extract_audio(val).filter(|v| !v.is_empty()) {
                    self.buffered_audio = true;
                    return Ok(vec![AudioOutPcm24k(pcm)]);
                }
            }
            "response.function_call_arguments.delta" if !self.opening => {
                self.tracker.push_delta(val);
            }
            "response.function_call_arguments.done" if !self.opening => {
                let calls = self.tracker.extract_done(val);
                if self.batch_tool_calls {
                    self.pending_calls.extend(calls);
                } else if !calls.is_empty() {
                    return Ok(vec![ToolCalls(calls)]);
                }
            }
            _ => {}
        }
        Ok(vec![])
    }
}

fn extract_text(val: &Value) -> String {
    for ptr in [
        "/delta",
        "/text",
        "/transcript",
        "/item/content/0/text",
        "/item/content/0/transcript",
        "/data/text",
    ] {
        if let Some(s) = val.pointer(ptr).and_then(Value::as_str) {
            if !s.is_empty() {
                return s.to_string();
            }
        }
    }
    String::new()
}

fn extract_utterance_id(val: &Value) -> Option<String> {
    for ptr in ["/item_id", "/utterance_id", "/item/id", "/data/item_id"] {
        if let Some(id) = val
            .pointer(ptr)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return Some(id.to_string());
        }
    }
    None
}

fn extract_audio(val: &Value) -> Option<Vec<u8>> {
    for ptr in ["/delta", "/audio", "/data/audio", "/data/delta"] {
        if let Some(b64) = val.pointer(ptr).and_then(Value::as_str) {
            if let Ok(bytes) = BASE64.decode(b64.as_bytes()) {
                return Some(bytes);
            }
        }
    }
    None
}

#[derive(Default)]
struct CallTracker {
    deltas: HashMap<String, String>,
    delivered: HashSet<String>,
    delivery_order: VecDeque<String>,
}

impl CallTracker {
    fn reset_deltas(&mut self) {
        self.deltas.clear();
    }

    fn push_delta(&mut self, val: &Value) {
        let Some(call_id) = val
            .get("call_id")
            .or_else(|| val.get("id"))
            .and_then(Value::as_str)
        else {
            return;
        };
        let delta = val
            .get("delta")
            .or_else(|| val.get("arguments"))
            .and_then(Value::as_str)
            .unwrap_or("");
        if !delta.is_empty() {
            self.deltas
                .entry(call_id.to_string())
                .or_default()
                .push_str(delta);
        }
    }

    fn extract_done(&mut self, val: &Value) -> Vec<ProviderToolCall> {
        let raw_items: Vec<&Value> = if let Some(arr) = val.get("items").and_then(Value::as_array) {
            arr.iter().collect()
        } else if let Some(arr) = val.get("calls").and_then(Value::as_array) {
            arr.iter().collect()
        } else if val.get("call_id").is_some() || val.get("name").is_some() {
            vec![val]
        } else {
            Vec::new()
        };

        let mut out = Vec::new();
        for item in raw_items {
            let call_id = item
                .get("call_id")
                .or_else(|| item.get("id"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let name = item
                .get("name")
                .or_else(|| item.pointer("/function/name"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let mut arguments = item
                .get("arguments")
                .or_else(|| item.pointer("/function/arguments"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            if arguments.trim().is_empty() {
                if let Some(buf) = self.deltas.remove(&call_id) {
                    arguments = buf;
                }
            } else {
                self.deltas.remove(&call_id);
            }
            if name.trim().is_empty() || call_id.trim().is_empty() {
                continue;
            }
            if !self.delivered.insert(call_id.clone()) {
                continue;
            }
            self.delivery_order.push_back(call_id.clone());
            if self.delivery_order.len() > 512 {
                if let Some(old) = self.delivery_order.pop_front() {
                    self.delivered.remove(&old);
                }
            }
            out.push(ProviderToolCall {
                call_id,
                name,
                arguments,
            });
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn replay_history_evicts_only_the_oldest_id_when_full() {
        let mut tracker = CallTracker::default();
        let call = |i: usize| json!({"call_id":i.to_string(), "name":"read_project_file"});
        for i in 0..=512 {
            assert_eq!(tracker.extract_done(&call(i)).len(), 1);
        }
        assert!(tracker.extract_done(&call(1)).is_empty());
        assert!(tracker.extract_done(&call(512)).is_empty());
        assert_eq!(tracker.extract_done(&call(0)).len(), 1);
    }

    #[test]
    fn call_tracker_preserves_interleaved_argument_deltas() {
        let mut tracker = CallTracker::default();
        tracker.push_delta(&json!({ "call_id": "c1", "delta": "{\"path\":" }));
        tracker.push_delta(&json!({ "call_id": "c2", "delta": "{\"query\":" }));
        tracker.push_delta(&json!({ "call_id": "c1", "delta": "\"README.md\"}" }));
        tracker.push_delta(&json!({ "call_id": "c2", "delta": "\"tokens\"}" }));

        let first = tracker.extract_done(&json!({
            "call_id": "c1",
            "name": "read_file"
        }));
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].call_id, "c1");
        assert_eq!(first[0].arguments, "{\"path\":\"README.md\"}");

        // Completing c1 must NOT erase c2's buffered deltas.
        let second = tracker.extract_done(&json!({
            "call_id": "c2",
            "name": "search_files"
        }));
        assert_eq!(second.len(), 1);
        assert_eq!(second[0].call_id, "c2");
        assert_eq!(second[0].arguments, "{\"query\":\"tokens\"}");
    }
}
