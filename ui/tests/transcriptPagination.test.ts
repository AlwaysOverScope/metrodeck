import test from 'node:test';
import assert from 'node:assert/strict';
import {
  mergeTailTranscriptPage,
  prependOlderTranscriptPage,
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
