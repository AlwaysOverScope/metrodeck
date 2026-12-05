#!/usr/bin/env bash
# Builds metrodeck-daemon and places it where Tauri's `externalBin` expects it
# (ui/src-tauri/binaries/metrodeck-daemon-<target-triple>[.exe]). The macOS app and the
# Linux .deb/AppImage bundle it as a sidecar; the Windows installer embeds it as a payload.
# Run from anywhere; requires a Rust toolchain. Usage: prepare-daemon-sidecar.sh [triple]
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
TRIPLE="${1:-$(rustc -vV | sed -n 's/^host: //p')}"
OUT_DIR="${ROOT}/ui/src-tauri/binaries"

cargo build --release --manifest-path "${ROOT}/Cargo.toml" \
  -p metrodeck-server --bin metrodeck-daemon --target "${TRIPLE}"

EXT=""
[[ "${TRIPLE}" == *windows* ]] && EXT=".exe"

mkdir -p "${OUT_DIR}"
cp "${ROOT}/target/${TRIPLE}/release/metrodeck-daemon${EXT}" "${OUT_DIR}/metrodeck-daemon-${TRIPLE}${EXT}"
chmod +x "${OUT_DIR}/metrodeck-daemon-${TRIPLE}${EXT}"
"${OUT_DIR}/metrodeck-daemon-${TRIPLE}${EXT}" --version
