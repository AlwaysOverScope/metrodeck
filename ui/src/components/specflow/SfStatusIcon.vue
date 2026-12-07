<script setup lang="ts">
import type { SpecFlowStatus } from '@/types/specflow';

withDefaults(
  defineProps<{
    status: SpecFlowStatus;
    size?: number;
  }>(),
  { size: 14 }
);
</script>

<template>
  <span
    class="sf-st-icon"
    :class="`sf-st-icon--${status}`"
    :title="
      status === 'needs_input'
        ? 'Needs Input'
        : status === 'ready_review'
          ? 'Ready for Review'
          : status === 'chewing'
            ? 'Chewing'
            : status === 'draft'
              ? 'Draft'
              : 'Completed'
    "
  >
    <svg v-if="status === 'needs_input'" viewBox="0 0 16 16" :width="size" :height="size" fill="none">
      <circle cx="8" cy="8" r="6.2" stroke="currentColor" stroke-width="1.5" />
      <path d="M8 4.6v3.9" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" />
      <circle cx="8" cy="11.2" r="0.9" fill="currentColor" />
    </svg>
    <svg v-else-if="status === 'ready_review'" viewBox="0 0 16 16" :width="size" :height="size" fill="none">
      <circle cx="8" cy="8" r="6.2" stroke="currentColor" stroke-width="1.5" />
      <path
        d="M5.3 8.2 7.2 10.1 10.9 6.1"
        stroke="currentColor"
        stroke-width="1.6"
        stroke-linecap="round"
        stroke-linejoin="round"
      />
    </svg>
    <svg v-else-if="status === 'chewing'" class="sf-spin" viewBox="0 0 16 16" :width="size" :height="size" fill="none">
      <circle cx="8" cy="8" r="5.8" stroke="currentColor" stroke-opacity="0.24" stroke-width="1.6" />
      <path d="M8 2.2A5.8 5.8 0 0 1 13.8 8" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" />
    </svg>
    <svg v-else-if="status === 'draft'" viewBox="0 0 16 16" :width="size" :height="size" fill="none">
      <circle cx="8" cy="8" r="5.8" stroke="currentColor" stroke-width="1.4" stroke-dasharray="2.6 2.3" />
    </svg>
    <svg v-else viewBox="0 0 16 16" :width="size" :height="size" fill="none">
      <path
        d="M3.5 8.4 6.5 11.4 12.6 5"
        stroke="currentColor"
        stroke-width="1.6"
        stroke-linecap="round"
        stroke-linejoin="round"
      />
    </svg>
  </span>
</template>

<style scoped>
.sf-st-icon {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  flex-shrink: 0;
}
.sf-st-icon--needs_input {
  color: var(--ae-amber-fg, #f5bf42);
  animation: sf-pulse 1.3s ease-in-out infinite;
}
.sf-st-icon--ready_review {
  color: var(--ae-emerald-fg, #34d399);
}
.sf-st-icon--chewing {
  color: var(--ae-sky-fg, #58b4ff);
}
.sf-st-icon--draft {
  color: var(--ae-accent-primary, #8b7dff);
  opacity: 0.85;
}
.sf-st-icon--completed {
  color: var(--ae-text-muted);
  opacity: 0.55;
}
.sf-spin {
  animation: sf-spin 1.1s linear infinite;
}
@keyframes sf-pulse {
  0%, 100% { opacity: 1; }
  50% { opacity: 0.35; }
}
@keyframes sf-spin {
  to { transform: rotate(360deg); }
}
</style>
