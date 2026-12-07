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
