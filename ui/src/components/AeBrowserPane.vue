<script setup lang="ts">
import { computed, ref, watch } from 'vue';
import type { BrowserPreviewTab } from '@/types/protocol';
import { useSettingsStore } from '@/stores/settings';
import { safeHttpUrl, safePreviewIframeUrl } from '@/utils/urlSafety';

const settings = useSettingsStore();

const props = defineProps<{
  tab: BrowserPreviewTab;
  railOpen?: boolean;
  embedded?: boolean;
}>();

const emit = defineEmits<{
  (e: 'toggle-rail'): void;
  (e: 'toggle-dock'): void;
  (e: 'navigate', url: string): void;
  (e: 'close', id: string): void;
}>();

const urlDraft = ref(props.tab.url);
const viewport = ref<'desktop' | 'tablet' | 'mobile'>(
  props.tab.viewport === 'mobile' || props.tab.viewport === 'tablet'
    ? props.tab.viewport
    : 'desktop'
);
const localReloadTick = ref(0);
const isLoading = ref(true);

watch(
  () => props.tab.url,
  (next) => {
    urlDraft.value = next;
    isLoading.value = true;
  }
);

watch(
  () => props.tab.viewport,
  (next) => {
    if (next === 'mobile' || next === 'tablet' || next === 'desktop') {
      viewport.value = next;
    }
  }
);

watch(
  () => props.tab.reload_seq,
  () => {
    isLoading.value = true;
  }
);

function safeBrowserUrl(raw: string | undefined | null): string | null {
  const currentOrigin = typeof window !== 'undefined' ? window.location.origin : null;
  return safePreviewIframeUrl(raw, currentOrigin, settings.serverUrl);
}

const safeIframeSrc = computed(() => safeBrowserUrl(props.tab.url) ?? 'about:blank');

const iframeKey = computed(
  () => `${props.tab.id}:${safeIframeSrc.value}:${props.tab.reload_seq}:${localReloadTick.value}`
);

function normalizeUserUrl(raw: string): string | null {
  const trimmed = raw.trim();
  if (!trimmed) return null;
  if (/^[a-zA-Z][a-zA-Z0-9+.-]*:/.test(trimmed)) {
    return safeBrowserUrl(trimmed);
  }
  if (/^(localhost|127\.0\.0\.1|\[::1\]|\d{1,3}(?:\.\d{1,3}){3})(:\d+)?(\/|$)/i.test(trimmed)) {
    return safeBrowserUrl(`http://${trimmed}`);
  }
  return safeBrowserUrl(`https://${trimmed}`);
}

function submitUrl() {
  const normalized = normalizeUserUrl(urlDraft.value);
  if (!normalized) return;
  urlDraft.value = normalized;
  if (normalized === props.tab.url) {
    reloadFrame();
  } else {
    isLoading.value = true;
    emit('navigate', normalized);
  }
}

function reloadFrame() {
  isLoading.value = true;
  localReloadTick.value += 1;
}

function openExternal() {
  const safe = safeHttpUrl(props.tab.url);
  if (!safe) return;
  try {
    window.open(safe, '_blank', 'noopener,noreferrer');
  } catch {
    // ignore
  }
}
</script>

<template>
  <div class="browser-pane">
    <!-- Compact Desktop Browser Chrome -->
    <header class="browser-bar" :class="{ 'browser-bar--embedded': embedded }">
      <div class="browser-bar__left">
        <button
          v-if="!embedded"
          type="button"
          class="browser-icon-btn stage-desktop-only"
          :title="railOpen ? 'Hide sidebar (Ctrl+\\)' : 'Show sidebar (Ctrl+\\)'"
          aria-label="Toggle sidebar"
          @click="emit('toggle-rail')"
        >
          <svg viewBox="0 0 16 16" width="14" height="14" fill="none" aria-hidden="true">
            <rect x="2" y="2.5" width="12" height="11" rx="1.6" stroke="currentColor" stroke-width="1.35" />
            <path d="M6 2.5v11" stroke="currentColor" stroke-width="1.35" />
          </svg>
        </button>

        <button
          type="button"
          class="browser-icon-btn"
          title="Reload preview"
          aria-label="Reload preview"
          @click="reloadFrame"
        >
          <svg
            viewBox="0 0 16 16"
            width="13"
            height="13"
            fill="none"
            :class="{ 'browser-spin': isLoading }"
            aria-hidden="true"
          >
            <path
              d="M13.5 8A5.5 5.5 0 1 1 11.9 4.1M13.5 3.5V6.5H10.5"
              stroke="currentColor"
              stroke-width="1.5"
              stroke-linecap="round"
              stroke-linejoin="round"
            />
          </svg>
        </button>
      </div>

      <form class="browser-url-form" @submit.prevent="submitUrl">
        <svg class="browser-url-icon" viewBox="0 0 16 16" width="13" height="13" fill="none" aria-hidden="true">
          <circle cx="8" cy="8" r="5.75" stroke="currentColor" stroke-width="1.35" />
          <path d="M2.6 8h10.8M8 2.25c1.6 1.55 2.4 3.5 2.4 5.75s-.8 4.2-2.4 5.75M8 2.25C6.4 3.8 5.6 5.75 5.6 8s.8 4.2 2.4 5.75" stroke="currentColor" stroke-width="1.2" />
        </svg>
        <input
          v-model="urlDraft"
          type="text"
          class="browser-url-input mono"
          placeholder="http://localhost:5173"
          aria-label="Preview URL"
          spellcheck="false"
        />
      </form>

      <div class="browser-bar__right">
        <div class="ae-segmented browser-vp-seg" role="group" aria-label="Preview viewport size">
          <button
            type="button"
            class="ae-segmented__btn"
            :class="{ 'ae-segmented__btn--active': viewport === 'desktop' }"
            title="Desktop full width"
            @click="viewport = 'desktop'"
          >
            Desktop
          </button>
          <button
            type="button"
            class="ae-segmented__btn"
            :class="{ 'ae-segmented__btn--active': viewport === 'tablet' }"
            title="Tablet width (768px)"
            @click="viewport = 'tablet'"
          >
            Tablet
          </button>
          <button
            type="button"
            class="ae-segmented__btn"
            :class="{ 'ae-segmented__btn--active': viewport === 'mobile' }"
            title="Mobile width (390px)"
            @click="viewport = 'mobile'"
          >
            Mobile
          </button>
        </div>

        <button
          v-if="!embedded"
          type="button"
          class="browser-icon-btn"
          title="Dock side-by-side next to session"
          aria-label="Dock side-by-side next to session"
          @click="emit('toggle-dock')"
        >
          <svg viewBox="0 0 16 16" width="13" height="13" fill="none" aria-hidden="true">
            <rect x="2" y="2.5" width="12" height="11" rx="1.6" stroke="currentColor" stroke-width="1.35" />
            <path d="M9.5 2.5v11" stroke="currentColor" stroke-width="1.35" />
          </svg>
        </button>

        <button
          type="button"
          class="browser-icon-btn"
          title="Open in external browser"
          aria-label="Open in external browser"
          @click="openExternal"
        >
          <svg viewBox="0 0 16 16" width="13" height="13" fill="none" aria-hidden="true">
            <path d="M9.5 2.75h3.75V6.5M13.25 2.75 7.5 8.5M12.25 9.25v3a1 1 0 0 1-1 1h-7.5a1 1 0 0 1-1-1v-7.5a1 1 0 0 1 1-1h3" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round" />
          </svg>
        </button>

        <button
          v-if="!embedded"
          type="button"
          class="browser-icon-btn browser-icon-btn--close"
          title="Close browser tab"
          aria-label="Close browser tab"
          @click="emit('close', tab.id)"
        >
          <svg viewBox="0 0 14 14" width="13" height="13" fill="none" aria-hidden="true">
            <path d="M3.5 3.5L10.5 10.5M10.5 3.5L3.5 10.5" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" />
          </svg>
        </button>
      </div>
    </header>

    <!-- Subtle loading bar -->
    <div v-if="isLoading" class="browser-loading-bar" aria-hidden="true" />

    <!--
      Live Browser Viewport.

      `allow-same-origin` is required, not optional: without it the framed document gets an
      opaque ("null") origin, and because ES module scripts are always fetched in CORS mode,
      every `<script type="module">` is blocked with "No 'Access-Control-Allow-Origin' header"
      — which renders any Vite/webpack dev server as a blank white page. It is safe here
      because `safePreviewIframeUrl` guarantees the target is cross-origin (it rejects the
      current origin, the active server origin, and the daemon's loopback ports), so the frame
      can never reach the embedder's DOM, storage, or tokens.
    -->
    <div class="browser-canvas" :class="`browser-canvas--${viewport}`">
      <div class="browser-frame-wrap" :class="`browser-frame-wrap--${viewport}`">
        <iframe
          :key="iframeKey"
          :src="safeIframeSrc"
          class="browser-iframe"
          :title="tab.title || safeIframeSrc"
          sandbox="allow-scripts allow-same-origin allow-forms allow-popups"
          allow="fullscreen; autoplay"
          referrerpolicy="no-referrer"
          @load="isLoading = false"
        />
      </div>
    </div>
  </div>
</template>

<style scoped>
.browser-pane {
  display: flex;
  flex-direction: column;
  flex: 1 1 auto;
  min-width: 0;
  min-height: 0;
  background: var(--ae-bg-canvas);
  position: relative;
}

.browser-bar {
  display: flex;
  align-items: center;
  gap: 8px;
  height: 44px;
  padding: 0 10px;
  border-bottom: 1px solid var(--ae-border-subtle);
  background: var(--ae-bg-surface);
  flex-shrink: 0;
}

.browser-bar--embedded {
  height: 38px;
  gap: 6px;
  padding: 0 8px;
  background: var(--ae-bg-canvas);
}

.browser-bar--embedded .browser-vp-seg :deep(.ae-segmented__btn) {
  padding: 2px 6px;
  font-size: 10.5px;
}

.browser-bar__left,
.browser-bar__right {
  display: flex;
  align-items: center;
  gap: 4px;
  flex-shrink: 0;
}

.browser-icon-btn {
  width: 28px;
  height: 28px;
  border-radius: 6px;
  border: 1px solid transparent;
  background: transparent;
  color: var(--ae-text-secondary);
  display: inline-flex;
  align-items: center;
  justify-content: center;
  cursor: pointer;
  transition: background 120ms ease, color 120ms ease, border-color 120ms ease;
}

.browser-icon-btn:hover {
  background: var(--ae-bg-hover);
  color: var(--ae-text-primary);
}

.browser-icon-btn--close:hover {
  background: var(--ae-rose-bg);
  color: var(--ae-rose-fg);
}

.browser-url-form {
  flex: 1 1 auto;
  min-width: 0;
  display: flex;
  align-items: center;
  gap: 7px;
  height: 28px;
  padding: 0 10px;
  border-radius: 7px;
  background: var(--ae-bg-sunken);
  border: 1px solid var(--ae-border-subtle);
  transition: border-color 140ms ease;
}

.browser-url-form:focus-within {
  border-color: var(--ae-border-focus);
}

.browser-url-icon {
  color: var(--ae-accent-primary);
  flex-shrink: 0;
}

.browser-url-input {
  flex: 1 1 auto;
  min-width: 0;
  border: none;
  background: transparent;
  color: var(--ae-text-primary);
  font-size: 12px;
  outline: none;
}

.browser-vp-seg {
  margin-right: 4px;
}

@keyframes browserSpin {
  to {
    transform: rotate(360deg);
  }
}

.browser-spin {
  animation: browserSpin 0.8s linear infinite;
}

.browser-loading-bar {
  position: absolute;
  top: 43px;
  left: 0;
  right: 0;
  height: 2px;
  background: linear-gradient(90deg, transparent, var(--ae-accent-primary), transparent);
  background-size: 200% 100%;
  animation: browserShimmer 1.1s ease-in-out infinite;
  z-index: 5;
  pointer-events: none;
}

@keyframes browserShimmer {
  0% {
    background-position: 100% 0;
  }
  100% {
    background-position: -100% 0;
  }
}

.browser-canvas {
  flex: 1 1 auto;
  min-height: 0;
  min-width: 0;
  display: flex;
  justify-content: center;
  overflow: auto;
  background: var(--ae-bg-canvas);
}

.browser-canvas--tablet,
.browser-canvas--mobile {
  padding: 16px;
  background: var(--ae-bg-sunken);
}

.browser-frame-wrap {
  width: 100%;
  height: 100%;
  display: flex;
  flex-direction: column;
  background: #ffffff;
}

.browser-frame-wrap--tablet {
  width: 768px;
  max-width: 100%;
  border-radius: 12px;
  overflow: hidden;
  border: 1px solid var(--ae-border-default);
  box-shadow: var(--ae-shadow-popover);
}

.browser-frame-wrap--mobile {
  width: 390px;
  max-width: 100%;
  border-radius: 16px;
  overflow: hidden;
  border: 1px solid var(--ae-border-default);
  box-shadow: var(--ae-shadow-popover);
}

.browser-iframe {
  width: 100%;
  height: 100%;
  flex: 1 1 auto;
  border: none;
  background: #ffffff;
}
</style>
