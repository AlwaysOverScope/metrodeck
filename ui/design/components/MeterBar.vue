<script setup lang="ts">
withDefaults(
  defineProps<{
    label: string;
    value: number;
    readout: string;
    tone?: 'emerald' | 'amber' | 'rose' | 'indigo';
    compact?: boolean;
  }>(),
  { tone: 'indigo', compact: false }
);
</script>

<template>
  <div class="meter" :class="{ 'meter--compact': compact }">
    <div class="meter__head">
      <span class="meter__label">{{ label }}</span>
      <span class="meter__readout mono tabular">{{ readout }}</span>
    </div>
    <div class="ae-meter">
      <div
        class="ae-meter__fill"
        :class="`ae-meter__fill--${tone}`"
        :style="{ width: `${Math.max(0, Math.min(100, value))}%` }"
      />
    </div>
  </div>
</template>

<style scoped>
.meter {
  display: flex;
  flex-direction: column;
  gap: 5px;
  min-width: 0;
}

.meter__head {
  display: flex;
  align-items: baseline;
  justify-content: space-between;
  gap: 8px;
}

.meter__label {
  font-size: var(--ae-text-2xs);
  font-weight: 550;
  letter-spacing: 0.04em;
  text-transform: uppercase;
  color: var(--ae-text-muted);
}

.meter__readout {
  font-size: var(--ae-text-xs);
  color: var(--ae-text-secondary);
}

.meter--compact .meter__head {
  gap: 6px;
}
</style>
