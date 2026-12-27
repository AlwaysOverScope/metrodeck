import assert from 'node:assert/strict';
import test from 'node:test';

import {
  formatSubwaySyncError,
  formatTranscriptFetchError,
  transcriptLoadLabel,
  transcriptLoadState,
  transcriptShowsSkeleton,
  type TranscriptLoadInput,
} from '../src/utils/transcriptLoadState.ts';

/**
 * What the chat stage shows while messages are still arriving.
 *
 * The skeleton existed but was suppressed whenever the sync connection was down or coming back,
 * so the moment the reader most needed to be told something was happening looked identical to an
 * empty session. These tests are mostly about keeping the three pending cases distinct: trying
 * while connected, trying while reconnecting, and not trying at all.
 */

/** Switched to a session that has never been fetched, with a healthy connection. */
const FRESH: TranscriptLoadInput = {
  hasContent: false,
  inFlight: false,
  fetched: false,
  hasCache: false,
  clientOffline: false,
  syncState: 'live_sse',
};

test('a session with nothing fetched yet is loading', () => {
  assert.equal(transcriptLoadState(FRESH), 'loading');
});

test('a request in flight is loading', () => {
  assert.equal(transcriptLoadState({ ...FRESH, inFlight: true, fetched: true }), 'loading');
});

test('reconnecting is its own state, not silence', () => {
  // The reported bug: this returned false from the old boolean, so the stage showed a welcome
  // screen with just the session name while the app was actively pulling the history in.
  for (const syncState of ['reconnecting', 'ambiguous_retry', 'syncing']) {
    assert.equal(transcriptLoadState({ ...FRESH, syncState }), 'connecting', syncState);
  }
});

test('both pending states show the skeleton', () => {
  assert.equal(transcriptShowsSkeleton('loading'), true);
  assert.equal(transcriptShowsSkeleton('connecting'), true);
  assert.equal(transcriptShowsSkeleton('offline'), false, 'nothing is coming, so no spinner');
  assert.equal(transcriptShowsSkeleton('ready'), false);
});

test('a request already out counts as loading whatever the engine thinks', () => {
  // The engine's state lags its own sockets. A request that made it out is better evidence of a
  // working connection than a label that has not caught up, and "Loading" is the kinder of the
  // two to be wrong about.
  assert.equal(
    transcriptLoadState({ ...FRESH, inFlight: true, syncState: 'reconnecting' }),
    'loading'
  );
});

test('offline is not a spinner', () => {
  // The honest case for staying quiet: nothing is being attempted, so a spinner would promise
  // something that is not going to happen.
  assert.equal(transcriptLoadState({ ...FRESH, syncState: 'offline' }), 'offline');
  assert.equal(transcriptLoadState({ ...FRESH, clientOffline: true }), 'offline');
});

test('the device being offline outranks a hopeful sync state', () => {
  assert.equal(
    transcriptLoadState({ ...FRESH, clientOffline: true, syncState: 'reconnecting' }),
    'offline'
  );
});

test('anything already on screen outranks every connection state', () => {
  // A cached transcript is worth more than a note about the network, and the sync banner reports
  // the connection in its own right — two places saying it is one too many.
  for (const extra of [
    { syncState: 'offline' },
    { syncState: 'reconnecting' },
    { clientOffline: true },
    { inFlight: true },
  ]) {
    assert.equal(
      transcriptLoadState({ ...FRESH, hasContent: true, ...extra }),
      'ready',
      JSON.stringify(extra)
    );
  }
});

test('a fetched session with no messages is ready, not stuck loading', () => {
  // A genuinely empty session has to reach the welcome screen, or a new session would spin
  // forever on its own emptiness.
  assert.equal(transcriptLoadState({ ...FRESH, fetched: true }), 'ready');
});

test('a cached session is not left waiting on a fetch that never came', () => {
  assert.equal(transcriptLoadState({ ...FRESH, hasCache: true }), 'ready');
});

test('the label names the session while loading and the problem while connecting', () => {
  assert.equal(transcriptLoadLabel('loading', 'metrodeck-ui-ux'), 'Loading metrodeck-ui-ux…');
  // Several sessions can be mid-load, so the session name is what makes this one identifiable —
  // but a connection problem is the part that is not obvious and that the reader can act on.
  assert.equal(transcriptLoadLabel('connecting', 'metrodeck-ui-ux'), 'Reconnecting to sync messages…');
});

test('a session with no label still gets a sentence', () => {
  for (const label of ['', '   ']) {
    assert.equal(transcriptLoadLabel('loading', label), 'Loading messages…');
  }
});

test('empty-cache fetch failure surfaces honest error state instead of blank welcome or stuck skeleton', () => {
  assert.equal(transcriptLoadState({ ...FRESH, hasError: true }), 'error');
  assert.equal(
    transcriptLoadState({ ...FRESH, hasError: true, syncState: 'reconnecting' }),
    'error'
  );
  assert.equal(transcriptShowsSkeleton('error'), false);
  assert.equal(transcriptLoadLabel('error', 'session-a'), 'Could not load messages');

  // Active retry (inFlight) returns to loading; cached/rendered content still wins
  assert.equal(transcriptLoadState({ ...FRESH, hasError: true, inFlight: true }), 'loading');
  assert.equal(transcriptLoadState({ ...FRESH, hasError: true, hasContent: true }), 'ready');
  assert.equal(transcriptLoadState({ ...FRESH, hasError: true, hasCache: true }), 'ready');
});

test('formatTranscriptFetchError and formatSubwaySyncError sanitize raw abort and overload errors', () => {
  const friendly =
    'Machine is temporarily busy or unreachable — messages you send will queue safely and sync once it responds.';
  for (const raw of [
    new Error('The user aborted a request.'),
    new Error('signal is aborted without reason'),
    new Error('Failed to fetch'),
    new Error('HTTP 502'),
    new Error("peer 'homelab-vm' GET failed: operation timed out"),
    '<html><body>504 Gateway Time-out</body></html>',
  ]) {
    assert.equal(formatTranscriptFetchError(raw), friendly);
  }
  assert.equal(formatTranscriptFetchError(new Error('Invalid session id')), 'Invalid session id');

  assert.equal(formatSubwaySyncError('The user aborted a request.'), 'connection timed out');
  assert.equal(formatSubwaySyncError('Failed to fetch'), 'connection dropped');
  assert.equal(formatSubwaySyncError('HTTP 503 Service Unavailable'), 'machine busy');
  assert.equal(formatSubwaySyncError(''), null);
});
