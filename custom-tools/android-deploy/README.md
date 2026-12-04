# Android Dev Deploy (`ext.android_deploy`)

Installable MetroDeck Extensions v2 plugin that lets MetroDeck operators and agents discover Android devices, connect over USB / Wi-Fi ADB / Tailscale VPN, build and deploy development APKs, and read filtered `logcat` diagnostics.

## Installing in MetroDeck

1. Open **Extensions & Tools → Catalog**.
2. Click **Install** on **Android Dev Deploy** (or import `custom-tools/android-deploy/metrodeck-extension.json` from **+ Custom Extension → Import Manifest URL**).
3. Configure optional defaults in the **Settings** tab (ADB binary override, default device serial, default Wi-Fi/VPN host:port, default project dir, build command, timeout).
4. Use the **Actions & Test** tab to run `android.devices` and confirm your phone is detected.

## Actions

| Action | Purpose | Example Args |
| --- | --- | --- |
| `android.devices` | List connected USB, Wi-Fi mDNS, and TCP/VPN ADB devices | `{}` |
| `android.connect` | Connect to a phone over Wi-Fi LAN or Tailscale/WireGuard VPN (`host:port`) | `{"host":"100.64.0.12","port":5555}` |
| `android.pair_wifi` | Pair with Android Wireless Debugging using pairing `host:port` + 6-digit code | `{"host":"192.168.1.42","port":37891,"code":"123456"}` |
| `android.enable_tcpip` | Switch a USB-attached device into TCP/IP ADB mode (e.g. port `5555` for VPN deploys) | `{"port":5555}` |
| `android.deploy_apk` | Install an APK (`adb install -r`) and optionally launch an activity | `{"apk_path":"ui/src-tauri/gen/android/app/build/outputs/apk/debug/app-debug.apk","package_name":"dev.metrodeck.app","activity":".MainActivity","launch":true}` |
| `android.build_and_deploy` | Run a build command (Gradle / Tauri Android / custom script), locate newest APK, install & launch | `{"project_dir":"ui","build_cmd":"bash scripts/android-build.sh","package_name":"dev.metrodeck.app","activity":".MainActivity","launch":true}` |
| `android.logcat` | Capture recent filtered `logcat` lines for a package or search filter | `{"package_name":"dev.metrodeck.app","lines":80,"filter":"Error|Exception|FATAL"}` |

## Agent Invocation (MCP)

Once installed and enabled, agents discover the extension via `search_extensions` and invoke actions through MetroDeck's `invoke_extension` MCP tool (enforcing the extension's permission mode and project scope):

```json
{
  "tool_name": "android.deploy_apk",
  "args": {
    "apk_path": "/path/to/app-debug.apk",
    "package_name": "dev.metrodeck.app",
    "activity": ".MainActivity",
    "launch": true
  }
}
```
