/**
 * Utilities for generating monotonically incremented, non-clashing session display names.
 */

export function slugifySessionBase(raw: string | null | undefined, fallback = 'session'): string {
  const cleaned = (raw ?? '')
    .trim()
    .toLowerCase()
    .replace(/[^a-z0-9]+/g, '-')
    .replace(/^-+|-+$/g, '')
    .slice(0, 20);
  return cleaned || fallback;
}

function parseNumericSuffix(s: string, sep: '-' | ' '): { base: string; num: number } | null {
  const idx = s.lastIndexOf(sep);
  if (idx <= 0) return null;
  const base = s.slice(0, idx).trimEnd();
  const suffix = s.slice(idx + 1);
  if (!base || !/^\d+$/.test(suffix)) return null;
  const num = Number.parseInt(suffix, 10);
  if (!Number.isSafeInteger(num)) return null;
  return { base, num };
}

function parseForkSuffix(s: string): { base: string; num: number } | null {
  const m = s.match(/^(.+?)\s+\(fork(?:\s+(\d+))?\)$/i);
  if (!m) return null;
  const base = m[1].trimEnd();
  if (!base) return null;
  const num = m[2] ? Number.parseInt(m[2], 10) : 1;
  return { base, num: Number.isSafeInteger(num) ? num : 1 };
}

/**
 * Pick the next available `<slug>-<N>` display name by scanning `existingNames` (case-insensitive)
 * and incrementing monotonically past the highest existing `<slug>-<N>` number, so deleting an
 * earlier session (e.g. `proj-1` while `proj-2` exists) never causes a clash on `proj-2`.
 */
export function nextIncrementedSessionName(
  baseRaw: string | null | undefined,
  existingNames: Iterable<string | null | undefined>,
  fallback = 'session'
): string {
  const slug = slugifySessionBase(baseRaw, fallback);
  const slugLower = slug.toLowerCase();
  const taken = new Set<string>();
  let maxNum = 0;

  for (const raw of existingNames) {
    const trimmed = (raw ?? '').trim();
    if (!trimmed) continue;
    taken.add(trimmed.toLowerCase());
    const parsed = parseNumericSuffix(trimmed, '-');
    if (parsed && parsed.base.toLowerCase() === slugLower && parsed.num > maxNum) {
      maxNum = parsed.num;
    }
  }

  let next = maxNum + 1;
  while (taken.has(`${slugLower}-${next}`)) {
    next += 1;
  }
  return `${slug}-${next}`;
}

/**
 * Deduplicate an explicitly requested display name against `existingNames` (case-insensitive).
 * Mirrors the backend `engine::deduplicate_session_name` rules.
 */
export function deduplicateSessionName(
  requested: string,
  existingNames: Iterable<string | null | undefined>
): string {
  const candidate = requested.trim() || 'session-1';
  const list: string[] = [];
  const taken = new Set<string>();

  for (const raw of existingNames) {
    const trimmed = (raw ?? '').trim();
    if (!trimmed) continue;
    list.push(trimmed);
    taken.add(trimmed.toLowerCase());
  }

  if (!taken.has(candidate.toLowerCase())) {
    return candidate;
  }

  // Case A: Fork suffix `<base> (fork)` or `<base> (fork <N>)`
  const fork = parseForkSuffix(candidate);
  if (fork) {
    const baseLower = fork.base.toLowerCase();
    let maxNum = fork.num;
    for (const ex of list) {
      const exFork = parseForkSuffix(ex);
      if (exFork && exFork.base.toLowerCase() === baseLower && exFork.num > maxNum) {
        maxNum = exFork.num;
      }
    }
    let next = Math.max(2, maxNum + 1);
    while (taken.has(`${fork.base} (fork ${next})`.toLowerCase())) {
      next += 1;
    }
    return `${fork.base} (fork ${next})`;
  }

  // Case B & C: Existing `-<N>` or ` <N>` suffix
  for (const sep of ['-', ' '] as const) {
    const parsed = parseNumericSuffix(candidate, sep);
    if (parsed) {
      const baseLower = parsed.base.toLowerCase();
      let maxNum = parsed.num;
      for (const ex of list) {
        const exParsed = parseNumericSuffix(ex, sep);
        if (exParsed && exParsed.base.toLowerCase() === baseLower && exParsed.num > maxNum) {
          maxNum = exParsed.num;
        }
      }
      let next = maxNum + 1;
      while (taken.has(`${parsed.base}${sep}${next}`.toLowerCase())) {
        next += 1;
      }
      return `${parsed.base}${sep}${next}`;
    }
  }

  // Case D: Plain name without numeric suffix
  const sep: '-' | ' ' = candidate.includes(' ') ? ' ' : '-';
  const baseLower = candidate.toLowerCase();
  let maxNum = 1;
  for (const ex of list) {
    const exParsed = parseNumericSuffix(ex, sep);
    if (exParsed && exParsed.base.toLowerCase() === baseLower && exParsed.num > maxNum) {
      maxNum = exParsed.num;
    }
  }
  let next = maxNum + 1;
  while (taken.has(`${candidate}${sep}${next}`.toLowerCase())) {
    next += 1;
  }
  return `${candidate}${sep}${next}`;
}
