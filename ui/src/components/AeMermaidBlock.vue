<script setup lang="ts">
import { computed, nextTick, onUnmounted, reactive, ref, watch } from 'vue';
import { isAndroidNativeApp, openAuthBrowser } from '@/services/androidBridge';
import { openExternalUrl } from '@/services/tauriBridge';
import { useSettingsStore } from '@/stores/settings';
import {
  detectMermaidDiagramKind,
  extractMermaidSvgDimensions,
  renderMermaidToSvg,
} from '@/utils/mermaidRenderer';
import { safeHttpUrl } from '@/utils/urlSafety';
import {
  clampMermaidZoom,
  computeMermaidCenteredViewport,
  computeMermaidFitViewport,
  MERMAID_INLINE_MAX_ZOOM,
  MERMAID_INLINE_MIN_ZOOM,
  MERMAID_MAX_ZOOM,
  MERMAID_MIN_ZOOM,
  stepMermaidZoom,
  zoomMermaidAroundPoint,
} from '@/utils/mermaidZoom';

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
const copied = ref(false);

// Inline stage zoom state
const inlineZoom = ref(1);

// Fullscreen modal pan & zoom viewport state
const modalViewportRef = ref<HTMLElement | null>(null);
const modalCanvasRef = ref<HTMLElement | null>(null);
const modalView = reactive({
  zoom: 1,
  panX: 0,
  panY: 0,
});
const isPanning = ref(false);
let panStartClientX = 0;
let panStartClientY = 0;
let panOriginX = 0;
let panOriginY = 0;

let renderTicket = 0;
let copyTimer: ReturnType<typeof setTimeout> | null = null;

const diagramKind = computed(() => detectMermaidDiagramKind(props.code));
const themeMode = computed<'dark' | 'light'>(() =>
  settings.theme === 'light' ? 'light' : 'dark'
);
const svgDims = computed(() => extractMermaidSvgDimensions(svgHtml.value));

const inlineCanvasStyle = computed(() => {
  const z = inlineZoom.value;
  if (z === 1 || !svgDims.value) return {};
  return {
    width: `${Math.round(svgDims.value.width * z)}px`,
    height: `${Math.round(svgDims.value.height * z)}px`,
  };
});

const modalSvgTransformStyle = computed(() => {
  const dims = svgDims.value;
  return {
    transform: `translate3d(${modalView.panX}px, ${modalView.panY}px, 0) scale(${modalView.zoom})`,
    transformOrigin: '0 0',
    width: dims ? `${dims.width}px` : undefined,
    height: dims ? `${dims.height}px` : undefined,
  };
});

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
    if (expanded.value) {
      void nextTick(() => fitModalViewport());
    }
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

// ---- Inline Stage Zoom ----
function stepInlineZoom(direction: 'in' | 'out') {
  inlineZoom.value = stepMermaidZoom(
    inlineZoom.value,
    direction,
    MERMAID_INLINE_MIN_ZOOM,
    MERMAID_INLINE_MAX_ZOOM
  );
}

function resetInlineZoom() {
  inlineZoom.value = 1;
}

function onInlineWheel(ev: WheelEvent) {
  // Only hijack Ctrl/Cmd+wheel (or trackpad pinch) on inline diagrams so normal page scroll is untouched
  if (!ev.ctrlKey && !ev.metaKey) return;
  ev.preventDefault();
  const factor = Math.exp(-ev.deltaY * 0.0025);
  inlineZoom.value = clampMermaidZoom(
    inlineZoom.value * factor,
    MERMAID_INLINE_MIN_ZOOM,
    MERMAID_INLINE_MAX_ZOOM
  );
}

// ---- Fullscreen Modal Pan & Zoom ----
function measureModalContentSize(): { w: number; h: number } {
  if (svgDims.value) {
    return { w: svgDims.value.width, h: svgDims.value.height };
  }
  const svgEl = modalCanvasRef.value?.querySelector('svg');
  if (svgEl) {
    const rect = svgEl.getBoundingClientRect();
    const z = modalView.zoom || 1;
    if (rect.width > 0 && rect.height > 0) {
      return { w: rect.width / z, h: rect.height / z };
    }
  }
  return { w: 480, h: 280 };
}

function fitModalViewport() {
  const vp = modalViewportRef.value;
  if (!vp) return;
  const rect = vp.getBoundingClientRect();
  const content = measureModalContentSize();
  const next = computeMermaidFitViewport(content.w, content.h, rect.width, rect.height, 40, 1.25);
  modalView.zoom = next.zoom;
  modalView.panX = next.panX;
  modalView.panY = next.panY;
}

function resetModalToActualSize() {
  const vp = modalViewportRef.value;
  if (!vp) {
    modalView.zoom = 1;
    modalView.panX = 0;
    modalView.panY = 0;
    return;
  }
  const rect = vp.getBoundingClientRect();
  const content = measureModalContentSize();
  const next = computeMermaidCenteredViewport(content.w, content.h, rect.width, rect.height, 1);
  modalView.zoom = next.zoom;
  modalView.panX = next.panX;
  modalView.panY = next.panY;
}

function zoomModalByStep(direction: 'in' | 'out') {
  const nextZoom = stepMermaidZoom(modalView.zoom, direction, MERMAID_MIN_ZOOM, MERMAID_MAX_ZOOM);
  const vp = modalViewportRef.value;
  if (!vp) {
    modalView.zoom = nextZoom;
    return;
  }
  const rect = vp.getBoundingClientRect();
  const next = zoomMermaidAroundPoint(modalView, nextZoom, rect.width / 2, rect.height / 2);
  modalView.zoom = next.zoom;
  modalView.panX = next.panX;
  modalView.panY = next.panY;
}

function onModalWheel(ev: WheelEvent) {
  ev.preventDefault();
  const vp = modalViewportRef.value;
  if (!vp) return;
  const rect = vp.getBoundingClientRect();
  const anchorX = ev.clientX - rect.left;
  const anchorY = ev.clientY - rect.top;

  // Trackpad pinch sets ctrlKey; regular wheel also zooms smoothly inside the dedicated diagram modal
  const sensitivity = ev.ctrlKey ? 0.008 : 0.0022;
  const clampedDelta = Math.max(-180, Math.min(180, ev.deltaY));
  const factor = Math.exp(-clampedDelta * sensitivity);
  const nextZoom = clampMermaidZoom(modalView.zoom * factor, MERMAID_MIN_ZOOM, MERMAID_MAX_ZOOM);

  const next = zoomMermaidAroundPoint(modalView, nextZoom, anchorX, anchorY);
  modalView.zoom = next.zoom;
  modalView.panX = next.panX;
  modalView.panY = next.panY;
}

function onModalPointerDown(ev: PointerEvent) {
  if (ev.button !== 0 && ev.button !== 1) return;
  ev.preventDefault();
  isPanning.value = true;
  panStartClientX = ev.clientX;
  panStartClientY = ev.clientY;
  panOriginX = modalView.panX;
  panOriginY = modalView.panY;
  (ev.currentTarget as HTMLElement | null)?.setPointerCapture?.(ev.pointerId);
}

function onModalPointerMove(ev: PointerEvent) {
  if (!isPanning.value) return;
  modalView.panX = panOriginX + (ev.clientX - panStartClientX);
  modalView.panY = panOriginY + (ev.clientY - panStartClientY);
}

function onModalPointerUp(ev: PointerEvent) {
  if (!isPanning.value) return;
  isPanning.value = false;
  (ev.currentTarget as HTMLElement | null)?.releasePointerCapture?.(ev.pointerId);
}

function onModalDoubleClick(ev: MouseEvent) {
  const vp = modalViewportRef.value;
  if (!vp) return;
  if (Math.abs(modalView.zoom - 1) > 0.15) {
    fitModalViewport();
    return;
  }
  const rect = vp.getBoundingClientRect();
  const next = zoomMermaidAroundPoint(
    modalView,
    1.6,
    ev.clientX - rect.left,
    ev.clientY - rect.top
  );
  modalView.zoom = next.zoom;
  modalView.panX = next.panX;
  modalView.panY = next.panY;
}

function openExpanded() {
  expanded.value = true;
  void nextTick(() => {
    fitModalViewport();
  });
}

function closeExpanded() {
  isPanning.value = false;
  expanded.value = false;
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
  if (!expanded.value) return;
  if (ev.key === 'Escape') {
    ev.preventDefault();
    ev.stopPropagation();
    closeExpanded();
    return;
  }
  if (ev.key === '+' || ev.key === '=') {
    ev.preventDefault();
    zoomModalByStep('in');
    return;
  }
  if (ev.key === '-' || ev.key === '_') {
    ev.preventDefault();
    zoomModalByStep('out');
    return;
  }
  if (ev.key === '0') {
    ev.preventDefault();
    fitModalViewport();
    return;
  }
  if (ev.key === '1') {
    ev.preventDefault();
    resetModalToActualSize();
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

    <div v-else class="ae-mmd-stage-wrap">
      <div
        class="ae-mmd-stage"
        :class="{ 'ae-mmd-stage--zoomed': inlineZoom !== 1 }"
        @wheel="onInlineWheel"
        @dblclick.stop="openExpanded"
      >
        <!-- eslint-disable-next-line vue/no-v-html -->
        <div
          class="ae-mmd-stage-svg"
          :class="{ 'ae-mmd-stage-svg--scaled': inlineZoom !== 1 }"
          :style="inlineCanvasStyle"
          @click="handleSvgLinkClick"
          v-html="svgHtml"
        />
      </div>

      <div
        v-if="svgHtml"
        class="ae-mmd-inline-zoom"
        :class="{ 'ae-mmd-inline-zoom--visible': inlineZoom !== 1 }"
        @mousedown.stop
        @click.stop
      >
        <button
          type="button"
          class="ae-mmd-zoom-btn mono"
          title="Zoom out inline"
          aria-label="Zoom out inline"
          :disabled="inlineZoom <= MERMAID_INLINE_MIN_ZOOM"
          @click="stepInlineZoom('out')"
        >
          −
        </button>
        <button
          type="button"
          class="ae-mmd-zoom-btn mono"
          title="Reset inline zoom"
          aria-label="Reset inline zoom"
          @click="resetInlineZoom"
        >
          {{ Math.round(inlineZoom * 100) }}%
        </button>
        <button
          type="button"
          class="ae-mmd-zoom-btn mono"
          title="Zoom in inline"
          aria-label="Zoom in inline"
          :disabled="inlineZoom >= MERMAID_INLINE_MAX_ZOOM"
          @click="stepInlineZoom('in')"
        >
          +
        </button>
      </div>
    </div>
  </div>

  <!-- Fullscreen Interactive Pan & Zoom Diagram Modal -->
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
            <span class="ae-mmd-modal-hint">Scroll to zoom · Drag to pan</span>
          </div>
          <div class="ae-mmd-actions">
            <button
              type="button"
              class="ae-mmd-btn mono"
              title="Zoom out (-)"
              aria-label="Zoom out"
              :disabled="modalView.zoom <= MERMAID_MIN_ZOOM"
              @click="zoomModalByStep('out')"
            >
              −
            </button>
            <button
              type="button"
              class="ae-mmd-btn mono"
              title="Reset to 100% (1)"
              aria-label="Reset zoom"
              @click="resetModalToActualSize"
            >
              {{ Math.round(modalView.zoom * 100) }}%
            </button>
            <button
              type="button"
              class="ae-mmd-btn mono"
              title="Zoom in (+)"
              aria-label="Zoom in"
              :disabled="modalView.zoom >= MERMAID_MAX_ZOOM"
              @click="zoomModalByStep('in')"
            >
              +
            </button>
            <button
              type="button"
              class="ae-mmd-btn"
              title="Fit diagram to window (0)"
              aria-label="Fit diagram"
              @click="fitModalViewport"
            >
              Fit
            </button>
            <button type="button" class="ae-mmd-modal-close" @click="closeExpanded">Done</button>
          </div>
        </div>
        <div
          ref="modalViewportRef"
          class="ae-mmd-modal-viewport"
          :class="{ 'ae-mmd-modal-viewport--panning': isPanning }"
          @wheel="onModalWheel"
          @pointerdown="onModalPointerDown"
          @pointermove="onModalPointerMove"
          @pointerup="onModalPointerUp"
          @pointercancel="onModalPointerUp"
          @dblclick="onModalDoubleClick"
        >
          <!-- eslint-disable-next-line vue/no-v-html -->
          <div
            ref="modalCanvasRef"
            class="ae-mmd-modal-svg"
            :style="modalSvgTransformStyle"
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

.ae-mmd-modal-hint {
  font-size: 11px;
  font-weight: 450;
  color: var(--ae-text-muted);
  margin-left: 6px;
  white-space: nowrap;
}

@media (max-width: 640px) {
  .ae-mmd-modal-hint {
    display: none;
  }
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

.ae-mmd-btn:hover:not(:disabled),
.ae-mmd-btn--active {
  background: var(--ae-bg-hover);
  color: var(--ae-text-primary);
  border-color: var(--ae-border-subtle);
}

.ae-mmd-btn:disabled {
  opacity: 0.4;
  cursor: not-allowed;
}

.ae-mmd-btn--danger:hover {
  background: var(--ae-rose-bg, rgba(244, 63, 94, 0.14));
  color: var(--ae-rose-fg, #f43f5e);
  border-color: transparent;
}

.ae-mmd-stage-wrap {
  position: relative;
  background: var(--ae-bg-canvas);
}

.ae-mmd-stage {
  padding: 16px;
  overflow: auto;
  display: flex;
  justify-content: center;
  align-items: center;
  min-height: 72px;
  max-height: 540px;
}

.ae-mmd-stage--zoomed {
  justify-content: flex-start;
  align-items: flex-start;
}

.ae-mmd-stage-svg {
  display: flex;
  justify-content: center;
  align-items: center;
  max-width: 100%;
  flex-shrink: 0;
}

.ae-mmd-stage-svg :deep(svg) {
  max-width: 100%;
  height: auto;
  display: block;
}

.ae-mmd-stage-svg--scaled {
  max-width: none;
  margin: auto;
}

.ae-mmd-stage-svg--scaled :deep(svg) {
  width: 100%;
  height: 100%;
  max-width: none;
  display: block;
}

.ae-mmd-inline-zoom {
  position: absolute;
  right: 10px;
  bottom: 10px;
  display: inline-flex;
  align-items: center;
  gap: 2px;
  padding: 2px;
  border-radius: 8px;
  border: 1px solid var(--ae-border-subtle);
  background: color-mix(in srgb, var(--ae-bg-elevated) 90%, transparent);
  backdrop-filter: blur(8px);
  -webkit-backdrop-filter: blur(8px);
  box-shadow: 0 4px 14px rgba(0, 0, 0, 0.25);
  opacity: 0;
  transition: opacity 130ms ease;
}

.ae-mmd-stage-wrap:hover .ae-mmd-inline-zoom,
.ae-mmd-inline-zoom:focus-within,
.ae-mmd-inline-zoom--visible {
  opacity: 1;
}

@media (hover: none), (pointer: coarse) {
  .ae-mmd-inline-zoom {
    opacity: 0.92;
  }
}

.ae-mmd-zoom-btn {
  height: 22px;
  min-width: 24px;
  padding: 0 6px;
  border: none;
  border-radius: 6px;
  background: transparent;
  color: var(--ae-text-secondary);
  font-size: 11px;
  font-weight: 550;
  cursor: pointer;
}

.ae-mmd-zoom-btn:hover:not(:disabled) {
  background: var(--ae-bg-hover);
  color: var(--ae-text-primary);
}

.ae-mmd-zoom-btn:disabled {
  opacity: 0.35;
  cursor: not-allowed;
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

/* Fullscreen Interactive Pan & Zoom Modal */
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
  gap: 8px;
  padding: 10px 14px;
  border-bottom: 1px solid var(--ae-border-subtle);
  background: var(--ae-bg-elevated);
  user-select: none;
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

.ae-mmd-modal-viewport {
  position: relative;
  flex: 1;
  min-height: 0;
  overflow: hidden;
  background: var(--ae-bg-canvas);
  cursor: grab;
  touch-action: none;
  user-select: none;
}

.ae-mmd-modal-viewport--panning {
  cursor: grabbing;
}

.ae-mmd-modal-svg {
  position: absolute;
  left: 0;
  top: 0;
  will-change: transform;
}

.ae-mmd-modal-svg :deep(svg) {
  width: 100%;
  height: 100%;
  max-width: none;
  display: block;
}
</style>
