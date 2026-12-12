/**
 * Spatial Canvas Shape Library — pure SVG geometry & sizing helpers for
 * system architecture, flowchart, and spec diagramming shapes.
 */

export type CanvasShapeVariant =
  | 'rect'
  | 'pill'
  | 'diamond'
  | 'circle'
  | 'database'
  | 'document'
  | 'hexagon'
  | 'parallelogram'
  | 'cloud'
  | 'callout';

export interface CanvasShapeMeta {
  id: CanvasShapeVariant;
  label: string;
  defaultLabel: string;
  defaultW: number;
  defaultH: number;
}

export const CANVAS_SHAPES: CanvasShapeMeta[] = [
  { id: 'rect', label: 'Rectangle', defaultLabel: 'Node', defaultW: 186, defaultH: 92 },
  { id: 'pill', label: 'Pill', defaultLabel: 'Endpoint', defaultW: 186, defaultH: 76 },
  { id: 'diamond', label: 'Diamond', defaultLabel: 'Decision', defaultW: 148, defaultH: 148 },
  { id: 'circle', label: 'Circle', defaultLabel: 'Event', defaultW: 140, defaultH: 140 },
  { id: 'database', label: 'Database', defaultLabel: 'Database', defaultW: 164, defaultH: 124 },
  { id: 'document', label: 'Document', defaultLabel: 'Document', defaultW: 176, defaultH: 112 },
  { id: 'hexagon', label: 'Hexagon', defaultLabel: 'Worker', defaultW: 186, defaultH: 102 },
  { id: 'parallelogram', label: 'Data / I/O', defaultLabel: 'Stream', defaultW: 192, defaultH: 92 },
  { id: 'cloud', label: 'Cloud', defaultLabel: 'Cloud', defaultW: 204, defaultH: 126 },
  { id: 'callout', label: 'Callout', defaultLabel: 'Note', defaultW: 196, defaultH: 112 },
];

const SHAPE_SET = new Set<string>(CANVAS_SHAPES.map((s) => s.id));

export function isCanvasShapeVariant(raw: unknown): raw is CanvasShapeVariant {
  return typeof raw === 'string' && SHAPE_SET.has(raw);
}

export function normalizeShapeVariant(raw: unknown): CanvasShapeVariant {
  return isCanvasShapeVariant(raw) ? raw : 'rect';
}

export function getShapeMeta(variant: CanvasShapeVariant): CanvasShapeMeta {
  return CANVAS_SHAPES.find((s) => s.id === variant) ?? CANVAS_SHAPES[0];
}

/**
 * Return crisp SVG path geometry (in `0..w` x `0..h` viewBox coordinates) for complex shapes.
 * Simple primitives (`rect`, `pill`, `diamond`, `circle`) use native SVG `<rect>`/`<polygon>`/`<ellipse>`,
 * while `database`, `document`, `hexagon`, `parallelogram`, `cloud`, and `callout` render via exact scaled paths.
 */
export function buildComplexShapePaths(
  variant: CanvasShapeVariant,
  w: number,
  h: number
): { body: string; detail?: string } | null {
  const pad = 2;
  const x0 = pad;
  const y0 = pad;
  const x1 = Math.max(pad + 8, w - pad);
  const y1 = Math.max(pad + 8, h - pad);
  const bw = x1 - x0;
  const bh = y1 - y0;

  if (variant === 'database') {
    const ry = Math.max(8, Math.min(20, bh * 0.16));
    const rx = bw / 2;
    const topY = y0 + ry;
    const botY = y1 - ry;
    // Cylinder body: top ellipse + sides + bottom arc
    const body = [
      `M ${x0} ${topY}`,
      `A ${rx} ${ry} 0 0 1 ${x1} ${topY}`,
      `L ${x1} ${botY}`,
      `A ${rx} ${ry} 0 0 1 ${x0} ${botY}`,
      'Z',
    ].join(' ');
    // Inner top-lid lower arc for classic cylinder 3D cue
    const detail = `M ${x0} ${topY} A ${rx} ${ry} 0 0 0 ${x1} ${topY}`;
    return { body, detail };
  }

  if (variant === 'document') {
    const wave = Math.max(10, Math.min(22, bh * 0.18));
    const r = 10;
    const baseY = y1 - wave * 0.55;
    const body = [
      `M ${x0 + r} ${y0}`,
      `L ${x1 - r} ${y0}`,
      `Q ${x1} ${y0} ${x1} ${y0 + r}`,
      `L ${x1} ${baseY}`,
      `C ${x0 + bw * 0.72} ${baseY - wave}, ${x0 + bw * 0.34} ${y1 + wave * 0.45}, ${x0} ${baseY}`,
      `L ${x0} ${y0 + r}`,
      `Q ${x0} ${y0} ${x0 + r} ${y0}`,
      'Z',
    ].join(' ');
    return { body };
  }

  if (variant === 'hexagon') {
    const inset = Math.max(16, Math.min(36, bw * 0.17));
    const midY = (y0 + y1) / 2;
    const body = [
      `M ${x0 + inset} ${y0}`,
      `L ${x1 - inset} ${y0}`,
      `L ${x1} ${midY}`,
      `L ${x1 - inset} ${y1}`,
      `L ${x0 + inset} ${y1}`,
      `L ${x0} ${midY}`,
      'Z',
    ].join(' ');
    return { body };
  }

  if (variant === 'parallelogram') {
    const skew = Math.max(16, Math.min(34, bw * 0.16));
    const body = [
      `M ${x0 + skew} ${y0}`,
      `L ${x1} ${y0}`,
      `L ${x1 - skew} ${y1}`,
      `L ${x0} ${y1}`,
      'Z',
    ].join(' ');
    return { body };
  }

  if (variant === 'cloud') {
    // Normalized smooth 100x64 cloud path scaled to (bw, bh)
    const sx = (nx: number) => (x0 + (nx / 100) * bw).toFixed(1);
    const sy = (ny: number) => (y0 + (ny / 64) * bh).toFixed(1);
    const body = [
      `M ${sx(24)} ${sy(56)}`,
      `C ${sx(10)} ${sy(56)}, ${sx(2)} ${sy(47)}, ${sx(3)} ${sy(36)}`,
      `C ${sx(4)} ${sy(26)}, ${sx(12)} ${sy(19)}, ${sx(22)} ${sy(20)}`,
      `C ${sx(26)} ${sy(8)}, ${sx(38)} ${sy(2)}, ${sx(52)} ${sy(4)}`,
      `C ${sx(64)} ${sy(5)}, ${sx(74)} ${sy(12)}, ${sx(77)} ${sy(22)}`,
      `C ${sx(89)} ${sy(22)}, ${sx(98)} ${sy(30)}, ${sx(97)} ${sy(41)}`,
      `C ${sx(96)} ${sy(51)}, ${sx(88)} ${sy(56)}, ${sx(76)} ${sy(56)}`,
      'Z',
    ].join(' ');
    return { body };
  }

  if (variant === 'callout') {
    const tailH = Math.max(12, Math.min(22, bh * 0.19));
    const boxBottom = y1 - tailH;
    const r = 12;
    const tailLeft = x0 + Math.max(20, bw * 0.16);
    const tailTipX = x0 + Math.max(12, bw * 0.1);
    const tailRight = tailLeft + Math.max(18, Math.min(28, bw * 0.14));
    const body = [
      `M ${x0 + r} ${y0}`,
      `L ${x1 - r} ${y0}`,
      `Q ${x1} ${y0} ${x1} ${y0 + r}`,
      `L ${x1} ${boxBottom - r}`,
      `Q ${x1} ${boxBottom} ${x1 - r} ${boxBottom}`,
      `L ${tailRight} ${boxBottom}`,
      `L ${tailTipX} ${y1}`,
      `L ${tailLeft} ${boxBottom}`,
      `L ${x0 + r} ${boxBottom}`,
      `Q ${x0} ${boxBottom} ${x0} ${boxBottom - r}`,
      `L ${x0} ${y0 + r}`,
      `Q ${x0} ${y0} ${x0 + r} ${y0}`,
      'Z',
    ].join(' ');
    return { body };
  }

  return null;
}

/** Crisp 18x18 monoline SVG icon paths for toolbar, selection bar, and context menu buttons. */
export const SHAPE_ICON_PATHS: Record<CanvasShapeVariant, string[]> = {
  rect: ['M 3 4.2 H 15 A 1.8 1.8 0 0 1 16.8 6 V 12 A 1.8 1.8 0 0 1 15 13.8 H 3 A 1.8 1.8 0 0 1 1.2 12 V 6 A 1.8 1.8 0 0 1 3 4.2 Z'],
  pill: ['M 5.5 5 H 12.5 A 4 4 0 0 1 12.5 13 H 5.5 A 4 4 0 0 1 5.5 5 Z'],
  diamond: ['M 9 2 L 16 9 L 9 16 L 2 9 Z'],
  circle: ['M 15 9 A 6 6 0 1 1 3 9 A 6 6 0 1 1 15 9 Z'],
  database: [
    'M 3.5 5.2 A 5.5 2.4 0 0 1 14.5 5.2 V 12.8 A 5.5 2.4 0 0 1 3.5 12.8 Z',
    'M 3.5 5.2 A 5.5 2.4 0 0 0 14.5 5.2',
  ],
  document: [
    'M 3.5 3.2 H 14.5 V 13.2 C 12 11.4 7 15.6 3.5 13.2 Z',
  ],
  hexagon: ['M 5.4 3.5 H 12.6 L 16.2 9 L 12.6 14.5 H 5.4 L 1.8 9 Z'],
  parallelogram: ['M 5.2 4 H 16 L 12.8 14 H 2 Z'],
  cloud: [
    'M 5.2 14 C 3 14 1.8 12.5 2 10.6 C 2.2 9 3.6 7.8 5.2 8 C 5.8 5.4 8 4 10.5 4.4 C 12.5 4.7 13.8 6 14.2 7.8 C 15.8 8 16.8 9.4 16.5 11.2 C 16.2 12.8 15 14 13.2 14 Z',
  ],
  callout: [
    'M 3.8 3.2 H 14.2 A 1.8 1.8 0 0 1 16 5 V 10.6 A 1.8 1.8 0 0 1 14.2 12.4 H 7.6 L 4.4 15.2 V 12.4 H 3.8 A 1.8 1.8 0 0 1 2 10.6 V 5 A 1.8 1.8 0 0 1 3.8 3.2 Z',
  ],
};
