/**
 * Spatial Canvas drag-and-drop payload classification & default sizing helpers.
 * Pure TypeScript with zero DOM/Vue dependencies for deterministic unit testing.
 */

import { getShapeMeta, type CanvasShapeVariant } from './canvasShapes.ts';
import { findMarkdownTables } from './markdownTables.ts';
import {
  computeRecommendedApiFlowSize,
  isApiFlowJsonText,
  parseApiFlowDiagram,
  serializeApiFlowDiagram,
} from './apiFlowDiagram.ts';

export const METRODECK_ENTRY_MIME = 'application/x-metrodeck-entry';

export type DropNodeType = 'sticky' | 'shape' | 'text' | 'section' | 'mermaid' | 'table' | 'api_flow';
export type DropNodeColor = 'amber' | 'sky' | 'emerald' | 'rose' | 'violet' | 'slate';
export type DropShapeVariant = CanvasShapeVariant;

export interface DroppedMetroDeckEntry {
  rel_path: string;
  name: string;
  kind: 'file' | 'folder';
  isBoard?: boolean;
  isDeck?: boolean;
}

export interface DroppedNodeSpec {
  type: DropNodeType;
  text: string;
  color?: DropNodeColor;
  shape?: DropShapeVariant;
  w?: number;
  h?: number;
}

const MERMAID_HEADER_RE =
  /^(?:flowchart|graph|sequenceDiagram|classDiagram(?:-v2)?|stateDiagram(?:-v2)?|erDiagram|gantt|pie|mindmap|timeline|gitGraph|journey|quadrantChart|requirementDiagram|C4Context|C4Container|C4Component|C4Dynamic|C4Deployment|sankey-beta|xychart-beta|block-beta|architecture-beta|kanban|packet-beta|zenuml|radar-beta|treemap-beta)\b/;

export function getDefaultNodeDimensions(
  type: DropNodeType,
  shapeVariant: DropShapeVariant = 'rect'
): { w: number; h: number } {
  switch (type) {
    case 'sticky':
      return { w: 204, h: 168 };
    case 'shape': {
      const meta = getShapeMeta(shapeVariant);
      return { w: meta.defaultW, h: meta.defaultH };
    }
    case 'text':
      return { w: 240, h: 48 };
    case 'section':
      return { w: 420, h: 280 };
    case 'mermaid':
      return { w: 380, h: 240 };
    case 'table':
      return { w: 460, h: 220 };
    case 'api_flow':
      return { w: 760, h: 460 };
  }
}

export function parseDroppedMetroDeckEntry(raw: string | null | undefined): DroppedMetroDeckEntry | null {
  if (!raw || !raw.trim()) return null;
  try {
    const parsed = JSON.parse(raw) as Partial<DroppedMetroDeckEntry>;
    if (
      !parsed ||
      typeof parsed !== 'object' ||
      typeof parsed.rel_path !== 'string' ||
      !parsed.rel_path.trim()
    ) {
      return null;
    }
    const kind = parsed.kind === 'folder' ? 'folder' : 'file';
    const name =
      typeof parsed.name === 'string' && parsed.name.trim()
        ? parsed.name.trim()
        : parsed.rel_path.split('/').pop() || parsed.rel_path;
    return {
      rel_path: parsed.rel_path.trim(),
      name,
      kind,
      isBoard: Boolean(parsed.isBoard ?? parsed.rel_path.toLowerCase().endsWith('.board.json')),
      isDeck: Boolean(parsed.isDeck ?? parsed.rel_path.toLowerCase().endsWith('.deck.json')),
    };
  } catch {
    return null;
  }
}

/**
 * Strip leading YAML frontmatter (`--- ... ---`) and `%%` Mermaid comments to detect
 * whether dropped text is valid Mermaid diagram source, or extract a fenced ```mermaid block.
 */
export function extractMermaidFromDropText(raw: string | null | undefined): string | null {
  if (!raw) return null;
  const trimmed = raw.trim();
  if (!trimmed) return null;

  // Fenced mermaid code block (3 or 4 backticks)
  const fenceMatch = trimmed.match(/^(?:`{3,4})\s*mermaid[^\n]*\n([\s\S]*?)\n(?:`{3,4})\s*$/i);
  if (fenceMatch && fenceMatch[1].trim()) {
    return fenceMatch[1].trim();
  }

  // Raw Mermaid source (optionally preceded by YAML frontmatter or %% comments)
  let body = trimmed;
  if (body.startsWith('---')) {
    const endFm = body.indexOf('\n---', 3);
    if (endFm !== -1) {
      body = body.slice(endFm + 4).trimStart();
    }
  }
  const lines = body.split(/\r?\n/);
  const firstCodeLine = lines.find((ln) => {
    const s = ln.trim();
    return s.length > 0 && !s.startsWith('%%');
  });
  if (firstCodeLine && MERMAID_HEADER_RE.test(firstCodeLine.trim())) {
    return trimmed;
  }
  return null;
}

function stripNoteExtension(name: string): string {
  return name.replace(/\.board\.json$/i, '').replace(/\.deck\.json$/i, '').replace(/\.md$/i, '');
}

/**
 * Convert an external drag-and-drop payload (MetroDeck sidebar entry, OS text/markdown file,
 * or dropped text/Mermaid snippet) into a concrete canvas node specification.
 */
export function classifyDroppedPayload(payload: {
  entryJson?: string | null;
  text?: string | null;
  fileName?: string | null;
  fileText?: string | null;
}): DroppedNodeSpec | null {
  // 1. MetroDeck sidebar entry (note, canvas board, or folder)
  const entry = parseDroppedMetroDeckEntry(payload.entryJson);
  if (entry) {
    if (entry.kind === 'folder') {
      return {
        type: 'section',
        text: entry.name,
        color: 'violet',
      };
    }
    const display = stripNoteExtension(entry.name);
    if (entry.isBoard) {
      return {
        type: 'shape',
        shape: 'rect',
        color: 'violet',
        text: `[[${display}]]\nCanvas Board`,
        w: 220,
        h: 96,
      };
    }
    if (entry.isDeck) {
      return {
        type: 'shape',
        shape: 'rect',
        color: 'emerald',
        text: `[[${display}]]\nPresentation`,
        w: 220,
        h: 96,
      };
    }
    return {
      type: 'sticky',
      color: 'sky',
      text: entry.rel_path.includes('/')
        ? `[[${display}]]\n${entry.rel_path}`
        : `[[${display}]]`,
      w: 224,
      h: 132,
    };
  }

  // 2. Dropped text-readable file from desktop / OS
  if (payload.fileName && typeof payload.fileText === 'string') {
    const lower = payload.fileName.toLowerCase();
    const content = payload.fileText.trim();
    if (lower.endsWith('.mmd') || lower.endsWith('.mermaid')) {
      const mmd = extractMermaidFromDropText(content) ?? content;
      if (mmd) {
        return { type: 'mermaid', text: mmd, color: 'sky' };
      }
    }
    const extractedMmd = extractMermaidFromDropText(content);
    if (extractedMmd) {
      return { type: 'mermaid', text: extractedMmd, color: 'sky' };
    }
    const title = stripNoteExtension(payload.fileName);
    const body = content ? `${title}\n\n${content.slice(0, 1200)}` : title;
    const isLong = body.length > 140 || body.split('\n').length > 4;
    return {
      type: 'sticky',
      text: body,
      color: 'amber',
      w: isLong ? 260 : 216,
      h: isLong ? 210 : 168,
    };
  }

  // 3. Dropped plain text / selected Markdown / Mermaid code
  const rawText = (payload.text ?? '').trim();
  if (!rawText) return null;

  const mermaid = extractMermaidFromDropText(rawText);
  if (mermaid) {
    return {
      type: 'mermaid',
      text: mermaid,
      color: 'sky',
    };
  }

  // Dropped API Flow JSON -> first-class API Flow Sequence node
  if (isApiFlowJsonText(rawText)) {
    const parsed = parseApiFlowDiagram(rawText);
    const dims = computeRecommendedApiFlowSize(parsed);
    return {
      type: 'api_flow',
      text: serializeApiFlowDiagram(parsed),
      color: 'sky',
      w: dims.w,
      h: dims.h,
    };
  }

  // Dropped Markdown GFM table -> first-class Table node
  const droppedTables = findMarkdownTables(rawText);
  if (droppedTables.length === 1 && droppedTables[0].raw.trim() === rawText) {
    return {
      type: 'table',
      text: droppedTables[0].raw,
      color: 'slate',
      w: 460,
      h: Math.max(200, Math.min(440, 110 + droppedTables[0].rows.length * 34)),
    };
  }

  // Single-line Markdown heading -> clean Text node
  if (!rawText.includes('\n') && /^#{1,6}\s+\S/.test(rawText)) {
    return {
      type: 'text',
      text: rawText.replace(/^#{1,6}\s+/, '').trim(),
      color: 'slate',
      w: Math.max(240, Math.min(440, rawText.length * 10)),
      h: 48,
    };
  }

  const clipped = rawText.slice(0, 1600);
  const isLong = clipped.length > 140 || clipped.split('\n').length > 4;
  return {
    type: 'sticky',
    text: clipped,
    color: 'amber',
    w: isLong ? 256 : 204,
    h: isLong ? 204 : 168,
  };
}
