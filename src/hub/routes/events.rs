//! GET /api/events — one SSE stream for the entire UI. Every event carries
//! `chamber_id` (except `IndexChanged`, which applies to the whole index, and
//! `resync`, which tells a client whose receiver overflowed to refetch).

use std::convert::Infallible;
use std::sync::Arc;

use axum::{
    extract::State,
    http::{header, HeaderName},
    response::sse::{Event, KeepAlive, Sse},
};
use serde_json::json;
use tokio_stream::wrappers::{BroadcastStream, IntervalStream};
use tokio_stream::StreamExt;

use crate::hub::auth::{AuthCtx, BearerToken};
use crate::hub::state::{AppState, SseEvent};
use crate::hub::tokens::Role;
use crate::hub::voice::push::RingNotificationTarget;

#[cfg(test)]
type CollectChamberHook = Box<dyn FnOnce(&std::path::Path) + Send>;

#[cfg(test)]
pub(crate) static TEST_AFTER_COLLECT_ONE_CHAMBER_HOOKS: std::sync::LazyLock<
    std::sync::Mutex<std::collections::HashMap<std::path::PathBuf, CollectChamberHook>>,
> = std::sync::LazyLock::new(|| std::sync::Mutex::new(std::collections::HashMap::new()));

/// How the per-event filter decides what this stream may carry.
///
/// The auth guard runs once, when the stream is opened; an SSE connection then
/// stays alive indefinitely. So in public mode *every* stream — owner and
/// invite alike — re-authorizes against the live token store on each event:
/// revoking an invite, or rotating the owner token, has to end its already-open
/// stream, not just its next request. Without a store handle (unit tests that
/// layer a `Role` without `AuthCtx`) it falls back to the scope frozen at
/// connect time.
enum StreamScope {
    /// Open (loopback) mode: no roles, nothing filtered.
    Unfiltered,
    /// A guest scope fixed at connect time (no live store available).
    Frozen {
        chambers: Vec<String>,
        can_act: bool,
    },
    /// Public mode. Re-resolved per event.
    Live {
        /// The exact credential this stream was opened with — never the invite
        /// name. Names are reusable after revocation: binding to one let a
        /// revoked stream resume under a replacement invite that happened to
        /// reuse the name, without ever presenting its secret.
        token: String,
        ctx: Arc<AuthCtx>,
    },
}

/// How often an open stream re-checks that its credential still resolves, so a
/// revoked guest is cut off even when the chamber is idle and no event would
/// otherwise trigger the check.
const REAUTH_INTERVAL: std::time::Duration = std::time::Duration::from_secs(30);

impl StreamScope {
    /// Does the credential this stream was opened with still resolve? A stream
    /// whose token was revoked (or replaced) must *end*, not fall silent: a
    /// silent stream keeps the client believing it is signed in, on cached
    /// data, until it happens to make another request.
    fn still_authorized(&self) -> bool {
        match self {
            Self::Unfiltered | Self::Frozen { .. } => true,
            Self::Live { token, ctx } => ctx.resolve(token).is_some(),
        }
    }

    /// May this stream carry `event`? Resolves the credential once and applies
    /// chamber scope (a guest sees only its chambers) and content class
    /// (guests never see logs/call-rings/call-requests; Discuss-only Visitors
    /// also never receive dev `NewMessage` events).
    fn admits(&self, event: &SseEvent) -> bool {
        let chamber_id = match event {
            SseEvent::NewMessage { chamber_id, .. }
            | SseEvent::StatusChange { chamber_id }
            | SseEvent::LogLine { chamber_id, .. }
            | SseEvent::CallRing { chamber_id, .. }
            | SseEvent::CallClaimed { chamber_id, .. } => Some(chamber_id.as_str()),
            SseEvent::IndexChanged => None,
        };
        let is_owner_only = matches!(
            event,
            SseEvent::LogLine { .. } | SseEvent::CallRing { .. } | SseEvent::CallClaimed { .. }
        ) || matches!(
            event,
            SseEvent::NewMessage {
                kind: Some(ref k),
                ..
            } if k.as_ref() == "call_request"
        );
        let guest_scope: Option<(Vec<String>, bool)> = match self {
            Self::Unfiltered => return true,
            Self::Frozen { chambers, can_act } => Some((chambers.clone(), *can_act)),
            Self::Live { token, ctx } => match ctx.resolve(token) {
                // Revoked, or replaced: nothing at all reaches this stream,
                // not even index events.
                None => return false,
                Some(Role::Owner) => None,
                Some(Role::Invite {
                    chambers, access, ..
                }) => Some((chambers, access.can_act())),
            },
        };
        match guest_scope {
            None => true,
            Some((chambers, can_act)) => {
                if is_owner_only {
                    return false;
                }
                if !can_act && matches!(event, SseEvent::NewMessage { .. }) {
                    return false;
                }
                chamber_id.is_none_or(|id| crate::hub::auth::scope_covers(&chambers, id))
            }
        }
    }
}

/// One item of the merged stream: a broadcast event, a periodic tick that
/// exists only to re-run the authorization check on an otherwise idle stream,
/// or the receiver's report that it fell behind and events were evicted.
enum Tick {
    Event(Box<SseEvent>),
    InitialCallRing(Box<SseEvent>, RingNotificationTarget),
    Reauth,
    /// The broadcast buffer overflowed for this connection. Whatever was
    /// evicted is gone; the client is told to refetch rather than left
    /// believing it is current.
    Resync,
    /// Hub is shutting down; close the SSE response immediately so graceful
    /// shutdown never hangs waiting on idle EventSource connections.
    Shutdown,
}

/// One SSE stream per client. An invite only sees events for the chambers its
/// token is scoped to — the stream is the one surface that would otherwise
/// push other chambers' message bodies to a guest without being asked.
/// `IndexChanged` carries no chamber content, so it reaches every live client.
pub async fn get_events(
    State(app): State<Arc<AppState>>,
    role: Option<axum::Extension<Role>>,
    ctx: Option<axum::Extension<Arc<AuthCtx>>>,
    token: Option<axum::Extension<BearerToken>>,
) -> (
    [(HeaderName, &'static str); 2],
    Sse<impl tokio_stream::Stream<Item = Result<Event, Infallible>>>,
) {
    let is_owner_stream = matches!(
        role.as_ref().map(|axum::Extension(r)| r),
        None | Some(Role::Owner)
    );
    let scope = match (role, ctx, token) {
        // Public mode: the guard supplied the store and the credential, so the
        // stream re-authorizes live — for the owner exactly as for a guest.
        (Some(_), Some(axum::Extension(ctx)), Some(axum::Extension(BearerToken(token)))) => {
            StreamScope::Live { token, ctx }
        }
        (
            Some(axum::Extension(Role::Invite {
                chambers, access, ..
            })),
            _,
            _,
        ) => StreamScope::Frozen {
            chambers,
            can_act: access.can_act(),
        },
        // Owner without a store (unit tests), or open (local) mode: unfiltered.
        _ => StreamScope::Unfiltered,
    };
    let rx = app.tx.subscribe();
    let initial_rings: Vec<Tick> = if is_owner_stream {
        if let Some(v2) = app.v2() {
            v2.db
                .run_blocking(|db| Ok(crate::hub::v2::collect_initial_ringing_calls_v2(db)))
                .await
                .unwrap_or_default()
                .into_iter()
                .map(|ev| Tick::Event(Box::new(ev)))
                .collect()
        } else {
            let app_for_scan = app.clone();
            tokio::task::spawn_blocking(move || collect_initial_ringing_calls(&app_for_scan))
                .await
                .unwrap_or_default()
                .into_iter()
                .map(|(ev, target)| Tick::InitialCallRing(Box::new(ev), target))
                .collect()
        }
    } else {
        Vec::new()
    };
    let events = BroadcastStream::new(rx).map(|result| match result {
        Ok(event) => Tick::Event(Box::new(event)),
        Err(tokio_stream::wrappers::errors::BroadcastStreamRecvError::Lagged(_)) => Tick::Resync,
    });
    let mut interval = tokio::time::interval(REAUTH_INTERVAL);
    // The first tick of `interval` fires immediately; skipping it here keeps
    // the initial connect free of an extra check that the guard just did.
    interval.reset();
    let reauth = IntervalStream::new(interval).map(|_| Tick::Reauth);
    let mut shutdown_rx = app.subscribe_shutdown();
    let shutdown_stream = tokio_stream::wrappers::WatchStream::new(shutdown_rx.clone())
        .filter(|&done| done)
        .map(|_| Tick::Shutdown);
    let scope_for_end = std::sync::Arc::new(scope);
    let scope = scope_for_end.clone();
    // Deduplicate active CallRing IDs per SSE connection so an initial snapshot
    // ring followed closely by the watcher's first broadcast never rings twice.
    let mut active_ring_ids: std::collections::HashSet<String> = std::collections::HashSet::new();
    let app_for_validate = app.clone();
    // `take_while` ends the response immediately on hub shutdown or the first
    // time the credential no longer resolves — on the next event, or on the
    // next re-auth tick if idle.
    let _ = &mut shutdown_rx;
    let stream = tokio_stream::iter(initial_rings)
        .chain(events.merge(reauth).merge(shutdown_stream))
        .take_while(move |tick| !matches!(tick, Tick::Shutdown) && scope_for_end.still_authorized())
        .then(move |tick| {
            let app = app_for_validate.clone();
            async move {
                match tick {
                    Tick::InitialCallRing(event, target) => {
                        let chamber_id = match event.as_ref() {
                            SseEvent::CallRing { chamber_id, .. } => chamber_id.clone(),
                            _ => return Some(Tick::Event(event)),
                        };
                        let ok = tokio::task::spawn_blocking(move || {
                            target.is_eligible_in_app(&app, &chamber_id)
                        })
                        .await
                        .unwrap_or(false);
                        ok.then_some(Tick::Event(event))
                    }
                    Tick::Event(event) => {
                        if let SseEvent::CallRing {
                            chamber_id,
                            request_id,
                            ..
                        } = event.as_ref()
                        {
                            let cid = chamber_id.clone();
                            let rid = request_id.clone();
                            let ok = if let Some(v2) = app.v2() {
                                v2.db
                                    .run_blocking(move |db| {
                                        Ok(crate::hub::v2::is_call_still_ringing_v2(db, &cid, &rid))
                                    })
                                    .await
                                    .unwrap_or(false)
                            } else {
                                tokio::task::spawn_blocking(move || {
                                    let Some((path, entry)) = app.resolve(&cid) else {
                                        return false;
                                    };
                                    if entry.archived {
                                        return false;
                                    }
                                    let Some(target) = RingNotificationTarget::capture(&path, &rid)
                                    else {
                                        return false;
                                    };
                                    target.is_eligible_in_app(&app, &cid)
                                })
                                .await
                                .unwrap_or(false)
                            };
                            ok.then_some(Tick::Event(event))
                        } else {
                            Some(Tick::Event(event))
                        }
                    }
                    other => Some(other),
                }
            }
        })
        .filter_map(move |maybe_tick| {
            let tick = maybe_tick?;
            let event = match tick {
                Tick::Event(event) => *event,
                Tick::InitialCallRing(event, _) => *event,
                Tick::Reauth | Tick::Shutdown => return None,
                Tick::Resync => {
                    active_ring_ids.clear();
                    return Some(Ok(Event::default().event("resync").data("{}")));
                }
            };
            if !scope.admits(&event) {
                return None;
            }
            match &event {
                SseEvent::CallRing {
                    request_id,
                    expires_at_ms,
                    ..
                } => {
                    // Final pre-emit expiry check BEFORE inserting into
                    // `active_ring_ids` so delayed initial scans or stream
                    // backpressure can never emit an already-expired ring or
                    // poison per-connection deduplication (Round 80 P2-13).
                    if *expires_at_ms <= chrono::Utc::now().timestamp_millis() {
                        return None;
                    }
                    if !active_ring_ids.insert(request_id.clone()) {
                        return None;
                    }
                }
                SseEvent::CallClaimed { request_id, .. } => {
                    active_ring_ids.remove(request_id);
                }
                _ => {}
            }
            let ev = match event {
                SseEvent::NewMessage {
                    id,
                    chamber_id,
                    direction,
                    from,
                    subject,
                    body,
                    timestamp,
                    is_question,
                    thread_id,
                    shared_from,
                    kind,
                    call_meta,
                    call_request,
                } => Event::default()
                    .event("message")
                    .json_data(json!({
                        "id": id,
                        "chamber_id": chamber_id,
                        "direction": direction,
                        "from": from,
                        "subject": subject,
                        "body": body,
                        "timestamp": timestamp,
                        "is_question": is_question,
                        "thread_id": thread_id,
                        "shared_from": shared_from,
                        "kind": kind,
                        "call_meta": call_meta,
                        "call_request": call_request,
                    }))
                    .unwrap(),
                SseEvent::CallRing {
                    chamber_id,
                    chamber_name,
                    request_id,
                    subject,
                    brief,
                    files,
                    urgency,
                    created_at,
                    expires_at,
                    expires_at_ms,
                } => Event::default()
                    .event("call_ring")
                    .json_data(json!({
                        "chamber_id": chamber_id,
                        "chamber_name": chamber_name,
                        "request_id": request_id,
                        "subject": subject,
                        "brief": brief,
                        "files": files,
                        "urgency": urgency,
                        "created_at": created_at,
                        "expires_at": expires_at,
                        "expires_at_ms": expires_at_ms,
                    }))
                    .unwrap(),
                SseEvent::CallClaimed {
                    chamber_id,
                    request_id,
                    reason,
                } => Event::default()
                    .event("call_claimed")
                    .json_data(json!({
                        "chamber_id": chamber_id,
                        "request_id": request_id,
                        "reason": reason,
                    }))
                    .unwrap(),
                SseEvent::StatusChange { chamber_id } => Event::default()
                    .event("status")
                    .json_data(json!({"chamber_id": chamber_id}))
                    .unwrap(),
                SseEvent::LogLine { chamber_id, line } => Event::default()
                    .event("log")
                    .json_data(json!({"chamber_id": chamber_id, "line": line}))
                    .unwrap(),
                SseEvent::IndexChanged => Event::default().event("index").data("changed"),
            };
            Some(Ok(ev))
        });
    (
        [
            (header::CACHE_CONTROL, "no-cache, no-transform"),
            (HeaderName::from_static("x-accel-buffering"), "no"),
        ],
        Sse::new(stream).keep_alive(KeepAlive::default()),
    )
}

/// Read-only snapshot of currently ringing outbound call requests across active
/// chambers so an owner who connects mid-ring immediately receives `call_ring`
/// without mutating disk or swallowing expiration broadcasts from the watcher.
fn collect_initial_ringing_calls(app: &AppState) -> Vec<(SseEvent, RingNotificationTarget)> {
    let mut entries: Vec<_> = {
        let idx = app.chambers.read().unwrap_or_else(|e| e.into_inner());
        idx.values()
            .filter(|e| !e.archived)
            .map(|e| (e.id.clone(), e.name.clone(), e.path.clone()))
            .collect()
    };
    entries.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| a.0.cmp(&b.0)));
    let mut out = Vec::new();
    for (chamber_id, chamber_name, path) in entries {
        let (ringing, clock) = crate::call_request::list_ringing_readonly_with_utc(&path);
        let emit_utc_ms = chrono::Utc::now().timestamp_millis();
        for req in ringing {
            let expires_at_ms = req.expires_at_utc_ms_pair(clock);
            if expires_at_ms <= emit_utc_ms {
                continue;
            }
            let Some(target) = RingNotificationTarget::capture(&path, &req.id) else {
                continue;
            };
            out.push((
                SseEvent::CallRing {
                    chamber_id: chamber_id.clone(),
                    chamber_name: chamber_name.clone(),
                    request_id: req.id,
                    subject: req.subject,
                    brief: req.brief,
                    files: req.files,
                    urgency: req.urgency.as_str().to_string(),
                    created_at: req.created_at,
                    expires_at: req.expires_at,
                    expires_at_ms,
                },
                target,
            ));
        }
        #[cfg(test)]
        if let Ok(mut map) = TEST_AFTER_COLLECT_ONE_CHAMBER_HOOKS.lock() {
            if let Some(hook) = map.remove(&path) {
                hook(&path);
            }
        }
    }
    out
}

#[cfg(test)]
#[path = "../../unit_tests/hub/routes/events.rs"]
mod tests;
