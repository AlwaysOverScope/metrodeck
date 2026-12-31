# Changelog

## [Unreleased]

## [v0.4.5] - 2026-12-31

### Terminals, Approvals & Sessions

- **Headless Terminal Permission Approvals & Slow Cold-Wake Delivery**: Answering terminal permission prompts from Chat view (before opening the Terminal tab) now works reliably — `metrodeck-pty` responds to standard terminal capability/cursor probes while headless so CLIs don't stall on startup, Claude bypass-mode dialogs accept cleanly (`Accept & Continue` / `Exit`) with arrow-key fallback verification, approving from Chat re-arms live streaming & queue draining, and cold-waking CLIs with large conversations no longer receive premature raw keystrokes before their TUI mounts (#372).
- **Stable Slow & Federated Session Spawns**: Prevented slow or federated session spawns from briefly disappearing and reappearing in the session list during creation (#371).

### Machines, Inbox & Collaboration

- **Spicy Sessions Can View Visible Compute Catalog**: Sessions running in Spicy mode can inspect visible Operator Fleet compute catalog hosts automatically without an extra catalog approval round-trip (#369).
- **Compute Access Approvals Visible Across Projects**: Kept `compute_access` approval cards visible in Inbox regardless of which project is currently selected (#370).
- **Accurate Remote Cursor Tracking**: Kept remote collaborator cursors aligned on the text while typing (#368).

## [v0.4.4] - 2026-12-30

### Chat & Queue

- **Queued Prompts Keep Running While Questions Wait**: Unanswered async `ask_user` / Inbox question cards stay docked above the composer without pausing your prompt queue. Only live blocking terminal or ACP permission prompts hold the queue until answered (#366).

## [v0.4.3] - 2026-12-30

### Highlights

- **Edit Queued Messages in the Prompt Box**: Editing a queued message now takes over the prompt box, so there is room to read it. The message is paused while you edit and the rest of the queue keeps moving. Afterwards your draft comes back and the cursor stays in the box (#361).
- **Typing Can't Trigger Session Shortcuts**: Session shortcuts now need `Alt` (`Alt+C/A/X/N/R/J/K`). Coming back to MetroDeck restores your cursor, and typing with nothing focused goes to the prompt (#289).
- **Fewer Lost Messages**: Fixed races that could drop a message sent right after an interrupt, while steering a running turn, or during a reconnect (#354).
- **New Approvals Show Up Right Away**: A change that arrived during a refresh could stay hidden, such as a new approval missing from the Inbox. MetroDeck now refreshes again (#364).
- **No More False Permission Prompts**: Text that only mentions `[y/n]` or `1. Yes` no longer looks like a permission prompt (#351).

### Machines

- **Jobs Queue**: A board of running, queued and waiting jobs across machines, with live output and Stop (#357).
- **Job Priority & Automatic Machine Choice**: Set a priority per machine and let MetroDeck pick an open one. Jobs queue in order when all are full, limits apply live, and time limits are enforced (#360).
- **Approval Toggle for Isolated Builds**: Machine owners can turn off "Ask before isolated builds" on trusted machines. It stays on by default (#356).
- **Container Image Cleanup**: Agents can list and delete container images on authorized machines, and unused ones are cleaned up (#349).

### Terminals, Chat & Notes

- **Copy Works in Every Terminal**: Reliable copy shortcuts, a Copy button and a context menu in agent and machine terminals (#347).
- **Clickable Sign-In Links**: Long, wrapped sign-in links open from every terminal (#353).
- **Copy Button on Code Blocks**: Appears when you hover over a code block (#352).
- **Presentations & PDF Export**: Slides keep their 1280x720 size and shrink to fit when they overflow, and Markdown PDFs break pages properly (#363).

### Performance & Reliability

- **Multi-Disk Storage, Live Disk I/O & Stall Health Monitoring on Machines**: Extended `ComputeTelemetry` with per-disk `DiskTelemetry` (all local mounts/drives with capacity, DB-disk marker, and live Linux `/proc/diskstats` read/write MB/s + `% busy` utilization), Linux `/proc/pressure/io` PSI `avg10`, cross-platform SQLite probe latency & DB+WAL size, and a 2s Tokio event-loop stall watchdog (5-minute decaying peak). Surfaced automatic stall/saturation alerts and full per-disk + I/O breakdowns on the Machines page (`InfraMonitorView.vue`).
- **Eliminate Intermittent Disconnects & Slow-SSD SQLite Stalls**: Made high-frequency `agent.transcript_updated` pings broadcast-only (`seq: 0`, zero SQLite writes on both local and remote daemons), added non-breaking composite indexes `idx_events_entity_type_seq` and `idx_events_type_seq`, tuned SQLite PRAGMAs (`cache_size`, `mmap_size`, `temp_store = MEMORY`, `journal_size_limit`), expanded the read-only WAL pool to 4 connections and moved 32 read-only store methods off the write lock, offloaded hot `/api/v1/sync`, SSE backlog, `/api/v1/dashboard/overview`, and tmux transcript overlay queries onto `spawn_blocking`, and added a background passive WAL checkpointer + bounded batched `events` pruner.
- **Harden Peer Routing, Mesh Cache Recovery & Telemetry**: Prevented 250–350ms LAN-vs-Tailscale probe races from poisoning OIDC peer caches for 45s, fixed the Windows double-SWR negative mesh cache cascade with 3s empty-mesh TTLs + synchronous refresh + on-demand re-check + automatic invalidation on Tailscale/peer-listener recovery, preferred unified `:8420` Core Daemon endpoints over legacy `:8430` (`0.1.0`) to stop false version ping-pong/auto-sync storms, silenced unauthenticated 30s plaintext-LAN OIDC probe warnings, replaced Linux `df` telemetry forks with `libc::statvfs`, deduplicated 20s stray-tmux warnings, added zero-clone `AcpManager::live_meta()`, and tuned `reqwest` keepalive/pool timeouts.
- **Frontend Network, Reconnect & Reactivity Optimizations**: Batched SSE chunk dispatch and skipped IndexedDB/snapshot churn on ephemeral pings, kept live SSE open across transient `/api/v1/sync` timeouts and short desktop alt-tabs (with 10–15s core timeouts and 40s SSE watchdog), throttled `WorkView` streaming transcript refreshes via `transcriptVersions`, removed the dead `WorkView` `projectGitStatus` poller, capped `DashboardView` git status fan-out with a 30s TTL, bounded `ProjectsView` transcript polls to `limit: 25`, added Tier-2A/2B cooldowns, and avoided unnecessary `App.vue` refresh storms on short tab switches.

## [v0.4.2] - 2026-12-29

- **Macs With the Tailscale App See Their Peers' Sessions Again**: v0.4.1's stricter mesh-VPN check didn't recognise the Tailscale apps' network extension (standalone `io.tailscale.ipn.macsys.network-extension`, App Store `io.tailscale.ipn.macos.network-extension`), so every Tailscale route to a peer looked unverified, sign-in tokens were withheld, and the desktop showed none of the homelab's sessions. Both are now recognised, and a `utun` carrying both Tailscale addresses (CGNAT IPv4 and the `fd7a:115c:a1e0::/48` ULA) counts on its own; NetBird and WireGuard detection on macOS is restored too (#344, #345).

## [v0.4.1] - 2026-12-29

- **Built-In `metrodeck-daemon --pty-server` (Zero-Install Persistent PTY Sidecar)**: `metrodeck-daemon` now embeds the detached `metrodeck-pty` (`mdpty/v1`) sidecar via `--pty-server --socket <path>` — so every self-updated homelab and every Windows/macOS/Linux Desktop installer automatically runs native persistent PTYs out of the box with zero separate binary required, and smoothly migrates idle legacy `tmux` sessions (#341).
- **Regular Terminals on `metrodeck-pty` & Terminal UI Rename**: Local project/host terminals (`/api/v1/terminals`) now persist inside `metrodeck-pty` across Linux, macOS, and Windows (surviving daemon restarts without nested PTYs), and user-facing `"Tmux"` labels across the UI are updated to `"Terminal"` / `"Terminal (PTY)"` with `metrodeck attach` commands (#341).
- **Operator Fleet Reliability & Upload Limits**: Fast-fail when Docker Engine is stopped, raised `/mcp` payload limit to 80 MiB for Operator Fleet uploads, isolated first-reply handling, and exposed `catalog_authorized` (#342).
- **Mobile UX Pass & Idle Compute Spin Fix**: Refined mobile stage/rail layout and eliminated unnecessary idle compute polling spin (#328).
- **Queued Prompt Drain While Waiting on Background Agents**: Ensures queued user prompts drain cleanly when an agent is waiting on background subagents (#340).
- **Security Waves 5 & 6 Hardening**: Hardened peer terminals, terminal WS relay, ACP reaper, runtime hooks, peer federation, cloud sync, collab relay, net routes, peer listener, and self-updater (#337, #339).

## [v0.4.0] - 2026-12-29

- **Native `metrodeck-pty` Persistent Sidecar & Binary Protocol (`mdpty/v1`)**: Replaces per-command `tmux` CLI polling with MetroDeck's own persistent, cross-platform PTY sidecar — **8.6× faster** session spawns, **157.7× faster** input delivery, **64× faster** pane captures, and **119.5× faster** session listings, with direct WebSocket streaming (zero nested `tmux attach-session` PTYs), `0600` Unix sockets on Linux/macOS, and 256-bit token-authenticated loopback TCP on Windows. Agent sessions survive `metrodeck-daemon` restarts and self-updates intact (#325).
- **Idle-Safe Zero-Disruption `tmux` → `metrodeck-pty` Migration**: Existing legacy `tmux` agent sessions continue running seamlessly and are automatically transitioned into `metrodeck-pty` only when idle, unattached, and resumable — harvesting `conversation_id`, spawning & verifying the resumed `metrodeck-pty` session alive **first**, and only then retiring the old `tmux` session. Includes `GET /api/v1/system/terminal/status`, `POST /api/v1/system/terminal/migrate`, and `metrodeck attach` / `terminal-status` / `terminal-migrate` CLI commands (#325).
- **Persistent Regular Terminals Across Daemon Restarts**: Persists regular project/host terminals in SQLite and backs Unix shells with detached `tmux` sessions so interactive terminal tabs survive daemon restarts and upgrades (#327).
- **Operator Fleet Host Resource Budgets & Job Lifecycle Hardening**: Hosts can now enforce aggregate resource budgets across all concurrent compute jobs (`AeComputePolicyPanel`), jobs clean up all transient artifacts/containers cleanly and survive daemon update restarts, with audit logging fixes (#329, #330).
- **Security Wave 2 Hardening**: Hardened Operator Fleet compute grants, sandbox isolation, container engine setup, and CLI auto-updater integrity checks (#332).

## [v0.3.29] - 2026-12-28

- **Prevent Duplicate Concurrent ACP Sessions on Daemon Restart**: Added a 3-layer defense so restarting `metrodeck-daemon` (under `KillMode=process` or separate `systemd-run --user --scope` slices) never leaves an orphaned ACP agent running concurrently alongside a resumed copy: `SIGTERM`/`SIGINT` graceful shutdown (`AcpManager::close_all_sessions`), per-session process groups (`setpgid(0, 0)`) + Linux `PR_SET_PDEATHSIG(SIGTERM)` with `getppid()` race check, and a PID-reuse-safe durable PID/PGID registry (`acp-pids/`) reaped strictly before `resume_interrupted_acp_turns()` (#319).
- **Hardened Windows WSL 2 Docker Fallback & Job Observability**: Fixed Windows container jobs falling back to a stopped Windows `docker.exe` (`//./pipe/dockerDesktopLinuxEngine`) when Docker Engine is running in WSL 2 — probing WSL 2 with a Linux-only `PATH`, `unset DOCKER_CONTEXT`, explicit `unix:///var/run/docker.sock` (plus rootless and `wsl-docker-root:<distro>` fallback), 6s timeout + `CREATE_NO_WINDOW`, and removing the blind `which_exists("docker")` fallback. Added `container_runtime` and `host_version` fields to `ComputeJobRecord` so every job result explicitly reports the chosen engine and executing host version (#320).
- **Fixed Background (`wait=false`) Remote Operator Fleet Jobs Stuck in Queued**: Set `forwarded.wait = true` inside `run_remote_compute_job` (which already executes in the coordinator's background task) so `wait=false` remote jobs return immediately to the caller while tracking `running` → `succeeded`/`failed` with full `exit_code`, stdout/stderr, and artifacts (#323).
- **Self-Healing Stdio MCP Bridge & 1-Click Reconnect MCP**: Disabled stale localhost keep-alive sockets (`.pool_max_idle_per_host(0)`), added progressive connect-phase retries across ~5.5s for daemon restarts, switched stdio reads to async `tokio::io::stdin()`, raised long tool timeouts to 660s, and tightened `/health` watching to 10s (`version@git_sha@instance_id`) to emit `notifications/tools/list_changed`. Added peer-federated `POST /api/v1/agents/{id}/mcp/reconnect` and a 1-click **Reconnect MCP** button in the WorkView session context menu (#322).
- **Accurate `/health` Effective Peer Auth Reporting**: `GET /health` now reports the true active peer auth mode (`oidc` / `auth_required: true`) on non-loopback requests (preventing `peer_federation` from downgrading Desktop peer auth to `Disabled` on probe) and exposes `peer_auth_mode` and `peer_listener_active` on loopback requests (#321).

## [v0.3.29] - 2026-12-28

### Features

- **mcp,work**: self-healing stdio MCP bridge across daemon restarts and 1-click Reconnect MCP action (#322)

### Fixes

- **compute**: always wait for remote host result inside background coordinator task so wait=false jobs complete cleanly (#323)
- **health**: report effective peer auth_mode on non-loopback requests and expose peer_auth_mode (#321)
- **compute**: harden Windows WSL 2 Docker fallback, prevent dead docker.exe fallback, and report container_runtime + host_version on jobs (#320)
- **acp,daemon**: terminate and reap ACP child process groups across daemon restarts (#319)

## [v0.3.28] - 2026-12-28

- **Client Cloud Notes Sync — Preserve `.deck.json` Presentations**: Added `.deck.json` support to `isSyncableNotesRelPath`, `normalizeNoteRelPath`, and `contextPathForSpec` in `clientNotesVault` (`mergeBundle.ts`) so agent-created and cross-device presentation decks are preserved across Google Drive / Client Cloud Notes pulls, edits, and pushes instead of being silently dropped or renamed to `.deck.json.md` (#316).

## [v0.3.28] - 2026-12-28

### Fixes

- **cloud-sync**: allow .deck.json presentations in client cloud vault merge & path normalization (#316)

## [v0.3.27] - 2026-12-28

- **Windows Container Engine Auto-Detection (Docker Desktop & WSL 2)**: On Windows Operator Fleet hosts, MetroDeck now automatically detects and uses whichever container engine is installed and running — probing native Windows Docker/Podman first and falling back seamlessly to Docker/Podman inside installed WSL 2 distros (`wsl-docker:<distro>` / `wsl-podman:<distro>`) with automatic Windows-to-WSL path translation (`/workspace`, `/cache`, `--env-file`) and full container hardening. `operator_fleet_container_engine(action='setup'|'start')` on Windows also finds and starts whichever engine is installed (#315).
- **Calm, Anti-Spam Session Syncing Indicator**: Added a subtle `Syncing…` / `Reconnecting…` indicator pill in the Work stage header that only appears when important syncs (`switch`, `reconnect`, `resume`, `manual`) take noticeable time (`>= 450ms`) or routine background syncs genuinely stall (`>= 2.2s`, with a 12s cooldown), holds a 400ms minimum dwell to prevent single-frame flashes, removes redundant double-fetching on session switch, and skips pointless refetches on fresh idle live-SSE sessions (#313).
- **Fast Post-Update Terminal Session Recovery**: Prevented `api_list_terminals` from caching an empty `[]` peer terminal list for up to 30s while peers are restarting/unreachable, invalidated the peer terminal cache and emitted `terminal.peer_synced` on peer probe/SSE recovery, persisted `vmTerminals` in IndexedDB (`WorkspaceOfflineSnapshot`) for instant post-reload hydration, and prioritized `listVmTerminals` first in workspace refreshes (#313).
- **Live MCP Tool Discovery, 16 GiB Default Job Memory & Single-File Sync**: Updated `mcp-stdio` to forward `tools/list` to the live daemon (with local fallback) and emit `notifications/tools/list_changed` on daemon upgrades so long-lived sessions pick up new tools like `operator_fleet_container_engine` automatically; raised default Operator Fleet job and container-VM memory from 4 GiB / 8 GiB to 16 GiB (`16384 MiB`); and enhanced `sync_archive_path` to ship plain single regular files in addition to `.tar`/`.tar.gz` archives (#314).
- **CI Release Pipeline**: Switched the `darwin-aarch64` build runner from `macos-15` to `macos-latest` (#312).

## [v0.3.27] - 2026-12-28

### Features

- **compute**: auto-detect Docker Desktop or WSL 2 Docker/Podman on Windows (#315)
- **work,terminals**: add calm session syncing indicator and speed up post-update terminal recovery (#313)
- **fleet,mcp**: live MCP tools/list forwarding, 16 GiB default memory, single-file sync (#314)

### Other Changes

- **release**: switch macOS desktop/core/tools runner from macos-15 to macos-latest (#312)

## [v0.3.26] - 2026-12-28

- **MetroDeck-Managed Container Engine Lifecycle (`operator_fleet_container_engine`)**: Added operator-approved `container_engine_setup` (`compute.container_engine.manage.<infra_id>`) with cross-host signed `ComputeDelegatedGrant` verification, `operator_fleet_container_engine` MCP tool (`status`, `setup`, `start`, `stop`, `teardown`), and `/api/v1/compute/container-engine` + `/infra/v1/compute/container-engine` endpoints. Runs strictly allowlisted host commands (`brew install docker colima`, `colima start/stop/delete --profile metrodeck --cpu ... --memory ... --disk ...`) outside `sandbox-exec` and `RLIMIT_FSIZE`, and auto-discovers `~/.colima/metrodeck/docker.sock` (plus default Colima/OrbStack sockets and `/opt/homebrew/bin`).
- **macOS Seatbelt + Homebrew Compatibility & Higher Default Disk Limit**: Exported `HOMEBREW_NO_SANDBOX=1` inside macOS Seatbelt `sandbox_dir` jobs so `brew` no longer crashes on nested `sandbox-exec: sandbox_apply: Operation not permitted` while MetroDeck's outer Seatbelt profile still blocks sensitive owner folders (`~/Desktop`, `~/Documents`, `~/Downloads`, `~/.ssh`, `~/.aws`, `~/.gnupg`, Keychains, etc.). Raised default `max_disk_mb` from 10 GiB to 64 GiB (configurable up to 1 TiB).
- **Enforced CPU, Memory & Disk Limits on `sandbox_dir` (macOS & Linux)**: Added a Unix process-group resource watchdog enforcing hard RSS memory limits (`memory_limit_exceeded`), active `SIGSTOP`/`SIGCONT` CPU quota throttling against `max_cpus`, and `sandbox_dir` total directory size enforcement (`disk_limit_exceeded`) alongside `RLIMIT_FSIZE` and `nice`, reported transparently as `process_group_watchdog_and_rlimit`.

## [v0.3.25] - 2026-12-28

- **Default Agent Driving & `WaitingOnSubagents` Responsiveness**: Sessions waiting on background subagents or tasks (both tmux and ACP) now answer incoming user and inter-agent messages immediately without cancelling running background work, with fixed `pane_looks_busy` detection for background-subagent lines, ACP turn-end tail-draining, and automatic `queue_supervisor` draining and stale-`Working` recovery.
- **Busy-Machine Terminal Retention**: Aligned peer terminal retention grace to 10 minutes (matching federated sessions), raised per-peer terminal fetch timeout to 5s, prevented error payloads from clearing cached terminals, and added client-side terminal reconciliation so terminals in Sessions no longer disappear when a machine is under heavy load.
- **Ctrl+Enter Queue Head Targeting**: Pressing `Ctrl+Enter` / `Cmd+Enter` with an empty composer now highlights and sends the first (FIFO head) runnable queued message rather than the most recent item across Work and SpecFlow.
- **Operator Fleet Reliability, Isolation & Windows Hardening**:
  - Host container capability now requires a reachable container engine (`docker info` / `podman info`), preventing Homebrew/CLI-only installs from locking out `sandbox_dir` jobs, with explicit operator-approved `sandbox_dir` overrides.
  - Hardened Windows Operator Fleet execution (Docker `-v` verbatim path normalization, Windows `sandbox_dir` env and `cmd /C` fallback, `.cmd`/`.bat` tool detection, process-tree termination, and upgrade guidance for pre-v0.3.24 hosts).
  - Added per-job `priority` (`low` / `normal` / `high`), target-host CPU ceiling validation, explicit `limits_enforcement` and `isolation_details` reporting, macOS Seatbelt (`sandbox-exec`) & Linux `bwrap` OS sandboxing for `sandbox_dir`, and `sync_workspace` archive/commit/dry-run manifests.
  - Deduplicated repeated pending/active Operator Fleet & access approval prompts, added `POST /api/v1/mcp/tokens/revoke` for live MCP token revocation/key rotation, and persisted in-flight inter-session messages across daemon restarts with `[MetroDeck Delivery Failed]` sender notifications.
- **Release Completeness Gate**: CI now verifies all platform release binaries are built before publishing tags, and the daemon updater only advertises updates once a downloadable binary exists for the host's target triple.

## [v0.3.24] - 2026-12-27

### Features

- **operator-fleet, compute**: Added per-job resource limits (`max_cpus`, `max_memory_mb`, `max_disk_mb`, clamped to host policy ceilings with documented defaults) and persistent named `cache_volume` mounts (`/cache` and `$METRODECK_CACHE_DIR`) on `operator_fleet_run` so build caches and outputs persist across jobs (#306).

### Security

- **mcp**: Removed signed MCP session tokens from `?token=` request URLs — `ae-daemon --mcp` now sends `AE_MCP_TOKEN` in the `X-MetroDeck-Mcp-Token` header, and all MCP HTTP/decode errors strip URLs and redact sensitive query parameters and token strings so session tokens never leak into transcripts or logs (#306).

### Fixes

- **operator-fleet, compute**: Fixed approved remote `isolated_build` jobs being rejected with HTTP 403 on the target machine. Coordinating daemons now attach a signed, time-bounded `ComputeDelegatedGrant` proof bound to the requesting session, target host, tier, rule ID, and expiry; target hosts verify it strictly while preserving local Kill Switch/Paused precedence (`503 host_paused_or_cut_off`), explicit local `Deny` rules, and remote revocation on rule deletion. Linux `--cap-drop=ALL` containers now also run as the daemon's non-root `uid:gid` so `0700` `/workspace` and `/cache` bind mounts stay writable (#306).
- **queue**: "Send now" on a queued prompt can no longer lose the message when a peer connection drops or a busy host takes longer than 15s — delivery now runs on an independent task, returns failed items to the front of the queue, and waits up to 90s/100s (#305).
- **integrations**: "Sync all sessions" now forwards `?infra_id=` to the machine hosting those sessions, skips sessions already using the target account, and surfaces per-machine sync actions with accurate counts (#304).
- **updates, work, chat**: Gated "What's New" to this client's own `appVersion` so connecting to a newer remote daemon never opens release notes before this client updates; hardened VM subway-mode chat against overloaded/disconnected VMs (bounded peer timeouts, authoritative `items` in `waiting_for_infra` acks, stable Queue Tray pinning across reconnect retries, and clean error messages); and unwrapped Claude Code's `<pasted_content id="...">` tags in transcripts and chat rendering (#303).

## [Unreleased]

## [v0.3.23] - 2026-12-26

### Features

- **daemon, claude**: The daemon now keeps Claude Code up to date itself. It runs `claude update` 5 minutes after starting and then every 6 hours. Claude Code's own updater only runs inside interactive sessions and can be switched off, which left the homelab 100 releases behind, where "latest Opus" still meant Opus 5.0. New and restarted sessions use the updated CLI. Set `METRODECK_DISABLE_CLI_AUTO_UPDATE=1` to opt out.
- **daemon, claude, models**: After Claude Code updates, existing sessions move onto the new version too. The daemon restarts each Claude session that is still running an older CLI, but only once it is idle (never mid-turn, never with a pending prompt, permission dialog or half-typed message), and resumes its conversation. Each restart shows a notice. Claude sessions with no model picked are now always launched with `--model default`, because resuming a conversation otherwise keeps the model it started with. That is why sessions stayed on Opus 5.0 after the CLI was updated. Set `METRODECK_DISABLE_CLI_AUTO_RESTART=1` to keep updating without restarting.

### Fixes

- **work, tmux, desktop**: Terminals for sessions on another machine (for example the homelab) now load in the macOS app. The app's web view tried to open a plain `ws://` connection straight to that machine's LAN or Tailscale address, and macOS blocked it before any traffic left the Mac, so the terminal sat on "Reconnecting" forever. The terminal now connects only to your own MetroDeck daemon, which relays it to the session's machine.
- **net, collab, desktop**: MetroDeck now hands the macOS app addresses its web view can actually open. macOS App Transport Security allows plaintext connections to `*.ts.net` names and LAN IPs but blocks Tailscale/NetBird IPs (`100.x`, `fd7a:…`), and MetroDeck had been preferring exactly those IPs. Collab and other direct connections now prefer the Tailscale hostname.
- **work, tmux, federation**: Terminals for sessions on another machine no longer dead-end with `[tmux error] not found: agent session …`. When that machine was slow to prepare the terminal (more than 6 seconds, common when it has to resume an idle session), the app gave up and attached to your local daemon, which can't reach remote tmux sessions. It now waits up to 20 seconds, then shows "Waiting for <machine> to answer…" and keeps retrying that machine.
- **work, models**: The model picker now lists the current Claude models (Opus 5.6, Sonnet 5.6, Haiku 5.5, Fable 5.2, plus Opus 5.5 and Sonnet 5.5) instead of the 4.x generation. When a session uses "latest" or the default, its badge shows the exact version it is running, taken from its newest reply. Versions are always explicit, so `claude-opus-5` reads "Opus 5.0" and can't be mistaken for 5.5.
- **machines, federation**: A remote machine no longer shows as offline while it's answering. When a machine's endpoint list changed, its old reachability result stayed in the cache, and the Machines status could read that stale failure instead of the current result. So a healthy homelab flickered between online and offline even while its sessions were loading. Stale entries are now dropped, and the status always uses the newest check.
- **daemon, ids**: Fixed IDs colliding when two were created close together. Short IDs (questions, approvals, terminals, collab clients, note versions and more) took the first characters of a time-ordered UUID, which are the timestamp. Two IDs made in the same millisecond (or, for some, the same minute) came out identical, so for example a second `ask_user` question could fail to save. They now use the UUID's random part.
- **ci**: Release builds now survive brief outages of GitHub's artifact service: each build upload gets a second attempt after 90 seconds.

## [v0.3.22] - 2026-12-25

### Features

- **notes, presentations, mcp**: Added first-class **Presentations (`.deck.json`)** note type across Notes/Projects, SpecFlow, backend vault/sync, and MCP (#295):
  - **Slide Builder (PowerPoint-style)**: 8 structured layouts, 5 themes, direct click-to-edit 16:9 canvas, slide filmstrip (add, layout picker, reorder, duplicate, delete), collapsible speaker notes, undo/redo, and fullscreen Presenter Mode with keyboard navigation and speaker notes HUD.
  - **HTML-Driven Slides**: Custom HTML/CSS/JS slides (with deck-level shared CSS and theme CSS variables) rendered safely inside a sandboxed 16:9 iframe with Split / Preview / Code tabs — freely mixable with structured slides in the same deck.
  - **Zero-dependency Exports**: Native widescreen 16:9 PowerPoint (`.pptx`), multi-page PDF (`.pdf`), and standalone offline HTML (`.html`) exports with Save As and export completion notifications.
  - **Backend & MCP (`presentation_define`)**: Full `.deck.json` vault scanning, version history summaries, twin `.context` pairing, cloud/storage sync with 3-way structural slide-ID conflict merging, and the new `presentation_define` MCP tool so agents can create or upsert slides in structured or HTML mode.

### Fixes

- **work, sync, federation**: Question prompts (`ask_user` / `user_question` cards and live TUI/ACP interactive prompts) now stay docked steadily without randomly disappearing and reappearing while actions are running (#296):
  - Immediately patches and invalidates both `federated_approvals_swr` and `federated_approvals_fallback_cache` whenever remote `approval.*` SSE events arrive or remote decisions complete, and extends transient peer timeout fallback grace from `12s` to `90s`.
  - Added `reconcileApprovalsSnapshot` with a 90s pending-absence grace window so pending questions survive stale/incomplete polls during active actions while still clearing immediately once answered or dismissed.
  - Kept live interactive prompts docked across `working` / `waiting_on_subagents` status updates, prevented sidebar `prefetchOnly` transcript fetches from clearing active prompts, and preserved typed Q&A answers/selections across re-renders.

## [v0.3.21] - 2026-12-25

### Features

- **work, acp, tmux, models**: Added top-level Model & Reasoning Effort selection when creating new Claude, AGY (including Gemini Helium), or Codex sessions — plus live model/effort switching on active ACP and tmux sessions directly from the chat composer pill and session `⋯` menu:
  - Extended `PATCH /api/v1/agents/{id}` with validated `model`, `effort`, and `restart_tmux` fields (with multi-client SSE `agent.updated` sync and peer federation proxying).
  - Added live `AcpManager::set_session_model` (`session/set_model`) for StandardAcp (AGY) so model switches apply in-place without disrupting running subagents, while Claude/Codex ACP sessions respawn on the next turn preserving conversation history and tmux sessions offer one-click **Save & Restart** (relaunching with updated `--model`/`--effort` and resuming the conversation).
  - Wired `--model` and `-c model_reasoning_effort=...` support for Codex across both ACP (`codex app-server`) and tmux launchers, plus Custom Model ID input for any runtime.
- **acp, engine, work**: Sending a follow-up while an ACP session is mid-turn ("Send now" on a queued prompt, or `Ctrl+Enter` in the composer) now steers the running turn instead of interrupting it, for AGY, Claude and Codex sessions. Interrupting is only the fallback. Tooltips now say which behaviour you'll get for ACP vs tmux sessions (#293).

### Fixes

- **canvas, macos**: Trackpad pinch-to-zoom now works in diagrams in the macOS app. WebKit reports a pinch as `gesturestart`/`gesturechange` events rather than Ctrl+wheel, which the canvas didn't handle, so pinching did nothing on Mac.
- **ci, release, macos**: A release no longer publishes when a platform build was cancelled. v0.3.20 shipped without its macOS app and Core/Tools downloads because GitHub never assigned a macOS runner, and the publish step only stopped on outright failures. Cancelled builds now block publishing; re-run the failed jobs to finish the release.
- **updater, macos**: The desktop app no longer tries to rebuild the daemon from source when a release has no download for its platform. It now reports the missing download instead of failing with `failed to run cargo build`. Source updates only happen when the daemon itself runs from a source checkout, and they now find `cargo` and `npm` in rustup and Homebrew folders even when MetroDeck wasn't started from a terminal.

## [v0.3.20] - 2026-12-23

### Improvements

- **ui, performance**: Eliminated main-thread CPU, layout, style-recalc, and polling-storm lag spikes surfaced by CDP profiling (#285):
  - Fixed a self-feeding Vue 3 reactive watcher storm in `WorkView.vue` where tuple-returning getters (`watch(() => [workMode, activeSession?.entityId])`, `watch(() => [activeSession?.entityId, activeSession?.status])`, etc.) returned fresh array references on every `activeSession` recompute, firing `/background`, `/transcript`, `/queue`, and `scrollChatToBottom` ~65–130 times/sec while a session was working; converted them to multi-source getter arrays (`watch([() => a, () => b])`) and diff-checked `bgActivityByAgent` writes.
  - Hoisted shared `Intl.DateTimeFormat` instances with minute/day-bucket caches in `sessionTiming.ts` (`formatExactClock`, `formatRelativeAgeShort`), cutting ~1.2s of scrolling/typing CPU overhead to sub-millisecond.
  - Added a zero-write / zero-DOM-read capped-draft & forward-typing fast path in `resizeTextareaToContent` (`composerResize.ts`), rAF-coalesced composer `@input` resizes, and skipped unnecessary `stream.clientHeight` reads and collab cursor ticks in `autoResizeComposer` (`WorkView.vue`).
  - Switched `.ae-shimmer-text` (`global.css`) and `.session-row__skeleton` (`WorkView.vue`) animations from non-composited `background-position` to GPU-composited `opacity`, deferred background sidebar preview prefetches while scrolling, and fast-pathed `hasActiveDomSelection` when typing in inputs/textareas.

### Fixes

- **acp, interrupt-send, subagents**: Prevented Interrupt/Force Send (`immediate: true`) from killing running ACP subagents (#286):
  - Added `AcpManager::has_active_turn` (`acp.rs`) and guarded `AcpManager::cancel_turn` against emitting stray `session/cancel` / `interrupt` frames when an ACP session is in `WaitingOnSubagents` with no active parent turn or pending permission, skipping the 300ms post-interrupt delay in `engine.rs` when `cancel_turn` is a no-op.
  - Treated clean JSON-RPC cancellation errors (`-32800` / `"Request cancelled"` / `"cancelled"`) as a graceful `cancelled` turn instead of recycling/killing the live ACP child process (`recycle_failed_handle`).
- **ui, work, overflow**: Fixed horizontal overflow without ellipsis in Work's sessions list (`.rail-scroll`, `.rail-section`, `.ws-vm-folder`, `.session-list`, `.session-row`, `.session-row__preview`, `.session-row__name`, `.session-row__state`) and the bottom working status indicator (`.t3-working-row`, `.t3-working-activity`, `.t3-working-activity__label`, `.t3-bg-badge`, `.t3-interrupt-link`) in `WorkView.vue` (#286).
- **ui, canvas, ci**: Changed `.board-stage` (`AeCanvasBoard.vue`) and `.sf-stage-body`/`.sf-canvas-wrap` (`SpecFlowView.vue`) from `overflow: hidden` to `overflow: clip` so browser `scrollIntoView` can never programmatically scroll the infinite canvas stage off-screen or desync connector/node pointer hit-testing; consolidated macOS `darwin-aarch64` Core + Tools + Desktop release builds onto a single `macos-15` runner to eliminate 3-way macOS runner queue cancellations.

## [v0.3.19] - 2026-12-22

### Features

- **work, updates, security**: Show live **"Machine is updating"** status in Work's sessions list (both inline inside each machine folder and as a compact `Updating` badge in the folder header) whenever a local or remote daemon is downloading, installing, or restarting for an update (#282).
- **daemon, auth, telemetry**: Moved the live daemon updating signal (`updating`, `update_state`, `update_message`, `update_target_version`, `update_started_at`) strictly behind auth-guarded endpoints (`GET /infra/v1/telemetry`, `GET /api/v1/local-infra`, `GET /api/v1/system/update/status`, and authenticated SSE `system.update_state_changed` / `infra.update_state_changed`) instead of public `/infra/v1/info`, kept `restarting` active right through self-restart shutdown, and prevented peer health probes from prematurely clearing active update phases while downloading or restarting (#282).

### Fixes

- **ui, chat, scroll**: Fixed chat wheel-scroll lockups, composer typing jitter at the bottom, and small scroll-ups jumping back down (#284):
  - Removed `content-visibility: auto; contain-intrinsic-size: auto 96px;` from `.t3-turn` (`AeChatFeed.vue`) so scrolling upward through rendered transcript pages no longer expands placeholders above an `overflow-anchor: none` stream and fights wheel scrolling.
  - Held the composer wrapper's `minHeight` steady during `resizeTextareaToContent`'s `height: auto` measurement (`composerResize.ts`, `WorkView.vue`) so typing in a multi-line draft no longer bounces the flex-sibling chat stream up and back down on every keystroke.
  - Synced `lastStreamClientHeight` on programmatic scrolls/anchors so the first scroll-up after opening a session or resizing isn't swallowed as a viewport resize, tracked `isStreamPointerDown` while dragging the scrollbar, routed `pinStreamToBottomIfFollowing` through `shouldAutoScrollOnUpdate`, required deliberate downward movement to re-pin after scrolling up, and lowered the programmatic-scroll upward-escape threshold from `6px` to `2px`.
- **acp, subagents, background-tasks**: Fixed subagents and background tasks disappearing or failing to appear in ACP sessions (#283):
  - Tracked AGY `send_message` subagent revivals while preserving original role names, handled targeted `manage_subagents`/`manage_task` `kill` calls, extracted `Task Description:` command labels, stripped `Created At:`/`Completed At:` headers to avoid false-positive matches in command/file output, and raised the cached AGY transcript scan tail to `4 MiB`.
  - Checked each AGY background task's own `.system_generated/tasks/<id>.log` mtime and extended the silence bound to `15m` while the parent ACP child process is live so long tool calls and quiet background commands no longer vanish at 3 minutes.
  - Added a live `AcpManager::session_id` fallback before SQLite `conversation_id` syncs, included `<HOME>/.claude` fallback for non-`host-native` Claude integrations, and hid tmux-only actions in the Work Background Activity panel for ACP sessions.

## [v0.3.18] - 2026-12-22

### Features

- **ui, composer**: Show circular upload progress on pasted screenshots with eager non-blocking send (#279).
- **capsules, subagent-pool**: Add transferable harness-versioned agent capsules and long-lived subagent pool (#265).

### Improvements

- **ui, performance, scroll**: Eliminated chat, SpecFlow, and terminal scroll lag across desktop and mobile (#280):
  - Fixed `AeMarkdown` mounting a per-message `ResizeObserver` and global `window.resize` listener that fired forced-layout table checks on every `content-visibility: auto` turn revealed during scrolling (now lazily attached only for table-containing messages on narrow/Android viewports via a single shared rAF-coalesced `window.resize` listener with two-pass read/write batching and non-zero width deduplication).
  - Eliminated `AeMarkdown`'s O(messages × agents) reactive watcher storm on every SSE fleet status tick by short-circuiting before reading `app.agents` when a message contains no agent-id markers and using an O(1) lookup map with diff-checked DOM updates.
  - Made `WorkView`'s `.stage-stream` `@scroll` listener `.passive`, hoisted a shared `Intl.DateTimeFormat` + bounded cache in `formatChatTime`, memoized `AeChatFeed` turn rows (`v-memo`) and `activitySummaryCache`, stabilized `<AeChatFeed>` event handlers, switched `transcriptCache` to `shallowReactive` (and removed `{ deep: true }` on `app.prefetchedTranscripts`), and avoided synchronous main-thread `JSON.parse(JSON.stringify(...))` during plain IndexedDB transcript saves.
  - Changed global `text-rendering` from `optimizeLegibility` to `auto`, paused `cursorBlink` + added `contain: strict` on hidden warm tmux panes, and replaced per-card `backdrop-filter: blur(20px)` on `.thread-bubble` with opaque elevated surfaces.

### Fixes

- **acp, timeout**: Switched `StandardAcp` (`agy --acp`) `session/prompt` turns from a hard 1800s wall-clock deadline to the activity-aware silence timeout (`await_turn_until_child_goes_silent`), anchored each turn's silence window at turn start so sessions idle for >30m between turns never insta-time out on the next prompt, and paused the silence timer while waiting on a pending human permission approval (#281).
- **tmux, force-send, claude**: Prevented Force Send (`immediate: true`) and `DraftUnsent` retries from concatenating Prompt 2 onto an Escape-restored Prompt 1 (`<prompt 1><prompt 2>`) or duplicating an unsent prompt (`<prompt><prompt>`): `interrupt_tmux_session` now waits for Claude/AGY busy chrome to settle after `Escape` and clears any restored draft left in the input box, and `send_prompt_to_tmux` inspects the active input box before pasting (`classify_pre_paste_input_box`) to clear stale/restored/opaque drafts (`C-e`+`C-u`, with guarded `C-c` only for confirmed idle Claude multi-line/pasted drafts) or press `Enter` directly when the exact target prompt is already drafted (#273).
- **federation, terminals, attachments**: Parity per-peer terminal sync and forward pasted screenshots to peer agent host (#278).
- **terminals, ui**: Keep peer terminals in their machine folder and prevent cross-project terminal bleed (#277).

## [v0.3.17] - 2026-12-20

### Features

- **canvas**: allow copying, cutting, and pasting across diagrams (#275)
- **notes**: drag-and-drop sidebar reorganization (reorder + folder moves) in SpecFlow and Notes (#274)
- **canvas**: add Export Selected (PDF & PNG) for sections, single nodes, and node groups (#271)
- **canvas**: add single-edge N/E/S/W resizing and remove Ctrl-arrow overlay (#270)

### Fixes

- **notes**: restore each project's exact last-open note or diagram when switching projects (#276)
- **canvas**: persist per-diagram viewport positions across switches and reloads (#272)
- **linux,windows,infra,tmux**: cgroup legacy migration, self-infra waiting-for-machine fix, test tmux isolation, and Windows git/log fixes (#269)

## [v0.3.16] - 2026-12-20

### Features

- **canvas**: Added single-edge N/E/S/W resizing and removed the Ctrl-arrow overlay (#270).

### Fixes

- **linux, cgroups, headroom**: Automatically migrated pre-existing leftover `tmux`/agent processes out of `ae-daemon.service`'s cgroup into `metrodeck-agents.slice/legacy-agents` (with `nice +10` and lowest best-effort `ioprio`) on Linux daemon startup *before* raising `CPUWeight=500`, preventing legacy builds from inheriting daemon priority and starving `tailscaled` or `sshd` (#269).
- **federation, messaging**: Fixed standalone machines (e.g. `homelab-5ee2ef81`) misidentifying themselves as offline and parking submitted prompts in `waiting_for_infra` ("waiting for machine") when `local_machine_infra_id` differed from the standalone infra ID: `is_self_machine_infra` now matches non-loopback self endpoints from `local_host_infra_config`, `engine::prompt_agent_with_command_id` never blocks local self-hosted sessions as offline, and `reconcile_remote_infra_health_once` heals stale `Offline` self records and drains any parked prompts (#269).
- **tmux, testing**: Permanently isolated Rust unit tests (`#[cfg(test)]` per-process `metrodeck-test-<pid>` socket with `atexit` `kill-server` cleanup) and Playwright UI E2E runs (`AE_TMUX_SOCKET=mdt-ui-e2e-<pid>` + teardown `kill-server`) from the host's default live tmux server so test runs can never leak `ae-backend-worker-*` or `ae-specflow-coordinator-*` sessions (#269).
- **windows, git, logging**: Preserved essential Windows OS runtime variables (`SYSTEMROOT`, `WINDIR`, `COMSPEC`, `TEMP`, `USERPROFILE`, etc.) after `env_clear()` in isolated `git` invocations (fixing `getaddrinfo() thread failed to start`), switched Windows `core.hooksPath` to `NUL` (eliminating `/dev/null` warnings), added exponential backoff (60s → 600s) + in-lock re-checking + non-spammy logging for failed synced-repo auto-clones, and rotated `daemon.log` to `daemon.log.prev` on startup when `> 5 MiB` (#269).

## [v0.3.15] - 2026-12-20

### Improvements

- **daemon, performance, sql**: Hardened `metrodeck-daemon` against CPU/disk overload stalls when multiple agents run heavy builds simultaneously (#264):
  - Cached `daemon_effective_oidc_audiences` per `AppState` keyed by a lock-free `Store::system_settings_version()` counter (and read the stored profile directly without scanning vault files on disk), so `GET /health` and `daemon_auth_middleware` on OIDC nodes (`homelab`) never block on SQLite or disk I/O.
  - Added a dedicated read-only SQLite WAL connection (`Store::read_conn`) for file-backed databases so concurrent reads (`/api/v1/agents`, `/transcript`, SSE catch-up, settings) never stall behind SQLite write transactions or WAL checkpoints.
  - Offloaded transcript directory scans and SQLite receipt/event overlays in `api_agent_transcript` onto `tokio::task::spawn_blocking`.
- **linux, cgroups, headroom**: Reserved OS-level CPU, I/O, and memory headroom for `metrodeck-daemon` on Linux (#264):
  - Added `CPUWeight=500`, `IOWeight=500`, and `MemoryLow=256M` to `scripts/install-standalone.sh` and Linux Host-mode systemd units (and applied them live at startup for existing systemd `--user` installs).
  - Created `metrodeck-agents.slice` (`CPUWeight=50`, `IOWeight=50`, `CPUQuota=<max_cpu_pct*cores>%`, `MemoryHigh=85%`) honoring `compute_policy.max_cpu_pct` (default `75%`) and launched spawned ACP and tmux agent workloads inside the bounded slice with `nice +10` and lowest best-effort `ionice` so runaway builds can never starve the daemon or SSH.
- **federation, resiliency**: Raised peer `GET` proxy timeout from `8s` to `15s` (preventing `502` transcript timeouts under heavy load), raised peer health probe timeout from `1.5s` to `3s` (with early-exit racing keeping healthy LAN/Tailscale probes at ~2–5ms), and added 1-retry hysteresis before flipping a previously-online peer to offline (#264).
- **tmux, transcripts, performance**: Eliminated long-session history lag while keeping all warm tmux connections alive for instant session/tab switching (#268):
  - Lowered tmux `history-limit` (`10000` → `2500`) and xterm.js scrollback (`5000` → `2000` desktop, `1500` → `600` mobile), switched the tmux PTY WebSocket reader to a bounded 64-chunk (`1 MiB`) backpressure channel, and throttled background warm-pane xterm flushes to 250ms (flushing synchronously on pane activation so switching back is instant).
  - Replaced eager background full-file JSONL transcript parsing (and startup full-prewarming on `>= 512 KiB` files) with a bounded LRU tail-slice cache (`512 KiB` → `1.5 MiB` → `4 MiB` adaptive windows) and on-demand full hydration via `before_id` when scrolling up into older history.
  - Removed the 260ms `partial` auto-refetch loop in `WorkView.vue` and added pinned-bottom DOM history window trimming (`> 240` desktop / `> 140` mobile messages trimmed back to the newest `90` / `60` when pinned at bottom) so browser DOM size stays bounded on long sessions.

### Fixes

- **messaging, transcript, overlays**: Fixed previously typed prompts reappearing and sticking to the bottom of tmux and ACP chats (#267):
  - Added `Store::list_events_for_entity_by_types` so 180ms `agent.transcript_updated` streaming bursts can never crowd out `agent.prompted` / `agent.prompt_retracted` / `agent.status_changed` lifecycle events.
  - Added a `max_echoed_seq` high-water watermark in `drop_echoed_prompts`, `agent.prompt_retracted` suppression, `reset_seq` advancement on clean `Idle` transitions, tail-window floor checks, local slash-command filtering (`/compact`, `/clear`, `/model`, `/status`, `/help`, `/goal`), a 180s hard age ceiling + assistant-reply timestamp cutoff even while busy, and timestamp-aware repeated-prompt matching in `compute_unconsumed_queued_prompts`.
  - Fixed Claude JSONL `claude_live_queue` permanently pinning stale entries by removing matched `attachment`/`queued_command` items, skipping internal `<task-notification>` XML envelopes on `remove`/`dequeue`, evicting entries superseded by completed assistant turns or `[Request interrupted by user]`, and suppressing `claude-q-*` overlays when idle.
  - Stripped `[MetroDeck System Notice: ...]` prefixes in `normalize_prompt_text`, preserved receipts/echo matching for image-only prompts, and bounded `created_at: None` receipt matching in `annotate_prompt_receipts`.
- **acp, responses, sessions**: Fixed duplicated ACP assistant responses and concurrent session races (#267):
  - Fixed Claude `stream-json` multi-step turns copying `result_text` back into an empty step-1 tool-call slot (`assistant_idx`) when the final answer had already streamed into a subsequent assistant message, and added whitespace-safe turn-wide deduplication in Claude `"assistant"` and Codex `"item/completed"` frames.
  - Suppressed `session/load` history replay `session/update` notifications via `loading_session` (`AtomicBool`), cleared `retained` transcripts on fresh `session/new`, serialized turns per agent before `ensure_session` via a manager-level turn mutex (propagating `command_id` into `live.messages`), fixed case-insensitive `[Attached image:` parsing with `/api/v1/agents/{id}/media` URLs, and anchored `merge_acp_disk_and_live_messages` on `live.first()` with `±30s` seam matching and timestamp-bounded overlap checks.
- **tmux, queue, dispatch**: Hardened prompt receipts, queue persistence, and delivery failure handling (#267):
  - Recorded `PromptReceipt` only on actual local `agent.prompted` dispatch (propagating `command_id` across `push_front_queued_prompt`, `send_queued_prompt_now`, and all queue drainers) and emitted `agent.prompt_retracted` on failed tmux delivery (`DraftUnsent` now returns `Err`), AGY `executor_busy` re-queues, and cooldown supersedes.
  - Eliminated the `prompt_queue_map()` pop-last SQLite re-hydration gap, kept ACP status continuously `Working` across post-turn queue drains, checked `is_turn_watcher_active` + `try_enter_exclusive` in `prompt_agent_with_command_id`, guarded `dispatch_next_queued_prompt` with `agent_prompt_dispatch_lock`, closed ACP sessions on `set_agent_integration`, checked local queues before proxying `send_queued_prompt_now`, merged local `waiting_for_infra` items into federated `GET /transcript`, preserved FIFO order in local `drain_prompts_waiting_for_infra`, and stopped permanent 4xx / `CommandAck { ok: false }` peer rejections from re-entering `waiting_for_infra` poison loops.
- **ui, correlation, pagination, drafts**: Hardened frontend message lifecycle, transcript caching, and collaborative draft clearing (#267):
  - Dropped stale `pending-ev-*` overlays older than the newest real user message in `correlateTranscript`, skipped `pending-ev-*` in `newestDeliveredUserTimestamp`, added 30s clock-skew slack + wider echo candidate scanning, supported image-only and short multi-line prompt matching, settled local slash commands and `/goal` on ack, persisted `accepted` state with reactive age/supersession settling, isolated `localPendingPrompts` across `settings.serverUrl` switches, gave `failed` outbox prompts a single home in the feed, retained in-flight `opt-q-*` items in `setAgentQueue`, promoted `willQueue` -> `queued: false` sends, and normalized `#seg-*` IDs on pending bubble dismiss/retry.
  - Stripped synthetic `pending-ev-*` / `queued: true` overlays and guarded disjoint gaps in `mergeTailTranscriptPage` and `mergeTranscriptSnapshotForPersistence`, with ACP live→disk ID seam deduplication so transitioning from `acp-a-*` IDs to disk UUIDs never duplicates responses.
  - Cancelled pending 80ms `collabTimer` in `useChatDraft.clear()` and queued offline `publishDraftClear` calls to flush before remote snapshots apply on reconnect.
- **infra, markdown**: Kept remote and explicit self machine versions synced with live `/infra/v1/info` during health watcher heartbeats and `storage_sync`, preferred live `daemonVersion` on the Machines self row, and stripped trailing Markdown emphasis delimiters from autolinked URLs (#201).
- **canvas**: Displayed section member counts on selection, allowed Ctrl-dragging a section independently of its children, and Ctrl-gated arrow hotspots (#266).

## [v0.3.14] - 2026-12-19

### Features

- **canvas, mcp**: Added modern API Flow sequence diagrams with a visual builder and `canvas_define_api_flow` MCP tool (#263).
- **ui, presentation**: Added app-wide Presentation Mode overlay with laser beam, pen, highlighter, arrow, and eraser tools (#257).
- **notes, tables**: Added interactive Markdown table editor in notes and Spatial Canvas table nodes (#261).

### Fixes

- **export**: Attached the native Save As dialog to the parent window, restored properly on focus, and cancelled cleanly on close (#259).
- **android, embedded-core, cors**: Fixed a critical `v0.3.13` CORS regression in `embedded_core::build_embedded_router` where the hardcoded 5-header allowlist rejected `X-MetroDeck-Client-Version` on every mobile API request (causing sessions, Homelab, and session creation to fail on Android); switched to `AllowHeaders::mirror_request()` (matching the strict origin-locked desktop server) and added loopback-token self-heal retry in `AeApiClient` (#262).
- **android, embedded-core, auth**: Fixed `embedded_core::probe_first_healthy_peer_url` early-exiting on plaintext RFC1918 LAN endpoints ahead of bearer-safe Tailscale/HTTPS routes when a peer requires OIDC auth (which caused `proxy_peer_json` to strip `Authorization` and fail with `401`), prioritized `daemon_endpoints` (`:8420`) over legacy `:8430` endpoints, and forwarded `X-MetroDeck-Client-Version` from mobile embedded core.
- **android, embedded-core, sessions**: Fixed Android session creation, renaming, deletion, and recovery failing against the embedded mobile Core: registered `POST /api/v1/agents` (alongside `/api/v1/agents/spawn`), `PATCH/DELETE /api/v1/agents/{id}`, and `POST /api/v1/agents/{id}/tmux/recover`; proxied spawns to the peer's real `POST /api/v1/agents` endpoint (stripping client routing fields instead of hitting nonexistent `/api/v1/agents/spawn`); and attached `X-MetroDeck-Loopback-Token` to direct `WorkView` and `AeTmuxTerminal` requests.
- **acp, recovery**: Fixed ACP crash recovery failing on errored remote sessions (e.g. `agy` ACP sessions whose saved trajectory crashes `session/load`): when `ensure_session` fails while loading an existing `conversation_id`, it now marks that session ID stale and retries immediately in a fresh child with `session/new` (preserving chat history); raised remote `/tmux/recover` peer proxy timeout from 15s to 55s and browser `recoverDegradedSession` timeout from 6s to 60s.
- **federation, versions, ui**: Fixed remote machine versions staying permanently stale (e.g. showing `v0.3.11` while `/health` reported `v0.3.13`) by persisting live `/health` versions into `managed_infras`, overlaying live `PEER_CACHE` health and versions in `GET /api/v1/infras` (both desktop and Android embedded core), and updating `managedInfras` live on `infra.health_changed` SSE events.
- **federation, updates, ui**: Prevented remote Homelab sessions from disappearing during automatic peer update restarts by marking `update_state = "updating"` on `maybe_schedule_peer_fleet_auto_update`, tightening first-failure peer probe backoff from 25s to 4s (3s while updating), scheduling an automatic post-restart re-probe that emits `infra.health_changed` (`peer_reconnected: true`), and retaining cached federated sessions during `updating` and initial 30s boot grace windows.

## [v0.3.13] - 2026-12-19

### Features

- **updater, federation**: Added automatic highest-client-version fleet sync so standalone daemons like `homelab` stay automatically updated to match your newest MetroDeck client:
  - Honored `target_version` caps on `POST /infra/v1/update` and `POST /api/v1/system/update/apply` so daemons update strictly upward to the highest observed client version (never downgrading and never jumping ahead of your clients, still enforcing fail-closed GitHub release SHA-256 + hybrid PQ signature verification).
  - Attached `X-MetroDeck-Client-Version` on authenticated UI and federated peer requests; standalone daemons track the highest authenticated client version and self-update automatically (deferring briefly while streaming ACP turns finish, skipping local dev builds, respecting `auto_sync_to_client_version` opt-out, and enforcing a 15-minute cooldown).
  - Wired automatic background peer fleet sync into `peer_federation::discover_peer_daemons` and `api_probe_infra` so Desktop/local daemons automatically upgrade older remote peers like `homelab` over their verified Tailscale/HTTPS route without manual clicks.

### Security

- **embedded-core, mobile**: Replaced wildcard CORS on Android/mobile embedded Core with strict WebView/localhost `Origin` + loopback `Host` validation and a per-launch random `X-MetroDeck-Loopback-Token` carried over Tauri IPC; hardened outbound peer HTTP clients with `Policy::none()`, `.no_proxy()`, `PrivateHttpSafeDnsResolver`, `validate_private_http_url`, and HTTPS/mesh Bearer transport enforcement.
- **federation, oidc**: Closed plaintext OIDC token leaks and unpinned DNS paths in `storage_sync::run_homelab_peer_sync`, `infra_registry::api_list_infra_environments` (401 caller-bearer retry), `remote_infra_provision_session`, `remote_infra_destroy_environment` (plus `env_id` path validation and async MagicDNS `*.ts.net` auth), and `collab::api_mint_peer_collab_ws_ticket` (fail-closed `PinnedMesh` + `build_lan_http_client`); filtered Tailscale/NetBird probed endpoints and blocked `100.100.100.200` / `[fd00:ec2::254]` metadata IPs in `endpointRace.ts`.

### Fixes

- **agy, tmux, queue**: Fixed AGY tmux sessions silently dropping an in-between prompt when AGY printed `Failed to send message: executor has not processed the previous input yet`:
  - Detected new AGY executor-busy rejections (including narrow-pane line wraps and scroll-off) in both `send_prompt_to_tmux` post-Enter verification and early turn watching, and prevented pasting into an already-busy AGY tmux pane.
  - Added automatic bounded wait-and-retry once AGY's prior turn genuinely settles, with `push_front_queued_prompt` fallback so a deferred prompt is preserved at position 0 in strict FIFO order rather than dropped.
  - Fixed premature AGY turn completion where a previous turn's stale `PLANNER_RESPONSE (DONE)` JSONL record plus the new prompt's echo caused the watcher to exit after ~700ms and paste the next queued prompt straight into AGY's busy executor; added a 900ms AGY JSONL settle floor and 450ms inter-turn cooldown.
  - Serialized per-agent prompt dispatch (`agent_prompt_dispatch_lock`), claimed `ActiveWatcherGuard` synchronously before spawning `run_unified_agent_turn`, guarded tmux stale-busy overrides with a 5s settle + JSONL check, prevented non-immediate UI prompts from jumping ahead of runnable queued items, and waited for busy chrome to clear after `Escape` interrupts instead of a blind 280ms sleep.
- **updater, windows**: Added a bounded `AddrInUse` retry loop on `TcpListener::bind` and resolved post-swap `.old` executable paths on Windows `schedule_self_restart` so self-restarting daemons hand off their port cleanly instead of crashing on bind contention.
- **networking, auth, sse**: Added 60s negative retry backoff to JWKS 24h stale-on-error grace (eliminating serial 2–5s `fetch_gate` stall storms during outages), moved `api_refresh_device_session` SQLite allowlist checks outside the cache mutex, added exponential backoff + `/healthz`-guarded cursors + 2 MiB UTF-8-safe byte line buffering to peer SSE relays, and terminated server/embedded SSE streams cleanly on `BroadcastStreamRecvError::Lagged` so clients replay missed events gap-free from SQLite WAL.
- **ui, sync, failover**: Stopped window focus from aborting active `syncNow()` passes, wired epoch/AbortController cancellation and unconditional `in_flight` demotion into `dispatchCommandFast`, removed duplicate `forceReconnectNow()` calls on URL failover, switched `enrollDeviceSession`/`revokeDeviceSession` to `transportAwareFetch()` with cross-origin sibling lookup across LAN↔Tailscale failover, fixed `WorkView.vue` poll cadence during HTTP-poll fallback, and propagated persistent SSE 401 failures cleanly.
- **desktop, supervisor**: Stopped Windows Host-mode tasks before restarting in `kick_host_service()`, added `SKIP_DAEMON_SHUTDOWN_ON_EXIT` to prevent exiting desktop updaters from killing incoming relaunched daemons, sorted `check_local_daemon` loopback probes IPv4-first with 150ms timeouts, fixed `build_status` downgrade false-positives (`version_newer`), and parallelized + cached mobile `embedded_core::discover_peers`.

## [v0.3.12] - 2026-12-19

### Features

- **appearance**: Added PDF/PNG export color mode, themed presets, and live previews (#252).

### Fixes

- **collab**: Eliminated OT character doubling and mid-word caret jumps during rapid typing (#254), and prevented sleeping or disconnected peer drafts from replaying into the active composer (#253).

## [v0.3.11] - 2026-12-19

### Features

- **export**: Added a unified top-right Export button and high-contrast white-theme diagram and note exports (#250).

### Fixes

- **collab**: Added translucent idle-hiding cursors and bidirectional OT version resync (#248).
- **agy**: Auto-repaired mismatched AGY conversation DB `cascade_id` before resuming (#249).
- **status**: Detected running AGY, Claude, and tmux subagents and strengthened the thinking status indicator (#247).
- **mermaid**: Auto-escaped unescaped semicolons in `sequenceDiagram` text on parse fallback (#246).

## [v0.3.10] - 2026-12-18

### Performance

- **networking, federation**: Respected caller timeouts (2.5s for list fan-out, 8s for GET proxy) on Tailscale/NetBird `PinnedMesh` OIDC peers instead of hardcoding 20s, added `.connect_timeout(2s)` and `.no_proxy()`, made `load_fresh_google_drive_token` single-flight with a 5s timeout + 30s failure cooldown + background proactive refresh, switched `discover_peer_daemons` to non-blocking per-infra SWR with exponential offline backoff so offline machines never block online peers, added SWR caching to federated projects/integrations/usage/terminals, added 20s verified hostname DNS caching, and added single-flight + 24h stale-on-error JWKS grace in `auth.rs`.
- **windows, desktop**: Eliminated unconditional `wsl.exe` spawns in `daemon_supervisor.rs`, made supervisor status/backend IPC commands `async spawn_blocking`, lowered loopback health connect timeout from 800ms to 150ms (IPv4-first) with a 6s wall-clock deadline, skipped redundant `--version` spawns on unchanged binaries via install stamps, moved daemon startup hosting/reconcile after `TcpListener::bind`, cached `detect_host_non_virtual_ipv4s` / `detect_local_endpoints` with 1.5s bounded CLI timeouts, and prevented passive Windows CLI probes in `interop.rs` from cold-booting stopped WSL2 VMs.
- **transcript, tmux, usage**: Added hard timeouts (`kill_on_drop(true)`) to every `tmux` / `wsl.exe --exec tmux` call, eliminated duplicate `capture-pane` calls per active poll, throttled live tmux reconciliation, fixed large cold-tail transcript rejection, stopped cloning entire transcript vectors on 1.5s polls, added read-only profile env resolution (avoiding 13 dir syscalls per read) + Codex path cache, made cold `GET /api/v1/usage/summary` strictly non-blocking, and moved `export_portable_tree` I/O into `spawn_blocking`.
- **ui, startup**: Enabled instant IndexedDB warm-boot unlock on Desktop Tauri (loading only the active session transcript synchronously on boot), persisted last-linked daemon OIDC token state across reloads, prioritized active session transcript + queue ahead of deferred Tier 2 / Limits & Spend / collab / preview prefetches, deduplicated `<KeepAlive>` initial activation, and switched `electAutoCollabHub` to early-exit racing.

### Security

- **federation, oidc**: Closed unpinned OIDC request paths in `run_single_peer_sse_relay`, `send_authed_infra_post`, `api_probe_infra`, and `fetch_remote_infra_telemetry_for_spec` (enforcing URL validation, `Policy::none()`, `no_proxy()`, and `PinnedResolver` fail-closed checks), and fixed Tailscale dual-stack IPv6 MagicDNS (`fd7a:115c:a1e0::/48`) to pin verified mesh IPv4 addresses cleanly.

### Fixes

- **ui, resiliency**: Armed `serverUrl`/`authToken` watchers only after IndexedDB/sync hydration, made `inFlightRefreshAll` URL-tagged and abortable, switched Tier 1 refresh to `Promise.allSettled` with federated peer grace and sticky session selection, fixed SSE → `live_http_poll` fallback (preserving `sseConsecutiveFailures` across `notifyDaemonReachable` and tightening silent blackhole detection to 28s), kept `authToken` rotation in-place without killing SSE or demoting outbox entries, matched outbox prompts by logical machine across LAN ↔ Tailscale failover, replaced false-empty transcript errors with honest Retry UI, restricted `primaryAccountSessionExpired` to live daemon profile responses, serialized LWW-safe Cloud Sync with tombstones, deduplicated `agentsNeedingInput` badges, and fixed native Android Tauri chat gating in `WorkView.vue`.

## [v0.3.9] - 2026-12-18

### Performance

- **ui, startup**: Split `refreshAll()` into a fast 6-request Tier 1 batch (`overview`, `projects`, `agents`, `clawtree`, `approvals`, `managedInfras`) plus a non-blocking deferred Tier 2 batch, coalesced overlapping `refreshAll()` storms, removed redundant alt-tab and already-patched SSE full refreshes, and moved `getUsageSummary()` out of `refreshAll()`.
- **work**: Deferred sidebar preview prefetching behind the active session with concurrency capped at 2, and staggered background `/tmux/ensure` calls after the active session so the browser's HTTP/1.1 connection slots stay free for active chat/queue traffic.
- **federation, networking**: Pooled keep-alive HTTP clients in `peer_federation.rs` and `net_routes.rs::pinned_client()`, switched `probe_peer_daemon()` from blocking `join_all` to early-exit racing, added single-flight coalescing to `discover_peer_daemons()`, and cached `tailscale`/`netbird` CLI detection in `infra_registry.rs` inside `spawn_blocking`.

### Fixes

- **queue, idempotency**: Persisted `agentQueues` in the client's durable offline snapshot for 0ms display on reload and fetched lightweight `GET /api/v1/agents/{id}/queue` immediately on session open/reload instead of waiting behind full remote `/transcript` parsing; carried `command_id` end-to-end onto `QueuedPromptItem` and forwarded remote peer prompts idempotently via `POST /api/v1/sync`; updated `drain_prompts_waiting_for_infra` to drain all waiting remote items in FIFO order and remove each local SQLite copy only after the remote machine confirms receipt.
- **federation, sessions**: Prevented Homelab sessions from disappearing after a few minutes of usage by proactively refreshing expiring OIDC `id_token`s before 401s (both in `peer_federation` and automatically from the desktop UI to the local daemon), retaining active Windows Tailscale summaries across transient CLI errors, allowing `REMOTE_SESSION_ROUTES` to rebind after legacy infra consolidation, and extending `FEDERATED_AGENTS_GRACE` to 10 minutes.

## [v0.3.8] - 2026-12-18

### Fixes

- **terminals, federation**: Routed remote machine terminals (`POST/GET/DELETE /api/v1/terminals` and `/api/v1/terminals/{id}/ws`) directly through the authenticated peer `metrodeck-daemon` over bidirectional WebSocket PTY relay instead of falling back to local `ssh <ip>` (which failed with `SSH permission denied` when no SSH keys were configured on Windows).
- **usage, federation**: Fixed Limits & Spend disappearing intermittently for minutes by switching expired live quota refreshes to background stale-while-revalidate (preventing slow `agy usage --json` / cloud quota probes from timing out peer federation), re-probing immediately when cached reset windows pass instead of waiting for TTL expiry, adding a 10-minute last-known peer usage grace cache in `peer_federation`, and reconciling transient empty/degraded polls in the UI store.

## [v0.3.7] - 2026-12-17

### Fixes

- **windows, wsl**: Switched all Windows → WSL `wsl.exe` invocations (CLI & auth probing, ACP sessions, tmux sessions, headless runs, OAuth fallback login, and MCP/Git bridges) from `--` to `--exec` so `wsl.exe` no longer passes arguments through an intermediate shell that stripped `$HOME`/`$@` variables and caused WSL CLIs to report `"Not in WSL"`, and added `~/.gemini/antigravity-cli/bin`, `~/bin`, and `~/.local/share/pnpm` to the WSL PATH bootstrap (#238).
- **usage, federation**: Fixed remote host Limits & Spend visibility in both the project sidebar and full Limits & Spend view (matching peer-prefixed integration IDs, forwarding refreshes to peers, and merging remote API spend segments), and collapsed identical provider + account rows across machines using normalized account labels while keeping the freshest/richest quota windows (#238).

## [v0.3.6] - 2026-12-17

### Features

- **work, specflow, mcp**: Added F2 hover-rename on session rows, `Ctrl` Send-now composer cue, multi-select `ask_user` questions, consecutive Inbox Answer overlays, and simplified Limits & Spend bars (#183).
- **windows, wsl**: Added full first-class Windows-to-WSL access across ACP sessions, tmux sessions, headless runs, MCP bridging, and WSL terminals with reliable `wsl.exe` discovery and version-manager PATH resolution (`nvm`, `fnm`, `volta`, `bun`, `cargo`, `~/.local/bin`) (#237).
- **auth**: Auto-detected native Windows, WSL, and host CLI logins (`claude`, `agy`, `codex`) so authenticated local CLIs are immediately ready in New Session without requiring a duplicate sign-in (#237).

### Fixes

- **machines, sync**: Upserted connected peers by their canonical `machine_infra_id`, added automatic daemon-side duplicate machine consolidation (merging legacy `"192"` / IP-named duplicates into their canonical machine and rewriting project bindings across SQLite + Cloud Sync), and prevented IPv4 addresses from truncating into `"192"` (#237).

## [v0.3.5] - 2026-12-17

### Fixes

- **windows, oauth**: Fixed `cmd.exe` splitting Claude OAuth URLs at `&` by launching via PowerShell environment variables, widened the login PTY to prevent URL wrapping, and avoided false expired flags on Windows/macOS Keychain-backed Claude logins (#236).
- **work, auth**: Removed the persistent top sign-in banner and gated New Session agent cards dynamically per selected machine (`Local PC · Windows`, `Local PC · WSL`, remote peers) with inline **Sign in** and **Switch to WSL** actions (#236).
- **wsl**: Probed `wsl_clis` alongside `windows_clis` and added automatic WSL fallback login on Windows for WSL-only CLIs like `agy` (#236).

## [v0.3.4] - 2026-12-17

### Features & Fixes

- **machines**: Added live cross-platform resource utilization graphs (CPU, memory, disk) for `homelab` and Windows/macOS/Linux machines with strictly bounded in-memory ring-buffer telemetry history (#235).
- **network, machines**: Displayed each machine's active connected endpoint and transport (Tailscale vs LAN), deduplicated same-IP machine entries, and fixed blank New Session default host selection (#235).
- **collab**: Auto-upgraded LAN peer WebSocket ticket requests to Tailscale/HTTPS and auto-linked Google OIDC on the local core (#234).

## [v0.3.3] - 2026-12-17

### Fixes

- **windows, work**: Fixed Windows CLI discovery/PATH resolution, grouped local Windows and WSL environments cleanly under Local PC in New Session, and hid the false `v0.0.0` Desktop GUI update badge on the `metrodeck` CLI row (#233).

## [v0.3.2] - 2026-12-17

### Fixes

- **machines, updates**: Preserved OIDC Bearer authentication on peer probes and routed remote self-updates over verified HTTPS/Tailscale endpoints (#232).

## [v0.3.1] - 2026-12-17

### Features

- **machines, updates**: Unified standalone `metrodeck-daemon` peer machines and enabled one-click remote peer self-updates (#231).

## [v0.3.0] - 2026-12-16

### Features

- **architecture**: Introduced the Always-Local Core daemon on Desktop, embedded client-only core on Android, zero-loss outbox chat delivery, seamless homelab OIDC migration, and federated peer projects (#228, #230).

## [v0.2.42] - 2026-12-16

### Features

- **notes**: Added multi-page vector PDF export for Markdown notes (#229).
- **rail**: Added drag-and-drop reordering for sessions in the rail (#227).

### Fixes & Performance

- **updates**: Stopped reporting "Up to date" when the UI is behind the running daemon (#226).
- **perf, tests**: Fixed transcript cache lock contention and added TCP chaos proxy, `DurableSyncEngine` chaos proofs, and SLA scorecard (#225).

## [v0.2.41] - 2026-12-16

### Features

- **privacy**: Opted agent CLIs out of telemetry by default (#224).

### Performance

- **work**: Displayed session renames immediately instead of waiting for the server round trip (#223).

### Fixes

- **server, tests**: Eliminated daemon I/O and lock stalls, added tmux WebSocket keepalive, and added a network/sync regression suite (#222).

## [v0.2.40] - 2026-12-16

### Performance

- **work, engine**: Coalesced same-agent transcript fetches, filtered SSE updates by session, and reacted directly to JSONL writes to eliminate Chat update lag behind Tmux (#221).

## [v0.2.39] - 2026-12-16

### Fixes

- **collab**: Resolved one-way Desktop PC to Mac collaboration sync drops and stalls (#219).
- **agents, federation, ui**: Preserved session renames across status updates, peer SWR caches, and `refreshAll` races (#220).

## [v0.2.38] - 2026-12-15

### Performance

- **transcript, ui**: Added tail-first cold open, startup transcript pre-warming, JSONL pre-filtering, parallel tmux reconciliation, and capped tool argument payloads (#216).

### Fixes

- **tmux, sync, ui**: Exited tmux copy-mode before sending prompts so input is never swallowed, fixed draft false positives, coalesced sync pings, and fast-dispatched commands (#218).

## [v0.2.37] - 2026-12-15

### Features

- **collab**: Added Google-Docs-style OT collaborative draft editing and live multi-cursors (#214).
- **canvas**: Added vector PDF export (#212) and 2x HiDPI PNG export (#213) for diagram notes.
- **specflow**: Assigned document agent ownership and fixed WorkView agent switch hijack (#205).

### Performance

- **server**: Added incremental transcript caching on `spawn_blocking`, deduplicated infra heartbeats, and enabled stale-while-revalidate peer federation (#215).

## [v0.2.36] - 2026-12-15

### Features

- **collab**: Added Google-Docs-style OT collaborative draft editing and live multi-cursors (#214).
- **canvas**: Added vector PDF export (#212) and 2x HiDPI PNG export (#213) for diagram notes.
- **specflow**: Assigned document agent ownership and fixed WorkView agent switch hijack (#205).

## [v0.2.35] - 2026-12-15

### Features

- **architecture**: Added multi-daemon architecture with per-daemon project roots, session ownership, and remote gate (#208).
- **work**: Added drag-and-drop to drag a selection directly onto a session to send it there (#206).

### Fixes

- **desktop (Windows)**: Preferred the bundled native daemon on Windows, added WSL2-to-native fallback, and hardened WSL spawning (#211).
- **agy, fork**: Attached a caption with images since AGY rejects bare image prompts (#210), and rewrote AGY SQLite cascade/trajectory IDs via online backup on fork (#209).
- **collab**: Synced session drafts, clears, typing indicators, and presence project-wide (#207).
- **acp**: Recognized echoed prompts by identity before re-emitting them (#204).

## [v0.2.34] - 2026-12-14

### Performance

- **chat**: Stopped re-measuring every turn on every scroll event for smoother transcript scrolling (#198).

### Fixes

- **ui**: Normalized bare daemon URLs, prevented the Core setup trap, swapped device sessions cleanly when switching servers (#202), and prevented endpoint failover from hijacking `serverUrl` onto a different peer machine (#199).
- **collab, net**: Fixed collaboration hanging on "reconnecting" over Tailscale MagicDNS (#200).

## [v0.2.33] - 2026-12-14

### Features

- **ui**: Rebuilt Machines as a faceted fleet console, added second-layer notified status for sessions and project tabs (#194), and surfaced which session an `agent_id` refers to (#191).
- **mcp, orchestrator**: Added `steer` vs `queue` delivery modes to `send_message` (#188), renamed compute tools to MetroDeck Operator Fleet with explicit scope metadata (#182), and standardized session identity naming as `agent_id` (#181).
- **queue**: Activated the daemon-owned prompt queue so queued prompts drain and execute automatically (#180).
- **net**: Unified networking policy for route selection and credential safety.

### Fixes

- **sessions, chat, transcript**: Persisted prompt receipts and stopped advertising nonexistent tmux sessions (#197), identified delivered prompts directly instead of guessing text (#193), stopped flagging answered prompts as unacknowledged (#187), showed sending progress instead of a dead pause (#184), stopped reporting tmux prompts as sent when nothing received them (#186), and prevented sessions from spawning in the daemon's own directory (#178).
- **ui**: Counted background jobs instead of individual child processes (#196), and counted only subagents a session is still waiting on (#195).
- **acp, approvals, collab, code-review**: Timed out silent ACP child processes rather than long active turns, healed stale `WaitingOnSubagents` sessions before delivering approvals (#185), routed to the homelab collab hub over Tailscale when elected on LAN, and unified project repo resolution in code-review (#192).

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
