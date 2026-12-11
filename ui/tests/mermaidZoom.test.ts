import test from 'node:test';
import assert from 'node:assert/strict';
import {
  extractMermaidSvgDimensions,
  normalizeMermaidSvgForScaling,
} from '../src/utils/mermaidRenderer.ts';
import {
  clampMermaidZoom,
  computeMermaidCenteredViewport,
  computeMermaidFitViewport,
  stepMermaidZoom,
  zoomMermaidAroundPoint,
} from '../src/utils/mermaidZoom.ts';

test('normalizeMermaidSvgForScaling strips max-width cap and applies viewBox pixel dimensions', () => {
  const raw =
    '<svg id="ae-mmd-1" width="100%" xmlns="http://www.w3.org/2000/svg" style="max-width: 482.5px; background: transparent;" viewBox="0 0 482.5 214.25"><g/></svg>';

  const dims = extractMermaidSvgDimensions(raw);
  assert.deepEqual(dims, { width: 482.5, height: 214.25 });

  const normalized = normalizeMermaidSvgForScaling(raw);
  assert.equal(normalized.includes('max-width'), false);
  assert.equal(normalized.includes('background: transparent'), true);
  assert.equal(normalized.includes('width="482.5"'), true);
  assert.equal(normalized.includes('height="214.25"'), true);
  assert.equal(normalized.includes('preserveAspectRatio="xMidYMid meet"'), true);
});

test('computeMermaidFitViewport shrinks huge diagrams to fit and caps zoom for tiny diagrams', () => {
  // Huge 2400x1200 diagram inside 1000x700 viewport
  const hugeFit = computeMermaidFitViewport(2400, 1200, 1000, 700, 40, 1.25);
  assert.ok(hugeFit.zoom < 0.45 && hugeFit.zoom > 0.35, `Expected ~0.383 fit zoom, got ${hugeFit.zoom}`);
  assert.ok(hugeFit.panX >= 35 && hugeFit.panY >= 35);
  assert.ok(hugeFit.panX + 2400 * hugeFit.zoom <= 1000);
  assert.ok(hugeFit.panY + 1200 * hugeFit.zoom <= 700);

  // Small 200x100 diagram should not explode past maxAutoZoom (1.25)
  const smallFit = computeMermaidFitViewport(200, 100, 1000, 700, 40, 1.25);
  assert.equal(smallFit.zoom, 1.25);
  assert.equal(smallFit.panX, Math.round((1000 - 200 * 1.25) / 2));
  assert.equal(smallFit.panY, Math.round((700 - 100 * 1.25) / 2));
});

test('zoomMermaidAroundPoint keeps the focal world point pinned under the cursor', () => {
  const initial = computeMermaidCenteredViewport(600, 300, 1000, 700, 1);
  const anchorX = 420;
  const anchorY = 260;

  const worldBeforeX = (anchorX - initial.panX) / initial.zoom;
  const worldBeforeY = (anchorY - initial.panY) / initial.zoom;

  const zoomedIn = zoomMermaidAroundPoint(initial, 2.0, anchorX, anchorY);
  const worldAfterX = (anchorX - zoomedIn.panX) / zoomedIn.zoom;
  const worldAfterY = (anchorY - zoomedIn.panY) / zoomedIn.zoom;

  assert.equal(zoomedIn.zoom, 2.0);
  assert.ok(Math.abs(worldAfterX - worldBeforeX) < 0.5);
  assert.ok(Math.abs(worldAfterY - worldBeforeY) < 0.5);

  const zoomedOut = zoomMermaidAroundPoint(zoomedIn, 0.5, anchorX, anchorY);
  assert.equal(zoomedOut.zoom, 0.5);
  assert.ok(Math.abs((anchorX - zoomedOut.panX) / zoomedOut.zoom - worldBeforeX) < 0.5);
  assert.ok(Math.abs((anchorY - zoomedOut.panY) / zoomedOut.zoom - worldBeforeY) < 0.5);
});

test('stepMermaidZoom steps multiplicatively, snaps cleanly to 1.0, and clamps bounds', () => {
  const up = stepMermaidZoom(1, 'in');
  assert.equal(up, 1.25);
  const back = stepMermaidZoom(up, 'out');
  assert.equal(back, 1);

  assert.equal(clampMermaidZoom(99), 5);
  assert.equal(clampMermaidZoom(0.01), 0.2);
  assert.equal(clampMermaidZoom(Number.NaN), 1);
});
