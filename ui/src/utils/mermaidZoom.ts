/**
 * Pure pan & zoom viewport math for Mermaid diagrams (unit-testable under Node strip-types).
 */

export const MERMAID_MIN_ZOOM = 0.2;
export const MERMAID_MAX_ZOOM = 5.0;
export const MERMAID_INLINE_MIN_ZOOM = 0.4;
export const MERMAID_INLINE_MAX_ZOOM = 3.0;

export interface MermaidViewportState {
  zoom: number;
  panX: number;
  panY: number;
}

export function clampMermaidZoom(
  zoom: number,
  min = MERMAID_MIN_ZOOM,
  max = MERMAID_MAX_ZOOM
): number {
  if (!Number.isFinite(zoom)) return 1;
  return Math.round(Math.max(min, Math.min(max, zoom)) * 1000) / 1000;
}

/** Multiplicative zoom step so zooming feels uniform from 20% through 500%. */
export function stepMermaidZoom(
  currentZoom: number,
  direction: 'in' | 'out',
  min = MERMAID_MIN_ZOOM,
  max = MERMAID_MAX_ZOOM
): number {
  const factor = direction === 'in' ? 1.25 : 1 / 1.25;
  const raw = currentZoom * factor;
  // Snap cleanly to 1.0 when crossing 100%
  if ((currentZoom < 1 && raw > 0.96 && raw < 1.08) || (currentZoom > 1 && raw < 1.04 && raw > 0.92)) {
    return 1;
  }
  return clampMermaidZoom(raw, min, max);
}

/**
 * Compute a centered pan + zoom state that fits `contentW x contentH` inside
 * `viewportW x viewportH` with padding. Caps auto-fit zoom at `maxAutoZoom` so
 * small diagrams remain legible instead of blowing up to giant pixel scale.
 */
export function computeMermaidFitViewport(
  contentW: number,
  contentH: number,
  viewportW: number,
  viewportH: number,
  padding = 36,
  maxAutoZoom = 1.25
): MermaidViewportState {
  if (
    !Number.isFinite(contentW) ||
    !Number.isFinite(contentH) ||
    !Number.isFinite(viewportW) ||
    !Number.isFinite(viewportH) ||
    contentW <= 0 ||
    contentH <= 0 ||
    viewportW <= 0 ||
    viewportH <= 0
  ) {
    return { zoom: 1, panX: 0, panY: 0 };
  }

  const availW = Math.max(40, viewportW - padding * 2);
  const availH = Math.max(40, viewportH - padding * 2);
  const fitZoom = clampMermaidZoom(
    Math.min(availW / contentW, availH / contentH, maxAutoZoom)
  );
  const scaledW = contentW * fitZoom;
  const scaledH = contentH * fitZoom;
  return {
    zoom: fitZoom,
    panX: Math.round((viewportW - scaledW) / 2),
    panY: Math.round((viewportH - scaledH) / 2),
  };
}

/** Center content at an explicit zoom level (e.g. 100%). */
export function computeMermaidCenteredViewport(
  contentW: number,
  contentH: number,
  viewportW: number,
  viewportH: number,
  targetZoom: number
): MermaidViewportState {
  const zoom = clampMermaidZoom(targetZoom);
  if (
    !Number.isFinite(contentW) ||
    !Number.isFinite(contentH) ||
    !Number.isFinite(viewportW) ||
    !Number.isFinite(viewportH) ||
    contentW <= 0 ||
    contentH <= 0 ||
    viewportW <= 0 ||
    viewportH <= 0
  ) {
    return { zoom, panX: 0, panY: 0 };
  }
  return {
    zoom,
    panX: Math.round((viewportW - contentW * zoom) / 2),
    panY: Math.round((viewportH - contentH * zoom) / 2),
  };
}

/**
 * Zoom around a specific focal point `(anchorX, anchorY)` in viewport coordinates
 * so the point under the user's cursor (or viewport center) stays stationary.
 */
export function zoomMermaidAroundPoint(
  state: MermaidViewportState,
  nextZoom: number,
  anchorX: number,
  anchorY: number
): MermaidViewportState {
  const clamped = clampMermaidZoom(nextZoom);
  const oldZoom = state.zoom > 0 ? state.zoom : 1;
  const worldX = (anchorX - state.panX) / oldZoom;
  const worldY = (anchorY - state.panY) / oldZoom;
  return {
    zoom: clamped,
    panX: Math.round((anchorX - worldX * clamped) * 10) / 10,
    panY: Math.round((anchorY - worldY * clamped) * 10) / 10,
  };
}
