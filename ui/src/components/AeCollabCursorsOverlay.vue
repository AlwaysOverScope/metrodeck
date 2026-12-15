<script setup lang="ts">
import { onMounted, onUnmounted, ref, watch } from 'vue';
import type { CollabPresenceEntry } from '@/types/protocol';
import { formatCollaboratorLabel } from '@/utils/collabReconcile';
import { assignCollaboratorColor, type CollaboratorColorToken } from '@/utils/collabTextOt';

interface SelectionRect {
  left: number;
  top: number;
  width: number;
  height: number;
}

interface RenderedRemoteCursor {
  clientId: string;
  label: string;
  activity: string;
  color: CollaboratorColorToken;
  left: number;
  top: number;
  height: number;
  visible: boolean;
  labelBelow: boolean;
  alignRight: boolean;
  selectionRects: SelectionRect[];
}

const props = defineProps<{
  textareaEl: HTMLTextAreaElement | null;
  text: string;
  peers: ReadonlyArray<CollabPresenceEntry>;
  selfUserId?: string | null;
  layoutTick?: number;
}>();

const mirrorEl = ref<HTMLDivElement | null>(null);
const renderedCursors = ref<RenderedRemoteCursor[]>([]);

let rafId: number | null = null;
let resizeObserver: ResizeObserver | null = null;
let boundScrollEl: HTMLTextAreaElement | null = null;

const MIRROR_STYLE_PROPS: ReadonlyArray<string> = [
  'boxSizing',
  'fontFamily',
  'fontSize',
  'fontWeight',
  'fontStyle',
  'fontVariant',
  'letterSpacing',
  'wordSpacing',
  'lineHeight',
  'textIndent',
  'textTransform',
  'paddingTop',
  'paddingRight',
  'paddingBottom',
  'paddingLeft',
  'borderTopWidth',
  'borderRightWidth',
  'borderBottomWidth',
  'borderLeftWidth',
  'tabSize',
];

function syncMirrorStyles(ta: HTMLTextAreaElement, mirror: HTMLDivElement) {
  const cs = window.getComputedStyle(ta);
  for (const prop of MIRROR_STYLE_PROPS) {
    (mirror.style as unknown as Record<string, string>)[prop] =
      (cs as unknown as Record<string, string>)[prop] ?? '';
  }
  // Match exact clientWidth (accounts for vertical scrollbar when present)
  const borderX =
    (parseFloat(cs.borderLeftWidth) || 0) + (parseFloat(cs.borderRightWidth) || 0);
  mirror.style.width = `${ta.clientWidth + borderX}px`;
  mirror.style.borderStyle = 'solid';
  mirror.style.borderColor = 'transparent';
}

function measurePeerCursor(
  ta: HTMLTextAreaElement,
  mirror: HTMLDivElement,
  text: string,
  peer: CollabPresenceEntry
): RenderedRemoteCursor | null {
  if (typeof peer.cursor_start !== 'number' || !Number.isFinite(peer.cursor_start)) {
    return null;
  }
  const len = text.length;
  const rawStart = Math.max(0, Math.min(len, Math.floor(peer.cursor_start)));
  const rawEnd =
    typeof peer.cursor_end === 'number' && Number.isFinite(peer.cursor_end)
      ? Math.max(0, Math.min(len, Math.floor(peer.cursor_end)))
      : rawStart;

  const selStart = Math.min(rawStart, rawEnd);
  const selEnd = Math.max(rawStart, rawEnd);
  const caretIdx = rawEnd;
  const scrollTop = ta.scrollTop;
  const scrollLeft = ta.scrollLeft;

  const selectionRects: SelectionRect[] = [];
  if (selEnd > selStart) {
    mirror.textContent = '';
    if (selStart > 0) {
      mirror.appendChild(document.createTextNode(text.slice(0, selStart)));
    }
    const selSpan = document.createElement('span');
    selSpan.textContent = text.slice(selStart, selEnd);
    mirror.appendChild(selSpan);
    mirror.appendChild(document.createTextNode(text.slice(selEnd) + '\u200b'));

    const mirrorRect = mirror.getBoundingClientRect();
    const rects = selSpan.getClientRects();
    for (let i = 0; i < rects.length; i += 1) {
      const r = rects[i];
      if (r.width <= 0 && r.height <= 0) continue;
      selectionRects.push({
        left: r.left - mirrorRect.left - scrollLeft,
        top: r.top - mirrorRect.top - scrollTop,
        width: Math.max(2, r.width),
        height: Math.max(12, r.height),
      });
    }
  }

  mirror.textContent = '';
  if (caretIdx > 0) {
    mirror.appendChild(document.createTextNode(text.slice(0, caretIdx)));
  }
  const caretSpan = document.createElement('span');
  caretSpan.textContent = '\u200b';
  mirror.appendChild(caretSpan);
  if (caretIdx < len) {
    mirror.appendChild(document.createTextNode(text.slice(caretIdx)));
  }

  const cs = window.getComputedStyle(ta);
  const fallbackLineH = parseFloat(cs.lineHeight) || (parseFloat(cs.fontSize) || 15) * 1.5;
  const left = caretSpan.offsetLeft - scrollLeft;
  const top = caretSpan.offsetTop - scrollTop;
  const height = Math.max(14, Math.min(caretSpan.offsetHeight || fallbackLineH, fallbackLineH * 1.4));

  const viewH = ta.clientHeight || 44;
  const viewW = ta.clientWidth || 300;
  const visible = top + height > 0 && top < viewH + 2 && left >= -2 && left <= viewW + 2;

  return {
    clientId: peer.actor.client_id,
    label: formatCollaboratorLabel(peer.actor, props.selfUserId),
    activity: peer.activity,
    color: assignCollaboratorColor(peer.actor.client_id),
    left,
    top,
    height,
    visible,
    labelBelow: false,
    alignRight: left > viewW - 110,
    selectionRects,
  };
}

function recomputeNow() {
  rafId = null;
  const ta = props.textareaEl;
  const mirror = mirrorEl.value;
  if (!ta || !mirror || typeof window === 'undefined') {
    renderedCursors.value = [];
    return;
  }
  const activePeers = props.peers.filter(
    (p) => typeof p.cursor_start === 'number' && Number.isFinite(p.cursor_start)
  );
  if (activePeers.length === 0) {
    renderedCursors.value = [];
    return;
  }

  syncMirrorStyles(ta, mirror);
  const next: RenderedRemoteCursor[] = [];
  for (const peer of activePeers) {
    const measured = measurePeerCursor(ta, mirror, props.text, peer);
    if (measured) next.push(measured);
  }
  renderedCursors.value = next;
}

function scheduleRecompute() {
  if (typeof window === 'undefined') return;
  if (rafId !== null) return;
  rafId = window.requestAnimationFrame(recomputeNow);
}

function bindTextareaListeners(ta: HTMLTextAreaElement | null) {
  if (boundScrollEl && boundScrollEl !== ta) {
    boundScrollEl.removeEventListener('scroll', scheduleRecompute);
    resizeObserver?.unobserve(boundScrollEl);
    boundScrollEl = null;
  }
  if (ta) {
    boundScrollEl = ta;
    ta.addEventListener('scroll', scheduleRecompute, { passive: true });
    if (typeof ResizeObserver !== 'undefined') {
      if (!resizeObserver) {
        resizeObserver = new ResizeObserver(() => scheduleRecompute());
      }
      resizeObserver.observe(ta);
    }
  }
}

watch(
  () => props.textareaEl,
  (el) => {
    bindTextareaListeners(el);
    scheduleRecompute();
  },
  { immediate: true }
);

watch(
  [() => props.text, () => props.peers, () => props.layoutTick, () => props.selfUserId],
  () => {
    scheduleRecompute();
  },
  { deep: true }
);

onMounted(() => {
  scheduleRecompute();
});

onUnmounted(() => {
  if (rafId !== null && typeof window !== 'undefined') {
    window.cancelAnimationFrame(rafId);
    rafId = null;
  }
  bindTextareaListeners(null);
  resizeObserver?.disconnect();
  resizeObserver = null;
});
</script>

<template>
  <div class="ae-collab-overlay" aria-hidden="true">
    <!-- Hidden mirror matching textarea typography & wrapping 1:1 -->
    <div ref="mirrorEl" class="ae-collab-overlay__mirror" />

    <!-- Translucent remote selection ranges rendered behind textarea text -->
    <div class="ae-collab-overlay__selections">
      <template v-for="c in renderedCursors" :key="`sel-${c.clientId}`">
        <div
          v-for="(rect, idx) in c.selectionRects"
          :key="`${c.clientId}-r-${idx}`"
          class="ae-collab-overlay__sel-rect"
          :style="{
            transform: `translate3d(${rect.left}px, ${rect.top}px, 0)`,
            width: `${rect.width}px`,
            height: `${rect.height}px`,
            backgroundColor: c.color.selectionBg,
          }"
        />
      </template>
    </div>

    <!-- Clipped vertical caret bars -->
    <div class="ae-collab-overlay__carets">
      <div
        v-for="c in renderedCursors"
        v-show="c.visible"
        :key="`caret-${c.clientId}`"
        class="ae-collab-overlay__caret"
        :class="{ 'ae-collab-overlay__caret--typing': c.activity === 'typing' }"
        :style="{
          transform: `translate3d(${c.left}px, ${c.top}px, 0)`,
          height: `${c.height}px`,
          backgroundColor: c.color.caret,
        }"
      />
    </div>

    <!-- Unclipped floating collaborator device/name tags -->
    <div class="ae-collab-overlay__labels">
      <div
        v-for="c in renderedCursors"
        v-show="c.visible"
        :key="`label-${c.clientId}`"
        class="ae-collab-overlay__label-anchor"
        :style="{
          transform: `translate3d(${c.left}px, ${c.top}px, 0)`,
        }"
      >
        <span
          class="ae-collab-overlay__tag"
          :class="{ 'ae-collab-overlay__tag--right': c.alignRight }"
          :style="{
            backgroundColor: c.color.tagBg,
            color: c.color.tagText,
          }"
        >
          {{ c.label }}
        </span>
      </div>
    </div>
  </div>
</template>

<style scoped>
.ae-collab-overlay {
  position: absolute;
  inset: 0;
  pointer-events: none;
}

.ae-collab-overlay__mirror {
  position: absolute;
  top: 0;
  left: 0;
  visibility: hidden;
  pointer-events: none;
  white-space: pre-wrap;
  word-wrap: break-word;
  overflow-wrap: break-word;
  overflow: hidden;
  z-index: -1;
}

.ae-collab-overlay__selections {
  position: absolute;
  inset: 0;
  overflow: hidden;
  z-index: 0;
  pointer-events: none;
}

.ae-collab-overlay__sel-rect {
  position: absolute;
  top: 0;
  left: 0;
  border-radius: 2px;
  will-change: transform;
}

.ae-collab-overlay__carets {
  position: absolute;
  inset: 0;
  overflow: hidden;
  z-index: 2;
  pointer-events: none;
}

.ae-collab-overlay__caret {
  position: absolute;
  top: 0;
  left: 0;
  width: 2px;
  border-radius: 1px;
  transition: transform 65ms cubic-bezier(0.22, 1, 0.36, 1), height 80ms ease;
  will-change: transform;
}

.ae-collab-overlay__caret--typing {
  box-shadow: 0 0 8px currentColor;
}

.ae-collab-overlay__labels {
  position: absolute;
  inset: 0;
  overflow: visible;
  z-index: 3;
  pointer-events: none;
}

.ae-collab-overlay__label-anchor {
  position: absolute;
  top: 0;
  left: 0;
  transition: transform 65ms cubic-bezier(0.22, 1, 0.36, 1);
  will-change: transform;
}

.ae-collab-overlay__tag {
  position: absolute;
  left: 0;
  bottom: 2px;
  display: inline-flex;
  align-items: center;
  max-width: 148px;
  padding: 1px 6px;
  border-radius: 4px 4px 4px 1px;
  font-family: var(--font-sans, system-ui, -apple-system, sans-serif);
  font-size: 10px;
  font-weight: 600;
  line-height: 1.35;
  letter-spacing: 0.01em;
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
  box-shadow: 0 2px 6px rgba(0, 0, 0, 0.28);
  user-select: none;
}

.ae-collab-overlay__tag--right {
  left: auto;
  right: -2px;
  border-radius: 4px 4px 1px 4px;
}
</style>
