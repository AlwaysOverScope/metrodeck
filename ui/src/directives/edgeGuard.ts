/**
 * `v-edge-guard` — keeps a CSS-anchored dropdown inside the viewport.
 *
 * The DOM half of `utils/dropdownPlacement.ts`. A directive rather than a composable because it
 * needs no wiring at the call site: the anchor it must measure against is the menu's own
 * `offsetParent`, which is exactly the `position: relative` wrapper the CSS already positions it
 * from. So adding edge detection to a menu is one attribute, with no refs to thread through and
 * no existing styles to replace — which matters when the menus it is being added to currently
 * look correct in the common case.
 *
 * Everything it reads is measured from the live element, so the stylesheet stays the single source
 * of truth for the gap and the alignment.
 */

import type { Directive } from 'vue';

import { resolveDropdownPlacement } from '@/utils/dropdownPlacement';

/** Keep-away from the window edges, matching the `calc(100vw - 20px)` feel of the menu CSS. */
const EDGE_MARGIN_PX = 8;

interface GuardState {
  /** rAF-coalesced; see `schedule`. */
  reposition: () => void;
  observer: ResizeObserver | null;
  frame: number | null;
}

const states = new WeakMap<HTMLElement, GuardState>();

/**
 * Undo our own corrections before measuring.
 *
 * Without this, a second pass measures the menu where we last put it and the corrections
 * compound — a menu that was nudged right once walks off the other edge on the next scroll.
 */
function resetCorrections(el: HTMLElement): void {
  el.style.removeProperty('top');
  el.style.removeProperty('bottom');
  el.style.removeProperty('transform');
  el.style.removeProperty('max-height');
}

function reposition(el: HTMLElement): void {
  const anchor = el.offsetParent as HTMLElement | null;
  if (!anchor || typeof window === 'undefined') return;

  resetCorrections(el);

  const style = window.getComputedStyle(el);
  const triggerRect = anchor.getBoundingClientRect();
  const menuRect = el.getBoundingClientRect();
  // Derived rather than hardcoded, so `calc(100% + 6px)` and `calc(100% + 8px)` both stay honest.
  const gap = Math.max(0, Math.round(menuRect.top - triggerRect.bottom));

  const placement = resolveDropdownPlacement({
    trigger: { top: triggerRect.top, bottom: triggerRect.bottom },
    // Where the stylesheet actually placed it, with our own corrections removed just above.
    menuLeft: menuRect.left,
    // `scrollHeight` rather than the rect: the rect is already clipped by any `max-height` in the
    // stylesheet, which would make a tall menu look like it fits anywhere.
    menuWidth: menuRect.width,
    menuHeight: el.scrollHeight,
    viewportWidth: window.innerWidth,
    viewportHeight: window.innerHeight,
    gap,
    margin: EDGE_MARGIN_PX,
  });

  if (placement.side === 'top') {
    el.style.top = 'auto';
    el.style.bottom = `calc(100% + ${gap}px)`;
  }
  if (placement.shiftX !== 0) {
    el.style.transform = `translateX(${Math.round(placement.shiftX)}px)`;
  }
  if (placement.clampHeight !== null) {
    el.style.maxHeight = `${Math.round(placement.clampHeight)}px`;
    // A capped menu has to be scrollable, or the cap just hides the overflow.
    if (style.overflowY === 'visible') el.style.overflowY = 'auto';
  }
}

export const vEdgeGuard: Directive<HTMLElement> = {
  mounted(el) {
    const state: GuardState = { reposition: () => {}, observer: null, frame: null };

    /**
     * Coalesce to one measure per frame.
     *
     * `reposition` forces synchronous layout, and the callers are all things that fire in bursts:
     * scroll, resize, and `updated` — which in the chat view runs on every streamed token while a
     * menu happens to be open. It also means the first measure lands after layout has settled,
     * which it has to: several of these menus are filled from a store on the tick they open.
     */
    const run = () => {
      if (state.frame !== null) return;
      state.frame = requestAnimationFrame(() => {
        state.frame = null;
        reposition(el);
      });
    };
    state.reposition = run;
    run();

    // `capture` because the trigger is usually inside a scrolling panel, whose scroll events do
    // not bubble to the window.
    window.addEventListener('scroll', run, { capture: true, passive: true });
    window.addEventListener('resize', run, { passive: true });

    state.observer =
      typeof ResizeObserver === 'undefined' ? null : new ResizeObserver(() => run());
    state.observer?.observe(el);

    states.set(el, state);
  },
  updated(el) {
    // Menu contents change while open — a filter box, a list that finishes loading — and the
    // flip decision depends on the height.
    states.get(el)?.reposition();
  },
  unmounted(el) {
    const state = states.get(el);
    if (!state) return;
    if (state.frame !== null) cancelAnimationFrame(state.frame);
    window.removeEventListener('scroll', state.reposition, { capture: true });
    window.removeEventListener('resize', state.reposition);
    state.observer?.disconnect();
    states.delete(el);
  },
};
