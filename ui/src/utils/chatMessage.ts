import { interruptTagLabel, parseUserInterruptMarker, type InterruptKind } from './chatInterrupted.ts';
import {
  isDuplicateQueuedTranscriptMessage,
  normalizeQueuedPromptText,
} from './chatQueueDedup.ts';
import { parsePromptMessageSegments, type SpecialChatMessage } from './specialChatMessages.ts';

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
   * A sent prompt the agent has still not acknowledged. Work view only — it is set from the local
   * optimistic copy, which is kept rather than swept precisely so this can be shown.
   */
  unconfirmed?: boolean;
  /**
   * Honest live delivery stage of a prompt before the durable transcript copy arrives:
   * - `'queued_offline'`: saved durably in local outbox while offline; will auto-send on reconnect.
   * - `'sending'`: in flight to the daemon.
   * - `'verifying'`: mid-flight network interruption; verifying idempotent delivery on reconnect.
   * - `'sent'`: daemon acked it; waiting for the agent (tmux/ACP) to echo it into the transcript.
   * - `'failed'`: daemon rejected it or outbox delivery failed (Retry/Dismiss offered).
   */
  sendStatus?: 'queued_offline' | 'sending' | 'verifying' | 'sent' | 'failed';
  /** Optional failure reason when `sendStatus === 'failed'`. */
  sendError?: string;
  /** Durable outbox `command_id` backing this pending bubble (for Retry / Dismiss). */
  pendingCommandId?: string;
  /**
   * The "new messages" divider. Rendered rather than stored: the Work view splices it into a
   * copy of the feed so the real item count keeps driving the unseen pill and the empty state.
   */
  unreadDivider?: boolean;
  /**
   * Structured card for a non-user message (review, inter-agent, approval, goal, system).
   * Typed loosely here so this util does not depend on the card's own module; the feed passes
   * it straight through to `AeSpecialMessageCard`.
   */
  specialMessage?: SpecialT;
  systemNotice?: string;
}

export const ATTACH_IMAGE_LINE_RE = /^\[Attached image:\s*(.+?)\]\s*$/i;

/**
 * Unwraps Claude Code's `<pasted_content id="c103">...</pasted_content id="c103">` (and standard
 * `<pasted_content ...>...</pasted_content>`) tags defensively on the client too so already-cached
 * IndexedDB transcripts or older remote daemons never show raw paste wrapper tags in chat bubbles.
 */
export function unwrapClaudePastedContentTags(raw: string): string {
  if (!raw || !raw.includes('<pasted_content')) return raw;
  return raw.replace(
    /<(pasted_content(?:\s+[^<>\n]*)?)>([\s\S]*?)(?:<\/\1>|<\/pasted_content>|$)/g,
    '$2'
  );
}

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
  const cleanedRaw = unwrapClaudePastedContentTags(raw);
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

  for (const line of cleanedRaw.split(/\r?\n/)) {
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

const CHAT_TIME_FORMATTER =
  typeof Intl !== 'undefined' && typeof Intl.DateTimeFormat === 'function'
    ? new Intl.DateTimeFormat(undefined, { hour: '2-digit', minute: '2-digit' })
    : null;
const CHAT_TIME_CACHE_LIMIT = 512;
const chatTimeCache = new Map<string, string>();

/**
 * Local wall-clock time for a turn, or '' if the timestamp is unusable.
 *
 * The explicit NaN check is load-bearing: `new Date('junk')` does not throw, and
 * `toLocaleTimeString` on it returns the literal string 'Invalid Date'. The version this was
 * extracted from relied on a try/catch alone, so a malformed `created_at` rendered
 * "Invalid Date" into the timestamp slot instead of leaving it blank.
 */
export function formatChatTime(iso: string): string {
  const cached = chatTimeCache.get(iso);
  if (cached !== undefined) return cached;
  let formatted = '';
  try {
    const d = new Date(iso);
    if (!Number.isNaN(d.getTime())) {
      formatted = CHAT_TIME_FORMATTER
        ? CHAT_TIME_FORMATTER.format(d)
        : d.toLocaleTimeString([], { hour: '2-digit', minute: '2-digit' });
    }
  } catch {
    formatted = '';
  }
  if (chatTimeCache.size >= CHAT_TIME_CACHE_LIMIT) {
    const oldest = chatTimeCache.keys().next().value;
    if (oldest !== undefined) chatTimeCache.delete(oldest);
  }
  chatTimeCache.set(iso, formatted);
  return formatted;
}

/** Transcript message as the correlator consumes it. Mirrors `AgentTranscriptMessage`. */
export interface ChatTranscriptMessage {
  id: string;
  role: string;
  text?: string | null;
  thinking?: string | null;
  tool_calls?: ChatToolCall[] | null;
  // Nullable to match `AgentTranscriptMessage` straight off the wire, so neither caller has to
  // map the transcript before correlating it.
  model?: string | null;
  created_at?: string | null;
  queued?: boolean;
  images?: string[];
}

export interface CorrelateOptions {
  /**
   * Normalised text of prompts already shown in a queue tray. Those are skipped so they are not
   * rendered twice. A view with no queue passes nothing.
   */
  queuedNorms?: Set<string>;
}

/**
 * Fold a flat transcript into the turns the chat actually shows.
 *
 * A single agent reply usually arrives as several messages — a thinking step, one or more tool
 * calls, then the prose. Rendering them one-to-one gives you three stacked blocks where the
 * reader expects one response with a collapsible work log. Work has always correlated them;
 * SpecFlow did not, which is half of why the two views looked unrelated.
 *
 * Pure so both views share it: the only outside input is `queuedNorms`, and a view without a
 * queue simply omits it.
 */
export interface CorrelateResult {
  items: ChatFeedItem<InterruptKind, SpecialChatMessage>[];
  /**
   * An interrupt marker with nothing after it yet.
   *
   * Work can still attach it to a locally-pending prompt that has not reached the transcript,
   * so it is handed back rather than flushed. Callers with nothing to attach it to should render
   * it as a divider — `trailingInterruptDivider` builds that item.
   */
  trailingInterrupt: { id: string; kind: InterruptKind; created_at?: string } | null;
}

function isHarnessPlumbingUserText(text: string): boolean {
  const trimmed = text.trimStart();
  return (
    trimmed.startsWith('<task-notification>') ||
    trimmed.startsWith('<system-reminder>') ||
    trimmed.startsWith('<local-command') ||
    trimmed.startsWith('<command-name>')
  );
}

export function correlateTranscript(
  messages: ChatTranscriptMessage[],
  opts: CorrelateOptions = {}
): CorrelateResult {
  const queuedNorms = opts.queuedNorms ?? new Set<string>();
  const items: ChatFeedItem<InterruptKind, SpecialChatMessage>[] = [];
  let pending: ChatFeedItem<InterruptKind, SpecialChatMessage> | null = null;
  let pendingInterrupt: { id: string; kind: InterruptKind; created_at?: string } | null = null;

  // Locate the newest real (non-pending, non-queued, non-plumbing) user message by both
  // position and timestamp so stale synthetic `pending-ev-*` daemon overlays never linger
  // above or below a newer delivered user message.
  let newestRealUserIdx = -1;
  let newestRealUserMs = Number.NEGATIVE_INFINITY;
  for (let i = 0; i < messages.length; i++) {
    const m = messages[i];
    if (m.role !== 'user' || m.queued || m.id.startsWith('pending-ev-')) continue;
    const raw = m.text || '';
    if (isHarnessPlumbingUserText(raw)) continue;
    const parsedInt = parseUserInterruptMarker(raw);
    if (parsedInt.isStandalone && parsedInt.kind) continue;
    newestRealUserIdx = i;
    if (m.created_at) {
      const ms = Date.parse(m.created_at);
      if (Number.isFinite(ms) && ms > newestRealUserMs) {
        newestRealUserMs = ms;
      }
    }
  }

  const flushPending = () => {
    if (pending) {
      items.push(pending);
      pending = null;
    }
  };

  const flushPendingInterruptAsDivider = () => {
    if (pendingInterrupt) {
      items.push({
        id: pendingInterrupt.id,
        role: 'system',
        text: interruptTagLabel(pendingInterrupt.kind, false),
        calls: [],
        thoughts: [],
        notes: [],
        created_at: pendingInterrupt.created_at,
        interruptedKind: pendingInterrupt.kind,
      });
      pendingInterrupt = null;
    }
  };

for (let i = 0; i < messages.length; i++) {
  const msg = messages[i];
  if (msg.role !== 'assistant') {
    if (msg.role === 'user' && isHarnessPlumbingUserText(msg.text || '')) {
      continue;
    }
    // Drop any synthetic `pending-ev-*` daemon overlay whose position or timestamp is older
    // than the newest non-pending delivered user message in the transcript.
    if (msg.role === 'user' && msg.id.startsWith('pending-ev-') && newestRealUserIdx !== -1) {
      if (i < newestRealUserIdx) {
        continue;
      }
      if (msg.created_at && Number.isFinite(newestRealUserMs)) {
        const evMs = Date.parse(msg.created_at);
        if (Number.isFinite(evMs) && evMs < newestRealUserMs) {
          continue;
        }
      }
    }
    // Keep queued prompts exclusively in the docked Queued Prompts tray (never duplicate in chat)
    if (
      isDuplicateQueuedTranscriptMessage(
        { id: msg.id, role: msg.role, text: msg.text ?? '', queued: msg.queued, images: msg.images },
        queuedNorms
      ) ||
      (msg.role === 'user' &&
        msg.id.startsWith('pending-ev-') &&
        queuedNorms.has(normalizeQueuedPromptText(msg.text || '', msg.images)))
    ) {
      continue;
    }
    flushPending();
    if (msg.role === 'user') {
      const parsedInt = parseUserInterruptMarker(msg.text || '');
      if (parsedInt.isStandalone && parsedInt.kind) {
        // Hold the interrupt marker: if a user message follows immediately, attach it
        // as a compact tag inside that user bubble; otherwise render as a subtle divider.
        if (pendingInterrupt) {
          flushPendingInterruptAsDivider();
        }
        pendingInterrupt = {
          id: msg.id,
          kind: parsedInt.kind,
          created_at: msg.created_at ?? undefined,
        };
        continue;
      }
      const attachedInterrupt = parsedInt.kind ?? pendingInterrupt?.kind;
      pendingInterrupt = null;
      const segments = parsePromptMessageSegments(parsedInt.cleanText);
      for (let segIdx = 0; segIdx < segments.length; segIdx++) {
        const parsedPrompt = segments[segIdx];
        items.push({
          id: segIdx === 0 ? msg.id : `${msg.id}#seg-${segIdx}`,
          role: 'user',
          text: parsedPrompt.cleanText,
          calls: [],
          thoughts: [],
          notes: [],
          model: msg.model ?? undefined,
          created_at: msg.created_at ?? undefined,
          queued: Boolean(msg.queued),
          images: segIdx === 0 ? msg.images : undefined,
          interruptedKind: segIdx === 0 ? attachedInterrupt : undefined,
          specialMessage: parsedPrompt.special ?? undefined,
          systemNotice: parsedPrompt.systemNotice ?? undefined,
        });
      }
      continue;
    }
    flushPendingInterruptAsDivider();
    items.push({
      id: msg.id,
      role: msg.role === 'error' || msg.role === 'system' ? msg.role : 'assistant',
      text: msg.text ?? '',
      calls: [],
      thoughts: [],
      notes: [],
      model: msg.model ?? undefined,
      created_at: msg.created_at ?? undefined,
      queued: Boolean(msg.queued),
      images: msg.images,
    });
    continue;
  }

  flushPendingInterruptAsDivider();

  const hasTools = Boolean(msg.tool_calls && msg.tool_calls.length > 0);
  const hasThought = Boolean(msg.thinking && msg.thinking.trim());
  const trimmedText = (msg.text || '').trim();
  const nextMsg = messages[i + 1];
  const nextIsAssistantTool =
    nextMsg?.role === 'assistant' &&
    (Boolean(nextMsg.tool_calls && nextMsg.tool_calls.length > 0) ||
      Boolean(nextMsg.thinking && nextMsg.thinking.trim()));

  if (!pending) {
    pending = {
      id: msg.id,
      role: 'assistant',
      text: '',
      calls: [],
      thoughts: [],
      notes: [],
      model: msg.model ?? undefined,
      created_at: msg.created_at ?? undefined,
    };
  }

  if (msg.model && !pending.model) pending.model = msg.model;
  if (msg.created_at) pending.created_at = msg.created_at;
  if (hasThought && msg.thinking) pending.thoughts.push(msg.thinking.trim());
  if (hasTools && msg.tool_calls) pending.calls.push(...msg.tool_calls);

  if (trimmedText) {
    // If followed by more tool calls in the same turn, fold brief transition text into activity notes;
    // otherwise attach it as the correlated response body of this assistant block!
    if ((hasTools || nextIsAssistantTool) && trimmedText.length < 180) {
      pending.notes.push(trimmedText);
    } else {
      pending.text = pending.text ? `${pending.text}\n\n${trimmedText}` : trimmedText;
      // If no further tool calls follow, close this correlated assistant block so subsequent
      // async wakeups (e.g. 10s timer notifications!) still appear as crisp separate replies.
      if (!nextIsAssistantTool) {
        flushPending();
      }
    }
  }
}

  flushPending();

  return { items, trailingInterrupt: pendingInterrupt };
}

/** Render a dangling interrupt marker as a standalone divider turn. */
export function trailingInterruptDivider(
  pending: NonNullable<CorrelateResult['trailingInterrupt']>
): ChatFeedItem<InterruptKind, SpecialChatMessage> {
  return {
    id: pending.id,
    role: 'system',
    text: interruptTagLabel(pending.kind, false),
    calls: [],
    thoughts: [],
    notes: [],
    created_at: pending.created_at,
    interruptedKind: pending.kind,
  };
}
