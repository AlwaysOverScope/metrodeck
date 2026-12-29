/**
 * What the chat stage should show while a session's messages are still on their way.
 *
 * There was already a skeleton for the plain case, but it was suppressed whenever the sync
 * connection was down or coming back:
 *
 *     if (isClientOffline() || syncState === 'offline' || syncState === 'reconnecting') return false;
 *
 * So the one moment the reader most needs to be told something is happening — the app actively
 * trying to reconnect and pull the history in — was the moment the stage fell through to a
 * welcome screen showing nothing but the session's name. It reads as an empty session rather
 * than a pending one.
 *
 * The suppression was not wrong, just too blunt: an endless spinner for a transcript that cannot
 * arrive is worse than silence. So the distinction here is between *trying* and *not trying*,
 * which is the thing the old boolean could not express.
 */

export type TranscriptLoadState =
  /** There is something to render, or nothing left to wait for. */
  | 'ready'
  /** Connected, and the transcript is on its way. */
  | 'loading'
  /** Not connected, but actively working on it — worth a spinner, because it may yet arrive. */
  | 'connecting'
  /** Not connected and not retrying. A spinner here would be a lie. */
  | 'offline'
  /** The last transcript fetch failed with no cached messages to show; offer an honest Retry. */
  | 'error';

export interface TranscriptLoadInput {
  /** Any turn, pending prompt, or cached message already on screen. */
  hasContent: boolean;
  /** A transcript request is in flight for this session. */
  inFlight: boolean;
  /** This session has been fetched at least once since the app started. */
  fetched: boolean;
  /** A stored snapshot exists, so something can be shown even while offline. */
  hasCache: boolean;
  /** The device reports no network at all. */
  clientOffline: boolean;
  /** The sync engine's own view of the connection. */
  syncState: string;
  /** True when the last fetch failed and should show an honest error + Retry instead of empty/skeleton. */
  hasError?: boolean;
}

/** Sync states where the engine is still actively trying to get back. */
const RETRYING_STATES = new Set(['reconnecting', 'ambiguous_retry', 'syncing']);

export function transcriptLoadState(input: TranscriptLoadInput): TranscriptLoadState {
  // Anything on screen outranks every connection state: a cached transcript is worth more than a
  // note about the network, and the sync banner reports the connection in its own right.
  if (input.hasContent) return 'ready';

  if (input.clientOffline || input.syncState === 'offline') {
    return 'offline';
  }

  // A request already out means the connection is working well enough to have made it, whatever
  // the engine's state says — so it is a plain load, not a reconnect.
  if (input.inFlight) return 'loading';

  // An explicit fetch error with nothing cached should surface honestly with a Retry button
  // rather than falling through to a blank Welcome screen or an infinite "Reconnecting…" skeleton.
  if (input.hasError && !input.hasCache) return 'error';

  if (RETRYING_STATES.has(input.syncState)) return 'connecting';

  // Nothing fetched and nothing stored: the fetch has not been dispatched yet, which happens for
  // a frame or two after switching sessions.
  if (!input.fetched && !input.hasCache) return 'loading';

  return 'ready';
}

/** Whether the stage should show the skeleton — both pending states, not just the connected one. */
export function transcriptShowsSkeleton(state: TranscriptLoadState): boolean {
  return state === 'loading' || state === 'connecting';
}

/**
 * The line above the skeleton.
 *
 * Named for the session while loading, because several sessions can be mid-load and the reader
 * wants to know this one is theirs. Named for the problem while connecting, because that is the
 * part that is not obvious and the part they can act on.
 */
export function transcriptLoadLabel(state: TranscriptLoadState, sessionLabel: string): string {
  if (state === 'connecting') return 'Reconnecting to sync messages…';
  if (state === 'error') return 'Could not load messages';
  const trimmed = sessionLabel.trim();
  return trimmed ? `Loading ${trimmed}…` : 'Loading messages…';
}

const TRANSIENT_TRANSPORT_RE =
  /\b(aborted|abort|timed?\s*out|timeout|failed to fetch|load failed|networkerror|network error|connection refused|connection reset|econnrefused|econnreset|bad gateway|service unavailable|gateway timeout|http\s*50[234]|overloaded|database is locked|post failed:|get failed:)\b/i;

/**
 * Normalizes a transcript fetch failure into a calm, readable subway-mode message so an
 * overloaded or transiently unreachable VM never renders raw browser exceptions
 * (`signal is aborted without reason`, HTML 502 bodies, etc.) inside the chat stage.
 */
export function formatTranscriptFetchError(err: unknown): string {
  const raw = (err instanceof Error ? err.message : String(err ?? '')).trim();
  if (!raw || TRANSIENT_TRANSPORT_RE.test(raw) || raw.startsWith('<')) {
    return 'Machine is temporarily busy or unreachable — messages you send will queue safely and sync once it responds.';
  }
  const singleLine = raw.replace(/\s+/g, ' ');
  return singleLine.length > 180 ? `${singleLine.slice(0, 177)}…` : singleLine;
}

/**
 * Formats a sync-engine transport error for the compact offline/reconnecting banner so raw
 * browser abort exceptions or long proxy payloads never blow up the header layout.
 */
export function formatSubwaySyncError(err: string | null | undefined): string | null {
  const raw = (err ?? '').trim();
  if (!raw) return null;
  if (/abort|timed?\s*out|timeout/i.test(raw)) return 'connection timed out';
  if (/failed to fetch|load failed|network/i.test(raw)) return 'connection dropped';
  if (/http\s*50[234]|bad gateway|service unavailable|gateway timeout|overloaded/i.test(raw)) {
    return 'machine busy';
  }
  if (raw.startsWith('<')) return 'machine temporarily unreachable';
  const singleLine = raw.replace(/\s+/g, ' ');
  return singleLine.length > 80 ? `${singleLine.slice(0, 77)}…` : singleLine;
}
