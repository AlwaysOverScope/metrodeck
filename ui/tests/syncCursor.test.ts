import test from 'node:test';
import assert from 'node:assert/strict';
import {
  normalizeSyncServerKey,
  reconcileCursorWithServerLatest,
  resolveInitialCursor,
  switchServerCursor,
} from '../src/utils/syncCursor.ts';

test('normalizeSyncServerKey trims trailing slashes and case-folds', () => {
  assert.equal(normalizeSyncServerKey('  HTTP://192.168.50.95:8420/// '), 'http://192.168.50.95:8420');
});

test('switching from high-seq homelab to low-seq local daemon isolates cursors per server', () => {
  const initial = resolveInitialCursor(
    { lastSeenSeq: 3708 },
    'http://192.168.50.95:8420/'
  );
  assert.equal(initial.lastSeenSeq, 3708);
  assert.equal(initial.seqByServer['http://192.168.50.95:8420'], 3708);

  // Switch to local daemon (never seen before) -> starts at 0 instead of 3708
  const onLocal = switchServerCursor(initial, 'http://127.0.0.1:8420');
  assert.equal(onLocal.changed, true);
  assert.equal(onLocal.lastSeenSeq, 0);
  assert.equal(onLocal.seqByServer['http://192.168.50.95:8420'], 3708);

  // Advance local daemon cursor to 28
  const afterLocalSync = {
    ...onLocal,
    lastSeenSeq: 28,
    seqByServer: { ...onLocal.seqByServer, [onLocal.activeServerKey]: 28 },
  };

  // Switch back to homelab -> restores 3708 cleanly
  const backToHomelab = switchServerCursor(afterLocalSync, 'http://192.168.50.95:8420');
  assert.equal(backToHomelab.changed, true);
  assert.equal(backToHomelab.lastSeenSeq, 3708);
  assert.equal(backToHomelab.seqByServer['http://127.0.0.1:8420'], 28);
});

test('reconcileCursorWithServerLatest detects DB reset / lower latest_seq and rewinds to 0', () => {
  // First pass: server only has latest_seq=12 while client thought it was at 3708
  const first = reconcileCursorWithServerLatest(3708, 12, null, false, false);
  assert.deepEqual(first, { nextSeq: 0, resetDetected: true });

  // Catch-up pass after rewind: server replays events up to 12
  const replay = reconcileCursorWithServerLatest(0, 12, 12, false, true);
  assert.deepEqual(replay, { nextSeq: 12, resetDetected: false });

  // Normal forward progression
  const normal = reconcileCursorWithServerLatest(12, 19, 19, false, false);
  assert.deepEqual(normal, { nextSeq: 19, resetDetected: false });

  // Paginated catch-up (hasMore=true) only advances to maxEventSeq
  const paged = reconcileCursorWithServerLatest(19, 500, 219, true, false);
  assert.deepEqual(paged, { nextSeq: 219, resetDetected: false });
});
