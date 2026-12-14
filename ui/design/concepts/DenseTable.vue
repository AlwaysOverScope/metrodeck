<script setup lang="ts">
/**
 * Concept C — Operator Table.
 *
 * For a fleet you actually operate: one sortable table, every machine on one
 * screen, columns you can compare down. Expand a row in place instead of opening
 * a drawer. This is the view that answers "which host has room right now?".
 */
import { computed, ref } from 'vue';
import {
  FLEET,
  ROLE_LABEL,
  AVAILABILITY_LABEL,
  HEALTH_LABEL,
  healthTone,
  loadTone,
  pct,
  type Machine,
} from '../mock/fleet';
import MachineIcon from '../components/MachineIcon.vue';
import StatusDot from '../components/StatusDot.vue';
import SparkLine from '../components/SparkLine.vue';
import MeterBar from '../components/MeterBar.vue';

type SortKey = 'name' | 'role' | 'health' | 'cpu' | 'ram' | 'disk' | 'agents';

const sortKey = ref<SortKey>('cpu');
const sortDir = ref<'asc' | 'desc'>('desc');
const expanded = ref<string | null>(null);
const onlyOffloadable = ref(false);

const HEALTH_ORDER: Record<string, number> = {
  critical: 0,
  failed: 1,
  degraded: 2,
  warning: 3,
  installing: 4,
  offline: 5,
  healthy: 6,
};

function freeCores(m: Machine): number {
  if (!m.capacity) return -1;
  return m.capacity.cores * (1 - m.capacity.cpuPct / 100);
}

function freeRam(m: Machine): number {
  if (!m.capacity) return -1;
  return m.capacity.ramTotalGb - m.capacity.ramUsedGb;
}

const rows = computed(() => {
  const base = FLEET.filter((m) =>
    onlyOffloadable.value ? m.availability === 'active' && m.health === 'healthy' && !!m.capacity : true
  );
  const dir = sortDir.value === 'asc' ? 1 : -1;
  return [...base].sort((a, b) => {
    switch (sortKey.value) {
      case 'name':
        return a.name.localeCompare(b.name) * dir;
      case 'role':
        return (ROLE_LABEL[a.role].localeCompare(ROLE_LABEL[b.role]) || a.name.localeCompare(b.name)) * dir;
      case 'health':
        return (HEALTH_ORDER[a.health] - HEALTH_ORDER[b.health]) * dir;
      case 'cpu':
        return (freeCores(a) - freeCores(b)) * dir;
      case 'ram':
        return (freeRam(a) - freeRam(b)) * dir;
      case 'disk':
        return (
          ((a.capacity ? pct(a.capacity.diskUsedGb, a.capacity.diskTotalGb) : -1) -
            (b.capacity ? pct(b.capacity.diskUsedGb, b.capacity.diskTotalGb) : -1)) *
          dir
        );
      case 'agents':
        return (a.agents - b.agents) * dir;
      default:
        return 0;
    }
  });
});

function toggleSort(key: SortKey) {
  if (sortKey.value === key) {
    sortDir.value = sortDir.value === 'asc' ? 'desc' : 'asc';
  } else {
    sortKey.value = key;
    sortDir.value = key === 'name' || key === 'role' ? 'asc' : 'desc';
  }
}

function availabilityText(m: Machine): string {
  if (m.availability === 'idle_only' && m.ownerPresent) return 'Waiting — owner active';
  return AVAILABILITY_LABEL[m.availability];
}

const COLUMNS: { key: SortKey; label: string; align?: 'right' }[] = [
  { key: 'name', label: 'Machine' },
  { key: 'role', label: 'Role' },
  { key: 'health', label: 'State' },
  { key: 'cpu', label: 'CPU free', align: 'right' },
  { key: 'ram', label: 'Memory free', align: 'right' },
  { key: 'disk', label: 'Disk', align: 'right' },
  { key: 'agents', label: 'Work', align: 'right' },
];
</script>

<template>
  <div class="table-view">
    <header class="table-head">
      <div>
        <h1 class="ae-page-title">Machines</h1>
        <p class="table-head__sub">
          Sorted by {{ COLUMNS.find((c) => c.key === sortKey)?.label.toLowerCase() }},
          {{ sortDir === 'desc' ? 'most first' : 'least first' }} · {{ rows.length }} shown
        </p>
      </div>
      <div class="table-head__actions">
        <button
          type="button"
          class="ae-btn ae-btn--ghost"
          :class="{ 'is-on': onlyOffloadable }"
          @click="onlyOffloadable = !onlyOffloadable"
        >
          {{ onlyOffloadable ? 'Offload targets only' : 'All machines' }}
        </button>
        <button type="button" class="ae-btn ae-btn--primary">Add machine</button>
      </div>
    </header>

    <div class="table-wrap">
      <table class="mtable">
        <thead>
          <tr>
            <th class="mtable__spacer" />
            <th
              v-for="c in COLUMNS"
              :key="c.key"
              :class="{ 'mtable__th--right': c.align === 'right', 'mtable__th--sorted': sortKey === c.key }"
              :aria-sort="sortKey === c.key ? (sortDir === 'asc' ? 'ascending' : 'descending') : 'none'"
            >
              <button type="button" class="mtable__sort" @click="toggleSort(c.key)">
                {{ c.label }}
                <span v-if="sortKey === c.key" class="mtable__caret" aria-hidden="true">
                  {{ sortDir === 'asc' ? '▲' : '▼' }}
                </span>
              </button>
            </th>
            <th class="mtable__spacer" />
          </tr>
        </thead>
        <tbody>
          <template v-for="m in rows" :key="m.id">
            <tr
              class="mtable__row"
              :class="{ 'mtable__row--expanded': expanded === m.id, 'mtable__row--dim': m.health === 'offline' }"
              @click="expanded = expanded === m.id ? null : m.id"
            >
              <td class="mtable__icon"><MachineIcon :os="m.os" :size="16" /></td>

              <td>
                <div class="cell-name">{{ m.name }}</div>
                <div class="cell-sub mono">{{ m.endpoint }}</div>
              </td>

              <td>
                <div class="cell-role">{{ ROLE_LABEL[m.role] }}</div>
                <div class="cell-sub">{{ m.arch }}</div>
              </td>

              <td>
                <span class="cell-state" :class="`cell-state--${healthTone(m.health)}`">
                  <StatusDot :health="m.health" />{{ HEALTH_LABEL[m.health] }}
                </span>
                <div class="cell-sub">{{ availabilityText(m) }}</div>
              </td>

              <td class="mtable__td--right">
                <template v-if="m.capacity">
                  <div class="cell-figure mono tabular">
                    {{ freeCores(m).toFixed(1) }}<span class="cell-unit">/ {{ m.capacity.cores }}</span>
                  </div>
                  <div class="cell-spark">
                    <SparkLine :points="m.history" :tone="loadTone(m.capacity.cpuPct)" :width="64" :height="14" />
                  </div>
                </template>
                <span v-else class="cell-null mono">—</span>
              </td>

              <td class="mtable__td--right">
                <template v-if="m.capacity">
                  <div class="cell-figure mono tabular">
                    {{ freeRam(m).toFixed(0) }}<span class="cell-unit">GB</span>
                  </div>
                  <div class="cell-bar">
                    <span class="ae-meter">
                      <span
                        class="ae-meter__fill"
                        :class="`ae-meter__fill--${loadTone(pct(m.capacity.ramUsedGb, m.capacity.ramTotalGb))}`"
                        :style="{ width: `${pct(m.capacity.ramUsedGb, m.capacity.ramTotalGb)}%` }"
                      />
                    </span>
                  </div>
                </template>
                <span v-else-if="m.battery" class="cell-figure mono tabular">
                  {{ m.battery.chargePct }}<span class="cell-unit">% batt</span>
                </span>
                <span v-else class="cell-null mono">—</span>
              </td>

              <td class="mtable__td--right">
                <span v-if="m.capacity" class="cell-figure mono tabular">
                  {{ pct(m.capacity.diskUsedGb, m.capacity.diskTotalGb) }}<span class="cell-unit">%</span>
                </span>
                <span v-else class="cell-null mono">—</span>
              </td>

              <td class="mtable__td--right">
                <span class="cell-figure mono tabular">{{ m.agents }}</span>
                <div class="cell-sub">{{ m.jobs }} jobs</div>
              </td>

              <td class="mtable__chev">
                <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" aria-hidden="true">
                  <path d="M6 9.5l6 6 6-6" stroke-linecap="round" stroke-linejoin="round" />
                </svg>
              </td>
            </tr>

            <tr v-if="expanded === m.id" class="mtable__detail-row">
              <td :colspan="COLUMNS.length + 2">
                <div class="detail">
                  <div class="detail__meters">
                    <MeterBar
                      v-if="m.capacity"
                      label="CPU"
                      :value="m.capacity.cpuPct"
                      :readout="`${m.capacity.cpuPct}% of ${m.capacity.cores} cores`"
                      :tone="loadTone(m.capacity.cpuPct)"
                    />
                    <MeterBar
                      v-if="m.capacity"
                      label="Memory"
                      :value="pct(m.capacity.ramUsedGb, m.capacity.ramTotalGb)"
                      :readout="`${m.capacity.ramUsedGb.toFixed(1)} / ${m.capacity.ramTotalGb} GB`"
                      :tone="loadTone(pct(m.capacity.ramUsedGb, m.capacity.ramTotalGb))"
                    />
                    <MeterBar
                      v-if="m.capacity"
                      label="Disk"
                      :value="pct(m.capacity.diskUsedGb, m.capacity.diskTotalGb)"
                      :readout="`${m.capacity.diskUsedGb} / ${m.capacity.diskTotalGb} GB`"
                      :tone="loadTone(pct(m.capacity.diskUsedGb, m.capacity.diskTotalGb))"
                    />
                    <MeterBar
                      v-if="m.battery"
                      label="Battery"
                      :value="m.battery.chargePct"
                      :readout="`${m.battery.chargePct}% · ${m.battery.runtimeMin} min left`"
                      tone="rose"
                    />
                  </div>

                  <dl class="detail__facts">
                    <div><dt>Network</dt><dd>{{ m.network }}</dd></div>
                    <div><dt>Auth</dt><dd>{{ m.auth === 'oidc' ? 'Account OIDC' : m.auth }}</dd></div>
                    <div><dt>Sessions</dt><dd>{{ m.allocation.replace('_', ' ') }}</dd></div>
                    <div><dt>Version</dt><dd class="mono">{{ m.version ? `v${m.version}` : '—' }}</dd></div>
                    <div><dt>Last seen</dt><dd>{{ m.lastSeen }}</dd></div>
                    <div v-if="m.gpu"><dt>GPU</dt><dd>{{ m.gpu }}</dd></div>
                  </dl>

                  <div class="detail__side">
                    <p v-if="m.note" class="detail__note">{{ m.note }}</p>
                    <div v-if="m.toolchains.length" class="detail__chips">
                      <span v-for="t in m.toolchains" :key="t" class="ae-pill mono">{{ t }}</span>
                    </div>
                    <div v-if="m.strictMode || m.directSsh" class="detail__chips">
                      <span v-if="m.strictMode" class="ae-pill ae-pill--amber">Strict mode</span>
                      <span v-if="m.directSsh" class="ae-pill ae-pill--rose">Direct SSH opt-in</span>
                    </div>
                    <div class="detail__actions">
                      <button type="button" class="ae-btn ae-btn--primary ae-btn--sm">Open terminal</button>
                      <button type="button" class="ae-btn ae-btn--ghost ae-btn--sm">Probe</button>
                      <button type="button" class="ae-btn ae-btn--ghost ae-btn--sm">Settings</button>
                    </div>
                  </div>
                </div>
              </td>
            </tr>
          </template>
        </tbody>
      </table>
    </div>
  </div>
</template>

<style scoped>
.table-view {
  display: flex;
  flex-direction: column;
  gap: 18px;
}

.table-head {
  display: flex;
  align-items: flex-start;
  justify-content: space-between;
  gap: 16px;
  flex-wrap: wrap;
}

.table-head__sub {
  margin: 4px 0 0;
  font-size: var(--ae-text-sm);
  color: var(--ae-text-muted);
}

.table-head__actions {
  display: flex;
  gap: 8px;
  flex-wrap: wrap;
}

.is-on {
  border-color: var(--ae-accent-border);
  color: var(--ae-accent-primary);
}

.table-wrap {
  border: 1px solid var(--ae-border-subtle);
  border-radius: var(--ae-radius-md);
  background: var(--ae-bg-surface);
  box-shadow: var(--ae-shadow-card);
  overflow-x: auto;
}

.mtable {
  width: 100%;
  border-collapse: collapse;
  font-size: var(--ae-text-sm);
}

.mtable thead th {
  position: sticky;
  top: 0;
  z-index: 1;
  padding: 0;
  background: var(--ae-bg-sunken);
  border-bottom: 1px solid var(--ae-border-subtle);
  text-align: left;
  white-space: nowrap;
}

.mtable__spacer {
  width: 34px;
}

.mtable__sort {
  display: inline-flex;
  align-items: center;
  gap: 5px;
  width: 100%;
  padding: 9px 12px;
  border: 0;
  background: none;
  color: var(--ae-text-muted);
  font: inherit;
  font-size: var(--ae-text-2xs);
  font-weight: 600;
  letter-spacing: 0.05em;
  text-transform: uppercase;
  cursor: pointer;
}

.mtable__sort:hover {
  color: var(--ae-text-primary);
}

.mtable__th--right .mtable__sort {
  justify-content: flex-end;
}

.mtable__th--sorted .mtable__sort {
  color: var(--ae-text-primary);
}

.mtable__caret {
  font-size: 7px;
  color: var(--ae-accent-primary);
}

.mtable__row {
  cursor: pointer;
  border-bottom: 1px solid var(--ae-border-subtle);
  transition: background-color var(--ae-duration-fast) var(--ae-ease-standard);
}

.mtable__row:hover {
  background: var(--ae-bg-hover);
}

.mtable__row--expanded {
  background: var(--ae-accent-primary-soft);
  border-bottom-color: transparent;
}

.mtable__row--dim td {
  opacity: 0.62;
}

.mtable td {
  padding: 9px 12px;
  vertical-align: middle;
}

.mtable__td--right {
  text-align: right;
}

.mtable__icon {
  padding-right: 0;
  width: 34px;
  color: var(--ae-text-muted);
}

.mtable__chev {
  width: 34px;
  padding-left: 0;
  color: var(--ae-text-muted);
}

.mtable__chev svg {
  width: 14px;
  height: 14px;
  transition: transform var(--ae-duration-fast) var(--ae-ease-standard);
}

.mtable__row--expanded .mtable__chev svg {
  transform: rotate(180deg);
}

.cell-name {
  font-weight: 600;
  color: var(--ae-text-primary);
  white-space: nowrap;
}

.cell-role {
  color: var(--ae-text-secondary);
  white-space: nowrap;
}

.cell-sub {
  font-size: var(--ae-text-2xs);
  color: var(--ae-text-muted);
  white-space: nowrap;
}

.cell-state {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  font-size: var(--ae-text-xs);
  font-weight: 550;
  white-space: nowrap;
}

.cell-state--emerald { color: var(--ae-emerald-fg); }
.cell-state--amber { color: var(--ae-amber-fg); }
.cell-state--rose { color: var(--ae-rose-fg); }
.cell-state--cyan { color: var(--ae-cyan-fg); }
.cell-state--muted { color: var(--ae-text-muted); }

.cell-figure {
  font-size: var(--ae-text-sm);
  font-weight: 600;
  color: var(--ae-text-primary);
  white-space: nowrap;
}

.cell-unit {
  margin-left: 3px;
  font-size: var(--ae-text-2xs);
  font-weight: 450;
  color: var(--ae-text-muted);
}

.cell-null {
  color: var(--ae-text-muted);
}

.cell-spark {
  display: flex;
  justify-content: flex-end;
  margin-top: 1px;
}

.cell-bar {
  margin-top: 4px;
  margin-left: auto;
  width: 64px;
}

.cell-bar .ae-meter {
  display: block;
  height: 4px;
}

.cell-bar .ae-meter__fill {
  display: block;
}

.mtable__detail-row > td {
  padding: 0 12px 14px 34px;
  background: var(--ae-accent-primary-soft);
  border-bottom: 1px solid var(--ae-border-subtle);
}

.detail {
  display: grid;
  grid-template-columns: minmax(200px, 1.1fr) minmax(190px, 0.9fr) minmax(220px, 1fr);
  gap: 22px;
  padding: 14px 16px;
  border-radius: var(--ae-radius-sm);
  background: var(--ae-bg-surface);
  border: 1px solid var(--ae-border-subtle);
}

.detail__meters {
  display: flex;
  flex-direction: column;
  gap: 11px;
}

.detail__facts {
  margin: 0;
  display: flex;
  flex-direction: column;
}

.detail__facts > div {
  display: flex;
  align-items: baseline;
  justify-content: space-between;
  gap: 12px;
  padding: 5px 0;
  border-bottom: 1px solid var(--ae-border-subtle);
}

.detail__facts dt {
  font-size: var(--ae-text-xs);
  color: var(--ae-text-muted);
}

.detail__facts dd {
  margin: 0;
  font-size: var(--ae-text-xs);
  color: var(--ae-text-primary);
  text-align: right;
  text-transform: capitalize;
}

.detail__side {
  display: flex;
  flex-direction: column;
  gap: 9px;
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

.detail__chips {
  display: flex;
  flex-wrap: wrap;
  gap: 5px;
}

.detail__actions {
  display: flex;
  gap: 6px;
  flex-wrap: wrap;
  margin-top: auto;
}

@media (max-width: 1100px) {
  .detail {
    grid-template-columns: minmax(0, 1fr);
    gap: 14px;
  }
}
</style>
