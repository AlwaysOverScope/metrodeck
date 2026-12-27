/**
 * Deduplication helpers ensuring a prompt that is currently held in the docked
 * `Queued (N)` tray does not simultaneously render as a duplicate user bubble
 * inside the chat message stream.
 */

export interface QueueLikeItem {
  prompt: string;
}

export interface LocalPendingLike {
  id: string;
  text: string;
  sentAt: number;
  baseUserCount: number;
}

export interface TranscriptMessageLike {
  id?: string;
  role: string;
  text: string;
  queued?: boolean;
  /** Server-side ISO timestamp. Absent on some sources, so never relied on for correctness. */
  created_at?: string | null;
  images?: string[];
}

const ATTACH_IMAGE_LINE_RE = /^\[Attached image:\s*(.+?)\]\s*$/i;
const LEADING_SYSTEM_NOTICE_RE = /^\s*\[MetroDeck System Notice:\s*[^\]]*\]\s*/i;
const CLAUDE_PASTED_CONTENT_RE =
  /<(pasted_content(?:\s+[^<>\n]*)?)>([\s\S]*?)(?:<\/\1>|<\/pasted_content>|$)/g;

export function stripClaudePastedContentTags(raw: string): string {
  if (!raw || !raw.includes('<pasted_content')) return raw;
  return raw.replace(CLAUDE_PASTED_CONTENT_RE, '$2');
}

export function stripLeadingSystemNotices(raw: string): string {
  let cur = stripClaudePastedContentTags(raw);
  while (LEADING_SYSTEM_NOTICE_RE.test(cur)) {
    cur = cur.replace(LEADING_SYSTEM_NOTICE_RE, '');
  }
  return cur;
}

export function stripAttachedImageMarkers(raw: string): string {
  return raw
    .split('\n')
    .filter((line) => !ATTACH_IMAGE_LINE_RE.test(line.trim()))
    .join('\n');
}

function basenameForImageRef(ref: string): string {
  const trimmed = ref.trim();
  if (!trimmed || trimmed.startsWith('data:')) return '';
  const clean = trimmed.split(/[?#]/)[0];
  const segs = clean.replace(/\\/g, '/').split('/').filter(Boolean);
  return (segs[segs.length - 1] ?? '').trim().toLowerCase();
}

export function extractAttachedImageNames(
  raw: string,
  extraImages?: readonly string[]
): string[] {
  const names: string[] = [];
  for (const line of raw.replace(/\r\n/g, '\n').split('\n')) {
    const m = line.trim().match(ATTACH_IMAGE_LINE_RE);
    if (m) {
      const name = basenameForImageRef(m[1]);
      names.push(name || 'image');
    }
  }
  if (extraImages && extraImages.length > 0) {
    for (const img of extraImages) {
      if (!img) continue;
      const name = basenameForImageRef(img);
      names.push(name || 'image');
    }
  }
  return names.sort();
}

export function normalizeQueuedPromptText(
  raw: string,
  extraImages?: readonly string[]
): string {
  const withoutNotice = stripLeadingSystemNotices(raw);
  const stripped = stripAttachedImageMarkers(withoutNotice)
    .replace(/\r\n/g, '\n')
    .split('\n')
    .map((l) => l.trim())
    .filter(Boolean)
    .join('\n');
  if (stripped) return stripped;
  const imgNames = extractAttachedImageNames(withoutNotice, extraImages);
  if (imgNames.length > 0) {
    const named = imgNames.filter((n) => n !== 'image');
    return named.length > 0 ? `[image-only:${named.join(',')}]` : '[image-only]';
  }
  return '';
}

/**
 * Returns `true` when `transcriptUser` reflects `pendingText`, tolerating:
 * - leading `[MetroDeck System Notice: ...]` blocks
 * - image-only prompts (`[Attached image: ...]` markers matched against `images.length > 0` with empty text)
 * - short (`< 120` chars) and long multi-line prompts where the CLI wraps/reformats newlines or prefixes/suffixes slightly
 */
export function isPendingPromptReflected(
  pendingText: string,
  transcriptUser: string | Pick<TranscriptMessageLike, 'text' | 'images'>
): boolean {
  const uText = typeof transcriptUser === 'string' ? transcriptUser : (transcriptUser.text ?? '');
  const uImages = typeof transcriptUser === 'string' ? undefined : transcriptUser.images;

  const norm = normalizeQueuedPromptText(pendingText);
  const uNorm = normalizeQueuedPromptText(uText, uImages);
  if (!norm || !uNorm) return false;

  const isPendingImgOnly = norm.startsWith('[image-only');
  const isTranscriptImgOnly = uNorm.startsWith('[image-only');
  if (isPendingImgOnly || isTranscriptImgOnly) {
    if (!isPendingImgOnly || !isTranscriptImgOnly) return false;
    if (norm === uNorm) return true;
    return norm === '[image-only]' || uNorm === '[image-only]';
  }

  if (uNorm === norm || uNorm.split('\n').includes(norm)) return true;

  const normCollapsed = norm.replace(/\s+/g, ' ').trim();
  const uCollapsed = uNorm.replace(/\s+/g, ' ').trim();
  if (normCollapsed === uCollapsed) return true;

  // Support short and long multi-line prompts where the CLI wraps/reformats newlines
  // or adds minor prefixes/suffixes (without requiring >= 120 chars).
  const isMultiLine = norm.includes('\n') || uNorm.includes('\n');
  if (isMultiLine) {
    const minLen = Math.min(normCollapsed.length, uCollapsed.length);
    if (minLen >= 8 && (uCollapsed.includes(normCollapsed) || normCollapsed.includes(uCollapsed))) {
      return true;
    }
    const pendingLines = norm.split('\n').filter(Boolean);
    if (pendingLines.length >= 2) {
      const firstLine = pendingLines[0].replace(/\s+/g, ' ').trim();
      const lastLine = pendingLines[pendingLines.length - 1].replace(/\s+/g, ' ').trim();
      if (firstLine.length >= 4 && lastLine.length >= 4) {
        const firstIdx = uCollapsed.indexOf(firstLine);
        if (firstIdx !== -1) {
          const lastIdx = uCollapsed.indexOf(lastLine, firstIdx + firstLine.length);
          if (lastIdx !== -1) return true;
        }
      }
    }
  } else if (
    normCollapsed.length >= 24 &&
    uCollapsed.includes(normCollapsed) &&
    normCollapsed.length / Math.max(1, uCollapsed.length) >= 0.5
  ) {
    return true;
  }

  // For multi-paragraph / mega prompts, allow minor whitespace/wrapper differences between the
  // optimistic bubble and the persisted JSONL entry so a single mega prompt never renders twice.
  if (norm.length >= 120 && uNorm.length >= 120) {
    const head = norm.slice(0, 100);
    const tail = norm.slice(-60);
    if (uNorm.includes(head) && uNorm.includes(tail)) return true;
    const uHead = uNorm.slice(0, 100);
    const uTail = uNorm.slice(-60);
    if (norm.includes(uHead) && norm.includes(uTail)) return true;
  }
  if (normCollapsed.length >= 120 && uCollapsed.length >= 120) {
    const head = normCollapsed.slice(0, 100);
    const tail = normCollapsed.slice(-60);
    if (uCollapsed.includes(head) && uCollapsed.includes(tail)) return true;
    const uHead = uCollapsed.slice(0, 100);
    const uTail = uCollapsed.slice(-60);
    if (normCollapsed.includes(uHead) && normCollapsed.includes(uTail)) return true;
  }

  return false;
}

export function buildQueuedPromptNormSet(queued: Iterable<QueueLikeItem>): Set<string> {
  const norms = new Set<string>();
  for (const item of queued) {
    const norm = normalizeQueuedPromptText(item.prompt);
    if (norm) norms.add(norm);
  }
  return norms;
}

/**
 * Returns `true` when a transcript user message is merely a queued/unconsumed overlay
 * of a prompt that is ALREADY displayed in the docked `Queued (N)` tray.
 *
 * Never suppresses normal delivered/answered user messages (`queued !== true`).
 */
export function isDuplicateQueuedTranscriptMessage(
  msg: TranscriptMessageLike,
  queuedNorms: ReadonlySet<string>
): boolean {
  if (msg.role !== 'user' || !msg.queued) return false;
  const norm = normalizeQueuedPromptText(msg.text, msg.images);
  return Boolean(norm && queuedNorms.has(norm));
}

/**
 * Returns `true` when an optimistic local pending prompt should be hidden/pruned
 * because it is already held in the docked `Queued (N)` tray.
 */
export function isLocalPendingRepresentedInQueue(
  text: string,
  queuedNorms: ReadonlySet<string>
): boolean {
  const norm = normalizeQueuedPromptText(text);
  return Boolean(norm && queuedNorms.has(norm));
}

/**
 * The transcript user messages an optimistic bubble could be an echo of.
 *
 * An optimistic bubble is dropped once the prompt comes back from the server. The search has to
 * be narrowed, or an identical prompt from earlier in the conversation would satisfy a bubble
 * whose own prompt has not been delivered yet.
 *
 * It used to be narrowed by an INDEX — the user-message count captured when the prompt was sent.
 * That is unsound, because the list it was counted against is not necessarily the list it is
 * later applied to: the feed derives its messages from the event log whenever the transcript
 * cache is empty, so a prompt sent before the transcript landed captured a count from one list
 * and was then matched against another. When the counts disagreed the window landed past the real
 * echo, nothing matched, and the bubble sat beside the delivered message until a 15s sweep
 * removed it — a visible duplicate, one copy per list.
 *
 * Narrowed by a timestamp instead. The crucial difference is not timestamp-versus-count, it is
 * that a timestamp is ABSOLUTE: it means the same thing in whichever list it is compared against,
 * so switching source cannot invalidate it.
 *
 * `afterServerTs` is the newest prompt timestamp that existed when this one was sent, and it is
 * compared against other server timestamps — never against the local clock, so skew between this
 * client and the daemon does not enter into it.
 */
export interface EchoWindow {
  /**
   * Newest delivered-prompt `created_at` present at send time, from `newestDeliveredUserTimestamp`.
   * Omit it when unknown; the bounded tail still applies.
   */
  afterServerTs?: string | null;
  /** How many delivered prompts back to look. */
  tail?: number;
}

/** Clock-skew slack tolerated when comparing echo timestamps against `afterServerTs`. */
export const ECHO_CLOCK_SKEW_SLACK_MS = 30_000;

/** Default bounded tail size when no explicit `tail` or server timestamp floor is provided. */
export const DEFAULT_ECHO_TAIL = 40;

export function isSyntheticPendingTranscriptMessage(
  m: Pick<TranscriptMessageLike, 'id' | 'queued'>
): boolean {
  return Boolean(m.queued || (typeof m.id === 'string' && m.id.startsWith('pending-ev-')));
}

export function echoCandidatesForPendingPrompt<T extends TranscriptMessageLike>(
  messages: readonly T[],
  { afterServerTs, tail }: EchoWindow = {}
): T[] {
  const delivered: T[] = [];
  const queuedOverlays: T[] = [];
  for (const m of messages) {
    if (m.role !== 'user') continue;
    // Overlays are never windowed: they are always the newest thing in the transcript, they may
    // carry no timestamp, and a prompt sitting in the agent's own queue is as good a reason to
    // drop the optimistic copy as a delivered one.
    if (m.queued) queuedOverlays.push(m);
    else delivered.push(m);
  }

  const floor = afterServerTs ? Date.parse(afterServerTs) : Number.NaN;
  const skewedFloor = Number.isNaN(floor) ? Number.NaN : floor - ECHO_CLOCK_SKEW_SLACK_MS;

  let candidates: T[];
  if (typeof tail === 'number') {
    candidates = tail > 0 ? delivered.slice(-tail) : [];
    if (!Number.isNaN(skewedFloor)) {
      candidates = candidates.filter((m) => {
        const at = m.created_at ? Date.parse(m.created_at) : Number.NaN;
        return Number.isNaN(at) || at >= skewedFloor;
      });
    }
  } else if (!Number.isNaN(skewedFloor)) {
    // When we have a server timestamp floor, scan all delivered user messages within the
    // skewed timestamp window so rapid multi-message turns never push an echo past a small
    // fixed cutoff, while bounding untimestamped fallback entries to the recent tail.
    const untimestampedStart = Math.max(0, delivered.length - DEFAULT_ECHO_TAIL);
    candidates = delivered.filter((m, idx) => {
      const at = m.created_at ? Date.parse(m.created_at) : Number.NaN;
      if (Number.isNaN(at)) return idx >= untimestampedStart;
      return at >= skewedFloor;
    });
  } else {
    candidates = delivered.slice(-DEFAULT_ECHO_TAIL);
  }

  return [...candidates, ...queuedOverlays];
}

/**
 * Newest delivered-prompt timestamp in a transcript, for use as the window floor above.
 *
 * Deliberately ignores queued overlays and synthetic `pending-ev-*` daemon overlays: neither is
 * a delivered prompt, and taking an overlay's timestamp as the floor would exclude the echo that
 * follows it.
 */
export function newestDeliveredUserTimestamp(
  messages: readonly TranscriptMessageLike[]
): string | null {
  let bestMs = Number.NEGATIVE_INFINITY;
  let best: string | null = null;
  for (const m of messages) {
    if (m.role !== 'user' || isSyntheticPendingTranscriptMessage(m) || !m.created_at) continue;
    const ms = Date.parse(m.created_at);
    if (Number.isNaN(ms) || ms <= bestMs) continue;
    bestMs = ms;
    best = m.created_at;
  }
  return best;
}

/**
 * Newest non-synthetic transcript message timestamp (user or assistant), used as a server-clock
 * baseline to detect subsequent replies after a pending prompt was sent without clock skew.
 */
export function newestTranscriptMessageTimestamp(
  messages: readonly TranscriptMessageLike[]
): string | null {
  let bestMs = Number.NEGATIVE_INFINITY;
  let best: string | null = null;
  for (const m of messages) {
    if (isSyntheticPendingTranscriptMessage(m) || !m.created_at) continue;
    if (m.role !== 'user' && m.role !== 'assistant') continue;
    const ms = Date.parse(m.created_at);
    if (Number.isNaN(ms) || ms <= bestMs) continue;
    bestMs = ms;
    best = m.created_at;
  }
  return best;
}

/**
 * Normalised text of the most recent prompts in a transcript.
 *
 * Used to suppress a tray entry or pending bubble for a prompt that has already been delivered.
 * The window has to be counted in user messages, not raw messages: one prompt routinely produces
 * several assistant and tool turns, so a "last 6 messages" window can hold no prompts at all
 * right after a turn starts — and then nothing gets suppressed and the prompt shows in both the
 * tray and the stream. Trailing `queued` overlays eat the same budget.
 */
export interface RecentPromptWindow {
  /** How many delivered prompts back to look. */
  count?: number;
  /**
   * Also include prompts the agent's own CLI is still holding, unwindowed — they are always the
   * newest thing in the transcript. Wanted when the question is "is this prompt represented in
   * the transcript at all", not "has it been delivered".
   */
  includeQueued?: boolean;
}

export function recentUserPromptNorms(
  messages: readonly TranscriptMessageLike[],
  { count = 6, includeQueued = false }: RecentPromptWindow = {}
): Set<string> {
  const norms = new Set<string>();
  const add = (text: string, images?: readonly string[]) => {
    const norm = normalizeQueuedPromptText(text, images);
    if (norm) norms.add(norm);
  };
  let seen = 0;
  for (let i = messages.length - 1; i >= 0; i -= 1) {
    const m = messages[i];
    if (m.role !== 'user') continue;
    if (isSyntheticPendingTranscriptMessage(m)) {
      // Never counted against the window: a queued/pending overlay is not a delivered prompt, and
      // letting a run of them consume the budget is how the window came up empty.
      if (includeQueued) add(m.text, m.images);
      continue;
    }
    if (seen >= count) break;
    seen += 1;
    add(m.text, m.images);
  }
  return norms;
}

/**
 * Resolve a rendered chat bubble back to the queue entry it represents.
 *
 * `AeChatFeed` only offers Edit/Revoke on a queued bubble when this finds a match, so a view
 * with no queue simply omits the prop and the buttons never appear. Matching is on the
 * normalised text rather than an id because the bubble comes from the transcript while the
 * queue entry comes from the queue API — they share no identifier.
 *
 * Shared by Work and SpecFlow: the two panes drifted apart once already by each keeping their
 * own copy of this kind of helper.
 */
export function findQueueItemForText<T extends QueueLikeItem>(
  text: string,
  queue: readonly T[]
): T | null {
  const norm = normalizeQueuedPromptText(text);
  if (!norm) return null;
  return queue.find((q) => normalizeQueuedPromptText(q.prompt) === norm) ?? null;
}

/**
 * Determines whether a new prompt sent in Chat mode should optimistically go into
 * the docked `Queued (N)` tray instead of pushing a local user bubble into the chat feed.
 */
export function shouldOptimisticallyQueuePrompt(opts: {
  isActivelyWorking: boolean;
  isOfflineInfra: boolean;
  agentStatus?: string | null;
  immediate: boolean;
  isGoalCmd: boolean;
}): boolean {
  if (opts.immediate || opts.isGoalCmd) return false;
  if (opts.isActivelyWorking || opts.isOfflineInfra) return true;
  const st = (opts.agentStatus ?? '').toLowerCase();
  return st === 'working' || st === 'provisioning';
}

const LOCAL_SLASH_COMMAND_RE = /^\/(?:goal|compact|clear|model|status|help)(?:\s|$)/i;

/**
 * Returns `true` for daemon/CLI local slash commands that execute immediately on ack and do not
 * emit a durable user message echo in the agent transcript.
 */
export function isLocalSlashCommand(text: string): boolean {
  return LOCAL_SLASH_COMMAND_RE.test(text.trim());
}

export interface OptimisticQueueItemLike {
  id: string;
  prompt: string;
  created_at: string;
  command_id?: string;
}

export const OPTIMISTIC_QUEUE_RETAIN_MS = 8_000;

/**
 * Merges incoming server queue items with in-flight optimistic `opt-q-*` entries so an
 * intermediate poll or SSE tick cannot wipe an optimistic queue entry before its send request
 * resolves/acks on the server.
 */
export function retainInFlightOptimisticQueueItems<T extends OptimisticQueueItemLike>(opts: {
  previousItems: readonly T[];
  incomingItems: readonly T[];
  nowMs?: number;
  maxAgeMs?: number;
  ackedCommandIds?: ReadonlySet<string>;
  inFlightOutboxCommandIds?: ReadonlySet<string>;
  inFlightOutboxNorms?: ReadonlySet<string>;
  dismissedIds?: ReadonlyMap<string, number>;
}): T[] {
  const nowMs = opts.nowMs ?? Date.now();
  const maxAgeMs = opts.maxAgeMs ?? OPTIMISTIC_QUEUE_RETAIN_MS;
  const incomingIds = new Set(opts.incomingItems.map((q) => q.id));
  const incomingCmdIds = new Set(
    opts.incomingItems.map((q) => q.command_id).filter((id): id is string => Boolean(id))
  );
  const incomingNorms = new Set(
    opts.incomingItems.map((q) => normalizeQueuedPromptText(q.prompt)).filter(Boolean)
  );

  const retained: T[] = [];
  for (const q of opts.previousItems) {
    if (!q.id.startsWith('opt-q-')) continue;
    if (incomingIds.has(q.id)) continue;
    if (opts.dismissedIds?.has(q.id)) continue;
    if (q.command_id && incomingCmdIds.has(q.command_id)) continue;
    if (q.command_id && opts.ackedCommandIds?.has(q.command_id)) continue;

    const norm = normalizeQueuedPromptText(q.prompt);
    if (norm && incomingNorms.has(norm)) continue;

    const createdMs = Date.parse(q.created_at);
    const ageMs = Number.isFinite(createdMs) ? nowMs - createdMs : Number.POSITIVE_INFINITY;
    const isFresh = ageMs >= -5_000 && ageMs <= maxAgeMs;
    const isInOutbox =
      (Boolean(q.command_id) && Boolean(opts.inFlightOutboxCommandIds?.has(q.command_id!))) ||
      (Boolean(norm) && Boolean(opts.inFlightOutboxNorms?.has(norm)));

    if (isFresh || isInOutbox) {
      retained.push(q);
    }
  }

  return retained.length > 0 ? [...opts.incomingItems, ...retained] : [...opts.incomingItems];
}
