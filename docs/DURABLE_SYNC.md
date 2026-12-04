# Durable Offline-First Sync Protocol ("NYC Subway Mode")

Mobile control of AI agents, project tasks, and billing approvals must remain rock-solid when your Android phone drops signal in an underground subway tunnel, flips between 5G and station Wi-Fi, or hangs on an ambiguous half-open TCP socket.

## 1. Guarantees

1. **Zero Lost Commands**: Every user action (prompting `agy`/`claude`, creating a task under "Contract A", approving an invoice) is persisted in the client's local SQLite/IndexedDB outbox with a client-generated UUIDv7 `command_id` *before* touching the network.
2. **At-Most-Once Side Effects on Ambiguous Signal**: If signal drops after the server processed `POST /api/v1/sync` but before the client received the HTTP 200 response, the client safely retries the exact same `command_id`. The server's `idempotency_keys` table returns the original cached `CommandAck` (`deduplicated: true`)—never double-prompting an agent or double-sending an invoice.
3. **Gap-Free Event Catch-Up**: Every server state mutation, agent output chunk, UPS alert, and approval card gets a strictly monotonic `seq` integer in SQLite WAL. Clients store `last_seen_seq` and always resume from `after_seq = last_seen_seq`.

## 2. Single-Roundtrip Batch Sync (`POST /api/v1/sync`)

Designed for brief 3-second station connectivity bursts: uploads queued outbox commands AND downloads missed events in one gzip-compressed HTTP roundtrip.

```json
POST /api/v1/sync
{
  "client_id": "android-pixel-9",
  "after_seq": 142,
  "limit": 200,
  "commands": [
    {
      "command_id": "019a2f00-1111-7000-8000-000000000001",
      "client_id": "android-pixel-9",
      "queued_at": "2026-11-29T04:00:00Z",
      "action": {
        "type": "decide_approval",
        "approval_id": "apr_019a2eff...",
        "decision": {
          "approve": true,
          "note": "Verified hours, send to client",
          "decided_by": "android-owner"
        }
      }
    }
  ]
}
```

Response:

```json
{
  "server_time": "2026-11-29T04:00:02Z",
  "acks": [
    {
      "command_id": "019a2f00-1111-7000-8000-000000000001",
      "ok": true,
      "deduplicated": false,
      "result": { "status": "fulfilled", "execution_result": { "status": "sent" } },
      "event_seq": 145,
      "processed_at": "2026-11-29T04:00:02Z"
    }
  ],
  "events": [ "...events with seq 143..=145..." ],
  "latest_seq": 145,
  "has_more": false
}
```

### Client Outbox Rules (Android / Desktop / CLI)
1. **Never** delete a command from local outbox until `acks` explicitly contains its `command_id`.
2. On timeout, TLS reset, DNS failure, or 5xx: keep the command in outbox and retry with exponential backoff + jitter (or immediately when Android `ConnectivityManager` reports network available).
3. Update `last_seen_seq = events.last().seq` only after durably committing the received events to local cache. If `has_more == true`, loop immediately until caught up.

## 3. Resumable Live Stream (`GET /api/v1/events/stream`)

When online, clients open a lightweight SSE stream:

```http
GET /api/v1/events/stream?after_seq=145
Last-Event-ID: 145
```

- Server subscribes to the live broadcast bus **before** reading the SQLite WAL backlog (`seq > cursor`), guaranteeing zero gap during handoff.
- Every SSE frame includes `id: <seq>` and `event: <event_type>`, plus 15-second keepalive pings so stale NAT/carrier sockets are detected quickly.
