<script setup lang="ts">
import { computed, nextTick, onMounted, onUnmounted, ref, watch } from 'vue';
import AeMarkdown from './AeMarkdown.vue';

const props = withDefaults(
  defineProps<{
    text: string;
    collapsedHeight?: number;
    defaultExpanded?: boolean;
  }>(),
  {
    collapsedHeight: 136,
    defaultExpanded: false,
  }
);

const expanded = ref(Boolean(props.defaultExpanded));
const bodyEl = ref<HTMLElement | null>(null);
const overflows = ref(false);

/**
 * Gently structure long single-paragraph summaries into readable Markdown without
 * touching summaries that already use Markdown newlines, headings, or lists.
 */
const formattedMarkdown = computed(() => {
  const raw = (props.text ?? '').trim();
  if (!raw) return '';

  // Already multi-line or contains Markdown structure -> pass straight to AeMarkdown
  if (raw.includes('\n') || /^#{1,6}\s|^\s*[-*]\s|\*\*|```/.test(raw)) {
    return raw;
  }

  let out = raw;

  // Turn inline bullet glyphs (" • ") into real Markdown bullets
  if (out.includes(' • ')) {
    const parts = out.split(/\s+•\s+/).map((p) => p.trim()).filter(Boolean);
    if (parts.length > 1) {
      return `${parts[0]}\n\n${parts.slice(1).map((p) => `- ${p}`).join('\n')}`;
    }
  }

  // Turn inline numbered clauses (" 1) ... 2) ..." or " (1) ... (2) ...") into a Markdown list
  if (/\s(?:\(1\)|1\))\s/.test(out) && /\s(?:\(2\)|2\))\s/.test(out)) {
    out = out.replace(/\s+(?:\((\d+)\)|(\d+)\))\s+/g, (_m, a: string, b: string) => `\n${a || b}. `);
    return out;
  }

  // Break common section prefixes inside long single-line summaries (>240 chars)
  if (out.length > 240) {
    out = out.replace(
      /\.\s+(Changes|What changed|Highlights|Verification|Testing|Tests|Files|Notes|Summary|Fix|Root cause):\s+/gi,
      '.\n\n**$1:** '
    );
  }

  return out;
});

function measureOverflow() {
  const el = bodyEl.value;
  if (!el) {
    overflows.value = false;
    return;
  }
  overflows.value = el.scrollHeight > props.collapsedHeight + 12;
}

watch(
  () => props.text,
  () => {
    expanded.value = Boolean(props.defaultExpanded);
    void nextTick(measureOverflow);
  }
);

let ro: ResizeObserver | null = null;
onMounted(() => {
  void nextTick(measureOverflow);
  if (typeof ResizeObserver !== 'undefined' && bodyEl.value) {
    ro = new ResizeObserver(() => measureOverflow());
    ro.observe(bodyEl.value);
  }
});

onUnmounted(() => {
  ro?.disconnect();
  ro = null;
});
</script>

<template>
  <div v-if="formattedMarkdown" class="review-summary">
    <div
      ref="bodyEl"
      class="review-summary__body"
      :class="{
        'review-summary__body--clamped': overflows && !expanded,
      }"
      :style="overflows && !expanded ? { maxHeight: `${collapsedHeight}px` } : undefined"
    >
      <AeMarkdown :text="formattedMarkdown" />
      <div v-if="overflows && !expanded" class="review-summary__fade" aria-hidden="true" />
    </div>
    <button
      v-if="overflows"
      type="button"
      class="review-summary__toggle"
      @click="expanded = !expanded"
    >
      <span>{{ expanded ? 'Show less' : 'Show full summary' }}</span>
      <svg
        viewBox="0 0 12 12"
        width="10"
        height="10"
        fill="none"
        class="review-summary__chev"
        :class="{ 'review-summary__chev--open': expanded }"
        aria-hidden="true"
      >
        <path
          d="M2.5 4.5L6 8l3.5-3.5"
          stroke="currentColor"
          stroke-width="1.4"
          stroke-linecap="round"
          stroke-linejoin="round"
        />
      </svg>
    </button>
  </div>
</template>

<style scoped>
.review-summary {
  display: flex;
  flex-direction: column;
  align-items: flex-start;
  gap: 4px;
  min-width: 0;
  width: 100%;
}

.review-summary__body {
  position: relative;
  width: 100%;
  min-width: 0;
  font-size: 13px;
  line-height: 1.55;
  color: var(--ae-text-secondary);
}

.review-summary__body--clamped {
  overflow: hidden;
}

.review-summary__fade {
  position: absolute;
  left: 0;
  right: 0;
  bottom: 0;
  height: 36px;
  pointer-events: none;
  background: linear-gradient(
    to bottom,
    transparent,
    var(--ae-bg-surface, #111622) 92%
  );
}

.review-summary__toggle {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  padding: 2px 0;
  border: none;
  background: transparent;
  color: var(--ae-accent-primary, #60a5fa);
  font-size: 11.5px;
  font-weight: 550;
  cursor: pointer;
}

.review-summary__toggle:hover {
  text-decoration: underline;
}

.review-summary__chev {
  transition: transform 160ms ease;
}

.review-summary__chev--open {
  transform: rotate(180deg);
}

.review-summary__body :deep(h1),
.review-summary__body :deep(h2),
.review-summary__body :deep(h3),
.review-summary__body :deep(h4) {
  margin: 8px 0 4px;
  font-size: 13px;
  font-weight: 650;
  color: var(--ae-text-primary);
}

.review-summary__body :deep(h1:first-child),
.review-summary__body :deep(h2:first-child),
.review-summary__body :deep(h3:first-child),
.review-summary__body :deep(p:first-child),
.review-summary__body :deep(ul:first-child),
.review-summary__body :deep(ol:first-child) {
  margin-top: 0;
}

.review-summary__body :deep(p) {
  margin: 0 0 6px;
}

.review-summary__body :deep(p:last-child),
.review-summary__body :deep(ul:last-child),
.review-summary__body :deep(ol:last-child) {
  margin-bottom: 0;
}

.review-summary__body :deep(ul),
.review-summary__body :deep(ol) {
  margin: 4px 0 6px;
  padding-left: 18px;
}

.review-summary__body :deep(li) {
  margin: 2px 0;
}
</style>
