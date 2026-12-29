#!/usr/bin/env bash
set -euo pipefail

# Unified SemVer bump script for MetroDeck (Rust Core + Tools Workspace + Vue 3 / Tauri v2 UI + Site).
# Usage:
#   ./scripts/bump-version.sh patch|minor|major|beta|<X.Y.Z[-pre]> [--tag] [--dry-run] [--notes-file <path>]

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
if [ -n "${METRODECK_UI_DIR:-}" ]; then
  UI_DIR="$METRODECK_UI_DIR"
else
  UI_DIR="$ROOT_DIR/ui"
fi
SITE_DIR="$ROOT_DIR/site"

BUMP="${1:-}"
shift || true
DO_TAG=0
DRY_RUN=0
NOTES_FILE=""

while [ "$#" -gt 0 ]; do
  case "$1" in
    --tag) DO_TAG=1 ;;
    --dry-run) DRY_RUN=1 ;;
    --notes-file)
      shift
      if [ "$#" -eq 0 ]; then
        echo "Missing path after --notes-file" >&2
        exit 1
      fi
      NOTES_FILE="$1"
      ;;
    --notes-file=*)
      NOTES_FILE="${1#--notes-file=}"
      ;;
    *) echo "Unknown flag: $1" >&2; exit 1 ;;
  esac
  shift
done

if [ -z "$BUMP" ]; then
  echo "Usage: $0 <patch|minor|major|beta|X.Y.Z[-pre]> [--tag] [--dry-run] [--notes-file <path>]" >&2
  exit 1
fi
if [ -n "$NOTES_FILE" ] && [ ! -f "$NOTES_FILE" ]; then
  echo "Notes file not found: $NOTES_FILE" >&2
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

if [[ ! "$MAJOR" =~ ^[0-9]+$ || ! "$MINOR" =~ ^[0-9]+$ || ! "$PATCH" =~ ^[0-9]+$ ]]; then
  echo "Invalid numeric SemVer core in $CARGO_TOML: '$CURRENT'" >&2
  exit 1
fi

case "$BUMP" in
  patch)
    NEXT="${MAJOR}.${MINOR}.$((10#$PATCH + 1))"
    ;;
  minor)
    NEXT="${MAJOR}.$((10#$MINOR + 1)).0"
    ;;
  major)
    NEXT="$((10#$MAJOR + 1)).0.0"
    ;;
  beta)
    if [[ "$CURRENT" == *"-beta."* ]]; then
      BETA_NUM="${CURRENT##*-beta.}"
      if [[ ! "$BETA_NUM" =~ ^[0-9]+$ ]]; then
        echo "Invalid numeric beta prerelease identifier in $CARGO_TOML: '$CURRENT'" >&2
        exit 1
      fi
      NEXT="${CORE}-beta.$((10#$BETA_NUM + 1))"
    else
      NEXT="${MAJOR}.${MINOR}.$((10#$PATCH + 1))-beta.1"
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
elif mode == "npm_lock":
    import json
    data = json.loads(text)
    if "version" in data:
        data["version"] = nxt
    if isinstance(data.get("packages"), dict) and "" in data["packages"]:
        data["packages"][""]["version"] = nxt
    text = json.dumps(data, indent=2) + "\n"
elif mode.startswith("cargo_lock:"):
    pkg_names = set(mode.split(":", 1)[1].split(","))
    def repl_pkg(m):
        block = m.group(0)
        name_m = re.search(r'^name\s*=\s*"([^"]+)"', block, flags=re.MULTILINE)
        if name_m and name_m.group(1) in pkg_names:
            return re.sub(
                r'^(version\s*=\s*")[^"]+(")',
                lambda vm: vm.group(1) + nxt + vm.group(2),
                block,
                count=1,
                flags=re.MULTILINE,
            )
        return block
    text = re.sub(r'\[\[package\]\][\s\S]*?(?=\n\[\[package\]\]|\Z)', repl_pkg, text)
elif mode == "tauri_props":
    def bump_code(m):
        return f"{m.group(1)}{int(m.group(2)) + 1}"
    text = re.sub(r'^(tauri\.android\.versionCode\s*=\s*)(\d+)', bump_code, text, count=1, flags=re.MULTILINE)
    text = re.sub(r'^(tauri\.android\.versionName\s*=\s*).*$', lambda m: m.group(1) + nxt, text, count=1, flags=re.MULTILINE)
elif mode == "android_gradle":
    text = re.sub(
        r'(tauriProperties\.getProperty\("tauri\.android\.versionName",\s*")[^"]+("\))',
        lambda m: m.group(1) + nxt + m.group(2),
        text,
        count=1,
    )
pathlib.Path(path).write_text(text, encoding="utf-8")
PY
  fi
}

WORKSPACE_CRATES="metrodeck-protocol,metrodeck-vault,metrodeck-store,metrodeck-policy,metrodeck-host,metrodeck-tools-bridge,metrodeck-clawtree,metrodeck-pty,metrodeck-server,metrodeck-cli,mdt-sdk,mdt-invoice,mdt-stt,mdt-ups-collector,mdt-cli"

update_file "$CARGO_TOML" "cargo_workspace"
update_file "$ROOT_DIR/Cargo.lock" "cargo_lock:$WORKSPACE_CRATES"
if [ -d "$UI_DIR" ]; then
  update_file "$UI_DIR/package.json" "json"
  update_file "$UI_DIR/package-lock.json" "npm_lock"
  update_file "$UI_DIR/src-tauri/tauri.conf.json" "json"
  update_file "$UI_DIR/src-tauri/Cargo.toml" "cargo_pkg"
  update_file "$UI_DIR/src-tauri/Cargo.lock" "cargo_lock:metrodeck-app"
  update_file "$UI_DIR/win-installer/Cargo.toml" "cargo_pkg"
  update_file "$UI_DIR/win-installer/Cargo.lock" "cargo_lock:metrodeck-win-installer"
  update_file "$UI_DIR/src-tauri/gen/android/app/tauri.properties" "tauri_props"
  update_file "$UI_DIR/src-tauri/gen/android/app/build.gradle.kts" "android_gradle"
else
  echo "  (UI directory not found at $UI_DIR — skipping UI manifests)"
fi
if [ -f "$SITE_DIR/package.json" ]; then
  update_file "$SITE_DIR/package.json" "json"
  update_file "$SITE_DIR/package-lock.json" "npm_lock"
fi

CHANGELOG="$ROOT_DIR/CHANGELOG.md"
TODAY="$(date -u +%Y-%m-%d)"
if [ "$DRY_RUN" = "0" ]; then
  python3 - "$CHANGELOG" "$NEXT" "$TODAY" "$ROOT_DIR" "$NOTES_FILE" <<'PY'
import pathlib, re, subprocess, sys

path = pathlib.Path(sys.argv[1])
nxt, today, root_dir, notes_file = sys.argv[2], sys.argv[3], sys.argv[4], sys.argv[5]

def generate_notes_from_git() -> str:
    try:
        tags_raw = subprocess.run(
            ["git", "-C", root_dir, "tag", "-l", "v[0-9]*", "--sort=-version:refname"],
            text=True, capture_output=True, check=False,
        ).stdout.splitlines()
        prev_tag = next((t.strip() for t in tags_raw if t.strip() and t.strip() != f"v{nxt}"), "")
        rev_range = f"{prev_tag}..HEAD" if prev_tag else "HEAD~20..HEAD"
        subjects = subprocess.run(
            ["git", "-C", root_dir, "log", "--no-merges", "--format=%s", rev_range],
            text=True, capture_output=True, check=False,
        ).stdout.splitlines()
    except Exception:
        subjects = []

    sections = {"Features": [], "Security": [], "Fixes": [], "Other Changes": []}
    cc_re = re.compile(r"^([a-zA-Z]+)(?:\(([^)]+)\))?(!)?:\s*(.+)$")
    for subj in subjects:
        subj = subj.strip()
        if not subj or subj.startswith("chore(release):") or subj.startswith("Merge "):
            continue
        m = cc_re.match(subj)
        if m:
            kind, scope, _bang, desc = m.group(1).lower(), m.group(2), m.group(3), m.group(4).strip()
            bullet = f"- **{scope}**: {desc}" if scope else f"- {desc}"
            if scope and "security" in scope.lower():
                sections["Security"].append(bullet)
            elif kind in ("feat", "perf"):
                sections["Features"].append(bullet)
            elif kind == "fix":
                sections["Fixes"].append(bullet)
            else:
                sections["Other Changes"].append(bullet)
        else:
            sections["Other Changes"].append(f"- {subj}")

    parts = []
    for title in ("Features", "Security", "Fixes", "Other Changes"):
        if sections[title]:
            parts.append(f"### {title}\n\n" + "\n".join(sections[title]))
    return "\n\n".join(parts) if parts else f"- Release v{nxt}"

custom_notes = ""
if notes_file:
    custom_notes = pathlib.Path(notes_file).read_text(encoding="utf-8").strip()

body = custom_notes or generate_notes_from_git()
entry = f"## [v{nxt}] - {today}\n\n{body}\n\n"
sec_re = re.compile(rf"(?ms)^## \[v{re.escape(nxt)}\][^\n]*\n.*?(?=^## \[|\Z)")

if not path.exists():
    out = f"# Changelog\n\n{entry.rstrip()}\n"
else:
    text = path.read_text(encoding="utf-8")
    if sec_re.search(text):
        if custom_notes:
            out = sec_re.sub(entry, text, count=1)
        else:
            out = text
    elif text.startswith("# Changelog"):
        lines = text.splitlines(True)
        out = lines[0] + "\n" + entry + "".join(lines[1:]).lstrip("\n")
    else:
        out = "# Changelog\n\n" + entry + text

path.write_text(out, encoding="utf-8")
PY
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
