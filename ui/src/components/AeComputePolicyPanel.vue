<script setup lang="ts">
import { computed, onMounted, onUnmounted, reactive, ref, watch } from 'vue';
import { useAppStore } from '@/stores/app';
import { useSettingsStore } from '@/stores/settings';
import {
  describeBudgetUsage,
  gibFieldToMib,
  mibToGibField,
  parseOptionalLimit,
  type HostJobBudget,
  type HostJobBudgetUsage,
} from '@/utils/computeBudget';
import type {
  ComputeCacheEntry,
  ComputeCapabilities,
  ComputeHostPolicy,
  ComputeIsolationMode,
  ComputeJobRecord,
  ComputeJobStatus,
  HostComputeMode,
  PermissionRule,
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
  isolated_builds_require_approval: true,
  allow_direct_ssh: false,
  allow_container_network: false,
  max_cpu_pct: 75,
  max_memory_mb: null,
  max_concurrent_jobs: 2,
  total_cpu_pct: null,
  total_memory_mb: null,
  total_disk_mb: null,
  default_grant_ttl_secs: 3600,
  max_direct_ssh_ttl_secs: 1800,
  allowed_toolchains: [],
  default_container_image: null,
  preferred_container_runtime: null,
  max_cache_mb: null,
  job_priority: 50,
  updated_at: null,
});

const policy = reactive<ComputeHostPolicy>({
  ...defaultPolicy(),
  ...(props.initialPolicy ?? {}),
});
const capabilities = ref<ComputeCapabilities | null>(null);
const jobs = ref<ComputeJobRecord[]>([]);
const caches = ref<ComputeCacheEntry[]>([]);
const hostGrants = ref<PermissionRule[]>([]);
const loading = ref(false);
const busy = ref(false);
const liveSaveStatus = ref<'idle' | 'saving' | 'saved' | 'error'>('idle');
const liveSaveNote = ref<string>('');
const showAdvanced = ref(false);
let liveDebounceTimer: ReturnType<typeof setTimeout> | null = null;
let liveSavedClearTimer: ReturnType<typeof setTimeout> | null = null;
let queuedLiveSave = false;
const maxMemoryInput = ref<string>(
  props.initialPolicy?.max_memory_mb != null ? String(props.initialPolicy.max_memory_mb) : ''
);
const maxCacheInput = ref<string>(
  props.initialPolicy?.max_cache_mb != null ? String(props.initialPolicy.max_cache_mb) : ''
);
const preferredRuntimeInput = ref<string>(
  props.initialPolicy?.preferred_container_runtime || 'auto'
);
// Limits shared by all builds running at once; blank means no combined limit.
const totalCpuInput = ref<string>('');
const totalMemoryGibInput = ref<string>('');
const totalDiskGibInput = ref<string>('');
const jobBudget = ref<HostJobBudget | null>(null);
const jobBudgetInUse = ref<HostJobBudgetUsage | null>(null);
const budgetUsageLine = computed(() => describeBudgetUsage(jobBudget.value, jobBudgetInUse.value));

function applyPolicy(next: Partial<ComputeHostPolicy> | null | undefined) {
  if (!next) return;
  Object.assign(policy, defaultPolicy(), next);
  maxMemoryInput.value = policy.max_memory_mb != null ? String(policy.max_memory_mb) : '';
  maxCacheInput.value = policy.max_cache_mb != null ? String(policy.max_cache_mb) : '';
  preferredRuntimeInput.value = policy.preferred_container_runtime || 'auto';
  totalCpuInput.value = policy.total_cpu_pct != null ? String(policy.total_cpu_pct) : '';
  totalMemoryGibInput.value = mibToGibField(policy.total_memory_mb);
  totalDiskGibInput.value = mibToGibField(policy.total_disk_mb);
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
    return { label: 'Cut Off', cls: 'ae-pill--rose' };
  }
  if (policy.compute_mode === 'paused') {
    return { label: 'Paused', cls: 'ae-pill--rose' };
  }
  if (policy.compute_mode === 'draining') {
    return { label: 'Finishing Builds', cls: 'ae-pill--amber' };
  }
  if (policy.compute_mode === 'idle_only') {
    return policy.owner_present
      ? { label: "You're Active · Blocked", cls: 'ae-pill--amber' }
      : { label: 'Away · Lending Machine', cls: 'ae-pill--cyan' };
  }
  return { label: 'Available for Agents', cls: 'ae-pill--emerald' };
});

function formatModeName(mode: HostComputeMode): string {
  if (mode === 'active') return 'Always Available';
  if (mode === 'idle_only') return 'When Away';
  if (mode === 'draining') return 'Finish & Stop';
  return 'Cut Off';
}

function formatJobStatus(status: ComputeJobStatus): string {
  switch (status) {
    case 'queued':
      return 'Queued';
    case 'syncing':
      return 'Syncing';
    case 'running':
      return 'Running';
    case 'succeeded':
      return 'Done';
    case 'failed':
      return 'Failed';
    case 'timed_out':
      return 'Timed Out';
    case 'killed_by_switch':
      return 'Cut Off';
    case 'cancelled':
      return 'Stopped';
  }
}

function formatIsolation(mode: ComputeIsolationMode): string {
  switch (mode) {
    case 'vm':
      return 'Isolated VM';
    case 'container':
      return 'Container';
    case 'sandbox_dir':
      return 'Sandbox';
    case 'direct_ssh':
      return 'Direct SSH';
    default:
      return 'Isolated';
  }
}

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
          job_budget?: HostJobBudget;
          job_budget_in_use?: HostJobBudgetUsage;
        };
        if (data.policy) applyPolicy(data.policy);
        if (data.capabilities) capabilities.value = data.capabilities;
        jobBudget.value = data.job_budget ?? null;
        jobBudgetInUse.value = data.job_budget_in_use ?? null;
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

    const cachesResp = await fetch(
      `${apiBase()}/api/v1/compute/caches?infra_id=${encodeURIComponent(props.infraId)}`,
      { headers: authHeaders() }
    );
    if (cachesResp.ok) {
      const cData = (await cachesResp.json()) as { caches?: ComputeCacheEntry[] };
      caches.value = Array.isArray(cData.caches) ? cData.caches : [];
    }

    const permResp = await fetch(`${apiBase()}/api/v1/permissions`, { headers: authHeaders() });
    if (permResp.ok) {
      const pData = (await permResp.json()) as { rules?: PermissionRule[] };
      const nowMs = Date.now();
      const targetSuffix = `.${props.infraId}`;
      hostGrants.value = (Array.isArray(pData.rules) ? pData.rules : []).filter((r) => {
        if (r.effect !== 'allow') return false;
        if (r.expires_at && Date.parse(r.expires_at) <= nowMs) return false;
        const cap = r.capability || '';
        return (
          cap.startsWith('compute.') &&
          (cap.endsWith(targetSuffix) || (props.isLocal && cap.endsWith('.local-pc')))
        );
      });
    }
  } catch {
    // Non-fatal background refresh
  } finally {
    loading.value = false;
  }
}

async function patchPolicy(
  patch: Record<string, unknown>,
  toastTitle?: string,
  silent = false
) {
  if (busy.value) {
    queuedLiveSave = true;
    return;
  }
  busy.value = true;
  if (silent) {
    liveSaveStatus.value = 'saving';
    liveSaveNote.value = 'Applying live…';
  }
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
    if (data.job_budget !== undefined) jobBudget.value = data.job_budget ?? null;
    if (data.job_budget_in_use !== undefined) jobBudgetInUse.value = data.job_budget_in_use ?? null;
    if (toastTitle) {
      const killed = Number(data.jobs_terminated ?? 0);
      app.addToast(
        'success',
        toastTitle,
        killed > 0 ? `Stopped ${killed} active agent build(s) on this machine.` : undefined
      );
    }
    if (silent) {
      liveSaveStatus.value = 'saved';
      liveSaveNote.value =
        props.isLocal || props.infraId === 'local-pc'
          ? 'Applied live'
          : data.remote_synced
            ? 'Applied live · synced to host'
            : 'Saved locally';
      if (liveSavedClearTimer) clearTimeout(liveSavedClearTimer);
      liveSavedClearTimer = setTimeout(() => {
        if (liveSaveStatus.value === 'saved') liveSaveStatus.value = 'idle';
      }, 2600);
    }
    emit('updated');
    if (!silent) {
      void refreshComputeState();
    }
  } catch (err) {
    if (silent) {
      liveSaveStatus.value = 'error';
      liveSaveNote.value = String(err);
    }
    app.addToast('danger', 'Failed to update machine policy', String(err));
  } finally {
    busy.value = false;
    if (queuedLiveSave) {
      queuedLiveSave = false;
      void saveAdvancedQuotas(true);
    }
  }
}

async function setComputeMode(mode: HostComputeMode) {
  await patchPolicy({ compute_mode: mode }, `${props.infraName}: ${formatModeName(mode)}`);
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
      present ? 'Machine reclaimed for your use' : 'Stepped away — lending idle machine to agents',
      killed > 0 ? `Cut off ${killed} running agent build(s).` : undefined
    );
    emit('updated');
    void refreshComputeState();
  } catch (err) {
    app.addToast('danger', 'Failed to update machine presence', String(err));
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
        reason: engage ? `Owner cut off agents on ${props.infraName}` : null,
      }),
    });
    const data = await resp.json().catch(() => ({}));
    if (!resp.ok) throw new Error(data.error || `HTTP ${resp.status}`);
    if (data.policy) applyPolicy(data.policy);
    if (engage) {
      app.addToast(
        'warning',
        `Agents cut off on ${props.infraName}`,
        `Stopped ${data.jobs_terminated ?? 0} build(s) and revoked ${data.grants_revoked ?? 0} active grant(s).`
      );
    } else {
      app.addToast('success', `${props.infraName}: ${formatModeName(resumeMode)}`);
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
    app.addToast('info', 'Agent build stopped', jobId);
    void refreshComputeState();
  } catch (err) {
    app.addToast('danger', 'Failed to stop build', String(err));
  }
}

async function clearBuildCache(entry?: ComputeCacheEntry) {
  if (busy.value) return;
  busy.value = true;
  try {
    const body = entry
      ? { infra_id: props.infraId, scope: entry.scope, name: entry.name, clear_all: false }
      : { infra_id: props.infraId, clear_all: true };
    const resp = await fetch(`${apiBase()}/api/v1/compute/caches/clear`, {
      method: 'POST',
      headers: authHeaders(),
      body: JSON.stringify(body),
    });
    const data = await resp.json().catch(() => ({}));
    if (!resp.ok) throw new Error(data.error || `HTTP ${resp.status}`);
    app.addToast(
      'success',
      entry ? `Cleared build cache '${entry.name}'` : `Cleared ${data.cleared_count ?? 0} build cache(s)`,
      `Freed ${data.freed_mb ?? 0} MiB.`
    );
    void refreshComputeState();
  } catch (err) {
    app.addToast('danger', 'Failed to clear build cache', String(err));
  } finally {
    busy.value = false;
  }
}

async function extendGrant(ruleId: string, extendSecs: number) {
  if (busy.value) return;
  busy.value = true;
  try {
    const resp = await fetch(`${apiBase()}/api/v1/permissions/${encodeURIComponent(ruleId)}/extend`, {
      method: 'POST',
      headers: authHeaders(),
      body: JSON.stringify({ extend_secs: extendSecs }),
    });
    const data = await resp.json().catch(() => ({}));
    if (!resp.ok) throw new Error(data.error || `HTTP ${resp.status}`);
    const hours = Math.round(extendSecs / 3600);
    app.addToast('success', `Extended access grant by +${hours}h`, ruleId);
    void refreshComputeState();
  } catch (err) {
    app.addToast('danger', 'Failed to extend access grant', String(err));
  } finally {
    busy.value = false;
  }
}

async function revokeGrant(ruleId: string) {
  if (busy.value) return;
  busy.value = true;
  try {
    const resp = await fetch(`${apiBase()}/api/v1/permissions/${encodeURIComponent(ruleId)}`, {
      method: 'DELETE',
      headers: authHeaders(),
    });
    if (!resp.ok) throw new Error(`HTTP ${resp.status}`);
    app.addToast('info', 'Revoked access grant', ruleId);
    void refreshComputeState();
  } catch (err) {
    app.addToast('danger', 'Failed to revoke access grant', String(err));
  } finally {
    busy.value = false;
  }
}

function formatGrantRemaining(expiresAt?: string | null): string {
  if (!expiresAt) return 'No expiry';
  const diffSec = Math.max(0, Math.floor((Date.parse(expiresAt) - Date.now()) / 1000));
  if (diffSec < 60) return `${diffSec}s left`;
  if (diffSec < 3600) return `${Math.round(diffSec / 60)}m left`;
  const h = Math.floor(diffSec / 3600);
  const m = Math.floor((diffSec % 3600) / 60);
  return m > 0 ? `${h}h ${m}m left` : `${h}h left`;
}

function buildQuotasPatch(): Record<string, unknown> {
  const parsedMem = maxMemoryInput.value.trim() ? Number(maxMemoryInput.value.trim()) : null;
  const parsedCache = maxCacheInput.value.trim() ? Number(maxCacheInput.value.trim()) : null;
  const prefRt = preferredRuntimeInput.value === 'auto' ? null : preferredRuntimeInput.value;
  return {
    catalog_visible: policy.catalog_visible,
    catalog_requires_approval: policy.catalog_requires_approval,
    allow_isolated_builds: policy.allow_isolated_builds,
    isolated_builds_require_approval: policy.isolated_builds_require_approval ?? true,
    allow_direct_ssh: policy.allow_direct_ssh,
    allow_container_network: policy.allow_container_network,
    reclaim_on_owner_active: policy.reclaim_on_owner_active,
    max_cpu_pct: Math.max(10, Math.min(100, Number(policy.max_cpu_pct) || 75)),
    max_concurrent_jobs: Math.max(1, Math.min(32, Number(policy.max_concurrent_jobs) || 2)),
    max_memory_mb: parsedMem && Number.isFinite(parsedMem) ? parsedMem : null,
    max_cache_mb: parsedCache && Number.isFinite(parsedCache) ? parsedCache : null,
    preferred_container_runtime: prefRt,
    job_priority: Math.max(0, Math.min(100, Math.round(Number(policy.job_priority ?? 50)))),
    total_cpu_pct: parseOptionalLimit(totalCpuInput.value),
    total_memory_mb: gibFieldToMib(totalMemoryGibInput.value),
    total_disk_mb: gibFieldToMib(totalDiskGibInput.value),
  };
}

async function saveAdvancedQuotas(silent = false) {
  if (liveDebounceTimer) {
    clearTimeout(liveDebounceTimer);
    liveDebounceTimer = null;
  }
  await patchPolicy(
    buildQuotasPatch(),
    silent ? undefined : 'Machine access & limits saved',
    silent
  );
}

function scheduleLiveSave(immediate = false) {
  if (liveDebounceTimer) {
    clearTimeout(liveDebounceTimer);
    liveDebounceTimer = null;
  }
  if (immediate) {
    void saveAdvancedQuotas(true);
    return;
  }
  liveSaveStatus.value = 'saving';
  liveSaveNote.value = 'Applying live…';
  liveDebounceTimer = setTimeout(() => {
    liveDebounceTimer = null;
    void saveAdvancedQuotas(true);
  }, 450);
}

function setPriorityPreset(value: number) {
  policy.job_priority = value;
  scheduleLiveSave(true);
}

onUnmounted(() => {
  if (liveDebounceTimer) clearTimeout(liveDebounceTimer);
  if (liveSavedClearTimer) clearTimeout(liveSavedClearTimer);
});

const priorityPresets: Array<{ label: string; value: number }> = [
  { label: 'Primary', value: 90 },
  { label: 'High', value: 75 },
  { label: 'Normal', value: 50 },
  { label: 'Fallback', value: 20 },
];

const priorityTierLabel = computed(() => {
  const p = Number(policy.job_priority ?? 50);
  if (p >= 85) return 'Primary';
  if (p >= 65) return 'High';
  if (p >= 35) return 'Normal';
  if (p >= 15) return 'Fallback';
  return 'Last Resort';
});

const modeOptions: Array<{ id: HostComputeMode; label: string; hint: string }> = [
  { id: 'active', label: 'Always', hint: 'Agents with permission can use this machine anytime' },
  {
    id: 'idle_only',
    label: 'When Away',
    hint: 'Lend this machine to agents while you are away; stop them when you return',
  },
  { id: 'draining', label: 'Finish & Stop', hint: 'Let running builds finish, block new ones' },
  { id: 'paused', label: 'Cut Off', hint: 'Immediately stop agents from using this machine' },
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
          <div class="compute-panel__title">Machine Availability &amp; Agent Access</div>
          <div class="compute-panel__sub">
            {{
              isLocal
                ? 'Choose when agents can borrow this machine for builds — or cut them off in one click.'
                : `Choose when and how agents can use ${infraName} for isolated compiles, VMs, or direct SSH.`
            }}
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
          Allow Agents Again
        </button>
      </div>
    </div>

    <!-- Engaged Kill Switch Alert Banner -->
    <div v-if="policy.kill_switch_engaged" class="compute-kill-banner">
      <div>
        <strong>Agents Cut Off</strong> — No agent builds or elevated SSH sessions can run on this machine until you allow them again.
        <span v-if="policy.kill_switch_reason" class="muted"> ({{ policy.kill_switch_reason }})</span>
      </div>
      <div style="display: flex; gap: 6px; flex-wrap: wrap">
        <button
          type="button"
          class="ae-btn ae-btn--ghost ae-btn--sm"
          :disabled="busy"
          @click="triggerKillSwitch(false, 'idle_only')"
        >
          Only When Away
        </button>
      </div>
    </div>

    <!-- Availability Switcher & Away/Present Controls -->
    <div class="compute-controls-row">
      <div class="ae-segmented" role="group" aria-label="Machine availability for agents">
        <button
          v-for="opt in modeOptions"
          :key="opt.id"
          type="button"
          class="ae-segmented__btn"
          :class="{ 'ae-segmented__btn--active': policy.compute_mode === opt.id && !policy.kill_switch_engaged }"
          :title="opt.hint"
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
          Step Away · Lend Machine
        </button>
      </div>

      <button
        type="button"
        class="ae-btn ae-btn--ghost ae-btn--sm"
        @click="showAdvanced = !showAdvanced"
      >
        {{ showAdvanced ? 'Hide Access & Limits' : 'Access & Limits' }}
      </button>
    </div>

    <!-- Machine Capabilities & Access Summary Strip -->
    <div class="compute-caps-strip mono">
      <span class="ae-pill" :class="policy.allow_direct_ssh ? 'ae-pill--rose' : 'ae-pill--cyan'">
        {{ policy.allow_direct_ssh ? 'Direct SSH Allowed (Approval)' : 'Resources Only (Isolated)' }}
      </span>
      <span v-if="policy.catalog_requires_approval" class="ae-pill">
        Catalog Prompt Required
      </span>
      <span
        v-if="policy.allow_isolated_builds && policy.isolated_builds_require_approval === false"
        class="ae-pill ae-pill--emerald"
      >
        Auto-Allow Isolated Builds
      </span>
      <span
        class="ae-pill"
        :class="(policy.job_priority ?? 50) >= 75 ? 'ae-pill--emerald' : (policy.job_priority ?? 50) <= 25 ? 'ae-pill--amber' : ''"
      >
        Priority {{ policy.job_priority ?? 50 }} · {{ priorityTierLabel }}
      </span>
      <template v-if="capabilities">
        <span class="ae-pill">{{ capabilities.os }}/{{ capabilities.arch }}</span>
        <span class="ae-pill">{{ capabilities.cpu_cores }} cores</span>
        <span v-if="capabilities.gpu_name" class="ae-pill ae-pill--violet">
          {{ capabilities.gpu_name }}
        </span>
        <span
          v-for="tc in capabilities.toolchains.slice(0, 8)"
          :key="tc"
          class="ae-pill compute-tc-pill"
        >
          {{ tc }}
        </span>
      </template>
    </div>

    <!-- Collapsible Machine Access & Resource Limits -->
    <div v-if="showAdvanced" class="compute-advanced">
      <div class="compute-advanced__head">
        <div class="overline">How Agents Can Use This Machine</div>
        <span
          v-if="liveSaveStatus !== 'idle'"
          class="ae-pill mono"
          :class="
            liveSaveStatus === 'saved'
              ? 'ae-pill--emerald'
              : liveSaveStatus === 'error'
                ? 'ae-pill--rose'
                : 'ae-pill--cyan'
          "
        >
          {{ liveSaveNote }}
        </span>
      </div>
      <div class="compute-toggles-grid">
        <label class="compute-check">
          <input v-model="policy.catalog_visible" type="checkbox" @change="scheduleLiveSave(true)" />
          <span>Show this machine in the agent machine catalog</span>
        </label>
        <label class="compute-check">
          <input v-model="policy.catalog_requires_approval" type="checkbox" @change="scheduleLiveSave(true)" />
          <span>Ask my permission before agents browse my machines (Spicy sessions can always view visible machines)</span>
        </label>
        <label class="compute-check">
          <input v-model="policy.allow_isolated_builds" type="checkbox" @change="scheduleLiveSave(true)" />
          <span>Allow isolated builds (VM / container — resources only, no host shell)</span>
        </label>
        <label class="compute-check">
          <input
            v-model="policy.isolated_builds_require_approval"
            type="checkbox"
            :disabled="!policy.allow_isolated_builds"
            @change="scheduleLiveSave(true)"
          />
          <span>Ask my permission before agents run isolated builds</span>
        </label>
        <label class="compute-check">
          <input v-model="policy.allow_direct_ssh" type="checkbox" @change="scheduleLiveSave(true)" />
          <span>Allow elevated Direct SSH requests (time-limited, Vault-brokered — keys stay hidden)</span>
        </label>
        <label class="compute-check">
          <input v-model="policy.allow_container_network" type="checkbox" @change="scheduleLiveSave(true)" />
          <span>Allow internet inside build containers (for cargo / npm fetch)</span>
        </label>
        <label class="compute-check">
          <input v-model="policy.reclaim_on_owner_active" type="checkbox" @change="scheduleLiveSave(true)" />
          <span>Cut off agent builds automatically when I return (in When Away mode)</span>
        </label>
      </div>

      <div class="overline" style="margin-top: 2px">Job Routing Priority</div>
      <div class="compute-budget-hint">
        Higher-priority machines receive offloaded jobs and long builds first when agents omit
        <code class="mono">infra_id</code> or pass <code class="mono">infra_id="auto"</code>. Changes apply live.
      </div>
      <div class="compute-priority-row">
        <div class="ae-segmented" role="group" aria-label="Job routing priority presets">
          <button
            v-for="preset in priorityPresets"
            :key="preset.value"
            type="button"
            class="ae-segmented__btn"
            :class="{ 'ae-segmented__btn--active': Number(policy.job_priority ?? 50) === preset.value }"
            @click="setPriorityPreset(preset.value)"
          >
            {{ preset.label }} ({{ preset.value }})
          </button>
        </div>
        <label class="compute-priority-input">
          <span class="ae-label" style="margin: 0">Score (0–100)</span>
          <input
            v-model.number="policy.job_priority"
            type="number"
            min="0"
            max="100"
            class="ae-input ae-input--sm mono"
            style="width: 78px"
            @input="scheduleLiveSave(false)"
            @blur="scheduleLiveSave(true)"
            @keydown.enter="scheduleLiveSave(true)"
          />
        </label>
      </div>

      <div class="overline" style="margin-top: 2px">Keep This Machine Responsive (Limits)</div>
      <div class="compute-quotas-grid">
        <div class="ae-field">
          <label class="ae-label">CPU % per build</label>
          <input
            v-model.number="policy.max_cpu_pct"
            type="number"
            min="10"
            max="100"
            class="ae-input ae-input--sm mono"
            @input="scheduleLiveSave(false)"
            @blur="scheduleLiveSave(true)"
            @keydown.enter="scheduleLiveSave(true)"
          />
        </div>
        <div class="ae-field">
          <label class="ae-label">Max Simultaneous Builds</label>
          <input
            v-model.number="policy.max_concurrent_jobs"
            type="number"
            min="1"
            max="32"
            class="ae-input ae-input--sm mono"
            @input="scheduleLiveSave(false)"
            @blur="scheduleLiveSave(true)"
            @keydown.enter="scheduleLiveSave(true)"
          />
        </div>
        <div class="ae-field">
          <label class="ae-label">RAM per build (MiB, optional)</label>
          <input
            v-model="maxMemoryInput"
            type="number"
            min="256"
            placeholder="e.g. 16384"
            class="ae-input ae-input--sm mono"
            @input="scheduleLiveSave(false)"
            @blur="scheduleLiveSave(true)"
            @keydown.enter="scheduleLiveSave(true)"
          />
        </div>
        <div class="ae-field">
          <label class="ae-label">Build Cache Limit (MiB)</label>
          <input
            v-model="maxCacheInput"
            type="number"
            min="256"
            placeholder="e.g. 16384"
            class="ae-input ae-input--sm mono"
            @input="scheduleLiveSave(false)"
            @blur="scheduleLiveSave(true)"
            @keydown.enter="scheduleLiveSave(true)"
          />
        </div>
        <div class="ae-field">
          <label class="ae-label">Container Engine</label>
          <select
            v-model="preferredRuntimeInput"
            class="ae-input ae-input--sm"
            @change="scheduleLiveSave(true)"
          >
            <option value="auto">Auto (recommended)</option>
            <option value="wsl_docker">WSL 2 Docker</option>
            <option value="docker_desktop">Docker Desktop / Native</option>
            <option value="podman">Podman</option>
            <option value="colima">Colima (macOS)</option>
          </select>
        </div>
      </div>

      <div class="overline" style="margin-top: 2px">Shared by All Builds Running at Once</div>
      <div class="compute-budget-hint">
        The most this machine gives to all agent builds together. Changes apply live and wake queued
        builds immediately. Leave a field blank for no combined limit.
      </div>
      <div v-if="budgetUsageLine" class="compute-budget-usage mono">In use now: {{ budgetUsageLine }}</div>
      <div class="compute-quotas-grid">
        <div class="ae-field">
          <label class="ae-label">CPU % of this machine</label>
          <input
            v-model="totalCpuInput"
            type="number"
            min="10"
            max="100"
            placeholder="No limit"
            class="ae-input ae-input--sm mono"
            @input="scheduleLiveSave(false)"
            @blur="scheduleLiveSave(true)"
            @keydown.enter="scheduleLiveSave(true)"
          />
        </div>
        <div class="ae-field">
          <label class="ae-label">Memory (GiB)</label>
          <input
            v-model="totalMemoryGibInput"
            type="number"
            min="0.5"
            step="0.5"
            placeholder="No limit"
            class="ae-input ae-input--sm mono"
            @input="scheduleLiveSave(false)"
            @blur="scheduleLiveSave(true)"
            @keydown.enter="scheduleLiveSave(true)"
          />
        </div>
        <div class="ae-field">
          <label class="ae-label">Disk (GiB)</label>
          <input
            v-model="totalDiskGibInput"
            type="number"
            min="1"
            placeholder="No limit"
            class="ae-input ae-input--sm mono"
            @input="scheduleLiveSave(false)"
            @blur="scheduleLiveSave(true)"
            @keydown.enter="scheduleLiveSave(true)"
          />
        </div>
        <div class="ae-field" style="justify-content: flex-end">
          <button
            type="button"
            class="ae-btn ae-btn--ghost ae-btn--sm"
            :disabled="busy"
            @click="saveAdvancedQuotas(false)"
          >
            {{ busy ? 'Applying…' : 'Apply Now' }}
          </button>
        </div>
      </div>
    </div>

    <!-- Active Access Grants (1-tap Extend / Revoke) -->
    <div v-if="hostGrants.length > 0" class="compute-jobs-list">
      <div class="compute-jobs-head">
        <span class="overline">Active Access Grants ({{ hostGrants.length }})</span>
      </div>
      <div v-for="grant in hostGrants" :key="grant.id" class="compute-job-row mono">
        <div class="compute-job-row__main">
          <span class="ae-pill ae-pill--emerald">{{ formatGrantRemaining(grant.expires_at) }}</span>
          <span class="compute-job-cmd" :title="grant.capability">
            {{ grant.capability }}
            <span v-if="grant.subject" class="muted">· {{ grant.subject }}</span>
          </span>
        </div>
        <div class="compute-job-row__actions">
          <button
            type="button"
            class="ae-btn ae-btn--ghost ae-btn--sm"
            :disabled="busy"
            @click="extendGrant(grant.id, 7200)"
          >
            +2h
          </button>
          <button
            type="button"
            class="ae-btn ae-btn--ghost ae-btn--sm"
            :disabled="busy"
            @click="extendGrant(grant.id, 28800)"
          >
            +8h
          </button>
          <button
            type="button"
            class="ae-btn ae-btn--sm compute-kill-btn"
            :disabled="busy"
            @click="revokeGrant(grant.id)"
          >
            Revoke
          </button>
        </div>
      </div>
    </div>

    <!-- Persistent Build Caches -->
    <div v-if="caches.length > 0" class="compute-jobs-list">
      <div class="compute-jobs-head">
        <span class="overline">
          Build Caches ({{ caches.length }} ·
          {{ caches.reduce((acc, c) => acc + c.size_mb, 0) }} MiB total)
        </span>
        <button
          type="button"
          class="ae-btn ae-btn--ghost ae-btn--sm"
          :disabled="busy"
          @click="clearBuildCache()"
        >
          Clear All
        </button>
      </div>
      <div v-for="c in caches" :key="`${c.scope}/${c.name}`" class="compute-job-row mono">
        <div class="compute-job-row__main">
          <span class="ae-pill">{{ c.size_mb }} MiB</span>
          <span class="compute-job-cmd" :title="`${c.scope}/${c.name}`">
            {{ c.name }} <span class="muted">({{ c.scope }} · {{ c.file_count }} files)</span>
          </span>
        </div>
        <div class="compute-job-row__actions">
          <button
            type="button"
            class="ae-btn ae-btn--ghost ae-btn--sm"
            :disabled="busy"
            @click="clearBuildCache(c)"
          >
            Clear
          </button>
        </div>
      </div>
    </div>

    <!-- Live Active & Recent Agent Builds -->
    <div v-if="jobs.length > 0" class="compute-jobs-list">
      <div class="compute-jobs-head">
        <span class="overline">
          Agent Workloads ({{ activeJobs.length }} running · {{ jobs.length }} recent)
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
            {{ formatJobStatus(job.status) }}
          </span>
          <span class="ae-pill">{{ formatIsolation(job.isolation_used) }}</span>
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
            Stop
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
  gap: 10px;
  padding-top: 10px;
  border-top: 1px solid var(--ae-border);
}

.compute-advanced__head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  flex-wrap: wrap;
}

.compute-toggles-grid {
  display: grid;
  grid-template-columns: repeat(auto-fit, minmax(250px, 1fr));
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
  grid-template-columns: repeat(auto-fit, minmax(135px, 1fr));
  gap: 10px;
  align-items: end;
}

.compute-priority-row {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
  flex-wrap: wrap;
}

.compute-priority-input {
  display: inline-flex;
  align-items: center;
  gap: 8px;
}

.compute-budget-hint {
  font-size: 12px;
  line-height: 1.45;
  color: var(--ae-text-muted);
}

.compute-budget-usage {
  font-size: 12px;
  color: var(--ae-text-secondary, var(--ae-text-muted));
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
