import assert from 'node:assert/strict';
import test from 'node:test';

import { resizeTextareaToContent } from '../src/utils/composerResize.ts';

/**
 * These run against a fake that models the one browser behaviour the helper exists to work
 * around: a textarea only has a non-zero `scrollTop` while its content overflows its height, so
 * setting `height: auto` (which removes the overflow) resets the offset to 0.
 *
 * Without that rule modelled, a test here would pass against the naive implementation too.
 */
function fakeTextarea(contentHeight: number, scrollTop = 0) {
  const el = {
    scrollHeight: contentHeight,
    scrollTop,
    style: {
      _height: '0px',
      get height() {
        return this._height;
      },
      set height(next: string) {
        this._height = next;
        const visible = next === 'auto' ? contentHeight : Number.parseFloat(next);
        // Browser rule: no overflow, no scroll offset.
        if (contentHeight <= visible) el.scrollTop = 0;
      },
    },
  };
  return el;
}

test('a draft that fits is sized to its content', () => {
  const el = fakeTextarea(64);
  resizeTextareaToContent(el, 180);
  assert.equal(el.style.height, '64px');
});

test('a draft past the cap is clamped rather than growing without bound', () => {
  const el = fakeTextarea(900);
  resizeTextareaToContent(el, 180);
  assert.equal(el.style.height, '180px');
});

test('scrolling within a capped draft survives the measurement', () => {
  // The bug: measuring at `height: auto` removes the overflow, zeroing scrollTop, so every
  // keystroke snapped a long draft back to its first line.
  const el = fakeTextarea(900, 420);
  resizeTextareaToContent(el, 180);
  assert.equal(el.scrollTop, 420, 'the caret position must not be thrown away to measure');
  assert.equal(el.style.height, '180px');
});

test('a draft that fits keeps its zero offset without a pointless write', () => {
  const el = fakeTextarea(64, 0);
  resizeTextareaToContent(el, 180);
  assert.equal(el.scrollTop, 0);
});

test('a cap of zero still produces a valid height', () => {
  const el = fakeTextarea(400, 50);
  resizeTextareaToContent(el, 0);
  assert.equal(el.style.height, '0px');
  assert.equal(el.scrollTop, 50);
});

test('an exact fit at the cap is not treated as overflowing', () => {
  const el = fakeTextarea(180, 0);
  resizeTextareaToContent(el, 180);
  assert.equal(el.style.height, '180px');
  assert.equal(el.scrollTop, 0);
});

test('locks parentElement minHeight during height:auto read so the flex sibling stream does not bounce', () => {
  let minHeightDuringRead = '';
  const parent = {
    offsetHeight: 120,
    style: { minHeight: '' },
  };
  const el = {
    scrollTop: 40,
    style: { height: '120px' },
    parentElement: parent,
    get scrollHeight() {
      // Observed while height is temporarily 'auto'
      minHeightDuringRead = parent.style.minHeight;
      return 120;
    },
  };

  const changedSame = resizeTextareaToContent(el, 180);
  assert.equal(minHeightDuringRead, '120px', 'parent must hold its height during auto measurement');
  assert.equal(parent.style.minHeight, '', 'parent minHeight must be restored afterwards');
  assert.equal(changedSame, false, 'unchanged height returns false');
  assert.equal(el.style.height, '120px');

  // When content grows by a line, returns true and updates height while still locking during read
  minHeightDuringRead = '';
  const growingEl = {
    scrollTop: 0,
    style: { height: '120px' },
    parentElement: parent,
    get scrollHeight() {
      minHeightDuringRead = parent.style.minHeight;
      return 144;
    },
  };
  const changedGrew = resizeTextareaToContent(growingEl, 180);
  assert.equal(minHeightDuringRead, '120px');
  assert.equal(parent.style.minHeight, '');
  assert.equal(changedGrew, true);
  assert.equal(growingEl.style.height, '144px');
});

test('typing forward avoids height:auto reflows when content still fits or is already at cap, and shrinks cleanly on delete', () => {
  const heightWrites: string[] = [];
  let contentHeight = 44;
  let visibleHeight = 44;
  const el = {
    value: 'hello',
    scrollTop: 0,
    get scrollHeight() {
      return contentHeight;
    },
    get clientHeight() {
      return visibleHeight;
    },
    style: {
      _height: '',
      get height() {
        return this._height;
      },
      set height(v: string) {
        heightWrites.push(v);
        this._height = v;
        const parsed = Number.parseFloat(v);
        if (Number.isFinite(parsed)) visibleHeight = parsed;
      },
    },
  };

  // Initial measurement establishes height
  assert.equal(resizeTextareaToContent(el, 180), true);
  assert.equal(el.style.height, '44px');
  heightWrites.length = 0;

  // Typing forward on the same line -> zero style writes!
  el.value = 'hello world';
  assert.equal(resizeTextareaToContent(el, 180), false);
  assert.deepEqual(heightWrites, [], 'same-line keystroke must not write style.height');

  // Wrapping onto a new line -> grows directly without height:auto
  el.value = 'hello world\nsecond line';
  contentHeight = 68;
  assert.equal(resizeTextareaToContent(el, 180), true);
  assert.deepEqual(heightWrites, ['68px'], 'forward wrap grows directly without height:auto');
  heightWrites.length = 0;

  // Reaching cap and typing more -> zero style writes once capped
  el.value += '\n'.repeat(8);
  contentHeight = 240;
  assert.equal(resizeTextareaToContent(el, 180), true);
  assert.equal(el.style.height, '180px');
  heightWrites.length = 0;
  el.value += 'more text at cap';
  assert.equal(resizeTextareaToContent(el, 180), false);
  assert.deepEqual(heightWrites, [], 'typing at cap must not write style.height');

  // Deleting text shrinks via height:auto
  el.value = 'short';
  contentHeight = 44;
  assert.equal(resizeTextareaToContent(el, 180), true);
  assert.equal(el.style.height, '44px');
  assert.ok(heightWrites.includes('auto'), 'shrinking after delete uses height:auto');
});
