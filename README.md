# MetroDeck

**Your subway-proof flight deck for AI agents, homelabs, and sandboxed tools.**

Run Claude Code, Codex, and Antigravity across your local machine, WSL, Docker, or Proxmox homelab—all from one fast Desktop, Web, or Android app. Queue prompts underground with zero signal, approve sensitive actions from your phone, keep every secret in your own vault, and never lose track of a session again.

---

## Why MetroDeck?

- **One flight deck for every AI agent:** Launch, chat with, and monitor live Claude, Codex, and Antigravity sessions side by side—whether they're running on your laptop, WSL, or a remote homelab box.
- **Built for the commute (NYC-subway-proof):** Lose cell service? Keep writing prompts, checking off tasks, and approving reviews. Everything queues durably on your device and syncs cleanly the moment you're back online.
- **Zero-trust by default, human in the loop:** Sandboxed agents can't touch your credentials or run high-impact actions silently. MetroDeck brokers access on the host and sends crisp approval cards straight to your phone.
- **Your secrets stay in your vault:** Plug in Bitwarden, 1Password, or Vault once—MetroDeck injects short-lived credentials just-in-time without writing plaintext tokens to disk.
- **Homelab & multi-machine ready:** Track CPU, RAM, GPU, and UPS battery telemetry across your fleet, open live VM terminals, and spin up isolated [`lock-ai`](https://github.com/AlwaysOverScope/lock-ai) sandboxes in one click.
- **Extensible without forking:** Bring your own tools in any language via simple JSON/TOML manifests or our lightweight Rust SDK—no core changes required.

---

## Get Started

### 1. Download the MetroDeck App

Grab the installer for your platform from the [**MetroDeck App Download**](https://github.com/AlwaysOverScope/metrodeck/releases/tag/app-v0.1.0):

| Platform | Download |
|---|---|
| **Windows** | [MetroDeck_0.1.0_x64-setup.exe](https://github.com/AlwaysOverScope/metrodeck/releases/download/app-v0.1.0/MetroDeck_0.1.0_x64-setup.exe) |
| **macOS (Apple Silicon)** | [MetroDeck_0.1.0_aarch64.dmg](https://github.com/AlwaysOverScope/metrodeck/releases/download/app-v0.1.0/MetroDeck_0.1.0_aarch64.dmg) |
| **Linux** | [Debian / Ubuntu (`.deb`)](https://github.com/AlwaysOverScope/metrodeck/releases/download/app-v0.1.0/MetroDeck_0.1.0_amd64.deb) · [AppImage](https://github.com/AlwaysOverScope/metrodeck/releases/download/app-v0.1.0/MetroDeck_0.1.0_amd64.AppImage) |
| **Self-Hosted Web** | [Static Web Bundle (`.tar.gz`)](https://github.com/AlwaysOverScope/metrodeck/releases/download/app-v0.1.0/metrodeck-ui-web.tar.gz) |

> **macOS DEV builds:** the macOS app is not notarized by Apple yet, so the first launch is blocked with "Apple could not verify 'MetroDeck' is free of malware". Drag MetroDeck to Applications, open it once, click **Done**, then go to **System Settings → Privacy & Security** and click **Open Anyway**. On macOS 15 and newer, right-click → Open no longer skips this check.
>
> If an older build says **"MetroDeck is damaged and can't be opened"**, run `xattr -dr com.apple.quarantine /Applications/MetroDeck.app`, or download a newer release.

### 2. Run the Core Server

Download the server & CLI for your machine from [**MetroDeck Core**](https://github.com/AlwaysOverScope/metrodeck/releases/latest), or install directly on Linux / WSL:

```bash
mkdir -p ~/.local/bin
curl -fsSL https://github.com/AlwaysOverScope/metrodeck/releases/latest/download/metrodeck-daemon-linux-x86_64 \
  -o ~/.local/bin/metrodeck-daemon && chmod +x ~/.local/bin/metrodeck-daemon
metrodeck-daemon
```

Open **MetroDeck** — the guided setup walks you through linking your vault, AI providers, and projects in under a minute.

### 3. Optional: Connect Homelab Nodes & Extra Tools

- **Add a Linux / Proxmox homelab machine** with one command ([`AlwaysOverScope/metrodeck-infra`](https://github.com/AlwaysOverScope/metrodeck-infra/releases/latest)):
  ```bash
  curl -fsSL https://raw.githubusercontent.com/AlwaysOverScope/metrodeck-infra/main/scripts/install.sh \
    | sudo bash -s -- --mode host-node --auth pairing-token --pairing-token "<secret>" --bind 0.0.0.0:8430
  ```
- **Add built-in tools** (invoice drafting, speech-to-text, UPS telemetry, and the `mdt` CLI) from [**MetroDeck Tools**](https://github.com/AlwaysOverScope/metrodeck/releases/tag/tools-v0.1.0).

---

## Architecture & Why

```text
  Desktop (Tauri v2) · Android (Tauri Mobile) · Web SPA (0.57 MB gz) · CLI (metrodeck)
        │  POST /api/v1/sync (UUIDv7 outbox)
        │  GET  /api/v1/events/stream?after_seq=N (resumable SSE)
        │  WS   /api/v1/agents/{id}/tmux/ws (interactive PTY)
        ▼
  ┌────────────────────────── metrodeck-daemon (single Rust binary) ──────────────────────────┐
  │  Axum HTTP/WS/SSE · metrodeck-policy (fail-closed) · metrodeck-vault (Argon2id + AEAD)    │
  │  metrodeck-store (bundled SQLite WAL: entities, monotonic event seq, idempotency ledger)  │
  └───────────────────┬───────────────────────────────┬──────────────────────────────┬────────┘
                      ▼                               ▼                              ▼
            Unified tmux + JSONL           Isolated Credentials            HostProvider / Peers
       (claude / agy / codex / custom)   (per-account HOME/config,     (Local/WSL, Docker, Proxmox,
       survives daemon restarts/deploys   JIT Bitwarden/1P/Vault)       SSH, lock-ai, metrodeck-infra)
```

- **Small binaries, native WebView, zero runtime stack:** Instead of shipping a 200–400 MB Electron bundle or a multi-GB Python/Docker control plane, the desktop app uses Tauri v2 with the OS WebView (**6.9 MB** Windows `.exe` / Linux `.deb`, **16.6 MB** macOS `.dmg`, **0.57 MB** gzipped web SPA), and the entire server—HTTP/WS/SSE API, bundled SQLite WAL, PTY bridge, policy engine, and E2EE vault—compiles into one **~34 MB** Rust binary with `rustls` (no Node, Python, Postgres, Redis, or OpenSSL dependency on your host).
- **One `tmux` session backs both Chat and Terminal:** Headless one-shot wrappers (`claude -p`, etc.) drift out of sync with interactive terminals and break mid-turn tool approvals. MetroDeck delivers prompts into a single persistent `tmux` session and reads the CLI's structured JSONL transcripts to render the Chat view. Both views stay in lockstep, and detached `tmux` sessions survive daemon restarts and upgrades without losing active agent work.
- **Offline-first idempotent sync:** Every client mutation gets a client-generated UUIDv7 `command_id` and is written to IndexedDB (or local SQLite in the CLI) before sending. `metrodeck-daemon` tracks executed `command_id`s in SQLite WAL and streams state changes from a monotonic `seq` log. Replaying an ambiguous request after a dropped subway/VPN connection returns the original ack instead of running side effects twice, and SSE catches up cleanly via `?after_seq=N`.
- **Fail-closed permissions & isolated credentials:** `metrodeck-policy` evaluates explicit `deny` > scoped TTL `allow` > default `deny`. Sensitive tools split into a two-phase flow (`draft` → human approval → host-side `execute`). Each agent session gets an isolated credential profile (`HOME` / `CLAUDE_CONFIG_DIR`) rather than inheriting your personal `~/.claude` or `~/.gemini`, external vaults inject tokens into RAM just-in-time, and cross-machine secret sync uses client-side Argon2id + AEAD (`metrodeck-vault`) with `zeroize`.
- **Wrap real agent CLIs instead of reimplementing them:** MetroDeck orchestrates the real CLIs you already use (`claude`, `agy`, `codex`, or custom commands) across Local/WSL, Docker, Proxmox, SSH, or zero-trust `lock-ai` microVMs behind one `HostProvider` trait. When an upstream CLI adds a new model or capability, it works immediately.

**Deliberate trade-offs:**
- *SQLite WAL over Postgres:* zero-ops single-file persistence and trivial backups for personal/team homelabs, rather than horizontal multi-tenant clustering.
- *Native OS WebView over bundled Chromium:* ~7 MB installers and low idle RAM, at the cost of handling WebView2/WKWebView/WebKitGTK quirks (and Linux AppImage sitting at ~86 MB when bundling WebKit libs).
- *`tmux` for unified sessions:* crash survival and real PTY fidelity, meaning Unix/WSL hosts need `tmux` installed for shared Chat + Terminal mode.

---

## Build Your Own Tools

Want MetroDeck agents to trigger your own scripts, APIs, or homelab workflows? Drop a manifest into a folder (see [`custom-tools/example-custom-tool.json`](custom-tools/example-custom-tool.json)) and register it with `mdt`:

```bash
mdt register-dir /path/to/my-tools --core http://127.0.0.1:8420
```

Every custom tool starts locked down (`deny` by default) and can opt into 2-phase phone approvals before executing anything sensitive.

---

## Companion Projects

- [**`AlwaysOverScope/lock-ai`**](https://github.com/AlwaysOverScope/lock-ai) — Zero-trust MicroVM and locked sandbox runtime (Bubblewrap, Firecracker, QEMU) for running AI agents with zero direct internet.
- [**`AlwaysOverScope/metrodeck-infra`**](https://github.com/AlwaysOverScope/metrodeck-infra) — Standalone multi-node homelab & compute fleet daemon.

---

## Building from Source & Docs

```bash
cargo test --workspace                 # Test core + tools
cargo run --bin metrodeck-daemon       # Run core server on 127.0.0.1:8420
npm --prefix ui install && npm --prefix ui run dev   # Run MetroDeck UI
```

- [Architecture Overview](docs/ARCHITECTURE.md) · [Rust Workspace Crate Map](crates/README.md)
- [Building Extensions & Tools (Extensions v2)](docs/EXTENSIONS.md) · [Standalone `mdt-*` Tool Providers](docs/TOOLS.md) · [Permissions Model](docs/TOOLS_AND_PERMISSIONS.md)
- [Offline-First Durable Sync](docs/DURABLE_SYNC.md)
- [Hosting Providers (`lock-ai`, Docker, Proxmox, SSH)](docs/HOSTING_PROVIDERS.md)
- [UI Design Book](docs/UI_DESIGN_BOOK.md)

---

*Built by [AlwaysOverScope](https://github.com/AlwaysOverScope) · Dual-licensed under MIT OR Apache-2.0.*
