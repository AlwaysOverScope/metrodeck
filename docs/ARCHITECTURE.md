# `auto-entity` Core Architecture Blueprint

`auto-entity` is a Rust control plane that unifies **homelab infrastructure monitoring**, **project/todo management**, **least-privilege AI agent orchestration**, **custom host-side tooling**, and **offline-first mobile command & review**.

Rather than locking you into "smart home lights and people," every managed resource—a Proxmox node, an APC UPS, a `lock-ai` microVM, an `agy` or `claude` coding agent shell, a consulting project ("Contract A"), a game side-project, a task, or a custom invoicing tool—is modeled as a first-class **Entity** with explicit, fail-closed permissions.

## 1. Ecosystem Topology

```mermaid
flowchart TB
    subgraph Clients["Clients (auto-entity-dashboards: Tauri v2 + Vue 3)"]
        Android["Android App<br/>(Offline Outbox + Push Review)"]
        Desktop["Desktop Tauri App<br/>(Mission Control + Setup Wizard)"]
        Web["Internal Web UI<br/>(Homelab LAN / Tailscale)"]
        ClawView["Clawtree Alternative View<br/>(list_sessions / send_message)"]
        CLI["ae CLI<br/>(Local SQLite Outbox)"]
    end

    subgraph Core["auto-entity Core (Rust / ae-daemon :8420)"]
        Sync["Durable Sync & Resumable SSE<br/>(POST /api/v1/sync + Last-Event-ID)"]
        Store["SQLite WAL Store<br/>(Monotonic Event Log + Idempotency Ledger)"]
        Prover["Least-Privilege Policy Prover<br/>(Default Deny + Scoped TTL Grants)"]
        HostMgr["HostProvider Layer<br/>(Local | Docker | Proxmox VE | SSH)"]
        ToolsBridge["Tools & 2-Phase Review Bridge<br/>(Draft -> Phone Approval -> Execute)"]
        SPI["lock-ai Plugin SPI<br/>(/spi/lockai/invoke & /request)"]
        Infra["Infra & UPS Telemetry Engine<br/>(Compute + NUT/UPS Alerting)"]
    end

    subgraph ToolsRepo["auto-entity-tools (Trusted Host Side)"]
        STT["STT Wrapper<br/>(Whisper / Local Speech-to-Text)"]
        Invoice["Custom Invoice Tool<br/>(create_draft + host-side send)"]
        Custom["User-Defined Tools<br/>(HTTP / Unix / Exec)"]
    end

    subgraph LockAI["lock-ai Hosts (1 Shared VM or N Isolated VMs)"]
        Daemon["lockai Host Daemon (:7700)"]
        Pod["Isolated Sandbox (bwrap / Firecracker / QEMU)<br/>Zero Direct Internet"]
        Shells["Agent Shells: agy, claude, codex"]
    end

    Android <-- "Subway-proof Sync & SSE" --> Sync
    Desktop <-- "Sync & REST" --> Sync
    Web <-- "Sync & SSE" --> Sync
    CLI <-- "Idempotent Sync" --> Sync
    ClawView <--> Core

    Sync <--> Store
    ToolsBridge <--> Prover
    ToolsBridge --> STT
    ToolsBridge --> Invoice
    ToolsBridge --> Custom

    HostMgr -- "Spin up / down / health" --> Daemon
    Daemon -- "POST /invoke & /request" --> SPI
    SPI --> ToolsBridge
    Daemon --- Pod
    Pod --- Shells
```

## 2. Core Design Pillars

1. **Least-Permissible by Default (`ae-policy`)**:
   - Every capability evaluates to `Deny` unless an explicit, non-expired `PermissionRule` matches (`subject` + `capability` glob), and explicit `Deny` always overrides `Allow`.
   - External tools from `auto-entity-tools` declare their required `lock-ai` capabilities, domains, and secrets (`DeclaredToolPermissions`), but cannot self-grant them—registering an opt-in tool surfaces an operator approval card first.
2. **Flexible Hosting Layer (`ae-host`)**:
   - Decouples orchestration from where `lock-ai` runs. Swap freely between a single bare-metal Linux homelab (`LocalProvider`, zero Docker required), container-managed `DockerProvider`, `ProxmoxProvider` (KVM VM template cloning + lifecycle via PVE REST API), or `SshProvider` over WireGuard/Tailscale.
   - Supports **one shared VM hosting multiple agent shells** (shared `sandbox_id` pod) OR **dedicated VMs/sandboxes per project** for strict blast-radius separation.
3. **2-Phase Human Review Workflows (`ae-tools-bridge`)**:
   - High-impact actions (like invoicing a client) split cleanly into an agent-callable draft phase (`invoice.create_draft`) and a trusted host-only finalization phase (`invoice.send`, `expose_to_lockai: false`).
   - When the agent produces a draft, `auto-entity` persists an `ApprovalItem`, appends an event, and dispatches a push notification to your Android phone. Reviewing and tapping **Approve & Send** executes `invoice.send` on the trusted host with host credentials that never touch the sandbox.
4. **Durable Subway-Proof Sync (`ae-store` + `/api/v1/sync`)**:
   - Monotonic SQLite WAL event log (`seq: i64`) + transactional idempotency ledger (`command_id`) guarantee zero dropped updates and zero duplicate side effects even when signal dies mid-request in a subway tunnel.
5. **Dual Monitoring (Infra + Entities)**:
   - `/api/v1/dashboard/overview` and `/api/v1/infra` track homelab compute nodes, Proxmox VMs, and UPS telemetry (on-battery, low-battery, high-load alerts) alongside active projects, tasks, agent shells, and pending phone reviews.
6. **Clawtree as an Alternative View (`ae-clawtree`)**:
   - All managed agent shells (`agy`, `claude`, `codex`) are projected into Clawtree's session format (`idle`, `working`, `needs_input`, `waiting_on_subagents`) and can be messaged interchangeably via `/api/v1/clawtree/sessions` and `/api/v1/clawtree/send`.
