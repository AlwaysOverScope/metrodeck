<script setup lang="ts">
import { computed, onUnmounted, ref, watch } from 'vue';
import { useSettingsStore } from '@/stores/settings';
import { renderMermaidToSvg } from '@/utils/mermaidRenderer';

const props = defineProps<{
  code: string;
}>();

const RENDER_DEBOUNCE_MS = 150;

const settings = useSettingsStore();
const svgHtml = ref('');
const errorMsg = ref<string | null>(null);
let ticket = 0;
let debounceTimer: ReturnType<typeof setTimeout> | null = null;
let hasRenderedOnce = false;

const themeMode = computed<'dark' | 'light'>(() =>
  settings.theme === 'light' ? 'light' : 'dark'
);

async function refresh() {
  const myTicket = ++ticket;
  const trimmed = (props.code || '').trim();
  if (!trimmed) {
    svgHtml.value = '';
    errorMsg.value = 'Double-click to write Mermaid syntax';
    return;
  }
  const res = await renderMermaidToSvg(trimmed, themeMode.value);
  if (myTicket !== ticket) return;
  if (res.ok) {
    svgHtml.value = res.svg;
    errorMsg.value = null;
  } else {
    errorMsg.value = res.error;
  }
}

watch(
  [() => props.code, themeMode],
  () => {
    if (debounceTimer) {
      clearTimeout(debounceTimer);
      debounceTimer = null;
    }
    if (!hasRenderedOnce) {
      hasRenderedOnce = true;
      void refresh();
      return;
    }
    debounceTimer = setTimeout(() => {
      debounceTimer = null;
      void refresh();
    }, RENDER_DEBOUNCE_MS);
  },
  { immediate: true }
);

onUnmounted(() => {
  if (debounceTimer) {
    clearTimeout(debounceTimer);
    debounceTimer = null;
  }
});
</script>

<template>
  <div class="mmd-node-body">
    <div v-if="errorMsg" class="mmd-node-err mono">{{ errorMsg }}</div>
    <!-- eslint-disable-next-line vue/no-v-html -->
    <div v-else-if="svgHtml" class="mmd-node-svg" v-html="svgHtml" />
    <div v-else class="mmd-node-loading">Rendering…</div>
  </div>
</template>

<style scoped>
.mmd-node-body {
  flex: 1;
  min-height: 0;
  width: 100%;
  height: 100%;
  padding: 10px 12px;
  display: flex;
  align-items: center;
  justify-content: center;
  overflow: hidden;
  pointer-events: none;
}

.mmd-node-svg {
  width: 100%;
  height: 100%;
  display: flex;
  align-items: center;
  justify-content: center;
}

.mmd-node-svg :deep(svg) {
  max-width: 100%;
  max-height: 100%;
  width: auto;
  height: auto;
  display: block;
}

.mmd-node-err {
  font-size: 11px;
  line-height: 1.4;
  color: var(--ae-rose-fg, #f43f5e);
  text-align: center;
  padding: 4px 8px;
  overflow: hidden;
  text-overflow: ellipsis;
}

.mmd-node-loading {
  font-size: 11.5px;
  color: var(--ae-text-muted);
}
</style>
