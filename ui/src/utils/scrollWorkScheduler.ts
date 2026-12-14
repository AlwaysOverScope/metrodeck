/**
 * Pacing the work a scroll handler does.
 *
 * Scrolling the chat was very laggy on a session you had just opened, easing off after a while.
 * The handler ran in full on every scroll event, and two things in it are expensive:
 *
 *   - reading `scrollHeight` / `clientHeight`, which forces a synchronous layout
 *   - `measureTurnAnchor`, which is `querySelectorAll('[data-turn-id]')` followed by a
 *     `getBoundingClientRect()` on **every turn** — about 75 of them on a freshly opened session
 *
 * Scroll events fire far more often than frames, so that is dozens of forced layouts and several
 * thousand rect reads per second. It eases off later because `content-visibility: auto` remembers
 * each turn's last rendered size, so the same reads get cheap once a session has been scrolled
 * through once — which is exactly the "bad at first, fine afterwards" shape.
 *
 * Neither piece of work needs to happen per event:
 *
 *   - the viewport state (near the bottom? reached the top?) only has to be right once per frame,
 *     because nothing can observe it in between
 *   - the scroll anchor is only read when leaving or restoring a session, so measuring it while
 *     the scroll is still moving is pure waste — the position is about to change anyway
 *
 * So frame work is coalesced to one run per frame, and settle work is deferred until scrolling
 * stops. Timing is injected so both can be tested without a browser.
 */

export interface ScrollWorkTiming {
  requestFrame: (cb: () => void) => number;
  cancelFrame: (handle: number) => void;
  setTimer: (cb: () => void, ms: number) => number;
  clearTimer: (handle: number) => void;
}

export interface ScrollWorkOptions {
  /** Cheap viewport bookkeeping. Runs at most once per frame. */
  onFrame: () => void;
  /** Expensive measurement. Runs once, after scrolling has stopped for `settleMs`. */
  onSettled: () => void;
  settleMs: number;
  timing: ScrollWorkTiming;
}

export interface ScrollWorkScheduler {
  /** Call for every scroll event. */
  notify: () => void;
  /**
   * Run anything pending right now.
   *
   * For the moment the DOM is about to change under us — a session switch — where deferred work
   * would otherwise measure the wrong session, or never run at all.
   */
  flush: () => void;
  /** Drop pending work without running it. */
  cancel: () => void;
}

export function createScrollWorkScheduler(opts: ScrollWorkOptions): ScrollWorkScheduler {
  const { onFrame, onSettled, settleMs, timing } = opts;
  let frameHandle: number | null = null;
  let timerHandle: number | null = null;

  const runFrame = () => {
    frameHandle = null;
    onFrame();
  };

  const runSettled = () => {
    timerHandle = null;
    onSettled();
  };

  return {
    notify() {
      if (frameHandle === null) {
        frameHandle = timing.requestFrame(runFrame);
      }
      // Re-armed on every event, so the settle work lands once after the scroll stops rather than
      // repeatedly during it.
      if (timerHandle !== null) {
        timing.clearTimer(timerHandle);
      }
      timerHandle = timing.setTimer(runSettled, settleMs);
    },

    flush() {
      // Frame work first: the settle work reads state the frame work maintains, and running them
      // out of order would persist a position computed from the previous frame.
      if (frameHandle !== null) {
        timing.cancelFrame(frameHandle);
        runFrame();
      }
      if (timerHandle !== null) {
        timing.clearTimer(timerHandle);
        runSettled();
      }
    },

    cancel() {
      if (frameHandle !== null) {
        timing.cancelFrame(frameHandle);
        frameHandle = null;
      }
      if (timerHandle !== null) {
        timing.clearTimer(timerHandle);
        timerHandle = null;
      }
    },
  };
}

/** Browser timing. Split out so the scheduler itself stays testable. */
export function browserScrollWorkTiming(): ScrollWorkTiming {
  return {
    requestFrame: (cb) => requestAnimationFrame(cb),
    cancelFrame: (handle) => cancelAnimationFrame(handle),
    setTimer: (cb, ms) => setTimeout(cb, ms) as unknown as number,
    clearTimer: (handle) => clearTimeout(handle),
  };
}

/**
 * How long scrolling must be quiet before the anchor is measured.
 *
 * Short enough that letting go and switching session immediately still saves the right place
 * (the switch path flushes anyway), long enough to span the gaps between wheel ticks in one
 * continuous scroll so the measurement happens once rather than per tick.
 */
export const SCROLL_SETTLE_MS = 140;
