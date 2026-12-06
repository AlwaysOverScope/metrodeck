<script setup lang="ts">
import { computed, onMounted, reactive, ref, watch } from 'vue';
import { useAppStore } from '@/stores/app';
import { useSettingsStore } from '@/stores/settings';
import type {
  ComputeCapabilities,
  ComputeHostPolicy,
  ComputeJobRecord,
  HostComputeMode,
} from '@/types/protocol';

const props = defineProps<{
  infraId: string;
  infraName: string;
  isLocal?: boolean;
  initialPolicy?: ComputeHostPolicy | null;
}>();

const emit = defineEmits<{
  (e: 'updated'): void;
}>();

const app = useAppStore();
const settings = useSettingsStore();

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

const defaultPolicy = (): ComputeHostPolicy => ({
  compute_mode: 'active',
  kill_switch_engaged: false,
  kill_switch_reason: null,
  kill_switch_engaged_at: null,
  owner_present: false,
  reclaim_on_owner_active: true,
  catalog_visible: true,
  catalog_requires_approval: true,
  allow_isolated_builds: true,
  allow_direct_ssh: false,
  allow_container_network: false,
  max_cpu_pct: 75,
  max_memory_mb: null,
  max_concurrent_jobs: 2,
  default_grant_ttl_secs: 3600,
  max_direct_ssh_ttl_secs: 1800,
  allowed_toolchains: [],
  default_container_image: null,
  updated_at: null,
});

const policy = reactive<ComputeHostPolicy>({
  ...defaultPolicy(),
  ...(props.initialPolicy ?? {}),
});
const capabilities = ref<ComputeCapabilities | null>(null);
const jobs = ref<ComputeJobRecord[]>([]);
const loading = ref(false);
const busy = ref(false);
const showAdvanced = ref(false);
const maxMemoryInput = ref<string>(
  props.initialPolicy?.max_memory_mb != null ? String(props.initialPolicy.max_memory_mb) : ''
);

function applyPolicy(next: Partial<ComputeHostPolicy> | null | undefined) {
  if (!next) return;
  Object.assign(policy, defaultPolicy(), next);
  maxMemoryInput.value = policy.max_memory_mb != null ? String(policy.max_memory_mb) : '';
}

watch(
  () => props.initialPolicy,
  (val) => {
    if (val) applyPolicy(val);
  },
  { deep: true }
);

watch(
  () => props.infraId,
  () => {
    void refreshComputeState();
  }
);

const activeJobs = computed(() =>
  jobs.value.filter((j) => j.status === 'queued' || j.status === 'syncing' || j.status === 'running')
);

const statusSummary = computed<{ label: string; cls: string }>(() => {
  if (policy.kill_switch_engaged) {
    return { label: 'Cut Off · Kill Switch', cls: 'ae-pill--rose' };
  }
  if (policy.compute_mode === 'paused') {
    return { label: 'Paused', cls: 'ae-pill--rose' };
  }
  if (policy.compute_mode === 'draining') {
    return { label: 'Draining', cls: 'ae-pill--amber' };
  }
  if (policy.compute_mode === 'idle_only') {
    return policy.owner_present
      ? { label: 'Owner Active · Blocked', cls: 'ae-pill--amber' }
      : { label: 'Away · Hosting Agents', cls: 'ae-pill--cyan' };
  }
  return { label: 'Active · Hosting Compute', cls: 'ae-pill--emerald' };
});

async function refreshComputeState() {
  loading.value = true;
  try {
    if (props.isLocal || props.infraId === 'local-pc') {
      const resp = await fetch(`${apiBase()}/api/v1/local-infra/compute-policy`, {
        headers: authHeaders(),
      });
      if (resp.ok) {
        const data = (await resp.json()) as {
          policy?: ComputeHostPolicy;
          capabilities?: ComputeCapabilities;
        };
        if (data.policy) applyPolicy(data.policy);
        if (data.capabilities) capabilities.value = data.capabilities;
      }
    } else {
      const catResp = await fetch(`${apiBase()}/api/v1/compute/catalog?include_paused=true`, {
        headers: authHeaders(),
      });
      if (catResp.ok) {
        const cat = (await catResp.json()) as {
          entries?: Array<{ infra_id: string; capabilities?: ComputeCapabilities | null }>;
        };
        const match = cat.entries?.find((e) => e.infra_id === props.infraId);
        if (match?.capabilities) capabilities.value = match.capabilities;
      }
    }

    const jobsResp = await fetch(
      `${apiBase()}/api/v1/compute/jobs?infra_id=${encodeURIComponent(props.infraId)}`,
      { headers: authHeaders() }
    );
    if (jobsResp.ok) {
      const jData = (await jobsResp.json()) as { jobs?: ComputeJobRecord[] };
      jobs.value = Array.isArray(jData.jobs) ? jData.jobs.slice(0, 8) : [];
    }
  } catch {
    // Non-fatal background refresh
  } finally {
    loading.value = false;
  }
}

async function patchPolicy(patch: Record<string, unknown>, toastTitle?: string) {
  if (busy.value) return;
  busy.value = true;
  try {
    const url =
      props.isLocal || props.infraId === 'local-pc'
        ? `${apiBase()}/api/v1/local-infra/compute-policy`
        : `${apiBase()}/api/v1/infras/${encodeURIComponent(props.infraId)}/compute-policy`;
    const resp = await fetch(url, {
      method: 'PUT',
      headers: authHeaders(),
      body: JSON.stringify(patch),
    });
    const data = await resp.json().catch(() => ({}));
    if (!resp.ok) {
      throw new Error(data.error || `HTTP ${resp.status}`);
    }
    if (data.policy) applyPolicy(data.policy);
    if (toastTitle) {
      const killed = Number(data.jobs_terminated ?? 0);
      app.addToast(
        'success',
        toastTitle,
        killed > 0 ? `Terminated ${killed} running agent compute job(s).` : undefined
      );
    }
    emit('updated');
    void refreshComputeState();
  } catch (err) {
    app.addToast('danger', 'Failed to update compute policy', String(err));
  } finally {
    busy.value = false;
  }
}

async function setComputeMode(mode: HostComputeMode) {
  await patchPolicy({ compute_mode: mode }, `Compute mode set to ${mode.replace('_', ' ')}`);
}

async function setOwnerPresent(present: boolean) {
  if (busy.value) return;
  busy.value = true;
  try {
    const url =
      props.isLocal || props.infraId === 'local-pc'
        ? `${apiBase()}/api/v1/local-infra/owner-activity`
        : `${apiBase()}/api/v1/infras/${encodeURIComponent(props.infraId)}/compute-policy`;
    const method = props.isLocal || props.infraId === 'local-pc' ? 'POST' : 'PUT';
    const resp = await fetch(url, {
      method,
      headers: authHeaders(),
      body: JSON.stringify({ owner_present: present }),
    });
    const data = await resp.json().catch(() => ({}));
    if (!resp.ok) throw new Error(data.error || `HTTP ${resp.status}`);
    if (data.policy) applyPolicy(data.policy);
    const killed = Number(data.jobs_terminated ?? 0);
    app.addToast(
      present ? 'info' : 'success',
      present ? 'Machine reclaimed for owner use' : 'Away mode active — agents may use idle compute',
      killed > 0 ? `Cut off ${killed} running agent job(s).` : undefined
    );
    emit('updated');
    void refreshComputeState();
  } catch (err) {
    app.addToast('danger', 'Failed to update owner presence', String(err));
  } finally {
    busy.value = false;
  }
}

async function triggerKillSwitch(engage: boolean, resumeMode: HostComputeMode = 'active') {
  if (busy.value) return;
  busy.value = true;
  try {
    const url =
      props.isLocal || props.infraId === 'local-pc'
        ? `${apiBase()}/api/v1/local-infra/kill-switch`
        : `${apiBase()}/api/v1/infras/${encodeURIComponent(props.infraId)}/kill-switch`;
    const resp = await fetch(url, {
      method: 'POST',
      headers: authHeaders(),
      body: JSON.stringify({
        engage,
        revoke_grants: true,
        resume_mode: resumeMode,
        reason: engage ? `Owner engaged Kill Switch on ${props.infraName}` : null,
      }),
    });
    const data = await resp.json().catch(() => ({}));
    if (!resp.ok) throw new Error(data.error || `HTTP ${resp.status}`);
    if (data.policy) applyPolicy(data.policy);
    if (engage) {
      app.addToast(
        'warning',
        `Kill Switch engaged on ${props.infraName}`,
        `Terminated ${data.jobs_terminated ?? 0} job(s) and revoked ${data.grants_revoked ?? 0} compute grant(s).`
      );
    } else {
      app.addToast('success', `Compute hosting resumed (${resumeMode.replace('_', ' ')})`);
    }
    emit('updated');
    void refreshComputeState();
  } catch (err) {
    app.addToast('danger', 'Kill switch request failed', String(err));
  } finally {
    busy.value = false;
  }
}

async function killSingleJob(jobId: string) {
  try {
    const resp = await fetch(`${apiBase()}/api/v1/compute/jobs/${encodeURIComponent(jobId)}`, {
      method: 'DELETE',
      headers: authHeaders(),
    });
    if (!resp.ok) throw new Error(`HTTP ${resp.status}`);
    app.addToast('info', 'Compute job terminated', jobId);
    void refreshComputeState();
  } catch (err) {
    app.addToast('danger', 'Failed to cancel compute job', String(err));
  }
}

async function saveAdvancedQuotas() {
  const parsedMem = maxMemoryInput.value.trim() ? Number(maxMemoryInput.value.trim()) : null;
  await patchPolicy(
    {
      catalog_requires_approval: policy.catalog_requires_approval,
      allow_isolated_builds: policy.allow_isolated_builds,
      allow_direct_ssh: policy.allow_direct_ssh,
      allow_container_network: policy.allow_container_network,
      reclaim_on_owner_active: policy.reclaim_on_owner_active,
      max_cpu_pct: Number(policy.max_cpu_pct) || 75,
      max_concurrent_jobs: Number(policy.max_concurrent_jobs) || 2,
      max_memory_mb: parsedMem && Number.isFinite(parsedMem) ? parsedMem : null,
    },
    'Compute quotas & security policy saved'
  );
}

const modeOptions: Array<{ id: HostComputeMode; label: string }> = [
  { id: 'active', label: 'Active' },
  { id: 'idle_only', label: 'Away / Idle' },
  { id: 'draining', label: 'Drain' },
  { id: 'paused', label: 'Paused' },
];

onMounted(() => {
  void refreshComputeState();
});
</script>

<template>
  <div class="ae-card compute-panel" :class="{ 'compute-panel--killed': policy.kill_switch_engaged }">
    <div class="compute-panel__head">
      <div class="compute-panel__title-row">
        <svg class="compute-panel__icon" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" aria-hidden="true">
          <rect x="4" y="4" width="16" height="16" rx="2.5" />
          <path d="M9 9h6v6H9z" />
          <path d="M9 2v2M15 2v2M9 20v2M15 20v2M2 9h2M2 15h2M20 9h2M20 15h2" stroke-linecap="round" />
        </svg>
        <div>
          <div class="compute-panel__title">Agent Compute Hosting &amp; Kill Switch</div>
          <div class="compute-panel__sub">
            Control whether agents can offload compiles, isolated VMs/containers, or SSH to {{ infraName }}.
          </div>
        </div>
      </div>

      <div class="compute-panel__head-actions">
        <span class="ae-pill" :class="statusSummary.cls">{{ statusSummary.label }}</span>
        <button
          v-if="!policy.kill_switch_engaged"
          type="button"
          class="ae-btn ae-btn--sm compute-kill-btn"
          :disabled="busy"
          @click="triggerKillSwitch(true)"
        >
          <svg viewBox="0 0 24 24" width="13" height="13" fill="none" stroke="currentColor" stroke-width="2" aria-hidden="true">
            <path d="M12 2v10" stroke-linecap="round" />
            <path d="M18.36 6.64a9 9 0 1 1-12.73 0" stroke-linecap="round" />
          </svg>
          Cut Off Agents
        </button>
        <button
          v-else
          type="button"
          class="ae-btn ae-btn--primary ae-btn--sm"
          :disabled="busy"
          @click="triggerKillSwitch(false, 'active')"
        >
          Resume Hosting
        </button>
      </div>
    </div>

    <!-- Engaged Kill Switch Alert Banner -->
    <div v-if="policy.kill_switch_engaged" class="compute-kill-banner">
      <div>
        <strong>Kill Switch Active</strong> — All agent compute jobs and elevated grants on this machine are blocked.
        <span v-if="policy.kill_switch_reason" class="muted"> ({{ policy.kill_switch_reason }})</span>
      </div>
      <div style="display: flex; gap: 6px; flex-wrap: wrap">
        <button
          type="button"
          class="ae-btn ae-btn--ghost ae-btn--sm"
          :disabled="busy"
          @click="triggerKillSwitch(false, 'idle_only')"
        >
          Resume in Away Mode
        </button>
      </div>
    </div>

    <!-- Mode Switcher & Away/Present Controls -->
    <div class="compute-controls-row">
      <div class="ae-segmented" role="group" aria-label="Host compute mode">
        <button
          v-for="opt in modeOptions"
          :key="opt.id"
          type="button"
          class="ae-segmented__btn"
          :class="{ 'ae-segmented__btn--active': policy.compute_mode === opt.id && !policy.kill_switch_engaged }"
          :disabled="busy"
          @click="setComputeMode(opt.id)"
        >
          {{ opt.label }}
        </button>
      </div>

      <div v-if="policy.compute_mode === 'idle_only' && !policy.kill_switch_engaged" class="compute-away-row">
        <button
          v-if="!policy.owner_present"
          type="button"
          class="ae-btn ae-btn--sm compute-reclaim-btn"
          :disabled="busy"
          @click="setOwnerPresent(true)"
        >
          I'm Back · Reclaim Machine
        </button>
        <button
          v-else
          type="button"
          class="ae-btn ae-btn--primary ae-btn--sm"
          :disabled="busy"
          @click="setOwnerPresent(false)"
        >
          Step Away · Allow Agents
        </button>
      </div>

      <button
        type="button"
        class="ae-btn ae-btn--ghost ae-btn--sm"
        @click="showAdvanced = !showAdvanced"
      >
        {{ showAdvanced ? 'Hide Policy' : 'Quotas & Security' }}
      </button>
    </div>

    <!-- Hardware & Toolchain Capabilities Strip -->
    <div v-if="capabilities" class="compute-caps-strip mono">
      <span class="ae-pill">{{ capabilities.os }}/{{ capabilities.arch }}</span>
      <span class="ae-pill">{{ capabilities.cpu_cores }} cores</span>
      <span v-if="capabilities.gpu_name" class="ae-pill ae-pill--violet">
        {{ capabilities.gpu_name }}
      </span>
      <span
        v-for="tc in capabilities.toolchains.slice(0, 10)"
        :key="tc"
        class="ae-pill compute-tc-pill"
      >
        {{ tc }}
      </span>
      <span class="ae-pill" :class="policy.allow_direct_ssh ? 'ae-pill--rose' : ''">
        {{ policy.allow_direct_ssh ? 'Direct SSH Opt-In' : 'Isolated Only' }}
      </span>
    </div>

    <!-- Collapsible Quotas & Isolation Governance -->
    <div v-if="showAdvanced" class="compute-advanced">
      <div class="compute-toggles-grid">
        <label class="compute-check">
          <input v-model="policy.catalog_requires_approval" type="checkbox" />
          <span>Require Inbox approval before agents browse catalog</span>
        </label>
        <label class="compute-check">
          <input v-model="policy.allow_isolated_builds" type="checkbox" />
          <span>Allow isolated VM / container / sandbox builds</span>
        </label>
        <label class="compute-check">
          <input v-model="policy.allow_direct_ssh" type="checkbox" />
          <span>Allow elevated Direct SSH requests (time-bounded, Vault-brokered)</span>
        </label>
        <label class="compute-check">
          <input v-model="policy.allow_container_network" type="checkbox" />
          <span>Allow network egress inside build containers (cargo/npm fetch)</span>
        </label>
        <label class="compute-check">
          <input v-model="policy.reclaim_on_owner_active" type="checkbox" />
          <span>Auto-terminate agent jobs when owner returns in Away Mode</span>
        </label>
      </div>

      <div class="compute-quotas-grid">
        <div class="ae-field">
          <label class="ae-label">Max CPU %</label>
          <input
            v-model.number="policy.max_cpu_pct"
            type="number"
            min="10"
            max="100"
            class="ae-input ae-input--sm mono"
          />
        </div>
        <div class="ae-field">
          <label class="ae-label">Max Concurrent Jobs</label>
          <input
            v-model.number="policy.max_concurrent_jobs"
            type="number"
            min="1"
            max="32"
            class="ae-input ae-input--sm mono"
          />
        </div>
        <div class="ae-field">
          <label class="ae-label">RAM Cap (MiB, optional)</label>
          <input
            v-model="maxMemoryInput"
            type="number"
            min="256"
            placeholder="e.g. 8192"
            class="ae-input ae-input--sm mono"
          />
        </div>
        <div class="ae-field" style="justify-content: flex-end">
          <button
            type="button"
            class="ae-btn ae-btn--primary ae-btn--sm"
            :disabled="busy"
            @click="saveAdvancedQuotas"
          >
            Save Policy
          </button>
        </div>
      </div>
    </div>

    <!-- Live Active & Recent Offloaded Jobs -->
    <div v-if="jobs.length > 0" class="compute-jobs-list">
      <div class="compute-jobs-head">
        <span class="overline">
          Compute Jobs ({{ activeJobs.length }} active · {{ jobs.length }} recent)
        </span>
        <button
          type="button"
          class="ae-btn ae-btn--ghost ae-btn--sm"
          :disabled="loading"
          @click="refreshComputeState"
        >
          Refresh
        </button>
      </div>
      <div v-for="job in jobs.slice(0, 4)" :key="job.job_id" class="compute-job-row mono">
        <div class="compute-job-row__main">
          <span
            class="ae-pill"
            :class="
              job.status === 'running'
                ? 'ae-pill--cyan'
                : job.status === 'succeeded'
                  ? 'ae-pill--emerald'
                  : job.status === 'killed_by_switch' || job.status === 'failed'
                    ? 'ae-pill--rose'
                    : ''
            "
          >
            {{ job.status }}
          </span>
          <span class="ae-pill">{{ job.isolation_used }}</span>
          <span class="compute-job-cmd" :title="job.command">{{ job.command }}</span>
        </div>
        <div class="compute-job-row__actions">
          <span v-if="job.duration_ms != null" class="muted" style="font-size: 11px">
            {{ (job.duration_ms / 1000).toFixed(1) }}s
          </span>
          <button
            v-if="job.status === 'running' || job.status === 'queued'"
            type="button"
            class="ae-btn ae-btn--sm compute-kill-btn"
            @click="killSingleJob(job.job_id)"
          >
            Kill
          </button>
        </div>
      </div>
    </div>
  </div>
</template>

<style scoped>
.compute-panel {
  display: flex;
  flex-direction: column;
  gap: 12px;
  padding: 14px 16px;
}

.compute-panel--killed {
  border-color: rgba(244, 63, 94, 0.45);
}

.compute-panel__head {
  display: flex;
  align-items: flex-start;
  justify-content: space-between;
  gap: 12px;
  flex-wrap: wrap;
}

.compute-panel__title-row {
  display: flex;
  align-items: flex-start;
  gap: 10px;
}

.compute-panel__icon {
  width: 18px;
  height: 18px;
  margin-top: 2px;
  color: var(--ae-accent, #22d3ee);
  flex-shrink: 0;
}

.compute-panel__title {
  font-size: 13.5px;
  font-weight: 600;
  color: var(--ae-text-primary);
}

.compute-panel__sub {
  font-size: 12px;
  color: var(--ae-text-muted);
  margin-top: 2px;
}

.compute-panel__head-actions {
  display: flex;
  align-items: center;
  gap: 8px;
  flex-wrap: wrap;
}

.compute-kill-btn {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  border-color: rgba(244, 63, 94, 0.5);
  color: var(--ae-rose, #f43f5e);
  background: rgba(244, 63, 94, 0.08);
}

.compute-kill-btn:hover {
  background: rgba(244, 63, 94, 0.16);
}

.compute-reclaim-btn {
  border-color: rgba(245, 158, 11, 0.5);
  color: var(--ae-amber, #f59e0b);
  background: rgba(245, 158, 11, 0.08);
}

.compute-kill-banner {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
  flex-wrap: wrap;
  padding: 9px 12px;
  border-radius: 8px;
  background: rgba(244, 63, 94, 0.1);
  border: 1px solid rgba(244, 63, 94, 0.35);
  font-size: 12px;
  color: var(--ae-text-primary);
}

.compute-controls-row {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
  flex-wrap: wrap;
}

.compute-away-row {
  display: flex;
  align-items: center;
  gap: 8px;
}

.compute-caps-strip {
  display: flex;
  align-items: center;
  gap: 6px;
  flex-wrap: wrap;
  font-size: 11px;
}

.compute-tc-pill {
  opacity: 0.88;
}

.compute-advanced {
  display: flex;
  flex-direction: column;
  gap: 12px;
  padding-top: 10px;
  border-top: 1px solid var(--ae-border);
}

.compute-toggles-grid {
  display: grid;
  grid-template-columns: repeat(auto-fit, minmax(240px, 1fr));
  gap: 8px;
}

.compute-check {
  display: flex;
  align-items: center;
  gap: 8px;
  font-size: 12px;
  color: var(--ae-text-primary);
  cursor: pointer;
}

.compute-quotas-grid {
  display: grid;
  grid-template-columns: repeat(auto-fit, minmax(130px, 1fr));
  gap: 10px;
  align-items: end;
}

.compute-jobs-list {
  display: flex;
  flex-direction: column;
  gap: 6px;
  padding-top: 10px;
  border-top: 1px solid var(--ae-border);
}

.compute-jobs-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
}

.compute-job-row {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  padding: 6px 8px;
  border-radius: 6px;
  background: var(--ae-surface-2, rgba(255, 255, 255, 0.03));
  font-size: 11.5px;
}

.compute-job-row__main {
  display: flex;
  align-items: center;
  gap: 6px;
  min-width: 0;
  flex: 1;
}

.compute-job-cmd {
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  color: var(--ae-text-primary);
}

.compute-job-row__actions {
  display: flex;
  align-items: center;
  gap: 8px;
  flex-shrink: 0;
}
</style>
