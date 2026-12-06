#!/usr/bin/env bash
set -euo pipefail

# Safe atomic self-hosting deploy for MetroDeck daemon on homelab.
# Runs a staging smoke check on an ephemeral port + temp DB before replacing the live binary,
# backs up the current live binary to `.prev`, restarts systemd, verifies `/healthz`,
# and automatically rolls back to `.prev` if anything fails.

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
SERVICE_NAME="${SERVICE_NAME:-ae-daemon.service}"
if [[ -z "${LIVE_BIN:-}" ]]; then
  SYSTEMD_EXEC="$(systemctl --user show -p ExecStart --value "$SERVICE_NAME" 2>/dev/null | sed -n 's/.*path=\([^ ;]*\).*/\1/p' | head -n 1 || true)"
  if [[ -n "$SYSTEMD_EXEC" ]]; then
    LIVE_BIN="$SYSTEMD_EXEC"
  else
    LIVE_BIN="$(command -v metrodeck-daemon 2>/dev/null || command -v ae-daemon 2>/dev/null || echo "${HOME}/.local/bin/metrodeck-daemon")"
  fi
fi
PROFILE="${PROFILE:-debug}"
SKIP_TESTS="${SKIP_TESTS:-0}"

cd "$ROOT_DIR"

if [[ "$SKIP_TESTS" != "1" ]]; then
  echo "==> [1/5] Running Rust workspace unit tests..."
  cargo test -p metrodeck-server --lib
fi

echo "==> [2/5] Building daemon binary ($PROFILE)..."
if [[ "$PROFILE" == "release" ]]; then
  cargo build --release --bin metrodeck-daemon
  NEW_BIN="$ROOT_DIR/target/release/metrodeck-daemon"
else
  cargo build --bin metrodeck-daemon
  NEW_BIN="$ROOT_DIR/target/debug/metrodeck-daemon"
fi

if [[ ! -x "$NEW_BIN" ]]; then
  echo "ERROR: Built binary not found at $NEW_BIN" >&2
  exit 1
fi

echo "==> [3/5] Staging smoke test on ephemeral port 18429..."
SMOKE_DB="$(mktemp /tmp/mdt-smoke-XXXXXX.db)"
SMOKE_LOG="$(mktemp /tmp/mdt-smoke-XXXXXX.log)"
"$NEW_BIN" --bind 127.0.0.1:18429 --db "$SMOKE_DB" >"$SMOKE_LOG" 2>&1 &
SMOKE_PID=$!
cleanup_smoke() {
  kill "$SMOKE_PID" 2>/dev/null || true
  wait "$SMOKE_PID" 2>/dev/null || true
  rm -f "$SMOKE_DB" "${SMOKE_DB}-wal" "${SMOKE_DB}-shm" "$SMOKE_LOG"
}
trap cleanup_smoke EXIT

SMOKE_OK=0
for _ in $(seq 1 30); do
  if curl -fsS http://127.0.0.1:18429/healthz >/dev/null 2>&1 || curl -fsS http://127.0.0.1:18429/health >/dev/null 2>&1; then
    SMOKE_OK=1
    break
  fi
  sleep 0.25
done

if [[ "$SMOKE_OK" != "1" ]]; then
  echo "ERROR: Staging smoke test failed! Refusing to touch live daemon." >&2
  tail -n 30 "$SMOKE_LOG" >&2 || true
  cleanup_smoke
  trap - EXIT
  exit 1
fi
cleanup_smoke
trap - EXIT
echo "    Staging smoke test PASSED."

echo "==> [4/5] Atomic swap with automatic rollback protection..."
mkdir -p "$(dirname "$LIVE_BIN")"
if [[ -L "$LIVE_BIN" || -L "${LIVE_BIN}.new" || -L "${LIVE_BIN}.prev" ]]; then
  echo "ERROR: Refusing atomic swap because target or staging path is a symlink ($LIVE_BIN)." >&2
  exit 1
fi
cp -f "$NEW_BIN" "${LIVE_BIN}.new"
chmod +x "${LIVE_BIN}.new"
if [[ -f "$LIVE_BIN" ]]; then
  cp -f "$LIVE_BIN" "${LIVE_BIN}.prev"
fi
mv -f "${LIVE_BIN}.new" "$LIVE_BIN"
systemctl --user restart "$SERVICE_NAME"

echo "==> [5/5] Verifying live daemon health..."
LIVE_OK=0
LIVE_HEALTH=""
for _ in $(seq 1 40); do
  if systemctl --user is-active --quiet "$SERVICE_NAME"; then
    LIVE_HEALTH="$(curl -fsS http://127.0.0.1:8420/health 2>/dev/null || curl -fsS http://127.0.0.1:8420/healthz 2>/dev/null || true)"
    if [[ -n "$LIVE_HEALTH" ]]; then
      LIVE_OK=1
      break
    fi
  fi
  sleep 0.25
done

# Fail-closed OIDC readiness guard: if the daemon runs in OIDC mode without a configured
# expected audience (`aud`), every remote client would get HTTP 401 — roll back immediately.
if [[ "$LIVE_OK" == "1" ]] && echo "$LIVE_HEALTH" | grep -q '"auth_mode":"oidc"'; then
  if echo "$LIVE_HEALTH" | grep -q '"oidc_audience_configured":false'; then
    echo "ERROR: Live daemon is in auth_mode=oidc with oidc_audience_configured=false! Refusing to leave OIDC broken." >&2
    LIVE_OK=0
  fi
fi

if [[ "$LIVE_OK" != "1" ]]; then
  echo "ERROR: Live daemon failed health check! Rolling back to ${LIVE_BIN}.prev..." >&2
  if [[ -f "${LIVE_BIN}.prev" ]]; then
    cp -f "${LIVE_BIN}.prev" "${LIVE_BIN}.rollback"
    mv -f "${LIVE_BIN}.rollback" "$LIVE_BIN"
    systemctl --user restart "$SERVICE_NAME"
  fi
  exit 1
fi

echo "==> Deploy verified healthy: $LIVE_BIN ($SERVICE_NAME active)"
