/**
 * Lightweight, XSS-safe Markdown renderer tailored for the SDD Spec Notepad.
 * Supports headings, interactive task checklists (`- [ ]` / `- [x]`),
 * bullets, numbered lists, fenced code blocks, blockquotes, horizontal rules,
 * inline code, bold, italic, strikethrough, and links.
 */

import { safeHttpUrl } from './urlSafety.ts';
import {
  parseTableSeparatorRow,
  renderMarkdownTableHtml,
  splitTableRowCells,
} from './markdownTables.ts';
import { CODE_BLOCK_COPY_BTN_HTML } from './codeBlockCopy.ts';

function escapeHtml(raw: string): string {
  return raw
    .replace(/&/g, '&amp;')
    .replace(/</g, '&lt;')
    .replace(/>/g, '&gt;')
    .replace(/"/g, '&quot;')
    .replace(/'/g, '&#39;');
}

function restorePlaceholdersOutsideTags(
  html: string,
  pattern: RegExp,
  lookup: (idx: number) => string
): string {
  return html
    .split(/(<[^>]*>)/g)
    .map((part, i) =>
      i % 2 === 1 ? part : part.replace(pattern, (_m, idx: string) => lookup(Number(idx)))
    )
    .join('');
}

function applyEmphasis(text: string): string {
  // Bold + Italic
  let out = text.replace(/\*\*\*([^*]+)\*\*\*/g, '<strong><em>$1</em></strong>');
  // Bold
  out = out.replace(/\*\*([^*]+)\*\*/g, '<strong>$1</strong>');
  out = out.replace(/__([^_]+)__/g, '<strong>$1</strong>');
  // Strikethrough
  out = out.replace(/~~([^~]+)~~/g, '<del>$1</del>');
  // Italic
  out = out.replace(/(^|[^*])\*([^*]+)\*/g, '$1<em>$2</em>');
  return out;
}

function renderInline(raw: string): string {
  // Strip NUL bytes first so user input can never spoof internal placeholder sentinels.
  const sanitized = raw.replace(/\u0000/g, '');
  // Extract inline code spans first so markdown syntax inside backticks isn't parsed
  const codeSpans: string[] = [];
  let text = escapeHtml(sanitized).replace(/`([^`]+)`/g, (_m, code: string) => {
    const idx = codeSpans.length;
    codeSpans.push(`<code class="md-inline-code">${code}</code>`);
    return `\u0000CODE${idx}\u0000`;
  });

  // Links [label](https://...) — sanitize URLs with safeHttpUrl() and store generated <a>
  // tags behind placeholders BEFORE running emphasis regexes so URLs containing `__` or `*`
  // cannot be corrupted into broken HTML tags.
  const linkSpans: string[] = [];
  text = text.replace(
    /\[([^\]]+)\]\((https?:\/\/[^\s)\u0000]+)\)/g,
    (_m, label: string, escapedUrl: string) => {
      if (/&(?:quot|#39|lt|gt);/.test(escapedUrl)) {
        return applyEmphasis(label);
      }
      const unescapedUrl = escapedUrl.replace(/&amp;/g, '&');
      const safe = safeHttpUrl(unescapedUrl);
      if (!safe) {
        return applyEmphasis(label);
      }
      const hrefVal =
        !unescapedUrl.endsWith('/') && safe === `${unescapedUrl}/` ? unescapedUrl : safe;
      const idx = linkSpans.length;
      const renderedLabel = applyEmphasis(label);
      linkSpans.push(
        `<a class="md-link" href="${escapeHtml(hrefVal)}" target="_blank" rel="noopener noreferrer">${renderedLabel}</a>`
      );
      return `\u0000LINK${idx}\u0000`;
    }
  );

  text = applyEmphasis(text);

  // Restore link spans first, then code spans strictly outside HTML tags so attributes can
  // never be broken out of.
  text = restorePlaceholdersOutsideTags(
    text,
    /\u0000LINK(\d+)\u0000/g,
    (idx) => linkSpans[idx] ?? ''
  );
  text = restorePlaceholdersOutsideTags(
    text,
    /\u0000CODE(\d+)\u0000/g,
    (idx) => codeSpans[idx] ?? ''
  );
  return text;
}

export function renderMarkdown(source: string): string {
  const lines = source.replace(/\r\n/g, '\n').split('\n');
  const out: string[] = [];

  let inCode = false;
  let codeLang = '';
  let codeLines: string[] = [];
  let listType: 'ul' | 'ol' | 'task' | null = null;
  let inQuote = false;
  let paraBuf: string[] = [];

  function flushParagraph() {
    if (paraBuf.length === 0) return;
    out.push(`<p class="md-p">${renderInline(paraBuf.join(' '))}</p>`);
    paraBuf = [];
  }

  function closeList() {
    if (!listType) return;
    out.push(listType === 'ol' ? '</ol>' : '</ul>');
    listType = null;
  }

  function closeQuote() {
    if (!inQuote) return;
    out.push('</blockquote>');
    inQuote = false;
  }

  for (let i = 0; i < lines.length; i++) {
    const line = lines[i];

    // Fenced code blocks (supports info strings like `ts`, `canvas`, `canvas h=480`)
    const fenceMatch = line.match(/^```([^\n]*)\s*$/);
    if (fenceMatch) {
      if (!inCode) {
        flushParagraph();
        closeList();
        closeQuote();
        inCode = true;
        codeLang = fenceMatch[1].trim();
        codeLines = [];
      } else {
        const primaryLang = codeLang.split(/\s+/)[0]?.toLowerCase() ?? '';
        if (primaryLang === 'canvas' || primaryLang === 'metrodeck-canvas') {
          let label = 'Inline Canvas';
          try {
            const parsed = JSON.parse(codeLines.join('\n') || '{}') as {
              nodes?: unknown[];
              connectors?: unknown[];
              strokes?: unknown[];
            };
            const n = Array.isArray(parsed.nodes) ? parsed.nodes.length : 0;
            const c = Array.isArray(parsed.connectors) ? parsed.connectors.length : 0;
            const s = Array.isArray(parsed.strokes) ? parsed.strokes.length : 0;
            const parts: string[] = [];
            if (n) parts.push(`${n} node${n === 1 ? '' : 's'}`);
            if (c) parts.push(`${c} link${c === 1 ? '' : 's'}`);
            if (s) parts.push(`${s} stroke${s === 1 ? '' : 's'}`);
            if (parts.length) label = `Inline Canvas · ${parts.join(' · ')}`;
          } catch {
            // fallback label
          }
          out.push(`<div class="md-code-wrap"><div class="md-code-lang mono">${escapeHtml(label)}</div></div>`);
        } else {
          const langBadge = codeLang
            ? `<div class="md-code-lang mono">${escapeHtml(codeLang)}</div>`
            : '';
          out.push(
            `<div class="md-code-wrap">${langBadge}${CODE_BLOCK_COPY_BTN_HTML}<pre class="md-code-block mono"><code>${escapeHtml(
              codeLines.join('\n')
            )}</code></pre></div>`
          );
        }
        inCode = false;
        codeLang = '';
        codeLines = [];
      }
      continue;
    }

    if (inCode) {
      codeLines.push(line);
      continue;
    }

    // Blank line
    if (line.trim() === '') {
      flushParagraph();
      closeList();
      closeQuote();
      continue;
    }

    // Horizontal rule
    if (/^\s*(?:---+|___+|\*\*\*+)\s*$/.test(line)) {
      flushParagraph();
      closeList();
      closeQuote();
      out.push('<hr class="md-hr" />');
      continue;
    }

    // GFM Pipe Table (header row + separator row + 0..N body rows)
    if (i + 1 < lines.length && line.includes('|')) {
      const alignments = parseTableSeparatorRow(lines[i + 1]);
      if (alignments) {
        const headers = splitTableRowCells(line);
        if (headers.length > 0 && headers.length === alignments.length) {
          flushParagraph();
          closeList();
          closeQuote();
          const rows: string[][] = [];
          let j = i + 2;
          while (j < lines.length) {
            const rowLine = lines[j];
            if (!rowLine.trim() || !rowLine.includes('|') || /^\s*```/.test(rowLine)) {
              break;
            }
            const parsedCells = splitTableRowCells(rowLine);
            rows.push(
              parsedCells.length < headers.length
                ? [...parsedCells, ...new Array<string>(headers.length - parsedCells.length).fill('')]
                : parsedCells.slice(0, headers.length)
            );
            j += 1;
          }
          out.push(
            renderMarkdownTableHtml({
              ordinal: 0,
              from: 0,
              to: 0,
              startLine: i + 1,
              endLine: j,
              headers,
              alignments,
              rows,
              raw: '',
            })
          );
          i = j - 1;
          continue;
        }
      }
    }

    // Headings
    const headingMatch = line.match(/^(#{1,4})\s+(.+)$/);
    if (headingMatch) {
      flushParagraph();
      closeList();
      closeQuote();
      const level = headingMatch[1].length;
      out.push(`<h${level} class="md-h${level}">${renderInline(headingMatch[2])}</h${level}>`);
      continue;
    }

    // Blockquote
    const quoteMatch = line.match(/^>\s?(.*)$/);
    if (quoteMatch) {
      flushParagraph();
      closeList();
      if (!inQuote) {
        out.push('<blockquote class="md-quote">');
        inQuote = true;
      }
      out.push(`<p class="md-p">${renderInline(quoteMatch[1])}</p>`);
      continue;
    } else if (inQuote) {
      closeQuote();
    }

    // Interactive Task Checklist (- [ ] or - [x])
    const taskMatch = line.match(/^\s*[-*]\s+\[([ xX])\]\s*(.*)$/);
    if (taskMatch) {
      flushParagraph();
      if (listType !== 'task') {
        closeList();
        out.push('<ul class="md-task-list">');
        listType = 'task';
      }
      const checked = taskMatch[1].toLowerCase() === 'x';
      const taskBody = taskMatch[2].trim() ? renderInline(taskMatch[2]) : '&nbsp;';
      out.push(
        `<li class="md-task-item${checked ? ' md-task-item--done' : ''}">` +
          `<input type="checkbox" class="md-task-checkbox" data-line="${i}" ${
            checked ? 'checked' : ''
          } />` +
          `<span class="md-task-text">${taskBody}</span>` +
          `</li>`
      );
      continue;
    }

    // Unordered list
    const ulMatch = line.match(/^\s*[-*+]\s+(.+)$/);
    if (ulMatch) {
      flushParagraph();
      if (listType !== 'ul') {
        closeList();
        out.push('<ul class="md-ul">');
        listType = 'ul';
      }
      out.push(`<li>${renderInline(ulMatch[1])}</li>`);
      continue;
    }

    // Ordered list
    const olMatch = line.match(/^\s*\d+\.\s+(.+)$/);
    if (olMatch) {
      flushParagraph();
      if (listType !== 'ol') {
        closeList();
        out.push('<ol class="md-ol">');
        listType = 'ol';
      }
      out.push(`<li>${renderInline(olMatch[1])}</li>`);
      continue;
    }

    // Standard paragraph line
    closeList();
    paraBuf.push(line.trim());
  }

  if (inCode) {
    out.push(
      `<div class="md-code-wrap">${CODE_BLOCK_COPY_BTN_HTML}<pre class="md-code-block mono"><code>${escapeHtml(
        codeLines.join('\n')
      )}</code></pre></div>`
    );
  }
  flushParagraph();
  closeList();
  closeQuote();

  return out.join('\n');
}

/**
 * Toggle a `- [ ]` / `- [x]` checkbox on the given 0-based line index.
 */
export function toggleMarkdownCheckbox(source: string, lineIndex: number): string {
  const lines = source.replace(/\r\n/g, '\n').split('\n');
  if (lineIndex < 0 || lineIndex >= lines.length) return source;
  const line = lines[lineIndex];
  if (/^\s*[-*]\s+\[ \]/.test(line)) {
    lines[lineIndex] = line.replace(/\[ \]/, '[x]');
  } else if (/^\s*[-*]\s+\[[xX]\]/.test(line)) {
    lines[lineIndex] = line.replace(/\[[xX]\]/, '[ ]');
  }
  return lines.join('\n');
}

/**
 * Find the nearest Markdown heading above a character offset so dispatched
 * agent prompts automatically carry spec section context.
 */
export function findNearestHeading(source: string, offset: number): string | null {
  const before = source.slice(0, Math.max(0, offset));
  const lines = before.split('\n');
  for (let i = lines.length - 1; i >= 0; i--) {
    const m = lines[i].match(/^#{1,4}\s+(.+)$/);
    if (m) return m[1].trim();
  }
  return null;
}

/**
 * Derive a clean short agent slug from selected spec text.
 */
export function slugifySelection(text: string): string {
  const firstLine =
    text
      .split('\n')
      .map((l) => l.replace(/^[\s#>*\-+\d.\[\]xX]+/, '').trim())
      .find(Boolean) ?? 'spec-task';
  const slug = firstLine
    .toLowerCase()
    .replace(/[^a-z0-9]+/g, '-')
    .replace(/^-+|-+$/g, '')
    .slice(0, 26);
  return slug || 'spec-task';
}

export interface MarkdownBlock {
  /** 0-based start line index in the source document */
  startLine: number;
  /** 0-based inclusive end line index in the source document */
  endLine: number;
  /** Block raw markdown text */
  text: string;
  /** Visual kind for zero-jump Obsidian inline editing */
  kind: 'h1' | 'h2' | 'h3' | 'h4' | 'code' | 'quote' | 'task' | 'hr' | 'empty' | 'text';
}

/**
 * Split a Markdown document into Obsidian-style live-editable blocks:
 * fenced code blocks stay grouped; all other lines remain individual blocks
 * so inactive lines render richly in-place while the active line edits raw MD.
 */
export function splitMarkdownBlocks(source: string): MarkdownBlock[] {
  const lines = source.replace(/\r\n/g, '\n').split('\n');
  const blocks: MarkdownBlock[] = [];
  let i = 0;

  while (i < lines.length) {
    const line = lines[i];

    // Fenced code block
    if (/^```/.test(line)) {
      const start = i;
      const buf = [line];
      i++;
      while (i < lines.length) {
        buf.push(lines[i]);
        if (/^```\s*$/.test(lines[i])) {
          i++;
          break;
        }
        i++;
      }
      blocks.push({
        startLine: start,
        endLine: i - 1,
        text: buf.join('\n'),
        kind: 'code',
      });
      continue;
    }

    let kind: MarkdownBlock['kind'] = 'text';
    if (line.trim() === '') kind = 'empty';
    else if (/^#\s+/.test(line)) kind = 'h1';
    else if (/^##\s+/.test(line)) kind = 'h2';
    else if (/^###\s+/.test(line)) kind = 'h3';
    else if (/^####\s+/.test(line)) kind = 'h4';
    else if (/^\s*(?:---+|___+|\*\*\*+)\s*$/.test(line)) kind = 'hr';
    else if (/^>\s?/.test(line)) kind = 'quote';
    else if (/^\s*[-*]\s+\[[ xX]\]/.test(line)) kind = 'task';

    blocks.push({
      startLine: i,
      endLine: i,
      text: line,
      kind,
    });
    i++;
  }

  if (blocks.length === 0) {
    blocks.push({ startLine: 0, endLine: 0, text: '', kind: 'empty' });
  }
  return blocks;
}
