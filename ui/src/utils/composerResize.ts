/**
 * Grow a composer textarea with its content, up to a cap.
 *
 * Shared by the Work and SpecFlow composers. Both had their own copy, and both had the same bug:
 * measuring requires setting `height: auto`, which momentarily removes the overflow that makes
 * the textarea scrollable — and a textarea that cannot scroll has `scrollTop` 0. Once the draft
 * is past the cap, that reset is visible on every keystroke: the view snaps to the first line and
 * the browser then scrolls the caret back, which reads as the composer shaking as you type.
 *
 * Restoring the offset is only observable in the case it fixes; below the cap there is no
 * overflow to lose.
 */

/** Optional wrapper element whose height is held steady during `height: auto` measurement. */
export interface ResizableTextareaParent {
  readonly offsetHeight: number;
  style: { minHeight: string };
}

/** The parts of a textarea this needs — narrow enough to fake in a test. */
export interface ResizableTextarea {
  readonly scrollHeight: number;
  readonly clientHeight?: number;
  readonly value?: string;
  scrollTop: number;
  style: { height: string };
  readonly parentElement?: ResizableTextareaParent | null;
}

const prevValueLengthByEl = new WeakMap<object, number>();

/**
 * Resize the composer textarea to fit its content up to `maxHeightPx`.
 *
 * Fast-path while typing forward (text length did not shrink): checks `scrollHeight` against
 * `clientHeight` without toggling `height: auto` or writing any styles, avoiding forced reflows
 * on every keystroke. When text shrinks or height has not been initialized yet, locks the parent
 * wrapper's `minHeight` during the `height: auto` -> `scrollHeight` read so the flex sibling chat
 * stream above the composer never temporarily expands, clamps `scrollTop`, and bounces back.
 *
 * Returns `true` when the textarea's resolved height actually changed.
 */
export function resizeTextareaToContent(el: ResizableTextarea, maxHeightPx: number): boolean {
  const previousHeight = el.style.height;
  const currentPx = Number.parseFloat(previousHeight);
  const valLen = typeof el.value === 'string' ? el.value.length : -1;
  const prevLen = prevValueLengthByEl.get(el);

  // Fast path: typing forward (never got shorter) with an already-established height.
  if (
    valLen >= 0 &&
    prevLen !== undefined &&
    valLen >= prevLen &&
    Number.isFinite(currentPx) &&
    currentPx > 0
  ) {
    // Already at cap and typing more characters -> guaranteed to stay at cap with zero DOM reads!
    if (currentPx >= maxHeightPx) {
      prevValueLengthByEl.set(el, valLen);
      return false;
    }
    if (typeof el.clientHeight === 'number' && el.clientHeight > 0) {
      const sh = el.scrollHeight;
      prevValueLengthByEl.set(el, valLen);
      if (sh <= el.clientHeight) {
        return false;
      }
      const nextHeight = `${Math.min(sh, maxHeightPx)}px`;
      if (nextHeight === previousHeight) {
        return false;
      }
      el.style.height = nextHeight;
      return true;
    }
  }

  const previousScrollTop = el.scrollTop;
  const parent = el.parentElement;
  const holdParentHeight = Boolean(parent && parent.offsetHeight > 0);
  const prevParentMinHeight = holdParentHeight ? parent!.style.minHeight : '';
  if (holdParentHeight) {
    parent!.style.minHeight = `${parent!.offsetHeight}px`;
  }
  let nextHeight = previousHeight;
  try {
    el.style.height = 'auto';
    nextHeight = `${Math.min(el.scrollHeight, maxHeightPx)}px`;
    el.style.height = nextHeight;
    if (el.scrollTop !== previousScrollTop) {
      el.scrollTop = previousScrollTop;
    }
  } finally {
    if (holdParentHeight) {
      parent!.style.minHeight = prevParentMinHeight;
    }
  }
  if (valLen >= 0) {
    prevValueLengthByEl.set(el, valLen);
  }
  return nextHeight !== previousHeight;
}
