import assert from 'node:assert/strict';
import test from 'node:test';

import { canvasGridStyle, resolveCanvasGridVisible } from '../src/utils/canvasGrid.ts';

/**
 * The grid toggle. Two rules, both quiet when wrong: the dots surviving a hide, and an existing
 * board losing its grid on upgrade.
 */

const vp = (x: number, y: number, zoom = 1) => ({ x, y, zoom });

// ── hiding ──────────────────────────────────────────────────────────────────

test('hiding drops the background image rather than resizing it away', () => {
  // Leaving `backgroundSize` behind with a 0 or huge step would still paint under some themes.
  // Dropping the image is the only state that cannot render a dot.
  const style = canvasGridStyle(false, vp(120, 40, 1.5));
  assert.deepEqual(style, { backgroundImage: 'none' });
});

test('showing emits a size and position and no image override', () => {
  const style = canvasGridStyle(true, vp(0, 0));
  assert.equal(style.backgroundSize, '24px 24px');
  assert.equal(style.backgroundPosition, '0px 0px');
  assert.ok(
    !('backgroundImage' in style),
    'the stylesheet owns the image; overriding it here would fight the theme'
  );
});

// ── tracking the viewport ───────────────────────────────────────────────────

test('the lattice scales with zoom', () => {
  assert.equal(canvasGridStyle(true, vp(0, 0, 2)).backgroundSize, '48px 48px');
  assert.equal(canvasGridStyle(true, vp(0, 0, 0.5)).backgroundSize, '12px 12px');
});

test('the step has a floor, so zooming out does not turn the grid into noise', () => {
  assert.equal(canvasGridStyle(true, vp(0, 0, 0.2)).backgroundSize, '10px 10px');
  assert.equal(canvasGridStyle(true, vp(0, 0, 0.01)).backgroundSize, '10px 10px');
});

test('panning offsets the lattice within one step', () => {
  assert.equal(canvasGridStyle(true, vp(30, 0)).backgroundPosition, '6px 0px');
  assert.equal(canvasGridStyle(true, vp(48, 0)).backgroundPosition, '0px 0px');
});

test('panning up or left wraps forward instead of going negative', () => {
  // A single modulo returns a negative remainder here, which drifts the lattice the wrong way.
  const style = canvasGridStyle(true, vp(-6, -30));
  assert.equal(style.backgroundPosition, '18px 18px');
});

test('nonsense viewport numbers fall back instead of emitting NaN', () => {
  // A NaN in `backgroundSize` is an invalid declaration, so the browser keeps the previous value
  // and the grid freezes mid-pan rather than failing visibly.
  for (const viewport of [
    { x: Number.NaN, y: 0, zoom: 1 },
    { x: 0, y: Number.NaN, zoom: 1 },
    { x: 0, y: 0, zoom: Number.NaN },
    { x: 0, y: 0, zoom: 0 },
    { x: 0, y: 0, zoom: -2 },
    { x: Number.POSITIVE_INFINITY, y: 0, zoom: 1 },
  ]) {
    const style = canvasGridStyle(true, viewport);
    assert.ok(!/NaN|Infinity/.test(JSON.stringify(style)), JSON.stringify(viewport));
  }
});

// ── the upgrade path ────────────────────────────────────────────────────────

test('an install with no stored preference keeps its grid', () => {
  // The grid predates the toggle. Defaulting off would strip the dots from every existing board
  // on upgrade, which reads as a bug rather than a preference.
  for (const stored of [undefined, null, '', 0, 'false', {}, []]) {
    assert.equal(resolveCanvasGridVisible(stored), true, JSON.stringify(stored) ?? 'undefined');
  }
});

test('an explicit choice is respected in both directions', () => {
  assert.equal(resolveCanvasGridVisible(false), false);
  assert.equal(resolveCanvasGridVisible(true), true);
});

test('only a real boolean counts as a choice', () => {
  // A stringified `"false"` from some older serialiser must not read as "hidden" — that would be
  // a silent off-by-type that only shows up for whoever had that value.
  assert.equal(resolveCanvasGridVisible('false'), true);
  assert.equal(resolveCanvasGridVisible(0), true);
});
