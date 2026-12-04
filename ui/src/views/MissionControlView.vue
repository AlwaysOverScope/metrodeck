<script setup lang="ts">
import { computed, onMounted, ref } from 'vue';
import { useRouter } from 'vue-router';
import { useAppStore } from '@/stores/app';
import { formatKind, type ApprovalItem, type DecideApprovalRequest } from '@/types/protocol';
import AeStatusBadge from '@/components/AeStatusBadge.vue';
import AeApprovalCard from '@/components/AeApprovalCard.vue';
import AeDrawer from '@/components/AeDrawer.vue';
import AeUsageLimitsPanel from '@/components/AeUsageLimitsPanel.vue';

const app = useAppStore();
const router = useRouter();

const showActivityDrawer = ref(false);
const inspectingApproval = ref<ApprovalItem | null>(null);

onMounted(() => {
  void app.refreshTierCapabilities().catch(() => {});
  if (!app.bitwardenStatus) {
    void app.refreshBitwardenStatus().catch(() => {});
  }
});

const healthyInfraCount = computed(
  () => app.infraNodes.filter((n) => n.health === 'healthy').length
);

interface TierCheckItem {
  label: string;
  value: string;
  ready: boolean;
  optional?: boolean;
  route: string;
}

interface TierReadinessCard {
  id: 'tier1' | 'tier2' | 'tier3';
  tierLabel: string;
  title: string;
  subtitle: string;
  statusText: string;
  statusClass: string;
  readyCount: number;
  totalCount: number;
  checks: TierCheckItem[];
}

const connectedIntegrationsCount = computed(
  () => app.integrations.filter((i) => i.status === 'connected').length
);

const externalHealthyMachines = computed(() =>
  app.managedInfras.filter(
    (m) => m.id !== 'local-pc' && m.mode !== 'local_hosted' && m.health === 'healthy'
  )
);

function formatStorageBackend(backend?: string | null): string {
  switch (backend) {
    case 'google_drive':
      return 'Google Drive';
    case 'homelab_peer':
      return 'Homelab Peer';
    case 'replicated_dir':
      return 'Replicated Dir / NAS';
    case 'private_git':
      return 'Private Git';
    case 'external_db':
      return 'External DB';
    default:
      return 'Local only';
  }
}

const tierReadinessCards = computed<TierReadinessCard[]>(() => {
  const cap = app.tierCapabilities;
  const daemonOnline = app.syncState !== 'offline';
  const hasProvider = connectedIntegrationsCount.value > 0;
  const localOrRemoteMachineReady =
    daemonOnline || externalHealthyMachines.value.length > 0;

  // Tier 1: Local-Only
  const t1Checks: TierCheckItem[] = [
    {
      label: 'Control Plane Daemon',
      value: daemonOnline ? 'Connected' : 'Offline',
      ready: daemonOnline,
      route: '/setup',
    },
    {
      label: 'AI / Git Providers',
      value: hasProvider
        ? `${connectedIntegrationsCount.value} connected`
        : 'None connected',
      ready: hasProvider,
      route: '/integrations',
    },
    {
      label: 'Host / Machines',
      value:
        externalHealthyMachines.value.length > 0
          ? `Local + ${externalHealthyMachines.value.length} remote`
          : daemonOnline
            ? 'Local ready'
            : 'Offline',
      ready: localOrRemoteMachineReady,
      route: '/infra',
    },
  ];
  const t1Ready = t1Checks.filter((c) => c.ready).length;

  // Tier 2: Hosted & Mobile Sync
  const syncBackend = cap?.storage_backend ?? app.storageStatus?.config?.backend ?? 'local';
  const dataSyncReady =
    cap?.data_sync_tier === 'tier2_hosted' ||
    cap?.data_sync_tier === 'tier3_enterprise' ||
    (syncBackend !== 'local' && Boolean(syncBackend));

  const bwConnected = Boolean(app.bitwardenStatus?.connected);
  const hasExternalSecret = app.projectSecrets.some(
    (s) => s.source !== 'local_vault' && s.source !== 'host_env'
  );
  const e2eePresent = Boolean(cap?.e2ee_vault_present || cap?.include_e2ee_vault);
  const vaultReady =
    cap?.vault_tier === 'tier2_hosted' ||
    bwConnected ||
    hasExternalSecret ||
    e2eePresent;
  const vaultLabel = bwConnected
    ? 'Bitwarden'
    : cap?.default_secret_vault && cap.default_secret_vault !== 'local_vault'
      ? cap.default_secret_vault
      : e2eePresent
        ? 'E2EE Sync'
        : hasExternalSecret
          ? 'External Vault'
          : 'Local only';

  const localHosted = Boolean(app.localInfra?.config.enabled);
  const reachableHostReady = localHosted || externalHealthyMachines.value.length > 0;
  const reachableHostLabel =
    externalHealthyMachines.value.length > 0
      ? externalHealthyMachines.value.length === 1
        ? `${externalHealthyMachines.value[0].name} online`
        : `${externalHealthyMachines.value.length} machines online`
      : localHosted
        ? 'This machine hosted'
        : 'Not hosted';

  const t2Checks: TierCheckItem[] = [
    {
      label: 'Data Sync',
      value: formatStorageBackend(syncBackend),
      ready: dataSyncReady,
      route: '/setup',
    },
    {
      label: 'Hosted / E2EE Vault',
      value: vaultLabel,
      ready: vaultReady,
      route: '/integrations',
    },
    {
      label: 'Reachable Machine',
      value: reachableHostLabel,
      ready: reachableHostReady,
      route: '/infra',
    },
  ];
  const t2Ready = t2Checks.filter((c) => c.ready).length;

  // Tier 3: Enterprise / Scale Plugin Seam
  const pluginCount = cap?.enterprise_plugins?.length ?? 0;
  const hasOrg = Boolean(cap?.org_id);
  const hasExternalDb = syncBackend === 'external_db';
  const t3Checks: TierCheckItem[] = [
    {
      label: 'Enterprise Plugins',
      value: pluginCount > 0 ? `${pluginCount} loaded` : 'Seam ready (0)',
      ready: pluginCount > 0,
      optional: true,
      route: '/setup',
    },
    {
      label: 'Org / Tenant Scope',
      value: hasOrg ? cap?.org_id || 'Configured' : 'Single-owner',
      ready: hasOrg,
      optional: true,
      route: '/setup',
    },
    {
      label: 'External DB / HA',
      value: hasExternalDb ? 'Active' : 'Optional',
      ready: hasExternalDb,
      optional: true,
      route: '/setup',
    },
  ];
  const t3Ready = t3Checks.filter((c) => c.ready).length;

  return [
    {
      id: 'tier1',
      tierLabel: 'TIER 1',
      title: 'Local-Only',
      subtitle: 'Local client to VMs & hosts',
      statusText: t1Ready === t1Checks.length ? 'Ready' : `${t1Ready}/${t1Checks.length} Ready`,
      statusClass: t1Ready === t1Checks.length ? 'ae-pill--emerald' : 'ae-pill--amber',
      readyCount: t1Ready,
      totalCount: t1Checks.length,
      checks: t1Checks,
    },
    {
      id: 'tier2',
      tierLabel: 'TIER 2',
      title: 'Hosted & Mobile',
      subtitle: 'Synced data, vault & remote fleet',
      statusText:
        t2Ready === t2Checks.length
          ? 'Ready'
          : t2Ready > 0
            ? `${t2Ready}/${t2Checks.length} Ready`
            : 'Not Set Up',
      statusClass:
        t2Ready === t2Checks.length
          ? 'ae-pill--emerald'
          : t2Ready > 0
            ? 'ae-pill--amber'
            : '',
      readyCount: t2Ready,
      totalCount: t2Checks.length,
      checks: t2Checks,
    },
    {
      id: 'tier3',
      tierLabel: 'TIER 3',
      title: 'Enterprise / Scale',
      subtitle: 'Pluggable orgs, KMS & HA DB',
      statusText: t3Ready > 0 ? `${t3Ready}/${t3Checks.length} Active` : 'Available',
      statusClass: t3Ready > 0 ? 'ae-pill--cyan' : '',
      readyCount: t3Ready,
      totalCount: t3Checks.length,
      checks: t3Checks,
    },
  ];
});

const highestReadyTierSummary = computed(() => {
  const [t1, t2, t3] = tierReadinessCards.value;
  if (t3 && t3.readyCount > 0) return 'Tier 3 Active';
  if (t2 && t2.readyCount === t2.totalCount) return 'Tier 2 Ready';
  if (t1 && t1.readyCount === t1.totalCount) return 'Tier 1 Ready';
  return 'Setup Needed';
});

const openTaskCount = computed(
  () =>
    app.overview?.open_tasks ??
    app.tasks.filter((t) => t.status !== 'done' && t.status !== 'cancelled').length
);

const activeTasksPreview = computed(() =>
  app.tasks
    .filter((t) => t.status !== 'done' && t.status !== 'cancelled')
    .slice(0, 5)
);

const recentEvents = computed(() => app.eventLog.slice(0, 35));

function queuedCommandForApproval(approvalId: string): string | undefined {
  return app.outbox.find(
    (e) =>
      e.command.action.type === 'decide_approval' &&
      e.command.action.approval_id === approvalId
  )?.command.command_id;
}

async function handleDecide(payload: {
  approvalId: string;
  decision: DecideApprovalRequest;
}) {
  await app.decideApproval(payload.approvalId, payload.decision);
  inspectingApproval.value = null;
}

function formatTime(iso: string) {
  try {
    return new Date(iso).toLocaleTimeString([], {
      hour: '2-digit',
      minute: '2-digit',
    });
  } catch {
    return iso;
  }
}
</script>

<template>
  <div class="mc-view">
    <header class="ae-page-header">
      <h1 class="ae-page-title">Overview</h1>
      <div class="mc-actions">
        <button type="button" class="ae-btn ae-btn--ghost" @click="showActivityDrawer = true">
          <svg viewBox="0 0 16 16" width="14" height="14" fill="none" aria-hidden="true">
            <path d="M2 8h2.5l2-4.5 3 9 2-4.5H14" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round" />
          </svg>
          Activity
        </button>
        <button type="button" class="ae-btn" @click="router.push('/setup')">
          Setup
        </button>
      </div>
    </header>

    <!-- Luminous 4-Card Summary Strip -->
    <section class="glance-grid">
      <button
        type="button"
        class="ae-card ae-card--interactive glance-card"
        :class="{ 'glance-card--amber': app.pendingApprovals.length > 0 }"
        @click="router.push('/approvals')"
      >
        <div class="glance-top">
          <span class="glance-label">Needs Review</span>
          <span
            class="ae-beacon"
            :class="{ 'ae-beacon--live': app.pendingApprovals.length > 0 }"
            :style="{
              background:
                app.pendingApprovals.length > 0
                  ? 'var(--ae-amber-fg)'
                  : 'var(--ae-emerald-fg)',
            }"
          />
        </div>
        <div class="glance-val mono">{{ app.pendingApprovals.length }}</div>
        <div class="glance-foot">
          <span class="glance-sub">
            {{ app.pendingApprovals.length > 0 ? 'Waiting on you' : 'All caught up' }}
          </span>
          <span class="glance-arrow" aria-hidden="true">→</span>
        </div>
      </button>

      <button
        type="button"
        class="ae-card ae-card--interactive glance-card"
        :class="{ 'glance-card--amber': app.agentsNeedingInput > 0 }"
        @click="router.push('/agents')"
      >
        <div class="glance-top">
          <span class="glance-label">Agents</span>
          <span
            class="ae-beacon"
            :class="{ 'ae-beacon--live': (app.overview?.active_agents ?? app.agents.length) > 0 }"
            :style="{
              background:
                app.agentsNeedingInput > 0
                  ? 'var(--ae-amber-fg)'
                  : 'var(--ae-accent-primary)',
            }"
          />
        </div>
        <div class="glance-val mono">{{ app.overview?.active_agents ?? app.agents.length }}</div>
        <div class="glance-foot">
          <span class="glance-sub">
            {{
              app.agentsNeedingInput > 0
                ? `${app.agentsNeedingInput} needs input`
                : 'Running smoothly'
            }}
          </span>
          <span class="glance-arrow" aria-hidden="true">→</span>
        </div>
      </button>

      <button
        type="button"
        class="ae-card ae-card--interactive glance-card"
        @click="router.push('/projects')"
      >
        <div class="glance-top">
          <span class="glance-label">Open Tasks</span>
          <span class="ae-beacon" style="background: var(--ae-accent-primary)" />
        </div>
        <div class="glance-val mono">{{ openTaskCount }}</div>
        <div class="glance-foot">
          <span class="glance-sub">{{ app.projects.length }} projects</span>
          <span class="glance-arrow" aria-hidden="true">→</span>
        </div>
      </button>

      <button
        type="button"
        class="ae-card ae-card--interactive glance-card"
        :class="{ 'glance-card--rose': app.criticalUpsNodes.length > 0 }"
        @click="router.push('/infra')"
      >
        <div class="glance-top">
          <span class="glance-label">Homelab</span>
          <span
            class="ae-beacon"
            :class="{ 'ae-beacon--live': app.criticalUpsNodes.length > 0 }"
            :style="{
              background:
                app.criticalUpsNodes.length > 0
                  ? 'var(--ae-rose-fg)'
                  : app.criticalInfraAlerts.length > 0
                    ? 'var(--ae-amber-fg)'
                    : 'var(--ae-emerald-fg)',
            }"
          />
        </div>
        <div class="glance-val mono">
          <template v-if="app.infraNodes.length > 0">
            {{ healthyInfraCount }}<span class="glance-denom">/{{ app.infraNodes.length }}</span>
          </template>
          <template v-else>—</template>
        </div>
        <div class="glance-foot">
          <span class="glance-sub">
            {{
              app.criticalUpsNodes.length > 0
                ? 'UPS alert active'
                : app.infraNodes.length > 0
                  ? 'Nodes healthy'
                  : 'No nodes yet'
            }}
          </span>
          <span class="glance-arrow" aria-hidden="true">→</span>
        </div>
      </button>
    </section>

    <!-- Clawtree-Inspired Session Limits & Unified Segmented API Spend Bar -->
    <AeUsageLimitsPanel :show-empty-cta="false" />

    <!-- Progressive Tier Readiness Checklist (Tier 1 Local · Tier 2 Hosted/Mobile · Tier 3 Enterprise) -->
    <section class="ae-card panel tier-readiness-panel">
      <div class="panel-head">
        <div class="tier-panel-title-wrap">
          <h2 class="panel-title">Tier Readiness</h2>
          <span
            class="ae-pill"
            :class="
              highestReadyTierSummary === 'Tier 2 Ready' || highestReadyTierSummary === 'Tier 1 Ready'
                ? 'ae-pill--emerald'
                : highestReadyTierSummary === 'Tier 3 Active'
                  ? 'ae-pill--cyan'
                  : 'ae-pill--amber'
            "
            style="font-size: 10.5px"
          >
            {{ highestReadyTierSummary }}
          </span>
        </div>
        <button
          type="button"
          class="ae-btn ae-btn--ghost ae-btn--sm"
          @click="router.push('/setup')"
        >
          Configure
        </button>
      </div>

      <div class="tier-readiness-grid">
        <div
          v-for="tier in tierReadinessCards"
          :key="tier.id"
          class="tier-card"
          :class="{ 'tier-card--ready': tier.readyCount === tier.totalCount }"
        >
          <div class="tier-card__head">
            <div>
              <div class="tier-card__kicker mono">{{ tier.tierLabel }}</div>
              <div class="tier-card__title">{{ tier.title }}</div>
              <div class="tier-card__sub">{{ tier.subtitle }}</div>
            </div>
            <span class="ae-pill" :class="tier.statusClass" style="font-size: 10px">
              {{ tier.statusText }}
            </span>
          </div>

          <div class="tier-checks">
            <button
              v-for="chk in tier.checks"
              :key="chk.label"
              type="button"
              class="tier-check-row"
              @click="router.push(chk.route)"
            >
              <span class="tier-check-left">
                <svg
                  v-if="chk.ready"
                  class="tier-check-icon tier-check-icon--ok"
                  viewBox="0 0 16 16"
                  fill="none"
                  aria-hidden="true"
                >
                  <circle cx="8" cy="8" r="6.5" stroke="currentColor" stroke-width="1.35" />
                  <path d="M5.2 8.2 7.1 10.1 10.9 6.2" stroke="currentColor" stroke-width="1.45" stroke-linecap="round" stroke-linejoin="round" />
                </svg>
                <svg
                  v-else
                  class="tier-check-icon"
                  :class="chk.optional ? 'tier-check-icon--opt' : 'tier-check-icon--pending'"
                  viewBox="0 0 16 16"
                  fill="none"
                  aria-hidden="true"
                >
                  <circle cx="8" cy="8" r="6.5" stroke="currentColor" stroke-width="1.35" stroke-dasharray="2.5 2.5" />
                </svg>
                <span class="tier-check-label">{{ chk.label }}</span>
              </span>
              <span class="tier-check-val mono">{{ chk.value }}</span>
            </button>
          </div>
        </div>
      </div>
    </section>

    <!-- Main 2-Column Borderless-Row Workspace -->
    <section class="ae-grid-2">
      <!-- Left: Needs Attention -->
      <div class="ae-card panel">
        <div class="panel-head">
          <h2 class="panel-title">Needs Attention</h2>
          <button
            v-if="app.pendingApprovals.length > 0"
            type="button"
            class="ae-btn ae-btn--ghost ae-btn--sm"
            @click="router.push('/approvals')"
          >
            View all
          </button>
        </div>

        <div
          v-if="app.pendingApprovals.length === 0 && app.criticalUpsNodes.length === 0"
          class="calm-empty"
        >
          <span class="ae-beacon" style="background: var(--ae-emerald-fg)" />
          <span>All clear — nothing requires your attention right now.</span>
        </div>

        <div v-else class="hairline-list">
          <button
            v-for="ups in app.criticalUpsNodes"
            :key="ups.node_id"
            type="button"
            class="list-row list-row--alert"
            @click="router.push('/infra')"
          >
            <div class="list-row__main">
              <span class="ae-beacon ae-beacon--live" style="background: var(--ae-rose-fg)" />
              <span class="list-row__title">{{ ups.name }}</span>
            </div>
            <span class="ae-pill ae-pill--rose mono">
              {{ ups.ups?.status }} · {{ ups.ups?.battery_charge_pct?.toFixed(0) ?? '—' }}%
            </span>
          </button>

          <button
            v-for="item in app.pendingApprovals.slice(0, 5)"
            :key="item.id"
            type="button"
            class="list-row"
            @click="inspectingApproval = item"
          >
            <div class="list-row__main">
              <span class="ae-beacon ae-beacon--live" style="background: var(--ae-amber-fg)" />
              <div class="list-row__text">
                <div class="list-row__title">{{ item.title }}</div>
                <div class="list-row__sub">{{ item.summary }}</div>
              </div>
            </div>
            <span class="list-row__cta">
              Review <span class="row-arrow">→</span>
            </span>
          </button>
        </div>
      </div>

      <!-- Right: Active Work -->
      <div class="ae-card panel">
        <div class="panel-head">
          <h2 class="panel-title">Active Work</h2>
          <button
            type="button"
            class="ae-btn ae-btn--ghost ae-btn--sm"
            @click="router.push('/projects')"
          >
            Boards
          </button>
        </div>

        <div v-if="app.agents.length === 0 && activeTasksPreview.length === 0" class="calm-empty">
          <span>No active agents or tasks yet.</span>
          <button
            type="button"
            class="ae-btn ae-btn--sm ae-btn--primary"
            style="margin-left: auto"
            @click="router.push('/projects')"
          >
            + New Task
          </button>
        </div>

        <div v-else class="hairline-list">
          <button
            v-for="agent in app.agents.slice(0, 4)"
            :key="agent.entity_id"
            type="button"
            class="list-row"
            @click="router.push('/agents')"
          >
            <div class="list-row__main">
              <span
                class="ae-beacon"
                :class="{ 'ae-beacon--live': agent.status === 'working' || agent.status === 'needs_input' }"
                :style="{
                  background:
                    agent.status === 'needs_input'
                      ? 'var(--ae-amber-fg)'
                      : 'var(--ae-accent-primary)',
                }"
              />
              <div class="list-row__text">
                <div class="list-row__title">{{ agent.clawtree_session || agent.entity_id }}</div>
                <div class="list-row__sub">{{ formatKind(agent.runtime) }} agent</div>
              </div>
            </div>
            <AeStatusBadge :value="agent.status" variant="entity" />
          </button>

          <button
            v-for="task in activeTasksPreview"
            :key="task.id"
            type="button"
            class="list-row"
            @click="router.push('/projects')"
          >
            <div class="list-row__main">
              <span class="ae-beacon" style="background: var(--ae-text-muted)" />
              <div class="list-row__text">
                <div class="list-row__title">{{ task.title }}</div>
              </div>
            </div>
            <AeStatusBadge :value="task.status" variant="task" />
          </button>
        </div>
      </div>
    </section>

    <!-- Smooth Slide-Over: Approval Review -->
    <AeDrawer
      :open="Boolean(inspectingApproval)"
      title="Review Details"
      :subtitle="inspectingApproval?.title"
      width="480px"
      @close="inspectingApproval = null"
    >
      <AeApprovalCard
        v-if="inspectingApproval"
        :item="inspectingApproval"
        :queued-command-id="queuedCommandForApproval(inspectingApproval.id)"
        default-expanded
        @decide="handleDecide"
      />
    </AeDrawer>

    <!-- Smooth Slide-Over: On-Demand Activity Log -->
    <AeDrawer
      :open="showActivityDrawer"
      title="Activity Log"
      :subtitle="`Monotonic stream · seq #${app.lastSeenSeq}`"
      width="460px"
      @close="showActivityDrawer = false"
    >
      <div v-if="recentEvents.length === 0" class="calm-empty">No events recorded yet.</div>
      <div v-else class="event-list mono">
        <div v-for="ev in recentEvents" :key="ev.seq" class="event-row">
          <span class="event-seq">#{{ ev.seq }}</span>
          <span class="event-type">{{ ev.event_type }}</span>
          <span class="muted">{{ formatTime(ev.created_at) }}</span>
        </div>
      </div>
    </AeDrawer>
  </div>
</template>

<style scoped>
.mc-view {
  display: flex;
  flex-direction: column;
  gap: 22px;
}

.mc-actions {
  display: flex;
  gap: 8px;
}

.glance-grid {
  display: grid;
  grid-template-columns: repeat(4, minmax(0, 1fr));
  gap: 14px;
}

@media (max-width: 900px) {
  .glance-grid {
    grid-template-columns: repeat(2, minmax(0, 1fr));
  }
}

.glance-card {
  text-align: left;
  display: flex;
  flex-direction: column;
  gap: 8px;
  padding: 18px 20px;
  position: relative;
  overflow: hidden;
}

.glance-card--amber {
  border-color: var(--ae-amber-border);
}

.glance-card--rose {
  border-color: var(--ae-rose-border);
}

.glance-top {
  display: flex;
  align-items: center;
  justify-content: space-between;
}

.glance-label {
  font-size: 12px;
  font-weight: 550;
  color: var(--ae-text-secondary);
}

.glance-val {
  font-size: 30px;
  font-weight: 650;
  line-height: 1.1;
  letter-spacing: -0.03em;
}

.glance-denom {
  font-size: 18px;
  font-weight: 500;
  color: var(--ae-text-muted);
}

.glance-foot {
  display: flex;
  align-items: center;
  justify-content: space-between;
  margin-top: 2px;
}

.glance-sub {
  font-size: 12px;
  color: var(--ae-text-muted);
}

.glance-arrow {
  font-size: 12px;
  color: var(--ae-text-muted);
  opacity: 0;
  transform: translateX(-4px);
  transition:
    opacity var(--ae-duration-fast) var(--ae-ease-standard),
    transform var(--ae-duration-fast) var(--ae-ease-out-expo);
}

.glance-card:hover .glance-arrow {
  opacity: 1;
  transform: translateX(0);
  color: var(--ae-accent-primary);
}

.panel {
  display: flex;
  flex-direction: column;
  gap: 8px;
  padding: 18px 20px;
}

.panel-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  padding-bottom: 6px;
}

.panel-title {
  margin: 0;
  font-size: 14.5px;
  font-weight: 600;
  letter-spacing: -0.015em;
}

.calm-empty {
  display: flex;
  align-items: center;
  gap: 10px;
  padding: 20px 14px;
  border-radius: var(--ae-radius-sm);
  background: var(--ae-bg-sunken);
  color: var(--ae-text-secondary);
  font-size: 13px;
}

.hairline-list {
  display: flex;
  flex-direction: column;
}

.list-row {
  width: 100%;
  text-align: left;
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
  padding: 11px 10px;
  margin: 0 -10px;
  width: calc(100% + 20px);
  border: none;
  border-radius: var(--ae-radius-sm);
  background: transparent;
  cursor: pointer;
  position: relative;
  transition: background-color var(--ae-duration-fast) var(--ae-ease-standard);
}

.list-row:not(:last-child)::after {
  content: '';
  position: absolute;
  left: 10px;
  right: 10px;
  bottom: 0;
  height: 1px;
  background: var(--ae-border-subtle);
}

.list-row:hover {
  background: var(--ae-bg-hover);
}

.list-row:hover::after {
  opacity: 0;
}

.list-row--alert {
  background: var(--ae-rose-bg);
}

.list-row__main {
  display: flex;
  align-items: center;
  gap: 11px;
  min-width: 0;
  flex: 1;
}

.list-row__text {
  min-width: 0;
  flex: 1;
}

.list-row__title {
  font-weight: 550;
  font-size: 13px;
  color: var(--ae-text-primary);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.list-row__sub {
  font-size: 12px;
  color: var(--ae-text-muted);
  margin-top: 1px;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.list-row__cta {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  font-size: 12px;
  font-weight: 600;
  color: var(--ae-accent-primary);
  white-space: nowrap;
}

.row-arrow {
  display: inline-block;
  transition: transform var(--ae-duration-fast) var(--ae-ease-out-expo);
}

.list-row:hover .row-arrow {
  transform: translateX(3px);
}

.event-list {
  display: flex;
  flex-direction: column;
  font-size: 12px;
}

.event-row {
  display: grid;
  grid-template-columns: 52px 1fr auto;
  gap: 8px;
  padding: 9px 4px;
  border-bottom: 1px solid var(--ae-border-subtle);
}

.event-row:last-child {
  border-bottom: none;
}

.event-seq {
  color: var(--ae-accent-primary);
  font-weight: 600;
}

.event-type {
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.tier-panel-title-wrap {
  display: flex;
  align-items: center;
  gap: 8px;
}

.tier-readiness-grid {
  display: grid;
  grid-template-columns: repeat(3, minmax(0, 1fr));
  gap: 10px;
}

.tier-card {
  display: flex;
  flex-direction: column;
  gap: 10px;
  padding: 12px 13px;
  border-radius: var(--ae-radius-sm, 8px);
  border: 1px solid var(--ae-border-subtle);
  background: var(--ae-bg-sunken);
}

.tier-card--ready {
  border-color: var(--ae-emerald-border, rgba(16, 185, 129, 0.28));
}

.tier-card__head {
  display: flex;
  align-items: flex-start;
  justify-content: space-between;
  gap: 8px;
}

.tier-card__kicker {
  font-size: 10px;
  letter-spacing: 0.06em;
  color: var(--ae-text-muted);
}

.tier-card__title {
  font-size: 13.5px;
  font-weight: 620;
  color: var(--ae-text-primary);
  margin-top: 1px;
}

.tier-card__sub {
  font-size: 11px;
  color: var(--ae-text-muted);
  margin-top: 1px;
}

.tier-checks {
  display: flex;
  flex-direction: column;
  border-top: 1px solid var(--ae-border-subtle);
  padding-top: 6px;
}

.tier-check-row {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  padding: 6px 4px;
  border: none;
  border-radius: 6px;
  background: transparent;
  color: inherit;
  text-align: left;
  cursor: pointer;
  transition: background var(--ae-duration-fast) var(--ae-ease-standard);
}

.tier-check-row:hover {
  background: var(--ae-bg-hover);
}

.tier-check-left {
  display: inline-flex;
  align-items: center;
  gap: 7px;
  min-width: 0;
}

.tier-check-icon {
  width: 14px;
  height: 14px;
  flex-shrink: 0;
}

.tier-check-icon--ok {
  color: var(--ae-emerald-fg);
}

.tier-check-icon--pending {
  color: var(--ae-amber-fg);
}

.tier-check-icon--opt {
  color: var(--ae-text-muted);
  opacity: 0.7;
}

.tier-check-label {
  font-size: 12px;
  color: var(--ae-text-secondary);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.tier-check-val {
  font-size: 11px;
  color: var(--ae-text-muted);
  white-space: nowrap;
  flex-shrink: 0;
}

@media (max-width: 980px) {
  .tier-readiness-grid {
    grid-template-columns: 1fr;
  }
}

@media (max-width: 768px) {
  .mc-view {
    gap: 12px;
  }

  .glance-card {
    padding: 12px 14px;
  }

  .glance-val {
    font-size: 22px;
  }

  .glance-arrow {
    opacity: 0.7;
    transform: none;
  }

  .panel {
    padding: 12px 14px;
  }
}
</style>
