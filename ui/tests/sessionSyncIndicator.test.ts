import assert from 'node:assert/strict';
import test from 'node:test';

import {
  BACKGROUND_COOLDOWN_MS,
  BACKGROUND_POLL_FRESH_MS,
  BACKGROUND_STALL_DELAY_MS,
  IMPORTANT_SYNC_DELAY_MS,
  MIN_VISIBLE_DWELL_MS,
  RESUME_FRESH_MS,
  RESUME_IMPORTANT_AWAY_MS,
  SWITCH_FRESH_MS,
  evaluateSessionSyncIndicator,
  mergeSessionSyncReason,
  shouldSkipRedundantTranscriptFetch,
  type RedundantFetchCheckInput,
  type SessionSyncIndicatorInput,
} from '../src/utils/sessionSyncIndicator.ts';

const BASE_INDICATOR: SessionSyncIndicatorInput = {
  agentId: 'agent-1',
  showsSkeleton: false,
  clientOffline: false,
  syncState: 'live_sse',
  hasContent: true,
  inFlightStartedAt: null,
  inFlightReason: null,
  reconnectingSince: null,
  visibleSince: null,
  lastVisibleReason: null,
  lastVisibleTone: null,
  lastBackgroundHiddenAt: null,
  nowMs: 10_000,
};

const BASE_REDUNDANT: RedundantFetchCheckInput = {
  reason: 'switch',
  nowMs: 50_000,
  lastFullFetchedAtMs: 49_000,
  hasFullCache: true,
  hasError: false,
  forceScroll: false,
  liveSseHealthy: true,
  sessionStatus: 'idle',
  hasActiveGoal: false,
  isFinalizing: false,
};

test('mergeSessionSyncReason preserves the highest-priority sync trigger', () => {
  assert.equal(mergeSessionSyncReason(null, 'background'), 'background');
  assert.equal(mergeSessionSyncReason('background', 'switch'), 'switch');
  assert.equal(mergeSessionSyncReason('switch', 'background'), 'switch');
  assert.equal(mergeSessionSyncReason('switch', 'reconnect'), 'reconnect');
  assert.equal(mergeSessionSyncReason('reconnect', 'manual'), 'manual');
  assert.equal(mergeSessionSyncReason('manual', 'resume'), 'manual');
});

test('fast important syncs (< IMPORTANT_SYNC_DELAY_MS) stay hidden so fast switches never flicker', () => {
  const view = evaluateSessionSyncIndicator({
    ...BASE_INDICATOR,
    inFlightStartedAt: 10_000,
    inFlightReason: 'switch',
    nowMs: 10_000 + IMPORTANT_SYNC_DELAY_MS - 50,
  });
  assert.equal(view.visible, false);
  assert.equal(view.nextCheckInMs, 50);
});

test('important syncs that take >= IMPORTANT_SYNC_DELAY_MS surface a calm Syncing pill', () => {
  for (const reason of ['switch', 'reconnect', 'resume', 'manual'] as const) {
    const view = evaluateSessionSyncIndicator({
      ...BASE_INDICATOR,
      inFlightStartedAt: 10_000,
      inFlightReason: reason,
      nowMs: 10_000 + IMPORTANT_SYNC_DELAY_MS,
    });
    assert.equal(view.visible, true, reason);
    assert.equal(view.label, 'Syncing…');
    assert.equal(view.tone, 'syncing');
    assert.equal(view.nextCheckInMs, null);
  }
});

test('routine background syncs are suppressed until they genuinely stall', () => {
  const beforeStall = evaluateSessionSyncIndicator({
    ...BASE_INDICATOR,
    inFlightStartedAt: 10_000,
    inFlightReason: 'background',
    nowMs: 10_000 + BACKGROUND_STALL_DELAY_MS - 100,
  });
  assert.equal(beforeStall.visible, false);
  assert.equal(beforeStall.nextCheckInMs, 100);

  const atStall = evaluateSessionSyncIndicator({
    ...BASE_INDICATOR,
    inFlightStartedAt: 10_000,
    inFlightReason: 'background',
    nowMs: 10_000 + BACKGROUND_STALL_DELAY_MS,
  });
  assert.equal(atStall.visible, true);
  assert.equal(atStall.label, 'Syncing…');
});

test('background stall cooldown prevents repeated blinking on sluggish hosts, while important syncs bypass it', () => {
  const suppressed = evaluateSessionSyncIndicator({
    ...BASE_INDICATOR,
    inFlightStartedAt: 20_000,
    inFlightReason: 'background',
    lastBackgroundHiddenAt: 20_000 - 2_000,
    nowMs: 20_000 + BACKGROUND_STALL_DELAY_MS,
  });
  assert.equal(suppressed.visible, false);
  assert.equal(suppressed.nextCheckInMs, null);

  const afterCooldown = evaluateSessionSyncIndicator({
    ...BASE_INDICATOR,
    inFlightStartedAt: 20_000,
    inFlightReason: 'background',
    lastBackgroundHiddenAt: 20_000 - BACKGROUND_COOLDOWN_MS,
    nowMs: 20_000 + BACKGROUND_STALL_DELAY_MS,
  });
  assert.equal(afterCooldown.visible, true);

  const importantBypassesCooldown = evaluateSessionSyncIndicator({
    ...BASE_INDICATOR,
    inFlightStartedAt: 20_000,
    inFlightReason: 'switch',
    lastBackgroundHiddenAt: 20_000 - 1_000,
    nowMs: 20_000 + IMPORTANT_SYNC_DELAY_MS,
  });
  assert.equal(importantBypassesCooldown.visible, true);
});

test('minimum dwell holds a visible pill briefly after completion so it never flashes for 1 frame', () => {
  const holding = evaluateSessionSyncIndicator({
    ...BASE_INDICATOR,
    inFlightStartedAt: null,
    inFlightReason: null,
    visibleSince: 10_500,
    lastVisibleReason: 'switch',
    lastVisibleTone: 'syncing',
    nowMs: 10_500 + MIN_VISIBLE_DWELL_MS - 120,
  });
  assert.equal(holding.visible, true);
  assert.equal(holding.nextCheckInMs, 120);

  const done = evaluateSessionSyncIndicator({
    ...BASE_INDICATOR,
    inFlightStartedAt: null,
    inFlightReason: null,
    visibleSince: 10_500,
    lastVisibleReason: 'switch',
    lastVisibleTone: 'syncing',
    nowMs: 10_500 + MIN_VISIBLE_DWELL_MS,
  });
  assert.equal(done.visible, false);
  assert.equal(done.nextCheckInMs, null);
});

test('skeleton loader and offline state suppress the header sync pill (no duplicates)', () => {
  assert.equal(
    evaluateSessionSyncIndicator({
      ...BASE_INDICATOR,
      showsSkeleton: true,
      inFlightStartedAt: 1_000,
      inFlightReason: 'switch',
    }).visible,
    false
  );
  assert.equal(
    evaluateSessionSyncIndicator({
      ...BASE_INDICATOR,
      clientOffline: true,
      inFlightStartedAt: 1_000,
      inFlightReason: 'switch',
    }).visible,
    false
  );
  assert.equal(
    evaluateSessionSyncIndicator({
      ...BASE_INDICATOR,
      syncState: 'offline',
      inFlightStartedAt: 1_000,
      inFlightReason: 'reconnect',
    }).visible,
    false
  );
});

test('reconnecting while viewing cached content shows Reconnecting pill after delay', () => {
  const waiting = evaluateSessionSyncIndicator({
    ...BASE_INDICATOR,
    syncState: 'reconnecting',
    reconnectingSince: 10_000,
    nowMs: 10_000 + IMPORTANT_SYNC_DELAY_MS - 10,
  });
  assert.equal(waiting.visible, false);
  assert.equal(waiting.nextCheckInMs, 10);

  const visible = evaluateSessionSyncIndicator({
    ...BASE_INDICATOR,
    syncState: 'reconnecting',
    reconnectingSince: 10_000,
    nowMs: 10_000 + IMPORTANT_SYNC_DELAY_MS,
  });
  assert.equal(visible.visible, true);
  assert.equal(visible.label, 'Reconnecting…');
  assert.equal(visible.tone, 'reconnecting');
});

test('shouldSkipRedundantTranscriptFetch skips pointless refetches on fresh idle live-SSE sessions', () => {
  // Rapid click back-and-forth within SWITCH_FRESH_MS on a fresh idle session
  assert.equal(shouldSkipRedundantTranscriptFetch(BASE_REDUNDANT), true);
  assert.equal(
    shouldSkipRedundantTranscriptFetch({
      ...BASE_REDUNDANT,
      lastFullFetchedAtMs: BASE_REDUNDANT.nowMs - SWITCH_FRESH_MS,
    }),
    false
  );

  // Brief alt-tab resume skips if fresh, long sleep resume always fetches
  assert.equal(
    shouldSkipRedundantTranscriptFetch({
      ...BASE_REDUNDANT,
      reason: 'resume',
      awayMs: 2_000,
      lastFullFetchedAtMs: BASE_REDUNDANT.nowMs - (RESUME_FRESH_MS - 500),
    }),
    true
  );
  assert.equal(
    shouldSkipRedundantTranscriptFetch({
      ...BASE_REDUNDANT,
      reason: 'resume',
      awayMs: RESUME_IMPORTANT_AWAY_MS,
      lastFullFetchedAtMs: BASE_REDUNDANT.nowMs - 500,
    }),
    false
  );

  // Routine idle poll skips if recently refreshed
  assert.equal(
    shouldSkipRedundantTranscriptFetch({
      ...BASE_REDUNDANT,
      reason: 'background',
      lastFullFetchedAtMs: BASE_REDUNDANT.nowMs - (BACKGROUND_POLL_FRESH_MS - 1000),
    }),
    true
  );

  // Never skip manual/reconnect, active/working sessions, partial caches, errors, or non-SSE
  for (const override of [
    { reason: 'manual' as const },
    { reason: 'reconnect' as const },
    { sessionStatus: 'working' },
    { sessionStatus: 'waiting_on_subagents' },
    { sessionStatus: 'needs_input' },
    { hasFullCache: false },
    { hasError: true },
    { forceScroll: true },
    { liveSseHealthy: false },
    { hasActiveGoal: true },
    { isFinalizing: true },
  ]) {
    assert.equal(
      shouldSkipRedundantTranscriptFetch({ ...BASE_REDUNDANT, ...override }),
      false,
      JSON.stringify(override)
    );
  }
});
