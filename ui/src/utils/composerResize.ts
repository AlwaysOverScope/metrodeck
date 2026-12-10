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

/** The parts of a textarea this needs — narrow enough to fake in a test. */
export interface ResizableTextarea {
  readonly scrollHeight: number;
  scrollTop: number;
  style: { height: string };
}

export function resizeTextareaToContent(el: ResizableTextarea, maxHeightPx: number): void {
  const previousScrollTop = el.scrollTop;
  el.style.height = 'auto';
  el.style.height = `${Math.min(el.scrollHeight, maxHeightPx)}px`;
  if (el.scrollTop !== previousScrollTop) {
    el.scrollTop = previousScrollTop;
  }
}
