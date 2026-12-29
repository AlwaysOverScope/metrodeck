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
PROFILE="${PROFILE:-release}"
SKIP_TESTS="${SKIP_TESTS:-0}"

cd "$ROOT_DIR"

if [[ "$SKIP_TESTS" != "1" ]]; then
  echo "==> [1/5] Running Rust workspace unit tests..."
  cargo test -p metrodeck-pty -- --test-threads=1
  cargo test -p metrodeck-server --lib
fi

echo "==> [2/5] Building daemon & metrodeck-pty binaries ($PROFILE)..."
if [[ "$PROFILE" == "release" ]]; then
  cargo build --release --bin metrodeck-daemon --bin metrodeck-pty
  NEW_BIN="$ROOT_DIR/target/release/metrodeck-daemon"
  NEW_PTY_BIN="$ROOT_DIR/target/release/metrodeck-pty"
else
  cargo build --bin metrodeck-daemon --bin metrodeck-pty
  NEW_BIN="$ROOT_DIR/target/debug/metrodeck-daemon"
  NEW_PTY_BIN="$ROOT_DIR/target/debug/metrodeck-pty"
fi

if [[ ! -x "$NEW_BIN" ]]; then
  echo "ERROR: Built binary not found at $NEW_BIN" >&2
  exit 1
fi
if [[ ! -x "$NEW_PTY_BIN" ]]; then
  echo "ERROR: Built PTY sidecar binary not found at $NEW_PTY_BIN" >&2
  exit 1
fi

SMOKE_PORT="${SMOKE_PORT:-18429}"
echo "==> [3/5] Staging smoke test on ephemeral port ${SMOKE_PORT}..."
SMOKE_DIR="$(mktemp -d "${TMPDIR:-/tmp}/mdt-smoke-XXXXXX")"
chmod 700 "$SMOKE_DIR"
SMOKE_DB="${SMOKE_DIR}/smoke.db"
SMOKE_LOG="${SMOKE_DIR}/smoke.log"
"$NEW_BIN" --bind "127.0.0.1:${SMOKE_PORT}" --db "$SMOKE_DB" >"$SMOKE_LOG" 2>&1 &
SMOKE_PID=$!
cleanup_smoke() {
  kill "$SMOKE_PID" 2>/dev/null || true
  wait "$SMOKE_PID" 2>/dev/null || true
  rm -rf "$SMOKE_DIR"
}
trap cleanup_smoke EXIT

smoke_pid_owns_port() {
  if ! kill -0 "$SMOKE_PID" 2>/dev/null; then
    return 1
  fi
  if command -v ss >/dev/null 2>&1; then
    ss -ltnp 2>/dev/null | grep -E "127\.0\.0\.1:${SMOKE_PORT}[[:space:]]" | grep -q "pid=${SMOKE_PID},"
    return $?
  elif command -v lsof >/dev/null 2>&1; then
    lsof -nP -iTCP:"${SMOKE_PORT}" -sTCP:LISTEN -a -p "$SMOKE_PID" >/dev/null 2>&1
    return $?
  fi
  # Fallback: ensure the smoke process itself is still alive
  kill -0 "$SMOKE_PID" 2>/dev/null
}

SMOKE_OK=0
for _ in $(seq 1 30); do
  if ! kill -0 "$SMOKE_PID" 2>/dev/null; then
    break
  fi
  if smoke_pid_owns_port && \
     (curl -fsS "http://127.0.0.1:${SMOKE_PORT}/healthz" >/dev/null 2>&1 || curl -fsS "http://127.0.0.1:${SMOKE_PORT}/health" >/dev/null 2>&1); then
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
LIVE_DIR="$(dirname "$LIVE_BIN")"
LIVE_NAME="$(basename "$LIVE_BIN")"
mkdir -p "$LIVE_DIR"
if [[ -L "$LIVE_BIN" || -L "${LIVE_BIN}.new" || -L "${LIVE_BIN}.prev" || -L "${LIVE_BIN}.rollback" ]]; then
  echo "ERROR: Refusing atomic swap because target or staging path is a symlink ($LIVE_BIN)." >&2
  exit 1
fi
STAGED_NEW="$(mktemp "${LIVE_DIR}/.${LIVE_NAME}.new.XXXXXX")"
chmod 755 "$STAGED_NEW"
cp -f "$NEW_BIN" "$STAGED_NEW"
chmod +x "$STAGED_NEW"
if [[ -f "$LIVE_BIN" ]]; then
  STAGED_PREV="$(mktemp "${LIVE_DIR}/.${LIVE_NAME}.prev.XXXXXX")"
  cp -f "$LIVE_BIN" "$STAGED_PREV"
  chmod +x "$STAGED_PREV"
  mv -f "$STAGED_PREV" "${LIVE_BIN}.prev"
fi
mv -f "$STAGED_NEW" "$LIVE_BIN"

# Atomically install sibling `metrodeck-pty` binary WITHOUT killing any running sidecar
# so live persistent PTY sessions survive daemon deploys untouched.
LIVE_PTY_BIN="${LIVE_DIR}/metrodeck-pty"
if [[ ! -L "$LIVE_PTY_BIN" && ! -L "${LIVE_PTY_BIN}.prev" ]]; then
  STAGED_PTY_NEW="$(mktemp "${LIVE_DIR}/.metrodeck-pty.new.XXXXXX")"
  chmod 755 "$STAGED_PTY_NEW"
  cp -f "$NEW_PTY_BIN" "$STAGED_PTY_NEW"
  chmod +x "$STAGED_PTY_NEW"
  if [[ -f "$LIVE_PTY_BIN" ]]; then
    STAGED_PTY_PREV="$(mktemp "${LIVE_DIR}/.metrodeck-pty.prev.XXXXXX")"
    cp -f "$LIVE_PTY_BIN" "$STAGED_PTY_PREV"
    chmod +x "$STAGED_PTY_PREV"
    mv -f "$STAGED_PTY_PREV" "${LIVE_PTY_BIN}.prev"
  fi
  mv -f "$STAGED_PTY_NEW" "$LIVE_PTY_BIN"
  echo "    Installed sibling PTY sidecar: $LIVE_PTY_BIN (running sidecar preserved)"
fi

# Ensure systemd does not stall daemon restarts for 90s waiting on detached tmux/docker/agent
# child processes in the service cgroup (KillMode=process + TimeoutStopSec=10s).
if systemctl --user cat "$SERVICE_NAME" >/dev/null 2>&1; then
  DROPIN_DIR="${XDG_CONFIG_HOME:-${HOME}/.config}/systemd/user/${SERVICE_NAME}.d"
  DROPIN_FILE="${DROPIN_DIR}/10-metrodeck-fast-stop.conf"
  DROPIN_CONTENT="$(cat <<'EOF'
# Managed by MetroDeck safe-deploy-homelab.sh:
# Keep detached tmux/docker/agent children alive across restarts and avoid 90s stop-sigterm hangs.
[Service]
KillMode=process
TimeoutStopSec=10s
EOF
)"
  mkdir -p "$DROPIN_DIR"
  if [[ ! -f "$DROPIN_FILE" ]] || [[ "$(cat "$DROPIN_FILE" 2>/dev/null || true)" != "$DROPIN_CONTENT" ]]; then
    printf '%s\n' "$DROPIN_CONTENT" > "$DROPIN_FILE"
    systemctl --user daemon-reload
    echo "    Installed systemd fast-stop drop-in: $DROPIN_FILE"
  fi
fi

systemctl --user restart "$SERVICE_NAME"

echo "==> [5/5] Verifying live daemon health..."
# Detect whether the live systemd unit runs with native PQ TLS 1.3 enabled so the health probe
# uses https://127.0.0.1:8420 when TLS is active (honoring explicit HEALTH_SCHEME if set).
LIVE_SCHEME="${HEALTH_SCHEME:-}"
if [[ -z "$LIVE_SCHEME" ]]; then
  UNIT_ENV="$(systemctl --user show -p Environment -p ExecStart --value "$SERVICE_NAME" 2>/dev/null || true)"
  if echo "$UNIT_ENV" | grep -qE '(METRODECK_TLS_CERT|--tls-cert)'; then
    LIVE_SCHEME="https"
  else
    LIVE_SCHEME="http"
  fi
fi

probe_live_health() {
  local base_http="http://127.0.0.1:8420"
  local base_https="https://127.0.0.1:8420"
  if [[ "$LIVE_SCHEME" == "https" ]]; then
    curl -fsSk "${base_https}/health" 2>/dev/null || curl -fsSk "${base_https}/healthz" 2>/dev/null || true
  else
    curl -fsS "${base_http}/health" 2>/dev/null || curl -fsS "${base_http}/healthz" 2>/dev/null || \
      curl -fsSk "${base_https}/health" 2>/dev/null || curl -fsSk "${base_https}/healthz" 2>/dev/null || true
  fi
}

LIVE_OK=0
LIVE_HEALTH=""
for _ in $(seq 1 40); do
  if systemctl --user is-active --quiet "$SERVICE_NAME"; then
    LIVE_HEALTH="$(probe_live_health)"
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
  if [[ -f "${LIVE_BIN}.prev" && ! -L "${LIVE_BIN}.prev" && ! -L "${LIVE_BIN}.rollback" ]]; then
    STAGED_ROLLBACK="$(mktemp "${LIVE_DIR}/.${LIVE_NAME}.rollback.XXXXXX")"
    cp -f "${LIVE_BIN}.prev" "$STAGED_ROLLBACK"
    chmod +x "$STAGED_ROLLBACK"
    mv -f "$STAGED_ROLLBACK" "$LIVE_BIN"
    systemctl --user restart "$SERVICE_NAME"
  fi
  exit 1
fi

echo "==> Deploy verified healthy: $LIVE_BIN ($SERVICE_NAME active)"
