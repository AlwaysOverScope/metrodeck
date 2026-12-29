//! Durable Offline-First Sync (`POST /api/v1/sync`) and Resumable SSE Stream
//! (`GET /api/v1/events/stream?after_seq=N` / `Last-Event-ID`).

use std::convert::Infallible;
use std::time::Duration;

use metrodeck_protocol::{ServerEvent, SyncRequest, SyncResponse};
use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::Json;
use chrono::Utc;
use futures_util::stream::{self, Stream, StreamExt};
use serde::Deserialize;
use tokio_stream::wrappers::{errors::BroadcastStreamRecvError, BroadcastStream};

use crate::engine::execute_idempotent_command;
use crate::state::AppState;

/// Coalesce redundant ephemeral `agent.transcript_updated` pings within a single catch-up slice,
/// keeping only the newest ping per `entity_id` while preserving exact order and guaranteeing
/// `coalesced.last().seq == events.last().seq` so incremental cursors never regress or stall.
fn coalesce_catchup_events(events: Vec<ServerEvent>) -> Vec<ServerEvent> {
    if events.len() <= 1 {
        return events;
    }
    let mut last_transcript_idx: std::collections::HashMap<Option<String>, usize> =
        std::collections::HashMap::new();
    for (idx, ev) in events.iter().enumerate() {
        if ev.event_type == "agent.transcript_updated" {
            last_transcript_idx.insert(ev.entity_id.clone(), idx);
        }
    }
    if last_transcript_idx.is_empty() {
        return events;
    }
    events
        .into_iter()
        .enumerate()
        .filter_map(|(idx, ev)| {
            if ev.event_type == "agent.transcript_updated"
                && last_transcript_idx.get(&ev.entity_id).copied() != Some(idx)
            {
                return None;
            }
            Some(ev)
        })
        .collect()
}

/// Single-roundtrip durable sync endpoint for Android / Dashboard / CLI clients.
///
/// 1. Executes every queued `ClientCommand` with transactional idempotency deduplication.
/// 2. Returns all server events strictly newer than `req.after_seq` plus `latest_seq` & `has_more`.
pub async fn batch_sync(
    State(state): State<AppState>,
    verified_op: Option<axum::Extension<crate::auth::VerifiedOperatorAuth>>,
    Json(req): Json<SyncRequest>,
) -> Result<Json<SyncResponse>, (StatusCode, String)> {
    // Security (SRV-R5-C1): Defense-in-depth enforcement — when daemon auth is enabled,
    // require verified operator authentication before dispatching any SyncRequest command
    // (`DecideApproval`, `SpawnAgent`, `PromptAgent`, `InvokeTool`, `CreateProject`, etc.).
    if state.config.auth_mode != metrodeck_protocol::InfraAuthMode::Disabled
        && verified_op.is_none()
    {
        return Err((
            StatusCode::UNAUTHORIZED,
            "verified operator authentication is required on /api/v1/sync when daemon auth is enabled"
                .into(),
        ));
    }

    let mut acks = Vec::with_capacity(req.commands.len());
    for mut cmd in req.commands {
        if cmd.client_id.is_empty() {
            cmd.client_id = req.client_id.clone();
        }
        acks.push(execute_idempotent_command(&state, cmd).await);
    }

    let store_sync = state.store.clone();
    let after_seq = req.after_seq;
    let limit = req.limit;
    let (raw_events, latest_seq, has_more) =
        tokio::task::spawn_blocking(move || store_sync.list_events_after(after_seq, limit))
            .await
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, format!("sync task join error: {e}")))?
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let events = coalesce_catchup_events(raw_events);

    Ok(Json(SyncResponse {
        server_time: Utc::now(),
        acks,
        events,
        latest_seq,
        has_more,
    }))
}

#[derive(Debug, Deserialize)]
pub struct StreamQuery {
    #[serde(default)]
    pub after_seq: Option<i64>,
    /// When `true` or `1` (used by peer SSE relay subscribers), omit events that were already
    /// relayed from another peer daemon so peer-to-peer relays can never form a feedback loop.
    #[serde(default)]
    pub local_only: Option<String>,
}

fn is_truthy_query_flag(v: Option<&str>) -> bool {
    matches!(
        v.map(str::trim).map(str::to_ascii_lowercase).as_deref(),
        Some("1" | "true" | "yes")
    )
}

/// Resumable Server-Sent Events stream with `Last-Event-ID` support.
///
/// First subscribes to the live broadcast bus, then replays any missed events from SQLite WAL
/// (`seq > cursor`), then streams live events strictly monotonically with 15s keepalive pings.
/// Stream live broadcast events after `last_replayed`.
/// When the broadcast ring buffer overflows (`BroadcastStreamRecvError::Lagged`), emits a single
/// `sync.resync_required` SSE frame and closes the stream cleanly so clients immediately reconnect
/// from `lastSeenSeq` and replay missed events gap-free from SQLite WAL.
fn build_live_sse_stream(
    rx: tokio::sync::broadcast::Receiver<ServerEvent>,
    last_replayed: i64,
    local_only: bool,
) -> impl Stream<Item = Result<Event, Infallible>> {
    stream::unfold(
        (BroadcastStream::new(rx), false),
        move |(mut bs, closing)| async move {
            if closing {
                return None;
            }
            loop {
                match bs.next().await {
                    Some(Ok(ev)) => {
                        let is_ephemeral = ev.seq == 0;
                        if (is_ephemeral || ev.seq > last_replayed)
                            && (!local_only
                                || ev.payload.get("_relayed_from_infra_id").is_none())
                        {
                            let data = serde_json::to_string(&ev).unwrap_or_else(|_| "{}".into());
                            let mut frame = Event::default().event(ev.event_type).data(data);
                            if !is_ephemeral {
                                frame = frame.id(ev.seq.to_string());
                            }
                            return Some((Ok::<Event, Infallible>(frame), (bs, false)));
                        }
                    }
                    Some(Err(BroadcastStreamRecvError::Lagged(skipped))) => {
                        tracing::warn!(
                            skipped,
                            "SSE live broadcast lagged; emitting sync.resync_required and closing stream for WAL catch-up"
                        );
                        let frame = Event::default().event("sync.resync_required").data(
                            serde_json::json!({ "skipped": skipped }).to_string(),
                        );
                        return Some((Ok::<Event, Infallible>(frame), (bs, true)));
                    }
                    None => return None,
                }
            }
        },
    )
}

pub async fn event_stream(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<StreamQuery>,
) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let header_cursor = headers
        .get("last-event-id")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<i64>().ok());

    let start_after = query.after_seq.or(header_cursor).unwrap_or(0);
    let local_only = is_truthy_query_flag(query.local_only.as_deref());

    // Subscribe BEFORE reading backlog so zero events are lost during the handoff.
    let rx = state.store.subscribe_events();
    let store_backlog = state.store.clone();
    let (raw_backlog, _, _) =
        tokio::task::spawn_blocking(move || store_backlog.list_events_after(start_after, 1000))
            .await
            .ok()
            .and_then(Result::ok)
            .unwrap_or_default();

    let last_replayed = raw_backlog.last().map(|e| e.seq).unwrap_or(start_after);
    let filtered_backlog: Vec<ServerEvent> = if local_only {
        raw_backlog
            .into_iter()
            .filter(|ev| ev.payload.get("_relayed_from_infra_id").is_none())
            .collect()
    } else {
        raw_backlog
    };
    let backlog = coalesce_catchup_events(filtered_backlog);

    let replay_stream = stream::iter(backlog.into_iter().map(|ev| {
        let data = serde_json::to_string(&ev).unwrap_or_else(|_| "{}".into());
        Ok::<Event, Infallible>(
            Event::default()
                .id(ev.seq.to_string())
                .event(ev.event_type)
                .data(data),
        )
    }));

    let live_stream = build_live_sse_stream(rx, last_replayed, local_only);

    // Flush an immediate SSE comment frame so WebView2 / Chromium / reverse proxies receive
    // response headers and the first body chunk in <1ms even when `after_seq == latest_seq`.
    let ready_frame = stream::once(std::future::ready(Ok::<Event, Infallible>(
        Event::default().comment("connected"),
    )));

    let combined = ready_frame.chain(replay_stream).chain(live_stream);

    Sse::new(combined).keep_alive(
        KeepAlive::new()
            .interval(Duration::from_secs(12))
            .text("keepalive"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn mk_event(seq: i64, event_type: &str, entity_id: Option<&str>) -> ServerEvent {
        ServerEvent {
            seq,
            event_id: format!("ev_{seq}"),
            event_type: event_type.to_string(),
            entity_id: entity_id.map(String::from),
            project_id: None,
            payload: json!({ "seq": seq }),
            created_at: Utc::now(),
        }
    }

    #[test]
    fn coalesce_catchup_events_deduplicates_transcript_pings_and_preserves_cursor_high_water() {
        let input = vec![
            mk_event(10, "agent.prompted", Some("a1")),
            mk_event(11, "agent.transcript_updated", Some("a1")),
            mk_event(12, "agent.transcript_updated", Some("a2")),
            mk_event(13, "agent.transcript_updated", Some("a1")),
            mk_event(14, "agent.status_changed", Some("a1")),
            mk_event(15, "agent.transcript_updated", Some("a1")),
        ];
        let out = coalesce_catchup_events(input);
        let summary: Vec<(i64, &str, Option<&str>)> = out
            .iter()
            .map(|e| (e.seq, e.event_type.as_str(), e.entity_id.as_deref()))
            .collect();
        assert_eq!(
            summary,
            vec![
                (10, "agent.prompted", Some("a1")),
                (12, "agent.transcript_updated", Some("a2")),
                (14, "agent.status_changed", Some("a1")),
                (15, "agent.transcript_updated", Some("a1")),
            ]
        );
    }

    #[tokio::test]
    async fn live_sse_stream_emits_resync_required_and_closes_on_broadcast_lag() {
        let (tx, rx) = tokio::sync::broadcast::channel::<ServerEvent>(4);
        let mut live = Box::pin(build_live_sse_stream(rx, 5, true));

        // Event <= last_replayed is skipped; relayed event under local_only=true is skipped;
        // normal event > last_replayed is yielded.
        let mut relayed = mk_event(6, "agent.status_changed", Some("a1"));
        relayed.payload = json!({ "_relayed_from_infra_id": "peer-1" });
        let _ = tx.send(mk_event(5, "agent.status_changed", Some("a1")));
        let _ = tx.send(relayed);
        let _ = tx.send(mk_event(7, "agent.status_changed", Some("a1")));

        let first = live
            .next()
            .await
            .expect("normal event should be yielded")
            .unwrap();
        let first_debug = format!("{first:?}");
        assert!(
            first_debug.contains("id: 7") && first_debug.contains("event: agent.status_changed"),
            "unexpected first SSE frame: {first_debug}"
        );

        // Overflow the capacity-4 broadcast channel without polling `live` to trigger Lagged.
        for seq in 8..=15 {
            let _ = tx.send(mk_event(seq, "agent.status_changed", Some("a1")));
        }

        let lag_frame = live
            .next()
            .await
            .expect("lagged stream must emit sync.resync_required frame instead of swallowing")
            .unwrap();
        let lag_debug = format!("{lag_frame:?}");
        assert!(
            lag_debug.contains("event: sync.resync_required") && lag_debug.contains("skipped"),
            "expected sync.resync_required frame, got: {lag_debug}"
        );

        // Stream MUST terminate cleanly immediately after emitting sync.resync_required so the
        // client reconnects from lastSeenSeq and replays missed events gap-free from SQLite WAL.
        assert!(
            live.next().await.is_none(),
            "SSE stream must close cleanly after broadcast lag"
        );
    }
}
