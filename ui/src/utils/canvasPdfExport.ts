/**
 * Pure, zero-dependency Vector PDF-1.4 exporter for MetroDeck Spatial Canvas diagram notes (`.board.json`).
 *
 * Renders sections, sticky notes, all 10 architecture/flowchart shapes, text labels,
 * Bezier connectors with directional arrowheads + label pills, freehand pen strokes,
 * and Mermaid diagram cards (with optional 2x rasterized SVG image embedding in browser contexts)
 * into a standards-compliant `%PDF-1.4` binary with accurate `xref` byte offsets.
 */

import { computeConnectorGeometry, type AnchorSide } from './canvasConnectors.ts';
import { collectSectionDescendants, sortSectionsForRender } from './canvasSections.ts';
import { buildComplexShapePaths, normalizeShapeVariant, type CanvasShapeVariant } from './canvasShapes.ts';
import {
  detectMermaidDiagramKind,
  extractMermaidSvgDimensions,
  renderMermaidToSvg,
} from './mermaidRenderer.ts';
import {
  DEFAULT_MARKDOWN_TABLE_TEMPLATE,
  parseEditableTable,
} from './markdownTables.ts';
import {
  DEFAULT_API_FLOW_JSON,
  buildApiFlowSvg,
  computeApiFlowLayout,
  getApiFlowPalette,
  parseApiFlowDiagram,
  resolveMethodBadgeColor,
} from './apiFlowDiagram.ts';
import {
  DEFAULT_EXPORT_THEME_PRESET,
  resolveDiagramExportPalette,
  type DiagramExportPalette,
  type ExportRgb,
  type ExportThemePresetId,
} from './exportThemes.ts';
import { saveExportedBytes, type SaveExportResult } from '../services/fileExport.ts';

export type ExportBoardColor = 'amber' | 'sky' | 'emerald' | 'rose' | 'violet' | 'slate';
export type ExportConnectorDirection = 'forward' | 'backward' | 'both' | 'none';

export interface ExportBoardNode {
  id: string;
  type: 'sticky' | 'shape' | 'text' | 'section' | 'mermaid' | 'table' | 'api_flow';
  x: number;
  y: number;
  w: number;
  h: number;
  text: string;
  color: ExportBoardColor;
  shape?: CanvasShapeVariant;
  parentId?: string | null;
}

export interface ExportBoardConnector {
  id: string;
  fromId: string;
  toId: string;
  label?: string;
  color?: ExportBoardColor;
  direction?: ExportConnectorDirection;
  fromAnchor?: AnchorSide;
  toAnchor?: AnchorSide;
  fromPoint?: { x: number; y: number } | null;
  toPoint?: { x: number; y: number } | null;
}

export interface ExportBoardStroke {
  id: string;
  color: ExportBoardColor;
  width: number;
  points: Array<[number, number]>;
}

export interface ExportBoardState {
  version?: number;
  viewport?: { x: number; y: number; zoom: number };
  nodes: ExportBoardNode[];
  connectors: ExportBoardConnector[];
  strokes: ExportBoardStroke[];
}

export interface EmbeddedJpegImage {
  bytes: Uint8Array;
  width: number;
  height: number;
}

export interface BuildBoardPdfOptions {
  title?: string;
  theme?: 'light' | 'dark';
  preset?: ExportThemePresetId;
  paddingPt?: number;
  exportedAt?: string;
  mermaidImages?: Record<string, EmbeddedJpegImage>;
}

export interface BoardExportBounds {
  minX: number;
  minY: number;
  maxX: number;
  maxY: number;
  width: number;
  height: number;
  isEmpty: boolean;
}

type Rgb = ExportRgb;

function buildPalette(
  theme: 'light' | 'dark',
  preset: ExportThemePresetId = DEFAULT_EXPORT_THEME_PRESET
): DiagramExportPalette {
  return resolveDiagramExportPalette(theme, preset);
}

function rgbFill(c: Rgb): string {
  return `${c.r.toFixed(3)} ${c.g.toFixed(3)} ${c.b.toFixed(3)} rg`;
}

function rgbStroke(c: Rgb): string {
  return `${c.r.toFixed(3)} ${c.g.toFixed(3)} ${c.b.toFixed(3)} RG`;
}

function fmt(n: number): string {
  return Number.isFinite(n) ? Number(n.toFixed(2)).toString() : '0';
}

/**
 * Sanitize UTF-8 strings for PDF standard Type1 Helvetica/Courier WinAnsiEncoding,
 * replacing common typographic Unicode characters cleanly and escaping PDF literals.
 */
export function sanitizePdfText(input: string): string {
  const normalized = (input ?? '')
    .replace(/\r\n/g, '\n')
    .replace(/\r/g, '\n')
    .replace(/[\u2192\u2794\u27A1]/g, '->')
    .replace(/\u2190/g, '<-')
    .replace(/\u2194/g, '<->')
    .replace(/[\u2014\u2013]/g, '--')
    .replace(/[\u2018\u2019]/g, "'")
    .replace(/[\u201C\u201D]/g, '"')
    .replace(/\u2026/g, '...')
    .replace(/[\u2022\u00B7]/g, '*')
    .replace(/\u00A0/g, ' ');

  let out = '';
  for (let i = 0; i < normalized.length; i += 1) {
    const code = normalized.charCodeAt(i);
    if (code >= 32 && code <= 126) {
      out += normalized[i];
    } else if (code === 9) {
      out += '  ';
    } else if (code === 10) {
      out += '\n';
    }
  }
  return out;
}

function escapePdfLiteral(str: string): string {
  return str.replace(/\\/g, '\\\\').replace(/\(/g, '\\(').replace(/\)/g, '\\)');
}

/** Approximate glyph width in points for standard Helvetica / Courier to wrap lines cleanly. */
function estimateTextWidth(text: string, fontSize: number, monospace = false): number {
  if (monospace) return text.length * fontSize * 0.6;
  let units = 0;
  for (let i = 0; i < text.length; i += 1) {
    const ch = text[i];
    if ('iIl1!|.,:;\'"` '.includes(ch)) units += 0.28;
    else if ('fjt()[]{}'.includes(ch)) units += 0.35;
    else if ('mMwW@%'.includes(ch)) units += 0.84;
    else if (ch >= 'A' && ch <= 'Z') units += 0.66;
    else units += 0.54;
  }
  return units * fontSize;
}

function wrapTextLines(
  raw: string,
  maxWidth: number,
  fontSize: number,
  maxLines: number,
  monospace = false
): string[] {
  const clean = sanitizePdfText(raw);
  const paragraphs = clean.split('\n');
  const lines: string[] = [];
  const safeMaxW = Math.max(fontSize * 2, maxWidth);

  for (const para of paragraphs) {
    const trimmed = para.trimEnd();
    if (!trimmed) {
      if (lines.length < maxLines) lines.push('');
      continue;
    }
    const words = trimmed.split(/\s+/);
    let current = '';
    for (const word of words) {
      const candidate = current ? `${current} ${word}` : word;
      if (estimateTextWidth(candidate, fontSize, monospace) <= safeMaxW) {
        current = candidate;
      } else {
        if (current) {
          lines.push(current);
          if (lines.length >= maxLines) break;
        }
        // Break overly long single token if needed
        if (estimateTextWidth(word, fontSize, monospace) > safeMaxW) {
          let chunk = '';
          for (const ch of word) {
            if (estimateTextWidth(chunk + ch, fontSize, monospace) > safeMaxW && chunk) {
              lines.push(chunk);
              if (lines.length >= maxLines) break;
              chunk = ch;
            } else {
              chunk += ch;
            }
          }
          current = chunk;
        } else {
          current = word;
        }
      }
      if (lines.length >= maxLines) break;
    }
    if (lines.length >= maxLines) break;
    if (current) lines.push(current);
  }

  if (lines.length > maxLines) {
    const sliced = lines.slice(0, maxLines);
    const last = sliced[sliced.length - 1];
    sliced[sliced.length - 1] = last.length > 3 ? `${last.slice(0, -3)}...` : `${last}...`;
    return sliced;
  }
  return lines;
}

/**
 * Sanitize a board or note title into a safe `.pdf` download filename.
 */
export function sanitizePdfFilename(rawTitle?: string | null): string {
  const base = (rawTitle ?? '')
    .trim()
    .replace(/\.board\.json$/i, '')
    .replace(/\.context\.md$/i, '.context')
    .replace(/\.md$/i, '')
    .replace(/\.pdf$/i, '')
    .replace(/[\\/:*?"<>|]+/g, '-')
    .replace(/\s+/g, ' ')
    .trim();
  return `${base || 'diagram-note'}.pdf`;
}

/**
 * Parse a `.board.json` string defensively into an `ExportBoardState`.
 */
export function parseBoardJsonForExport(raw: string): ExportBoardState {
  try {
    const parsed = JSON.parse(raw) as Partial<ExportBoardState>;
    return {
      version: typeof parsed?.version === 'number' ? parsed.version : 1,
      viewport: parsed?.viewport,
      nodes: Array.isArray(parsed?.nodes) ? parsed.nodes : [],
      connectors: Array.isArray(parsed?.connectors) ? parsed.connectors : [],
      strokes: Array.isArray(parsed?.strokes) ? parsed.strokes : [],
    };
  } catch {
    return { version: 1, nodes: [], connectors: [], strokes: [] };
  }
}

export interface ExportBoardSelection {
  nodeIds?: Iterable<string>;
  connectorIds?: Iterable<string>;
  strokeIds?: Iterable<string>;
}

/**
 * Filter a board down to ONLY the user's highlighted selection so PDF and PNG exports
 * tightly bound that exact section, single node, or group of nodes:
 * - Includes every selected node plus all recursively nested descendants of any selected section.
 * - Includes explicitly selected connectors (and any endpoint nodes they connect to) plus any
 *   connector whose endpoints both lie inside the included node set (so internal arrows inside a
 *   highlighted section or node group come along automatically).
 * - Includes explicitly selected freehand strokes plus any stroke fully enclosed by a selected section.
 */
export function filterBoardToSelection(
  board: ExportBoardState,
  selection: ExportBoardSelection
): ExportBoardState {
  const rawNodes = Array.isArray(board.nodes) ? board.nodes : [];
  const rawConnectors = Array.isArray(board.connectors) ? board.connectors : [];
  const rawStrokes = Array.isArray(board.strokes) ? board.strokes : [];

  const selectedNodeSet = new Set(selection.nodeIds ?? []);
  const selectedConnSet = new Set(selection.connectorIds ?? []);
  const selectedStrokeSet = new Set(selection.strokeIds ?? []);

  // 1. Expand selected sections to include all recursively nested children & sub-sections
  const includedNodeIds = collectSectionDescendants(rawNodes, selectedNodeSet);

  // 2. If connectors were explicitly selected, include any endpoint nodes they attach to
  for (const c of rawConnectors) {
    if (!selectedConnSet.has(c.id)) continue;
    if (c.fromId) includedNodeIds.add(c.fromId);
    if (c.toId) includedNodeIds.add(c.toId);
  }

  const nodes = rawNodes.filter((n) => includedNodeIds.has(n.id));

  // 3. Keep explicitly selected connectors AND any connector connecting two included nodes
  const connectors = rawConnectors.filter((c) => {
    if (selectedConnSet.has(c.id)) return true;
    const fromIncluded = c.fromId ? includedNodeIds.has(c.fromId) : false;
    const toIncluded = c.toId ? includedNodeIds.has(c.toId) : false;
    return fromIncluded && toIncluded;
  });

  // 4. Keep explicitly selected strokes AND strokes enclosed within any included section
  const includedSections = nodes.filter((n) => n.type === 'section');
  const strokeInsideAnySection = (s: ExportBoardStroke): boolean => {
    if (includedSections.length === 0 || s.points.length === 0) return false;
    let minX = Infinity;
    let minY = Infinity;
    let maxX = -Infinity;
    let maxY = -Infinity;
    for (const [px, py] of s.points) {
      if (px < minX) minX = px;
      if (py < minY) minY = py;
      if (px > maxX) maxX = px;
      if (py > maxY) maxY = py;
    }
    return includedSections.some(
      (sec) =>
        minX >= sec.x - 2 &&
        minY >= sec.y - 2 &&
        maxX <= sec.x + sec.w + 2 &&
        maxY <= sec.y + sec.h + 2
    );
  };

  const strokes = rawStrokes.filter(
    (s) => selectedStrokeSet.has(s.id) || strokeInsideAnySection(s)
  );

  return {
    version: board.version ?? 1,
    viewport: board.viewport,
    nodes,
    connectors,
    strokes,
  };
}

/**
 * Derive a clean export title/filename for a highlighted selection (e.g. "SystemArch - Auth Plane").
 */
export function resolveSelectionExportTitle(
  baseTitle: string | null | undefined,
  board: ExportBoardState,
  selection: ExportBoardSelection
): string {
  const cleanBase = (baseTitle || '').trim();
  const nodeIds = Array.from(selection.nodeIds ?? []);
  const connIds = Array.from(selection.connectorIds ?? []);
  const strokeIds = Array.from(selection.strokeIds ?? []);

  let suffix = 'Selection';
  if (nodeIds.length === 1 && connIds.length === 0 && strokeIds.length === 0) {
    const target = (board.nodes ?? []).find((n) => n.id === nodeIds[0]);
    if (target) {
      let label = '';
      if (target.type === 'api_flow') {
        label = parseApiFlowDiagram(target.text).title || 'API Flow';
      } else if (target.type === 'mermaid') {
        label = `Mermaid ${detectMermaidDiagramKind(target.text)}`;
      } else if (target.type === 'table') {
        label = 'Table';
      } else {
        label = (target.text || '').split(/\r?\n/)[0]?.trim() || '';
      }
      if (label) {
        suffix = label.slice(0, 48).trim();
      }
    }
  }

  return cleanBase ? `${cleanBase} - ${suffix}` : suffix;
}

/**
 * Compute tight world-space bounding box across all nodes, connectors, and strokes.
 */
export function computeBoardExportBounds(board: ExportBoardState): BoardExportBounds {
  let minX = Infinity;
  let minY = Infinity;
  let maxX = -Infinity;
  let maxY = -Infinity;

  const includePoint = (x: number, y: number, pad = 0) => {
    if (!Number.isFinite(x) || !Number.isFinite(y)) return;
    minX = Math.min(minX, x - pad);
    minY = Math.min(minY, y - pad);
    maxX = Math.max(maxX, x + pad);
    maxY = Math.max(maxY, y + pad);
  };

  for (const n of board.nodes) {
    includePoint(n.x, n.y);
    includePoint(n.x + Math.max(10, n.w), n.y + Math.max(10, n.h));
  }

  const nodeMap = new Map(board.nodes.map((n) => [n.id, n]));
  const nodeById = (id: string) => nodeMap.get(id);
  for (const c of board.connectors) {
    const geom = computeConnectorGeometry(c, nodeById);
    if (!geom) continue;
    includePoint(geom.x1, geom.y1, 14);
    includePoint(geom.x2, geom.y2, 14);
    includePoint(geom.c1.x, geom.c1.y, 6);
    includePoint(geom.c2.x, geom.c2.y, 6);
    includePoint(geom.midX, geom.midY, c.label ? 32 : 8);
  }

  for (const s of board.strokes) {
    const pad = Math.max(2, s.width || 2);
    for (const [px, py] of s.points) {
      includePoint(px, py, pad);
    }
  }

  if (!Number.isFinite(minX) || !Number.isFinite(minY)) {
    return { minX: 0, minY: 0, maxX: 640, maxY: 400, width: 640, height: 400, isEmpty: true };
  }

  return {
    minX,
    minY,
    maxX,
    maxY,
    width: Math.max(1, maxX - minX),
    height: Math.max(1, maxY - minY),
    isEmpty: false,
  };
}

// ============================================================================
// Vector Path Conversion (SVG path commands -> native PDF path operators)
// ============================================================================

/**
 * Convert an SVG elliptical arc segment into 1..4 cubic Bezier segments
 * (W3C SVG 1.1 Implementation Notes F.6.5 & F.6.6).
 */
function svgArcToCubicBeziers(
  x1: number,
  y1: number,
  rxIn: number,
  ryIn: number,
  xAxisRotationDeg: number,
  largeArcFlag: number,
  sweepFlag: number,
  x2: number,
  y2: number
): Array<[number, number, number, number, number, number]> {
  if ((x1 === x2 && y1 === y2) || rxIn === 0 || ryIn === 0) {
    return [[x1, y1, x2, y2, x2, y2]];
  }
  let rx = Math.abs(rxIn);
  let ry = Math.abs(ryIn);
  const phi = (xAxisRotationDeg * Math.PI) / 180;
  const cosPhi = Math.cos(phi);
  const sinPhi = Math.sin(phi);

  const dx2 = (x1 - x2) / 2;
  const dy2 = (y1 - y2) / 2;
  const x1p = cosPhi * dx2 + sinPhi * dy2;
  const y1p = -sinPhi * dx2 + cosPhi * dy2;

  const rxSq = rx * rx;
  const rySq = ry * ry;
  const x1pSq = x1p * x1p;
  const y1pSq = y1p * y1p;

  const lambda = x1pSq / rxSq + y1pSq / rySq;
  if (lambda > 1) {
    const scale = Math.sqrt(lambda);
    rx *= scale;
    ry *= scale;
  }

  const rx2 = rx * rx;
  const ry2 = ry * ry;
  const num = Math.max(0, rx2 * ry2 - rx2 * y1pSq - ry2 * x1pSq);
  const den = rx2 * y1pSq + ry2 * x1pSq;
  const sign = largeArcFlag === sweepFlag ? -1 : 1;
  const coef = den > 1e-9 ? sign * Math.sqrt(num / den) : 0;
  const cxp = (coef * rx * y1p) / ry;
  const cyp = (-coef * ry * x1p) / rx;

  const cx = cosPhi * cxp - sinPhi * cyp + (x1 + x2) / 2;
  const cy = sinPhi * cxp + cosPhi * cyp + (y1 + y2) / 2;

  const vecAngle = (ux: number, uy: number, vx: number, vy: number) => {
    const dot = ux * vx + uy * vy;
    const len = Math.hypot(ux, uy) * Math.hypot(vx, vy);
    const ratio = len > 1e-9 ? Math.max(-1, Math.min(1, dot / len)) : 1;
    const ang = Math.acos(ratio);
    return ux * vy - uy * vx < 0 ? -ang : ang;
  };

  const ux = (x1p - cxp) / rx;
  const uy = (y1p - cyp) / ry;
  const vx = (-x1p - cxp) / rx;
  const vy = (-y1p - cyp) / ry;

  const theta1 = vecAngle(1, 0, ux, uy);
  let deltaTheta = vecAngle(ux, uy, vx, vy);
  if (sweepFlag === 0 && deltaTheta > 0) deltaTheta -= Math.PI * 2;
  if (sweepFlag === 1 && deltaTheta < 0) deltaTheta += Math.PI * 2;

  const segments = Math.max(1, Math.ceil(Math.abs(deltaTheta) / (Math.PI / 2)));
  const segAngle = deltaTheta / segments;
  const k = (4 / 3) * Math.tan(segAngle / 4);

  const mapPt = (ax: number, ay: number): [number, number] => [
    cx + cosPhi * (rx * ax) - sinPhi * (ry * ay),
    cy + sinPhi * (rx * ax) + cosPhi * (ry * ay),
  ];

  const out: Array<[number, number, number, number, number, number]> = [];
  for (let i = 0; i < segments; i += 1) {
    const t1 = theta1 + i * segAngle;
    const t2 = t1 + segAngle;
    const cos1 = Math.cos(t1);
    const sin1 = Math.sin(t1);
    const cos2 = Math.cos(t2);
    const sin2 = Math.sin(t2);

    const [c1x, c1y] = mapPt(cos1 - k * sin1, sin1 + k * cos1);
    const [c2x, c2y] = mapPt(cos2 + k * sin2, sin2 - k * cos2);
    const [ex, ey] = mapPt(cos2, sin2);
    out.push([c1x, c1y, c2x, c2y, ex, ey]);
  }
  return out;
}

/**
 * Convert an SVG path string (`M`, `L`, `Q`, `C`, `A`, `Z`) in local node space
 * into PDF drawing operators mapped via `(tx, ty)`.
 */
function svgPathToPdfOps(
  d: string,
  tx: (x: number) => number,
  ty: (y: number) => number
): string[] {
  const tokens = d.match(/[MLQCAZmlqcaz]|-?\d*\.?\d+(?:e[-+]?\d+)?/g);
  if (!tokens) return [];
  const ops: string[] = [];
  let idx = 0;
  let cmd = '';
  let curX = 0;
  let curY = 0;
  let startX = 0;
  let startY = 0;

  const nextNum = () => Number.parseFloat(tokens[idx++] ?? '0');

  while (idx < tokens.length) {
    const tok = tokens[idx];
    if (/^[MLQCAZmlqcaz]$/.test(tok)) {
      cmd = tok;
      idx += 1;
      if (cmd === 'Z' || cmd === 'z') {
        ops.push('h');
        curX = startX;
        curY = startY;
        continue;
      }
    }
    if (cmd === 'M') {
      curX = nextNum();
      curY = nextNum();
      startX = curX;
      startY = curY;
      ops.push(`${fmt(tx(curX))} ${fmt(ty(curY))} m`);
      cmd = 'L';
    } else if (cmd === 'L') {
      curX = nextNum();
      curY = nextNum();
      ops.push(`${fmt(tx(curX))} ${fmt(ty(curY))} l`);
    } else if (cmd === 'Q') {
      const qx = nextNum();
      const qy = nextNum();
      const ex = nextNum();
      const ey = nextNum();
      // Exact quadratic -> cubic Bezier degree elevation
      const c1x = curX + (2 / 3) * (qx - curX);
      const c1y = curY + (2 / 3) * (qy - curY);
      const c2x = ex + (2 / 3) * (qx - ex);
      const c2y = ey + (2 / 3) * (qy - ey);
      ops.push(
        `${fmt(tx(c1x))} ${fmt(ty(c1y))} ${fmt(tx(c2x))} ${fmt(ty(c2y))} ${fmt(tx(ex))} ${fmt(ty(ey))} c`
      );
      curX = ex;
      curY = ey;
    } else if (cmd === 'C') {
      const c1x = nextNum();
      const c1y = nextNum();
      const c2x = nextNum();
      const c2y = nextNum();
      const ex = nextNum();
      const ey = nextNum();
      ops.push(
        `${fmt(tx(c1x))} ${fmt(ty(c1y))} ${fmt(tx(c2x))} ${fmt(ty(c2y))} ${fmt(tx(ex))} ${fmt(ty(ey))} c`
      );
      curX = ex;
      curY = ey;
    } else if (cmd === 'A') {
      const rx = nextNum();
      const ry = nextNum();
      const rot = nextNum();
      const largeArc = nextNum();
      const sweep = nextNum();
      const ex = nextNum();
      const ey = nextNum();
      const cubics = svgArcToCubicBeziers(curX, curY, rx, ry, rot, largeArc, sweep, ex, ey);
      for (const [c1x, c1y, c2x, c2y, px, py] of cubics) {
        ops.push(
          `${fmt(tx(c1x))} ${fmt(ty(c1y))} ${fmt(tx(c2x))} ${fmt(ty(c2y))} ${fmt(tx(px))} ${fmt(ty(py))} c`
        );
      }
      curX = ex;
      curY = ey;
    } else {
      idx += 1;
    }
  }
  return ops;
}

/** Build a rounded rectangle path in PDF page coordinates (top-left x,y in world space mapped via tx/ty). */
function roundedRectPdfOps(
  x: number,
  y: number,
  w: number,
  h: number,
  rIn: number,
  tx: (wx: number) => number,
  ty: (wy: number) => number
): string[] {
  const r = Math.max(0, Math.min(rIn, w / 2, h / 2));
  const k = r * 0.55228475;
  const x0 = x;
  const y0 = y;
  const x1 = x + w;
  const y1 = y + h;
  return [
    `${fmt(tx(x0 + r))} ${fmt(ty(y0))} m`,
    `${fmt(tx(x1 - r))} ${fmt(ty(y0))} l`,
    `${fmt(tx(x1 - r + k))} ${fmt(ty(y0))} ${fmt(tx(x1))} ${fmt(ty(y0 + r - k))} ${fmt(tx(x1))} ${fmt(ty(y0 + r))} c`,
    `${fmt(tx(x1))} ${fmt(ty(y1 - r))} l`,
    `${fmt(tx(x1))} ${fmt(ty(y1 - r + k))} ${fmt(tx(x1 - r + k))} ${fmt(ty(y1))} ${fmt(tx(x1 - r))} ${fmt(ty(y1))} c`,
    `${fmt(tx(x0 + r))} ${fmt(ty(y1))} l`,
    `${fmt(tx(x0 + r - k))} ${fmt(ty(y1))} ${fmt(tx(x0))} ${fmt(ty(y1 - r + k))} ${fmt(tx(x0))} ${fmt(ty(y1 - r))} c`,
    `${fmt(tx(x0))} ${fmt(ty(y0 + r))} l`,
    `${fmt(tx(x0))} ${fmt(ty(y0 + r - k))} ${fmt(tx(x0 + r - k))} ${fmt(ty(y0))} ${fmt(tx(x0 + r))} ${fmt(ty(y0))} c`,
    'h',
  ];
}

function ellipsePdfOps(
  cx: number,
  cy: number,
  rx: number,
  ry: number,
  tx: (wx: number) => number,
  ty: (wy: number) => number
): string[] {
  const kx = rx * 0.55228475;
  const ky = ry * 0.55228475;
  return [
    `${fmt(tx(cx))} ${fmt(ty(cy - ry))} m`,
    `${fmt(tx(cx + kx))} ${fmt(ty(cy - ry))} ${fmt(tx(cx + rx))} ${fmt(ty(cy - ky))} ${fmt(tx(cx + rx))} ${fmt(ty(cy))} c`,
    `${fmt(tx(cx + rx))} ${fmt(ty(cy + ky))} ${fmt(tx(cx + kx))} ${fmt(ty(cy + ry))} ${fmt(tx(cx))} ${fmt(ty(cy + ry))} c`,
    `${fmt(tx(cx - kx))} ${fmt(ty(cy + ry))} ${fmt(tx(cx - rx))} ${fmt(ty(cy + ky))} ${fmt(tx(cx - rx))} ${fmt(ty(cy))} c`,
    `${fmt(tx(cx - rx))} ${fmt(ty(cy - ky))} ${fmt(tx(cx - kx))} ${fmt(ty(cy - ry))} ${fmt(tx(cx))} ${fmt(ty(cy - ry))} c`,
    'h',
  ];
}

function drawPdfText(
  ops: string[],
  text: string,
  pdfX: number,
  pdfY: number,
  fontKey: 'F1' | 'F2' | 'F3',
  fontSize: number,
  color: Rgb
) {
  const safe = sanitizePdfText(text).replace(/\n/g, ' ');
  if (!safe) return;
  ops.push('BT');
  ops.push(`/${fontKey} ${fmt(fontSize)} Tf`);
  ops.push(rgbFill(color));
  ops.push(`1 0 0 1 ${fmt(pdfX)} ${fmt(pdfY)} Tm`);
  ops.push(`(${escapePdfLiteral(safe)}) Tj`);
  ops.push('ET');
}

function drawArrowhead(
  ops: string[],
  tipX: number,
  tipY: number,
  fromX: number,
  fromY: number,
  size: number,
  color: Rgb,
  tx: (wx: number) => number,
  ty: (wy: number) => number
) {
  const dx = tipX - fromX;
  const dy = tipY - fromY;
  const len = Math.hypot(dx, dy);
  if (len < 1e-4) return;
  const ux = dx / len;
  const uy = dy / len;
  const px = -uy;
  const py = ux;
  const backX = tipX - ux * size;
  const backY = tipY - uy * size;
  const halfW = size * 0.48;
  ops.push(rgbFill(color));
  ops.push(`${fmt(tx(tipX))} ${fmt(ty(tipY))} m`);
  ops.push(`${fmt(tx(backX + px * halfW))} ${fmt(ty(backY + py * halfW))} l`);
  ops.push(`${fmt(tx(backX - px * halfW))} ${fmt(ty(backY - py * halfW))} l`);
  ops.push('h f');
}

// ============================================================================
// Binary PDF-1.4 Assembler
// ============================================================================

function concatBytes(chunks: Uint8Array[]): Uint8Array {
  let total = 0;
  for (const c of chunks) total += c.length;
  const out = new Uint8Array(total);
  let offset = 0;
  for (const c of chunks) {
    out.set(c, offset);
    offset += c.length;
  }
  return out;
}

/**
 * Compile a MetroDeck `ExportBoardState` into a complete, valid `%PDF-1.4` binary (`Uint8Array`).
 */
export function buildBoardPdfBytes(
  board: ExportBoardState,
  opts: BuildBoardPdfOptions = {}
): Uint8Array {
  const theme = opts.theme ?? 'light';
  const palette = buildPalette(theme, opts.preset);
  const title = (opts.title ?? '').trim() || 'Diagram Note';
  const exportedAt = opts.exportedAt ?? new Date().toISOString().slice(0, 10);
  const bounds = computeBoardExportBounds(board);

  const padding = opts.paddingPt ?? 48;
  const headerH = 40;
  const maxContentSpan = 2200;
  const rawSpan = Math.max(bounds.width, bounds.height);
  const scale = rawSpan > maxContentSpan ? maxContentSpan / rawSpan : 1;

  const contentW = Math.max(460, bounds.width * scale);
  const contentH = Math.max(300, bounds.height * scale);
  const pageW = Math.round(contentW + padding * 2);
  const pageH = Math.round(contentH + padding * 2 + headerH);

  // Center board content cleanly inside the padded area below the title bar
  const extraX = (contentW - bounds.width * scale) / 2;
  const extraY = (contentH - bounds.height * scale) / 2;
  const originX = padding + extraX;
  const originTopY = headerH + padding + extraY;

  // World (top-down) -> PDF (bottom-up) coordinate mappers
  const tx = (wx: number) => originX + (wx - bounds.minX) * scale;
  const ty = (wy: number) => pageH - (originTopY + (wy - bounds.minY) * scale);

  const ops: string[] = [];
  const xObjects: Array<{ name: string; img: EmbeddedJpegImage }> = [];

  // 1. Page background
  ops.push(rgbFill(palette.pageBg));
  ops.push(`0 0 ${fmt(pageW)} ${fmt(pageH)} re f`);

  // 2. Crisp Title Header Bar
  const headerBottomPdfY = pageH - headerH;
  ops.push(rgbFill(palette.headerBg));
  ops.push(`0 ${fmt(headerBottomPdfY)} ${fmt(pageW)} ${fmt(headerH)} re f`);
  ops.push(rgbStroke(palette.headerBorder));
  ops.push('0.75 w');
  ops.push(`0 ${fmt(headerBottomPdfY)} m ${fmt(pageW)} ${fmt(headerBottomPdfY)} l S`);

  drawPdfText(ops, title, 20, pageH - 25, 'F2', 13, palette.textPrimary);
  const totalCount = board.nodes.length + board.connectors.length + board.strokes.length;
  const metaText = `${totalCount} item${totalCount === 1 ? '' : 's'} * ${exportedAt}`;
  const metaW = estimateTextWidth(metaText, 9.5);
  drawPdfText(ops, metaText, Math.max(20, pageW - 20 - metaW), pageH - 24, 'F1', 9.5, palette.textMuted);

  const colorFor = (c?: ExportBoardColor) => {
    const key = c ?? 'slate';
    return Object.prototype.hasOwnProperty.call(palette.colors, key)
      ? palette.colors[key]
      : palette.colors.slate;
  };

  // 3. Empty board notice
  if (bounds.isEmpty) {
    const emptyMsg = 'Empty diagram board';
    const ew = estimateTextWidth(emptyMsg, 12);
    drawPdfText(ops, emptyMsg, (pageW - ew) / 2, (pageH - headerH) / 2, 'F1', 12, palette.textMuted);
  }

  // 4. Sections (painted back-to-front using the same outer-first sort as AeCanvasBoard)
  const sections = sortSectionsForRender(
    board.nodes,
    board.nodes.filter((n) => n.type === 'section')
  );
  for (const sec of sections) {
    const col = colorFor(sec.color);
    ops.push('q');
    ops.push(rgbFill(col.sectionBg));
    ops.push(rgbStroke(col.sectionBorder));
    ops.push(`${fmt(1.4 * scale)} w`);
    ops.push('[5 4] 0 d');
    ops.push(...roundedRectPdfOps(sec.x, sec.y, sec.w, sec.h, 14, tx, ty));
    ops.push('B');
    ops.push('Q');

    if (sec.text.trim()) {
      const fs = Math.max(9, 12 * scale);
      drawPdfText(
        ops,
        sec.text.trim(),
        tx(sec.x + 12),
        ty(sec.y + 18),
        'F2',
        fs,
        col.sectionText
      );
    }
  }

  // 5. Freehand Pen Strokes
  for (const stroke of board.strokes) {
    if (!stroke.points || stroke.points.length < 2) continue;
    const col = colorFor(stroke.color);
    ops.push('q');
    ops.push('1 J 1 j');
    ops.push(rgbStroke(col.stroke));
    ops.push(`${fmt(Math.max(1, (stroke.width || 3) * scale))} w`);
    const [x0, y0] = stroke.points[0];
    ops.push(`${fmt(tx(x0))} ${fmt(ty(y0))} m`);
    for (let i = 1; i < stroke.points.length; i += 1) {
      const [px, py] = stroke.points[i];
      ops.push(`${fmt(tx(px))} ${fmt(ty(py))} l`);
    }
    ops.push('S');
    ops.push('Q');
  }

  // 6. Connectors (Bezier curves + directional arrowheads + label pills)
  const nodeMap = new Map(board.nodes.map((n) => [n.id, n]));
  const nodeById = (id: string) => nodeMap.get(id);
  for (const conn of board.connectors) {
    const geom = computeConnectorGeometry(conn, nodeById);
    if (!geom) continue;
    const col = colorFor(conn.color ?? 'slate');
    const dir = conn.direction ?? 'forward';

    ops.push('q');
    ops.push('1 J 1 j');
    ops.push(rgbStroke(col.stroke));
    ops.push(`${fmt(Math.max(1.2, 2.1 * scale))} w`);
    ops.push(`${fmt(tx(geom.p0.x))} ${fmt(ty(geom.p0.y))} m`);
    ops.push(
      `${fmt(tx(geom.c1.x))} ${fmt(ty(geom.c1.y))} ${fmt(tx(geom.c2.x))} ${fmt(ty(geom.c2.y))} ${fmt(tx(geom.p3.x))} ${fmt(ty(geom.p3.y))} c S`
    );

    const arrowSize = Math.max(7, 10.5);
    if (dir === 'forward' || dir === 'both') {
      // Tangent at t=1 points from c2 -> p3 (fallback p0 -> p3 if degenerate)
      const refX = Math.hypot(geom.p3.x - geom.c2.x, geom.p3.y - geom.c2.y) > 0.5 ? geom.c2.x : geom.p0.x;
      const refY = Math.hypot(geom.p3.x - geom.c2.x, geom.p3.y - geom.c2.y) > 0.5 ? geom.c2.y : geom.p0.y;
      drawArrowhead(ops, geom.p3.x, geom.p3.y, refX, refY, arrowSize, col.stroke, tx, ty);
    }
    if (dir === 'backward' || dir === 'both') {
      const refX = Math.hypot(geom.p0.x - geom.c1.x, geom.p0.y - geom.c1.y) > 0.5 ? geom.c1.x : geom.p3.x;
      const refY = Math.hypot(geom.p0.x - geom.c1.x, geom.p0.y - geom.c1.y) > 0.5 ? geom.c1.y : geom.p3.y;
      drawArrowhead(ops, geom.p0.x, geom.p0.y, refX, refY, arrowSize, col.stroke, tx, ty);
    }
    ops.push('Q');

    if (conn.label && conn.label.trim()) {
      const lbl = sanitizePdfText(conn.label.trim());
      const fs = Math.max(8, 10.5 * scale);
      const tw = estimateTextWidth(lbl, fs);
      const pillW = tw / scale + 16;
      const pillH = (fs + 8) / scale;
      ops.push('q');
      ops.push(rgbFill(palette.pillBg));
      ops.push(rgbStroke(palette.pillBorder));
      ops.push(`${fmt(0.9 * scale)} w`);
      ops.push(
        ...roundedRectPdfOps(geom.midX - pillW / 2, geom.midY - pillH / 2, pillW, pillH, pillH / 2, tx, ty)
      );
      ops.push('B');
      ops.push('Q');
      drawPdfText(ops, lbl, tx(geom.midX) - tw / 2, ty(geom.midY) - fs * 0.34, 'F1', fs, palette.textPrimary);
    }
  }

  // 7. Foreground Nodes (stickies, shapes, text, mermaid)
  const fgNodes = board.nodes.filter((n) => n.type !== 'section');
  for (const node of fgNodes) {
    const col = colorFor(node.color);

    if (node.type === 'sticky') {
      // Soft drop shadow
      ops.push('q');
      ops.push(rgbFill(palette.shadow));
      ops.push(...roundedRectPdfOps(node.x + 3, node.y + 4, node.w, node.h, 10, tx, ty));
      ops.push('f');
      // Card body
      ops.push(rgbFill(col.stickyBg));
      ops.push(rgbStroke(col.stickyBorder));
      ops.push(`${fmt(1.3 * scale)} w`);
      ops.push(...roundedRectPdfOps(node.x, node.y, node.w, node.h, 10, tx, ty));
      ops.push('B');
      ops.push('Q');

      const fs = Math.max(8.5, 12.5 * scale);
      const lineH = fs * 1.38;
      const padWorld = 12;
      const availW = Math.max(24, (node.w - padWorld * 2) * scale);
      const maxLines = Math.max(1, Math.floor(((node.h - padWorld * 2) * scale) / lineH));
      const lines = wrapTextLines(node.text, availW, fs, maxLines);
      let cursorY = ty(node.y + padWorld) - fs;
      for (const line of lines) {
        drawPdfText(ops, line, tx(node.x + padWorld), cursorY, 'F1', fs, col.stickyText);
        cursorY -= lineH;
      }
      continue;
    }

    if (node.type === 'shape') {
      const variant = normalizeShapeVariant(node.shape);
      ops.push('q');
      ops.push(rgbFill(col.shapeBg));
      ops.push(rgbStroke(col.shapeBorder));
      ops.push(`${fmt(1.8 * scale)} w`);
      ops.push('1 J 1 j');

      if (variant === 'rect') {
        ops.push(...roundedRectPdfOps(node.x, node.y, node.w, node.h, 12, tx, ty));
        ops.push('B');
      } else if (variant === 'pill') {
        ops.push(...roundedRectPdfOps(node.x, node.y, node.w, node.h, Math.min(node.w, node.h) / 2, tx, ty));
        ops.push('B');
      } else if (variant === 'diamond') {
        const cx = node.x + node.w / 2;
        const cy = node.y + node.h / 2;
        ops.push(
          `${fmt(tx(cx))} ${fmt(ty(node.y + 2))} m`,
          `${fmt(tx(node.x + node.w - 2))} ${fmt(ty(cy))} l`,
          `${fmt(tx(cx))} ${fmt(ty(node.y + node.h - 2))} l`,
          `${fmt(tx(node.x + 2))} ${fmt(ty(cy))} l`,
          'h B'
        );
      } else if (variant === 'circle') {
        ops.push(
          ...ellipsePdfOps(
            node.x + node.w / 2,
            node.y + node.h / 2,
            Math.max(4, node.w / 2 - 2),
            Math.max(4, node.h / 2 - 2),
            tx,
            ty
          )
        );
        ops.push('B');
      } else {
        const paths = buildComplexShapePaths(variant, node.w, node.h);
        if (paths) {
          const localTx = (lx: number) => tx(node.x + lx);
          const localTy = (ly: number) => ty(node.y + ly);
          ops.push(...svgPathToPdfOps(paths.body, localTx, localTy));
          ops.push('B');
          if (paths.detail) {
            ops.push(...svgPathToPdfOps(paths.detail, localTx, localTy));
            ops.push('S');
          }
        } else {
          ops.push(...roundedRectPdfOps(node.x, node.y, node.w, node.h, 12, tx, ty));
          ops.push('B');
        }
      }
      ops.push('Q');

      if (node.text.trim()) {
        const fs = Math.max(8.5, 12.5 * scale);
        const lineH = fs * 1.32;
        const padFactor = variant === 'diamond' ? 0.56 : variant === 'hexagon' || variant === 'parallelogram' ? 0.7 : 0.82;
        const availW = Math.max(24, node.w * padFactor * scale);
        const maxLines = Math.max(1, Math.floor((node.h * 0.72 * scale) / lineH));
        const lines = wrapTextLines(node.text, availW, fs, maxLines);
        const blockH = lines.length * lineH;
        const yBias = variant === 'database' ? node.h * 0.08 : variant === 'callout' ? -node.h * 0.08 : 0;
        const centerPdfY = ty(node.y + node.h / 2 + yBias);
        let cursorY = centerPdfY + blockH / 2 - fs * 0.82;
        for (const line of lines) {
          const lw = estimateTextWidth(line, fs);
          drawPdfText(ops, line, tx(node.x + node.w / 2) - lw / 2, cursorY, 'F2', fs, col.shapeText);
          cursorY -= lineH;
        }
      }
      continue;
    }

    if (node.type === 'text') {
      const fs = Math.max(9.5, 14 * scale);
      const lineH = fs * 1.35;
      const availW = Math.max(40, node.w * scale);
      const maxLines = Math.max(1, Math.ceil((node.h * scale) / lineH) + 2);
      const lines = wrapTextLines(node.text, availW, fs, maxLines);
      let cursorY = ty(node.y + 6) - fs;
      for (const line of lines) {
        drawPdfText(ops, line, tx(node.x + 4), cursorY, 'F2', fs, palette.textPrimary);
        cursorY -= lineH;
      }
      continue;
    }

    if (node.type === 'mermaid') {
      ops.push('q');
      ops.push(rgbFill(palette.mermaidBg));
      ops.push(rgbStroke(palette.mermaidBorder));
      ops.push(`${fmt(1.3 * scale)} w`);
      ops.push(...roundedRectPdfOps(node.x, node.y, node.w, node.h, 10, tx, ty));
      ops.push('B');
      ops.push('Q');

      const kindLabel = detectMermaidDiagramKind(node.text);
      const headerLabel = `Mermaid * ${kindLabel}`;
      const headerFs = Math.max(8, 10 * scale);
      drawPdfText(ops, headerLabel, tx(node.x + 10), ty(node.y + 16), 'F2', headerFs, palette.textMuted);

      const embedded =
        opts.mermaidImages && Object.prototype.hasOwnProperty.call(opts.mermaidImages, node.id)
          ? opts.mermaidImages[node.id]
          : undefined;
      if (embedded && embedded.bytes.length > 0 && embedded.width > 0 && embedded.height > 0) {
        const imgName = `Im${xObjects.length}`;
        xObjects.push({ name: imgName, img: embedded });
        const innerPad = 10;
        const innerTop = 24;
        const boxW = Math.max(10, (node.w - innerPad * 2) * scale);
        const boxH = Math.max(10, (node.h - innerTop - innerPad) * scale);
        const ratio = Math.min(boxW / embedded.width, boxH / embedded.height);
        const drawW = embedded.width * ratio;
        const drawH = embedded.height * ratio;
        const drawX = tx(node.x + innerPad) + (boxW - drawW) / 2;
        const drawY = ty(node.y + node.h - innerPad) + (boxH - drawH) / 2;
        ops.push('q');
        ops.push(`${fmt(drawW)} 0 0 ${fmt(drawH)} ${fmt(drawX)} ${fmt(drawY)} cm`);
        ops.push(`/${imgName} Do`);
        ops.push('Q');
      } else {
        const codeFs = Math.max(7.5, 9.5 * scale);
        const lineH = codeFs * 1.35;
        const availW = Math.max(30, (node.w - 20) * scale);
        const maxLines = Math.max(1, Math.floor(((node.h - 32) * scale) / lineH));
        const lines = wrapTextLines(node.text, availW, codeFs, maxLines, true);
        let cursorY = ty(node.y + 26) - codeFs;
        for (const line of lines) {
          drawPdfText(ops, line, tx(node.x + 10), cursorY, 'F3', codeFs, palette.textPrimary);
          cursorY -= lineH;
        }
      }
      continue;
    }

    if (node.type === 'table') {
      ops.push('q');
      ops.push(rgbFill(palette.mermaidBg));
      ops.push(rgbStroke(palette.mermaidBorder));
      ops.push(`${fmt(1.3 * scale)} w`);
      ops.push(...roundedRectPdfOps(node.x, node.y, node.w, node.h, 10, tx, ty));
      ops.push('B');
      ops.push('Q');

      const parsed = parseEditableTable(node.text || DEFAULT_MARKDOWN_TABLE_TEMPLATE);
      const colCount = Math.max(1, parsed.headers.length);
      const headerLabel = `Table * ${colCount}x${parsed.rows.length + 1}`;
      const headerFs = Math.max(8, 10 * scale);
      drawPdfText(ops, headerLabel, tx(node.x + 10), ty(node.y + 16), 'F2', headerFs, palette.textMuted);

      const padX = 10;
      const topOffset = 24;
      const padBottom = 10;
      const innerW = Math.max(40, node.w - padX * 2);
      const innerH = Math.max(36, node.h - topOffset - padBottom);
      const colW = innerW / colCount;
      const totalRows = parsed.rows.length + 1;
      const rowH = Math.max(16, Math.min(28, innerH / Math.max(1, totalRows)));
      const maxVisibleRows = Math.max(1, Math.floor(innerH / rowH));
      const bodyRowsVisible = Math.max(0, Math.min(parsed.rows.length, maxVisibleRows - 1));
      const drawnH = (1 + bodyRowsVisible) * rowH;

      // Header row fill (subtle tint)
      const headBg: ExportRgb =
        theme === 'dark' ? { r: 0.16, g: 0.2, b: 0.28 } : { r: 0.91, g: 0.94, b: 0.98 };
      const zebraBg: ExportRgb =
        theme === 'dark' ? { r: 0.12, g: 0.15, b: 0.21 } : { r: 0.965, g: 0.975, b: 0.99 };

      ops.push('q');
      ops.push(rgbFill(headBg));
      ops.push(
        `${fmt(tx(node.x + padX))} ${fmt(ty(node.y + topOffset + rowH))} ${fmt(innerW * scale)} ${fmt(rowH * scale)} re f`
      );
      ops.push('Q');

      // Zebra body rows
      for (let r = 0; r < bodyRowsVisible; r += 1) {
        if (r % 2 === 1) {
          const ry = node.y + topOffset + (r + 1) * rowH;
          ops.push('q');
          ops.push(rgbFill(zebraBg));
          ops.push(
            `${fmt(tx(node.x + padX))} ${fmt(ty(ry + rowH))} ${fmt(innerW * scale)} ${fmt(rowH * scale)} re f`
          );
          ops.push('Q');
        }
      }

      // Outer border + internal grid lines
      ops.push('q');
      ops.push(rgbStroke(palette.mermaidBorder));
      ops.push(`${fmt(0.75 * scale)} w`);
      ops.push(
        `${fmt(tx(node.x + padX))} ${fmt(ty(node.y + topOffset + drawnH))} ${fmt(innerW * scale)} ${fmt(drawnH * scale)} re S`
      );
      for (let c = 1; c < colCount; c += 1) {
        const vx = tx(node.x + padX + c * colW);
        ops.push(
          `${fmt(vx)} ${fmt(ty(node.y + topOffset))} m ${fmt(vx)} ${fmt(ty(node.y + topOffset + drawnH))} l S`
        );
      }
      for (let r = 1; r <= bodyRowsVisible; r += 1) {
        const hy = ty(node.y + topOffset + r * rowH);
        ops.push(
          `${fmt(tx(node.x + padX))} ${fmt(hy)} m ${fmt(tx(node.x + padX + innerW))} ${fmt(hy)} l S`
        );
      }
      ops.push('Q');

      // Cell text
      const cellFs = Math.max(7.2, Math.min(9.5, 9 * scale));
      const cellAvailW = Math.max(16, (colW - 8) * scale);
      for (let c = 0; c < colCount; c += 1) {
        const cleanHeader = (parsed.headers[c] ?? '').replace(/<br\s*\/?>/gi, ' ').trim();
        const headerLine = wrapTextLines(cleanHeader, cellAvailW, cellFs, 1)[0] ?? '';
        const textX = tx(node.x + padX + c * colW + 4);
        const textY = ty(node.y + topOffset + rowH * 0.68);
        drawPdfText(ops, headerLine, textX, textY, 'F2', cellFs, palette.textPrimary);
      }
      for (let r = 0; r < bodyRowsVisible; r += 1) {
        const row = parsed.rows[r] ?? [];
        const textY = ty(node.y + topOffset + (r + 1) * rowH + rowH * 0.68);
        for (let c = 0; c < colCount; c += 1) {
          const cleanCell = (row[c] ?? '').replace(/<br\s*\/?>/gi, ' ').trim();
          const cellLine = wrapTextLines(cleanCell, cellAvailW, cellFs, 1)[0] ?? '';
          const textX = tx(node.x + padX + c * colW + 4);
          drawPdfText(ops, cellLine, textX, textY, 'F1', cellFs, palette.textPrimary);
        }
      }
      continue;
    }

    if (node.type === 'api_flow') {
      ops.push('q');
      ops.push(rgbFill(palette.mermaidBg));
      ops.push(rgbStroke(palette.mermaidBorder));
      ops.push(`${fmt(1.3 * scale)} w`);
      ops.push(...roundedRectPdfOps(node.x, node.y, node.w, node.h, 10, tx, ty));
      ops.push('B');
      ops.push('Q');

      const diagram = parseApiFlowDiagram(node.text || DEFAULT_API_FLOW_JSON);
      const layout = computeApiFlowLayout(diagram);
      const afPalette = getApiFlowPalette(theme);
      const hexToRgb = (hex: string): ExportRgb => {
        const clean = hex.replace('#', '');
        const r = parseInt(clean.slice(0, 2), 16) / 255;
        const g = parseInt(clean.slice(2, 4), 16) / 255;
        const b = parseInt(clean.slice(4, 6), 16) / 255;
        return {
          r: Number.isFinite(r) ? r : 0.2,
          g: Number.isFinite(g) ? g : 0.2,
          b: Number.isFinite(b) ? b : 0.2,
        };
      };

      const headerTitle = `${diagram.title || 'API Flow'} * ${diagram.services.length} svc * ${diagram.steps.length} steps`;
      drawPdfText(ops, headerTitle, tx(node.x + 10), ty(node.y + 16), 'F2', Math.max(8, 10 * scale), palette.textMuted);

      const innerPad = 8;
      const innerTop = 24;
      const boxW = Math.max(40, (node.w - innerPad * 2) * scale);
      const boxH = Math.max(40, (node.h - innerTop - innerPad) * scale);
      const fitScale = Math.min(boxW / Math.max(1, layout.width), boxH / Math.max(1, layout.height));
      const drawW = layout.width * fitScale;
      const drawH = layout.height * fitScale;
      const originX = tx(node.x + innerPad) + (boxW - drawW) / 2;
      const originTopY = ty(node.y + innerTop) - (boxH - drawH) / 2;
      const fx = (lx: number) => originX + lx * fitScale;
      const fy = (ly: number) => originTopY - ly * fitScale;

      // Vertical dashed lifelines
      for (const lane of layout.lanes) {
        ops.push('q');
        ops.push(rgbStroke(hexToRgb(afPalette.lifeline)));
        ops.push(`${fmt(Math.max(0.6, 1.2 * fitScale))} w`);
        ops.push(`[${fmt(3 * fitScale)} ${fmt(3.5 * fitScale)}] 0 d`);
        ops.push(`${fmt(fx(lane.cx))} ${fmt(fy(lane.lifelineTopY))} m ${fmt(fx(lane.cx))} ${fmt(fy(lane.lifelineBottomY))} l S`);
        ops.push('Q');
      }

      // Activation bars
      for (const act of layout.activations) {
        const accent = afPalette.accents[act.color];
        ops.push('q');
        ops.push(rgbFill(hexToRgb(accent.soft)));
        ops.push(rgbStroke(hexToRgb(accent.main)));
        ops.push(`${fmt(Math.max(0.5, 1 * fitScale))} w`);
        ops.push(
          `${fmt(fx(act.x))} ${fmt(fy(act.y + act.h))} ${fmt(act.w * fitScale)} ${fmt(act.h * fitScale)} re B`
        );
        ops.push('Q');
      }

      // Service header cards
      for (const lane of layout.lanes) {
        const accent = afPalette.accents[lane.service.color ?? 'sky'];
        ops.push('q');
        ops.push(rgbFill(hexToRgb(afPalette.surface)));
        ops.push(rgbStroke(hexToRgb(accent.border)));
        ops.push(`${fmt(Math.max(0.7, 1.1 * fitScale))} w`);
        ops.push(
          `${fmt(fx(lane.cardX))} ${fmt(fy(lane.cardY + lane.cardH))} ${fmt(lane.cardW * fitScale)} ${fmt(lane.cardH * fitScale)} re B`
        );
        ops.push(rgbFill(hexToRgb(accent.main)));
        ops.push(
          `${fmt(fx(lane.cardX + 8))} ${fmt(fy(lane.cardY + 4))} ${fmt((lane.cardW - 16) * fitScale)} ${fmt(3 * fitScale)} re f`
        );
        ops.push('Q');

        const nameFs = Math.max(6.5, 10.5 * fitScale);
        drawPdfText(
          ops,
          lane.service.name,
          fx(lane.cardX + 10),
          fy(lane.cardY + 25),
          'F2',
          nameFs,
          hexToRgb(afPalette.textPrimary)
        );
        if (lane.service.subtitle) {
          drawPdfText(
            ops,
            lane.service.subtitle,
            fx(lane.cardX + 10),
            fy(lane.cardY + 40),
            'F3',
            Math.max(5.8, 8.5 * fitScale),
            hexToRgb(afPalette.textMuted)
          );
        }
      }

      // Horizontal call-stack arrows
      for (const row of layout.steps) {
        const kind = row.step.kind ?? 'request';
        const strokeHex =
          kind === 'error'
            ? afPalette.arrowError
            : kind === 'async'
              ? afPalette.arrowAsync
              : kind === 'response'
                ? afPalette.arrowResponse
                : afPalette.arrowRequest;
        const strokeRgb = hexToRgb(strokeHex);
        const dashed = kind === 'response' || kind === 'async';

        drawPdfText(
          ops,
          String(row.stepNumber),
          fx(layout.padX + 6),
          fy(row.y + 3),
          'F3',
          Math.max(6, 8.5 * fitScale),
          hexToRgb(afPalette.stepNumText)
        );

        const x1 = row.isSelf ? row.fromX + 5 : row.fromX + (row.toX > row.fromX ? 6 : -6);
        const x2 = row.isSelf ? row.fromX + row.selfLoopW : row.toX - (row.toX > row.fromX ? 6 : -6);
        ops.push('q');
        ops.push(rgbStroke(strokeRgb));
        ops.push(rgbFill(strokeRgb));
        ops.push(`${fmt(Math.max(0.7, 1.3 * fitScale))} w`);
        if (dashed) ops.push(`[${fmt(3.5 * fitScale)} ${fmt(2.5 * fitScale)}] 0 d`);
        if (row.isSelf) {
          ops.push(
            `${fmt(fx(x1))} ${fmt(fy(row.y))} m ${fmt(fx(x2))} ${fmt(fy(row.y))} l ${fmt(fx(x2))} ${fmt(fy(row.y + row.selfLoopH))} l ${fmt(fx(x1))} ${fmt(fy(row.y + row.selfLoopH))} l S`
          );
        } else {
          ops.push(`${fmt(fx(x1))} ${fmt(fy(row.y))} m ${fmt(fx(x2))} ${fmt(fy(row.y))} l S`);
          const dir = row.toX > row.fromX ? 1 : -1;
          const ah = 6 * fitScale;
          ops.push('[] 0 d');
          ops.push(
            `${fmt(fx(x2))} ${fmt(fy(row.y))} m ${fmt(fx(x2) - dir * ah)} ${fmt(fy(row.y) + ah * 0.55)} l ${fmt(fx(x2) - dir * ah)} ${fmt(fy(row.y) - ah * 0.55)} l f`
          );
        }
        ops.push('Q');

        const badge = resolveMethodBadgeColor(row.step.method, kind, afPalette);
        const labelText = [row.step.method, row.step.label, row.step.latency]
          .filter(Boolean)
          .join(' ');
        const midX = row.isSelf ? x1 + 8 : Math.min(x1, x2) + 12;
        const lblFs = Math.max(6.2, 9.2 * fitScale);
        drawPdfText(
          ops,
          labelText,
          fx(midX),
          fy(row.y - 7),
          row.step.method ? 'F2' : 'F1',
          lblFs,
          row.step.kind === 'error' ? hexToRgb(badge.text) : hexToRgb(afPalette.textPrimary)
        );
      }
    }
  }

  // Assemble PDF-1.4 objects with exact byte offsets
  const encoder = new TextEncoder();
  const contentStr = `${ops.join('\n')}\n`;
  const contentBytes = encoder.encode(contentStr);

  // Object layout:
  // 1: Catalog
  // 2: Pages
  // 3: Page
  // 4: Font Helvetica (/F1)
  // 5: Font Helvetica-Bold (/F2)
  // 6: Font Courier (/F3)
  // 7: Content Stream
  // 8..: Optional JPEG Image XObjects
  const xObjDictEntries = xObjects
    .map((xo, i) => `/${xo.name} ${8 + i} 0 R`)
    .join(' ');
  const xObjSection = xObjDictEntries ? ` /XObject << ${xObjDictEntries} >>` : '';

  const objects: Uint8Array[] = [
    encoder.encode('1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n'),
    encoder.encode('2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n'),
    encoder.encode(
      `3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 ${fmt(pageW)} ${fmt(pageH)}] /Resources << /Font << /F1 4 0 R /F2 5 0 R /F3 6 0 R >>${xObjSection} >> /Contents 7 0 R >>\nendobj\n`
    ),
    encoder.encode(
      '4 0 obj\n<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>\nendobj\n'
    ),
    encoder.encode(
      '5 0 obj\n<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica-Bold /Encoding /WinAnsiEncoding >>\nendobj\n'
    ),
    encoder.encode(
      '6 0 obj\n<< /Type /Font /Subtype /Type1 /BaseFont /Courier /Encoding /WinAnsiEncoding >>\nendobj\n'
    ),
    concatBytes([
      encoder.encode(`7 0 obj\n<< /Length ${contentBytes.length} >>\nstream\n`),
      contentBytes,
      encoder.encode('endstream\nendobj\n'),
    ]),
  ];

  for (let i = 0; i < xObjects.length; i += 1) {
    const objId = 8 + i;
    const { img } = xObjects[i];
    objects.push(
      concatBytes([
        encoder.encode(
          `${objId} 0 obj\n<< /Type /XObject /Subtype /Image /Width ${img.width} /Height ${img.height} /ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /DCTDecode /Length ${img.bytes.length} >>\nstream\n`
        ),
        img.bytes,
        encoder.encode('\nendstream\nendobj\n'),
      ])
    );
  }

  // Binary comment header guarantees binary-safe PDF handling
  const header = new Uint8Array([
    0x25, 0x50, 0x44, 0x46, 0x2d, 0x31, 0x2e, 0x34, 0x0a, // %PDF-1.4\n
    0x25, 0xe2, 0xe3, 0xcf, 0xd3, 0x0a, // binary comment
  ]);

  const chunks: Uint8Array[] = [header];
  const offsets: number[] = [0];
  let bytePos = header.length;

  for (const obj of objects) {
    offsets.push(bytePos);
    chunks.push(obj);
    bytePos += obj.length;
  }

  const xrefStart = bytePos;
  const xrefLines = [`xref`, `0 ${objects.length + 1}`, '0000000000 65535 f '];
  for (let i = 1; i <= objects.length; i += 1) {
    xrefLines.push(`${String(offsets[i]).padStart(10, '0')} 00000 n `);
  }
  xrefLines.push(
    'trailer',
    `<< /Size ${objects.length + 1} /Root 1 0 R >>`,
    'startxref',
    String(xrefStart),
    '%%EOF',
    ''
  );
  chunks.push(encoder.encode(xrefLines.join('\n')));

  return concatBytes(chunks);
}

// ============================================================================
// Browser Helpers (Mermaid SVG rasterization + PDF download trigger)
// ============================================================================

export async function rasterizeSvgMarkupToJpeg(
  svgXml: string,
  width: number,
  height: number,
  bgColor = '#FFFFFF'
): Promise<EmbeddedJpegImage | null> {
  if (typeof document === 'undefined' || typeof Image === 'undefined') return null;
  try {
    const svgBlob = new Blob([svgXml], { type: 'image/svg+xml;charset=utf-8' });
    const url = URL.createObjectURL(svgBlob);
    try {
      const img = await new Promise<HTMLImageElement>((resolve, reject) => {
        const el = new Image();
        el.onload = () => resolve(el);
        el.onerror = () => reject(new Error('SVG markup load failed'));
        el.src = url;
      });
      const scale = 2;
      const maxEdge = 2048;
      const safeScale = Math.min(scale, maxEdge / Math.max(1, width, height));
      const canvas = document.createElement('canvas');
      canvas.width = Math.max(1, Math.round(width * safeScale));
      canvas.height = Math.max(1, Math.round(height * safeScale));
      const ctx = canvas.getContext('2d');
      if (!ctx) return null;
      ctx.fillStyle = bgColor;
      ctx.fillRect(0, 0, canvas.width, canvas.height);
      ctx.drawImage(img, 0, 0, canvas.width, canvas.height);

      const dataUrl = canvas.toDataURL('image/jpeg', 0.92);
      const commaIdx = dataUrl.indexOf(',');
      if (commaIdx < 0) return null;
      const bin = atob(dataUrl.slice(commaIdx + 1));
      const bytes = new Uint8Array(bin.length);
      for (let i = 0; i < bin.length; i += 1) {
        bytes[i] = bin.charCodeAt(i);
      }
      return { bytes, width: canvas.width, height: canvas.height };
    } finally {
      URL.revokeObjectURL(url);
    }
  } catch {
    return null;
  }
}

export async function rasterizeSvgElementToJpeg(
  svgEl: SVGSVGElement,
  bgColor = '#FFFFFF'
): Promise<EmbeddedJpegImage | null> {
  if (typeof document === 'undefined' || typeof Image === 'undefined') return null;
  try {
    const clone = svgEl.cloneNode(true) as SVGSVGElement;
    const rect = svgEl.getBoundingClientRect();
    const vb = svgEl.viewBox?.baseVal;
    const width = Math.max(
      120,
      Math.round(vb && vb.width > 0 ? vb.width : rect.width || 420)
    );
    const height = Math.max(
      80,
      Math.round(vb && vb.height > 0 ? vb.height : rect.height || 260)
    );
    clone.setAttribute('xmlns', 'http://www.w3.org/2000/svg');
    clone.setAttribute('width', String(width));
    clone.setAttribute('height', String(height));

    const xml = new XMLSerializer().serializeToString(clone);
    const svgBlob = new Blob([xml], { type: 'image/svg+xml;charset=utf-8' });
    const url = URL.createObjectURL(svgBlob);

    try {
      const img = await new Promise<HTMLImageElement>((resolve, reject) => {
        const el = new Image();
        el.onload = () => resolve(el);
        el.onerror = () => reject(new Error('SVG image load failed'));
        el.src = url;
      });

      const scale = 2;
      const canvas = document.createElement('canvas');
      canvas.width = Math.min(2048, width * scale);
      canvas.height = Math.min(2048, height * scale);
      const ctx = canvas.getContext('2d');
      if (!ctx) return null;
      ctx.fillStyle = bgColor;
      ctx.fillRect(0, 0, canvas.width, canvas.height);
      ctx.drawImage(img, 0, 0, canvas.width, canvas.height);

      const dataUrl = canvas.toDataURL('image/jpeg', 0.92);
      const commaIdx = dataUrl.indexOf(',');
      if (commaIdx < 0) return null;
      const bin = atob(dataUrl.slice(commaIdx + 1));
      const bytes = new Uint8Array(bin.length);
      for (let i = 0; i < bin.length; i += 1) {
        bytes[i] = bin.charCodeAt(i);
      }
      return { bytes, width: canvas.width, height: canvas.height };
    } finally {
      URL.revokeObjectURL(url);
    }
  } catch {
    return null;
  }
}

/**
 * Capture live rendered Mermaid SVGs inside a mounted `AeCanvasBoard` container
 * so Mermaid diagram nodes embed crisply inside the exported PDF.
 */
export async function captureBoardMermaidSnapshots(
  boardStageEl: HTMLElement | null | undefined,
  theme: 'light' | 'dark' = 'light'
): Promise<Record<string, EmbeddedJpegImage>> {
  const snapshots: Record<string, EmbeddedJpegImage> = {};
  if (!boardStageEl) return snapshots;
  const nodes = boardStageEl.querySelectorAll<HTMLElement>('[data-node-id]');
  const bgColor = theme === 'dark' ? '#141824' : '#FFFFFF';
  for (const el of Array.from(nodes)) {
    const nodeId = el.getAttribute('data-node-id');
    if (!nodeId) continue;
    const svg = el.querySelector<SVGSVGElement>('.mmd-node-svg svg, .mermaid-svg-host svg, svg.mermaid-svg');
    if (!svg) continue;
    const snap = await rasterizeSvgElementToJpeg(svg, bgColor);
    if (snap) snapshots[nodeId] = snap;
  }
  return snapshots;
}

export function triggerPdfDownload(bytes: Uint8Array, filename: string): void {
  const safeName = sanitizePdfFilename(filename);
  const copy = new Uint8Array(bytes.byteLength);
  copy.set(bytes);
  const blob = new Blob([copy.buffer], { type: 'application/pdf' });
  const url = URL.createObjectURL(blob);
  const anchor = document.createElement('a');
  anchor.href = url;
  anchor.download = safeName;
  anchor.style.display = 'none';
  document.body.appendChild(anchor);
  anchor.click();
  setTimeout(() => {
    anchor.remove();
    URL.revokeObjectURL(url);
  }, 1500);
}

export type BoardPdfExportResult = SaveExportResult;

export interface BoardPngExportResult extends SaveExportResult {
  width: number;
  height: number;
}

/**
 * Render each Mermaid node in the board explicitly in the target export theme (`light` / `dark`)
 * so dark-mode DOM SVGs (white text) are never pasted washed-out onto a white export background,
 * falling back to mounted DOM SVG capture if re-rendering fails.
 */
async function renderBoardMermaidSnapshots(
  board: ExportBoardState,
  boardStageEl: HTMLElement | null | undefined,
  theme: 'light' | 'dark' = 'light',
  preset: ExportThemePresetId = DEFAULT_EXPORT_THEME_PRESET
): Promise<Record<string, EmbeddedJpegImage>> {
  const snapshots: Record<string, EmbeddedJpegImage> = {};
  const bgColor = resolveDiagramExportPalette(theme, preset).mermaidBgHex;
  const mermaidNodes = (board.nodes ?? []).filter((n) => n.type === 'mermaid' && n.text?.trim());

  if (typeof document !== 'undefined' && typeof Image !== 'undefined') {
    for (const node of mermaidNodes) {
      try {
        const res = await renderMermaidToSvg(node.text, theme);
        if (res.ok && res.svg) {
          const dims = extractMermaidSvgDimensions(res.svg) ?? {
            width: Math.max(240, node.w || 420),
            height: Math.max(160, node.h || 260),
          };
          const snap = await rasterizeSvgMarkupToJpeg(res.svg, dims.width, dims.height, bgColor);
          if (snap) snapshots[node.id] = snap;
        }
      } catch {
        // Fallback below
      }
    }
  }

  // Fallback to mounted DOM SVGs only for nodes not already rendered in the target theme
  if (boardStageEl && mermaidNodes.some((n) => !snapshots[n.id])) {
    const domSnaps = await captureBoardMermaidSnapshots(boardStageEl, theme);
    for (const [id, img] of Object.entries(domSnaps)) {
      if (!snapshots[id]) snapshots[id] = img;
    }
  }
  return snapshots;
}

/**
 * High-level browser/desktop helper: export a live `ExportBoardState` (with theme-matched Mermaid snapshots)
 * via Save As (Desktop Tauri / File System Access API) or standard `.pdf` file download.
 */
export async function exportBoardToPdf(
  board: ExportBoardState,
  opts: {
    title?: string;
    theme?: 'light' | 'dark';
    preset?: ExportThemePresetId;
    boardStageEl?: HTMLElement | null;
  } = {}
): Promise<BoardPdfExportResult> {
  const theme = opts.theme ?? 'light';
  const preset = opts.preset ?? DEFAULT_EXPORT_THEME_PRESET;
  const mermaidImages = await renderBoardMermaidSnapshots(board, opts.boardStageEl, theme, preset);
  const bytes = buildBoardPdfBytes(board, {
    title: opts.title,
    theme,
    preset,
    mermaidImages,
  });
  const filename = sanitizePdfFilename(opts.title);
  return saveExportedBytes(bytes, {
    filename,
    mimeType: 'application/pdf',
    description: 'PDF Document',
    extension: 'pdf',
  });
}

/**
 * Convenience helper for exporting a `.board.json` string directly (e.g. from sidebar context menus).
 */
export async function exportBoardJsonToPdf(
  rawJson: string,
  title?: string,
  theme: 'light' | 'dark' = 'light',
  preset: ExportThemePresetId = DEFAULT_EXPORT_THEME_PRESET
): Promise<BoardPdfExportResult> {
  const board = parseBoardJsonForExport(rawJson);
  return exportBoardToPdf(board, { title, theme, preset });
}

// ============================================================================
// Pure Standalone SVG Renderer + 2x HiDPI PNG Exporter (Zero External Deps)
// ============================================================================

export interface BuildBoardSvgOptions {
  title?: string;
  theme?: 'light' | 'dark';
  preset?: ExportThemePresetId;
  paddingPx?: number;
  exportedAt?: string;
  mermaidDataUrls?: Record<string, string>;
}

export interface BoardSvgResult {
  svg: string;
  width: number;
  height: number;
}

function rgbCss(c: Rgb): string {
  return `rgb(${Math.round(c.r * 255)}, ${Math.round(c.g * 255)}, ${Math.round(c.b * 255)})`;
}

function escapeXml(raw: string): string {
  return (raw ?? '')
    .replace(/&/g, '&amp;')
    .replace(/</g, '&lt;')
    .replace(/>/g, '&gt;')
    .replace(/"/g, '&quot;')
    .replace(/'/g, '&apos;');
}

/**
 * Sanitize a board or note title into a safe `.png` download filename.
 */
export function sanitizePngFilename(rawTitle?: string | null): string {
  const base = (rawTitle ?? '')
    .trim()
    .replace(/\.board\.json$/i, '')
    .replace(/\.png$/i, '')
    .replace(/[\\/:*?"<>|]+/g, '-')
    .replace(/\s+/g, ' ')
    .trim();
  return `${base || 'diagram-note'}.png`;
}

function svgArrowheadPolygon(
  tipX: number,
  tipY: number,
  fromX: number,
  fromY: number,
  size: number,
  fill: string,
  tx: (wx: number) => number,
  ty: (wy: number) => number
): string {
  const dx = tipX - fromX;
  const dy = tipY - fromY;
  const len = Math.hypot(dx, dy);
  if (len < 1e-4) return '';
  const ux = dx / len;
  const uy = dy / len;
  const px = -uy;
  const py = ux;
  const backX = tipX - ux * size;
  const backY = tipY - uy * size;
  const halfW = size * 0.48;
  const pts = [
    `${fmt(tx(tipX))},${fmt(ty(tipY))}`,
    `${fmt(tx(backX + px * halfW))},${fmt(ty(backY + py * halfW))}`,
    `${fmt(tx(backX - px * halfW))},${fmt(ty(backY - py * halfW))}`,
  ].join(' ');
  return `<polygon points="${pts}" fill="${fill}" />`;
}

/**
 * Compile a MetroDeck `ExportBoardState` into a standalone, taint-free SVG document
 * using pure vector primitives (no `<foreignObject>`), ready for 2x PNG rasterization.
 */
export function buildBoardSvgMarkup(
  board: ExportBoardState,
  opts: BuildBoardSvgOptions = {}
): BoardSvgResult {
  const theme = opts.theme ?? 'light';
  const palette = buildPalette(theme, opts.preset);
  const title = (opts.title ?? '').trim() || 'Diagram Note';
  const exportedAt = opts.exportedAt ?? new Date().toISOString().slice(0, 10);
  const bounds = computeBoardExportBounds(board);

  const padding = opts.paddingPx ?? 48;
  const headerH = 40;
  const maxContentSpan = 2048;
  const rawSpan = Math.max(bounds.width, bounds.height);
  const scale = rawSpan > maxContentSpan ? maxContentSpan / rawSpan : 1;

  const contentW = Math.max(460, bounds.width * scale);
  const contentH = Math.max(300, bounds.height * scale);
  const pageW = Math.round(contentW + padding * 2);
  const pageH = Math.round(contentH + padding * 2 + headerH);

  const extraX = (contentW - bounds.width * scale) / 2;
  const extraY = (contentH - bounds.height * scale) / 2;
  const originX = padding + extraX;
  const originY = headerH + padding + extraY;

  const tx = (wx: number) => originX + (wx - bounds.minX) * scale;
  const ty = (wy: number) => originY + (wy - bounds.minY) * scale;

  const fontSans = "-apple-system, BlinkMacSystemFont, 'Segoe UI', Roboto, Helvetica, Arial, sans-serif";
  const fontMono = "ui-monospace, SFMono-Regular, Menlo, Monaco, Consolas, monospace";

  const els: string[] = [];
  const colorFor = (c?: ExportBoardColor) => {
    const key = c ?? 'slate';
    return Object.prototype.hasOwnProperty.call(palette.colors, key)
      ? palette.colors[key]
      : palette.colors.slate;
  };

  // 1. Page background
  els.push(`<rect x="0" y="0" width="${pageW}" height="${pageH}" fill="${rgbCss(palette.pageBg)}" />`);

  // 2. Title Header Bar
  els.push(
    `<rect x="0" y="0" width="${pageW}" height="${headerH}" fill="${rgbCss(palette.headerBg)}" />`,
    `<line x1="0" y1="${headerH}" x2="${pageW}" y2="${headerH}" stroke="${rgbCss(palette.headerBorder)}" stroke-width="1" />`,
    `<text x="20" y="25" font-family="${fontSans}" font-size="13" font-weight="700" fill="${rgbCss(palette.textPrimary)}">${escapeXml(title)}</text>`
  );
  const totalCount = board.nodes.length + board.connectors.length + board.strokes.length;
  const metaText = `${totalCount} item${totalCount === 1 ? '' : 's'} · ${exportedAt}`;
  els.push(
    `<text x="${pageW - 20}" y="24" text-anchor="end" font-family="${fontSans}" font-size="10" fill="${rgbCss(palette.textMuted)}">${escapeXml(metaText)}</text>`
  );

  // 3. Empty board notice
  if (bounds.isEmpty) {
    els.push(
      `<text x="${fmt(pageW / 2)}" y="${fmt(headerH + (pageH - headerH) / 2)}" text-anchor="middle" font-family="${fontSans}" font-size="12" fill="${rgbCss(palette.textMuted)}">Empty diagram board</text>`
    );
  }

  // 4. Sections (outer-first)
  const sections = sortSectionsForRender(
    board.nodes,
    board.nodes.filter((n) => n.type === 'section')
  );
  for (const sec of sections) {
    const col = colorFor(sec.color);
    const sx = tx(sec.x);
    const sy = ty(sec.y);
    const sw = sec.w * scale;
    const sh = sec.h * scale;
    els.push(
      `<rect x="${fmt(sx)}" y="${fmt(sy)}" width="${fmt(sw)}" height="${fmt(sh)}" rx="${fmt(14 * scale)}" fill="${rgbCss(col.sectionBg)}" stroke="${rgbCss(col.sectionBorder)}" stroke-width="${fmt(1.4 * scale)}" stroke-dasharray="5 4" />`
    );
    if (sec.text.trim()) {
      const fs = Math.max(9, 12 * scale);
      els.push(
        `<text x="${fmt(tx(sec.x + 12))}" y="${fmt(ty(sec.y + 18))}" font-family="${fontSans}" font-size="${fmt(fs)}" font-weight="700" fill="${rgbCss(col.sectionText)}">${escapeXml(sec.text.trim())}</text>`
      );
    }
  }

  // 5. Freehand Pen Strokes
  for (const stroke of board.strokes) {
    if (!stroke.points || stroke.points.length < 2) continue;
    const col = colorFor(stroke.color);
    const pts = stroke.points.map(([px, py]) => `${fmt(tx(px))},${fmt(ty(py))}`).join(' ');
    els.push(
      `<polyline points="${pts}" fill="none" stroke="${rgbCss(col.stroke)}" stroke-width="${fmt(Math.max(1, (stroke.width || 3) * scale))}" stroke-linecap="round" stroke-linejoin="round" />`
    );
  }

  // 6. Connectors (Bezier curves + directional arrowheads + label pills)
  const nodeMap = new Map(board.nodes.map((n) => [n.id, n]));
  const nodeById = (id: string) => nodeMap.get(id);
  for (const conn of board.connectors) {
    const geom = computeConnectorGeometry(conn, nodeById);
    if (!geom) continue;
    const col = colorFor(conn.color ?? 'slate');
    const dir = conn.direction ?? 'forward';
    const strokeCss = rgbCss(col.stroke);
    const d = `M ${fmt(tx(geom.p0.x))} ${fmt(ty(geom.p0.y))} C ${fmt(tx(geom.c1.x))} ${fmt(ty(geom.c1.y))}, ${fmt(tx(geom.c2.x))} ${fmt(ty(geom.c2.y))}, ${fmt(tx(geom.p3.x))} ${fmt(ty(geom.p3.y))}`;
    els.push(
      `<path d="${d}" fill="none" stroke="${strokeCss}" stroke-width="${fmt(Math.max(1.2, 2.1 * scale))}" stroke-linecap="round" stroke-linejoin="round" />`
    );

    const arrowSize = Math.max(7, 10.5);
    if (dir === 'forward' || dir === 'both') {
      const refX = Math.hypot(geom.p3.x - geom.c2.x, geom.p3.y - geom.c2.y) > 0.5 ? geom.c2.x : geom.p0.x;
      const refY = Math.hypot(geom.p3.x - geom.c2.x, geom.p3.y - geom.c2.y) > 0.5 ? geom.c2.y : geom.p0.y;
      els.push(svgArrowheadPolygon(geom.p3.x, geom.p3.y, refX, refY, arrowSize, strokeCss, tx, ty));
    }
    if (dir === 'backward' || dir === 'both') {
      const refX = Math.hypot(geom.p0.x - geom.c1.x, geom.p0.y - geom.c1.y) > 0.5 ? geom.c1.x : geom.p3.x;
      const refY = Math.hypot(geom.p0.x - geom.c1.x, geom.p0.y - geom.c1.y) > 0.5 ? geom.c1.y : geom.p3.y;
      els.push(svgArrowheadPolygon(geom.p0.x, geom.p0.y, refX, refY, arrowSize, strokeCss, tx, ty));
    }

    if (conn.label && conn.label.trim()) {
      const lbl = conn.label.trim();
      const fs = Math.max(8, 10.5 * scale);
      const tw = estimateTextWidth(lbl, fs);
      const pillW = tw + 16 * scale;
      const pillH = fs + 8 * scale;
      const mx = tx(geom.midX);
      const my = ty(geom.midY);
      els.push(
        `<rect x="${fmt(mx - pillW / 2)}" y="${fmt(my - pillH / 2)}" width="${fmt(pillW)}" height="${fmt(pillH)}" rx="${fmt(pillH / 2)}" fill="${rgbCss(palette.pillBg)}" stroke="${rgbCss(palette.pillBorder)}" stroke-width="${fmt(0.9 * scale)}" />`,
        `<text x="${fmt(mx)}" y="${fmt(my + fs * 0.34)}" text-anchor="middle" font-family="${fontSans}" font-size="${fmt(fs)}" fill="${rgbCss(palette.textPrimary)}">${escapeXml(lbl)}</text>`
      );
    }
  }

  // 7. Foreground Nodes
  const fgNodes = board.nodes.filter((n) => n.type !== 'section');
  for (const node of fgNodes) {
    const col = colorFor(node.color);
    const nx = tx(node.x);
    const ny = ty(node.y);
    const nw = node.w * scale;
    const nh = node.h * scale;

    if (node.type === 'sticky') {
      els.push(
        `<rect x="${fmt(nx + 3 * scale)}" y="${fmt(ny + 4 * scale)}" width="${fmt(nw)}" height="${fmt(nh)}" rx="${fmt(10 * scale)}" fill="${rgbCss(palette.shadow)}" />`,
        `<rect x="${fmt(nx)}" y="${fmt(ny)}" width="${fmt(nw)}" height="${fmt(nh)}" rx="${fmt(10 * scale)}" fill="${rgbCss(col.stickyBg)}" stroke="${rgbCss(col.stickyBorder)}" stroke-width="${fmt(1.3 * scale)}" />`
      );
      const fs = Math.max(8.5, 12.5 * scale);
      const lineH = fs * 1.38;
      const padWorld = 12;
      const availW = Math.max(24, (node.w - padWorld * 2) * scale);
      const maxLines = Math.max(1, Math.floor(((node.h - padWorld * 2) * scale) / lineH));
      const lines = wrapTextLines(node.text, availW, fs, maxLines);
      let cursorY = ty(node.y + padWorld) + fs;
      for (const line of lines) {
        els.push(
          `<text x="${fmt(tx(node.x + padWorld))}" y="${fmt(cursorY)}" font-family="${fontSans}" font-size="${fmt(fs)}" fill="${rgbCss(col.stickyText)}">${escapeXml(line)}</text>`
        );
        cursorY += lineH;
      }
      continue;
    }

    if (node.type === 'shape') {
      const variant = normalizeShapeVariant(node.shape);
      const fill = rgbCss(col.shapeBg);
      const stroke = rgbCss(col.shapeBorder);
      const sw = fmt(1.8 * scale);

      if (variant === 'rect') {
        els.push(
          `<rect x="${fmt(nx)}" y="${fmt(ny)}" width="${fmt(nw)}" height="${fmt(nh)}" rx="${fmt(12 * scale)}" fill="${fill}" stroke="${stroke}" stroke-width="${sw}" />`
        );
      } else if (variant === 'pill') {
        els.push(
          `<rect x="${fmt(nx)}" y="${fmt(ny)}" width="${fmt(nw)}" height="${fmt(nh)}" rx="${fmt((Math.min(node.w, node.h) / 2) * scale)}" fill="${fill}" stroke="${stroke}" stroke-width="${sw}" />`
        );
      } else if (variant === 'diamond') {
        const cx = tx(node.x + node.w / 2);
        const cy = ty(node.y + node.h / 2);
        const pts = [
          `${fmt(cx)},${fmt(ty(node.y + 2))}`,
          `${fmt(tx(node.x + node.w - 2))},${fmt(cy)}`,
          `${fmt(cx)},${fmt(ty(node.y + node.h - 2))}`,
          `${fmt(tx(node.x + 2))},${fmt(cy)}`,
        ].join(' ');
        els.push(`<polygon points="${pts}" fill="${fill}" stroke="${stroke}" stroke-width="${sw}" stroke-linejoin="round" />`);
      } else if (variant === 'circle') {
        els.push(
          `<ellipse cx="${fmt(tx(node.x + node.w / 2))}" cy="${fmt(ty(node.y + node.h / 2))}" rx="${fmt(Math.max(4, (node.w / 2 - 2) * scale))}" ry="${fmt(Math.max(4, (node.h / 2 - 2) * scale))}" fill="${fill}" stroke="${stroke}" stroke-width="${sw}" />`
        );
      } else {
        const paths = buildComplexShapePaths(variant, node.w, node.h);
        if (paths) {
          els.push(`<g transform="translate(${fmt(nx)}, ${fmt(ny)}) scale(${fmt(scale)})">`);
          els.push(
            `<path d="${paths.body}" fill="${fill}" stroke="${stroke}" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" />`
          );
          if (paths.detail) {
            els.push(
              `<path d="${paths.detail}" fill="none" stroke="${stroke}" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" />`
            );
          }
          els.push('</g>');
        } else {
          els.push(
            `<rect x="${fmt(nx)}" y="${fmt(ny)}" width="${fmt(nw)}" height="${fmt(nh)}" rx="${fmt(12 * scale)}" fill="${fill}" stroke="${stroke}" stroke-width="${sw}" />`
          );
        }
      }

      if (node.text.trim()) {
        const fs = Math.max(8.5, 12.5 * scale);
        const lineH = fs * 1.32;
        const padFactor = variant === 'diamond' ? 0.56 : variant === 'hexagon' || variant === 'parallelogram' ? 0.7 : 0.82;
        const availW = Math.max(24, node.w * padFactor * scale);
        const maxLines = Math.max(1, Math.floor((node.h * 0.72 * scale) / lineH));
        const lines = wrapTextLines(node.text, availW, fs, maxLines);
        const blockH = lines.length * lineH;
        const yBias = variant === 'database' ? node.h * 0.08 : variant === 'callout' ? -node.h * 0.08 : 0;
        const centerY = ty(node.y + node.h / 2 + yBias);
        let cursorY = centerY - blockH / 2 + fs * 0.85;
        for (const line of lines) {
          els.push(
            `<text x="${fmt(tx(node.x + node.w / 2))}" y="${fmt(cursorY)}" text-anchor="middle" font-family="${fontSans}" font-size="${fmt(fs)}" font-weight="700" fill="${rgbCss(col.shapeText)}">${escapeXml(line)}</text>`
          );
          cursorY += lineH;
        }
      }
      continue;
    }

    if (node.type === 'text') {
      const fs = Math.max(9.5, 14 * scale);
      const lineH = fs * 1.35;
      const availW = Math.max(40, node.w * scale);
      const maxLines = Math.max(1, Math.ceil((node.h * scale) / lineH) + 2);
      const lines = wrapTextLines(node.text, availW, fs, maxLines);
      let cursorY = ty(node.y + 6) + fs;
      for (const line of lines) {
        els.push(
          `<text x="${fmt(tx(node.x + 4))}" y="${fmt(cursorY)}" font-family="${fontSans}" font-size="${fmt(fs)}" font-weight="700" fill="${rgbCss(palette.textPrimary)}">${escapeXml(line)}</text>`
        );
        cursorY += lineH;
      }
      continue;
    }

    if (node.type === 'mermaid') {
      els.push(
        `<rect x="${fmt(nx)}" y="${fmt(ny)}" width="${fmt(nw)}" height="${fmt(nh)}" rx="${fmt(10 * scale)}" fill="${rgbCss(palette.mermaidBg)}" stroke="${rgbCss(palette.mermaidBorder)}" stroke-width="${fmt(1.3 * scale)}" />`
      );
      const kindLabel = detectMermaidDiagramKind(node.text);
      const headerFs = Math.max(8, 10 * scale);
      els.push(
        `<text x="${fmt(tx(node.x + 10))}" y="${fmt(ty(node.y + 16))}" font-family="${fontSans}" font-size="${fmt(headerFs)}" font-weight="700" fill="${rgbCss(palette.textMuted)}">${escapeXml(`Mermaid · ${kindLabel}`)}</text>`
      );

      const dataUrl =
        opts.mermaidDataUrls && Object.prototype.hasOwnProperty.call(opts.mermaidDataUrls, node.id)
          ? opts.mermaidDataUrls[node.id]
          : undefined;
      if (dataUrl) {
        const innerPad = 10;
        const innerTop = 24;
        const boxW = Math.max(10, (node.w - innerPad * 2) * scale);
        const boxH = Math.max(10, (node.h - innerTop - innerPad) * scale);
        els.push(
          `<image x="${fmt(tx(node.x + innerPad))}" y="${fmt(ty(node.y + innerTop))}" width="${fmt(boxW)}" height="${fmt(boxH)}" href="${escapeXml(dataUrl)}" preserveAspectRatio="xMidYMid meet" />`
        );
      } else {
        const codeFs = Math.max(7.5, 9.5 * scale);
        const lineH = codeFs * 1.35;
        const availW = Math.max(30, (node.w - 20) * scale);
        const maxLines = Math.max(1, Math.floor(((node.h - 32) * scale) / lineH));
        const lines = wrapTextLines(node.text, availW, codeFs, maxLines, true);
        let cursorY = ty(node.y + 26) + codeFs;
        for (const line of lines) {
          els.push(
            `<text x="${fmt(tx(node.x + 10))}" y="${fmt(cursorY)}" font-family="${fontMono}" font-size="${fmt(codeFs)}" fill="${rgbCss(palette.textPrimary)}">${escapeXml(line)}</text>`
          );
          cursorY += lineH;
        }
      }
      continue;
    }

    if (node.type === 'table') {
      els.push(
        `<rect x="${fmt(nx)}" y="${fmt(ny)}" width="${fmt(nw)}" height="${fmt(nh)}" rx="${fmt(10 * scale)}" fill="${rgbCss(palette.mermaidBg)}" stroke="${rgbCss(palette.mermaidBorder)}" stroke-width="${fmt(1.3 * scale)}" />`
      );
      const parsed = parseEditableTable(node.text || DEFAULT_MARKDOWN_TABLE_TEMPLATE);
      const colCount = Math.max(1, parsed.headers.length);
      const headerFs = Math.max(8, 10 * scale);
      els.push(
        `<text x="${fmt(tx(node.x + 10))}" y="${fmt(ty(node.y + 16))}" font-family="${fontSans}" font-size="${fmt(headerFs)}" font-weight="700" fill="${rgbCss(palette.textMuted)}">${escapeXml(`Table · ${colCount}×${parsed.rows.length + 1}`)}</text>`
      );

      const padX = 10;
      const topOffset = 24;
      const padBottom = 10;
      const innerW = Math.max(40, node.w - padX * 2);
      const innerH = Math.max(36, node.h - topOffset - padBottom);
      const colW = innerW / colCount;
      const totalRows = parsed.rows.length + 1;
      const rowH = Math.max(16, Math.min(28, innerH / Math.max(1, totalRows)));
      const maxVisibleRows = Math.max(1, Math.floor(innerH / rowH));
      const bodyRowsVisible = Math.max(0, Math.min(parsed.rows.length, maxVisibleRows - 1));
      const drawnH = (1 + bodyRowsVisible) * rowH;

      const headBg: ExportRgb =
        theme === 'dark' ? { r: 0.16, g: 0.2, b: 0.28 } : { r: 0.91, g: 0.94, b: 0.98 };
      const zebraBg: ExportRgb =
        theme === 'dark' ? { r: 0.12, g: 0.15, b: 0.21 } : { r: 0.965, g: 0.975, b: 0.99 };

      els.push(
        `<rect x="${fmt(tx(node.x + padX))}" y="${fmt(ty(node.y + topOffset))}" width="${fmt(innerW * scale)}" height="${fmt(rowH * scale)}" fill="${rgbCss(headBg)}" />`
      );
      for (let r = 0; r < bodyRowsVisible; r += 1) {
        if (r % 2 === 1) {
          els.push(
            `<rect x="${fmt(tx(node.x + padX))}" y="${fmt(ty(node.y + topOffset + (r + 1) * rowH))}" width="${fmt(innerW * scale)}" height="${fmt(rowH * scale)}" fill="${rgbCss(zebraBg)}" />`
          );
        }
      }

      els.push(
        `<rect x="${fmt(tx(node.x + padX))}" y="${fmt(ty(node.y + topOffset))}" width="${fmt(innerW * scale)}" height="${fmt(drawnH * scale)}" fill="none" stroke="${rgbCss(palette.mermaidBorder)}" stroke-width="${fmt(0.8 * scale)}" />`
      );
      for (let c = 1; c < colCount; c += 1) {
        const vx = tx(node.x + padX + c * colW);
        els.push(
          `<line x1="${fmt(vx)}" y1="${fmt(ty(node.y + topOffset))}" x2="${fmt(vx)}" y2="${fmt(ty(node.y + topOffset + drawnH))}" stroke="${rgbCss(palette.mermaidBorder)}" stroke-width="${fmt(0.75 * scale)}" />`
        );
      }
      for (let r = 1; r <= bodyRowsVisible; r += 1) {
        const hy = ty(node.y + topOffset + r * rowH);
        els.push(
          `<line x1="${fmt(tx(node.x + padX))}" y1="${fmt(hy)}" x2="${fmt(tx(node.x + padX + innerW))}" y2="${fmt(hy)}" stroke="${rgbCss(palette.mermaidBorder)}" stroke-width="${fmt(0.75 * scale)}" />`
        );
      }

      const cellFs = Math.max(7.2, Math.min(9.5, 9 * scale));
      const cellAvailW = Math.max(16, (colW - 8) * scale);
      for (let c = 0; c < colCount; c += 1) {
        const cleanHeader = (parsed.headers[c] ?? '').replace(/<br\s*\/?>/gi, ' ').trim();
        const headerLine = wrapTextLines(cleanHeader, cellAvailW, cellFs, 1)[0] ?? '';
        const textX = tx(node.x + padX + c * colW + 4);
        const textY = ty(node.y + topOffset + rowH * 0.68);
        els.push(
          `<text x="${fmt(textX)}" y="${fmt(textY)}" font-family="${fontSans}" font-size="${fmt(cellFs)}" font-weight="700" fill="${rgbCss(palette.textPrimary)}">${escapeXml(headerLine)}</text>`
        );
      }
      for (let r = 0; r < bodyRowsVisible; r += 1) {
        const row = parsed.rows[r] ?? [];
        const textY = ty(node.y + topOffset + (r + 1) * rowH + rowH * 0.68);
        for (let c = 0; c < colCount; c += 1) {
          const cleanCell = (row[c] ?? '').replace(/<br\s*\/?>/gi, ' ').trim();
          const cellLine = wrapTextLines(cleanCell, cellAvailW, cellFs, 1)[0] ?? '';
          const textX = tx(node.x + padX + c * colW + 4);
          els.push(
            `<text x="${fmt(textX)}" y="${fmt(textY)}" font-family="${fontSans}" font-size="${fmt(cellFs)}" fill="${rgbCss(palette.textPrimary)}">${escapeXml(cellLine)}</text>`
          );
        }
      }
      continue;
    }

    if (node.type === 'api_flow') {
      els.push(
        `<rect x="${fmt(nx)}" y="${fmt(ny)}" width="${fmt(nw)}" height="${fmt(nh)}" rx="${fmt(10 * scale)}" fill="${rgbCss(palette.mermaidBg)}" stroke="${rgbCss(palette.mermaidBorder)}" stroke-width="${fmt(1.3 * scale)}" />`
      );
      const diagram = parseApiFlowDiagram(node.text || DEFAULT_API_FLOW_JSON);
      const headerLabel = `${diagram.title || 'API Flow'} · ${diagram.services.length} svc · ${diagram.steps.length} steps`;
      const headerFs = Math.max(8, 10 * scale);
      els.push(
        `<text x="${fmt(tx(node.x + 10))}" y="${fmt(ty(node.y + 16))}" font-family="${fontSans}" font-size="${fmt(headerFs)}" font-weight="700" fill="${rgbCss(palette.textMuted)}">${escapeXml(headerLabel)}</text>`
      );

      const renderedFlow = buildApiFlowSvg(diagram, { theme, transparentBg: true });
      const innerSvg = renderedFlow.svg
        .replace(/^<svg[^>]*>/, '')
        .replace(/<\/svg>\s*$/, '');
      const innerPad = 8;
      const innerTop = 24;
      const boxW = Math.max(20, (node.w - innerPad * 2) * scale);
      const boxH = Math.max(20, (node.h - innerTop - innerPad) * scale);
      els.push(
        `<svg x="${fmt(tx(node.x + innerPad))}" y="${fmt(ty(node.y + innerTop))}" width="${fmt(boxW)}" height="${fmt(boxH)}" viewBox="0 0 ${fmt(renderedFlow.width)} ${fmt(renderedFlow.height)}" preserveAspectRatio="xMidYMid meet">${innerSvg}</svg>`
      );
    }
  }

  const svg = [
    `<svg xmlns="http://www.w3.org/2000/svg" width="${pageW}" height="${pageH}" viewBox="0 0 ${pageW} ${pageH}">`,
    ...els,
    '</svg>',
  ].join('\n');

  return { svg, width: pageW, height: pageH };
}

async function captureBoardMermaidDataUrls(
  board: ExportBoardState,
  boardStageEl: HTMLElement | null | undefined,
  theme: 'light' | 'dark' = 'light',
  preset: ExportThemePresetId = DEFAULT_EXPORT_THEME_PRESET
): Promise<Record<string, string>> {
  const snaps = await renderBoardMermaidSnapshots(board, boardStageEl, theme, preset);
  const out: Record<string, string> = {};
  for (const [id, img] of Object.entries(snaps)) {
    let bin = '';
    for (let i = 0; i < img.bytes.length; i += 1) {
      bin += String.fromCharCode(img.bytes[i]);
    }
    out[id] = `data:image/jpeg;base64,${btoa(bin)}`;
  }
  return out;
}

/**
 * High-level browser/desktop helper: render a live `ExportBoardState` to a crisp 2x HiDPI `.png`
 * and save via Save As (Desktop Tauri / File System Access API) or browser download.
 */
export async function exportBoardToPng(
  board: ExportBoardState,
  opts: {
    title?: string;
    theme?: 'light' | 'dark';
    preset?: ExportThemePresetId;
    pixelRatio?: number;
    boardStageEl?: HTMLElement | null;
  } = {}
): Promise<BoardPngExportResult> {
  const theme = opts.theme ?? 'light';
  const preset = opts.preset ?? DEFAULT_EXPORT_THEME_PRESET;
  const palette = resolveDiagramExportPalette(theme, preset);
  const mermaidDataUrls = await captureBoardMermaidDataUrls(
    board,
    opts.boardStageEl,
    theme,
    preset
  );
  const { svg, width, height } = buildBoardSvgMarkup(board, {
    title: opts.title,
    theme,
    preset,
    mermaidDataUrls,
  });

  const requestedScale = opts.pixelRatio ?? 2;
  const maxDim = 4096;
  const safeScale = Math.min(requestedScale, maxDim / Math.max(1, width, height));
  const outW = Math.max(1, Math.round(width * safeScale));
  const outH = Math.max(1, Math.round(height * safeScale));

  const svgBlob = new Blob([svg], { type: 'image/svg+xml;charset=utf-8' });
  const svgUrl = URL.createObjectURL(svgBlob);
  try {
    const img = await new Promise<HTMLImageElement>((resolve, reject) => {
      const el = new Image();
      el.onload = () => resolve(el);
      el.onerror = () => reject(new Error('Failed to render diagram SVG for PNG export'));
      el.src = svgUrl;
    });

    const canvas = document.createElement('canvas');
    canvas.width = outW;
    canvas.height = outH;
    const ctx = canvas.getContext('2d');
    if (!ctx) throw new Error('Canvas 2D context unavailable for PNG export');
    ctx.fillStyle = palette.pageBgHex;
    ctx.fillRect(0, 0, outW, outH);
    ctx.drawImage(img, 0, 0, outW, outH);

    const pngBlob = await new Promise<Blob>((resolve, reject) => {
      canvas.toBlob((blob) => {
        if (blob) resolve(blob);
        else reject(new Error('Failed to encode diagram PNG'));
      }, 'image/png');
    });

    const pngBytes = new Uint8Array(await pngBlob.arrayBuffer());
    const filename = sanitizePngFilename(opts.title);
    const saved = await saveExportedBytes(pngBytes, {
      filename,
      mimeType: 'image/png',
      description: 'PNG Image',
      extension: 'png',
    });
    return { ...saved, width: outW, height: outH };
  } finally {
    URL.revokeObjectURL(svgUrl);
  }
}

/**
 * Convenience helper for exporting a `.board.json` string directly as PNG (e.g. from sidebar menus).
 */
export async function exportBoardJsonToPng(
  rawJson: string,
  title?: string,
  theme: 'light' | 'dark' = 'light',
  preset: ExportThemePresetId = DEFAULT_EXPORT_THEME_PRESET
): Promise<BoardPngExportResult> {
  const board = parseBoardJsonForExport(rawJson);
  return exportBoardToPng(board, { title, theme, preset });
}
