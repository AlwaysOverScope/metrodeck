import assert from 'node:assert/strict';
import test from 'node:test';

import {
  AUTO_LOAD_OLDER_PX,
  shouldAutoLoadOlderHistory,
  type AutoLoadOlderInput,
} from '../src/utils/chatScroll.ts';

/**
 * Pulling in the previous page of history when the reader reaches the top of the stream.
 *
 * This condition used to sit at the END of the scroll handler, below an early return taken on any
 * scroll up — and scrolling up is the only way to reach the top. So it never ran, and history only
 * loaded from the explicit button. The tests below are mostly about the cases that must still say
 * no, since an unwanted fetch here prepends a page of turns under the reader.
 */

const AT_TOP: AutoLoadOlderInput = {
  scrollTop: 0,
  viewportResized: false,
  nearBottom: false,
  hasMore: true,
  alreadyLoading: false,
  transcriptLoading: false,
  isTouching: false,
};

test('reaching the top pulls in the previous page', () => {
  assert.equal(shouldAutoLoadOlderHistory(AT_TOP), true);
  assert.equal(shouldAutoLoadOlderHistory({ ...AT_TOP, scrollTop: 40 }), true);
});

test('the threshold is a near-miss, not an exact landing on zero', () => {
  // Momentum scrolling rarely stops at 0, and `scrollTop` is fractional on a trackpad.
  assert.equal(
    shouldAutoLoadOlderHistory({ ...AT_TOP, scrollTop: AUTO_LOAD_OLDER_PX - 1 }),
    true
  );
  assert.equal(shouldAutoLoadOlderHistory({ ...AT_TOP, scrollTop: AUTO_LOAD_OLDER_PX }), false);
  // A literal rather than another offset from the constant: these two say the boundary IS the
  // constant, and this says the constant is still a near-miss and not most of a screen.
  assert.equal(shouldAutoLoadOlderHistory({ ...AT_TOP, scrollTop: 300 }), false);
});

test('nothing older means nothing to do', () => {
  assert.equal(shouldAutoLoadOlderHistory({ ...AT_TOP, hasMore: false }), false);
});

test('a page already in flight is not asked for twice', () => {
  // Scroll events fire in bursts, so without this one gesture would queue several pages.
  assert.equal(shouldAutoLoadOlderHistory({ ...AT_TOP, alreadyLoading: true }), false);
  assert.equal(shouldAutoLoadOlderHistory({ ...AT_TOP, transcriptLoading: true }), false);
});

test('a resize is not a reason to load', () => {
  // The composer growing a line fires a scroll event with no reading intent behind it. That same
  // artefact is what used to raise "jump to bottom" on its own.
  assert.equal(shouldAutoLoadOlderHistory({ ...AT_TOP, viewportResized: true }), false);
});

test('mid-drag it waits for the finger to lift', () => {
  // The loader skips its anchor while touching, so prepending now slides content under the reader.
  assert.equal(shouldAutoLoadOlderHistory({ ...AT_TOP, isTouching: true }), false);
});

test('a short transcript pinned at the bottom does not load its own history', () => {
  // With few enough turns to fit the viewport, `scrollTop` is 0 AND the reader is pinned to the
  // latest turn. Loading there would be a fetch nobody asked for, on open, every time.
  assert.equal(shouldAutoLoadOlderHistory({ ...AT_TOP, nearBottom: true }), false);
});
