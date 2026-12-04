<script setup lang="ts">
import { computed, ref } from 'vue';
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

const healthyInfraCount = computed(
  () => app.infraNodes.filter((n) => n.health === 'healthy').length
);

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
