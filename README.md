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

## Download MetroDeck

Releases are split by component so you only grab what you need:

| What You Need | Download |
|---|---|
| **Desktop & Web App** *(Windows `.exe`/`.msi`, macOS `.dmg`, Linux `.deb`/`.AppImage`, Web)* | [**MetroDeck App Releases**](https://github.com/AlwaysOverScope/metrodeck/releases/tag/app-v0.1.0) |
| **Core Server & CLI** *(`metrodeck-daemon` + `metrodeck` for Linux / macOS / Windows)* | [**MetroDeck Core Releases**](https://github.com/AlwaysOverScope/metrodeck/releases/latest) |
| **Tools Bundle** *(Invoice drafting, Speech-to-Text, UPS telemetry, `mdt` CLI)* | [**MetroDeck Tools Releases**](https://github.com/AlwaysOverScope/metrodeck/releases/tag/tools-v0.1.0) |
| **Homelab / Remote Node Agent** *(`metrodeck-infra` 1-line Linux installer)* | [**MetroDeck Infra Releases**](https://github.com/AlwaysOverScope/metrodeck-infra/releases/latest) |

---

## Get Started in 60 Seconds

1. **Install the Desktop App** from [MetroDeck App Releases](https://github.com/AlwaysOverScope/metrodeck/releases/tag/app-v0.1.0) (Windows, macOS, or Linux).
2. **Start the Core Server** locally (or connect to your homelab):
   ```bash
   # Linux x86_64 example (grab your platform binary from Core Releases)
   curl -fsSL https://github.com/AlwaysOverScope/metrodeck/releases/latest/download/metrodeck-daemon-linux-x86_64 \
     -o ~/.local/bin/metrodeck-daemon && chmod +x ~/.local/bin/metrodeck-daemon
   metrodeck-daemon
   ```
3. **Open MetroDeck** — the guided setup connects your vault, AI providers, and projects in under a minute.

Want to add a remote Linux / Proxmox homelab machine? Run the 1-line node installer on that host:
```bash
curl -fsSL https://raw.githubusercontent.com/AlwaysOverScope/metrodeck-infra/main/scripts/install.sh \
  | sudo bash -s -- --mode host-node --auth pairing-token --pairing-token "<secret>" --bind 0.0.0.0:8430
```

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

## Building from Source & Deep-Dive Docs

```bash
cargo test --workspace                 # Test core + tools
cargo run --bin metrodeck-daemon       # Run core server on 127.0.0.1:8420
npm --prefix ui install && npm --prefix ui run dev   # Run MetroDeck UI
```

- [Architecture Overview](docs/ARCHITECTURE.md)
- [Offline-First Durable Sync](docs/DURABLE_SYNC.md)
- [Building & Registering Custom Tools](docs/TOOLS.md) · [Permissions Model](docs/TOOLS_AND_PERMISSIONS.md)
- [Hosting Providers (`lock-ai`, Docker, Proxmox, SSH)](docs/HOSTING_PROVIDERS.md)
- [UI Design Book](docs/UI_DESIGN_BOOK.md)

---

*Built by [AlwaysOverScope](https://github.com/AlwaysOverScope) · Dual-licensed under MIT OR Apache-2.0.*
