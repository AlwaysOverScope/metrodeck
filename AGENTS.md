# MetroDeck Self-Hosting & Development Guide

This repository (`AlwaysOverScope/metrodeck`) is the unified monorepo for MetroDeck (Rust control plane `metrodeck-daemon` / `metrodeck-server`, CLI tools `mdt-*`, Vue 3 + Tauri v2 Desktop & Android UI in `ui/`, and site in `site/`).

## Anti-Deadlock Rules (When Developing Inside MetroDeck)
Because MetroDeck agents run *inside* a live daemon (`:8420`), follow these rules so a broken build can never lock out the control plane:

1. **Never touch production DB or `:8420` directly during dev**:
   - Always test dev binaries against an ephemeral port and temporary DB, e.g.:
     `./target/debug/metrodeck-daemon --bind 127.0.0.1:8429 --db /tmp/mdt-dev.db`
   - Never run destructive SQL or file deletes against the live production DB (`auto-entity.db`) or `credentials/` directory.
2. **Test before every deploy**:
   - Backend: `cargo test --workspace`
   - Frontend: `cd ui && npx vue-tsc --noEmit && npm run build`
3. **Always promote to production via the atomic rollback script**:
   - Run `bash scripts/safe-deploy-homelab.sh` — it runs a staging smoke check against a temp DB/port, backs up the live binary to `.prev`, swaps atomically, restarts `ae-daemon.service`, verifies `http://127.0.0.1:8420/healthz`, and automatically rolls back to `.prev` if health checks fail.
   - Note: detached `tmux` sessions survive daemon restarts, and the local Windows/WSL workspace remains an independent recovery control plane.

## Toolchains
- **Rust**: `rustc` stable with `x86_64-unknown-linux-gnu` and `aarch64-linux-android` targets.
- **Node / Vue**: `node` 24 / `npm` 11 (`cd ui && npm install && npm run build`).
- **Android APK builds**: Requires `ANDROID_HOME`, `NDK_HOME`, and `adb` exported in your environment (or installed under `~/Android/Sdk`). Build an APK with:
  ```bash
  cd ui && bash scripts/android-build.sh
  ```
- **Design & UX Standards**: Zero emojis in UI; follow Obsidian Glass (dark) / Porcelain Crisp (light) design tokens with crisp monoline SVGs.

## Public Repo: No Real Infrastructure Identifiers
This repository is public. Never put real hostnames, tailnet names, LAN or Tailscale IPs, usernames, machine names, client/project names, session ids, or account ids in code, tests, comments, commit messages, or PR descriptions — even when reproducing a live bug. Translate them to the shared placeholders:
- Lab server: `labhost`, `labhost.tailabc123.ts.net`
- Tailscale IPs: `100.86.10.x` · LAN IPs: `192.168.77.x`
- Home directory / username: `devuser` · Desktop machine: `desktop` · Client/project: `acme`
- Google subject: `100000000000000000042` · Emails: `@example.com`
