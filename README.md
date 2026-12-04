# MetroDeck

**MetroDeck** *(by [AlwaysOverScope](https://github.com/AlwaysOverScope), formerly Auto-Entity)* is your subway-proof flight deck for AI agents, homelabs, and sandboxed tools—combining the **Rust core control plane & CLI** (`crates/ae-*`), **extensible host-side tool SDK & built-in providers** (`crates/aet-*` + `custom-tools/`), the **cross-platform Desktop / Android / Web UI** (`ui/`), and the **landing & docs site** (`site/`).

Every major component lives in one monorepo with shared contracts and a single CI/CD pipeline, while remaining **individually buildable and deployable** (with `ui/src-tauri` excluded from the root Cargo workspace so headless Linux servers never need WebKit/GTK dependencies).

> **Note on internal identifiers:** Internal crate/binary names (`ae-daemon`, `ae`, `aet`, `ae-*`, `aet-*`) remain stable during the transition to MetroDeck so existing local daemons, scripts, and Android/Desktop installations keep working seamlessly.

---

## Repository Structure & Deployable Units

| Component | Path | Independent Build / Deploy |
|---|---|---|
| **Core Control Plane & CLI** | [`crates/ae-*`](crates) | `cargo build --release -p ae-server -p ae-cli` → `ae-daemon`, `ae` |
| **Tools SDK, Providers & CLI** | [`crates/aet-*`](crates) + [`custom-tools/`](custom-tools) | `cargo build --release -p aet-cli -p aet-invoice -p aet-stt -p aet-ups-collector` → `aet`, `aet-invoice`, `aet-stt`, `aet-ups-collector` |
| **MetroDeck UI** *(Desktop, Web & Android)* | [`ui/`](ui) | Web: `npm --prefix ui run build` · Desktop: `npm --prefix ui run tauri:build` · Android: `./ui/scripts/android-build.sh` |
| **Landing & Docs Site** | [`site/`](site) | `npm --prefix site run build` → `site/dist/` |

### Companion Repositories under `AlwaysOverScope`

- [**`AlwaysOverScope/lock-ai`**](https://github.com/AlwaysOverScope/lock-ai) — Zero-trust sandbox & microVM runtime (Bubblewrap, Firecracker, QEMU) hosting isolated agent shells (`agy`, `claude`, `codex`) with zero direct internet and host-mediated capability brokering.
- [**`AlwaysOverScope/metrodeck-infra`**](https://github.com/AlwaysOverScope/metrodeck-infra) — Multi-node homelab fleet orchestrator (`ae-infra`).
- [**`AlwaysOverScope/metrodeck-auth`**](https://github.com/AlwaysOverScope/metrodeck-auth) — Private cloud OAuth relay / device-code proxy service.

---

## Workspace Crates

### Core (`crates/ae-*`)
- [`crates/ae-protocol`](crates/ae-protocol) — Shared domain & wire contracts (entities, projects/todos, approvals, durable sync, infra/UPS telemetry, tools, `lock-ai` SPI, Clawtree).
- [`crates/ae-store`](crates/ae-store) — Durable SQLite (WAL) engine, monotonic `seq` event log, and idempotency ledger.
- [`crates/ae-policy`](crates/ae-policy) — Fail-closed least-privilege Policy Prover (explicit deny precedence, scoped TTL grants).
- [`crates/ae-host`](crates/ae-host) — Generic `HostProvider` abstraction (`Local`, `Docker`, `Proxmox`, `SSH`) + `LockAiClient`.
- [`crates/ae-tools-bridge`](crates/ae-tools-bridge) — External & custom tool registry, multi-transport dispatcher (`http`, `exec`), and 2-phase human review workflows.
- [`crates/ae-clawtree`](crates/ae-clawtree) — Clawtree alternative view and session messaging bridge.
- [`crates/ae-server`](crates/ae-server) — `ae-daemon` Axum HTTP + resumable SSE control plane.
- [`crates/ae-cli`](crates/ae-cli) — `ae` operator CLI with local SQLite offline outbox.

### Extensible Tools (`crates/aet-*` & `custom-tools/`)
- [`crates/aet-sdk`](crates/aet-sdk) — Standalone wire-compatible Rust SDK for building third-party or in-house external tool providers without depending on `ae-server`.
- [`crates/aet-invoice`](crates/aet-invoice) — SQLite WAL invoice ledger with 2-phase phone approval (`invoice.create_draft` → `invoice.send`).
- [`crates/aet-stt`](crates/aet-stt) — Speech-to-Text provider (`mock`, `whisper_cli`, `openai_compat`).
- [`crates/aet-ups-collector`](crates/aet-ups-collector) — Linux homelab & NUT UPS telemetry collector.
- [`crates/aet-cli`](crates/aet-cli) — `aet` CLI for registering built-in or external custom tool manifests and checking provider health.

---

## Bringing In External / Third-Party Tools

Folding the built-in providers into this monorepo does **not** couple tools to core. Anyone can build and plug in external tools in **any language** without touching MetroDeck core:

1. **Declarative drop-in manifest (`http` or `exec` transport):**
   Drop a `.json` or `.toml` manifest (see [`custom-tools/example-custom-tool.json`](custom-tools/example-custom-tool.json)) in any directory and register it with:
   ```bash
   aet register-dir /path/to/my-tools --core http://127.0.0.1:8420
   ```
   - `transport: "http"` — `ae-daemon` sends `POST <endpoint>/invoke` and expects `{ "ok": true, "result": ... }`.
   - `transport: "exec"` — `ae-daemon` spawns a host command, pipes JSON on `stdin`, and reads `{ "ok": true, "result": ... }` from `stdout`.
2. **Rust external provider via `aet-sdk`:**
   Depend directly on [`crates/aet-sdk`](crates/aet-sdk) to get `ToolManifest`, `InvokeRequest`, `InvokeResponse`, `/health`, and `register_tools(...)`.
3. **Least-privilege by default:**
   External tools register with `default_effect: "deny"` and `requires_operator_opt_in: true`, and can declare `review_workflow` for 2-phase human phone approval before executing sensitive actions.

See [`docs/TOOLS.md`](docs/TOOLS.md) and [`docs/TOOLS_AND_PERMISSIONS.md`](docs/TOOLS_AND_PERMISSIONS.md) for the full protocol and examples.

---

## Quickstart

```bash
# Run all core + tool unit and end-to-end tests
cargo test --workspace

# Start the core daemon (binds 127.0.0.1:8420)
cargo run --bin ae-daemon -- --config configs/auto-entity.example.toml

# Run MetroDeck UI in dev mode (http://127.0.0.1:1420)
npm --prefix ui install
npm --prefix ui run dev

# Or run a built-in tool provider independently and hot-register with core
cargo run -p aet-invoice -- --register
cargo run -p aet-cli -- register-dir custom-tools/ --dry-run

# Queue commands offline (NYC subway mode) and flush idempotently
cargo run --bin ae -- --offline project-create "Contract A" --category contract
cargo run --bin ae -- sync
```

---

## CI/CD & Releases

The GitHub Actions pipeline in [`.github/workflows/ci-release.yml`](.github/workflows/ci-release.yml) runs automatically on every pull request, push to `main`, `v*` tag, or manual dispatch:

- **PRs & `main` pushes:** Detects which components changed (`core`, `tools`, `ui`, `site`) and runs their respective test/typecheck/build suites.
- **Automated deploys on `main` & `v*` tags:** Builds and publishes only the changed deployable artifacts (or all components on a `v*` tag / manual dispatch) to GitHub Releases with SHA-256 checksums and a unified `releases.json` manifest compatible with `ae-daemon`'s self-updater.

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
