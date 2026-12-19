import {
  Annotation,
  EditorSelection,
  Facet,
  RangeSetBuilder,
  StateEffect,
  StateField,
  type EditorState,
  type Extension,
  type SelectionRange,
} from '@codemirror/state';
import {
  Decoration,
  EditorView,
  ViewPlugin,
  WidgetType,
  type DecorationSet,
  type ViewUpdate,
} from '@codemirror/view';
import {
  composeBlockMarkdown,
  DEFAULT_INLINE_CANVAS_HEIGHT,
  EMPTY_INLINE_CANVAS_JSON,
  isCanvasFenceHeader,
  parseCanvasFenceHeight,
} from './obsidianEditor.ts';
import {
  DEFAULT_MERMAID_TEMPLATE,
  isMermaidFenceHeader,
} from './mermaidRenderer.ts';
import {
  DEFAULT_MARKDOWN_TABLE_TEMPLATE,
  deleteTableColumn,
  deleteTableRow,
  duplicateTableRow,
  findMarkdownTables,
  insertTableColumn,
  insertTableRow,
  moveTableColumn,
  moveTableRow,
  parseEditableTable,
  renderMarkdownTableHtml,
  serializeMarkdownTable,
  setColumnAlignment,
  sortTableByColumn,
  updateTableCell,
  type EditableMarkdownTable,
  type ParsedMarkdownTable,
  type TableAlignment,
} from './markdownTables.ts';
import { safeHttpUrl } from './urlSafety.ts';
import { trackWidgetHeight, untrackWidgetHeight } from './cmWidgetMeasure.ts';

export interface ParsedCanvasFence {
  /** 0-based ordinal index among all canvas fences in the document */
  ordinal: number;
  /** Document char offset of start of opening ```canvas line */
  from: number;
  /** Document char offset of end of closing ``` line */
  to: number;
  /** 1-based CodeMirror start line number */
  startLine: number;
  /** 1-based CodeMirror end line number */
  endLine: number;
  height: number;
  json: string;
}

/**
 * Scan a Markdown document for all closed fenced canvas blocks (` ```canvas [h=NNN] ` or
 * ` ```metrodeck-canvas `). Pure function so it can be unit-tested in Node without a DOM.
 */
export function findCanvasFences(docText: string): ParsedCanvasFence[] {
  const results: ParsedCanvasFence[] = [];
  const lines = (docText || '').split('\n');
  let offset = 0;
  let openStartLine = -1;
  let openFrom = 0;
  let openHeight = DEFAULT_INLINE_CANVAS_HEIGHT;
  let inOtherFence = false;
  let bodyLines: string[] = [];

  for (let i = 0; i < lines.length; i++) {
    const line = lines[i];
    const lineStart = offset;
    const lineEnd = offset + line.length;
    offset = lineEnd + 1;

    if (openStartLine >= 0) {
      if (/^\s*```\s*$/.test(line)) {
        results.push({
          ordinal: results.length,
          from: openFrom,
          to: lineEnd,
          startLine: openStartLine + 1,
          endLine: i + 1,
          height: openHeight,
          json: bodyLines.join('\n').trim() || EMPTY_INLINE_CANVAS_JSON,
        });
        openStartLine = -1;
        bodyLines = [];
      } else {
        bodyLines.push(line);
      }
      continue;
    }

    if (inOtherFence) {
      if (/^\s*```\s*$/.test(line)) {
        inOtherFence = false;
      }
      continue;
    }

    const openMatch = line.match(/^\s*```([^\n]*)$/);
    if (openMatch) {
      if (isCanvasFenceHeader(line)) {
        openStartLine = i;
        openFrom = lineStart;
        openHeight = parseCanvasFenceHeight(line);
        bodyLines = [];
      } else {
        inOtherFence = true;
      }
    }
  }

  return results;
}

export interface ParsedMermaidFence {
  ordinal: number;
  from: number;
  to: number;
  startLine: number;
  endLine: number;
  code: string;
}

/**
 * Scan a Markdown document for all closed fenced Mermaid blocks (` ```mermaid ... ``` `).
 * Skips other fenced blocks cleanly.
 */
export function findMermaidFences(docText: string): ParsedMermaidFence[] {
  const results: ParsedMermaidFence[] = [];
  const lines = (docText || '').split('\n');
  let offset = 0;
  let openStartLine = -1;
  let openFrom = 0;
  let inOtherFence = false;
  let bodyLines: string[] = [];

  for (let i = 0; i < lines.length; i++) {
    const line = lines[i];
    const lineStart = offset;
    const lineEnd = offset + line.length;
    offset = lineEnd + 1;

    if (openStartLine >= 0) {
      if (/^\s*```\s*$/.test(line)) {
        results.push({
          ordinal: results.length,
          from: openFrom,
          to: lineEnd,
          startLine: openStartLine + 1,
          endLine: i + 1,
          code: bodyLines.join('\n').trim(),
        });
        openStartLine = -1;
        bodyLines = [];
      } else {
        bodyLines.push(line);
      }
      continue;
    }

    if (inOtherFence) {
      if (/^\s*```\s*$/.test(line)) {
        inOtherFence = false;
      }
      continue;
    }

    if (/^\s*```/.test(line)) {
      if (isMermaidFenceHeader(line)) {
        openStartLine = i;
        openFrom = lineStart;
        bodyLines = [];
      } else {
        inOtherFence = true;
      }
    }
  }

  return results;
}

export const externalSyncAnnotation = Annotation.define<boolean>();

export const toggleCanvasJsonEffect = StateEffect.define<number>();
export const setExpandedCanvasOrdinalEffect = StateEffect.define<number | null>();
export const toggleMermaidCodeEffect = StateEffect.define<number>();
export const setEditorFocusedEffect = StateEffect.define<boolean>();
export const toggleTableRawEffect = StateEffect.define<number>();
export const openTableVisualEffect = StateEffect.define<{
  ordinal: number;
  row: number;
  col: number;
}>();
export const hideTableVisualForSelectionEffect = StateEffect.define<number>();
export const closeTableVisualEffect = StateEffect.define<null>();

export interface LineClassEntry {
  /** 1-based CodeMirror line number */
  lineNumber: number;
  /** 0-based MarkdownBlock index (for SpecFlow/ProjectsView DOM attribute parity) */
  blockIdx: number;
  className: string;
}

export const setLineClassesEffect = StateEffect.define<LineClassEntry[]>();

export interface ObsidianCanvasHostBridge {
  mountCanvasCard: (
    container: HTMLElement,
    params: {
      ordinal: number;
      json: string;
      height: number;
      expanded: boolean;
      onUpdateJson: (nextJson: string) => void;
      onUpdateHeight: (nextHeight: number) => void;
      onExpand: () => void;
      onToggleJson: () => void;
      onDelete: () => void;
    }
  ) => void;
  unmountCanvasCard: (container: HTMLElement) => void;
  onExpandCanvas: (ordinal: number) => void;
}

export interface ObsidianMermaidHostBridge {
  mountMermaidCard: (
    container: HTMLElement,
    params: {
      ordinal: number;
      code: string;
      onEditCode: () => void;
      onDelete: () => void;
    }
  ) => void;
  unmountMermaidCard: (container: HTMLElement) => void;
}

export interface ObsidianEditorCallbacks {
  onOpenWikilink?: (target: string) => void;
  onOpenExternalLink?: (href: string) => void;
  canvasBridge?: ObsidianCanvasHostBridge;
  mermaidBridge?: ObsidianMermaidHostBridge;
}

export const obsidianCallbacksFacet = Facet.define<
  ObsidianEditorCallbacks,
  ObsidianEditorCallbacks
>({
  combine: (vals) => vals[vals.length - 1] ?? {},
});

class InlineCanvasBlockWidget extends WidgetType {
  readonly ordinal: number;
  readonly json: string;
  readonly height: number;
  readonly expanded: boolean;
  readonly bridge: ObsidianCanvasHostBridge;

  constructor(
    ordinal: number,
    json: string,
    height: number,
    expanded: boolean,
    bridge: ObsidianCanvasHostBridge
  ) {
    super();
    this.ordinal = ordinal;
    this.json = json;
    this.height = height;
    this.expanded = expanded;
    this.bridge = bridge;
  }

  eq(other: InlineCanvasBlockWidget): boolean {
    return (
      other instanceof InlineCanvasBlockWidget &&
      other.ordinal === this.ordinal &&
      other.json === this.json &&
      other.height === this.height &&
      other.expanded === this.expanded
    );
  }

  private renderInto(container: HTMLElement, view: EditorView) {
    const ordinal = this.ordinal;
    const findLive = () => findCanvasFences(view.state.doc.toString())[ordinal] ?? null;

    this.bridge.mountCanvasCard(container, {
      ordinal,
      json: this.json,
      height: this.height,
      expanded: this.expanded,
      onUpdateJson: (nextJson: string) => {
        const live = findLive();
        if (!live) return;
        const replacement = composeBlockMarkdown(
          { kind: 'canvas', indent: '', height: live.height, inner: nextJson },
          nextJson
        );
        if (view.state.sliceDoc(live.from, live.to) === replacement) return;
        view.dispatch({
          changes: { from: live.from, to: live.to, insert: replacement },
        });
      },
      onUpdateHeight: (nextHeight: number) => {
        const live = findLive();
        if (!live) return;
        const clamped = Math.round(Math.max(220, Math.min(820, nextHeight)));
        const replacement = composeBlockMarkdown(
          { kind: 'canvas', indent: '', height: clamped, inner: live.json },
          live.json
        );
        if (view.state.sliceDoc(live.from, live.to) === replacement) return;
        view.dispatch({
          changes: { from: live.from, to: live.to, insert: replacement },
        });
      },
      onExpand: () => {
        this.bridge.onExpandCanvas(ordinal);
      },
      onToggleJson: () => {
        view.dispatch({ effects: toggleCanvasJsonEffect.of(ordinal) });
        const live = findLive();
        if (live) {
          view.focus();
          view.dispatch({ selection: EditorSelection.cursor(live.from) });
        }
      },
      onDelete: () => {
        const live = findLive();
        if (!live) return;
        const docLen = view.state.doc.length;
        // Also eat a single trailing newline so deleting doesn't leave an extra blank gap
        const removeTo =
          live.to < docLen && view.state.sliceDoc(live.to, live.to + 1) === '\n'
            ? live.to + 1
            : live.to;
        const removeFrom =
          removeTo === live.to && live.from > 0 && view.state.sliceDoc(live.from - 1, live.from) === '\n'
            ? live.from - 1
            : live.from;
        view.dispatch({
          changes: { from: removeFrom, to: removeTo, insert: '' },
          selection: EditorSelection.cursor(Math.min(removeFrom, view.state.doc.length - (removeTo - removeFrom))),
        });
        view.focus();
      },
    });
  }

  toDOM(view: EditorView): HTMLElement {
    const wrap = document.createElement('div');
    wrap.className = 'cm-obs-canvas-host';
    wrap.contentEditable = 'false';
    this.renderInto(wrap, view);
    trackWidgetHeight(wrap, view);
    return wrap;
  }

  updateDOM(dom: HTMLElement, view: EditorView): boolean {
    this.renderInto(dom, view);
    return true;
  }

  destroy(dom: HTMLElement): void {
    untrackWidgetHeight(dom);
    this.bridge.unmountCanvasCard(dom);
  }

  ignoreEvent(): boolean {
    return true;
  }
}

class CanvasJsonBannerWidget extends WidgetType {
  readonly ordinal: number;

  constructor(ordinal: number) {
    super();
    this.ordinal = ordinal;
  }

  eq(other: CanvasJsonBannerWidget): boolean {
    return other instanceof CanvasJsonBannerWidget && other.ordinal === this.ordinal;
  }

  toDOM(view: EditorView): HTMLElement {
    const btn = document.createElement('button');
    btn.type = 'button';
    btn.className = 'cm-obs-canvas-json-done';
    btn.textContent = 'Render Canvas';
    btn.onmousedown = (ev) => {
      ev.preventDefault();
      ev.stopPropagation();
      view.dispatch({ effects: toggleCanvasJsonEffect.of(this.ordinal) });
    };
    return btn;
  }

  ignoreEvent(): boolean {
    return true;
  }
}

interface CanvasFieldState {
  rawJsonOrdinals: Set<number>;
  expandedOrdinal: number | null;
  decorations: DecorationSet;
}

function buildCanvasDecorations(
  state: EditorState,
  rawJsonOrdinals: Set<number>,
  expandedOrdinal: number | null
): DecorationSet {
  const bridge = state.facet(obsidianCallbacksFacet).canvasBridge;
  if (!bridge) return Decoration.none;
  const fences = findCanvasFences(state.doc.toString());
  if (fences.length === 0) return Decoration.none;

  const builder = new RangeSetBuilder<Decoration>();
  for (const fence of fences) {
    if (rawJsonOrdinals.has(fence.ordinal)) {
      const openLine = state.doc.line(fence.startLine);
      builder.add(
        openLine.to,
        openLine.to,
        Decoration.widget({
          widget: new CanvasJsonBannerWidget(fence.ordinal),
          side: 1,
        })
      );
      continue;
    }
    builder.add(
      fence.from,
      fence.to,
      Decoration.replace({
        block: true,
        widget: new InlineCanvasBlockWidget(
          fence.ordinal,
          fence.json,
          fence.height,
          expandedOrdinal === fence.ordinal,
          bridge
        ),
      })
    );
  }
  return builder.finish();
}

export const obsidianCanvasField = StateField.define<CanvasFieldState>({
  create(state) {
    const rawJsonOrdinals = new Set<number>();
    return {
      rawJsonOrdinals,
      expandedOrdinal: null,
      decorations: buildCanvasDecorations(state, rawJsonOrdinals, null),
    };
  },
  update(value, tr) {
    let rawJsonOrdinals = value.rawJsonOrdinals;
    let expandedOrdinal = value.expandedOrdinal;
    let changed = tr.docChanged;

    for (const eff of tr.effects) {
      if (eff.is(toggleCanvasJsonEffect)) {
        rawJsonOrdinals = new Set(rawJsonOrdinals);
        if (rawJsonOrdinals.has(eff.value)) rawJsonOrdinals.delete(eff.value);
        else rawJsonOrdinals.add(eff.value);
        changed = true;
      } else if (eff.is(setExpandedCanvasOrdinalEffect)) {
        if (expandedOrdinal !== eff.value) {
          expandedOrdinal = eff.value;
          changed = true;
        }
      }
    }

    if (!changed) return value;
    return {
      rawJsonOrdinals,
      expandedOrdinal,
      decorations: buildCanvasDecorations(tr.state, rawJsonOrdinals, expandedOrdinal),
    };
  },
  provide: (field) => EditorView.decorations.from(field, (v) => v.decorations),
});

class InlineMermaidBlockWidget extends WidgetType {
  readonly ordinal: number;
  readonly code: string;
  readonly bridge: ObsidianMermaidHostBridge;

  constructor(ordinal: number, code: string, bridge: ObsidianMermaidHostBridge) {
    super();
    this.ordinal = ordinal;
    this.code = code;
    this.bridge = bridge;
  }

  eq(other: InlineMermaidBlockWidget): boolean {
    return (
      other instanceof InlineMermaidBlockWidget &&
      other.ordinal === this.ordinal &&
      other.code === this.code
    );
  }

  private renderInto(container: HTMLElement, view: EditorView) {
    const ordinal = this.ordinal;
    const findLive = () => findMermaidFences(view.state.doc.toString())[ordinal] ?? null;

    this.bridge.mountMermaidCard(container, {
      ordinal,
      code: this.code,
      onEditCode: () => {
        view.dispatch({ effects: toggleMermaidCodeEffect.of(ordinal) });
        const live = findLive();
        if (live) {
          const codeLine = Math.min(view.state.doc.lines, live.startLine + 1);
          view.focus();
          view.dispatch({ selection: EditorSelection.cursor(view.state.doc.line(codeLine).from) });
        }
      },
      onDelete: () => {
        const live = findLive();
        if (!live) return;
        const docLen = view.state.doc.length;
        const removeTo =
          live.to < docLen && view.state.sliceDoc(live.to, live.to + 1) === '\n'
            ? live.to + 1
            : live.to;
        const removeFrom =
          removeTo === live.to && live.from > 0 && view.state.sliceDoc(live.from - 1, live.from) === '\n'
            ? live.from - 1
            : live.from;
        view.dispatch({
          changes: { from: removeFrom, to: removeTo, insert: '' },
          selection: EditorSelection.cursor(
            Math.min(removeFrom, view.state.doc.length - (removeTo - removeFrom))
          ),
        });
        view.focus();
      },
    });
  }

  toDOM(view: EditorView): HTMLElement {
    const wrap = document.createElement('div');
    wrap.className = 'cm-obs-canvas-host';
    wrap.contentEditable = 'false';
    this.renderInto(wrap, view);
    // The diagram itself arrives several frames later, so this is the widget the stale height map
    // was most visible under.
    trackWidgetHeight(wrap, view);
    return wrap;
  }

  updateDOM(dom: HTMLElement, view: EditorView): boolean {
    this.renderInto(dom, view);
    return true;
  }

  destroy(dom: HTMLElement): void {
    untrackWidgetHeight(dom);
    this.bridge.unmountMermaidCard(dom);
  }

  ignoreEvent(): boolean {
    return true;
  }
}

class MermaidCodeBannerWidget extends WidgetType {
  readonly ordinal: number;

  constructor(ordinal: number) {
    super();
    this.ordinal = ordinal;
  }

  eq(other: MermaidCodeBannerWidget): boolean {
    return other instanceof MermaidCodeBannerWidget && other.ordinal === this.ordinal;
  }

  toDOM(view: EditorView): HTMLElement {
    const btn = document.createElement('button');
    btn.type = 'button';
    btn.className = 'cm-obs-canvas-json-done';
    btn.textContent = 'Render Diagram';
    btn.onmousedown = (ev) => {
      ev.preventDefault();
      ev.stopPropagation();
      view.dispatch({ effects: toggleMermaidCodeEffect.of(this.ordinal) });
    };
    return btn;
  }

  ignoreEvent(): boolean {
    return true;
  }
}

interface MermaidFieldState {
  rawCodeOrdinals: Set<number>;
  decorations: DecorationSet;
}

function buildMermaidDecorations(
  state: EditorState,
  rawCodeOrdinals: Set<number>
): DecorationSet {
  const bridge = state.facet(obsidianCallbacksFacet).mermaidBridge;
  if (!bridge) return Decoration.none;
  const fences = findMermaidFences(state.doc.toString());
  if (fences.length === 0) return Decoration.none;

  const builder = new RangeSetBuilder<Decoration>();
  for (const fence of fences) {
    if (rawCodeOrdinals.has(fence.ordinal)) {
      const openLine = state.doc.line(fence.startLine);
      builder.add(
        openLine.to,
        openLine.to,
        Decoration.widget({
          widget: new MermaidCodeBannerWidget(fence.ordinal),
          side: 1,
        })
      );
      continue;
    }
    builder.add(
      fence.from,
      fence.to,
      Decoration.replace({
        block: true,
        widget: new InlineMermaidBlockWidget(fence.ordinal, fence.code, bridge),
      })
    );
  }
  return builder.finish();
}

export const obsidianMermaidField = StateField.define<MermaidFieldState>({
  create(state) {
    const rawCodeOrdinals = new Set<number>();
    return {
      rawCodeOrdinals,
      decorations: buildMermaidDecorations(state, rawCodeOrdinals),
    };
  },
  update(value, tr) {
    let rawCodeOrdinals = value.rawCodeOrdinals;
    let changed = tr.docChanged;
    for (const eff of tr.effects) {
      if (eff.is(toggleMermaidCodeEffect)) {
        rawCodeOrdinals = new Set(rawCodeOrdinals);
        if (rawCodeOrdinals.has(eff.value)) rawCodeOrdinals.delete(eff.value);
        else rawCodeOrdinals.add(eff.value);
        changed = true;
      }
    }
    if (!changed) return value;
    return {
      rawCodeOrdinals,
      decorations: buildMermaidDecorations(tr.state, rawCodeOrdinals),
    };
  },
  provide: (field) => EditorView.decorations.from(field, (v) => v.decorations),
});

class InlineMarkdownTableWidget extends WidgetType {
  readonly ordinal: number;
  readonly startLine: number;
  readonly html: string;
  readonly raw: string;

  constructor(ordinal: number, startLine: number, html: string, raw: string) {
    super();
    this.ordinal = ordinal;
    this.startLine = startLine;
    this.html = html;
    this.raw = raw;
  }

  eq(other: InlineMarkdownTableWidget): boolean {
    return (
      other instanceof InlineMarkdownTableWidget &&
      other.ordinal === this.ordinal &&
      other.startLine === this.startLine &&
      other.raw === this.raw
    );
  }

  private renderInto(wrap: HTMLElement, view: EditorView) {
    wrap.innerHTML = '';

    const editBtn = document.createElement('button');
    editBtn.type = 'button';
    editBtn.className = 'cm-obs-table-edit-btn';
    editBtn.title = 'Edit table visually';
    editBtn.textContent = 'Edit Table';
    editBtn.onmousedown = (ev) => {
      ev.preventDefault();
      ev.stopPropagation();
      const targetLineNum = Math.min(view.state.doc.lines, Math.max(1, this.startLine));
      const line = view.state.doc.line(targetLineNum);
      view.dispatch({
        selection: EditorSelection.cursor(line.from),
        effects: [
          setEditorFocusedEffect.of(true),
          openTableVisualEffect.of({ ordinal: this.ordinal, row: 0, col: 0 }),
        ],
      });
    };
    wrap.appendChild(editBtn);

    const body = document.createElement('div');
    body.className = 'cm-obs-table-body';
    body.innerHTML = this.html;
    body.onmousedown = (ev) => {
      const target = ev.target as HTMLElement | null;
      // Let link / wikilink clicks pass through without forcing edit mode
      const wiki = target?.closest('[data-wikilink]') as HTMLElement | null;
      if (wiki?.dataset.wikilink) {
        ev.preventDefault();
        ev.stopPropagation();
        view.state.facet(obsidianCallbacksFacet).onOpenWikilink?.(wiki.dataset.wikilink);
        return;
      }
      const link = target?.closest('a[data-href]') as HTMLElement | null;
      if (link?.dataset.href) {
        ev.stopPropagation();
        const cb = view.state.facet(obsidianCallbacksFacet).onOpenExternalLink;
        if (cb) {
          ev.preventDefault();
          cb(link.dataset.href);
        }
        return;
      }

      ev.preventDefault();
      ev.stopPropagation();
      const cellEl = target?.closest('th[data-table-col], td[data-table-col]') as HTMLElement | null;
      const clickedRow = cellEl ? Number(cellEl.dataset.tableRow ?? '0') : 0;
      const clickedCol = cellEl ? Number(cellEl.dataset.tableCol ?? '0') : 0;
      const rowEl = target?.closest('tr[data-table-line]') as HTMLElement | null;
      const requestedLine = Number(rowEl?.dataset.tableLine || this.startLine);
      const targetLineNum = Math.min(
        view.state.doc.lines,
        Math.max(1, Number.isFinite(requestedLine) ? requestedLine : this.startLine)
      );
      const line = view.state.doc.line(targetLineNum);
      view.dispatch({
        selection: EditorSelection.cursor(line.from),
        effects: [
          setEditorFocusedEffect.of(true),
          openTableVisualEffect.of({
            ordinal: this.ordinal,
            row: Number.isFinite(clickedRow) ? clickedRow : 0,
            col: Number.isFinite(clickedCol) ? clickedCol : 0,
          }),
        ],
      });
    };
    wrap.appendChild(body);
  }

  toDOM(view: EditorView): HTMLElement {
    const wrap = document.createElement('div');
    wrap.className = 'cm-obs-table-card';
    wrap.contentEditable = 'false';
    this.renderInto(wrap, view);
    // Built synchronously, but its height still moves: the cells re-wrap whenever the editor is
    // resized or the pane is split.
    trackWidgetHeight(wrap, view);
    return wrap;
  }

  updateDOM(dom: HTMLElement, view: EditorView): boolean {
    this.renderInto(dom, view);
    return true;
  }

  destroy(dom: HTMLElement): void {
    untrackWidgetHeight(dom);
  }

  ignoreEvent(): boolean {
    return true;
  }
}

function autoSizeTableTextarea(el: HTMLTextAreaElement) {
  el.style.height = 'auto';
  el.style.height = `${Math.max(24, el.scrollHeight)}px`;
}

/**
 * Interactive visual GFM table editor widget rendered in place when a Markdown table is selected.
 * Supports fast spreadsheet-style cell navigation (Tab auto-appends rows, Enter moves down,
 * Alt+Arrows reorder rows/columns), 1-click add/delete/duplicate/align/sort controls, and
 * a "Raw MD" button that hides this editor for the current selection period until deselected.
 */
class InteractiveMarkdownTableWidget extends WidgetType {
  readonly ordinal: number;
  readonly startLine: number;
  readonly raw: string;
  readonly initialCell: { row: number; col: number } | null;

  constructor(
    ordinal: number,
    startLine: number,
    raw: string,
    initialCell: { row: number; col: number } | null
  ) {
    super();
    this.ordinal = ordinal;
    this.startLine = startLine;
    this.raw = raw;
    this.initialCell = initialCell;
  }

  eq(other: InteractiveMarkdownTableWidget): boolean {
    return (
      other instanceof InteractiveMarkdownTableWidget &&
      other.ordinal === this.ordinal &&
      other.raw === this.raw
    );
  }

  private commitTable(
    view: EditorView,
    nextTable: EditableMarkdownTable,
    focusCell?: { row: number; col: number }
  ) {
    const live = findMarkdownTables(view.state.doc.toString())[this.ordinal];
    if (!live) return;
    const nextRaw = serializeMarkdownTable(nextTable);
    if (nextRaw === live.raw) return;
    const anchorPos = Math.min(live.from, view.state.doc.length);
    view.dispatch({
      changes: { from: live.from, to: live.to, insert: nextRaw },
      selection: EditorSelection.cursor(anchorPos),
      effects: focusCell
        ? openTableVisualEffect.of({
            ordinal: this.ordinal,
            row: focusCell.row,
            col: focusCell.col,
          })
        : undefined,
    });
  }

  private renderEditor(
    wrap: HTMLElement,
    view: EditorView,
    focusTarget?: { row: number; col: number } | null
  ) {
    const stateObj =
      ((wrap as unknown as Record<string, unknown>).__aeTableState as
        | {
            activeRow: number;
            activeCol: number;
            sortDir: 'asc' | 'desc';
            lastRaw: string;
            isRerendering?: boolean;
          }
        | undefined) ?? {
        activeRow: this.initialCell?.row ?? 0,
        activeCol: this.initialCell?.col ?? 0,
        sortDir: 'asc' as const,
        lastRaw: '',
        isRerendering: false,
      };
    (wrap as unknown as Record<string, unknown>).__aeTableState = stateObj;

    const table = parseEditableTable(this.raw);
    const colCount = table.headers.length;
    const rowCount = table.rows.length;

    if (focusTarget) {
      stateObj.activeRow = Math.max(-1, Math.min(rowCount - 1, focusTarget.row));
      stateObj.activeCol = Math.max(0, Math.min(colCount - 1, focusTarget.col));
    } else {
      stateObj.activeRow = Math.max(-1, Math.min(rowCount - 1, stateObj.activeRow));
      stateObj.activeCol = Math.max(0, Math.min(colCount - 1, stateObj.activeCol));
    }

    // If user is actively typing inside one of our textareas and raw matches what we just wrote,
    // keep the DOM untouched so caret position & selection stay 100% undisturbed.
    const activeEl = typeof document !== 'undefined' ? document.activeElement : null;
    const hadFocusInsideWrap = Boolean(activeEl && wrap.contains(activeEl));
    if (
      activeEl instanceof HTMLTextAreaElement &&
      hadFocusInsideWrap &&
      !focusTarget &&
      stateObj.lastRaw === this.raw
    ) {
      return;
    }
    stateObj.lastRaw = this.raw;

    stateObj.isRerendering = true;
    try {
      wrap.innerHTML = '';

    const focusCellInDom = (r: number, c: number) => {
      const clampedR = Math.max(-1, Math.min(rowCount - 1, r));
      const clampedC = Math.max(0, Math.min(colCount - 1, c));
      stateObj.activeRow = clampedR;
      stateObj.activeCol = clampedC;
      const cellInput = wrap.querySelector<HTMLTextAreaElement>(
        `textarea[data-r="${clampedR}"][data-c="${clampedC}"]`
      );
      if (cellInput) {
        cellInput.focus();
        cellInput.setSelectionRange(cellInput.value.length, cellInput.value.length);
      }
    };

    const getLatestTable = (): EditableMarkdownTable => {
      const live = findMarkdownTables(view.state.doc.toString())[this.ordinal];
      return parseEditableTable(live ? live.raw : this.raw);
    };

    const applyStructuralOp = (
      fn: (t: EditableMarkdownTable) => EditableMarkdownTable,
      nextFocus: { row: number; col: number }
    ) => {
      const next = fn(getLatestTable());
      stateObj.lastRaw = ''; // force structural DOM refresh
      this.commitTable(view, next, nextFocus);
    };

    // ---- Top Toolbar ----
    const bar = document.createElement('div');
    bar.className = 'cm-obs-te-bar';

    const badge = document.createElement('span');
    badge.className = 'cm-obs-te-badge';
    badge.textContent = `Table · ${colCount}×${rowCount}`;
    bar.appendChild(badge);

    const makeBtn = (
      label: string,
      title: string,
      testId: string,
      onClick: () => void,
      extraClass = ''
    ) => {
      const b = document.createElement('button');
      b.type = 'button';
      b.className = `cm-obs-te-btn${extraClass ? ` ${extraClass}` : ''}`;
      b.title = title;
      b.textContent = label;
      b.setAttribute('data-testid', testId);
      b.onmousedown = (ev) => {
        ev.preventDefault();
        ev.stopPropagation();
        onClick();
      };
      return b;
    };

    const addSep = () => {
      const s = document.createElement('span');
      s.className = 'cm-obs-te-sep';
      bar.appendChild(s);
    };

    // Fast add row / col
    bar.appendChild(
      makeBtn('+ Row', 'Insert row below active row', 'md-table-add-row', () => {
        const insertAt = stateObj.activeRow < 0 ? 0 : stateObj.activeRow + 1;
        applyStructuralOp((t) => insertTableRow(t, insertAt), {
          row: insertAt,
          col: stateObj.activeCol,
        });
      })
    );
    bar.appendChild(
      makeBtn('+ Col', 'Insert column to the right', 'md-table-add-col', () => {
        const insertAt = stateObj.activeCol + 1;
        applyStructuralOp((t) => insertTableColumn(t, insertAt), {
          row: stateObj.activeRow,
          col: insertAt,
        });
      })
    );

    addSep();

    // Alignment controls for active column
    const currentAlign: TableAlignment = table.alignments[stateObj.activeCol] ?? null;
    for (const [al, lbl] of [
      ['left', 'L'],
      ['center', 'C'],
      ['right', 'R'],
    ] as Array<[TableAlignment, string]>) {
      bar.appendChild(
        makeBtn(
          lbl,
          `Align column ${al}`,
          `md-table-align-${al}`,
          () => {
            applyStructuralOp(
              (t) => setColumnAlignment(t, stateObj.activeCol, currentAlign === al ? null : al),
              { row: stateObj.activeRow, col: stateObj.activeCol }
            );
          },
          currentAlign === al ? 'is-active' : ''
        )
      );
    }

    bar.appendChild(
      makeBtn('Sort', 'Sort rows by active column', 'md-table-sort-col', () => {
        const dir = stateObj.sortDir;
        stateObj.sortDir = dir === 'asc' ? 'desc' : 'asc';
        applyStructuralOp((t) => sortTableByColumn(t, stateObj.activeCol, dir), {
          row: stateObj.activeRow,
          col: stateObj.activeCol,
        });
      })
    );

    addSep();

    // Row & column reorder / clone / delete
    bar.appendChild(
      makeBtn('↑', 'Move active row up (Alt+Up)', 'md-table-row-up', () => {
        if (stateObj.activeRow <= 0) return;
        const target = stateObj.activeRow - 1;
        applyStructuralOp((t) => moveTableRow(t, stateObj.activeRow, target), {
          row: target,
          col: stateObj.activeCol,
        });
      })
    );
    bar.appendChild(
      makeBtn('↓', 'Move active row down (Alt+Down)', 'md-table-row-down', () => {
        if (stateObj.activeRow < 0 || stateObj.activeRow >= rowCount - 1) return;
        const target = stateObj.activeRow + 1;
        applyStructuralOp((t) => moveTableRow(t, stateObj.activeRow, target), {
          row: target,
          col: stateObj.activeCol,
        });
      })
    );
    bar.appendChild(
      makeBtn('Dup Row', 'Duplicate active row', 'md-table-dup-row', () => {
        if (stateObj.activeRow < 0) return;
        applyStructuralOp((t) => duplicateTableRow(t, stateObj.activeRow), {
          row: stateObj.activeRow + 1,
          col: stateObj.activeCol,
        });
      })
    );
    bar.appendChild(
      makeBtn(
        '- Row',
        'Delete active row',
        'md-table-del-row',
        () => {
          if (stateObj.activeRow < 0 || rowCount <= 0) return;
          const nextRow = Math.max(-1, Math.min(rowCount - 2, stateObj.activeRow));
          applyStructuralOp((t) => deleteTableRow(t, stateObj.activeRow), {
            row: nextRow,
            col: stateObj.activeCol,
          });
        },
        'cm-obs-te-btn--danger'
      )
    );
    bar.appendChild(
      makeBtn(
        '- Col',
        'Delete active column',
        'md-table-del-col',
        () => {
          if (colCount <= 1) return;
          const nextCol = Math.max(0, Math.min(colCount - 2, stateObj.activeCol));
          applyStructuralOp((t) => deleteTableColumn(t, stateObj.activeCol), {
            row: stateObj.activeRow,
            col: nextCol,
          });
        },
        'cm-obs-te-btn--danger'
      )
    );

    const spacer = document.createElement('span');
    spacer.className = 'cm-obs-te-spacer';
    bar.appendChild(spacer);

    // Hide visual editor for THIS selection period -> show raw Markdown
    bar.appendChild(
      makeBtn(
        'Raw MD',
        'Hide visual editor for this selection and edit raw Markdown',
        'md-table-hide-editor-btn',
        () => {
          const live = findMarkdownTables(view.state.doc.toString())[this.ordinal];
          const cursorPos = live ? live.from : view.state.selection.main.head;
          view.focus();
          view.dispatch({
            selection: EditorSelection.cursor(cursorPos),
            effects: [
              setEditorFocusedEffect.of(true),
              hideTableVisualForSelectionEffect.of(this.ordinal),
            ],
          });
        }
      )
    );

    // Done -> collapse back to formatted HTML table
    bar.appendChild(
      makeBtn(
        'Done',
        'Finish editing table',
        'md-table-done-btn',
        () => {
          const live = findMarkdownTables(view.state.doc.toString())[this.ordinal];
          if (!live) {
            view.dispatch({ effects: closeTableVisualEffect.of(null) });
            return;
          }
          if (live.to >= view.state.doc.length) {
            view.dispatch({
              changes: { from: view.state.doc.length, to: view.state.doc.length, insert: '\n' },
              selection: EditorSelection.cursor(view.state.doc.length + 1),
              effects: closeTableVisualEffect.of(null),
            });
          } else {
            view.dispatch({
              selection: EditorSelection.cursor(Math.min(view.state.doc.length, live.to + 1)),
              effects: closeTableVisualEffect.of(null),
            });
          }
          view.focus();
        },
        'cm-obs-te-btn--primary'
      )
    );

    wrap.appendChild(bar);

    // ---- Interactive Spreadsheet Grid ----
    const scrollWrap = document.createElement('div');
    scrollWrap.className = 'cm-obs-te-scroll';

    const tbl = document.createElement('table');
    tbl.className = 'cm-obs-te-grid';

    const buildCellInput = (rIdx: number, cIdx: number, val: string, isHeader: boolean) => {
      const ta = document.createElement('textarea');
      ta.rows = 1;
      ta.className = isHeader ? 'cm-obs-te-input cm-obs-te-input--head' : 'cm-obs-te-input';
      ta.value = val;
      ta.placeholder = isHeader ? `Column ${cIdx + 1}` : '…';
      ta.setAttribute('data-r', String(rIdx));
      ta.setAttribute('data-c', String(cIdx));
      ta.setAttribute('data-testid', isHeader ? `md-table-head-${cIdx}` : `md-table-cell-${rIdx}-${cIdx}`);
      const align = table.alignments[cIdx];
      if (align) ta.style.textAlign = align;

      ta.onfocus = () => {
        stateObj.activeRow = rIdx;
        stateObj.activeCol = cIdx;
        wrap.querySelectorAll('.is-cell-active').forEach((el) => el.classList.remove('is-cell-active'));
        ta.parentElement?.classList.add('is-cell-active');
      };

      ta.oninput = () => {
        autoSizeTableTextarea(ta);
        const updated = updateTableCell(getLatestTable(), rIdx, cIdx, ta.value);
        const serialized = serializeMarkdownTable(updated);
        stateObj.lastRaw = serialized;
        const live = findMarkdownTables(view.state.doc.toString())[this.ordinal];
        if (!live || live.raw === serialized) return;
        view.dispatch({
          changes: { from: live.from, to: live.to, insert: serialized },
          selection: EditorSelection.cursor(live.from),
        });
      };

      ta.onkeydown = (ev) => {
        // Alt+Arrow moves rows/columns rapidly
        if (ev.altKey && !ev.ctrlKey && !ev.metaKey) {
          if (ev.key === 'ArrowUp' && rIdx > 0) {
            ev.preventDefault();
            applyStructuralOp((t) => moveTableRow(t, rIdx, rIdx - 1), { row: rIdx - 1, col: cIdx });
            return;
          }
          if (ev.key === 'ArrowDown' && rIdx >= 0 && rIdx < rowCount - 1) {
            ev.preventDefault();
            applyStructuralOp((t) => moveTableRow(t, rIdx, rIdx + 1), { row: rIdx + 1, col: cIdx });
            return;
          }
          if (ev.key === 'ArrowLeft' && cIdx > 0) {
            ev.preventDefault();
            applyStructuralOp((t) => moveTableColumn(t, cIdx, cIdx - 1), { row: rIdx, col: cIdx - 1 });
            return;
          }
          if (ev.key === 'ArrowRight' && cIdx < colCount - 1) {
            ev.preventDefault();
            applyStructuralOp((t) => moveTableColumn(t, cIdx, cIdx + 1), { row: rIdx, col: cIdx + 1 });
            return;
          }
        }

        if (ev.key === 'Tab') {
          ev.preventDefault();
          ev.stopPropagation();
          if (ev.shiftKey) {
            if (cIdx > 0) focusCellInDom(rIdx, cIdx - 1);
            else if (rIdx > -1) focusCellInDom(rIdx - 1, colCount - 1);
          } else {
            if (cIdx < colCount - 1) {
              focusCellInDom(rIdx, cIdx + 1);
            } else if (rIdx < rowCount - 1) {
              focusCellInDom(rIdx + 1, 0);
            } else {
              // Tab in very last cell auto-appends a fresh row!
              applyStructuralOp((t) => insertTableRow(t, t.rows.length), {
                row: rowCount,
                col: 0,
              });
            }
          }
          return;
        }

        if (ev.key === 'Enter' && !ev.shiftKey) {
          ev.preventDefault();
          ev.stopPropagation();
          if (rIdx < rowCount - 1) {
            focusCellInDom(rIdx + 1, cIdx);
          } else {
            applyStructuralOp((t) => insertTableRow(t, t.rows.length), {
              row: rowCount,
              col: cIdx,
            });
          }
          return;
        }

        if (ev.key === 'Escape') {
          ev.preventDefault();
          ev.stopPropagation();
          const live = findMarkdownTables(view.state.doc.toString())[this.ordinal];
          if (live && live.to < view.state.doc.length) {
            view.dispatch({
              selection: EditorSelection.cursor(live.to + 1),
              effects: closeTableVisualEffect.of(null),
            });
          } else {
            view.dispatch({ effects: closeTableVisualEffect.of(null) });
          }
          view.focus();
        }
      };

      requestAnimationFrame(() => autoSizeTableTextarea(ta));
      return ta;
    };

    const thead = document.createElement('thead');
    const headTr = document.createElement('tr');
    table.headers.forEach((hText, cIdx) => {
      const th = document.createElement('th');
      th.className = 'cm-obs-te-th';
      if (stateObj.activeRow === -1 && stateObj.activeCol === cIdx) {
        th.classList.add('is-cell-active');
      }
      th.appendChild(buildCellInput(-1, cIdx, hText, true));
      headTr.appendChild(th);
    });
    // Right-edge quick "+ Col" button inside header row
    const addColTh = document.createElement('th');
    addColTh.className = 'cm-obs-te-edge-col';
    const edgeColBtn = document.createElement('button');
    edgeColBtn.type = 'button';
    edgeColBtn.className = 'cm-obs-te-edge-btn';
    edgeColBtn.title = 'Append column';
    edgeColBtn.textContent = '+';
    edgeColBtn.onmousedown = (ev) => {
      ev.preventDefault();
      ev.stopPropagation();
      applyStructuralOp((t) => insertTableColumn(t, t.headers.length), {
        row: -1,
        col: colCount,
      });
    };
    addColTh.appendChild(edgeColBtn);
    headTr.appendChild(addColTh);
    thead.appendChild(headTr);
    tbl.appendChild(thead);

    const tbody = document.createElement('tbody');
    table.rows.forEach((row, rIdx) => {
      const tr = document.createElement('tr');
      row.forEach((cellVal, cIdx) => {
        const td = document.createElement('td');
        td.className = 'cm-obs-te-td';
        if (stateObj.activeRow === rIdx && stateObj.activeCol === cIdx) {
          td.classList.add('is-cell-active');
        }
        td.appendChild(buildCellInput(rIdx, cIdx, cellVal, false));
        tr.appendChild(td);
      });
      const rowActTd = document.createElement('td');
      rowActTd.className = 'cm-obs-te-edge-col';
      const delRowBtn = document.createElement('button');
      delRowBtn.type = 'button';
      delRowBtn.className = 'cm-obs-te-edge-del';
      delRowBtn.title = 'Delete this row';
      delRowBtn.textContent = '×';
      delRowBtn.onmousedown = (ev) => {
        ev.preventDefault();
        ev.stopPropagation();
        applyStructuralOp((t) => deleteTableRow(t, rIdx), {
          row: Math.max(-1, Math.min(rowCount - 2, rIdx)),
          col: stateObj.activeCol,
        });
      };
      rowActTd.appendChild(delRowBtn);
      tr.appendChild(rowActTd);
      tbody.appendChild(tr);
    });
    tbl.appendChild(tbody);
    scrollWrap.appendChild(tbl);
    wrap.appendChild(scrollWrap);

    // Bottom edge "+ Add row" strip (faster than Google Docs!)
    const footBtn = document.createElement('button');
    footBtn.type = 'button';
    footBtn.className = 'cm-obs-te-add-row-strip';
    footBtn.textContent = '+ Add row';
    footBtn.title = 'Append a new row (or press Tab in the last cell)';
    footBtn.onmousedown = (ev) => {
      ev.preventDefault();
      ev.stopPropagation();
      applyStructuralOp((t) => insertTableRow(t, t.rows.length), {
        row: rowCount,
        col: 0,
      });
    };
    wrap.appendChild(footBtn);

    if (focusTarget || hadFocusInsideWrap) {
      const targetRow = focusTarget ? focusTarget.row : stateObj.activeRow;
      const targetCol = focusTarget ? focusTarget.col : stateObj.activeCol;
      if (wrap.isConnected) {
        focusCellInDom(targetRow, targetCol);
      } else {
        requestAnimationFrame(() => focusCellInDom(targetRow, targetCol));
      }
    }
    } finally {
      stateObj.isRerendering = false;
    }
  }

  toDOM(view: EditorView): HTMLElement {
    const wrap = document.createElement('div');
    wrap.className = 'cm-obs-table-editor';
    wrap.setAttribute('data-testid', 'md-table-editor');
    wrap.contentEditable = 'false';

    // Close visual table editor when focus leaves to outside both the widget and CM6 editor
    wrap.addEventListener('focusout', (ev) => {
      const st = (wrap as unknown as Record<string, unknown>).__aeTableState as
        | { isRerendering?: boolean }
        | undefined;
      if (st?.isRerendering) return;
      const next = ev.relatedTarget as HTMLElement | null;
      if (next && wrap.contains(next)) return;
      if (next && view.dom.contains(next)) return;
      requestAnimationFrame(() => {
        const curSt = (wrap as unknown as Record<string, unknown>).__aeTableState as
          | { isRerendering?: boolean }
          | undefined;
        if (curSt?.isRerendering) return;
        const active = document.activeElement as HTMLElement | null;
        if (active && (wrap.contains(active) || view.dom.contains(active))) return;
        view.dispatch({
          effects: [setEditorFocusedEffect.of(false), closeTableVisualEffect.of(null)],
        });
      });
    });

    this.renderEditor(wrap, view, this.initialCell ?? { row: 0, col: 0 });
    trackWidgetHeight(wrap, view);
    return wrap;
  }

  updateDOM(dom: HTMLElement, view: EditorView): boolean {
    this.renderEditor(dom, view, this.initialCell);
    return true;
  }

  destroy(dom: HTMLElement): void {
    untrackWidgetHeight(dom);
  }

  ignoreEvent(): boolean {
    return true;
  }
}

class TableRawBannerWidget extends WidgetType {
  readonly ordinal: number;

  constructor(ordinal: number) {
    super();
    this.ordinal = ordinal;
  }

  eq(other: TableRawBannerWidget): boolean {
    return other instanceof TableRawBannerWidget && other.ordinal === this.ordinal;
  }

  toDOM(view: EditorView): HTMLElement {
    const group = document.createElement('span');
    group.className = 'cm-obs-table-raw-banner';

    const visualBtn = document.createElement('button');
    visualBtn.type = 'button';
    visualBtn.className = 'cm-obs-canvas-json-done';
    visualBtn.setAttribute('data-testid', 'md-table-show-editor-btn');
    visualBtn.textContent = 'Table Editor';
    visualBtn.title = 'Reopen visual table editor';
    visualBtn.onmousedown = (ev) => {
      ev.preventDefault();
      ev.stopPropagation();
      view.dispatch({
        effects: [
          setEditorFocusedEffect.of(true),
          openTableVisualEffect.of({ ordinal: this.ordinal, row: 0, col: 0 }),
        ],
      });
    };
    group.appendChild(visualBtn);

    const btn = document.createElement('button');
    btn.type = 'button';
    btn.className = 'cm-obs-canvas-json-done';
    btn.textContent = 'Render Table';
    btn.onmousedown = (ev) => {
      ev.preventDefault();
      ev.stopPropagation();
      const live = findMarkdownTables(view.state.doc.toString())[this.ordinal];
      if (!live) return;
      if (live.to >= view.state.doc.length) {
        view.dispatch({
          changes: { from: view.state.doc.length, to: view.state.doc.length, insert: '\n' },
          selection: EditorSelection.cursor(view.state.doc.length + 1),
          effects: [toggleTableRawEffect.of(this.ordinal), closeTableVisualEffect.of(null)],
        });
      } else {
        const afterPos = Math.min(view.state.doc.length, live.to + 1);
        view.dispatch({
          selection: EditorSelection.cursor(afterPos),
          effects: [toggleTableRawEffect.of(this.ordinal), closeTableVisualEffect.of(null)],
        });
      }
    };
    group.appendChild(btn);
    return group;
  }

  ignoreEvent(): boolean {
    return true;
  }
}

interface TableFieldState {
  focused: boolean;
  activeVisualOrdinal: number | null;
  initialCell: { row: number; col: number } | null;
  /** Table ordinal whose visual editor was hidden for the CURRENT selection period only. */
  hiddenForSelectionOrdinal: number | null;
  renderedLineSet: Set<number>;
  decorations: DecorationSet;
}

function buildTableDecorations(
  state: EditorState,
  focused: boolean,
  activeVisualOrdinal: number | null,
  initialCell: { row: number; col: number } | null,
  hiddenForSelectionOrdinal: number | null
): {
  renderedLineSet: Set<number>;
  decorations: DecorationSet;
  nextActiveVisual: number | null;
  nextHiddenForSelection: number | null;
} {
  const renderedLineSet = new Set<number>();
  const tables = findMarkdownTables(state.doc.toString());
  if (tables.length === 0) {
    return {
      renderedLineSet,
      decorations: Decoration.none,
      nextActiveVisual: null,
      nextHiddenForSelection: null,
    };
  }

  const selRanges = state.selection.ranges;
  const builder = new RangeSetBuilder<Decoration>();
  let nextActiveVisual: number | null = null;
  let nextHiddenForSelection: number | null = null;

  for (const table of tables) {
    const selTouches = focused && selectionTouchesRange(selRanges, table.from, table.to);
    const isVisualOpen = activeVisualOrdinal === table.ordinal;
    const isSelected = selTouches || isVisualOpen;

    if (isSelected) {
      if (hiddenForSelectionOrdinal === table.ordinal && !isVisualOpen) {
        // Editor explicitly hidden for THIS selection period -> show raw GFM Markdown + banner
        nextHiddenForSelection = table.ordinal;
        const openLine = state.doc.line(table.startLine);
        builder.add(
          openLine.to,
          openLine.to,
          Decoration.widget({
            widget: new TableRawBannerWidget(table.ordinal),
            side: 1,
          })
        );
        continue;
      }

      // Default selected state: show the interactive visual Table Editor (NOT raw pipes!)
      nextActiveVisual = table.ordinal;
      for (let ln = table.startLine; ln <= table.endLine; ln++) {
        renderedLineSet.add(ln);
      }
      builder.add(
        table.from,
        table.to,
        Decoration.replace({
          block: true,
          widget: new InteractiveMarkdownTableWidget(
            table.ordinal,
            table.startLine,
            table.raw,
            activeVisualOrdinal === table.ordinal ? initialCell : null
          ),
        })
      );
      continue;
    }

    for (let ln = table.startLine; ln <= table.endLine; ln++) {
      renderedLineSet.add(ln);
    }
    const html = renderMarkdownTableHtml(table, { interactiveRows: true });
    builder.add(
      table.from,
      table.to,
      Decoration.replace({
        block: true,
        widget: new InlineMarkdownTableWidget(table.ordinal, table.startLine, html, table.raw),
      })
    );
  }
  return {
    renderedLineSet,
    decorations: builder.finish(),
    nextActiveVisual,
    nextHiddenForSelection,
  };
}

export const obsidianTableField = StateField.define<TableFieldState>({
  create(state) {
    const built = buildTableDecorations(state, false, null, null, null);
    return {
      focused: false,
      activeVisualOrdinal: null,
      initialCell: null,
      hiddenForSelectionOrdinal: null,
      renderedLineSet: built.renderedLineSet,
      decorations: built.decorations,
    };
  },
  update(value, tr) {
    let focused = value.focused;
    let activeVisualOrdinal = value.activeVisualOrdinal;
    let initialCell = value.initialCell;
    let hiddenForSelectionOrdinal = value.hiddenForSelectionOrdinal;
    let changed = tr.docChanged || tr.selection !== null;

    // If selection changed to a range outside the active visual table, close visual editor
    if (tr.selection && activeVisualOrdinal !== null) {
      const tables = findMarkdownTables(tr.state.doc.toString());
      const curTable = tables[activeVisualOrdinal];
      if (!curTable || !selectionTouchesRange(tr.state.selection.ranges, curTable.from, curTable.to)) {
        activeVisualOrdinal = null;
        initialCell = null;
      }
    }

    for (const eff of tr.effects) {
      if (eff.is(setEditorFocusedEffect)) {
        if (focused !== eff.value) {
          focused = eff.value;
          changed = true;
        }
        if (!eff.value) {
          activeVisualOrdinal = null;
          initialCell = null;
          hiddenForSelectionOrdinal = null;
        }
      } else if (eff.is(openTableVisualEffect)) {
        activeVisualOrdinal = eff.value.ordinal;
        initialCell = { row: eff.value.row, col: eff.value.col };
        hiddenForSelectionOrdinal = null;
        focused = true;
        changed = true;
      } else if (eff.is(hideTableVisualForSelectionEffect)) {
        activeVisualOrdinal = null;
        initialCell = null;
        hiddenForSelectionOrdinal = eff.value;
        focused = true;
        changed = true;
      } else if (eff.is(closeTableVisualEffect)) {
        activeVisualOrdinal = null;
        initialCell = null;
        hiddenForSelectionOrdinal = null;
        changed = true;
      } else if (eff.is(toggleTableRawEffect)) {
        changed = true;
      }
    }
    if (!changed) return value;
    const built = buildTableDecorations(
      tr.state,
      focused,
      activeVisualOrdinal,
      initialCell,
      hiddenForSelectionOrdinal
    );
    return {
      focused,
      activeVisualOrdinal: built.nextActiveVisual,
      initialCell: built.nextActiveVisual === activeVisualOrdinal ? initialCell : null,
      hiddenForSelectionOrdinal: built.nextHiddenForSelection,
      renderedLineSet: built.renderedLineSet,
      decorations: built.decorations,
    };
  },
  provide: (field) => EditorView.decorations.from(field, (v) => v.decorations),
});

export const obsidianFocusTracker: Extension = EditorView.focusChangeEffect.of((_state, focusing) => {
  if (!focusing && typeof document !== 'undefined') {
    const active = document.activeElement;
    if (active instanceof HTMLElement && active.closest('.cm-obs-table-editor')) {
      return null;
    }
  }
  return setEditorFocusedEffect.of(focusing);
});

/** External line class & `[data-block-row-idx]` decoration field (for SpecFlow comments & ProjectsView bubbles). */
export const obsidianLineClassesField = StateField.define<DecorationSet>({
  create() {
    return Decoration.none;
  },
  update(decos, tr) {
    for (const eff of tr.effects) {
      if (eff.is(setLineClassesEffect)) {
        const builder = new RangeSetBuilder<Decoration>();
        const totalLines = tr.state.doc.lines;
        const sorted = [...eff.value]
          .filter((e) => e.lineNumber >= 1 && e.lineNumber <= totalLines)
          .sort((a, b) => a.lineNumber - b.lineNumber);
        for (const entry of sorted) {
          const line = tr.state.doc.line(entry.lineNumber);
          builder.add(
            line.from,
            line.from,
            Decoration.line({
              class: entry.className || undefined,
              attributes: { 'data-block-row-idx': String(entry.blockIdx) },
            })
          );
        }
        return builder.finish();
      }
    }
    return tr.docChanged ? decos.map(tr.changes) : decos;
  },
  provide: (field) => EditorView.decorations.from(field),
});

class CheckboxWidget extends WidgetType {
  readonly checked: boolean;
  readonly boxCharPos: number;

  constructor(checked: boolean, boxCharPos: number) {
    super();
    this.checked = checked;
    this.boxCharPos = boxCharPos;
  }

  eq(other: CheckboxWidget): boolean {
    return (
      other instanceof CheckboxWidget &&
      other.checked === this.checked &&
      other.boxCharPos === this.boxCharPos
    );
  }

  toDOM(view: EditorView): HTMLElement {
    const btn = document.createElement('button');
    btn.type = 'button';
    btn.className = this.checked ? 'cm-obs-checkbox checked' : 'cm-obs-checkbox';
    btn.setAttribute('aria-label', this.checked ? 'Uncheck task' : 'Check task');
    btn.setAttribute('data-task-toggle', '1');
    if (this.checked) {
      btn.innerHTML =
        '<svg viewBox="0 0 12 12" width="10" height="10" fill="none"><path d="M2.2 6.2 4.8 8.8 9.8 3.2" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round"/></svg>';
    }
    btn.onmousedown = (ev) => {
      ev.preventDefault();
      ev.stopPropagation();
      const pos = this.boxCharPos;
      if (pos >= 0 && pos < view.state.doc.length) {
        const cur = view.state.sliceDoc(pos, pos + 1);
        const nextChar = cur === ' ' ? 'x' : ' ';
        view.dispatch({
          changes: { from: pos, to: pos + 1, insert: nextChar },
        });
      }
    };
    return btn;
  }

  ignoreEvent(): boolean {
    return true;
  }
}

class BulletWidget extends WidgetType {
  eq(): boolean {
    return true;
  }

  toDOM(): HTMLElement {
    const span = document.createElement('span');
    span.className = 'cm-obs-bullet-dot';
    span.textContent = '•';
    return span;
  }
}

class HrWidget extends WidgetType {
  eq(): boolean {
    return true;
  }

  toDOM(): HTMLElement {
    const hr = document.createElement('hr');
    hr.className = 'cm-obs-hr';
    return hr;
  }
}

function selectionTouchesRange(ranges: readonly SelectionRange[], from: number, to: number): boolean {
  for (const r of ranges) {
    if (r.from <= to && r.to >= from) return true;
  }
  return false;
}

interface PendingDeco {
  from: number;
  to: number;
  deco: Decoration;
}

function addInlineMarkdownDecos(
  out: PendingDeco[],
  lineText: string,
  lineFrom: number,
  contentStart: number,
  selRanges: readonly SelectionRange[]
) {
  const n = lineText.length;
  let i = contentStart;

  while (i < n) {
    // Inline code: `...`
    if (lineText[i] === '`') {
      const close = lineText.indexOf('`', i + 1);
      if (close > i + 1) {
        const mFrom = lineFrom + i;
        const mTo = lineFrom + close + 1;
        const active = selectionTouchesRange(selRanges, mFrom, mTo);
        if (active) {
          out.push({ from: mFrom, to: mFrom + 1, deco: Decoration.mark({ class: 'cm-obs-md-syntax' }) });
          out.push({ from: mFrom + 1, to: mTo - 1, deco: Decoration.mark({ class: 'cm-obs-inline-code' }) });
          out.push({ from: mTo - 1, to: mTo, deco: Decoration.mark({ class: 'cm-obs-md-syntax' }) });
        } else {
          out.push({ from: mFrom, to: mFrom + 1, deco: Decoration.replace({}) });
          out.push({ from: mFrom + 1, to: mTo - 1, deco: Decoration.mark({ class: 'cm-obs-inline-code' }) });
          out.push({ from: mTo - 1, to: mTo, deco: Decoration.replace({}) });
        }
        i = close + 1;
        continue;
      }
    }

    // Wikilink: [[target]]
    if (lineText.startsWith('[[', i)) {
      const close = lineText.indexOf(']]', i + 2);
      if (close > i + 2) {
        const target = lineText.slice(i + 2, close);
        const mFrom = lineFrom + i;
        const mTo = lineFrom + close + 2;
        const active = selectionTouchesRange(selRanges, mFrom, mTo);
        const mark = Decoration.mark({
          class: 'cm-obs-wikilink',
          attributes: { 'data-wikilink': target },
        });
        if (active) {
          out.push({ from: mFrom, to: mFrom + 2, deco: Decoration.mark({ class: 'cm-obs-md-syntax' }) });
          out.push({ from: mFrom + 2, to: mTo - 2, deco: mark });
          out.push({ from: mTo - 2, to: mTo, deco: Decoration.mark({ class: 'cm-obs-md-syntax' }) });
        } else {
          out.push({ from: mFrom, to: mFrom + 2, deco: Decoration.replace({}) });
          out.push({ from: mFrom + 2, to: mTo - 2, deco: mark });
          out.push({ from: mTo - 2, to: mTo, deco: Decoration.replace({}) });
        }
        i = close + 2;
        continue;
      }
    }

    // Markdown link: [label](https://...)
    if (lineText[i] === '[') {
      const m = lineText.slice(i).match(/^\[([^\]]+)\]\((https?:\/\/[^\s)]+)\)/);
      if (m) {
        const label = m[1];
        const safe = safeHttpUrl(m[2]);
        if (safe) {
          const mFrom = lineFrom + i;
          const labelFrom = mFrom + 1;
          const labelTo = labelFrom + label.length;
          const mTo = mFrom + m[0].length;
          const active = selectionTouchesRange(selRanges, mFrom, mTo);
          const linkMark = Decoration.mark({
            class: 'cm-obs-link',
            attributes: { 'data-href': safe, title: `Ctrl/Cmd+Click to open ${safe}` },
          });
          if (active) {
            out.push({ from: mFrom, to: labelFrom, deco: Decoration.mark({ class: 'cm-obs-md-syntax' }) });
            out.push({ from: labelFrom, to: labelTo, deco: linkMark });
            out.push({ from: labelTo, to: mTo, deco: Decoration.mark({ class: 'cm-obs-md-syntax' }) });
          } else {
            out.push({ from: mFrom, to: labelFrom, deco: Decoration.replace({}) });
            out.push({ from: labelFrom, to: labelTo, deco: linkMark });
            out.push({ from: labelTo, to: mTo, deco: Decoration.replace({}) });
          }
          i += m[0].length;
          continue;
        }
      }
    }

    // Bold + Italic: ***text***
    if (lineText.startsWith('***', i)) {
      const close = lineText.indexOf('***', i + 3);
      if (close > i + 3) {
        const mFrom = lineFrom + i;
        const mTo = lineFrom + close + 3;
        const active = selectionTouchesRange(selRanges, mFrom, mTo);
        const mark = Decoration.mark({ class: 'cm-obs-bold cm-obs-italic' });
        if (active) {
          out.push({ from: mFrom, to: mFrom + 3, deco: Decoration.mark({ class: 'cm-obs-md-syntax' }) });
          out.push({ from: mFrom + 3, to: mTo - 3, deco: mark });
          out.push({ from: mTo - 3, to: mTo, deco: Decoration.mark({ class: 'cm-obs-md-syntax' }) });
        } else {
          out.push({ from: mFrom, to: mFrom + 3, deco: Decoration.replace({}) });
          out.push({ from: mFrom + 3, to: mTo - 3, deco: mark });
          out.push({ from: mTo - 3, to: mTo, deco: Decoration.replace({}) });
        }
        i = close + 3;
        continue;
      }
    }

    // Bold: **text** or __text__
    if (lineText.startsWith('**', i) || lineText.startsWith('__', i)) {
      const delim = lineText.slice(i, i + 2);
      const close = lineText.indexOf(delim, i + 2);
      if (close > i + 2) {
        const mFrom = lineFrom + i;
        const mTo = lineFrom + close + 2;
        const active = selectionTouchesRange(selRanges, mFrom, mTo);
        const mark = Decoration.mark({ class: 'cm-obs-bold' });
        if (active) {
          out.push({ from: mFrom, to: mFrom + 2, deco: Decoration.mark({ class: 'cm-obs-md-syntax' }) });
          out.push({ from: mFrom + 2, to: mTo - 2, deco: mark });
          out.push({ from: mTo - 2, to: mTo, deco: Decoration.mark({ class: 'cm-obs-md-syntax' }) });
        } else {
          out.push({ from: mFrom, to: mFrom + 2, deco: Decoration.replace({}) });
          out.push({ from: mFrom + 2, to: mTo - 2, deco: mark });
          out.push({ from: mTo - 2, to: mTo, deco: Decoration.replace({}) });
        }
        i = close + 2;
        continue;
      }
    }

    // Strikethrough: ~~text~~
    if (lineText.startsWith('~~', i)) {
      const close = lineText.indexOf('~~', i + 2);
      if (close > i + 2) {
        const mFrom = lineFrom + i;
        const mTo = lineFrom + close + 2;
        const active = selectionTouchesRange(selRanges, mFrom, mTo);
        const mark = Decoration.mark({ class: 'cm-obs-strike' });
        if (active) {
          out.push({ from: mFrom, to: mFrom + 2, deco: Decoration.mark({ class: 'cm-obs-md-syntax' }) });
          out.push({ from: mFrom + 2, to: mTo - 2, deco: mark });
          out.push({ from: mTo - 2, to: mTo, deco: Decoration.mark({ class: 'cm-obs-md-syntax' }) });
        } else {
          out.push({ from: mFrom, to: mFrom + 2, deco: Decoration.replace({}) });
          out.push({ from: mFrom + 2, to: mTo - 2, deco: mark });
          out.push({ from: mTo - 2, to: mTo, deco: Decoration.replace({}) });
        }
        i = close + 2;
        continue;
      }
    }

    // Italic: *text*
    if (lineText[i] === '*' && lineText[i + 1] !== '*' && lineText[i + 1] !== ' ') {
      const close = lineText.indexOf('*', i + 1);
      if (close > i + 1 && lineText[close - 1] !== ' ') {
        const mFrom = lineFrom + i;
        const mTo = lineFrom + close + 1;
        const active = selectionTouchesRange(selRanges, mFrom, mTo);
        const mark = Decoration.mark({ class: 'cm-obs-italic' });
        if (active) {
          out.push({ from: mFrom, to: mFrom + 1, deco: Decoration.mark({ class: 'cm-obs-md-syntax' }) });
          out.push({ from: mFrom + 1, to: mTo - 1, deco: mark });
          out.push({ from: mTo - 1, to: mTo, deco: Decoration.mark({ class: 'cm-obs-md-syntax' }) });
        } else {
          out.push({ from: mFrom, to: mFrom + 1, deco: Decoration.replace({}) });
          out.push({ from: mFrom + 1, to: mTo - 1, deco: mark });
          out.push({ from: mTo - 1, to: mTo, deco: Decoration.replace({}) });
        }
        i = close + 1;
        continue;
      }
    }

    i += 1;
  }
}

/** Determine fenced code state at the start of every line (1-based). */
function computeFenceStates(doc: EditorState['doc']): Uint8Array {
  // 0 = normal, 1 = opening/closing fence line, 2 = inside code fence
  const flags = new Uint8Array(doc.lines + 1);
  let inFence = false;
  for (let ln = 1; ln <= doc.lines; ln++) {
    const text = doc.line(ln).text;
    if (!inFence) {
      if (/^\s*```/.test(text)) {
        inFence = true;
        flags[ln] = 1;
      }
    } else {
      if (/^\s*```\s*$/.test(text)) {
        inFence = false;
        flags[ln] = 1;
      } else {
        flags[ln] = 2;
      }
    }
  }
  return flags;
}

function buildLivePreviewDecorations(view: EditorView): DecorationSet {
  const { state } = view;
  const doc = state.doc;
  const selRanges = state.selection.ranges;
  const fenceFlags = computeFenceStates(doc);
  const canvasState = state.field(obsidianCanvasField, false);
  const rawCanvasOrdinals = canvasState?.rawJsonOrdinals ?? new Set<number>();
  const mermaidState = state.field(obsidianMermaidField, false);
  const rawMermaidOrdinals = mermaidState?.rawCodeOrdinals ?? new Set<number>();
  const tableState = state.field(obsidianTableField, false);
  const renderedTableLines = tableState?.renderedLineSet ?? new Set<number>();
  const docStr = doc.toString();
  const hiddenCanvasLineSet = new Set<number>(renderedTableLines);
  for (const f of findCanvasFences(docStr)) {
    if (!rawCanvasOrdinals.has(f.ordinal)) {
      for (let ln = f.startLine; ln <= f.endLine; ln++) {
        hiddenCanvasLineSet.add(ln);
      }
    }
  }
  for (const f of findMermaidFences(docStr)) {
    if (!rawMermaidOrdinals.has(f.ordinal)) {
      for (let ln = f.startLine; ln <= f.endLine; ln++) {
        hiddenCanvasLineSet.add(ln);
      }
    }
  }

  const pending: PendingDeco[] = [];
  const seenLines = new Set<number>();

  for (const { from, to } of view.visibleRanges) {
    const startLn = doc.lineAt(from).number;
    const endLn = doc.lineAt(to).number;

    for (let ln = startLn; ln <= endLn; ln++) {
      if (seenLines.has(ln) || hiddenCanvasLineSet.has(ln)) continue;
      seenLines.add(ln);

      const line = doc.line(ln);
      const text = line.text;
      const flag = fenceFlags[ln];
      const lineActive = selectionTouchesRange(selRanges, line.from, line.to);

      if (flag === 1) {
        pending.push({
          from: line.from,
          to: line.from,
          deco: Decoration.line({ class: 'cm-obs-code-line cm-obs-code-fence' }),
        });
        continue;
      }
      if (flag === 2) {
        pending.push({
          from: line.from,
          to: line.from,
          deco: Decoration.line({ class: 'cm-obs-code-line' }),
        });
        continue;
      }

      // Headings: # .. ####
      const hMatch = text.match(/^(#{1,4})(\s+)(.*)$/);
      if (hMatch) {
        const level = hMatch[1].length;
        const prefixLen = hMatch[1].length + hMatch[2].length;
        pending.push({
          from: line.from,
          to: line.from,
          deco: Decoration.line({ class: `cm-obs-h${level}` }),
        });
        if (lineActive) {
          pending.push({
            from: line.from,
            to: line.from + prefixLen,
            deco: Decoration.mark({ class: 'cm-obs-md-syntax' }),
          });
        } else {
          pending.push({
            from: line.from,
            to: line.from + prefixLen,
            deco: Decoration.replace({}),
          });
        }
        addInlineMarkdownDecos(pending, text, line.from, prefixLen, selRanges);
        continue;
      }

      // Horizontal Rule: --- / *** / ___
      if (/^\s*(?:---+|___+|\*\*\*+)\s*$/.test(text)) {
        pending.push({
          from: line.from,
          to: line.from,
          deco: Decoration.line({ class: 'cm-obs-hr-line' }),
        });
        if (!lineActive) {
          pending.push({
            from: line.from,
            to: line.to,
            deco: Decoration.replace({ widget: new HrWidget() }),
          });
        } else {
          pending.push({
            from: line.from,
            to: line.to,
            deco: Decoration.mark({ class: 'cm-obs-md-syntax' }),
          });
        }
        continue;
      }

      // Checklist task: - [ ] / - [x]
      const tMatch = text.match(/^(\s*)([-*]\s+\[)([ xX])(\])(\s?)(.*)$/);
      if (tMatch) {
        const indentLen = tMatch[1].length;
        const checked = tMatch[3] !== ' ';
        const boxCharPos = line.from + indentLen + tMatch[2].length;
        const tokenStart = line.from + indentLen;
        const tokenEnd = boxCharPos + 1 + tMatch[4].length;
        const contentStart = indentLen + tMatch[2].length + 1 + tMatch[4].length + tMatch[5].length;

        pending.push({
          from: line.from,
          to: line.from,
          deco: Decoration.line({
            class: checked ? 'cm-obs-task cm-obs-task--done' : 'cm-obs-task',
          }),
        });
        if (!selectionTouchesRange(selRanges, tokenStart, tokenEnd)) {
          pending.push({
            from: tokenStart,
            to: tokenEnd,
            deco: Decoration.replace({ widget: new CheckboxWidget(checked, boxCharPos) }),
          });
        } else {
          pending.push({
            from: tokenStart,
            to: tokenEnd,
            deco: Decoration.mark({ class: 'cm-obs-md-syntax' }),
          });
        }
        addInlineMarkdownDecos(pending, text, line.from, contentStart, selRanges);
        continue;
      }

      // Bullet list: - / * / +
      const bMatch = text.match(/^(\s*)([-*+])(\s+)(.*)$/);
      if (bMatch) {
        const indentLen = bMatch[1].length;
        const markerStart = line.from + indentLen;
        const markerEnd = markerStart + 1;
        const contentStart = indentLen + 1 + bMatch[3].length;
        pending.push({
          from: line.from,
          to: line.from,
          deco: Decoration.line({ class: 'cm-obs-bullet' }),
        });
        if (!selectionTouchesRange(selRanges, markerStart, markerEnd)) {
          pending.push({
            from: markerStart,
            to: markerEnd,
            deco: Decoration.replace({ widget: new BulletWidget() }),
          });
        } else {
          pending.push({
            from: markerStart,
            to: markerEnd,
            deco: Decoration.mark({ class: 'cm-obs-md-syntax' }),
          });
        }
        addInlineMarkdownDecos(pending, text, line.from, contentStart, selRanges);
        continue;
      }

      // Numbered list: 1.
      const nMatch = text.match(/^(\s*)(\d+\.)(\s+)(.*)$/);
      if (nMatch) {
        const indentLen = nMatch[1].length;
        const numStart = line.from + indentLen;
        const numEnd = numStart + nMatch[2].length;
        const contentStart = indentLen + nMatch[2].length + nMatch[3].length;
        pending.push({
          from: line.from,
          to: line.from,
          deco: Decoration.line({ class: 'cm-obs-num' }),
        });
        pending.push({
          from: numStart,
          to: numEnd,
          deco: Decoration.mark({ class: 'cm-obs-list-num' }),
        });
        addInlineMarkdownDecos(pending, text, line.from, contentStart, selRanges);
        continue;
      }

      // Blockquote: >
      const qMatch = text.match(/^(\s*)(>\s?)(.*)$/);
      if (qMatch) {
        const indentLen = qMatch[1].length;
        const markerStart = line.from + indentLen;
        const markerEnd = markerStart + qMatch[2].length;
        const contentStart = indentLen + qMatch[2].length;
        pending.push({
          from: line.from,
          to: line.from,
          deco: Decoration.line({ class: 'cm-obs-quote' }),
        });
        if (lineActive) {
          pending.push({
            from: markerStart,
            to: markerEnd,
            deco: Decoration.mark({ class: 'cm-obs-md-syntax' }),
          });
        } else {
          pending.push({
            from: markerStart,
            to: markerEnd,
            deco: Decoration.replace({}),
          });
        }
        addInlineMarkdownDecos(pending, text, line.from, contentStart, selRanges);
        continue;
      }

      // Normal paragraph line
      addInlineMarkdownDecos(pending, text, line.from, 0, selRanges);
    }
  }

  // RangeSetBuilder requires decorations sorted by (from, startSide, to)
  pending.sort((a, b) => a.from - b.from || a.deco.startSide - b.deco.startSide || a.to - b.to);

  const builder = new RangeSetBuilder<Decoration>();
  for (const item of pending) {
    builder.add(item.from, item.to, item.deco);
  }
  return builder.finish();
}

export const obsidianLivePreviewPlugin = ViewPlugin.fromClass(
  class {
    decorations: DecorationSet;
    constructor(view: EditorView) {
      this.decorations = buildLivePreviewDecorations(view);
    }
    update(update: ViewUpdate) {
      if (
        update.docChanged ||
        update.selectionSet ||
        update.viewportChanged ||
        update.transactions.some((tr) =>
          tr.effects.some(
            (e) =>
              e.is(toggleCanvasJsonEffect) ||
              e.is(toggleMermaidCodeEffect) ||
              e.is(setEditorFocusedEffect) ||
              e.is(toggleTableRawEffect) ||
              e.is(openTableVisualEffect) ||
              e.is(hideTableVisualForSelectionEffect) ||
              e.is(closeTableVisualEffect)
          )
        )
      ) {
        this.decorations = buildLivePreviewDecorations(update.view);
      }
    }
  },
  {
    decorations: (v) => v.decorations,
  }
);

/** Smart Obsidian typing helpers: `[] ` -> `- [ ] `, `/canvas ` or ```` ```canvas  ```` -> inline canvas block. */
export const obsidianSmartInputHandler = EditorView.inputHandler.of((view, from, to, text) => {
  if (text !== ' ') return false;
  const line = view.state.doc.lineAt(from);
  if (from !== line.to || to !== line.to) return false;
  const cur = line.text;

  // Auto-upgrade `[] ` or `[ ] ` or `[x] ` at start of line to a proper Markdown checklist `- [ ] `
  const boxMatch = cur.match(/^(\s*)(?:[-*]\s+)?\[([ xX]?)\]$/);
  if (boxMatch) {
    const checked = boxMatch[2] === 'x' || boxMatch[2] === 'X' ? 'x' : ' ';
    const replacement = `${boxMatch[1]}- [${checked}] `;
    view.dispatch({
      changes: { from: line.from, to: line.to, insert: replacement },
      selection: EditorSelection.cursor(line.from + replacement.length),
    });
    return true;
  }

  // `/canvas ` or ```` ```canvas  ```` inserts a live inline canvas block immediately
  if (/^\s*\/canvas$/i.test(cur) || isCanvasFenceHeader(cur)) {
    const fence = composeBlockMarkdown(
      { kind: 'canvas', indent: '', height: DEFAULT_INLINE_CANVAS_HEIGHT, inner: EMPTY_INLINE_CANVAS_JSON },
      EMPTY_INLINE_CANVAS_JSON
    );
    const hasFollowingBlank =
      line.number < view.state.doc.lines && view.state.doc.line(line.number + 1).text.trim() === '';
    const insert = hasFollowingBlank ? fence : `${fence}\n`;
    view.dispatch({
      changes: { from: line.from, to: line.to, insert },
      selection: EditorSelection.cursor(line.from + insert.length),
    });
    return true;
  }

  // `/mermaid ` inserts a starter Mermaid flowchart block immediately
  if (/^\s*\/mermaid$/i.test(cur)) {
    const fence = `\`\`\`mermaid\n${DEFAULT_MERMAID_TEMPLATE}\n\`\`\``;
    const hasFollowingBlank =
      line.number < view.state.doc.lines && view.state.doc.line(line.number + 1).text.trim() === '';
    const insert = hasFollowingBlank ? fence : `${fence}\n`;
    view.dispatch({
      changes: { from: line.from, to: line.to, insert },
      selection: EditorSelection.cursor(line.from + insert.length),
    });
    return true;
  }

  // `/table ` inserts a starter GFM table immediately
  if (/^\s*\/table$/i.test(cur)) {
    const hasFollowingBlank =
      line.number < view.state.doc.lines && view.state.doc.line(line.number + 1).text.trim() === '';
    const insert = hasFollowingBlank
      ? DEFAULT_MARKDOWN_TABLE_TEMPLATE
      : `${DEFAULT_MARKDOWN_TABLE_TEMPLATE}\n`;
    view.dispatch({
      changes: { from: line.from, to: line.to, insert },
      selection: EditorSelection.cursor(line.from + insert.length),
    });
    return true;
  }

  return false;
});

/** Smart Obsidian Enter key: list/checklist/quote continuation, double-Enter exit, and `/canvas` + Enter. */
export function handleObsidianEnter(view: EditorView): boolean {
  const sel = view.state.selection.main;
  if (!sel.empty) return false;

  const line = view.state.doc.lineAt(sel.head);
  const text = line.text;

  // `/canvas` or ```` ```canvas ```` + Enter -> insert inline canvas block
  if (sel.head === line.to && (/^\s*\/canvas$/i.test(text) || isCanvasFenceHeader(text))) {
    const fence = composeBlockMarkdown(
      { kind: 'canvas', indent: '', height: DEFAULT_INLINE_CANVAS_HEIGHT, inner: EMPTY_INLINE_CANVAS_JSON },
      EMPTY_INLINE_CANVAS_JSON
    );
    const hasFollowingBlank =
      line.number < view.state.doc.lines && view.state.doc.line(line.number + 1).text.trim() === '';
    const insert = hasFollowingBlank ? fence : `${fence}\n`;
    view.dispatch({
      changes: { from: line.from, to: line.to, insert },
      selection: EditorSelection.cursor(line.from + insert.length),
    });
    return true;
  }

  // `/mermaid` + Enter -> insert starter Mermaid diagram block
  if (sel.head === line.to && /^\s*\/mermaid$/i.test(text)) {
    const fence = `\`\`\`mermaid\n${DEFAULT_MERMAID_TEMPLATE}\n\`\`\``;
    const hasFollowingBlank =
      line.number < view.state.doc.lines && view.state.doc.line(line.number + 1).text.trim() === '';
    const insert = hasFollowingBlank ? fence : `${fence}\n`;
    view.dispatch({
      changes: { from: line.from, to: line.to, insert },
      selection: EditorSelection.cursor(line.from + insert.length),
    });
    return true;
  }

  // `/table` + Enter -> insert starter GFM table
  if (sel.head === line.to && /^\s*\/table$/i.test(text)) {
    const hasFollowingBlank =
      line.number < view.state.doc.lines && view.state.doc.line(line.number + 1).text.trim() === '';
    const insert = hasFollowingBlank
      ? DEFAULT_MARKDOWN_TABLE_TEMPLATE
      : `${DEFAULT_MARKDOWN_TABLE_TEMPLATE}\n`;
    view.dispatch({
      changes: { from: line.from, to: line.to, insert },
      selection: EditorSelection.cursor(line.from + insert.length),
    });
    return true;
  }

  // Only continue lists if caret is at/after the prefix
  const taskMatch = text.match(/^(\s*)([-*]\s+\[[ xX]\]\s?)(.*)$/);
  if (taskMatch) {
    const prefixLen = taskMatch[1].length + taskMatch[2].length;
    if (sel.head < line.from + prefixLen) return false;
    if (taskMatch[3].trim() === '') {
      // Exit empty checklist item
      view.dispatch({
        changes: { from: line.from, to: line.to, insert: '' },
        selection: EditorSelection.cursor(line.from),
      });
      return true;
    }
    const nextPrefix = `\n${taskMatch[1]}- [ ] `;
    view.dispatch({
      changes: { from: sel.head, to: sel.head, insert: nextPrefix },
      selection: EditorSelection.cursor(sel.head + nextPrefix.length),
    });
    return true;
  }

  const bulletMatch = text.match(/^(\s*)([-*+]\s+)(.*)$/);
  if (bulletMatch) {
    const prefixLen = bulletMatch[1].length + bulletMatch[2].length;
    if (sel.head < line.from + prefixLen) return false;
    if (bulletMatch[3].trim() === '') {
      view.dispatch({
        changes: { from: line.from, to: line.to, insert: '' },
        selection: EditorSelection.cursor(line.from),
      });
      return true;
    }
    const nextPrefix = `\n${bulletMatch[1]}- `;
    view.dispatch({
      changes: { from: sel.head, to: sel.head, insert: nextPrefix },
      selection: EditorSelection.cursor(sel.head + nextPrefix.length),
    });
    return true;
  }

  const numMatch = text.match(/^(\s*)(\d+)(\.\s+)(.*)$/);
  if (numMatch) {
    const prefixLen = numMatch[1].length + numMatch[2].length + numMatch[3].length;
    if (sel.head < line.from + prefixLen) return false;
    if (numMatch[4].trim() === '') {
      view.dispatch({
        changes: { from: line.from, to: line.to, insert: '' },
        selection: EditorSelection.cursor(line.from),
      });
      return true;
    }
    const nextPrefix = `\n${numMatch[1]}${Number(numMatch[2]) + 1}. `;
    view.dispatch({
      changes: { from: sel.head, to: sel.head, insert: nextPrefix },
      selection: EditorSelection.cursor(sel.head + nextPrefix.length),
    });
    return true;
  }

  const quoteMatch = text.match(/^(\s*)(>\s?)(.*)$/);
  if (quoteMatch) {
    const prefixLen = quoteMatch[1].length + quoteMatch[2].length;
    if (sel.head < line.from + prefixLen) return false;
    if (quoteMatch[3].trim() === '') {
      view.dispatch({
        changes: { from: line.from, to: line.to, insert: '' },
        selection: EditorSelection.cursor(line.from),
      });
      return true;
    }
    const nextPrefix = `\n${quoteMatch[1]}> `;
    view.dispatch({
      changes: { from: sel.head, to: sel.head, insert: nextPrefix },
      selection: EditorSelection.cursor(sel.head + nextPrefix.length),
    });
    return true;
  }

  return false;
}

export function wrapSelectionInView(
  view: EditorView,
  delim: string,
  placeholder: string
): boolean {
  const { from, to } = view.state.selection.main;
  const selected = view.state.sliceDoc(from, to);
  // Toggle off if already wrapped
  if (
    from >= delim.length &&
    to + delim.length <= view.state.doc.length &&
    view.state.sliceDoc(from - delim.length, from) === delim &&
    view.state.sliceDoc(to, to + delim.length) === delim
  ) {
    view.dispatch({
      changes: [
        { from: from - delim.length, to: from, insert: '' },
        { from: to, to: to + delim.length, insert: '' },
      ],
      selection: EditorSelection.range(from - delim.length, to - delim.length),
    });
    return true;
  }
  const inner = selected || placeholder;
  const insert = `${delim}${inner}${delim}`;
  view.dispatch({
    changes: { from, to, insert },
    selection: EditorSelection.range(from + delim.length, from + delim.length + inner.length),
  });
  return true;
}

export function toggleLinePrefixInView(view: EditorView, kind: 'h2' | 'task'): boolean {
  const { from, to } = view.state.selection.main;
  const startLn = view.state.doc.lineAt(from).number;
  const endLn = view.state.doc.lineAt(to).number;
  const changes: Array<{ from: number; to: number; insert: string }> = [];

  for (let ln = startLn; ln <= endLn; ln++) {
    const line = view.state.doc.line(ln);
    const t = line.text;
    if (kind === 'h2') {
      if (/^##\s+/.test(t)) {
        const m = t.match(/^##\s+/)!;
        changes.push({ from: line.from, to: line.from + m[0].length, insert: '' });
      } else {
        const stripped = t.replace(/^#{1,6}\s+/, '');
        changes.push({ from: line.from, to: line.to, insert: `## ${stripped}` });
      }
    } else {
      const tm = t.match(/^(\s*)[-*]\s+\[[ xX]\]\s?(.*)$/);
      if (tm) {
        changes.push({ from: line.from, to: line.to, insert: `${tm[1]}${tm[2]}` });
      } else {
        const bm = t.match(/^(\s*)[-*+]\s+(.*)$/);
        const indent = bm ? bm[1] : (t.match(/^(\s*)/)?.[1] ?? '');
        const body = bm ? bm[2] : t.slice(indent.length);
        changes.push({ from: line.from, to: line.to, insert: `${indent}- [ ] ${body}` });
      }
    }
  }

  if (changes.length > 0) {
    view.dispatch({ changes });
  }
  return true;
}

export function indentLinesInView(view: EditorView, outdent: boolean): boolean {
  const { from, to } = view.state.selection.main;
  const startLn = view.state.doc.lineAt(from).number;
  const endLn = view.state.doc.lineAt(to).number;
  const changes: Array<{ from: number; to: number; insert: string }> = [];
  for (let ln = startLn; ln <= endLn; ln++) {
    const line = view.state.doc.line(ln);
    if (outdent) {
      if (line.text.startsWith('  ')) {
        changes.push({ from: line.from, to: line.from + 2, insert: '' });
      } else if (line.text.startsWith('\t') || line.text.startsWith(' ')) {
        changes.push({ from: line.from, to: line.from + 1, insert: '' });
      }
    } else {
      changes.push({ from: line.from, to: line.from, insert: '  ' });
    }
  }
  if (changes.length > 0) view.dispatch({ changes });
  return true;
}

export const obsidianDomEventHandlers = EditorView.domEventHandlers({
  click(ev, view) {
    const target = ev.target as HTMLElement | null;
    const wiki = target?.closest('[data-wikilink]') as HTMLElement | null;
    if (wiki?.dataset.wikilink && (ev.metaKey || ev.ctrlKey || !view.hasFocus)) {
      ev.preventDefault();
      view.state.facet(obsidianCallbacksFacet).onOpenWikilink?.(wiki.dataset.wikilink);
      return true;
    }
    const link = target?.closest('[data-href]') as HTMLElement | null;
    if (link?.dataset.href && (ev.metaKey || ev.ctrlKey)) {
      ev.preventDefault();
      const cb = view.state.facet(obsidianCallbacksFacet).onOpenExternalLink;
      if (cb) cb(link.dataset.href);
      else window.open(link.dataset.href, '_blank', 'noopener,noreferrer');
      return true;
    }
    return false;
  },
});

export const obsidianTheme: Extension = EditorView.theme({
  '&': {
    backgroundColor: 'transparent',
    color: 'var(--ae-text-primary)',
    fontFamily: 'inherit',
    fontSize: '15px',
    lineHeight: '1.68',
  },
  '&.cm-focused': {
    outline: 'none',
  },
  '.cm-scroller': {
    fontFamily: 'inherit',
    lineHeight: '1.68',
    overflow: 'visible',
  },
  '.cm-content': {
    padding: '0 0 160px 0',
    caretColor: 'var(--ae-accent-primary)',
    minHeight: '220px',
  },
  '.cm-line': {
    padding: '2px 0',
    position: 'relative',
  },
  '.cm-cursor, .cm-dropCursor': {
    borderLeftColor: 'var(--ae-accent-primary)',
    borderLeftWidth: '2px',
  },
  '.cm-selectionBackground, ::selection': {
    backgroundColor: 'color-mix(in srgb, var(--ae-accent-primary) 28%, transparent) !important',
  },
  '&.cm-focused > .cm-scroller > .cm-selectionLayer .cm-selectionBackground': {
    backgroundColor: 'color-mix(in srgb, var(--ae-accent-primary) 32%, transparent)',
  },
  '.cm-placeholder': {
    color: 'var(--ae-text-muted)',
    opacity: '0.7',
    fontStyle: 'italic',
  },
  '.cm-obs-h1': {
    fontSize: '22px',
    fontWeight: '700',
    letterSpacing: '-0.025em',
    lineHeight: '1.3',
    padding: '6px 0 4px',
  },
  '.cm-obs-h2': {
    fontSize: '18px',
    fontWeight: '650',
    letterSpacing: '-0.02em',
    lineHeight: '1.35',
    padding: '5px 0 3px',
  },
  '.cm-obs-h3': {
    fontSize: '15.5px',
    fontWeight: '650',
    lineHeight: '1.4',
    padding: '4px 0 2px',
  },
  '.cm-obs-h4': {
    fontSize: '14.5px',
    fontWeight: '650',
    lineHeight: '1.45',
    padding: '3px 0 2px',
    color: 'var(--ae-text-secondary)',
  },
  '.cm-obs-quote': {
    borderLeft: '2.5px solid var(--ae-accent-primary)',
    paddingLeft: '12px',
    color: 'var(--ae-text-secondary)',
  },
  '.cm-obs-code-line': {
    fontFamily: 'var(--ae-font-mono)',
    fontSize: '12.5px',
    lineHeight: '1.55',
    backgroundColor: 'var(--ae-bg-elevated)',
    paddingLeft: '12px',
    paddingRight: '12px',
  },
  '.cm-obs-code-fence': {
    color: 'var(--ae-text-muted)',
    fontSize: '11.5px',
  },
  '.cm-obs-md-syntax': {
    color: 'var(--ae-text-muted)',
    opacity: '0.68',
    fontFamily: 'var(--ae-font-mono)',
    fontSize: '0.88em',
  },
  '.cm-obs-bold': {
    fontWeight: '700',
  },
  '.cm-obs-italic': {
    fontStyle: 'italic',
  },
  '.cm-obs-strike': {
    textDecoration: 'line-through',
    opacity: '0.78',
  },
  '.cm-obs-inline-code': {
    fontFamily: 'var(--ae-font-mono)',
    fontSize: '0.88em',
    padding: '1px 5px',
    borderRadius: '4px',
    backgroundColor: 'var(--ae-bg-elevated)',
    border: '1px solid var(--ae-border-subtle)',
  },
  '.cm-obs-wikilink': {
    color: 'var(--ae-accent-primary)',
    textDecoration: 'underline',
    textDecorationStyle: 'dotted',
    cursor: 'pointer',
  },
  '.cm-obs-link': {
    color: 'var(--ae-accent-primary)',
    textDecoration: 'underline',
    cursor: 'pointer',
  },
  '.cm-obs-checkbox': {
    display: 'inline-flex',
    alignItems: 'center',
    justifyContent: 'center',
    width: '15px',
    height: '15px',
    marginRight: '7px',
    verticalAlign: '-2px',
    borderRadius: '4px',
    border: '1.5px solid var(--ae-border-strong, var(--ae-border-default))',
    backgroundColor: 'transparent',
    color: '#ffffff',
    cursor: 'pointer',
    padding: '0',
  },
  '.cm-obs-checkbox.checked': {
    backgroundColor: 'var(--ae-accent-primary)',
    borderColor: 'var(--ae-accent-primary)',
  },
  '.cm-obs-task--done': {
    textDecoration: 'line-through',
    color: 'var(--ae-text-muted)',
  },
  '.cm-obs-bullet-dot': {
    color: 'var(--ae-text-muted)',
    marginRight: '4px',
    userSelect: 'none',
  },
  '.cm-obs-list-num': {
    color: 'var(--ae-text-muted)',
    fontFamily: 'var(--ae-font-mono)',
    fontSize: '0.88em',
  },
  '.cm-obs-hr': {
    border: 'none',
    borderTop: '1px solid var(--ae-border-subtle)',
    margin: '10px 0',
    width: '100%',
  },
  '.cm-obs-canvas-host': {
    display: 'block',
    width: '100%',
  },
  '.cm-obs-canvas-json-done': {
    marginLeft: '10px',
    padding: '1px 8px',
    borderRadius: '5px',
    border: '1px solid var(--ae-border-default)',
    backgroundColor: 'var(--ae-bg-surface)',
    color: 'var(--ae-text-primary)',
    fontSize: '11px',
    fontFamily: 'var(--ae-font-sans)',
    fontWeight: '600',
    cursor: 'pointer',
  },
  '.cm-obs-table-card': {
    position: 'relative',
    margin: '10px 0',
    borderRadius: '10px',
    border: '1px solid var(--ae-border-default)',
    backgroundColor: 'var(--ae-bg-surface)',
    overflow: 'hidden',
  },
  '.cm-obs-table-edit-btn': {
    position: 'absolute',
    top: '6px',
    right: '6px',
    zIndex: '2',
    height: '22px',
    padding: '0 8px',
    borderRadius: '6px',
    border: '1px solid var(--ae-border-default)',
    backgroundColor: 'var(--ae-bg-elevated)',
    color: 'var(--ae-text-secondary)',
    fontSize: '11px',
    fontFamily: 'var(--ae-font-sans)',
    fontWeight: '600',
    cursor: 'pointer',
    opacity: '0',
    transition: 'opacity 120ms ease, color 120ms ease, background-color 120ms ease',
  },
  '.cm-obs-table-card:hover .cm-obs-table-edit-btn': {
    opacity: '1',
  },
  '.cm-obs-table-edit-btn:hover': {
    color: 'var(--ae-text-primary)',
    backgroundColor: 'var(--ae-bg-hover)',
  },
  '.cm-obs-table-body .md-table-scroll': {
    width: '100%',
    overflowX: 'auto',
  },
  '.cm-obs-table-body .md-table': {
    width: '100%',
    borderCollapse: 'collapse',
    fontSize: '13.5px',
    lineHeight: '1.5',
    color: 'var(--ae-text-primary)',
  },
  '.cm-obs-table-body .md-table thead': {
    backgroundColor: 'var(--ae-bg-elevated)',
  },
  '.cm-obs-table-body .md-table th': {
    textAlign: 'left',
    fontWeight: '650',
    fontSize: '12.5px',
    color: 'var(--ae-text-primary)',
    padding: '9px 12px',
    borderBottom: '1px solid var(--ae-border-default)',
    borderRight: '1px solid var(--ae-border-subtle)',
    verticalAlign: 'bottom',
  },
  '.cm-obs-table-body .md-table td': {
    padding: '8px 12px',
    borderBottom: '1px solid var(--ae-border-subtle)',
    borderRight: '1px solid var(--ae-border-subtle)',
    verticalAlign: 'top',
    color: 'var(--ae-text-secondary)',
  },
  '.cm-obs-table-body .md-table th:last-child, .cm-obs-table-body .md-table td:last-child': {
    borderRight: 'none',
  },
  '.cm-obs-table-body .md-table tbody tr:last-child td': {
    borderBottom: 'none',
  },
  '.cm-obs-table-body .md-table tbody tr:hover': {
    backgroundColor: 'var(--ae-bg-hover)',
  },
  '.cm-obs-table-body .md-table tbody tr': {
    cursor: 'text',
    transition: 'background-color 100ms ease',
  },
  '.cm-obs-table-body .md-table strong': {
    color: 'var(--ae-text-primary)',
    fontWeight: '650',
  },
  '.cm-obs-table-body .md-table .md-inline-code': {
    fontFamily: 'var(--ae-font-mono)',
    fontSize: '12px',
    padding: '1px 5px',
    borderRadius: '4px',
    backgroundColor: 'var(--ae-bg-elevated)',
    border: '1px solid var(--ae-border-subtle)',
    color: 'var(--ae-text-primary)',
  },
  '.cm-obs-table-body .md-table .md-link': {
    color: 'var(--ae-accent-primary)',
    textDecoration: 'underline',
    cursor: 'pointer',
  },
  '.cm-obs-table-raw-banner': {
    display: 'inline-flex',
    alignItems: 'center',
    gap: '6px',
    marginLeft: '8px',
  },
  '.cm-obs-table-editor': {
    margin: '10px 0',
    borderRadius: '10px',
    border: '1px solid var(--ae-accent-primary)',
    backgroundColor: 'var(--ae-bg-surface)',
    boxShadow: '0 4px 18px rgba(0, 0, 0, 0.14)',
    overflow: 'hidden',
  },
  '.cm-obs-te-bar': {
    display: 'flex',
    alignItems: 'center',
    flexWrap: 'wrap',
    gap: '4px',
    padding: '6px 8px',
    backgroundColor: 'var(--ae-bg-elevated)',
    borderBottom: '1px solid var(--ae-border-default)',
    fontFamily: 'var(--ae-font-sans)',
  },
  '.cm-obs-te-badge': {
    fontSize: '11px',
    fontWeight: '650',
    color: 'var(--ae-text-muted)',
    fontFamily: 'var(--ae-font-mono)',
    padding: '0 6px 0 2px',
  },
  '.cm-obs-te-sep': {
    width: '1px',
    height: '14px',
    backgroundColor: 'var(--ae-border-subtle)',
    margin: '0 2px',
  },
  '.cm-obs-te-spacer': {
    flex: '1',
    minWidth: '6px',
  },
  '.cm-obs-te-btn': {
    height: '23px',
    padding: '0 7px',
    borderRadius: '5px',
    border: '1px solid var(--ae-border-subtle)',
    backgroundColor: 'var(--ae-bg-surface)',
    color: 'var(--ae-text-secondary)',
    fontSize: '11px',
    fontFamily: 'var(--ae-font-sans)',
    fontWeight: '600',
    cursor: 'pointer',
  },
  '.cm-obs-te-btn:hover': {
    color: 'var(--ae-text-primary)',
    borderColor: 'var(--ae-border-strong)',
    backgroundColor: 'var(--ae-bg-hover)',
  },
  '.cm-obs-te-btn.is-active': {
    color: 'var(--ae-text-primary)',
    borderColor: 'var(--ae-accent-primary)',
    backgroundColor: 'var(--ae-bg-hover)',
  },
  '.cm-obs-te-btn--primary': {
    backgroundColor: 'var(--ae-accent-primary)',
    borderColor: 'var(--ae-accent-primary)',
    color: '#ffffff',
  },
  '.cm-obs-te-btn--primary:hover': {
    backgroundColor: 'var(--ae-accent-primary)',
    color: '#ffffff',
    opacity: '0.92',
  },
  '.cm-obs-te-btn--danger:hover': {
    color: 'var(--ae-rose-fg, #fb7185)',
    borderColor: 'var(--ae-rose-fg, #fb7185)',
  },
  '.cm-obs-te-scroll': {
    width: '100%',
    overflowX: 'auto',
  },
  '.cm-obs-te-grid': {
    width: '100%',
    borderCollapse: 'collapse',
    tableLayout: 'auto',
  },
  '.cm-obs-te-th, .cm-obs-te-td': {
    padding: '0',
    borderBottom: '1px solid var(--ae-border-subtle)',
    borderRight: '1px solid var(--ae-border-subtle)',
    verticalAlign: 'top',
    minWidth: '90px',
  },
  '.cm-obs-te-th': {
    backgroundColor: 'var(--ae-bg-elevated)',
    borderBottom: '1px solid var(--ae-border-default)',
  },
  '.cm-obs-te-th.is-cell-active, .cm-obs-te-td.is-cell-active': {
    boxShadow: 'inset 0 0 0 1.5px var(--ae-accent-primary)',
  },
  '.cm-obs-te-input': {
    display: 'block',
    width: '100%',
    minHeight: '26px',
    padding: '6px 9px',
    border: 'none',
    outline: 'none',
    resize: 'none',
    overflow: 'hidden',
    backgroundColor: 'transparent',
    color: 'var(--ae-text-primary)',
    fontFamily: 'var(--ae-font-sans)',
    fontSize: '13px',
    lineHeight: '1.45',
    boxSizing: 'border-box',
  },
  '.cm-obs-te-input--head': {
    fontWeight: '650',
    fontSize: '12.5px',
  },
  '.cm-obs-te-edge-col': {
    width: '28px',
    minWidth: '28px',
    padding: '0',
    borderBottom: '1px solid var(--ae-border-subtle)',
    textAlign: 'center',
    verticalAlign: 'middle',
    backgroundColor: 'var(--ae-bg-subtle)',
  },
  '.cm-obs-te-edge-btn, .cm-obs-te-edge-del': {
    width: '22px',
    height: '22px',
    borderRadius: '4px',
    border: 'none',
    backgroundColor: 'transparent',
    color: 'var(--ae-text-muted)',
    fontSize: '14px',
    fontWeight: '600',
    cursor: 'pointer',
    lineHeight: '1',
  },
  '.cm-obs-te-edge-btn:hover': {
    color: 'var(--ae-accent-primary)',
    backgroundColor: 'var(--ae-bg-hover)',
  },
  '.cm-obs-te-edge-del:hover': {
    color: 'var(--ae-rose-fg, #fb7185)',
    backgroundColor: 'var(--ae-bg-hover)',
  },
  '.cm-obs-te-add-row-strip': {
    display: 'block',
    width: '100%',
    padding: '5px 10px',
    border: 'none',
    backgroundColor: 'var(--ae-bg-subtle)',
    color: 'var(--ae-text-muted)',
    fontSize: '11.5px',
    fontFamily: 'var(--ae-font-sans)',
    fontWeight: '600',
    textAlign: 'left',
    cursor: 'pointer',
  },
  '.cm-obs-te-add-row-strip:hover': {
    color: 'var(--ae-text-primary)',
    backgroundColor: 'var(--ae-bg-hover)',
  },
});
