#!/usr/bin/env bash
# Fails when a tracked file contains something that looks like a real person's data: a home
# directory for an unknown user, a consumer email address, or a machine-specific /storageN path.
# This repo is public. Use the placeholders below in tests and docs.
#
# It cannot recognise a real hostname; use names like WORKSTATION or homelab for those.
set -euo pipefail
cd "$(dirname "$0")/.."

SELF='scripts/check-personal-data.sh'
USERS='dev|devuser|alice|alex|x|u|agent|user|metrodeck|local-override|a|should-be-filtered|owner|local-only|deploy|daemon|jane|operator|runner'
MAILBOXES='alex|owner|dev|alice|operator|user'
PROVIDERS='gmail|googlemail|outlook|hotmail|live|yahoo|icloud|proton|protonmail'

# Usage: scan <what> <pattern> <allowed>. Prints file:line only, so CI logs do not repeat the data.
failed=0
scan() {
  local out rc=0
  out="$(git grep -nIoiE "$2" -- . ":!$SELF")" || rc=$?
  if [ "$rc" -gt 1 ]; then echo "git grep failed" >&2; exit 2; fi
  out="$(printf '%s\n' "$out" | grep -viE "^[^:]+:[0-9]+:($3)\$" | cut -d: -f1,2 | sed '/^$/d' | sort -u || true)"
  if [ -n "$out" ]; then
    printf '%s:\n%s\n\n' "$1" "$out"
    failed=1
  fi
}

scan 'Home directory of an unknown user (use alice or dev)' \
  '(/home/|/Users/|Users\\+)[a-z0-9_][a-z0-9_-]*' "(/home/|/Users/|Users\\\\+)($USERS)"
scan 'Consumer email address (use someone@example.com)' \
  "[a-z0-9._%+-]+@($PROVIDERS)\\.(com|me)" "($MAILBOXES)@($PROVIDERS)\\.(com|me)"
scan 'Machine-specific path (use /srv/alice)' '/storage[0-9]+/[a-z0-9_-]+' \
  '/storage[0-9]+/(devuser|repo|not-on-this-machine)'

if [ "$failed" -ne 0 ]; then
  echo 'Personal data check failed.'
  exit 1
fi
echo 'Personal data check passed.'
