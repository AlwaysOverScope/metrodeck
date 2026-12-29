export interface SessionScrollSnapshot {
  /** True when the user was pinned at/near the bottom of this session. */
  atBottom: boolean;
  /** Exact scrollTop to restore when `atBottom === false`. */
  scrollTop: number;
  /** Observed scrollHeight when captured. */
  scrollHeight: number;
  /**
   * Id of the turn at the top of the viewport, and where it sat relative to that top edge.
   *
   * The pixel offset above cannot be trusted on its own. Turns set `content-visibility: auto`, so
   * an offscreen one reports a 96px placeholder instead of its height — at restore time
   * `scrollHeight` is therefore a large underestimate, and clamping the saved offset into it
   * lands the reader near the TOP of a long session instead of where they were. An element is
   * immune to that: it is found by id and positioned by its real geometry.
   */
  anchorTurnId?: string;
  anchorOffset?: number;
  /** Capture timestamp for LRU eviction. */
  updatedAt: number;
}

export interface ScrollMetrics {
  scrollTop: number;
  scrollHeight: number;
  clientHeight: number;
}

export interface RestoreScrollTarget {
  scrollTop: number;
  atBottom: boolean;
  /** Prefer these over `scrollTop` when present — see `SessionScrollSnapshot.anchorTurnId`. */
  anchorTurnId?: string;
  anchorOffset?: number;
  /**
   * True when the live `scrollHeight` is still far below what was captured, i.e. the turns have
   * not resolved their heights yet. The pixel fallback would be clamped into that short height,
   * so a caller with no anchor should wait rather than scroll somewhere wrong.
   */
  heightNotSettled?: boolean;
}

export const NEAR_BOTTOM_PX = 36;
export const REPIN_BOTTOM_PX = 16;
export const MAX_SAVED_SESSION_SCROLLS = 80;
export const USER_SCROLL_UP_COOLDOWN_MS = 1200;
export const TOUCH_SCROLL_COOLDOWN_MS = 500;

export class ChatScrollStore {
  private readonly snapshots = new Map<string, SessionScrollSnapshot>();
  private readonly maxEntries: number;

  constructor(maxEntries = MAX_SAVED_SESSION_SCROLLS) {
    this.maxEntries = Math.max(1, maxEntries);
  }

  get(sessionKey: string): SessionScrollSnapshot | undefined {
    return this.snapshots.get(sessionKey);
  }

  delete(sessionKey: string): void {
    this.snapshots.delete(sessionKey);
  }

  clear(): void {
    this.snapshots.clear();
  }

  get size(): number {
    return this.snapshots.size;
  }

  capture(
    sessionKey: string,
    metrics: ScrollMetrics,
    opts?: {
      nearBottomPx?: number;
      nowMs?: number;
      /** Turn at the top of the viewport, from `measureTurnAnchor`. */
      anchor?: { id: string; screenOffset: number } | null;
    }
  ): SessionScrollSnapshot | null {
    if (!sessionKey) return null;
    // Never overwrite a valid saved position with detached/hidden/unmounted DOM metrics
    if (
      !Number.isFinite(metrics.clientHeight) ||
      !Number.isFinite(metrics.scrollHeight) ||
      !Number.isFinite(metrics.scrollTop) ||
      metrics.clientHeight <= 0 ||
      metrics.scrollHeight <= 0
    ) {
      return null;
    }

    const nearPx = opts?.nearBottomPx ?? NEAR_BOTTOM_PX;
    const maxScroll = Math.max(0, metrics.scrollHeight - metrics.clientHeight);
    const clampedTop = Math.max(0, Math.min(metrics.scrollTop, maxScroll));
    const distFromBottom = Math.max(0, maxScroll - clampedTop);
    const atBottom = distFromBottom <= nearPx;

    const snap: SessionScrollSnapshot = {
      atBottom,
      scrollTop: clampedTop,
      scrollHeight: metrics.scrollHeight,
      updatedAt: opts?.nowMs ?? Date.now(),
      // Only worth keeping for a mid-history position: the bottom restores by overshooting and
      // letting the browser clamp, which needs no anchor and cannot be thrown off by one.
      ...(!atBottom && opts?.anchor
        ? { anchorTurnId: opts.anchor.id, anchorOffset: opts.anchor.screenOffset }
        : {}),
    };
    this.setLru(sessionKey, snap);
    return snap;
  }

  markPinnedToBottom(
    sessionKey: string,
    metrics?: Partial<ScrollMetrics>,
    nowMs = Date.now()
  ): SessionScrollSnapshot | null {
    if (!sessionKey) return null;
    const scrollHeight =
      typeof metrics?.scrollHeight === 'number' && Number.isFinite(metrics.scrollHeight)
        ? Math.max(0, metrics.scrollHeight)
        : 0;
    const clientHeight =
      typeof metrics?.clientHeight === 'number' && Number.isFinite(metrics.clientHeight)
        ? Math.max(0, metrics.clientHeight)
        : 0;
    const maxScroll = Math.max(0, scrollHeight - clientHeight);
    const snap: SessionScrollSnapshot = {
      atBottom: true,
      scrollTop: maxScroll,
      scrollHeight,
      updatedAt: nowMs,
    };
    this.setLru(sessionKey, snap);
    return snap;
  }

  computeRestoreTarget(sessionKey: string, metrics: ScrollMetrics): RestoreScrollTarget {
    const maxScroll = Math.max(
      0,
      (Number.isFinite(metrics.scrollHeight) ? metrics.scrollHeight : 0) -
        (Number.isFinite(metrics.clientHeight) ? metrics.clientHeight : 0)
    );
    const saved = this.snapshots.get(sessionKey);
    if (!saved || saved.atBottom) {
      return {
        scrollTop: maxScroll,
        atBottom: true,
      };
    }
    // A live height well short of the captured one means one of two things that look identical
    // from here: the turns are still reporting `content-visibility` placeholders, or the
    // transcript genuinely shrank. Only reported alongside an anchor, where it is actionable —
    // the caller can wait for that turn to render. Without an anchor there is nothing to wait
    // for, and deferring on a genuine shrink would leave the restore pending forever.
    const liveHeight = Number.isFinite(metrics.scrollHeight) ? metrics.scrollHeight : 0;
    const heightNotSettled =
      saved.anchorTurnId !== undefined &&
      saved.scrollHeight > 0 &&
      liveHeight > 0 &&
      liveHeight < saved.scrollHeight * 0.75;

    // Fields are omitted rather than set to `undefined` so a caller comparing the whole object
    // for the ordinary case still sees the ordinary shape.
    return {
      scrollTop: Math.max(0, Math.min(saved.scrollTop, maxScroll)),
      atBottom: false,
      ...(saved.anchorTurnId !== undefined
        ? { anchorTurnId: saved.anchorTurnId, anchorOffset: saved.anchorOffset ?? 0 }
        : {}),
      ...(heightNotSettled ? { heightNotSettled: true } : {}),
    };
  }

  private setLru(key: string, snap: SessionScrollSnapshot): void {
    if (this.snapshots.has(key)) {
      this.snapshots.delete(key);
    }
    this.snapshots.set(key, snap);
    while (this.snapshots.size > this.maxEntries) {
      const oldestKey = this.snapshots.keys().next().value;
      if (oldestKey === undefined) break;
      this.snapshots.delete(oldestKey);
    }
  }
}

export function shouldAutoScrollOnUpdate(params: {
  force: boolean;
  isUserNearBottom: boolean;
  hasActiveSelection: boolean;
  nowMs: number;
  userScrolledUpAtMs: number;
  scrollUpCooldownMs?: number;
  isTouching?: boolean;
  isPointerDown?: boolean;
  lastTouchEndAtMs?: number;
  touchCooldownMs?: number;
}): boolean {
  if (params.force) return true;
  if (params.isTouching || params.isPointerDown) return false;
  if (!params.isUserNearBottom) return false;
  if (params.hasActiveSelection) return false;
  const cooldown = params.scrollUpCooldownMs ?? USER_SCROLL_UP_COOLDOWN_MS;
  if (params.userScrolledUpAtMs > 0 && params.nowMs - params.userScrolledUpAtMs < cooldown) {
    return false;
  }
  const touchCooldown = params.touchCooldownMs ?? TOUCH_SCROLL_COOLDOWN_MS;
  if (
    params.lastTouchEndAtMs &&
    params.lastTouchEndAtMs > 0 &&
    params.nowMs - params.lastTouchEndAtMs < touchCooldown
  ) {
    return false;
  }
  return true;
}

/**
 * Decides whether a `scroll` event on `.stage-stream` is a synthetic echo of a
 * programmatic scroll / session restore vs. real user scrolling.
 *
 * Crucially, never drops scroll events while a finger is touching the stream or
 * when `currentScrollTop` moved upward away from the programmatic target (e.g.,
 * an Android fling starting right after a background poll auto-scrolled).
 */
export function shouldIgnoreProgrammaticScrollEvent(params: {
  nowMonoMs: number;
  ignoreUntilMonoMs: number;
  hasPendingRestore: boolean;
  isTouching: boolean;
  isPointerDown?: boolean;
  currentScrollTop: number;
  lastScrollTop: number;
  programmaticTargetTop: number | null;
}): boolean {
  if (params.isTouching || params.isPointerDown) return false;
  if (params.hasPendingRestore) return true;
  if (params.nowMonoMs >= params.ignoreUntilMonoMs) return false;
  const refTop =
    params.programmaticTargetTop !== null
      ? Math.min(params.lastScrollTop, params.programmaticTargetTop)
      : params.lastScrollTop;
  if (params.currentScrollTop < refTop - 2) {
    return false;
  }
  return true;
}

/**
 * Module-scoped singleton so saved per-session scroll positions survive both
 * `<KeepAlive>` deactivation (desktop tabs) and full component unmount/remount
 * (mobile navigation & Desktop Work <-> Dashboard/Config switches).
 */
export const sessionScrollStore = new ChatScrollStore();

/**
 * The "is the reader at the bottom" state machine.
 *
 * Extracted from the scroll handler because every recurrence of "the chat jumped" has come back
 * to this transition, and inline in a view it could not be tested. The inputs are deliberately
 * plain numbers: no DOM, no refs.
 *
 * The defect it was extracted to fix: `clientHeight` was never carried between events, so a
 * scroll event caused by the VIEWPORT changing size was indistinguishable from the reader
 * scrolling. Growing the composer by a line shrinks the stream's viewport, and the browser then
 * clamps `scrollTop` — which arrives as a scroll event moving "up", unpins the view, raises the
 * jump-to-bottom pill, and suppresses auto-scroll for the next 400ms. Nobody scrolled.
 */
export interface NearBottomInput {
  scrollTop: number;
  scrollHeight: number;
  clientHeight: number;
  /** `scrollTop` and `clientHeight` as of the previous scroll event. */
  prevScrollTop: number;
  prevClientHeight: number;
  /** Highest `scrollTop` seen since the view was last pinned, for touch-inertia detection. */
  peakScrollTop: number;
  wasNearBottom: boolean;
  isTouching: boolean;
  touchDraggedUp: boolean;
  scrolledUpAtMs: number;
  nowMs: number;
}

export interface NearBottomState {
  nearBottom: boolean;
  peakScrollTop: number;
  scrolledUpAtMs: number;
  /**
   * The reader deliberately moved away from the bottom. The caller saves the position on this,
   * so it must never be true for a layout artefact.
   */
  sawScrollUp: boolean;
  /** This event came from the viewport resizing, so it carries no intent either way. */
  viewportResized: boolean;
}

export function nextNearBottomState(input: NearBottomInput): NearBottomState {
  const maxScroll = Math.max(0, input.scrollHeight - input.clientHeight);
  const top = Math.max(0, Math.min(input.scrollTop, maxScroll));
  const dist = Math.max(0, maxScroll - top);

  // A viewport-size change moves `maxScroll`, and with it every number this decision rests on —
  // including the peak, which is a `scrollTop` and means something different at a new height.
  // So: carry the pinned state through untouched and rebase the peak. Deciding either way here
  // is what produced the phantom "scrolled up" when the composer grew a line.
  if (input.clientHeight !== input.prevClientHeight) {
    return {
      nearBottom: input.wasNearBottom,
      peakScrollTop: top,
      scrolledUpAtMs: input.scrolledUpAtMs,
      sawScrollUp: false,
      viewportResized: true,
    };
  }

  const movedDown = top > input.prevScrollTop + 0.5;
  const peak = Math.max(input.peakScrollTop, top);
  const movedUp = top < peak - 2 || (input.isTouching && input.touchDraggedUp);

  if (movedUp && dist > 2) {
    return {
      nearBottom: false,
      peakScrollTop: peak,
      scrolledUpAtMs: input.nowMs,
      sawScrollUp: true,
      viewportResized: false,
    };
  }

  const recentlyScrolledUp = input.nowMs - input.scrolledUpAtMs < 400;
  const nearBottom = input.wasNearBottom
    ? !recentlyScrolledUp && !input.touchDraggedUp && dist <= NEAR_BOTTOM_PX
    : !input.touchDraggedUp &&
      ((movedDown && dist <= 8) ||
        (!recentlyScrolledUp && input.scrolledUpAtMs === 0 && dist <= 2));

  return {
    nearBottom,
    // Re-pinning resets the high-water mark, so a later drag is measured from here.
    peakScrollTop: nearBottom ? top : peak,
    scrolledUpAtMs: nearBottom && movedDown && dist <= 8 ? 0 : input.scrolledUpAtMs,
    sawScrollUp: false,
    viewportResized: false,
  };
}

/** How close to the top counts as "reading into the history". */
export const AUTO_LOAD_OLDER_PX = 110;

export interface AutoLoadOlderInput {
  /** Current `scrollTop` of the stream. */
  scrollTop: number;
  /** From [`nextNearBottomState`] — a resize carries no reading intent. */
  viewportResized: boolean;
  /** Pinned to the latest turn, so the reader is not looking at history at all. */
  nearBottom: boolean;
  /** There is an older page to fetch. */
  hasMore: boolean;
  /** A page request is already out. */
  alreadyLoading: boolean;
  /** The whole transcript is (re)loading, so pagination indices are in flux. */
  transcriptLoading: boolean;
  /**
   * A finger is down on the stream. Prepending a page mid-drag cannot be anchored — the loader
   * skips its anchor while touching — so the content would slide under the reader.
   */
  isTouching: boolean;
}

/**
 * Whether a scroll event should pull in the previous page of transcript history.
 *
 * This lived inline in the scroll handler, below an early return taken whenever the reader scrolls
 * up — which is the only way to reach the top of the stream. So it effectively never ran, and
 * history only ever loaded from the explicit button. The predicate is out here so the condition
 * that was silently dead can be stated once and tested.
 */
export function shouldAutoLoadOlderHistory(input: AutoLoadOlderInput): boolean {
  if (input.viewportResized || input.isTouching) return false;
  if (!input.hasMore || input.alreadyLoading || input.transcriptLoading) return false;
  if (input.nearBottom) return false;
  return input.scrollTop < AUTO_LOAD_OLDER_PX;
}
