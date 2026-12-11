//! Durable Offline-First Sync (`POST /api/v1/sync`) and Resumable SSE Stream
//! (`GET /api/v1/events/stream?after_seq=N` / `Last-Event-ID`).

use std::convert::Infallible;
use std::time::Duration;

use metrodeck_protocol::{SyncRequest, SyncResponse};
use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::Json;
use chrono::Utc;
use futures_util::stream::{self, Stream, StreamExt};
use serde::Deserialize;
use tokio_stream::wrappers::BroadcastStream;

use crate::engine::execute_idempotent_command;
use crate::state::AppState;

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

    let (events, latest_seq, has_more) = state
        .store
        .list_events_after(req.after_seq, req.limit)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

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
}

/// Resumable Server-Sent Events stream with `Last-Event-ID` support.
///
/// First subscribes to the live broadcast bus, then replays any missed events from SQLite WAL
/// (`seq > cursor`), then streams live events strictly monotonically with 15s keepalive pings.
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

    // Subscribe BEFORE reading backlog so zero events are lost during the handoff.
    let rx = state.store.subscribe_events();
    let (backlog, _, _) = state
        .store
        .list_events_after(start_after, 1000)
        .unwrap_or_default();

    let last_replayed = backlog.last().map(|e| e.seq).unwrap_or(start_after);

    let replay_stream = stream::iter(backlog.into_iter().map(|ev| {
        let data = serde_json::to_string(&ev).unwrap_or_else(|_| "{}".into());
        Ok::<Event, Infallible>(
            Event::default()
                .id(ev.seq.to_string())
                .event(ev.event_type)
                .data(data),
        )
    }));

    let live_stream = BroadcastStream::new(rx).filter_map(move |msg| {
        let out = match msg {
            Ok(ev) if ev.seq > last_replayed => {
                let data = serde_json::to_string(&ev).unwrap_or_else(|_| "{}".into());
                Some(Ok::<Event, Infallible>(
                    Event::default()
                        .id(ev.seq.to_string())
                        .event(ev.event_type)
                        .data(data),
                ))
            }
            _ => None,
        };
        std::future::ready(out)
    });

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
