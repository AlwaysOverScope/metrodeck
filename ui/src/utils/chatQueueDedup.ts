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
 * An optimistic bubble is dropped once the prompt comes back from the server, and the search is
 * windowed by how many user messages existed when it was sent so an identical prompt from earlier
 * in the history cannot satisfy it.
 *
 * The window has to be counted over DELIVERED messages only. A transcript can also carry
 * `queued` overlay messages for prompts the agent's own CLI is still holding, and those are
 * appended after the delivered history rather than sitting in timeline order — so counting them
 * inflates the offset, the slice skips past the real echo, and the bubble renders beside the very
 * message that should have replaced it. Queued overlays are then added back unwindowed: they are
 * always the newest thing in the transcript, and a prompt sitting in the agent's queue is just as
 * much a reason to drop the optimistic copy as a delivered one.
 */
export function echoCandidatesForPendingPrompt<T extends TranscriptMessageLike>(
  messages: readonly T[],
  baseDeliveredUserCount: number
): T[] {
  const delivered: T[] = [];
  const queuedOverlays: T[] = [];
  for (const m of messages) {
    if (m.role !== 'user') continue;
    if (m.queued) queuedOverlays.push(m);
    else delivered.push(m);
  }
  return [...delivered.slice(Math.max(0, baseDeliveredUserCount)), ...queuedOverlays];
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

/** How many delivered prompts a transcript holds — the baseline for the window above. */
export function countDeliveredUserMessages(messages: readonly TranscriptMessageLike[]): number {
  let n = 0;
  for (const m of messages) {
    if (m.role === 'user' && !m.queued) n += 1;
  }
  return n;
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
