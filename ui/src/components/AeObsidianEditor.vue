<script setup lang="ts">
import {
  computed,
  getCurrentInstance,
  h,
  nextTick,
  onMounted,
  onUnmounted,
  ref,
  render,
  watch,
} from 'vue';
import {
  Compartment,
  EditorSelection,
  EditorState,
  Prec,
} from '@codemirror/state';
import {
  drawSelection,
  EditorView,
  keymap,
  placeholder as cmPlaceholder,
} from '@codemirror/view';
import { defaultKeymap, history, historyKeymap, selectAll } from '@codemirror/commands';
import { markdown } from '@codemirror/lang-markdown';
import AeCanvasBoard, { type DispatchSelectionMode } from '@/components/AeCanvasBoard.vue';
import AeInlineCanvasCard from '@/components/AeInlineCanvasCard.vue';
import AeMermaidBlock from '@/components/AeMermaidBlock.vue';
import { useCollabStore } from '@/stores/collab';
import { splitMarkdownBlocks, type MarkdownBlock } from '@/utils/markdown';
import { DEFAULT_MERMAID_TEMPLATE } from '@/utils/mermaidRenderer';
import {
  composeBlockMarkdown,
  DEFAULT_INLINE_CANVAS_HEIGHT,
  EMPTY_INLINE_CANVAS_JSON,
  summarizeInlineCanvasJson,
} from '@/utils/obsidianEditor';
import {
  externalSyncAnnotation,
  findCanvasFences,
  handleObsidianEnter,
  indentLinesInView,
  obsidianCallbacksFacet,
  obsidianCanvasField,
  obsidianDomEventHandlers,
  obsidianFocusTracker,
  obsidianLineClassesField,
  obsidianLivePreviewPlugin,
  obsidianMermaidField,
  obsidianSmartInputHandler,
  obsidianTableField,
  obsidianTheme,
  setExpandedCanvasOrdinalEffect,
  setLineClassesEffect,
  toggleLinePrefixInView,
  wrapSelectionInView,
  type LineClassEntry,
  type ParsedCanvasFence,
} from '@/utils/cmObsidianLivePreview';

const props = withDefaults(
  defineProps<{
    modelValue: string;
    rawSourceMode?: boolean;
    placeholder?: string;
    docKey?: string;
    /** Optional per-block extra classes (e.g. comment/bubble highlights). */
    blockClass?: (block: MarkdownBlock, idx: number) => Record<string, boolean> | string | string[];
    /** When true, bare Space on a selection emits a selection-shortcut instead of replacing text. */
    interceptSpaceOnSelection?: boolean;
    /** Optional active realtime collab room ID (`note:<project_id>:<rel_path>`) for inline canvases. */
    collabRoomId?: string | null;
  }>(),
  {
    rawSourceMode: false,
    placeholder: '',
    docKey: '',
    blockClass: undefined,
    interceptSpaceOnSelection: false,
    collabRoomId: null,
  }
);

const collab = useCollabStore();
const expandedCanvasRemotePeers = computed(() =>
  props.collabRoomId ? collab.getOtherPeersInRoom(props.collabRoomId) : []
);

function onExpandedCanvasCollabPresence(payload: {
  activity: string;
  cursorX?: number | null;
  cursorY?: number | null;
  selectedIds?: string[];
  activeTool?: string;
}) {
  if (!props.collabRoomId) return;
  collab.publishPresence(props.collabRoomId, payload.activity, null, null, {
    cursorX: payload.cursorX ?? null,
    cursorY: payload.cursorY ?? null,
    selectedIds: payload.selectedIds ?? [],
    activeTool: payload.activeTool ?? null,
  });
}

const emit = defineEmits<{
  (e: 'update:modelValue', val: string): void;
  (e: 'block-click', payload: { block: MarkdownBlock; idx: number }): void;
  (e: 'open-wikilink', targetName: string): void;
  (
    e: 'textarea-select',
    payload: { el: HTMLTextAreaElement; blockIdx: number; event?: MouseEvent | KeyboardEvent }
  ): void;
  (
    e: 'selection-shortcut',
    payload: {
      kind: 'quick-send' | 'quick-note' | 'dispatch';
      text: string;
      blockIdx: number;
      start: number;
      end: number;
    }
  ): void;
  (
    e: 'dispatch-selection',
    payload: {
      excerpt: string;
      preferredRuntime?: 'claude' | 'agy' | 'codex';
      mode?: DispatchSelectionMode;
    }
  ): void;
}>();

const parentAppContext = getCurrentInstance()?.appContext ?? null;
const docElRef = ref<HTMLElement | null>(null);
const cmHostRef = ref<HTMLElement | null>(null);
const rawTextareaRef = ref<HTMLTextAreaElement | null>(null);

const expandedCanvasOrdinal = ref<number | null>(null);
const hoveredGutter = ref<{ block: MarkdownBlock; idx: number; top: number } | null>(null);

let cmView: EditorView | null = null;
let lastEmittedDoc = props.modelValue ?? '';
let lastLineClassesSig = '';
const placeholderCompartment = new Compartment();

const blocks = computed<MarkdownBlock[]>(() => splitMarkdownBlocks(props.modelValue || ''));

const expandedCanvasFence = computed<ParsedCanvasFence | null>(() => {
  const ord = expandedCanvasOrdinal.value;
  if (ord === null) return null;
  const fences = findCanvasFences(props.modelValue || '');
  return fences[ord] ?? null;
});

function normalizeClassValue(
  raw: Record<string, boolean> | string | string[] | undefined
): string {
  if (!raw) return '';
  if (typeof raw === 'string') return raw;
  if (Array.isArray(raw)) return raw.filter(Boolean).join(' ');
  return Object.entries(raw)
    .filter(([, enabled]) => Boolean(enabled))
    .map(([cls]) => cls)
    .join(' ');
}

function buildLineClassEntries(): LineClassEntry[] {
  const list = blocks.value;
  const entries: LineClassEntry[] = [];
  for (let i = 0; i < list.length; i++) {
    const b = list[i];
    const extra = props.blockClass ? normalizeClassValue(props.blockClass(b, i)) : '';
    const cls = extra ? `ae-ed-line ${extra}` : 'ae-ed-line';
    for (let ln = b.startLine + 1; ln <= b.endLine + 1; ln++) {
      entries.push({ lineNumber: ln, blockIdx: i, className: cls });
    }
  }
  return entries;
}

function syncLineClassesToView(force = false) {
  if (!cmView) return;
  const entries = buildLineClassEntries();
  const sig = entries.map((e) => `${e.lineNumber}:${e.blockIdx}:${e.className}`).join('|');
  if (!force && sig === lastLineClassesSig) return;
  lastLineClassesSig = sig;
  cmView.dispatch({ effects: setLineClassesEffect.of(entries) });
}

function findBlockIndexForLineNumber(lineNumber1Based: number): number {
  const zeroLine = lineNumber1Based - 1;
  const list = blocks.value;
  for (let i = 0; i < list.length; i++) {
    if (zeroLine >= list[i].startLine && zeroLine <= list[i].endLine) {
      return i;
    }
  }
  return Math.max(0, Math.min(list.length - 1, zeroLine));
}

function emitSelectionShortcutFromView(
  view: EditorView,
  kind: 'quick-send' | 'quick-note' | 'dispatch'
): boolean {
  const sel = view.state.selection.main;
  const line = view.state.doc.lineAt(sel.from);
  const blockIdx = findBlockIndexForLineNumber(line.number);
  const selected = view.state.sliceDoc(sel.from, sel.to).trim();
  const text = kind === 'quick-note' ? selected : selected || line.text.trim();
  if (!text) return false;
  emit('selection-shortcut', {
    kind,
    text,
    blockIdx,
    start: Math.max(0, sel.from - line.from),
    end: Math.max(0, sel.to - line.from),
  });
  return true;
}

function buildExtensions() {
  const placeholderText =
    props.placeholder ||
    'Start writing freely — type # heading, - bullet, [] checklist, > quote, /canvas…';

  const customKeymap = Prec.high(
    keymap.of([
      {
        key: 'Enter',
        run: handleObsidianEnter,
      },
      {
        key: 'Tab',
        run: (view) => indentLinesInView(view, false),
      },
      {
        key: 'Shift-Tab',
        run: (view) => indentLinesInView(view, true),
      },
      {
        key: 'Mod-b',
        run: (view) => wrapSelectionInView(view, '**', 'bold'),
      },
      {
        key: 'Mod-i',
        run: (view) => wrapSelectionInView(view, '*', 'italic'),
      },
      {
        key: 'Mod-e',
        run: (view) => wrapSelectionInView(view, '`', 'code'),
      },
      {
        key: 'Mod-Shift-x',
        run: (view) => toggleLinePrefixInView(view, 'task'),
      },
      {
        key: 'Ctrl-Space',
        run: (view) => emitSelectionShortcutFromView(view, 'quick-send'),
      },
      {
        key: 'Mod-Enter',
        run: (view) => emitSelectionShortcutFromView(view, 'dispatch'),
      },
      {
        key: 'Space',
        run: (view) => {
          if (!props.interceptSpaceOnSelection) return false;
          const sel = view.state.selection.main;
          if (sel.empty) return false;
          return emitSelectionShortcutFromView(view, 'quick-note');
        },
      },
    ])
  );

  return [
    history(),
    drawSelection(),
    EditorView.lineWrapping,
    placeholderCompartment.of(cmPlaceholder(placeholderText)),
    markdown(),
    obsidianTheme,
    obsidianCallbacksFacet.of({
      onOpenWikilink: (target) => emit('open-wikilink', target),
      canvasBridge: {
        mountCanvasCard: (container, params) => {
          const vnode = h(AeInlineCanvasCard, {
            modelValue: params.json,
            height: params.height,
            expanded: params.expanded,
            collabRoomId: props.collabRoomId ?? null,
            viewportKey:
              props.collabRoomId || props.docKey
                ? `inline::${props.collabRoomId || props.docKey}::${params.ordinal}`
                : '',
            'onUpdate:modelValue': params.onUpdateJson,
            'onUpdate:height': params.onUpdateHeight,
            onExpand: params.onExpand,
            onToggleJson: params.onToggleJson,
            onDelete: params.onDelete,
            onDispatchSelection: (payload: {
              excerpt: string;
              preferredRuntime?: 'claude' | 'agy' | 'codex';
              mode?: DispatchSelectionMode;
            }) => emit('dispatch-selection', payload),
          });
          vnode.appContext = parentAppContext;
          render(vnode, container);
        },
        unmountCanvasCard: (container) => {
          render(null, container);
        },
        onExpandCanvas: (ordinal) => {
          setExpandedCanvas(ordinal);
        },
      },
      mermaidBridge: {
        mountMermaidCard: (container, params) => {
          const vnode = h(AeMermaidBlock, {
            code: params.code,
            editable: true,
            onEditCode: params.onEditCode,
            onDelete: params.onDelete,
          });
          vnode.appContext = parentAppContext;
          render(vnode, container);
        },
        unmountMermaidCard: (container) => {
          render(null, container);
        },
      },
    }),
    obsidianCanvasField,
    obsidianMermaidField,
    obsidianTableField,
    obsidianFocusTracker,
    obsidianLineClassesField,
    obsidianLivePreviewPlugin,
    obsidianSmartInputHandler,
    obsidianDomEventHandlers,
    customKeymap,
    keymap.of([...defaultKeymap, ...historyKeymap]),
    EditorView.updateListener.of((update) => {
      if (update.docChanged) {
        const isExternal = update.transactions.some((tr) =>
          tr.annotation(externalSyncAnnotation)
        );
        if (!isExternal) {
          const nextDoc = update.state.doc.toString();
          lastEmittedDoc = nextDoc;
          emit('update:modelValue', nextDoc);
        }
      }
    }),
    EditorView.domEventHandlers({
      mousedown(_ev, view) {
        void nextTick(() => {
          if (!cmView || cmView !== view) return;
          const head = view.state.selection.main.head;
          const ln = view.state.doc.lineAt(head).number;
          const idx = findBlockIndexForLineNumber(ln);
          const block = blocks.value[idx];
          if (block) emit('block-click', { block, idx });
        });
        return false;
      },
    }),
  ];
}

function mountCodeMirror() {
  destroyCodeMirror();
  const host = cmHostRef.value;
  if (!host || props.rawSourceMode) return;

  const initialDoc = props.modelValue ?? '';
  lastEmittedDoc = initialDoc;
  lastLineClassesSig = '';

  const state = EditorState.create({
    doc: initialDoc,
    extensions: buildExtensions(),
  });
  cmView = new EditorView({ state, parent: host });
  syncLineClassesToView(true);
  if (expandedCanvasOrdinal.value !== null) {
    cmView.dispatch({
      effects: setExpandedCanvasOrdinalEffect.of(expandedCanvasOrdinal.value),
    });
  }
}

function destroyCodeMirror() {
  if (cmView) {
    cmView.destroy();
    cmView = null;
  }
  lastLineClassesSig = '';
}

function setExpandedCanvas(ordinal: number | null) {
  expandedCanvasOrdinal.value = ordinal;
  if (cmView) {
    cmView.dispatch({ effects: setExpandedCanvasOrdinalEffect.of(ordinal) });
  }
}

function updateExpandedCanvasJson(nextJson: string) {
  const ord = expandedCanvasOrdinal.value;
  if (ord === null) return;
  const docStr = cmView ? cmView.state.doc.toString() : (props.modelValue || '');
  const fence = findCanvasFences(docStr)[ord];
  if (!fence) return;
  const replacement = composeBlockMarkdown(
    { kind: 'canvas', indent: '', height: fence.height, inner: nextJson },
    nextJson
  );
  if (cmView) {
    if (cmView.state.sliceDoc(fence.from, fence.to) === replacement) return;
    cmView.dispatch({
      changes: { from: fence.from, to: fence.to, insert: replacement },
    });
  } else {
    const nextDoc = docStr.slice(0, fence.from) + replacement + docStr.slice(fence.to);
    lastEmittedDoc = nextDoc;
    emit('update:modelValue', nextDoc);
  }
}

function handleDocMouseMove(ev: MouseEvent) {
  const root = docElRef.value;
  if (!root || props.rawSourceMode) {
    hoveredGutter.value = null;
    return;
  }
  const target = ev.target as HTMLElement | null;
  if (target?.closest('.ae-ed-gutter-slot')) {
    return;
  }
  const lineEl = target?.closest('.cm-line') as HTMLElement | null;
  if (!lineEl || !root.contains(lineEl)) {
    hoveredGutter.value = null;
    return;
  }
  const idxAttr = lineEl.dataset.blockRowIdx;
  if (idxAttr === undefined) {
    hoveredGutter.value = null;
    return;
  }
  const idx = Number(idxAttr);
  const block = Number.isFinite(idx) ? blocks.value[idx] : undefined;
  if (!block) {
    hoveredGutter.value = null;
    return;
  }
  const rootRect = root.getBoundingClientRect();
  const lineRect = lineEl.getBoundingClientRect();
  hoveredGutter.value = {
    block,
    idx,
    top: Math.max(0, Math.round(lineRect.top - rootRect.top)),
  };
}

function handleDocMouseLeave() {
  hoveredGutter.value = null;
}

function focusBlock(blockIdx: number, cursorPos: number | 'end' = 'end') {
  if (props.rawSourceMode) {
    rawTextareaRef.value?.focus();
    return;
  }
  const view = cmView;
  if (!view) return;
  const list = blocks.value;
  const clampedIdx = Math.max(0, Math.min(list.length - 1, blockIdx));
  const block = list[clampedIdx];
  const lineNo = block ? Math.max(1, Math.min(view.state.doc.lines, block.startLine + 1)) : 1;
  const line = view.state.doc.line(lineNo);
  const pos =
    cursorPos === 'end'
      ? line.to
      : Math.max(line.from, Math.min(line.to, line.from + cursorPos));
  view.dispatch({
    selection: EditorSelection.cursor(pos),
    scrollIntoView: true,
  });
  view.focus();
}

function blurBlock() {
  if (cmView) {
    cmView.contentDOM.blur();
  }
  rawTextareaRef.value?.blur();
}

function selectAllDocument() {
  if (props.rawSourceMode) {
    const el = rawTextareaRef.value;
    if (el) {
      el.focus();
      el.setSelectionRange(0, el.value.length);
    }
    return;
  }
  if (cmView) {
    cmView.focus();
    selectAll(cmView);
  }
}

function insertInlineCanvas(targetIdx?: number) {
  const fence = composeBlockMarkdown(
    {
      kind: 'canvas',
      indent: '',
      height: DEFAULT_INLINE_CANVAS_HEIGHT,
      inner: EMPTY_INLINE_CANVAS_JSON,
    },
    EMPTY_INLINE_CANVAS_JSON
  );

  if (props.rawSourceMode || !cmView) {
    const val = props.modelValue || '';
    const el = rawTextareaRef.value;
    const pos = el ? (el.selectionEnd ?? val.length) : val.length;
    const prefix = pos > 0 && !val.slice(0, pos).endsWith('\n') ? '\n\n' : pos > 0 ? '\n' : '';
    const suffix = val.slice(pos).startsWith('\n') ? '\n' : '\n\n';
    const next = `${val.slice(0, pos)}${prefix}${fence}${suffix}${val.slice(pos)}`;
    lastEmittedDoc = next;
    emit('update:modelValue', next);
    return;
  }

  const view = cmView;
  const doc = view.state.doc;
  let lineNo: number;
  if (targetIdx !== undefined) {
    const b = blocks.value[Math.max(0, Math.min(blocks.value.length - 1, targetIdx))];
    lineNo = b ? Math.max(1, Math.min(doc.lines, b.endLine + 1)) : doc.lines;
  } else if (view.hasFocus) {
    lineNo = doc.lineAt(view.state.selection.main.head).number;
  } else {
    lineNo = doc.lines;
  }

  const line = doc.line(lineNo);
  const hasBlankAfter = lineNo < doc.lines && doc.line(lineNo + 1).text.trim() === '';
  let from: number;
  let to: number;
  let insert: string;

  if (line.text.trim() === '') {
    from = line.from;
    to = line.to;
    insert = hasBlankAfter ? fence : `${fence}\n`;
  } else {
    from = line.to;
    to = line.to;
    insert = hasBlankAfter ? `\n${fence}` : `\n${fence}\n`;
  }

  view.dispatch({
    changes: { from, to, insert },
    selection: EditorSelection.cursor(from + insert.length),
    scrollIntoView: true,
  });
}

function insertMermaidDiagram(targetIdx?: number) {
  const fence = `\`\`\`mermaid\n${DEFAULT_MERMAID_TEMPLATE}\n\`\`\``;
  if (props.rawSourceMode || !cmView) {
    const val = props.modelValue || '';
    const el = rawTextareaRef.value;
    const pos = el ? (el.selectionEnd ?? val.length) : val.length;
    const prefix = pos > 0 && !val.slice(0, pos).endsWith('\n') ? '\n\n' : pos > 0 ? '\n' : '';
    const suffix = val.slice(pos).startsWith('\n') ? '\n' : '\n\n';
    const next = `${val.slice(0, pos)}${prefix}${fence}${suffix}${val.slice(pos)}`;
    lastEmittedDoc = next;
    emit('update:modelValue', next);
    return;
  }

  const view = cmView;
  const doc = view.state.doc;
  let lineNo: number;
  if (targetIdx !== undefined) {
    const b = blocks.value[Math.max(0, Math.min(blocks.value.length - 1, targetIdx))];
    lineNo = b ? Math.max(1, Math.min(doc.lines, b.endLine + 1)) : doc.lines;
  } else if (view.hasFocus) {
    lineNo = doc.lineAt(view.state.selection.main.head).number;
  } else {
    lineNo = doc.lines;
  }

  const line = doc.line(lineNo);
  const hasBlankAfter = lineNo < doc.lines && doc.line(lineNo + 1).text.trim() === '';
  let from: number;
  let to: number;
  let insert: string;

  if (line.text.trim() === '') {
    from = line.from;
    to = line.to;
    insert = hasBlankAfter ? fence : `${fence}\n`;
  } else {
    from = line.to;
    to = line.to;
    insert = hasBlankAfter ? `\n${fence}` : `\n${fence}\n`;
  }

  view.dispatch({
    changes: { from, to, insert },
    selection: EditorSelection.cursor(from + insert.length),
    scrollIntoView: true,
  });
}

function insertMarkdownTable() {
  const snippet =
    '| Column 1 | Column 2 | Column 3 |\n| --- | --- | --- |\n| Value | Value | Value |';
  if (props.rawSourceMode || !cmView) {
    const val = props.modelValue || '';
    const el = rawTextareaRef.value;
    const pos = el ? (el.selectionEnd ?? val.length) : val.length;
    const prefix = pos > 0 && !val.slice(0, pos).endsWith('\n') ? '\n\n' : pos > 0 ? '\n' : '';
    const suffix = val.slice(pos).startsWith('\n') ? '\n' : '\n\n';
    const next = `${val.slice(0, pos)}${prefix}${snippet}${suffix}${val.slice(pos)}`;
    lastEmittedDoc = next;
    emit('update:modelValue', next);
    return;
  }

  const view = cmView;
  view.focus();
  const doc = view.state.doc;
  const cursorLine = doc.lineAt(view.state.selection.main.to);
  const from = cursorLine.to;
  const isEmptyLine = cursorLine.text.trim().length === 0;
  const hasBlankAfter = cursorLine.number < doc.lines && doc.line(cursorLine.number + 1).text.trim() === '';
  let insert: string;
  if (isEmptyLine && cursorLine.number === 1 && doc.lines === 1) {
    insert = `${snippet}\n`;
  } else if (isEmptyLine) {
    insert = hasBlankAfter ? snippet : `${snippet}\n`;
  } else {
    insert = hasBlankAfter ? `\n\n${snippet}` : `\n\n${snippet}\n`;
  }
  view.dispatch({
    changes: { from, to: from, insert },
    selection: EditorSelection.cursor(from + insert.length),
    scrollIntoView: true,
  });
}

function getSelectedText(): string {
  if (props.rawSourceMode && rawTextareaRef.value) {
    const el = rawTextareaRef.value;
    const start = el.selectionStart ?? 0;
    const end = el.selectionEnd ?? 0;
    return end > start ? el.value.slice(start, end).trim() : '';
  }
  if (cmView) {
    const { from, to } = cmView.state.selection.main;
    if (to > from) {
      return cmView.state.sliceDoc(from, to).trim();
    }
  }
  if (typeof window !== 'undefined') {
    return window.getSelection()?.toString().trim() ?? '';
  }
  return '';
}

function insertMarkdownHelper(
  kind: 'h2' | 'bold' | 'italic' | 'code' | 'task' | 'canvas' | 'mermaid' | 'table'
) {
  if (kind === 'canvas') {
    insertInlineCanvas();
    return;
  }
  if (kind === 'mermaid') {
    insertMermaidDiagram();
    return;
  }
  if (kind === 'table') {
    insertMarkdownTable();
    return;
  }

  if (props.rawSourceMode && rawTextareaRef.value) {
    const el = rawTextareaRef.value;
    const start = el.selectionStart ?? 0;
    const end = el.selectionEnd ?? 0;
    const val = props.modelValue || '';
    if (kind === 'h2' || kind === 'task') {
      const prefix = kind === 'h2' ? '## ' : '- [ ] ';
      const lineStart = val.lastIndexOf('\n', start - 1) + 1;
      emit('update:modelValue', val.slice(0, lineStart) + prefix + val.slice(lineStart));
      return;
    }
    const wrap = kind === 'bold' ? '**' : kind === 'italic' ? '*' : '`';
    const inner = val.slice(start, end) || kind;
    emit('update:modelValue', val.slice(0, start) + wrap + inner + wrap + val.slice(end));
    return;
  }

  if (!cmView) return;
  cmView.focus();
  if (kind === 'h2' || kind === 'task') {
    toggleLinePrefixInView(cmView, kind);
  } else {
    const delim = kind === 'bold' ? '**' : kind === 'italic' ? '*' : '`';
    wrapSelectionInView(cmView, delim, kind);
  }
}

function getActiveBlockIdx(): number | null {
  if (!cmView || !cmView.hasFocus) return null;
  const ln = cmView.state.doc.lineAt(cmView.state.selection.main.head).number;
  return findBlockIndexForLineNumber(ln);
}

watch(
  () => props.modelValue,
  (nextVal) => {
    const normalized = nextVal ?? '';
    if (!cmView) {
      lastEmittedDoc = normalized;
      return;
    }
    const curDoc = cmView.state.doc.toString();
    if (normalized === curDoc || normalized === lastEmittedDoc) {
      lastEmittedDoc = normalized;
      syncLineClassesToView();
      return;
    }
    lastEmittedDoc = normalized;
    const curSel = cmView.state.selection.main;
    const nextAnchor = Math.min(curSel.anchor, normalized.length);
    const nextHead = Math.min(curSel.head, normalized.length);
    cmView.dispatch({
      changes: { from: 0, to: curDoc.length, insert: normalized },
      selection: EditorSelection.range(nextAnchor, nextHead),
      annotations: externalSyncAnnotation.of(true),
    });
    syncLineClassesToView(true);
  }
);

watch(
  () => props.docKey,
  (nextKey, prevKey) => {
    if (nextKey !== prevKey) {
      expandedCanvasOrdinal.value = null;
      hoveredGutter.value = null;
      void nextTick(() => mountCodeMirror());
    }
  }
);

watch(
  () => props.rawSourceMode,
  (isRaw) => {
    expandedCanvasOrdinal.value = null;
    hoveredGutter.value = null;
    if (isRaw) {
      destroyCodeMirror();
    } else {
      void nextTick(() => mountCodeMirror());
    }
  }
);

watch(
  () => props.placeholder,
  (nextPh) => {
    if (!cmView) return;
    cmView.dispatch({
      effects: placeholderCompartment.reconfigure(
        cmPlaceholder(
          nextPh ||
            'Start writing freely — type # heading, - bullet, [] checklist, > quote, /canvas…'
        )
      ),
    });
  }
);

// Re-sync external line highlights whenever blockClass dependencies change (e.g. comments / bubbles)
watch(
  () => buildLineClassEntries(),
  () => {
    syncLineClassesToView();
  }
);

onMounted(() => {
  if (!props.rawSourceMode) {
    mountCodeMirror();
  }
});

onUnmounted(() => {
  destroyCodeMirror();
});

defineExpose({
  focusBlock,
  blurBlock,
  selectAllDocument,
  insertMarkdownHelper,
  insertInlineCanvas,
  insertMermaidDiagram,
  insertMarkdownTable,
  getSelectedText,
  getActiveBlockIdx,
  getActiveTextarea: () => (props.rawSourceMode ? rawTextareaRef.value : null),
  getDocEl: () => docElRef.value,
});
</script>

<template>
  <textarea
    v-if="rawSourceMode"
    ref="rawTextareaRef"
    class="ae-ed-raw-source sf-raw-source raw-source-textarea"
    :value="modelValue"
    :placeholder="placeholder || 'Write Markdown freely…'"
    @input="emit('update:modelValue', ($event.target as HTMLTextAreaElement).value)"
    @select="emit('textarea-select', { el: $event.target as HTMLTextAreaElement, blockIdx: -1 })"
    @mouseup="emit('textarea-select', { el: $event.target as HTMLTextAreaElement, blockIdx: -1, event: $event })"
    @keyup="emit('textarea-select', { el: $event.target as HTMLTextAreaElement, blockIdx: -1, event: $event })"
  />

  <div
    v-else
    ref="docElRef"
    class="ae-ed-doc live-blocks"
    @mousemove="handleDocMouseMove"
    @mouseleave="handleDocMouseLeave"
  >
    <div ref="cmHostRef" class="ae-ed-cm-host" />

    <!-- Optional right-gutter slot (e.g. SpecFlow comment trigger) anchored to the hovered line -->
    <div
      v-if="hoveredGutter"
      class="ae-ed-gutter-slot"
      :style="{ top: `${hoveredGutter.top}px` }"
    >
      <slot name="block-gutter" :block="hoveredGutter.block" :idx="hoveredGutter.idx" />
    </div>
  </div>

  <!-- Fullscreen Expanded Inline Canvas Modal -->
  <Teleport to="body">
    <div
      v-if="expandedCanvasFence"
      class="ae-ed-canvas-modal"
      @click.self="setExpandedCanvas(null)"
    >
      <div class="ae-ed-canvas-modal-card">
        <div class="ae-ed-canvas-modal-header">
          <div class="ae-ed-canvas-title">
            <svg viewBox="0 0 16 16" width="14" height="14" fill="none" aria-hidden="true">
              <rect x="2" y="2.5" width="5" height="4.5" rx="1.2" stroke="currentColor" stroke-width="1.35" />
              <rect x="9" y="9" width="5" height="4.5" rx="1.2" stroke="currentColor" stroke-width="1.35" />
              <path d="M7 4.75h2.2a1.8 1.8 0 0 1 1.8 1.8V9" stroke="currentColor" stroke-width="1.3" stroke-linecap="round" />
            </svg>
            <span>Inline Canvas</span>
            <span class="ae-ed-canvas-meta mono">
              {{ summarizeInlineCanvasJson(expandedCanvasFence.json).label }}
            </span>
          </div>
          <button
            type="button"
            class="ae-ed-canvas-modal-close"
            @click="setExpandedCanvas(null)"
          >
            Done
          </button>
        </div>
        <div class="ae-ed-canvas-modal-body">
          <AeCanvasBoard
            :model-value="expandedCanvasFence.json"
            :viewport-key="
              (props.collabRoomId || props.docKey) && expandedCanvasOrdinal !== null
                ? `inline::${props.collabRoomId || props.docKey}::${expandedCanvasOrdinal}`
                : ''
            "
            :embedded="false"
            :remote-peers="expandedCanvasRemotePeers"
            :self-user-id="collab.selfActor?.user_id ?? null"
            @update:model-value="updateExpandedCanvasJson"
            @collab-presence="onExpandedCanvasCollabPresence"
            @dispatch-selection="emit('dispatch-selection', $event)"
          />
        </div>
      </div>
    </div>
  </Teleport>
</template>

<style scoped>
.ae-ed-raw-source {
  width: 100%;
  min-height: 58vh;
  border: none;
  background: transparent;
  color: var(--ae-text-primary);
  font-family: var(--ae-font-mono);
  font-size: 13.5px;
  line-height: 1.7;
  outline: none;
  resize: vertical;
}

.ae-ed-doc {
  position: relative;
  display: flex;
  flex-direction: column;
  min-height: 220px;
}

.ae-ed-cm-host {
  width: 100%;
  min-height: 220px;
}

.ae-ed-gutter-slot {
  position: absolute;
  right: 0;
  z-index: 5;
  pointer-events: auto;
}

/* Keep SpecFlow's hover comment button visible when anchored in the gutter slot */
.ae-ed-gutter-slot :deep(.sf-cm-trigger) {
  opacity: 0.78;
}

.ae-ed-gutter-slot :deep(.sf-cm-trigger:hover) {
  opacity: 1;
}

/* Fullscreen Expanded Canvas Modal */
.ae-ed-canvas-modal {
  position: fixed;
  inset: 0;
  z-index: 1200;
  background: rgba(5, 8, 15, 0.72);
  backdrop-filter: blur(8px);
  -webkit-backdrop-filter: blur(8px);
  display: flex;
  align-items: center;
  justify-content: center;
  padding: 20px;
}

.ae-ed-canvas-modal-card {
  width: min(1320px, 96vw);
  height: min(860px, 90vh);
  border-radius: 14px;
  border: 1px solid var(--ae-border-strong, var(--ae-border-default));
  background: var(--ae-bg-surface);
  box-shadow: var(--ae-shadow-popover, 0 24px 64px rgba(0, 0, 0, 0.55));
  display: flex;
  flex-direction: column;
  overflow: hidden;
}

.ae-ed-canvas-modal-header {
  display: flex;
  align-items: center;
  justify-content: space-between;
  padding: 10px 14px;
  border-bottom: 1px solid var(--ae-border-subtle);
  background: var(--ae-bg-elevated);
}

.ae-ed-canvas-title {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  font-size: 12px;
  font-weight: 600;
  color: var(--ae-text-primary);
}

.ae-ed-canvas-title svg {
  color: var(--ae-accent-primary);
}

.ae-ed-canvas-meta {
  font-size: 10.5px;
  font-weight: 500;
  color: var(--ae-text-muted);
  padding: 1px 6px;
  border-radius: 999px;
  background: var(--ae-bg-surface);
  border: 1px solid var(--ae-border-subtle);
}

.ae-ed-canvas-modal-close {
  height: 28px;
  padding: 0 12px;
  border-radius: 7px;
  border: 1px solid var(--ae-border-default);
  background: var(--ae-bg-surface);
  color: var(--ae-text-primary);
  font-size: 12px;
  font-weight: 600;
  cursor: pointer;
}

.ae-ed-canvas-modal-close:hover {
  background: var(--ae-bg-hover);
}

.ae-ed-canvas-modal-body {
  flex: 1;
  min-height: 0;
  display: flex;
  flex-direction: column;
  position: relative;
}
</style>
