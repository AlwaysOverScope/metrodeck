/**
 * Android / Mobile Selection-Edge Auto-Scroller
 *
 * Android WebView's native selection-handle auto-scroll reliably scrolls the root
 * document, but often stalls at the viewport edge inside nested flex containers
 * (`height: 100dvh; overflow: hidden` with inner `overflow-y: auto` panes like
 * `.stage-stream`, `.obsidian-page-scroll`, `.diff-viewer-col`, etc.).
 *
 * This helper combines:
 * 1. `selectionchange` focus-caret edge detection (works even when Android's native
 *    overlay teardrop handles intercept `touchmove` events).
 * 2. Continuous `touchmove` RAF edge-scrolling when touch events reach the WebView
 *    during an active DOM or `<textarea>` selection.
 */

const EDGE_THRESHOLD_PX = 72;
const MIN_STEP_PX = 22;
const MAX_STEP_PX = 56;
const SELECTION_SCROLL_COOLDOWN_MS = 85;

function isScrollableVertically(el: HTMLElement): boolean {
  if (el.scrollHeight <= el.clientHeight + 2) return false;
  const style = window.getComputedStyle(el);
  const oy = style.overflowY;
  return oy === 'auto' || oy === 'scroll' || oy === 'overlay';
}

function findVerticalScroller(node: Node | null): HTMLElement | null {
  let cur: HTMLElement | null =
    node instanceof HTMLElement ? node : (node?.parentElement ?? null);
  while (cur && cur !== document.body && cur !== document.documentElement) {
    if (isScrollableVertically(cur)) {
      return cur;
    }
    cur = cur.parentElement;
  }
  return null;
}

function getSelectionFocusRect(sel: Selection): DOMRect | null {
  if (!sel || sel.isCollapsed || sel.rangeCount === 0) return null;

  // Prefer the exact moving (focus) end of the selection
  if (sel.focusNode) {
    try {
      const r = document.createRange();
      r.setStart(sel.focusNode, sel.focusOffset);
      r.collapse(true);
      const rect = r.getBoundingClientRect();
      if (rect && (rect.height > 0 || rect.width > 0 || rect.top !== 0 || rect.bottom !== 0)) {
        return rect;
      }
      const rects = r.getClientRects();
      if (rects.length > 0) return rects[0];
    } catch {
      // fall through to range rects
    }
  }

  try {
    const range = sel.getRangeAt(0);
    const rects = range.getClientRects();
    if (rects.length > 0) {
      // Determine whether focus is closer to start or end of range
      let useEnd = true;
      if (sel.focusNode) {
        try {
          const probe = document.createRange();
          probe.setStart(sel.focusNode, sel.focusOffset);
          probe.collapse(true);
          const cmpStart = probe.compareBoundaryPoints(Range.START_TO_START, range);
          if (cmpStart <= 0) useEnd = false;
        } catch {
          // default end
        }
      }
      return useEnd ? rects[rects.length - 1] : rects[0];
    }
    const bounding = range.getBoundingClientRect();
    if (bounding.height > 0 || bounding.width > 0) return bounding;
  } catch {
    // ignore
  }
  return null;
}

function hasActiveSelection(): boolean {
  const sel = window.getSelection();
  if (sel && !sel.isCollapsed && sel.toString().length > 0) {
    return true;
  }
  const active = document.activeElement;
  if (active instanceof HTMLTextAreaElement || active instanceof HTMLInputElement) {
    try {
      return (active.selectionEnd ?? 0) > (active.selectionStart ?? 0);
    } catch {
      return false;
    }
  }
  return false;
}

export function installAndroidSelectionAutoScroll(): () => void {
  if (typeof window === 'undefined' || typeof document === 'undefined') {
    return () => {};
  }

  let lastSelSignature = '';
  let lastSelScrollAt = 0;
  let glideRaf: number | null = null;
  let touchRaf: number | null = null;
  let touchScroller: HTMLElement | null = null;
  let touchVelocity = 0;

  function stopGlide() {
    if (glideRaf !== null) {
      cancelAnimationFrame(glideRaf);
      glideRaf = null;
    }
  }

  function stopTouchLoop() {
    touchVelocity = 0;
    touchScroller = null;
    if (touchRaf !== null) {
      cancelAnimationFrame(touchRaf);
      touchRaf = null;
    }
  }

  function smoothScrollStep(scroller: HTMLElement, totalDelta: number) {
    stopGlide();
    const frames = 6;
    const perFrame = totalDelta / frames;
    let count = 0;
    const tick = () => {
      if (count >= frames) {
        glideRaf = null;
        return;
      }
      scroller.scrollTop += perFrame;
      count += 1;
      glideRaf = requestAnimationFrame(tick);
    };
    glideRaf = requestAnimationFrame(tick);
  }

  function onSelectionChange() {
    const sel = window.getSelection();
    if (!sel || sel.isCollapsed) {
      lastSelSignature = '';
      stopGlide();
      stopTouchLoop();
      return;
    }

    const sig = `${sel.anchorOffset}:${sel.focusOffset}:${sel.toString().length}`;
    if (sig === lastSelSignature) return;
    lastSelSignature = sig;

    const now = performance.now();
    if (now - lastSelScrollAt < SELECTION_SCROLL_COOLDOWN_MS) return;

    const scroller = findVerticalScroller(sel.focusNode ?? sel.anchorNode);
    if (!scroller) return;

    const caretRect = getSelectionFocusRect(sel);
    if (!caretRect) return;

    const sRect = scroller.getBoundingClientRect();
    const topDist = caretRect.top - sRect.top;
    const botDist = sRect.bottom - caretRect.bottom;

    if (botDist < EDGE_THRESHOLD_PX && scroller.scrollTop + scroller.clientHeight < scroller.scrollHeight - 1) {
      const ratio = Math.max(0, Math.min(1, 1 - botDist / EDGE_THRESHOLD_PX));
      const delta = MIN_STEP_PX + (MAX_STEP_PX - MIN_STEP_PX) * ratio;
      lastSelScrollAt = now;
      smoothScrollStep(scroller, delta);
    } else if (topDist < EDGE_THRESHOLD_PX && scroller.scrollTop > 0) {
      const ratio = Math.max(0, Math.min(1, 1 - topDist / EDGE_THRESHOLD_PX));
      const delta = MIN_STEP_PX + (MAX_STEP_PX - MIN_STEP_PX) * ratio;
      lastSelScrollAt = now;
      smoothScrollStep(scroller, -delta);
    }
  }

  function runTouchLoop() {
    if (!touchScroller || touchVelocity === 0 || !hasActiveSelection()) {
      stopTouchLoop();
      return;
    }
    const maxTop = touchScroller.scrollHeight - touchScroller.clientHeight;
    const nextTop = Math.max(0, Math.min(maxTop, touchScroller.scrollTop + touchVelocity));
    if (nextTop !== touchScroller.scrollTop) {
      touchScroller.scrollTop = nextTop;
    }
    touchRaf = requestAnimationFrame(runTouchLoop);
  }

  function onTouchMove(ev: TouchEvent) {
    if (ev.touches.length !== 1 || !hasActiveSelection()) {
      if (touchRaf !== null) stopTouchLoop();
      return;
    }
    const t = ev.touches[0];
    const sel = window.getSelection();
    const anchor =
      sel && !sel.isCollapsed
        ? (sel.focusNode ?? sel.anchorNode)
        : (document.activeElement as Node | null);
    const scroller = findVerticalScroller(anchor);
    if (!scroller) {
      stopTouchLoop();
      return;
    }

    const sRect = scroller.getBoundingClientRect();
    const topDist = t.clientY - sRect.top;
    const botDist = sRect.bottom - t.clientY;

    if (botDist < EDGE_THRESHOLD_PX && scroller.scrollTop + scroller.clientHeight < scroller.scrollHeight - 1) {
      const ratio = Math.max(0, Math.min(1, 1 - botDist / EDGE_THRESHOLD_PX));
      touchScroller = scroller;
      touchVelocity = 3 + ratio * 11;
      if (touchRaf === null) {
        touchRaf = requestAnimationFrame(runTouchLoop);
      }
    } else if (topDist < EDGE_THRESHOLD_PX && scroller.scrollTop > 0) {
      const ratio = Math.max(0, Math.min(1, 1 - topDist / EDGE_THRESHOLD_PX));
      touchScroller = scroller;
      touchVelocity = -(3 + ratio * 11);
      if (touchRaf === null) {
        touchRaf = requestAnimationFrame(runTouchLoop);
      }
    } else {
      stopTouchLoop();
    }
  }

  document.addEventListener('selectionchange', onSelectionChange, { passive: true });
  document.addEventListener('touchmove', onTouchMove, { passive: true });
  document.addEventListener('touchend', stopTouchLoop, { passive: true });
  document.addEventListener('touchcancel', stopTouchLoop, { passive: true });

  return () => {
    stopGlide();
    stopTouchLoop();
    document.removeEventListener('selectionchange', onSelectionChange);
    document.removeEventListener('touchmove', onTouchMove);
    document.removeEventListener('touchend', stopTouchLoop);
    document.removeEventListener('touchcancel', stopTouchLoop);
  };
}
