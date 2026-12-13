import assert from 'node:assert/strict';
import test from 'node:test';

import {
  newestFeedTimestamp,
  resolveUnreadBoundary,
  shouldMarkRead,
  type UnreadCandidate,
} from '../src/utils/unreadDivider.ts';

/**
 * The "new messages" divider, Discord style.
 *
 * The property most of these protect is that the line **holds still** while you read. A boundary
 * recomputed every render slides down the feed as more arrives and never lets you find your
 * place, which is worse than having no line at all.
 */

const T = (n: number) => `2026-12-13T10:0${n}:00.000Z`;

/** Read up to the second turn; two assistant replies landed afterwards. */
const FEED: UnreadCandidate[] = [
  { id: 'u1', role: 'user', createdAt: T(1) },
  { id: 'a1', role: 'assistant', createdAt: T(2) },
  { id: 'a2', role: 'assistant', createdAt: T(3) },
  { id: 'a3', role: 'assistant', createdAt: T(4) },
];

test('the divider lands on the first message arriving after the last read', () => {
  assert.equal(resolveUnreadBoundary({ items: FEED, lastReadAt: T(2) }), 'a2');
});

test('nothing newer means no divider', () => {
  assert.equal(resolveUnreadBoundary({ items: FEED, lastReadAt: T(4) }), null);
  assert.equal(resolveUnreadBoundary({ items: FEED, lastReadAt: T(9) }), null);
});

test('a session never visited gets no divider', () => {
  // Everything is unread in a strict sense, but a line above the entire history says nothing.
  // The marker is set during this visit, so the next one is meaningful.
  for (const lastReadAt of [null, undefined, '']) {
    assert.equal(resolveUnreadBoundary({ items: FEED, lastReadAt }), null, String(lastReadAt));
  }
});

test('the line stays where it was while you read past it', () => {
  // The whole point. Once this visit has a boundary it keeps it, even as the marker advances
  // and even as more arrives below.
  const pinned = resolveUnreadBoundary({ items: FEED, lastReadAt: T(2) });
  assert.equal(pinned, 'a2');
  const later = resolveUnreadBoundary({
    items: [...FEED, { id: 'a4', role: 'assistant', createdAt: T(5) }],
    lastReadAt: T(5),
    pinnedId: pinned,
  });
  assert.equal(later, 'a2', 'the line moved while the reader was still on it');
});

test('a pinned boundary is dropped once its message is gone', () => {
  // Switching sessions, or history being trimmed, must not leave a divider pointing at nothing.
  const out = resolveUnreadBoundary({
    items: FEED,
    lastReadAt: T(4),
    pinnedId: 'no-longer-here',
  });
  assert.equal(out, null);
});

test('your own prompts are never unread', () => {
  // Sending one means you were present. A divider above your own message is nonsense.
  const items: UnreadCandidate[] = [
    { id: 'a1', role: 'assistant', createdAt: T(1) },
    { id: 'u2', role: 'user', createdAt: T(3) },
    { id: 'a2', role: 'assistant', createdAt: T(4) },
  ];
  assert.equal(resolveUnreadBoundary({ items, lastReadAt: T(2) }), 'a2');
});

test('items without a timestamp cannot be the boundary', () => {
  // Local echoes and dividers carry no clock; anchoring to one would put the line in a spot that
  // moves as soon as the real message arrives.
  const items: UnreadCandidate[] = [
    { id: 'a1', role: 'assistant', createdAt: T(1) },
    { id: 'pending', role: 'assistant' },
    { id: 'a2', role: 'assistant', createdAt: T(4) },
  ];
  assert.equal(resolveUnreadBoundary({ items, lastReadAt: T(2) }), 'a2');
});

test('a malformed timestamp is ignored rather than read as 1970', () => {
  const items: UnreadCandidate[] = [{ id: 'a1', role: 'assistant', createdAt: 'not a date' }];
  assert.equal(resolveUnreadBoundary({ items, lastReadAt: T(1) }), null);
});

test('an empty feed has no boundary', () => {
  assert.equal(resolveUnreadBoundary({ items: [], lastReadAt: T(1), pinnedId: 'a2' }), null);
});

test('the read marker is the newest timestamp, not the last item', () => {
  // The tail of a feed is often a local echo or a divider with no clock, and ordering comes from
  // correlation rather than strictly from time.
  const items: UnreadCandidate[] = [
    { id: 'a1', role: 'assistant', createdAt: T(4) },
    { id: 'a2', role: 'assistant', createdAt: T(2) },
    { id: 'local', role: 'user' },
  ];
  assert.equal(newestFeedTimestamp(items), T(4));
});

test('a feed with no timestamps advances nothing', () => {
  assert.equal(newestFeedTimestamp([{ id: 'x', role: 'assistant' }]), null);
  assert.equal(newestFeedTimestamp([]), null);
});

test('reading only counts when the reader is actually looking', () => {
  const watching = {
    isActiveSession: true,
    isChatVisible: true,
    documentVisible: true,
    nearBottom: true,
  };
  assert.equal(shouldMarkRead(watching), true);
  // Each of these alone is enough to mean they have not seen it. Marking a session read because
  // it was mounted behind another window is how the marker stops being trustworthy.
  assert.equal(shouldMarkRead({ ...watching, isActiveSession: false }), false);
  assert.equal(shouldMarkRead({ ...watching, isChatVisible: false }), false);
  assert.equal(shouldMarkRead({ ...watching, documentVisible: false }), false);
  assert.equal(shouldMarkRead({ ...watching, nearBottom: false }), false);
});
