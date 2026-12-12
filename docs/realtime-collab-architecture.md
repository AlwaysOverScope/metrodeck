# Realtime Collaboration Layer (Optional WebSocket Overlay)

MetroDeck's durable data sync (SQLite outbox + SSE + Google Drive / Private Git / NAS / Homelab Peer / CloudKit) guarantees offline-first durability, while this optional **Realtime Collaboration Layer** (`GET /api/v1/collab/ws`) adds low-latency presence, live prompt drafts, and live note awareness on top—without coupling to or replacing any durable storage backend.

---

## Core Design Principle: Orthogonal Ephemeral Overlay

The WebSocket layer is **100% optional** and **strictly non-authoritative** for long-term persistence:
- Disabling it, running offline, or connecting to an older daemon degrades cleanly to MetroDeck's existing durable sync and local draft storage.
- Durable notes/spec/project sync (including upcoming notes-sync engines) remains the single source of truth on disk and in cloud storage; the WebSocket hub carries ephemeral typing state, cursors, live buffers, and `note.persisted` notifications.

---

## 1. Standalone & Multi-Device Personal Mode

### 1a. Shared Daemon (Homelab, Tailscale, LAN, Desktop + Mobile)
- Multiple computers or phones connect to the same daemon's `GET /api/v1/collab/ws` endpoint.
- The server binds `actor.user_id` from the daemon's `SetupSyncProfile` (or verified OIDC `sub`), so all devices belonging to the same user share the same `user_id` with distinct `client_id`s.
- **Live Prompt Drafts**: Opening a session joins `draft:<project_id>:<session_key>`. Keystrokes publish throttled `draft_update` frames with monotonic Lamport versions (`version`). Because `peer.user_id === self.user_id`, Computer B mirrors Computer A's half-typed prompt directly into its composer box and clears it immediately when either device sends (`draft_clear`).

### 1b. Two Standalone PCs Signed Into the Same Account (Automatic Hub Election)
- Because local daemons bind `127.0.0.1:8420` by default, two standalone machines do not share a loopback socket.
- In **`Auto (Same Account)`** mode (the default), MetroDeck automatically pairs standalone machines signed into the same account with zero manual URL configuration:
  1. Each daemon that is reachable on Tailscale, NetBird, LAN, or Public HTTPS automatically advertises its non-loopback `collab_endpoints` on its `SyncedDeviceRecord` inside the synced `SetupSyncProfile` (and/or `managed_infras`).
  2. Both computers compute the **exact same deterministic priority list**:
     - Tier 0: Always-on `control_plane` hubs (e.g. Homelab daemon)
     - Tier 1: Reachable standalone PCs / synced devices (`local_hosted` infras & devices with `collab_endpoints`)
     - Tier 2: Other registered infras
     - Ties broken identically by canonical ID (`id`), independent of boot order.
  3. Each computer walks the list: if a reachable remote peer ranks ahead of it, it connects to that peer's `/api/v1/collab/ws` using the shared account's OIDC ID token (only over safe transports: HTTPS, Tailscale, NetBird, loopback) or saved pairing token. If the machine itself ranks first, it hosts locally so all other account devices converge onto it.
  4. On the host daemon, `resolve_actor_from_profile` normalizes same-account OIDC callers to the exact same canonical `user_id` (`<provider>:<subject>`) as a loopback connection, enabling seamless live prompt mirroring.
  5. If the elected peer sleeps or goes offline, clients automatically re-elect and fail over cleanly; manual **Active Daemon** and **Custom Relay** overrides remain available in Settings.

---

## 2. Data-Synced Notes Overlay (Future-Proof Against Notes Sync Refactors)

Rather than storing files or duplicating conflict resolution inside the WebSocket hub, notes collaborate through a two-phase contract:

1. **Ephemeral Live Phase (`note:<project_id>:<rel_path>`)**:
   - Joining a note room sends a `room_snapshot` containing active peers, cursor lines, and any recent live buffer state.
   - As a device edits, it emits throttled `note_live_update` frames carrying `{ base_version, content?, cursor_line, cursor_col, revision, dirty }`.
   - Receiving devices apply live updates automatically when idle (never interrupting mid-keystroke typing) and display active collaborator/device badges.
2. **Durable Checkpoint Handoff (`note_persisted`)**:
   - Whenever the durable notes layer persists a write (local disk, Google Drive, Git, CloudKit, or a future CRDT/chunked sync engine), the writer emits `note_persisted { persisted_version, content_hash? }`.
   - Other devices in the room immediately refresh from their durable store/API without waiting for background disk or cloud polling intervals.
   - Any upcoming notes sync PR only needs to keep `project_id` + `rel_path` canonical and emit/consume `note_persisted`; no WebSocket schema rewrite is needed.

---

## 3. Teams & Organization Foundation

Multi-user collaboration is built into the wire schema and server hub from Day 1:

- **Tenant Isolation (`CollabScope`)**:
  - Every connection resolves to either `CollabScope::Personal { profile_id }` or `CollabScope::Org { org_id, workspace_id }` (inherited from `CollabConfig.org_id` / `StorageBackendConfig.org_id`).
  - Rooms are internally keyed by `(scope_key, room_id)` so presence, drafts, and note buffers can never cross organization boundaries.
- **Verified Identity & Roles (`CollabActor` + `CollabRole`)**:
  - In OIDC / device-session mode, `user_id` and `email` are bound server-side from `VerifiedOidcIdentity`—clients cannot spoof another teammate's identity.
  - Roles (`Owner`, `Admin`, `Editor`, `Viewer`) are enforced through the `CollabAuthorizer` trait seam. `Viewer` peers may join rooms and observe live presence/drafts/notes read-only, while mutations (`draft_update`, `draft_clear`, `note_live_update`, `note_persisted`) are rejected with `forbidden`. Enterprise plugins (`metrodeck-enterprise`) can swap in Org RBAC / project ACL authorizers without changing the protocol.
- **Same-User Mirroring vs. Teammate Non-Destructive Preview**:
  - Draft rooms store one slot per `user_id` (`HashMap<UserId, CollabDraftState>`).
  - **Same user on 2 devices** (`incoming.updated_by.user_id === self.user_id`): live-mirrors straight into the composer textarea.
  - **Different teammate in an Org** (`incoming.updated_by.user_id !== self.user_id`): never overwrites your local composer; renders a non-destructive live preview strip above the composer so teammates see what others are drafting in real time without colliding.

---

## Wire Endpoints & Configuration

| Endpoint | Method | Purpose |
|---|---|---|
| `/api/v1/collab/ws` | `GET` (WebSocket) | Optional realtime presence, live prompt drafts, and live note overlay |
| `/api/v1/collab/status` | `GET` | Live hub status, active peer count, room count, scope, and config |
| `/api/v1/collab/config` | `PUT` | Persist daemon-side `CollabConfig` (enable/disable, feature flags, `org_id`, `relay_url`) |
