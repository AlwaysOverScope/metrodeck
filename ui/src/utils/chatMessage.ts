/**
 * Pure helpers for rendering an agent chat turn.
 *
 * Extracted from WorkView so the Work and SpecFlow chat views can share one renderer instead of
 * drifting apart — SpecFlow previously reimplemented the feed and showed only `text`, so tool
 * calls and reasoning were invisible there. Keeping these pure (no store, no component state)
 * is what makes a single `AeChatFeed` possible, and lets them be tested directly.
 */

/** A tool call as rendered in the work log. */
export interface ChatToolCall {
  name: string;
  summary: string;
  args?: unknown;
}

/** One rendered turn. `queued` and `interruptedKind` only ever apply in the Work view. */
export interface ChatFeedItem<InterruptKindT extends string = string, SpecialT = unknown> {
  id: string;
  role: 'user' | 'assistant' | 'error' | 'system';
  text: string;
  calls: ChatToolCall[];
  thoughts: string[];
  notes: string[];
  model?: string;
  created_at?: string;
  queued?: boolean;
  images?: string[];
  interruptedKind?: InterruptKindT;
  /**
   * Structured card for a non-user message (review, inter-agent, approval, goal, system).
   * Typed loosely here so this util does not depend on the card's own module; the feed passes
   * it straight through to `AeSpecialMessageCard`.
   */
  specialMessage?: SpecialT;
  systemNotice?: string;
}

export const ATTACH_IMAGE_LINE_RE = /^\[Attached image:\s*(.+?)\]\s*$/i;

export interface ParsedUserMessage {
  text: string;
  images: Array<{ url: string; path: string; name: string }>;
}

/**
 * Split a user message into display text plus its image attachments.
 *
 * `baseUrl` is passed in rather than read from the settings store so this stays pure: the two
 * callers resolve it differently (Android on a localhost daemon has no reachable base).
 */
export function parseUserMessageParts(
  raw: string,
  extraImages: string[] | undefined,
  baseUrl: string
): ParsedUserMessage {
  const base = baseUrl.replace(/\/+$/, '');
  const images: ParsedUserMessage['images'] = [];
  const seenKeys = new Set<string>();
  const keptLines: string[] = [];

  if (extraImages && extraImages.length > 0) {
    for (let i = 0; i < extraImages.length; i++) {
      const src = extraImages[i];
      if (!src) continue;
      const segs = src.replace(/\\/g, '/').split('/').filter(Boolean);
      const basename = src.startsWith('data:')
        ? `image-${i + 1}.png`
        : segs[segs.length - 1] || `image-${i + 1}.png`;
      const url =
        src.startsWith('data:') || src.startsWith('http://') || src.startsWith('https://')
          ? src
          : `${base}${src.startsWith('/') ? '' : '/'}${src}`;
      const key = `${basename}:${src}`;
      if (!seenKeys.has(key)) {
        seenKeys.add(key);
        images.push({ url, path: src, name: basename });
      }
    }
  }

  for (const line of raw.split(/\r?\n/)) {
    const m = line.trim().match(ATTACH_IMAGE_LINE_RE);
    if (m) {
      const p = m[1].trim();
      const segs = p.replace(/\\/g, '/').split('/').filter(Boolean);
      const uploadsIdx = segs.lastIndexOf('uploads');
      const fileSeg =
        uploadsIdx !== -1 && uploadsIdx + 2 < segs.length
          ? segs[uploadsIdx + 2]
          : segs[segs.length - 1] || p;
      const url =
        uploadsIdx !== -1 && uploadsIdx + 2 < segs.length
          ? `${base}/api/v1/attachments/${encodeURIComponent(segs[uploadsIdx + 1])}/${encodeURIComponent(fileSeg)}`
          : p;
      const key = `${fileSeg}:${p}`;
      if (!seenKeys.has(key)) {
        seenKeys.add(key);
        images.push({ url, path: p, name: fileSeg });
      }
      continue;
    }
    keptLines.push(line);
  }

  return { text: keptLines.join('\n').trim(), images };
}

/** `3 tools · Read, 2 Bash` — the one-line gist shown on a collapsed work log. */
export function summarizeActivityCalls(calls: ChatToolCall[], hasThoughts = false): string {
  if (calls.length === 0 && hasThoughts) return 'Thought process';
  const counts = new Map<string, number>();
  for (const c of calls) {
    counts.set(c.name, (counts.get(c.name) ?? 0) + 1);
  }
  const top = Array.from(counts.entries())
    .sort((a, b) => b[1] - a[1])
    .slice(0, 3)
    .map(([name, n]) => (n > 1 ? `${n} ${name}` : name))
    .join(', ');
  const label = calls.length === 1 ? '1 tool' : `${calls.length} tools`;
  return top ? `${label} · ${top}` : label;
}

/**
 * Local wall-clock time for a turn, or '' if the timestamp is unusable.
 *
 * The explicit NaN check is load-bearing: `new Date('junk')` does not throw, and
 * `toLocaleTimeString` on it returns the literal string 'Invalid Date'. The version this was
 * extracted from relied on a try/catch alone, so a malformed `created_at` rendered
 * "Invalid Date" into the timestamp slot instead of leaving it blank.
 */
export function formatChatTime(iso: string): string {
  try {
    const d = new Date(iso);
    if (Number.isNaN(d.getTime())) return '';
    return d.toLocaleTimeString([], { hour: '2-digit', minute: '2-digit' });
  } catch {
    return '';
  }
}
