# Auto-Entity Android App (`Tauri v2 Mobile + Vue 3`)

The Auto-Entity Android app shares the unified Vue 3 + TypeScript + Pinia frontend in `auto-entity-dashboards` and compiles into a native Android APK (`dev.autoentity.dashboard`) via **Tauri v2 Mobile (`src-tauri/gen/android`)**.

## Mobile-First Architecture

1. **Remote-Only First-Run ("Connect to an Infra")** — `/connect` (`MobileConnectView.vue`):
   - Skips desktop sidecar supervision (`daemon_supervisor.rs` is gated out on mobile).
   - Supports **QR Code Pairing** (`AeQrScanner.vue`) directly from your desktop's **"Host this PC as Infra"** toggle, plus `autoentity://pair?url=...&token=...` deep links, JSON payloads, or manual LAN/Tailscale URLs.
   - Auto-probes `GET /infra/v1/info` and `GET /health` to detect `disabled` (open LAN), `pairing_token`, or `oidc` authentication modes.
   - Persists a **Saved Infras** list for 1-tap switching between your desktop PC, homelab node, and cloud control planes.
2. **Native Android Bridge (`MainActivity.kt` + `src/services/androidBridge.ts`)**:
   - Edge-to-edge display with dynamic safe-area CSS insets (`--ae-safe-top`, `--ae-safe-bottom`).
   - Dynamic status bar & navigation bar contrast synced to **Telemetry Dark** / **Commuter Daylight**.
   - Native Android haptics on Approve, Deny, Voice PTT, and Quick Send.
   - Native Android notification channels (`ae_approvals`, `ae_ups_alerts`, `ae_agents`) for pending human reviews, `needs_input` agents, and `UPS OB LB` critical power alerts.
   - Cleartext LAN/Tailscale HTTP support (`network_security_config.xml`) and Wry camera/mic runtime permission bridging.
3. **Commuter Ergonomics & NYC-Subway Offline Mode**:
   - Compact `AeMobileTopBar` (active Infra pill, live Sync/Outbox badge, 1-tap Commuter Daylight glare toggle).
   - 5-tab thumb-zone `AeMobileBottomNav` (`Work`, `Inbox`, `Infra`, `Code`, `More`) with live alert badges.
   - `AeMobileQuickFab` for 1-thumb voice-to-prompt or quick task capture — automatically queued into the UUIDv7 IndexedDB outbox when offline and flushed idempotently via `POST /api/v1/sync`.

## Building the Android APK

```bash
# Build debug arm64-v8a APK (for physical Android phones)
npm run android:build

# Build debug arm64-v8a + x86_64 APK (for physical phones & emulators)
npm run android:build:all

# Build release arm64-v8a APK
npm run android:release
```

Output APK:
- Debug: `src-tauri/gen/android/app/build/outputs/apk/debug/app-debug.apk`
- Release: `src-tauri/gen/android/app/build/outputs/apk/release/app-release-unsigned.apk`

Install to a connected phone via ADB:
```bash
adb install -r src-tauri/gen/android/app/build/outputs/apk/debug/app-debug.apk
```
