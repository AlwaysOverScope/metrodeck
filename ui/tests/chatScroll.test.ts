import test from 'node:test';
import assert from 'node:assert/strict';
import {
  ChatScrollStore,
  nextNearBottomState,
  shouldAutoScrollOnUpdate,
  shouldIgnoreProgrammaticScrollEvent,
} from '../src/utils/chatScroll.ts';

test('ChatScrollStore defaults unseen sessions to bottom on first visit', () => {
  const store = new ChatScrollStore();
  const target = store.computeRestoreTarget('agent:new', {
    scrollTop: 0,
    scrollHeight: 4200,
    clientHeight: 700,
  });
  assert.deepEqual(target, { scrollTop: 3500, atBottom: true });
});

test('ChatScrollStore preserves mid-history scrollTop across navigation and ignores detached DOM', () => {
  const store = new ChatScrollStore();
  const captured = store.capture('agent:a', {
    scrollTop: 1450,
    scrollHeight: 5000,
    clientHeight: 700,
  });
  assert.ok(captured);
  assert.equal(captured.atBottom, false);
  assert.equal(captured.scrollTop, 1450);

  // Simulate KeepAlive detaching DOM (clientHeight=0, scrollTop reset to 0)
  const detached = store.capture('agent:a', {
    scrollTop: 0,
    scrollHeight: 0,
    clientHeight: 0,
  });
  assert.equal(detached, null);

  // Returning to the session restores exact scrollTop even if new messages grew scrollHeight
  const restored = store.computeRestoreTarget('agent:a', {
    scrollTop: 0,
    scrollHeight: 6200,
    clientHeight: 700,
  });
  assert.deepEqual(restored, { scrollTop: 1450, atBottom: false });
});

test('ChatScrollStore clamps mid-history scrollTop if content shrank while away', () => {
  const store = new ChatScrollStore();
  store.capture('agent:b', {
    scrollTop: 2800,
    scrollHeight: 4000,
    clientHeight: 600,
  });
  const restored = store.computeRestoreTarget('agent:b', {
    scrollTop: 0,
    scrollHeight: 2000,
    clientHeight: 600,
  });
  assert.deepEqual(restored, { scrollTop: 1400, atBottom: false });
});

test('ChatScrollStore keeps pinned-to-bottom sessions at latest bottom after growth', () => {
  const store = new ChatScrollStore();
  const snap = store.capture('agent:c', {
    scrollTop: 4280,
    scrollHeight: 5000,
    clientHeight: 700,
  });
  assert.ok(snap);
  assert.equal(snap.atBottom, true);

  // While away, 2000px of new messages arrived; returning lands at the new bottom
  const restored = store.computeRestoreTarget('agent:c', {
    scrollTop: 0,
    scrollHeight: 7000,
    clientHeight: 700,
  });
  assert.deepEqual(restored, { scrollTop: 6300, atBottom: true });
});

test('ChatScrollStore enforces LRU eviction limit', () => {
  const store = new ChatScrollStore(2);
  store.markPinnedToBottom('agent:1');
  store.markPinnedToBottom('agent:2');
  store.markPinnedToBottom('agent:3');
  assert.equal(store.size, 2);
  assert.equal(store.get('agent:1'), undefined);
  assert.ok(store.get('agent:2'));
  assert.ok(store.get('agent:3'));
});

test('shouldAutoScrollOnUpdate allows tall incoming messages when pinned, blocks when user scrolled up or selecting', () => {
  // User is pinned at bottom -> auto-scroll even if new message grew scrollHeight by 1000px
  assert.equal(
    shouldAutoScrollOnUpdate({
      force: false,
      isUserNearBottom: true,
      hasActiveSelection: false,
      nowMs: 5000,
      userScrolledUpAtMs: 0,
    }),
    true
  );

  // User scrolled up -> never yank back down
  assert.equal(
    shouldAutoScrollOnUpdate({
      force: false,
      isUserNearBottom: false,
      hasActiveSelection: false,
      nowMs: 5000,
      userScrolledUpAtMs: 1000,
    }),
    false
  );

  // User recently scrolled up (within 1200ms cooldown) -> never yank back down
  assert.equal(
    shouldAutoScrollOnUpdate({
      force: false,
      isUserNearBottom: true,
      hasActiveSelection: false,
      nowMs: 5000,
      userScrolledUpAtMs: 4200,
    }),
    false
  );

  // User is highlighting text to copy -> do not jump
  assert.equal(
    shouldAutoScrollOnUpdate({
      force: false,
      isUserNearBottom: true,
      hasActiveSelection: true,
      nowMs: 5000,
      userScrolledUpAtMs: 0,
    }),
    false
  );

  // Explicit force (e.g. user sent a new prompt) -> always jump to bottom
  assert.equal(
    shouldAutoScrollOnUpdate({
      force: true,
      isUserNearBottom: false,
      hasActiveSelection: true,
      nowMs: 5000,
      userScrolledUpAtMs: 4999,
    }),
    true
  );

  // Finger is currently touching the stream -> never auto-scroll on background updates
  assert.equal(
    shouldAutoScrollOnUpdate({
      force: false,
      isUserNearBottom: true,
      hasActiveSelection: false,
      nowMs: 5000,
      userScrolledUpAtMs: 0,
      isTouching: true,
    }),
    false
  );

  // Just lifted finger (within 500ms Android fling momentum window) -> do not yank back down
  assert.equal(
    shouldAutoScrollOnUpdate({
      force: false,
      isUserNearBottom: true,
      hasActiveSelection: false,
      nowMs: 5000,
      userScrolledUpAtMs: 0,
      isTouching: false,
      lastTouchEndAtMs: 4700,
    }),
    false
  );

  // After touch momentum cooldown expires and user is still pinned at bottom -> auto-scroll allowed
  assert.equal(
    shouldAutoScrollOnUpdate({
      force: false,
      isUserNearBottom: true,
      hasActiveSelection: false,
      nowMs: 5600,
      userScrolledUpAtMs: 0,
      isTouching: false,
      lastTouchEndAtMs: 4700,
    }),
    true
  );
});

test('shouldIgnoreProgrammaticScrollEvent filters synthetic echoes without dropping real upward scrolls', () => {
  // Synthetic echo right at the programmatic target within ignore window -> ignore
  assert.equal(
    shouldIgnoreProgrammaticScrollEvent({
      nowMonoMs: 1050,
      ignoreUntilMonoMs: 1120,
      hasPendingRestore: false,
      isTouching: false,
      currentScrollTop: 5000,
      lastScrollTop: 5000,
      programmaticTargetTop: 5000,
    }),
    true
  );

  // Finger is touching the stream -> NEVER drop scroll event even inside ignore window
  assert.equal(
    shouldIgnoreProgrammaticScrollEvent({
      nowMonoMs: 1050,
      ignoreUntilMonoMs: 1120,
      hasPendingRestore: true,
      isTouching: true,
      currentScrollTop: 4998,
      lastScrollTop: 5000,
      programmaticTargetTop: 5000,
    }),
    false
  );

  // Upward fling momentum inside the ignore window -> NEVER drop
  assert.equal(
    shouldIgnoreProgrammaticScrollEvent({
      nowMonoMs: 1050,
      ignoreUntilMonoMs: 1120,
      hasPendingRestore: false,
      isTouching: false,
      currentScrollTop: 4940,
      lastScrollTop: 5000,
      programmaticTargetTop: 5000,
    }),
    false
  );

  // Session switch restore still pending and user not touching -> ignore browser clamp
  assert.equal(
    shouldIgnoreProgrammaticScrollEvent({
      nowMonoMs: 1500,
      ignoreUntilMonoMs: 1120,
      hasPendingRestore: true,
      isTouching: false,
      currentScrollTop: 0,
      lastScrollTop: 5000,
      programmaticTargetTop: null,
    }),
    true
  );
});

/**
 * Turn-anchored restore.
 *
 * The pixel offset alone could not survive switching away and back: turns set
 * `content-visibility: auto`, so on return they report 96px placeholders, `scrollHeight` is a
 * large underestimate, and `Math.min(saved, maxScroll)` clamps the offset down into it — landing
 * the reader near the TOP of a long session. These pin the anchor that replaces it.
 */

const ANCHOR = { id: 'turn-42', screenOffset: -120 };

test('a mid-history position remembers which turn was on screen', () => {
  const store = new ChatScrollStore();
  const snap = store.capture(
    'agent:a',
    { scrollTop: 8200, scrollHeight: 30000, clientHeight: 700 },
    { anchor: ANCHOR }
  );
  assert.equal(snap?.anchorTurnId, 'turn-42');
  assert.equal(snap?.anchorOffset, -120);
});

test('a bottom-pinned position does not keep an anchor', () => {
  // The bottom restores by overshooting and letting the browser clamp, which needs no anchor and
  // could only be thrown off by one.
  const store = new ChatScrollStore();
  const snap = store.capture(
    'agent:a',
    { scrollTop: 29300, scrollHeight: 30000, clientHeight: 700 },
    { anchor: ANCHOR }
  );
  assert.equal(snap?.atBottom, true);
  assert.equal(snap?.anchorTurnId, undefined);
});

test('the anchor comes back on restore, so the caller can position by element', () => {
  const store = new ChatScrollStore();
  store.capture(
    'agent:a',
    { scrollTop: 8200, scrollHeight: 30000, clientHeight: 700 },
    { anchor: ANCHOR }
  );
  // Returning to a feed whose turns have not resolved: 3000px where 30000 was captured.
  const target = store.computeRestoreTarget('agent:a', {
    scrollTop: 0,
    scrollHeight: 3000,
    clientHeight: 700,
  });
  assert.equal(target.anchorTurnId, 'turn-42');
  assert.equal(target.anchorOffset, -120);
  assert.equal(target.atBottom, false);
});

test('a much shorter feed is reported as unsettled, but only when an anchor can act on it', () => {
  const store = new ChatScrollStore();
  store.capture(
    'agent:a',
    { scrollTop: 8200, scrollHeight: 30000, clientHeight: 700 },
    { anchor: ANCHOR }
  );
  const unsettled = store.computeRestoreTarget('agent:a', {
    scrollTop: 0,
    scrollHeight: 3000,
    clientHeight: 700,
  });
  assert.equal(unsettled.heightNotSettled, true, 'placeholder heights are not the real height');

  // Without an anchor there is nothing to wait for, so this must NOT be reported — deferring on
  // a transcript that genuinely shrank would leave the restore pending forever.
  const plain = new ChatScrollStore();
  plain.capture('agent:b', { scrollTop: 2800, scrollHeight: 4000, clientHeight: 600 });
  const shrunk = plain.computeRestoreTarget('agent:b', {
    scrollTop: 0,
    scrollHeight: 2000,
    clientHeight: 600,
  });
  assert.equal(shrunk.heightNotSettled, undefined);
  assert.equal(shrunk.scrollTop, 1400, 'still clamps, exactly as before');
});

test('a settled feed is not reported as unsettled', () => {
  const store = new ChatScrollStore();
  store.capture(
    'agent:a',
    { scrollTop: 8200, scrollHeight: 30000, clientHeight: 700 },
    { anchor: ANCHOR }
  );
  const target = store.computeRestoreTarget('agent:a', {
    scrollTop: 0,
    scrollHeight: 29000,
    clientHeight: 700,
  });
  assert.equal(target.heightNotSettled, undefined);
});

test('a snapshot saved before anchors existed restores exactly as it used to', () => {
  // Upgrade path: stored snapshots carry no anchor, and must not start behaving differently.
  const store = new ChatScrollStore();
  store.capture('agent:old', { scrollTop: 1450, scrollHeight: 5000, clientHeight: 700 });
  const target = store.computeRestoreTarget('agent:old', {
    scrollTop: 0,
    scrollHeight: 5000,
    clientHeight: 700,
  });
  assert.deepEqual(target, { scrollTop: 1450, atBottom: false });
});

test('capturing without an anchor keeps the plain snapshot shape', () => {
  const store = new ChatScrollStore();
  const snap = store.capture('agent:a', {
    scrollTop: 900,
    scrollHeight: 5000,
    clientHeight: 700,
  });
  assert.equal(snap?.anchorTurnId, undefined);
  assert.equal(snap?.anchorOffset, undefined);
});

/**
 * The near-bottom state machine.
 *
 * Extracted from the scroll handler because every recurrence of "the chat jumped" traced back to
 * this transition, and inline in a 17k-line view it could not be tested at all.
 */

const PINNED = {
  scrollTop: 9300,
  scrollHeight: 10000,
  clientHeight: 700,
  prevScrollTop: 9300,
  prevClientHeight: 700,
  peakScrollTop: 9300,
  wasNearBottom: true,
  isTouching: false,
  touchDraggedUp: false,
  scrolledUpAtMs: 0,
  nowMs: 1_000_000,
};

// ── the reported bug ────────────────────────────────────────────────────────

test('growing the composer does not look like scrolling up', () => {
  // A taller composer shrinks the stream's viewport, `maxScroll` grows, and the browser clamps
  // `scrollTop` — arriving as a scroll event that moved "up". That unpinned the chat, raised the
  // jump-to-bottom pill, and suppressed auto-scroll for 400ms. Nobody scrolled.
  const next = nextNearBottomState({
    ...PINNED,
    clientHeight: 678, // one line of composer
    scrollTop: 9300,
  });
  assert.equal(next.nearBottom, true, 'still pinned');
  assert.equal(next.sawScrollUp, false, 'nothing to save — there was no intent');
  assert.equal(next.viewportResized, true);
});

test('shrinking the composer does not look like scrolling up either', () => {
  // The other direction clamps `scrollTop` DOWN, which is even more convincingly "upward".
  const next = nextNearBottomState({
    ...PINNED,
    clientHeight: 722,
    scrollTop: 9278,
  });
  assert.equal(next.nearBottom, true);
  assert.equal(next.sawScrollUp, false);
});

test('a resize does not resurrect a position the reader had left', () => {
  // Carried through in both directions: a resize is not a reason to re-pin either.
  const next = nextNearBottomState({
    ...PINNED,
    wasNearBottom: false,
    clientHeight: 500,
  });
  assert.equal(next.nearBottom, false);
  assert.equal(next.viewportResized, true);
});

test('a resize rebases the peak, which is meaningless at a new height', () => {
  // The peak is a `scrollTop`, so it has to be re-anchored or the next real event is measured
  // against a number from a viewport that no longer exists.
  const next = nextNearBottomState({ ...PINNED, clientHeight: 400, scrollTop: 9000 });
  assert.equal(next.peakScrollTop, 9000);
});

test('a resize preserves when the reader last scrolled up', () => {
  // Clearing it would let auto-scroll fire during the 400ms grace the reader is owed.
  const next = nextNearBottomState({
    ...PINNED,
    scrolledUpAtMs: 999_900,
    clientHeight: 678,
  });
  assert.equal(next.scrolledUpAtMs, 999_900);
});

// ── the behaviour that must survive ─────────────────────────────────────────

test('scrolling up unpins and is recorded as intent', () => {
  const next = nextNearBottomState({ ...PINNED, scrollTop: 4000 });
  assert.equal(next.nearBottom, false);
  assert.equal(next.sawScrollUp, true, 'the caller saves the position on this');
  assert.equal(next.scrolledUpAtMs, PINNED.nowMs);
});

test('staying at the bottom stays pinned', () => {
  const next = nextNearBottomState(PINNED);
  assert.equal(next.nearBottom, true);
  assert.equal(next.sawScrollUp, false);
});

test('drifting just past the near-bottom band unpins', () => {
  // 36px is the band; at 9300 of 9300 max, dropping scrollHeight shifts dist without a move.
  const next = nextNearBottomState({ ...PINNED, scrollHeight: 10_100, prevScrollTop: 9300 });
  assert.equal(next.nearBottom, false);
});

test('returning to the very bottom re-pins, but drifting near it does not', () => {
  const unpinned = { ...PINNED, wasNearBottom: false, peakScrollTop: 9300 };
  // Deliberately back at the edge.
  assert.equal(
    nextNearBottomState({ ...unpinned, prevScrollTop: 9280, scrollTop: 9300 }).nearBottom,
    true
  );
  // Close, but not a deliberate return — stays unpinned so the feed does not yank.
  assert.equal(
    nextNearBottomState({ ...unpinned, prevScrollTop: 9270, scrollTop: 9275 }).nearBottom,
    false
  );
});

test('re-pinning rebases the peak to where the reader actually is', () => {
  // Re-pinning is allowed up to 2px below the peak, so the two values can differ. Keeping the
  // stale peak makes the very next pixel of movement read as "scrolled up" and unpins again.
  const next = nextNearBottomState({
    ...PINNED,
    wasNearBottom: false,
    peakScrollTop: 9300,
    prevScrollTop: 9290,
    scrollTop: 9299,
  });
  assert.equal(next.nearBottom, true, 'a deliberate return to the bottom edge');
  assert.equal(next.peakScrollTop, 9299, 'measured from here, not from the old high-water mark');
});

test('a touch drag upward unpins even at the bottom edge', () => {
  // Inertia can land back at the bottom while the finger is still moving up.
  const next = nextNearBottomState({ ...PINNED, isTouching: true, touchDraggedUp: true });
  assert.equal(next.nearBottom, false);
});

test('a recent scroll-up keeps the view unpinned through the grace window', () => {
  const next = nextNearBottomState({ ...PINNED, scrolledUpAtMs: PINNED.nowMs - 100 });
  assert.equal(next.nearBottom, false, 'inside 400ms the reader is still owed their position');
});

test('a feed shorter than the viewport is always at the bottom', () => {
  const next = nextNearBottomState({
    ...PINNED,
    scrollTop: 0,
    scrollHeight: 300,
    clientHeight: 700,
    prevClientHeight: 700,
  });
  assert.equal(next.nearBottom, true);
});

test('scrolling up a little and pausing does not silently re-pin without downward movement', () => {
  const next = nextNearBottomState({
    ...PINNED,
    wasNearBottom: false,
    scrollTop: 9288, // 12px above bottom (inside REPIN_BOTTOM_PX=16)
    prevScrollTop: 9288,
    peakScrollTop: 9300,
    scrolledUpAtMs: PINNED.nowMs - 600, // past 400ms grace window
  });
  assert.equal(
    next.nearBottom,
    false,
    'staying 12px above bottom after scrolling up must not re-pin and jump back down'
  );
});

test('pointer drag on scrollbar blocks auto-scroll and escapes programmatic ignore window', () => {
  assert.equal(
    shouldAutoScrollOnUpdate({
      force: false,
      isUserNearBottom: true,
      hasActiveSelection: false,
      nowMs: 5000,
      userScrolledUpAtMs: 0,
      isPointerDown: true,
    }),
    false
  );
  assert.equal(
    shouldIgnoreProgrammaticScrollEvent({
      nowMonoMs: 1050,
      ignoreUntilMonoMs: 1120,
      hasPendingRestore: false,
      isTouching: false,
      isPointerDown: true,
      currentScrollTop: 5000,
      lastScrollTop: 5000,
      programmaticTargetTop: 5000,
    }),
    false
  );
  // Small 3px trackpad/wheel scroll up during streaming escapes the ignore window
  assert.equal(
    shouldIgnoreProgrammaticScrollEvent({
      nowMonoMs: 1050,
      ignoreUntilMonoMs: 1120,
      hasPendingRestore: false,
      isTouching: false,
      isPointerDown: false,
      currentScrollTop: 4996,
      lastScrollTop: 5000,
      programmaticTargetTop: 5000,
    }),
    false
  );
});
