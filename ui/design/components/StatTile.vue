<script setup lang="ts">
withDefaults(
  defineProps<{
    label: string;
    value: string;
    unit?: string;
    hint?: string;
    tone?: 'neutral' | 'emerald' | 'amber' | 'rose';
    active?: boolean;
    clickable?: boolean;
  }>(),
  { tone: 'neutral', active: false, clickable: false }
);
</script>

<template>
  <component
    :is="clickable ? 'button' : 'div'"
    :type="clickable ? 'button' : undefined"
    class="stat-tile"
    :class="[`stat-tile--${tone}`, { 'stat-tile--active': active, 'stat-tile--clickable': clickable }]"
  >
    <span class="stat-tile__label">{{ label }}</span>
    <span class="stat-tile__value mono tabular">
      {{ value }}<span v-if="unit" class="stat-tile__unit">{{ unit }}</span>
    </span>
    <span v-if="hint" class="stat-tile__hint">{{ hint }}</span>
  </component>
</template>

<style scoped>
.stat-tile {
  display: flex;
  flex-direction: column;
  gap: 3px;
  min-width: 0;
  padding: 12px 14px;
  text-align: left;
  font: inherit;
  color: inherit;
  background: var(--ae-bg-surface);
  border: 1px solid var(--ae-border-subtle);
  border-radius: var(--ae-radius-md);
  box-shadow: var(--ae-shadow-card);
  transition:
    border-color var(--ae-duration-fast) var(--ae-ease-standard),
    background-color var(--ae-duration-fast) var(--ae-ease-standard);
}

.stat-tile--clickable {
  cursor: pointer;
}

.stat-tile--clickable:hover {
  background: var(--ae-bg-surface-hover);
  border-color: var(--ae-border-strong);
}

.stat-tile--active {
  border-color: var(--ae-accent-border);
  background: var(--ae-accent-primary-soft);
}

.stat-tile__label {
  font-size: var(--ae-text-2xs);
  font-weight: 550;
  letter-spacing: 0.05em;
  text-transform: uppercase;
  color: var(--ae-text-muted);
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
}

.stat-tile__value {
  font-size: 1.375rem;
  font-weight: 600;
  line-height: 1.15;
  letter-spacing: -0.01em;
  color: var(--ae-text-primary);
}

.stat-tile--emerald .stat-tile__value { color: var(--ae-emerald-fg); }
.stat-tile--amber .stat-tile__value { color: var(--ae-amber-fg); }
.stat-tile--rose .stat-tile__value { color: var(--ae-rose-fg); }

.stat-tile__unit {
  font-size: var(--ae-text-sm);
  font-weight: 500;
  color: var(--ae-text-muted);
  margin-left: 3px;
}

.stat-tile__hint {
  font-size: var(--ae-text-xs);
  color: var(--ae-text-muted);
  line-height: 1.35;
}
</style>
