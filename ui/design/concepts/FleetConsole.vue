<script setup lang="ts">
/**
 * Concept A — Fleet Console.
 *
 * One object model (a "machine"), one list, one detail pane. Role becomes a facet
 * you filter by instead of four stacked sections you scroll past. Rows are dense
 * and scannable; everything that used to be a pill lives in the detail pane.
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
import StatTile from '../components/StatTile.vue';
import MeterBar from '../components/MeterBar.vue';
import SparkLine from '../components/SparkLine.vue';

type Facet = 'all' | MachineRole | 'attention';

const facet = ref<Facet>('all');
const query = ref('');
const selectedId = ref<string>('homelab-01');

const needsAttention = (m: Machine) =>
  m.health === 'degraded' ||
  m.health === 'warning' ||
  m.health === 'critical' ||
  m.health === 'failed' ||
  m.health === 'offline';

const filtered = computed(() => {
  const q = query.value.trim().toLowerCase();
  return FLEET.filter((m) => {
    if (facet.value === 'attention' && !needsAttention(m)) return false;
    if (facet.value !== 'all' && facet.value !== 'attention' && m.role !== facet.value) return false;
    if (!q) return true;
    return (
      m.name.toLowerCase().includes(q) ||
      m.endpoint.toLowerCase().includes(q) ||
      m.toolchains.some((t) => t.includes(q)) ||
      m.tags.some((t) => t.includes(q))
    );
  });
});

const groups = computed(() => {
  const order: MachineRole[] = ['self', 'host', 'orchestrator', 'node', 'ups'];
  return order
    .map((role) => ({ role, items: filtered.value.filter((m) => m.role === role) }))
    .filter((g) => g.items.length > 0);
});

const selected = computed(() => FLEET.find((m) => m.id === selectedId.value) ?? null);

const stats = computed(() => {
  const compute = FLEET.filter((m) => m.role === 'self' || m.role === 'host' || m.role === 'orchestrator');
  const online = compute.filter((m) => m.health === 'healthy' || m.health === 'degraded');
  const cores = online.reduce((n, m) => n + (m.capacity?.cores ?? 0), 0);
  const busyCores = online.reduce((n, m) => n + ((m.capacity?.cores ?? 0) * (m.capacity?.cpuPct ?? 0)) / 100, 0);
  const ramFree = online.reduce((n, m) => n + ((m.capacity?.ramTotalGb ?? 0) - (m.capacity?.ramUsedGb ?? 0)), 0);
  return {
    online: `${online.length}/${compute.length}`,
    freeCores: Math.max(0, Math.round(cores - busyCores)),
    ramFree: Math.round(ramFree),
    agents: FLEET.reduce((n, m) => n + m.agents, 0),
    jobs: FLEET.reduce((n, m) => n + m.jobs, 0),
    attention: FLEET.filter(needsAttention).length,
  };
});

const facets = computed<{ key: Facet; label: string; count: number }[]>(() => [
  { key: 'all', label: 'All machines', count: FLEET.length },
  { key: 'self', label: 'This machine', count: FLEET.filter((m) => m.role === 'self').length },
  { key: 'host', label: 'Hosts', count: FLEET.filter((m) => m.role === 'host').length },
  { key: 'orchestrator', label: 'Orchestrators', count: FLEET.filter((m) => m.role === 'orchestrator').length },
  { key: 'node', label: 'Monitored', count: FLEET.filter((m) => m.role === 'node').length },
  { key: 'ups', label: 'Power', count: FLEET.filter((m) => m.role === 'ups').length },
  { key: 'attention', label: 'Needs attention', count: FLEET.filter(needsAttention).length },
]);

function ramPct(m: Machine): number {
  return m.capacity ? pct(m.capacity.ramUsedGb, m.capacity.ramTotalGb) : 0;
}

function availabilityText(m: Machine): string {
  if (m.availability === 'idle_only' && m.ownerPresent) return 'Waiting — owner active';
  return AVAILABILITY_LABEL[m.availability];
}
</script>

<template>
  <div class="fleet">
    <header class="fleet__head">
      <div class="fleet__title">
        <h1 class="ae-page-title">Machines</h1>
        <p class="fleet__subtitle">
          {{ stats.online }} compute hosts online · {{ stats.freeCores }} cores and
          {{ stats.ramFree }} GB free · {{ stats.agents }} agents, {{ stats.jobs }} jobs running
        </p>
      </div>
      <div class="fleet__actions">
        <label class="fleet__search">
          <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.7" aria-hidden="true">
            <circle cx="11" cy="11" r="6.5" />
            <path d="M16 16l4.5 4.5" stroke-linecap="round" />
          </svg>
          <input v-model="query" type="search" placeholder="Search name, address, toolchain" />
        </label>
        <button type="button" class="ae-btn ae-btn--primary">Add machine</button>
        <button type="button" class="ae-icon-btn" aria-label="More actions">
          <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" aria-hidden="true">
            <circle cx="5" cy="12" r="1.3" fill="currentColor" stroke="none" />
            <circle cx="12" cy="12" r="1.3" fill="currentColor" stroke="none" />
            <circle cx="19" cy="12" r="1.3" fill="currentColor" stroke="none" />
          </svg>
        </button>
      </div>
    </header>

    <div class="fleet__stats">
      <StatTile label="Online" :value="stats.online" hint="compute hosts reachable" />
      <StatTile label="Free cores" :value="String(stats.freeCores)" hint="across online hosts" tone="emerald" />
      <StatTile label="Free memory" :value="String(stats.ramFree)" unit="GB" hint="aggregate headroom" />
      <StatTile label="Running" :value="`${stats.agents}`" :hint="`agents · ${stats.jobs} offload jobs`" />
      <StatTile
        label="Needs attention"
        :value="String(stats.attention)"
        hint="degraded, offline or failed"
        tone="amber"
        clickable
        :active="facet === 'attention'"
        @click="facet = facet === 'attention' ? 'all' : 'attention'"
      />
    </div>

    <div class="fleet__body">
      <nav class="fleet__rail" aria-label="Filter machines">
        <button
          v-for="f in facets"
          :key="f.key"
          type="button"
          class="rail-item"
          :class="{ 'rail-item--active': facet === f.key }"
          @click="facet = f.key"
        >
          <span class="rail-item__label">{{ f.label }}</span>
          <span class="rail-item__count mono tabular">{{ f.count }}</span>
        </button>
      </nav>

      <div class="fleet__list">
        <div v-if="groups.length === 0" class="ae-empty">No machines match this filter.</div>

        <section v-for="g in groups" :key="g.role" class="fleet__group">
          <h2 class="fleet__group-label">{{ ROLE_LABEL[g.role] }}<span class="mono tabular">{{ g.items.length }}</span></h2>

          <ul class="row-list">
            <li v-for="m in g.items" :key="m.id">
              <button
                type="button"
                class="row"
                :class="{ 'row--selected': m.id === selectedId, 'row--dim': m.health === 'offline' }"
                @click="selectedId = m.id"
              >
                <MachineIcon :os="m.os" class="row__icon" />

                <span class="row__identity">
                  <span class="row__name">{{ m.name }}</span>
                  <span class="row__endpoint mono">{{ m.endpoint }}</span>
                </span>

                <span class="row__state">
                  <StateChip :health="m.health" />
                  <span class="row__availability">{{ availabilityText(m) }}</span>
                </span>

                <span class="row__load">
                  <template v-if="m.capacity">
                    <SparkLine
                      :points="m.history"
                      :tone="loadTone(m.capacity.cpuPct)"
                      :width="76"
                      :height="22"
                    />
                    <span class="row__load-read mono tabular">{{ m.capacity.cpuPct }}%</span>
                  </template>
                  <span v-else class="row__load-read mono">—</span>
                </span>

                <span class="row__mem">
                  <template v-if="m.capacity">
                    <span class="row__mem-read mono tabular">
                      {{ (m.capacity.ramTotalGb - m.capacity.ramUsedGb).toFixed(0) }} GB free
                    </span>
                    <span class="ae-meter row__mem-bar">
                      <span
                        class="ae-meter__fill"
                        :class="`ae-meter__fill--${loadTone(ramPct(m))}`"
                        :style="{ width: `${ramPct(m)}%` }"
                      />
                    </span>
                  </template>
                  <span v-else-if="m.battery" class="row__mem-read mono tabular">
                    {{ m.battery.chargePct }}% · {{ m.battery.runtimeMin }} min
                  </span>
                  <span v-else class="row__mem-read mono">—</span>
                </span>

                <span class="row__work mono tabular">{{ m.agents || '·' }}</span>

                <svg class="row__chevron" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" aria-hidden="true">
                  <path d="M9.5 5.5l6.5 6.5-6.5 6.5" stroke-linecap="round" stroke-linejoin="round" />
                </svg>
              </button>

              <p v-if="m.note && needsAttention(m)" class="row__note">{{ m.note }}</p>
            </li>
          </ul>
        </section>
      </div>

      <aside v-if="selected" class="fleet__detail" aria-label="Machine details">
        <div class="detail__head">
          <MachineIcon :os="selected.os" :size="22" />
          <div class="detail__id">
            <h2 class="detail__name">{{ selected.name }}</h2>
            <span class="detail__role">{{ ROLE_LABEL[selected.role] }} · {{ selected.arch }}</span>
          </div>
          <StateChip :health="selected.health" />
        </div>

        <p v-if="selected.note" class="detail__note">{{ selected.note }}</p>

        <div class="detail__meters">
          <MeterBar
            v-if="selected.capacity"
            label="CPU"
            :value="selected.capacity.cpuPct"
            :readout="`${selected.capacity.cpuPct}% of ${selected.capacity.cores} cores`"
            :tone="loadTone(selected.capacity.cpuPct)"
          />
          <MeterBar
            v-if="selected.capacity"
            label="Memory"
            :value="ramPct(selected)"
            :readout="`${selected.capacity.ramUsedGb.toFixed(1)} / ${selected.capacity.ramTotalGb} GB`"
            :tone="loadTone(ramPct(selected))"
          />
          <MeterBar
            v-if="selected.capacity"
            label="Disk"
            :value="pct(selected.capacity.diskUsedGb, selected.capacity.diskTotalGb)"
            :readout="`${selected.capacity.diskUsedGb} / ${selected.capacity.diskTotalGb} GB`"
            :tone="loadTone(pct(selected.capacity.diskUsedGb, selected.capacity.diskTotalGb))"
          />
          <MeterBar
            v-if="selected.battery"
            label="Battery"
            :value="selected.battery.chargePct"
            :readout="`${selected.battery.chargePct}% · ${selected.battery.runtimeMin} min left`"
            tone="rose"
          />
        </div>

        <dl class="detail__facts">
          <div><dt>Availability</dt><dd>{{ availabilityText(selected) }}</dd></div>
          <div><dt>Address</dt><dd class="mono">{{ selected.endpoint }}</dd></div>
          <div><dt>Network</dt><dd>{{ selected.network }}</dd></div>
          <div><dt>Auth</dt><dd>{{ selected.auth === 'oidc' ? 'Account OIDC' : selected.auth }}</dd></div>
          <div><dt>Sessions</dt><dd>{{ selected.allocation.replace('_', ' ') }}</dd></div>
          <div><dt>Agents</dt><dd>{{ selected.agents }} running · {{ selected.jobs }} offload jobs</dd></div>
          <div v-if="selected.gpu"><dt>GPU</dt><dd>{{ selected.gpu }}</dd></div>
          <div><dt>Version</dt><dd class="mono">{{ selected.version ? `v${selected.version}` : '—' }}</dd></div>
          <div><dt>Last seen</dt><dd>{{ selected.lastSeen }}</dd></div>
        </dl>

        <div v-if="selected.toolchains.length" class="detail__chips">
          <span class="detail__chips-label">Toolchains</span>
          <div>
            <span v-for="t in selected.toolchains" :key="t" class="ae-pill mono">{{ t }}</span>
          </div>
        </div>

        <div v-if="selected.strictMode || selected.directSsh" class="detail__flags">
          <span v-if="selected.strictMode" class="ae-pill ae-pill--amber">Strict mode</span>
          <span v-if="selected.directSsh" class="ae-pill ae-pill--rose">Direct SSH opt-in</span>
        </div>

        <div class="detail__actions">
          <button type="button" class="ae-btn ae-btn--primary ae-btn--sm">Open terminal</button>
          <button type="button" class="ae-btn ae-btn--ghost ae-btn--sm">Probe</button>
          <button type="button" class="ae-btn ae-btn--ghost ae-btn--sm">Settings</button>
        </div>
      </aside>
    </div>
  </div>
</template>

<style scoped>
.fleet {
  display: flex;
  flex-direction: column;
  gap: 18px;
}

.fleet__head {
  display: flex;
  align-items: flex-start;
  justify-content: space-between;
  gap: 16px;
  flex-wrap: wrap;
}

.fleet__subtitle {
  margin: 4px 0 0;
  font-size: var(--ae-text-sm);
  color: var(--ae-text-muted);
  line-height: 1.45;
}

.fleet__actions {
  display: flex;
  align-items: center;
  gap: 8px;
}

.fleet__search {
  display: flex;
  align-items: center;
  gap: 7px;
  padding: 0 10px;
  height: 34px;
  min-width: 260px;
  border-radius: var(--ae-radius-sm);
  border: 1px solid var(--ae-border-subtle);
  background: var(--ae-bg-surface);
  color: var(--ae-text-muted);
}

.fleet__search:focus-within {
  border-color: var(--ae-border-focus);
}

.fleet__search svg {
  width: 15px;
  height: 15px;
  flex: none;
}

.fleet__search input {
  flex: 1;
  min-width: 0;
  border: 0;
  background: none;
  outline: none;
  color: var(--ae-text-primary);
  font: inherit;
  font-size: var(--ae-text-sm);
}

.fleet__stats {
  display: grid;
  grid-template-columns: repeat(auto-fit, minmax(150px, 1fr));
  gap: 10px;
}

.fleet__body {
  display: grid;
  grid-template-columns: 184px minmax(0, 1fr) 320px;
  gap: 18px;
  align-items: start;
}

.fleet__rail {
  display: flex;
  flex-direction: column;
  gap: 2px;
  position: sticky;
  top: 0;
}

.rail-item {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  padding: 7px 10px;
  border: 0;
  border-radius: var(--ae-radius-sm);
  background: none;
  color: var(--ae-text-secondary);
  font: inherit;
  font-size: var(--ae-text-sm);
  text-align: left;
  cursor: pointer;
  transition: background-color var(--ae-duration-fast) var(--ae-ease-standard);
}

.rail-item:hover {
  background: var(--ae-bg-hover);
  color: var(--ae-text-primary);
}

.rail-item--active {
  background: var(--ae-accent-primary-soft);
  color: var(--ae-text-primary);
  font-weight: 600;
}

.rail-item--active .rail-item__count {
  color: var(--ae-accent-primary);
}

.rail-item__count {
  font-size: var(--ae-text-xs);
  color: var(--ae-text-muted);
}

.fleet__list {
  display: flex;
  flex-direction: column;
  gap: 20px;
  min-width: 0;
}

.fleet__group-label {
  display: flex;
  align-items: center;
  gap: 8px;
  margin: 0 0 8px;
  font-size: var(--ae-text-2xs);
  font-weight: 600;
  letter-spacing: 0.06em;
  text-transform: uppercase;
  color: var(--ae-text-muted);
}

.fleet__group-label span {
  padding: 1px 6px;
  border-radius: var(--ae-radius-full);
  background: var(--ae-bg-sunken);
  font-size: var(--ae-text-2xs);
  letter-spacing: 0;
}

.row-list {
  list-style: none;
  margin: 0;
  padding: 0;
  border: 1px solid var(--ae-border-subtle);
  border-radius: var(--ae-radius-md);
  background: var(--ae-bg-surface);
  overflow: hidden;
}

.row-list > li + li {
  border-top: 1px solid var(--ae-border-subtle);
}

.row {
  display: grid;
  grid-template-columns: 20px minmax(0, 1.5fr) minmax(0, 150px) 120px minmax(0, 118px) 28px 16px;
  align-items: center;
  gap: 14px;
  width: 100%;
  padding: 11px 14px;
  border: 0;
  background: none;
  color: inherit;
  font: inherit;
  text-align: left;
  cursor: pointer;
  transition: background-color var(--ae-duration-fast) var(--ae-ease-standard);
}

.row:hover {
  background: var(--ae-bg-hover);
}

.row--selected {
  background: var(--ae-accent-primary-soft);
  box-shadow: inset 2px 0 0 var(--ae-accent-primary);
}

.row--dim .row__identity,
.row--dim .row__icon {
  opacity: 0.6;
}

.row__identity {
  display: flex;
  flex-direction: column;
  gap: 1px;
  min-width: 0;
}

.row__name {
  font-size: var(--ae-text-sm);
  font-weight: 600;
  color: var(--ae-text-primary);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.row__endpoint {
  font-size: var(--ae-text-2xs);
  color: var(--ae-text-muted);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.row__state {
  display: flex;
  flex-direction: column;
  align-items: flex-start;
  gap: 3px;
  min-width: 0;
}

.row__availability {
  font-size: var(--ae-text-2xs);
  color: var(--ae-text-muted);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  max-width: 100%;
}

.row__load {
  display: flex;
  align-items: center;
  gap: 8px;
}

.row__load-read,
.row__mem-read {
  font-size: var(--ae-text-xs);
  color: var(--ae-text-secondary);
}

.row__mem {
  display: flex;
  flex-direction: column;
  gap: 4px;
  min-width: 0;
}

.row__mem-bar {
  display: block;
  height: 4px;
}

.row__mem-bar .ae-meter__fill {
  display: block;
}

.row__work {
  font-size: var(--ae-text-xs);
  color: var(--ae-text-secondary);
  text-align: right;
}

.row__chevron {
  width: 14px;
  height: 14px;
  color: var(--ae-text-muted);
  opacity: 0;
  transition: opacity var(--ae-duration-fast) var(--ae-ease-standard);
}

.row:hover .row__chevron,
.row--selected .row__chevron {
  opacity: 1;
}

.row__note {
  margin: 0;
  padding: 0 14px 11px 48px;
  font-size: var(--ae-text-xs);
  color: var(--ae-text-muted);
  line-height: 1.45;
}

.fleet__detail {
  position: sticky;
  top: 0;
  display: flex;
  flex-direction: column;
  gap: 16px;
  padding: 16px;
  border: 1px solid var(--ae-border-subtle);
  border-radius: var(--ae-radius-md);
  background: var(--ae-bg-surface);
  box-shadow: var(--ae-shadow-card);
}

.detail__head {
  display: flex;
  align-items: flex-start;
  gap: 10px;
}

.detail__id {
  flex: 1;
  min-width: 0;
}

.detail__name {
  margin: 0;
  font-size: var(--ae-text-base);
  font-weight: 650;
  color: var(--ae-text-primary);
  word-break: break-word;
}

.detail__role {
  font-size: var(--ae-text-xs);
  color: var(--ae-text-muted);
}

.detail__note {
  margin: 0;
  padding: 9px 11px;
  border-radius: var(--ae-radius-sm);
  background: var(--ae-bg-sunken);
  font-size: var(--ae-text-xs);
  color: var(--ae-text-secondary);
  line-height: 1.5;
}

.detail__meters {
  display: flex;
  flex-direction: column;
  gap: 11px;
}

.detail__facts {
  display: flex;
  flex-direction: column;
  gap: 0;
  margin: 0;
  border-top: 1px solid var(--ae-border-subtle);
}

.detail__facts > div {
  display: flex;
  align-items: baseline;
  justify-content: space-between;
  gap: 12px;
  padding: 6px 0;
  border-bottom: 1px solid var(--ae-border-subtle);
}

.detail__facts dt {
  font-size: var(--ae-text-xs);
  color: var(--ae-text-muted);
  white-space: nowrap;
}

.detail__facts dd {
  margin: 0;
  font-size: var(--ae-text-xs);
  color: var(--ae-text-primary);
  text-align: right;
  word-break: break-all;
}

.detail__chips {
  display: flex;
  flex-direction: column;
  gap: 6px;
}

.detail__chips-label {
  font-size: var(--ae-text-2xs);
  font-weight: 550;
  letter-spacing: 0.05em;
  text-transform: uppercase;
  color: var(--ae-text-muted);
}

.detail__chips > div,
.detail__flags {
  display: flex;
  flex-wrap: wrap;
  gap: 5px;
}

.detail__actions {
  display: flex;
  gap: 6px;
  flex-wrap: wrap;
  padding-top: 2px;
}

@media (max-width: 1280px) {
  .fleet__body {
    grid-template-columns: 170px minmax(0, 1fr);
  }

  .fleet__detail {
    grid-column: 1 / -1;
    position: static;
  }
}

@media (max-width: 860px) {
  .fleet__body {
    grid-template-columns: minmax(0, 1fr);
  }

  .fleet__rail {
    position: static;
    flex-direction: row;
    overflow-x: auto;
    gap: 4px;
    padding-bottom: 2px;
  }

  .rail-item {
    white-space: nowrap;
  }

  .row {
    grid-template-columns: 20px minmax(0, 1fr) auto;
    grid-template-areas:
      'icon identity state'
      'load load load';
    row-gap: 8px;
  }

  .row__icon { grid-area: icon; }
  .row__identity { grid-area: identity; }
  .row__state { grid-area: state; align-items: flex-end; }
  .row__load { grid-area: load; }
  .row__mem,
  .row__work,
  .row__chevron { display: none; }

  .fleet__search {
    min-width: 0;
    flex: 1;
  }

  .fleet__actions {
    width: 100%;
  }
}
</style>
