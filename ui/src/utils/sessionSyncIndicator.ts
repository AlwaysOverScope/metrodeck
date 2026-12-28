/**
 * Calm, anti-spam session sync indicator & redundant-fetch guard.
 *
 * Goals:
 * 1. Never leave the user staring at stale/cached messages wondering if the session is frozen
 *    when an important sync (session switch, reconnect, wake from sleep, manual retry) takes
 *    noticeable time.
 * 2. Never spam or flicker "Syncing…" on fast local fetches (< 450ms) or routine background
 *    polls / SSE ticks.
 * 3. Once shown, hold a short minimum dwell time so the pill never flashes for a single frame,
 *    while clearing immediately when the user switches to a different session.
 */

export type SessionSyncReason =
  | 'switch'
  | 'reconnect'
  | 'resume'
  | 'manual'
  | 'background';

export const IMPORTANT_SYNC_DELAY_MS = 450;
export const BACKGROUND_STALL_DELAY_MS = 2200;
export const MIN_VISIBLE_DWELL_MS = 400;
export const BACKGROUND_COOLDOWN_MS = 12_000;
export const RESUME_IMPORTANT_AWAY_MS = 10_000;

export const SWITCH_FRESH_MS = 4_000;
export const RESUME_FRESH_MS = 10_000;
export const BACKGROUND_POLL_FRESH_MS = 12_000;

const REASON_PRIORITY: Record<SessionSyncReason, number> = {
  background: 1,
  resume: 2,
  switch: 3,
  reconnect: 4,
  manual: 5,
};

const QUIET_SESSION_STATUSES = new Set(['idle', 'completed', 'stopped']);
const RECONNECTING_SYNC_STATES = new Set(['reconnecting', 'ambiguous_retry']);

export function sessionSyncReasonPriority(reason: SessionSyncReason): number {
  return REASON_PRIORITY[reason];
}

export function mergeSessionSyncReason(
  current: SessionSyncReason | null | undefined,
  incoming: SessionSyncReason
): SessionSyncReason {
  if (!current) return incoming;
  return REASON_PRIORITY[incoming] > REASON_PRIORITY[current] ? incoming : current;
}

export function isImportantSyncReason(reason: SessionSyncReason): boolean {
  return reason !== 'background';
}

export interface RedundantFetchCheckInput {
  reason: SessionSyncReason;
  nowMs: number;
  lastFullFetchedAtMs: number | null;
  hasFullCache: boolean;
  hasError: boolean;
  forceScroll: boolean;
  liveSseHealthy: boolean;
  sessionStatus: string | undefined;
  hasActiveGoal: boolean;
  isFinalizing: boolean;
  /** Milliseconds the tab/view was hidden before resuming (only relevant for 'resume'). */
  awayMs?: number;
}

/**
 * Decide whether a routine/switch/resume transcript fetch can be safely skipped because the
 * active session already has a fresh full transcript and live SSE is delivering updates.
 */
export function shouldSkipRedundantTranscriptFetch(input: RedundantFetchCheckInput): boolean {
  if (input.reason === 'manual' || input.reason === 'reconnect') return false;
  if (input.forceScroll || input.hasError || !input.hasFullCache) return false;
  if (!input.liveSseHealthy) return false;
  if (input.hasActiveGoal || input.isFinalizing) return false;
  if (!input.sessionStatus || !QUIET_SESSION_STATUSES.has(input.sessionStatus)) return false;
  if (input.lastFullFetchedAtMs === null) return false;

  const ageMs = Math.max(0, input.nowMs - input.lastFullFetchedAtMs);
  if (input.reason === 'switch') {
    return ageMs < SWITCH_FRESH_MS;
  }
  if (input.reason === 'resume') {
    const away = input.awayMs ?? 0;
    return away < RESUME_IMPORTANT_AWAY_MS && ageMs < RESUME_FRESH_MS;
  }
  // 'background' periodic poll tick
  return ageMs < BACKGROUND_POLL_FRESH_MS;
}

export interface SessionSyncIndicatorInput {
  agentId: string | null;
  showsSkeleton: boolean;
  clientOffline: boolean;
  syncState: string;
  hasContent: boolean;
  inFlightStartedAt: number | null;
  inFlightReason: SessionSyncReason | null;
  reconnectingSince: number | null;
  visibleSince: number | null;
  lastVisibleReason: SessionSyncReason | null;
  lastVisibleTone: 'syncing' | 'reconnecting' | null;
  lastBackgroundHiddenAt: number | null;
  nowMs: number;
}

export interface SessionSyncIndicatorView {
  visible: boolean;
  label: 'Syncing…' | 'Reconnecting…';
  tone: 'syncing' | 'reconnecting';
  tooltip: string;
  /** Delay in ms before the state could transition (show delay or dwell end), or null. */
  nextCheckInMs: number | null;
}

export function sessionSyncTooltip(
  reason: SessionSyncReason | null,
  tone: 'syncing' | 'reconnecting'
): string {
  if (tone === 'reconnecting') {
    return 'Reconnecting to host and catching up missed messages';
  }
  switch (reason) {
    case 'switch':
      return 'Syncing latest messages for this session';
    case 'reconnect':
      return 'Catching up messages after reconnecting';
    case 'resume':
      return 'Catching up messages received while away';
    case 'manual':
      return 'Refreshing session transcript';
    case 'background':
      return 'Host is taking longer than usual to sync this session';
    default:
      return 'Syncing session messages';
  }
}

export function evaluateSessionSyncIndicator(
  input: SessionSyncIndicatorInput
): SessionSyncIndicatorView {
  const hidden: SessionSyncIndicatorView = {
    visible: false,
    label: 'Syncing…',
    tone: 'syncing',
    tooltip: '',
    nextCheckInMs: null,
  };

  if (
    !input.agentId ||
    input.showsSkeleton ||
    input.clientOffline ||
    input.syncState === 'offline'
  ) {
    return hidden;
  }

  const isGlobalReconnecting = RECONNECTING_SYNC_STATES.has(input.syncState);

  // Case 1: Active session transcript fetch is currently in flight.
  if (input.inFlightStartedAt !== null && input.inFlightReason !== null) {
    const reason = input.inFlightReason;
    const elapsedMs = Math.max(0, input.nowMs - input.inFlightStartedAt);
    const delayMs =
      reason === 'background' ? BACKGROUND_STALL_DELAY_MS : IMPORTANT_SYNC_DELAY_MS;

    // Suppress repeated background-stall blinking during cooldown unless already visible.
    if (
      reason === 'background' &&
      input.visibleSince === null &&
      input.lastBackgroundHiddenAt !== null &&
      input.nowMs - input.lastBackgroundHiddenAt < BACKGROUND_COOLDOWN_MS
    ) {
      return hidden;
    }

    const tone: 'syncing' | 'reconnecting' = isGlobalReconnecting
      ? 'reconnecting'
      : 'syncing';
    const label = tone === 'reconnecting' ? 'Reconnecting…' : 'Syncing…';

    if (input.visibleSince !== null || elapsedMs >= delayMs) {
      return {
        visible: true,
        label,
        tone,
        tooltip: sessionSyncTooltip(reason, tone),
        nextCheckInMs: null,
      };
    }

    return {
      ...hidden,
      nextCheckInMs: Math.max(1, delayMs - elapsedMs),
    };
  }

  // Case 2: No transcript GET in flight yet, but daemon sync is actively reconnecting while
  // the user is viewing cached messages.
  if (isGlobalReconnecting && input.hasContent && input.reconnectingSince !== null) {
    const elapsedMs = Math.max(0, input.nowMs - input.reconnectingSince);
    if (input.visibleSince !== null || elapsedMs >= IMPORTANT_SYNC_DELAY_MS) {
      return {
        visible: true,
        label: 'Reconnecting…',
        tone: 'reconnecting',
        tooltip: sessionSyncTooltip('reconnect', 'reconnecting'),
        nextCheckInMs: null,
      };
    }
    return {
      ...hidden,
      nextCheckInMs: Math.max(1, IMPORTANT_SYNC_DELAY_MS - elapsedMs),
    };
  }

  // Case 3: Sync just finished — hold minimum visible dwell so it never flashes for 1 frame.
  if (input.visibleSince !== null) {
    const shownForMs = Math.max(0, input.nowMs - input.visibleSince);
    if (shownForMs < MIN_VISIBLE_DWELL_MS) {
      const tone = input.lastVisibleTone ?? 'syncing';
      return {
        visible: true,
        label: tone === 'reconnecting' ? 'Reconnecting…' : 'Syncing…',
        tone,
        tooltip: sessionSyncTooltip(input.lastVisibleReason, tone),
        nextCheckInMs: Math.max(1, MIN_VISIBLE_DWELL_MS - shownForMs),
      };
    }
  }

  return hidden;
}
