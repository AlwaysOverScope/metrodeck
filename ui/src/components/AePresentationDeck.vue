<script setup lang="ts">
import { computed, onMounted, onUnmounted, ref, watch } from 'vue';
import {
  analyzeSlideGuardrails,
  buildHtmlSlideSrcdoc,
  createSlideFromLayout,
  formatHtmlSnippet,
  getThemeTokens,
  makeSlideId,
  parsePresentationDeck,
  PRESENTATION_THEME_LIST,
  sanitizeSlideBackground,
  sanitizeSlideColor,
  serializePresentationDeck,
  SLIDE_LAYOUT_OPTIONS,
  stripHtmlToPlainText,
  summarizeDeckForAgent,
  type PresentationDeck,
  type PresentationSlide,
  type PresentationThemeId,
  type SlideLayout,
} from '@/utils/presentationDeck';
import {
  exportPresentationToHtml,
  exportPresentationToPdf,
  exportPresentationToPptx,
  type DeckExportResult,
} from '@/utils/presentationExport';
import {
  createHistoryStack,
  recordHistoryEdit,
  redoHistory,
  undoHistory,
  type HistoryStackState,
} from '@/utils/historyStack';

const props = withDefaults(
  defineProps<{
    modelValue: string;
    deckTitle?: string;
    controlledHistory?: boolean;
    canUndo?: boolean;
    canRedo?: boolean;
  }>(),
  {
    deckTitle: 'Presentation',
    controlledHistory: false,
    canUndo: false,
    canRedo: false,
  }
);

const emit = defineEmits<{
  (e: 'update:modelValue', value: string): void;
  (e: 'undo'): void;
  (e: 'redo'): void;
  (e: 'exported', payload: { format: 'PPTX' | 'PDF' | 'HTML'; result: DeckExportResult }): void;
  (
    e: 'dispatch-selection',
    payload: {
      excerpt: string;
      mode?: 'modal' | 'quick-send' | 'quick-note';
    }
  ): void;
}>();

const deck = ref<PresentationDeck>(parsePresentationDeck(props.modelValue, props.deckTitle));
let lastEmittedJson = props.modelValue;
const localHistory = ref<HistoryStackState>(createHistoryStack(props.modelValue));
let emitTimer: ReturnType<typeof setTimeout> | null = null;

const activeSlideIdx = ref(0);
const htmlPaneMode = ref<'preview' | 'split' | 'code'>('preview');
const htmlCodeTab = ref<'html' | 'css' | 'js' | 'deckCss'>('html');
const notesOpen = ref(false);
const safeFrameGuide = ref(false);
const addLayoutMenuOpen = ref(false);
const exportMenuOpen = ref(false);
const exportingFormat = ref<'PPTX' | 'PDF' | 'HTML' | null>(null);
const previewIframeRef = ref<HTMLIFrameElement | null>(null);
const slideFitMetrics = ref<{
  slideId: string;
  naturalW: number;
  naturalH: number;
  contentScale: number;
  overflowed: boolean;
} | null>(null);

// Fullscreen Presenter Mode
const presenting = ref(false);
const presenterNotesOpen = ref(false);

const effectiveCanUndo = computed(() =>
  props.controlledHistory ? props.canUndo : localHistory.value.past.length > 0
);
const effectiveCanRedo = computed(() =>
  props.controlledHistory ? props.canRedo : localHistory.value.future.length > 0
);

const activeTheme = computed(() => getThemeTokens(deck.value.theme));
const activeSlide = computed<PresentationSlide>(() => {
  const slides = deck.value.slides;
  const idx = Math.max(0, Math.min(slides.length - 1, activeSlideIdx.value));
  return slides[idx] ?? createSlideFromLayout('title', 1);
});

const isActiveHtmlSlide = computed(
  () => activeSlide.value.kind === 'html' || activeSlide.value.layout === 'html'
);

const activeHtmlSrcdoc = computed(() => {
  if (!isActiveHtmlSlide.value) return '';
  return buildHtmlSlideSrcdoc(activeSlide.value, deck.value);
});

const activeGuardrailIssues = computed(() =>
  analyzeSlideGuardrails(activeSlide.value, deck.value)
);

const activeAutofitSummary = computed(() => {
  const m = slideFitMetrics.value;
  if (!isActiveHtmlSlide.value || !m || !m.overflowed || m.slideId !== activeSlide.value.id) {
    return null;
  }
  const pct = Math.max(10, Math.min(99, Math.round(m.contentScale * 100)));
  return {
    pct,
    naturalW: m.naturalW,
    naturalH: m.naturalH,
  };
});

watch(
  () => activeSlide.value.id,
  () => {
    slideFitMetrics.value = null;
  }
);

const slideCanvasStyle = computed(() => {
  const s = activeSlide.value;
  const t = activeTheme.value;
  return {
    '--deck-bg': t.bg,
    '--deck-surface': t.surface,
    '--deck-border': t.border,
    '--deck-text': t.text,
    '--deck-muted': t.muted,
    '--deck-accent': sanitizeSlideColor(s.accent) ?? t.accent,
    '--deck-accent-soft': t.accentSoft,
    '--deck-code-bg': t.codeBg,
    background: sanitizeSlideBackground(s.background) ?? t.bgGradient,
    color: t.text,
  };
});

watch(
  () => props.modelValue,
  (nextVal) => {
    if (nextVal === lastEmittedJson) return;
    lastEmittedJson = nextVal;
    const parsed = parsePresentationDeck(nextVal, props.deckTitle);
    deck.value = parsed;
    if (!props.controlledHistory) {
      localHistory.value = createHistoryStack(nextVal);
    }
    if (activeSlideIdx.value >= parsed.slides.length) {
      activeSlideIdx.value = Math.max(0, parsed.slides.length - 1);
    }
  }
);

function flushEmit(opts?: { coalesce?: boolean }) {
  if (emitTimer) {
    clearTimeout(emitTimer);
    emitTimer = null;
  }
  const serialized = serializePresentationDeck(deck.value);
  if (serialized === lastEmittedJson) return;
  if (!props.controlledHistory) {
    localHistory.value = recordHistoryEdit(localHistory.value, serialized, {
      coalesceMs: opts?.coalesce ? 1000 : 0,
    });
  }
  lastEmittedJson = serialized;
  emit('update:modelValue', serialized);
}

function scheduleEmit() {
  if (emitTimer) clearTimeout(emitTimer);
  emitTimer = setTimeout(() => {
    emitTimer = null;
    flushEmit({ coalesce: true });
  }, 240);
}

function triggerUndo() {
  if (emitTimer) flushEmit();
  if (props.controlledHistory) {
    emit('undo');
    return;
  }
  const res = undoHistory(localHistory.value);
  if (!res) return;
  localHistory.value = res.stack;
  lastEmittedJson = res.value;
  deck.value = parsePresentationDeck(res.value, props.deckTitle);
  activeSlideIdx.value = Math.min(activeSlideIdx.value, Math.max(0, deck.value.slides.length - 1));
  emit('update:modelValue', res.value);
}

function triggerRedo() {
  if (emitTimer) flushEmit();
  if (props.controlledHistory) {
    emit('redo');
    return;
  }
  const res = redoHistory(localHistory.value);
  if (!res) return;
  localHistory.value = res.stack;
  lastEmittedJson = res.value;
  deck.value = parsePresentationDeck(res.value, props.deckTitle);
  activeSlideIdx.value = Math.min(activeSlideIdx.value, Math.max(0, deck.value.slides.length - 1));
  emit('update:modelValue', res.value);
}

function selectSlide(idx: number) {
  if (idx < 0 || idx >= deck.value.slides.length) return;
  activeSlideIdx.value = idx;
}

function addSlide(layout?: SlideLayout) {
  addLayoutMenuOpen.value = false;
  const chosenLayout: SlideLayout =
    layout ?? (deck.value.mode === 'html' ? 'html' : 'bullets');
  const nextSlide = createSlideFromLayout(chosenLayout, deck.value.slides.length + 1);
  const insertAt = Math.min(deck.value.slides.length, activeSlideIdx.value + 1);
  deck.value.slides.splice(insertAt, 0, nextSlide);
  activeSlideIdx.value = insertAt;
  flushEmit();
}

function duplicateSlide(idx: number) {
  const src = deck.value.slides[idx];
  if (!src) return;
  const clone: PresentationSlide = JSON.parse(JSON.stringify(src));
  clone.id = makeSlideId('slide');
  deck.value.slides.splice(idx + 1, 0, clone);
  activeSlideIdx.value = idx + 1;
  flushEmit();
}

function deleteSlide(idx: number) {
  if (deck.value.slides.length <= 1) return;
  deck.value.slides.splice(idx, 1);
  if (activeSlideIdx.value >= deck.value.slides.length) {
    activeSlideIdx.value = deck.value.slides.length - 1;
  }
  flushEmit();
}

function moveSlide(idx: number, delta: -1 | 1) {
  const target = idx + delta;
  if (target < 0 || target >= deck.value.slides.length) return;
  const [moved] = deck.value.slides.splice(idx, 1);
  deck.value.slides.splice(target, 0, moved);
  if (activeSlideIdx.value === idx) {
    activeSlideIdx.value = target;
  } else if (activeSlideIdx.value === target) {
    activeSlideIdx.value = idx;
  }
  flushEmit();
}

function setTheme(themeId: PresentationThemeId) {
  deck.value.theme = themeId;
  flushEmit();
}

function setSlideLayout(layout: SlideLayout) {
  const s = activeSlide.value;
  if (layout === 'html') {
    s.kind = 'html';
    s.layout = 'html';
    if (!s.html || !s.html.trim()) {
      const starter = createSlideFromLayout('html', activeSlideIdx.value + 1);
      s.html = starter.html;
      s.css = starter.css;
    }
  } else {
    s.kind = 'slide';
    s.layout = layout;
    if (layout === 'bullets' && (!s.bullets || s.bullets.length === 0)) {
      s.bullets = ['First key point', 'Second key point'];
    }
    if (layout === 'two_column') {
      if (!s.leftTitle) s.leftTitle = 'Left Column';
      if (!s.leftBullets?.length) s.leftBullets = ['Point A', 'Point B'];
      if (!s.rightTitle) s.rightTitle = 'Right Column';
      if (!s.rightBullets?.length) s.rightBullets = ['Point C', 'Point D'];
    }
    if (layout === 'metrics' && (!s.metrics || s.metrics.length === 0)) {
      s.metrics = [
        { value: '99.9%', label: 'Metric One', detail: 'Context' },
        { value: '2.5x', label: 'Metric Two', detail: 'Context' },
      ];
    }
    if (layout === 'code' && !s.code) {
      s.codeLanguage = s.codeLanguage || 'ts';
      s.code = '// Add code snippet here';
    }
    if (layout === 'quote' && !s.quote) {
      s.quote = 'Insert memorable pull-quote here.';
      s.quoteAuthor = s.quoteAuthor || 'Attribution';
    }
    if (layout === 'blank' && !s.body) {
      s.body = 'Write slide content here.';
    }
  }
  flushEmit();
}

// Bullet & Metric List Mutations
function addBullet(listKey: 'bullets' | 'leftBullets' | 'rightBullets') {
  const s = activeSlide.value;
  if (!Array.isArray(s[listKey])) {
    s[listKey] = [];
  }
  s[listKey]!.push('');
  flushEmit();
}

function updateBullet(listKey: 'bullets' | 'leftBullets' | 'rightBullets', idx: number, value: string) {
  const s = activeSlide.value;
  if (!Array.isArray(s[listKey])) s[listKey] = [];
  s[listKey]![idx] = value;
  scheduleEmit();
}

function removeBullet(listKey: 'bullets' | 'leftBullets' | 'rightBullets', idx: number) {
  const s = activeSlide.value;
  if (!Array.isArray(s[listKey]) || s[listKey]!.length <= 1) return;
  s[listKey]!.splice(idx, 1);
  flushEmit();
}

function addMetric() {
  const s = activeSlide.value;
  if (!Array.isArray(s.metrics)) s.metrics = [];
  if (s.metrics.length >= 4) return;
  s.metrics.push({ value: '0', label: 'New Metric', detail: '' });
  flushEmit();
}

function removeMetric(idx: number) {
  const s = activeSlide.value;
  if (!Array.isArray(s.metrics) || s.metrics.length <= 1) return;
  s.metrics.splice(idx, 1);
  flushEmit();
}

function slideThumbnailSummary(slide: PresentationSlide): string {
  if (slide.kind === 'html' || slide.layout === 'html') {
    const lines = stripHtmlToPlainText(slide.html);
    const titleNorm = (slide.title || '').trim().toLowerCase();
    const firstDistinct = lines.find((ln) => ln.trim().toLowerCase() !== titleNorm);
    return firstDistinct || lines[0] || 'Custom HTML';
  }
  if (slide.subtitle) return slide.subtitle;
  if (slide.bullets?.[0]) return slide.bullets[0];
  if (slide.quote) return slide.quote;
  if (slide.metrics?.[0]) return `${slide.metrics[0].value} ${slide.metrics[0].label}`;
  if (slide.body) return slide.body;
  return slide.layout;
}

function formatActiveSlideHtml() {
  if (!isActiveHtmlSlide.value) return;
  const formatted = formatHtmlSnippet(activeSlide.value.html ?? '');
  if (formatted && formatted !== activeSlide.value.html) {
    activeSlide.value.html = formatted;
    flushEmit();
  }
}

function onIframeMessage(ev: MessageEvent) {
  const data = ev.data as {
    type?: unknown;
    slideId?: unknown;
    naturalW?: unknown;
    naturalH?: unknown;
    contentScale?: unknown;
    overflowed?: unknown;
  } | null;
  if (!data || data.type !== 'metrodeck-slide-metrics') return;
  if (previewIframeRef.value && ev.source !== previewIframeRef.value.contentWindow) return;
  if (typeof data.slideId !== 'string' || data.slideId !== activeSlide.value.id) return;
  slideFitMetrics.value = {
    slideId: data.slideId,
    naturalW: typeof data.naturalW === 'number' ? data.naturalW : 1280,
    naturalH: typeof data.naturalH === 'number' ? data.naturalH : 720,
    contentScale: typeof data.contentScale === 'number' ? data.contentScale : 1,
    overflowed: Boolean(data.overflowed),
  };
}

// Presenter Controls
function openPresenter() {
  addLayoutMenuOpen.value = false;
  exportMenuOpen.value = false;
  presenting.value = true;
}

function closePresenter() {
  presenting.value = false;
  presenterNotesOpen.value = false;
}

function stepSlide(delta: number) {
  const next = Math.max(0, Math.min(deck.value.slides.length - 1, activeSlideIdx.value + delta));
  activeSlideIdx.value = next;
}

function onWindowKeydown(e: KeyboardEvent) {
  const target = e.target as HTMLElement | null;
  const typing = Boolean(
    target && (target.tagName === 'INPUT' || target.tagName === 'TEXTAREA' || target.isContentEditable)
  );

  if (presenting.value) {
    if (e.key === 'Escape') {
      e.preventDefault();
      closePresenter();
    } else if (e.key === 'ArrowRight' || e.key === ' ' || e.key === 'PageDown') {
      e.preventDefault();
      stepSlide(1);
    } else if (e.key === 'ArrowLeft' || e.key === 'PageUp') {
      e.preventDefault();
      stepSlide(-1);
    } else if (e.key === 'Home') {
      e.preventDefault();
      activeSlideIdx.value = 0;
    } else if (e.key === 'End') {
      e.preventDefault();
      activeSlideIdx.value = Math.max(0, deck.value.slides.length - 1);
    } else if (e.key.toLowerCase() === 'n') {
      e.preventDefault();
      presenterNotesOpen.value = !presenterNotesOpen.value;
    }
    return;
  }

  if (e.key === 'F5' && !e.ctrlKey && !e.metaKey) {
    e.preventDefault();
    openPresenter();
    return;
  }

  if (!typing && (e.ctrlKey || e.metaKey) && e.key.toLowerCase() === 'z') {
    e.preventDefault();
    if (e.shiftKey) triggerRedo();
    else triggerUndo();
  }
}

function onDocClick(ev: MouseEvent) {
  const target = ev.target as HTMLElement | null;
  if (!target?.closest('.deck-dropdown-wrap')) {
    addLayoutMenuOpen.value = false;
    exportMenuOpen.value = false;
  }
}

onMounted(() => {
  window.addEventListener('keydown', onWindowKeydown);
  window.addEventListener('message', onIframeMessage);
  document.addEventListener('mousedown', onDocClick);
});

onUnmounted(() => {
  if (emitTimer) flushEmit();
  window.removeEventListener('keydown', onWindowKeydown);
  window.removeEventListener('message', onIframeMessage);
  document.removeEventListener('mousedown', onDocClick);
});

// Exports
async function exportToPptx(): Promise<DeckExportResult | null> {
  exportMenuOpen.value = false;
  if (exportingFormat.value) return null;
  exportingFormat.value = 'PPTX';
  try {
    const result = await exportPresentationToPptx(deck.value, { filename: props.deckTitle || deck.value.title });
    emit('exported', { format: 'PPTX', result });
    return result;
  } finally {
    exportingFormat.value = null;
  }
}

async function exportToPdf(): Promise<DeckExportResult | null> {
  exportMenuOpen.value = false;
  if (exportingFormat.value) return null;
  exportingFormat.value = 'PDF';
  try {
    const result = await exportPresentationToPdf(deck.value, { filename: props.deckTitle || deck.value.title });
    emit('exported', { format: 'PDF', result });
    return result;
  } finally {
    exportingFormat.value = null;
  }
}

async function exportToHtml(): Promise<DeckExportResult | null> {
  exportMenuOpen.value = false;
  if (exportingFormat.value) return null;
  exportingFormat.value = 'HTML';
  try {
    const result = await exportPresentationToHtml(deck.value, { filename: props.deckTitle || deck.value.title });
    emit('exported', { format: 'HTML', result });
    return result;
  } finally {
    exportingFormat.value = null;
  }
}

function dispatchActiveSlideToAgent() {
  emit('dispatch-selection', {
    excerpt: summarizeDeckForAgent(deck.value, activeSlideIdx.value),
    mode: 'modal',
  });
}

function dispatchTightenSlideToAgent() {
  const details: string[] = [];
  if (activeAutofitSummary.value) {
    details.push(
      `Rendered content measured ${activeAutofitSummary.value.naturalW}×${activeAutofitSummary.value.naturalH}px (auto-scaled to ${activeAutofitSummary.value.pct}% to avoid clipping).`
    );
  }
  for (const issue of activeGuardrailIssues.value) {
    details.push(`- ${issue.message}`);
  }
  const base = summarizeDeckForAgent(deck.value, activeSlideIdx.value);
  emit('dispatch-selection', {
    excerpt: `${base}\n\nLayout guardrails triggered for 1280×720:\n${details.join('\n')}\nPlease tighten or split this slide across multiple slides so it fits comfortably inside 1280×720 with 48px safe margins.`,
    mode: 'modal',
  });
}

defineExpose({
  exportToPptx,
  exportToPdf,
  exportToHtml,
  openPresenter,
});
</script>

<template>
  <div class="ae-deck" data-testid="presentation-deck-root">
    <!-- Top Authoring Toolbar -->
    <header class="deck-toolbar">
      <div class="deck-tb-left">
        <span class="deck-mode-pill" :class="{ 'is-html': isActiveHtmlSlide }">
          {{ isActiveHtmlSlide ? 'HTML Slide' : 'Slide Builder' }}
        </span>

        <!-- Layout Switcher -->
        <label class="deck-select-wrap" title="Slide layout">
          <span class="deck-select-lbl">Layout</span>
          <select
            class="deck-select"
            data-testid="deck-layout-select"
            :value="activeSlide.layout"
            @change="setSlideLayout(($event.target as HTMLSelectElement).value as SlideLayout)"
          >
            <option v-for="opt in SLIDE_LAYOUT_OPTIONS" :key="opt.id" :value="opt.id">
              {{ opt.label }}
            </option>
          </select>
        </label>

        <!-- Theme Picker -->
        <label class="deck-select-wrap" title="Deck theme">
          <span class="deck-theme-dot" :style="{ background: activeTheme.accent }" />
          <select
            class="deck-select"
            data-testid="deck-theme-select"
            :value="deck.theme"
            @change="setTheme(($event.target as HTMLSelectElement).value as PresentationThemeId)"
          >
            <option v-for="t in PRESENTATION_THEME_LIST" :key="t.id" :value="t.id">
              {{ t.label }}
            </option>
          </select>
        </label>

        <!-- HTML Preview / Split / Code Toggle -->
        <div v-if="isActiveHtmlSlide" class="deck-seg" role="group" aria-label="HTML Slide View Mode">
          <button
            type="button"
            class="deck-seg-btn"
            :class="{ 'is-active': htmlPaneMode === 'preview' }"
            data-testid="deck-mode-preview-btn"
            @click="htmlPaneMode = 'preview'"
          >
            Preview
          </button>
          <button
            type="button"
            class="deck-seg-btn"
            :class="{ 'is-active': htmlPaneMode === 'split' }"
            data-testid="deck-mode-split-btn"
            @click="htmlPaneMode = 'split'"
          >
            Split
          </button>
          <button
            type="button"
            class="deck-seg-btn"
            :class="{ 'is-active': htmlPaneMode === 'code' }"
            data-testid="deck-mode-code-btn"
            @click="htmlPaneMode = 'code'"
          >
            Code
          </button>
        </div>

        <!-- 1280x720 Auto-Fit / Guardrail Indicator -->
        <button
          v-if="activeAutofitSummary"
          type="button"
          class="deck-guardrail-pill"
          data-testid="deck-autofit-badge"
          :title="`Slide content measured ${activeAutofitSummary.naturalW}×${activeAutofitSummary.naturalH}px and was auto-scaled to ${activeAutofitSummary.pct}% to fit 1280×720 without clipping. Click to ask an agent to split or tighten this slide.`"
          @click="dispatchTightenSlideToAgent"
        >
          <svg viewBox="0 0 16 16" width="12" height="12" fill="none" aria-hidden="true">
            <path d="M8 2.2L14 13H2L8 2.2Z" stroke="currentColor" stroke-width="1.35" stroke-linejoin="round" />
            <path d="M8 6.2V9.3M8 11.2H8.01" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" />
          </svg>
          <span>Auto-fit {{ activeAutofitSummary.pct }}%</span>
        </button>
        <button
          v-else-if="activeGuardrailIssues.some((i) => i.severity === 'warn')"
          type="button"
          class="deck-guardrail-pill"
          data-testid="deck-guardrail-pill"
          :title="activeGuardrailIssues.map((i) => i.message).join(' ')"
          @click="dispatchTightenSlideToAgent"
        >
          <svg viewBox="0 0 16 16" width="12" height="12" fill="none" aria-hidden="true">
            <path d="M8 2.2L14 13H2L8 2.2Z" stroke="currentColor" stroke-width="1.35" stroke-linejoin="round" />
            <path d="M8 6.2V9.3M8 11.2H8.01" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" />
          </svg>
          <span>Dense slide · Tighten</span>
        </button>
      </div>

      <div class="deck-tb-right">
        <button
          type="button"
          class="deck-btn deck-btn--icon"
          :class="{ 'is-active': safeFrameGuide }"
          data-testid="deck-safeframe-btn"
          title="Toggle 1280×720 safe-margin guide (48px inset)"
          aria-label="Toggle safe frame guide"
          @click="safeFrameGuide = !safeFrameGuide"
        >
          <svg viewBox="0 0 16 16" width="14" height="14" fill="none" aria-hidden="true">
            <rect x="2" y="3" width="12" height="10" rx="1.4" stroke="currentColor" stroke-width="1.3" />
            <rect x="4.2" y="5.1" width="7.6" height="5.8" rx="0.6" stroke="currentColor" stroke-width="1.15" stroke-dasharray="2 1.6" />
          </svg>
        </button>
        <button
          type="button"
          class="deck-btn deck-btn--icon"
          title="Undo (Ctrl+Z)"
          aria-label="Undo"
          :disabled="!effectiveCanUndo"
          @click="triggerUndo"
        >
          <svg viewBox="0 0 16 16" width="14" height="14" fill="none" aria-hidden="true">
            <path d="M5.5 4.5L2.5 7.5L5.5 10.5M3 7.5H10C12 7.5 13.5 9 13.5 11C13.5 12 13 12.8 12.2 13.2" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round" />
          </svg>
        </button>
        <button
          type="button"
          class="deck-btn deck-btn--icon"
          title="Redo (Ctrl+Shift+Z)"
          aria-label="Redo"
          :disabled="!effectiveCanRedo"
          @click="triggerRedo"
        >
          <svg viewBox="0 0 16 16" width="14" height="14" fill="none" aria-hidden="true">
            <path d="M10.5 4.5L13.5 7.5L10.5 10.5M13 7.5H6C4 7.5 2.5 9 2.5 11C2.5 12 3 12.8 3.8 13.2" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round" />
          </svg>
        </button>

        <button
          type="button"
          class="deck-btn"
          title="Send active slide context to an AI agent"
          @click="dispatchActiveSlideToAgent"
        >
          Ask Agent
        </button>

        <!-- Export Dropdown -->
        <div class="deck-dropdown-wrap">
          <button
            type="button"
            class="deck-btn"
            data-testid="deck-export-menu-btn"
            :disabled="exportingFormat !== null"
            @click.stop="exportMenuOpen = !exportMenuOpen; addLayoutMenuOpen = false"
          >
            {{ exportingFormat ? `Exporting ${exportingFormat}…` : 'Export' }}
            <svg viewBox="0 0 12 12" width="10" height="10" fill="none" aria-hidden="true">
              <path d="M3 4.5L6 7.5L9 4.5" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round" />
            </svg>
          </button>
          <div v-if="exportMenuOpen" class="deck-dropdown" role="menu">
            <button
              type="button"
              role="menuitem"
              class="deck-dd-item"
              data-testid="deck-export-pptx-btn"
              @click="exportToPptx"
            >
              <span>PowerPoint (.pptx)</span>
              <span class="deck-dd-hint mono">PPTX</span>
            </button>
            <button
              type="button"
              role="menuitem"
              class="deck-dd-item"
              data-testid="deck-export-pdf-btn"
              @click="exportToPdf"
            >
              <span>PDF Slides (.pdf)</span>
              <span class="deck-dd-hint mono">PDF</span>
            </button>
            <button
              type="button"
              role="menuitem"
              class="deck-dd-item"
              data-testid="deck-export-html-btn"
              @click="exportToHtml"
            >
              <span>Standalone HTML (.html)</span>
              <span class="deck-dd-hint mono">HTML</span>
            </button>
          </div>
        </div>

        <button
          type="button"
          class="deck-btn deck-btn--primary"
          data-testid="deck-present-btn"
          title="Present Fullscreen (F5)"
          @click="openPresenter"
        >
          <svg viewBox="0 0 16 16" width="13" height="13" fill="none" aria-hidden="true">
            <path d="M4.5 3.2L12.5 8L4.5 12.8V3.2Z" fill="currentColor" />
          </svg>
          <span>Present</span>
        </button>
      </div>
    </header>

    <!-- Main Workspace: Filmstrip + 16:9 Editor Stage -->
    <div class="deck-body">
      <!-- Left Slide Filmstrip -->
      <aside class="deck-rail" aria-label="Slide filmstrip">
        <div class="deck-rail-head">
          <span class="deck-rail-count mono">{{ deck.slides.length }} slide{{ deck.slides.length === 1 ? '' : 's' }}</span>
          <div class="deck-rail-add-group">
            <button
              type="button"
              class="deck-rail-add-btn"
              data-testid="deck-add-slide-btn"
              title="Add new slide"
              @click="addSlide()"
            >
              + Slide
            </button>
            <div class="deck-dropdown-wrap">
              <button
                type="button"
                class="deck-rail-add-more"
                data-testid="deck-add-layout-btn"
                title="Add slide with specific layout or HTML"
                aria-label="Add slide with layout"
                @click.stop="addLayoutMenuOpen = !addLayoutMenuOpen; exportMenuOpen = false"
              >
                <svg viewBox="0 0 12 12" width="10" height="10" fill="none" aria-hidden="true">
                  <path d="M3 4.5L6 7.5L9 4.5" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round" />
                </svg>
              </button>
              <div v-if="addLayoutMenuOpen" class="deck-dropdown deck-dropdown--left" role="menu">
                <button
                  v-for="opt in SLIDE_LAYOUT_OPTIONS"
                  :key="opt.id"
                  type="button"
                  role="menuitem"
                  class="deck-dd-item"
                  :data-testid="`deck-add-layout-${opt.id}`"
                  @click="addSlide(opt.id)"
                >
                  <span>{{ opt.label }}</span>
                  <span v-if="opt.kind === 'html'" class="deck-dd-badge mono">HTML</span>
                </button>
              </div>
            </div>
          </div>
        </div>

        <div class="deck-rail-list">
          <div
            v-for="(slide, idx) in deck.slides"
            :key="slide.id"
            class="deck-thumb-row"
            :class="{ 'is-active': idx === activeSlideIdx }"
            :data-testid="`deck-thumb-${idx}`"
            @click="selectSlide(idx)"
          >
            <span class="deck-thumb-num mono">{{ idx + 1 }}</span>
            <div
              class="deck-thumb-card"
              :style="{
                background: sanitizeSlideBackground(slide.background) ?? activeTheme.bgGradient,
                color: activeTheme.text,
                borderColor: idx === activeSlideIdx ? activeTheme.accent : activeTheme.border,
              }"
            >
              <div class="deck-thumb-bar" :style="{ background: sanitizeSlideColor(slide.accent) ?? activeTheme.accent }" />
              <div class="deck-thumb-title">{{ slide.title || `Slide ${idx + 1}` }}</div>
              <div class="deck-thumb-sub" :style="{ color: activeTheme.muted }">
                {{ slideThumbnailSummary(slide) }}
              </div>
              <span v-if="slide.kind === 'html'" class="deck-thumb-tag mono">HTML</span>
            </div>

            <div class="deck-thumb-acts" @click.stop>
              <button
                type="button"
                class="deck-thumb-act"
                title="Move slide up"
                :disabled="idx === 0"
                @click="moveSlide(idx, -1)"
              >
                ↑
              </button>
              <button
                type="button"
                class="deck-thumb-act"
                title="Move slide down"
                :disabled="idx === deck.slides.length - 1"
                @click="moveSlide(idx, 1)"
              >
                ↓
              </button>
              <button
                type="button"
                class="deck-thumb-act"
                title="Duplicate slide"
                @click="duplicateSlide(idx)"
              >
                +
              </button>
              <button
                type="button"
                class="deck-thumb-act deck-thumb-act--danger"
                title="Delete slide"
                :disabled="deck.slides.length <= 1"
                @click="deleteSlide(idx)"
              >
                ×
              </button>
            </div>
          </div>
        </div>
      </aside>

      <!-- Center Stage + Optional HTML Code Split + Speaker Notes -->
      <section class="deck-stage-col">
        <div
          class="deck-stage-workspace"
          :class="{
            'is-html-split': isActiveHtmlSlide && htmlPaneMode === 'split',
            'is-html-code-only': isActiveHtmlSlide && htmlPaneMode === 'code',
          }"
        >
          <!-- 16:9 Live Slide Preview / Direct Slide Editor -->
          <div
            v-show="!isActiveHtmlSlide || htmlPaneMode !== 'code'"
            class="deck-canvas-outer"
          >
            <div
              v-if="isActiveHtmlSlide"
              class="deck-slide-frame deck-slide-frame--html"
              data-testid="deck-html-stage"
            >
              <iframe
                ref="previewIframeRef"
                class="deck-html-iframe"
                sandbox="allow-scripts"
                title="Custom HTML Slide Preview"
                :srcdoc="activeHtmlSrcdoc"
              />
              <div
                v-if="safeFrameGuide"
                class="deck-safeframe-overlay"
                data-testid="deck-safeframe-overlay"
                aria-hidden="true"
              >
                <span class="deck-safeframe-label mono">1280×720 · 48px safe area</span>
              </div>
            </div>

            <!-- PowerPoint-Style Structured Editable Slide -->
            <div
              v-else
              class="deck-slide-frame deck-slide-frame--structured"
              :class="`layout--${activeSlide.layout}`"
              :style="slideCanvasStyle"
              data-testid="deck-slide-stage"
            >
              <div class="slide-accent-bar" />
              <div
                v-if="safeFrameGuide"
                class="deck-safeframe-overlay"
                data-testid="deck-safeframe-overlay"
                aria-hidden="true"
              >
                <span class="deck-safeframe-label mono">1280×720 · 48px safe area</span>
              </div>

              <!-- Title Cover / Section Divider -->
              <template v-if="activeSlide.layout === 'title' || activeSlide.layout === 'section'">
                <div class="slide-cover-wrap">
                  <input
                    v-model="activeSlide.kicker"
                    type="text"
                    class="slide-input slide-kicker"
                    placeholder="KICKER OR TAG"
                    @input="scheduleEmit"
                  />
                  <textarea
                    v-model="activeSlide.title"
                    rows="2"
                    class="slide-input slide-hero-title"
                    data-testid="slide-title-input"
                    placeholder="Slide Title"
                    @input="scheduleEmit"
                  />
                  <textarea
                    v-model="activeSlide.subtitle"
                    rows="2"
                    class="slide-input slide-subtitle"
                    placeholder="Subtitle or presenter notes…"
                    @input="scheduleEmit"
                  />
                </div>
              </template>

              <!-- Pull Quote -->
              <template v-else-if="activeSlide.layout === 'quote'">
                <div class="slide-quote-wrap">
                  <textarea
                    v-model="activeSlide.quote"
                    rows="3"
                    class="slide-input slide-quote-text"
                    placeholder="Write a memorable statement or quote…"
                    @input="scheduleEmit"
                  />
                  <input
                    v-model="activeSlide.quoteAuthor"
                    type="text"
                    class="slide-input slide-quote-author"
                    placeholder="— Attribution"
                    @input="scheduleEmit"
                  />
                </div>
              </template>

              <!-- Standard Header + Layout Body -->
              <template v-else>
                <div class="slide-std-head">
                  <input
                    v-model="activeSlide.kicker"
                    type="text"
                    class="slide-input slide-kicker"
                    placeholder="SECTION TAG (OPTIONAL)"
                    @input="scheduleEmit"
                  />
                  <input
                    v-model="activeSlide.title"
                    type="text"
                    class="slide-input slide-heading"
                    data-testid="slide-title-input"
                    placeholder="Slide Heading"
                    @input="scheduleEmit"
                  />
                  <input
                    v-model="activeSlide.subtitle"
                    type="text"
                    class="slide-input slide-subheading"
                    placeholder="Optional subtitle…"
                    @input="scheduleEmit"
                  />
                </div>

                <!-- Two Columns -->
                <div v-if="activeSlide.layout === 'two_column'" class="slide-two-col">
                  <div class="slide-panel">
                    <input
                      v-model="activeSlide.leftTitle"
                      type="text"
                      class="slide-input slide-col-title"
                      placeholder="Left heading"
                      @input="scheduleEmit"
                    />
                    <div class="slide-bullet-list slide-bullet-list--compact">
                      <div
                        v-for="(item, bi) in activeSlide.leftBullets ?? []"
                        :key="`lb-${bi}`"
                        class="slide-bullet-row"
                      >
                        <span class="slide-bullet-dot" />
                        <input
                          :value="item"
                          type="text"
                          class="slide-input slide-bullet-input"
                          placeholder="Bullet point…"
                          @input="updateBullet('leftBullets', bi, ($event.target as HTMLInputElement).value)"
                          @keydown.enter.prevent="addBullet('leftBullets')"
                        />
                        <button
                          v-if="(activeSlide.leftBullets?.length ?? 0) > 1"
                          type="button"
                          class="slide-row-del"
                          aria-label="Remove bullet"
                          @click="removeBullet('leftBullets', bi)"
                        >
                          ×
                        </button>
                      </div>
                      <button type="button" class="slide-add-inline" @click="addBullet('leftBullets')">
                        + Add point
                      </button>
                    </div>
                  </div>
                  <div class="slide-panel">
                    <input
                      v-model="activeSlide.rightTitle"
                      type="text"
                      class="slide-input slide-col-title"
                      placeholder="Right heading"
                      @input="scheduleEmit"
                    />
                    <div class="slide-bullet-list slide-bullet-list--compact">
                      <div
                        v-for="(item, bi) in activeSlide.rightBullets ?? []"
                        :key="`rb-${bi}`"
                        class="slide-bullet-row"
                      >
                        <span class="slide-bullet-dot" />
                        <input
                          :value="item"
                          type="text"
                          class="slide-input slide-bullet-input"
                          placeholder="Bullet point…"
                          @input="updateBullet('rightBullets', bi, ($event.target as HTMLInputElement).value)"
                          @keydown.enter.prevent="addBullet('rightBullets')"
                        />
                        <button
                          v-if="(activeSlide.rightBullets?.length ?? 0) > 1"
                          type="button"
                          class="slide-row-del"
                          aria-label="Remove bullet"
                          @click="removeBullet('rightBullets', bi)"
                        >
                          ×
                        </button>
                      </div>
                      <button type="button" class="slide-add-inline" @click="addBullet('rightBullets')">
                        + Add point
                      </button>
                    </div>
                  </div>
                </div>

                <!-- Metrics / KPIs -->
                <div v-else-if="activeSlide.layout === 'metrics'" class="slide-metrics-wrap">
                  <div class="slide-metrics-grid">
                    <div
                      v-for="(m, mi) in activeSlide.metrics ?? []"
                      :key="`m-${mi}`"
                      class="slide-panel slide-metric-card"
                    >
                      <button
                        v-if="(activeSlide.metrics?.length ?? 0) > 1"
                        type="button"
                        class="slide-metric-del"
                        title="Remove metric"
                        @click="removeMetric(mi)"
                      >
                        ×
                      </button>
                      <input
                        v-model="m.value"
                        type="text"
                        class="slide-input slide-metric-val"
                        placeholder="99.9%"
                        @input="scheduleEmit"
                      />
                      <input
                        v-model="m.label"
                        type="text"
                        class="slide-input slide-metric-lbl"
                        placeholder="Metric label"
                        @input="scheduleEmit"
                      />
                      <input
                        v-model="m.detail"
                        type="text"
                        class="slide-input slide-metric-det"
                        placeholder="Optional delta / note"
                        @input="scheduleEmit"
                      />
                    </div>
                  </div>
                  <button
                    v-if="(activeSlide.metrics?.length ?? 0) < 4"
                    type="button"
                    class="slide-add-inline"
                    @click="addMetric"
                  >
                    + Add KPI card
                  </button>
                </div>

                <!-- Code & Commentary -->
                <div v-else-if="activeSlide.layout === 'code'" class="slide-code-wrap">
                  <div class="slide-code-box">
                    <input
                      v-model="activeSlide.codeLanguage"
                      type="text"
                      class="slide-code-lang mono"
                      placeholder="lang"
                      @input="scheduleEmit"
                    />
                    <textarea
                      v-model="activeSlide.code"
                      rows="7"
                      spellcheck="false"
                      class="slide-code-ta mono"
                      placeholder="// Paste or write code…"
                      @input="scheduleEmit"
                    />
                  </div>
                  <div class="slide-bullet-list slide-bullet-list--compact">
                    <div
                      v-for="(item, bi) in activeSlide.bullets ?? []"
                      :key="`cb-${bi}`"
                      class="slide-bullet-row"
                    >
                      <span class="slide-bullet-dot" />
                      <input
                        :value="item"
                        type="text"
                        class="slide-input slide-bullet-input"
                        placeholder="Key takeaway…"
                        @input="updateBullet('bullets', bi, ($event.target as HTMLInputElement).value)"
                        @keydown.enter.prevent="addBullet('bullets')"
                      />
                    </div>
                    <button type="button" class="slide-add-inline" @click="addBullet('bullets')">
                      + Add note
                    </button>
                  </div>
                </div>

                <!-- Blank / Freeform -->
                <div v-else-if="activeSlide.layout === 'blank'" class="slide-blank-wrap">
                  <textarea
                    v-model="activeSlide.body"
                    rows="8"
                    class="slide-input slide-body-ta"
                    placeholder="Write slide body text…"
                    @input="scheduleEmit"
                  />
                </div>

                <!-- Default: Key Points / Bullets -->
                <div v-else class="slide-bullet-list">
                  <div
                    v-for="(item, bi) in activeSlide.bullets ?? []"
                    :key="`b-${bi}`"
                    class="slide-bullet-row"
                  >
                    <span class="slide-bullet-dot" />
                    <input
                      :value="item"
                      type="text"
                      class="slide-input slide-bullet-input"
                      :data-testid="`slide-bullet-input-${bi}`"
                      placeholder="Bullet point…"
                      @input="updateBullet('bullets', bi, ($event.target as HTMLInputElement).value)"
                      @keydown.enter.prevent="addBullet('bullets')"
                    />
                    <button
                      v-if="(activeSlide.bullets?.length ?? 0) > 1"
                      type="button"
                      class="slide-row-del"
                      aria-label="Remove bullet"
                      @click="removeBullet('bullets', bi)"
                    >
                      ×
                    </button>
                  </div>
                  <button
                    type="button"
                    class="slide-add-inline"
                    data-testid="slide-add-bullet-btn"
                    @click="addBullet('bullets')"
                  >
                    + Add bullet
                  </button>
                </div>
              </template>

              <div class="slide-footer-num mono">
                {{ activeSlideIdx + 1 }} / {{ deck.slides.length }}
              </div>
            </div>
          </div>

          <!-- HTML / CSS / JS Code Editor Pane (for HTML-driven slides) -->
          <div
            v-if="isActiveHtmlSlide && htmlPaneMode !== 'preview'"
            class="deck-html-editor"
            data-testid="deck-html-editor"
          >
            <div class="deck-html-ed-head">
              <div class="deck-html-tabs" role="tablist">
                <button
                  type="button"
                  role="tab"
                  class="deck-html-tab"
                  :class="{ 'is-active': htmlCodeTab === 'html' }"
                  @click="htmlCodeTab = 'html'"
                >
                  HTML
                </button>
                <button
                  type="button"
                  role="tab"
                  class="deck-html-tab"
                  :class="{ 'is-active': htmlCodeTab === 'css' }"
                  @click="htmlCodeTab = 'css'"
                >
                  Slide CSS
                </button>
                <button
                  type="button"
                  role="tab"
                  class="deck-html-tab"
                  :class="{ 'is-active': htmlCodeTab === 'js' }"
                  @click="htmlCodeTab = 'js'"
                >
                  JS
                </button>
                <button
                  type="button"
                  role="tab"
                  class="deck-html-tab"
                  :class="{ 'is-active': htmlCodeTab === 'deckCss' }"
                  @click="htmlCodeTab = 'deckCss'"
                >
                  Deck CSS
                </button>
              </div>
              <div class="deck-html-ed-actions">
                <button
                  v-if="htmlCodeTab === 'html'"
                  type="button"
                  class="deck-html-format-btn"
                  data-testid="deck-format-html-btn"
                  title="Format minified HTML into indented lines"
                  @click="formatActiveSlideHtml"
                >
                  Format
                </button>
                <input
                  v-model="activeSlide.title"
                  type="text"
                  class="deck-html-title-input"
                  data-testid="html-slide-title-input"
                  placeholder="Slide title"
                  @input="scheduleEmit"
                />
              </div>
            </div>

            <textarea
              v-if="htmlCodeTab === 'html'"
              v-model="activeSlide.html"
              spellcheck="false"
              class="deck-code-editor mono"
              data-testid="deck-html-textarea"
              placeholder="<div class='slide-root'>...</div>"
              @input="scheduleEmit"
            />
            <textarea
              v-else-if="htmlCodeTab === 'css'"
              v-model="activeSlide.css"
              spellcheck="false"
              class="deck-code-editor mono"
              placeholder="/* Scoped CSS for this slide (1280x720 coordinate space) */"
              @input="scheduleEmit"
            />
            <textarea
              v-else-if="htmlCodeTab === 'js'"
              v-model="activeSlide.js"
              spellcheck="false"
              class="deck-code-editor mono"
              placeholder="// Optional sandboxed JS executed inside the slide iframe"
              @input="scheduleEmit"
            />
            <textarea
              v-else
              v-model="deck.customCss"
              spellcheck="false"
              class="deck-code-editor mono"
              placeholder="/* Shared CSS injected into all HTML slides in this deck */"
              @input="scheduleEmit"
            />
          </div>
        </div>

        <!-- Collapsible Speaker Notes Bar -->
        <div class="deck-notes-tray" :class="{ 'is-open': notesOpen }">
          <button
            type="button"
            class="deck-notes-toggle"
            @click="notesOpen = !notesOpen"
          >
            <span>Speaker Notes</span>
            <span v-if="activeSlide.notes?.trim() && !notesOpen" class="deck-notes-preview">
              {{ activeSlide.notes.trim().slice(0, 72) }}
            </span>
            <svg viewBox="0 0 12 12" width="11" height="11" fill="none" class="deck-notes-chev" :class="{ 'is-open': notesOpen }">
              <path d="M3 7.5L6 4.5L9 7.5" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round" />
            </svg>
          </button>
          <textarea
            v-if="notesOpen"
            v-model="activeSlide.notes"
            rows="3"
            class="deck-notes-ta"
            placeholder="Write presenter talking points (included in .pptx export and Present mode)…"
            @input="scheduleEmit"
          />
        </div>
      </section>
    </div>

    <!-- Fullscreen Presenter Overlay -->
    <Teleport to="body">
      <div
        v-if="presenting"
        class="deck-presenter"
        role="dialog"
        aria-label="Presentation Mode"
        data-testid="deck-presenter-overlay"
      >
        <div class="deck-presenter-stage" @click="stepSlide(1)">
          <div
            v-if="isActiveHtmlSlide"
            class="deck-presenter-frame"
            @click.stop
          >
            <iframe
              class="deck-html-iframe"
              sandbox="allow-scripts"
              title="Presented HTML Slide"
              :srcdoc="activeHtmlSrcdoc"
            />
          </div>
          <div
            v-else
            class="deck-presenter-frame deck-slide-frame--structured is-presenting"
            :class="`layout--${activeSlide.layout}`"
            :style="slideCanvasStyle"
          >
            <div class="slide-accent-bar" />
            <template v-if="activeSlide.layout === 'title' || activeSlide.layout === 'section'">
              <div class="slide-cover-wrap">
                <div v-if="activeSlide.kicker" class="slide-kicker">{{ activeSlide.kicker }}</div>
                <div class="slide-hero-title">{{ activeSlide.title }}</div>
                <div v-if="activeSlide.subtitle" class="slide-subtitle">{{ activeSlide.subtitle }}</div>
              </div>
            </template>
            <template v-else-if="activeSlide.layout === 'quote'">
              <div class="slide-quote-wrap">
                <div class="slide-quote-text">“{{ activeSlide.quote || activeSlide.body || activeSlide.title }}”</div>
                <div v-if="activeSlide.quoteAuthor" class="slide-quote-author">— {{ activeSlide.quoteAuthor }}</div>
              </div>
            </template>
            <template v-else>
              <div class="slide-std-head">
                <div v-if="activeSlide.kicker" class="slide-kicker">{{ activeSlide.kicker }}</div>
                <div class="slide-heading">{{ activeSlide.title }}</div>
                <div v-if="activeSlide.subtitle" class="slide-subheading">{{ activeSlide.subtitle }}</div>
              </div>
              <div v-if="activeSlide.layout === 'two_column'" class="slide-two-col">
                <div class="slide-panel">
                  <div class="slide-col-title">{{ activeSlide.leftTitle }}</div>
                  <ul class="pres-ul">
                    <li v-for="(b, bi) in activeSlide.leftBullets ?? []" :key="`pl-${bi}`">{{ b }}</li>
                  </ul>
                </div>
                <div class="slide-panel">
                  <div class="slide-col-title">{{ activeSlide.rightTitle }}</div>
                  <ul class="pres-ul">
                    <li v-for="(b, bi) in activeSlide.rightBullets ?? []" :key="`pr-${bi}`">{{ b }}</li>
                  </ul>
                </div>
              </div>
              <div v-else-if="activeSlide.layout === 'metrics'" class="slide-metrics-grid">
                <div v-for="(m, mi) in activeSlide.metrics ?? []" :key="`pm-${mi}`" class="slide-panel slide-metric-card">
                  <div class="slide-metric-val">{{ m.value }}</div>
                  <div class="slide-metric-lbl">{{ m.label }}</div>
                  <div v-if="m.detail" class="slide-metric-det">{{ m.detail }}</div>
                </div>
              </div>
              <div v-else-if="activeSlide.layout === 'code'" class="slide-code-wrap">
                <pre class="pres-code mono">{{ activeSlide.code }}</pre>
                <ul v-if="activeSlide.bullets?.length" class="pres-ul pres-ul--compact">
                  <li v-for="(b, bi) in activeSlide.bullets" :key="`pc-${bi}`">{{ b }}</li>
                </ul>
              </div>
              <div v-else-if="activeSlide.layout === 'blank'" class="pres-body">
                {{ activeSlide.body }}
              </div>
              <ul v-else class="pres-ul">
                <li v-for="(b, bi) in activeSlide.bullets ?? []" :key="`pb-${bi}`">{{ b }}</li>
              </ul>
            </template>
          </div>
        </div>

        <div v-if="presenterNotesOpen" class="deck-presenter-notes">
          {{ activeSlide.notes?.trim() || 'No speaker notes for this slide.' }}
        </div>

        <div class="deck-presenter-hud" @click.stop>
          <button type="button" class="deck-hud-btn" :disabled="activeSlideIdx === 0" @click="stepSlide(-1)">
            Prev
          </button>
          <span class="deck-hud-counter mono" data-testid="deck-presenter-counter">
            {{ activeSlideIdx + 1 }} / {{ deck.slides.length }}
          </span>
          <button
            type="button"
            class="deck-hud-btn"
            :disabled="activeSlideIdx >= deck.slides.length - 1"
            @click="stepSlide(1)"
          >
            Next
          </button>
          <button type="button" class="deck-hud-btn" @click="presenterNotesOpen = !presenterNotesOpen">
            Notes (N)
          </button>
          <button
            type="button"
            class="deck-hud-btn deck-hud-btn--exit"
            data-testid="deck-presenter-exit-btn"
            @click="closePresenter"
          >
            Exit (Esc)
          </button>
        </div>
      </div>
    </Teleport>
  </div>
</template>

<style scoped>
.ae-deck {
  display: flex;
  flex-direction: column;
  width: 100%;
  height: 100%;
  min-height: 0;
  background: var(--ae-bg-base, #0b0d13);
  color: var(--ae-text-primary, #f3f4fa);
}

.deck-toolbar {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
  padding: 8px 14px;
  border-bottom: 1px solid var(--ae-border-subtle, rgba(255, 255, 255, 0.08));
  background: var(--ae-bg-elevated, #121520);
  flex-wrap: wrap;
}

.deck-tb-left,
.deck-tb-right {
  display: flex;
  align-items: center;
  gap: 8px;
  flex-wrap: wrap;
}

.deck-mode-pill {
  font-size: 11px;
  font-weight: 600;
  letter-spacing: 0.03em;
  padding: 3px 9px;
  border-radius: 999px;
  background: color-mix(in srgb, var(--ae-accent-primary, #8b7dff) 16%, transparent);
  color: var(--ae-accent-primary, #8b7dff);
  border: 1px solid color-mix(in srgb, var(--ae-accent-primary, #8b7dff) 34%, transparent);
}

.deck-mode-pill.is-html {
  background: rgba(16, 185, 129, 0.14);
  color: #34d399;
  border-color: rgba(16, 185, 129, 0.35);
}

.deck-select-wrap {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  padding: 3px 8px;
  border-radius: 7px;
  border: 1px solid var(--ae-border-default, rgba(255, 255, 255, 0.12));
  background: var(--ae-bg-surface, rgba(255, 255, 255, 0.03));
  font-size: 12px;
  color: var(--ae-text-muted, #8a92a6);
}

.deck-select-lbl {
  font-size: 11px;
}

.deck-theme-dot {
  width: 9px;
  height: 9px;
  border-radius: 50%;
  flex-shrink: 0;
}

.deck-select {
  background: transparent;
  border: none;
  color: var(--ae-text-primary, #f3f4fa);
  font-size: 12px;
  outline: none;
  cursor: pointer;
}

.deck-select option {
  background: var(--ae-bg-elevated, #151924);
  color: var(--ae-text-primary, #f3f4fa);
}

.deck-seg {
  display: inline-flex;
  padding: 2px;
  border-radius: 7px;
  background: rgba(255, 255, 255, 0.04);
  border: 1px solid var(--ae-border-subtle, rgba(255, 255, 255, 0.1));
}

.deck-seg-btn {
  border: none;
  background: transparent;
  color: var(--ae-text-muted, #8a92a6);
  font-size: 11.5px;
  padding: 3px 9px;
  border-radius: 5px;
  cursor: pointer;
}

.deck-seg-btn.is-active {
  background: var(--ae-bg-hover, rgba(255, 255, 255, 0.1));
  color: var(--ae-text-primary, #f3f4fa);
  font-weight: 600;
}

.deck-btn {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  padding: 5px 10px;
  border-radius: 7px;
  border: 1px solid var(--ae-border-default, rgba(255, 255, 255, 0.12));
  background: var(--ae-bg-surface, rgba(255, 255, 255, 0.03));
  color: var(--ae-text-primary, #f3f4fa);
  font-size: 12px;
  font-weight: 500;
  cursor: pointer;
}

.deck-btn:hover:not(:disabled) {
  background: var(--ae-bg-hover, rgba(255, 255, 255, 0.08));
}

.deck-btn:disabled {
  opacity: 0.42;
  cursor: not-allowed;
}

.deck-btn--icon {
  padding: 5px 7px;
}

.deck-btn--primary {
  background: var(--ae-accent-primary, #8b7dff);
  border-color: var(--ae-accent-primary, #8b7dff);
  color: #ffffff;
  font-weight: 600;
}

.deck-btn--primary:hover:not(:disabled) {
  filter: brightness(1.08);
  background: var(--ae-accent-primary, #8b7dff);
}

.deck-dropdown-wrap {
  position: relative;
}

.deck-dropdown {
  position: absolute;
  top: calc(100% + 5px);
  right: 0;
  min-width: 196px;
  padding: 5px;
  border-radius: 9px;
  background: var(--ae-bg-elevated, #151924);
  border: 1px solid var(--ae-border-default, rgba(255, 255, 255, 0.14));
  box-shadow: 0 14px 36px rgba(0, 0, 0, 0.42);
  z-index: 40;
  display: flex;
  flex-direction: column;
  gap: 2px;
}

.deck-dropdown--left {
  right: 0;
  min-width: 178px;
}

.deck-dd-item {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  width: 100%;
  padding: 6px 9px;
  border: none;
  border-radius: 6px;
  background: transparent;
  color: var(--ae-text-primary, #f3f4fa);
  font-size: 12px;
  text-align: left;
  cursor: pointer;
}

.deck-dd-item:hover {
  background: var(--ae-bg-hover, rgba(255, 255, 255, 0.08));
}

.deck-dd-hint {
  font-size: 10px;
  color: var(--ae-text-muted, #8a92a6);
}

.deck-dd-badge {
  font-size: 9.5px;
  padding: 1px 5px;
  border-radius: 4px;
  background: rgba(16, 185, 129, 0.16);
  color: #34d399;
}

.deck-body {
  flex: 1 1 auto;
  min-height: 0;
  display: flex;
  overflow: hidden;
}

/* Left Slide Filmstrip */
.deck-rail {
  width: 210px;
  flex-shrink: 0;
  border-right: 1px solid var(--ae-border-subtle, rgba(255, 255, 255, 0.08));
  background: var(--ae-bg-surface, rgba(255, 255, 255, 0.015));
  display: flex;
  flex-direction: column;
  min-height: 0;
}

.deck-rail-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  padding: 8px 10px;
  border-bottom: 1px solid var(--ae-border-subtle, rgba(255, 255, 255, 0.07));
}

.deck-rail-count {
  font-size: 11px;
  color: var(--ae-text-muted, #8a92a6);
}

.deck-rail-add-group {
  display: inline-flex;
  align-items: center;
  gap: 2px;
}

.deck-rail-add-btn,
.deck-rail-add-more {
  border: 1px solid var(--ae-border-default, rgba(255, 255, 255, 0.12));
  background: rgba(255, 255, 255, 0.04);
  color: var(--ae-text-primary, #f3f4fa);
  font-size: 11px;
  font-weight: 600;
  padding: 3px 7px;
  border-radius: 5px;
  cursor: pointer;
}

.deck-rail-add-more {
  padding: 3px 5px;
  display: inline-flex;
  align-items: center;
}

.deck-rail-add-btn:hover,
.deck-rail-add-more:hover {
  background: var(--ae-bg-hover, rgba(255, 255, 255, 0.1));
}

.deck-rail-list {
  flex: 1 1 auto;
  overflow-y: auto;
  padding: 10px 8px;
  display: flex;
  flex-direction: column;
  gap: 10px;
}

.deck-thumb-row {
  display: flex;
  flex-direction: column;
  gap: 4px;
  cursor: pointer;
  position: relative;
}

.deck-thumb-num {
  font-size: 10px;
  color: var(--ae-text-muted, #8a92a6);
  padding-left: 2px;
}

.deck-thumb-card {
  position: relative;
  width: 100%;
  aspect-ratio: 16 / 9;
  border-radius: 7px;
  border: 1.5px solid transparent;
  padding: 10px 9px 7px;
  overflow: hidden;
  display: flex;
  flex-direction: column;
  gap: 4px;
  transition: border-color 0.12s ease, transform 0.12s ease;
}

.deck-thumb-row.is-active .deck-thumb-card {
  box-shadow: 0 0 0 2px color-mix(in srgb, var(--ae-accent-primary, #8b7dff) 30%, transparent);
}

.deck-thumb-bar {
  position: absolute;
  top: 0;
  left: 0;
  right: 0;
  height: 2.5px;
}

.deck-thumb-title {
  font-size: 10.5px;
  font-weight: 700;
  line-height: 1.25;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.deck-thumb-sub {
  font-size: 9px;
  line-height: 1.3;
  display: -webkit-box;
  -webkit-line-clamp: 2;
  -webkit-box-orient: vertical;
  overflow: hidden;
}

.deck-thumb-tag {
  position: absolute;
  right: 5px;
  bottom: 4px;
  font-size: 8.5px;
  padding: 1px 4px;
  border-radius: 3px;
  background: rgba(16, 185, 129, 0.22);
  color: #34d399;
}

.deck-thumb-acts {
  display: flex;
  justify-content: flex-end;
  gap: 3px;
  opacity: 0;
  transition: opacity 0.12s ease;
}

.deck-thumb-row:hover .deck-thumb-acts,
.deck-thumb-row.is-active .deck-thumb-acts {
  opacity: 1;
}

.deck-thumb-act {
  width: 20px;
  height: 18px;
  border: 1px solid var(--ae-border-subtle, rgba(255, 255, 255, 0.1));
  border-radius: 4px;
  background: transparent;
  color: var(--ae-text-muted, #8a92a6);
  font-size: 11px;
  line-height: 1;
  cursor: pointer;
}

.deck-thumb-act:hover:not(:disabled) {
  background: var(--ae-bg-hover, rgba(255, 255, 255, 0.08));
  color: var(--ae-text-primary, #f3f4fa);
}

.deck-thumb-act--danger:hover:not(:disabled) {
  color: #fb7185;
  border-color: rgba(251, 113, 133, 0.4);
}

.deck-thumb-act:disabled {
  opacity: 0.3;
  cursor: not-allowed;
}

/* Center Stage Column */
.deck-stage-col {
  flex: 1 1 auto;
  min-width: 0;
  min-height: 0;
  display: flex;
  flex-direction: column;
}

.deck-stage-workspace {
  flex: 1 1 auto;
  min-height: 0;
  display: flex;
  overflow: hidden;
}

.deck-stage-workspace.is-html-split {
  display: grid;
  grid-template-columns: minmax(0, 1.15fr) minmax(300px, 0.85fr);
}

.deck-stage-workspace.is-html-code-only {
  display: flex;
}

.deck-canvas-outer {
  flex: 1 1 auto;
  min-width: 0;
  min-height: 0;
  display: flex;
  align-items: center;
  justify-content: center;
  padding: 20px;
  overflow: auto;
}

.deck-slide-frame {
  position: relative;
  width: 100%;
  max-width: min(1120px, calc((100vh - 210px) * 16 / 9));
  aspect-ratio: 16 / 9;
  border-radius: 12px;
  overflow: hidden;
  border: 1px solid var(--ae-border-default, rgba(255, 255, 255, 0.12));
  box-shadow: 0 20px 54px rgba(0, 0, 0, 0.36);
}

.deck-stage-workspace.is-html-split .deck-slide-frame {
  max-width: 960px;
}

.deck-btn.is-active {
  border-color: var(--ae-accent-primary, #8b7dff);
  color: var(--ae-text-primary, #f3f4fa);
  background: color-mix(in srgb, var(--ae-accent-primary, #8b7dff) 16%, transparent);
}

.deck-guardrail-pill {
  display: inline-flex;
  align-items: center;
  gap: 5px;
  height: 26px;
  padding: 0 9px;
  border-radius: 999px;
  border: 1px solid color-mix(in srgb, var(--ae-amber-fg, #f59e0b) 38%, transparent);
  background: color-mix(in srgb, var(--ae-amber-fg, #f59e0b) 14%, transparent);
  color: var(--ae-amber-fg, #fbbf24);
  font-size: 11px;
  font-weight: 600;
  cursor: pointer;
  white-space: nowrap;
}

.deck-guardrail-pill:hover {
  background: color-mix(in srgb, var(--ae-amber-fg, #f59e0b) 22%, transparent);
}

.deck-safeframe-overlay {
  position: absolute;
  inset: 6.666% 3.75%;
  border: 1.5px dashed color-mix(in srgb, var(--ae-amber-fg, #fbbf24) 70%, transparent);
  border-radius: 6px;
  pointer-events: none;
  z-index: 12;
}

.deck-safeframe-label {
  position: absolute;
  top: 6px;
  right: 8px;
  padding: 2px 6px;
  border-radius: 4px;
  font-size: 10px;
  background: rgba(11, 13, 19, 0.82);
  color: var(--ae-amber-fg, #fbbf24);
  border: 1px solid color-mix(in srgb, var(--ae-amber-fg, #fbbf24) 40%, transparent);
}

.deck-html-ed-actions {
  display: flex;
  align-items: center;
  gap: 6px;
  min-width: 0;
}

.deck-html-format-btn {
  height: 24px;
  padding: 0 8px;
  border-radius: 6px;
  border: 1px solid var(--ae-border-default, rgba(255, 255, 255, 0.14));
  background: transparent;
  color: var(--ae-text-secondary, #c7cee0);
  font-size: 11px;
  font-weight: 550;
  cursor: pointer;
  flex-shrink: 0;
}

.deck-html-format-btn:hover {
  color: var(--ae-text-primary, #f3f4fa);
  border-color: var(--ae-accent-primary, #8b7dff);
}

.deck-slide-frame--structured {
  padding: 5.5% 6.5%;
  display: flex;
  flex-direction: column;
}

.slide-accent-bar {
  position: absolute;
  top: 0;
  left: 0;
  right: 0;
  height: 4px;
  background: var(--deck-accent);
}

.deck-html-iframe {
  width: 100%;
  height: 100%;
  border: none;
  display: block;
  background: #0b0d13;
}

/* Direct-editable Slide Typography */
.slide-input {
  width: 100%;
  background: transparent;
  border: 1px solid transparent;
  border-radius: 6px;
  color: inherit;
  font-family: inherit;
  outline: none;
  resize: none;
  padding: 2px 4px;
  transition: border-color 0.12s ease, background-color 0.12s ease;
}

.slide-input:hover {
  border-color: color-mix(in srgb, var(--deck-border) 70%, transparent);
}

.slide-input:focus {
  border-color: var(--deck-accent);
  background: color-mix(in srgb, var(--deck-surface) 45%, transparent);
}

.slide-cover-wrap {
  flex: 1;
  display: flex;
  flex-direction: column;
  justify-content: center;
  gap: 10px;
}

.slide-kicker {
  font-size: clamp(10px, 1vw, 12px);
  font-weight: 700;
  letter-spacing: 0.16em;
  text-transform: uppercase;
  color: var(--deck-accent);
}

.slide-hero-title {
  font-size: clamp(24px, 3.6vw, 46px);
  font-weight: 800;
  line-height: 1.1;
  letter-spacing: -0.025em;
}

.slide-subtitle {
  font-size: clamp(13px, 1.45vw, 20px);
  color: var(--deck-muted);
  line-height: 1.45;
}

.slide-std-head {
  display: flex;
  flex-direction: column;
  gap: 3px;
  margin-bottom: 16px;
}

.slide-heading {
  font-size: clamp(20px, 2.5vw, 32px);
  font-weight: 700;
  line-height: 1.18;
}

.slide-subheading {
  font-size: clamp(12px, 1.25vw, 16px);
  color: var(--deck-muted);
}

.slide-bullet-list {
  flex: 1;
  display: flex;
  flex-direction: column;
  gap: 10px;
  overflow-y: auto;
}

.slide-bullet-list--compact {
  gap: 6px;
}

.slide-bullet-row {
  display: flex;
  align-items: center;
  gap: 10px;
}

.slide-bullet-dot {
  width: 7px;
  height: 7px;
  border-radius: 50%;
  background: var(--deck-accent);
  flex-shrink: 0;
}

.slide-bullet-input {
  font-size: clamp(13px, 1.45vw, 19px);
  line-height: 1.4;
}

.slide-row-del {
  border: none;
  background: transparent;
  color: var(--deck-muted);
  cursor: pointer;
  font-size: 14px;
  opacity: 0.55;
  padding: 2px 5px;
}

.slide-row-del:hover {
  opacity: 1;
  color: #fb7185;
}

.slide-add-inline {
  align-self: flex-start;
  margin-top: 4px;
  border: 1px dashed var(--deck-border);
  background: transparent;
  color: var(--deck-muted);
  font-size: 11.5px;
  padding: 3px 9px;
  border-radius: 6px;
  cursor: pointer;
}

.slide-add-inline:hover {
  border-color: var(--deck-accent);
  color: var(--deck-accent);
}

.slide-two-col {
  flex: 1;
  display: grid;
  grid-template-columns: 1fr 1fr;
  gap: 16px;
  min-height: 0;
}

.slide-panel {
  background: var(--deck-surface);
  border: 1px solid var(--deck-border);
  border-radius: 12px;
  padding: 16px 18px;
  display: flex;
  flex-direction: column;
  gap: 8px;
  position: relative;
  min-height: 0;
}

.slide-col-title {
  font-size: clamp(14px, 1.4vw, 19px);
  font-weight: 700;
  color: var(--deck-accent);
}

.slide-metrics-wrap {
  flex: 1;
  display: flex;
  flex-direction: column;
  justify-content: center;
  gap: 10px;
}

.slide-metrics-grid {
  display: grid;
  grid-template-columns: repeat(auto-fit, minmax(150px, 1fr));
  gap: 14px;
}

.slide-metric-card {
  padding: 20px 18px;
  justify-content: center;
}

.slide-metric-del {
  position: absolute;
  top: 6px;
  right: 8px;
  border: none;
  background: transparent;
  color: var(--deck-muted);
  cursor: pointer;
  font-size: 14px;
  opacity: 0.5;
}

.slide-metric-del:hover {
  opacity: 1;
  color: #fb7185;
}

.slide-metric-val {
  font-size: clamp(22px, 2.8vw, 38px);
  font-weight: 800;
  color: var(--deck-accent);
}

.slide-metric-lbl {
  font-size: clamp(12px, 1.25vw, 16px);
  font-weight: 600;
}

.slide-metric-det {
  font-size: 12px;
  color: var(--deck-muted);
}

.slide-code-wrap {
  flex: 1;
  display: flex;
  flex-direction: column;
  gap: 10px;
  min-height: 0;
}

.slide-code-box {
  position: relative;
  background: var(--deck-code-bg);
  border: 1px solid var(--deck-border);
  border-radius: 10px;
  padding: 12px 14px;
}

.slide-code-lang {
  position: absolute;
  top: 8px;
  right: 10px;
  width: 60px;
  text-align: right;
  font-size: 10.5px;
  color: var(--deck-accent);
  background: transparent;
  border: none;
  outline: none;
}

.slide-code-ta {
  width: 100%;
  background: transparent;
  border: none;
  color: #e2e8f0;
  font-size: 12.5px;
  line-height: 1.5;
  outline: none;
  resize: none;
}

.slide-quote-wrap {
  flex: 1;
  display: flex;
  flex-direction: column;
  justify-content: center;
  align-items: center;
  text-align: center;
  gap: 14px;
}

.slide-quote-text {
  text-align: center;
  font-size: clamp(20px, 2.5vw, 34px);
  font-style: italic;
  line-height: 1.3;
}

.slide-quote-author {
  text-align: center;
  font-size: clamp(13px, 1.3vw, 17px);
  font-weight: 600;
  color: var(--deck-accent);
}

.slide-blank-wrap {
  flex: 1;
  display: flex;
}

.slide-body-ta {
  flex: 1;
  font-size: clamp(14px, 1.4vw, 18px);
  line-height: 1.6;
}

.slide-footer-num {
  position: absolute;
  right: 18px;
  bottom: 12px;
  font-size: 10.5px;
  color: var(--deck-muted);
  opacity: 0.75;
}

/* HTML Slide Code Editor Pane */
.deck-html-editor {
  display: flex;
  flex-direction: column;
  flex: 1 1 auto;
  min-width: 0;
  min-height: 0;
  border-left: 1px solid var(--ae-border-subtle, rgba(255, 255, 255, 0.08));
  background: var(--ae-bg-elevated, #11141e);
}

.deck-html-ed-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  padding: 7px 10px;
  border-bottom: 1px solid var(--ae-border-subtle, rgba(255, 255, 255, 0.08));
}

.deck-html-tabs {
  display: inline-flex;
  gap: 4px;
}

.deck-html-tab {
  border: none;
  background: transparent;
  color: var(--ae-text-muted, #8a92a6);
  font-size: 11.5px;
  padding: 4px 8px;
  border-radius: 5px;
  cursor: pointer;
}

.deck-html-tab.is-active {
  background: rgba(16, 185, 129, 0.16);
  color: #34d399;
  font-weight: 600;
}

.deck-html-title-input {
  flex: 0 1 180px;
  min-width: 90px;
  padding: 3px 8px;
  border-radius: 5px;
  border: 1px solid var(--ae-border-subtle, rgba(255, 255, 255, 0.1));
  background: rgba(255, 255, 255, 0.03);
  color: var(--ae-text-primary, #f3f4fa);
  font-size: 11.5px;
  outline: none;
}

.deck-code-editor {
  flex: 1 1 auto;
  width: 100%;
  min-height: 0;
  padding: 12px 14px;
  border: none;
  background: transparent;
  color: var(--ae-text-primary, #e2e8f0);
  font-size: 12.5px;
  line-height: 1.55;
  outline: none;
  resize: none;
}

/* Speaker Notes Tray */
.deck-notes-tray {
  border-top: 1px solid var(--ae-border-subtle, rgba(255, 255, 255, 0.08));
  background: var(--ae-bg-elevated, #121520);
}

.deck-notes-toggle {
  width: 100%;
  display: flex;
  align-items: center;
  gap: 10px;
  padding: 6px 14px;
  border: none;
  background: transparent;
  color: var(--ae-text-muted, #8a92a6);
  font-size: 11.5px;
  font-weight: 600;
  cursor: pointer;
  text-align: left;
}

.deck-notes-preview {
  flex: 1;
  font-weight: 400;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  opacity: 0.75;
}

.deck-notes-chev {
  margin-left: auto;
  transition: transform 0.15s ease;
}

.deck-notes-chev.is-open {
  transform: rotate(180deg);
}

.deck-notes-ta {
  width: 100%;
  padding: 6px 14px 10px;
  border: none;
  border-top: 1px solid var(--ae-border-subtle, rgba(255, 255, 255, 0.06));
  background: transparent;
  color: var(--ae-text-primary, #f3f4fa);
  font-family: inherit;
  font-size: 12.5px;
  line-height: 1.5;
  outline: none;
  resize: vertical;
}

/* Fullscreen Presenter Overlay */
.deck-presenter {
  position: fixed;
  inset: 0;
  z-index: 9500;
  background: #05060a;
  display: flex;
  flex-direction: column;
  align-items: center;
  justify-content: center;
  padding: 24px 24px 72px;
}

.deck-presenter-stage {
  width: 100%;
  height: 100%;
  display: flex;
  align-items: center;
  justify-content: center;
}

.deck-presenter-frame {
  position: relative;
  width: min(100vw - 48px, calc((100vh - 96px) * 16 / 9));
  aspect-ratio: 16 / 9;
  border-radius: 14px;
  overflow: hidden;
  box-shadow: 0 28px 80px rgba(0, 0, 0, 0.65);
  border: 1px solid rgba(255, 255, 255, 0.12);
}

.pres-ul {
  margin: 0;
  padding-left: 24px;
  display: flex;
  flex-direction: column;
  gap: 14px;
  font-size: clamp(16px, 1.8vw, 26px);
  line-height: 1.45;
}

.pres-ul--compact {
  gap: 8px;
  font-size: clamp(14px, 1.4vw, 19px);
}

.pres-code {
  margin: 0;
  padding: 18px 22px;
  border-radius: 10px;
  background: var(--deck-code-bg);
  color: #e2e8f0;
  border: 1px solid var(--deck-border);
  font-size: clamp(12px, 1.2vw, 17px);
  line-height: 1.55;
  overflow: auto;
}

.pres-body {
  font-size: clamp(16px, 1.7vw, 24px);
  line-height: 1.6;
  white-space: pre-wrap;
}

.deck-presenter-notes {
  position: fixed;
  bottom: 66px;
  left: 50%;
  transform: translateX(-50%);
  width: min(760px, 90vw);
  padding: 12px 16px;
  border-radius: 10px;
  background: rgba(15, 18, 28, 0.94);
  border: 1px solid rgba(255, 255, 255, 0.16);
  color: #cbd5e1;
  font-size: 13px;
  line-height: 1.5;
}

.deck-presenter-hud {
  position: fixed;
  bottom: 16px;
  left: 50%;
  transform: translateX(-50%);
  display: flex;
  align-items: center;
  gap: 8px;
  padding: 6px 12px;
  border-radius: 999px;
  background: rgba(15, 18, 28, 0.88);
  border: 1px solid rgba(255, 255, 255, 0.14);
  backdrop-filter: blur(12px);
}

.deck-hud-counter {
  font-size: 12px;
  color: #e2e8f0;
  padding: 0 6px;
}

.deck-hud-btn {
  border: 1px solid rgba(255, 255, 255, 0.16);
  background: transparent;
  color: #f8fafc;
  font-size: 12px;
  padding: 4px 10px;
  border-radius: 6px;
  cursor: pointer;
}

.deck-hud-btn:hover:not(:disabled) {
  background: rgba(255, 255, 255, 0.12);
}

.deck-hud-btn:disabled {
  opacity: 0.35;
  cursor: not-allowed;
}

.deck-hud-btn--exit {
  border-color: rgba(251, 113, 133, 0.45);
  color: #fda4af;
}
</style>
