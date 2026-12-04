# MetroDeck Tools (`crates/aet-*` & `custom-tools/`)

External tool providers, telemetry collectors, and custom tool manifest utilities for [**MetroDeck**](https://github.com/AlwaysOverScope/metrodeck) *(formerly `auto-entity`)*.

All providers in this repository run on the **trusted host side** and register with `auto-entity` (`http://127.0.0.1:8420` by default) using strict **least-privilege defaults** (`default_effect: "deny"`, `requires_operator_opt_in: true`). Secrets such as invoicing webhooks or STT API keys stay exclusively in host environment variables and are **never** injected into `lock-ai` agent sandboxes.

---

## Architecture

```text
┌────────────────────────┐      SPI / HTTP       ┌──────────────────────────┐
│  lock-ai Sandbox Agent │ ────────────────────► │   auto-entity daemon     │
│  (untrusted, isolated) │                       │   127.0.0.1:8420         │
└────────────────────────┘                       │  - Policy Prover (deny)  │
                                                 │  - 2-Phase Phone Review  │
                                                 │  - Infra Telemetry Store │
                                                 └───────┬──────────┬───────┘
                     POST <endpoint>/invoke              │          ▲
       ┌───────────────────────────┬─────────────────────┘          │ POST /api/v1/infra/telemetry
       ▼                           ▼                                │
┌────────────────────┐   ┌────────────────────┐      ┌──────────────────────────┐
│ aet-invoice :7830  │   │   aet-stt :7840    │      │    aet-ups-collector     │
│ SQLite WAL ledger  │   │ mock | whisper_cli │      │ /proc + /sys/thermal +   │
│ host-only webhook  │   │ | openai_compat    │      │ NUT `upsc <ups_name>`    │
└────────────────────┘   └────────────────────┘      └──────────────────────────┘
```

### Workspace Crates

| Crate | Binary | Default Bind | Purpose |
| --- | --- | --- | --- |
| [`crates/aet-sdk`](crates/aet-sdk) | *(library)* | — | Wire-compatible types matching `ae-protocol` (`ToolManifest`, `InvokeRequest`, `InvokeResponse`, `DeclaredPermissions`, `ReviewWorkflow`, `InfraTelemetryIngest`), `register_tools`, and shared Axum `/health` handler. |
| [`crates/aet-invoice`](crates/aet-invoice) | `aet-invoice` | `127.0.0.1:7830` | SQLite WAL invoice ledger implementing `invoice.create_draft`, `invoice.send`, `invoice.list`, and `invoice.get` with `auto-entity` 2-phase human review. |
| [`crates/aet-stt`](crates/aet-stt) | `aet-stt` | `127.0.0.1:7840` | Speech-to-Text provider (`stt.transcribe`) supporting `mock`, `whisper_cli`, and `openai_compat` (`faster-whisper-server` / `speaches` / OpenAI). |
| [`crates/aet-ups-collector`](crates/aet-ups-collector) | `aet-ups-collector` | — | Linux homelab (`/proc/meminfo`, `/proc/loadavg`, `/proc/uptime`, `/sys/class/thermal`) and NUT `upsc` telemetry collector. |
| [`crates/aet-cli`](crates/aet-cli) | `aet` | — | Unified CLI to register built-in manifests, load custom manifest directories (`custom-tools/`), and check service health. |

---

## Least-Privilege Opt-In (`auto-entity` + `lock-ai`)

Registering a tool provider **never** automatically grants an agent permission to call it:

1. **Deny by default:** Every built-in and example manifest declares `"default_effect": "deny"` and `"requires_operator_opt_in": true`.
2. **Sandbox isolation:** High-impact commit tools (`invoice.send`, `stt.transcribe`, `homelab.wol_wake`) set `"expose_to_lockai": false` so sandboxed agents cannot invoke them directly.
3. **2-phase human review:** `invoice.create_draft` sets `"expose_to_lockai": true` and declares a `review_workflow` targeting `invoice.send`. Once an operator explicitly adds an `allow` rule for an agent to draft invoices:
   - Agent calls `invoice.create_draft` -> `aet-invoice` validates inputs, saves the draft in SQLite WAL, renders a human-readable preview & Markdown receipt, and returns `summary` + `follow_up_args`.
   - `auto-entity` automatically creates a durable `ApprovalItem` and pushes a review card to the operator's Android phone.
   - When the operator taps **Approve** on their phone, `auto-entity` executes `invoice.send` directly on the trusted host (passing `metadata.approved_by`), marking the invoice `sent` and optionally calling your external invoicing webhook using host-only secrets.

---

## Running Each Provider

### Build & Test

```bash
cargo test --workspace
```

### 1. Invoice Provider (`aet-invoice`)

```bash
# Optional host-only external webhook dispatch (never exposed to sandboxes):
export INVOICE_WEBHOOK_URL="https://billing.internal.example/hooks/invoices"
export INVOICE_API_KEY="host-secret-token"

# Start on 127.0.0.1:7830 and hot-register with auto-entity at 127.0.0.1:8420
cargo run -p aet-invoice -- --register
```

CLI flags:
- `--bind 127.0.0.1:7830` (`AET_INVOICE_BIND`)
- `--db ./data/invoices.db` (`AET_INVOICE_DB`)
- `--core http://127.0.0.1:8420` (`AUTO_ENTITY_URL`)
- `--register` (register manifests on startup) / `--register-only`

### 2. Speech-to-Text Provider (`aet-stt`)

```bash
# Dev/testing mock backend (default):
cargo run -p aet-stt -- --backend mock --register

# Local whisper.cpp CLI backend:
cargo run -p aet-stt -- \
  --backend whisper_cli \
  --whisper-bin whisper-cli \
  --whisper-model /models/ggml-base.en.bin \
  --register

# Local faster-whisper-server / speaches / OpenAI-compatible backend:
export STT_API_KEY="host-only-key-if-needed"
cargo run -p aet-stt -- \
  --backend openai_compat \
  --openai-url http://127.0.0.1:8000/v1/audio/transcriptions \
  --openai-model Systran/faster-whisper-small \
  --register
```

### 3. Homelab & UPS Telemetry Collector (`aet-ups-collector`)

```bash
# Preview collected host + NUT UPS telemetry without pushing:
cargo run -p aet-ups-collector -- --ups cyberpower@localhost --dry-run

# Push once (cron/systemd timer):
cargo run -p aet-ups-collector -- --core http://127.0.0.1:8420 --ups cyberpower@localhost --once

# Run continuously every 30 seconds:
cargo run -p aet-ups-collector -- \
  --core http://127.0.0.1:8420 \
  --node-id homelab-pve1 \
  --kind proxmox_node \
  --ups cyberpower@localhost \
  --label rack=closet \
  --interval-secs 30
```

### 4. Unified CLI (`aet`)

```bash
# Register all built-in manifests (aet-invoice + aet-stt):
cargo run -p aet-cli -- register --core http://127.0.0.1:8420

# Register custom user tool manifests from a directory:
cargo run -p aet-cli -- register-dir custom-tools/ --core http://127.0.0.1:8420

# Validate custom manifests without contacting auto-entity:
cargo run -p aet-cli -- register-dir custom-tools/ --dry-run

# Check health of auto-entity core and local tool services:
cargo run -p aet-cli -- status
```

---

## Defining Custom User Tools

Drop `.json` or `.toml` manifest files into `custom-tools/` (see [`custom-tools/example-custom-tool.json`](custom-tools/example-custom-tool.json)) and register them with `aet register-dir custom-tools/`.

A custom manifest supports:
- **`transport: "http"`** — `auto-entity` sends `POST <endpoint>/invoke` with `{ tool, requester_entity_id, project_id, args, metadata }` and expects `{ ok: true, result: { ... } }`.
- **`transport: "exec"`** — `auto-entity` spawns `endpoint` with `args`, writes `{ tool, args, metadata }` JSON to `stdin`, and reads `{ ok, result }` JSON from `stdout`.
- **`review_workflow`** — optional 2-phase human review card on your phone before executing `follow_up_tool`.
- **`declared_permissions`** — explicitly lists any `lockai_capabilities`, `required_domains`, and `required_secrets` so operators can review and opt in safely.
