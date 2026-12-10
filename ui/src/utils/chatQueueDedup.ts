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
  role: string;
  text: string;
  queued?: boolean;
  /** Server-side ISO timestamp. Absent on some sources, so never relied on for correctness. */
  created_at?: string | null;
}

export function stripAttachedImageMarkers(raw: string): string {
  return raw
    .split('\n')
    .filter((line) => !/^\[Attached image:\s*.+\]\s*$/i.test(line.trim()))
    .join('\n');
}

export function normalizeQueuedPromptText(raw: string): string {
  return stripAttachedImageMarkers(raw)
    .replace(/\r\n/g, '\n')
    .split('\n')
    .map((l) => l.trim())
    .filter(Boolean)
    .join('\n');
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
  const norm = normalizeQueuedPromptText(msg.text);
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

export function echoCandidatesForPendingPrompt<T extends TranscriptMessageLike>(
  messages: readonly T[],
  { afterServerTs, tail = 8 }: EchoWindow = {}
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

  let candidates = tail > 0 ? delivered.slice(-tail) : [];

  const floor = afterServerTs ? Date.parse(afterServerTs) : Number.NaN;
  if (!Number.isNaN(floor)) {
    candidates = candidates.filter((m) => {
      const at = m.created_at ? Date.parse(m.created_at) : Number.NaN;
      // An absent or unusable timestamp cannot be judged, so it stays a candidate — excluding it
      // would bring the duplicate straight back for any source that does not populate one.
      // `>=` rather than `>` because these timestamps are second-granularity and a prompt sent
      // within the same second as the previous one is concurrent, not history.
      return Number.isNaN(at) || at >= floor;
    });
  }

  return [...candidates, ...queuedOverlays];
}

/**
 * Newest delivered-prompt timestamp in a transcript, for use as the window floor above.
 *
 * Deliberately ignores queued overlays: one is not a delivered prompt, and taking its timestamp
 * as the floor would exclude the echo that follows it.
 */
export function newestDeliveredUserTimestamp(
  messages: readonly TranscriptMessageLike[]
): string | null {
  let bestMs = Number.NEGATIVE_INFINITY;
  let best: string | null = null;
  for (const m of messages) {
    if (m.role !== 'user' || m.queued || !m.created_at) continue;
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
  const add = (text: string) => {
    const norm = normalizeQueuedPromptText(text);
    if (norm) norms.add(norm);
  };
  let seen = 0;
  for (let i = messages.length - 1; i >= 0; i -= 1) {
    const m = messages[i];
    if (m.role !== 'user') continue;
    if (m.queued) {
      // Never counted against the window: a queued overlay is not a delivered prompt, and
      // letting a run of them consume the budget is how the window came up empty.
      if (includeQueued) add(m.text);
      continue;
    }
    if (seen >= count) break;
    seen += 1;
    add(m.text);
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
