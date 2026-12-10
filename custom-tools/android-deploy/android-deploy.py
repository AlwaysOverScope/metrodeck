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
import shlex
import shutil
import stat
import subprocess
import sys
import time
from pathlib import Path
from typing import Any

SAFE_ENV_KEYS = (
    "PATH",
    "HOME",
    "ANDROID_HOME",
    "ANDROID_SDK_ROOT",
    "NDK_HOME",
    "JAVA_HOME",
    "GRADLE_USER_HOME",
    "CARGO_HOME",
    "RUSTUP_HOME",
)

DISALLOWED_SYSTEM_ROOTS = (
    "/",
    "/bin",
    "/boot",
    "/dev",
    "/etc",
    "/lib",
    "/lib64",
    "/proc",
    "/root",
    "/run",
    "/sbin",
    "/srv",
    "/sys",
    "/usr",
    "/var",
)

PACKAGE_NAME_RE = re.compile(r"^[A-Za-z][A-Za-z0-9_]*(\.[A-Za-z0-9_]+)+$")
ACTIVITY_RE = re.compile(r"^[A-Za-z0-9_./$]+$")
SERIAL_RE = re.compile(r"^[A-Za-z0-9\[][A-Za-z0-9._:\[\]-]{0,127}$")
HOST_RE = re.compile(r"^(?:[A-Za-z0-9](?:[A-Za-z0-9.-]{0,251}[A-Za-z0-9])?|\[[0-9A-Fa-f:]+\])$")
PAIR_CODE_RE = re.compile(r"^[0-9]{6}$")

DEFAULT_LOGCAT_KEYWORDS = (
    "tauri/console",
    "androidruntime",
    "fatal",
    "exception",
    "referenceerror",
    "typeerror",
    "error",
)
MAX_GREP_LEN = 256


def build_safe_env(config: dict[str, Any] | None = None) -> dict[str, str]:
    env: dict[str, str] = {}
    for key in SAFE_ENV_KEYS:
        val = os.environ.get(key)
        if val is not None:
            env[key] = val
    if config:
        cargo_cache = str(config.get("cargo_target_dir") or "").strip()
        if cargo_cache:
            if "\x00" in cargo_cache or "\n" in cargo_cache or "\r" in cargo_cache:
                raise RuntimeError("Invalid 'cargo_target_dir' in config.")
            expanded = os.path.realpath(os.path.expanduser(cargo_cache))
            if expanded in DISALLOWED_SYSTEM_ROOTS or any(
                expanded.startswith(r + "/") for r in DISALLOWED_SYSTEM_ROOTS if r != "/"
            ):
                raise RuntimeError(f"Refusing system path for cargo_target_dir: {expanded}")
            env["CARGO_TARGET_DIR"] = expanded
    return env


def validate_port(raw_port: Any, default: int | None = None) -> int:
    if raw_port is None or raw_port == "":
        if default is not None:
            return default
        raise RuntimeError("Missing required 'port'.")
    if isinstance(raw_port, bool):
        raise RuntimeError("Invalid 'port': must be an integer between 1 and 65535.")
    try:
        port = int(raw_port)
    except (TypeError, ValueError) as exc:
        raise RuntimeError("Invalid 'port': must be an integer between 1 and 65535.") from exc
    if not (1 <= port <= 65535):
        raise RuntimeError(f"Invalid 'port' ({port}): must be between 1 and 65535.")
    return port


def validate_package_name(raw: str) -> str:
    pkg = raw.strip()
    if not pkg or len(pkg) > 255 or not PACKAGE_NAME_RE.match(pkg):
        raise RuntimeError(f"Invalid Android package_name: '{pkg}'")
    return pkg


def validate_activity(raw: str) -> str:
    act = raw.strip()
    if (
        not act
        or len(act) > 255
        or act.startswith("-")
        or ".." in act
        or not ACTIVITY_RE.match(act)
    ):
        raise RuntimeError(f"Invalid Android activity: '{act}'")
    return act


def validate_serial(raw: str) -> str:
    serial = raw.strip()
    if not serial or serial.startswith("-") or not SERIAL_RE.match(serial):
        raise RuntimeError(f"Invalid ADB serial: '{serial}'")
    return serial


def validate_endpoint(raw: str, field: str = "target") -> str:
    endpoint = raw.strip()
    if not endpoint or len(endpoint) > 265 or endpoint.startswith("-"):
        raise RuntimeError(f"Invalid '{field}': '{endpoint}'")
    if ":" not in endpoint:
        raise RuntimeError(f"Invalid '{field}': expected host:port.")
    host, port_str = endpoint.rsplit(":", 1)
    if not host or host.startswith("-") or not HOST_RE.match(host):
        raise RuntimeError(f"Invalid '{field}' host: '{host}'")
    if not port_str.isdigit():
        raise RuntimeError(f"Invalid '{field}' port: '{port_str}'")
    port = validate_port(int(port_str))
    return f"{host}:{port}"


def validate_pair_code(raw: str) -> str:
    code = raw.strip()
    if not code.isascii() or not PAIR_CODE_RE.fullmatch(code):
        raise RuntimeError("Invalid pairing 'code': must be exactly 6 ASCII digits.")
    return code


def _get_allowed_workspace_root(config: dict[str, Any] | None = None) -> str | None:
    env_root = os.environ.get("METRODECK_ANDROID_ALLOWED_ROOT", "").strip()
    cfg_root = str((config or {}).get("allowed_workspace_root") or "").strip()
    chosen = env_root or cfg_root
    if not chosen:
        return None
    real_root = os.path.realpath(os.path.expanduser(chosen))
    if not os.path.isdir(real_root):
        raise RuntimeError(f"Configured allowed workspace root does not exist: {real_root}")
    return real_root


def _is_system_dir(real_path: str) -> bool:
    if real_path in DISALLOWED_SYSTEM_ROOTS:
        return True
    for sys_root in DISALLOWED_SYSTEM_ROOTS:
        if sys_root != "/" and real_path.startswith(sys_root + "/"):
            return True
    return False


def validate_project_dir(raw: str, config: dict[str, Any] | None = None) -> str:
    p = raw.strip()
    if not p or "\x00" in p or "\n" in p or "\r" in p or p.startswith("-"):
        raise RuntimeError("Valid 'project_dir' is required.")
    path_obj = Path(p)
    if ".." in path_obj.parts:
        raise RuntimeError("Invalid 'project_dir': path traversal ('..') is not allowed.")
    if os.path.islink(p):
        raise RuntimeError("Invalid 'project_dir': symlinks are not allowed.")
    if not os.path.isdir(p):
        raise RuntimeError("Valid 'project_dir' is required.")
    real_dir = os.path.realpath(p)
    if _is_system_dir(real_dir):
        raise RuntimeError(f"Refusing system directory for 'project_dir': {real_dir}")
    allowed_root = _get_allowed_workspace_root(config)
    if allowed_root:
        if os.path.commonpath([allowed_root, real_dir]) != allowed_root:
            raise RuntimeError(
                f"Refusing 'project_dir' outside allowed workspace root ({allowed_root})."
            )
    else:
        home_real = os.path.realpath(os.path.expanduser("~"))
        cwd_real = os.path.realpath(os.getcwd())
        in_home = os.path.commonpath([home_real, real_dir]) == home_real and real_dir != home_real
        in_cwd = os.path.commonpath([cwd_real, real_dir]) == cwd_real
        if not (in_home or in_cwd):
            raise RuntimeError(
                "Refusing 'project_dir' outside home/workspace directory. Set METRODECK_ANDROID_ALLOWED_ROOT to configure an explicit root."
            )
    return real_dir


def validate_apk_path(raw: str, config: dict[str, Any] | None = None) -> str:
    p = raw.strip()
    if not p or "\x00" in p or "\n" in p or "\r" in p or p.startswith("-"):
        raise RuntimeError(f"Invalid 'apk_path': '{p}'")
    if ".." in Path(p).parts:
        raise RuntimeError("Invalid 'apk_path': path traversal ('..') is not allowed.")
    if not p.lower().endswith(".apk"):
        raise RuntimeError("Invalid 'apk_path': file must end with '.apk'.")
    if os.path.islink(p):
        raise RuntimeError("Invalid 'apk_path': symlinks are not allowed.")
    try:
        st = os.lstat(p)
    except OSError as exc:
        raise RuntimeError(f"APK file does not exist: {p}") from exc
    if not stat.S_ISREG(st.st_mode):
        raise RuntimeError(f"APK path is not a regular file: {p}")
    real_apk = os.path.realpath(p)
    if _is_system_dir(real_apk):
        raise RuntimeError(f"Refusing APK in system directory: {real_apk}")
    allowed_root = _get_allowed_workspace_root(config)
    if allowed_root:
        if os.path.commonpath([allowed_root, real_apk]) != allowed_root:
            raise RuntimeError(
                f"Refusing 'apk_path' outside allowed workspace root ({allowed_root})."
            )
    else:
        home_real = os.path.realpath(os.path.expanduser("~"))
        cwd_real = os.path.realpath(os.getcwd())
        in_home = os.path.commonpath([home_real, real_apk]) == home_real and real_apk != home_real
        in_cwd = os.path.commonpath([cwd_real, real_apk]) == cwd_real
        if not (in_home or in_cwd):
            raise RuntimeError(
                "Refusing 'apk_path' outside home/workspace directory. Set METRODECK_ANDROID_ALLOWED_ROOT to configure an explicit root."
            )
    return real_apk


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
        base = os.path.basename(cfg_adb).lower()
        if base not in ("adb", "adb.exe"):
            raise RuntimeError("Invalid 'adb_path': binary name must be 'adb' or 'adb.exe'.")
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

    # Standard Linux/macOS SDK fallback
    candidates.append(os.path.expanduser("~/Android/Sdk/platform-tools/adb"))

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
    stdin_text: str | None = None,
) -> subprocess.CompletedProcess[str]:
    cmd = [adb]
    if serial:
        validated_serial = validate_serial(serial)
        cmd.extend(["-s", validated_serial])
    cmd.extend(args)
    if stdin_text is not None:
        return subprocess.run(
            cmd,
            env=build_safe_env(),
            input=stdin_text,
            capture_output=True,
            text=True,
            timeout=timeout,
        )
    return subprocess.run(
        cmd,
        env=build_safe_env(),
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


def pick_serial(
    adb: str,
    args: dict[str, Any],
    config: dict[str, Any],
    *,
    allow_connect: bool = False,
) -> str:
    raw_explicit = str(args.get("serial") or config.get("default_serial") or "").strip()
    explicit = validate_serial(raw_explicit) if raw_explicit else ""
    devices = [d for d in parse_devices(adb) if d.get("state") == "device"]

    if explicit:
        for d in devices:
            if d["serial"] == explicit:
                return explicit
        # Only attempt auto-connect on explicit mutating actions, never during read-only actions
        if allow_connect and ":" in explicit:
            endpoint = validate_endpoint(explicit, field="serial")
            run_adb(adb, ["connect", endpoint], timeout=15)
            devices = [d for d in parse_devices(adb) if d.get("state") == "device"]
            for d in devices:
                if d["serial"] == endpoint:
                    return endpoint
        raise RuntimeError(
            f"Requested Android device '{explicit}' is not currently online. "
            "Connect it via USB or call android.connect explicitly."
        )

    # Prefer order: USB -> Wi-Fi mDNS -> VPN/TCP
    for transport in ("usb", "wifi_mdns", "tcp_vpn"):
        for d in devices:
            if d.get("transport") == transport:
                return validate_serial(d["serial"])

    # Try auto-connecting to default VPN endpoint only when connect is allowed
    vpn_target = str(config.get("vpn_adb_target") or "").strip()
    if allow_connect and vpn_target:
        endpoint = validate_endpoint(vpn_target, field="vpn_adb_target")
        run_adb(adb, ["connect", endpoint], timeout=15)
        for d in parse_devices(adb):
            if d.get("state") == "device":
                return validate_serial(d["serial"])

    raise RuntimeError(
        "No online Android device found (checked USB, Wi-Fi mDNS, and connected TCP devices). "
        "Connect via USB, enable Wireless Debugging, or call android.connect."
    )


def find_newest_apk(project_dir: str) -> str | None:
    root = Path(project_dir)
    if not root.exists():
        return None
    real_root = os.path.realpath(str(root))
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
            if os.path.islink(match):
                continue
            real_match = os.path.realpath(match)
            if os.path.commonpath([real_root, real_match]) != real_root:
                continue
            p = Path(real_match)
            if p.is_file() and p.name.lower().endswith(".apk"):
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
    pkg = validate_package_name(package_name)
    validated_serial = validate_serial(serial)
    safe_lines = max(1, min(int(lines), 200))

    needle: str | None = None
    if grep_pattern is not None and str(grep_pattern).strip():
        raw_grep = str(grep_pattern)
        if len(raw_grep) > MAX_GREP_LEN:
            raise RuntimeError(
                f"Invalid 'grep' filter: exceeds maximum length of {MAX_GREP_LEN} characters."
            )
        needle = raw_grep.lower()

    pid_res = run_adb(adb, ["shell", "pidof", "--", pkg], serial=validated_serial, timeout=10)
    pid_tokens = pid_res.stdout.strip().split()
    pid = pid_tokens[0] if pid_tokens and pid_tokens[0].isdigit() else ""
    if not pid:
        return {"pid": None, "lines": [], "note": f"Process '{pkg}' not running"}
    log_res = run_adb(adb, ["logcat", "-d", f"--pid={pid}"], serial=validated_serial, timeout=15)
    raw_lines = [ln.rstrip("\r") for ln in log_res.stdout.splitlines() if ln.strip()]
    if needle is not None:
        matched = [ln for ln in raw_lines if needle in ln.lower()]
    else:
        matched = [
            ln
            for ln in raw_lines
            if any(kw in ln.lower() for kw in DEFAULT_LOGCAT_KEYWORDS)
        ]
    return {
        "pid": pid,
        "total_lines": len(raw_lines),
        "matched_count": len(matched),
        "lines": matched[-safe_lines:],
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
    raw_target = str(args.get("target") or config.get("vpn_adb_target") or "").strip()
    if not raw_target:
        mdns = [s for s in parse_mdns(adb) if "_adb-tls-connect._tcp" in s.get("service", "")]
        if mdns:
            raw_target = mdns[0]["address"]
    if not raw_target:
        raise RuntimeError("Missing 'target' (e.g. '100.x.y.z:5555' or '192.168.1.50:32987').")
    target = validate_endpoint(raw_target, field="target")
    res = run_adb(adb, ["connect", target], timeout=20)
    return {
        "target": target,
        "ok": res.returncode == 0 and "connected" in (res.stdout + res.stderr).lower(),
        "output": (res.stdout + res.stderr).strip(),
        "devices": parse_devices(adb),
    }


def action_pair_wifi(adb: str, args: dict[str, Any]) -> dict[str, Any]:
    raw_address = str(args.get("address") or "").strip()
    raw_code = str(args.get("code") or "").strip()
    if not raw_address or not raw_code:
        raise RuntimeError("Both 'address' (IP:port) and 6-digit 'code' are required.")
    address = validate_endpoint(raw_address, field="address")
    code = validate_pair_code(raw_code)
    # Pass the 6-digit pairing code over stdin rather than process argv so it is not exposed in ps/procfs.
    res = run_adb(adb, ["pair", address], timeout=25, stdin_text=f"{code}\n")
    out = (res.stdout + res.stderr).strip()
    return {
        "address": address,
        "ok": res.returncode == 0 and "successfully paired" in out.lower(),
        "output": out,
        "devices": parse_devices(adb),
    }


def action_enable_tcpip(adb: str, args: dict[str, Any], config: dict[str, Any]) -> dict[str, Any]:
    port = validate_port(args.get("port"), default=5555)
    serial = pick_serial(adb, args, config, allow_connect=False)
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
    raw_apk_path = str(args.get("apk_path") or "").strip()
    raw_project_dir = str(args.get("project_dir") or "").strip()
    if not raw_apk_path and raw_project_dir:
        validated_project_dir = validate_project_dir(raw_project_dir, config)
        raw_apk_path = find_newest_apk(validated_project_dir) or ""
    if not raw_apk_path:
        raise RuntimeError(
            "No APK found. Pass 'apk_path' or 'project_dir' containing an Android build output."
        )
    apk_path = validate_apk_path(raw_apk_path, config)

    serial = pick_serial(adb, args, config, allow_connect=True)
    apk_for_adb = to_windows_path_if_needed(apk_path, is_win_adb)
    install_res = run_adb(adb, ["install", "-r", apk_for_adb], serial=serial, timeout=180)
    install_out = (install_res.stdout + install_res.stderr).strip()
    if install_res.returncode != 0 or "success" not in install_out.lower():
        raise RuntimeError(f"adb install failed on {serial}: {install_out}")

    raw_package = str(args.get("package_name") or config.get("default_package") or "").strip()
    raw_activity = str(args.get("activity") or config.get("default_activity") or ".MainActivity").strip()
    launch_info: dict[str, Any] | None = None
    logs_info: dict[str, Any] | None = None

    if raw_package:
        package_name = validate_package_name(raw_package)
        activity = validate_activity(raw_activity)
        time.sleep(1.0)
        run_adb(adb, ["logcat", "-c"], serial=serial, timeout=10)
        component = activity if "/" in activity else f"{package_name}/{activity}"
        start_res = run_adb(
            adb,
            ["shell", "am", "start", "-W", "-n", shlex.quote(component)],
            serial=serial,
            timeout=25,
        )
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


def resolve_safe_build_invocation(
    project_dir: str, requested_build: str | None
) -> tuple[list[str], str, str]:
    """Resolve an allowlisted, non-shell build invocation inside `project_dir`."""
    req = (requested_build or "").strip()

    def _check_regular_inside(base_dir: str, rel_path: str) -> str:
        candidate = os.path.join(base_dir, rel_path)
        if os.path.islink(candidate):
            raise RuntimeError(f"Refusing symlinked build script: {rel_path}")
        if not os.path.isfile(candidate):
            raise RuntimeError(f"Expected build script not found: {candidate}")
        real_cand = os.path.realpath(candidate)
        if os.path.commonpath([project_dir, real_cand]) != project_dir:
            raise RuntimeError(f"Build script escapes project_dir: {rel_path}")
        return real_cand

    if req:
        # Strict allowlist: never allow arbitrary shell commands
        if req in ("scripts/android-build.sh", "bash scripts/android-build.sh"):
            if os.path.isfile(os.path.join(project_dir, "scripts", "android-build.sh")):
                script = _check_regular_inside(project_dir, os.path.join("scripts", "android-build.sh"))
                return ["bash", script], project_dir, "scripts/android-build.sh"
            ui_dir = os.path.join(project_dir, "ui")
            if os.path.isdir(ui_dir) and not os.path.islink(ui_dir):
                script = _check_regular_inside(ui_dir, os.path.join("scripts", "android-build.sh"))
                return ["bash", script], os.path.realpath(ui_dir), "scripts/android-build.sh"
            raise RuntimeError("Allowlisted 'scripts/android-build.sh' not found in project_dir.")
        if req in ("./gradlew assembleDebug", "./gradlew assembleRelease"):
            task = req.split()[1]
            if os.path.isfile(os.path.join(project_dir, "gradlew")):
                gradlew = _check_regular_inside(project_dir, "gradlew")
                return [gradlew, task], project_dir, req
            android_dir = os.path.join(project_dir, "android")
            if os.path.isdir(android_dir) and not os.path.islink(android_dir):
                gradlew = _check_regular_inside(android_dir, "gradlew")
                return [gradlew, task], os.path.realpath(android_dir), req
            raise RuntimeError(f"Allowlisted '{req}' requested, but gradlew not found in project_dir.")
        raise RuntimeError(
            "Arbitrary 'build_command' is not permitted. Supported allowlisted builds: "
            "'scripts/android-build.sh', './gradlew assembleDebug', './gradlew assembleRelease'."
        )

    # Auto-detect safe build script within project_dir
    if os.path.isfile(os.path.join(project_dir, "scripts", "android-build.sh")):
        script = _check_regular_inside(project_dir, os.path.join("scripts", "android-build.sh"))
        return ["bash", script], project_dir, "scripts/android-build.sh"
    ui_dir = os.path.join(project_dir, "ui")
    if os.path.isdir(ui_dir) and not os.path.islink(ui_dir) and os.path.isfile(
        os.path.join(ui_dir, "scripts", "android-build.sh")
    ):
        script = _check_regular_inside(ui_dir, os.path.join("scripts", "android-build.sh"))
        return ["bash", script], os.path.realpath(ui_dir), "scripts/android-build.sh"
    if os.path.isfile(os.path.join(project_dir, "gradlew")):
        gradlew = _check_regular_inside(project_dir, "gradlew")
        return [gradlew, "assembleDebug"], project_dir, "./gradlew assembleDebug"
    android_dir = os.path.join(project_dir, "android")
    if os.path.isdir(android_dir) and not os.path.islink(android_dir) and os.path.isfile(
        os.path.join(android_dir, "gradlew")
    ):
        gradlew = _check_regular_inside(android_dir, "gradlew")
        return [gradlew, "assembleDebug"], os.path.realpath(android_dir), "./gradlew assembleDebug"
    raise RuntimeError(
        "Could not auto-detect an allowlisted build script (scripts/android-build.sh or gradlew) inside project_dir."
    )


def action_build_and_deploy(
    adb: str, is_win_adb: bool, args: dict[str, Any], config: dict[str, Any]
) -> dict[str, Any]:
    project_dir = validate_project_dir(str(args.get("project_dir") or ""), config)
    requested_build = str(args.get("build_command") or "").strip() or None
    argv, cwd, build_label = resolve_safe_build_invocation(project_dir, requested_build)

    env = build_safe_env(config)
    timeout_secs = max(1, min(int(config.get("timeout_secs") or 300), 600))

    t0 = time.time()
    build_res = subprocess.run(
        argv,
        cwd=cwd,
        env=env,
        stdin=subprocess.DEVNULL,
        capture_output=True,
        text=True,
        timeout=timeout_secs,
    )
    elapsed_sec = round(time.time() - t0, 1)
    combined = (build_res.stdout + "\n" + build_res.stderr).strip()
    tail = "\n".join(combined.splitlines()[-25:])
    if build_res.returncode != 0:
        raise RuntimeError(f"Build failed ({elapsed_sec}s, exit {build_res.returncode}):\n{tail}")

    deploy_args = dict(args)
    deploy_args["project_dir"] = cwd
    deploy_result = action_deploy_apk(adb, is_win_adb, deploy_args, config)
    return {
        "ok": True,
        "build_command": build_label,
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
            raw_pkg = str(args.get("package_name") or config.get("default_package") or "").strip()
            if not raw_pkg:
                raise RuntimeError("Missing 'package_name' for android.logcat.")
            pkg = validate_package_name(raw_pkg)
            serial = pick_serial(adb, args, config, allow_connect=False)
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
