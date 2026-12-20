<script setup lang="ts">
import { computed, onUnmounted, ref } from 'vue';
import AeCanvasBoard, { type DispatchSelectionMode } from '@/components/AeCanvasBoard.vue';
import { useCollabStore } from '@/stores/collab';
import {
  DEFAULT_INLINE_CANVAS_HEIGHT,
  summarizeInlineCanvasJson,
} from '@/utils/obsidianEditor';

const props = withDefaults(
  defineProps<{
    modelValue: string;
    height?: number;
    expanded?: boolean;
    collabRoomId?: string | null;
    viewportKey?: string;
  }>(),
  {
    height: DEFAULT_INLINE_CANVAS_HEIGHT,
    expanded: false,
    collabRoomId: null,
    viewportKey: '',
  }
);

const collab = useCollabStore();
const inlineRemotePeers = computed(() =>
  props.collabRoomId ? collab.getOtherPeersInRoom(props.collabRoomId) : []
);

function onInlineCollabPresence(payload: {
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
  (e: 'update:modelValue', value: string): void;
  (e: 'update:height', value: number): void;
  (e: 'expand'): void;
  (e: 'toggle-json'): void;
  (e: 'delete'): void;
  (
    e: 'dispatch-selection',
    payload: {
      excerpt: string;
      preferredRuntime?: 'claude' | 'agy' | 'codex';
      mode?: DispatchSelectionMode;
    }
  ): void;
}>();

const statsLabel = computed(() => summarizeInlineCanvasJson(props.modelValue).label);
const resizing = ref<{
  startY: number;
  startHeight: number;
  currentHeight: number;
  moved: boolean;
} | null>(null);

const displayHeight = computed(() =>
  resizing.value ? resizing.value.currentHeight : (props.height ?? DEFAULT_INLINE_CANVAS_HEIGHT)
);

function onResizeMove(ev: PointerEvent) {
  const s = resizing.value;
  if (!s) return;
  const dy = ev.clientY - s.startY;
  if (!s.moved && Math.abs(dy) < 3) return;
  s.moved = true;
  s.currentHeight = Math.round(Math.max(220, Math.min(820, s.startHeight + dy)));
}

function stopResize() {
  window.removeEventListener('pointermove', onResizeMove);
  window.removeEventListener('pointerup', stopResize);
  window.removeEventListener('pointercancel', stopResize);
  window.removeEventListener('blur', stopResize);
  document.body.style.cursor = '';
  const s = resizing.value;
  resizing.value = null;
  if (s && s.moved && s.currentHeight !== s.startHeight) {
    emit('update:height', s.currentHeight);
  }
}

function startResize(ev: PointerEvent) {
  if (ev.button !== 0) return;
  ev.preventDefault();
  ev.stopPropagation();
  const base = props.height ?? DEFAULT_INLINE_CANVAS_HEIGHT;
  resizing.value = { startY: ev.clientY, startHeight: base, currentHeight: base, moved: false };
  document.body.style.cursor = 'ns-resize';
  window.addEventListener('pointermove', onResizeMove);
  window.addEventListener('pointerup', stopResize);
  window.addEventListener('pointercancel', stopResize);
  window.addEventListener('blur', stopResize);
}

onUnmounted(() => {
  window.removeEventListener('pointermove', onResizeMove);
  window.removeEventListener('pointerup', stopResize);
  window.removeEventListener('pointercancel', stopResize);
  window.removeEventListener('blur', stopResize);
  document.body.style.cursor = '';
});
</script>

<template>
  <div
    class="ae-ed-canvas-card"
    :class="{ 'ae-ed-canvas-card--resizing': Boolean(resizing) }"
    @mousedown.stop
    @click.stop
    @dblclick.stop
    @contextmenu.stop
  >
    <div class="ae-ed-canvas-header">
      <div class="ae-ed-canvas-title">
        <svg viewBox="0 0 16 16" width="13" height="13" fill="none" aria-hidden="true">
          <rect x="2" y="2.5" width="5" height="4.5" rx="1.2" stroke="currentColor" stroke-width="1.35" />
          <rect x="9" y="9" width="5" height="4.5" rx="1.2" stroke="currentColor" stroke-width="1.35" />
          <path d="M7 4.75h2.2a1.8 1.8 0 0 1 1.8 1.8V9" stroke="currentColor" stroke-width="1.3" stroke-linecap="round" />
        </svg>
        <span>Inline Canvas</span>
        <span class="ae-ed-canvas-meta mono">{{ statsLabel }}</span>
      </div>
      <div class="ae-ed-canvas-actions">
        <span class="ae-ed-canvas-hint">Ctrl+Scroll zoom · Space+Drag pan</span>
        <button
          type="button"
          class="ae-ed-canvas-btn"
          title="Expand canvas fullscreen"
          @click.stop="emit('expand')"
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
          @click.stop="emit('toggle-json')"
        >
          JSON
        </button>
        <button
          type="button"
          class="ae-ed-canvas-btn ae-ed-canvas-btn--danger"
          title="Remove inline canvas (Ctrl+Z to undo)"
          @click.stop="emit('delete')"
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

    <div class="ae-ed-canvas-body" :style="{ height: `${displayHeight}px` }">
      <div v-if="expanded" class="ae-ed-canvas-expanded-placeholder">
        <span>Editing in expanded view…</span>
      </div>
      <AeCanvasBoard
        v-else
        :model-value="modelValue"
        :viewport-key="viewportKey"
        :embedded="true"
        :remote-peers="inlineRemotePeers"
        :self-user-id="collab.selfActor?.user_id ?? null"
        @update:model-value="emit('update:modelValue', $event)"
        @collab-presence="onInlineCollabPresence"
        @dispatch-selection="emit('dispatch-selection', $event)"
      />
    </div>

    <div
      class="ae-ed-canvas-resize"
      title="Drag to resize canvas height (double-click to reset)"
      @pointerdown="startResize"
      @dblclick.stop="emit('update:height', DEFAULT_INLINE_CANVAS_HEIGHT)"
    >
      <span class="ae-ed-canvas-resize-pill" />
    </div>
  </div>
</template>

<style scoped>
.ae-ed-canvas-card {
  margin: 8px 0;
  border-radius: 12px;
  border: 1px solid var(--ae-border-default);
  background: var(--ae-bg-surface);
  overflow: hidden;
  display: flex;
  flex-direction: column;
  box-shadow: var(--ae-shadow-card, 0 6px 20px -12px rgba(0, 0, 0, 0.35));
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
</style>
