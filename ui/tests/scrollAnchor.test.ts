import assert from 'node:assert/strict';
import test from 'node:test';

import {
  anchoredScrollTop,
  pickScrollAnchor,
  type AnchorCandidate,
} from '../src/utils/scrollAnchor.ts';

/**
 * Anchoring exists because the obvious approach — measure the height gained and add it to
 * `scrollTop` — cannot work in this stream: turns set `content-visibility: auto`, so freshly
 * prepended offscreen turns report a 96px placeholder instead of their real height.
 *
 * So the rule that carries the whole fix is "anchor on something that has actually been
 * rendered", and that is what these pin.
 */

const turn = (id: string, top: number, height: number): AnchorCandidate => ({ id, top, height });

test('the first turn on screen is the anchor', () => {
  // Negative tops are turns scrolled above the viewport. `t3` is the first one visible.
  const anchor = pickScrollAnchor([
    turn('t1', -900, 400),
    turn('t2', -500, 480),
    turn('t3', -20, 300),
    turn('t4', 280, 300),
  ]);
  assert.equal(anchor?.id, 't3');
  assert.equal(anchor?.screenOffset, -20, 'its offset is what has to be preserved');
});

test('a turn straddling the top edge still counts as on screen', () => {
  // Its height is already resolved — that is the only property that matters here.
  const anchor = pickScrollAnchor([turn('t1', -10, 20), turn('t2', 10, 300)]);
  assert.equal(anchor?.id, 't1');
});

test('a turn that ends exactly at the top edge is not chosen', () => {
  // Height fully above the fold means the browser may never have rendered it, so its geometry is
  // the placeholder rather than the truth.
  const anchor = pickScrollAnchor([turn('t1', -100, 100), turn('t2', 0, 300)]);
  assert.equal(anchor?.id, 't2');
});

test('with everything above the fold the last turn is used rather than nothing', () => {
  // Can happen mid-relayout. Giving up would leave the reader wherever the reflow dropped them.
  const anchor = pickScrollAnchor([turn('t1', -800, 200), turn('t2', -400, 200)]);
  assert.equal(anchor?.id, 't2');
});

test('an empty feed has nothing to anchor to', () => {
  assert.equal(pickScrollAnchor([]), null);
});

test('a custom viewport top is respected', () => {
  // Used when something is docked over the top of the stream.
  const list = [turn('t1', 0, 100), turn('t2', 100, 100), turn('t3', 200, 100)];
  assert.equal(pickScrollAnchor(list, 150)?.id, 't2');
  assert.equal(pickScrollAnchor(list, 0)?.id, 't1');
});

// ── applying the correction ─────────────────────────────────────────────────

test('content inserted above scrolls down by exactly how far the anchor moved', () => {
  // 4000px of real history landed above the anchor, which is 4000px further down the container.
  const next = anchoredScrollTop({
    currentScrollTop: 120,
    screenOffsetBefore: -20,
    screenOffsetAfter: 3980,
  });
  assert.equal(next, 4120);
});

test('a second pass after the real heights resolve corrects the rest of the way', () => {
  // The first pass runs while the turns still report placeholders, so it lands short. This is
  // the follow-up: the anchor has drifted further, and the correction is the remaining distance.
  const next = anchoredScrollTop({
    currentScrollTop: 4120,
    screenOffsetBefore: -20,
    screenOffsetAfter: 2600,
  });
  assert.equal(next, 6740);
});

test('an anchor that has not moved produces no change', () => {
  const next = anchoredScrollTop({
    currentScrollTop: 500,
    screenOffsetBefore: 42,
    screenOffsetAfter: 42,
  });
  assert.equal(next, 500);
});

test('content removed above scrolls back up', () => {
  const next = anchoredScrollTop({
    currentScrollTop: 900,
    screenOffsetBefore: 100,
    screenOffsetAfter: -200,
  });
  assert.equal(next, 600);
});

test('a correction past the top of the content clamps instead of bouncing', () => {
  const next = anchoredScrollTop({
    currentScrollTop: 50,
    screenOffsetBefore: 400,
    screenOffsetAfter: -400,
  });
  assert.equal(next, 0);
});
