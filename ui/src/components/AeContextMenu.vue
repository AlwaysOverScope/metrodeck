<script setup lang="ts">
import { onMounted, onUnmounted, ref, watch } from 'vue';
import {
  closeContextMenu,
  contextMenuState,
  type ContextMenuItem,
} from '@/composables/useContextMenu';

const menuEl = ref<HTMLElement | null>(null);
const focusedIndex = ref<number>(-1);

function handleRun(item: ContextMenuItem) {
  if (item.disabled) return;
  closeContextMenu();
  void item.action();
}

function onGlobalPointerDown(ev: PointerEvent) {
  if (!contextMenuState.open) return;
  const target = ev.target as HTMLElement | null;
  if (target && menuEl.value?.contains(target)) return;
  closeContextMenu();
}

function onGlobalKeyDown(ev: KeyboardEvent) {
  if (!contextMenuState.open) return;
  if (ev.key === 'Escape') {
    ev.preventDefault();
    closeContextMenu();
    return;
  }
  const enabledIndices = contextMenuState.items
    .map((item, idx) => (item.disabled ? -1 : idx))
    .filter((idx) => idx >= 0);
  if (enabledIndices.length === 0) return;

  if (ev.key === 'ArrowDown') {
    ev.preventDefault();
    const pos = enabledIndices.indexOf(focusedIndex.value);
    focusedIndex.value = enabledIndices[(pos + 1) % enabledIndices.length];
  } else if (ev.key === 'ArrowUp') {
    ev.preventDefault();
    const pos = enabledIndices.indexOf(focusedIndex.value);
    focusedIndex.value =
      enabledIndices[(pos <= 0 ? enabledIndices.length - 1 : pos - 1)];
  } else if (ev.key === 'Enter' && focusedIndex.value >= 0) {
    ev.preventDefault();
    const item = contextMenuState.items[focusedIndex.value];
    if (item && !item.disabled) {
      handleRun(item);
    }
  }
}

function onGlobalDismiss() {
  if (contextMenuState.open) {
    closeContextMenu();
  }
}

watch(
  () => contextMenuState.open,
  (isOpen) => {
    focusedIndex.value = -1;
    if (isOpen && typeof window !== 'undefined') {
      requestAnimationFrame(() => {
        const el = menuEl.value;
        if (!el || !contextMenuState.open) return;
        const rect = el.getBoundingClientRect();
        const vw = window.innerWidth;
        const vh = window.innerHeight;
        if (rect.right > vw - 8) {
          contextMenuState.x = Math.max(8, vw - rect.width - 8);
        }
        if (rect.bottom > vh - 8) {
          contextMenuState.y = Math.max(8, vh - rect.height - 8);
        }
      });
    }
  }
);

onMounted(() => {
  window.addEventListener('pointerdown', onGlobalPointerDown, true);
  window.addEventListener('keydown', onGlobalKeyDown, true);
  window.addEventListener('resize', onGlobalDismiss);
  window.addEventListener('blur', onGlobalDismiss);
});

onUnmounted(() => {
  window.removeEventListener('pointerdown', onGlobalPointerDown, true);
  window.removeEventListener('keydown', onGlobalKeyDown, true);
  window.removeEventListener('resize', onGlobalDismiss);
  window.removeEventListener('blur', onGlobalDismiss);
});
</script>

<template>
  <Teleport to="body">
    <div
      v-if="contextMenuState.open && contextMenuState.items.length > 0"
      ref="menuEl"
      v-viewport-clamp
      class="ae-ctx-menu"
      role="menu"
      :style="{ left: `${contextMenuState.x}px`, top: `${contextMenuState.y}px` }"
      @contextmenu.prevent
    >
      <div v-if="contextMenuState.title" class="ae-ctx-head">
        <div class="ae-ctx-title">{{ contextMenuState.title }}</div>
        <div v-if="contextMenuState.subtitle" class="ae-ctx-sub mono">
          {{ contextMenuState.subtitle }}
        </div>
      </div>
      <div v-if="contextMenuState.title" class="ae-ctx-sep" />

      <template v-for="(item, idx) in contextMenuState.items" :key="item.id">
        <div v-if="item.separatorBefore && idx > 0" class="ae-ctx-sep" />
        <button
          type="button"
          class="ae-ctx-item"
          :class="{
            'ae-ctx-item--danger': item.danger,
            'ae-ctx-item--focused': focusedIndex === idx,
          }"
          :disabled="item.disabled"
          role="menuitem"
          @mouseenter="focusedIndex = idx"
          @click="handleRun(item)"
        >
          <span class="ae-ctx-icon" aria-hidden="true">
            <!-- Open / Workspace -->
            <svg v-if="item.icon === 'open'" viewBox="0 0 16 16" width="13" height="13" fill="none">
              <rect x="2" y="2.5" width="12" height="11" rx="1.6" stroke="currentColor" stroke-width="1.35" />
              <path d="M6 2.5v11" stroke="currentColor" stroke-width="1.35" />
            </svg>
            <!-- Chat -->
            <svg v-else-if="item.icon === 'chat'" viewBox="0 0 16 16" width="13" height="13" fill="none">
              <path d="M2.5 3.5h11v7.5H6.3l-2.8 2.3V11H2.5V3.5Z" stroke="currentColor" stroke-width="1.35" stroke-linejoin="round" />
            </svg>
            <!-- Terminal -->
            <svg v-else-if="item.icon === 'terminal'" viewBox="0 0 16 16" width="13" height="13" fill="none">
              <rect x="2" y="2.8" width="12" height="10.4" rx="1.6" stroke="currentColor" stroke-width="1.35" />
              <path d="M4.8 6.2 7 8 4.8 9.8M8.3 9.8h2.9" stroke="currentColor" stroke-width="1.35" stroke-linecap="round" stroke-linejoin="round" />
            </svg>
            <!-- Code -->
            <svg v-else-if="item.icon === 'code'" viewBox="0 0 16 16" width="13" height="13" fill="none">
              <path d="M5.5 4.5 2.5 8l3 3.5M10.5 4.5 13.5 8l-3 3.5M9 3.2 7 12.8" stroke="currentColor" stroke-width="1.35" stroke-linecap="round" stroke-linejoin="round" />
            </svg>
            <!-- Folder -->
            <svg v-else-if="item.icon === 'folder'" viewBox="0 0 16 16" width="13" height="13" fill="none">
              <path d="M2 4.3c0-.7.6-1.3 1.3-1.3h3l1.3 1.4h5.1c.7 0 1.3.6 1.3 1.3v6c0 .7-.6 1.3-1.3 1.3H3.3c-.7 0-1.3-.6-1.3-1.3V4.3Z" stroke="currentColor" stroke-width="1.35" stroke-linejoin="round" />
            </svg>
            <!-- Info -->
            <svg v-else-if="item.icon === 'info'" viewBox="0 0 16 16" width="13" height="13" fill="none">
              <circle cx="8" cy="8" r="5.8" stroke="currentColor" stroke-width="1.35" />
              <path d="M8 7.2v3.6M8 5.2v.4" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" />
            </svg>
            <!-- Edit / Rename -->
            <svg v-else-if="item.icon === 'edit'" viewBox="0 0 16 16" width="13" height="13" fill="none">
              <path d="M11.3 2.5a1.5 1.5 0 0 1 2.2 2.1l-7.2 7.3-3 .8.8-3 7.2-7.2Z" stroke="currentColor" stroke-width="1.35" stroke-linejoin="round" />
            </svg>
            <!-- Copy -->
            <svg v-else-if="item.icon === 'copy'" viewBox="0 0 16 16" width="13" height="13" fill="none">
              <rect x="5.5" y="5.5" width="8" height="8" rx="1.4" stroke="currentColor" stroke-width="1.35" />
              <path d="M3.5 10.5H3a1 1 0 0 1-1-1V3a1 1 0 0 1 1-1h6.5a1 1 0 0 1 1 1v.5" stroke="currentColor" stroke-width="1.35" stroke-linecap="round" />
            </svg>
            <!-- Pin / Unpin -->
            <svg v-else-if="item.icon === 'pin' || item.icon === 'unpin'" viewBox="0 0 16 16" width="13" height="13" fill="none">
              <path d="M8 2.2 9.7 5.8l3.9.5-2.8 2.7.7 3.9L8 11l-3.5 1.9.7-3.9-2.8-2.7 3.9-.5L8 2.2Z" stroke="currentColor" stroke-width="1.3" :fill="item.icon === 'unpin' ? 'currentColor' : 'none'" stroke-linejoin="round" />
            </svg>
            <!-- Refresh -->
            <svg v-else-if="item.icon === 'refresh'" viewBox="0 0 16 16" width="13" height="13" fill="none">
              <path d="M13 8a5 5 0 1 1-1.4-3.5L13 6m0-3v3h-3" stroke="currentColor" stroke-width="1.35" stroke-linecap="round" stroke-linejoin="round" />
            </svg>
            <!-- Play -->
            <svg v-else-if="item.icon === 'play'" viewBox="0 0 16 16" width="13" height="13" fill="none">
              <path d="M4.5 3.2 12.5 8l-8 4.8V3.2Z" stroke="currentColor" stroke-width="1.35" stroke-linejoin="round" />
            </svg>
            <!-- Stop / Power -->
            <svg v-else-if="item.icon === 'stop' || item.icon === 'power'" viewBox="0 0 16 16" width="13" height="13" fill="none">
              <circle cx="8" cy="8" r="5.6" stroke="currentColor" stroke-width="1.35" />
              <rect x="5.8" y="5.8" width="4.4" height="4.4" rx="0.8" fill="currentColor" />
            </svg>
            <!-- Close / Deny -->
            <svg v-else-if="item.icon === 'close' || item.icon === 'deny'" viewBox="0 0 16 16" width="13" height="13" fill="none">
              <path d="M4 4l8 8M12 4l-8 8" stroke="currentColor" stroke-width="1.45" stroke-linecap="round" />
            </svg>
            <!-- Trash -->
            <svg v-else-if="item.icon === 'trash'" viewBox="0 0 16 16" width="13" height="13" fill="none">
              <path d="M3 4.5h10M6 4.5V3.2c0-.4.3-.7.7-.7h2.6c.4 0 .7.3.7.7v1.3M4.5 4.5l.6 8.3c0 .4.4.7.8.7h4.2c.4 0 .8-.3.8-.7l.6-8.3" stroke="currentColor" stroke-width="1.35" stroke-linecap="round" stroke-linejoin="round" />
            </svg>
            <!-- Check -->
            <svg v-else-if="item.icon === 'check'" viewBox="0 0 16 16" width="13" height="13" fill="none">
              <path d="M3 8.5 6.4 12 13 4.5" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round" />
            </svg>
            <!-- External -->
            <svg v-else-if="item.icon === 'external'" viewBox="0 0 16 16" width="13" height="13" fill="none">
              <path d="M9.5 2.5h4v4M13.5 2.5 7.5 8.5M12 9.5v3a1 1 0 0 1-1 1H3.5a1 1 0 0 1-1-1V5a1 1 0 0 1 1-1h3" stroke="currentColor" stroke-width="1.35" stroke-linecap="round" stroke-linejoin="round" />
            </svg>
            <!-- Split -->
            <svg v-else-if="item.icon === 'split'" viewBox="0 0 16 16" width="13" height="13" fill="none">
              <rect x="2" y="2.8" width="12" height="10.4" rx="1.6" stroke="currentColor" stroke-width="1.35" />
              <path d="M8 2.8v10.4" stroke="currentColor" stroke-width="1.35" />
            </svg>
            <!-- Quote -->
            <svg v-else-if="item.icon === 'quote'" viewBox="0 0 16 16" width="13" height="13" fill="none">
              <path d="M3.5 6.5h3v3.5h-3V6.5Zm6 0h3v3.5h-3V6.5ZM6.5 6.5c0-1.6-.8-2.5-2.5-3M12.5 6.5c0-1.6-.8-2.5-2.5-3" stroke="currentColor" stroke-width="1.3" stroke-linecap="round" stroke-linejoin="round" />
            </svg>
            <!-- Plus -->
            <svg v-else-if="item.icon === 'plus'" viewBox="0 0 16 16" width="13" height="13" fill="none">
              <path d="M8 3.2v9.6M3.2 8h9.6" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" />
            </svg>
            <!-- Settings -->
            <svg v-else-if="item.icon === 'settings'" viewBox="0 0 16 16" width="13" height="13" fill="none">
              <circle cx="8" cy="8" r="2.2" stroke="currentColor" stroke-width="1.35" />
              <path d="M8 2.4v1.4M8 12.2v1.4M2.4 8h1.4M12.2 8h1.4M4 4l1 1M11 11l1 1M12 4l-1 1M5 11l-1 1" stroke="currentColor" stroke-width="1.3" stroke-linecap="round" />
            </svg>
          </span>
          <span class="ae-ctx-label">{{ item.label }}</span>
          <span v-if="item.hint" class="ae-ctx-hint mono">{{ item.hint }}</span>
        </button>
      </template>
    </div>
  </Teleport>
</template>

<style scoped>
.ae-ctx-menu {
  position: fixed;
  z-index: 260;
  min-width: 224px;
  max-width: min(300px, calc(100vw - 16px));
  padding: 5px;
  border-radius: var(--ae-radius-md);
  border: 1px solid var(--ae-border-default);
  background: var(--ae-bg-elevated);
  box-shadow: var(--ae-shadow-popover);
  display: flex;
  flex-direction: column;
  gap: 1px;
  user-select: none;
}

.ae-ctx-head {
  padding: 6px 8px 5px;
  display: flex;
  flex-direction: column;
  gap: 2px;
}

.ae-ctx-title {
  font-size: 12px;
  font-weight: 600;
  color: var(--ae-text-primary);
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
}

.ae-ctx-sub {
  font-size: 10.5px;
  color: var(--ae-text-muted);
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
}

.ae-ctx-sep {
  height: 1px;
  margin: 4px 4px;
  background: var(--ae-border-subtle);
}

.ae-ctx-item {
  width: 100%;
  min-height: 30px;
  padding: 5px 8px;
  border-radius: var(--ae-radius-sm);
  border: none;
  background: transparent;
  color: var(--ae-text-secondary);
  font-size: 12px;
  font-weight: 500;
  display: flex;
  align-items: center;
  gap: 8px;
  cursor: pointer;
  text-align: left;
  transition: background var(--ae-duration-instant) var(--ae-ease-standard),
    color var(--ae-duration-instant) var(--ae-ease-standard);
}

.ae-ctx-item:hover:not(:disabled),
.ae-ctx-item--focused:not(:disabled) {
  background: var(--ae-bg-hover);
  color: var(--ae-text-primary);
}

.ae-ctx-item--danger {
  color: var(--ae-rose-fg);
}

.ae-ctx-item--danger:hover:not(:disabled),
.ae-ctx-item--danger.ae-ctx-item--focused:not(:disabled) {
  background: var(--ae-rose-bg);
  color: var(--ae-rose-fg);
}

.ae-ctx-item:disabled {
  opacity: 0.45;
  cursor: not-allowed;
}

.ae-ctx-icon {
  width: 14px;
  height: 14px;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  flex-shrink: 0;
  opacity: 0.85;
}

.ae-ctx-label {
  flex: 1 1 auto;
  min-width: 0;
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
}

.ae-ctx-hint {
  flex-shrink: 0;
  font-size: 10.5px;
  color: var(--ae-text-muted);
  margin-left: 6px;
}
</style>
