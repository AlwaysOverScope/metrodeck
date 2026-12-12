/**
 * `v-viewport-clamp` — keeps a click-anchored, `position: fixed` menu inside the window.
 *
 * The DOM half of `utils/pointMenuPlacement.ts`. These menus are placed from a guessed height
 * before they exist, so this is the measurement that was missing: once the menu is on screen,
 * correct it from what it actually is.
 *
 * Corrections are applied as a `transform` and a `max-height` rather than by writing `left`/`top`,
 * because the position comes from a reactive `:style` binding in the template. Writing the same
 * properties would mean two owners for one value; a transform composes with the binding and
 * survives re-renders of it.
 */

import type { Directive } from 'vue';

import { resolvePointMenuPlacement } from '@/utils/pointMenuPlacement';

/** Keep-away from the window edges, matching the 8px the menu openers already use. */
const CLAMP_MARGIN_PX = 8;

interface ClampState {
  measure: () => void;
  observer: ResizeObserver | null;
  frame: number | null;
}

const states = new WeakMap<HTMLElement, ClampState>();

/**
 * Drop our own corrections before measuring.
 *
 * Measuring the element where we last moved it and correcting again compounds the shift, which
 * walks the menu off the opposite edge.
 */
function resetCorrections(el: HTMLElement): void {
  el.style.removeProperty('transform');
  el.style.removeProperty('max-height');
  el.style.removeProperty('overflow-y');
}

function clamp(el: HTMLElement): void {
  if (typeof window === 'undefined') return;

  resetCorrections(el);
  const rect = el.getBoundingClientRect();

  const placement = resolvePointMenuPlacement({
    menuTop: rect.top,
    menuLeft: rect.left,
    menuWidth: rect.width,
    // `scrollHeight` so a menu already capped by a previous pass still reports its full height.
    menuHeight: Math.max(rect.height, el.scrollHeight),
    viewportWidth: window.innerWidth,
    viewportHeight: window.innerHeight,
    margin: CLAMP_MARGIN_PX,
  });

  if (placement.clampHeight !== null) {
    el.style.maxHeight = `${Math.round(placement.clampHeight)}px`;
    // A cap without a scroller just hides the items instead of moving them into reach.
    el.style.overflowY = 'auto';
  }
  if (placement.shiftX !== 0 || placement.shiftY !== 0) {
    el.style.transform = `translate(${Math.round(placement.shiftX)}px, ${Math.round(
      placement.shiftY
    )}px)`;
  }
}

export const vViewportClamp: Directive<HTMLElement> = {
  mounted(el) {
    const state: ClampState = { measure: () => {}, observer: null, frame: null };

    // One measure per frame: `getBoundingClientRect` forces layout, and the observer below can
    // fire several times as a menu's conditional items settle.
    const run = () => {
      if (state.frame !== null) return;
      state.frame = requestAnimationFrame(() => {
        state.frame = null;
        clamp(el);
      });
    };
    state.measure = run;
    run();

    window.addEventListener('resize', run, { passive: true });
    state.observer =
      typeof ResizeObserver === 'undefined' ? null : new ResizeObserver(() => run());
    state.observer?.observe(el);

    states.set(el, state);
  },
  updated(el) {
    // The same menu element is reused for a different target — another session row, say — and the
    // item list that decides its height changes with it.
    states.get(el)?.measure();
  },
  unmounted(el) {
    const state = states.get(el);
    if (!state) return;
    if (state.frame !== null) cancelAnimationFrame(state.frame);
    window.removeEventListener('resize', state.measure);
    state.observer?.disconnect();
    states.delete(el);
  },
};
