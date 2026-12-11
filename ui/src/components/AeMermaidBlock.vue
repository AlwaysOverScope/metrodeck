<script setup lang="ts">
import { computed, onUnmounted, ref, watch } from 'vue';
import { isAndroidNativeApp, openAuthBrowser } from '@/services/androidBridge';
import { openExternalUrl } from '@/services/tauriBridge';
import { useSettingsStore } from '@/stores/settings';
import {
  detectMermaidDiagramKind,
  renderMermaidToSvg,
} from '@/utils/mermaidRenderer';
import { safeHttpUrl } from '@/utils/urlSafety';

const props = withDefaults(
  defineProps<{
    code: string;
    /** When true (e.g. inside AeObsidianEditor), Code emits `edit-code` and Delete is shown. */
    editable?: boolean;
  }>(),
  {
    editable: false,
  }
);

const emit = defineEmits<{
  (e: 'edit-code'): void;
  (e: 'delete'): void;
}>();

const settings = useSettingsStore();

const svgHtml = ref('');
const renderError = ref<string | null>(null);
const loading = ref(false);
const showCode = ref(false);
const expanded = ref(false);
const modalZoom = ref(1);
const copied = ref(false);

let renderTicket = 0;
let copyTimer: ReturnType<typeof setTimeout> | null = null;

const diagramKind = computed(() => detectMermaidDiagramKind(props.code));
const themeMode = computed<'dark' | 'light'>(() =>
  settings.theme === 'light' ? 'light' : 'dark'
);

async function runRender() {
  const ticket = ++renderTicket;
  const trimmed = (props.code || '').trim();
  if (!trimmed) {
    svgHtml.value = '';
    renderError.value = 'Empty Mermaid diagram';
    loading.value = false;
    return;
  }
  loading.value = !svgHtml.value;
  const res = await renderMermaidToSvg(trimmed, themeMode.value);
  if (ticket !== renderTicket) return;
  loading.value = false;
  if (res.ok) {
    svgHtml.value = res.svg;
    renderError.value = null;
  } else {
    renderError.value = res.error;
  }
}

watch(
  [() => props.code, themeMode],
  () => {
    void runRender();
  },
  { immediate: true }
);

function handleCodeToggle() {
  if (props.editable) {
    emit('edit-code');
  } else {
    showCode.value = !showCode.value;
  }
}

function copySource() {
  if (typeof navigator === 'undefined' || !navigator.clipboard?.writeText) return;
  void navigator.clipboard.writeText(props.code || '').then(() => {
    copied.value = true;
    if (copyTimer) clearTimeout(copyTimer);
    copyTimer = setTimeout(() => {
      copied.value = false;
    }, 1400);
  });
}

function openExpanded() {
  modalZoom.value = 1;
  expanded.value = true;
}

function closeExpanded() {
  expanded.value = false;
}

function stepZoom(delta: number) {
  modalZoom.value = Math.round(Math.max(0.4, Math.min(3, modalZoom.value + delta)) * 100) / 100;
}

/**
 * Intercept every `<a>` click inside rendered Mermaid SVGs (inline and fullscreen modal)
 * so Mermaid `click` directives can never trigger a `_self` WebView navigation hijack.
 */
function handleSvgLinkClick(ev: MouseEvent) {
  const target = ev.target as Element | null;
  const anchor = target?.closest?.('a') as Element | null;
  if (!anchor) return;
  ev.preventDefault();
  ev.stopPropagation();
  const rawHref =
    anchor.getAttribute('href') ??
    anchor.getAttribute('xlink:href') ??
    anchor.getAttributeNS('http://www.w3.org/1999/xlink', 'href');
  const safe = safeHttpUrl(rawHref);
  if (!safe) return;
  if (isAndroidNativeApp()) {
    openAuthBrowser(safe);
  } else {
    void openExternalUrl(safe);
  }
}

function onWindowKeydown(ev: KeyboardEvent) {
  if (expanded.value && ev.key === 'Escape') {
    ev.preventDefault();
    ev.stopPropagation();
    closeExpanded();
  }
}

watch(expanded, (isOpen) => {
  if (typeof window === 'undefined') return;
  if (isOpen) window.addEventListener('keydown', onWindowKeydown, true);
  else window.removeEventListener('keydown', onWindowKeydown, true);
});

onUnmounted(() => {
  if (copyTimer) clearTimeout(copyTimer);
  if (typeof window !== 'undefined') {
    window.removeEventListener('keydown', onWindowKeydown, true);
  }
});
</script>

<template>
  <div class="ae-mmd-card" @mousedown.stop @click.stop>
    <div class="ae-mmd-header">
      <div class="ae-mmd-title">
        <svg viewBox="0 0 16 16" width="13" height="13" fill="none" aria-hidden="true">
          <rect x="1.8" y="2.2" width="4.4" height="3.6" rx="1" stroke="currentColor" stroke-width="1.35" />
          <rect x="9.8" y="2.2" width="4.4" height="3.6" rx="1" stroke="currentColor" stroke-width="1.35" />
          <rect x="5.8" y="10.2" width="4.4" height="3.6" rx="1" stroke="currentColor" stroke-width="1.35" />
          <path
            d="M4 5.8v1.6a1 1 0 0 0 1 1h6a1 1 0 0 0 1-1V5.8M8 8.4v1.8"
            stroke="currentColor"
            stroke-width="1.3"
            stroke-linecap="round"
            stroke-linejoin="round"
          />
        </svg>
        <span>Mermaid</span>
        <span class="ae-mmd-badge mono">{{ diagramKind }}</span>
      </div>

      <div class="ae-mmd-actions">
        <button
          v-if="svgHtml && !showCode"
          type="button"
          class="ae-mmd-btn"
          title="Expand diagram fullscreen"
          @click.stop="openExpanded"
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
          class="ae-mmd-btn mono"
          :class="{ 'ae-mmd-btn--active': showCode }"
          :title="editable ? 'Edit Mermaid source' : showCode ? 'Show rendered diagram' : 'View Mermaid source'"
          @click.stop="handleCodeToggle"
        >
          {{ !editable && showCode ? 'Diagram' : 'Code' }}
        </button>

        <button
          type="button"
          class="ae-mmd-btn"
          title="Copy Mermaid source"
          @click.stop="copySource"
        >
          {{ copied ? 'Copied' : 'Copy' }}
        </button>

        <button
          v-if="editable"
          type="button"
          class="ae-mmd-btn ae-mmd-btn--danger"
          title="Remove Mermaid diagram (Ctrl+Z to undo)"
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

    <div v-if="showCode" class="ae-mmd-code-wrap">
      <pre class="ae-mmd-code mono"><code>{{ code }}</code></pre>
    </div>

    <div v-else-if="renderError" class="ae-mmd-error-wrap">
      <div class="ae-mmd-error-banner">
        <span>Mermaid syntax error:</span>
        <span class="mono">{{ renderError }}</span>
      </div>
      <pre class="ae-mmd-code mono"><code>{{ code }}</code></pre>
    </div>

    <div v-else-if="loading && !svgHtml" class="ae-mmd-loading">
      Rendering diagram…
    </div>

    <!-- eslint-disable-next-line vue/no-v-html -->
    <div v-else class="ae-mmd-stage" @click="handleSvgLinkClick" v-html="svgHtml" />
  </div>

  <!-- Fullscreen Zoomable Diagram Modal -->
  <Teleport to="body">
    <div
      v-if="expanded"
      class="ae-mmd-modal"
      @click.self="closeExpanded"
    >
      <div class="ae-mmd-modal-card">
        <div class="ae-mmd-modal-header">
          <div class="ae-mmd-title">
            <span>Mermaid</span>
            <span class="ae-mmd-badge mono">{{ diagramKind }}</span>
          </div>
          <div class="ae-mmd-actions">
            <button type="button" class="ae-mmd-btn mono" title="Zoom out" @click="stepZoom(-0.2)">−</button>
            <button type="button" class="ae-mmd-btn mono" title="Reset zoom" @click="modalZoom = 1">
              {{ Math.round(modalZoom * 100) }}%
            </button>
            <button type="button" class="ae-mmd-btn mono" title="Zoom in" @click="stepZoom(0.2)">+</button>
            <button type="button" class="ae-mmd-modal-close" @click="closeExpanded">Done</button>
          </div>
        </div>
        <div class="ae-mmd-modal-body">
          <!-- eslint-disable-next-line vue/no-v-html -->
          <div
            class="ae-mmd-modal-svg"
            :style="{ transform: `scale(${modalZoom})`, transformOrigin: 'center top' }"
            @click="handleSvgLinkClick"
            v-html="svgHtml"
          />
        </div>
      </div>
    </div>
  </Teleport>
</template>

<style scoped>
.ae-mmd-card {
  margin: 8px 0;
  border-radius: 12px;
  border: 1px solid var(--ae-border-default);
  background: var(--ae-bg-surface);
  overflow: hidden;
  display: flex;
  flex-direction: column;
  box-shadow: 0 6px 20px -12px rgba(0, 0, 0, 0.35);
}

.ae-mmd-header {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  padding: 6px 10px;
  border-bottom: 1px solid var(--ae-border-subtle);
  background: var(--ae-bg-elevated);
  user-select: none;
}

.ae-mmd-title {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  font-size: 11.5px;
  font-weight: 600;
  color: var(--ae-text-primary);
  min-width: 0;
}

.ae-mmd-title svg {
  color: var(--ae-accent-primary);
  flex-shrink: 0;
}

.ae-mmd-badge {
  font-size: 10.5px;
  font-weight: 500;
  color: var(--ae-text-muted);
  padding: 1px 6px;
  border-radius: 999px;
  background: var(--ae-bg-surface);
  border: 1px solid var(--ae-border-subtle);
  white-space: nowrap;
}

.ae-mmd-actions {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  flex-shrink: 0;
}

.ae-mmd-btn {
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

.ae-mmd-btn:hover,
.ae-mmd-btn--active {
  background: var(--ae-bg-hover);
  color: var(--ae-text-primary);
  border-color: var(--ae-border-subtle);
}

.ae-mmd-btn--danger:hover {
  background: var(--ae-rose-bg, rgba(244, 63, 94, 0.14));
  color: var(--ae-rose-fg, #f43f5e);
  border-color: transparent;
}

.ae-mmd-stage {
  padding: 16px;
  overflow-x: auto;
  display: flex;
  justify-content: center;
  align-items: center;
  min-height: 72px;
  background: var(--ae-bg-canvas);
}

.ae-mmd-stage :deep(svg) {
  max-width: 100%;
  height: auto;
  display: block;
}

.ae-mmd-loading {
  padding: 20px;
  text-align: center;
  font-size: 12px;
  color: var(--ae-text-muted);
  background: var(--ae-bg-canvas);
}

.ae-mmd-code-wrap,
.ae-mmd-error-wrap {
  background: var(--ae-bg-canvas);
}

.ae-mmd-error-banner {
  display: flex;
  flex-wrap: wrap;
  gap: 6px;
  padding: 7px 12px;
  font-size: 11.5px;
  color: var(--ae-rose-fg, #f43f5e);
  background: var(--ae-rose-bg, rgba(244, 63, 94, 0.1));
  border-bottom: 1px solid var(--ae-border-subtle);
}

.ae-mmd-code {
  margin: 0;
  padding: 12px 14px;
  font-size: 12.5px;
  line-height: 1.55;
  color: var(--ae-text-primary);
  overflow-x: auto;
  white-space: pre;
}

/* Fullscreen Modal */
.ae-mmd-modal {
  position: fixed;
  inset: 0;
  z-index: 1250;
  background: rgba(5, 8, 15, 0.74);
  backdrop-filter: blur(8px);
  -webkit-backdrop-filter: blur(8px);
  display: flex;
  align-items: center;
  justify-content: center;
  padding: 20px;
}

.ae-mmd-modal-card {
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

.ae-mmd-modal-header {
  display: flex;
  align-items: center;
  justify-content: space-between;
  padding: 10px 14px;
  border-bottom: 1px solid var(--ae-border-subtle);
  background: var(--ae-bg-elevated);
}

.ae-mmd-modal-close {
  height: 28px;
  padding: 0 12px;
  margin-left: 4px;
  border-radius: 7px;
  border: 1px solid var(--ae-border-default);
  background: var(--ae-bg-surface);
  color: var(--ae-text-primary);
  font-size: 12px;
  font-weight: 600;
  cursor: pointer;
}

.ae-mmd-modal-close:hover {
  background: var(--ae-bg-hover);
}

.ae-mmd-modal-body {
  flex: 1;
  min-height: 0;
  overflow: auto;
  padding: 24px;
  display: flex;
  justify-content: center;
  align-items: flex-start;
  background: var(--ae-bg-canvas);
}

.ae-mmd-modal-svg {
  display: inline-flex;
  justify-content: center;
  transition: transform 100ms ease;
}

.ae-mmd-modal-svg :deep(svg) {
  max-width: none;
  height: auto;
  display: block;
}
</style>
