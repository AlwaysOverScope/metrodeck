import type { MarkdownBlock } from './markdown.ts';

export type EditorBlockKind =
  | 'h1'
  | 'h2'
  | 'h3'
  | 'h4'
  | 'task'
  | 'bullet'
  | 'num'
  | 'quote'
  | 'code'
  | 'canvas'
  | 'hr'
  | 'p'
  | 'empty';

export interface ParsedBlockMeta {
  kind: EditorBlockKind;
  indent: string;
  checked?: boolean;
  num?: number;
  lang?: string;
  /** Optional persisted viewport height (px) for inline `canvas` blocks */
  height?: number;
  inner: string;
}

export const DEFAULT_INLINE_CANVAS_HEIGHT = 380;
export const EMPTY_INLINE_CANVAS_JSON =
  '{"version":1,"viewport":{"x":0,"y":0,"zoom":1},"nodes":[],"connectors":[],"strokes":[]}';

export function isCanvasFenceHeader(line: string): boolean {
  return /^\s*```(?:canvas|metrodeck-canvas)(?:\s|$)/i.test(line);
}

export function parseCanvasFenceHeight(firstLine: string): number {
  const m = firstLine.match(/\bh=(\d{3,4})\b/i);
  if (!m) return DEFAULT_INLINE_CANVAS_HEIGHT;
  const n = Number(m[1]);
  if (!Number.isFinite(n)) return DEFAULT_INLINE_CANVAS_HEIGHT;
  return Math.max(220, Math.min(820, Math.round(n)));
}

export function summarizeInlineCanvasJson(raw: string): {
  nodes: number;
  connectors: number;
  strokes: number;
  label: string;
} {
  try {
    const parsed = JSON.parse(raw || '{}') as {
      nodes?: unknown[];
      connectors?: unknown[];
      strokes?: unknown[];
    };
    const nodes = Array.isArray(parsed.nodes) ? parsed.nodes.length : 0;
    const connectors = Array.isArray(parsed.connectors) ? parsed.connectors.length : 0;
    const strokes = Array.isArray(parsed.strokes) ? parsed.strokes.length : 0;
    const parts: string[] = [];
    if (nodes > 0) parts.push(`${nodes} node${nodes === 1 ? '' : 's'}`);
    if (connectors > 0) parts.push(`${connectors} link${connectors === 1 ? '' : 's'}`);
    if (strokes > 0) parts.push(`${strokes} stroke${strokes === 1 ? '' : 's'}`);
    return {
      nodes,
      connectors,
      strokes,
      label: parts.length ? parts.join(' · ') : 'Empty canvas — double-click to add sticky',
    };
  } catch {
    return {
      nodes: 0,
      connectors: 0,
      strokes: 0,
      label: 'Empty canvas — double-click to add sticky',
    };
  }
}

export function classifyBlockLine(
  line: string,
  blockKind: MarkdownBlock['kind']
): EditorBlockKind {
  if (blockKind === 'code') {
    const firstLine = (line || '').split('\n')[0] || '';
    if (isCanvasFenceHeader(firstLine)) return 'canvas';
    return 'code';
  }
  if (/^####\s/.test(line)) return 'h4';
  if (/^###\s/.test(line)) return 'h3';
  if (/^##\s/.test(line)) return 'h2';
  if (/^#\s/.test(line)) return 'h1';
  if (/^\s*[-*]\s+\[[ xX]\]/.test(line)) return 'task';
  if (/^\s*[-*+]\s+/.test(line)) return 'bullet';
  if (/^\s*\d+\.\s+/.test(line)) return 'num';
  if (/^\s*>\s?/.test(line)) return 'quote';
  if (/^\s*(?:---+|___+|\*\*\*+)\s*$/.test(line)) return 'hr';
  if (line.trim() === '') return 'empty';
  return 'p';
}

export function parseBlockMeta(block: MarkdownBlock): ParsedBlockMeta {
  const t = block.text ?? '';
  const k = classifyBlockLine(t, block.kind);
  if (k === 'h1') return { kind: 'h1', indent: '', inner: t.replace(/^#\s+/, '') };
  if (k === 'h2') return { kind: 'h2', indent: '', inner: t.replace(/^##\s+/, '') };
  if (k === 'h3') return { kind: 'h3', indent: '', inner: t.replace(/^###\s+/, '') };
  if (k === 'h4') return { kind: 'h4', indent: '', inner: t.replace(/^####\s+/, '') };
  if (k === 'task') {
    const m = t.match(/^(\s*)[-*]\s+\[([ xX])\]\s?(.*)$/);
    return {
      kind: 'task',
      indent: m ? m[1] : '',
      checked: Boolean(m && m[2] !== ' '),
      inner: m ? m[3] : t,
    };
  }
  if (k === 'bullet') {
    const m = t.match(/^(\s*)[-*+]\s+(.*)$/);
    return { kind: 'bullet', indent: m ? m[1] : '', inner: m ? m[2] : t };
  }
  if (k === 'num') {
    const m = t.match(/^(\s*)(\d+)\.\s+(.*)$/);
    return { kind: 'num', indent: m ? m[1] : '', num: m ? Number(m[2]) : 1, inner: m ? m[3] : t };
  }
  if (k === 'quote') {
    const m = t.match(/^(\s*)>\s?(.*)$/);
    return { kind: 'quote', indent: m ? m[1] : '', inner: m ? m[2] : t };
  }
  if (k === 'canvas') {
    const firstLine = t.split('\n')[0] || '```canvas';
    const height = parseCanvasFenceHeight(firstLine);
    const inner = t.replace(/^\s*```[^\n]*\n?/, '').replace(/\n?\s*```\s*$/, '').trim();
    return {
      kind: 'canvas',
      indent: '',
      lang: 'canvas',
      height,
      inner: inner || EMPTY_INLINE_CANVAS_JSON,
    };
  }
  if (k === 'code') {
    const firstLine = t.split('\n')[0] || '```';
    const lang = firstLine.replace(/^\s*```/, '').trim();
    const inner = t.replace(/^\s*```[^\n]*\n?/, '').replace(/\n?\s*```\s*$/, '');
    return { kind: 'code', indent: '', lang, inner };
  }
  return { kind: k, indent: '', inner: t };
}

export function composeBlockMarkdown(meta: ParsedBlockMeta, inner: string): string {
  const ind = meta.indent || '';
  if (meta.kind === 'h1') return `# ${inner}`;
  if (meta.kind === 'h2') return `## ${inner}`;
  if (meta.kind === 'h3') return `### ${inner}`;
  if (meta.kind === 'h4') return `#### ${inner}`;
  if (meta.kind === 'task') return `${ind}- [${meta.checked ? 'x' : ' '}] ${inner}`;
  if (meta.kind === 'bullet') return `${ind}- ${inner}`;
  if (meta.kind === 'num') return `${ind}${meta.num || 1}. ${inner}`;
  if (meta.kind === 'quote') return `${ind}> ${inner}`;
  if (meta.kind === 'canvas') {
    const h =
      meta.height && meta.height !== DEFAULT_INLINE_CANVAS_HEIGHT
        ? ` h=${Math.max(220, Math.min(820, Math.round(meta.height)))}`
        : '';
    const body = (inner || '').trim() || EMPTY_INLINE_CANVAS_JSON;
    return `\`\`\`canvas${h}\n${body}\n\`\`\``;
  }
  if (meta.kind === 'code') return `\`\`\`${meta.lang || ''}\n${inner}\n\`\`\``;
  return inner;
}

interface InlineSegment {
  rawStart: number;
  rawEnd: number;
  visibleText: string;
  /** Offset inside `[rawStart, rawEnd]` where the visible text begins */
  innerRawStart: number;
  innerRawEnd: number;
}

/**
 * Tokenize inline Markdown constructs (`code`, `[label](url)`, `[[wikilink]]`, `***bi***`,
 * `**bold**`, `__bold__`, `~~strike~~`, `*italic*`) into exact raw<->visible ranges so clicking
 * or selecting anywhere inside rendered inline formatting maps to the exact raw character offset.
 */
function tokenizeInlineSegments(raw: string): InlineSegment[] {
  const segs: InlineSegment[] = [];
  let i = 0;
  const n = raw.length;

  while (i < n) {
    // Inline code: `...`
    if (raw[i] === '`') {
      const close = raw.indexOf('`', i + 1);
      if (close > i + 1) {
        segs.push({
          rawStart: i,
          rawEnd: close + 1,
          visibleText: raw.slice(i + 1, close),
          innerRawStart: i + 1,
          innerRawEnd: close,
        });
        i = close + 1;
        continue;
      }
    }

    // Wikilink: [[target]]
    if (raw.startsWith('[[', i)) {
      const close = raw.indexOf(']]', i + 2);
      if (close > i + 2) {
        segs.push({
          rawStart: i,
          rawEnd: close + 2,
          visibleText: raw.slice(i + 2, close),
          innerRawStart: i + 2,
          innerRawEnd: close,
        });
        i = close + 2;
        continue;
      }
    }

    // Markdown link: [label](https://...)
    if (raw[i] === '[') {
      const m = raw.slice(i).match(/^\[([^\]]+)\]\((https?:\/\/[^\s)]+)\)/);
      if (m) {
        const label = m[1];
        segs.push({
          rawStart: i,
          rawEnd: i + m[0].length,
          visibleText: label,
          innerRawStart: i + 1,
          innerRawEnd: i + 1 + label.length,
        });
        i += m[0].length;
        continue;
      }
    }

    // Bold + Italic: ***text***
    if (raw.startsWith('***', i)) {
      const close = raw.indexOf('***', i + 3);
      if (close > i + 3) {
        segs.push({
          rawStart: i,
          rawEnd: close + 3,
          visibleText: raw.slice(i + 3, close),
          innerRawStart: i + 3,
          innerRawEnd: close,
        });
        i = close + 3;
        continue;
      }
    }

    // Bold: **text** or __text__
    if (raw.startsWith('**', i) || raw.startsWith('__', i)) {
      const delim = raw.slice(i, i + 2);
      const close = raw.indexOf(delim, i + 2);
      if (close > i + 2) {
        segs.push({
          rawStart: i,
          rawEnd: close + 2,
          visibleText: raw.slice(i + 2, close),
          innerRawStart: i + 2,
          innerRawEnd: close,
        });
        i = close + 2;
        continue;
      }
    }

    // Strikethrough: ~~text~~
    if (raw.startsWith('~~', i)) {
      const close = raw.indexOf('~~', i + 2);
      if (close > i + 2) {
        segs.push({
          rawStart: i,
          rawEnd: close + 2,
          visibleText: raw.slice(i + 2, close),
          innerRawStart: i + 2,
          innerRawEnd: close,
        });
        i = close + 2;
        continue;
      }
    }

    // Italic: *text*
    if (raw[i] === '*' && raw[i + 1] !== '*') {
      const close = raw.indexOf('*', i + 1);
      if (close > i + 1) {
        segs.push({
          rawStart: i,
          rawEnd: close + 1,
          visibleText: raw.slice(i + 1, close),
          innerRawStart: i + 1,
          innerRawEnd: close,
        });
        i = close + 1;
        continue;
      }
    }

    // Plain character
    segs.push({
      rawStart: i,
      rawEnd: i + 1,
      visibleText: raw[i],
      innerRawStart: i,
      innerRawEnd: i + 1,
    });
    i += 1;
  }

  return segs;
}

/**
 * Map a 0-based visible character offset in a rendered block back to the exact character offset
 * inside the block's raw `inner` Markdown text.
 * - `preferOuterStart`: when mapping a selection start right at the boundary of a formatted span
 *   (e.g. selecting the whole `**bold**` word), include the opening delimiter if `preferOuterStart`.
 * - `preferOuterEnd`: when mapping a selection end right at the end of a formatted span,
 *   include the closing delimiter so deleting the whole highlighted bold word doesn't leave `****`!
 */
export function mapVisualOffsetToRawOffset(
  rawInner: string,
  visualOffset: number,
  opts?: { side?: 'caret' | 'selection-start' | 'selection-end' }
): number {
  const clampedVis = Math.max(0, visualOffset);
  if (clampedVis === 0) return 0;
  const side = opts?.side ?? 'caret';
  const segs = tokenizeInlineSegments(rawInner || '');

  let vis = 0;
  for (const seg of segs) {
    const len = seg.visibleText.length;
    if (clampedVis < vis + len) {
      const delta = clampedVis - vis;
      if (delta === 0 && side === 'selection-start') {
        return seg.rawStart;
      }
      return seg.innerRawStart + delta;
    }
    if (clampedVis === vis + len) {
      if (side === 'selection-end') {
        return seg.rawEnd;
      }
      if (side === 'caret' && seg.innerRawEnd < seg.rawEnd) {
        // Clicking right after a formatted span puts the caret after the closing delimiter
        return seg.rawEnd;
      }
      return seg.innerRawEnd;
    }
    vis += len;
  }
  return (rawInner || '').length;
}

export interface RenderedSelectionRange {
  startBlock: number;
  startVisualOffset: number;
  endBlock: number;
  endVisualOffset: number;
}

export interface BlockRangeEditResult {
  nextMarkdown: string;
  focusBlockIdx: number;
  focusCursorPos: number;
  deletedText: string;
}

/**
 * Delete (or replace) any single-block or multi-block rendered selection cleanly,
 * returning the updated full Markdown document and the exact block + cursor position to focus.
 */
export function replaceRenderedSelection(
  blocks: MarkdownBlock[],
  sel: RenderedSelectionRange,
  replacement = ''
): BlockRangeEditResult {
  if (blocks.length === 0) {
    return {
      nextMarkdown: replacement,
      focusBlockIdx: 0,
      focusCursorPos: replacement.length,
      deletedText: '',
    };
  }

  let sBlock = Math.max(0, Math.min(blocks.length - 1, sel.startBlock));
  let eBlock = Math.max(0, Math.min(blocks.length - 1, sel.endBlock));
  let sVis = Math.max(0, sel.startVisualOffset);
  let eVis = Math.max(0, sel.endVisualOffset);

  if (sBlock > eBlock || (sBlock === eBlock && sVis > eVis)) {
    [sBlock, eBlock] = [eBlock, sBlock];
    [sVis, eVis] = [eVis, sVis];
  }

  const parts = blocks.map((b) => b.text);
  const startMeta = parseBlockMeta(blocks[sBlock]);
  const endMeta = parseBlockMeta(blocks[eBlock]);

  if (sBlock === eBlock) {
    if (startMeta.kind === 'hr') {
      parts[sBlock] = replacement;
      return {
        nextMarkdown: parts.join('\n'),
        focusBlockIdx: sBlock,
        focusCursorPos: replacement.length,
        deletedText: blocks[sBlock].text,
      };
    }
    const rawStart = mapVisualOffsetToRawOffset(startMeta.inner, sVis, {
      side: 'selection-start',
    });
    const rawEnd = mapVisualOffsetToRawOffset(startMeta.inner, eVis, {
      side: 'selection-end',
    });
    const deletedText = startMeta.inner.slice(rawStart, rawEnd);
    const nextInner =
      startMeta.inner.slice(0, rawStart) + replacement + startMeta.inner.slice(rawEnd);
    parts[sBlock] = composeBlockMarkdown(startMeta, nextInner);
    return {
      nextMarkdown: parts.join('\n'),
      focusBlockIdx: sBlock,
      focusCursorPos: rawStart + replacement.length,
      deletedText,
    };
  }

  // Multi-block selection
  const rawStart =
    startMeta.kind === 'hr' || startMeta.kind === 'empty'
      ? 0
      : mapVisualOffsetToRawOffset(startMeta.inner, sVis, { side: 'selection-start' });
  const rawEnd =
    endMeta.kind === 'hr' || endMeta.kind === 'empty'
      ? endMeta.inner.length
      : mapVisualOffsetToRawOffset(endMeta.inner, eVis, { side: 'selection-end' });

  const startPrefix = startMeta.kind === 'hr' ? '' : startMeta.inner.slice(0, rawStart);
  const endSuffix = endMeta.kind === 'hr' ? '' : endMeta.inner.slice(rawEnd);
  const deletedChunks: string[] = [
    startMeta.kind === 'hr' ? blocks[sBlock].text : startMeta.inner.slice(rawStart),
  ];
  for (let i = sBlock + 1; i < eBlock; i++) {
    deletedChunks.push(blocks[i].text);
  }
  deletedChunks.push(endMeta.kind === 'hr' ? blocks[eBlock].text : endMeta.inner.slice(0, rawEnd));

  const mergedInner = startPrefix + replacement + endSuffix;
  const wholeStartWiped = sVis === 0 && startPrefix === '' && endSuffix === '' && replacement === '';
  const mergedLine =
    wholeStartWiped || startMeta.kind === 'hr'
      ? mergedInner
      : composeBlockMarkdown(startMeta, mergedInner);

  parts.splice(sBlock, eBlock - sBlock + 1, mergedLine);

  return {
    nextMarkdown: parts.join('\n'),
    focusBlockIdx: sBlock,
    focusCursorPos: startPrefix.length + replacement.length,
    deletedText: deletedChunks.join('\n'),
  };
}

/**
 * Exact DOM character-offset hit-test inside a rendered block's text container.
 * Uses `Range.getClientRects()` per character so clicking anywhere in the middle of a line
 * (including headings, lists, checkboxes, inline bold/code/links, or wrapped lines) always
 * places the caret at the exact clicked character — never jumping to the end!
 */
export function getRenderedOffsetAtPoint(
  textRoot: HTMLElement | null,
  clientX: number,
  clientY: number
): number {
  if (!textRoot || typeof document === 'undefined') return 0;

  const textNodes: Text[] = [];
  const walker = document.createTreeWalker(textRoot, NodeFilter.SHOW_TEXT);
  let cur: Node | null;
  while ((cur = walker.nextNode())) {
    if (cur instanceof Text && cur.data.length > 0) {
      textNodes.push(cur);
    }
  }
  if (textNodes.length === 0) return 0;

  // Build cumulative character offsets for each text node
  const nodeOffsets: number[] = [];
  let totalLen = 0;
  for (const tn of textNodes) {
    nodeOffsets.push(totalLen);
    totalLen += tn.data.length;
  }

  // Fast path: check browser caretRangeFromPoint / caretPositionFromPoint ONLY if it landed
  // directly on a Text node inside textRoot and its bounding rect is actually close to the click.
  const docAny = document as Document & {
    caretRangeFromPoint?: (x: number, y: number) => Range | null;
    caretPositionFromPoint?: (x: number, y: number) => { offsetNode: Node; offset: number } | null;
  };
  let directNode: Node | null = null;
  let directOffset = 0;
  if (docAny.caretRangeFromPoint) {
    const r = docAny.caretRangeFromPoint(clientX, clientY);
    if (r) {
      directNode = r.startContainer;
      directOffset = r.startOffset;
    }
  } else if (docAny.caretPositionFromPoint) {
    const p = docAny.caretPositionFromPoint(clientX, clientY);
    if (p) {
      directNode = p.offsetNode;
      directOffset = p.offset;
    }
  }

  if (directNode instanceof Text && textRoot.contains(directNode)) {
    const nodeIdx = textNodes.indexOf(directNode);
    if (nodeIdx >= 0) {
      const clampedOff = Math.max(0, Math.min(directNode.data.length, directOffset));
      // Verify the clicked point is actually within or near this character's line rect
      try {
        const probe = document.createRange();
        const checkIdx = Math.min(clampedOff, Math.max(0, directNode.data.length - 1));
        probe.setStart(directNode, checkIdx);
        probe.setEnd(directNode, Math.min(directNode.data.length, checkIdx + 1));
        const rect = probe.getBoundingClientRect();
        if (
          rect.height > 0 &&
          clientY >= rect.top - 8 &&
          clientY <= rect.bottom + 8 &&
          clientX >= rect.left - 24 &&
          clientX <= rect.right + 24
        ) {
          return nodeOffsets[nodeIdx] + clampedOff;
        }
      } catch {
        // fall through to exact rect scan
      }
    }
  }

  // Exact Range.getClientRects() fallback: handles clicks on padding, element borders,
  // slightly above/below text, wrapped multi-line blocks, and WebKitGTK element-node quirks.
  const range = document.createRange();
  let bestOffset = totalLen;
  let bestVertDist = Infinity;
  let bestHorizDist = Infinity;

  for (let ni = 0; ni < textNodes.length; ni++) {
    const tn = textNodes[ni];
    const baseOff = nodeOffsets[ni];
    const len = tn.data.length;

    // Coarse filter by whole-node rect list so long nodes outside the clicked vertical line skip fast
    range.selectNodeContents(tn);
    const nodeRects = Array.from(range.getClientRects());
    if (nodeRects.length === 0) continue;
    let nodeMinVert = Infinity;
    for (const nr of nodeRects) {
      const vd =
        clientY < nr.top ? nr.top - clientY : clientY > nr.bottom ? clientY - nr.bottom : 0;
      if (vd < nodeMinVert) nodeMinVert = vd;
    }
    if (nodeMinVert > bestVertDist + 4) continue;

    for (let ci = 0; ci < len; ci++) {
      range.setStart(tn, ci);
      range.setEnd(tn, ci + 1);
      const rect = range.getBoundingClientRect();
      if (rect.width === 0 && rect.height === 0) continue;

      const vd =
        clientY < rect.top
          ? rect.top - clientY
          : clientY > rect.bottom
            ? clientY - rect.bottom
            : 0;

      // Distance to the left edge (before char) vs right edge (after char)
      const distLeft = Math.abs(clientX - rect.left);
      const distRight = Math.abs(clientX - rect.right);
      const midX = (rect.left + rect.right) / 2;
      const pickAfter = clientX >= midX;
      const candidateOffset = baseOff + ci + (pickAfter ? 1 : 0);
      const hd =
        clientX >= rect.left && clientX <= rect.right
          ? 0
          : Math.min(distLeft, distRight);

      if (vd < bestVertDist - 1 || (Math.abs(vd - bestVertDist) <= 1 && hd < bestHorizDist)) {
        bestVertDist = vd;
        bestHorizDist = hd;
        bestOffset = candidateOffset;
      }
    }
  }

  return bestOffset;
}

/**
 * Compute the 0-based visible text offset of a DOM `(container, offset)` point inside `textRoot`.
 */
export function getVisibleOffsetInsideRoot(
  textRoot: HTMLElement,
  container: Node,
  offset: number
): number {
  if (!textRoot.contains(container)) {
    // Compare document position: before textRoot -> 0, after textRoot -> full visible length
    const pos = textRoot.compareDocumentPosition(container);
    if (pos & Node.DOCUMENT_POSITION_PRECEDING) return 0;
    return textRoot.textContent?.length ?? 0;
  }
  try {
    const r = document.createRange();
    r.selectNodeContents(textRoot);
    r.setEnd(container, offset);
    return r.toString().length;
  } catch {
    return textRoot.textContent?.length ?? 0;
  }
}

/**
 * Extract exact `(startBlock, startVisualOffset, endBlock, endVisualOffset)` from a live browser
 * `Selection` inside a rendered Obsidian document root whose block rows carry
 * `[data-block-row-idx]` and text containers carry `[data-text-root]`.
 */
export function extractSelectionBlockRange(
  docRoot: HTMLElement,
  sel: Selection
): RenderedSelectionRange | null {
  if (!sel || sel.rangeCount === 0 || sel.isCollapsed) return null;
  const range = sel.getRangeAt(0);
  if (!docRoot.contains(range.commonAncestorContainer) && !range.intersectsNode(docRoot)) {
    return null;
  }

  const rows = Array.from(docRoot.querySelectorAll<HTMLElement>('[data-block-row-idx]'));
  const hitRows: Array<{ idx: number; rowEl: HTMLElement; textRoot: HTMLElement }> = [];

  for (const rowEl of rows) {
    const idx = Number(rowEl.dataset.blockRowIdx);
    if (!Number.isFinite(idx)) continue;
    try {
      if (!range.intersectsNode(rowEl)) continue;
    } catch {
      continue;
    }
    const textRoot =
      rowEl.querySelector<HTMLElement>('[data-text-root]') ??
      rowEl.querySelector<HTMLElement>('.ae-ed-rendered') ??
      rowEl;
    hitRows.push({ idx, rowEl, textRoot });
  }

  if (hitRows.length === 0) return null;

  // Exclude trailing row when the selection ends cleanly at offset 0 of that row (after starting earlier)
  if (hitRows.length > 1) {
    const last = hitRows[hitRows.length - 1];
    if (
      last.rowEl.contains(range.endContainer) &&
      getVisibleOffsetInsideRoot(last.textRoot, range.endContainer, range.endOffset) === 0
    ) {
      hitRows.pop();
    }
  }

  const first = hitRows[0];
  const last = hitRows[hitRows.length - 1];
  const startVisualOffset = getVisibleOffsetInsideRoot(
    first.textRoot,
    range.startContainer,
    range.startOffset
  );
  const endVisualOffset = getVisibleOffsetInsideRoot(
    last.textRoot,
    range.endContainer,
    range.endOffset
  );

  return {
    startBlock: first.idx,
    startVisualOffset,
    endBlock: last.idx,
    endVisualOffset,
  };
}
