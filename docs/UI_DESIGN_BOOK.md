# `auto-entity` UI Design Book

> **Target Repositories:** `auto-entity-dashboards` (shared Vue 3 + Tauri v2 frontend) consuming `ae-protocol` wire contracts from `auto-entity` core, `auto-entity-tools`, `lock-ai`, and `clawtree`.
>
> **Companion Token Manifest:** [`docs/design-tokens.json`](./design-tokens.json) (W3C Design Tokens Community Group format).
>
> **Protocol Alignment:** 1:1 with `crates/ae-protocol/src/{entity,project,infra,policy,sync,tools,lockai,clawtree}.rs`.

---

## Table of Contents

1. [Design Philosophy & Brand Direction](#1-design-philosophy--brand-direction)
2. [Design Tokens & Visual System](#2-design-tokens--visual-system)
3. [Information Architecture & Navigation](#3-information-architecture--navigation)
4. [Offline-First & Durable Sync UX ("NYC Subway Mode")](#4-offline-first--durable-sync-ux-nyc-subway-mode)
5. [Guided Setup & Provisioning Wizard (Desktop & Internal Web)](#5-guided-setup--provisioning-wizard-desktop--internal-web)
6. [Core Screen Blueprints & Layouts (Desktop + Android)](#6-core-screen-blueprints--layouts-desktop--android)
7. [Vue 3 + Tauri v2 Component Library & Frontend Architecture Spec](#7-vue-3--tauri-v2-component-library--frontend-architecture-spec)

---

## 1. Design Philosophy & Brand Direction

### 1.1 Aesthetic Direction: "Calm Mission-Critical Telemetry"

`auto-entity` unifies two worlds that usually suffer from noisy, exhausting interfaces: **homelab infrastructure monitoring** (Proxmox nodes, UPS batteries, bare-metal hosts) and **autonomous AI agent supervision** (`agy`, `claude`, `codex` running inside `lock-ai` sandboxes, producing real-world side effects like client invoices).

The UI follows five non-negotiable principles:

1. **Calm by Default, Loud Only When Actionable:** Healthy infrastructure and quietly working agents recede into low-glare slate surfaces. Saturated amber and rose accents are reserved strictly for human-required bottlenecks (`NeedsInput`, `ApprovalStatus::Pending`, UPS `OB`/`OB LB`, `HealthState::Critical`).
2. **Least-Privilege Visibility:** Because `auto-entity` defaults to `PolicyEffect::Deny`, every permission boundary—what a sandbox can touch vs. what stays on the trusted host (like `required_secrets`)—is rendered explicitly with unmistakable shield iconography and non-ambiguous language.
3. **Subway-Proof Optimism:** Going offline on the NYC subway is treated as a *normal operating state*, never an error modal. Users can read cached telemetry, compose prompts, record voice memos, create tasks, and approve/deny invoices offline; every mutation queues as an idempotent `ClientCommand` (UUIDv7) with clear delivery confidence.
4. **One-Thumb Commuter Ergonomics on Mobile, Keyboard-First Density on Desktop:** Android layouts push primary actions, navigation, voice STT capture, and swipe-to-approve controls into the bottom 45% thumb zone (`>= 48px` hit targets). Desktop layouts maximize multi-pane telemetry density, live PTY logs, and `Cmd/Ctrl+K` command-palette speed.
5. **One Frontend Codebase, Three Native-Feeling Targets:** A single Vue 3 + TypeScript + Pinia architecture adapts cleanly across Desktop Tauri, Android Tauri, and Internal Web Hosting without forked UI logic.

### 1.2 Target Deployment Matrix

| Capability | Desktop App (Tauri v2) | Android App (Tauri v2 Mobile) | Internal Web Hosting (LAN / Tailscale / WireGuard) |
| :--- | :--- | :--- | :--- |
| **Primary Context** | Homelab command desk, multi-agent coding, setup & policy authoring | Commuting (NYC subway), instant invoice/permission approvals, quick voice prompts | Browser access from any trusted LAN/Tailscale workstation or tablet |
| **Setup & Provisioning Wizard** | Full 5-step wizard (Remote or Local Daemon supervision) | Skipped; uses **QR Code Pairing** scanned from Desktop/Web | Full 5-step wizard (Remote/Homelab Daemon config mode) |
| **Navigation Chrome** | Collapsible Left Sidebar (`248px`/`68px`) + Top Telemetry Bar + `Cmd/Ctrl+K` | 5-Tab Bottom Nav (`64px`) + Thumb-Zone STT FAB (`56px`) + Compact Top Sync Strip | Same as Desktop (`>= 1024px`); auto-adapts to mobile nav on `< 768px` |
| **Durable Local Outbox** | Local SQLite WAL (`tauri-plugin-sql` or Rust sidecar) | Local SQLite WAL (`tauri-plugin-sql` / Android app storage) | `IndexedDB` (`StorageAdapter` fallback) + Service Worker shell cache |
| **Secrets & Auth Token** | OS Keyring (`tauri-plugin-stronghold` / system keychain) | Android Keystore + optional Biometric Gate (`tauri-plugin-biometric`) | HTTP-only session cookie or encrypted WebCrypto session token over TLS/Tailscale |
| **Push / Alerts** | Native OS notifications (`tauri-plugin-notification`) + tray badge | Android Push (`NotificationRecord.channel = "android_push"` via UnifiedPush/FCM) | Browser Notifications API + live SSE toast banner |

### 1.3 Dual-Theme Strategy

| Theme | Token Namespace | Primary Use Case | Visual Characteristics |
| :--- | :--- | :--- | :--- |
| **Telemetry Dark (Default)** | `color.theme.dark` | Evening homelab NOC, coding workstations, dark subway cars | Obsidian canvas (`#0B0F14`), elevated slate cards (`#121821` / `#18212E`), electric cerulean primary (`#38BDF8`), indigo agent pulse (`#818CF8`), subtle `1px` hairlines (`#1E293B`). |
| **Commuter Daylight (High-Contrast Light)** | `color.theme.light` | Sunlit subway platforms, outdoor walking, glare-heavy environments | Cool porcelain canvas (`#F1F5F9`), crisp `#FFFFFF` cards with `1.5px` border option, WCAG AAA ink (`#0F172A`, `15.8:1` contrast), deepened semantic accents (`#0284C7`, `#047857`, `#B45309`, `#BE123C`). |

> **Auto-Switch Rule:** Android defaults to respecting OS theme or optional **Commuter Glare Boost** (one-tap toggle in the top header that switches to Commuter Daylight + `1.5px` card borders). PTY terminal panes default to dark (`#0F172A`) even in Daylight mode for ANSI color legibility, with an optional "Paper Terminal" toggle.

---

## 2. Design Tokens & Visual System

All tokens are machine-readable in [`docs/design-tokens.json`](./design-tokens.json). Build pipelines in `auto-entity-dashboards` transform `design-tokens.json` into CSS custom properties (`:root[data-theme="dark"]`, `:root[data-theme="light"]`) consumed by Tailwind CSS / UnoCSS utilities.

### 2.1 Core Surface, Text & Accent Tokens

| Role | CSS Variable | Telemetry Dark | Commuter Daylight | Usage |
| :--- | :--- | :--- | :--- | :--- |
| Canvas Background | `--ae-bg-canvas` | `#0B0F14` | `#F1F5F9` | App shell root viewport |
| Card / Rail Surface | `--ae-bg-surface` | `#121821` | `#FFFFFF` | Cards, sidebar, bottom nav |
| Elevated Surface | `--ae-bg-elevated` | `#18212E` | `#FFFFFF` | Modals, drawers, `Cmd+K` palette |
| Sunken Track / Well | `--ae-bg-sunken` | `#080B0F` | `#E2E8F0` | Code blocks, PTY container, filter wells |
| Primary Ink | `--ae-text-primary` | `#E6EDF5` | `#0F172A` | Headings, body, tabular KPI numerals |
| Secondary Ink | `--ae-text-secondary` | `#94A3B8` | `#334155` | Subtitles, metadata, timestamps |
| Hairline Border | `--ae-border-subtle` | `#1E293B` | `#CBD5E1` | Card edges, list dividers |
| Focus Ring | `--ae-border-focus` | `#38BDF8` | `#0284C7` | `2px solid` + `2px offset` keyboard focus |
| Brand Primary | `--ae-accent-primary` | `#38BDF8` | `#0284C7` | Primary buttons, active tab, links |
| Agent Pulse | `--ae-accent-agent` | `#818CF8` | `#4F46E5` | AI agent running indicators, Clawtree active |
| Voice STT Ring | `--ae-accent-voice` | `#A78BFA` | `#7C3AED` | Active microphone waveform & STT draft tag |

### 2.2 Semantic Protocol Status Mappings (1:1 with `ae-protocol`)

Every badge pairs **Color + Distinct Icon/Glyph + Short Label** so status is never communicated by color alone (WCAG 1.4.1).

#### A. `EntityStatus` (`crates/ae-protocol/src/entity.rs`)

| Rust Variant (`snake_case`) | Dark FG / BG | Light FG / BG | Glyph / Motion | Operator Meaning |
| :--- | :--- | :--- | :--- | :--- |
| `active` | `#34D399` / `rgba(52,211,153,.14)` | `#047857` / `#D1FAE5` | Solid dot `●` | Healthy, online, active resource |
| `working` | `#818CF8` / `rgba(129,140,248,.18)` | `#4338CA` / `#E0E7FF` | Calm pulse ring `◉` | Agent actively executing tools/tokens |
| `idle` | `#38BDF8` / `rgba(56,189,248,.14)` | `#0369A1` / `#E0F2FE` | Hollow ring `○` | Ready and awaiting next prompt |
| `needs_input` | `#FBBF24` / `rgba(251,191,36,.18)` | `#B45309` / `#FEF3C7` | Prompt triangle `▲` | Blocked on human answer or approval |
| `provisioning` | `#A78BFA` / `rgba(167,139,250,.16)` | `#6D28D9` / `#EDE9FE` | Spinner `◌` | Cloning Proxmox VM / booting `lock-ai` sandbox |
| `degraded` | `#F59E0B` / `rgba(245,158,11,.16)` | `#B45309` / `#FEF3C7` | Warning diamond `◆` | Partial health, high temp/load, or stale ping |
| `error` | `#FB7185` / `rgba(244,63,94,.18)` | `#BE123C` / `#FFE4E6` | Cross octagon `✕` | Crash, failed health check, or hard fault |
| `stopped` | `#64748B` / `rgba(100,116,139,.16)` | `#475569` / `#E2E8F0` | Square `■` | Intentionally halted |
| `unknown` | `#94A3B8` / `rgba(148,163,184,.14)` | `#475569` / `#F1F5F9` | Dashed circle `?` | Never observed or no telemetry reported |

#### B. `HealthState` & `UpsTelemetry.status` (`crates/ae-protocol/src/infra.rs`)

| Protocol Value | Dark Accent | Light Accent | UI Treatment |
| :--- | :--- | :--- | :--- |
| `HealthState::Healthy` | `#34D399` | `#047857` | Quiet green dot on node card; no banner |
| `HealthState::Warning` | `#FBBF24` | `#B45309` | `3px` left amber accent rail + inline alert chip |
| `HealthState::Critical` | `#FB7185` | `#BE123C` | `3px` left rose rail + persistent top Infra Alert Banner |
| `HealthState::Offline` | `#94A3B8` | `#475569` | Desaturated card + `"Last seen Xm ago"` from `observed_at` |
| `UpsTelemetry.status = "OL"` | `#34D399` | `#047857` | `AC ONLINE` pill; calm emerald battery bar |
| `UpsTelemetry.status = "CHRG"` | `#38BDF8` | `#0369A1` | `CHARGING ⚡` pill; animated subtle charge fill |
| `UpsTelemetry.status = "OB"` | `#FBBF24` | `#B45309` | **High-visibility Amber Banner:** `"ON BATTERY — Est. XXm remaining"` |
| `UpsTelemetry.status = "OB LB"` | `#FFFFFF` on `#E11D48` | `#FFFFFF` on `#BE123C` | **Critical Sticky Banner across all screens:** `"UPS LOW BATTERY — Graceful shutdown imminent"` |

#### C. `ClawtreeStatus`, `PolicyEffect`, `ApprovalStatus`, `TaskStatus`

| Enum | Variants & Semantic Mapping |
| :--- | :--- |
| **`ClawtreeStatus`** | `idle` (Sky `#38BDF8`), `working` (Indigo `#818CF8` pulsing), `needs_input` (Amber `#FBBF24` pinned top), `waiting_on_subagents` (Violet `#A78BFA` linked-node icon) |
| **`PolicyEffect`** | `deny` (Rose lock icon — **Default Baseline**), `require_approval` (Amber shield-check icon), `allow` (Emerald check-shield icon) |
| **`ApprovalStatus`** | `pending` (Amber active card), `approved` (Sky executing continuation), `fulfilled` (Emerald completed with `execution_result`), `denied` (Rose archived), `expired` (Slate archived past `expires_at`) |
| **`TaskStatus`** | `todo` (Slate), `queued` (Sky), `in_progress` (Indigo), `waiting_approval` (Amber), `blocked` (Rose), `done` (Emerald strikethrough), `cancelled` (Muted Slate) |
| **`TaskPriority`** | `low` (Slate), `normal` (Sky), `high` (Amber upward chevron), `urgent` (Rose double-chevron + badge) |

### 2.3 Typography, Spacing, Elevation, Motion & Breakpoints

- **Font Stack:**
  - UI Prose & Labels: `Inter`, system-ui fallback.
  - Telemetry, PTY Logs, Currency, `seq` IDs, `command_id` prefixes, UPS Metrics: `JetBrains Mono`, with mandatory `font-variant-numeric: tabular-nums` so streaming numbers never jitter horizontally.
- **Scale Highlights:** Mobile body and form inputs **never drop below `16px` (`1rem`)** to prevent mobile WebView auto-zoom and maintain legibility on moving trains. Desktop telemetry tables use `14px` (`0.875rem`) body and `12px` (`0.75rem`) headers.
- **Spacing & Touch Ergonomics:** Strict `4px` base grid. Every interactive button/row on Android enforces `min-height: 48px` (`spacing.12`) and `>= 8px` gap between destructive and constructive actions (`Deny` vs `Approve`).
- **Radii:** Cards `10px` (`radii.md`), Approval/Wizard sheets `14px` (`radii.lg`), Android bottom sheets `20px` (`radii.xl`), status badges `9999px` (`radii.full`).
- **Motion:** Standard curve `cubic-bezier(0.2, 0, 0, 1)` (`150ms`–`240ms`). Calm `1800ms` opacity-only breathing pulse for `working` agents and live SSE dot. Strictly honors `@media (prefers-reduced-motion: reduce)` by disabling pulses and converting slides to `100ms` cross-fades.
- **Responsive Breakpoints:**
  - `360px` (`mobileSm`) – `430px` (`mobileLg`): Single-column Android portrait, bottom nav + STT FAB, full-width swipeable approval cards.
  - `768px` (`tablet`): Split-pane list/detail for Approvals & Projects; compact left rail.
  - `1024px` (`desktop`): Collapsed `68px` icon sidebar + dense 2-column grids.
  - `1280px` (`desktopLg`): Expanded `248px` sidebar + full Mission Control layout.
  - `1536px` (`desktopXl`) – `1920px+` (`ultrawide`): 3-column Mission Control, side-by-side Agent PTY + Clawtree board, optional full-bleed NOC mode.

---

## 3. Information Architecture & Navigation

### 3.1 Desktop & Internal Web Shell (`>= 1024px`)

- **Left Navigation Sidebar (`248px` expanded / `68px` collapsed):**
  1. **Overview** (`/`) — Mission Control KPIs + alerts
  2. **Approvals** (`/approvals`) — Live badge counter (`DashboardOverview.pending_approvals`), amber dot when `> 0`
  3. **Entities & Agents** (`/agents`) — Agent Shells + Clawtree Alternative View toggle
  4. **Projects & Todos** (`/projects`) — Workspace switcher (e.g., Contract A, Side Project Game B)
  5. **Infra Monitor** (`/infra`) — Homelab nodes, Proxmox VMs, UPS cards
  6. **Tools & Policy** (`/tools`) — Installed `-tools`, Least-Privilege Policy Matrix, 2-phase workflows, Audit Log
  7. *Footer Cluster:* **Hosts & Wizard** (`/setup`), **Outbox Queue** drawer trigger, Theme Toggle, Connection/Profile switcher
- **Top Telemetry Bar (`52px`):**
  - Left: Breadcrumb / Active Project Scope filter
  - Center: `Cmd/Ctrl + K` **Global Command Palette** (jump to any `Entity`, `Project`, `ClawtreeSession`, invoke a tool, or spawn an agent)
  - Right: `AeSyncBanner` compact pill (`Live SSE • seq #4812`), Pending Outbox counter pill, Quick Voice STT trigger, Notification Bell
- **Keyboard Shortcuts:** `G then O` (Overview), `G then A` (Approvals), `G then E` (Agents/Entities), `G then P` (Projects), `G then I` (Infra), `G then T` (Tools), `C` (Clawtree toggle on Agents screen), `Cmd/Ctrl+K` (Command Palette), `Cmd/Ctrl+.` (Open Outbox Drawer).

### 3.2 Android Mobile Shell (`< 768px`)

Designed for **one-handed NYC subway operation**:

- **Top Compact Status Strip (`36px` + safe-area top):** Shows only the `AeSyncBanner` state (`Live`, `Offline`, `Syncing`, or `Outbox: 2`) + current screen title + overflow menu (`Tools & Policy`, `Hosts & Pairing`, `Daylight Toggle`).
- **5-Tab Bottom Navigation Bar (`64px` + safe-area bottom):**
  1. `Overview` (Home icon)
  2. `Approvals` (Shield-check icon + high-contrast unread count badge)
  3. `Agents` (Terminal/Bot icon + amber dot if any agent is `needs_input`)
  4. `Projects` (Checklist icon)
  5. `Infra` (Server/Battery icon + red dot on UPS `OB` / `Critical` health)
- **Thumb-Zone Quick Voice STT FAB (`56px` diameter):** Anchored bottom-right (`16px` right, `80px` above bottom nav).
  - **Tap:** Opens Quick Action Voice Sheet (records audio -> invokes `stt.transcribe` via `auto-entity-tools` -> lets user route transcript to an Agent Prompt, Clawtree `send_message`, or New Project Task).
  - **Press-and-Hold:** Push-to-talk capture; if offline in a subway tunnel, saves the compressed audio blob locally in SQLite and queues an optimistic draft to transcribe + dispatch automatically on reconnect!

### 3.3 Navigation & Route Architecture Diagram

```mermaid
flowchart LR
    Entry["App Launch (Tauri / Web)"] --> AuthCheck{"Paired / Daemon Configured?"}
    AuthCheck -- "No (Desktop / Web)" --> Wizard["/setup — 5-Step Setup Wizard"]
    AuthCheck -- "No (Android)" --> QRPair["/pair — QR Scan & Tailscale Pair"]
    AuthCheck -- "Yes" --> Shell["Authenticated App Shell + Sync Engine"]

    Wizard --> Shell
    QRPair --> Shell

    Shell --> Overview["/ — Mission Control"]
    Shell --> Approvals["/approvals — Approval & Review Inbox"]
    Shell --> Agents["/agents — Entities & Agent Shells"]
    Shell --> Projects["/projects — Projects & Todos"]
    Shell --> Infra["/infra — Infra & UPS Monitor"]
    Shell --> Tools["/tools — Tools, Policy Matrix & Audit"]

    Agents --> AgentPTY["/agents/:id — Live PTY + Prompt Composer"]
    Agents --> Clawtree["/agents?view=clawtree — Clawtree Board"]
    Projects --> ProjectDetail["/projects/:id — List / Kanban Board"]
    Approvals --> ApprovalDetail["/approvals/:id — Review Sheet (Invoice / LockAI)"]

    Shell -.-> Outbox["Slide-Over Drawer: AeOutboxDrawer"]
    Shell -.-> CmdK["Modal: Cmd+K Palette (Desktop) / Voice STT Sheet (Android)"]
```

### 3.4 Human-in-the-Loop Approval & Tool Review Flow

```mermaid
stateDiagram-v2
    [*] --> AgentAction: Agent calls tool (e.g. invoice.create_draft)\nor requests lock-ai permission
    AgentAction --> PolicyCheck: Policy Prover evaluates PermissionRule
    PolicyCheck --> Denied: PolicyEffect::Deny (Default)
    PolicyCheck --> Executed: PolicyEffect::Allow (no review_workflow)
    PolicyCheck --> PendingApproval: PolicyEffect::RequireApproval\nor Tool has ReviewWorkflowSpec

    PendingApproval --> PushQueued: Create durable ApprovalItem\n+ NotificationRecord (android_push)
    PushQueued --> ReviewingOnPhone: Sync via SSE or POST /api/v1/sync

    ReviewingOnPhone --> QueuedOfflineDecision: User Approves/Denies in Subway\n(ClientCommand with UUIDv7)
    QueuedOfflineDecision --> ServerApply: POST /api/v1/sync (idempotent retry safe)
    ReviewingOnPhone --> ServerApply: Online direct sync

    ServerApply --> Approved: DecideApproval(approve=true)\n+ optional override_args
    ServerApply --> UserDenied: DecideApproval(approve=false)
    PendingApproval --> Expired: Now > expires_at

    Approved --> Fulfilled: Host executes ApprovalContinuation\n(InvokeTool / ApproveLockAiRequest / GrantPermission)
    Fulfilled --> [*]
    UserDenied --> [*]
    Denied --> [*]
    Expired --> [*]
```

---

## 4. Offline-First & Durable Sync UX ("NYC Subway Mode")

The frontend sync engine implements the exact contract in `crates/ae-protocol/src/sync.rs`:
- **Live Push Stream:** `GET /api/v1/events/stream` sending `Last-Event-ID: <last_seen_seq>` to resume `ServerEvent` records with zero gaps.
- **Single-Roundtrip Catch-Up & Flush:** `POST /api/v1/sync` with `SyncRequest { client_id, after_seq, limit, commands }` returning `SyncResponse { server_time, acks, events, latest_seq, has_more }`.
- **At-Most-Once Side Effects:** Every user mutation creates a `ClientCommand` with a client-generated **UUIDv7** `command_id` before any network call. Retrying the exact `command_id` after an ambiguous drop returns `CommandAck { deduplicated: true, ... }`.

### 4.1 Connectivity & Sync State Machine

```mermaid
stateDiagram-v2
    [*] --> HydratingLocal: Load local SQLite / IndexedDB snapshot\n+ last_seen_seq + pending outbox
    HydratingLocal --> Syncing: POST /api/v1/sync (flush outbox + pull events)

    Syncing --> Syncing: response.has_more == true\n(advance after_seq = latest page seq)
    Syncing --> LiveSSE: has_more == false & outbox empty\n-> open GET /api/v1/events/stream
    Syncing --> AmbiguousRetry: Network drop / timeout MID-POST\n(keep command_id in outbox!)
    Syncing --> Offline: Navigator offline / DNS fail / unreachable host

    LiveSSE --> Syncing: User queues new ClientCommand\nor detects seq gap
    LiveSSE --> Reconnecting: SSE socket dropped / heartbeat missed

    Reconnecting --> Syncing: Backoff timer fires (1s, 2s, 4s, 8s, max 30s)\nor user taps "Retry"
    Reconnecting --> Offline: Consecutive failures >= 3 or OS reports no network

    AmbiguousRetry --> Syncing: Signal returns -> resend EXACT same command_id\n(Server returns deduplicated: true if already applied)
    AmbiguousRetry --> Offline: OS reports no network

    Offline --> Syncing: OS network restored / Tailscale up / manual tap
```

### 4.2 Exact UI States for `AeSyncBanner`

| Sync State | Visual Appearance | Banner Copy (Mobile / Desktop) | User Actions & Behavior |
| :--- | :--- | :--- | :--- |
| **Online / Live SSE** | Calm emerald dot (`#34D399`), compact pill (`36px` desktop chip, hidden/minimal on mobile after 3s unless tapped) | `Live • seq #4812` | Tapping opens connection details (`server_time`, RTT, Tailscale endpoint, manual Force Sync). |
| **Syncing / Catch-up** | Sky spinner (`#38BDF8`), slim indeterminate or progress bar (`has_more: true`) | `Syncing 14 events… (2 queued)` | Non-blocking; UI updates incrementally as `ServerEvent` pages arrive. |
| **Reconnecting** | Amber pulsing dot (`#FBBF24`), subtle amber surface tint | `Reconnecting in 4s…` | Displays `Retry Now` button (`48px` tap target on mobile). Local writes remain enabled. |
| **Ambiguous-Signal Retry** | Violet shield + spinner (`#A78BFA`) — distinct from error! | `Verifying delivery • Safe retry active (1)` | Triggered when `POST /api/v1/sync` drops after bytes were sent (classic subway tunnel entry). Explains: *"Idempotency key `0193a8f2` protects against duplicate execution."* |
| **Offline (Subway Mode)** | Calm neutral slate bar (`#1E293B` dark / `#E2E8F0` light) with cloud-slash icon — **never alarmed red** | `Offline • Cached 4m ago • 3 queued` | Shows data freshness (`last_synced_at`), taps open `AeOutboxDrawer`. Every read view, draft editor, task form, prompt input, and approval decision stays fully usable! |

### 4.3 Mid-Tunnel Ambiguous Signal Sequence (Idempotency Guarantee)

```mermaid
sequenceDiagram
    actor User as Operator (Android on NYC Subway)
    participant UI as Vue 3 UI + Pinia
    participant DB as Local SQLite Outbox
    participant Core as auto-entity Core (/api/v1/sync)

    User->>UI: Slides "Approve & Send Invoice #1042"
    UI->>DB: Persist ClientCommand { command_id: "0193a8f2-...", action: decide_approval }
    UI-->>User: Optimistic UI: Card moves to "Sending (Protected • 0193a8f2)"
    UI->>Core: POST /api/v1/sync (commands: [0193a8f2-...])
    Note over Core: Core processes approval & invokes invoice.send!
    Core--xUI: Train enters tunnel — TCP reset before HTTP 200 arrives!
    UI->>DB: Mark command state = "ambiguous_retry" (DO NOT drop!)
    UI-->>User: Banner: "Verifying delivery • Safe retry active" (No duplicate send possible)
    Note over User,Core: 90 seconds later — train reaches next station
    UI->>Core: Retry POST /api/v1/sync (EXACT same command_id: "0193a8f2-...")
    Core-->>UI: SyncResponse { acks: [{ command_id: "0193a8f2-...", ok: true, deduplicated: true, event_seq: 4819 }], events: [...] }
    UI->>DB: Remove command from outbox, persist last_seen_seq = 4819
    UI-->>User: Toast: "Invoice #1042 confirmed sent (verified once • seq #4819)"
```

### 4.4 Pending Outbox Queue Drawer (`AeOutboxDrawer`) & Optimistic Badges

- **Optimistic UI Badges:** Any task, prompt, Clawtree message, or approval decision queued locally displays an inline **Idempotency Pill**:
  - `Queued Offline • 0193a8` (Amber outline, dashed border on card)
  - `Verifying Delivery • 0193a8` (Violet shield icon during `ambiguous_retry`)
  - `Synced • #4819` (Briefly flashes Emerald for `2s`, or `Verified Once ✓` if `CommandAck.deduplicated === true`, then settles into standard server-confirmed state).
- **Outbox Drawer Capabilities:**
  - Lists every pending `ClientCommand` in FIFO order showing: human-readable action label (for all 9 `CommandAction` variants: `upsert_entity`, `create_project`, `create_task`, `update_task`, `spawn_agent`, `prompt_agent`, `decide_approval`, `invoke_tool`, `clawtree_send`), target entity/project, `queued_at` relative time, retry attempt count, and truncated UUIDv7 `command_id`.
  - **Safe Cancellation Guard:** Users can tap `Cancel` **only** while state is `queued` (never transmitted). Once a command enters `in_flight` or `ambiguous_retry`, cancellation is disabled with tooltip *"Already transmitted — waiting to verify server outcome safely."*
  - **Error Resolution:** If `CommandAck.ok === false` (e.g., `ApprovalStatus::Expired` or `PolicyEffect::Deny`), the item stays pinned in a `Needs Attention` section of the drawer with the exact `CommandAck.error` string and `Dismiss` / `Edit & Retry (new command_id)` actions.
- **Zero-Loss Draft Preservation:**
  - Every text input (Agent Prompt Composer, Clawtree quick-reply, Task Creator, Invoice Memo override, Tool Manifest editor) auto-saves to local SQLite/IndexedDB every `300ms` keyed by `(route, target_id)`.
  - Offline voice recordings store raw Opus/WebM audio blobs in local storage (`drafts.audio_blob_path`) with a `"Recorded 12s • Will transcribe via stt.transcribe when online"` chip. App termination, Android OS background kill, or battery death loses zero keystrokes or audio.

---

## 5. Guided Setup & Provisioning Wizard (Desktop & Internal Web)

Launched automatically on first run (or reopened anytime via `/setup`) inside a focused `880px` centered workspace with a persistent 5-step progress rail, live validation diagnostics, and non-destructive Back/Resume support.

```text
+----------------------------------------------------------------------------------+
|  auto-entity Setup & Provisioning                                  [Skip / Help] |
+----------------------------------------------------------------------------------+
|  [1. Core Daemon] --> [2. Hosting & lock-ai] --> [3. Security] --> [4. Tools]    |
|  --> [5. Mobile Pairing]                                                         |
+----------------------------------------------------------------------------------+
```

### Step 1: Core Daemon Mode

Allows operators to choose whether this Desktop app connects to an existing homelab `auto-entity` core or supervises a local instance directly.

```text
+----------------------------------------------------------------------------------+
|  Step 1 of 5 — Choose Core Daemon Mode                                           |
|                                                                                  |
|  +------------------------------------+   +------------------------------------+ |
|  | (*) Connect to Remote Homelab      |   | ( ) Manage Local Daemon (Desktop)  | |
|  |                                    |   |                                    | |
|  | Connect over LAN, WireGuard, or    |   | Tauri supervises local auto-entity | |
|  | Tailscale to your always-on core.  |   | binary + SQLite WAL on this box.   | |
|  +------------------------------------+   +------------------------------------+ |
|                                                                                  |
|  Core Endpoint URL    [ https://ae-core.homelab.ts.net:8443                  ]   |
|  Operator Auth Token  [ ••••••••••••••••••••••••••••••••         ] [Paste/Scan]  |
|  Transport Check      [ Test Connection ]  ->  (●) Reachable • 14ms • seq #4812  |
|                                                                                  |
|                                                         [ Next: Hosting -> ]     |
+----------------------------------------------------------------------------------+
```

- **Internal Web Hosting Note:** In Web builds, "Manage Local Daemon" is disabled with an explanatory badge (*"Desktop Tauri only — Web UI connects to its serving homelab daemon"*), pre-filling `window.location.origin` as the default endpoint.

### Step 2: Hosting Architecture & `lock-ai` Connectivity Verification

Maps directly to `HostSpec`, `HostProviderKind` (`local`, `docker`, `proxmox`, `ssh`), and `HostRuntimeStatus`.

```text
+----------------------------------------------------------------------------------+
|  Step 2 of 5 — Hosting Architecture & lock-ai Sandboxes                          |
|                                                                                  |
|  Select Host Provider (HostProviderKind):                                        |
|  [ Local Bare-Metal ]  [ Docker / Podman ]  [* Proxmox VE *]  [ Remote SSH ]     |
|                                                                                  |
|  Host Name            [ pve-homelab-01                                       ]   |
|  lock-ai Control URL  [ http://10.10.20.15:7700                              ]   |
|  Isolation Driver     ( ) bwrap (fast Linux)   (*) firecracker   ( ) qemu        |
|  Tenancy Mode         [ ] Multi-Tenant VM (share one VM across multiple agents)  |
|                           (Unchecked = Dedicated VM/sandbox per agent)           |
|                                                                                  |
|  --- Proxmox VE Provider Config (HostSpec.config) ----------------------------   |
|  PVE API Endpoint     [ https://10.10.20.10:8006/api2/json                   ]   |
|  PVE Node Name        [ pve-node-1          ]   Template VMID [ 9100         ]   |
|  Storage Pool         [ local-lvm           ]   API Token ID  [ ae@pam!prov  ]   |
|  API Token Secret     [ ••••••••••••••••••• ]   (Stored on trusted host only)    |
|                                                                                  |
|  [ Verify lock-ai Connectivity ]                                                 |
|  +----------------------------------------------------------------------------+  |
|  | (●) HostRuntimeStatus: running=true | lockai_healthy=true                  |  |
|  |     Endpoint: http://10.10.20.15:7700 | Checked: 2s ago                    |  |
|  |     Detail: "lockai v0.4.2 ready • firecracker KVM available"              |  |
|  +----------------------------------------------------------------------------+  |
|                                                                                  |
|  [ <- Back ]                                            [ Next: Security -> ]    |
+----------------------------------------------------------------------------------+
```

- **Dynamic Provider Sub-Forms (`HostSpec.config`):**
  - `local`: systemd unit name, workspace base path, no Docker dependency badge.
  - `docker`: daemon socket/TCP URI, container image tag, network mode (`none`/bridge).
  - `proxmox`: PVE API URL, node, `template_vmid` (e.g., `9100`), storage, clone mode (VM vs LXC), PVE API token.
  - `ssh`: `user@host:port`, Tailscale/WireGuard IP, SSH key reference on trusted host.

### Step 3: Security Posture (Least-Permissible Baseline)

Visualizes and confirms the security contract before any agent or tool can run:

- **Default-Deny Architecture Diagram:** Two side-by-side trust zone cards:
  - **Untrusted Sandbox (`lock-ai`)**: Runs `agy`/`claude`/`codex`. Zero direct internet by default, zero access to host secrets, every external action evaluates against `PolicyEffect::Deny` unless matched by an explicit `PermissionRule` or operator-approved `ApprovalItem`.
  - **Trusted Host (`auto-entity` core + `-tools`)**: Holds `DeclaredToolPermissions.required_secrets` (Stripe keys, SMTP tokens, PVE API tokens), runs 2-phase `follow_up_tool` executions only after signed human approval.
- **Explicit Baseline Checklist (all checked by default, locked or guarded with warning if weakened):**
  - `[x] Default PolicyEffect = Deny for all newly registered entities and tools`
  - `[x] Never inherit host OS user CLI logins (~/.claude, ~/.gemini, ~/.codex) or inject host tool secrets into sandboxes`
  - `[x] Require operator opt-in (requires_operator_opt_in = true) before activating tool domains/capabilities`
  - `[ ] Optional: Require Android biometric confirmation for high-impact ToolActionReview approvals`

### Configuration -> AI Provider Integrations (`/integrations`)

Dedicated, isolated provider authentication so `agy`, `claude`, and `codex` sessions never reuse the host OS user's personal login files or ambient shell API keys:

- **Built-In Provider Catalog** (all start `Disconnected` in `ProviderIntegration`):
  - **Anthropic (`claude`)**: Interactive isolated `claude auth login` (`--claudeai`, `--console`, or `--sso`) with live OAuth URL extraction and status verification via `claude auth status --json`, or isolated vault API key (`ANTHROPIC_API_KEY`).
  - **Google Gemini (`agy`)**: Interactive isolated AGY / Gemini OAuth profile (`AGY_HOME`, `GEMINI_CLI_HOME`, `XDG_CONFIG_HOME`) or isolated vault API key (`GEMINI_API_KEY`).
  - **OpenAI (`codex`)**: Interactive isolated `codex login --device-auth` with live device code copy & verification via `codex login status`, or isolated vault API key (`OPENAI_API_KEY`).
  - **Custom Providers**: Extensible for additional accounts or custom CLI/API providers.
- **Session Credential Wiring**: Spawning an agent via `POST /api/v1/agents` (or offline sync `SpawnAgent`) resolves the chosen or default connected `ProviderIntegration` and injects ONLY that isolated profile into `lock-ai` (`read_only_mounts` at `/etc/auto-entity/creds/<id>` + provider env vars) or scrubbed local CLI runs.

### Step 4: Tools & Integrations (`auto-entity-tools` & Custom Manifests)

- **Starter Tool Catalog** (each card maps to `ToolDefinition` and starts `enabled: false`):
  1. **`auto-entity-tools-stt` (`stt.transcribe`)** — Transport: `http`/`exec`, Default Effect: `allow` (safe read-only voice-to-text for mobile mic).
  2. **`auto-entity-tools-invoice` (`invoice.create_draft` -> `invoice.send`)** — Transport: `http`/`unix`, Default Effect: `require_approval`, includes **2-Phase `ReviewWorkflowSpec`** (`review_title: "Review & Send Invoice"`, `follow_up_tool: "invoice.send"`, `notify_priority: "high"`).
  3. **Custom Manifest Import** — Drag-and-drop JSON/YAML or paste editor supporting `ToolDefinition` or `LockAiPluginManifest`.
- **Explicit Opt-In Permission Drawer:** Toggling any tool ON opens an inline review panel displaying `declared_permissions`:
  - `lockai_capabilities`: e.g. `["invoice.create_draft"]` (`expose_to_lockai: true`)
  - `required_domains`: e.g. `["api.stripe.com"]`
  - `required_secrets`: e.g. `["STRIPE_API_KEY"]` (with status badge `Configured on Host` / `Missing Secret`)
  - Button: `[ Confirm Opt-In & Enable Tool ]`

### Step 5: Mobile Pairing & Push Notifications

- **Left Pane — Android QR Code Pairing:**
  - Displays a high-contrast QR code encoding `{ endpoint_lan, endpoint_tailscale, pairing_token, fingerprint_sha256, expires_in: 300 }`.
  - Network reachability indicator (`Tailscale IP detected: 100.x.y.z` + LAN fallback).
  - Live status updates to `"Paired: android-pixel-9 (client_id confirmed)"` as soon as the phone scans.
- **Right Pane — Verification Suite:**
  1. `[ Send Test Push Notification ]` — Dispatches a `NotificationRecord` (`channel: "android_push"`, `priority: "high"`, `title: "auto-entity Paired"`) and shows delivery confirmation (`delivered: true`).
  2. `[ Run Offline Sync Verification ]` — Executes a real `SyncRequest` -> `SyncResponse` roundtrip with a test idempotent `command_id` and validates `latest_seq` alignment and deduplication behavior.
- Primary CTA: `[ Launch Mission Control ]`

---

## 6. Core Screen Blueprints & Layouts (Desktop + Android)

### 6.1 Screen 1 — Mission Control / Overview (`/`)

Backed by `DashboardOverview` (`server_time`, `latest_seq`, `infra_nodes`, `pending_approvals`, `active_agents`, `active_projects`, `open_tasks`, `registered_tools`).

#### Desktop Layout (`>= 1280px`)

```text
+-------------------+----------------------------------------------------------------------+
| auto-entity       | [ Overview ]         [ Cmd+K Search or run command... ]  (●) Live #4812 |
|-------------------|----------------------------------------------------------------------+
| > Overview        | [!] UPS WARNING: rack-ups-01 ON BATTERY (OB) — 84% • 38m left  [View]|
|   Approvals  [ 3 ]|                                                                      |
|   Agents     [ 4 ]| +--------------+ +--------------+ +--------------+ +--------------+  |
|   Projects   [ 3 ]| | PENDING      | | ACTIVE       | | OPEN         | | INFRA        |  |
|   Infra      [ 6 ]| | APPROVALS    | | AGENTS       | | TASKS        | | HEALTH       |  |
|   Tools      [ 9 ]| |   3 urgent   | | 4 (1 input)  | |  18 open     | | 5/6 healthy  |  |
|                   | +--------------+ +--------------+ +--------------+ +--------------+  |
|                   |                                                                      |
|                   | +--- Pending Approvals (Top 3) ---+ +--- Active Agents ------------+ |
|                   | | [!] Review & Send Invoice: XYZ  | | (◉) agy-contract-a  working  | |
|                   | |     $4,250.00 • Contract A      | |     pve-01 / sb-41  "tests"  | |
|                   | |     [ Review ] [ Quick Deny ]   | | (▲) claude-game-b  needs_in  | |
|                   | |---------------------------------| |     pve-01 / sb-42  [Reply]  | |
|                   | | [!] lock-ai perm: docs.rs       | | (○) codex-homelab   idle     | |
|                   | |     agy-contract-a • TTL 15m    | |     local / sb-12            | |
|                   | |     [ Approve 15m ] [ Deny ]    | |              [Clawtree ->]   | |
|                   | +---------------------------------+ +------------------------------+ |
|                   |                                                                      |
|-------------------| +--- Infrastructure & UPS Snapshot (infra_nodes) ------------------+ |
| [Hosts / Setup]   | | pve-node-1 (●) CPU 42% RAM 68% 58C  | rack-ups-01 (▲) OB 84% 38m | |
| [Outbox: 0]       | | nas-truenas (●) CPU 11% DISK 71%    | vm-lockai-01 (●) 3 VMs     | |
+-------------------+----------------------------------------------------------------------+
```

#### Android Portrait Layout (`390px`)

```text
+-----------------------------------+
| (●) Live #4812   Overview     [≡] |
+-----------------------------------+
| [!] rack-ups-01 ON BATTERY 84%    |
|     Est. 38m remaining   [Open >] |
+-----------------------------------+
| +---------------+ +-------------+ |
| | 3 Approvals   | | 4 Agents    | |
| | 1 needs input | | 1 waiting   | |
| +---------------+ +-------------+ |
|                                   |
| ACTION REQUIRED                   |
| +-------------------------------+ |
| | [!] Review & Send Invoice     | |
| |     XYZ Corp • $4,250.00      | |
| |     [ Review on Phone  ---> ] | |
| +-------------------------------+ |
| +-------------------------------+ |
| | (▲) claude-game-b needs input | |
| |     "Approve shader refactor?"| |
| |     [ Open Shell / Reply ]    | |
| +-------------------------------+ |
|                                   |
| INFRA SUMMARY (5/6 Healthy)       |
| [pve-1 ● 42%] [nas ●] [ups ▲ 84%] |
|                                   |
|                          ( MIC )  |  <-- 56px Thumb-Zone Voice STT FAB
+-----------------------------------+
| [Home] [Appr 3] [Agnt] [Proj] [In]|
+-----------------------------------+
```

---

### 6.2 Screen 2 — Infra Monitor (`/infra`)

Backed by `Vec<InfraSnapshot>` (`node_id`, `name`, `kind: InfraKind`, `health: HealthState`, `compute: Option<ComputeTelemetry>`, `ups: Option<UpsTelemetry>`, `labels`, `alerts`, `observed_at`).

- **Filter Chips:** `All`, `UPS`, `Proxmox Nodes`, `Proxmox VMs`, `Homelab Hosts`, `Docker`, `NAS`, `Network/Sensors`.
- **Staleness Guard:** If `now - observed_at > 90s`, card displays a muted clock pill `"Stale • 3m ago"` so cached telemetry is never mistaken for live power readings.
- **UPS Gauge Card (`AeUpsGaugeCard`) Specifications:**
  - Large radial or segmented horizontal battery bar (`battery_charge_pct`) in `tabular-nums`.
  - Prominent countdown (`battery_runtime_sec` formatted `MMm SSs` or `Hh MMm`).
  - Secondary telemetry row: `load_pct`, `output_watts`, `input_voltage` (e.g. `119.4V` vs `0.0V` during outage).
  - Status-driven Alert Banner:
    - `OB` -> Amber full-width banner inside card + top summary bar.
    - `OB LB` -> Critical Rose sticky banner across the entire app shell with `"Critical Power Loss"` and quick link to active VMs/agents.

#### Desktop Infra Grid (`>= 1280px`)

```text
+----------------------------------------------------------------------------------+
| Infra Monitor    [All (6)] [UPS (1)] [Proxmox (3)] [Hosts (1)] [NAS (1)]         |
+----------------------------------------------------------------------------------+
| +-- UPS: rack-ups-01 (APC Smart-UPS 1500) -----------------------+  [ OB • ▲ ]  |
| | [!] ON BATTERY — AC Input Lost (0.0V). Running on battery.                     |
| |                                                                                |
| |  BATTERY          EST. RUNTIME       LOAD              OUTPUT                  |
| |  84.0%            38m 12s            41.2%             412 W                   |
| |  [################....]              [########............]                    |
| |  Alerts: ["ac_power_lost"]                          Observed: 4s ago           |
| +--------------------------------------------------------------------------------+
|                                                                                  |
| +-- pve-node-1 (proxmox_node) ● ---+  +-- vm-lockai-9101 (proxmox_vm) ● -------+ |
| | CPU  42.3% [########............]|  | CPU  18.5% [####................]      | |
| | RAM  43.5 / 64.0 GB (68%)        |  | RAM   6.2 / 16.0 GB (39%)              | |
| | DISK 410 / 1000 GB  | TEMP 58°C  |  | Active Sandboxes: 3  | Uptime: 14d 6h  | |
| | Active VMs: 7       | Up: 42d 3h |  | Labels: env=homelab, driver=firecracker| |
| +----------------------------------+  +----------------------------------------+ |
+----------------------------------------------------------------------------------+
```

#### Android Portrait Infra Layout (`390px`)

```text
+-----------------------------------+
| (●) Live #4812   Infra        [≡] |
+-----------------------------------+
| [All] [UPS] [Proxmox] [NAS]       |
|                                   |
| +-------------------------------+ |
| | rack-ups-01      [ OB • ▲ ]   | |
| | ON BATTERY — 0.0V Input       | |
| |  84% Batt    |   38m 12s left | |
| | [#############...]            | |
| | Load 41% • 412W • 4s ago      | |
| +-------------------------------+ |
|                                   |
| +-------------------------------+ |
| | pve-node-1       [Healthy ●]  | |
| | CPU 42% • RAM 68% • 58°C      | |
| | 7 Active VMs • Up 42d         | |
| +-------------------------------+ |
|                                   |
| +-------------------------------+ |
| | nas-truenas      [Healthy ●]  | |
| | Disk 71% • CPU 11% • 44°C     | |
| +-------------------------------+ |
+-----------------------------------+
| [Home] [Appr 3] [Agnt] [Proj] [In]|
+-----------------------------------+
```

---

### 6.3 Screen 3 — Entities & Agent Shells + Clawtree View (`/agents`)

Combines `Entity` (`EntityKind::Agent`, `EntityStatus`, `granted_capabilities`), `AgentSessionSpec` (`runtime`: `agy`/`claude`/`codex`/custom, `role`, `host_id`, `sandbox_id`, `lockai_session_id`, `project_id`, `clawtree_session`), `SpawnAgentRequest`, `PromptAgentRequest`, and the **Clawtree Alternative View** backed by `ClawtreeSession` (`name`, `nickname`, `agent`, `folder`, `status: ClawtreeStatus`, `entity_id`, `project_id`) and `ClawtreeSendRequest`.

- **Primary View Switcher (Top-Right Segmented Control):** `[ Agent Shells ]` | `[ Clawtree View ]` | `[ All Entities ]`
- **Agent Shells View:**
  - Left list (Desktop) / Sheet selector (Mobile) of active `AgentSessionSpec` sessions with runtime pill (`agy`, `claude`, `codex`), sandbox isolation pill (`lock-ai • firecracker`), and `+ Spawn Agent` CTA (`SpawnAgentRequest` modal: pick `runtime`, `role`, `host_id`, reuse `sandbox_id` or new VM, `project_id`, `workspace_seed`, `initial_prompt`).
  - Right live `AeAgentConsole`: ANSI-capable streaming PTY viewer (`terminal.bg: #070A0E`), auto-scroll lock toggle, copy/filter log controls, and bottom **Prompt Composer** with inline **STT Mic Button** (`stt.transcribe`), draft auto-save, and offline queue indicator.
- **Clawtree Alternative View (`AeClawtreeBoard`):**
  - Groups or filters sessions by the exact 4 `ClawtreeStatus` buckets (`needs_input` always surfaced first, then `working`, `waiting_on_subagents`, `idle`).
  - Each card shows `nickname || name`, `agent` badge (`agy`/`claude`/`codex`), truncated `folder` path, linked `project_id` badge, and an **Inline Quick `send_message` Bar** (`ClawtreeSendRequest { to, message }`) queued via `CommandAction::ClawtreeSend` when offline!

#### Desktop Split View — Agent Shells (`>= 1280px`)

```text
+----------------------------------------------------------------------------------+
| Agents & Entities        [ *Agent Shells* | Clawtree | All ]    [ + Spawn Agent ]|
+------------------------+---------------------------------------------------------+
| SESSIONS (4)           | agy-contract-a  [agy] [working ◉]  sandbox: sb-41 (pve) |
|                        | Project: Contract A   | Caps: invoice.create_draft      |
| > agy-contract-a   ◉   |---------------------------------------------------------|
|   agy • Contract A     | $ agy --role worker --workspace /work/contract-a        |
|                        | [14:02:11] Reading Q4 timesheet entries...              |
|   claude-game-b    ▲   | [14:02:14] Invoking tool invoice.create_draft (XYZ)     |
|   claude • Game B      | [14:02:15] Tool awaiting_review=true (appr_0193a8)      |
|   "Needs input"        | [14:02:15] Paused pending operator phone approval.      |
|                        |                                              [Follow v] |
|   codex-homelab    ○   |---------------------------------------------------------|
|   codex • Homelab      | [Mic] [ Send follow-up prompt to agy-contract-a...    ] |
|                        |       Draft saved locally                    [ Send -> ]|
+------------------------+---------------------------------------------------------+
```

#### Desktop & Android — Clawtree Alternative View (`?view=clawtree`)

```text
Desktop Clawtree Board:
+----------------------------------------------------------------------------------+
| Agents & Entities        [ Agent Shells | *Clawtree* | All ]   Filter: [All v]   |
+----------------------------------+-----------------------------------------------+
| NEEDS INPUT (1) [▲ Amber]        | WORKING (2) [◉ Indigo]                        |
| +------------------------------+ | +-------------------------------------------+ |
| | Shader Architect (game-b-1)  | | | Invoice Runner (contract-a-main)          | |
| | [claude] ~/proj/game-b       | | | [agy] ~/proj/contract-a • ent_04          | |
| | > [Quick send_message...][>] | | | > [Quick send_message...           ] [>]  | |
| +------------------------------+ | +-------------------------------------------+ |
|                                  |                                               |
| WAITING ON SUBAGENTS (1) [Violet]| IDLE (1) [○ Sky]                              |
| +------------------------------+ | +-------------------------------------------+ |
| | Homelab Orchestrator         | | | Infra Docs Helper                         | |
| | [agy] ~/homelab/ansible      | | | [codex] ~/homelab/docs                    | |
| | > [Quick send_message...][>] | | | > [Quick send_message...           ] [>]  | |
| +------------------------------+ | +-------------------------------------------+ |
+----------------------------------+-----------------------------------------------+

Android Portrait Clawtree Stack (390px):
+-----------------------------------+
| (●) Live #4812   Agents       [≡] |
+-----------------------------------+
| [ Shells ] [ *Clawtree (4)* ]     |
| [All] [Needs Input 1] [Working 2] |
|                                   |
| +-------------------------------+ |
| | ▲ NEEDS INPUT   [claude]      | |
| | Shader Architect              | |
| | ~/proj/game-b                 | |
| | [Mic][ Quick message... ] [>] | |
| +-------------------------------+ |
| +-------------------------------+ |
| | ◉ WORKING       [agy]         | |
| | Invoice Runner                | |
| | ~/proj/contract-a             | |
| | [Mic][ Quick message... ] [>] | |
| +-------------------------------+ |
+-----------------------------------+
```

---

### 6.4 Screen 4 — Projects & Todo Workspace (`/projects`)

Backed by `Project` (`id`, `name`, `description`, `category`, `status: ProjectStatus`, `workspace_seed`, `default_host_id`, `allowed_capabilities`, `metadata`) and `TaskItem` (`id`, `project_id`, `title`, `description`, `status: TaskStatus`, `priority: TaskPriority`, `assignee_entity_id`, `tags`, `due_at`).

- **Project Selector Rail / Horizontal Pills:** Displays `Project.name`, `category` (`contract`, `side_project`, `homelab`, `personal`, `ops`), `ProjectStatus` dot, and a subtle capability count chip (`allowed_capabilities.length` — e.g., `"0 external caps (isolated)"` or `"2 caps"`).
- **View Modes:**
  - **Desktop:** Toggle between **Compact List View** and **Kanban Board** (`todo` | `queued` | `in_progress` | `waiting_approval` | `blocked` | `done`).
  - **Android:** Prioritized **List View** grouped by active status with swipe-right to mark `done` and swipe-left to assign an Agent Entity (`assignee_entity_id`) or change priority.
- **Offline Task Creation:** Tapping `+ New Task` opens a lightweight bottom sheet (Android) / inline bar (Desktop) creating a `CommandAction::CreateTask` with instant optimistic insertion and a `Queued Offline` pill when underground.

#### Desktop Kanban / Workspace Layout (`>= 1280px`)

```text
+----------------------------------------------------------------------------------+
| Projects: [ *Contract A* ] [ Side Project Game B ] [ Homelab Ops ]  [+ Project]  |
| Seed: git@home:client/contract-a.git | Host: pve-01 | Caps: invoice.create_draft |
| View: [ List | *Board* ]   Filter: [All Assignees v]               [ + Task ]    |
+--------------------+--------------------+--------------------+-------------------+
| TODO / QUEUED (3)  | IN PROGRESS (2)    | WAITING APPROVAL(1)| DONE (6)          |
| +----------------+ | +----------------+ | +----------------+ | +---------------+ |
| | [HIGH] Sync Q4 | | | [NORM] Draft   | | | [URG] Send XYZ | | | [v] Setup CI  | |
| | receipt ledger | | | Nov timesheet  | | | Invoice #1042  | | | agy-contract  | |
| | Unassigned     | | | @agy-contract  | | | -> Open Inbox  | | +---------------+ |
| | #billing       | | | Due: Nov 30    | | | #invoice       | |                   |
| +----------------+ | +----------------+ | +----------------+ |                   |
+--------------------+--------------------+--------------------+-------------------+
```

#### Android Portrait Layout (`390px`)

```text
+-----------------------------------+
| (●) Offline • 1q  Projects    [+] |
+-----------------------------------+
| [*Contract A*] [Game B] [Homelab] |
| Seed: contract-a.git • 1 cap      |
|                                   |
| WAITING APPROVAL (1)              |
| +-------------------------------+ |
| | [!] Send XYZ Invoice #1042    | |
| |     Assigned: @agy-contract-a | |
| |     [ Open Approval Card -> ] | |
| +-------------------------------+ |
|                                   |
| IN PROGRESS & TODO (4)            |
| +-------------------------------+ |
| | [ ] Draft Nov timesheet       | |
| |     @agy-contract-a • Normal  | |
| +-------------------------------+ |
| | [ ] Fix webhook retry backoff | |
| |     Queued Offline • 0193b1   | |  <-- Optimistic offline task
| +-------------------------------+ |
|                          ( MIC )  |
+-----------------------------------+
| [Home] [Appr 3] [Agnt] [Proj] [In]|
+-----------------------------------+
```

---

### 6.5 Screen 5 — Approval & Review Inbox (`/approvals`)

The flagship commuter workflow, backed by `ApprovalItem`, `ApprovalKind` (`tool_action_review`, `lock_ai_permission`, `lock_ai_feature_or_tool`, `tool_permission_grant`, `custom`), `ApprovalContinuation`, and `DecideApprovalRequest`.

#### Card Variant A: `tool_action_review` — "Review & Send Invoice for XYZ"

- Renders structured `ApprovalItem.preview` fields cleanly without raw JSON dumping:
  - Header: `title` (`"Review & Send Invoice — XYZ Corp"`), requester badge (`agy-contract-a`), `project_id` (`Contract A`), countdown to `expires_at`.
  - Structured Invoice Block: Recipient (`billing@xyzcorp.example`), Invoice `#1042`, itemized line items in `tabular-nums`, Subtotal / Tax / **Total (`$4,250.00`)**.
  - **Editable Memo Field:** Pre-filled from `preview.memo`; edits populate `DecideApprovalRequest.override_args` (e.g. `{ "memo": "Net 15 — thank you!" }`) before host executes `ApprovalContinuation::InvokeTool { tool_name: "invoice.send", args }`.
  - **Action Footer (Anti-Accidental-Tap Design):**
    - On Android: Full-width **Slide-to-Confirm `"Approve & Send ($4,250.00)"`** track (prevents pocket or bumpy-subway taps) paired with an explicit separated `Deny` button + optional note field.
    - On Desktop: `[ Deny with Note ]` on left, `[ Approve & Execute invoice.send ]` primary button on right.

#### Card Variant B: `lock_ai_permission` — Sandbox Egress / Capability Request

- Renders `LockAiAgentRequest` context embedded in `ApprovalItem.preview`:
  - Requester (`requester_entity_id`), sandbox (`sandbox_id`), target (`target`, e.g., `docs.rs` or `crates.io`), scope (`scope`), and agent-written `justification`.
  - **TTL Selector Chips** (maps to `ApprovalContinuation::ApproveLockAiRequest.ttl_seconds` / `override_args.ttl_seconds`): `[ 5m ]` `[ *15m* ]` `[ 1h ]` `[ 24h ]`.
  - Explicit trust callout: *"Temporary grant only. Auto-revokes when TTL expires."*

#### Android Portrait — Phone-Optimized Invoice Review Card (`390px`)

```text
+-----------------------------------+
| <-  Approval 1 of 3     [0193a8]  |
+-----------------------------------+
| [TOOL ACTION REVIEW]   Expires 4h |
| Review & Send Invoice for XYZ     |
| By: @agy-contract-a • Contract A  |
|                                   |
| +-------------------------------+ |
| | TO:  billing@xyzcorp.example  | |
| | INV: #1042       DUE: Net 15  | |
| |-------------------------------| |
| | Backend API Arch   20h $3,500 | |
| | Sync Hardening      5h   $750 | |
| |-------------------------------| |
| | TOTAL                  $4,250 | |
| +-------------------------------+ |
|                                   |
| Memo (editable override_args):    |
| [ November sprint milestones   ]  |
|                                   |
| Host Continuation:                |
| -> invoice.send (trusted host)    |
|                                   |
| [  Deny  ]                        |
| [ >>> Slide to Approve & Send >>>]|  <-- 52px tactile slide track
+-----------------------------------+
```

#### Desktop Split Inbox (`>= 1280px`)

```text
+----------------------------------------------------------------------------------+
| Approval & Review Inbox   [ *Pending (3)* | History ]   Filter: [All Kinds v]    |
+------------------------------+---------------------------------------------------+
| PENDING QUEUE                | [LOCK-AI PERMISSION]                 Expires 14m  |
|                              | Allow outbound HTTPS to docs.rs                   |
|   Review & Send Invoice: XYZ | Requester: agy-contract-a (sandbox: sb-41)        |
|   tool_action_review • $4250 |                                                   |
|   2m ago                     | JUSTIFICATION                                     |
|                              | "Need to check axum 0.8 Router state trait docs   |
| > Allow docs.rs (HTTPS)      |  to fix compiler mismatch in handler."            |
|   lock_ai_permission • 15m   |                                                   |
|   5m ago                     | TARGET & SCOPE                                    |
|                              | Target: docs.rs:443   | Scope: https_get_only     |
|   Enable tool: stripe-sync   |                                                   |
|   tool_permission_grant      | GRANT DURATION (ttl_seconds)                      |
|   1h ago                     | [ 5m ]  [ *15m (900s)* ]  [ 1h ]  [ 4h ]          |
|                              |                                                   |
|                              | Decision Note (optional):                         |
|                              | [ Approved for axum docs lookup                 ] |
|                              |                                                   |
|                              | [ Deny Request ]           [ Approve for 15m -> ] |
+------------------------------+---------------------------------------------------+
```

---

### 6.6 Screen 6 — Tools & Least-Privilege Policy Matrix (`/tools`)

Backed by `ToolDefinition`, `ToolTransport` (`http`, `unix`, `exec`, `builtin`), `DeclaredToolPermissions`, `ReviewWorkflowSpec`, `PermissionRule`, `PolicyEffect`, and `ServerEvent` audit entries.

- **Three Sub-Tabs:**
  1. **Installed Tools (`-tools`)** — Cards showing `name`, `provider_id`, `transport` pill, `expose_to_lockai` badge, `default_effect` pill, `declared_permissions` summary (`lockai_capabilities`, `required_domains`, `required_secrets`), and an interactive **2-Phase Review Workflow Visualizer** whenever `review_workflow` is present:
     ```text
     [ Sandbox Agent ] --(1. invoice.create_draft)--> [ auto-entity Core ]
            |                                                |
            x (No host secrets)               (2. Creates ApprovalItem + Push)
                                                             v
     [ Trusted Host ] <--(4. invoice.send + secrets)-- [ Operator Phone Review ]
     ```
  2. **Least-Privilege Policy Matrix (`AePermissionMatrix`)** — Interactive grid of `PermissionRule` rows (`subject` patterns: `*`, `entity:<id>`, `project:<id>`, `role:<name>`, `kind:<kind>`) against capability globs (`invoice.*`, `stt.*`, `git.push`), showing explicit `PolicyEffect` pills (`deny` default baseline row locked at bottom, `require_approval`, `allow`), `expires_at` countdown for temporary grants, and a live **"Policy Prover Simulator"** input (`subject` + `capability` -> displays simulated `PolicyDecision { effect, matched_rule_id, reason }`).
  3. **Manifest Editor & Audit Log** — Monaco/CodeMirror JSON/YAML editor for registering/editing a custom `ToolDefinition` with schema validation + read-only chronological Audit Log filtered from `ServerEvent` (`seq`, `event_type`, `entity_id`, `created_at`, expandable JSON payload).

#### Desktop Tools & Policy Matrix Layout (`>= 1280px`)

```text
+----------------------------------------------------------------------------------+
| Tools & Policy     [ Installed Tools ] [ *Policy Matrix* ] [ Manifest & Audit ]  |
+----------------------------------------------------------------------------------+
| Policy Prover Test: Subject [ entity:agy-contract-a ] Cap [ invoice.send ] [Test]|
| Result: [ REQUIRE_APPROVAL ] matched rule_02 ("Invoices require phone review")   |
+----------------------------------------------------------------------------------+
| RULE ID  | SUBJECT             | CAPABILITY           | EFFECT           | EXP   |
|----------|---------------------|----------------------|------------------|-------|
| rule_01  | kind:agent          | stt.transcribe       | [ ALLOW ]        | Never |
| rule_02  | project:contract-a  | invoice.create_draft | [ ALLOW ]        | Never |
| rule_03  | *                   | invoice.send         | [ REQ APPROVAL ] | Never |
| rule_04  | entity:agy-01       | net:docs.rs          | [ ALLOW ]        | 11m   |
| baseline | * (Implicit Default)| *                    | [ DENY (Locked)] | Always|
+----------------------------------------------------------------------------------+
|                                                                [ + Add Rule ]    |
+----------------------------------------------------------------------------------+
```

---

## 7. Vue 3 + Tauri v2 Component Library & Frontend Architecture Spec

### 7.1 Recommended Repository Structure (`auto-entity-dashboards`)

```text
auto-entity-dashboards/
├── package.json
├── vite.config.ts                 # Dual target: Tauri (desktop/android) + Internal Web SPA
├── uno.config.ts                  # Consumes design-tokens.json -> CSS custom properties
├── src/
│   ├── main.ts
│   ├── App.vue
│   ├── router/
│   │   └── index.ts               # Guarded routes (/setup, /pair, /, /approvals, /agents, /projects, /infra, /tools)
│   ├── protocol/
│   │   ├── types.ts               # Exact TypeScript mirrors of ae-protocol Rust structs & serde tags
│   │   └── guards.ts              # Runtime validators & Custom(String) enum helpers
│   ├── platform/
│   │   ├── runtime.ts             # Detect 'tauri-desktop' | 'tauri-android' | 'web'
│   │   ├── storage.ts             # StorageAdapter interface (outbox, events, drafts, meta)
│   │   ├── storage-sqlite.ts      # Tauri v2 SQLite WAL adapter (Desktop + Android)
│   │   ├── storage-idb.ts         # IndexedDB fallback adapter (Internal Web Hosting)
│   │   ├── secrets.ts             # OS Keyring / Android Keystore / Web session adapter
│   │   └── haptics.ts             # Android tactile feedback (approve slide, STT mic hold)
│   ├── sync/
│   │   ├── syncEngine.ts          # POST /api/v1/sync batcher, SSE Last-Event-ID, backoff, ambiguous retry
│   │   ├── uuid7.ts               # Monotonic UUIDv7 generator for ClientCommand.command_id
│   │   └── eventReducer.ts        # Deterministic ServerEvent -> Pinia store projector
│   ├── stores/
│   │   ├── useSyncStore.ts        # connectivityState, lastSeenSeq, outbox[], ambiguousIds
│   │   ├── useApprovalsStore.ts   # ApprovalItem map + optimistic pending decisions
│   │   ├── useEntitiesStore.ts    # Entity + AgentSessionSpec + ClawtreeSession
│   │   ├── useInfraStore.ts       # InfraSnapshot map + active UPS alerts
│   │   ├── useProjectsStore.ts    # Project + TaskItem + optimistic local tasks
│   │   ├── useToolsStore.ts       # ToolDefinition + PermissionRule + audit log
│   │   └── useUiStore.ts          # theme ('dark'|'light'), commuterGlare, drawer states
│   ├── components/
│   │   ├── sync/
│   │   │   ├── AeSyncBanner.vue
│   │   │   └── AeOutboxDrawer.vue
│   │   ├── approvals/
│   │   │   └── AeApprovalCard.vue
│   │   ├── infra/
│   │   │   └── AeUpsGaugeCard.vue
│   │   ├── agents/
│   │   │   ├── AeAgentConsole.vue
│   │   │   └── AeClawtreeBoard.vue
│   │   ├── policy/
│   │   │   └── AePermissionMatrix.vue
│   │   └── common/                # AeStatusBadge, AeVoiceFab, AeCommandPalette, AeSlideConfirm
│   └── views/                     # OverviewView, InfraView, AgentsView, ProjectsView, ApprovalsView, ToolsView, SetupWizardView, PairView
└── src-tauri/
    ├── Cargo.toml                 # Optional workspace dep on ae-protocol + tauri-plugin-sql/http/notification/biometric
    ├── tauri.conf.json
    ├── capabilities/
    │   ├── default.json           # Desktop least-privilege capability profile
    │   └── mobile.json            # Android capability profile (biometric, haptics, notifications, barcode/QR)
    └── src/
        ├── lib.rs                 # Mobile + Desktop entry, local daemon supervisor (desktop-only #[cfg])
        └── main.rs
```

### 7.2 Critical TypeScript / Serde Wire Alignment Notes

Frontend engineers MUST respect exact Rust `serde` serialization rules in `crates/ae-protocol/src/`:

1. **Externally Tagged `Custom(String)` Variants:** `EntityKind`, `AgentRuntime`, `InfraKind`, and `ApprovalKind` use `#[serde(rename_all = "snake_case")]` with no `tag = ...`. Unit variants serialize as strings (`"agent"`, `"lock_ai_permission"`), whereas `Custom("foo")` serializes as `{ "custom": "foo" }`. Type them as:
   ```ts
   export type EntityKind =
     | 'host' | 'infra' | 'ups' | 'sandbox' | 'agent'
     | 'project' | 'task' | 'tool' | 'person' | 'device'
     | { custom: string };
   ```
2. **Internally Tagged Enums (`#[serde(tag = "type", rename_all = "snake_case")]`):**
   - `ApprovalContinuation` serializes with `"type": "invoke_tool" | "approve_lock_ai_request" | "grant_permission"`.
   - `CommandAction` serializes with `"type": "upsert_entity" | "create_project" | "create_task" | "update_task" | "spawn_agent" | "prompt_agent" | "decide_approval" | "invoke_tool" | "clawtree_send"`. Note that tuple-struct variants like `CreateTask(CreateTaskRequest)` flatten their inner fields directly alongside `"type": "create_task"`, whereas struct variants like `UpdateTask { task_id, patch }` keep nested `task_id` and `patch` keys.
3. **Optional `Option<Option<String>>` in `UpdateTaskRequest`:** `assignee_entity_id` distinguishes `undefined` (leave unchanged) vs `null` (unassign) vs `"ent_123"` (assign). Always omit the key when unchanged.

### 7.3 Core Vue 3 Component Contracts (`<script setup lang="ts">`)

#### 1. `AeSyncBanner.vue`
Displays live SSE status, subway offline freshness, reconnecting countdown, ambiguous-signal idempotency reassurance, and pending outbox trigger.

```ts
export type SyncConnectionState =
  | 'live_sse'
  | 'syncing'
  | 'reconnecting'
  | 'ambiguous_retry'
  | 'offline';

export interface AeSyncBannerProps {
  state: SyncConnectionState;
  lastSeenSeq: number;
  serverTime?: string;            // ISO-8601 from SyncResponse.server_time
  lastSyncedAt?: string;
  outboxCount: number;
  ambiguousCount: number;         // Commands awaiting safe idempotent verification
  reconnectInSec?: number;
  hasMoreEvents?: boolean;        // Mirrors SyncResponse.has_more
  compact?: boolean;              // True on desktop top bar; false on mobile top strip
}

export interface AeSyncBannerEmits {
  (e: 'open-outbox'): void;
  (e: 'retry-now'): void;
  (e: 'inspect-connection'): void;
}
```
- **Accessibility:** Uses `role="status"` and `aria-live="polite"`; switches to `aria-live="assertive"` only when `ambiguousCount` resolves with an error.

#### 2. `AeApprovalCard.vue`
Renders both `tool_action_review` (structured invoice/diff preview with editable `override_args`) and `lock_ai_permission` (justification + TTL selector) with commuter-safe confirmation.

```ts
export interface AeApprovalCardProps {
  item: ApprovalItem;
  optimisticCommandId?: string;   // Present if decision is queued in offline outbox
  optimisticState?: 'queued' | 'ambiguous_retry' | 'deduplicated_ack';
  requireSlideConfirm?: boolean;  // Default true on Android for ToolActionReview
  requireBiometric?: boolean;
  disabled?: boolean;
}

export interface AeApprovalCardEmits {
  (e: 'decide', payload: {
    approvalId: string;
    decision: DecideApprovalRequest; // { approve, note?, decided_by?, override_args? }
  }): void;
  (e: 'open-entity', entityId: string): void;
  (e: 'open-project', projectId: string): void;
}
```
- **Slots:** `#preview-custom` (extensible renderer for future `ApprovalKind::Custom(String)` payloads).

#### 3. `AeUpsGaugeCard.vue`
Specialized telemetry card for `InfraSnapshot` entries where `ups` (`UpsTelemetry`) is present.

```ts
export interface AeUpsGaugeCardProps {
  snapshot: InfraSnapshot;        // Must contain snapshot.ups: UpsTelemetry
  staleThresholdSec?: number;     // Default 90
  compact?: boolean;              // Compact strip for Mission Control overview
}

export interface AeUpsGaugeCardEmits {
  (e: 'select', nodeId: string): void;
  (e: 'acknowledge-alert', payload: { nodeId: string; alert: string }): void;
}
```
- **Visual Rules:** Automatically promotes `ups.status === 'OB'` to amber warning state and `ups.status.includes('LB')` to critical rose banner regardless of `snapshot.health`. Formats `battery_runtime_sec` in `tabular-nums`.

#### 4. `AeAgentConsole.vue`
Live streaming output/PTY viewer + draft-preserving Prompt Composer with integrated STT microphone capture for an `AgentSessionSpec`.

```ts
export interface ConsoleLine {
  id: string;
  seq?: number;
  ts: string;
  stream: 'stdout' | 'stderr' | 'system' | 'prompt';
  text: string;                   // ANSI-safe rendered via ansi-to-html / xterm-lite
}

export interface AeAgentConsoleProps {
  session: AgentSessionSpec;
  entity?: Entity;
  lines: ConsoleLine[];
  streaming: boolean;
  offline: boolean;
  pendingPrompts: Array<{ commandId: string; prompt: string; queuedAt: string }>;
  sttAvailable: boolean;          // True when stt.transcribe tool is enabled
}

export interface AeAgentConsoleEmits {
  (e: 'send-prompt', request: PromptAgentRequest): void;
  (e: 'start-voice-capture'): void;
  (e: 'stop-voice-capture', audioBlob: Blob): void;
  (e: 'toggle-clawtree'): void;
  (e: 'inspect-sandbox', sandboxId: string): void;
}
```

#### 5. `AeClawtreeBoard.vue`
Alternative view mirroring Clawtree's `list_sessions` and `send_message` ergonomics across all 4 `ClawtreeStatus` states.

```ts
export interface AeClawtreeBoardProps {
  sessions: ClawtreeSession[];
  filterStatus?: ClawtreeStatus | 'all';
  layout: 'board' | 'stack';      // 'board' on Desktop >= 1024px, 'stack' on Android
  pendingSends: Record<string, string[]>; // session.name -> queued command_ids
}

export interface AeClawtreeBoardEmits {
  (e: 'send-message', payload: ClawtreeSendRequest): void;
  (e: 'open-shell', entityId: string): void;
  (e: 'open-project', projectId: string): void;
  (e: 'update:filterStatus', status: ClawtreeStatus | 'all'): void;
}
```

#### 6. `AeOutboxDrawer.vue`
Slide-over drawer (Desktop right / Android bottom sheet) exposing every locally persisted `ClientCommand` and its idempotent delivery lifecycle.

```ts
export interface OutboxEntry {
  command: ClientCommand;
  status: 'queued' | 'in_flight' | 'ambiguous_retry' | 'failed';
  attempts: number;
  lastAttemptAt?: string;
  lastError?: string;
  summary: string;                // Human label e.g. "Approve Invoice #1042"
}

export interface AeOutboxDrawerProps {
  open: boolean;
  entries: OutboxEntry[];
  recentAcks: CommandAck[];       // Last 10 acks showing deduplicated: true badges
  syncing: boolean;
}

export interface AeOutboxDrawerEmits {
  (e: 'close'): void;
  (e: 'flush-now'): void;
  (e: 'cancel-queued', commandId: string): void;   // Allowed ONLY when status === 'queued'
  (e: 'dismiss-failed', commandId: string): void;
  (e: 'retry-with-new-id', commandId: string): void;
}
```

#### 7. `AePermissionMatrix.vue`
Least-privilege `PermissionRule` manager + live Policy Prover simulator + 2-phase `ReviewWorkflowSpec` inspector.

```ts
export interface AePermissionMatrixProps {
  rules: PermissionRule[];
  tools: ToolDefinition[];
  readOnly?: boolean;
}

export interface AePermissionMatrixEmits {
  (e: 'create-rule', rule: Omit<PermissionRule, 'id'>): void;
  (e: 'revoke-rule', ruleId: string): void;
  (e: 'simulate-policy', query: { subject: string; capability: string }): void;
  (e: 'toggle-tool', payload: { toolName: string; enabled: boolean }): void;
}
```

### 7.4 Durable Local Outbox & Platform Storage Architecture

Both Tauri v2 targets (Desktop & Android) and Internal Web share a single TypeScript `StorageAdapter` contract so `syncEngine.ts` is 100% platform-agnostic:

```ts
export interface StorageAdapter {
  getSyncMeta(): Promise<{ clientId: string; lastSeenSeq: number; lastSyncedAt: string | null }>;
  setSyncMeta(patch: Partial<{ lastSeenSeq: number; lastSyncedAt: string }>): Promise<void>;
  enqueueCommand(entry: OutboxEntry): Promise<void>;
  listOutbox(): Promise<OutboxEntry[]>;
  updateOutboxStatus(commandId: string, patch: Partial<OutboxEntry>): Promise<void>;
  removeOutboxCommands(commandIds: string[]): Promise<void>;
  appendServerEvents(events: ServerEvent[]): Promise<void>;
  saveDraft(key: string, payload: { text?: string; json?: unknown; audioPath?: string; updatedAt: string }): Promise<void>;
  loadDraft(key: string): Promise<{ text?: string; json?: unknown; audioPath?: string; updatedAt: string } | null>;
}
```

#### Desktop & Android Implementation (`tauri-plugin-sql` SQLite WAL)

Uses SQLite in `PRAGMA journal_mode = WAL; PRAGMA synchronous = NORMAL;` so sudden Android background kills or laptop sleep never corrupt queued `ClientCommand` entries:

```sql
CREATE TABLE IF NOT EXISTS sync_meta (
  key TEXT PRIMARY KEY,
  value TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS outbox_commands (
  command_id TEXT PRIMARY KEY,          -- Client-generated UUIDv7
  client_id TEXT NOT NULL,
  queued_at TEXT NOT NULL,
  action_json TEXT NOT NULL,            -- Serialized ae_protocol::CommandAction
  summary TEXT NOT NULL,
  status TEXT NOT NULL DEFAULT 'queued',-- queued | in_flight | ambiguous_retry | failed
  attempts INTEGER NOT NULL DEFAULT 0,
  last_attempt_at TEXT,
  last_error TEXT
);

CREATE TABLE IF NOT EXISTS cached_events (
  seq INTEGER PRIMARY KEY,
  event_id TEXT NOT NULL,
  event_type TEXT NOT NULL,
  entity_id TEXT,
  project_id TEXT,
  payload_json TEXT NOT NULL,
  created_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS local_drafts (
  draft_key TEXT PRIMARY KEY,           -- e.g. "prompt:ent_04" or "approval:appr_0193a8"
  text_content TEXT,
  extra_json TEXT,
  audio_blob_path TEXT,                 -- App-private path for offline STT capture
  updated_at TEXT NOT NULL
);
```

#### Internal Web Hosting Implementation (`IndexedDB`)

When `window.__TAURI_INTERNALS__` is absent, `storage.ts` automatically resolves to `storage-idb.ts` (using `idb`) with four matching object stores (`sync_meta`, `outbox_commands`, `cached_events`, `local_drafts` storing offline audio as `Blob`). A lightweight Workbox Service Worker caches static Vue/CSS/font assets so refreshing the dashboard inside a spotty VPN/LAN drop still boots immediately from local state.

### 7.5 Tauri v2 Capabilities & Security Hardening

Adhering to `auto-entity`'s least-permissible philosophy, the Tauri v2 frontend itself runs under strict capability scopes:

1. **Strict CSP (`tauri.conf.json`):** `default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data: blob:; connect-src 'self' https: http://127.0.0.1:* http://localhost:* http://100.*:* http://10.*:* http://192.168.*:*;` (further narrowed dynamically at runtime to the paired homelab/Tailscale host).
2. **Scoped Capability Files:**
   - `capabilities/default.json` (Desktop): Grants only `core:default`, `sql:allow-load/execute/select` scoped to `sqlite:auto-entity.db`, `http:default` scoped to user-configured daemon URL, `notification:default`, and desktop-only daemon supervisor commands (`start_local_daemon`, `stop_local_daemon`).
   - `capabilities/mobile.json` (Android): Removes local daemon execution entirely; grants `sql` (app-private DB), `http`, `notification`, `biometric` (optional high-impact approval lock), `barcode-scanner` (Step 5 QR pairing), and `haptics`.
3. **Zero Plaintext Tokens in `localStorage`:** Auth tokens and pairing secrets are stored via OS Keyring / Android Keystore (via Tauri Stronghold or native keystore plugin). Internal Web Hosting prefers `HttpOnly; Secure; SameSite=Strict` session cookies terminated over Tailscale/WireGuard HTTPS.
4. **No Arbitrary Shell Execution from WebView:** The frontend can *never* spawn local arbitrary binaries; all agent shells execute strictly inside `lock-ai` sandboxes orchestrated by the `auto-entity` core daemon.


---

## Addendum: Obsidian Glass Aesthetic, Progressive Disclosure & Reactive Interactions

To keep day-to-day homelab and AI agent supervision effortless, sleek, and immediately reactive, the `auto-entity-dashboards` implementation follows three core rules:

1. **Obsidian Glass & Porcelain Crisp Surface System**:
   - **Palette**: Atmospheric obsidian dark canvas (`#090B10` with subtle top radial luminance, `#11151E` specular-edge cards, frosted glass overlays `rgba(20,25,36,0.88)` with `backdrop-filter: blur(24px)`, whisper-quiet `rgba(255,255,255,0.068)` hairlines) and Porcelain Crisp light mode (`#F5F6F9` canvas, `#FFFFFF` cards), anchored by Luminous Electric Blue (`#2E8BFF`), Emerald (`#26D496`), Amber (`#F7B733`), and Rose (`#FF6B6B`).
   - **Custom Translucent Titlebar (`AeWindowTitlebar.vue`)**: Frameless Tauri chrome (`decorations: false`) with frosted glass backdrop, integrated `Cmd/Ctrl + K` Spotlight search trigger, quiet live-beacon connection pill, theme toggle, and custom window controls.
   - **Zero-Emoji Iconography**: All badges, navigation tabs (desktop + mobile bottom nav), voice STT controls, and workflow pipelines use crisp monoline SVGs and animated live beacons.

2. **Fluid Reactivity & Keyboard-First Speed**:
   - **Global Command Palette (`AeCommandPalette.vue`)**: Press `Cmd/Ctrl + K` anywhere to jump to views, agents, approvals, or homelab nodes, or trigger Sync, Theme, and Subway Offline Mode. Global navigation chords (`G O`, `G A`, `G E`, `G P`, `G I`, `G T`) and `Cmd/Ctrl + .` (Outbox) work everywhere.
   - **Unified Glassmorphic Drawers (`AeDrawer.vue`) & Fluid Transitions**: Route switches, slide-over drawers, modals, accordions, toasts, and list mutations all animate via `cubic-bezier(0.16, 1, 0.3, 1)` spring/expo curves with `Esc` dismissal.
   - **Interactive Projects Kanban**: Full HTML5 drag-and-drop between lanes (`Todo`, `In Progress`, `Review`, `Done`) with animated drop-target feedback, inline `+ Add task` inside every lane, and pill-chip selectors in the Task Detail Drawer.

3. **Progressive Disclosure ("Day-to-Day First, Click for Details")**:
   - **Overview**: 4 hover-elevated glance cards + hairline-divided `Needs Attention` and `Active Work` panels; raw monotonic `seq #` activity logs live in an on-demand `Activity` drawer.
   - **Infra**: Animated SVG circular battery ring gauges for UPS nodes and sleek utilization bars for hosts; clicking any card slides open the `Device Inspector` drawer.
   - **Approvals, Agents & Tools**: Smooth CSS-grid accordion details, animated voice STT waveform bars, live auto-scrolling console stream, visual 2-phase review pipelines, and reactive Policy Simulator tinting.

3. **Two Main Focus Areas: `Work` vs. `Configuration` (Uncluttered FOV)**:
   - The custom top titlebar centers a 2-way focus switcher (`Work` | `Configuration`), keeping system administration completely out of the user's field of view while doing daily work.
   - **Work Mode (Default)**: Uses an ultra-slim `52px` icon rail (`Workspace`, `Tasks`, `Inbox`). The primary `Workspace` (`WorkView.vue`) mirrors **Clawtree**: a collapsible `224px` session list (`Ctrl+\` to hide completely for 100% pure FOV) paired with an edge-to-edge live agent prompt/output canvas, voice mic button, and an optional on-demand `Tasks` quick drawer.
   - **Configuration Mode**: Houses `Overview`, `Infra`, `Tools & Policy`, and `Setup` inside a clean UniFi OS console sidebar.
