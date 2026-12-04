#!/usr/bin/env bash
set -euo pipefail

# Unified SemVer bump script for MetroDeck (Rust Core + Tools Workspace + Vue 3 / Tauri v2 UI + Site).
# Usage:
#   ./scripts/bump-version.sh patch|minor|major|beta|<X.Y.Z[-pre]> [--tag] [--dry-run]

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
if [ -n "${AE_UI_DIR:-}" ]; then
  UI_DIR="$AE_UI_DIR"
elif [ -n "${AE_DASHBOARD_DIR:-}" ]; then
  UI_DIR="$AE_DASHBOARD_DIR"
elif [ -d "$ROOT_DIR/ui" ]; then
  UI_DIR="$ROOT_DIR/ui"
else
  UI_DIR="$(cd "$ROOT_DIR/../.." 2>/dev/null && pwd)/auto-entity-dashboards/main"
fi
SITE_DIR="$ROOT_DIR/site"

BUMP="${1:-}"
shift || true
DO_TAG=0
DRY_RUN=0

for arg in "$@"; do
  case "$arg" in
    --tag) DO_TAG=1 ;;
    --dry-run) DRY_RUN=1 ;;
    *) echo "Unknown flag: $arg" >&2; exit 1 ;;
  esac
done

if [ -z "$BUMP" ]; then
  echo "Usage: $0 <patch|minor|major|beta|X.Y.Z[-pre]> [--tag] [--dry-run]" >&2
  exit 1
fi

CARGO_TOML="$ROOT_DIR/Cargo.toml"
CURRENT="$(awk -F'"' '/^\[workspace\.package\]/{in_sec=1;next} /^\[/{in_sec=0} in_sec && /^version *=/{print $2; exit}' "$CARGO_TOML")"

if [ -z "$CURRENT" ]; then
  echo "Could not read [workspace.package].version from $CARGO_TOML" >&2
  exit 1
fi

# Strip optional prerelease suffix to parse numeric core
CORE="${CURRENT%%-*}"
IFS='.' read -r MAJOR MINOR PATCH <<< "$CORE"

case "$BUMP" in
  patch)
    NEXT="${MAJOR}.${MINOR}.$((PATCH + 1))"
    ;;
  minor)
    NEXT="${MAJOR}.$((MINOR + 1)).0"
    ;;
  major)
    NEXT="$((MAJOR + 1)).0.0"
    ;;
  beta)
    if [[ "$CURRENT" == *"-beta."* ]]; then
      BETA_NUM="${CURRENT##*-beta.}"
      NEXT="${CORE}-beta.$((BETA_NUM + 1))"
    else
      NEXT="${MAJOR}.${MINOR}.$((PATCH + 1))-beta.1"
    fi
    ;;
  *)
    if [[ ! "$BUMP" =~ ^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?$ ]]; then
      echo "Invalid SemVer: '$BUMP'" >&2
      exit 1
    fi
    NEXT="$BUMP"
    ;;
esac

echo "MetroDeck version bump: v${CURRENT} -> v${NEXT}"
[ "$DRY_RUN" = "1" ] && echo "(dry-run mode — no files modified)"

update_file() {
  local file="$1"
  local python_expr="$2"
  if [ ! -f "$file" ]; then
    return 0
  fi
  echo "  -> $file"
  if [ "$DRY_RUN" = "0" ]; then
    python3 - "$file" "$CURRENT" "$NEXT" "$python_expr" <<'PY'
import re, sys, pathlib
path, cur, nxt, mode = sys.argv[1], sys.argv[2], sys.argv[3], sys.argv[4]
text = pathlib.Path(path).read_text(encoding="utf-8")
if mode == "cargo_workspace":
    text = re.sub(
        r'(\[workspace\.package\][\s\S]*?^version\s*=\s*")[^"]+(")',
        lambda m: m.group(1) + nxt + m.group(2),
        text,
        count=1,
        flags=re.MULTILINE,
    )
elif mode == "cargo_pkg":
    text = re.sub(
        r'(\[package\][\s\S]*?^version\s*=\s*")[^"]+(")',
        lambda m: m.group(1) + nxt + m.group(2),
        text,
        count=1,
        flags=re.MULTILINE,
    )
elif mode == "json":
    text = re.sub(
        r'("version"\s*:\s*")[^"]+(")',
        lambda m: m.group(1) + nxt + m.group(2),
        text,
        count=1,
    )
pathlib.Path(path).write_text(text, encoding="utf-8")
PY
  fi
}

update_file "$CARGO_TOML" "cargo_workspace"
if [ -d "$UI_DIR" ]; then
  update_file "$UI_DIR/package.json" "json"
  update_file "$UI_DIR/src-tauri/tauri.conf.json" "json"
  update_file "$UI_DIR/src-tauri/Cargo.toml" "cargo_pkg"
  update_file "$UI_DIR/win-installer/Cargo.toml" "cargo_pkg"
else
  echo "  (UI directory not found at $UI_DIR — skipping UI manifests)"
fi
if [ -f "$SITE_DIR/package.json" ]; then
  update_file "$SITE_DIR/package.json" "json"
fi

CHANGELOG="$ROOT_DIR/CHANGELOG.md"
TODAY="$(date -u +%Y-%m-%d)"
if [ "$DRY_RUN" = "0" ]; then
  if [ ! -f "$CHANGELOG" ]; then
    printf '# Changelog\n\n## [v%s] - %s\n\n- Release v%s\n' "$NEXT" "$TODAY" "$NEXT" > "$CHANGELOG"
  elif ! grep -q "## \[v${NEXT}\]" "$CHANGELOG"; then
    python3 - "$CHANGELOG" "$NEXT" "$TODAY" <<'PY'
import sys, pathlib
path, nxt, today = sys.argv[1], sys.argv[2], sys.argv[3]
text = pathlib.Path(path).read_text(encoding="utf-8")
entry = f"## [v{nxt}] - {today}\n\n- Release v{nxt}\n\n"
if text.startswith("# Changelog"):
    lines = text.splitlines(True)
    out = lines[0] + "\n" + entry + "".join(lines[1:]).lstrip("\n")
else:
    out = "# Changelog\n\n" + entry + text
pathlib.Path(path).write_text(out, encoding="utf-8")
PY
  fi
  echo "  -> $CHANGELOG"
fi

if [ "$DO_TAG" = "1" ] && [ "$DRY_RUN" = "0" ]; then
  git -C "$ROOT_DIR" tag -a "v${NEXT}" -m "MetroDeck v${NEXT}"
  echo "Created git tag v${NEXT} in $ROOT_DIR"
  if [[ "$UI_DIR" != "$ROOT_DIR"* ]] && { [ -d "$UI_DIR/.git" ] || [ -f "$UI_DIR/.git" ]; }; then
    git -C "$UI_DIR" tag -a "v${NEXT}" -m "MetroDeck UI v${NEXT}"
    echo "Created git tag v${NEXT} in $UI_DIR"
  fi
fi

echo "Done! Next: rebuild binaries ('cargo build --bin metrodeck-daemon --bin metrodeck --bin mdt') & UI ('npm --prefix ui run build')."
