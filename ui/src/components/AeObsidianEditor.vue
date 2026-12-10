<script setup lang="ts">
import { computed, nextTick, onMounted, onUnmounted, ref, watch } from 'vue';
import AeCanvasBoard, { type DispatchSelectionMode } from '@/components/AeCanvasBoard.vue';
import { splitMarkdownBlocks, type MarkdownBlock } from '@/utils/markdown';
import { safeHttpUrl } from '@/utils/urlSafety';
import {
  composeBlockMarkdown,
  DEFAULT_INLINE_CANVAS_HEIGHT,
  EMPTY_INLINE_CANVAS_JSON,
  extractSelectionBlockRange,
  getRenderedOffsetAtPoint,
  isCanvasFenceHeader,
  mapVisualOffsetToRawOffset,
  parseBlockMeta,
  replaceRenderedSelection,
  summarizeInlineCanvasJson,
  type ParsedBlockMeta,
} from '@/utils/obsidianEditor';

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
  }>(),
  {
    rawSourceMode: false,
    placeholder: '',
    docKey: '',
    blockClass: undefined,
    interceptSpaceOnSelection: false,
  }
);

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

const docElRef = ref<HTMLElement | null>(null);
const rawTextareaRef = ref<HTMLTextAreaElement | null>(null);
const activeBlockIdx = ref<number | null>(null);
const expandedCanvasIdx = ref<number | null>(null);
const resizingCanvas = ref<{
  idx: number;
  startY: number;
  startHeight: number;
  currentHeight: number;
} | null>(null);
const isAllDocSelected = ref(false);
const blockEls = new Map<number, HTMLTextAreaElement>();
let mouseDownPos: { x: number; y: number } | null = null;
let lastKnownCursorPos = 0;

const blocks = computed<MarkdownBlock[]>(() => splitMarkdownBlocks(props.modelValue || ''));

const expandedCanvasMeta = computed<{ idx: number; meta: ParsedBlockMeta } | null>(() => {
  const idx = expandedCanvasIdx.value;
  if (idx === null) return null;
  const b = blocks.value[idx];
  if (!b) return null;
  const meta = parseBlockMeta(b);
  if (meta.kind !== 'canvas') return null;
  return { idx, meta };
});

watch(
  () => props.rawSourceMode,
  () => {
    activeBlockIdx.value = null;
    expandedCanvasIdx.value = null;
    isAllDocSelected.value = false;
  }
);

watch(
  () => props.docKey,
  (nextKey, prevKey) => {
    if (nextKey !== prevKey) {
      activeBlockIdx.value = null;
      expandedCanvasIdx.value = null;
      isAllDocSelected.value = false;
    }
  }
);

// Preserve active block focus if an external poll replaces modelValue underneath the user
watch(
  () => props.modelValue,
  () => {
    const idx = activeBlockIdx.value;
    if (idx === null) return;
    void nextTick(() => {
      const clamped = Math.max(0, Math.min(blocks.value.length - 1, idx));
      if (activeBlockIdx.value !== clamped) activeBlockIdx.value = clamped;
      const el = blockEls.get(clamped);
      if (!el || el === document.activeElement) return;
      autoSize(el);
      const pos = Math.max(0, Math.min(el.value.length, lastKnownCursorPos));
      el.focus();
      try {
        el.setSelectionRange(pos, pos);
      } catch {
        // ignore
      }
    });
  }
);

function setBlockRef(idx: number, el: unknown) {
  if (el instanceof HTMLTextAreaElement) {
    blockEls.set(idx, el);
    autoSize(el);
  } else {
    blockEls.delete(idx);
  }
}

function escHtml(s: string): string {
  return String(s ?? '')
    .replace(/&/g, '&amp;')
    .replace(/</g, '&lt;')
    .replace(/>/g, '&gt;')
    .replace(/"/g, '&quot;')
    .replace(/'/g, '&#39;');
}

function renderInlineMd(raw: string): string {
  const sanitized = String(raw ?? '').replace(/\u0000/g, '');
  const codeSpans: string[] = [];
  let s = escHtml(sanitized).replace(/`([^`]+)`/g, (_m, code: string) => {
    const idx = codeSpans.length;
    codeSpans.push(`<code class="ae-ed-inline-code">${code}</code>`);
    return `\u0000CODE${idx}\u0000`;
  });

  const linkSpans: string[] = [];
  s = s.replace(/\[([^\]]+)\]\((https?:\/\/[^\s)\u0000]+)\)/g, (_m, label: string, escapedUrl: string) => {
    const unescapedUrl = escapedUrl.replace(/&amp;/g, '&');
    const safe = safeHttpUrl(unescapedUrl);
    if (!safe) return label;
    const hrefVal = !unescapedUrl.endsWith('/') && safe === `${unescapedUrl}/` ? unescapedUrl : safe;
    const idx = linkSpans.length;
    linkSpans.push(
      `<a class="ae-ed-link md-link" href="${escHtml(hrefVal)}" target="_blank" rel="noopener noreferrer">${label}</a>`
    );
    return `\u0000LINK${idx}\u0000`;
  });

  const wikiSpans: string[] = [];
  s = s.replace(/\[\[([^\]]+)\]\]/g, (_m, target: string) => {
    const idx = wikiSpans.length;
    wikiSpans.push(`<span class="ae-ed-wikilink" data-wikilink="${target}">${target}</span>`);
    return `\u0000WIKI${idx}\u0000`;
  });

  s = s.replace(/\*\*\*([^*]+)\*\*\*/g, '<strong><em>$1</em></strong>');
  s = s.replace(/\*\*([^*]+)\*\*/g, '<strong>$1</strong>');
  s = s.replace(/__([^_]+)__/g, '<strong>$1</strong>');
  s = s.replace(/~~([^~]+)~~/g, '<del>$1</del>');
  s = s.replace(/(^|[^*])\*([^*]+)\*/g, '$1<em>$2</em>');

  const restore = (html: string, pat: RegExp, arr: string[]) =>
    html
      .split(/(<[^>]*>)/g)
      .map((part, i) => (i % 2 === 1 ? part : part.replace(pat, (_m, n: string) => arr[Number(n)] ?? '')))
      .join('');

  s = restore(s, /\u0000WIKI(\d+)\u0000/g, wikiSpans);
  s = restore(s, /\u0000LINK(\d+)\u0000/g, linkSpans);
  s = restore(s, /\u0000CODE(\d+)\u0000/g, codeSpans);
  return s;
}

function autoSize(el: HTMLTextAreaElement | null | undefined) {
  if (!el) return;
  el.style.height = '0px';
  el.style.height = `${Math.max(24, el.scrollHeight)}px`;
}

function updateBlockMarkdown(blockIdx: number, nextLine: string) {
  const parts = blocks.value.map((b, i) => (i === blockIdx ? nextLine : b.text));
  emit('update:modelValue', parts.join('\n'));
}

function createEmptyCanvasMarkdown(height = DEFAULT_INLINE_CANVAS_HEIGHT): string {
  return composeBlockMarkdown(
    { kind: 'canvas', indent: '', height, inner: EMPTY_INLINE_CANVAS_JSON },
    EMPTY_INLINE_CANVAS_JSON
  );
}

function replaceBlockWithCanvas(idx: number) {
  const parts = blocks.value.map((x) => x.text);
  const fence = createEmptyCanvasMarkdown();
  const needsTrailingBlank = idx >= parts.length - 1 || parts[idx + 1].trim() !== '';
  if (needsTrailingBlank) {
    parts.splice(idx, 1, fence, '');
  } else {
    parts.splice(idx, 1, fence);
  }
  activeBlockIdx.value = null;
  isAllDocSelected.value = false;
  emit('update:modelValue', parts.join('\n'));
}

function updateCanvasBlock(idx: number, nextJson: string, height?: number) {
  const b = blocks.value[idx];
  if (!b) return;
  const meta = parseBlockMeta(b);
  const h = height ?? meta.height ?? DEFAULT_INLINE_CANVAS_HEIGHT;
  updateBlockMarkdown(idx, composeBlockMarkdown({ kind: 'canvas', indent: '', height: h, inner: nextJson }, nextJson));
}

function updateCanvasBlockHeight(idx: number, nextHeight: number) {
  const b = blocks.value[idx];
  if (!b) return;
  const meta = parseBlockMeta(b);
  if (meta.kind !== 'canvas') return;
  const clamped = Math.round(Math.max(220, Math.min(820, nextHeight)));
  updateBlockMarkdown(idx, composeBlockMarkdown({ ...meta, height: clamped }, meta.inner));
}

function getCanvasHeight(idx: number, meta: ParsedBlockMeta): number {
  if (resizingCanvas.value && resizingCanvas.value.idx === idx) {
    return resizingCanvas.value.currentHeight;
  }
  return meta.height ?? DEFAULT_INLINE_CANVAS_HEIGHT;
}

function deleteCanvasBlock(idx: number) {
  if (expandedCanvasIdx.value === idx) expandedCanvasIdx.value = null;
  if (activeBlockIdx.value === idx) activeBlockIdx.value = null;
  const parts = blocks.value.map((x) => x.text);
  if (idx < 0 || idx >= parts.length) return;
  parts.splice(idx, 1);
  emit('update:modelValue', parts.join('\n'));
}

function onCanvasResizeMove(ev: PointerEvent) {
  const state = resizingCanvas.value;
  if (!state) return;
  state.currentHeight = Math.round(
    Math.max(220, Math.min(820, state.startHeight + (ev.clientY - state.startY)))
  );
}

function stopCanvasResize() {
  window.removeEventListener('pointermove', onCanvasResizeMove);
  window.removeEventListener('pointerup', stopCanvasResize);
  window.removeEventListener('pointercancel', stopCanvasResize);
  const state = resizingCanvas.value;
  resizingCanvas.value = null;
  if (state && state.currentHeight !== state.startHeight) {
    updateCanvasBlockHeight(state.idx, state.currentHeight);
  }
}

function startCanvasResize(idx: number, initialHeight: number, ev: PointerEvent) {
  ev.preventDefault();
  ev.stopPropagation();
  resizingCanvas.value = {
    idx,
    startY: ev.clientY,
    startHeight: initialHeight,
    currentHeight: initialHeight,
  };
  window.addEventListener('pointermove', onCanvasResizeMove);
  window.addEventListener('pointerup', stopCanvasResize);
  window.addEventListener('pointercancel', stopCanvasResize);
}

function insertInlineCanvas(targetIdx?: number) {
  const fence = createEmptyCanvasMarkdown();
  if (props.rawSourceMode) {
    const val = props.modelValue || '';
    const el = rawTextareaRef.value;
    const pos = el ? (el.selectionEnd ?? val.length) : val.length;
    const prefix = pos > 0 && !val.slice(0, pos).endsWith('\n') ? '\n\n' : pos > 0 ? '\n' : '';
    const suffix = val.slice(pos).startsWith('\n') ? '\n' : '\n\n';
    emit('update:modelValue', `${val.slice(0, pos)}${prefix}${fence}${suffix}${val.slice(pos)}`);
    return;
  }

  const parts = blocks.value.map((x) => x.text);
  const idx = targetIdx !== undefined ? targetIdx : activeBlockIdx.value;
  if (idx !== null && idx >= 0 && idx < parts.length) {
    if (parts[idx].trim() === '') {
      const needsBlank = idx >= parts.length - 1 || parts[idx + 1].trim() !== '';
      parts.splice(idx, 1, ...(needsBlank ? [fence, ''] : [fence]));
    } else {
      const needsBlank = idx >= parts.length - 1 || parts[idx + 1].trim() !== '';
      parts.splice(idx + 1, 0, ...(needsBlank ? [fence, ''] : [fence]));
    }
  } else if (parts.length === 1 && parts[0].trim() === '') {
    parts.splice(0, 1, fence, '');
  } else if (parts.length > 0 && parts[parts.length - 1].trim() === '') {
    parts.splice(parts.length - 1, 1, fence, '');
  } else {
    parts.push(fence, '');
  }
  activeBlockIdx.value = null;
  isAllDocSelected.value = false;
  emit('update:modelValue', parts.join('\n'));
}

function focusBlock(blockIdx: number, cursorPos: number | 'end' = 'end') {
  const target = Math.max(0, blockIdx);
  activeBlockIdx.value = target;
  isAllDocSelected.value = false;
  void nextTick(() => {
    const clamped = Math.max(0, Math.min(blocks.value.length - 1, target));
    if (activeBlockIdx.value !== clamped) activeBlockIdx.value = clamped;
    const el = blockEls.get(clamped);
    if (!el) return;
    autoSize(el);
    const pos =
      cursorPos === 'end'
        ? el.value.length
        : Math.max(0, Math.min(el.value.length, cursorPos));
    lastKnownCursorPos = pos;
    el.focus();
    try {
      el.setSelectionRange(pos, pos);
    } catch {
      // ignore
    }
    // WebKitGTK / Tauri safety net: only re-apply if the freshly mounted textarea lost focus
    requestAnimationFrame(() => {
      if (activeBlockIdx.value === clamped && el.isConnected && document.activeElement !== el) {
        el.focus();
        try {
          el.setSelectionRange(pos, pos);
        } catch {
          // ignore
        }
      }
    });
  });
}

function blurBlock() {
  activeBlockIdx.value = null;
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
  activeBlockIdx.value = null;
  isAllDocSelected.value = true;
  void nextTick(() => {
    const root = docElRef.value;
    if (!root) return;
    const sel = window.getSelection();
    if (!sel) return;
    const range = document.createRange();
    range.selectNodeContents(root);
    sel.removeAllRanges();
    sel.addRange(range);
  });
}

function onDocMouseDown(ev: MouseEvent) {
  const target = ev.target as HTMLElement | null;
  if (target?.closest('.ae-ed-canvas-card')) {
    activeBlockIdx.value = null;
    isAllDocSelected.value = false;
    mouseDownPos = null;
    return;
  }
  mouseDownPos = { x: ev.clientX, y: ev.clientY };
  isAllDocSelected.value = false;
}

function handleBlockClick(idx: number, ev: MouseEvent) {
  const target = ev.target as HTMLElement | null;
  if (target?.closest('.ae-ed-canvas-card')) {
    return;
  }
  const clickedBlock = blocks.value[idx];
  if (clickedBlock && parseBlockMeta(clickedBlock).kind === 'canvas') {
    return;
  }
  if (target?.closest('[data-task-toggle]')) {
    ev.stopPropagation();
    const b = blocks.value[idx];
    if (!b) return;
    const meta = parseBlockMeta(b);
    meta.checked = !meta.checked;
    updateBlockMarkdown(idx, composeBlockMarkdown(meta, meta.inner));
    return;
  }
  if (target?.closest('a.ae-ed-link')) {
    return;
  }
  const wiki = target?.closest('[data-wikilink]') as HTMLElement | null;
  if (wiki?.dataset.wikilink) {
    ev.stopPropagation();
    emit('open-wikilink', wiki.dataset.wikilink);
    return;
  }

  // Keep intentional drag or double/triple-click highlight selections intact so Backspace/Delete/Copy work!
  const moved =
    mouseDownPos !== null && Math.hypot(ev.clientX - mouseDownPos.x, ev.clientY - mouseDownPos.y) > 5;
  const sel = window.getSelection();
  if ((moved || ev.detail >= 2) && sel && !sel.isCollapsed && sel.toString().length > 0) {
    return;
  }

  const b = blocks.value[idx];
  if (b) {
    emit('block-click', { block: b, idx });
  }
  const meta = b ? parseBlockMeta(b) : { kind: 'empty' as const, indent: '', inner: '' };
  const rowEl = ev.currentTarget as HTMLElement | null;
  const textRoot =
    (rowEl?.querySelector('[data-text-root]') as HTMLElement | null) || rowEl;

  let rawOffset: number | 'end' = 0;
  if (meta.kind === 'empty' || meta.kind === 'hr') {
    rawOffset = 0;
  } else if (meta.kind === 'code') {
    rawOffset = getRenderedOffsetAtPoint(textRoot, ev.clientX, ev.clientY);
  } else {
    const visOffset = getRenderedOffsetAtPoint(textRoot, ev.clientX, ev.clientY);
    rawOffset = mapVisualOffsetToRawOffset(meta.inner, visOffset, { side: 'caret' });
  }

  window.getSelection()?.removeAllRanges();
  isAllDocSelected.value = false;
  focusBlock(idx, rawOffset);
}

function handleTailClick(ev: MouseEvent) {
  const moved =
    mouseDownPos !== null && Math.hypot(ev.clientX - mouseDownPos.x, ev.clientY - mouseDownPos.y) > 5;
  const sel = window.getSelection();
  if (moved && sel && !sel.isCollapsed && sel.toString().length > 0) {
    return;
  }
  window.getSelection()?.removeAllRanges();
  isAllDocSelected.value = false;
  const list = blocks.value;
  const last = list[list.length - 1];
  if (last && last.text.trim() === '') {
    focusBlock(list.length - 1, 0);
  } else {
    emit('update:modelValue', `${props.modelValue || ''}\n`);
    focusBlock(list.length, 0);
  }
}

function toggleEditingTaskCheck(idx: number) {
  const b = blocks.value[idx];
  if (!b) return;
  const meta = parseBlockMeta(b);
  meta.checked = !meta.checked;
  const el = blockEls.get(idx);
  const pos = el ? el.selectionStart : 'end';
  updateBlockMarkdown(idx, composeBlockMarkdown(meta, el ? el.value : meta.inner));
  focusBlock(idx, pos);
}

function handleBlockInput(idx: number, ev: Event) {
  const el = ev.target as HTMLTextAreaElement;
  lastKnownCursorPos = el.selectionStart ?? el.value.length;
  const b = blocks.value[idx];
  if (!b) return;
  const meta = parseBlockMeta(b);
  const activeKind = (el.dataset.editKind as ParsedBlockMeta['kind']) || meta.kind;
  const effective: ParsedBlockMeta = { ...meta, kind: activeKind };
  const val = el.value;

  if (activeKind === 'p' || activeKind === 'empty') {
    let converted: ParsedBlockMeta | null = null;
    if (/^####\s/.test(val)) converted = { kind: 'h4', indent: '', inner: val.slice(5) };
    else if (/^###\s/.test(val)) converted = { kind: 'h3', indent: '', inner: val.slice(4) };
    else if (/^##\s/.test(val)) converted = { kind: 'h2', indent: '', inner: val.slice(3) };
    else if (/^#\s/.test(val)) converted = { kind: 'h1', indent: '', inner: val.slice(2) };
    else if (/^(\s*)(?:[-*]\s+)?\[([ xX]?)\]\s?/.test(val)) {
      const m = val.match(/^(\s*)(?:[-*]\s+)?\[([ xX]?)\]\s?(.*)$/)!;
      converted = {
        kind: 'task',
        indent: m[1] || '',
        checked: m[2] === 'x' || m[2] === 'X',
        inner: m[3],
      };
    } else if (/^(\s*)[-*+]\s/.test(val)) {
      const m = val.match(/^(\s*)[-*+]\s(.*)$/)!;
      converted = { kind: 'bullet', indent: m[1] || '', inner: m[2] };
    } else if (/^(\s*)(\d+)\.\s/.test(val)) {
      const m = val.match(/^(\s*)(\d+)\.\s(.*)$/)!;
      converted = { kind: 'num', indent: m[1] || '', num: Number(m[2]), inner: m[3] };
    } else if (/^>\s/.test(val)) {
      converted = { kind: 'quote', indent: '', inner: val.slice(2) };
    } else if (/^\/canvas\s$/i.test(val)) {
      replaceBlockWithCanvas(idx);
      return;
    } else if (/^```([a-zA-Z0-9_-]*)\s$/.test(val)) {
      const m = val.match(/^```([a-zA-Z0-9_-]*)\s$/)!;
      if (isCanvasFenceHeader(m[1] || '')) {
        replaceBlockWithCanvas(idx);
        return;
      }
      converted = { kind: 'code', indent: '', lang: m[1] || '', inner: '' };
    }

    if (converted) {
      updateBlockMarkdown(idx, composeBlockMarkdown(converted, converted.inner));
      focusBlock(idx, converted.inner.length);
      return;
    }
  }

  // Upgrade bullet -> checkbox cleanly on [], [ ], [x], or - [ ]
  if (activeKind === 'bullet' && /^(?:[-*]\s+)?\[([ xX]?)\]\s?/.test(val)) {
    const m = val.match(/^(?:[-*]\s+)?\[([ xX]?)\]\s?(.*)$/)!;
    const nextMeta: ParsedBlockMeta = {
      kind: 'task',
      indent: effective.indent || '',
      checked: m[1] === 'x' || m[1] === 'X',
      inner: m[2],
    };
    updateBlockMarkdown(idx, composeBlockMarkdown(nextMeta, nextMeta.inner));
    focusBlock(idx, nextMeta.inner.length);
    return;
  }

  updateBlockMarkdown(idx, composeBlockMarkdown(effective, val));
  autoSize(el);
}

function handleBlockPaste(idx: number, ev: ClipboardEvent) {
  const b = blocks.value[idx];
  if (!b) return;
  const meta = parseBlockMeta(b);
  if (meta.kind === 'code' || meta.kind === 'canvas') return; // allow native multiline paste inside code/canvas JSON blocks
  const text = ev.clipboardData?.getData('text/plain');
  if (!text || !text.includes('\n')) return;

  ev.preventDefault();
  const el = ev.target as HTMLTextAreaElement;
  const start = el.selectionStart ?? 0;
  const end = el.selectionEnd ?? 0;
  const before = el.value.slice(0, start);
  const after = el.value.slice(end);
  const pastedLines = text.replace(/\r\n/g, '\n').split('\n');

  const firstLine = composeBlockMarkdown(meta, before + pastedLines[0]);
  const middle = pastedLines.slice(1, -1);
  const lastPasted = pastedLines[pastedLines.length - 1];
  const lastLine = lastPasted + after;

  const parts = blocks.value.map((x) => x.text);
  parts.splice(idx, 1, firstLine, ...middle, lastLine);
  emit('update:modelValue', parts.join('\n'));
  const targetIdx = idx + pastedLines.length - 1;
  focusBlock(targetIdx, lastPasted.length);
}

function wrapInBlock(
  idx: number,
  el: HTMLTextAreaElement,
  meta: ParsedBlockMeta,
  before: string,
  after: string,
  placeholder: string
) {
  const start = el.selectionStart ?? 0;
  const end = el.selectionEnd ?? 0;
  const inner = el.value.slice(start, end) || placeholder;
  const next = el.value.slice(0, start) + before + inner + after + el.value.slice(end);
  updateBlockMarkdown(idx, composeBlockMarkdown(meta, next));
  void nextTick(() => {
    const t = blockEls.get(idx);
    if (t) {
      t.focus();
      t.setSelectionRange(start + before.length, start + before.length + inner.length);
      autoSize(t);
    }
  });
}

function handleBlockKeydown(idx: number, ev: KeyboardEvent) {
  const el = ev.target as HTMLTextAreaElement;
  const list = blocks.value;
  const b = list[idx];
  if (!b) return;
  const meta = parseBlockMeta(b);
  const isMod = ev.metaKey || ev.ctrlKey;
  const start = el.selectionStart ?? 0;
  const end = el.selectionEnd ?? 0;
  lastKnownCursorPos = start;

  // Progressive Ctrl/Cmd+A: 1st press selects whole line, 2nd press selects entire document!
  if (isMod && !ev.shiftKey && !ev.altKey && ev.key.toLowerCase() === 'a') {
    ev.preventDefault();
    const wholeLineSelected = el.value.length === 0 || (start === 0 && end === el.value.length);
    if (!wholeLineSelected) {
      el.setSelectionRange(0, el.value.length);
      emit('textarea-select', { el, blockIdx: idx, event: ev });
    } else {
      selectAllDocument();
    }
    return;
  }

  // Optional ProjectsView selection shortcuts
  if (ev.ctrlKey && !ev.metaKey && ev.code === 'Space') {
    const slice = el.value.slice(start, end).trim() || b.text.trim();
    if (slice) {
      emit('selection-shortcut', { kind: 'quick-send', text: slice, blockIdx: idx, start, end });
    }
  }
  if (props.interceptSpaceOnSelection && !ev.ctrlKey && !ev.metaKey && !ev.altKey && ev.code === 'Space' && end > start) {
    const slice = el.value.slice(start, end).trim();
    if (slice) {
      ev.preventDefault();
      emit('selection-shortcut', { kind: 'quick-note', text: slice, blockIdx: idx, start, end });
      return;
    }
  }
  if (isMod && ev.key === 'Enter' && meta.kind !== 'code') {
    const slice = el.value.slice(start, end).trim() || b.text.trim();
    if (slice) {
      emit('selection-shortcut', { kind: 'dispatch', text: slice, blockIdx: idx, start, end });
    }
  }

  if (isMod && !ev.shiftKey && ev.key.toLowerCase() === 'b') {
    ev.preventDefault();
    wrapInBlock(idx, el, meta, '**', '**', 'bold');
    return;
  }
  if (isMod && !ev.shiftKey && ev.key.toLowerCase() === 'i') {
    ev.preventDefault();
    wrapInBlock(idx, el, meta, '*', '*', 'italic');
    return;
  }
  if (isMod && !ev.shiftKey && ev.key.toLowerCase() === 'e') {
    ev.preventDefault();
    wrapInBlock(idx, el, meta, '`', '`', 'code');
    return;
  }
  if (isMod && ev.shiftKey && ev.key.toLowerCase() === 'x') {
    ev.preventDefault();
    const nextMeta: ParsedBlockMeta =
      meta.kind === 'task'
        ? { kind: 'p', indent: '', inner: el.value }
        : { kind: 'task', indent: meta.indent || '', checked: false, inner: el.value };
    updateBlockMarkdown(idx, composeBlockMarkdown(nextMeta, el.value));
    focusBlock(idx, 'end');
    return;
  }

  if (ev.key === 'Escape') {
    activeBlockIdx.value = null;
    return;
  }

  if (ev.key === 'Tab') {
    ev.preventDefault();
    if (meta.kind === 'task' || meta.kind === 'bullet' || meta.kind === 'num') {
      meta.indent = ev.shiftKey
        ? meta.indent.length >= 2
          ? meta.indent.slice(2)
          : ''
        : `${meta.indent || ''}  `;
      updateBlockMarkdown(idx, composeBlockMarkdown(meta, el.value));
      focusBlock(idx, start);
      return;
    }
    const v = el.value;
    const next = ev.shiftKey
      ? v.startsWith('  ')
        ? v.slice(2)
        : v
      : `${v.slice(0, start)}  ${v.slice(end)}`;
    updateBlockMarkdown(idx, composeBlockMarkdown(meta, next));
    focusBlock(idx, ev.shiftKey ? Math.max(0, start - 2) : start + 2);
    return;
  }

  if (ev.key === 'Enter') {
    if (meta.kind === 'canvas') {
      if (isMod || ev.shiftKey) {
        ev.preventDefault();
        activeBlockIdx.value = null;
      }
      return;
    }
    if (meta.kind === 'code') {
      if (isMod || ev.shiftKey) {
        ev.preventDefault();
        const parts = list.map((x) => x.text);
        parts.splice(idx + 1, 0, '');
        emit('update:modelValue', parts.join('\n'));
        focusBlock(idx + 1, 0);
      }
      return;
    }
    if (ev.shiftKey || isMod) return;
    ev.preventDefault();

    if (meta.kind === 'p' || meta.kind === 'empty') {
      const trimmedVal = el.value.trim();
      if (/^\/canvas$/i.test(trimmedVal)) {
        replaceBlockWithCanvas(idx);
        return;
      }
      if (/^```([^\n]*)$/.test(trimmedVal)) {
        const header = trimmedVal.slice(3).trim();
        if (isCanvasFenceHeader(header)) {
          replaceBlockWithCanvas(idx);
          return;
        }
        if (/^[a-zA-Z0-9_-]*$/.test(header)) {
          updateBlockMarkdown(idx, composeBlockMarkdown({ kind: 'code', indent: '', lang: header, inner: '' }, ''));
          focusBlock(idx, 0);
          return;
        }
      }
    }

    const before = el.value.slice(0, start);
    const after = el.value.slice(end);
    const parts = list.map((x) => x.text);

    if (['task', 'bullet', 'num', 'quote'].includes(meta.kind)) {
      if (before.trim() === '' && after.trim() === '') {
        updateBlockMarkdown(idx, '');
        focusBlock(idx, 0);
        return;
      }
      const curLine = composeBlockMarkdown(meta, before);
      const nextMeta: ParsedBlockMeta =
        meta.kind === 'task'
          ? { kind: 'task', indent: meta.indent, checked: false, inner: after }
          : meta.kind === 'num'
            ? { kind: 'num', indent: meta.indent, num: (meta.num || 1) + 1, inner: after }
            : { kind: meta.kind, indent: meta.indent, inner: after };
      parts.splice(idx, 1, curLine, composeBlockMarkdown(nextMeta, after));
      emit('update:modelValue', parts.join('\n'));
      focusBlock(idx + 1, 0);
      return;
    }

    parts.splice(idx, 1, composeBlockMarkdown(meta, before), after);
    emit('update:modelValue', parts.join('\n'));
    focusBlock(idx + 1, 0);
    return;
  }

  // Two-stage Backspace at col 0 (ONLY when nothing is highlighted): peel wrapper, then merge up
  if (ev.key === 'Backspace' && start === 0 && end === 0) {
    if (meta.kind === 'canvas') {
      return;
    }
    if (['task', 'bullet', 'num', 'quote', 'h1', 'h2', 'h3', 'h4', 'code'].includes(meta.kind)) {
      ev.preventDefault();
      if (meta.indent && meta.indent.length >= 2) {
        meta.indent = meta.indent.slice(2);
        updateBlockMarkdown(idx, composeBlockMarkdown(meta, el.value));
        focusBlock(idx, 0);
        return;
      }
      updateBlockMarkdown(idx, el.value.replace(/\n/g, ' '));
      focusBlock(idx, 0);
      return;
    }
    if (idx > 0) {
      const prevMeta = parseBlockMeta(list[idx - 1]);
      if (prevMeta.kind === 'canvas') {
        ev.preventDefault();
        return;
      }
      ev.preventDefault();
      const mergedPos = prevMeta.inner.length;
      const mergedPrev = composeBlockMarkdown(prevMeta, prevMeta.inner + el.value);
      const parts = list.map((x) => x.text);
      parts.splice(idx - 1, 2, mergedPrev);
      emit('update:modelValue', parts.join('\n'));
      focusBlock(idx - 1, mergedPos);
      return;
    }
  }

  // Delete at end of line merges the next block up into the current line (just like Obsidian!)
  if (
    ev.key === 'Delete' &&
    start === el.value.length &&
    end === el.value.length &&
    idx < list.length - 1
  ) {
    if (meta.kind === 'canvas') return;
    const nextMeta = parseBlockMeta(list[idx + 1]);
    if (nextMeta.kind === 'canvas') {
      ev.preventDefault();
      return;
    }
    ev.preventDefault();
    const joinPos = el.value.length;
    const mergedCur = composeBlockMarkdown(meta, el.value + nextMeta.inner);
    const parts = list.map((x) => x.text);
    parts.splice(idx, 2, mergedCur);
    emit('update:modelValue', parts.join('\n'));
    focusBlock(idx, joinPos);
    return;
  }

  // Smooth Obsidian cross-block arrow navigation preserving column (skipping over embedded canvases)
  const findPrevEditableIdx = (fromIdx: number): number | null => {
    for (let i = fromIdx - 1; i >= 0; i--) {
      if (parseBlockMeta(list[i]).kind !== 'canvas') return i;
    }
    return null;
  };
  const findNextEditableIdx = (fromIdx: number): number | null => {
    for (let i = fromIdx + 1; i < list.length; i++) {
      if (parseBlockMeta(list[i]).kind !== 'canvas') return i;
    }
    return null;
  };

  if (ev.key === 'ArrowLeft' && !ev.shiftKey && !isMod && start === 0 && end === 0 && idx > 0) {
    const prevIdx = findPrevEditableIdx(idx);
    if (prevIdx !== null) {
      ev.preventDefault();
      focusBlock(prevIdx, 'end');
    }
    return;
  }
  if (
    ev.key === 'ArrowRight' &&
    !ev.shiftKey &&
    !isMod &&
    start === el.value.length &&
    end === el.value.length &&
    idx < list.length - 1
  ) {
    const nextIdx = findNextEditableIdx(idx);
    if (nextIdx !== null) {
      ev.preventDefault();
      focusBlock(nextIdx, 0);
    }
    return;
  }
  if (ev.key === 'ArrowUp' && !ev.shiftKey && idx > 0 && !el.value.slice(0, start).includes('\n')) {
    const prevIdx = findPrevEditableIdx(idx);
    if (prevIdx !== null) {
      ev.preventDefault();
      focusBlock(prevIdx, start);
    }
    return;
  }
  if (
    ev.key === 'ArrowDown' &&
    !ev.shiftKey &&
    idx < list.length - 1 &&
    !el.value.slice(end).includes('\n')
  ) {
    const nextIdx = findNextEditableIdx(idx);
    if (nextIdx !== null) {
      ev.preventDefault();
      focusBlock(nextIdx, start);
    }
  }
}

// ---- Global Rendered-Selection Editing (Backspace / Delete / Cut / Type / Paste on highlighted text!) ----
function isOtherInputFocused(): boolean {
  const active = document.activeElement;
  if (!(active instanceof HTMLElement)) return false;
  if (active.classList.contains('ae-ed-input')) return false;
  const tag = active.tagName;
  return tag === 'INPUT' || tag === 'TEXTAREA' || tag === 'SELECT' || active.isContentEditable;
}

function getActiveRenderedSelection() {
  if (props.rawSourceMode || !docElRef.value) return null;
  const sel = window.getSelection();
  if (!sel || sel.isCollapsed) return null;
  return extractSelectionBlockRange(docElRef.value, sel);
}

function applyRenderedSelectionEdit(replacement: string, cutToClipboard = false): boolean {
  if (isAllDocSelected.value) {
    if (cutToClipboard && navigator.clipboard?.writeText) {
      void navigator.clipboard.writeText(props.modelValue || '');
    }
    window.getSelection()?.removeAllRanges();
    isAllDocSelected.value = false;
    emit('update:modelValue', replacement);
    focusBlock(0, replacement.length);
    return true;
  }

  const range = getActiveRenderedSelection();
  if (!range) return false;

  const res = replaceRenderedSelection(blocks.value, range, replacement);
  if (cutToClipboard && res.deletedText && navigator.clipboard?.writeText) {
    void navigator.clipboard.writeText(res.deletedText);
  }
  window.getSelection()?.removeAllRanges();
  isAllDocSelected.value = false;
  emit('update:modelValue', res.nextMarkdown);
  focusBlock(res.focusBlockIdx, res.focusCursorPos);
  return true;
}

function onWindowKeydown(ev: KeyboardEvent) {
  if (props.rawSourceMode || !docElRef.value) return;
  if (expandedCanvasIdx.value !== null) return;
  const evTarget = ev.target as HTMLElement | null;
  if (evTarget?.closest('.ae-ed-canvas-card, .ae-ed-canvas-modal')) return;
  // Never interfere when typing inside another input/textarea (modals, comment boxes, composers, or active block textarea)
  if (isOtherInputFocused()) return;
  if (document.activeElement instanceof HTMLTextAreaElement && document.activeElement.classList.contains('ae-ed-input')) {
    return;
  }

  const isMod = ev.metaKey || ev.ctrlKey;
  const hasSel = isAllDocSelected.value || Boolean(getActiveRenderedSelection());
  if (!hasSel) return;

  if (ev.key === 'Backspace' || ev.key === 'Delete') {
    ev.preventDefault();
    applyRenderedSelectionEdit('');
    return;
  }

  if (isMod && !ev.shiftKey && !ev.altKey && ev.key.toLowerCase() === 'x') {
    ev.preventDefault();
    applyRenderedSelectionEdit('', true);
    return;
  }

  if (isMod && !ev.shiftKey && !ev.altKey && ev.key.toLowerCase() === 'a') {
    ev.preventDefault();
    selectAllDocument();
    return;
  }

  if (ev.key === 'Enter' && !isMod && !ev.altKey) {
    ev.preventDefault();
    applyRenderedSelectionEdit('\n');
    return;
  }

  // Typing any printable character replaces the highlighted text seamlessly (just like Obsidian!)
  if (ev.key.length === 1 && !isMod && !ev.altKey) {
    if (props.interceptSpaceOnSelection && ev.code === 'Space') {
      return;
    }
    ev.preventDefault();
    applyRenderedSelectionEdit(ev.key);
  }
}

function onWindowPaste(ev: ClipboardEvent) {
  if (props.rawSourceMode || !docElRef.value) return;
  if (expandedCanvasIdx.value !== null) return;
  const evTarget = ev.target as HTMLElement | null;
  if (evTarget?.closest('.ae-ed-canvas-card, .ae-ed-canvas-modal')) return;
  if (isOtherInputFocused()) return;
  if (document.activeElement instanceof HTMLTextAreaElement && document.activeElement.classList.contains('ae-ed-input')) {
    return;
  }
  const hasSel = isAllDocSelected.value || Boolean(getActiveRenderedSelection());
  if (!hasSel) return;
  const text = ev.clipboardData?.getData('text/plain');
  if (text === undefined) return;
  ev.preventDefault();
  applyRenderedSelectionEdit(text.replace(/\r\n/g, '\n'));
}

function insertMarkdownHelper(kind: 'h2' | 'bold' | 'italic' | 'code' | 'task' | 'canvas') {
  if (kind === 'canvas') {
    insertInlineCanvas();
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

  const idx = activeBlockIdx.value ?? Math.max(0, blocks.value.length - 1);
  const b = blocks.value[idx];
  if (!b) return;
  const meta = parseBlockMeta(b);
  if (kind === 'h2') {
    const nextMeta: ParsedBlockMeta =
      meta.kind === 'h2' ? { kind: 'p', indent: '', inner: meta.inner } : { kind: 'h2', indent: '', inner: meta.inner };
    updateBlockMarkdown(idx, composeBlockMarkdown(nextMeta, meta.inner));
    focusBlock(idx, 'end');
  } else if (kind === 'task') {
    const nextMeta: ParsedBlockMeta =
      meta.kind === 'task'
        ? { kind: 'p', indent: '', inner: meta.inner }
        : { kind: 'task', indent: meta.indent || '', checked: false, inner: meta.inner };
    updateBlockMarkdown(idx, composeBlockMarkdown(nextMeta, meta.inner));
    focusBlock(idx, 'end');
  } else {
    const wrap = kind === 'bold' ? '**' : kind === 'italic' ? '*' : '`';
    const el = blockEls.get(idx);
    if (el && activeBlockIdx.value === idx) {
      wrapInBlock(idx, el, meta, wrap, wrap, kind);
    } else {
      updateBlockMarkdown(idx, composeBlockMarkdown(meta, `${meta.inner}${wrap}${kind}${wrap}`));
      focusBlock(idx, 'end');
    }
  }
}

onMounted(() => {
  window.addEventListener('keydown', onWindowKeydown);
  window.addEventListener('paste', onWindowPaste);
});

onUnmounted(() => {
  window.removeEventListener('keydown', onWindowKeydown);
  window.removeEventListener('paste', onWindowPaste);
  window.removeEventListener('pointermove', onCanvasResizeMove);
  window.removeEventListener('pointerup', stopCanvasResize);
  window.removeEventListener('pointercancel', stopCanvasResize);
});

defineExpose({
  focusBlock,
  blurBlock,
  selectAllDocument,
  insertMarkdownHelper,
  insertInlineCanvas,
  getActiveBlockIdx: () => activeBlockIdx.value,
  getActiveTextarea: () => (activeBlockIdx.value !== null ? blockEls.get(activeBlockIdx.value) ?? null : null),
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
    @mousedown="onDocMouseDown($event)"
  >
    <div
      v-for="(block, idx) in blocks"
      :key="`${docKey}:${idx}`"
      :data-block-row-idx="idx"
      class="ae-ed-block"
      :class="[
        `ae-ed-block--${parseBlockMeta(block).kind}`,
        { 'ae-ed-block--editing': activeBlockIdx === idx },
        blockClass ? blockClass(block, idx) : undefined,
      ]"
    >
      <!-- Active Obsidian Live-Preview Inline Block Editor -->
      <template v-if="activeBlockIdx === idx">
        <div
          v-if="parseBlockMeta(block).kind === 'task'"
          class="ae-ed-row"
          :style="{ paddingLeft: `${Math.min(48, parseBlockMeta(block).indent.length * 8)}px` }"
        >
          <button
            type="button"
            class="ae-ed-checkbox"
            :class="{ checked: parseBlockMeta(block).checked }"
            @mousedown.prevent="toggleEditingTaskCheck(idx)"
          >
            <svg v-if="parseBlockMeta(block).checked" viewBox="0 0 12 12" width="10" height="10" fill="none">
              <path
                d="M2.2 6.2 4.8 8.8 9.8 3.2"
                stroke="currentColor"
                stroke-width="1.9"
                stroke-linecap="round"
                stroke-linejoin="round"
              />
            </svg>
          </button>
          <textarea
            :ref="(el) => setBlockRef(idx, el)"
            class="ae-ed-input sf-block-input block-input"
            :class="{ 'ae-ed-input--done': parseBlockMeta(block).checked }"
            :data-block-idx="idx"
            data-edit-kind="task"
            rows="1"
            placeholder="Checklist item…"
            :value="parseBlockMeta(block).inner"
            @click.stop
            @input="handleBlockInput(idx, $event)"
            @keydown="handleBlockKeydown(idx, $event)"
            @paste="handleBlockPaste(idx, $event)"
            @select="emit('textarea-select', { el: $event.target as HTMLTextAreaElement, blockIdx: idx })"
            @mouseup.stop="emit('textarea-select', { el: $event.target as HTMLTextAreaElement, blockIdx: idx, event: $event })"
            @keyup="emit('textarea-select', { el: $event.target as HTMLTextAreaElement, blockIdx: idx, event: $event })"
          />
        </div>

        <div
          v-else-if="parseBlockMeta(block).kind === 'bullet'"
          class="ae-ed-row"
          :style="{ paddingLeft: `${4 + Math.min(48, parseBlockMeta(block).indent.length * 8)}px` }"
        >
          <span class="ae-ed-bullet-dot">•</span>
          <textarea
            :ref="(el) => setBlockRef(idx, el)"
            class="ae-ed-input sf-block-input block-input"
            :data-block-idx="idx"
            data-edit-kind="bullet"
            rows="1"
            placeholder="List item…"
            :value="parseBlockMeta(block).inner"
            @click.stop
            @input="handleBlockInput(idx, $event)"
            @keydown="handleBlockKeydown(idx, $event)"
            @paste="handleBlockPaste(idx, $event)"
            @select="emit('textarea-select', { el: $event.target as HTMLTextAreaElement, blockIdx: idx })"
            @mouseup.stop="emit('textarea-select', { el: $event.target as HTMLTextAreaElement, blockIdx: idx, event: $event })"
            @keyup="emit('textarea-select', { el: $event.target as HTMLTextAreaElement, blockIdx: idx, event: $event })"
          />
        </div>

        <div
          v-else-if="parseBlockMeta(block).kind === 'num'"
          class="ae-ed-row"
          :style="{ paddingLeft: `${4 + Math.min(48, parseBlockMeta(block).indent.length * 8)}px` }"
        >
          <span class="ae-ed-bullet-dot mono" style="font-size: 12px">{{ parseBlockMeta(block).num }}.</span>
          <textarea
            :ref="(el) => setBlockRef(idx, el)"
            class="ae-ed-input sf-block-input block-input"
            :data-block-idx="idx"
            data-edit-kind="num"
            rows="1"
            placeholder="List item…"
            :value="parseBlockMeta(block).inner"
            @click.stop
            @input="handleBlockInput(idx, $event)"
            @keydown="handleBlockKeydown(idx, $event)"
            @paste="handleBlockPaste(idx, $event)"
            @select="emit('textarea-select', { el: $event.target as HTMLTextAreaElement, blockIdx: idx })"
            @mouseup.stop="emit('textarea-select', { el: $event.target as HTMLTextAreaElement, blockIdx: idx, event: $event })"
            @keyup="emit('textarea-select', { el: $event.target as HTMLTextAreaElement, blockIdx: idx, event: $event })"
          />
        </div>

        <div v-else-if="parseBlockMeta(block).kind === 'quote'" class="ae-ed-quote">
          <textarea
            :ref="(el) => setBlockRef(idx, el)"
            class="ae-ed-input sf-block-input block-input"
            :data-block-idx="idx"
            data-edit-kind="quote"
            rows="1"
            placeholder="Quote…"
            :value="parseBlockMeta(block).inner"
            @click.stop
            @input="handleBlockInput(idx, $event)"
            @keydown="handleBlockKeydown(idx, $event)"
            @paste="handleBlockPaste(idx, $event)"
            @select="emit('textarea-select', { el: $event.target as HTMLTextAreaElement, blockIdx: idx })"
            @mouseup.stop="emit('textarea-select', { el: $event.target as HTMLTextAreaElement, blockIdx: idx, event: $event })"
            @keyup="emit('textarea-select', { el: $event.target as HTMLTextAreaElement, blockIdx: idx, event: $event })"
          />
        </div>

        <div v-else-if="parseBlockMeta(block).kind === 'canvas'" class="ae-ed-code-edit">
          <div class="ae-ed-code-head mono">
            <span>canvas JSON</span>
            <button
              type="button"
              class="ae-ed-code-done"
              @click.stop="blurBlock()"
            >
              Done (Esc)
            </button>
          </div>
          <textarea
            :ref="(el) => setBlockRef(idx, el)"
            class="ae-ed-input ae-ed-input--code sf-block-input block-input"
            :data-block-idx="idx"
            data-edit-kind="canvas"
            rows="4"
            placeholder="{&quot;version&quot;:1,&quot;viewport&quot;:{&quot;x&quot;:0,&quot;y&quot;:0,&quot;zoom&quot;:1},&quot;nodes&quot;:[],&quot;connectors&quot;:[],&quot;strokes&quot;:[]}"
            :value="parseBlockMeta(block).inner"
            @click.stop
            @input="handleBlockInput(idx, $event)"
            @keydown="handleBlockKeydown(idx, $event)"
            @select="emit('textarea-select', { el: $event.target as HTMLTextAreaElement, blockIdx: idx })"
            @mouseup.stop="emit('textarea-select', { el: $event.target as HTMLTextAreaElement, blockIdx: idx, event: $event })"
            @keyup="emit('textarea-select', { el: $event.target as HTMLTextAreaElement, blockIdx: idx, event: $event })"
          />
        </div>

        <div v-else-if="parseBlockMeta(block).kind === 'code'" class="ae-ed-code-edit">
          <div class="ae-ed-code-head mono">
            <span>{{ parseBlockMeta(block).lang || 'code' }}</span>
            <span>Ctrl+Enter exits</span>
          </div>
          <textarea
            :ref="(el) => setBlockRef(idx, el)"
            class="ae-ed-input ae-ed-input--code sf-block-input block-input"
            :data-block-idx="idx"
            data-edit-kind="code"
            rows="2"
            placeholder="Write code…"
            :value="parseBlockMeta(block).inner"
            @click.stop
            @input="handleBlockInput(idx, $event)"
            @keydown="handleBlockKeydown(idx, $event)"
            @select="emit('textarea-select', { el: $event.target as HTMLTextAreaElement, blockIdx: idx })"
            @mouseup.stop="emit('textarea-select', { el: $event.target as HTMLTextAreaElement, blockIdx: idx, event: $event })"
            @keyup="emit('textarea-select', { el: $event.target as HTMLTextAreaElement, blockIdx: idx, event: $event })"
          />
        </div>

        <div v-else class="ae-ed-row ae-ed-row--plain">
          <textarea
            :ref="(el) => setBlockRef(idx, el)"
            class="ae-ed-input sf-block-input block-input"
            :class="`ae-ed-input--${parseBlockMeta(block).kind}`"
            :data-block-idx="idx"
            :data-edit-kind="parseBlockMeta(block).kind"
            rows="1"
            :value="parseBlockMeta(block).inner"
            @click.stop
            @input="handleBlockInput(idx, $event)"
            @keydown="handleBlockKeydown(idx, $event)"
            @paste="handleBlockPaste(idx, $event)"
            @select="emit('textarea-select', { el: $event.target as HTMLTextAreaElement, blockIdx: idx })"
            @mouseup.stop="emit('textarea-select', { el: $event.target as HTMLTextAreaElement, blockIdx: idx, event: $event })"
            @keyup="emit('textarea-select', { el: $event.target as HTMLTextAreaElement, blockIdx: idx, event: $event })"
          />
        </div>
      </template>

      <!-- Inactive Rendered Obsidian Block -->
      <div v-else class="ae-ed-rendered" @click="handleBlockClick(idx, $event)">
        <div v-if="parseBlockMeta(block).kind === 'empty'" data-text-root>
          <span v-if="idx === 0 && !modelValue.trim()" class="ae-ed-placeholder">
            {{
              placeholder ||
              'Start writing freely — type # heading, - bullet, [] checklist, > quote, /canvas…'
            }}
          </span>
          <span v-else class="ae-ed-empty-line">&nbsp;</span>
        </div>
        <div
          v-else-if="parseBlockMeta(block).kind === 'canvas'"
          class="ae-ed-canvas-card"
          :class="{ 'ae-ed-canvas-card--resizing': resizingCanvas?.idx === idx }"
          @click.stop
          @mousedown.stop
        >
          <div class="ae-ed-canvas-header">
            <div class="ae-ed-canvas-title">
              <svg viewBox="0 0 16 16" width="13" height="13" fill="none" aria-hidden="true">
                <rect x="2" y="2.5" width="5" height="4.5" rx="1.2" stroke="currentColor" stroke-width="1.35" />
                <rect x="9" y="9" width="5" height="4.5" rx="1.2" stroke="currentColor" stroke-width="1.35" />
                <path d="M7 4.75h2.2a1.8 1.8 0 0 1 1.8 1.8V9" stroke="currentColor" stroke-width="1.3" stroke-linecap="round" />
              </svg>
              <span>Inline Canvas</span>
              <span class="ae-ed-canvas-meta mono">
                {{ summarizeInlineCanvasJson(parseBlockMeta(block).inner).label }}
              </span>
            </div>
            <div class="ae-ed-canvas-actions">
              <span class="ae-ed-canvas-hint">Ctrl+Scroll zoom</span>
              <button
                type="button"
                class="ae-ed-canvas-btn"
                title="Expand canvas fullscreen"
                @click.stop="expandedCanvasIdx = idx"
              >
                <svg viewBox="0 0 16 16" width="12" height="12" fill="none" aria-hidden="true">
                  <path
                    d="M10 2.5h3.5V6M6 13.5H2.5V10M13.5 2.5 9.2 6.8M2.5 13.5l4.3-4.3"
                    stroke="currentColor"
                    stroke-width="1.4"
                    stroke-linecap="round"
                    stroke-linejoin="round"
                  />
                </svg>
                <span>Expand</span>
              </button>
              <button
                type="button"
                class="ae-ed-canvas-btn mono"
                title="Inspect or edit raw canvas JSON"
                @click.stop="focusBlock(idx, 0)"
              >
                JSON
              </button>
              <button
                type="button"
                class="ae-ed-canvas-btn ae-ed-canvas-btn--danger"
                title="Remove inline canvas (Ctrl+Z to undo)"
                @click.stop="deleteCanvasBlock(idx)"
              >
                <svg viewBox="0 0 16 16" width="12" height="12" fill="none" aria-hidden="true">
                  <path
                    d="M3.5 4.5h9M6.2 4.5V3.2h3.6v1.3M5 4.5l.6 8a1 1 0 0 0 1 .9h2.8a1 1 0 0 0 1-.9l.6-8"
                    stroke="currentColor"
                    stroke-width="1.35"
                    stroke-linecap="round"
                    stroke-linejoin="round"
                  />
                </svg>
              </button>
            </div>
          </div>
          <div
            class="ae-ed-canvas-body"
            :style="{ height: `${getCanvasHeight(idx, parseBlockMeta(block))}px` }"
          >
            <div v-if="expandedCanvasIdx === idx" class="ae-ed-canvas-expanded-placeholder">
              <span>Editing in expanded view…</span>
            </div>
            <AeCanvasBoard
              v-else
              :model-value="parseBlockMeta(block).inner"
              :embedded="true"
              @update:model-value="(val) => updateCanvasBlock(idx, val, parseBlockMeta(block).height)"
              @dispatch-selection="emit('dispatch-selection', $event)"
            />
          </div>
          <div
            class="ae-ed-canvas-resize"
            title="Drag to resize canvas height (double-click to reset)"
            @pointerdown="startCanvasResize(idx, parseBlockMeta(block).height ?? DEFAULT_INLINE_CANVAS_HEIGHT, $event)"
            @dblclick.stop="updateCanvasBlockHeight(idx, DEFAULT_INLINE_CANVAS_HEIGHT)"
          >
            <span class="ae-ed-canvas-resize-pill" />
          </div>
        </div>
        <div
          v-else-if="parseBlockMeta(block).kind === 'h1'"
          class="ae-ed-h1"
          data-text-root
          v-html="renderInlineMd(parseBlockMeta(block).inner)"
        />
        <div
          v-else-if="parseBlockMeta(block).kind === 'h2'"
          class="ae-ed-h2"
          data-text-root
          v-html="renderInlineMd(parseBlockMeta(block).inner)"
        />
        <div
          v-else-if="parseBlockMeta(block).kind === 'h3'"
          class="ae-ed-h3"
          data-text-root
          v-html="renderInlineMd(parseBlockMeta(block).inner)"
        />
        <div
          v-else-if="parseBlockMeta(block).kind === 'h4'"
          class="ae-ed-h4"
          data-text-root
          v-html="renderInlineMd(parseBlockMeta(block).inner)"
        />
        <hr v-else-if="parseBlockMeta(block).kind === 'hr'" class="ae-ed-hr" />
        <div
          v-else-if="parseBlockMeta(block).kind === 'quote'"
          class="ae-ed-quote"
          data-text-root
          v-html="renderInlineMd(parseBlockMeta(block).inner)"
        />
        <pre v-else-if="parseBlockMeta(block).kind === 'code'" class="ae-ed-code-rendered" data-text-root>{{
          parseBlockMeta(block).inner
        }}</pre>
        <div
          v-else-if="parseBlockMeta(block).kind === 'task'"
          class="ae-ed-task-row"
          :style="{ paddingLeft: `${Math.min(48, parseBlockMeta(block).indent.length * 8)}px` }"
        >
          <button
            type="button"
            class="ae-ed-checkbox"
            :class="{ checked: parseBlockMeta(block).checked }"
            data-task-toggle="1"
          >
            <svg v-if="parseBlockMeta(block).checked" viewBox="0 0 12 12" width="10" height="10" fill="none">
              <path
                d="M2.2 6.2 4.8 8.8 9.8 3.2"
                stroke="currentColor"
                stroke-width="1.9"
                stroke-linecap="round"
                stroke-linejoin="round"
              />
            </svg>
          </button>
          <span
            class="ae-ed-task-text"
            :class="{ done: parseBlockMeta(block).checked }"
            data-text-root
            v-html="renderInlineMd(parseBlockMeta(block).inner)"
          />
        </div>
        <div
          v-else-if="parseBlockMeta(block).kind === 'bullet'"
          class="ae-ed-bullet-row"
          :style="{ paddingLeft: `${4 + Math.min(48, parseBlockMeta(block).indent.length * 8)}px` }"
        >
          <span class="ae-ed-bullet-dot">•</span>
          <span
            class="ae-ed-bullet-body"
            data-text-root
            v-html="renderInlineMd(parseBlockMeta(block).inner)"
          />
        </div>
        <div
          v-else-if="parseBlockMeta(block).kind === 'num'"
          class="ae-ed-bullet-row"
          :style="{ paddingLeft: `${4 + Math.min(48, parseBlockMeta(block).indent.length * 8)}px` }"
        >
          <span class="ae-ed-bullet-dot mono" style="font-size: 12px">{{ parseBlockMeta(block).num }}.</span>
          <span
            class="ae-ed-bullet-body"
            data-text-root
            v-html="renderInlineMd(parseBlockMeta(block).inner)"
          />
        </div>
        <div
          v-else
          class="ae-ed-p"
          data-text-root
          v-html="renderInlineMd(parseBlockMeta(block).inner)"
        />
      </div>

      <!-- Optional right-gutter slot (e.g. SpecFlow comment trigger) -->
      <slot name="block-gutter" :block="block" :idx="idx" />
    </div>

    <div class="ae-ed-tail" @click="handleTailClick($event)" />
  </div>

  <!-- Fullscreen Expanded Inline Canvas Modal -->
  <Teleport to="body">
    <div
      v-if="expandedCanvasMeta"
      class="ae-ed-canvas-modal"
      @click.self="expandedCanvasIdx = null"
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
              {{ summarizeInlineCanvasJson(expandedCanvasMeta.meta.inner).label }}
            </span>
          </div>
          <button
            type="button"
            class="ae-ed-canvas-modal-close"
            @click="expandedCanvasIdx = null"
          >
            Done
          </button>
        </div>
        <div class="ae-ed-canvas-modal-body">
          <AeCanvasBoard
            :model-value="expandedCanvasMeta.meta.inner"
            :embedded="false"
            @update:model-value="
              (val) =>
                expandedCanvasMeta &&
                updateCanvasBlock(expandedCanvasMeta.idx, val, expandedCanvasMeta.meta.height)
            "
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
  display: flex;
  flex-direction: column;
  min-height: 220px;
}

.ae-ed-block {
  position: relative;
}

.ae-ed-rendered {
  cursor: text;
  padding: 2px 0;
  font-size: 15px;
  line-height: 1.68;
  color: var(--ae-text-primary);
}

.ae-ed-placeholder {
  color: var(--ae-text-muted);
  opacity: 0.7;
  font-style: italic;
}

.ae-ed-empty-line {
  display: block;
  min-height: 22px;
}

.ae-ed-h1 {
  font-size: 22px;
  font-weight: 700;
  letter-spacing: -0.025em;
  line-height: 1.3;
  padding: 4px 0;
}

.ae-ed-h2 {
  font-size: 18px;
  font-weight: 650;
  letter-spacing: -0.02em;
  line-height: 1.35;
  padding: 4px 0;
}

.ae-ed-h3 {
  font-size: 15.5px;
  font-weight: 650;
  line-height: 1.4;
  padding: 3px 0;
}

.ae-ed-h4 {
  font-size: 14.5px;
  font-weight: 650;
  line-height: 1.45;
  padding: 2px 0;
  color: var(--ae-text-secondary);
}

.ae-ed-hr {
  border: none;
  border-top: 1px solid var(--ae-border-subtle);
  margin: 12px 0;
}

.ae-ed-quote {
  border-left: 2.5px solid var(--ae-accent-primary);
  padding: 2px 0 2px 12px;
  color: var(--ae-text-secondary);
}

.ae-ed-task-row,
.ae-ed-bullet-row {
  display: flex;
  align-items: flex-start;
  gap: 8px;
}

.ae-ed-row {
  display: flex;
  align-items: flex-start;
  padding: 2px 0;
  gap: 8px;
}

.ae-ed-row--plain {
  gap: 0;
}

.ae-ed-bullet-dot {
  color: var(--ae-text-muted);
  line-height: 1.68;
  flex-shrink: 0;
  user-select: none;
}

.ae-ed-checkbox {
  margin-top: 5px;
  width: 15px;
  height: 15px;
  border-radius: 4px;
  border: 1.5px solid var(--ae-border-strong, var(--ae-border-default));
  background: transparent;
  color: #fff;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  flex-shrink: 0;
  cursor: pointer;
  padding: 0;
}

.ae-ed-checkbox.checked {
  background: var(--ae-accent-primary);
  border-color: var(--ae-accent-primary);
}

.ae-ed-task-text {
  flex: 1;
  min-width: 0;
}

.ae-ed-task-text.done,
.ae-ed-input--done {
  text-decoration: line-through;
  color: var(--ae-text-muted);
}

.ae-ed-bullet-body {
  flex: 1;
  min-width: 0;
}

.ae-ed-input {
  width: 100%;
  flex: 1;
  min-width: 0;
  border: none;
  background: transparent;
  color: var(--ae-text-primary);
  font-family: inherit;
  font-size: 15px;
  line-height: 1.68;
  padding: 0;
  outline: none;
  resize: none;
  overflow: hidden;
  display: block;
}

.ae-ed-input--h1 {
  font-size: 22px;
  font-weight: 700;
  letter-spacing: -0.025em;
  line-height: 1.3;
  padding: 4px 0;
}

.ae-ed-input--h2 {
  font-size: 18px;
  font-weight: 650;
  letter-spacing: -0.02em;
  line-height: 1.35;
  padding: 4px 0;
}

.ae-ed-input--h3 {
  font-size: 15.5px;
  font-weight: 650;
  line-height: 1.4;
  padding: 3px 0;
}

.ae-ed-input--h4 {
  font-size: 14.5px;
  font-weight: 650;
  line-height: 1.45;
  padding: 2px 0;
  color: var(--ae-text-secondary);
}

.ae-ed-code-rendered {
  margin: 4px 0;
  padding: 10px 12px;
  border-radius: 8px;
  background: var(--ae-bg-elevated);
  border: 1px solid var(--ae-border-subtle);
  font-family: var(--ae-font-mono);
  font-size: 12.5px;
  line-height: 1.55;
  overflow-x: auto;
}

.ae-ed-code-edit {
  border-radius: 8px;
  background: var(--ae-bg-elevated);
  border: 1px solid var(--ae-border-strong, var(--ae-border-default));
  padding: 6px 10px;
  margin: 4px 0;
}

.ae-ed-code-head {
  display: flex;
  justify-content: space-between;
  align-items: center;
  font-size: 10.5px;
  color: var(--ae-text-muted);
  margin-bottom: 4px;
}

.ae-ed-code-done {
  border: 1px solid var(--ae-border-subtle);
  background: var(--ae-bg-surface);
  color: var(--ae-text-secondary);
  border-radius: 5px;
  padding: 1px 7px;
  font-size: 10.5px;
  font-family: var(--ae-font-sans);
  cursor: pointer;
}

.ae-ed-code-done:hover {
  color: var(--ae-text-primary);
  border-color: var(--ae-border-default);
}

/* Inline Embedded Spatial Canvas Card */
.ae-ed-canvas-card {
  margin: 8px 0;
  border-radius: 12px;
  border: 1px solid var(--ae-border-default);
  background: var(--ae-bg-surface);
  overflow: hidden;
  display: flex;
  flex-direction: column;
  box-shadow: 0 6px 20px -12px rgba(0, 0, 0, 0.35);
  transition: border-color 140ms ease, box-shadow 140ms ease;
  cursor: default;
}

.ae-ed-canvas-card:hover,
.ae-ed-canvas-card--resizing {
  border-color: var(--ae-border-strong, var(--ae-border-default));
}

.ae-ed-canvas-header {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  padding: 6px 10px;
  border-bottom: 1px solid var(--ae-border-subtle);
  background: var(--ae-bg-elevated);
  user-select: none;
}

.ae-ed-canvas-title {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  font-size: 11.5px;
  font-weight: 600;
  color: var(--ae-text-primary);
  min-width: 0;
}

.ae-ed-canvas-title svg {
  color: var(--ae-accent-primary);
  flex-shrink: 0;
}

.ae-ed-canvas-meta {
  font-size: 10.5px;
  font-weight: 500;
  color: var(--ae-text-muted);
  padding: 1px 6px;
  border-radius: 999px;
  background: var(--ae-bg-surface);
  border: 1px solid var(--ae-border-subtle);
  white-space: nowrap;
}

.ae-ed-canvas-actions {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  flex-shrink: 0;
}

.ae-ed-canvas-hint {
  font-size: 10.5px;
  color: var(--ae-text-muted);
  margin-right: 4px;
}

@media (max-width: 640px) {
  .ae-ed-canvas-hint {
    display: none;
  }
}

.ae-ed-canvas-btn {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  height: 24px;
  padding: 0 7px;
  border-radius: 6px;
  border: 1px solid transparent;
  background: transparent;
  color: var(--ae-text-secondary);
  font-size: 11px;
  font-weight: 500;
  cursor: pointer;
  transition: background-color 110ms ease, color 110ms ease, border-color 110ms ease;
}

.ae-ed-canvas-btn:hover {
  background: var(--ae-bg-hover);
  color: var(--ae-text-primary);
  border-color: var(--ae-border-subtle);
}

.ae-ed-canvas-btn--danger:hover {
  background: var(--ae-rose-bg, rgba(244, 63, 94, 0.14));
  color: var(--ae-rose-fg, #f43f5e);
  border-color: transparent;
}

.ae-ed-canvas-body {
  position: relative;
  width: 100%;
  min-height: 220px;
  display: flex;
  flex-direction: column;
  overflow: hidden;
}

.ae-ed-canvas-expanded-placeholder {
  flex: 1;
  display: flex;
  align-items: center;
  justify-content: center;
  font-size: 12px;
  color: var(--ae-text-muted);
  background: var(--ae-bg-canvas);
}

.ae-ed-canvas-resize {
  height: 12px;
  display: flex;
  align-items: center;
  justify-content: center;
  cursor: ns-resize;
  background: var(--ae-bg-elevated);
  border-top: 1px solid var(--ae-border-subtle);
  user-select: none;
  touch-action: none;
}

.ae-ed-canvas-resize-pill {
  width: 36px;
  height: 3px;
  border-radius: 999px;
  background: var(--ae-border-strong, var(--ae-border-default));
  transition: background-color 120ms ease, width 120ms ease;
}

.ae-ed-canvas-resize:hover .ae-ed-canvas-resize-pill,
.ae-ed-canvas-card--resizing .ae-ed-canvas-resize-pill {
  background: var(--ae-accent-primary);
  width: 52px;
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

.ae-ed-input--code {
  font-family: var(--ae-font-mono);
  font-size: 12.5px;
  line-height: 1.55;
}

.ae-ed-tail {
  min-height: 120px;
  flex: 1;
  cursor: text;
}

:deep(.ae-ed-inline-code) {
  font-family: var(--ae-font-mono);
  font-size: 0.88em;
  padding: 1px 5px;
  border-radius: 4px;
  background: var(--ae-bg-elevated);
  border: 1px solid var(--ae-border-subtle);
}

:deep(.ae-ed-wikilink) {
  color: var(--ae-accent-primary);
  text-decoration: underline;
  text-decoration-style: dotted;
  cursor: pointer;
}

:deep(.ae-ed-link) {
  color: var(--ae-accent-primary);
  text-decoration: underline;
  cursor: pointer;
}
</style>
