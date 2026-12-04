<script lang="ts">
let nextLogoId = 0;
</script>

<script setup lang="ts">
const props = withDefaults(
  defineProps<{
    size?: number | string;
    frameless?: boolean;
  }>(),
  {
    size: 20,
    frameless: false,
  }
);

const gradId = `md-prong-grad-${++nextLogoId}`;
</script>

<template>
  <svg
    class="md-brand-logo"
    :width="props.size"
    :height="props.size"
    viewBox="0 0 64 64"
    fill="none"
    xmlns="http://www.w3.org/2000/svg"
    aria-hidden="true"
  >
    <defs>
      <linearGradient :id="gradId" x1="10" y1="12" x2="54" y2="52" gradientUnits="userSpaceOnUse">
        <stop offset="0%" style="stop-color: var(--ae-accent-primary, #8b7dff)" />
        <stop offset="100%" style="stop-color: var(--ae-accent-voice, #b39dff)" />
      </linearGradient>
    </defs>
    <rect
      v-if="!props.frameless"
      x="2.5"
      y="2.5"
      width="59"
      height="59"
      rx="14"
      class="md-brand-logo__tile"
      stroke-width="3"
    />
    <circle cx="32" cy="32" r="19" :stroke="`url(#${gradId})`" stroke-width="7.5" />
    <rect x="29.75" y="4" width="4.5" height="12.5" rx="1.2" class="md-brand-logo__prong" />
    <rect x="29.75" y="47.5" width="4.5" height="12.5" rx="1.2" class="md-brand-logo__prong" />
    <rect x="4" y="29.75" width="12.5" height="4.5" rx="1.2" class="md-brand-logo__prong" />
    <rect x="47.5" y="29.75" width="12.5" height="4.5" rx="1.2" class="md-brand-logo__prong" />
    <circle cx="32" cy="32" r="8.5" class="md-brand-logo__core" />
  </svg>
</template>

<style scoped>
.md-brand-logo {
  display: block;
  flex-shrink: 0;
}

.md-brand-logo__tile {
  fill: var(--ae-bg-surface, #101116);
  stroke: var(--ae-border-default, rgba(255, 255, 255, 0.16));
}

.md-brand-logo__prong {
  fill: var(--ae-accent-primary, #8b7dff);
}

.md-brand-logo__core {
  fill: var(--ae-emerald-fg, #34d399);
}
</style>
