#!/usr/bin/env bash
set -euo pipefail

# Strict monorepo version consistency verifier.
# Fails non-zero (with GitHub Actions ::error:: annotations) if ANY manifest or lockfile
# disagrees with Cargo.toml's [workspace.package].version (or an optional expected version arg).
#
# Usage:
#   bash scripts/check-version-consistency.sh [expected-version]

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
EXPECTED="${1:-}"
EXPECTED="${EXPECTED#v}"

python3 - "$ROOT_DIR" "$EXPECTED" <<'PY'
import json
import pathlib
import re
import sys

root = pathlib.Path(sys.argv[1])
expected_arg = sys.argv[2].strip()
errors = []

def emit_error(rel_path: str, msg: str):
    errors.append((rel_path, msg))
    print(f"::error file={rel_path}::{msg}", file=sys.stderr)

def read_cargo_version(rel_path: str, section: str) -> str | None:
    p = root / rel_path
    if not p.is_file():
        emit_error(rel_path, f"Missing required manifest {rel_path}")
        return None
    text = p.read_text(encoding="utf-8")
    m = re.search(
        rf'^\[{re.escape(section)}\][\s\S]*?^version\s*=\s*"([^"]+)"',
        text,
        flags=re.MULTILINE,
    )
    if not m:
        emit_error(rel_path, f"Could not parse [{section}].version in {rel_path}")
        return None
    return m.group(1)

def read_json_version(rel_path: str) -> str | None:
    p = root / rel_path
    if not p.is_file():
        emit_error(rel_path, f"Missing required manifest {rel_path}")
        return None
    data = json.loads(p.read_text(encoding="utf-8"))
    ver = data.get("version")
    if not isinstance(ver, str) or not ver.strip():
        emit_error(rel_path, f"Missing top-level 'version' in {rel_path}")
        return None
    return ver.strip()

def check_npm_lock(rel_path: str, expected: str):
    p = root / rel_path
    if not p.is_file():
        return
    data = json.loads(p.read_text(encoding="utf-8"))
    top = data.get("version")
    if top != expected:
        emit_error(
            rel_path,
            f"Top-level version '{top}' disagrees with Cargo.toml '{expected}'. Run scripts/bump-version.sh {expected}.",
        )
    root_pkg = (data.get("packages") or {}).get("")
    if isinstance(root_pkg, dict) and root_pkg.get("version") != expected:
        emit_error(
            rel_path,
            f"packages[''].version '{root_pkg.get('version')}' disagrees with Cargo.toml '{expected}'. Run scripts/bump-version.sh {expected}.",
        )

def check_cargo_lock(rel_path: str, pkg_names: list[str], expected: str):
    p = root / rel_path
    if not p.is_file():
        return
    text = p.read_text(encoding="utf-8")
    blocks = re.split(r'(?=^\[\[package\]\])', text, flags=re.MULTILINE)
    found = {}
    for block in blocks:
        if not block.startswith("[[package]]"):
            continue
        nm = re.search(r'^name\s*=\s*"([^"]+)"', block, flags=re.MULTILINE)
        vm = re.search(r'^version\s*=\s*"([^"]+)"', block, flags=re.MULTILINE)
        if nm and vm and nm.group(1) in pkg_names:
            found[nm.group(1)] = vm.group(1)
    for pkg in pkg_names:
        ver = found.get(pkg)
        if ver != expected:
            emit_error(
                rel_path,
                f"Lockfile package '{pkg}' has version '{ver}' (expected '{expected}'). Run scripts/bump-version.sh {expected}.",
            )

cur = read_cargo_version("Cargo.toml", "workspace.package")
if not cur:
    sys.exit(1)

if not re.match(r"^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?$", cur):
    emit_error("Cargo.toml", f"Invalid SemVer '{cur}' in Cargo.toml")

target = expected_arg or cur
if expected_arg and cur != expected_arg:
    emit_error("Cargo.toml", f"Cargo.toml version '{cur}' does not match expected '{expected_arg}'")

manifest_checks = [
    ("ui/src-tauri/Cargo.toml", read_cargo_version("ui/src-tauri/Cargo.toml", "package")),
    ("ui/win-installer/Cargo.toml", read_cargo_version("ui/win-installer/Cargo.toml", "package")),
    ("ui/package.json", read_json_version("ui/package.json")),
    ("ui/src-tauri/tauri.conf.json", read_json_version("ui/src-tauri/tauri.conf.json")),
    ("site/package.json", read_json_version("site/package.json")),
]

for rel_path, ver in manifest_checks:
    if ver is not None and ver != target:
        emit_error(
            rel_path,
            f"version '{ver}' disagrees with '{target}'. Fix all manifests (scripts/bump-version.sh {target}).",
        )

workspace_crates = [
    "metrodeck-protocol",
    "metrodeck-vault",
    "metrodeck-store",
    "metrodeck-policy",
    "metrodeck-host",
    "metrodeck-tools-bridge",
    "metrodeck-clawtree",
    "metrodeck-pty",
    "metrodeck-server",
    "metrodeck-cli",
    "mdt-sdk",
    "mdt-invoice",
    "mdt-stt",
    "mdt-ups-collector",
    "mdt-cli",
]
check_cargo_lock("Cargo.lock", workspace_crates, target)
check_cargo_lock("ui/src-tauri/Cargo.lock", ["metrodeck-app"], target)
check_cargo_lock("ui/win-installer/Cargo.lock", ["metrodeck-win-installer"], target)
check_npm_lock("ui/package-lock.json", target)
check_npm_lock("site/package-lock.json", target)

# Optional Android generated files (checked whenever present in the tree)
tauri_props = root / "ui/src-tauri/gen/android/app/tauri.properties"
if tauri_props.is_file():
    m = re.search(r"^tauri\.android\.versionName\s*=\s*(.+)$", tauri_props.read_text(encoding="utf-8"), flags=re.MULTILINE)
    if not m or m.group(1).strip() != target:
        emit_error(
            "ui/src-tauri/gen/android/app/tauri.properties",
            f"tauri.android.versionName '{m.group(1).strip() if m else 'missing'}' disagrees with '{target}'",
        )

if errors:
    print(f"Version consistency check FAILED ({len(errors)} mismatch(es)) against v{target}.", file=sys.stderr)
    sys.exit(1)

print(f"Version consistency OK: all manifests & lockfiles match v{target}")
PY
