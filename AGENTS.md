# MetroDeck Self-Hosting & Development Guide

This repository (`AlwaysOverScope/metrodeck`) is the unified monorepo for MetroDeck (Rust control plane `metrodeck-daemon` / `metrodeck-server`, CLI tools `mdt-*`, Vue 3 + Tauri v2 Desktop & Android UI in `ui/`, and site in `site/`).

## Anti-Deadlock Rules (When Developing Inside MetroDeck)
Because MetroDeck agents run *inside* a live daemon (`:8420`), follow these rules so a broken build can never lock out the control plane:

1. **Never touch production DB or `:8420` directly during dev**:
   - Always test dev binaries against an ephemeral port and temporary DB, e.g.:
     `./target/debug/metrodeck-daemon --bind 127.0.0.1:8429 --db /tmp/mdt-dev.db`
   - Never run destructive SQL or file deletes against `/storage3/sorrer/auto-entity/auto-entity.db` or `/storage3/sorrer/auto-entity/credentials/`.
2. **Test before every deploy**:
   - Backend: `cargo test --workspace`
   - Frontend: `cd ui && npx vue-tsc --noEmit && npm run build`
3. **Always promote to production via the atomic rollback script**:
   - Run `bash scripts/safe-deploy-homelab.sh` — it runs a staging smoke check against a temp DB/port, backs up the live binary to `.prev`, swaps atomically, restarts `ae-daemon.service`, verifies `http://127.0.0.1:8420/healthz`, and automatically rolls back to `.prev` if health checks fail.
   - Note: detached `tmux` sessions survive daemon restarts, and the local Windows/WSL workspace remains an independent recovery control plane.

## Toolchains on `homelab`
- **Rust**: `rustc` stable with `x86_64-unknown-linux-gnu` and `aarch64-linux-android` targets.
- **Node / Vue**: `node` 24 / `npm` 11 (`cd ui && npm install && npm run build`).
- **Android APK builds**: `ANDROID_HOME=/storage3/sorrer/android/Sdk`, `NDK_HOME=/storage3/sorrer/android/android-ndk-r27c`, `GRADLE_USER_HOME=/storage3/sorrer/auto-entity/cache/gradle`, and `adb` are pre-installed and exported. Build an APK with:
  ```bash
  cd ui && bash scripts/android-build.sh
  ```
- **Design & UX Standards**: Zero emojis in UI; follow Obsidian Glass (dark) / Porcelain Crisp (light) design tokens with crisp monoline SVGs.
