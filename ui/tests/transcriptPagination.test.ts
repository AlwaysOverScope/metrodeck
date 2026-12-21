import test from 'node:test';
import assert from 'node:assert/strict';
import {
  mergeTailTranscriptPage,
  prependOlderTranscriptPage,
  trimTranscriptWindowToTail,
  type PaginatedTranscriptMessage,
} from '../src/utils/transcriptPagination.ts';

function mkRange(start: number, end: number): PaginatedTranscriptMessage[] {
  const out: PaginatedTranscriptMessage[] = [];
  for (let i = start; i < end; i++) {
    out.push({
      id: `m-${i}`,
      role: i % 2 === 0 ? 'user' : 'assistant',
      text: `message ${i}`,
    });
  }
  return out;
}

test('recent-first tail load, prepend older page, and live tail refresh preserve loaded history', () => {
  // 1. Initial recent-first page: messages 60..100 of 100
  const initial = mergeTailTranscriptPage(undefined, {
    messages: mkRange(60, 100),
    totalCount: 100,
    startIndex: 60,
    hasMore: true,
  });
  assert.equal(initial.messages.length, 40);
  assert.equal(initial.startIndex, 60);
  assert.equal(initial.hasMore, true);
  assert.equal(initial.messages[0].id, 'm-60');
  assert.equal(initial.messages[39].id, 'm-99');

  // 2. User clicks "Load older" -> fetches 20..60
  const afterOlder = prependOlderTranscriptPage(initial, {
    messages: mkRange(20, 60),
    totalCount: 100,
    startIndex: 20,
    hasMore: true,
  });
  assert.equal(afterOlder.messages.length, 80);
  assert.equal(afterOlder.startIndex, 20);
  assert.equal(afterOlder.hasMore, true);
  assert.equal(afterOlder.messages[0].id, 'm-20');
  assert.equal(afterOlder.messages[79].id, 'm-99');

  // 3. Live poll arrives with 2 new messages (tail 62..102 of 102) -> MUST preserve 20..62!
  const afterLivePoll = mergeTailTranscriptPage(afterOlder, {
    messages: mkRange(62, 102),
    totalCount: 102,
    startIndex: 62,
    hasMore: true,
  });
  assert.equal(afterLivePoll.messages.length, 82);
  assert.equal(afterLivePoll.startIndex, 20);
  assert.equal(afterLivePoll.totalCount, 102);
  assert.equal(afterLivePoll.hasMore, true);
  assert.equal(afterLivePoll.messages[0].id, 'm-20');
  assert.equal(afterLivePoll.messages[81].id, 'm-101');

  // 4. Load final oldest page 0..20 -> hasMore becomes false
  const complete = prependOlderTranscriptPage(afterLivePoll, {
    messages: mkRange(0, 20),
    totalCount: 102,
    startIndex: 0,
    hasMore: false,
  });
  assert.equal(complete.messages.length, 102);
  assert.equal(complete.startIndex, 0);
  assert.equal(complete.hasMore, false);
  assert.equal(complete.messages[0].id, 'm-0');
  assert.equal(complete.messages[101].id, 'm-101');
});

test('mergeTailTranscriptPage stays backward-compatible with older daemons omitting pagination metadata', () => {
  const res = mergeTailTranscriptPage(undefined, {
    messages: mkRange(0, 12),
  });
  assert.equal(res.messages.length, 12);
  assert.equal(res.totalCount, 12);
  assert.equal(res.startIndex, 0);
  assert.equal(res.hasMore, false);
});

test('mergeTailTranscriptPage strips trailing synthetic pending-ev-* and queued overlays before stitching', () => {
  const prev = {
    messages: [
      ...mkRange(20, 60),
      { id: 'pending-ev-1', role: 'user', text: 'optimistic echo' },
      { id: 'q-overlay-1', role: 'user', text: 'queued follow up', queued: true },
    ],
    totalCount: 62,
    startIndex: 20,
    hasMore: true,
  };
  const merged = mergeTailTranscriptPage(prev, {
    messages: mkRange(58, 65),
    totalCount: 65,
    startIndex: 58,
    hasMore: true,
  });
  assert.equal(merged.startIndex, 20);
  assert.equal(merged.messages.length, 45);
  assert.ok(!merged.messages.some((m) => m.id.startsWith('pending-ev-') || m.queued));
  assert.equal(merged.messages[0].id, 'm-20');
  assert.equal(merged.messages[merged.messages.length - 1].id, 'm-64');
});

test('mergeTailTranscriptPage rejects disjoint gap stitching and replaces cleanly with incoming', () => {
  const prev = {
    messages: mkRange(20, 60),
    totalCount: 60,
    startIndex: 20,
    hasMore: true,
  };
  // Disjoint jump to 90..120 (gap of 30 messages, no shared ID anchor)
  const merged = mergeTailTranscriptPage(prev, {
    messages: mkRange(90, 120),
    totalCount: 120,
    startIndex: 90,
    hasMore: true,
  });
  assert.equal(merged.startIndex, 90);
  assert.equal(merged.totalCount, 120);
  assert.equal(merged.messages.length, 30);
  assert.equal(merged.messages[0].id, 'm-90');
  assert.equal(merged.messages[29].id, 'm-119');
});

test('mergeTailTranscriptPage deduplicates live ACP acp-u-*/acp-a-* seam transitioning to disk UUIDs', () => {
  // Scenario 1: Exact seam overlap where disk shifted startIndex and assigned UUIDs
  const prevExact = {
    messages: [
      ...mkRange(0, 10),
      { id: 'acp-u-10', role: 'user', text: 'Explain the bug' },
      { id: 'acp-a-11', role: 'assistant', text: 'The bug is a race condition in the merge seam.' },
    ],
    totalCount: 12,
    startIndex: 0,
    hasMore: false,
  };
  const mergedExact = mergeTailTranscriptPage(prevExact, {
    messages: [
      { id: 'uuid-10', role: 'user', text: 'Explain the bug' },
      { id: 'uuid-11', role: 'assistant', text: 'The bug is a race condition in the merge seam.' },
      { id: 'uuid-12', role: 'user', text: 'Now fix it' },
    ],
    totalCount: 14,
    startIndex: 11,
    hasMore: true,
  });
  assert.equal(
    mergedExact.messages.filter((m) => m.text === 'The bug is a race condition in the merge seam.').length,
    1,
    'ACP assistant response must not duplicate across live -> disk UUID transition'
  );
  assert.equal(
    mergedExact.messages.filter((m) => m.text === 'Explain the bug').length,
    1,
    'ACP user prompt must not duplicate across live -> disk UUID transition'
  );
  assert.equal(mergedExact.startIndex, 0);
  assert.equal(mergedExact.hasMore, false);

  // Scenario 2: Disk splits a live ACP assistant turn into multiple assistant blocks at the seam
  const prevSplit = {
    messages: [
      ...mkRange(0, 10),
      { id: 'acp-u-10', role: 'user', text: 'Run checks' },
      { id: 'acp-a-11', role: 'assistant', text: 'Running unit tests...\n\nAll 940 tests pass.' },
    ],
    totalCount: 12,
    startIndex: 0,
    hasMore: false,
  };
  const mergedSplit = mergeTailTranscriptPage(prevSplit, {
    messages: [
      { id: 'uuid-11a', role: 'assistant', text: 'Running unit tests...' },
      { id: 'uuid-11b', role: 'assistant', text: 'All 940 tests pass.' },
      { id: 'uuid-12', role: 'user', text: 'Ship it' },
    ],
    totalCount: 14,
    startIndex: 12,
    hasMore: true,
  });
  assert.ok(
    !mergedSplit.messages.some((m) => m.id === 'acp-a-11'),
    'live acp-a-* block must be stripped once disk UUID blocks replace it at the seam'
  );
  assert.ok(
    mergedSplit.messages.some((m) => m.id === 'acp-u-10'),
    'preceding user prompt not in incoming tail must be preserved'
  );
  assert.equal(mergedSplit.startIndex, 0);
  assert.equal(mergedSplit.hasMore, false);
});

test('trimTranscriptWindowToTail is a no-op below cap and trims oldest pages above cap', () => {
  const small = {
    messages: mkRange(100, 220),
    totalCount: 220,
    startIndex: 100,
    hasMore: true,
  };
  assert.equal(trimTranscriptWindowToTail(small, 90, 240), small);
  assert.equal(trimTranscriptWindowToTail(small, 0, 100), small);
  assert.equal(trimTranscriptWindowToTail(small, 120, 100), small);

  const expanded = {
    messages: mkRange(100, 360), // 260 messages (> 240)
    totalCount: 360,
    startIndex: 100,
    hasMore: true,
  };
  const trimmed = trimTranscriptWindowToTail(expanded, 90, 240);
  assert.equal(trimmed.messages.length, 90);
  assert.equal(trimmed.messages[0].id, 'm-270');
  assert.equal(trimmed.messages[89].id, 'm-359');
  assert.equal(trimmed.startIndex, 270);
  assert.equal(trimmed.totalCount, 360);
  assert.equal(trimmed.hasMore, true);

  // Even when a session started at index 0 with hasMore: false, trimming sets hasMore: true
  const fullLoaded = {
    messages: mkRange(0, 250),
    totalCount: 250,
    startIndex: 0,
    hasMore: false,
  };
  const trimmedFull = trimTranscriptWindowToTail(fullLoaded, 90, 240);
  assert.equal(trimmedFull.messages.length, 90);
  assert.equal(trimmedFull.startIndex, 160);
  assert.equal(trimmedFull.totalCount, 250);
  assert.equal(trimmedFull.hasMore, true);
  assert.equal(trimmedFull.messages[0].id, 'm-160');
});

test('prependOlderTranscriptPage transitions cleanly from lazy partial tail to canonical hydrated history', () => {
  // Initial lazy partial tail: startIndex=0, totalCount=75, hasMore=true, holding m-425..m-500
  const lazyTail = {
    messages: mkRange(425, 500),
    totalCount: 75,
    startIndex: 0,
    hasMore: true,
  };

  // User scrolls up -> backend hydrates full transcript via before_id=m-425 and returns canonical page
  const hydrated = prependOlderTranscriptPage(lazyTail, {
    messages: mkRange(350, 425),
    totalCount: 500,
    startIndex: 350,
    hasMore: true,
  });

  assert.equal(hydrated.startIndex, 350);
  assert.equal(hydrated.totalCount, 500);
  assert.equal(hydrated.hasMore, true);
  assert.equal(hydrated.messages.length, 150);
  assert.equal(hydrated.messages[0].id, 'm-350');
  assert.equal(hydrated.messages[74].id, 'm-424');
  assert.equal(hydrated.messages[75].id, 'm-425');
  assert.equal(hydrated.messages[149].id, 'm-499');

  // Also handles live message arriving during partial hydration without shrinking totalCount
  const lazyTailWithLive = {
    messages: mkRange(425, 501),
    totalCount: 76,
    startIndex: 0,
    hasMore: true,
  };
  const hydratedWithLive = prependOlderTranscriptPage(lazyTailWithLive, {
    messages: mkRange(350, 425),
    totalCount: 500,
    startIndex: 350,
    hasMore: true,
  });
  assert.equal(hydratedWithLive.startIndex, 350);
  assert.equal(hydratedWithLive.totalCount, 501);
  assert.equal(hydratedWithLive.messages.length, 151);

  // Deduplicates if older hydrated page overlaps boundary ID
  const withOverlap = prependOlderTranscriptPage(lazyTail, {
    messages: mkRange(350, 427),
    totalCount: 500,
    startIndex: 350,
    hasMore: true,
  });
  assert.equal(withOverlap.messages.length, 150);
  assert.equal(withOverlap.messages[74].id, 'm-424');
  assert.equal(withOverlap.messages[75].id, 'm-425');
});
