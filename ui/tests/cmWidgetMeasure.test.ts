import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import test from 'node:test';

import {
  WIDGET_MEASURE_EPSILON_PX,
  trackWidgetHeight,
  untrackWidgetHeight,
  widgetHeightChanged,
} from '../src/utils/cmWidgetMeasure.ts';

/**
 * Telling CodeMirror to re-measure when a block widget settles at a different height.
 *
 * The note editor's canvas, Mermaid and table widgets all return an empty host div and fill it
 * afterwards — asynchronously, for Mermaid. CodeMirror caches the height it saw at insertion, and
 * resolves clicks through that cached model, so a stale entry puts the caret a line below where
 * the reader clicked.
 */

/** A fake `ResizeObserver` that lets a test fire the callback by hand. */
class StubResizeObserver {
  static instances: StubResizeObserver[] = [];
  readonly callback: () => void;
  observed: unknown[] = [];
  disconnected = false;

  constructor(callback: () => void) {
    this.callback = callback;
    StubResizeObserver.instances.push(this);
  }

  observe(target: unknown): void {
    this.observed.push(target);
  }

  disconnect(): void {
    this.disconnected = true;
  }
}

function withStubObserver<T>(run: () => T): T {
  const original = (globalThis as { ResizeObserver?: unknown }).ResizeObserver;
  StubResizeObserver.instances = [];
  (globalThis as { ResizeObserver?: unknown }).ResizeObserver = StubResizeObserver;
  try {
    return run();
  } finally {
    (globalThis as { ResizeObserver?: unknown }).ResizeObserver = original;
  }
}

test('a real height change asks for a re-measure', () => {
  withStubObserver(() => {
    const dom = { offsetHeight: 0 };
    let measures = 0;
    trackWidgetHeight(dom, { requestMeasure: () => (measures += 1) });

    const observer = StubResizeObserver.instances[0];
    assert.equal(observer.observed[0], dom, 'the widget host is the observed element');

    // What a Mermaid diagram does: inserted empty, then the SVG lands.
    dom.offsetHeight = 320;
    observer.callback();
    assert.equal(measures, 1);
  });
});

test('an unchanged height does not', () => {
  // The loop guard. `requestMeasure` runs a measure phase, a measure phase can nudge layout, and
  // that fires the observer again — without this the editor would spin on a settled widget.
  withStubObserver(() => {
    const dom = { offsetHeight: 320 };
    let measures = 0;
    trackWidgetHeight(dom, { requestMeasure: () => (measures += 1) });

    const observer = StubResizeObserver.instances[0];
    observer.callback();
    observer.callback();
    assert.equal(measures, 0);
  });
});

test('each distinct height is reported once, not once per notification', () => {
  withStubObserver(() => {
    const dom = { offsetHeight: 0 };
    let measures = 0;
    trackWidgetHeight(dom, { requestMeasure: () => (measures += 1) });
    const observer = StubResizeObserver.instances[0];

    dom.offsetHeight = 100;
    observer.callback();
    observer.callback();
    dom.offsetHeight = 260;
    observer.callback();
    observer.callback();

    assert.equal(measures, 2, 'two real changes, four notifications');
  });
});

test('tracking the same element twice does not stack observers', () => {
  // `updateDOM` reuses the host div, so the same node can come back around.
  withStubObserver(() => {
    const dom = { offsetHeight: 10 };
    const view = { requestMeasure: () => {} };
    trackWidgetHeight(dom, view);
    trackWidgetHeight(dom, view);
    assert.equal(StubResizeObserver.instances.length, 1);
  });
});

test('untracking disconnects, and re-tracking works afterwards', () => {
  withStubObserver(() => {
    const dom = { offsetHeight: 10 };
    const view = { requestMeasure: () => {} };
    trackWidgetHeight(dom, view);
    untrackWidgetHeight(dom);
    assert.equal(StubResizeObserver.instances[0].disconnected, true);

    trackWidgetHeight(dom, view);
    assert.equal(StubResizeObserver.instances.length, 2, 'a destroyed widget can be remounted');
  });
});

test('untracking something never tracked is harmless', () => {
  assert.doesNotThrow(() => untrackWidgetHeight({ offsetHeight: 0 }));
});

test('without ResizeObserver it does nothing rather than throwing', () => {
  // Old WebKitGTK builds are the realistic case, and losing the re-measure there is far better
  // than breaking the editor outright.
  const original = (globalThis as { ResizeObserver?: unknown }).ResizeObserver;
  (globalThis as { ResizeObserver?: unknown }).ResizeObserver = undefined;
  try {
    assert.doesNotThrow(() => trackWidgetHeight({ offsetHeight: 0 }, { requestMeasure: () => {} }));
  } finally {
    (globalThis as { ResizeObserver?: unknown }).ResizeObserver = original;
  }
});

test('sub-pixel noise is below the threshold, a real change is above it', () => {
  assert.equal(widgetHeightChanged(100, 100), false);
  assert.equal(widgetHeightChanged(100, 100 + WIDGET_MEASURE_EPSILON_PX), false);
  assert.equal(widgetHeightChanged(100, 100 + WIDGET_MEASURE_EPSILON_PX + 0.01), true);
  assert.equal(widgetHeightChanged(320, 0), true, 'shrinking counts too');
});

test('a first measurement counts as a change, and a bad one never does', () => {
  assert.equal(widgetHeightChanged(Number.NaN, 120), true, 'nothing known yet');
  assert.equal(widgetHeightChanged(120, Number.NaN), false, 'a bad reading is not a change');
  // Both unreadable is the loop case, not merely a wrong answer: treating it as a change would
  // store NaN as the last height, which then reads as "nothing known yet" on every notification
  // for as long as the widget exists.
  assert.equal(widgetHeightChanged(Number.NaN, Number.NaN), false);
});

/**
 * The widgets this has to be wired into are `block: true` decorations — those are the ones whose
 * height goes into CodeMirror's height map and therefore into its click arithmetic. A new one
 * added without tracking reintroduces the bug silently, so assert the wiring from the source.
 */
test('every block widget tracks and releases its height', () => {
  const src = readFileSync(
    new URL('../src/utils/cmObsidianLivePreview.ts', import.meta.url),
    'utf8'
  );

  // Block widgets are built as `Decoration.replace({ block: true, widget: new X(...) })`. The
  // inline banner widgets use `Decoration.widget(...)` and are deliberately not matched: their
  // height is part of a line CodeMirror measures anyway.
  const blockWidgets = [
    ...src.matchAll(/Decoration\.replace\(\{\s*block:\s*true,\s*widget: new (\w+)\(/g),
  ].map((m) => m[1]);

  assert.ok(
    blockWidgets.length >= 3,
    `expected at least the canvas, mermaid and table widgets, found ${JSON.stringify(blockWidgets)}`
  );

  for (const name of blockWidgets) {
    const classAt = src.indexOf(`class ${name} extends WidgetType`);
    assert.ok(classAt > 0, `${name}: class not found`);
    const nextClass = src.indexOf('\nclass ', classAt + 1);
    const body = src.slice(classAt, nextClass === -1 ? undefined : nextClass);
    assert.match(body, /trackWidgetHeight\(/, `${name} does not track its height`);
    assert.match(body, /untrackWidgetHeight\(/, `${name} never releases its observer`);
  }
});
