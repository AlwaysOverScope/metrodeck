/**
 * Pure, XSS-safe GitHub-Flavored Markdown (GFM) pipe table parser and renderer.
 * Zero browser globals so it is directly unit-testable under Node `--experimental-strip-types`.
 */

import { safeHttpUrl } from './urlSafety.ts';

export type TableAlignment = 'left' | 'center' | 'right' | null;

export interface ParsedMarkdownTable {
  /** 0-based ordinal among all tables in the document */
  ordinal: number;
  /** Document char offset of start of header line */
  from: number;
  /** Document char offset of end of last row line */
  to: number;
  /** 1-based start line number */
  startLine: number;
  /** 1-based inclusive end line number */
  endLine: number;
  headers: string[];
  alignments: TableAlignment[];
  rows: string[][];
  raw: string;
}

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

function applyCellEmphasis(text: string): string {
  let out = text.replace(/\*\*\*([^*]+)\*\*\*/g, '<strong><em>$1</em></strong>');
  out = out.replace(/\*\*([^*]+)\*\*/g, '<strong>$1</strong>');
  out = out.replace(/__([^_]+)__/g, '<strong>$1</strong>');
  out = out.replace(/~~([^~]+)~~/g, '<del>$1</del>');
  out = out.replace(/(^|[^*])\*([^*]+)\*/g, '$1<em>$2</em>');
  return out;
}

/**
 * Split a GFM table row into trimmed cells while preserving:
 * - escaped pipes (`\|` -> `|`)
 * - pipes inside inline code spans (`` `a | b` ``)
 * - optional leading and trailing pipes (`| a | b |` or `a | b`)
 */
export function splitTableRowCells(line: string): string[] {
  let trimmed = (line || '').trim();
  if (trimmed.startsWith('|')) {
    trimmed = trimmed.slice(1);
  }
  // Strip unescaped trailing pipe only
  if (trimmed.endsWith('|') && !/(?:^|[^\\])(?:\\\\)*\\\|$/.test(trimmed)) {
    trimmed = trimmed.slice(0, -1);
  }

  const cells: string[] = [];
  let cur = '';
  let inCode = false;
  for (let i = 0; i < trimmed.length; i++) {
    const ch = trimmed[i];
    if (ch === '\\' && trimmed[i + 1] === '|') {
      cur += '|';
      i += 1;
      continue;
    }
    if (ch === '`') {
      inCode = !inCode;
      cur += ch;
      continue;
    }
    if (ch === '|' && !inCode) {
      cells.push(cur.trim());
      cur = '';
      continue;
    }
    cur += ch;
  }
  cells.push(cur.trim());
  return cells;
}

/**
 * Parse a GFM separator row such as `| --- | :--- | :---: | ---: |`.
 * Returns the column alignments array if valid, or `null` otherwise.
 */
export function parseTableSeparatorRow(line: string): TableAlignment[] | null {
  const trimmed = (line || '').trim();
  if (!trimmed.includes('|') || !trimmed.includes('-')) return null;
  const cells = splitTableRowCells(trimmed);
  if (cells.length === 0) return null;

  const alignments: TableAlignment[] = [];
  for (const cell of cells) {
    if (!/^:?-{1,}:?$/.test(cell)) return null;
    const left = cell.startsWith(':');
    const right = cell.endsWith(':');
    if (left && right) alignments.push('center');
    else if (right) alignments.push('right');
    else if (left) alignments.push('left');
    else alignments.push(null);
  }
  return alignments;
}

function normalizeRowToColumnCount(cells: string[], colCount: number): string[] {
  if (cells.length === colCount) return cells;
  if (cells.length < colCount) {
    return [...cells, ...new Array<string>(colCount - cells.length).fill('')];
  }
  return cells.slice(0, colCount);
}

/**
 * Scan a Markdown document for all GFM pipe tables while skipping fenced code blocks.
 */
export function findMarkdownTables(docText: string): ParsedMarkdownTable[] {
  const results: ParsedMarkdownTable[] = [];
  const normalized = (docText || '').replace(/\r\n/g, '\n');
  const lines = normalized.split('\n');

  // Precompute character start offsets for every 0-based line
  const lineStarts: number[] = new Array(lines.length);
  let offset = 0;
  for (let i = 0; i < lines.length; i++) {
    lineStarts[i] = offset;
    offset += lines[i].length + 1;
  }

  let inFenceLen = 0;
  let i = 0;
  while (i < lines.length) {
    const line = lines[i];

    // Track fenced code blocks so pipe tables inside ``` blocks are never parsed as tables
    if (inFenceLen > 0) {
      const closeMatch = line.match(/^\s*(`{3,})\s*$/);
      if (closeMatch && closeMatch[1].length >= inFenceLen) {
        inFenceLen = 0;
      }
      i += 1;
      continue;
    }
    const openMatch = line.match(/^\s*(`{3,})/);
    if (openMatch) {
      inFenceLen = openMatch[1].length;
      i += 1;
      continue;
    }

    // Check if line[i] + line[i+1] start a GFM pipe table
    if (i + 1 < lines.length && line.includes('|')) {
      const alignments = parseTableSeparatorRow(lines[i + 1]);
      if (alignments) {
        const headers = splitTableRowCells(line);
        if (headers.length > 0 && headers.length === alignments.length) {
          const startIdx = i;
          const rows: string[][] = [];
          let endIdx = i + 1;
          let j = i + 2;
          while (j < lines.length) {
            const rowLine = lines[j];
            const trimmed = rowLine.trim();
            if (!trimmed || !trimmed.includes('|') || /^\s*`{3,}/.test(rowLine)) {
              break;
            }
            // Stop if a new separator row starts another table or looks malformed
            const parsedCells = splitTableRowCells(rowLine);
            rows.push(normalizeRowToColumnCount(parsedCells, headers.length));
            endIdx = j;
            j += 1;
          }

          const from = lineStarts[startIdx];
          const to = lineStarts[endIdx] + lines[endIdx].length;
          results.push({
            ordinal: results.length,
            from,
            to,
            startLine: startIdx + 1,
            endLine: endIdx + 1,
            headers,
            alignments,
            rows,
            raw: normalized.slice(from, to),
          });
          i = endIdx + 1;
          continue;
        }
      }
    }

    i += 1;
  }

  return results;
}

/**
 * Render inline Markdown inside a single table cell (XSS-safe).
 */
export function renderTableCellHtml(rawCell: string): string {
  const sanitized = (rawCell || '').replace(/\u0000/g, '');
  const codeSpans: string[] = [];
  let text = escapeHtml(sanitized).replace(/`([^`]+)`/g, (_m, code: string) => {
    const idx = codeSpans.length;
    codeSpans.push(`<code class="md-inline-code">${code}</code>`);
    return `\u0000CODE${idx}\u0000`;
  });

  // Markdown links [label](https://...)
  const linkSpans: string[] = [];
  text = text.replace(
    /\[([^\]]+)\]\((https?:\/\/[^\s)\u0000]+)\)/g,
    (_m, label: string, escapedUrl: string) => {
      if (/&(?:quot|#39|lt|gt);/.test(escapedUrl)) {
        return applyCellEmphasis(label);
      }
      const unescapedUrl = escapedUrl.replace(/&amp;/g, '&');
      const safe = safeHttpUrl(unescapedUrl);
      if (!safe) return applyCellEmphasis(label);
      const hrefVal =
        !unescapedUrl.endsWith('/') && safe === `${unescapedUrl}/` ? unescapedUrl : safe;
      const idx = linkSpans.length;
      linkSpans.push(
        `<a class="md-link" href="${escapeHtml(hrefVal)}" data-href="${escapeHtml(hrefVal)}" target="_blank" rel="noopener noreferrer">${applyCellEmphasis(label)}</a>`
      );
      return `\u0000LINK${idx}\u0000`;
    }
  );

  // Obsidian [[wikilink]] / [[target|alias]]
  text = text.replace(/\[\[([^\]|\u0000]+)(?:\|([^\]\u0000]+))?\]\]/g, (_m, target: string, alias?: string) => {
    const cleanTarget = target.trim();
    const label = (alias ?? target).trim();
    const idx = linkSpans.length;
    linkSpans.push(
      `<span class="cm-obs-wikilink" data-wikilink="${escapeHtml(cleanTarget)}">${applyCellEmphasis(label)}</span>`
    );
    return `\u0000LINK${idx}\u0000`;
  });

  text = applyCellEmphasis(text);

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

  return text || '&nbsp;';
}

/**
 * Render a parsed GFM table into semantic, XSS-safe HTML.
 */
export function renderMarkdownTableHtml(
  table: ParsedMarkdownTable,
  options?: { interactiveRows?: boolean }
): string {
  const interactive = Boolean(options?.interactiveRows);
  const alignAttr = (idx: number): string => {
    const a = table.alignments[idx];
    return a ? ` style="text-align:${a}"` : '';
  };

  const headRowAttr = interactive ? ` data-table-line="${table.startLine}"` : '';
  const thCells = table.headers
    .map((h, idx) => {
      const cellMeta = interactive ? ` data-table-row="-1" data-table-col="${idx}"` : '';
      return `<th${alignAttr(idx)}${cellMeta}>${renderTableCellHtml(h)}</th>`;
    })
    .join('');

  const bodyRows = table.rows
    .map((row, rIdx) => {
      const lineAttr = interactive ? ` data-table-line="${table.startLine + 2 + rIdx}"` : '';
      const tds = row
        .map((cell, cIdx) => {
          const cellMeta = interactive ? ` data-table-row="${rIdx}" data-table-col="${cIdx}"` : '';
          return `<td${alignAttr(cIdx)}${cellMeta}>${renderTableCellHtml(cell)}</td>`;
        })
        .join('');
      return `<tr${lineAttr}>${tds}</tr>`;
    })
    .join('');

  return (
    `<div class="md-table-scroll">` +
    `<table class="md-table">` +
    `<thead><tr${headRowAttr}>${thCells}</tr></thead>` +
    (bodyRows ? `<tbody>${bodyRows}</tbody>` : '') +
    `</table>` +
    `</div>`
  );
}

export const DEFAULT_MARKDOWN_TABLE_TEMPLATE = [
  '| Column 1 | Column 2 | Column 3 |',
  '| --- | --- | --- |',
  '| Value 1 | Value 2 | Value 3 |',
].join('\n');

export interface EditableMarkdownTable {
  headers: string[];
  alignments: TableAlignment[];
  rows: string[][];
}

/**
 * Sanitize a cell string for safe GFM pipe-table serialization:
 * - Converts hard newlines to `<br>` so the row never splits across lines
 * - Escapes unescaped literal `|` outside inline code spans (`\|`)
 */
export function escapeMarkdownTableCell(raw: string): string {
  const singleLine = (raw ?? '').replace(/\r\n/g, '\n').replace(/\r/g, '\n').replace(/\n/g, '<br>');
  let out = '';
  let inCode = false;
  for (let i = 0; i < singleLine.length; i += 1) {
    const ch = singleLine[i];
    if (ch === '`') {
      inCode = !inCode;
      out += ch;
      continue;
    }
    if (ch === '|' && !inCode) {
      // Preserve already-escaped pipe (`\|`)
      if (i > 0 && singleLine[i - 1] === '\\') {
        out += ch;
      } else {
        out += '\\|';
      }
      continue;
    }
    out += ch;
  }
  return out.trim();
}

function separatorTokenForAlignment(align: TableAlignment): string {
  if (align === 'left') return ':---';
  if (align === 'center') return ':---:';
  if (align === 'right') return '---:';
  return '---';
}

/**
 * Parse raw GFM pipe-table text into a normalized `EditableMarkdownTable`.
 * Falls back cleanly to a 3x2 starter table if the source is empty or not a valid GFM table.
 */
export function parseEditableTable(raw: string): EditableMarkdownTable {
  const found = findMarkdownTables(raw || '');
  if (found.length > 0) {
    const first = found[0];
    const colCount = Math.max(1, first.headers.length);
    return {
      headers: normalizeRowToColumnCount([...first.headers], colCount),
      alignments: Array.from({ length: colCount }, (_, idx) => first.alignments[idx] ?? null),
      rows: first.rows.map((r) => normalizeRowToColumnCount([...r], colCount)),
    };
  }
  return {
    headers: ['Column 1', 'Column 2', 'Column 3'],
    alignments: [null, null, null],
    rows: [
      ['Value 1', 'Value 2', 'Value 3'],
      ['', '', ''],
    ],
  };
}

/**
 * Serialize an `EditableMarkdownTable` back into canonical, clean GFM pipe-table Markdown.
 */
export function serializeMarkdownTable(table: EditableMarkdownTable): string {
  const colCount = Math.max(1, table.headers.length);
  const headers = normalizeRowToColumnCount(table.headers, colCount).map(escapeMarkdownTableCell);
  const aligns = Array.from({ length: colCount }, (_, i) =>
    separatorTokenForAlignment(table.alignments[i] ?? null)
  );
  const lines = [
    `| ${headers.join(' | ')} |`,
    `| ${aligns.join(' | ')} |`,
  ];
  for (const row of table.rows) {
    const cells = normalizeRowToColumnCount(row, colCount).map(escapeMarkdownTableCell);
    lines.push(`| ${cells.join(' | ')} |`);
  }
  return lines.join('\n');
}

/** Update a single cell (`rowIndex === -1` updates header cell; `rowIndex >= 0` updates body row). */
export function updateTableCell(
  table: EditableMarkdownTable,
  rowIndex: number,
  colIndex: number,
  value: string
): EditableMarkdownTable {
  if (colIndex < 0 || colIndex >= table.headers.length) return table;
  if (rowIndex === -1) {
    const headers = [...table.headers];
    headers[colIndex] = value;
    return { ...table, headers };
  }
  if (rowIndex < 0 || rowIndex >= table.rows.length) return table;
  const rows = table.rows.map((r, idx) => {
    if (idx !== rowIndex) return r;
    const next = [...r];
    next[colIndex] = value;
    return next;
  });
  return { ...table, rows };
}

export function insertTableRow(
  table: EditableMarkdownTable,
  atIndex: number = table.rows.length
): EditableMarkdownTable {
  const clamped = Math.max(0, Math.min(table.rows.length, atIndex));
  const blankRow = new Array<string>(table.headers.length).fill('');
  const rows = [...table.rows.slice(0, clamped), blankRow, ...table.rows.slice(clamped)];
  return { ...table, rows };
}

export function deleteTableRow(
  table: EditableMarkdownTable,
  rowIndex: number
): EditableMarkdownTable {
  if (rowIndex < 0 || rowIndex >= table.rows.length) return table;
  return {
    ...table,
    rows: table.rows.filter((_, idx) => idx !== rowIndex),
  };
}

export function duplicateTableRow(
  table: EditableMarkdownTable,
  rowIndex: number
): EditableMarkdownTable {
  if (rowIndex < 0 || rowIndex >= table.rows.length) return table;
  const clone = [...table.rows[rowIndex]];
  const rows = [
    ...table.rows.slice(0, rowIndex + 1),
    clone,
    ...table.rows.slice(rowIndex + 1),
  ];
  return { ...table, rows };
}

export function moveTableRow(
  table: EditableMarkdownTable,
  fromIndex: number,
  toIndex: number
): EditableMarkdownTable {
  if (
    fromIndex < 0 ||
    fromIndex >= table.rows.length ||
    toIndex < 0 ||
    toIndex >= table.rows.length ||
    fromIndex === toIndex
  ) {
    return table;
  }
  const rows = [...table.rows];
  const [moved] = rows.splice(fromIndex, 1);
  rows.splice(toIndex, 0, moved);
  return { ...table, rows };
}

export function insertTableColumn(
  table: EditableMarkdownTable,
  atIndex: number = table.headers.length,
  headerLabel?: string
): EditableMarkdownTable {
  const clamped = Math.max(0, Math.min(table.headers.length, atIndex));
  const label = headerLabel ?? `Column ${table.headers.length + 1}`;
  const headers = [
    ...table.headers.slice(0, clamped),
    label,
    ...table.headers.slice(clamped),
  ];
  const alignments = [
    ...table.alignments.slice(0, clamped),
    null,
    ...table.alignments.slice(clamped),
  ];
  const rows = table.rows.map((r) => [
    ...r.slice(0, clamped),
    '',
    ...r.slice(clamped),
  ]);
  return { headers, alignments, rows };
}

export function deleteTableColumn(
  table: EditableMarkdownTable,
  colIndex: number
): EditableMarkdownTable {
  if (table.headers.length <= 1 || colIndex < 0 || colIndex >= table.headers.length) {
    return table;
  }
  return {
    headers: table.headers.filter((_, i) => i !== colIndex),
    alignments: table.alignments.filter((_, i) => i !== colIndex),
    rows: table.rows.map((r) => r.filter((_, i) => i !== colIndex)),
  };
}

export function moveTableColumn(
  table: EditableMarkdownTable,
  fromIndex: number,
  toIndex: number
): EditableMarkdownTable {
  const n = table.headers.length;
  if (fromIndex < 0 || fromIndex >= n || toIndex < 0 || toIndex >= n || fromIndex === toIndex) {
    return table;
  }
  const reorder = <T>(arr: T[]): T[] => {
    const next = [...arr];
    const [item] = next.splice(fromIndex, 1);
    next.splice(toIndex, 0, item);
    return next;
  };
  return {
    headers: reorder(table.headers),
    alignments: reorder(table.alignments),
    rows: table.rows.map(reorder),
  };
}

export function setColumnAlignment(
  table: EditableMarkdownTable,
  colIndex: number,
  alignment: TableAlignment
): EditableMarkdownTable {
  if (colIndex < 0 || colIndex >= table.headers.length) return table;
  const alignments = [...table.alignments];
  alignments[colIndex] = alignment;
  return { ...table, alignments };
}

export function sortTableByColumn(
  table: EditableMarkdownTable,
  colIndex: number,
  direction: 'asc' | 'desc' = 'asc'
): EditableMarkdownTable {
  if (colIndex < 0 || colIndex >= table.headers.length || table.rows.length <= 1) {
    return table;
  }
  const stripMd = (s: string) => s.replace(/[*_`~[\]]/g, '').trim();
  const mul = direction === 'desc' ? -1 : 1;
  const rows = [...table.rows].sort((a, b) => {
    const av = stripMd(a[colIndex] || '');
    const bv = stripMd(b[colIndex] || '');
    const an = Number(av.replace(/[,$%]/g, ''));
    const bn = Number(bv.replace(/[,$%]/g, ''));
    if (av !== '' && bv !== '' && Number.isFinite(an) && Number.isFinite(bn)) {
      return (an - bn) * mul;
    }
    return av.localeCompare(bv, undefined, { numeric: true, sensitivity: 'base' }) * mul;
  });
  return { ...table, rows };
}
