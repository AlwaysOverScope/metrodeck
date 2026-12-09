<script setup lang="ts">
import { computed, nextTick, ref, watch } from 'vue';
import SfStatusIcon from './SfStatusIcon.vue';
import {
  doesCommentMatchBlock,
  isCommentAttachedToDoc,
} from '@/stores/specflow';
import type { SpecFlowCommentCard } from '@/types/specflow';
import { splitMarkdownBlocks, type MarkdownBlock } from '@/utils/markdown';

interface ParsedMeta {
  kind: 'h1' | 'h2' | 'h3' | 'task' | 'bullet' | 'num' | 'quote' | 'code' | 'hr' | 'p' | 'empty';
  indent: string;
  checked?: boolean;
  num?: number;
  lang?: string;
  inner: string;
}

const props = withDefaults(
  defineProps<{
    title: string;
    subtitle?: string;
    placeholder?: string;
    modelValue: string;
    rawSourceMode: boolean;
    comments: SpecFlowCommentCard[];
    activeCommentId: string | null;
    commentsEnabled?: boolean;
  }>(),
  {
    subtitle: '',
    placeholder: '',
    commentsEnabled: true,
  }
);

const emit = defineEmits<{
  (e: 'update:modelValue', val: string): void;
  (e: 'select-comment', commentId: string | null): void;
  (e: 'open-comment-fullscreen', commentId: string): void;
  (e: 'create-comment', payload: { text: string; quoteExact?: string | null; lineHint?: number | null }): void;
  (e: 'reply-comment', payload: { commentId: string; text: string }): void;
  (e: 'close-comment-manual', commentId: string): void;
  (e: 'send-bottom-prompt', text: string): void;
  (e: 'open-wikilink', targetName: string): void;
}>();

const activeBlockIdx = ref<number | null>(null);
const blockEls = new Map<number, HTMLTextAreaElement>();
const commentReplyDrafts = ref<Record<string, string>>({});
const newCommentDraft = ref<{ quoteExact: string | null; lineHint: number | null; text: string } | null>(null);
const openCommentMenuId = ref<string | null>(null);
const bottomPrompt = ref('');
let mouseDownPos: { x: number; y: number } | null = null;

function onBlockMouseDown(ev: MouseEvent) {
  mouseDownPos = { x: ev.clientX, y: ev.clientY };
}

const blocks = computed<MarkdownBlock[]>(() => splitMarkdownBlocks(props.modelValue || ''));
const openComments = computed(() =>
  props.commentsEnabled ? props.comments.filter((c) => !c.resolved) : []
);

watch(
  () => props.rawSourceMode,
  () => {
    activeBlockIdx.value = null;
  }
);

// The document can be replaced underneath the user: a background poll pulls agent writes every
// few seconds and swaps `modelValue` wholesale. That remounts the block being edited, so focus
// and the caret are lost and typing appears to do nothing. Re-focus the active block after an
// external swap so the editor stays usable.
watch(
  () => props.modelValue,
  () => {
    const idx = activeBlockIdx.value;
    if (idx === null) return;
    void nextTick(() => {
      const el = blockEls.get(idx);
      if (!el || el === document.activeElement) return;
      const pos = el.value.length;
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
  if (el instanceof HTMLTextAreaElement) blockEls.set(idx, el);
  else blockEls.delete(idx);
}

function classifyLine(line: string, blockKind: MarkdownBlock['kind']): ParsedMeta['kind'] {
  if (blockKind === 'code') return 'code';
  if (/^#\s/.test(line)) return 'h1';
  if (/^##\s/.test(line)) return 'h2';
  if (/^###\s/.test(line)) return 'h3';
  if (/^\s*[-*]\s+\[[ xX]\]/.test(line)) return 'task';
  if (/^\s*[-*+]\s+/.test(line)) return 'bullet';
  if (/^\s*\d+\.\s+/.test(line)) return 'num';
  if (/^\s*>\s?/.test(line)) return 'quote';
  if (/^\s*---+\s*$/.test(line)) return 'hr';
  if (line.trim() === '') return 'empty';
  return 'p';
}

function parseBlockMeta(block: MarkdownBlock): ParsedMeta {
  const t = block.text ?? '';
  const k = classifyLine(t, block.kind);
  if (k === 'h1') return { kind: 'h1', indent: '', inner: t.replace(/^#\s+/, '') };
  if (k === 'h2') return { kind: 'h2', indent: '', inner: t.replace(/^##\s+/, '') };
  if (k === 'h3') return { kind: 'h3', indent: '', inner: t.replace(/^###\s+/, '') };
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
  if (k === 'code') {
    const firstLine = t.split('\n')[0] || '```';
    const lang = firstLine.replace(/^\s*```/, '').trim();
    const inner = t.replace(/^\s*```[^\n]*\n?/, '').replace(/\n?\s*```\s*$/, '');
    return { kind: 'code', indent: '', lang, inner };
  }
  return { kind: k, indent: '', inner: t };
}

function composeBlockMarkdown(meta: ParsedMeta, inner: string): string {
  const ind = meta.indent || '';
  if (meta.kind === 'h1') return `# ${inner}`;
  if (meta.kind === 'h2') return `## ${inner}`;
  if (meta.kind === 'h3') return `### ${inner}`;
  if (meta.kind === 'task') return `${ind}- [${meta.checked ? 'x' : ' '}] ${inner}`;
  if (meta.kind === 'bullet') return `${ind}- ${inner}`;
  if (meta.kind === 'num') return `${ind}${meta.num || 1}. ${inner}`;
  if (meta.kind === 'quote') return `${ind}> ${inner}`;
  if (meta.kind === 'code') return `\`\`\`${meta.lang || ''}\n${inner}\n\`\`\``;
  return inner;
}

function escHtml(s: string): string {
  return String(s ?? '')
    .replace(/&/g, '&amp;')
    .replace(/</g, '&lt;')
    .replace(/>/g, '&gt;')
    .replace(/"/g, '&quot;');
}

function renderInlineMd(raw: string): string {
  let s = escHtml(raw);
  s = s.replace(/`([^`]+)`/g, '<code class="sf-inline-code">$1</code>');
  s = s.replace(/\*\*([^*]+)\*\*/g, '<strong>$1</strong>');
  s = s.replace(/\*([^*]+)\*/g, '<em>$1</em>');
  s = s.replace(/\[\[([^\]]+)\]\]/g, '<span class="sf-wikilink" data-wikilink="$1">$1</span>');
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

function focusBlock(blockIdx: number, cursorPos: number | 'end' = 'end') {
  // Do NOT clamp against `blocks.value` here. Callers emit `update:modelValue` and then focus
  // the block that edit creates, but the prop has not round-tripped yet, so `blocks` is still
  // the pre-edit list. Clamping now collapses idx+1 back onto the current line whenever the
  // edit happens on the last block — i.e. every Enter at the end of a checklist.
  const target = Math.max(0, blockIdx);
  activeBlockIdx.value = target;
  void nextTick(() => {
    const apply = () => {
      // Clamp once the new content has actually rendered.
      const clamped = Math.max(0, Math.min(blocks.value.length - 1, target));
      if (activeBlockIdx.value !== clamped) activeBlockIdx.value = clamped;
      const el = blockEls.get(clamped);
      if (!el) return;
      autoSize(el);
      const pos =
        cursorPos === 'end'
          ? el.value.length
          : Math.max(0, Math.min(el.value.length, cursorPos));
      el.focus();
      try {
        el.setSelectionRange(pos, pos);
      } catch {
        // ignore
      }
    };
    apply();
    requestAnimationFrame(apply);
  });
}

function getClickedCharOffset(blockEl: HTMLElement | null, ev: MouseEvent, innerText: string): number | 'end' {
  if (!blockEl) return 'end';
  const textRoot =
    (blockEl.querySelector('.sf-task-text') as HTMLElement | null) ||
    (blockEl.querySelector('.sf-bullet-body') as HTMLElement | null) ||
    (blockEl.querySelector('pre.sf-code-rendered') as HTMLElement | null) ||
    blockEl;

  let caretNode: Node | null = null;
  let caretOffset = 0;
  const docAny = document as Document & {
    caretRangeFromPoint?: (x: number, y: number) => Range | null;
    caretPositionFromPoint?: (x: number, y: number) => { offsetNode: Node; offset: number } | null;
  };
  if (docAny.caretRangeFromPoint) {
    const range = docAny.caretRangeFromPoint(ev.clientX, ev.clientY);
    if (range) {
      caretNode = range.startContainer;
      caretOffset = range.startOffset;
    }
  } else if (docAny.caretPositionFromPoint) {
    const pos = docAny.caretPositionFromPoint(ev.clientX, ev.clientY);
    if (pos) {
      caretNode = pos.offsetNode;
      caretOffset = pos.offset;
    }
  }
  if (!caretNode || !textRoot.contains(caretNode)) return 'end';

  let visOffset = 0;
  const walker = document.createTreeWalker(textRoot, NodeFilter.SHOW_TEXT);
  let node: Node | null;
  let found = false;
  while ((node = walker.nextNode())) {
    if (node === caretNode) {
      visOffset += Math.min(caretOffset, node.textContent?.length ?? 0);
      found = true;
      break;
    }
    visOffset += node.textContent?.length ?? 0;
  }
  if (!found) {
    try {
      const range = document.createRange();
      range.selectNodeContents(textRoot);
      range.setEnd(caretNode, caretOffset);
      visOffset = range.toString().length;
    } catch {
      return 'end';
    }
  }

  const raw = innerText || '';
  let vis = 0;
  let i = 0;
  while (i < raw.length && vis < visOffset) {
    if (raw.startsWith('**', i) || raw.startsWith('[[', i) || raw.startsWith(']]', i)) {
      i += 2;
      continue;
    }
    if (raw[i] === '`' || raw[i] === '*') {
      i += 1;
      continue;
    }
    i += 1;
    vis += 1;
  }
  return i;
}

function handleBlockClick(idx: number, ev: MouseEvent) {
  const target = ev.target as HTMLElement | null;
  if (target?.closest('[data-task-toggle]')) {
    ev.stopPropagation();
    const b = blocks.value[idx];
    if (!b) return;
    const meta = parseBlockMeta(b);
    meta.checked = !meta.checked;
    updateBlockMarkdown(idx, composeBlockMarkdown(meta, meta.inner));
    return;
  }
  const wiki = target?.closest('[data-wikilink]') as HTMLElement | null;
  if (wiki?.dataset.wikilink) {
    ev.stopPropagation();
    emit('open-wikilink', wiki.dataset.wikilink);
    return;
  }
  if (mouseDownPos && Math.hypot(ev.clientX - mouseDownPos.x, ev.clientY - mouseDownPos.y) > 5) {
    const sel = window.getSelection();
    if (sel && !sel.isCollapsed && sel.toString().trim().length > 0) return;
  }

  const b = blocks.value[idx];
  const cm = b ? findCommentForBlock(b) : null;
  if (cm) emit('select-comment', cm.id);
  const meta = b ? parseBlockMeta(b) : { inner: '' };
  const offset = getClickedCharOffset(ev.currentTarget as HTMLElement | null, ev, meta.inner);
  window.getSelection()?.removeAllRanges();
  focusBlock(idx, offset);
}

function handleTailClick() {
  const list = blocks.value;
  const last = list[list.length - 1];
  if (last && last.text.trim() === '') {
    focusBlock(list.length - 1, 0);
  } else {
    emit('update:modelValue', `${props.modelValue || ''}\n`);
    void nextTick(() => focusBlock(blocks.value.length - 1, 0));
  }
}

function handleSurfaceClick(ev: MouseEvent) {
  if (activeBlockIdx.value === null) return;
  const target = ev.target as HTMLElement | null;
  if (!target || target.closest('.sf-doc, button, input, select, textarea, a')) return;
  activeBlockIdx.value = null;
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
  const b = blocks.value[idx];
  if (!b) return;
  const meta = parseBlockMeta(b);
  const activeKind = (el.dataset.editKind as ParsedMeta['kind']) || meta.kind;
  const effective: ParsedMeta = { ...meta, kind: activeKind };
  const val = el.value;

  if (activeKind === 'p' || activeKind === 'empty') {
    let converted: ParsedMeta | null = null;
    if (/^###\s/.test(val)) converted = { kind: 'h3', indent: '', inner: val.slice(4) };
    else if (/^##\s/.test(val)) converted = { kind: 'h2', indent: '', inner: val.slice(3) };
    else if (/^#\s/.test(val)) converted = { kind: 'h1', indent: '', inner: val.slice(2) };
    else if (/^(\s*)(?:[-*]\s+)?\[([ xX]?)\]\s?/.test(val)) {
      const m = val.match(/^(\s*)(?:[-*]\s+)?\[([ xX]?)\]\s?(.*)$/)!;
      converted = { kind: 'task', indent: m[1] || '', checked: m[2] === 'x' || m[2] === 'X', inner: m[3] };
    } else if (/^(\s*)[-*+]\s/.test(val)) {
      const m = val.match(/^(\s*)[-*+]\s(.*)$/)!;
      converted = { kind: 'bullet', indent: m[1] || '', inner: m[2] };
    } else if (/^(\s*)(\d+)\.\s/.test(val)) {
      const m = val.match(/^(\s*)(\d+)\.\s(.*)$/)!;
      converted = { kind: 'num', indent: m[1] || '', num: Number(m[2]), inner: m[3] };
    } else if (/^>\s/.test(val)) {
      converted = { kind: 'quote', indent: '', inner: val.slice(2) };
    } else if (/^```([a-zA-Z0-9_-]*)\s$/.test(val)) {
      const m = val.match(/^```([a-zA-Z0-9_-]*)\s$/)!;
      converted = { kind: 'code', indent: '', lang: m[1] || '', inner: '' };
    }

    if (converted) {
      updateBlockMarkdown(idx, composeBlockMarkdown(converted, converted.inner));
      focusBlock(idx, 0);
      return;
    }
  }

  // Upgrade bullet -> checkbox cleanly on [], [ ], [x], or - [ ]
  if (activeKind === 'bullet' && /^(?:[-*]\s+)?\[([ xX]?)\]\s?/.test(val)) {
    const m = val.match(/^(?:[-*]\s+)?\[([ xX]?)\]\s?(.*)$/)!;
    const nextMeta: ParsedMeta = {
      kind: 'task',
      indent: effective.indent || '',
      checked: m[1] === 'x' || m[1] === 'X',
      inner: m[2],
    };
    updateBlockMarkdown(idx, composeBlockMarkdown(nextMeta, nextMeta.inner));
    focusBlock(idx, 0);
    return;
  }

  updateBlockMarkdown(idx, composeBlockMarkdown(effective, val));
  autoSize(el);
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

  const wrap = (before: string, after: string, ph: string) => {
    const inner = el.value.slice(start, end) || ph;
    const next = el.value.slice(0, start) + before + inner + after + el.value.slice(end);
    updateBlockMarkdown(idx, composeBlockMarkdown(meta, next));
    void nextTick(() => {
      const t = blockEls.get(idx);
      if (t) {
        t.setSelectionRange(start + before.length, start + before.length + inner.length);
        autoSize(t);
      }
    });
  };
  if (isMod && !ev.shiftKey && ev.key.toLowerCase() === 'b') { ev.preventDefault(); wrap('**', '**', 'bold'); return; }
  if (isMod && !ev.shiftKey && ev.key.toLowerCase() === 'i') { ev.preventDefault(); wrap('*', '*', 'italic'); return; }
  if (isMod && !ev.shiftKey && ev.key.toLowerCase() === 'e') { ev.preventDefault(); wrap('`', '`', 'code'); return; }
  if (isMod && ev.shiftKey && ev.key.toLowerCase() === 'x') {
    ev.preventDefault();
    const nextMeta: ParsedMeta =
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
    const next = ev.shiftKey ? (v.startsWith('  ') ? v.slice(2) : v) : `${v.slice(0, start)}  ${v.slice(end)}`;
    updateBlockMarkdown(idx, composeBlockMarkdown(meta, next));
    focusBlock(idx, ev.shiftKey ? Math.max(0, start - 2) : start + 2);
    return;
  }

  if (ev.key === 'Enter') {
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

    if ((meta.kind === 'p' || meta.kind === 'empty') && /^```([a-zA-Z0-9_-]*)$/.test(el.value.trim())) {
      const lang = el.value.trim().slice(3);
      updateBlockMarkdown(idx, composeBlockMarkdown({ kind: 'code', indent: '', lang, inner: '' }, ''));
      focusBlock(idx, 0);
      return;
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
      const nextMeta: ParsedMeta =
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

  // Two-stage Backspace at col 0: peel off block wrapper first, then merge up
  if (ev.key === 'Backspace' && start === 0 && end === 0) {
    if (['task', 'bullet', 'num', 'quote', 'h1', 'h2', 'h3', 'code'].includes(meta.kind)) {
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
      ev.preventDefault();
      const prevMeta = parseBlockMeta(list[idx - 1]);
      const mergedPos = prevMeta.inner.length;
      const mergedPrev = composeBlockMarkdown(prevMeta, prevMeta.inner + el.value);
      const parts = list.map((x) => x.text);
      parts.splice(idx - 1, 2, mergedPrev);
      emit('update:modelValue', parts.join('\n'));
      focusBlock(idx - 1, mergedPos);
      return;
    }
  }

  if (ev.key === 'ArrowUp' && !ev.shiftKey && idx > 0 && !el.value.slice(0, start).includes('\n')) {
    ev.preventDefault();
    focusBlock(idx - 1, 'end');
    return;
  }
  if (ev.key === 'ArrowDown' && !ev.shiftKey && idx < list.length - 1 && !el.value.slice(end).includes('\n')) {
    ev.preventDefault();
    focusBlock(idx + 1, 0);
  }
}

function findCommentForBlock(block: MarkdownBlock): SpecFlowCommentCard | null {
  if (!block.text.trim()) return null;
  return openComments.value.find((c) => doesCommentMatchBlock(c, block.text, block.startLine)) ?? null;
}

function openDraftComment(block: MarkdownBlock | null) {
  if (block) {
    const existing = findCommentForBlock(block);
    if (existing) {
      emit('select-comment', existing.id);
      return;
    }
    const clean = parseBlockMeta(block).inner.replace(/[`*]/g, '').trim();
    newCommentDraft.value = {
      quoteExact: clean.slice(0, 80) || null,
      lineHint: block.startLine,
      text: '',
    };
  } else {
    newCommentDraft.value = { quoteExact: null, lineHint: null, text: '' };
  }
}

function submitNewComment() {
  if (!newCommentDraft.value) return;
  const text = newCommentDraft.value.text.trim();
  if (!text) return;
  emit('create-comment', {
    text,
    quoteExact: newCommentDraft.value.quoteExact,
    lineHint: newCommentDraft.value.lineHint,
  });
  newCommentDraft.value = null;
}

function submitReply(commentId: string) {
  const text = (commentReplyDrafts.value[commentId] || '').trim();
  if (!text) return;
  commentReplyDrafts.value[commentId] = '';
  emit('reply-comment', { commentId, text });
}

function submitBottomPrompt() {
  const text = bottomPrompt.value.trim();
  if (!text) return;
  bottomPrompt.value = '';
  emit('send-bottom-prompt', text);
}

defineExpose({ openGeneralComment: () => openDraftComment(null) });
</script>

<template>
  <section class="sf-editor-pane" @click="handleSurfaceClick">
    <div
      class="sf-notepad-grid"
      :class="{ 'sf-notepad-grid--centered': openComments.length === 0 && !newCommentDraft }"
    >
      <div class="sf-notepad-col">
        <div class="sf-doc-title">{{ title }}</div>
        <div v-if="subtitle" class="sf-doc-subtitle">{{ subtitle }}</div>

        <textarea
          v-if="rawSourceMode"
          class="sf-raw-source"
          :value="modelValue"
          :placeholder="placeholder || 'Write Markdown freely…'"
          @input="emit('update:modelValue', ($event.target as HTMLTextAreaElement).value)"
        />

        <div
          v-else
          class="sf-doc"
          @mousedown="onBlockMouseDown($event)"
        >
          <div
            v-for="(block, idx) in blocks"
            :key="`${idx}-${block.startLine}`"
            class="sf-live-block"
            :class="{
              'sf-live-block--has-cm': Boolean(findCommentForBlock(block)),
              'sf-live-block--active-cm': Boolean(findCommentForBlock(block) && activeCommentId === findCommentForBlock(block)?.id),
            }"
          >
            <!-- Active one-layer-in-between editor -->
            <template v-if="activeBlockIdx === idx">
              <div
                v-if="parseBlockMeta(block).kind === 'task'"
                class="sf-edit-row"
                :style="{ paddingLeft: `${Math.min(48, parseBlockMeta(block).indent.length * 8)}px` }"
              >
                <button
                  type="button"
                  class="sf-checkbox"
                  :class="{ checked: parseBlockMeta(block).checked }"
                  @mousedown.prevent="toggleEditingTaskCheck(idx)"
                >
                  <svg v-if="parseBlockMeta(block).checked" viewBox="0 0 12 12" width="10" height="10" fill="none">
                    <path d="M2.2 6.2 4.8 8.8 9.8 3.2" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round" />
                  </svg>
                </button>
                <textarea
                  :ref="(el) => setBlockRef(idx, el)"
                  class="sf-block-input"
                  :class="{ 'sf-block-input--done': parseBlockMeta(block).checked }"
                  data-edit-kind="task"
                  rows="1"
                  placeholder="Checklist item…"
                  :value="parseBlockMeta(block).inner"
                  @input="handleBlockInput(idx, $event)"
                  @keydown="handleBlockKeydown(idx, $event)"
                />
              </div>

              <div
                v-else-if="parseBlockMeta(block).kind === 'bullet'"
                class="sf-edit-row"
                :style="{ paddingLeft: `${4 + Math.min(48, parseBlockMeta(block).indent.length * 8)}px` }"
              >
                <span class="sf-bullet-dot">•</span>
                <textarea
                  :ref="(el) => setBlockRef(idx, el)"
                  class="sf-block-input"
                  data-edit-kind="bullet"
                  rows="1"
                  placeholder="List item…"
                  :value="parseBlockMeta(block).inner"
                  @input="handleBlockInput(idx, $event)"
                  @keydown="handleBlockKeydown(idx, $event)"
                />
              </div>

              <div
                v-else-if="parseBlockMeta(block).kind === 'num'"
                class="sf-edit-row"
                :style="{ paddingLeft: `${4 + Math.min(48, parseBlockMeta(block).indent.length * 8)}px` }"
              >
                <span class="sf-bullet-dot mono" style="font-size: 12px">{{ parseBlockMeta(block).num }}.</span>
                <textarea
                  :ref="(el) => setBlockRef(idx, el)"
                  class="sf-block-input"
                  data-edit-kind="num"
                  rows="1"
                  placeholder="List item…"
                  :value="parseBlockMeta(block).inner"
                  @input="handleBlockInput(idx, $event)"
                  @keydown="handleBlockKeydown(idx, $event)"
                />
              </div>

              <div v-else-if="parseBlockMeta(block).kind === 'quote'" class="sf-quote">
                <textarea
                  :ref="(el) => setBlockRef(idx, el)"
                  class="sf-block-input"
                  data-edit-kind="quote"
                  rows="1"
                  placeholder="Quote…"
                  :value="parseBlockMeta(block).inner"
                  @input="handleBlockInput(idx, $event)"
                  @keydown="handleBlockKeydown(idx, $event)"
                />
              </div>

              <div v-else-if="parseBlockMeta(block).kind === 'code'" class="sf-code-edit">
                <div class="sf-code-head mono">
                  <span>{{ parseBlockMeta(block).lang || 'code' }}</span>
                  <span>Ctrl+Enter exits</span>
                </div>
                <textarea
                  :ref="(el) => setBlockRef(idx, el)"
                  class="sf-block-input sf-block-input--code"
                  data-edit-kind="code"
                  rows="2"
                  placeholder="Write code…"
                  :value="parseBlockMeta(block).inner"
                  @input="handleBlockInput(idx, $event)"
                  @keydown="handleBlockKeydown(idx, $event)"
                />
              </div>

              <textarea
                v-else
                :ref="(el) => setBlockRef(idx, el)"
                class="sf-block-input"
                :class="`sf-block-input--${parseBlockMeta(block).kind}`"
                :data-edit-kind="parseBlockMeta(block).kind"
                rows="1"
                :value="parseBlockMeta(block).inner"
                @input="handleBlockInput(idx, $event)"
                @keydown="handleBlockKeydown(idx, $event)"
              />
            </template>

            <!-- Rendered Obsidian-style block -->
            <div v-else class="sf-block-rendered" @click="handleBlockClick(idx, $event)">
              <div v-if="parseBlockMeta(block).kind === 'empty'">
                <span v-if="idx === 0 && !modelValue.trim()" class="sf-placeholder">
                  {{
                    placeholder ||
                    'Start writing freely — type # heading, - bullet, [] checklist, > quote, ``` code…'
                  }}
                </span>
                <span v-else class="sf-empty-line">&nbsp;</span>
              </div>
              <div v-else-if="parseBlockMeta(block).kind === 'h1'" class="sf-h1" v-html="renderInlineMd(parseBlockMeta(block).inner)" />
              <div v-else-if="parseBlockMeta(block).kind === 'h2'" class="sf-h2" v-html="renderInlineMd(parseBlockMeta(block).inner)" />
              <div v-else-if="parseBlockMeta(block).kind === 'h3'" class="sf-h3" v-html="renderInlineMd(parseBlockMeta(block).inner)" />
              <hr v-else-if="parseBlockMeta(block).kind === 'hr'" class="sf-hr" />
              <div v-else-if="parseBlockMeta(block).kind === 'quote'" class="sf-quote" v-html="renderInlineMd(parseBlockMeta(block).inner)" />
              <pre v-else-if="parseBlockMeta(block).kind === 'code'" class="sf-code-rendered">{{ parseBlockMeta(block).inner }}</pre>
              <div
                v-else-if="parseBlockMeta(block).kind === 'task'"
                class="sf-task-row"
                :style="{ paddingLeft: `${Math.min(48, parseBlockMeta(block).indent.length * 8)}px` }"
              >
                <button
                  type="button"
                  class="sf-checkbox"
                  :class="{ checked: parseBlockMeta(block).checked }"
                  data-task-toggle="1"
                >
                  <svg v-if="parseBlockMeta(block).checked" viewBox="0 0 12 12" width="10" height="10" fill="none">
                    <path d="M2.2 6.2 4.8 8.8 9.8 3.2" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round" />
                  </svg>
                </button>
                <span
                  class="sf-task-text"
                  :class="{ done: parseBlockMeta(block).checked }"
                  v-html="renderInlineMd(parseBlockMeta(block).inner)"
                />
              </div>
              <div
                v-else-if="parseBlockMeta(block).kind === 'bullet'"
                class="sf-bullet-row"
                :style="{ paddingLeft: `${4 + Math.min(48, parseBlockMeta(block).indent.length * 8)}px` }"
              >
                <span class="sf-bullet-dot">•</span>
                <span class="sf-bullet-body" v-html="renderInlineMd(parseBlockMeta(block).inner)" />
              </div>
              <div
                v-else-if="parseBlockMeta(block).kind === 'num'"
                class="sf-bullet-row"
                :style="{ paddingLeft: `${4 + Math.min(48, parseBlockMeta(block).indent.length * 8)}px` }"
              >
                <span class="sf-bullet-dot mono" style="font-size: 12px">{{ parseBlockMeta(block).num }}.</span>
                <span class="sf-bullet-body" v-html="renderInlineMd(parseBlockMeta(block).inner)" />
              </div>
              <div v-else class="sf-p" v-html="renderInlineMd(parseBlockMeta(block).inner)" />
            </div>

            <!-- Hover margin comment trigger -->
            <button
              v-if="commentsEnabled && block.text.trim()"
              type="button"
              class="sf-cm-trigger"
              :title="findCommentForBlock(block) ? 'Focus comment card' : 'Open comment card on this line'"
              @click.stop="openDraftComment(block)"
            >
              <svg viewBox="0 0 16 16" width="13" height="13" fill="none">
                <path
                  d="M3 3.5h10a1 1 0 0 1 1 1v6.2a1 1 0 0 1-1 1H6.6L3.6 14v-2.3H3a1 1 0 0 1-1-1V4.5a1 1 0 0 1 1-1Z"
                  stroke="currentColor"
                  stroke-width="1.35"
                  stroke-linejoin="round"
                />
              </svg>
            </button>
          </div>

          <div class="sf-doc-tail" @click="handleTailClick" />
        </div>

        <div class="sf-bottom-bar">
          <div class="sf-prompt-pill">
            <input
              v-model="bottomPrompt"
              placeholder="Ask or dispatch (use @agent to override Auto-Router)…"
              @keydown.enter.prevent="submitBottomPrompt"
            />
            <button type="button" class="sf-send-btn" @click="submitBottomPrompt">Send</button>
          </div>
        </div>
      </div>

      <!-- Google Docs-Style Agent-Owned Right Margin Comment Cards -->
      <aside
        v-if="commentsEnabled && (openComments.length > 0 || newCommentDraft)"
        class="sf-cm-rail"
        @click.stop
      >
        <div class="sf-cm-rail-head">
          <span class="mono">Comments ({{ openComments.length }})</span>
          <button type="button" class="sf-text-link" @click="openDraftComment(null)">+ New</button>
        </div>

        <div v-if="newCommentDraft" class="sf-cm-card sf-cm-card--active">
          <div class="sf-cm-anchor">
            {{ newCommentDraft.quoteExact ? `"${newCommentDraft.quoteExact}"` : 'General note' }}
          </div>
          <textarea
            v-model="newCommentDraft.text"
            class="sf-cm-new-input"
            rows="2"
            placeholder="Ask or note something for the auto-routed agent…"
            @keydown.enter.exact.prevent="submitNewComment"
            @keydown.escape="newCommentDraft = null"
          />
          <div class="sf-cm-draft-actions">
            <button type="button" class="sf-mini-btn" @click="newCommentDraft = null">Cancel</button>
            <button type="button" class="sf-mini-btn sf-mini-btn--primary" @click="submitNewComment">Post</button>
          </div>
        </div>

        <div
          v-for="cm in openComments"
          :key="cm.id"
          class="sf-cm-card"
          :class="{
            'sf-cm-card--needs': cm.needs_user,
            'sf-cm-card--active': activeCommentId === cm.id,
          }"
          @click="emit('select-comment', cm.id)"
        >
          <div class="sf-cm-head">
            <div class="sf-cm-head-l">
              <SfStatusIcon :status="cm.needs_user ? 'needs_input' : cm.agent_state === 'acting' || cm.agent_state === 'deciding' ? 'chewing' : 'ready_review'" :size="13" />
              <strong class="sf-cm-author">{{ cm.agent_name }}</strong>
              <span v-if="cm.machine" class="sf-cm-chip mono">{{ cm.machine.slice(0, 10) }}</span>
            </div>
            <div class="sf-cm-head-r">
              <button
                type="button"
                class="sf-icon-btn"
                title="Expand to full-screen chat with this agent"
                @click.stop="emit('open-comment-fullscreen', cm.id)"
              >
                <svg viewBox="0 0 16 16" width="13" height="13" fill="none">
                  <path d="M9.5 2.5h4v4M6.5 13.5h-4v-4M13.5 2.5 9.2 6.8M2.5 13.5l4.3-4.3" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round" />
                </svg>
              </button>
              <div class="sf-cm-more-wrap">
                <button
                  type="button"
                  class="sf-icon-btn"
                  title="Card actions"
                  @click.stop="openCommentMenuId = openCommentMenuId === cm.id ? null : cm.id"
                >
                  ···
                </button>
                <div v-if="openCommentMenuId === cm.id" class="sf-cm-menu" @click.stop>
                  <button
                    type="button"
                    class="sf-cm-menu-item"
                    @click="openCommentMenuId = null; emit('open-comment-fullscreen', cm.id)"
                  >
                    Expand full-screen chat
                  </button>
                  <button
                    type="button"
                    class="sf-cm-menu-item"
                    @click="openCommentMenuId = null; emit('close-comment-manual', cm.id)"
                  >
                    Close card manually
                  </button>
                </div>
              </div>
            </div>
          </div>

          <div class="sf-cm-anchor">
            <span v-if="!isCommentAttachedToDoc(cm, modelValue)" class="sf-detached-tag mono">Detached</span>
            <span>{{ cm.anchor.quote_exact ? `"${cm.anchor_label}"` : 'General note' }}</span>
          </div>

          <div class="sf-cm-thread">
            <div
              v-for="(msg, mi) in cm.messages"
              :key="mi"
              class="sf-cm-msg"
              :class="{ 'sf-cm-msg--user': msg.role === 'user' }"
            >
              {{ msg.text }}
            </div>
          </div>

          <div class="sf-cm-reply-row" @click.stop>
            <input
              v-model="commentReplyDrafts[cm.id]"
              class="sf-cm-reply-input"
              :placeholder="`Reply to ${cm.agent_name}…`"
              @keydown.enter.prevent="submitReply(cm.id)"
            />
            <button type="button" class="sf-mini-btn" @click="submitReply(cm.id)">Reply</button>
          </div>
        </div>
      </aside>
    </div>
  </section>
</template>

<style scoped>
.sf-editor-pane {
  flex: 1;
  min-width: 0;
  overflow-y: auto;
  padding: 28px 36px 72px;
  background: var(--ae-bg-canvas);
}
.sf-notepad-grid {
  width: 100%;
  max-width: 1060px;
  margin: 0 auto;
  display: flex;
  align-items: flex-start;
  gap: 36px;
}
.sf-notepad-grid--centered {
  max-width: 720px;
}
.sf-notepad-col {
  flex: 1;
  min-width: 0;
  max-width: 720px;
  display: flex;
  flex-direction: column;
  gap: 16px;
}
.sf-doc-title {
  font-size: 26px;
  font-weight: 700;
  letter-spacing: -0.025em;
  color: var(--ae-text-primary);
  line-height: 1.25;
}
.sf-doc-subtitle {
  margin-top: -10px;
  font-size: 12px;
  font-family: var(--ae-font-mono);
  color: var(--ae-text-muted);
  line-height: 1.45;
}
.sf-raw-source {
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
.sf-doc {
  display: flex;
  flex-direction: column;
  min-height: 220px;
}
.sf-live-block {
  position: relative;
}
.sf-live-block--has-cm {
  background: rgba(245, 191, 66, 0.09);
  border-radius: 5px;
  padding: 1px 6px;
  margin: 0 -6px;
}
.sf-live-block--active-cm {
  background: rgba(245, 191, 66, 0.17);
  box-shadow: inset 2.5px 0 0 var(--ae-amber-fg, #f5bf42);
}
.sf-block-rendered {
  cursor: text;
  min-height: 24px;
  padding: 2px 0;
  font-size: 14.5px;
  line-height: 1.68;
  color: var(--ae-text-primary);
}
.sf-block-rendered .sf-task-row,
.sf-block-rendered .sf-bullet-row {
  padding: 0;
}
.sf-placeholder {
  color: var(--ae-text-muted);
  opacity: 0.7;
  font-size: 14px;
}
.sf-empty-line {
  display: inline-block;
  min-height: 20px;
}
.sf-h1 { font-size: 22px; font-weight: 700; letter-spacing: -0.025em; line-height: 1.3; margin: 4px 0; }
.sf-h2 { font-size: 18px; font-weight: 650; letter-spacing: -0.02em; line-height: 1.35; margin: 4px 0 2px; }
.sf-h3 { font-size: 15.5px; font-weight: 650; line-height: 1.4; margin: 3px 0 1px; }
.sf-p { margin: 0; }
.sf-hr { border: none; border-top: 1px solid var(--ae-border-subtle); margin: 8px 0; }
.sf-quote {
  border-left: 2.5px solid var(--ae-border-strong);
  padding: 2px 0 2px 12px;
  color: var(--ae-text-secondary);
  margin: 2px 0;
}
.sf-code-rendered {
  font-family: var(--ae-font-mono);
  font-size: 12.5px;
  line-height: 1.55;
  background: var(--ae-bg-sunken, var(--ae-bg-surface));
  border: 1px solid var(--ae-border-subtle);
  border-radius: 7px;
  padding: 10px 12px;
  margin: 5px 0;
  overflow-x: auto;
  white-space: pre;
}
.sf-task-row,
.sf-bullet-row,
.sf-edit-row {
  display: flex;
  align-items: flex-start;
  /* Matches `.sf-block-rendered`'s padding so a row occupies the same box whether it is being
     edited or rendered; otherwise the checkbox and its text shift relative to each other and
     the checkbox appears to jump when focus leaves the line. */
  padding: 2px 0;
  gap: 8px;
}
.sf-bullet-dot {
  color: var(--ae-text-muted);
  flex-shrink: 0;
  user-select: none;
}
.sf-checkbox {
  width: 15px;
  height: 15px;
  margin-top: 4px;
  border-radius: 4px;
  border: 1.5px solid var(--ae-border-strong);
  background: transparent;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  cursor: pointer;
  flex-shrink: 0;
  padding: 0;
  color: transparent;
}
.sf-checkbox.checked {
  background: var(--ae-emerald-fg, #34d399);
  border-color: var(--ae-emerald-fg, #34d399);
  color: #03150e;
}
.sf-task-text.done,
.sf-block-input--done {
  text-decoration: line-through;
  color: var(--ae-text-muted);
}
.sf-block-input {
  width: 100%;
  flex: 1;
  min-width: 0;
  border: none;
  background: transparent;
  color: var(--ae-text-primary);
  font-family: inherit;
  font-size: 14.5px;
  line-height: 1.68;
  padding: 2px 0;
  resize: none;
  outline: none;
  overflow: hidden;
  display: block;
}
.sf-block-input--h1 { font-size: 22px; font-weight: 700; letter-spacing: -0.025em; line-height: 1.3; padding: 4px 0; }
.sf-block-input--h2 { font-size: 18px; font-weight: 650; letter-spacing: -0.02em; line-height: 1.35; padding: 4px 0; }
.sf-block-input--h3 { font-size: 15.5px; font-weight: 650; line-height: 1.4; padding: 3px 0; }
.sf-code-edit {
  background: var(--ae-bg-sunken, var(--ae-bg-surface));
  border: 1px solid var(--ae-accent-primary);
  border-radius: 7px;
  padding: 8px 12px 10px;
  margin: 5px 0;
  display: flex;
  flex-direction: column;
  gap: 5px;
}
.sf-code-head {
  display: flex;
  justify-content: space-between;
  font-size: 10.5px;
  color: var(--ae-text-muted);
}
.sf-block-input--code {
  font-family: var(--ae-font-mono);
  font-size: 12.5px;
  line-height: 1.55;
}
.sf-doc-tail {
  min-height: 64px;
  cursor: text;
}
.sf-cm-trigger {
  position: absolute;
  right: -26px;
  top: 3px;
  width: 22px;
  height: 22px;
  border-radius: 6px;
  border: 1px solid transparent;
  background: transparent;
  color: var(--ae-text-muted);
  display: inline-flex;
  align-items: center;
  justify-content: center;
  cursor: pointer;
  opacity: 0;
  transition: opacity 110ms ease, background 110ms ease;
}
.sf-live-block:hover .sf-cm-trigger,
.sf-live-block--has-cm .sf-cm-trigger {
  opacity: 0.72;
}
.sf-cm-trigger:hover {
  opacity: 1 !important;
  background: var(--ae-bg-elevated);
  border-color: var(--ae-border-default);
  color: var(--ae-text-primary);
}
.sf-live-block--has-cm .sf-cm-trigger {
  color: var(--ae-amber-fg, #f5bf42);
}

.sf-bottom-bar {
  position: sticky;
  bottom: 0;
  margin-top: auto;
  padding-top: 14px;
}
.sf-prompt-pill {
  display: flex;
  align-items: center;
  gap: 8px;
  padding: 7px 10px;
  border-radius: 10px;
  border: 1px solid var(--ae-border-default);
  background: var(--ae-bg-surface);
}
.sf-prompt-pill:focus-within {
  border-color: var(--ae-accent-primary);
}
.sf-prompt-pill input {
  flex: 1;
  border: none;
  background: transparent;
  outline: none;
  font-size: 13px;
  color: var(--ae-text-primary);
}
.sf-send-btn {
  height: 25px;
  padding: 0 11px;
  border-radius: 6px;
  border: 1px solid var(--ae-accent-primary);
  background: var(--ae-accent-primary);
  color: #fff;
  font-size: 11.5px;
  font-weight: 600;
  cursor: pointer;
}

/* Comment Margin */
.sf-cm-rail {
  width: 304px;
  flex-shrink: 0;
  display: flex;
  flex-direction: column;
  gap: 12px;
  padding-top: 6px;
  position: sticky;
  top: 0;
}
.sf-cm-rail-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  font-size: 10.5px;
  color: var(--ae-text-muted);
  text-transform: uppercase;
  letter-spacing: 0.06em;
}
.sf-cm-card {
  border: 1px solid var(--ae-border-default);
  background: var(--ae-bg-surface);
  border-radius: 10px;
  padding: 11px 12px;
  display: flex;
  flex-direction: column;
  gap: 8px;
  cursor: pointer;
}
.sf-cm-card--needs {
  border-color: rgba(245, 191, 66, 0.45);
}
.sf-cm-card--active {
  border-color: var(--ae-amber-fg, #f5bf42);
}
.sf-cm-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 6px;
}
.sf-cm-head-l,
.sf-cm-head-r {
  display: flex;
  align-items: center;
  gap: 6px;
  min-width: 0;
}
.sf-cm-author {
  font-size: 12px;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.sf-cm-chip {
  font-size: 10px;
  padding: 1px 5px;
  border-radius: 4px;
  background: var(--ae-bg-elevated);
  border: 1px solid var(--ae-border-subtle);
  color: var(--ae-text-muted);
}
.sf-icon-btn {
  width: 24px;
  height: 24px;
  border-radius: 6px;
  border: 1px solid transparent;
  background: transparent;
  color: var(--ae-text-muted);
  display: inline-flex;
  align-items: center;
  justify-content: center;
  cursor: pointer;
}
.sf-icon-btn:hover {
  background: var(--ae-bg-hover);
  color: var(--ae-text-primary);
}
.sf-cm-more-wrap {
  position: relative;
}
.sf-cm-menu {
  position: absolute;
  right: 0;
  top: calc(100% + 4px);
  width: 170px;
  background: var(--ae-bg-elevated);
  border: 1px solid var(--ae-border-default);
  border-radius: 8px;
  padding: 4px;
  z-index: 20;
  display: flex;
  flex-direction: column;
  gap: 2px;
}
.sf-cm-menu-item {
  width: 100%;
  text-align: left;
  padding: 6px 8px;
  border: none;
  border-radius: 5px;
  background: transparent;
  color: var(--ae-text-primary);
  font-size: 12px;
  cursor: pointer;
}
.sf-cm-menu-item:hover {
  background: var(--ae-bg-hover);
}
.sf-cm-anchor {
  font-size: 11px;
  color: var(--ae-text-muted);
  padding: 4px 8px;
  border-left: 2px solid rgba(245, 191, 66, 0.45);
  background: var(--ae-bg-sunken, var(--ae-bg-canvas));
  border-radius: 0 5px 5px 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  display: flex;
  align-items: center;
  gap: 6px;
}
.sf-detached-tag {
  font-size: 9.5px;
  color: var(--ae-amber-fg, #f5bf42);
}
.sf-cm-thread {
  display: flex;
  flex-direction: column;
  gap: 7px;
  max-height: 200px;
  overflow-y: auto;
}
.sf-cm-msg {
  font-size: 12.5px;
  line-height: 1.5;
  color: var(--ae-text-primary);
  white-space: pre-wrap;
}
.sf-cm-msg--user {
  color: var(--ae-text-secondary);
  padding-left: 8px;
  border-left: 2px solid var(--ae-accent-primary);
}
.sf-cm-reply-row {
  display: flex;
  align-items: center;
  gap: 6px;
  padding-top: 4px;
  border-top: 1px solid var(--ae-border-subtle);
}
.sf-cm-reply-input {
  flex: 1;
  height: 26px;
  border: none;
  background: transparent;
  outline: none;
  font-size: 12px;
  color: var(--ae-text-primary);
}
.sf-cm-new-input {
  width: 100%;
  border: 1px solid var(--ae-border-subtle);
  border-radius: 6px;
  background: var(--ae-bg-sunken, var(--ae-bg-canvas));
  color: var(--ae-text-primary);
  padding: 6px 8px;
  font-size: 12px;
  outline: none;
  resize: none;
}
.sf-cm-draft-actions {
  display: flex;
  justify-content: flex-end;
  gap: 6px;
}
.sf-mini-btn {
  height: 23px;
  padding: 0 8px;
  border-radius: 5.5px;
  border: 1px solid var(--ae-border-default);
  background: var(--ae-bg-surface);
  color: var(--ae-text-primary);
  font-size: 11px;
  cursor: pointer;
}
.sf-mini-btn--primary {
  background: var(--ae-accent-primary);
  border-color: var(--ae-accent-primary);
  color: #fff;
  font-weight: 600;
}
.sf-text-link {
  background: transparent;
  border: none;
  padding: 0;
  color: var(--ae-text-secondary);
  font-size: 11px;
  cursor: pointer;
  text-decoration: underline;
}
:deep(.sf-inline-code) {
  font-family: var(--ae-font-mono);
  font-size: 12.5px;
  padding: 1px 5px;
  border-radius: 4px;
  background: var(--ae-bg-elevated);
  border: 1px solid var(--ae-border-subtle);
  color: var(--ae-sky-fg, #58b4ff);
}
:deep(.sf-wikilink) {
  color: var(--ae-accent-primary);
  background: rgba(139, 125, 255, 0.12);
  padding: 0 5px;
  border-radius: 4px;
  cursor: pointer;
}
@media (max-width: 960px) {
  .sf-editor-pane {
    padding: 18px 16px 72px;
  }
  .sf-notepad-grid {
    flex-direction: column;
    gap: 20px;
  }
  .sf-cm-rail {
    width: 100%;
    position: static;
  }
}
</style>
