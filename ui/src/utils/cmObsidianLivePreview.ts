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
  findMarkdownTables,
  renderMarkdownTableHtml,
  type ParsedMarkdownTable,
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
    editBtn.title = 'Edit Markdown table';
    editBtn.textContent = 'Edit';
    editBtn.onmousedown = (ev) => {
      ev.preventDefault();
      ev.stopPropagation();
      const targetLineNum = Math.min(view.state.doc.lines, Math.max(1, this.startLine));
      const line = view.state.doc.line(targetLineNum);
      view.focus();
      view.dispatch({
        selection: EditorSelection.cursor(line.from),
        effects: setEditorFocusedEffect.of(true),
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
      const rowEl = target?.closest('tr[data-table-line]') as HTMLElement | null;
      const requestedLine = Number(rowEl?.dataset.tableLine || this.startLine);
      const targetLineNum = Math.min(
        view.state.doc.lines,
        Math.max(1, Number.isFinite(requestedLine) ? requestedLine : this.startLine)
      );
      const line = view.state.doc.line(targetLineNum);
      view.focus();
      view.dispatch({
        selection: EditorSelection.cursor(line.from),
        effects: setEditorFocusedEffect.of(true),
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
          effects: toggleTableRawEffect.of(this.ordinal),
        });
      } else {
        const afterPos = Math.min(view.state.doc.length, live.to + 1);
        view.dispatch({
          selection: EditorSelection.cursor(afterPos),
          effects: toggleTableRawEffect.of(this.ordinal),
        });
      }
    };
    return btn;
  }

  ignoreEvent(): boolean {
    return true;
  }
}

interface TableFieldState {
  focused: boolean;
  renderedLineSet: Set<number>;
  decorations: DecorationSet;
}

function buildTableDecorations(
  state: EditorState,
  focused: boolean
): { renderedLineSet: Set<number>; decorations: DecorationSet } {
  const renderedLineSet = new Set<number>();
  const tables = findMarkdownTables(state.doc.toString());
  if (tables.length === 0) {
    return { renderedLineSet, decorations: Decoration.none };
  }

  const selRanges = state.selection.ranges;
  const builder = new RangeSetBuilder<Decoration>();
  for (const table of tables) {
    const active = focused && selectionTouchesRange(selRanges, table.from, table.to);
    if (active) {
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
  return { renderedLineSet, decorations: builder.finish() };
}

export const obsidianTableField = StateField.define<TableFieldState>({
  create(state) {
    const built = buildTableDecorations(state, false);
    return {
      focused: false,
      renderedLineSet: built.renderedLineSet,
      decorations: built.decorations,
    };
  },
  update(value, tr) {
    let focused = value.focused;
    let changed = tr.docChanged || tr.selection !== null;
    for (const eff of tr.effects) {
      if (eff.is(setEditorFocusedEffect)) {
        if (focused !== eff.value) {
          focused = eff.value;
          changed = true;
        }
      } else if (eff.is(toggleTableRawEffect)) {
        changed = true;
      }
    }
    if (!changed) return value;
    const built = buildTableDecorations(tr.state, focused);
    return {
      focused,
      renderedLineSet: built.renderedLineSet,
      decorations: built.decorations,
    };
  },
  provide: (field) => EditorView.decorations.from(field, (v) => v.decorations),
});

export const obsidianFocusTracker: Extension = EditorView.focusChangeEffect.of(
  (_state, focusing) => setEditorFocusedEffect.of(focusing)
);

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
              e.is(toggleTableRawEffect)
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
});
