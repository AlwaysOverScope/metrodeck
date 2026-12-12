/**
 * Keeping CodeMirror's height map honest for block widgets that settle after they are inserted.
 *
 * The note editor renders canvas cards, Mermaid diagrams and tables as `block: true` widget
 * decorations. Each one's `toDOM` returns an empty host div and then mounts content into it, and
 * for Mermaid that content is genuinely asynchronous — the diagram is parsed and an SVG is
 * produced some frames later. CodeMirror measures the widget when it goes in, caches that height,
 * and is never told it changed.
 *
 * A stale height map does not just misplace the widget. CodeMirror resolves a click by converting
 * the y coordinate through its own layout model, so once the model is shorter than reality every
 * line below the widget resolves to a line further down the document than the one actually drawn
 * there — the caret lands a line or more below where you clicked. The same model draws the caret,
 * so it is consistently wrong rather than visibly glitching.
 *
 * `view.requestMeasure()` is the supported way to tell CodeMirror to re-read the DOM. Nothing in
 * the editor called it.
 */

/**
 * Sub-pixel noise to ignore.
 *
 * `ResizeObserver` reports fractional heights, and re-measuring can itself nudge layout by a
 * fraction — so comparing exactly would let a widget trade 100.0 and 100.0000001 forever.
 */
export const WIDGET_MEASURE_EPSILON_PX = 0.5;

/**
 * Whether a height change is worth a re-measure.
 *
 * This is the loop guard: `requestMeasure` triggers a measure phase, a measure phase can change
 * layout, and a layout change fires the observer again. The failure it prevents is not a wrong
 * caret but a pinned CPU, so it is the part worth stating separately and testing.
 */
export function widgetHeightChanged(last: number, next: number): boolean {
  if (!Number.isFinite(next)) return false;
  if (!Number.isFinite(last)) return true;
  return Math.abs(next - last) > WIDGET_MEASURE_EPSILON_PX;
}

/** Just the part of `EditorView` this needs, so the util carries no CodeMirror import. */
export interface MeasurableView {
  requestMeasure: () => void;
}

/** The measured element, narrowed to what is read here so tests need no DOM. */
export interface MeasurableWidget {
  offsetHeight: number;
}

interface TrackedWidget {
  observer: ResizeObserver;
  lastHeight: number;
}

const tracked = new WeakMap<object, TrackedWidget>();

/**
 * Re-measure the editor whenever this widget's height changes.
 *
 * Safe to call repeatedly for the same element — `updateDOM` reuses the host div, so the same DOM
 * node comes back through `toDOM`'s sibling path more than once.
 */
export function trackWidgetHeight(dom: MeasurableWidget, view: MeasurableView): void {
  if (typeof ResizeObserver === 'undefined') return;
  if (tracked.has(dom)) return;

  const entry: TrackedWidget = {
    observer: new ResizeObserver(() => {
      const next = dom.offsetHeight;
      if (!widgetHeightChanged(entry.lastHeight, next)) return;
      entry.lastHeight = next;
      view.requestMeasure();
    }),
    lastHeight: dom.offsetHeight,
  };

  entry.observer.observe(dom as unknown as Element);
  tracked.set(dom, entry);
}

/** Stop observing. Called from each widget's `destroy`, since the host div is thrown away there. */
export function untrackWidgetHeight(dom: MeasurableWidget): void {
  const entry = tracked.get(dom);
  if (!entry) return;
  entry.observer.disconnect();
  tracked.delete(dom);
}
