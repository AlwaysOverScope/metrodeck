# MetroDeck

**MetroDeck** *(by [AlwaysOverScope](https://github.com/AlwaysOverScope))* is your subway-proof flight deck for AI agents, homelabs, and sandboxed tools—combining the **Rust core control plane & CLI** (`crates/metrodeck-*`), **extensible host-side tool SDK & built-in providers** (`crates/mdt-*` + `custom-tools/`), the **cross-platform Desktop / Android / Web UI** (`ui/`), and the **landing & docs site** (`site/`).

Every major component lives in one monorepo with shared contracts and a single CI/CD pipeline, while remaining **individually buildable and deployable** (with `ui/src-tauri` excluded from the root Cargo workspace so headless Linux servers never need WebKit/GTK dependencies).

---

## Repository Structure & Deployable Units

| Component | Path | Independent Build / Deploy |
|---|---|---|
| **Core Control Plane & CLI** | [`crates/metrodeck-*`](crates) | `cargo build --release -p metrodeck-server -p metrodeck-cli` → `metrodeck-daemon`, `metrodeck` |
| **Tools SDK, Providers & CLI** | [`crates/mdt-*`](crates) + [`custom-tools/`](custom-tools) | `cargo build --release -p mdt-cli -p mdt-invoice -p mdt-stt -p mdt-ups-collector` → `mdt`, `mdt-invoice`, `mdt-stt`, `mdt-ups-collector` |
| **MetroDeck UI** *(Desktop, Web & Android)* | [`ui/`](ui) | Web: `npm --prefix ui run build` · Desktop: `npm --prefix ui run tauri:build` · Android: `./ui/scripts/android-build.sh` |
| **Landing & Docs Site** | [`site/`](site) | `npm --prefix site run build` → `site/dist/` |

### Companion Repositories under `AlwaysOverScope`

- [**`AlwaysOverScope/lock-ai`**](https://github.com/AlwaysOverScope/lock-ai) — Zero-trust sandbox & microVM runtime (Bubblewrap, Firecracker, QEMU) hosting isolated agent shells (`agy`, `claude`, `codex`) with zero direct internet and host-mediated capability brokering.
- [**`AlwaysOverScope/metrodeck-infra`**](https://github.com/AlwaysOverScope/metrodeck-infra) — Multi-node homelab fleet orchestrator (`metrodeck-infra`).
- [**`AlwaysOverScope/metrodeck-auth`**](https://github.com/AlwaysOverScope/metrodeck-auth) — Private cloud OAuth relay / device-code proxy service.

---

## Workspace Crates

### Core (`crates/metrodeck-*`)
- [`crates/metrodeck-protocol`](crates/metrodeck-protocol) — Shared domain & wire contracts (entities, projects/todos, approvals, durable sync, infra/UPS telemetry, tools, `lock-ai` SPI, Clawtree).
- [`crates/metrodeck-store`](crates/metrodeck-store) — Durable SQLite (WAL) engine, monotonic `seq` event log, and idempotency ledger.
- [`crates/metrodeck-policy`](crates/metrodeck-policy) — Fail-closed least-privilege Policy Prover (explicit deny precedence, scoped TTL grants).
- [`crates/metrodeck-host`](crates/metrodeck-host) — Generic `HostProvider` abstraction (`Local`, `Docker`, `Proxmox`, `SSH`) + `LockAiClient`.
- [`crates/metrodeck-tools-bridge`](crates/metrodeck-tools-bridge) — External & custom tool registry, multi-transport dispatcher (`http`, `exec`), and 2-phase human review workflows.
- [`crates/metrodeck-clawtree`](crates/metrodeck-clawtree) — Clawtree alternative view and session messaging bridge.
- [`crates/metrodeck-server`](crates/metrodeck-server) — `metrodeck-daemon` Axum HTTP + resumable SSE control plane.
- [`crates/metrodeck-cli`](crates/metrodeck-cli) — `metrodeck` operator CLI with local SQLite offline outbox.

### Extensible Tools (`crates/mdt-*` & `custom-tools/`)
- [`crates/mdt-sdk`](crates/mdt-sdk) — Standalone wire-compatible Rust SDK for building third-party or in-house external tool providers without depending on `metrodeck-server`.
- [`crates/mdt-invoice`](crates/mdt-invoice) — SQLite WAL invoice ledger with 2-phase phone approval (`invoice.create_draft` → `invoice.send`).
- [`crates/mdt-stt`](crates/mdt-stt) — Speech-to-Text provider (`mock`, `whisper_cli`, `openai_compat`).
- [`crates/mdt-ups-collector`](crates/mdt-ups-collector) — Linux homelab & NUT UPS telemetry collector.
- [`crates/mdt-cli`](crates/mdt-cli) — `mdt` CLI for registering built-in or external custom tool manifests and checking provider health.

---

## Bringing In External / Third-Party Tools

Folding the built-in providers into this monorepo does **not** couple tools to core. Anyone can build and plug in external tools in **any language** without touching MetroDeck core:

1. **Declarative drop-in manifest (`http` or `exec` transport):**
   Drop a `.json` or `.toml` manifest (see [`custom-tools/example-custom-tool.json`](custom-tools/example-custom-tool.json)) in any directory and register it with:
   ```bash
   mdt register-dir /path/to/my-tools --core http://127.0.0.1:8420
   ```
   - `transport: "http"` — `metrodeck-daemon` sends `POST <endpoint>/invoke` and expects `{ "ok": true, "result": ... }`.
   - `transport: "exec"` — `metrodeck-daemon` spawns a host command, pipes JSON on `stdin`, and reads `{ "ok": true, "result": ... }` from `stdout`.
2. **Rust external provider via `mdt-sdk`:**
   Depend directly on [`crates/mdt-sdk`](crates/mdt-sdk) to get `ToolManifest`, `InvokeRequest`, `InvokeResponse`, `/health`, and `register_tools(...)`.
3. **Least-privilege by default:**
   External tools register with `default_effect: "deny"` and `requires_operator_opt_in: true`, and can declare `review_workflow` for 2-phase human phone approval before executing sensitive actions.

See [`docs/TOOLS.md`](docs/TOOLS.md) and [`docs/TOOLS_AND_PERMISSIONS.md`](docs/TOOLS_AND_PERMISSIONS.md) for the full protocol and examples.

---

## Quickstart

```bash
# Run all core + tool unit and end-to-end tests
cargo test --workspace

# Start the core daemon (binds 127.0.0.1:8420)
cargo run --bin metrodeck-daemon -- --config configs/auto-entity.example.toml

# Run MetroDeck UI in dev mode (http://127.0.0.1:1420)
npm --prefix ui install
npm --prefix ui run dev

# Or run a built-in tool provider independently and hot-register with core
cargo run -p mdt-invoice -- --register
cargo run -p mdt-cli -- register-dir custom-tools/ --dry-run

# Queue commands offline (NYC subway mode) and flush idempotently
cargo run --bin metrodeck -- --offline project-create "Contract A" --category contract
cargo run --bin metrodeck -- sync
```

---

## CI/CD & Releases

The GitHub Actions pipeline in [`.github/workflows/ci-release.yml`](.github/workflows/ci-release.yml) runs automatically on every pull request, push to `main`, `v*` tag, or manual dispatch:

- **PRs & `main` pushes:** Detects which components changed (`core`, `tools`, `ui`, `site`) and runs their respective test/typecheck/build suites.
- **Automated deploys on `main` & `v*` tags:** Builds and publishes only the changed deployable artifacts (or all components on a `v*` tag / manual dispatch) to GitHub Releases with SHA-256 checksums and a unified `releases.json` manifest compatible with `metrodeck-daemon`'s self-updater.

Bump the monorepo version cleanly across Cargo, UI, Tauri, and Site with:

```bash
./scripts/bump-version.sh patch --tag
```

---

## Documentation

- [`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md) — Complete system blueprint & diagrams
- [`docs/DURABLE_SYNC.md`](docs/DURABLE_SYNC.md) — NYC-subway-proof offline outbox, idempotency & resumable SSE spec
- [`docs/TOOLS.md`](docs/TOOLS.md) — Running built-in tool providers & authoring external tools
- [`docs/TOOLS_AND_PERMISSIONS.md`](docs/TOOLS_AND_PERMISSIONS.md) — Least-permissible model, tool contract, and 2-phase review workflows
- [`docs/HOSTING_PROVIDERS.md`](docs/HOSTING_PROVIDERS.md) — Spinning up `lock-ai` on Local homelabs, Docker, Proxmox VE, and SSH
- [`docs/UI_DESIGN_BOOK.md`](docs/UI_DESIGN_BOOK.md) — Full Tauri v2 + Vue 3 UI Design Book
- [`docs/design-tokens.json`](docs/design-tokens.json) — Machine-readable UI design tokens
