#!/usr/bin/env bash
# Render ui/src-tauri/icons/dmg/background.html into the HiDPI TIFF that
# bundle.macOS.dmg.background points at (660x420 @1x + 1320x840 @2x).
#
# macOS only (needs Google Chrome and tiffutil). Re-run after editing the HTML
# and commit the resulting background.tiff.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
DIR="${ROOT}/src-tauri/icons/dmg"
SRC="${DIR}/background.html"
OUT="${DIR}/background.tiff"
CHROME="${CHROME:-/Applications/Google Chrome.app/Contents/MacOS/Google Chrome}"
W=660
H=420

TMP="$(mktemp -d)"
trap 'rm -rf "${TMP}"' EXIT

render() {
  local scale="$1" out="$2"
  "${CHROME}" --headless=new --disable-gpu --hide-scrollbars \
    --user-data-dir="${TMP}/profile-${scale}" \
    --force-device-scale-factor="${scale}" \
    --window-size="${W},${H}" \
    --screenshot="${out}" "file://${SRC}" >/dev/null 2>&1
  local pw ph
  pw="$(sips -g pixelWidth "${out}" | awk '/pixelWidth/{print $2}')"
  ph="$(sips -g pixelHeight "${out}" | awk '/pixelHeight/{print $2}')"
  if [[ "${pw}" != "$((W * scale))" || "${ph}" != "$((H * scale))" ]]; then
    echo "unexpected render size ${pw}x${ph} at ${scale}x" >&2
    exit 1
  fi
}

render 1 "${TMP}/background.png"
render 2 "${TMP}/background@2x.png"
# Tag the @2x rep as 144 dpi so tiffutil pairs it as the Retina representation.
sips -s dpiWidth 144 -s dpiHeight 144 "${TMP}/background@2x.png" >/dev/null
tiffutil -cathidpicheck "${TMP}/background.png" "${TMP}/background@2x.png" -out "${OUT}"
tiffutil -info "${OUT}"
