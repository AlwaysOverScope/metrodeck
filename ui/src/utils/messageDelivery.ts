import {
  echoCandidatesForPendingPrompt,
  isPendingPromptReflected,
  normalizeQueuedPromptText,
  type QueueLikeItem,
} from './chatQueueDedup.ts';
import type {
  PendingPromptDisposition,
  PersistedPendingPrompt,
} from './pendingPromptLifecycle.ts';
import { transcriptHasCommand, type IdentifiableMessage } from './promptIdentity.ts';
import { type FailoverInfraLike } from './endpointFailover.ts';
import { isOutboxEntryStranded } from './syncReconcile.ts';

export type { PersistedPendingPrompt };

/**
 * Single-Home Message Delivery Invariant & Honest Lifecycle Status.
 *
 * Every user prompt sent from Chat mode must live in EXACTLY ONE place at every millisecond:
 *   1. Optimistic chat bubble (with live delivery stage badge), OR
 *   2. Docked `Queued (N)` tray (server queue or explicitly-visible offline outbox tray), OR
 *   3. Durable transcript user bubble (matched by `command_id` first, then text fallback).
 *
 * Previously, `WorkView.vue` added ALL `app.outbox` `prompt_agent` entries into `activeQueueNorms`
 * (which suppressed the optimistic chat bubble immediately on Enter), while `activeQueuedPrompts`
 * hid those same entries while online and `< 2.5s` old — causing every sent message to vanish into
 * the void until the transcript/tmux echo arrived seconds later!
 */

export type BubbleDeliveryStage =
  | 'queued_offline'
  | 'sending'
  | 'verifying'
  | 'sent'
  | 'failed'
  | 'unconfirmed'
  | null;

export type OutboxEntryStatusLike = 'queued' | 'in_flight' | 'ambiguous_retry' | 'failed';

export interface ResolveBubbleStageInput {
  disposition: PendingPromptDisposition;
  accepted?: boolean;
  outboxStatus?: OutboxEntryStatusLike | null;
  failedError?: string | null;
  isOffline?: boolean;
}

export function resolveBubbleDeliveryStage(
  input: ResolveBubbleStageInput
): BubbleDeliveryStage {
  // Explicit delivery failures ALWAYS surface with Retry/Dismiss — never silently swept.
  if (input.failedError || input.outboxStatus === 'failed') {
    return 'failed';
  }
  // Durable copy exists in transcript or server queue -> let the real copy own the screen.
  if (input.disposition === 'settled') {
    return null;
  }
  if (input.outboxStatus === 'ambiguous_retry') {
    return 'verifying';
  }
  if (input.outboxStatus === 'queued' && input.isOffline) {
    return 'queued_offline';
  }
  if (input.outboxStatus === 'queued' || input.outboxStatus === 'in_flight') {
    return 'sending';
  }
  if (input.disposition === 'unconfirmed') {
    return 'unconfirmed';
  }
  if (input.accepted) {
    return 'sent';
  }
  return input.isOffline ? 'queued_offline' : 'sending';
}

/**
 * Builds the exact set of normalized prompt texts currently owned by the docked Queue Tray.
 *
 * ONLY includes:
 * - Server-side queued follow-ups (`app.agentQueues[entityId]`), and
 * - Offline outbox entries that are ACTUALLY being rendered in the Queue Tray.
 *
 * Deliberately excludes transient online in-flight `app.outbox` commands that belong to
 * `localPendingPrompts`, preventing the mutual-suppression void where a sent message disappears
 * from both the chat feed and the queue tray while in transit.
 */
export function buildChatFeedQueueNorms(opts: {
  serverQueue: Iterable<QueueLikeItem>;
  visibleTrayOfflinePrompts?: Iterable<QueueLikeItem>;
}): Set<string> {
  const norms = new Set<string>();
  for (const item of opts.serverQueue) {
    const n = normalizeQueuedPromptText(item.prompt);
    if (n) norms.add(n);
  }
  if (opts.visibleTrayOfflinePrompts) {
    for (const item of opts.visibleTrayOfflinePrompts) {
      const n = normalizeQueuedPromptText(item.prompt);
      if (n) norms.add(n);
    }
  }
  return norms;
}

export interface OutboxPromptCandidate {
  commandId: string;
  agentId: string;
  prompt: string;
  queuedAt: string;
  status: OutboxEntryStatusLike;
  lastError?: string;
  /** Optional server origin bound to this outbox command (for stranded filtering). */
  serverOrigin?: string;
  /** Optional precomputed stranded flag. */
  stranded?: boolean;
}

export interface LocalPendingEntryLike {
  id: string;
  text: string;
  commandId?: string;
}

export interface OrphanTranscriptMessageLike extends IdentifiableMessage {
  id?: string;
  text?: string | null;
  created_at?: string | null;
  images?: string[];
}

/**
 * Normalizes a rendered pending bubble ID (which may include a `#seg-N` segment suffix or
 * `outbox-bubble:` prefix) back to its base pending ID and optional outbox `commandId`.
 */
export function normalizePendingBubbleId(itemId: string): {
  baseId: string;
  outboxCommandId: string | null;
} {
  const baseId = itemId.replace(/#seg-\d+$/, '');
  const outboxCommandId = baseId.startsWith('outbox-bubble:')
    ? baseId.slice('outbox-bubble:'.length) || null
    : null;
  return { baseId, outboxCommandId };
}

/**
 * Recovers any `prompt_agent` command in `app.outbox` for `entityId` that has no visible home yet
 * (for example after a page reload, tab switch, or failed send) so no prompt can ever vanish
 * silently while still durable in the outbox.
 */
export function findOrphanedOutboxPrompts(opts: {
  entityId: string;
  outboxPrompts: readonly OutboxPromptCandidate[];
  localPending: readonly LocalPendingEntryLike[];
  queueTrayNorms: ReadonlySet<string>;
  transcriptMessages: readonly OrphanTranscriptMessageLike[];
  activeServerUrl?: string | null;
  knownInfras?: readonly FailoverInfraLike[];
}): OutboxPromptCandidate[] {
  const localCmdIds = new Set(
    opts.localPending.map((lp) => lp.commandId).filter((id): id is string => Boolean(id))
  );
  const localNorms = new Set(
    opts.localPending.map((lp) => normalizeQueuedPromptText(lp.text)).filter(Boolean)
  );
  const seenCmdIds = new Set<string>();
  const recovered: OutboxPromptCandidate[] = [];

  const normalizedTranscript = opts.transcriptMessages.map((m) => ({
    id: m.id,
    role: m.role ?? '',
    text: m.text ?? '',
    queued: m.queued,
    created_at: m.created_at,
    images: m.images,
  }));

  for (const entry of opts.outboxPrompts) {
    if (entry.agentId !== opts.entityId) continue;
    // Filter out entries stranded against a different server origin so they do not haunt the feed.
    if (
      entry.stranded === true ||
      (opts.activeServerUrl &&
        entry.serverOrigin &&
        isOutboxEntryStranded(
          { serverOrigin: entry.serverOrigin },
          opts.activeServerUrl,
          opts.knownInfras
        ))
    ) {
      continue;
    }
    if (seenCmdIds.has(entry.commandId)) continue;
    if (localCmdIds.has(entry.commandId)) continue;
    if (transcriptHasCommand(opts.transcriptMessages, entry.commandId)) continue;

    const norm = normalizeQueuedPromptText(entry.prompt);
    if (!norm) continue;
    if (localNorms.has(norm)) continue;
    // Failed entries always surface in chat even if a tray norm overlaps; non-failed entries
    // already rendered in the Queue Tray stay in the tray so they never duplicate.
    if (entry.status !== 'failed' && opts.queueTrayNorms.has(norm)) continue;

    // Text-echo fallback: if an in-flight / ambiguous / queued outbox prompt was delivered and
    // echoed without its `command_id` stamped on the transcript message, treat it as delivered
    // instead of letting it stick as an orphan at the bottom of the feed.
    if (entry.status !== 'failed' && normalizedTranscript.length > 0) {
      const candidates = echoCandidatesForPendingPrompt(normalizedTranscript, {
        afterServerTs: entry.queuedAt,
      });
      if (candidates.some((u) => isPendingPromptReflected(entry.prompt, u))) {
        continue;
      }
    }

    seenCmdIds.add(entry.commandId);
    recovered.push(entry);
  }

  return recovered;
}

const PENDING_STORAGE_KEY_PREFIX = 'mdt_pending_prompts_v1:';
const MAX_PERSISTED_PENDING_AGE_MS = 30 * 60 * 1000; // 30 minutes

export function loadPersistedLocalPending(
  serverUrl: string
): Record<string, PersistedPendingPrompt[]> {
  if (typeof sessionStorage === 'undefined') return {};
  try {
    const key = PENDING_STORAGE_KEY_PREFIX + (serverUrl || 'default').trim().toLowerCase();
    const raw = sessionStorage.getItem(key);
    if (!raw) return {};
    const parsed = JSON.parse(raw) as Record<string, PersistedPendingPrompt[]>;
    if (!parsed || typeof parsed !== 'object') return {};
    const now = Date.now();
    const clean: Record<string, PersistedPendingPrompt[]> = {};
    for (const [agentId, list] of Object.entries(parsed)) {
      if (!Array.isArray(list)) continue;
      const fresh = list.filter(
        (item) =>
          item &&
          typeof item.id === 'string' &&
          typeof item.text === 'string' &&
          typeof item.sentAt === 'number' &&
          (Boolean(item.failedError) || now - item.sentAt < MAX_PERSISTED_PENDING_AGE_MS)
      );
      if (fresh.length > 0) clean[agentId] = fresh;
    }
    return clean;
  } catch {
    return {};
  }
}

export function savePersistedLocalPending(
  serverUrl: string,
  map: Record<string, PersistedPendingPrompt[]>
): void {
  if (typeof sessionStorage === 'undefined') return;
  try {
    const key = PENDING_STORAGE_KEY_PREFIX + (serverUrl || 'default').trim().toLowerCase();
    const compact: Record<string, PersistedPendingPrompt[]> = {};
    for (const [agentId, list] of Object.entries(map)) {
      if (Array.isArray(list) && list.length > 0) {
        compact[agentId] = list.slice(-12);
      }
    }
    if (Object.keys(compact).length === 0) {
      sessionStorage.removeItem(key);
    } else {
      sessionStorage.setItem(key, JSON.stringify(compact));
    }
  } catch {
    // Best-effort storage
  }
}
