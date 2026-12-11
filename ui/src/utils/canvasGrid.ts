/**
 * The canvas grid dots.
 *
 * Drawn as a `background-image` on the stage, sized and offset so the dots track the viewport as
 * it pans and zooms. Both rules here are small and both are easy to get wrong in a way that is
 * invisible until someone opens an old board.
 */

export interface CanvasViewport {
  x: number;
  y: number;
  zoom: number;
}

/** Spacing of the dot lattice in world units, before zoom. */
const GRID_STEP_WORLD = 24;
/** Below this the dots become visual noise and cost more than they convey. */
const GRID_STEP_MIN_PX = 10;

/**
 * Inline style for the stage's grid layer.
 *
 * When hidden this drops the `background-image` rather than relying on a class, so the dots
 * cannot survive behind a stylesheet whose specificity happens to win — the same scoped-CSS trap
 * that left the working status dot invisible.
 */
export function canvasGridStyle(
  visible: boolean,
  viewport: CanvasViewport
): Record<string, string> {
  if (!visible) return { backgroundImage: 'none' };

  const zoom = Number.isFinite(viewport.zoom) && viewport.zoom > 0 ? viewport.zoom : 1;
  const step = Math.max(GRID_STEP_MIN_PX, GRID_STEP_WORLD * zoom);
  const x = Number.isFinite(viewport.x) ? viewport.x : 0;
  const y = Number.isFinite(viewport.y) ? viewport.y : 0;
  // Modulo twice: the first can return a negative remainder for a negative offset, which would
  // shift the lattice the wrong way when panning up or left.
  const offsetX = ((x % step) + step) % step;
  const offsetY = ((y % step) + step) % step;

  return {
    backgroundSize: `${step}px ${step}px`,
    backgroundPosition: `${offsetX}px ${offsetY}px`,
  };
}

/**
 * Whether the grid is visible, given whatever was in stored settings.
 *
 * Defaults to ON for anything that is not an explicit `false`. The grid predates this toggle, so
 * an install upgrading into it has no stored value — and defaulting the other way would silently
 * strip the dots from every existing board, which reads as a bug rather than a preference.
 */
export function resolveCanvasGridVisible(stored: unknown): boolean {
  return typeof stored === 'boolean' ? stored : true;
}
