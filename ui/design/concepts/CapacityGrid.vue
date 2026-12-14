<script setup lang="ts">
/**
 * Concept B — Capacity Grid.
 *
 * Keeps the familiar card grid but fixes the card itself: a fixed 4-slot anatomy
 * (identity / state / capacity / work) instead of a wrapping pill cloud, so every
 * card is the same height and the same facts live in the same place on all of them.
 * "This machine" is a featured card rather than its own page section.
 */
import { computed, ref } from 'vue';
import {
  FLEET,
  ROLE_LABEL,
  AVAILABILITY_LABEL,
  loadTone,
  pct,
  type Machine,
  type MachineRole,
} from '../mock/fleet';
import MachineIcon from '../components/MachineIcon.vue';
import StateChip from '../components/StateChip.vue';
import MeterBar from '../components/MeterBar.vue';
import SparkLine from '../components/SparkLine.vue';

const group = ref<'role' | 'state'>('role');
const hideOffline = ref(false);

const visible = computed(() => FLEET.filter((m) => (hideOffline.value ? m.health !== 'offline' : true)));

const self = computed(() => visible.value.filter((m) => m.role === 'self'));

const sections = computed(() => {
  if (group.value === 'state') {
    const attention = visible.value.filter(
      (m) => m.role !== 'self' && ['degraded', 'warning', 'critical', 'failed', 'offline', 'installing'].includes(m.health)
    );
    const ok = visible.value.filter((m) => m.role !== 'self' && !attention.includes(m));
    return [
      { key: 'attention', label: 'Needs attention', hint: 'Degraded, offline or mid-install', items: attention },
      { key: 'ok', label: 'Healthy', hint: 'Reachable and accepting work', items: ok },
    ].filter((s) => s.items.length);
  }
  const order: { role: MachineRole; hint: string }[] = [
    { role: 'host', hint: 'Agents run directly on the machine filesystem' },
    { role: 'orchestrator', hint: 'Provision an isolated VM or container per session' },
    { role: 'node', hint: 'Telemetry only — not an agent target' },
    { role: 'ups', hint: 'Power protection and shutdown policy' },
  ];
  return order
    .map((o) => ({
      key: o.role,
      label: `${ROLE_LABEL[o.role]}s`.replace('This machines', 'This machine'),
      hint: o.hint,
      items: visible.value.filter((m) => m.role === o.role),
    }))
    .filter((s) => s.items.length);
});

function ramPct(m: Machine): number {
  return m.capacity ? pct(m.capacity.ramUsedGb, m.capacity.ramTotalGb) : 0;
}

function availabilityTone(m: Machine): 'emerald' | 'amber' | 'rose' | 'muted' {
  if (m.availability === 'active') return 'emerald';
  if (m.availability === 'draining' || m.availability === 'idle_only') return 'amber';
  if (m.availability === 'paused' || m.availability === 'cut_off') return 'rose';
  return 'muted';
}

function availabilityText(m: Machine): string {
  if (m.availability === 'idle_only' && m.ownerPresent) return 'Waiting — owner active';
  return AVAILABILITY_LABEL[m.availability];
}

const totals = computed(() => {
  const live = visible.value.filter((m) => m.capacity && (m.health === 'healthy' || m.health === 'degraded'));
  const cores = live.reduce((n, m) => n + (m.capacity?.cores ?? 0), 0);
  const used = live.reduce((n, m) => n + ((m.capacity?.cores ?? 0) * (m.capacity?.cpuPct ?? 0)) / 100, 0);
  const ramTotal = live.reduce((n, m) => n + (m.capacity?.ramTotalGb ?? 0), 0);
  const ramUsed = live.reduce((n, m) => n + (m.capacity?.ramUsedGb ?? 0), 0);
  return {
    cores,
    coresUsed: Math.round(used),
    ramTotal: Math.round(ramTotal),
    ramUsed: Math.round(ramUsed),
    cpuPct: cores ? Math.round((used / cores) * 100) : 0,
    ramPct: ramTotal ? Math.round((ramUsed / ramTotal) * 100) : 0,
  };
});
</script>

<template>
  <div class="grid-view">
    <header class="grid-head">
      <div>
        <h1 class="ae-page-title">Machines</h1>
        <p class="grid-head__sub">
          {{ visible.length }} machines · {{ totals.cores - totals.coresUsed }} of {{ totals.cores }} cores and
          {{ totals.ramTotal - totals.ramUsed }} of {{ totals.ramTotal }} GB available for offload
        </p>
      </div>
      <div class="grid-head__actions">
        <div class="ae-segmented">
          <button
            type="button"
            class="ae-segmented__btn"
            :class="{ 'ae-segmented__btn--active': group === 'role' }"
            @click="group = 'role'"
          >
            By role
          </button>
          <button
            type="button"
            class="ae-segmented__btn"
            :class="{ 'ae-segmented__btn--active': group === 'state' }"
            @click="group = 'state'"
          >
            By state
          </button>
        </div>
        <button
          type="button"
          class="ae-btn ae-btn--ghost"
          :class="{ 'ae-btn--ghost-on': hideOffline }"
          @click="hideOffline = !hideOffline"
        >
          {{ hideOffline ? 'Showing online' : 'Hide offline' }}
        </button>
        <button type="button" class="ae-btn ae-btn--primary">Add machine</button>
      </div>
    </header>

    <!-- Fleet capacity: the one aggregate worth a bar, so the page answers
         "can I offload right now?" before you read any single card. -->
    <div class="fleet-bar">
      <div class="fleet-bar__item">
        <MeterBar
          label="Fleet CPU"
          :value="totals.cpuPct"
          :readout="`${totals.coresUsed} / ${totals.cores} cores busy`"
          :tone="loadTone(totals.cpuPct)"
        />
      </div>
      <div class="fleet-bar__item">
        <MeterBar
          label="Fleet memory"
          :value="totals.ramPct"
          :readout="`${totals.ramUsed} / ${totals.ramTotal} GB in use`"
          :tone="loadTone(totals.ramPct)"
        />
      </div>
    </div>

    <section v-if="self.length" class="grid-section">
      <div class="grid-section__head">
        <h2 class="grid-section__label">This machine</h2>
        <p class="grid-section__hint">Hosting is on — reachable over Tailscale with account sign-in</p>
        <button type="button" class="ae-btn ae-btn--ghost ae-btn--sm">Hosting settings</button>
      </div>
      <div class="card-grid">
        <article
          v-for="m in self"
          :key="m.id"
          class="mcard mcard--featured"
          tabindex="0"
        >
          <header class="mcard__head">
            <MachineIcon :os="m.os" />
            <h3 class="mcard__name">{{ m.name }}</h3>
            <StateChip :health="m.health" />
          </header>
          <p class="mcard__meta mono">{{ m.endpoint }}</p>
          <div class="mcard__meters">
            <MeterBar
              v-if="m.capacity"
              label="CPU"
              :value="m.capacity.cpuPct"
              :readout="`${m.capacity.cpuPct}% · ${m.capacity.cores} cores`"
              :tone="loadTone(m.capacity.cpuPct)"
              compact
            />
            <MeterBar
              v-if="m.capacity"
              label="Memory"
              :value="ramPct(m)"
              :readout="`${(m.capacity.ramTotalGb - m.capacity.ramUsedGb).toFixed(0)} GB free`"
              :tone="loadTone(ramPct(m))"
              compact
            />
          </div>
          <footer class="mcard__foot">
            <span class="avail" :class="`avail--${availabilityTone(m)}`">{{ availabilityText(m) }}</span>
            <span class="mcard__work mono tabular">{{ m.agents }} agents</span>
          </footer>
        </article>
      </div>
    </section>

    <section v-for="s in sections" :key="s.key" class="grid-section">
      <div class="grid-section__head">
        <h2 class="grid-section__label">{{ s.label }}<span class="mono tabular">{{ s.items.length }}</span></h2>
        <p class="grid-section__hint">{{ s.hint }}</p>
      </div>

      <div class="card-grid">
        <article
          v-for="m in s.items"
          :key="m.id"
          class="mcard"
          :class="{
            'mcard--attention': m.health === 'warning' || m.health === 'degraded',
            'mcard--critical': m.health === 'critical' || m.health === 'failed',
            'mcard--idle': m.health === 'offline',
          }"
          tabindex="0"
        >
          <header class="mcard__head">
            <MachineIcon :os="m.os" />
            <h3 class="mcard__name">{{ m.name }}</h3>
            <StateChip :health="m.health" />
          </header>

          <p class="mcard__meta mono">{{ m.endpoint }}</p>

          <div class="mcard__meters">
            <template v-if="m.capacity">
              <MeterBar
                label="CPU"
                :value="m.capacity.cpuPct"
                :readout="`${m.capacity.cpuPct}% · ${m.capacity.cores} cores`"
                :tone="loadTone(m.capacity.cpuPct)"
                compact
              />
              <MeterBar
                label="Memory"
                :value="ramPct(m)"
                :readout="`${(m.capacity.ramTotalGb - m.capacity.ramUsedGb).toFixed(0)} GB free`"
                :tone="loadTone(ramPct(m))"
                compact
              />
            </template>
            <template v-else-if="m.battery">
              <MeterBar
                label="Battery"
                :value="m.battery.chargePct"
                :readout="`${m.battery.chargePct}% · ${m.battery.runtimeMin} min`"
                tone="rose"
                compact
              />
              <MeterBar
                label="Load"
                :value="m.battery.loadPct"
                :readout="`${m.battery.loadPct}% of rated output`"
                tone="amber"
                compact
              />
            </template>
            <p v-else class="mcard__note">{{ m.note ?? 'No telemetry while unreachable' }}</p>
          </div>

          <footer class="mcard__foot">
            <span class="avail" :class="`avail--${availabilityTone(m)}`">{{ availabilityText(m) }}</span>
            <SparkLine
              v-if="m.history.length"
              :points="m.history"
              :tone="loadTone(m.capacity?.cpuPct ?? 0)"
              :width="56"
              :height="16"
            />
            <span class="mcard__work mono tabular">{{ m.agents ? `${m.agents} agents` : '—' }}</span>
          </footer>

          <div class="mcard__hover">
            <button type="button" class="ae-btn ae-btn--ghost ae-btn--sm">Probe</button>
            <button type="button" class="ae-btn ae-btn--ghost ae-btn--sm">Settings</button>
          </div>
        </article>
      </div>
    </section>
  </div>
</template>

<style scoped>
.grid-view {
  display: flex;
  flex-direction: column;
  gap: 20px;
}

.grid-head {
  display: flex;
  align-items: flex-start;
  justify-content: space-between;
  gap: 16px;
  flex-wrap: wrap;
}

.grid-head__sub {
  margin: 4px 0 0;
  font-size: var(--ae-text-sm);
  color: var(--ae-text-muted);
  line-height: 1.45;
}

.grid-head__actions {
  display: flex;
  align-items: center;
  gap: 8px;
  flex-wrap: wrap;
}

.ae-btn--ghost-on {
  border-color: var(--ae-accent-border);
  color: var(--ae-accent-primary);
}

.fleet-bar {
  display: grid;
  grid-template-columns: repeat(auto-fit, minmax(240px, 1fr));
  gap: 18px;
  padding: 14px 16px;
  border: 1px solid var(--ae-border-subtle);
  border-radius: var(--ae-radius-md);
  background: var(--ae-bg-surface);
  box-shadow: var(--ae-shadow-card);
}

.grid-section {
  display: flex;
  flex-direction: column;
  gap: 10px;
}

.grid-section__head {
  display: flex;
  align-items: baseline;
  gap: 12px;
  flex-wrap: wrap;
}

.grid-section__label {
  display: flex;
  align-items: center;
  gap: 8px;
  margin: 0;
  font-size: var(--ae-text-2xs);
  font-weight: 600;
  letter-spacing: 0.06em;
  text-transform: uppercase;
  color: var(--ae-text-secondary);
}

.grid-section__label span {
  padding: 1px 6px;
  border-radius: var(--ae-radius-full);
  background: var(--ae-bg-sunken);
  color: var(--ae-text-muted);
  letter-spacing: 0;
}

.grid-section__hint {
  flex: 1;
  margin: 0;
  font-size: var(--ae-text-xs);
  color: var(--ae-text-muted);
}

.card-grid {
  display: grid;
  grid-template-columns: repeat(auto-fill, minmax(min(300px, 100%), 1fr));
  gap: 12px;
}

.mcard {
  position: relative;
  display: grid;
  grid-template-rows: auto auto 1fr auto;
  gap: 10px;
  padding: 14px;
  border: 1px solid var(--ae-border-subtle);
  border-radius: var(--ae-radius-md);
  background: var(--ae-bg-surface);
  box-shadow: var(--ae-shadow-card);
  cursor: pointer;
  outline: none;
  transition:
    border-color var(--ae-duration-fast) var(--ae-ease-standard),
    background-color var(--ae-duration-fast) var(--ae-ease-standard),
    transform var(--ae-duration-normal) var(--ae-ease-out-expo);
}

.mcard:hover,
.mcard:focus-visible {
  background: var(--ae-bg-surface-hover);
  border-color: var(--ae-border-strong);
  transform: translateY(-1px);
}

.mcard:focus-visible {
  border-color: var(--ae-border-focus);
}

.mcard--featured {
  background: var(--ae-bg-elevated);
  border-color: var(--ae-accent-border);
}

.mcard--attention {
  box-shadow: var(--ae-shadow-card), inset 2px 0 0 var(--ae-amber-fg);
}

.mcard--critical {
  box-shadow: var(--ae-shadow-card), inset 2px 0 0 var(--ae-rose-fg);
}

.mcard--idle {
  background: var(--ae-bg-sunken);
}

.mcard--idle .mcard__name {
  color: var(--ae-text-secondary);
}

.mcard__head {
  display: flex;
  align-items: center;
  gap: 8px;
  min-width: 0;
}

.mcard__name {
  flex: 1;
  min-width: 0;
  margin: 0;
  font-size: var(--ae-text-sm);
  font-weight: 650;
  color: var(--ae-text-primary);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.mcard__meta {
  margin: -4px 0 0;
  font-size: var(--ae-text-2xs);
  color: var(--ae-text-muted);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.mcard__meters {
  display: flex;
  flex-direction: column;
  gap: 9px;
  justify-content: flex-start;
}

.mcard__note {
  margin: 0;
  font-size: var(--ae-text-xs);
  color: var(--ae-text-muted);
  line-height: 1.5;
}

.mcard__foot {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  padding-top: 9px;
  border-top: 1px solid var(--ae-border-subtle);
}

.avail {
  display: inline-flex;
  align-items: center;
  gap: 5px;
  font-size: var(--ae-text-2xs);
  font-weight: 550;
  color: var(--ae-text-muted);
  white-space: nowrap;
}

.avail::before {
  content: '';
  width: 4px;
  height: 4px;
  border-radius: var(--ae-radius-full);
  background: currentColor;
}

.avail--emerald { color: var(--ae-emerald-fg); }
.avail--amber { color: var(--ae-amber-fg); }
.avail--rose { color: var(--ae-rose-fg); }
.avail--muted { color: var(--ae-text-muted); }

.mcard__work {
  font-size: var(--ae-text-2xs);
  color: var(--ae-text-muted);
  white-space: nowrap;
}

/* Row actions stay out of the resting state and appear on hover/focus, so the
   card reads as data first and a control surface second. */
.mcard__hover {
  position: absolute;
  top: 10px;
  right: 10px;
  display: flex;
  gap: 5px;
  padding: 3px;
  border-radius: var(--ae-radius-sm);
  background: var(--ae-bg-glass);
  backdrop-filter: blur(6px);
  opacity: 0;
  pointer-events: none;
  transition: opacity var(--ae-duration-fast) var(--ae-ease-standard);
}

.mcard:hover .mcard__hover,
.mcard:focus-within .mcard__hover {
  opacity: 1;
  pointer-events: auto;
}

@media (hover: none) {
  .mcard__hover {
    display: none;
  }
}
</style>
