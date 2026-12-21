//! In-process event bus emitted immediately after SQLite commits.
//!
//! Replaces v1's directory polling (`hub::watchers`) with zero-latency
//! notifications shared by the supervisor, `hub.sock`, SSE streams, and
//! deterministic in-process tests.

use serde::{Deserialize, Serialize};
use tokio::sync::broadcast;

use crate::call_request::CallRequestStatus;
use crate::db::chambers::ChamberStatus;
use crate::db::messages::MessageDirection;
use crate::db::sessions::SessionStatus;

const DEFAULT_EVENT_BUS_CAPACITY: usize = 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum HubEvent {
    ChamberIndexChanged,
    ChamberStatusChanged {
        chamber_id: String,
        status: ChamberStatus,
        agent_running: bool,
    },
    SessionChanged {
        chamber_id: String,
        session_id: i64,
        session_num: u32,
        status: SessionStatus,
    },
    MessageAdded {
        chamber_id: String,
        message_id: String,
        direction: MessageDirection,
    },
    TodosChanged {
        chamber_id: String,
    },
    FeedbackChanged {
        chamber_id: String,
    },
    CallRequestChanged {
        chamber_id: String,
        call_id: String,
        status: CallRequestStatus,
    },
}

#[derive(Clone)]
pub struct EventBus {
    tx: broadcast::Sender<HubEvent>,
}

impl std::fmt::Debug for EventBus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EventBus")
            .field("receivers", &self.tx.receiver_count())
            .finish()
    }
}

impl Default for EventBus {
    fn default() -> Self {
        Self::new(DEFAULT_EVENT_BUS_CAPACITY)
    }
}

impl EventBus {
    pub fn new(capacity: usize) -> Self {
        let (tx, _) = broadcast::channel(capacity.max(16));
        Self { tx }
    }

    /// Broadcast an event to all active subscribers (no-op if none listening).
    pub fn emit(&self, event: HubEvent) {
        let _ = self.tx.send(event);
    }

    pub fn subscribe(&self) -> broadcast::Receiver<HubEvent> {
        self.tx.subscribe()
    }
}
