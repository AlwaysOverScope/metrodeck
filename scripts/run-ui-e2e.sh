#!/usr/bin/env bash
set -euo pipefail

# Re-runnable full-stack UI E2E flow suite (real Chromium + real ephemeral metrodeck-daemon).
# Never touches the production database or live port 8420.

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
TARGET_DIR="${CARGO_TARGET_DIR:-/tmp/metrodeck-target-e2e}"

if [[ -z "${METRODECK_DAEMON_BIN:-}" ]]; then
  if [[ -x "${TARGET_DIR}/debug/metrodeck-daemon" ]]; then
    METRODECK_DAEMON_BIN="${TARGET_DIR}/debug/metrodeck-daemon"
  elif [[ -x "/tmp/metrodeck-target-compat/debug/metrodeck-daemon" ]]; then
    METRODECK_DAEMON_BIN="/tmp/metrodeck-target-compat/debug/metrodeck-daemon"
  else
    echo "==> Building metrodeck-daemon into ${TARGET_DIR}..."
    CARGO_TARGET_DIR="${TARGET_DIR}" cargo build --manifest-path "${ROOT_DIR}/Cargo.toml" -p metrodeck-server --bin metrodeck-daemon
    METRODECK_DAEMON_BIN="${TARGET_DIR}/debug/metrodeck-daemon"
  fi
fi

if [[ "${SKIP_UI_BUILD:-0}" != "1" ]] || [[ ! -f "${ROOT_DIR}/ui/dist/index.html" ]]; then
  echo "==> Building Vue UI bundle (ui/dist)..."
  (cd "${ROOT_DIR}/ui" && npm run build)
fi

export METRODECK_DAEMON_BIN
export METRODECK_UI_DIST="${ROOT_DIR}/ui/dist"

echo "==> Running Playwright E2E UI flows..."
exec python3 "${ROOT_DIR}/ui/tests/e2e/run_ui_flows.py" "$@"
