# MetroDeck UI (`ui/`)

Unified **Tauri v2 + Vue 3 + TypeScript** UI for **MetroDeck** (formerly Auto-Entity):

- **Windows / macOS / Linux Desktop** via Tauri v2 (`src-tauri/`)
- **Android Mobile** via Tauri v2 Mobile (`#[cfg_attr(mobile, tauri::mobile_entry_point)]`, thumb-zone bottom nav & commuter-safe review cards)
- **Internal Homelab Web Hosting** via static Vite SPA bundle (`dist/`)

## Key Capabilities

- **1:1 `ae-protocol` Alignment:** Exact TypeScript mirrors of `Entity`, `Project`, `TaskItem`, `ApprovalItem`, `InfraSnapshot`, `UpsTelemetry`, `ToolDefinition`, `PermissionRule`, `HostSpec`, `ClawtreeSession`, and `SyncRequest`/`SyncResponse`.
- **NYC Subway Mode (Offline-First Durable Sync):** Client-generated UUIDv7 `command_id`s persisted in IndexedDB (with `localStorage` fallback) before calling `POST /api/v1/sync`, resumable SSE (`GET /api/v1/events/stream?after_seq=N`), ambiguous-retry idempotency protection, Outbox Queue Drawer, and a built-in **Subway Offline** simulation toggle.
- **Dual Themes:** **Telemetry Dark** (default) and **Commuter Daylight** (high-contrast light) mapped directly from `docs/design-tokens.json`.
- **7 Complete Views:** Mission Control Overview, 5-Step Setup & Provisioning Wizard, Infra & UPS Monitor, Agents + Clawtree Alternative View, Projects & Todos (List & Kanban), Human-in-the-Loop Approvals Inbox (Invoices + `lock-ai` Permissions), and Tools & Least-Privilege Policy Matrix.

## Quick Start

```bash
# Install frontend dependencies
npm install

# Run web dev server (strict port 1420)
npm run dev

# Build static production web bundle (dist/)
npm run build

# Launch Windows / Desktop Tauri v2 app
npm run tauri:dev

# Build native Tauri v2 installer / binary
npm run tauri:build
```

By default, the dashboard connects to the local `auto-entity` core daemon at `http://127.0.0.1:8420`. You can change the server URL anytime in the **Setup Wizard** (`/setup`).
