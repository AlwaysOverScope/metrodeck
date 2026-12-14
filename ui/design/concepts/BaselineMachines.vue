<script setup lang="ts">
/**
 * Baseline — a faithful reduction of today's InfraMonitorView so the redesigns
 * can be judged against the real thing. Same header, same four stacked sections,
 * same pill soup, same inline-styled cards.
 */
import { computed, ref } from 'vue';
import { FLEET, AVAILABILITY_LABEL } from '../mock/fleet';

const filterTab = ref<'all' | 'hosts' | 'telemetry' | 'ups'>('all');

const selfMachines = computed(() => FLEET.filter((m) => m.role === 'self'));
const hosts = computed(() => FLEET.filter((m) => m.role === 'host'));
const orchestrators = computed(() => FLEET.filter((m) => m.role === 'orchestrator'));
const nodes = computed(() => FLEET.filter((m) => m.role === 'node' || m.role === 'ups'));

function authLabel(auth: string): string {
  return auth === 'oidc' ? 'Account OIDC' : auth === 'pairing' ? 'Pairing Token' : auth === 'token' ? 'API Token' : 'None';
}
</script>

<template>
  <div class="infra-view">
    <header class="view-head">
      <h1 class="ae-page-title">Machines</h1>
      <div class="head-controls">
        <div class="ae-segmented">
          <button
            v-for="t in (['all', 'hosts', 'telemetry', 'ups'] as const)"
            :key="t"
            type="button"
            class="ae-segmented__btn"
            :class="{ 'ae-segmented__btn--active': filterTab === t }"
            @click="filterTab = t"
          >
            {{ t === 'all' ? 'All' : t === 'hosts' ? 'Hosts & VMs' : t === 'telemetry' ? 'Nodes' : 'UPS' }}
          </button>
        </div>
        <button type="button" class="ae-btn ae-btn--ghost">Test ▾</button>
        <button type="button" class="ae-btn ae-btn--ghost">+ Legacy Host</button>
        <button type="button" class="ae-btn ae-btn--ghost">
          <span class="host-status-dot" aria-hidden="true" />Hosting Active
        </button>
        <button type="button" class="ae-btn ae-btn--primary">+ Add Machine</button>
      </div>
    </header>

    <section class="infra-section">
      <div class="this-machine-head">
        <div class="this-machine-head__left">
          <span class="section-label" style="margin: 0">This Machine</span>
          <span class="ae-pill ae-pill--emerald" style="font-size: 10.5px">Hosted</span>
          <span class="ae-pill ae-pill--cyan" style="font-size: 10.5px">Account OIDC</span>
        </div>
        <div class="this-machine-head__right">
          <button type="button" class="ae-btn ae-btn--ghost ae-btn--sm">Inspect</button>
          <button type="button" class="ae-btn ae-btn--ghost ae-btn--sm">Hosting Settings</button>
        </div>
      </div>

      <div class="device-grid">
        <div v-for="sub in selfMachines" :key="sub.id" class="ae-card device-card">
          <div class="device-top">
            <div class="device-name">{{ sub.name }}</div>
            <span class="ae-pill ae-pill--emerald" style="font-size: 10.5px">Hosted</span>
          </div>
          <div style="display: flex; flex-wrap: wrap; gap: 5px">
            <span v-for="t in sub.toolchains" :key="t" class="ae-pill mono" style="font-size: 10.5px">{{ t }}</span>
          </div>
          <div class="muted" style="font-size: 11.5px">{{ sub.arch }} · {{ sub.capacity?.cores }} cores</div>
        </div>
      </div>

      <div class="ae-card" style="margin-top: 10px">
        <div class="section-label" style="margin-bottom: 8px">Compute Offload Policy</div>
        <div class="muted" style="font-size: 12px">
          Mode: When Away · Max 4 concurrent jobs · Kill switch disarmed · Direct SSH off
        </div>
      </div>
    </section>

    <section class="infra-section">
      <div class="section-head-row">
        <div>
          <div class="section-label" style="margin-bottom: 2px">Direct Machines ({{ hosts.length }})</div>
          <div class="section-sublabel">
            Static OS hosts — agents run directly on the machine filesystem · Sharing this machine on 2 route(s)
          </div>
        </div>
        <button type="button" class="ae-btn ae-btn--ghost ae-btn--sm">Sync Machines</button>
      </div>
      <div class="device-grid">
        <div v-for="inf in hosts" :key="inf.id" class="ae-card device-card">
          <div class="device-top">
            <div class="device-name">{{ inf.name }}</div>
            <span
              v-if="inf.health === 'installing'"
              class="ae-pill ae-pill--cyan"
            >Installing…</span>
            <span v-else-if="inf.health === 'failed'" class="ae-pill ae-pill--rose">Setup Failed</span>
            <span v-else-if="inf.health === 'offline'" class="ae-pill">Not hosted / Offline</span>
            <span v-else class="ae-pill" :class="inf.health === 'healthy' ? 'ae-pill--emerald' : 'ae-pill--amber'">
              {{ inf.health }}
            </span>
          </div>
          <div style="display: flex; flex-wrap: wrap; gap: 5px">
            <span class="ae-pill ae-pill--cyan">{{ inf.allocation === 'isolated_vm' ? 'Isolated VM' : 'Host Node' }}</span>
            <span v-if="inf.coreDaemon" class="ae-pill ae-pill--emerald">Core Daemon</span>
            <span v-if="inf.strictMode" class="ae-pill ae-pill--amber">Strict Mode</span>
            <span v-if="inf.availability === 'paused'" class="ae-pill ae-pill--rose">Agents Cut Off</span>
            <span v-else-if="inf.availability === 'idle_only'" class="ae-pill ae-pill--cyan">
              {{ inf.ownerPresent ? 'Owner Active' : 'When Away' }}
            </span>
            <span v-else-if="inf.availability === 'draining'" class="ae-pill ae-pill--amber">Finishing Builds</span>
            <span v-if="inf.directSsh" class="ae-pill ae-pill--rose">Direct SSH Opt-In</span>
            <span class="ae-pill">{{ authLabel(inf.auth) }}</span>
            <span v-for="drv in inf.toolchains" :key="drv" class="ae-pill mono">{{ drv }}</span>
          </div>
          <div v-if="inf.note" class="unopened-station-hint">{{ inf.note }}</div>
          <div class="muted mono" style="font-size: 11.5px; word-break: break-all">{{ inf.endpoint }}</div>
          <div class="device-foot">
            <span class="mono">{{ inf.version ? `v${inf.version}` : inf.allocation }}</span>
            <div style="display: flex; gap: 6px">
              <button type="button" class="ae-btn ae-btn--ghost ae-btn--sm">Probe</button>
              <button type="button" class="ae-btn ae-btn--ghost ae-btn--sm">Configure</button>
            </div>
          </div>
        </div>
      </div>
    </section>

    <section class="infra-section">
      <div class="section-head-row">
        <div>
          <div class="section-label" style="margin-bottom: 2px">VM Orchestrators ({{ orchestrators.length }})</div>
          <div class="section-sublabel">
            Hypervisors &amp; provisioners — negotiate isolated VMs per project or session
          </div>
        </div>
        <button type="button" class="ae-btn ae-btn--ghost ae-btn--sm">+ Add Orchestrator</button>
      </div>
      <div class="device-grid">
        <div v-for="inf in orchestrators" :key="inf.id" class="ae-card device-card">
          <div class="device-top">
            <div class="device-name">{{ inf.name }}</div>
            <span class="ae-pill ae-pill--emerald">healthy</span>
          </div>
          <div style="display: flex; flex-wrap: wrap; gap: 5px">
            <span class="ae-pill ae-pill--amber">Isolated VM</span>
            <span class="ae-pill">{{ authLabel(inf.auth) }}</span>
            <span v-for="drv in inf.toolchains" :key="drv" class="ae-pill mono">{{ drv }}</span>
          </div>
          <div class="muted mono" style="font-size: 11.5px; word-break: break-all">{{ inf.endpoint }}</div>
          <div class="device-foot">
            <span class="mono">v{{ inf.version }} · {{ inf.allocation }}</span>
            <div style="display: flex; gap: 6px">
              <button type="button" class="ae-btn ae-btn--ghost ae-btn--sm">Probe</button>
              <button type="button" class="ae-btn ae-btn--ghost ae-btn--sm">Configure</button>
            </div>
          </div>
        </div>
      </div>
    </section>

    <section class="infra-section">
      <div class="section-label">Monitored Nodes &amp; Power</div>
      <div class="device-grid">
        <div
          v-for="node in nodes"
          :key="node.id"
          class="ae-card device-card"
          :class="{
            'ae-card--rail-warning': node.health === 'warning',
            'ae-card--rail-critical': node.health === 'critical',
          }"
        >
          <div class="device-top">
            <div class="device-name">{{ node.name }}</div>
            <span class="ae-pill" :class="node.health === 'critical' ? 'ae-pill--rose' : 'ae-pill--amber'">
              {{ node.health }}
            </span>
          </div>
          <template v-if="node.battery">
            <div class="device-metrics">
              <div class="metric-row">
                <span class="muted">Battery</span>
                <span class="mono">{{ node.battery.chargePct }}% · {{ node.battery.runtimeMin }}m</span>
              </div>
              <div class="ae-meter">
                <div class="ae-meter__fill ae-meter__fill--rose" :style="{ width: `${node.battery.chargePct}%` }" />
              </div>
            </div>
            <div class="device-foot"><span>On Battery</span><span class="details-cue">Details →</span></div>
          </template>
          <template v-else-if="node.capacity">
            <div class="device-metrics">
              <div class="metric-row">
                <span class="muted">CPU</span><span class="mono">{{ node.capacity.cpuPct }}%</span>
              </div>
              <div class="ae-meter">
                <div class="ae-meter__fill" :style="{ width: `${node.capacity.cpuPct}%` }" />
              </div>
              <div class="metric-row" style="margin-top: 4px">
                <span class="muted">Memory</span>
                <span class="mono">{{ Math.round((node.capacity.ramUsedGb / node.capacity.ramTotalGb) * 100) }}%</span>
              </div>
              <div class="ae-meter">
                <div
                  class="ae-meter__fill ae-meter__fill--emerald"
                  :style="{ width: `${Math.round((node.capacity.ramUsedGb / node.capacity.ramTotalGb) * 100)}%` }"
                />
              </div>
            </div>
            <div class="device-foot"><span>appliance</span><span class="details-cue">Details →</span></div>
          </template>
        </div>
      </div>
    </section>

    <p class="muted" style="font-size: 12px">
      Availability legend is implicit: {{ AVAILABILITY_LABEL.idle_only }} / {{ AVAILABILITY_LABEL.draining }}
    </p>
  </div>
</template>

<style scoped>
.infra-view {
  display: flex;
  flex-direction: column;
  gap: 18px;
}

.view-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
  flex-wrap: wrap;
}

.head-controls {
  display: flex;
  align-items: center;
  gap: 8px;
  flex-wrap: wrap;
}

.infra-section {
  display: flex;
  flex-direction: column;
  gap: 10px;
}

.section-head-row {
  display: flex;
  align-items: flex-end;
  justify-content: space-between;
  gap: 10px;
  flex-wrap: wrap;
}

.section-label {
  font-size: 11.5px;
  font-weight: 600;
  color: var(--ae-text-muted);
  text-transform: uppercase;
  letter-spacing: 0.05em;
}

.section-sublabel {
  font-size: 12px;
  color: var(--ae-text-muted);
  line-height: 1.35;
}

.this-machine-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
  flex-wrap: wrap;
}

.this-machine-head__left,
.this-machine-head__right {
  display: flex;
  align-items: center;
  gap: 8px;
}

.device-grid {
  display: grid;
  grid-template-columns: repeat(auto-fill, minmax(min(290px, 100%), 1fr));
  gap: 14px;
}

.device-card {
  text-align: left;
  cursor: pointer;
  display: flex;
  flex-direction: column;
  gap: 12px;
}

.device-top {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
}

.device-name {
  font-size: 14.5px;
  font-weight: 600;
  color: var(--ae-text-primary);
}

.device-metrics {
  display: flex;
  flex-direction: column;
  gap: 6px;
}

.metric-row {
  display: flex;
  justify-content: space-between;
  font-size: 12px;
}

.device-foot {
  display: flex;
  justify-content: space-between;
  align-items: center;
  padding-top: 8px;
  border-top: 1px solid var(--ae-border-subtle);
  font-size: 11.5px;
  color: var(--ae-text-muted);
  text-transform: capitalize;
}

.details-cue {
  color: var(--ae-accent-primary);
  font-weight: 600;
  text-transform: none;
}

.unopened-station-hint {
  font-size: 11.5px;
  color: var(--ae-text-muted);
  background: var(--ae-bg-sunken);
  border-radius: var(--ae-radius-sm);
  padding: 7px 9px;
  line-height: 1.4;
}

.host-status-dot {
  width: 7px;
  height: 7px;
  border-radius: 50%;
  background: var(--ae-emerald-fg);
  margin-right: 6px;
}
</style>
