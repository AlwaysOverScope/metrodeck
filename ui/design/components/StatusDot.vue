<script setup lang="ts">
import type { Health } from '../mock/fleet';
import { healthTone } from '../mock/fleet';

const props = defineProps<{ health: Health }>();
const tone = () => healthTone(props.health);
</script>

<template>
  <span
    class="status-dot"
    :class="[`status-dot--${tone()}`, { 'status-dot--live': health === 'healthy' || health === 'installing' }]"
    aria-hidden="true"
  />
</template>

<style scoped>
.status-dot {
  --dot: var(--ae-text-muted);
  position: relative;
  flex: none;
  width: 7px;
  height: 7px;
  border-radius: var(--ae-radius-full);
  background: var(--dot);
}

.status-dot--emerald { --dot: var(--ae-emerald-fg); }
.status-dot--amber { --dot: var(--ae-amber-fg); }
.status-dot--rose { --dot: var(--ae-rose-fg); }
.status-dot--cyan { --dot: var(--ae-cyan-fg); }
.status-dot--muted { --dot: var(--ae-text-muted); }

.status-dot--live::after {
  content: '';
  position: absolute;
  inset: -3px;
  border-radius: var(--ae-radius-full);
  border: 1px solid var(--dot);
  opacity: 0.45;
  animation: dot-ring 2.4s var(--ae-ease-out-expo) infinite;
}

@keyframes dot-ring {
  0% { transform: scale(0.6); opacity: 0.5; }
  70% { transform: scale(1.25); opacity: 0; }
  100% { opacity: 0; }
}

@media (prefers-reduced-motion: reduce) {
  .status-dot--live::after { animation: none; opacity: 0.3; }
}
</style>
