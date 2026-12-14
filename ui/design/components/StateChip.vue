<script setup lang="ts">
// Status is never colour-alone: every chip carries a dot AND its label. MetroDeck's
// indigo (#8B7DFF) and cyan (#58B4FF) sit only ~14 ΔE apart, so the text is load-bearing.
import type { Health } from '../mock/fleet';
import { HEALTH_LABEL, healthTone } from '../mock/fleet';
import StatusDot from './StatusDot.vue';

defineProps<{ health: Health }>();
</script>

<template>
  <span class="state-chip" :class="`state-chip--${healthTone(health)}`">
    <StatusDot :health="health" />
    {{ HEALTH_LABEL[health] }}
  </span>
</template>

<style scoped>
.state-chip {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  padding: 2px 9px 2px 7px;
  border-radius: var(--ae-radius-full);
  border: 1px solid var(--ae-slate-border);
  background: var(--ae-slate-bg);
  color: var(--ae-slate-fg);
  font-size: var(--ae-text-2xs);
  font-weight: 550;
  letter-spacing: 0.01em;
  white-space: nowrap;
}

.state-chip--emerald {
  color: var(--ae-emerald-fg);
  background: var(--ae-emerald-bg);
  border-color: var(--ae-emerald-border);
}

.state-chip--amber {
  color: var(--ae-amber-fg);
  background: var(--ae-amber-bg);
  border-color: var(--ae-amber-border);
}

.state-chip--rose {
  color: var(--ae-rose-fg);
  background: var(--ae-rose-bg);
  border-color: var(--ae-rose-border);
}

.state-chip--cyan {
  color: var(--ae-cyan-fg);
  background: var(--ae-cyan-bg);
  border-color: var(--ae-cyan-border);
}
</style>
