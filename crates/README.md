# MetroDeck Rust Workspace Crate Map

The MetroDeck Rust workspace is split into **Core Control Plane crates (`metrodeck-*`)** and **Host-Side Tooling crates (`mdt-*`)**, keeping wire contracts, storage, policy evaluation, vault cryptography, and tool SDKs cleanly decoupled.

```mermaid
flowchart TB
    Proto["metrodeck-protocol\n(shared domain types & wire schemas)"]
    Vault["metrodeck-vault\n(E2EE vault, PQ crypto & sync bundles)"]
    Store["metrodeck-store\n(SQLite WAL, monotonic event log & outbox)"]
    Policy["metrodeck-policy\n(default-deny capability prover)"]
    Host["metrodeck-host\n(Local, Docker, Proxmox, SSH providers)"]
    Bridge["metrodeck-tools-bridge\n(tool invoke, lock-ai SPI & 2-phase review)"]
    Claw["metrodeck-clawtree\n(Clawtree session projection)"]
    Server["metrodeck-server\n(metrodeck-daemon HTTP/WS/SSE/MCP)"]
    Cli["metrodeck-cli\n(offline-first CLI client)"]

    Sdk["mdt-sdk\n(Rust tool provider SDK)"]
    Inv["mdt-invoice"]
    Stt["mdt-stt"]
    Ups["mdt-ups-collector"]
    MdtCli["mdt-cli (mdt)"]

    Store --> Proto
    Policy --> Proto
    Host --> Proto
    Bridge --> Proto
    Bridge --> Policy
    Bridge --> Store
    Claw --> Proto
    Server --> Proto
    Server --> Vault
    Server --> Store
    Server --> Policy
    Server --> Host
    Server --> Bridge
    Server --> Claw
    Cli --> Proto

    Inv --> Sdk
    Stt --> Sdk
    Ups --> Sdk
    MdtCli --> Sdk
    MdtCli --> Inv
    MdtCli --> Stt
```

---

## Core Control Plane (`metrodeck-*`)

| Crate | Role | Key Entry Points |
| :--- | :--- | :--- |
| [`metrodeck-protocol`](./metrodeck-protocol) | Canonical domain types, API payloads, Extension v2 manifests, policy schemas, and compatibility structs. Zero runtime/DB dependencies. | `src/lib.rs`, `src/extensions.rs`, `src/account_sync.rs` |
| [`metrodeck-vault`](./metrodeck-vault) | Pluggable E2EE vault storage, hybrid post-quantum cryptography (`fips203`/`fips204`), Argon2id key derivation, and 3-tier sync archives. | `src/lib.rs`, `src/pqc.rs`, `src/plugin.rs` |
| [`metrodeck-store`](./metrodeck-store) | Durable SQLite (WAL) persistence engine with monotonic event log (`seq`), SSE fanout, and idempotency ledger (`command_id`). | `src/lib.rs` |
| [`metrodeck-policy`](./metrodeck-policy) | Fail-closed (`Deny`-by-default) capability prover with glob matching, explicit deny precedence, and TTL grants. | `src/lib.rs` |
| [`metrodeck-host`](./metrodeck-host) | Hosting provider abstraction (`LocalProvider`, `DockerProvider`, `ProxmoxProvider`, `SshProvider`) for compute nodes & `lock-ai` sandboxes. | `src/lib.rs`, `src/proxmox.rs` |
| [`metrodeck-tools-bridge`](./metrodeck-tools-bridge) | Bridges registered tools, host-only continuations, 2-phase human review workflows, and `lock-ai` SPI calls. | `src/lib.rs` |
| [`metrodeck-clawtree`](./metrodeck-clawtree) | Projects live MetroDeck agent shells into Clawtree-compatible session formats. | `src/lib.rs` |
| [`metrodeck-server`](./metrodeck-server) | Main `metrodeck-daemon` binary & Axum router (HTTP, WebSocket PTYs, SSE, MCP server, Extensions v2, OAuth, homelab fleet). | `src/lib.rs`, `src/routes/`, `src/extensions/` |
| [`metrodeck-cli`](./metrodeck-cli) | Offline-first CLI client with local SQLite outbox for queuing prompts & approvals without signal. | `src/main.rs`, `src/outbox.rs` |

---

## Host-Side Tooling (`mdt-*`)

| Crate | Binary | Role |
| :--- | :---: | :--- |
| [`mdt-sdk`](./mdt-sdk) | *(lib)* | Lightweight Rust SDK for building standalone host-side tool daemons & telemetry collectors. |
| [`mdt-invoice`](./mdt-invoice) | `mdt-invoice` | Reference 2-phase human-approved invoicing tool service with SQLite WAL ledger. |
| [`mdt-stt`](./mdt-stt) | `mdt-stt` | Standalone Speech-to-Text HTTP provider (`whisper_cli`, `openai_compat`). |
| [`mdt-ups-collector`](./mdt-ups-collector) | `mdt-ups-collector` | Linux host & NUT UPS telemetry push daemon. |
| [`mdt-cli`](./mdt-cli) | `mdt` | CLI for registering built-in or `custom-tools/` manifests and checking service health. |

---

## Inside `metrodeck-server`

`crates/metrodeck-server/src/lib.rs` groups server modules into five clear domains:

1. **Control Plane Core:** `state`, `routes/` (`api`, `sync`, `lockai_spi`), `auth`, `compat`, `updater`
2. **Agent Orchestration & Terminals:** `engine`, `tmux`, `orchestrator`, `recovery`, `transcript`, `usage`, `vm_terminal`, `mcp`, `vscode`
3. **Extensions, Projects & Review:** `extensions/` (`mod`, `catalog`, `runtime`, `agent_rules`, `browser`, `api`), `project_fs`, `notes`, `git`, `code_review`
4. **Integrations, Secrets & Sync:** `integrations`, `secrets`, `account_sync`, `storage_sync`
5. **Homelab Fleet & Interop:** `infra_registry`, `infra_leases`, `peer_federation`, `interop`

For extending MetroDeck with your own extensions or tools, see [`docs/EXTENSIONS.md`](../docs/EXTENSIONS.md) and [`docs/TOOLS.md`](../docs/TOOLS.md).
