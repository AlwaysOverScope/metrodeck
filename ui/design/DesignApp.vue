<script setup lang="ts">
import { computed, ref, watchEffect } from 'vue';
import BaselineMachines from './concepts/BaselineMachines.vue';
import FleetConsole from './concepts/FleetConsole.vue';
import CapacityGrid from './concepts/CapacityGrid.vue';
import DenseTable from './concepts/DenseTable.vue';

const CONCEPTS = [
  {
    key: 'baseline',
    label: 'Baseline (today)',
    component: BaselineMachines,
    tagline: 'What ships now, rebuilt from the same mock fleet',
    notes: [
      'Four stacked sections repeat the same card markup; Direct Machines and VM Orchestrators are byte-for-byte the same 60 lines twice over.',
      'Up to nine pills per card — mode, daemon, strict, policy, SSH, auth, then every driver — so nothing reads as more important than anything else.',
      'The segmented filter (All / Hosts & VMs / Nodes / UPS) does not visibly map to the sections below it.',
      'Four competing header buttons: Test, Legacy Host, Host This Machine, Add Machine.',
      'No capacity anywhere on a machine card, so the page cannot answer "where should this build run?".',
    ],
  },
  {
    key: 'console',
    label: 'A · Fleet Console',
    component: FleetConsole,
    tagline: 'One list, faceted rail, sticky detail pane',
    notes: [
      'One machine model. Role is a facet in the left rail, not four page sections you scroll past.',
      'Rows carry the five facts that matter: identity, state, CPU trend, free memory, running agents.',
      'Everything that used to be a pill moved into the detail pane, where it has room and a label.',
      'Stat tiles up top answer the offload question before you read a single row; "Needs attention" is a filter, not just a number.',
      'Scales to 50 machines without the page getting taller than the screen.',
    ],
  },
  {
    key: 'grid',
    label: 'B · Capacity Grid',
    component: CapacityGrid,
    tagline: 'Familiar cards, fixed anatomy',
    notes: [
      'Keeps the card grid people already know, but every card has the same four slots: identity, address, capacity, work.',
      'Pill cloud replaced by two meters and one availability line, so cards are uniform height and scan down the column.',
      'Fleet CPU / memory bar at the top is the one aggregate worth a chart.',
      'Probe and Settings only appear on hover, so the resting card is data, not buttons.',
      'Group by role or by state — "by state" is the triage view.',
    ],
  },
  {
    key: 'table',
    label: 'C · Operator Table',
    component: DenseTable,
    tagline: 'Sortable, comparable, expands in place',
    notes: [
      'Sort by free cores to pick an offload target in one glance — the thing the current page cannot do at all.',
      'Every machine on one screen; columns compare down instead of cards comparing across.',
      'Rows expand in place rather than opening a drawer that covers the list.',
      '"Offload targets only" collapses the fleet to hosts actually accepting work.',
      'Best at 20+ machines; weakest on a phone, where A or B wins.',
    ],
  },
] as const;

type ConceptKey = (typeof CONCEPTS)[number]['key'];

const PRESETS = [
  'oled-ink',
  'led-ink',
  'neutral-studio',
  'obsidian-glass',
  'metro-signal',
  'warm-carbon',
  'nordic-slate',
  'tactical-phosphor',
] as const;

const WIDTHS = [
  { key: 'full', label: 'Full', px: null },
  { key: 'desktop', label: 'Desktop 1440', px: 1440 },
  { key: 'laptop', label: 'Laptop 1180', px: 1180 },
  { key: 'tablet', label: 'Tablet 820', px: 820 },
  { key: 'phone', label: 'Phone 412', px: 412 },
] as const;

const concept = ref<ConceptKey>('console');
const theme = ref<'dark' | 'light'>('dark');
const preset = ref<(typeof PRESETS)[number]>('obsidian-glass');
const width = ref<(typeof WIDTHS)[number]['key']>('full');
const notesOpen = ref(true);

const active = computed(() => CONCEPTS.find((c) => c.key === concept.value)!);
const frameWidth = computed(() => WIDTHS.find((w) => w.key === width.value)?.px ?? null);

watchEffect(() => {
  const root = document.documentElement;
  root.setAttribute('data-theme', theme.value);
  root.setAttribute('data-theme-preset', preset.value);
});
</script>

<template>
  <div class="lab">
    <header class="lab__bar">
      <div class="lab__brand">
        <span class="lab__brand-mark" aria-hidden="true" />
        <span class="lab__brand-text">Machines · Design Lab</span>
      </div>

      <nav class="lab__tabs" aria-label="Design concept">
        <button
          v-for="c in CONCEPTS"
          :key="c.key"
          type="button"
          class="lab__tab"
          :class="{ 'lab__tab--active': concept === c.key }"
          @click="concept = c.key"
        >
          {{ c.label }}
        </button>
      </nav>

      <div class="lab__controls">
        <div class="lab__toggle" role="group" aria-label="Theme">
          <button
            type="button"
            :class="{ 'lab__toggle-btn--on': theme === 'dark' }"
            class="lab__toggle-btn"
            @click="theme = 'dark'"
          >
            Dark
          </button>
          <button
            type="button"
            :class="{ 'lab__toggle-btn--on': theme === 'light' }"
            class="lab__toggle-btn"
            @click="theme = 'light'"
          >
            Light
          </button>
        </div>

        <select v-model="preset" class="lab__select" aria-label="Theme preset">
          <option v-for="p in PRESETS" :key="p" :value="p">{{ p }}</option>
        </select>

        <select v-model="width" class="lab__select" aria-label="Viewport width">
          <option v-for="w in WIDTHS" :key="w.key" :value="w.key">{{ w.label }}</option>
        </select>

        <button type="button" class="lab__toggle-btn lab__notes-btn" @click="notesOpen = !notesOpen">
          {{ notesOpen ? 'Hide notes' : 'Notes' }}
        </button>
      </div>
    </header>

    <div v-if="notesOpen" class="lab__notes">
      <div class="lab__notes-head">
        <h2>{{ active.label }}</h2>
        <p>{{ active.tagline }}</p>
      </div>
      <ul>
        <li v-for="(n, i) in active.notes" :key="i">{{ n }}</li>
      </ul>
    </div>

    <main class="lab__stage">
      <div
        class="lab__frame"
        :class="{ 'lab__frame--bounded': frameWidth !== null }"
        :style="frameWidth ? { width: `${frameWidth}px` } : undefined"
      >
        <div class="lab__canvas">
          <component :is="active.component" :key="active.key" />
        </div>
      </div>
    </main>
  </div>
</template>

<style scoped>
.lab {
  min-height: 100vh;
  display: flex;
  flex-direction: column;
  background: var(--ae-bg-canvas);
}

.lab__bar {
  position: sticky;
  top: 0;
  z-index: 20;
  display: flex;
  align-items: center;
  gap: 16px;
  flex-wrap: wrap;
  padding: 10px 18px;
  background: var(--ae-bg-chrome);
  border-bottom: 1px solid var(--ae-border-subtle);
  backdrop-filter: blur(12px);
}

.lab__brand {
  display: flex;
  align-items: center;
  gap: 8px;
}

.lab__brand-mark {
  width: 9px;
  height: 9px;
  border-radius: 2px;
  background: var(--ae-accent-primary);
}

.lab__brand-text {
  font-size: var(--ae-text-xs);
  font-weight: 600;
  letter-spacing: 0.04em;
  text-transform: uppercase;
  color: var(--ae-text-secondary);
  white-space: nowrap;
}

.lab__tabs {
  display: flex;
  gap: 2px;
  padding: 2px;
  border-radius: var(--ae-radius-sm);
  background: var(--ae-bg-sunken);
  border: 1px solid var(--ae-border-subtle);
}

.lab__tab {
  padding: 6px 12px;
  border: 0;
  border-radius: var(--ae-radius-xs);
  background: none;
  color: var(--ae-text-muted);
  font: inherit;
  font-size: var(--ae-text-xs);
  font-weight: 550;
  white-space: nowrap;
  cursor: pointer;
  transition: all var(--ae-duration-fast) var(--ae-ease-standard);
}

.lab__tab:hover {
  color: var(--ae-text-primary);
}

.lab__tab--active {
  background: var(--ae-bg-elevated);
  color: var(--ae-text-primary);
  box-shadow: var(--ae-shadow-card);
}

.lab__controls {
  display: flex;
  align-items: center;
  gap: 8px;
  margin-left: auto;
  flex-wrap: wrap;
}

.lab__toggle {
  display: flex;
  gap: 2px;
  padding: 2px;
  border-radius: var(--ae-radius-sm);
  background: var(--ae-bg-sunken);
  border: 1px solid var(--ae-border-subtle);
}

.lab__toggle-btn {
  padding: 5px 10px;
  border: 0;
  border-radius: var(--ae-radius-xs);
  background: none;
  color: var(--ae-text-muted);
  font: inherit;
  font-size: var(--ae-text-2xs);
  font-weight: 550;
  cursor: pointer;
}

.lab__toggle-btn--on {
  background: var(--ae-bg-elevated);
  color: var(--ae-text-primary);
}

.lab__notes-btn {
  border: 1px solid var(--ae-border-subtle);
  padding: 6px 11px;
}

.lab__select {
  height: 28px;
  padding: 0 8px;
  border-radius: var(--ae-radius-sm);
  border: 1px solid var(--ae-border-subtle);
  background: var(--ae-bg-surface);
  color: var(--ae-text-secondary);
  font: inherit;
  font-size: var(--ae-text-2xs);
  cursor: pointer;
}

.lab__notes {
  padding: 14px 18px;
  background: var(--ae-bg-sunken);
  border-bottom: 1px solid var(--ae-border-subtle);
}

.lab__notes-head {
  display: flex;
  align-items: baseline;
  gap: 10px;
  flex-wrap: wrap;
}

.lab__notes-head h2 {
  margin: 0;
  font-size: var(--ae-text-sm);
  font-weight: 650;
  color: var(--ae-text-primary);
}

.lab__notes-head p {
  margin: 0;
  font-size: var(--ae-text-xs);
  color: var(--ae-text-muted);
}

.lab__notes ul {
  margin: 8px 0 0;
  padding-left: 18px;
  columns: 2;
  column-gap: 28px;
}

.lab__notes li {
  font-size: var(--ae-text-xs);
  line-height: 1.55;
  color: var(--ae-text-secondary);
  margin-bottom: 4px;
  break-inside: avoid;
}

.lab__stage {
  flex: 1;
  display: flex;
  justify-content: center;
  padding: 22px 18px 64px;
  background-image: var(--ae-bg-canvas-glow);
}

.lab__frame {
  width: 100%;
  max-width: var(--ae-content-max);
}

.lab__frame--bounded {
  border: 1px solid var(--ae-border-default);
  border-radius: var(--ae-radius-lg);
  background: var(--ae-bg-canvas);
  overflow: hidden;
  box-shadow: var(--ae-shadow-popover);
  max-width: 100%;
}

.lab__canvas {
  padding: 22px;
}

@media (max-width: 1000px) {
  .lab__notes ul {
    columns: 1;
  }
}
</style>
