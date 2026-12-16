#!/usr/bin/env bash
set -euo pipefail

# MetroDeck NYC Subway Resilience & Responsiveness SLA Proof Runner.
# Exercises real TCP chaos proxies, real metrodeck-daemon + SQLite WAL, real tmux WebSockets,
# and the production DurableSyncEngine against a real Node chaos HTTP/SSE server.

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT_DIR"

echo "==> [1/2] Rust TCP Chaos Proxy, Subway Durability & Responsiveness SLA Scorecard"
cargo test \
  -p metrodeck-server \
  --test network_sync_regression \
  --test subway_responsiveness_proof \
  -- --nocapture

echo "==> [2/2] Frontend DurableSyncEngine Chaos-Server & Network Sync Proof"
(
  cd "$ROOT_DIR/ui"
  node --experimental-strip-types --test \
    tests/networkSyncRegression.test.ts \
    tests/subwaySyncEngineProof.test.ts \
    tests/endpointFailover.test.ts \
    tests/outboxAmbiguousRetry.test.ts \
    tests/syncReconcile.test.ts \
    tests/syncCursor.test.ts
)

echo "==> All Subway Resilience & Responsiveness SLA Proofs PASSED."
