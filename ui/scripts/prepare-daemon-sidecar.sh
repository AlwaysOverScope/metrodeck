#!/usr/bin/env bash
# Builds metrodeck-daemon and places it where Tauri's `externalBin` expects it
# (ui/src-tauri/binaries/metrodeck-daemon-<target-triple>), so the macOS app bundle
# ships its own Core daemon. Run from anywhere; requires a Rust toolchain.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
TRIPLE="${1:-$(rustc -vV | sed -n 's/^host: //p')}"
OUT_DIR="${ROOT}/ui/src-tauri/binaries"

cargo build --release --manifest-path "${ROOT}/Cargo.toml" \
  -p metrodeck-server --bin metrodeck-daemon --target "${TRIPLE}"

mkdir -p "${OUT_DIR}"
cp "${ROOT}/target/${TRIPLE}/release/metrodeck-daemon" "${OUT_DIR}/metrodeck-daemon-${TRIPLE}"
chmod +x "${OUT_DIR}/metrodeck-daemon-${TRIPLE}"
"${OUT_DIR}/metrodeck-daemon-${TRIPLE}" --version
