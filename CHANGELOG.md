# Changelog

## [v0.2.32] - 2026-12-13

### Fixes

- **sessions, ui**: Stopped discarding prompts that repeat a recent message (#176), wired the send path to read the server's actual response (#174), and surfaced stranded outbox entries with aborted `in_flight` recovery and `ambiguous_retry` discard (#173).
- **mcp, orchestrator**: Included live sender `entity_id` and MCP reply hints so agents can reliably reply back (#175), and named available sessions when a target cannot be resolved (#169).
- **tmux**: Trusted every workspace directory passed to AGY rather than only `cwd` (#171).
- **collab, infra**: Published all Tailscale and LAN `daemon_endpoints` on explicit self infra records and clarified LAN OIDC errors (#172).

## [v0.2.31] - 2026-12-13

### Features

- **ui**: let Ctrl+Enter force the prompt you just queued (#170)
- **ui**: mark where you left off with a "new messages" divider (#165)
- **collab**: show live signed-in collab devices count and roster in account dropdown (#160)
- **git**: per-account SSH commit signing with the operator's own identity (#161)

### Fixes

- **collab**: broker remote peer WS tickets via local daemon vault and stop Finding election loop (#168)
- **terminal**: show 'session ended' instead of retrying a session that's gone
- **ui**: don't call a delivered prompt "not acknowledged" because the echo is slow (#163)
- **specflow**: serialize state/note saves to eliminate self-inflicted 409 conflicts (#166)
- three ways a prompt or reply went missing (lost sends, vanishing prompts, guillotined turns) (#164)
- **ui**: shimmer the draft text itself instead of appending a second ellipsis (#162)

### Other Changes

- **e2e**: add real 2-client live collab draft sync Playwright E2E flow (#159)

## [v0.2.30] - 2026-12-13

### Features

- **ui**: Added a "New messages" divider marking where you left off in session transcripts (#165).
- **collab**: Added live signed-in collab devices count and roster in the account dropdown (#160).
- **git**: Added per-account SSH commit signing using the operator's own identity (#161).

### Fixes

- **sessions, ui**: Fixed three causes of missing prompts/replies (lost sends, vanishing prompts, guillotined turns) (#164), stopped marking delivered prompts as unacknowledged when the echo is slow (#163), and shimmered the draft text itself instead of appending a second ellipsis (#162).
- **specflow**: Serialized state and note saves to eliminate self-inflicted `409 Conflict` races (#166).

### Tests

- **e2e**: Added a 2-client live collaboration draft sync Playwright E2E flow (#159).

## [v0.2.29] - 2026-12-13

### Features

- **specflow**: Added daemon coordinator queue, history claim, mid-run deltas, and stalemate protection (#157).
- **notifications**: Added `notify_user` MCP tool with native desktop/mobile notifications and configurable chime (#152).

### Fixes

- **federation, ui**: Kept remote sessions listed across sleep and wake transitions (#154).
- **collab, sync**: Resolved cross-device live draft sync drops, `host_node` Homelab election, and Personal-mode `org_mismatch` (#155).
- **ui**: Stopped deleting sent prompts that the agent never acknowledged (#156), and kept click-anchored context menus inside the window (#153).

## [v0.2.28] - 2026-12-12

### Fixes

- **infra, collab**: Stopped Homelab auto-peer duplication in Machines and fixed automatic same-account collaboration discovery and auth (#151).

## [v0.2.27] - 2026-12-12

### Features

- **canvas**: Added drag-and-drop creation, 10 diagram shapes, arrow styles, hotspots, and drag-to-connect (#143).
- **collab, canvas**: Added FigJam-style live multiplayer cursors, selection halos, and 3-way canvas merge (#142).
- **sessions**: Recorded session creation timestamps and ordered the session rail by creation time (#148).

### Fixes

- **ui, updater**: Prevented blank **What's New** modals on Windows by snapshotting open modal notes, bundling a compile-time UI changelog fallback, and preferring embedded release notes over stale local checkouts (#147).
- **ui**: Showed message syncing state while reconnecting (#150), kept session rail order stable across launches with live draft shimmer (#146), and re-measured note editor block widgets so clicks land on the right line (#141).
- **server**: Stopped sessions from staying stuck as Working after `Esc` cancels a turn in tmux (#149).
- **infra, sync**: Added macOS/Windows IP discovery and automatic startup peer publish for Direct Machines and collaboration (#145).

## [v0.2.26] - 2026-12-12

### Features

- **release**: Unified `CHANGELOG.md` release notes pipeline—curated notes now flow automatically into GitHub Releases, `releases.json`, and the in-app **What's New** modal on binary installs (#139).

### Fixes

- **collab, infra, sync**: Fixed Mac/PC Direct Machines discovery and automatic same-account realtime collaboration end-to-end (#140).
- **integrations (macOS)**: Allowed isolated CLI logins to reach the macOS login Keychain (#138).

## [v0.2.25] - 2026-12-12

### Features

- **desktop (macOS)**: Update the desktop app in place instead of opening the DMG and prompting Finder to replace it (#133).

### Fixes

- **server, ui**: Prefer secure OIDC infra routes and preserve local infra health status (#137).

## [v0.2.24] - 2026-12-11

- Release v0.2.24

## [v0.2.23] - 2026-12-11

- Release v0.2.23

## [v0.2.22] - 2026-12-11

- Release v0.2.22

## [v0.2.21] - 2026-12-11

- Release v0.2.21

## [v0.2.20] - 2026-12-11

- Release v0.2.20

## [v0.2.19] - 2026-12-10

- Release v0.2.19

## [v0.2.18] - 2026-12-10

- Release v0.2.18

## [v0.2.17] - 2026-12-09

- Release v0.2.17

## [v0.2.16] - 2026-12-09

- Release v0.2.16

## [v0.2.15] - 2026-12-08

- Release v0.2.15

## [v0.2.14] - 2026-12-08

- Release v0.2.14

## [v0.2.13] - 2026-12-07

- Release v0.2.13

## [v0.2.12] - 2026-12-06

- Release v0.2.12

## [v0.2.11] - 2026-12-06

- Release v0.2.11

## [v0.2.10] - 2026-12-06

- Release v0.2.10

## [v0.2.9] - 2026-12-06

- Release v0.2.9

## [v0.2.8] - 2026-12-06

- Release v0.2.8

## [v0.2.7] - 2026-12-06

- Release v0.2.7

## [v0.2.6] - 2026-12-06

- Release v0.2.6

## [v0.2.5] - 2026-12-06

- Release v0.2.5

## [v0.2.4] - 2026-12-05

- Release v0.2.4

## [v0.2.3] - 2026-12-05

- Release v0.2.3

## [v0.2.2] - 2026-12-05

### Added
- **Tool & Extension Compatibility Contracts**: Extensions, built-in tools, `mdt-*` providers, and custom manifests now declare `min_daemon_version`, `max_daemon_version`, `protocol_version`, and explicit `uses_apis` capabilities.
- **Auto-Upgrade or Auto-Disable on Breaking Updates**: Pressing Update (and daemon startup) automatically upgrades incompatible extensions when a compatible catalog or remote manifest release exists, and automatically disables any broken tool or extension (plus its synced policy/bridge tools) when none exists.
- **Compatibility & Breaking-Change Test Lab**: Added `/api/v1/system/update/compatibility`, `/simulate`, `/self-test` (5-scenario isolated sandbox with ephemeral mock manifest server), and `/api/v1/extensions/reconcile`, plus an interactive Dry-Run Breaking Update Simulator and Isolated Self-Test runner in **Versioning & Updates** and **Extensions & Tools**.

### Fixed & Improved
- **Markdown Release Notes & Remote Restart**: Release notes and changelog in **Versioning & Updates** now render as formatted Markdown; **Restart to Activate** routes remote daemons through `restartSystemDaemon()` instead of WSL2 local restart and cleanly restarts Desktop/Web UI after daemon recovery.
- **Editorial Session & Markdown Polish**: Refined agent reply canvas hierarchy, worklogs, code blocks, and neutral inline code / file chip contrast.

## [v0.2.1] - 2026-12-04

- Release v0.2.1

## [v0.2.0] - 2026-12-04

- Release v0.2.0

All notable changes to **MetroDeck** (Core Daemon, CLI, and Desktop/Mobile App) are documented here.

## [v0.1.0] - 2026-11-29

### Added
- Core control-plane daemon (`metrodeck-daemon`) with durable SQLite event log, offline-first sync outbox, and resumable SSE streaming.
- Persistent `tmux` agent orchestration (`claude`, `agy`, `codex`) with Clawtree-style crash recovery and idle reaping.
- Live multi-account OAuth quota tracking (Claude & Gemini dynamic usage windows) and project-scoped account switching.
- Integrated VS Code workspace (Desktop + embedded VS Code Web) and Branch → Approval Code Review pipeline with MCP tools (`submit_code_review`, `get_review_status`) and live git push-guard shim.
- Unified Versioning & Self-Update system across `metrodeck-daemon`, `metrodeck` CLI, and Vue 3 / Tauri v2 App.
