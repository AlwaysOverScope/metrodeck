# MetroDeck Host-Side Tool Providers (`crates/mdt-*` & `custom-tools/`)

> **Building a custom script, webhook, or MCP extension?** Start with [**`docs/EXTENSIONS.md`**](./EXTENSIONS.md) for the modern **Extensions v2** manifest, Vault secrets, versioning, and UI builder guide. Use this document when writing standalone Rust tool daemons with `mdt-sdk` or registering raw tool manifests via `mdt`.

External tool providers, telemetry collectors, and custom tool manifest utilities for [**MetroDeck**](https://github.com/AlwaysOverScope/metrodeck).

All providers in this repository run on the **trusted host side** and register with `metrodeck-daemon` (`http://127.0.0.1:8420` by default) using strict **least-privilege defaults** (`default_effect: "deny"`, `requires_operator_opt_in: true`). Secrets such as invoicing webhooks or STT API keys stay exclusively in host environment variables or the local Vault and are **never** injected into `lock-ai` agent sandboxes.

---

## Architecture

```text
┌────────────────────────┐      SPI / HTTP       ┌──────────────────────────┐
│  lock-ai Sandbox Agent │ ────────────────────► │   metrodeck-daemon       │
│  (untrusted, isolated) │                       │   127.0.0.1:8420         │
└────────────────────────┘                       │  - Policy Prover (deny)  │
                                                 │  - 2-Phase Phone Review  │
                                                 │  - Infra Telemetry Store │
                                                 └───────┬──────────┬───────┘
                     POST <endpoint>/invoke              │          ▲
       ┌───────────────────────────┬─────────────────────┘          │ POST /api/v1/infra/telemetry
       ▼                           ▼                                │
┌────────────────────┐   ┌────────────────────┐      ┌──────────────────────────┐
│ mdt-invoice :7830  │   │   mdt-stt :7840    │      │    mdt-ups-collector     │
│ SQLite WAL ledger  │   │ whisper_cli |      │      │ /proc + /sys/thermal +   │
│ host-only webhook  │   │ openai_compat      │      │ NUT `upsc <ups_name>`    │
└────────────────────┘   └────────────────────┘      └──────────────────────────┘
```

### Workspace Crates

| Crate | Binary | Default Bind | Purpose |
| --- | --- | --- | --- |
| [`crates/mdt-sdk`](../crates/mdt-sdk) | *(library)* | — | Wire-compatible types matching `metrodeck-protocol` (`ToolManifest`, `InvokeRequest`, `InvokeResponse`, `DeclaredPermissions`, `ReviewWorkflow`, `InfraTelemetryIngest`), `register_tools`, and shared Axum `/health` + bearer-token auth helpers. |
| [`crates/mdt-invoice`](../crates/mdt-invoice) | `mdt-invoice` | `127.0.0.1:7830` | SQLite WAL invoice ledger implementing `invoice.create_draft`, `invoice.send`, `invoice.list`, and `invoice.get` with `metrodeck` 2-phase human review. |
| [`crates/mdt-stt`](../crates/mdt-stt) | `mdt-stt` | `127.0.0.1:7840` | Standalone Speech-to-Text HTTP provider (`stt.transcribe`) supporting `whisper_cli` and `openai_compat` (`faster-whisper-server` / `speaches` / OpenAI). |
| [`crates/mdt-ups-collector`](../crates/mdt-ups-collector) | `mdt-ups-collector` | — | Linux homelab (`/proc/meminfo`, `/proc/loadavg`, `/proc/uptime`, `/sys/class/thermal`) and NUT `upsc` telemetry collector. |
| [`crates/mdt-cli`](../crates/mdt-cli) | `mdt` | — | Unified CLI to register built-in manifests, load custom manifest directories (`custom-tools/`), and check service health. |

---

## Least-Privilege Opt-In (`metrodeck` + `lock-ai`)

Registering a tool provider **never** automatically grants an agent permission to call it:

1. **Deny by default:** Every built-in and example manifest declares `"default_effect": "deny"` and `"requires_operator_opt_in": true`.
2. **Sandbox isolation:** High-impact commit tools (`invoice.send`, `stt.transcribe`, `homelab.wol_wake`) set `"expose_to_lockai": false` so sandboxed agents cannot invoke them directly.
3. **2-phase human review:** `invoice.create_draft` sets `"expose_to_lockai": true` and declares a `review_workflow` targeting `invoice.send`. Once an operator explicitly adds an `allow` rule for an agent to draft invoices:
   - Agent calls `invoice.create_draft` -> `mdt-invoice` validates inputs, saves the draft in SQLite WAL, renders a human-readable preview & Markdown receipt, and returns `summary` + `follow_up_args`.
   - `metrodeck` automatically creates a durable `ApprovalItem` and pushes a review card to the operator's Android phone.
   - When the operator taps **Approve** on their phone, `metrodeck` executes `invoice.send` directly on the trusted host (passing `metadata.approved_by`), marking the invoice `sent` and optionally calling your external invoicing webhook using host-only secrets.

---

## Running Each Provider

### Build & Test

```bash
cargo test --workspace
```

### 1. Invoice Provider (`mdt-invoice`)

```bash
# Optional host-only external webhook dispatch (never exposed to sandboxes):
export INVOICE_WEBHOOK_URL="https://billing.internal.example/hooks/invoices"
export INVOICE_API_KEY="host-secret-token"

# Start on 127.0.0.1:7830 and hot-register with metrodeck at 127.0.0.1:8420
cargo run -p mdt-invoice -- --register
```

CLI flags:
- `--bind 127.0.0.1:7830` (`AET_INVOICE_BIND`)
- `--db ./data/invoices.db` (`AET_INVOICE_DB`)
- `--core http://127.0.0.1:8420` (`METRODECK_URL`)
- `--register` (register manifests on startup) / `--register-only`

### 2. Speech-to-Text Provider (`mdt-stt`)

```bash
# Local whisper.cpp CLI backend (100% offline):
cargo run -p mdt-stt -- \
  --backend whisper_cli \
  --whisper-bin whisper-cli \
  --whisper-model /models/ggml-base.en.bin \
  --register

# Local faster-whisper-server / speaches / OpenAI-compatible backend:
export STT_API_KEY="host-only-key-if-needed"
cargo run -p mdt-stt -- \
  --backend openai_compat \
  --openai-url http://127.0.0.1:8000/v1/audio/transcriptions \
  --openai-model Systran/faster-whisper-small \
  --register
```

### 3. Homelab & UPS Telemetry Collector (`mdt-ups-collector`)

```bash
# Preview collected host + NUT UPS telemetry without pushing:
cargo run -p mdt-ups-collector -- --ups cyberpower@localhost --dry-run

# Push once (cron/systemd timer):
cargo run -p mdt-ups-collector -- --core http://127.0.0.1:8420 --ups cyberpower@localhost --once

# Run continuously every 30 seconds:
cargo run -p mdt-ups-collector -- \
  --core http://127.0.0.1:8420 \
  --node-id homelab-pve1 \
  --kind proxmox_node \
  --ups cyberpower@localhost \
  --label rack=closet \
  --interval-secs 30
```

### 4. Unified CLI (`mdt`)

```bash
# Register all built-in manifests (mdt-invoice + mdt-stt):
cargo run -p mdt-cli -- register --core http://127.0.0.1:8420

# Register custom user tool manifests from a directory:
cargo run -p mdt-cli -- register-dir custom-tools/ --core http://127.0.0.1:8420

# Validate custom manifests without contacting metrodeck:
cargo run -p mdt-cli -- register-dir custom-tools/ --dry-run

# Check health of metrodeck core and local tool services:
cargo run -p mdt-cli -- status
```

---

## Defining Custom User Tools

Drop `.json` or `.toml` manifest files into `custom-tools/` (see [`custom-tools/example-custom-tool.json`](custom-tools/example-custom-tool.json)) and register them with `mdt register-dir custom-tools/`.

A custom manifest supports:
- **`transport: "http"`** — `metrodeck` sends `POST <endpoint>/invoke` with `{ tool, requester_entity_id, project_id, args, metadata }` and expects `{ ok: true, result: { ... } }`.
- **`transport: "exec"`** — `metrodeck` spawns `endpoint` with `args`, writes `{ tool, args, metadata }` JSON to `stdin`, and reads `{ ok, result }` JSON from `stdout`.
- **`review_workflow`** — optional 2-phase human review card on your phone before executing `follow_up_tool`.
- **`declared_permissions`** — explicitly lists any `lockai_capabilities`, `required_domains`, and `required_secrets` so operators can review and opt in safely.
