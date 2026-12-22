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
  scrollTop: number;
  style: { height: string };
  readonly parentElement?: ResizableTextareaParent | null;
}

/**
 * Resize the composer textarea to fit its content up to `maxHeightPx`.
 *
 * Locking the parent wrapper's `minHeight` during the `height: auto` -> `scrollHeight` read
 * prevents the flex sibling chat stream above the composer from temporarily expanding, clamping
 * `scrollTop` upward, and bouncing back down on every keystroke.
 *
 * Returns `true` when the textarea's resolved height actually changed.
 */
export function resizeTextareaToContent(el: ResizableTextarea, maxHeightPx: number): boolean {
  const previousHeight = el.style.height;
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
  return nextHeight !== previousHeight;
}
