<script setup lang="ts">
import { computed, onActivated, onDeactivated, onMounted, onUnmounted, ref, watch } from 'vue';
import { RouterLink } from 'vue-router';
import { useAppStore } from '@/stores/app';
import { useSettingsStore } from '@/stores/settings';
import type {
  ApprovalItem,
  ComputeCatalogEntry,
  ComputeJobRecord,
  ComputeJobStatus,
} from '@/types/protocol';
import {
  buildKanbanColumns,
  buildMachineLanes,
  extractComputeApprovalMeta,
  formatIsolationLabel,
  formatJobElapsed,
  formatJobLimitsSummary,
  formatJobStatusLabel,
  type MachineQueueLane,
} from '@/utils/computeJobsBoard';

const app = useAppStore();
const settings = useSettingsStore();

const jobs = ref<ComputeJobRecord[]>([]);
const catalog = ref<ComputeCatalogEntry[]>([]);
const loading = ref(false);
const initialLoaded = ref(false);
const fetchError = ref<string | null>(null);
const lastUpdatedAt = ref<string | null>(null);

const boardMode = ref<'kanban' | 'machines'>('kanban');
const selectedMachineId = ref<string | null>(null);
const searchQuery = ref('');
const expandedJobIds = ref<Record<string, boolean>>({});
const expandedMachineRecent = ref<Record<string, boolean>>({});
const cancellingJobIds = ref<Record<string, boolean>>({});
const decidingApprovalIds = ref<Record<string, boolean>>({});
const togglingKillSwitchIds = ref<Record<string, boolean>>({});
const nowMs = ref(Date.now());

let pollTimer: ReturnType<typeof setInterval> | null = null;
let clockTimer: ReturnType<typeof setInterval> | null = null;

function apiBase(): string {
  return (settings.serverUrl || 'http://127.0.0.1:8420').replace(/\/+$/, '');
}

function authHeaders(): Record<string, string> {
  const headers: Record<string, string> = {
    'Content-Type': 'application/json',
    Accept: 'application/json',
  };
  if (settings.authToken?.trim()) {
    headers.Authorization = `Bearer ${settings.authToken.trim()}`;
  }
  return headers;
}

const columns = computed(() =>
  buildKanbanColumns(jobs.value, app.approvals, {
    machineId: selectedMachineId.value,
    query: searchQuery.value,
    finishedLimit: 30,
  })
);

const allColumns = computed(() =>
  buildKanbanColumns(jobs.value, app.approvals, {
    machineId: null,
    query: '',
    finishedLimit: 30,
  })
);

const machineLanes = computed(() =>
  buildMachineLanes(catalog.value, jobs.value, app.approvals, searchQuery.value)
);

const selectedMachineName = computed(() => {
  if (!selectedMachineId.value) return null;
  return (
    machineLanes.value.find((m) => m.infraId === selectedMachineId.value)?.name ??
    selectedMachineId.value
  );
});

const onlineMachinesCount = computed(
  () => machineLanes.value.filter((m) => m.health !== 'offline').length
);

const hasActiveJobs = computed(
  () => allColumns.value.running.length > 0 || allColumns.value.queued.length > 0
);

function syncClockTimer() {
  if (hasActiveJobs.value) {
    if (clockTimer === null) {
      nowMs.value = Date.now();
      clockTimer = setInterval(() => {
        nowMs.value = Date.now();
      }, 1000);
    }
  } else if (clockTimer !== null) {
    clearInterval(clockTimer);
    clockTimer = null;
  }
}

watch(hasActiveJobs, syncClockTimer, { immediate: true });

async function refreshBoard(silent = false) {
  if (loading.value && silent) return;
  if (!silent) loading.value = true;
  try {
    const [jobsResp, catalogResp] = await Promise.all([
      fetch(`${apiBase()}/api/v1/compute/jobs`, { headers: authHeaders() }),
      fetch(`${apiBase()}/api/v1/compute/catalog?include_paused=true`, {
        headers: authHeaders(),
      }),
    ]);

    if (!jobsResp.ok) {
      throw new Error(`Jobs request failed (HTTP ${jobsResp.status})`);
    }
    const jobsData = (await jobsResp.json()) as { jobs?: ComputeJobRecord[] };
    jobs.value = Array.isArray(jobsData.jobs) ? jobsData.jobs : [];

    if (catalogResp.ok) {
      const catData = (await catalogResp.json()) as { entries?: ComputeCatalogEntry[] };
      catalog.value = Array.isArray(catData.entries) ? catData.entries : [];
    }

    fetchError.value = null;
    initialLoaded.value = true;
    nowMs.value = Date.now();
    lastUpdatedAt.value = new Date().toLocaleTimeString([], {
      hour: '2-digit',
      minute: '2-digit',
      second: '2-digit',
    });
  } catch (err) {
    fetchError.value = String(err);
  } finally {
    loading.value = false;
  }
}

function startPolling() {
  if (pollTimer !== null) return;
  pollTimer = setInterval(() => {
    if (typeof document !== 'undefined' && document.hidden) return;
    void refreshBoard(true);
  }, 3000);
}

function stopPolling() {
  if (pollTimer !== null) {
    clearInterval(pollTimer);
    pollTimer = null;
  }
  if (clockTimer !== null) {
    clearInterval(clockTimer);
    clockTimer = null;
  }
}

onMounted(() => {
  void refreshBoard(false);
  startPolling();
  syncClockTimer();
});

onActivated(() => {
  void refreshBoard(false);
  startPolling();
  syncClockTimer();
});

onDeactivated(() => {
  stopPolling();
});

onUnmounted(() => {
  stopPolling();
});

function toggleJobExpanded(jobId: string) {
  expandedJobIds.value = {
    ...expandedJobIds.value,
    [jobId]: !expandedJobIds.value[jobId],
  };
}

function toggleMachineRecent(infraId: string) {
  expandedMachineRecent.value = {
    ...expandedMachineRecent.value,
    [infraId]: !expandedMachineRecent.value[infraId],
  };
}

function selectMachineFilter(infraId: string) {
  selectedMachineId.value = selectedMachineId.value === infraId ? null : infraId;
}

function jobStatusTone(status: ComputeJobStatus): 'emerald' | 'cyan' | 'amber' | 'rose' | 'muted' {
  switch (status) {
    case 'running':
      return 'emerald';
    case 'syncing':
    case 'queued':
      return 'cyan';
    case 'succeeded':
      return 'emerald';
    case 'timed_out':
    case 'cancelled':
      return 'amber';
    case 'failed':
    case 'killed_by_switch':
      return 'rose';
    default:
      return 'muted';
  }
}

function formatTtl(sec: number | null): string {
  if (!sec || sec <= 0) return 'Default TTL';
  if (sec < 60) return `${sec}s`;
  if (sec < 3600) return `${Math.round(sec / 60)}m`;
  const hrs = sec / 3600;
  return `${Number.isInteger(hrs) ? hrs : hrs.toFixed(1)}h`;
}

function formatRelativeTime(iso: string | null | undefined): string {
  if (!iso) return '';
  const ts = Date.parse(iso);
  if (!Number.isFinite(ts)) return '';
  const diffSec = Math.max(0, Math.floor((nowMs.value - ts) / 1000));
  if (diffSec < 60) return `${diffSec}s ago`;
  const mins = Math.floor(diffSec / 60);
  if (mins < 60) return `${mins}m ago`;
  const hrs = Math.floor(mins / 60);
  if (hrs < 24) return `${hrs}h ago`;
  return `${Math.floor(hrs / 24)}d ago`;
}

function requesterLabel(entityId: string | null | undefined): string {
  if (!entityId) return 'Agent';
  const match = app.agents.find((a) => a.entity_id === entityId);
  return match?.name || entityId;
}

async function cancelJob(job: ComputeJobRecord) {
  if (cancellingJobIds.value[job.job_id]) return;
  cancellingJobIds.value = { ...cancellingJobIds.value, [job.job_id]: true };
  try {
    const resp = await fetch(`${apiBase()}/api/v1/compute/jobs/${encodeURIComponent(job.job_id)}`, {
      method: 'DELETE',
      headers: authHeaders(),
    });
    const data = await resp.json().catch(() => ({}));
    if (!resp.ok) {
      throw new Error(data.error || `HTTP ${resp.status}`);
    }
    app.addToast(
      'info',
      job.status === 'running' ? 'Job stopped' : 'Queued job rejected',
      `${job.infra_name} · ${job.job_id}`
    );
    await refreshBoard(false);
  } catch (err) {
    app.addToast('danger', 'Failed to stop job', String(err));
  } finally {
    const next = { ...cancellingJobIds.value };
    delete next[job.job_id];
    cancellingJobIds.value = next;
  }
}

async function decideComputeApproval(item: ApprovalItem, approve: boolean) {
  if (decidingApprovalIds.value[item.id]) return;
  decidingApprovalIds.value = { ...decidingApprovalIds.value, [item.id]: true };
  try {
    await app.decideApproval(item.id, {
      approve,
      note: approve ? 'Approved from Jobs Queue' : 'Rejected from Jobs Queue',
    });
    await refreshBoard(false);
  } catch (err) {
    app.addToast('danger', 'Failed to record decision', String(err));
  } finally {
    const next = { ...decidingApprovalIds.value };
    delete next[item.id];
    decidingApprovalIds.value = next;
  }
}

async function toggleMachineKillSwitch(lane: MachineQueueLane) {
  if (togglingKillSwitchIds.value[lane.infraId]) return;
  togglingKillSwitchIds.value = { ...togglingKillSwitchIds.value, [lane.infraId]: true };
  const engage = !lane.killSwitchEngaged;
  try {
    const url = lane.isLocal
      ? `${apiBase()}/api/v1/local-infra/kill-switch`
      : `${apiBase()}/api/v1/infras/${encodeURIComponent(lane.infraId)}/kill-switch`;
    const resp = await fetch(url, {
      method: 'POST',
      headers: authHeaders(),
      body: JSON.stringify({
        engage,
        revoke_grants: engage,
        resume_mode: 'active',
        reason: engage ? `Cut off from Jobs Queue (${lane.name})` : null,
      }),
    });
    const data = await resp.json().catch(() => ({}));
    if (!resp.ok) {
      throw new Error(data.error || `HTTP ${resp.status}`);
    }
    if (engage) {
      app.addToast(
        'warning',
        `Cut off jobs on ${lane.name}`,
        `Stopped ${data.jobs_terminated ?? 0} active job(s).`
      );
    } else {
      app.addToast('success', `${lane.name} resumed`, 'Accepting authorized compute jobs again.');
    }
    await refreshBoard(false);
  } catch (err) {
    app.addToast('danger', 'Kill switch request failed', String(err));
  } finally {
    const next = { ...togglingKillSwitchIds.value };
    delete next[lane.infraId];
    togglingKillSwitchIds.value = next;
  }
}
</script>

<template>
  <div class="jobs-view">
    <header class="fleet-head">
      <div class="fleet-head__title">
        <div class="machines-title-row">
          <h1 class="ae-page-title">Machines</h1>
          <nav class="machines-subtabs" aria-label="Machines sections">
            <RouterLink to="/infra" class="machines-subtab">
              Fleet
            </RouterLink>
            <RouterLink to="/infra/jobs" class="machines-subtab machines-subtab--active">
              Jobs Queue
              <span
                v-if="allColumns.running.length + allColumns.queued.length + allColumns.needsApproval.length > 0"
                class="machines-subtab__badge mono tabular"
              >
                {{ allColumns.running.length + allColumns.queued.length + allColumns.needsApproval.length }}
              </span>
            </RouterLink>
          </nav>
        </div>
        <p class="fleet-head__sub">
          <span class="mono tabular">{{ allColumns.running.length }}</span> running ·
          <span class="mono tabular">{{ allColumns.queued.length }}</span> queued ·
          <span class="mono tabular">{{ allColumns.needsApproval.length }}</span> awaiting approval ·
          <span class="mono tabular">{{ onlineMachinesCount }}</span>
          {{ onlineMachinesCount === 1 ? 'machine' : 'machines' }} online
          <template v-if="lastUpdatedAt"> · updated {{ lastUpdatedAt }}</template>
        </p>
      </div>

      <div class="fleet-head__actions">
        <label class="fleet-search">
          <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.7" aria-hidden="true">
            <circle cx="11" cy="11" r="6.5" />
            <path d="M16 16l4.5 4.5" stroke-linecap="round" />
          </svg>
          <input
            v-model="searchQuery"
            type="search"
            placeholder="Filter command, machine, job id"
            aria-label="Filter compute jobs"
          />
        </label>

        <div class="ae-segmented" role="tablist" aria-label="Board layout">
          <button
            type="button"
            role="tab"
            class="ae-segmented__btn"
            :class="{ 'ae-segmented__btn--active': boardMode === 'kanban' }"
            :aria-selected="boardMode === 'kanban'"
            @click="boardMode = 'kanban'"
          >
            Kanban
          </button>
          <button
            type="button"
            role="tab"
            class="ae-segmented__btn"
            :class="{ 'ae-segmented__btn--active': boardMode === 'machines' }"
            :aria-selected="boardMode === 'machines'"
            @click="boardMode = 'machines'"
          >
            By Machine
          </button>
        </div>

        <button
          type="button"
          class="ae-btn ae-btn--ghost ae-btn--sm"
          :disabled="loading"
          @click="refreshBoard(false)"
        >
          <svg
            viewBox="0 0 20 20"
            width="14"
            height="14"
            fill="none"
            class="refresh-icon"
            :class="{ 'refresh-icon--spin': loading }"
            aria-hidden="true"
          >
            <path
              d="M15.6 10a5.6 5.6 0 1 1-1.65-3.95L16 8M16 4.2V8h-3.8"
              stroke="currentColor"
              stroke-width="1.6"
              stroke-linecap="round"
              stroke-linejoin="round"
            />
          </svg>
          Refresh
        </button>
      </div>
    </header>

    <div v-if="fetchError" class="jobs-error-banner" role="alert">
      <span>Could not refresh compute queue: {{ fetchError }}</span>
      <button type="button" class="ae-btn ae-btn--ghost ae-btn--sm" @click="refreshBoard(false)">
        Retry
      </button>
    </div>

    <!-- Left-sorted Machines Strip (Kanban filter + live slot & kill-switch bar) -->
    <section v-if="boardMode === 'kanban' && machineLanes.length > 0" class="machines-strip" aria-label="Machines queue status">
      <div class="machines-strip__head">
        <span class="machines-strip__title">Machines (busiest first)</span>
        <button
          v-if="selectedMachineId"
          type="button"
          class="ae-btn ae-btn--ghost ae-btn--sm"
          @click="selectedMachineId = null"
        >
          Showing {{ selectedMachineName }} · Clear filter
        </button>
      </div>

      <div class="machines-strip__cards">
        <div
          v-for="lane in machineLanes"
          :key="lane.infraId"
          class="machine-chip-card"
          :class="{
            'machine-chip-card--selected': selectedMachineId === lane.infraId,
            'machine-chip-card--busy': lane.runningJobs.length > 0 || lane.queuedJobs.length > 0,
            'machine-chip-card--cutoff': lane.killSwitchEngaged,
          }"
          role="button"
          tabindex="0"
          :aria-pressed="selectedMachineId === lane.infraId"
          @click="selectMachineFilter(lane.infraId)"
          @keydown.enter.prevent="selectMachineFilter(lane.infraId)"
          @keydown.space.prevent="selectMachineFilter(lane.infraId)"
        >
          <div class="machine-chip-card__top">
            <div class="machine-chip-card__name-wrap">
              <span class="machine-chip-card__name">{{ lane.name }}</span>
              <span v-if="lane.isLocal" class="ae-pill ae-pill--muted mono" style="font-size: 9.5px">
                This PC
              </span>
            </div>
            <span class="status-chip" :class="`status-chip--${lane.availabilityTone}`">
              <span class="status-chip__dot" aria-hidden="true" />
              {{ lane.availabilityLabel }}
            </span>
          </div>

          <div class="machine-chip-card__metrics mono tabular">
            <span>
              <strong>{{ lane.activeSlots }}/{{ lane.maxConcurrentJobs }}</strong> slots
            </span>
            <span class="muted" title="Job routing priority (higher gets jobs first)">
              P{{ lane.jobPriority }}
            </span>
            <span v-if="lane.queuedJobs.length > 0" class="metric-cyan">
              {{ lane.queuedJobs.length }} queued
            </span>
            <span v-if="lane.pendingApprovals.length > 0" class="metric-amber">
              {{ lane.pendingApprovals.length }} pending
            </span>
            <span v-if="lane.cpuPct !== null" class="muted">
              CPU {{ lane.cpuPct }}%
            </span>
            <span v-if="lane.memoryLabel" class="muted">
              RAM {{ lane.memoryLabel }}
            </span>
          </div>

          <div class="machine-chip-card__foot">
            <div class="slot-meter" aria-hidden="true">
              <div
                class="slot-meter__fill"
                :class="{
                  'slot-meter__fill--full': lane.slotUtilizationPct >= 100,
                  'slot-meter__fill--cutoff': lane.killSwitchEngaged,
                }"
                :style="{ width: `${lane.slotUtilizationPct}%` }"
              />
            </div>
            <button
              v-if="lane.health !== 'offline'"
              type="button"
              class="machine-chip-card__switch"
              :class="lane.killSwitchEngaged ? 'machine-chip-card__switch--resume' : 'machine-chip-card__switch--cutoff'"
              :disabled="Boolean(togglingKillSwitchIds[lane.infraId])"
              @click.stop="toggleMachineKillSwitch(lane)"
            >
              {{
                togglingKillSwitchIds[lane.infraId]
                  ? 'Working…'
                  : lane.killSwitchEngaged
                    ? 'Resume'
                    : 'Cut Off'
              }}
            </button>
          </div>
        </div>
      </div>
    </section>

    <!-- KANBAN VIEW: Left-sorted workflow columns -->
    <section
      v-if="boardMode === 'kanban'"
      class="kanban-board"
      aria-label="Compute jobs kanban board"
    >
      <!-- Column 1 (Leftmost): RUNNING -->
      <div class="kanban-col">
        <header class="kanban-col__head">
          <div class="kanban-col__title-row">
            <span class="col-dot col-dot--emerald" :class="{ 'col-dot--pulse': columns.running.length > 0 }" aria-hidden="true" />
            <h2 class="kanban-col__title">Running</h2>
            <span class="kanban-col__count mono tabular">{{ columns.running.length }}</span>
          </div>
          <p class="kanban-col__hint">Actively being chewed away · oldest first</p>
        </header>

        <div class="kanban-col__list">
          <article
            v-for="job in columns.running"
            :key="job.job_id"
            class="job-card job-card--running"
          >
            <div class="job-card__top">
              <div class="job-card__meta-left">
                <span class="machine-pill">{{ job.infra_name }}</span>
                <span class="iso-pill mono">
                  {{ job.container_runtime || formatIsolationLabel(job.isolation_used) }}
                </span>
              </div>
              <span class="job-elapsed mono tabular">
                {{ formatJobElapsed(job, nowMs) }}
              </span>
            </div>

            <pre
              class="job-card__cmd mono"
              :class="{ 'job-card__cmd--expanded': expandedJobIds[job.job_id] }"
              @click="toggleJobExpanded(job.job_id)"
            >{{ job.command }}</pre>

            <div v-if="formatJobLimitsSummary(job).length > 0" class="job-card__limits mono tabular">
              <span v-for="pill in formatJobLimitsSummary(job)" :key="pill" class="limit-pill">
                {{ pill }}
              </span>
            </div>

            <div class="job-card__footer">
              <span class="job-card__requester" :title="job.job_id">
                {{ requesterLabel(job.requester_entity_id) }} ·
                <span class="mono">{{ job.job_id.slice(0, 12) }}</span>
              </span>

              <div class="job-card__actions">
                <button
                  type="button"
                  class="ae-btn ae-btn--ghost ae-btn--xs"
                  @click="toggleJobExpanded(job.job_id)"
                >
                  {{ expandedJobIds[job.job_id] ? 'Hide' : 'Output' }}
                </button>
                <button
                  type="button"
                  class="ae-btn ae-btn--danger ae-btn--xs"
                  :disabled="Boolean(cancellingJobIds[job.job_id])"
                  @click="cancelJob(job)"
                >
                  {{ cancellingJobIds[job.job_id] ? 'Stopping…' : 'Stop' }}
                </button>
              </div>
            </div>

            <div v-if="expandedJobIds[job.job_id]" class="job-card__drawer">
              <div v-if="job.workdir" class="job-drawer__row mono">
                <span class="muted">workdir:</span> {{ job.workdir }}
              </div>
              <div v-if="job.stdout_tail" class="job-drawer__block">
                <span class="job-drawer__label">stdout</span>
                <pre class="job-drawer__pre mono">{{ job.stdout_tail }}</pre>
              </div>
              <div v-if="job.stderr_tail" class="job-drawer__block">
                <span class="job-drawer__label job-drawer__label--rose">stderr</span>
                <pre class="job-drawer__pre mono">{{ job.stderr_tail }}</pre>
              </div>
              <p v-if="!job.stdout_tail && !job.stderr_tail" class="job-drawer__empty">
                No output captured yet.
              </p>
            </div>
          </article>

          <div v-if="columns.running.length === 0" class="kanban-empty">
            <span class="kanban-empty__title">No active jobs</span>
            <span class="kanban-empty__sub">Running builds appear here on the left.</span>
          </div>
        </div>
      </div>

      <!-- Column 2: QUEUED -->
      <div class="kanban-col">
        <header class="kanban-col__head">
          <div class="kanban-col__title-row">
            <span class="col-dot col-dot--cyan" aria-hidden="true" />
            <h2 class="kanban-col__title">Queued</h2>
            <span class="kanban-col__count mono tabular">{{ columns.queued.length }}</span>
          </div>
          <p class="kanban-col__hint">Waiting in FIFO order · reject before it runs</p>
        </header>

        <div class="kanban-col__list">
          <article
            v-for="(job, idx) in columns.queued"
            :key="job.job_id"
            class="job-card job-card--queued"
          >
            <div class="job-card__top">
              <div class="job-card__meta-left">
                <span
                  class="queue-pos mono tabular"
                  :class="job.status === 'syncing' ? 'queue-pos--syncing' : ''"
                >
                  {{ job.status === 'syncing' ? 'Syncing' : `#${idx + 1}` }}
                </span>
                <span class="machine-pill">{{ job.infra_name }}</span>
                <span class="iso-pill mono">{{ formatIsolationLabel(job.isolation_used) }}</span>
              </div>
              <span class="job-elapsed mono tabular">
                {{ formatJobElapsed(job, nowMs) }}
              </span>
            </div>

            <pre
              class="job-card__cmd mono"
              :class="{ 'job-card__cmd--expanded': expandedJobIds[job.job_id] }"
              @click="toggleJobExpanded(job.job_id)"
            >{{ job.command }}</pre>

            <div v-if="formatJobLimitsSummary(job).length > 0" class="job-card__limits mono tabular">
              <span v-for="pill in formatJobLimitsSummary(job)" :key="pill" class="limit-pill">
                {{ pill }}
              </span>
            </div>

            <div class="job-card__footer">
              <span class="job-card__requester" :title="job.job_id">
                {{ requesterLabel(job.requester_entity_id) }} ·
                <span class="mono">{{ job.job_id.slice(0, 12) }}</span>
              </span>

              <div class="job-card__actions">
                <button
                  type="button"
                  class="ae-btn ae-btn--danger ae-btn--xs"
                  :disabled="Boolean(cancellingJobIds[job.job_id])"
                  @click="cancelJob(job)"
                >
                  {{ cancellingJobIds[job.job_id] ? 'Rejecting…' : 'Reject' }}
                </button>
              </div>
            </div>
          </article>

          <div v-if="columns.queued.length === 0" class="kanban-empty">
            <span class="kanban-empty__title">Queue is clear</span>
            <span class="kanban-empty__sub">Incoming jobs wait here in FIFO order.</span>
          </div>
        </div>
      </div>

      <!-- Column 3: NEEDS APPROVAL -->
      <div class="kanban-col">
        <header class="kanban-col__head">
          <div class="kanban-col__title-row">
            <span class="col-dot col-dot--amber" aria-hidden="true" />
            <h2 class="kanban-col__title">Needs Approval</h2>
            <span
              class="kanban-col__count mono tabular"
              :class="{ 'kanban-col__count--amber': columns.needsApproval.length > 0 }"
            >
              {{ columns.needsApproval.length }}
            </span>
          </div>
          <p class="kanban-col__hint">Machine build requests awaiting your decision</p>
        </header>

        <div class="kanban-col__list">
          <article
            v-for="item in columns.needsApproval"
            :key="item.id"
            class="job-card job-card--approval"
          >
            <template v-for="meta in [extractComputeApprovalMeta(item)]" :key="item.id + '-meta'">
              <div class="job-card__top">
                <div class="job-card__meta-left">
                  <span class="machine-pill">{{ meta.infraName }}</span>
                  <span
                    class="tier-pill"
                    :class="meta.accessTier === 'direct_ssh' ? 'tier-pill--rose' : 'tier-pill--amber'"
                  >
                    {{ meta.tierLabel }}
                  </span>
                </div>
                <span class="job-elapsed mono tabular">
                  {{ formatRelativeTime(item.created_at) }}
                </span>
              </div>

              <p class="approval-card__reason">{{ meta.reason }}</p>

              <div class="job-card__limits mono tabular">
                <span class="limit-pill">{{ meta.isolationLabel }}</span>
                <span v-if="meta.ttlSeconds" class="limit-pill">
                  TTL {{ formatTtl(meta.ttlSeconds) }}
                </span>
              </div>

              <div class="job-card__footer">
                <span class="job-card__requester">
                  {{ requesterLabel(meta.requester) }}
                </span>

                <div class="job-card__actions">
                  <button
                    type="button"
                    class="ae-btn ae-btn--danger ae-btn--xs"
                    :disabled="Boolean(decidingApprovalIds[item.id])"
                    @click="decideComputeApproval(item, false)"
                  >
                    Reject
                  </button>
                  <button
                    type="button"
                    class="ae-btn ae-btn--primary ae-btn--xs"
                    :disabled="Boolean(decidingApprovalIds[item.id])"
                    @click="decideComputeApproval(item, true)"
                  >
                    {{ decidingApprovalIds[item.id] ? 'Saving…' : 'Approve' }}
                  </button>
                </div>
              </div>
            </template>
          </article>

          <div v-if="columns.needsApproval.length === 0" class="kanban-empty">
            <span class="kanban-empty__title">Nothing waiting</span>
            <span class="kanban-empty__sub">Compute access prompts appear here for quick approve or reject.</span>
          </div>
        </div>
      </div>

      <!-- Column 4 (Rightmost): FINISHED -->
      <div class="kanban-col kanban-col--muted">
        <header class="kanban-col__head">
          <div class="kanban-col__title-row">
            <span class="col-dot col-dot--muted" aria-hidden="true" />
            <h2 class="kanban-col__title">Finished</h2>
            <span class="kanban-col__count mono tabular">
              {{ columns.finished.length }}<template v-if="columns.totalFinished > columns.finished.length">/{{ columns.totalFinished }}</template>
            </span>
          </div>
          <p class="kanban-col__hint">Recent builds · newest first</p>
        </header>

        <div class="kanban-col__list">
          <article
            v-for="job in columns.finished"
            :key="job.job_id"
            class="job-card job-card--finished"
          >
            <div class="job-card__top">
              <div class="job-card__meta-left">
                <span class="status-chip" :class="`status-chip--${jobStatusTone(job.status)}`">
                  <span class="status-chip__dot" aria-hidden="true" />
                  {{ formatJobStatusLabel(job.status) }}
                </span>
                <span class="machine-pill">{{ job.infra_name }}</span>
                <span v-if="job.exit_code != null" class="iso-pill mono tabular">
                  exit {{ job.exit_code }}
                </span>
              </div>
              <span class="job-elapsed mono tabular">
                {{ formatJobElapsed(job, nowMs) }}
              </span>
            </div>

            <pre
              class="job-card__cmd mono"
              :class="{ 'job-card__cmd--expanded': expandedJobIds[job.job_id] }"
              @click="toggleJobExpanded(job.job_id)"
            >{{ job.command }}</pre>

            <p v-if="job.kill_reason || job.error" class="job-card__error">
              {{ job.kill_reason || job.error }}
            </p>

            <div class="job-card__footer">
              <span class="job-card__requester">
                {{ requesterLabel(job.requester_entity_id) }}
                <template v-if="job.finished_at"> · {{ formatRelativeTime(job.finished_at) }}</template>
                <template v-if="job.artifacts_fetched.length > 0">
                  · {{ job.artifacts_fetched.length }}
                  {{ job.artifacts_fetched.length === 1 ? 'artifact' : 'artifacts' }}
                </template>
              </span>

              <div class="job-card__actions">
                <button
                  type="button"
                  class="ae-btn ae-btn--ghost ae-btn--xs"
                  @click="toggleJobExpanded(job.job_id)"
                >
                  {{ expandedJobIds[job.job_id] ? 'Hide' : 'Logs' }}
                </button>
              </div>
            </div>

            <div v-if="expandedJobIds[job.job_id]" class="job-card__drawer">
              <div class="job-drawer__row mono">
                <span class="muted">id:</span> {{ job.job_id }}
                <template v-if="job.container_runtime"> · {{ job.container_runtime }}</template>
                <template v-if="job.host_version"> · v{{ job.host_version }}</template>
              </div>
              <div v-if="job.artifacts_fetched.length > 0" class="job-drawer__row mono">
                <span class="muted">artifacts:</span> {{ job.artifacts_fetched.join(', ') }}
              </div>
              <div v-if="job.stdout_tail" class="job-drawer__block">
                <span class="job-drawer__label">stdout</span>
                <pre class="job-drawer__pre mono">{{ job.stdout_tail }}</pre>
              </div>
              <div v-if="job.stderr_tail" class="job-drawer__block">
                <span class="job-drawer__label job-drawer__label--rose">stderr</span>
                <pre class="job-drawer__pre mono">{{ job.stderr_tail }}</pre>
              </div>
              <p v-if="!job.stdout_tail && !job.stderr_tail && !job.error" class="job-drawer__empty">
                No log tail saved for this job.
              </p>
            </div>
          </article>

          <div v-if="columns.finished.length === 0" class="kanban-empty">
            <span class="kanban-empty__title">{{ initialLoaded ? 'No finished jobs yet' : 'Loading jobs…' }}</span>
            <span class="kanban-empty__sub">Completed, failed, and stopped jobs appear here.</span>
          </div>
        </div>
      </div>
    </section>

    <!-- BY MACHINE VIEW: Left-sorted machine lanes -->
    <section v-else class="machine-lanes-board" aria-label="Jobs grouped by machine">
      <div
        v-for="lane in machineLanes"
        :key="lane.infraId"
        class="kanban-col machine-lane"
      >
        <header class="kanban-col__head">
          <div class="machine-lane__head-top">
            <div class="machine-chip-card__name-wrap">
              <h2 class="kanban-col__title">{{ lane.name }}</h2>
              <span v-if="lane.isLocal" class="ae-pill ae-pill--muted mono" style="font-size: 9.5px">
                This PC
              </span>
            </div>
            <button
              v-if="lane.health !== 'offline'"
              type="button"
              class="machine-chip-card__switch"
              :class="lane.killSwitchEngaged ? 'machine-chip-card__switch--resume' : 'machine-chip-card__switch--cutoff'"
              :disabled="Boolean(togglingKillSwitchIds[lane.infraId])"
              @click="toggleMachineKillSwitch(lane)"
            >
              {{ lane.killSwitchEngaged ? 'Resume' : 'Cut Off' }}
            </button>
          </div>

          <div class="machine-lane__meta mono tabular">
            <span class="status-chip" :class="`status-chip--${lane.availabilityTone}`">
              <span class="status-chip__dot" aria-hidden="true" />
              {{ lane.availabilityLabel }}
            </span>
            <span>{{ lane.activeSlots }}/{{ lane.maxConcurrentJobs }} slots</span>
            <span v-if="lane.cpuPct !== null" class="muted">CPU {{ lane.cpuPct }}%</span>
            <span v-if="lane.memoryLabel" class="muted">{{ lane.memoryLabel }}</span>
          </div>
        </header>

        <div class="kanban-col__list">
          <template v-if="lane.runningJobs.length > 0">
            <div class="lane-section-label">Running ({{ lane.runningJobs.length }})</div>
            <article
              v-for="job in lane.runningJobs"
              :key="job.job_id"
              class="job-card job-card--running"
            >
              <div class="job-card__top">
                <span class="iso-pill mono">{{ job.container_runtime || formatIsolationLabel(job.isolation_used) }}</span>
                <span class="job-elapsed mono tabular">{{ formatJobElapsed(job, nowMs) }}</span>
              </div>
              <pre class="job-card__cmd mono" @click="toggleJobExpanded(job.job_id)">{{ job.command }}</pre>
              <div class="job-card__footer">
                <span class="job-card__requester">{{ requesterLabel(job.requester_entity_id) }}</span>
                <button
                  type="button"
                  class="ae-btn ae-btn--danger ae-btn--xs"
                  :disabled="Boolean(cancellingJobIds[job.job_id])"
                  @click="cancelJob(job)"
                >
                  Stop
                </button>
              </div>
            </article>
          </template>

          <template v-if="lane.queuedJobs.length > 0">
            <div class="lane-section-label">Queued ({{ lane.queuedJobs.length }})</div>
            <article
              v-for="(job, idx) in lane.queuedJobs"
              :key="job.job_id"
              class="job-card job-card--queued"
            >
              <div class="job-card__top">
                <span class="queue-pos mono tabular">
                  {{ job.status === 'syncing' ? 'Syncing' : `#${idx + 1}` }}
                </span>
                <span class="job-elapsed mono tabular">{{ formatJobElapsed(job, nowMs) }}</span>
              </div>
              <pre class="job-card__cmd mono">{{ job.command }}</pre>
              <div class="job-card__footer">
                <span class="job-card__requester">{{ requesterLabel(job.requester_entity_id) }}</span>
                <button
                  type="button"
                  class="ae-btn ae-btn--danger ae-btn--xs"
                  :disabled="Boolean(cancellingJobIds[job.job_id])"
                  @click="cancelJob(job)"
                >
                  Reject
                </button>
              </div>
            </article>
          </template>

          <template v-if="lane.pendingApprovals.length > 0">
            <div class="lane-section-label">Needs Approval ({{ lane.pendingApprovals.length }})</div>
            <article
              v-for="item in lane.pendingApprovals"
              :key="item.id"
              class="job-card job-card--approval"
            >
              <template v-for="meta in [extractComputeApprovalMeta(item)]" :key="item.id + '-lane-meta'">
                <div class="job-card__top">
                  <span class="tier-pill tier-pill--amber">{{ meta.tierLabel }}</span>
                  <span class="job-elapsed mono tabular">{{ formatRelativeTime(item.created_at) }}</span>
                </div>
                <p class="approval-card__reason">{{ meta.reason }}</p>
                <div class="job-card__footer">
                  <span class="job-card__requester">{{ requesterLabel(meta.requester) }}</span>
                  <div class="job-card__actions">
                    <button
                      type="button"
                      class="ae-btn ae-btn--danger ae-btn--xs"
                      :disabled="Boolean(decidingApprovalIds[item.id])"
                      @click="decideComputeApproval(item, false)"
                    >
                      Reject
                    </button>
                    <button
                      type="button"
                      class="ae-btn ae-btn--primary ae-btn--xs"
                      :disabled="Boolean(decidingApprovalIds[item.id])"
                      @click="decideComputeApproval(item, true)"
                    >
                      Approve
                    </button>
                  </div>
                </div>
              </template>
            </article>
          </template>

          <div
            v-if="lane.runningJobs.length === 0 && lane.queuedJobs.length === 0 && lane.pendingApprovals.length === 0"
            class="kanban-empty"
          >
            <span class="kanban-empty__title">Idle</span>
            <span class="kanban-empty__sub">No active or queued jobs on this machine.</span>
          </div>

          <div v-if="lane.finishedJobs.length > 0" class="lane-recent">
            <button
              type="button"
              class="lane-recent__toggle"
              @click="toggleMachineRecent(lane.infraId)"
            >
              <span>Recent finished ({{ lane.finishedJobs.length }})</span>
              <span class="mono">{{ expandedMachineRecent[lane.infraId] ? '−' : '+' }}</span>
            </button>
            <div v-if="expandedMachineRecent[lane.infraId]" class="lane-recent__list">
              <article
                v-for="job in lane.finishedJobs"
                :key="job.job_id"
                class="job-card job-card--finished"
              >
                <div class="job-card__top">
                  <span class="status-chip" :class="`status-chip--${jobStatusTone(job.status)}`">
                    <span class="status-chip__dot" aria-hidden="true" />
                    {{ formatJobStatusLabel(job.status) }}
                  </span>
                  <span class="job-elapsed mono tabular">{{ formatJobElapsed(job, nowMs) }}</span>
                </div>
                <pre class="job-card__cmd mono">{{ job.command }}</pre>
              </article>
            </div>
          </div>
        </div>
      </div>

      <div v-if="machineLanes.length === 0" class="kanban-empty">
        <span class="kanban-empty__title">No machines registered</span>
        <span class="kanban-empty__sub">Add a machine in Machines → Fleet to offload compute jobs.</span>
      </div>
    </section>
  </div>
</template>

<style scoped>
.jobs-view {
  display: flex;
  flex-direction: column;
  gap: 16px;
}

.fleet-head {
  display: flex;
  align-items: flex-start;
  justify-content: space-between;
  gap: 16px;
  flex-wrap: wrap;
}

.fleet-head__title {
  min-width: 0;
}

.machines-title-row {
  display: flex;
  align-items: center;
  gap: 14px;
  flex-wrap: wrap;
}

.machines-subtabs {
  display: inline-flex;
  align-items: center;
  gap: 2px;
  padding: 2px;
  border-radius: var(--ae-radius-sm);
  background: var(--ae-bg-sunken);
  border: 1px solid var(--ae-border-subtle);
}

.machines-subtab {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  padding: 4px 10px;
  border-radius: calc(var(--ae-radius-sm) - 2px);
  font-size: var(--ae-text-xs);
  font-weight: 550;
  color: var(--ae-text-secondary);
  text-decoration: none;
  transition:
    background-color var(--ae-duration-fast) var(--ae-ease-standard),
    color var(--ae-duration-fast) var(--ae-ease-standard);
}

.machines-subtab:hover {
  color: var(--ae-text-primary);
}

.machines-subtab--active {
  background: var(--ae-bg-surface);
  color: var(--ae-text-primary);
  box-shadow: var(--ae-shadow-xs, 0 1px 2px rgba(0, 0, 0, 0.14));
}

.machines-subtab__badge {
  font-size: 10px;
  padding: 0 5px;
  border-radius: 999px;
  background: var(--ae-accent-primary-soft);
  color: var(--ae-accent-primary);
  font-weight: 650;
}

.fleet-head__sub {
  margin: 5px 0 0;
  font-size: var(--ae-text-sm);
  color: var(--ae-text-muted);
  line-height: 1.45;
}

.fleet-head__actions {
  display: flex;
  align-items: center;
  gap: 8px;
  flex-wrap: wrap;
}

.fleet-search {
  display: flex;
  align-items: center;
  gap: 7px;
  height: 32px;
  min-width: 220px;
  padding: 0 10px;
  border: 1px solid var(--ae-border-subtle);
  border-radius: var(--ae-radius-sm);
  background: var(--ae-bg-surface);
  color: var(--ae-text-muted);
}

.fleet-search:focus-within {
  border-color: var(--ae-border-focus);
}

.fleet-search svg {
  width: 14px;
  height: 14px;
  flex: none;
}

.fleet-search input {
  flex: 1;
  min-width: 0;
  border: 0;
  background: none;
  outline: none;
  font: inherit;
  font-size: var(--ae-text-sm);
  color: var(--ae-text-primary);
}

.refresh-icon--spin {
  animation: ae-spin 0.9s linear infinite;
}

@keyframes ae-spin {
  from { transform: rotate(0deg); }
  to { transform: rotate(360deg); }
}

.jobs-error-banner {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
  padding: 9px 12px;
  border-radius: var(--ae-radius-md);
  background: var(--ae-rose-bg);
  border: 1px solid var(--ae-rose-border);
  color: var(--ae-rose-fg);
  font-size: var(--ae-text-xs);
}

/* Machines live strip */
.machines-strip {
  display: flex;
  flex-direction: column;
  gap: 8px;
}

.machines-strip__head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
}

.machines-strip__title {
  font-size: var(--ae-text-2xs);
  font-weight: 600;
  letter-spacing: 0.06em;
  text-transform: uppercase;
  color: var(--ae-text-muted);
}

.machines-strip__cards {
  display: flex;
  align-items: stretch;
  gap: 10px;
  overflow-x: auto;
  padding-bottom: 4px;
}

.machine-chip-card {
  flex: 0 0 236px;
  display: flex;
  flex-direction: column;
  gap: 8px;
  padding: 10px 12px;
  border-radius: var(--ae-radius-md);
  background: var(--ae-bg-surface);
  border: 1px solid var(--ae-border-subtle);
  cursor: pointer;
  transition:
    border-color var(--ae-duration-fast) var(--ae-ease-standard),
    background-color var(--ae-duration-fast) var(--ae-ease-standard);
}

.machine-chip-card:hover {
  border-color: var(--ae-border-strong);
  background: var(--ae-bg-surface-hover, var(--ae-bg-hover));
}

.machine-chip-card--busy {
  border-color: color-mix(in srgb, var(--ae-emerald-fg) 35%, var(--ae-border-subtle));
}

.machine-chip-card--cutoff {
  border-color: color-mix(in srgb, var(--ae-rose-fg) 42%, var(--ae-border-subtle));
}

.machine-chip-card--selected {
  border-color: var(--ae-accent-primary);
  background: var(--ae-accent-primary-soft);
}

.machine-chip-card__top {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 6px;
}

.machine-chip-card__name-wrap {
  display: flex;
  align-items: center;
  gap: 6px;
  min-width: 0;
}

.machine-chip-card__name {
  font-size: var(--ae-text-sm);
  font-weight: 600;
  color: var(--ae-text-primary);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.machine-chip-card__metrics {
  display: flex;
  flex-wrap: wrap;
  gap: 6px 10px;
  font-size: 11px;
  color: var(--ae-text-secondary);
}

.metric-cyan {
  color: var(--ae-cyan-fg);
  font-weight: 600;
}

.metric-amber {
  color: var(--ae-amber-fg);
  font-weight: 600;
}

.machine-chip-card__foot {
  display: flex;
  align-items: center;
  gap: 8px;
  margin-top: auto;
}

.slot-meter {
  flex: 1;
  height: 4px;
  border-radius: 999px;
  background: var(--ae-bg-sunken);
  overflow: hidden;
}

.slot-meter__fill {
  height: 100%;
  border-radius: 999px;
  background: var(--ae-emerald-fg);
  transition: width 200ms ease;
}

.slot-meter__fill--full {
  background: var(--ae-amber-fg);
}

.slot-meter__fill--cutoff {
  background: var(--ae-rose-fg);
}

.machine-chip-card__switch {
  border: 1px solid var(--ae-border-subtle);
  background: transparent;
  border-radius: var(--ae-radius-sm);
  padding: 2px 7px;
  font-size: 10.5px;
  font-weight: 600;
  cursor: pointer;
  transition: all var(--ae-duration-fast) var(--ae-ease-standard);
}

.machine-chip-card__switch--cutoff {
  color: var(--ae-rose-fg);
  border-color: color-mix(in srgb, var(--ae-rose-fg) 35%, transparent);
}

.machine-chip-card__switch--cutoff:hover {
  background: var(--ae-rose-bg);
}

.machine-chip-card__switch--resume {
  color: var(--ae-emerald-fg);
  border-color: color-mix(in srgb, var(--ae-emerald-fg) 40%, transparent);
}

.machine-chip-card__switch--resume:hover {
  background: var(--ae-emerald-bg);
}

/* Status chip (always dot + label) */
.status-chip {
  display: inline-flex;
  align-items: center;
  gap: 5px;
  font-size: 10.5px;
  font-weight: 600;
  white-space: nowrap;
}

.status-chip__dot {
  width: 6px;
  height: 6px;
  border-radius: 50%;
  background: currentColor;
  flex-shrink: 0;
}

.status-chip--emerald { color: var(--ae-emerald-fg); }
.status-chip--cyan { color: var(--ae-cyan-fg); }
.status-chip--amber { color: var(--ae-amber-fg); }
.status-chip--rose { color: var(--ae-rose-fg); }
.status-chip--muted { color: var(--ae-text-muted); }

/* Left-sorted Kanban Board */
.kanban-board,
.machine-lanes-board {
  display: grid;
  grid-auto-flow: column;
  grid-auto-columns: minmax(280px, 1fr);
  justify-content: start;
  gap: 12px;
  overflow-x: auto;
  align-items: start;
  padding-bottom: 8px;
}

.kanban-board {
  grid-template-columns: repeat(4, minmax(272px, 1fr));
}

.machine-lanes-board {
  grid-auto-columns: minmax(300px, 340px);
}

.kanban-col {
  display: flex;
  flex-direction: column;
  gap: 10px;
  min-width: 0;
  padding: 12px;
  border-radius: var(--ae-radius-md);
  background: var(--ae-bg-sunken);
  border: 1px solid var(--ae-border-subtle);
}

.kanban-col--muted {
  opacity: 0.94;
}

.kanban-col__head {
  display: flex;
  flex-direction: column;
  gap: 3px;
  padding-bottom: 8px;
  border-bottom: 1px solid var(--ae-border-subtle);
}

.kanban-col__title-row {
  display: flex;
  align-items: center;
  gap: 7px;
}

.col-dot {
  width: 8px;
  height: 8px;
  border-radius: 50%;
  flex-shrink: 0;
}

.col-dot--emerald { background: var(--ae-emerald-fg); }
.col-dot--cyan { background: var(--ae-cyan-fg); }
.col-dot--amber { background: var(--ae-amber-fg); }
.col-dot--muted { background: var(--ae-text-muted); }

.col-dot--pulse {
  box-shadow: 0 0 0 3px color-mix(in srgb, var(--ae-emerald-fg) 26%, transparent);
}

.kanban-col__title {
  margin: 0;
  font-size: var(--ae-text-sm);
  font-weight: 650;
  color: var(--ae-text-primary);
}

.kanban-col__count {
  margin-left: auto;
  font-size: 11px;
  font-weight: 650;
  padding: 1px 7px;
  border-radius: 999px;
  background: var(--ae-bg-surface);
  border: 1px solid var(--ae-border-subtle);
  color: var(--ae-text-secondary);
}

.kanban-col__count--amber {
  background: var(--ae-amber-bg);
  border-color: var(--ae-amber-border);
  color: var(--ae-amber-fg);
}

.kanban-col__hint {
  margin: 0;
  font-size: 11px;
  color: var(--ae-text-muted);
}

.kanban-col__list {
  display: flex;
  flex-direction: column;
  gap: 8px;
  min-height: 84px;
}

/* Job & Approval Cards */
.job-card {
  display: flex;
  flex-direction: column;
  gap: 8px;
  padding: 10px 11px;
  border-radius: var(--ae-radius-sm);
  background: var(--ae-bg-surface);
  border: 1px solid var(--ae-border-subtle);
  border-left-width: 3px;
  box-shadow: var(--ae-shadow-card);
}

.job-card--running {
  border-left-color: var(--ae-emerald-fg);
}

.job-card--queued {
  border-left-color: var(--ae-cyan-fg);
}

.job-card--approval {
  border-left-color: var(--ae-amber-fg);
}

.job-card--finished {
  border-left-color: var(--ae-border-strong);
}

.job-card__top {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
}

.job-card__meta-left {
  display: flex;
  align-items: center;
  gap: 5px;
  flex-wrap: wrap;
  min-width: 0;
}

.machine-pill {
  font-size: 11px;
  font-weight: 600;
  color: var(--ae-text-primary);
  background: var(--ae-bg-sunken);
  border: 1px solid var(--ae-border-subtle);
  padding: 1px 6px;
  border-radius: 4px;
  max-width: 148px;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.iso-pill {
  font-size: 10px;
  color: var(--ae-text-muted);
  padding: 1px 5px;
  border-radius: 4px;
  background: var(--ae-bg-sunken);
}

.queue-pos {
  font-size: 10.5px;
  font-weight: 700;
  padding: 1px 6px;
  border-radius: 4px;
  background: color-mix(in srgb, var(--ae-cyan-fg) 14%, transparent);
  color: var(--ae-cyan-fg);
}

.queue-pos--syncing {
  background: var(--ae-accent-primary-soft);
  color: var(--ae-accent-primary);
}

.tier-pill {
  font-size: 10.5px;
  font-weight: 600;
  padding: 1px 6px;
  border-radius: 4px;
}

.tier-pill--amber {
  background: var(--ae-amber-bg);
  color: var(--ae-amber-fg);
}

.tier-pill--rose {
  background: var(--ae-rose-bg);
  color: var(--ae-rose-fg);
}

.job-elapsed {
  font-size: 11px;
  color: var(--ae-text-muted);
  white-space: nowrap;
}

.job-card__cmd {
  margin: 0;
  padding: 6px 8px;
  border-radius: 4px;
  background: var(--ae-bg-sunken);
  border: 1px solid var(--ae-border-subtle);
  font-size: 11.5px;
  line-height: 1.4;
  color: var(--ae-text-primary);
  white-space: pre-wrap;
  word-break: break-word;
  display: -webkit-box;
  -webkit-line-clamp: 2;
  -webkit-box-orient: vertical;
  overflow: hidden;
  cursor: pointer;
}

.job-card__cmd--expanded {
  display: block;
  -webkit-line-clamp: unset;
  max-height: 180px;
  overflow-y: auto;
}

.approval-card__reason {
  margin: 0;
  font-size: 12px;
  line-height: 1.45;
  color: var(--ae-text-secondary);
  word-break: break-word;
}

.job-card__error {
  margin: 0;
  font-size: 11px;
  line-height: 1.4;
  color: var(--ae-rose-fg);
  word-break: break-word;
}

.job-card__limits {
  display: flex;
  flex-wrap: wrap;
  gap: 4px;
}

.limit-pill {
  font-size: 10px;
  padding: 1px 6px;
  border-radius: 4px;
  background: var(--ae-bg-sunken);
  color: var(--ae-text-secondary);
}

.job-card__footer {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
}

.job-card__requester {
  font-size: 11px;
  color: var(--ae-text-muted);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  min-width: 0;
}

.job-card__actions {
  display: flex;
  align-items: center;
  gap: 5px;
  flex-shrink: 0;
}

.ae-btn--xs {
  padding: 3px 8px;
  font-size: 11px;
  min-height: 24px;
}

.job-card__drawer {
  display: flex;
  flex-direction: column;
  gap: 6px;
  padding-top: 6px;
  border-top: 1px solid var(--ae-border-subtle);
}

.job-drawer__row {
  font-size: 10.5px;
  color: var(--ae-text-secondary);
  word-break: break-all;
}

.job-drawer__block {
  display: flex;
  flex-direction: column;
  gap: 3px;
}

.job-drawer__label {
  font-size: 10px;
  font-weight: 600;
  text-transform: uppercase;
  letter-spacing: 0.05em;
  color: var(--ae-text-muted);
}

.job-drawer__label--rose {
  color: var(--ae-rose-fg);
}

.job-drawer__pre {
  margin: 0;
  padding: 6px 8px;
  border-radius: 4px;
  background: var(--ae-bg-canvas, var(--ae-bg-sunken));
  border: 1px solid var(--ae-border-subtle);
  font-size: 10.5px;
  line-height: 1.4;
  color: var(--ae-text-secondary);
  max-height: 160px;
  overflow: auto;
  white-space: pre-wrap;
  word-break: break-word;
}

.job-drawer__empty {
  margin: 0;
  font-size: 11px;
  color: var(--ae-text-muted);
}

.kanban-empty {
  display: flex;
  flex-direction: column;
  align-items: flex-start;
  gap: 2px;
  padding: 14px 10px;
  border-radius: var(--ae-radius-sm);
  border: 1px dashed var(--ae-border-subtle);
}

.kanban-empty__title {
  font-size: 12px;
  font-weight: 600;
  color: var(--ae-text-secondary);
}

.kanban-empty__sub {
  font-size: 11px;
  color: var(--ae-text-muted);
  line-height: 1.4;
}

/* By Machine view extras */
.machine-lane__head-top {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
}

.machine-lane__meta {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 6px 10px;
  margin-top: 3px;
  font-size: 11px;
  color: var(--ae-text-secondary);
}

.lane-section-label {
  font-size: 10px;
  font-weight: 650;
  letter-spacing: 0.06em;
  text-transform: uppercase;
  color: var(--ae-text-muted);
  margin-top: 4px;
}

.lane-recent {
  margin-top: 4px;
  display: flex;
  flex-direction: column;
  gap: 6px;
}

.lane-recent__toggle {
  display: flex;
  align-items: center;
  justify-content: space-between;
  width: 100%;
  padding: 6px 8px;
  border-radius: var(--ae-radius-sm);
  border: 1px solid var(--ae-border-subtle);
  background: var(--ae-bg-surface);
  color: var(--ae-text-secondary);
  font: inherit;
  font-size: 11px;
  font-weight: 600;
  cursor: pointer;
}

.lane-recent__toggle:hover {
  color: var(--ae-text-primary);
  border-color: var(--ae-border-strong);
}

.lane-recent__list {
  display: flex;
  flex-direction: column;
  gap: 6px;
}
</style>
