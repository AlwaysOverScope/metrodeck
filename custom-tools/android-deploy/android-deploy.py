#!/usr/bin/env python3
"""
MetroDeck Custom Extension: Android Dev Deploy (ext.android_deploy)

Allows MetroDeck agents (with operator approval/policy control) to discover,
connect, build, deploy, launch, and inspect logs on Android development devices
over USB, local Wi-Fi Wireless Debugging (mDNS), or mesh VPN (Tailscale / NetBird).

Protocol:
  Reads JSON payload from stdin:
    {
      "extension_id": "ext.android_deploy",
      "action": "android.deploy_apk",
      "args": { ... },
      "config": { "adb_path": "...", "default_serial": "...", ... },
      "project_id": "..."
    }
  Writes JSON response to stdout:
    { "result": { ... } }
"""

from __future__ import annotations

import glob
import json
import os
import re
import shutil
import subprocess
import sys
import time
from pathlib import Path
from typing import Any


def to_windows_path_if_needed(path_str: str, is_win_adb: bool) -> str:
    if not is_win_adb or not path_str:
        return path_str
    m = re.match(r"^/mnt/([a-zA-Z])/(.*)$", path_str)
    if m:
        drive = m.group(1).upper()
        rest = m.group(2).replace("/", "\\")
        return f"{drive}:\\{rest}"
    return path_str


def resolve_adb(config: dict[str, Any]) -> tuple[str, bool]:
    candidates: list[str] = []
    cfg_adb = str(config.get("adb_path") or "").strip()
    if cfg_adb:
        candidates.append(cfg_adb)

    for env_var in ("ANDROID_HOME", "ANDROID_SDK_ROOT"):
        sdk = os.environ.get(env_var, "").strip()
        if sdk:
            candidates.append(os.path.join(sdk, "platform-tools", "adb"))
            candidates.append(os.path.join(sdk, "platform-tools", "adb.exe"))

    which_adb = shutil.which("adb")
    if which_adb:
        candidates.append(which_adb)
    which_adb_exe = shutil.which("adb.exe")
    if which_adb_exe:
        candidates.append(which_adb_exe)

    # Common WSL / Linux / homelab SDK paths
    candidates.extend(
        [
            "/mnt/m/AndroidSDK/platform-tools/adb.exe",
            "/mnt/c/Users/sorre/AppData/Local/Android/Sdk/platform-tools/adb.exe",
            "/storage3/sorrer/android/Sdk/platform-tools/adb",
            os.path.expanduser("~/Android/Sdk/platform-tools/adb"),
        ]
    )

    for c in candidates:
        if c and os.path.isfile(c):
            return c, c.lower().endswith(".exe")

    raise RuntimeError(
        "adb binary not found. Set 'adb_path' in extension settings or export ANDROID_HOME."
    )


def run_adb(
    adb: str,
    args: list[str],
    serial: str | None = None,
    timeout: int = 45,
) -> subprocess.CompletedProcess[str]:
    cmd = [adb]
    if serial:
        cmd.extend(["-s", serial])
    cmd.extend(args)
    return subprocess.run(
        cmd,
        stdin=subprocess.DEVNULL,
        capture_output=True,
        text=True,
        timeout=timeout,
    )


def parse_devices(adb: str) -> list[dict[str, str]]:
    res = run_adb(adb, ["devices", "-l"], timeout=15)
    devices: list[dict[str, str]] = []
    for raw in res.stdout.splitlines()[1:]:
        line = raw.strip()
        if not line:
            continue
        parts = line.split()
        if len(parts) < 2:
            continue
        serial, state = parts[0], parts[1]
        meta: dict[str, str] = {"serial": serial, "state": state}
        if "_adb-tls-connect._tcp" in serial:
            meta["transport"] = "wifi_mdns"
        elif re.match(r"^\d+\.\d+\.\d+\.\d+:\d+$", serial):
            meta["transport"] = "tcp_vpn"
        else:
            meta["transport"] = "usb"
        for tok in parts[2:]:
            if ":" in tok:
                k, v = tok.split(":", 1)
                meta[k] = v
        devices.append(meta)
    return devices


def parse_mdns(adb: str) -> list[dict[str, str]]:
    try:
        res = run_adb(adb, ["mdns", "services"], timeout=10)
    except Exception:
        return []
    services: list[dict[str, str]] = []
    for raw in res.stdout.splitlines()[1:]:
        line = raw.strip()
        if not line:
            continue
        parts = line.split()
        if len(parts) >= 3:
            services.append(
                {
                    "instance": parts[0],
                    "service": parts[1],
                    "address": parts[2],
                }
            )
    return services


def pick_serial(adb: str, args: dict[str, Any], config: dict[str, Any]) -> str:
    explicit = str(args.get("serial") or config.get("default_serial") or "").strip()
    devices = [d for d in parse_devices(adb) if d.get("state") == "device"]

    if explicit:
        for d in devices:
            if d["serial"] == explicit:
                return explicit
        # If explicit looks like host:port (VPN / Wi-Fi TCP), try connecting automatically
        if ":" in explicit:
            run_adb(adb, ["connect", explicit], timeout=15)
            devices = [d for d in parse_devices(adb) if d.get("state") == "device"]
            for d in devices:
                if d["serial"] == explicit:
                    return explicit

    # Prefer order: USB -> Wi-Fi mDNS -> VPN/TCP
    for transport in ("usb", "wifi_mdns", "tcp_vpn"):
        for d in devices:
            if d.get("transport") == transport:
                return d["serial"]

    # Try auto-connecting to default VPN endpoint if configured
    vpn_target = str(config.get("vpn_adb_target") or "").strip()
    if vpn_target:
        run_adb(adb, ["connect", vpn_target], timeout=15)
        for d in parse_devices(adb):
            if d.get("state") == "device":
                return d["serial"]

    raise RuntimeError(
        "No online Android device found (checked USB, Wi-Fi mDNS, and configured VPN target). "
        "Connect via USB, enable Wireless Debugging, or call android.connect."
    )


def find_newest_apk(project_dir: str) -> str | None:
    root = Path(project_dir)
    if not root.exists():
        return None
    patterns = [
        "src-tauri/gen/android/app/build/outputs/apk/debug/app-debug.apk",
        "src-tauri/gen/android/app/build/outputs/apk/release/*.apk",
        "ui/src-tauri/gen/android/app/build/outputs/apk/debug/app-debug.apk",
        "ui/src-tauri/gen/android/app/build/outputs/apk/release/*.apk",
        "app/build/outputs/apk/debug/app-debug.apk",
        "android/app/build/outputs/apk/debug/app-debug.apk",
        "build/app/outputs/flutter-apk/app-debug.apk",
    ]
    found: list[Path] = []
    for pat in patterns:
        for match in glob.glob(str(root / pat)):
            p = Path(match)
            if p.is_file():
                found.append(p)
    if not found:
        return None
    found.sort(key=lambda p: p.stat().st_mtime, reverse=True)
    return str(found[0])


def read_app_logcat(
    adb: str,
    serial: str,
    package_name: str,
    grep_pattern: str | None = None,
    lines: int = 40,
) -> dict[str, Any]:
    pid_res = run_adb(adb, ["shell", "pidof", package_name], serial=serial, timeout=10)
    pid = pid_res.stdout.strip().split()[0] if pid_res.stdout.strip() else ""
    if not pid:
        return {"pid": None, "lines": [], "note": f"Process '{package_name}' not running"}
    log_res = run_adb(adb, ["logcat", "-d", f"--pid={pid}"], serial=serial, timeout=15)
    raw_lines = [ln.rstrip("\r") for ln in log_res.stdout.splitlines() if ln.strip()]
    pat = grep_pattern or r"Tauri/Console|AndroidRuntime|FATAL|Exception|ReferenceError|TypeError|ERROR"
    rx = re.compile(pat, re.IGNORECASE)
    matched = [ln for ln in raw_lines if rx.search(ln)]
    return {
        "pid": pid,
        "total_lines": len(raw_lines),
        "matched_count": len(matched),
        "lines": matched[-max(1, min(lines, 200)) :],
    }


def action_devices(adb: str) -> dict[str, Any]:
    devices = parse_devices(adb)
    mdns = parse_mdns(adb)
    return {
        "adb": adb,
        "devices": devices,
        "online_count": sum(1 for d in devices if d.get("state") == "device"),
        "mdns_services": mdns,
    }


def action_connect(adb: str, args: dict[str, Any], config: dict[str, Any]) -> dict[str, Any]:
    target = str(args.get("target") or config.get("vpn_adb_target") or "").strip()
    if not target:
        mdns = [s for s in parse_mdns(adb) if "_adb-tls-connect._tcp" in s.get("service", "")]
        if mdns:
            target = mdns[0]["address"]
    if not target:
        raise RuntimeError("Missing 'target' (e.g. '100.x.y.z:5555' or '192.168.1.50:32987').")
    res = run_adb(adb, ["connect", target], timeout=20)
    return {
        "target": target,
        "ok": res.returncode == 0 and "connected" in (res.stdout + res.stderr).lower(),
        "output": (res.stdout + res.stderr).strip(),
        "devices": parse_devices(adb),
    }


def action_pair_wifi(adb: str, args: dict[str, Any]) -> dict[str, Any]:
    address = str(args.get("address") or "").strip()
    code = str(args.get("code") or "").strip()
    if not address or not code:
        raise RuntimeError("Both 'address' (IP:port) and 6-digit 'code' are required.")
    res = run_adb(adb, ["pair", address, code], timeout=25)
    out = (res.stdout + res.stderr).strip()
    return {
        "address": address,
        "ok": res.returncode == 0 and "successfully paired" in out.lower(),
        "output": out,
        "devices": parse_devices(adb),
    }


def action_enable_tcpip(adb: str, args: dict[str, Any], config: dict[str, Any]) -> dict[str, Any]:
    port = int(args.get("port") or 5555)
    serial = pick_serial(adb, args, config)
    res = run_adb(adb, ["tcpip", str(port)], serial=serial, timeout=20)
    return {
        "serial": serial,
        "port": port,
        "ok": res.returncode == 0,
        "output": (res.stdout + res.stderr).strip(),
        "hint": f"You can now connect over Tailscale/NetBird VPN with android.connect {{ target: '<phone-vpn-ip>:{port}' }} until the phone reboots.",
    }


def action_deploy_apk(
    adb: str, is_win_adb: bool, args: dict[str, Any], config: dict[str, Any]
) -> dict[str, Any]:
    apk_path = str(args.get("apk_path") or "").strip()
    project_dir = str(args.get("project_dir") or "").strip()
    if not apk_path and project_dir:
        apk_path = find_newest_apk(project_dir) or ""
    if not apk_path:
        raise RuntimeError(
            "No APK found. Pass 'apk_path' or 'project_dir' containing an Android build output."
        )
    if not os.path.isfile(apk_path):
        raise RuntimeError(f"APK file does not exist: {apk_path}")

    serial = pick_serial(adb, args, config)
    apk_for_adb = to_windows_path_if_needed(apk_path, is_win_adb)
    install_res = run_adb(adb, ["install", "-r", apk_for_adb], serial=serial, timeout=180)
    install_out = (install_res.stdout + install_res.stderr).strip()
    if install_res.returncode != 0 or "success" not in install_out.lower():
        raise RuntimeError(f"adb install failed on {serial}: {install_out}")

    package_name = str(args.get("package_name") or config.get("default_package") or "").strip()
    activity = str(args.get("activity") or config.get("default_activity") or ".MainActivity").strip()
    launch_info: dict[str, Any] | None = None
    logs_info: dict[str, Any] | None = None

    if package_name:
        time.sleep(1.0)
        run_adb(adb, ["logcat", "-c"], serial=serial, timeout=10)
        component = activity if "/" in activity else f"{package_name}/{activity}"
        start_res = run_adb(adb, ["shell", "am", "start", "-W", "-n", component], serial=serial, timeout=25)
        launch_info = {
            "component": component,
            "ok": start_res.returncode == 0,
            "output": (start_res.stdout + start_res.stderr).strip(),
        }
        if args.get("verify_logcat", True):
            time.sleep(2.5)
            logs_info = read_app_logcat(adb, serial, package_name, lines=30)

    size_mb = round(os.path.getsize(apk_path) / (1024 * 1024), 1)
    return {
        "ok": True,
        "serial": serial,
        "apk_path": apk_path,
        "apk_size_mb": size_mb,
        "install_output": install_out,
        "launch": launch_info,
        "logcat": logs_info,
    }


def action_build_and_deploy(
    adb: str, is_win_adb: bool, args: dict[str, Any], config: dict[str, Any]
) -> dict[str, Any]:
    project_dir = str(args.get("project_dir") or "").strip()
    if not project_dir or not os.path.isdir(project_dir):
        raise RuntimeError("Valid 'project_dir' is required for android.build_and_deploy.")

    build_cmd = str(args.get("build_command") or "").strip()
    cwd = project_dir
    if not build_cmd:
        if os.path.isfile(os.path.join(project_dir, "scripts", "android-build.sh")):
            build_cmd = "bash scripts/android-build.sh"
        elif os.path.isfile(os.path.join(project_dir, "ui", "scripts", "android-build.sh")):
            cwd = os.path.join(project_dir, "ui")
            build_cmd = "bash scripts/android-build.sh"
        elif os.path.isfile(os.path.join(project_dir, "gradlew")):
            build_cmd = "./gradlew assembleDebug"
        elif os.path.isfile(os.path.join(project_dir, "android", "gradlew")):
            cwd = os.path.join(project_dir, "android")
            build_cmd = "./gradlew assembleDebug"
        else:
            raise RuntimeError(
                "Could not auto-detect build script (scripts/android-build.sh or gradlew). Pass 'build_command'."
            )

    env = os.environ.copy()
    cargo_cache = str(config.get("cargo_target_dir") or "").strip()
    if cargo_cache:
        env["CARGO_TARGET_DIR"] = os.path.expanduser(cargo_cache)

    t0 = time.time()
    build_res = subprocess.run(
        ["bash", "-lc", build_cmd],
        cwd=cwd,
        env=env,
        stdin=subprocess.DEVNULL,
        capture_output=True,
        text=True,
        timeout=int(config.get("timeout_secs") or 300),
    )
    elapsed_sec = round(time.time() - t0, 1)
    combined = (build_res.stdout + "\n" + build_res.stderr).strip()
    tail = "\n".join(combined.splitlines()[-25:])
    if build_res.returncode != 0:
        raise RuntimeError(f"Build failed ({elapsed_sec}s, exit {build_res.returncode}):\n{tail}")

    deploy_args = dict(args)
    deploy_args.setdefault("project_dir", cwd)
    deploy_result = action_deploy_apk(adb, is_win_adb, deploy_args, config)
    return {
        "ok": True,
        "build_command": build_cmd,
        "build_cwd": cwd,
        "build_seconds": elapsed_sec,
        "build_tail": tail,
        "deploy": deploy_result,
    }


def main() -> int:
    try:
        raw = sys.stdin.read().strip()
        payload = json.loads(raw) if raw else {}
        action = str(payload.get("action") or "").strip()
        args = payload.get("args") if isinstance(payload.get("args"), dict) else {}
        config = payload.get("config") if isinstance(payload.get("config"), dict) else {}

        adb, is_win_adb = resolve_adb(config)

        if action == "android.devices":
            result = action_devices(adb)
        elif action == "android.connect":
            result = action_connect(adb, args, config)
        elif action == "android.pair_wifi":
            result = action_pair_wifi(adb, args)
        elif action == "android.enable_tcpip":
            result = action_enable_tcpip(adb, args, config)
        elif action == "android.deploy_apk":
            result = action_deploy_apk(adb, is_win_adb, args, config)
        elif action == "android.build_and_deploy":
            result = action_build_and_deploy(adb, is_win_adb, args, config)
        elif action == "android.logcat":
            pkg = str(args.get("package_name") or config.get("default_package") or "").strip()
            if not pkg:
                raise RuntimeError("Missing 'package_name' for android.logcat.")
            serial = pick_serial(adb, args, config)
            result = read_app_logcat(
                adb,
                serial,
                pkg,
                grep_pattern=args.get("grep"),
                lines=int(args.get("lines") or 40),
            )
        else:
            raise RuntimeError(f"Unsupported action: '{action}'")

        sys.stdout.write(json.dumps({"result": result}))
        sys.stdout.flush()
        return 0
    except Exception as exc:
        sys.stderr.write(str(exc) + "\n")
        sys.stderr.flush()
        return 1


if __name__ == "__main__":
    raise SystemExit(main())
