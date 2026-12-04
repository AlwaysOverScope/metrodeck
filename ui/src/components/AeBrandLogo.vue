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

const gradId = `md-monolith-grad-${++nextLogoId}`;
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
      <linearGradient :id="gradId" x1="22" y1="14" x2="52" y2="52" gradientUnits="userSpaceOnUse">
        <stop offset="0%" style="stop-color: var(--ae-accent-primary, #8b7dff)" />
        <stop offset="100%" style="stop-color: var(--ae-accent-voice, #c0b0ff)" />
      </linearGradient>
    </defs>
    <rect
      v-if="!props.frameless"
      x="2.5"
      y="2.5"
      width="59"
      height="59"
      rx="15"
      class="md-brand-logo__tile"
      stroke-width="2.5"
    />
    <!-- Left Chamfered Monolith -->
    <path
      d="M13 17C13 15.3 14.3 14 16 14H17.5L22.5 19V47C22.5 48.7 21.2 50 19.5 50H16C14.3 50 13 48.7 13 47V17Z"
      class="md-brand-logo__ink"
    />
    <!-- Center Deck Monolith -->
    <rect
      x="27.25"
      y="24"
      width="9.5"
      height="26"
      rx="3.2"
      :fill="`url(#${gradId})`"
    />
    <!-- Right Chamfered Monolith -->
    <path
      d="M41.5 19L46.5 14H48C49.7 14 51 15.3 51 17V47C51 48.7 49.7 50 48 50H44.5C42.8 50 41.5 48.7 41.5 47V19Z"
      :fill="`url(#${gradId})`"
    />
    <!-- Live Signal Beacon -->
    <circle cx="32" cy="16.5" r="4.6" class="md-brand-logo__core" />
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

.md-brand-logo__ink {
  fill: var(--ae-text-primary, #f3f4fa);
}

.md-brand-logo__core {
  fill: var(--ae-emerald-fg, #34d399);
}
</style>
