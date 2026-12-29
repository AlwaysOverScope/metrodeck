/**
 * Pure, zero-dependency multi-page Vector PDF-1.4 exporter for MetroDeck Markdown notes (`.md`).
 *
 * Renders headings (H1-H6), paragraphs with rich inline formatting (**bold**, *italic*,
 * `code`, ~~strikethrough~~, [links](url)), bulleted/numbered lists, vector task checkboxes,
 * GFM tables (with column wrapping, header shading, zebra striping, and page-break header
 * repetition), blockquotes, horizontal rules, fenced code blocks, Mermaid diagrams (live 2x
 * SVG JPEG snapshots when mounted or formatted source card fallback), and inline Spatial Canvas
 * boards (` ```canvas ` / ` ```metrodeck-canvas `) into a standards-compliant multi-page `%PDF-1.4`.
 */

import {
  buildBoardSvgMarkup,
  parseBoardJsonForExport,
  rasterizeSvgElementToJpeg,
  rasterizeSvgMarkupToJpeg,
  sanitizePdfFilename,
  sanitizePdfText,
  type EmbeddedJpegImage,
} from './canvasPdfExport.ts';
import {
  detectMermaidDiagramKind,
  extractMermaidSvgDimensions,
  renderMermaidToSvg,
} from './mermaidRenderer.ts';
import {
  DEFAULT_EXPORT_THEME_PRESET,
  resolveMarkdownExportPalette,
  type ExportRgb,
  type ExportThemePresetId,
  type MarkdownExportPalette,
} from './exportThemes.ts';
import { saveExportedBytes, type SaveExportResult } from '../services/fileExport.ts';

export type MarkdownPdfExportResult = SaveExportResult;

export interface BuildMarkdownPdfOptions {
  title?: string;
  exportedAt?: string;
  theme?: 'light' | 'dark';
  preset?: ExportThemePresetId;
  /** Optional rasterized Mermaid diagram snapshots keyed by 0-based Mermaid fence index. */
  mermaidImages?: Record<number, EmbeddedJpegImage>;
  /** Optional rasterized inline canvas snapshots keyed by 0-based inline canvas fence index. */
  canvasImages?: Record<number, EmbeddedJpegImage>;
}

export type InlineStyle = 'normal' | 'bold' | 'italic' | 'code' | 'link' | 'strike';

export interface InlineSpan {
  text: string;
  style: InlineStyle;
}

export type MdBlock =
  | { type: 'heading'; level: number; text: string }
  | { type: 'paragraph'; text: string }
  | { type: 'hr' }
  | { type: 'page-break' }
  | { type: 'blockquote'; lines: string[] }
  | {
      type: 'list-item';
      kind: 'bullet' | 'ordered' | 'task';
      indent: number;
      marker?: string;
      checked?: boolean;
      text: string;
    }
  | { type: 'code'; lang: string; code: string }
  | { type: 'mermaid'; index: number; source: string }
  | { type: 'canvas'; index: number; source: string }
  | { type: 'table'; headers: string[]; rows: string[][] };

type Rgb = ExportRgb;

function fmt(n: number): string {
  if (!Number.isFinite(n)) return '0';
  const rounded = Math.round(n * 100) / 100;
  return Number.isInteger(rounded) ? String(rounded) : rounded.toFixed(2).replace(/0+$/, '').replace(/\.$/, '');
}

function rgbFill(c: Rgb): string {
  return `${fmt(c.r)} ${fmt(c.g)} ${fmt(c.b)} rg`;
}

function rgbStroke(c: Rgb): string {
  return `${fmt(c.r)} ${fmt(c.g)} ${fmt(c.b)} RG`;
}

function escapePdfLiteral(str: string): string {
  return str.replace(/\\/g, '\\\\').replace(/\(/g, '\\(').replace(/\)/g, '\\)');
}

function estimateCharWidth(ch: string, fontSize: number, style: InlineStyle): number {
  if (style === 'code') return fontSize * 0.6;
  const boldMul = style === 'bold' ? 1.06 : 1.0;
  let unit = 0.54;
  if ('iIl1!|.,:;\'"` '.includes(ch)) unit = 0.28;
  else if ('fjt()[]{}'.includes(ch)) unit = 0.35;
  else if ('mMwW@%'.includes(ch)) unit = 0.84;
  else if (ch >= 'A' && ch <= 'Z') unit = 0.66;
  return unit * fontSize * boldMul;
}

function estimateSpanWidth(text: string, fontSize: number, style: InlineStyle): number {
  let w = 0;
  for (let i = 0; i < text.length; i += 1) {
    w += estimateCharWidth(text[i], fontSize, style);
  }
  return w;
}

function fontForStyle(style: InlineStyle, baseBold = false): string {
  if (style === 'code') return '/F3';
  if (style === 'bold' || baseBold) return '/F2';
  if (style === 'italic') return '/F4';
  return '/F1';
}

/**
 * Strip YAML frontmatter (`---\n...\n---`) at the top of a Markdown file if present.
 */
function stripYamlFrontmatter(raw: string): string {
  const normalized = (raw ?? '').replace(/\r\n/g, '\n').replace(/\r/g, '\n');
  if (!normalized.startsWith('---\n')) return normalized;
  const endIdx = normalized.indexOf('\n---', 4);
  if (endIdx < 0) return normalized;
  const after = endIdx + 4;
  if (after < normalized.length && normalized[after] !== '\n') return normalized;
  return normalized.slice(after).replace(/^\n+/, '');
}

/**
 * Split a GFM table row into trimmed cells, respecting escaped `\|`.
 */
export function splitMarkdownTableRow(line: string): string[] {
  let trimmed = line.trim();
  if (trimmed.startsWith('|')) trimmed = trimmed.slice(1);
  if (trimmed.endsWith('|') && !trimmed.endsWith('\\|')) trimmed = trimmed.slice(0, -1);

  const cells: string[] = [];
  let cur = '';
  for (let i = 0; i < trimmed.length; i += 1) {
    if (trimmed[i] === '\\' && trimmed[i + 1] === '|') {
      cur += '|';
      i += 1;
    } else if (trimmed[i] === '|') {
      cells.push(cur.trim());
      cur = '';
    } else {
      cur += trimmed[i];
    }
  }
  cells.push(cur.trim());
  return cells;
}

function isTableDelimiterLine(line: string): boolean {
  const trimmed = line.trim();
  if (!trimmed.includes('-')) return false;
  return /^\|?\s*:?-{3,}:?\s*(?:\|\s*:?-{3,}:?\s*)*\|?$/.test(trimmed);
}

function isPageBreakDirective(line: string): boolean {
  const t = line.trim();
  if (!t) return false;
  if (/^<!--\s*(?:page-?break|new-?page)\s*-->$/i.test(t)) return true;
  if (/^\\(?:pagebreak|newpage)\s*$/i.test(t)) return true;
  if (
    /^<div\s+[^>]*style\s*=\s*["'][^"']*(?:page-break-(?:after|before)\s*:\s*always|break-(?:after|before)\s*:\s*page)[^"']*["'][^>]*>\s*<\/div>$/i.test(
      t
    )
  ) {
    return true;
  }
  if (/^<(?:div|hr)\s+[^>]*class\s*=\s*["'][^"']*\bpage-?break\b[^"']*["'][^>]*\/?>(?:\s*<\/div>)?$/i.test(t)) {
    return true;
  }
  return false;
}

/**
 * Parse a Markdown document into structured blocks for multi-page vector PDF typesetting.
 */
export function parseMarkdownBlocks(rawMarkdown: string): MdBlock[] {
  const text = stripYamlFrontmatter(rawMarkdown);
  const lines = text.split('\n');
  const blocks: MdBlock[] = [];
  let i = 0;
  let mermaidIdx = 0;
  let canvasIdx = 0;

  while (i < lines.length) {
    const line = lines[i];

    // Skip blank lines
    if (!line.trim()) {
      i += 1;
      continue;
    }

    // Fenced code / mermaid / inline canvas block
    const fenceMatch = line.match(/^\s*(`{3,}|~{3,})([^\n]*)$/);
    if (fenceMatch) {
      const fenceChar = fenceMatch[1][0];
      const fenceLen = fenceMatch[1].length;
      const lang = fenceMatch[2].trim().split(/\s+/)[0].toLowerCase();
      const bodyLines: string[] = [];
      i += 1;
      const closeRe = new RegExp(`^\\s*${fenceChar === '`' ? '`' : '~'}{${fenceLen},}\\s*$`);
      while (i < lines.length && !closeRe.test(lines[i])) {
        bodyLines.push(lines[i]);
        i += 1;
      }
      if (i < lines.length) i += 1; // consume closing fence
      const source = bodyLines.join('\n');
      if (lang === 'mermaid') {
        blocks.push({ type: 'mermaid', index: mermaidIdx, source });
        mermaidIdx += 1;
      } else if (lang === 'canvas' || lang === 'metrodeck-canvas') {
        blocks.push({ type: 'canvas', index: canvasIdx, source });
        canvasIdx += 1;
      } else {
        blocks.push({ type: 'code', lang, code: source });
      }
      continue;
    }

    // ATX Heading (# to ######)
    const headingMatch = line.match(/^\s*(#{1,6})\s+(.+?)\s*#*\s*$/);
    if (headingMatch) {
      blocks.push({
        type: 'heading',
        level: headingMatch[1].length,
        text: headingMatch[2].trim(),
      });
      i += 1;
      continue;
    }

    // Explicit page break directive (`<!-- pagebreak -->`, `\pagebreak`, `<div style="page-break-after: always"></div>`)
    if (isPageBreakDirective(line)) {
      blocks.push({ type: 'page-break' });
      i += 1;
      continue;
    }

    // Horizontal rule
    if (/^\s*(?:---+|\*\*\*+|___+)\s*$/.test(line)) {
      blocks.push({ type: 'hr' });
      i += 1;
      continue;
    }

    // GFM Table (header row with `|` followed by delimiter row)
    if (line.includes('|') && i + 1 < lines.length && isTableDelimiterLine(lines[i + 1])) {
      const headers = splitMarkdownTableRow(line);
      i += 2; // consume header + delimiter
      const rows: string[][] = [];
      while (i < lines.length && lines[i].trim() && lines[i].includes('|')) {
        const row = splitMarkdownTableRow(lines[i]);
        while (row.length < headers.length) row.push('');
        rows.push(row.slice(0, headers.length));
        i += 1;
      }
      if (headers.length > 0) {
        blocks.push({ type: 'table', headers, rows });
      }
      continue;
    }

    // Blockquote
    if (/^\s*>\s?/.test(line)) {
      const qLines: string[] = [];
      while (i < lines.length && /^\s*>\s?/.test(lines[i])) {
        qLines.push(lines[i].replace(/^\s*>\s?/, ''));
        i += 1;
      }
      blocks.push({ type: 'blockquote', lines: qLines });
      continue;
    }

    // Task checkbox list item
    const taskMatch = line.match(/^(\s*)[-*+]\s+\[([ xX])\]\s+(.*)$/);
    if (taskMatch) {
      blocks.push({
        type: 'list-item',
        kind: 'task',
        indent: Math.min(4, Math.floor(taskMatch[1].replace(/\t/g, '  ').length / 2)),
        checked: taskMatch[2].toLowerCase() === 'x',
        text: taskMatch[3].trim(),
      });
      i += 1;
      continue;
    }

    // Unordered list item
    const bulletMatch = line.match(/^(\s*)[-*+]\s+(.*)$/);
    if (bulletMatch) {
      blocks.push({
        type: 'list-item',
        kind: 'bullet',
        indent: Math.min(4, Math.floor(bulletMatch[1].replace(/\t/g, '  ').length / 2)),
        text: bulletMatch[2].trim(),
      });
      i += 1;
      continue;
    }

    // Ordered list item
    const orderedMatch = line.match(/^(\s*)(\d+)[.)]\s+(.*)$/);
    if (orderedMatch) {
      blocks.push({
        type: 'list-item',
        kind: 'ordered',
        indent: Math.min(4, Math.floor(orderedMatch[1].replace(/\t/g, '  ').length / 2)),
        marker: `${orderedMatch[2]}.`,
        text: orderedMatch[3].trim(),
      });
      i += 1;
      continue;
    }

    // Paragraph (merge consecutive plain lines until blank line or structural block)
    const paraLines: string[] = [line.trim()];
    i += 1;
    while (i < lines.length) {
      const next = lines[i];
      if (
        !next.trim() ||
        isPageBreakDirective(next) ||
        /^\s*(?:`{3,}|~{3,})/.test(next) ||
        /^\s*#{1,6}\s+/.test(next) ||
        /^\s*(?:---+|\*\*\*+|___+)\s*$/.test(next) ||
        /^\s*>\s?/.test(next) ||
        /^\s*[-*+]\s+/.test(next) ||
        /^\s*\d+[.)]\s+/.test(next) ||
        (next.includes('|') && i + 1 < lines.length && isTableDelimiterLine(lines[i + 1]))
      ) {
        break;
      }
      paraLines.push(next.trim());
      i += 1;
    }
    blocks.push({ type: 'paragraph', text: paraLines.join(' ') });
  }

  return blocks;
}

/**
 * Parse inline Markdown (`**bold**`, `*italic*`, `` `code` ``, `~~strike~~`, `[text](url)`,
 * `![alt](url)`) into styled spans ready for PDF rendering.
 */
export function parseInlineSpans(raw: string): InlineSpan[] {
  const input = sanitizePdfText(raw ?? '').replace(/\n+/g, ' ');
  const spans: InlineSpan[] = [];
  const tokenRe =
    /(`[^`]+`|\*\*[^*]+\*\*|__[^_]+__|~~[^~]+~~|\*[^*\n]+\*|_[^_\n]+_|!?\[[^\]]+\]\([^)]+\))/g;

  let lastIdx = 0;
  let match: RegExpExecArray | null;
  while ((match = tokenRe.exec(input)) !== null) {
    if (match.index > lastIdx) {
      spans.push({ text: input.slice(lastIdx, match.index), style: 'normal' });
    }
    const tok = match[0];
    if (tok.startsWith('`') && tok.endsWith('`')) {
      spans.push({ text: tok.slice(1, -1), style: 'code' });
    } else if (
      (tok.startsWith('**') && tok.endsWith('**')) ||
      (tok.startsWith('__') && tok.endsWith('__'))
    ) {
      spans.push({ text: tok.slice(2, -2), style: 'bold' });
    } else if (tok.startsWith('~~') && tok.endsWith('~~')) {
      spans.push({ text: tok.slice(2, -2), style: 'strike' });
    } else if (
      (tok.startsWith('*') && tok.endsWith('*')) ||
      (tok.startsWith('_') && tok.endsWith('_'))
    ) {
      spans.push({ text: tok.slice(1, -1), style: 'italic' });
    } else {
      const linkMatch = tok.match(/^!?\[([^\]]+)\]\(([^)]+)\)$/);
      if (linkMatch) {
        spans.push({ text: linkMatch[1], style: 'link' });
      } else {
        spans.push({ text: tok, style: 'normal' });
      }
    }
    lastIdx = match.index + tok.length;
  }
  if (lastIdx < input.length) {
    spans.push({ text: input.slice(lastIdx), style: 'normal' });
  }
  return spans.length > 0 ? spans : [{ text: '', style: 'normal' }];
}

interface WrappedSegment {
  text: string;
  style: InlineStyle;
  width: number;
}

type WrappedLine = WrappedSegment[];

/**
 * Wrap styled inline spans cleanly to `maxWidth` points, breaking overly long tokens by character.
 */
function wrapInlineSpans(
  spans: InlineSpan[],
  maxWidth: number,
  fontSize: number,
  baseBold = false
): WrappedLine[] {
  const safeMax = Math.max(fontSize * 3, maxWidth);
  const lines: WrappedLine[] = [];
  let currentLine: WrappedSegment[] = [];
  let currentWidth = 0;

  const pushNewLine = () => {
    // Trim trailing spaces on line end
    while (currentLine.length > 0 && currentLine[currentLine.length - 1].text.trim() === '') {
      currentLine.pop();
    }
    lines.push(currentLine);
    currentLine = [];
    currentWidth = 0;
  };

  for (const span of spans) {
    const effStyle: InlineStyle =
      baseBold && span.style === 'normal' ? 'bold' : span.style;
    const pieces = span.text.match(/\S+|\s+/g) ?? [];
    for (const piece of pieces) {
      const isSpace = /^\s+$/.test(piece);
      if (isSpace && currentLine.length === 0) continue; // drop leading spaces on wrapped line
      const codePad = effStyle === 'code' ? 4 : 0;
      const pieceWidth = estimateSpanWidth(piece, fontSize, effStyle) + codePad;

      if (!isSpace && currentWidth + pieceWidth > safeMax) {
        if (currentLine.length > 0) {
          pushNewLine();
        }
        if (pieceWidth > safeMax) {
          // Hard-wrap a very long word/URL/code token
          let chunk = '';
          let chunkW = 0;
          for (let c = 0; c < piece.length; c += 1) {
            const ch = piece[c];
            const chW = estimateCharWidth(ch, fontSize, effStyle);
            if (chunk && chunkW + chW + codePad > safeMax) {
              currentLine.push({ text: chunk, style: effStyle, width: chunkW + codePad });
              pushNewLine();
              chunk = ch;
              chunkW = chW;
            } else {
              chunk += ch;
              chunkW += chW;
            }
          }
          if (chunk) {
            currentLine.push({ text: chunk, style: effStyle, width: chunkW + codePad });
            currentWidth = chunkW + codePad;
          }
          continue;
        }
      }

      const prev = currentLine[currentLine.length - 1];
      if (prev && prev.style === effStyle && effStyle !== 'code') {
        prev.text += piece;
        prev.width += pieceWidth;
      } else {
        currentLine.push({ text: piece, style: effStyle, width: pieceWidth });
      }
      currentWidth += pieceWidth;
    }
  }

  if (currentLine.length > 0 || lines.length === 0) {
    lines.push(currentLine);
  }
  return lines;
}

function wrapMonoLine(raw: string, maxWidth: number, fontSize: number): string[] {
  const safe = sanitizePdfText(raw).replace(/\n/g, ' ');
  const charW = fontSize * 0.6;
  const maxChars = Math.max(12, Math.floor(maxWidth / charW));
  if (safe.length <= maxChars) return [safe];
  const out: string[] = [];
  for (let i = 0; i < safe.length; i += maxChars) {
    out.push(safe.slice(i, i + maxChars));
  }
  return out;
}

function pdfRoundedRectPath(x: number, y: number, w: number, h: number, r: number): string {
  const radius = Math.max(0, Math.min(r, Math.abs(w) / 2, Math.abs(h) / 2));
  const k = 0.55228475 * radius;
  const x0 = x;
  const y0 = y;
  const x1 = x + w;
  const y1 = y + h;
  return [
    `${fmt(x0 + radius)} ${fmt(y0)} m`,
    `${fmt(x1 - radius)} ${fmt(y0)} l`,
    `${fmt(x1 - radius + k)} ${fmt(y0)} ${fmt(x1)} ${fmt(y0 + radius - k)} ${fmt(x1)} ${fmt(y0 + radius)} c`,
    `${fmt(x1)} ${fmt(y1 - radius)} l`,
    `${fmt(x1)} ${fmt(y1 - radius + k)} ${fmt(x1 - radius + k)} ${fmt(y1)} ${fmt(x1 - radius)} ${fmt(y1)} c`,
    `${fmt(x0 + radius)} ${fmt(y1)} l`,
    `${fmt(x0 + radius - k)} ${fmt(y1)} ${fmt(x0)} ${fmt(y1 - radius + k)} ${fmt(x0)} ${fmt(y1 - radius)} c`,
    `${fmt(x0)} ${fmt(y0 + radius)} l`,
    `${fmt(x0)} ${fmt(y0 + radius - k)} ${fmt(x0 + radius - k)} ${fmt(y0)} ${fmt(x0 + radius)} ${fmt(y0)} c`,
    'h',
  ].join('\n');
}

interface PdfPageBuilder {
  ops: string[];
  usedImages: Set<string>;
}

/**
 * Multi-page layout & vector drawing context for US Letter (612 x 792 pt).
 */
class MarkdownPdfLayouter {
  readonly pageW = 612;
  readonly pageH = 792;
  readonly marginX = 54;
  readonly marginTop = 58;
  readonly marginBottom = 52;
  readonly contentW = 612 - 54 * 2; // 504 pt

  readonly pages: PdfPageBuilder[] = [];
  readonly xObjects: Array<{ name: string; image: EmbeddedJpegImage }> = [];
  /** Current cursor measured downward from top of page (in points). */
  cursorY = 58;

  private readonly title: string;
  private readonly exportedAt: string;
  private readonly palette: MarkdownExportPalette;

  constructor(title: string, exportedAt: string, palette: MarkdownExportPalette) {
    this.title = sanitizePdfText(title || 'Untitled Note');
    this.exportedAt = sanitizePdfText(exportedAt);
    this.palette = palette;
    this.startNewPage(true);
  }

  get currentPage(): PdfPageBuilder {
    return this.pages[this.pages.length - 1];
  }

  get maxY(): number {
    return this.pageH - this.marginBottom;
  }

  get usableH(): number {
    return this.maxY - this.marginTop;
  }

  /** Convert top-down Y (from page top) into PDF bottom-up Y. */
  pdfY(topDownY: number): number {
    return this.pageH - topDownY;
  }

  emit(op: string): void {
    this.currentPage.ops.push(op);
  }

  registerImage(image: EmbeddedJpegImage): string {
    const name = `Im${this.xObjects.length}`;
    this.xObjects.push({ name, image });
    return name;
  }

  startNewPage(isFirst = false): void {
    this.pages.push({ ops: [], usedImages: new Set() });
    // White page canvas
    this.emit(`${rgbFill(this.palette.pageBg)} 0 0 ${fmt(this.pageW)} ${fmt(this.pageH)} re f`);
    if (isFirst) {
      this.cursorY = this.marginTop;
    } else {
      // Subtle running header on pages 2+
      const headerY = 34;
      this.emit(
        `BT /F1 8 Tf ${rgbFill(this.palette.textSubtle)} 1 0 0 1 ${fmt(this.marginX)} ${fmt(this.pdfY(headerY))} Tm (${escapePdfLiteral(this.title)}) Tj ET`
      );
      this.emit(
        `${rgbStroke(this.palette.borderLight)} 0.6 w ${fmt(this.marginX)} ${fmt(this.pdfY(headerY + 6))} m ${fmt(this.pageW - this.marginX)} ${fmt(this.pdfY(headerY + 6))} l S`
      );
      this.cursorY = this.marginTop;
    }
  }

  ensureSpace(heightNeeded: number): void {
    if (this.cursorY + heightNeeded > this.maxY && this.cursorY > this.marginTop + 4) {
      this.startNewPage(false);
    }
  }

  /** Explicit page break: starts a fresh page only if content already exists on the current page. */
  pageBreak(): void {
    if (this.cursorY > this.marginTop + 4) {
      this.startNewPage(false);
    }
  }

  private estimateHeadingHeight(level: number, text: string): {
    fs: number;
    lineH: number;
    topSpace: number;
    lines: WrappedLine[];
    totalH: number;
  } {
    const sizes = [17, 14.5, 12.5, 11, 10.5, 10];
    const fs = sizes[Math.min(5, Math.max(0, level - 1))];
    const lineH = fs * 1.32;
    const topSpace = level <= 2 ? 14 : 10;
    const spans = parseInlineSpans(text);
    const lines = wrapInlineSpans(spans, this.contentW, fs, true);
    const totalH = topSpace + lines.length * lineH + (level <= 2 ? 9 : 4);
    return { fs, lineH, topSpace, lines, totalH };
  }

  private estimateDiagramCardHeight(image: EmbeddedJpegImage | undefined, fallbackText: string): number {
    const headerH = 22;
    const pad = 10;
    if (image && image.width > 0 && image.height > 0) {
      const maxImgW = this.contentW - pad * 2;
      const maxImgH = 340;
      const scale = Math.min(maxImgW / image.width, maxImgH / image.height, 1);
      const drawH = Math.max(50, image.height * scale);
      return headerH + drawH + pad * 2 + 8;
    }
    const rawLines = (fallbackText ?? '').replace(/\r\n/g, '\n').split('\n');
    const approxLines = Math.min(6, Math.max(1, rawLines.length));
    return 14 + 18 + approxLines * 12.2 + 8;
  }

  /**
   * Estimate the minimum height that must remain attached to a preceding heading so headings
   * are never orphaned at the bottom of a page while their paragraph/table/code/diagram starts
   * on the next page.
   */
  estimateMinFollowHeight(
    blocks: readonly MdBlock[],
    nextIdx: number,
    opts: Pick<BuildMarkdownPdfOptions, 'mermaidImages' | 'canvasImages'>,
    depth = 0
  ): number {
    if (nextIdx >= blocks.length || depth > 2) return 36;
    const next = blocks[nextIdx];
    switch (next.type) {
      case 'page-break':
        return 0;
      case 'hr':
        return 24;
      case 'heading': {
        const h = this.estimateHeadingHeight(next.level, next.text);
        const childFollow = this.estimateMinFollowHeight(blocks, nextIdx + 1, opts, depth + 1);
        return Math.min(this.usableH * 0.75, h.totalH + childFollow);
      }
      case 'paragraph': {
        const lines = wrapInlineSpans(parseInlineSpans(next.text), this.contentW, 10);
        const keepLines = lines.length <= 3 ? lines.length : 2;
        return Math.max(30, keepLines * 14.8 + 7);
      }
      case 'list-item': {
        const indentPx = 14 + next.indent * 16;
        const availW = Math.max(120, this.contentW - indentPx);
        const lines = wrapInlineSpans(parseInlineSpans(next.text), availW, 10);
        const keepLines = lines.length <= 3 ? lines.length : 2;
        return Math.max(30, keepLines * 14.5 + 3);
      }
      case 'blockquote': {
        const approxLines = Math.min(4, Math.max(1, next.lines.length));
        return Math.min(140, approxLines * 14 + 24);
      }
      case 'code': {
        const rawLines = (next.code ?? '').replace(/\r\n/g, '\n').split('\n');
        const headerH = next.lang ? 14 : 0;
        const totalEst = headerH + 18 + Math.max(1, rawLines.length) * 12.2 + 8;
        if (totalEst <= this.usableH * 0.55) return totalEst;
        return Math.min(140, headerH + 18 + Math.min(4, rawLines.length) * 12.2 + 8);
      }
      case 'table': {
        // Keep heading with table header + at least first 1-2 rows (or whole compact table)
        const approxRowH = 24;
        const totalEst = (1 + next.rows.length) * approxRowH + 10;
        if (totalEst <= this.usableH * 0.45) return totalEst;
        return Math.min(160, (1 + Math.min(2, next.rows.length)) * approxRowH + 10);
      }
      case 'mermaid':
        return Math.min(
          this.usableH * 0.85,
          this.estimateDiagramCardHeight(opts.mermaidImages?.[next.index], next.source)
        );
      case 'canvas':
        return Math.min(
          this.usableH * 0.85,
          this.estimateDiagramCardHeight(opts.canvasImages?.[next.index], next.source)
        );
    }
  }

  drawDocumentTitleBanner(): void {
    const titleFs = 20;
    const titleSpans: InlineSpan[] = [{ text: this.title, style: 'bold' }];
    const titleLines = wrapInlineSpans(titleSpans, this.contentW, titleFs, true);
    const lineH = titleFs * 1.25;
    for (const line of titleLines) {
      this.drawWrappedLine(line, this.marginX, this.cursorY + titleFs * 0.85, titleFs, this.palette.textPrimary, true);
      this.cursorY += lineH;
    }
    // Metadata subtitle
    this.cursorY += 2;
    const metaText = `Exported ${this.exportedAt} * MetroDeck`;
    this.emit(
      `BT /F4 8.5 Tf ${rgbFill(this.palette.textMuted)} 1 0 0 1 ${fmt(this.marginX)} ${fmt(this.pdfY(this.cursorY + 8))} Tm (${escapePdfLiteral(metaText)}) Tj ET`
    );
    this.cursorY += 16;
    this.emit(
      `${rgbStroke(this.palette.border)} 0.9 w ${fmt(this.marginX)} ${fmt(this.pdfY(this.cursorY))} m ${fmt(this.pageW - this.marginX)} ${fmt(this.pdfY(this.cursorY))} l S`
    );
    this.cursorY += 16;
  }

  drawWrappedLine(
    line: WrappedLine,
    startX: number,
    baselineTopDownY: number,
    fontSize: number,
    defaultColor: Rgb,
    baseBold = false
  ): void {
    let x = startX;
    const py = this.pdfY(baselineTopDownY);
    for (const seg of line) {
      if (!seg.text) continue;
      if (seg.style === 'code') {
        const pillH = fontSize * 1.22;
        const pillY = py - fontSize * 0.24;
        this.emit(
          `q ${rgbFill(this.palette.codePillBg)} ${pdfRoundedRectPath(x, pillY, seg.width, pillH, 2.5)} f Q`
        );
        this.emit(
          `BT /F3 ${fmt(fontSize * 0.92)} Tf ${rgbFill(this.palette.codeText)} 1 0 0 1 ${fmt(x + 2)} ${fmt(py)} Tm (${escapePdfLiteral(seg.text)}) Tj ET`
        );
      } else {
        const font = fontForStyle(seg.style, baseBold);
        const color =
          seg.style === 'link'
            ? this.palette.link
            : seg.style === 'strike'
              ? this.palette.textMuted
              : defaultColor;
        this.emit(
          `BT ${font} ${fmt(fontSize)} Tf ${rgbFill(color)} 1 0 0 1 ${fmt(x)} ${fmt(py)} Tm (${escapePdfLiteral(seg.text)}) Tj ET`
        );
        if (seg.style === 'strike') {
          const strikeY = py + fontSize * 0.3;
          this.emit(
            `${rgbStroke(this.palette.textMuted)} 0.7 w ${fmt(x)} ${fmt(strikeY)} m ${fmt(x + seg.width)} ${fmt(strikeY)} l S`
          );
        } else if (seg.style === 'link') {
          const ulY = py - 1.5;
          this.emit(
            `${rgbStroke(this.palette.link)} 0.5 w ${fmt(x)} ${fmt(ulY)} m ${fmt(x + seg.width)} ${fmt(ulY)} l S`
          );
        }
      }
      x += seg.width;
    }
  }

  drawHeading(level: number, text: string, keepWithNextH = 36): void {
    const { fs, lineH, topSpace, lines, totalH } = this.estimateHeadingHeight(level, text);
    // For major H1 chapter headings appearing past ~65% down a populated page, start a clean page
    if (level === 1 && this.cursorY > this.marginTop + this.usableH * 0.65) {
      this.startNewPage(false);
    } else {
      // Keep heading attached to its following block (capped so an oversized block doesn't loop)
      const needed = Math.min(this.usableH - 8, totalH + Math.max(0, keepWithNextH));
      this.ensureSpace(needed);
    }
    if (this.cursorY > this.marginTop + 4) {
      this.cursorY += topSpace;
    }
    for (const line of lines) {
      this.drawWrappedLine(line, this.marginX, this.cursorY + fs * 0.85, fs, this.palette.textPrimary, true);
      this.cursorY += lineH;
    }
    if (level <= 2) {
      this.cursorY += 2;
      this.emit(
        `${rgbStroke(this.palette.borderLight)} 0.7 w ${fmt(this.marginX)} ${fmt(this.pdfY(this.cursorY))} m ${fmt(this.pageW - this.marginX)} ${fmt(this.pdfY(this.cursorY))} l S`
      );
      this.cursorY += 7;
    } else {
      this.cursorY += 4;
    }
  }

  drawParagraph(text: string): void {
    const fs = 10;
    const lineH = 14.8;
    const spans = parseInlineSpans(text);
    const lines = wrapInlineSpans(spans, this.contentW, fs);
    if (lines.length === 0) return;

    // Orphan/widow protection: keep short paragraphs (<=3 lines) together; otherwise require >=2 lines
    if (lines.length <= 3) {
      this.ensureSpace(lines.length * lineH);
    } else {
      this.ensureSpace(2 * lineH);
    }

    for (let idx = 0; idx < lines.length; idx += 1) {
      // Prevent a lone 1-line widow on the next page by pulling the last 2 lines together
      if (
        lines.length >= 4 &&
        idx === lines.length - 2 &&
        this.cursorY + 2 * lineH > this.maxY &&
        this.cursorY > this.marginTop + 4
      ) {
        this.startNewPage(false);
      } else {
        this.ensureSpace(lineH);
      }
      this.drawWrappedLine(lines[idx], this.marginX, this.cursorY + fs * 0.85, fs, this.palette.textBody);
      this.cursorY += lineH;
    }
    this.cursorY += 7;
  }

  drawHr(): void {
    // Never draw a dangling horizontal rule at the very top of a fresh page
    if (this.cursorY <= this.marginTop + 4) return;
    // If very little room remains below the rule, break cleanly to the next page instead of a bottom divider
    if (this.cursorY + 44 > this.maxY) {
      this.startNewPage(false);
      return;
    }
    this.cursorY += 8;
    this.emit(
      `${rgbStroke(this.palette.border)} 0.8 w ${fmt(this.marginX)} ${fmt(this.pdfY(this.cursorY))} m ${fmt(this.pageW - this.marginX)} ${fmt(this.pdfY(this.cursorY))} l S`
    );
    this.cursorY += 10;
  }

  drawListItem(block: Extract<MdBlock, { type: 'list-item' }>): void {
    const fs = 10;
    const lineH = 14.5;
    const indentPx = 14 + block.indent * 16;
    const textX = this.marginX + indentPx;
    const availW = Math.max(120, this.contentW - indentPx);
    const spans = parseInlineSpans(block.text);
    const lines = wrapInlineSpans(spans, availW, fs);

    // Keep short wrapped list items (<=3 lines) intact on one page; otherwise require >=2 lines
    if (lines.length <= 3) {
      this.ensureSpace(Math.max(1, lines.length) * lineH);
    } else {
      this.ensureSpace(2 * lineH);
    }

    // Draw bullet / number / vector checkbox on first line
    const firstBaseTopDown = this.cursorY + fs * 0.85;
    if (block.kind === 'task') {
      const boxSize = 8.5;
      const boxX = textX - 13;
      const boxBottomPdfY = this.pdfY(this.cursorY + 10.5);
      if (block.checked) {
        this.emit(
          `q ${rgbFill(this.palette.checkFill)} ${pdfRoundedRectPath(boxX, boxBottomPdfY, boxSize, boxSize, 2)} f Q`
        );
        // Crisp checkmark polyline
        this.emit(
          `q ${rgbStroke(this.palette.checkMark)} 1.25 w 1 J 1 j ${fmt(boxX + 2)} ${fmt(boxBottomPdfY + 4.2)} m ${fmt(boxX + 3.7)} ${fmt(boxBottomPdfY + 2.4)} l ${fmt(boxX + 6.7)} ${fmt(boxBottomPdfY + 6.2)} l S Q`
        );
      } else {
        this.emit(
          `q ${rgbFill(this.palette.pageBg)} ${rgbStroke(this.palette.checkStroke)} 0.9 w ${pdfRoundedRectPath(boxX, boxBottomPdfY, boxSize, boxSize, 2)} B Q`
        );
      }
    } else if (block.kind === 'ordered') {
      const marker = sanitizePdfText(block.marker || '1.');
      this.emit(
        `BT /F2 ${fmt(fs)} Tf ${rgbFill(this.palette.textMuted)} 1 0 0 1 ${fmt(textX - 14)} ${fmt(this.pdfY(firstBaseTopDown))} Tm (${escapePdfLiteral(marker)}) Tj ET`
      );
    } else {
      const cx = textX - 8;
      const cy = this.pdfY(this.cursorY + 6.8);
      const r = block.indent > 0 ? 1.7 : 2.1;
      const k = 0.55228475 * r;
      const circle = [
        `${fmt(cx + r)} ${fmt(cy)} m`,
        `${fmt(cx + r)} ${fmt(cy + k)} ${fmt(cx + k)} ${fmt(cy + r)} ${fmt(cx)} ${fmt(cy + r)} c`,
        `${fmt(cx - k)} ${fmt(cy + r)} ${fmt(cx - r)} ${fmt(cy + k)} ${fmt(cx - r)} ${fmt(cy)} c`,
        `${fmt(cx - r)} ${fmt(cy - k)} ${fmt(cx - k)} ${fmt(cy - r)} ${fmt(cx)} ${fmt(cy - r)} c`,
        `${fmt(cx + k)} ${fmt(cy - r)} ${fmt(cx + r)} ${fmt(cy - k)} ${fmt(cx + r)} ${fmt(cy)} c h`,
      ].join('\n');
      this.emit(`q ${rgbFill(this.palette.accent)} ${circle} f Q`);
    }

    for (let idx = 0; idx < lines.length; idx += 1) {
      if (idx > 0) this.ensureSpace(lineH);
      this.drawWrappedLine(
        lines[idx],
        textX,
        this.cursorY + fs * 0.85,
        fs,
        block.kind === 'task' && block.checked ? this.palette.textMuted : this.palette.textBody
      );
      this.cursorY += lineH;
    }
    this.cursorY += 3;
  }

  drawBlockquote(lines: string[]): void {
    const fs = 9.5;
    const lineH = 14;
    const padX = 12;
    const padY = 8;
    const availW = this.contentW - padX * 2 - 4;
    const wrapped: WrappedLine[] = [];
    for (const qLine of lines) {
      if (!qLine.trim()) {
        wrapped.push([]);
      } else {
        const spans = parseInlineSpans(qLine).map((s) =>
          s.style === 'normal' ? { ...s, style: 'italic' as const } : s
        );
        wrapped.push(...wrapInlineSpans(spans, availW, fs));
      }
    }
    const blockH = Math.max(lineH, wrapped.length * lineH) + padY * 2;
    if (blockH <= this.maxY - this.marginTop) {
      this.ensureSpace(blockH + 6);
      const topY = this.cursorY;
      const bottomPdfY = this.pdfY(topY + blockH);
      this.emit(
        `q ${rgbFill(this.palette.quoteBg)} ${pdfRoundedRectPath(this.marginX, bottomPdfY, this.contentW, blockH, 4)} f Q`
      );
      this.emit(
        `q ${rgbFill(this.palette.quoteBar)} ${fmt(this.marginX)} ${fmt(bottomPdfY)} 3 ${fmt(blockH)} re f Q`
      );
      let y = topY + padY;
      for (const line of wrapped) {
        if (line.length > 0) {
          this.drawWrappedLine(line, this.marginX + padX + 2, y + fs * 0.85, fs, this.palette.textMuted);
        }
        y += lineH;
      }
      this.cursorY = topY + blockH + 8;
      return;
    }

    // Very tall blockquote: stream line-by-line across pages
    for (const line of wrapped) {
      this.ensureSpace(lineH + 2);
      const bottomPdfY = this.pdfY(this.cursorY + lineH);
      this.emit(
        `q ${rgbFill(this.palette.quoteBar)} ${fmt(this.marginX)} ${fmt(bottomPdfY)} 3 ${fmt(lineH)} re f Q`
      );
      if (line.length > 0) {
        this.drawWrappedLine(line, this.marginX + padX + 2, this.cursorY + fs * 0.85, fs, this.palette.textMuted);
      }
      this.cursorY += lineH;
    }
    this.cursorY += 8;
  }

  drawCodeBlock(lang: string, code: string): void {
    const fs = 8.5;
    const lineH = 12.2;
    const padX = 11;
    const padY = 9;
    const headerH = lang ? 14 : 0;
    const availW = this.contentW - padX * 2;

    const rawLines = (code ?? '').replace(/\r\n/g, '\n').replace(/\r/g, '\n').split('\n');
    const wrappedLines: string[] = [];
    for (const rl of rawLines) {
      wrappedLines.push(...wrapMonoLine(rl, availW, fs));
    }

    // Keep compact code blocks (<=72% of page height) intact on a single page
    const totalBoxH = headerH + padY * 2 + Math.max(1, wrappedLines.length) * lineH;
    if (totalBoxH <= this.usableH * 0.72) {
      this.ensureSpace(totalBoxH + 4);
    }

    // Render in page-sized chunks so multi-page code listings never overflow a page
    let idx = 0;
    let firstChunk = true;
    while (idx < wrappedLines.length || firstChunk) {
      const chunkHeaderH = firstChunk ? headerH : 0;
      const linesLeft = Math.max(1, wrappedLines.length - idx);
      const minLinesHere = Math.min(3, linesLeft);
      const minChunkH = chunkHeaderH + padY * 2 + minLinesHere * lineH;
      this.ensureSpace(minChunkH);
      const remaining = this.maxY - this.cursorY;
      let maxLinesHere = Math.max(
        1,
        Math.floor((remaining - chunkHeaderH - padY * 2) / lineH)
      );
      // Avoid leaving a 1-line widow chunk on the following page when splitting long code blocks
      if (idx + maxLinesHere < wrappedLines.length && wrappedLines.length - (idx + maxLinesHere) === 1 && maxLinesHere >= 3) {
        maxLinesHere -= 1;
      }
      const slice = wrappedLines.slice(idx, idx + maxLinesHere);
      const boxH = chunkHeaderH + padY * 2 + Math.max(1, slice.length) * lineH;
      const topY = this.cursorY;
      const bottomPdfY = this.pdfY(topY + boxH);

      this.emit(
        `q ${rgbFill(this.palette.codeBg)} ${rgbStroke(this.palette.borderLight)} 0.8 w ${pdfRoundedRectPath(this.marginX, bottomPdfY, this.contentW, boxH, 5)} B Q`
      );

      let y = topY + padY;
      if (firstChunk && lang) {
        const badge = sanitizePdfText(lang.toUpperCase());
        this.emit(
          `BT /F2 7.5 Tf ${rgbFill(this.palette.textMuted)} 1 0 0 1 ${fmt(this.marginX + padX)} ${fmt(this.pdfY(y + 7))} Tm (${escapePdfLiteral(badge)}) Tj ET`
        );
        y += headerH;
      }

      for (const cl of slice) {
        this.emit(
          `BT /F3 ${fmt(fs)} Tf ${rgbFill(this.palette.codeText)} 1 0 0 1 ${fmt(this.marginX + padX)} ${fmt(this.pdfY(y + fs * 0.85))} Tm (${escapePdfLiteral(cl)}) Tj ET`
        );
        y += lineH;
      }

      this.cursorY = topY + boxH + 8;
      idx += slice.length;
      firstChunk = false;
      if (idx < wrappedLines.length) {
        this.startNewPage(false);
      }
    }
  }

  drawTable(headers: string[], rows: string[][]): void {
    const colCount = Math.max(1, headers.length);
    const fs = 8.5;
    const lineH = 12;
    const cellPadX = 7;
    const cellPadY = 5;

    // Compute proportional column widths based on average text length
    const weights = new Array<number>(colCount).fill(1);
    for (let c = 0; c < colCount; c += 1) {
      let maxLen = Math.max(6, (headers[c] || '').length);
      let sumLen = maxLen;
      for (const r of rows) {
        const len = (r[c] || '').length;
        maxLen = Math.max(maxLen, len);
        sumLen += len;
      }
      const avg = sumLen / (rows.length + 1);
      weights[c] = Math.max(8, Math.min(54, avg * 0.7 + maxLen * 0.3));
    }
    const weightSum = weights.reduce((a, b) => a + b, 0);
    const minColW = Math.min(54, this.contentW / colCount);
    const colWidths = weights.map((w) => Math.max(minColW, (w / weightSum) * this.contentW));
    const widthTotal = colWidths.reduce((a, b) => a + b, 0);
    for (let c = 0; c < colCount; c += 1) {
      colWidths[c] = (colWidths[c] / widthTotal) * this.contentW;
    }

    const measureRow = (cells: string[], isHeader: boolean) => {
      const wrappedCells = cells.map((cell, c) =>
        wrapInlineSpans(parseInlineSpans(cell || ''), Math.max(24, colWidths[c] - cellPadX * 2), fs, isHeader)
      );
      const maxLines = Math.max(1, ...wrappedCells.map((w) => w.length));
      const rowH = maxLines * lineH + cellPadY * 2;
      return { wrappedCells, rowH };
    };

    const headerMeasured = measureRow(headers, true);
    const drawRow = (
      measured: { wrappedCells: WrappedLine[][]; rowH: number },
      bg: Rgb | null,
      isHeader: boolean
    ) => {
      const topY = this.cursorY;
      const bottomPdfY = this.pdfY(topY + measured.rowH);
      if (bg) {
        this.emit(
          `q ${rgbFill(bg)} ${fmt(this.marginX)} ${fmt(bottomPdfY)} ${fmt(this.contentW)} ${fmt(measured.rowH)} re f Q`
        );
      }
      // Outer row border + vertical cell dividers
      this.emit(
        `q ${rgbStroke(this.palette.border)} 0.6 w ${fmt(this.marginX)} ${fmt(bottomPdfY)} ${fmt(this.contentW)} ${fmt(measured.rowH)} re S Q`
      );
      let colX = this.marginX;
      for (let c = 0; c < colCount; c += 1) {
        if (c > 0) {
          this.emit(
            `${rgbStroke(this.palette.borderLight)} 0.5 w ${fmt(colX)} ${fmt(bottomPdfY)} m ${fmt(colX)} ${fmt(bottomPdfY + measured.rowH)} l S`
          );
        }
        const cellLines = measured.wrappedCells[c] ?? [];
        let cy = topY + cellPadY;
        for (const cl of cellLines) {
          this.drawWrappedLine(
            cl,
            colX + cellPadX,
            cy + fs * 0.85,
            fs,
            isHeader ? this.palette.textPrimary : this.palette.textBody,
            isHeader
          );
          cy += lineH;
        }
        colX += colWidths[c];
      }
      this.cursorY = topY + measured.rowH;
    };

    const measuredRows = rows.map((row) => measureRow(row, false));
    const totalTableH =
      headerMeasured.rowH + measuredRows.reduce((acc, m) => acc + m.rowH, 0);

    // Keep compact tables intact on a single page; for large tables keep header + first 1-2 rows together
    if (totalTableH <= this.usableH * 0.6) {
      this.ensureSpace(totalTableH + 6);
    } else {
      const initialRowsH = measuredRows
        .slice(0, Math.min(2, measuredRows.length))
        .reduce((acc, m) => acc + m.rowH, 0);
      this.ensureSpace(headerMeasured.rowH + Math.min(initialRowsH, 160));
    }
    drawRow(headerMeasured, this.palette.tableHeaderBg, true);

    for (let r = 0; r < measuredRows.length; r += 1) {
      const m = measuredRows[r];
      if (this.cursorY + m.rowH > this.maxY) {
        this.startNewPage(false);
        // Repeat table header row cleanly on the new page
        drawRow(headerMeasured, this.palette.tableHeaderBg, true);
      }
      drawRow(m, r % 2 === 1 ? this.palette.tableZebraBg : null, false);
    }
    this.cursorY += 10;
  }

  drawDiagramCard(
    headerLabel: string,
    image: EmbeddedJpegImage | undefined,
    fallbackText: string
  ): void {
    const headerH = 22;
    const pad = 10;

    if (image && image.width > 0 && image.height > 0) {
      const maxImgW = this.contentW - pad * 2;
      const maxImgH = 340;
      const scale = Math.min(maxImgW / image.width, maxImgH / image.height, 1);
      const drawW = Math.max(80, image.width * scale);
      const drawH = Math.max(50, image.height * scale);
      const cardH = headerH + drawH + pad * 2;

      this.ensureSpace(cardH + 8);
      const topY = this.cursorY;
      const bottomPdfY = this.pdfY(topY + cardH);

      this.emit(
        `q ${rgbFill(this.palette.cardBg)} ${rgbStroke(this.palette.border)} 0.9 w ${pdfRoundedRectPath(this.marginX, bottomPdfY, this.contentW, cardH, 6)} B Q`
      );
      this.emit(
        `q ${rgbFill(this.palette.codeBg)} ${fmt(this.marginX + 0.5)} ${fmt(this.pdfY(topY + headerH))} ${fmt(this.contentW - 1)} ${fmt(headerH - 0.5)} re f Q`
      );
      this.emit(
        `${rgbStroke(this.palette.borderLight)} 0.6 w ${fmt(this.marginX)} ${fmt(this.pdfY(topY + headerH))} m ${fmt(this.pageW - this.marginX)} ${fmt(this.pdfY(topY + headerH))} l S`
      );
      this.emit(
        `BT /F2 8.5 Tf ${rgbFill(this.palette.textMuted)} 1 0 0 1 ${fmt(this.marginX + pad)} ${fmt(this.pdfY(topY + 14.5))} Tm (${escapePdfLiteral(sanitizePdfText(headerLabel))}) Tj ET`
      );

      const imgName = this.registerImage(image);
      this.currentPage.usedImages.add(imgName);
      const imgX = this.marginX + (this.contentW - drawW) / 2;
      const imgPdfY = this.pdfY(topY + headerH + pad + drawH);
      this.emit(`q ${fmt(drawW)} 0 0 ${fmt(drawH)} ${fmt(imgX)} ${fmt(imgPdfY)} cm /${imgName} Do Q`);

      this.cursorY = topY + cardH + 10;
      return;
    }

    // Fallback card when rendered snapshot isn't available (e.g. headless / background export)
    this.drawCodeBlock(headerLabel, fallbackText);
  }

  finalizeFooters(): void {
    const total = this.pages.length;
    const footerY = this.pageH - 26;
    for (let idx = 0; idx < total; idx += 1) {
      const page = this.pages[idx];
      const leftText = `${this.title} * ${this.exportedAt}`;
      const rightText = `Page ${idx + 1} of ${total}`;
      const rightW = estimateSpanWidth(rightText, 8, 'normal');
      page.ops.push(
        `${rgbStroke(this.palette.borderLight)} 0.6 w ${fmt(this.marginX)} ${fmt(this.pdfY(footerY - 10))} m ${fmt(this.pageW - this.marginX)} ${fmt(this.pdfY(footerY - 10))} l S`
      );
      page.ops.push(
        `BT /F1 8 Tf ${rgbFill(this.palette.textSubtle)} 1 0 0 1 ${fmt(this.marginX)} ${fmt(this.pdfY(footerY))} Tm (${escapePdfLiteral(leftText)}) Tj ET`
      );
      page.ops.push(
        `BT /F1 8 Tf ${rgbFill(this.palette.textSubtle)} 1 0 0 1 ${fmt(this.pageW - this.marginX - rightW)} ${fmt(this.pdfY(footerY))} Tm (${escapePdfLiteral(rightText)}) Tj ET`
      );
    }
  }

  toPdfBytes(): Uint8Array {
    this.finalizeFooters();
    const encoder = new TextEncoder();
    const chunks: Uint8Array[] = [];
    const pushStr = (s: string) => chunks.push(encoder.encode(s));
    const pushBytes = (b: Uint8Array) => chunks.push(b);

    // Object numbering:
    // 1 = Catalog
    // 2 = Pages
    // 3 = Helvetica (/F1)
    // 4 = Helvetica-Bold (/F2)
    // 5 = Courier (/F3)
    // 6 = Helvetica-Oblique (/F4)
    // 7..(7 + xObjects.length - 1) = JPEG XObjects
    // Then pairs of (Content Stream, Page) for each page
    const imageBaseObj = 7;
    const imageObjMap = new Map<string, number>();
    this.xObjects.forEach((entry, idx) => {
      imageObjMap.set(entry.name, imageBaseObj + idx);
    });

    const pagesBaseObj = imageBaseObj + this.xObjects.length;
    const pageObjNums: number[] = [];
    for (let p = 0; p < this.pages.length; p += 1) {
      pageObjNums.push(pagesBaseObj + p * 2 + 1);
    }

    const totalObjs = pagesBaseObj + this.pages.length * 2 - 1;
    const offsets: number[] = new Array(totalObjs + 1).fill(0);
    let byteCursor = 0;

    const writeStr = (s: string) => {
      const b = encoder.encode(s);
      pushBytes(b);
      byteCursor += b.length;
    };
    const writeRaw = (b: Uint8Array) => {
      pushBytes(b);
      byteCursor += b.length;
    };

    writeStr('%PDF-1.4\n');
    writeRaw(new Uint8Array([0x25, 0xe2, 0xe3, 0xcf, 0xd3, 0x0a]));

    // 1: Catalog
    offsets[1] = byteCursor;
    writeStr('1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n');

    // 2: Pages
    offsets[2] = byteCursor;
    const kidsList = pageObjNums.map((n) => `${n} 0 R`).join(' ');
    writeStr(`2 0 obj\n<< /Type /Pages /Kids [${kidsList}] /Count ${pageObjNums.length} >>\nendobj\n`);

    // 3..6: Fonts
    offsets[3] = byteCursor;
    writeStr('3 0 obj\n<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>\nendobj\n');
    offsets[4] = byteCursor;
    writeStr('4 0 obj\n<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica-Bold /Encoding /WinAnsiEncoding >>\nendobj\n');
    offsets[5] = byteCursor;
    writeStr('5 0 obj\n<< /Type /Font /Subtype /Type1 /BaseFont /Courier /Encoding /WinAnsiEncoding >>\nendobj\n');
    offsets[6] = byteCursor;
    writeStr('6 0 obj\n<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica-Oblique /Encoding /WinAnsiEncoding >>\nendobj\n');

    // Image XObjects
    for (let idx = 0; idx < this.xObjects.length; idx += 1) {
      const objNum = imageBaseObj + idx;
      const { image } = this.xObjects[idx];
      offsets[objNum] = byteCursor;
      writeStr(
        `${objNum} 0 obj\n<< /Type /XObject /Subtype /Image /Width ${image.width} /Height ${image.height} /ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /DCTDecode /Length ${image.bytes.length} >>\nstream\n`
      );
      writeRaw(image.bytes);
      writeStr('\nendstream\nendobj\n');
    }

    // Pages + Content streams
    for (let p = 0; p < this.pages.length; p += 1) {
      const page = this.pages[p];
      const streamObjNum = pagesBaseObj + p * 2;
      const pageObjNum = streamObjNum + 1;
      const streamBytes = encoder.encode(page.ops.join('\n'));

      offsets[streamObjNum] = byteCursor;
      writeStr(`${streamObjNum} 0 obj\n<< /Length ${streamBytes.length} >>\nstream\n`);
      writeRaw(streamBytes);
      writeStr('\nendstream\nendobj\n');

      const xObjEntries = Array.from(page.usedImages)
        .map((name) => `/${name} ${imageObjMap.get(name)} 0 R`)
        .join(' ');
      const xObjDict = xObjEntries ? ` /XObject << ${xObjEntries} >>` : '';

      offsets[pageObjNum] = byteCursor;
      writeStr(
        `${pageObjNum} 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 ${fmt(this.pageW)} ${fmt(this.pageH)}] /Resources << /Font << /F1 3 0 R /F2 4 0 R /F3 5 0 R /F4 6 0 R >>${xObjDict} >> /Contents ${streamObjNum} 0 R >>\nendobj\n`
      );
    }

    const xrefOffset = byteCursor;
    pushStr(`xref\n0 ${totalObjs + 1}\n`);
    pushStr('0000000000 65535 f \n');
    for (let objNum = 1; objNum <= totalObjs; objNum += 1) {
      pushStr(`${String(offsets[objNum]).padStart(10, '0')} 00000 n \n`);
    }
    pushStr(
      `trailer\n<< /Size ${totalObjs + 1} /Root 1 0 R >>\nstartxref\n${xrefOffset}\n%%EOF\n`
    );

    const totalLen = chunks.reduce((sum, c) => sum + c.length, 0);
    const out = new Uint8Array(totalLen);
    let pos = 0;
    for (const c of chunks) {
      out.set(c, pos);
      pos += c.length;
    }
    return out;
  }
}

/**
 * Pure, deterministic builder: converts a Markdown document into a multi-page `%PDF-1.4` Uint8Array.
 */
export function buildMarkdownPdfBytes(
  markdown: string,
  opts: BuildMarkdownPdfOptions = {}
): Uint8Array {
  const title = (opts.title || 'Untitled Note').trim() || 'Untitled Note';
  const exportedAt = opts.exportedAt || new Date().toISOString().slice(0, 10);
  const palette = resolveMarkdownExportPalette(
    opts.theme ?? 'light',
    opts.preset ?? DEFAULT_EXPORT_THEME_PRESET
  );
  const blocks = parseMarkdownBlocks(markdown ?? '');

  const layouter = new MarkdownPdfLayouter(title, exportedAt, palette);
  layouter.drawDocumentTitleBanner();

  if (blocks.length === 0) {
    layouter.drawParagraph('Empty Markdown note.');
    return layouter.toPdfBytes();
  }

  for (let bi = 0; bi < blocks.length; bi += 1) {
    const block = blocks[bi];
    switch (block.type) {
      case 'heading': {
        const keepWithNext = layouter.estimateMinFollowHeight(blocks, bi + 1, opts);
        layouter.drawHeading(block.level, block.text, keepWithNext);
        break;
      }
      case 'paragraph':
        layouter.drawParagraph(block.text);
        break;
      case 'hr':
        layouter.drawHr();
        break;
      case 'page-break':
        layouter.pageBreak();
        break;
      case 'list-item':
        layouter.drawListItem(block);
        break;
      case 'blockquote':
        layouter.drawBlockquote(block.lines);
        break;
      case 'code':
        layouter.drawCodeBlock(block.lang, block.code);
        break;
      case 'table':
        layouter.drawTable(block.headers, block.rows);
        break;
      case 'mermaid': {
        const kind = detectMermaidDiagramKind(block.source);
        layouter.drawDiagramCard(
          `Mermaid * ${kind}`,
          opts.mermaidImages?.[block.index],
          block.source
        );
        break;
      }
      case 'canvas': {
        const board = parseBoardJsonForExport(block.source);
        const nodeLabels = board.nodes
          .map((n) => (n.text || '').trim())
          .filter(Boolean)
          .slice(0, 8);
        const summary =
          nodeLabels.length > 0
            ? `Inline Spatial Canvas (${board.nodes.length} nodes, ${board.connectors.length} connectors):\n- ${nodeLabels.join('\n- ')}`
            : `Inline Spatial Canvas (${board.nodes.length} nodes, ${board.connectors.length} connectors)`;
        layouter.drawDiagramCard(
          'Inline Canvas Diagram',
          opts.canvasImages?.[block.index],
          summary
        );
        break;
      }
    }
  }

  return layouter.toPdfBytes();
}

/**
 * Render each Mermaid fence in the Markdown note explicitly in high-contrast light theme so
 * dark-mode DOM SVGs (white text) are never pasted washed-out onto a white PDF page, falling
 * back to mounted DOM SVGs only when re-rendering fails.
 */
async function captureMarkdownMermaidSnapshots(
  markdown: string,
  containerEl: HTMLElement | null | undefined,
  theme: 'light' | 'dark' = 'light',
  bgColor = '#FFFFFF'
): Promise<Record<number, EmbeddedJpegImage>> {
  const snapshots: Record<number, EmbeddedJpegImage> = {};
  const mermaidBlocks = parseMarkdownBlocks(markdown).filter(
    (b): b is Extract<MdBlock, { type: 'mermaid' }> => b.type === 'mermaid'
  );

  if (typeof document !== 'undefined' && typeof Image !== 'undefined') {
    for (const block of mermaidBlocks) {
      if (!block.source.trim()) continue;
      try {
        const res = await renderMermaidToSvg(block.source, theme);
        if (res.ok && res.svg) {
          const dims = extractMermaidSvgDimensions(res.svg) ?? { width: 520, height: 300 };
          const snap = await rasterizeSvgMarkupToJpeg(res.svg, dims.width, dims.height, bgColor);
          if (snap) snapshots[block.index] = snap;
        }
      } catch {
        // Fallback below
      }
    }
  }

  if (containerEl && mermaidBlocks.some((b) => !snapshots[b.index])) {
    const svgs = containerEl.querySelectorAll<SVGSVGElement>(
      '.cm-mermaid-svg svg, .mermaid-svg-host svg, .mmd-node-svg svg, svg.mermaid-svg'
    );
    let idx = 0;
    for (const svg of Array.from(svgs)) {
      if (!snapshots[idx]) {
        const snap = await rasterizeSvgElementToJpeg(svg, bgColor);
        if (snap) snapshots[idx] = snap;
      }
      idx += 1;
    }
  }
  return snapshots;
}

/**
 * Rasterize any ` ```canvas ` / ` ```metrodeck-canvas ` blocks inside a Markdown note into crisp
 * 2x JPEG snapshots using our standalone vector SVG board renderer.
 */
async function rasterizeInlineCanvasBlocks(
  markdown: string,
  theme: 'light' | 'dark' = 'light',
  preset: ExportThemePresetId = DEFAULT_EXPORT_THEME_PRESET,
  bgColor = '#FFFFFF'
): Promise<Record<number, EmbeddedJpegImage>> {
  const snapshots: Record<number, EmbeddedJpegImage> = {};
  const blocks = parseMarkdownBlocks(markdown);
  for (const block of blocks) {
    if (block.type !== 'canvas') continue;
    const board = parseBoardJsonForExport(block.source);
    const { svg, width, height } = buildBoardSvgMarkup(board, {
      title: 'Inline Canvas',
      theme,
      preset,
    });
    const snap = await rasterizeSvgMarkupToJpeg(svg, width, height, bgColor);
    if (snap) snapshots[block.index] = snap;
  }
  return snapshots;
}

/**
 * High-level browser/desktop helper: export a Markdown note (`.md`) to a multi-page Vector PDF
 * and save via native Save As (Desktop Tauri / File System Access API) or browser download.
 */
export async function exportMarkdownToPdf(
  markdown: string,
  opts: {
    title?: string;
    theme?: 'light' | 'dark';
    preset?: ExportThemePresetId;
    editorContainerEl?: HTMLElement | null;
  } = {}
): Promise<MarkdownPdfExportResult> {
  const theme = opts.theme ?? 'light';
  const preset = opts.preset ?? DEFAULT_EXPORT_THEME_PRESET;
  const palette = resolveMarkdownExportPalette(theme, preset);
  const [mermaidImages, canvasImages] = await Promise.all([
    captureMarkdownMermaidSnapshots(markdown, opts.editorContainerEl, theme, palette.hex.cardBg),
    rasterizeInlineCanvasBlocks(markdown, theme, preset, palette.hex.cardBg),
  ]);
  const bytes = buildMarkdownPdfBytes(markdown, {
    title: opts.title,
    theme,
    preset,
    mermaidImages,
    canvasImages,
  });
  const filename = sanitizePdfFilename(opts.title);
  return saveExportedBytes(bytes, {
    filename,
    mimeType: 'application/pdf',
    description: 'PDF Document',
    extension: 'pdf',
  });
}
