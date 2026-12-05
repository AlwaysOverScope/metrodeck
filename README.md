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
  Desktop / Android / Web / CLI
        │  HTTP sync (UUIDv7) · resumable SSE · WebSocket PTY
        ▼
  metrodeck-daemon  (single Rust binary + bundled SQLite WAL)
        ├── tmux + JSONL transcripts  (claude, agy, codex, custom)
        ├── isolated credentials      (per-account HOME, JIT vaults, Argon2id/AEAD)
        └── host providers            (Local/WSL, Docker, Proxmox, SSH, lock-ai)
```

| Choice | Why |
|---|---|
| **Rust + Tauri v2** | **6.9 MB** desktop installer (OS WebView, no Chromium), **0.57 MB** web UI, **~34 MB** single-binary server. No Node, Python, Postgres, or Docker required. |
| **SQLite WAL (by default)** | One file to back up and zero DB ops out of the box, with the option to plug in a dedicated database as needed. |
| **`tmux` + JSONL** | Chat and Terminal share the same live session. Agents keep running across daemon restarts and deploys. |
| **UUIDv7 outbox + SSE `seq`** | Prompts and approvals queue locally offline, retry without duplicating side effects, and catch up on reconnect. |
| **Default-deny + isolated creds** | Tools start denied; sensitive actions pause for approval. Agents never inherit your `~/.claude` or `~/.gemini`. |
| **Real CLIs, not wrappers** | Runs `claude`, `agy`, and `codex` directly, so upstream models and features work day one. |

---

## Build Your Own Tools & Extensions

Want MetroDeck agents to trigger your own scripts, APIs, MCP servers, or homelab workflows? Build your extension in **its own separate repository**—no forking MetroDeck required—and install it directly in the app via **Settings → Tools & Policy → `+ Custom Extension`** (with manifest preview, trust review, and 1-click Git updates).

Every custom extension and tool starts locked down (`ask_approval` / `deny` by default), keeps secrets strictly in your host Vault, and supports 2-phase phone approvals before executing anything sensitive.

→ See the [**Custom Tool & Extension Making Guide (`custom-tools/README.md`)**](custom-tools/README.md) for starter templates, example manifests, and step-by-step instructions.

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
