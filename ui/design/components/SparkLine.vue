<script setup lang="ts">
import { computed } from 'vue';

const props = withDefaults(
  defineProps<{ points: number[]; tone?: 'emerald' | 'amber' | 'rose'; width?: number; height?: number }>(),
  { tone: 'emerald', width: 92, height: 24 }
);

const path = computed(() => {
  const pts = props.points;
  if (pts.length < 2) return '';
  const w = props.width;
  const h = props.height;
  const step = w / (pts.length - 1);
  return pts
    .map((p, i) => `${i === 0 ? 'M' : 'L'}${(i * step).toFixed(1)},${(h - (p / 100) * (h - 2) - 1).toFixed(1)}`)
    .join(' ');
});

const area = computed(() => (path.value ? `${path.value} L${props.width},${props.height} L0,${props.height} Z` : ''));
</script>

<template>
  <svg
    v-if="path"
    class="spark"
    :class="`spark--${tone}`"
    :width="width"
    :height="height"
    :viewBox="`0 0 ${width} ${height}`"
    role="img"
    aria-hidden="true"
  >
    <path class="spark__area" :d="area" />
    <path class="spark__line" :d="path" fill="none" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round" />
  </svg>
  <span v-else class="spark-empty mono">—</span>
</template>

<style scoped>
.spark {
  --spark: var(--ae-emerald-fg);
  display: block;
  overflow: visible;
}

.spark--emerald { --spark: var(--ae-emerald-fg); }
.spark--amber { --spark: var(--ae-amber-fg); }
.spark--rose { --spark: var(--ae-rose-fg); }

.spark__line {
  stroke: var(--spark);
}

.spark__area {
  fill: var(--spark);
  opacity: 0.12;
}

.spark-empty {
  font-size: var(--ae-text-xs);
  color: var(--ae-text-muted);
}
</style>
