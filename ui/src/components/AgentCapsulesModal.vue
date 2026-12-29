<script setup lang="ts">
import { computed, ref, watch } from 'vue';
import { useAppStore } from '@/stores/app';
import type {
  AgentCapsuleSummary,
  AgentRuntime,
  AgentSecurityProfile,
  CapsuleReplicationConfig,
  SubagentPoolMember,
  SubagentResidencyMode,
  SubagentResumeMode,
  SubagentWorkspaceMode,
} from '@/types/protocol';
import { formatKind } from '@/types/protocol';
import {
  arrayBufferToBase64,
  base64ToUint8Array,
  formatCapsuleBytes,
  poolStateBadge,
  replicationStatusBadge,
  residencyModeLabel,
  securityProfileLabel,
} from '@/utils/agentCapsules';

const props = defineProps<{
  open: boolean;
  initialTab?: 'capsules' | 'pool';
  projectId?: string | null;
  transferAgentId?: string | null;
  transferAgentLabel?: string | null;
  seedPoolAgentId?: string | null;
  seedPoolAgentLabel?: string | null;
}>();

const emit = defineEmits<{
  (e: 'close'): void;
  (e: 'select-agent', agentId: string): void;
}>();

const app = useAppStore();
const activeTab = ref<'capsules' | 'pool'>('capsules');

// Capsules state
const loadingCapsules = ref(false);
const capsules = ref<AgentCapsuleSummary[]>([]);
const harnessVersion = ref('');
const activeReplicationBackend = ref('local');
const replicationConfig = ref<CapsuleReplicationConfig>({
  auto_replicate_on_save: false,
  provider_override: null,
  external_endpoint_url: null,
});
const hasExternalToken = ref(false);
const externalBearerTokenDraft = ref('');
const showReplicationSettings = ref(false);
const savingConfig = ref(false);
const syncingAll = ref(false);
const busyCapsuleId = ref<string | null>(null);
const importingFile = ref(false);
const fileInputEl = ref<HTMLInputElement | null>(null);

// Restore target overrides
const restoreTargetInfra = ref('');
const restoreSecurityOverride = ref<'' | AgentSecurityProfile>('');

// Transfer state
const transferTargetInfra = ref('');
const transferSecurityOverride = ref<'' | AgentSecurityProfile>('');
const transferPauseSource = ref(false);
const transferReplicate = ref(false);
const transferNotes = ref('');
const transferring = ref(false);

// Subagent Pool state
const loadingPool = ref(false);
const poolMembers = ref<SubagentPoolMember[]>([]);
const showCreatePoolForm = ref(false);
const creatingPool = ref(false);
const poolName = ref('');
const poolRole = ref('specialist');
const poolDescription = ref('');
const poolCapabilities = ref('');
const poolRuntime = ref<AgentRuntime>('claude');
const poolSecurity = ref<AgentSecurityProfile>('guarded');
const poolResidency = ref<SubagentResidencyMode>('warm_ttl');
const poolWarmTtl = ref(900);
const poolAutoClear = ref(true);
const poolInitialNotes = ref('');

// Dispatch / Notes state
const dispatchingPoolId = ref<string | null>(null);
const dispatchPrompt = ref('');
const dispatchResumeMode = ref<SubagentResumeMode>('auto');
const dispatchWorkspaceMode = ref<SubagentWorkspaceMode>('clean_scratch');
const dispatchBusy = ref(false);

const editingNotesPoolId = ref<string | null>(null);
const notesLastWorkedOn = ref('');
const notesHandoff = ref('');
const notesAppendFact = ref('');
const notesSnapshotCapsule = ref(true);
const notesHibernate = ref(false);
const notesSaving = ref(false);
const busyPoolId = ref<string | null>(null);

const availableMachines = computed(() => {
  const list: Array<{ id: string; label: string; online: boolean }> = [];
  const localId = app.localInfra?.machine_infra_id || 'local';
  const localEntry = (app.managedInfras || []).find((i) => i.id === localId);
  const localName = localEntry?.name || 'This Machine';
  list.push({
    id: localId,
    label: `${localName} (Local)`,
    online: true,
  });
  for (const inf of app.managedInfras || []) {
    if (inf.id === localId) continue;
    const isOnline = inf.health === 'healthy';
    list.push({
      id: inf.id,
      label: `${inf.name}${isOnline ? '' : ' (Offline)'}`,
      online: isOnline,
    });
  }
  return list;
});

watch(
  () => props.open,
  (isOpen) => {
    if (!isOpen) return;
    activeTab.value = props.initialTab || 'capsules';
    if (props.seedPoolAgentId) {
      activeTab.value = 'pool';
      showCreatePoolForm.value = true;
      poolName.value = props.seedPoolAgentLabel ? `${props.seedPoolAgentLabel} Specialist` : '';
    }
    if (props.transferAgentId) {
      activeTab.value = 'capsules';
      const localId = app.localInfra?.machine_infra_id || 'local';
      const firstRemote = availableMachines.value.find(
        (m) => m.id !== localId && m.online
      );
      transferTargetInfra.value = firstRemote?.id || availableMachines.value[0]?.id || '';
    }
    void refreshCapsules();
    void refreshPool();
  }
);

async function refreshCapsules() {
  loadingCapsules.value = true;
  try {
    const res = await app.api.listCapsules({
      project_id: props.projectId || undefined,
      limit: 100,
    });
    capsules.value = res.capsules || [];
    harnessVersion.value = res.harness_version || '';
    activeReplicationBackend.value = res.active_replication_backend || 'local';
    if (res.replication_config) {
      replicationConfig.value = { ...res.replication_config };
    }
    const cfgRes = await app.api.getCapsuleConfig();
    hasExternalToken.value = Boolean(cfgRes.has_external_token);
  } catch (err) {
    app.addToast('danger', 'Failed to load capsules', String(err));
  } finally {
    loadingCapsules.value = false;
  }
}

async function refreshPool() {
  loadingPool.value = true;
  try {
    const res = await app.api.listSubagentPool(props.projectId || undefined);
    poolMembers.value = res.members || [];
  } catch (err) {
    app.addToast('danger', 'Failed to load subagent pool', String(err));
  } finally {
    loadingPool.value = false;
  }
}

async function handleSaveReplicationConfig() {
  savingConfig.value = true;
  try {
    const res = await app.api.updateCapsuleConfig({
      ...replicationConfig.value,
      ...(externalBearerTokenDraft.value.trim()
        ? { external_bearer_token: externalBearerTokenDraft.value.trim() }
        : {}),
    });
    activeReplicationBackend.value = res.active_backend;
    externalBearerTokenDraft.value = '';
    app.addToast('success', 'Replication settings saved', `Active backend: ${res.active_backend}`);
    void refreshCapsules();
  } catch (err) {
    app.addToast('danger', 'Failed to save replication config', String(err));
  } finally {
    savingConfig.value = false;
  }
}

async function handleSyncAllCapsules() {
  syncingAll.value = true;
  try {
    const res = await app.api.syncCapsules();
    app.addToast(
      res.errors.length ? 'warning' : 'success',
      'Capsule sync finished',
      `Backend ${res.backend}: ${res.pushed} pushed, ${res.pulled} pulled${
        res.errors.length ? ` (${res.errors.length} errors)` : ''
      }`
    );
    await refreshCapsules();
  } catch (err) {
    app.addToast('danger', 'Capsule sync failed', String(err));
  } finally {
    syncingAll.value = false;
  }
}

async function handleExportCapsule(cap: AgentCapsuleSummary) {
  busyCapsuleId.value = cap.capsule_id;
  try {
    const res = await app.api.exportCapsuleJson(cap.capsule_id);
    const bytes = base64ToUint8Array(res.mdk_agent_base64);
    const blob = new Blob([bytes.buffer as ArrayBuffer], { type: 'application/octet-stream' });
    const url = URL.createObjectURL(blob);
    const a = document.createElement('a');
    a.href = url;
    a.download = res.filename || `${cap.capsule_id}.mdk-agent`;
    document.body.appendChild(a);
    a.click();
    a.remove();
    setTimeout(() => URL.revokeObjectURL(url), 5_000);
    app.addToast('success', 'Capsule exported', `Saved ${res.filename} (${formatCapsuleBytes(res.size_bytes)})`);
  } catch (err) {
    app.addToast('danger', 'Export failed', String(err));
  } finally {
    busyCapsuleId.value = null;
  }
}

function triggerImportFile() {
  fileInputEl.value?.click();
}

async function handleImportFileSelected(e: Event) {
  const input = e.target as HTMLInputElement;
  const file = input.files?.[0];
  input.value = '';
  if (!file) return;
  importingFile.value = true;
  try {
    const buf = await file.arrayBuffer();
    const b64 = arrayBufferToBase64(buf);
    const res = await app.api.importCapsule(b64, replicationConfig.value.auto_replicate_on_save);
    app.addToast(
      res.compatibility.level === 'compatible' ? 'success' : 'warning',
      'Capsule imported',
      `${res.capsule.label} (${res.capsule.harness_version} · ${res.capsule.adapter_id})`
    );
    await refreshCapsules();
  } catch (err) {
    app.addToast('danger', 'Import failed', String(err));
  } finally {
    importingFile.value = false;
  }
}

async function handleRestoreCapsule(cap: AgentCapsuleSummary) {
  busyCapsuleId.value = cap.capsule_id;
  try {
    const res = await app.api.restoreCapsule(cap.capsule_id, {
      project_id: props.projectId || cap.project_id || undefined,
      target_infra_id: restoreTargetInfra.value || undefined,
      override_security_profile: restoreSecurityOverride.value || undefined,
      start_immediately: true,
    });
    app.addToast('success', 'Agent restored from capsule', `${res.agent.name} is ready`);
    await app.refreshAll(true);
    emit('select-agent', res.agent.entity_id);
    emit('close');
  } catch (err) {
    app.addToast('danger', 'Restore failed', String(err));
  } finally {
    busyCapsuleId.value = null;
  }
}

async function handleReplicateOne(cap: AgentCapsuleSummary) {
  busyCapsuleId.value = cap.capsule_id;
  try {
    const res = await app.api.replicateCapsule(cap.capsule_id);
    app.addToast('success', 'Capsule replicated', `Synced to ${res.replication.backend}`);
    await refreshCapsules();
  } catch (err) {
    app.addToast('danger', 'Replication failed', String(err));
  } finally {
    busyCapsuleId.value = null;
  }
}

async function handleDeleteCapsule(cap: AgentCapsuleSummary) {
  busyCapsuleId.value = cap.capsule_id;
  try {
    await app.api.deleteCapsule(cap.capsule_id);
    capsules.value = capsules.value.filter((c) => c.capsule_id !== cap.capsule_id);
    app.addToast('success', 'Capsule deleted', cap.label);
  } catch (err) {
    app.addToast('danger', 'Delete failed', String(err));
  } finally {
    busyCapsuleId.value = null;
  }
}

async function handleTransferAgent() {
  if (!props.transferAgentId || !transferTargetInfra.value) return;
  transferring.value = true;
  try {
    const res = await app.api.transferAgent(props.transferAgentId, {
      target_infra_id: transferTargetInfra.value,
      target_project_id: props.projectId || undefined,
      override_security_profile: transferSecurityOverride.value || undefined,
      pause_source: transferPauseSource.value,
      replicate: transferReplicate.value,
      notes: transferNotes.value.trim() || undefined,
    });
    app.addToast(
      'success',
      'Agent transferred',
      `Capsule ${res.capsule.capsule_id.slice(0, 12)} resumed on ${transferTargetInfra.value}`
    );
    await app.refreshAll(true);
    if (res.agent?.entity_id) {
      emit('select-agent', res.agent.entity_id);
    }
    emit('close');
  } catch (err) {
    app.addToast('danger', 'Transfer failed', String(err));
  } finally {
    transferring.value = false;
  }
}

async function handleRegisterPoolMember() {
  if (!poolName.value.trim()) return;
  creatingPool.value = true;
  try {
    const caps = poolCapabilities.value
      .split(',')
      .map((s) => s.trim())
      .filter(Boolean);
    await app.api.registerSubagentPool({
      name: poolName.value.trim(),
      role: poolRole.value.trim() || 'specialist',
      description: poolDescription.value.trim(),
      capabilities: caps,
      runtime: poolRuntime.value,
      security_profile: poolSecurity.value,
      residency_mode: poolResidency.value,
      warm_ttl_secs: Number(poolWarmTtl.value) || 900,
      auto_clear_scratch: poolAutoClear.value,
      initial_handoff_notes: poolInitialNotes.value.trim() || undefined,
      project_id: props.projectId || undefined,
      seed_from_agent_id: props.seedPoolAgentId || undefined,
    });
    app.addToast('success', 'Specialist registered', poolName.value.trim());
    poolName.value = '';
    poolDescription.value = '';
    poolCapabilities.value = '';
    poolInitialNotes.value = '';
    showCreatePoolForm.value = false;
    await refreshPool();
  } catch (err) {
    app.addToast('danger', 'Failed to register specialist', String(err));
  } finally {
    creatingPool.value = false;
  }
}

function openDispatchPanel(m: SubagentPoolMember) {
  dispatchingPoolId.value = dispatchingPoolId.value === m.pool_id ? null : m.pool_id;
  editingNotesPoolId.value = null;
  dispatchPrompt.value = '';
}

async function handleDispatchPool(m: SubagentPoolMember) {
  if (!dispatchPrompt.value.trim()) return;
  dispatchBusy.value = true;
  try {
    const res = await app.api.dispatchSubagentPool(m.pool_id, {
      prompt: dispatchPrompt.value.trim(),
      project_id: props.projectId || m.project_id || undefined,
      resume_mode: dispatchResumeMode.value,
      workspace_mode: dispatchWorkspaceMode.value,
    });
    app.addToast(
      'success',
      `Dispatched to ${m.name}`,
      res.reused_warm
        ? 'Reused warm resident slot'
        : `Woke via ${res.wake_mode_used} (${res.cleared_scratch_entries} scratch items cleared)`
    );
    dispatchingPoolId.value = null;
    dispatchPrompt.value = '';
    await refreshPool();
    emit('select-agent', res.agent_id);
    emit('close');
  } catch (err) {
    app.addToast('danger', 'Dispatch failed', String(err));
  } finally {
    dispatchBusy.value = false;
  }
}

function openNotesPanel(m: SubagentPoolMember) {
  editingNotesPoolId.value = editingNotesPoolId.value === m.pool_id ? null : m.pool_id;
  dispatchingPoolId.value = null;
  notesLastWorkedOn.value = m.last_worked_on || '';
  notesHandoff.value = m.handoff_notes || '';
  notesAppendFact.value = '';
  notesSnapshotCapsule.value = true;
  notesHibernate.value = false;
}

async function handleSavePoolNotes(m: SubagentPoolMember) {
  notesSaving.value = true;
  try {
    await app.api.saveSubagentPoolNotes(m.pool_id, {
      last_worked_on: notesLastWorkedOn.value.trim(),
      handoff_notes: notesHandoff.value.trim(),
      append_facts: notesAppendFact.value.trim() ? [notesAppendFact.value.trim()] : [],
      snapshot_capsule: notesSnapshotCapsule.value,
      hibernate_now: notesHibernate.value,
    });
    app.addToast('success', 'Specialist notes & capsule saved', m.name);
    editingNotesPoolId.value = null;
    await Promise.all([refreshPool(), refreshCapsules()]);
  } catch (err) {
    app.addToast('danger', 'Failed to save specialist notes', String(err));
  } finally {
    notesSaving.value = false;
  }
}

async function handleHibernatePool(m: SubagentPoolMember) {
  busyPoolId.value = m.pool_id;
  try {
    await app.api.hibernateSubagentPool(m.pool_id);
    app.addToast('success', 'Specialist hibernated', `${m.name} snapshotted to capsule & scratch cleared`);
    await Promise.all([refreshPool(), refreshCapsules()]);
  } catch (err) {
    app.addToast('danger', 'Hibernate failed', String(err));
  } finally {
    busyPoolId.value = null;
  }
}

async function handleClearScratch(m: SubagentPoolMember) {
  busyPoolId.value = m.pool_id;
  try {
    const res = await app.api.clearSubagentPoolScratch(m.pool_id);
    app.addToast('success', 'Scratch directory cleared', `Removed ${res.removed_entries} item(s)`);
  } catch (err) {
    app.addToast('danger', 'Clear scratch failed', String(err));
  } finally {
    busyPoolId.value = null;
  }
}

async function handleDeletePool(m: SubagentPoolMember) {
  busyPoolId.value = m.pool_id;
  try {
    await app.api.deleteSubagentPool(m.pool_id);
    poolMembers.value = poolMembers.value.filter((x) => x.pool_id !== m.pool_id);
    app.addToast('success', 'Specialist removed', m.name);
  } catch (err) {
    app.addToast('danger', 'Remove failed', String(err));
  } finally {
    busyPoolId.value = null;
  }
}
</script>

<template>
  <Teleport to="body">
    <div v-if="open" class="cap-backdrop" @click.self="emit('close')">
      <div class="cap-modal" role="dialog" aria-modal="true" aria-label="Agent Capsules and Subagent Pool">
        <header class="cap-head">
          <div class="cap-head__title-group">
            <h2 class="cap-title">Agent Capsules &amp; Subagent Pool</h2>
            <span v-if="harnessVersion" class="cap-pill mono">Harness v{{ harnessVersion }}</span>
          </div>
          <div class="cap-tabs">
            <button
              type="button"
              class="cap-tab"
              :class="{ 'is-active': activeTab === 'capsules' }"
              @click="activeTab = 'capsules'"
            >
              Agent Capsules ({{ capsules.length }})
            </button>
            <button
              type="button"
              class="cap-tab"
              :class="{ 'is-active': activeTab === 'pool' }"
              @click="activeTab = 'pool'"
            >
              Subagent Pool ({{ poolMembers.length }})
            </button>
          </div>
          <button type="button" class="cap-close" aria-label="Close" @click="emit('close')">
            <svg viewBox="0 0 24 24" width="16" height="16" fill="none" stroke="currentColor" stroke-width="2">
              <path d="M18 6L6 18M6 6l12 12" />
            </svg>
          </button>
        </header>

        <!-- TAB 1: TRANSFERABLE AGENT CAPSULES -->
        <section v-if="activeTab === 'capsules'" class="cap-body">
          <!-- 1-Click Transfer Panel when opened from a session -->
          <div v-if="transferAgentId" class="cap-card cap-card--accent">
            <div class="cap-card__head">
              <div>
                <div class="cap-card__title">Transfer Session: {{ transferAgentLabel || transferAgentId }}</div>
                <div class="cap-card__sub">
                  Captures a harness-versioned capsule, pushes to target machine, and resumes cleanly with remapped paths.
                </div>
              </div>
            </div>
            <div class="cap-grid">
              <label class="cap-field">
                <span>Target Machine</span>
                <select v-model="transferTargetInfra" class="cap-input">
                  <option v-for="m in availableMachines" :key="m.id" :value="m.id">
                    {{ m.label }}
                  </option>
                </select>
              </label>
              <label class="cap-field">
                <span>Security Mode on Target</span>
                <select v-model="transferSecurityOverride" class="cap-input">
                  <option value="">Keep original mode</option>
                  <option value="isolated">Isolated</option>
                  <option value="guarded">Guarded</option>
                  <option value="spicy">Spicy (YOLO)</option>
                </select>
              </label>
              <label class="cap-field cap-field--full">
                <span>Snapshot Note (optional)</span>
                <input v-model="transferNotes" class="cap-input" placeholder="Reason or checkpoint note" />
              </label>
            </div>
            <div class="cap-row cap-row--between">
              <div class="cap-checks">
                <label class="cap-check">
                  <input v-model="transferPauseSource" type="checkbox" />
                  <span>Stop source session after handoff</span>
                </label>
                <label class="cap-check">
                  <input v-model="transferReplicate" type="checkbox" />
                  <span>Also replicate to external sync</span>
                </label>
              </div>
              <button
                type="button"
                class="cap-btn cap-btn--primary"
                :disabled="transferring || !transferTargetInfra"
                @click="handleTransferAgent"
              >
                {{ transferring ? 'Transferring…' : 'Transfer Now' }}
              </button>
            </div>
          </div>

          <!-- Toolbar -->
          <div class="cap-toolbar">
            <div class="cap-row">
              <input
                ref="fileInputEl"
                type="file"
                accept=".mdk-agent,application/octet-stream"
                class="cap-sr-only"
                @change="handleImportFileSelected"
              />
              <button type="button" class="cap-btn" :disabled="importingFile" @click="triggerImportFile">
                {{ importingFile ? 'Importing…' : 'Import .mdk-agent' }}
              </button>
              <button type="button" class="cap-btn" :disabled="syncingAll" @click="handleSyncAllCapsules">
                {{ syncingAll ? 'Syncing…' : `Sync External (${activeReplicationBackend})` }}
              </button>
              <button
                type="button"
                class="cap-btn cap-btn--ghost"
                @click="showReplicationSettings = !showReplicationSettings"
              >
                External DB / Sync Settings
              </button>
            </div>
            <div class="cap-row">
              <select v-model="restoreTargetInfra" class="cap-input cap-input--sm" title="Restore target machine">
                <option value="">Restore on Local</option>
                <option v-for="m in availableMachines" :key="m.id" :value="m.id">
                  Restore on {{ m.label }}
                </option>
              </select>
              <select v-model="restoreSecurityOverride" class="cap-input cap-input--sm" title="Security mode override">
                <option value="">Keep security mode</option>
                <option value="isolated">Isolated</option>
                <option value="guarded">Guarded</option>
                <option value="spicy">Spicy (YOLO)</option>
              </select>
            </div>
          </div>

          <!-- External DB / Cloud Sync Replication Config -->
          <div v-if="showReplicationSettings" class="cap-card">
            <div class="cap-card__title">External Database &amp; Cloud Capsule Sync</div>
            <div class="cap-card__sub">
              Replicate secret-free versioned capsules to Google Drive, NAS/Syncthing, Private Git, Homelab Peer, or an external MongoDB/S3 HTTP bridge.
            </div>
            <div class="cap-grid">
              <label class="cap-field">
                <span>Replication Provider</span>
                <select v-model="replicationConfig.provider_override" class="cap-input">
                  <option :value="null">Follow MetroDeck Storage Backend ({{ activeReplicationBackend }})</option>
                  <option value="google_drive">Google Drive (appDataFolder)</option>
                  <option value="replicated_dir">Replicated Folder / NAS / Syncthing</option>
                  <option value="homelab_peer">Homelab Peer Daemon</option>
                  <option value="external_http">External DB / S3 / MongoDB HTTP Endpoint</option>
                </select>
              </label>
              <label class="cap-field">
                <span>External Endpoint URL (optional)</span>
                <input
                  v-model="replicationConfig.external_endpoint_url"
                  class="cap-input"
                  placeholder="https://capsules.internal.example.com"
                />
              </label>
              <label class="cap-field">
                <span>External Bearer Token (stored in Vault only)</span>
                <input
                  v-model="externalBearerTokenDraft"
                  type="password"
                  class="cap-input"
                  :placeholder="hasExternalToken ? 'Token configured (leave blank to keep)' : 'Optional bearer token'"
                />
              </label>
              <label class="cap-check cap-check--inline">
                <input v-model="replicationConfig.auto_replicate_on_save" type="checkbox" />
                <span>Auto-replicate every newly saved capsule</span>
              </label>
            </div>
            <div class="cap-row cap-row--end">
              <button type="button" class="cap-btn cap-btn--primary" :disabled="savingConfig" @click="handleSaveReplicationConfig">
                {{ savingConfig ? 'Saving…' : 'Save Sync Settings' }}
              </button>
            </div>
          </div>

          <!-- Saved Capsules List -->
          <div v-if="loadingCapsules" class="cap-empty">Loading saved agent capsules…</div>
          <div v-else-if="capsules.length === 0" class="cap-empty">
            No saved capsules yet. Right-click any session and choose <strong>Save State Capsule</strong>, or import a <code>.mdk-agent</code> file.
          </div>
          <div v-else class="cap-list">
            <div v-for="cap in capsules" :key="cap.capsule_id" class="cap-item">
              <div class="cap-item__main">
                <div class="cap-item__top">
                  <span class="cap-item__title">{{ cap.label }}</span>
                  <span class="cap-pill mono">{{ formatKind(cap.runtime).toUpperCase() }}</span>
                  <span class="cap-pill" :class="`cap-pill--${cap.security_profile}`">
                    {{ securityProfileLabel(cap.security_profile) }}
                  </span>
                  <span
                    class="cap-pill"
                    :class="`cap-pill--${replicationStatusBadge(cap.replication).tone}`"
                  >
                    {{ replicationStatusBadge(cap.replication).label }}
                  </span>
                </div>
                <div class="cap-item__meta mono">
                  <span>Harness v{{ cap.harness_version }} · {{ cap.adapter_id }}</span>
                  <span>{{ cap.file_count }} file(s) · {{ formatCapsuleBytes(cap.size_bytes) }}</span>
                  <span>{{ new Date(cap.created_at).toLocaleString() }}</span>
                </div>
                <div v-if="cap.last_worked_on || cap.notes" class="cap-item__note">
                  {{ cap.last_worked_on || cap.notes }}
                </div>
              </div>
              <div class="cap-item__actions">
                <button
                  type="button"
                  class="cap-btn cap-btn--primary"
                  :disabled="busyCapsuleId === cap.capsule_id"
                  @click="handleRestoreCapsule(cap)"
                >
                  Restore
                </button>
                <button
                  type="button"
                  class="cap-btn"
                  :disabled="busyCapsuleId === cap.capsule_id"
                  @click="handleExportCapsule(cap)"
                >
                  Export
                </button>
                <button
                  type="button"
                  class="cap-btn"
                  :disabled="busyCapsuleId === cap.capsule_id"
                  @click="handleReplicateOne(cap)"
                >
                  Sync
                </button>
                <button
                  type="button"
                  class="cap-btn cap-btn--danger"
                  :disabled="busyCapsuleId === cap.capsule_id"
                  @click="handleDeleteCapsule(cap)"
                >
                  Delete
                </button>
              </div>
            </div>
          </div>
        </section>

        <!-- TAB 2: LONG-LIVED SUBAGENT POOL -->
        <section v-else class="cap-body">
          <div class="cap-toolbar">
            <div class="cap-card__sub">
              Reusable specialist subagents backed by Agent Capsules. Main agents discover and delegate via MCP
              <code>subagent_pool_list</code> &amp; <code>subagent_pool_dispatch</code>.
            </div>
            <button type="button" class="cap-btn cap-btn--primary" @click="showCreatePoolForm = !showCreatePoolForm">
              {{ showCreatePoolForm ? 'Close Form' : 'New Specialist' }}
            </button>
          </div>

          <div v-if="showCreatePoolForm" class="cap-card">
            <div class="cap-card__title">
              {{ seedPoolAgentId ? `Promote Session to Subagent Pool (${seedPoolAgentLabel || seedPoolAgentId})` : 'Register Pooled Specialist' }}
            </div>
            <div class="cap-grid">
              <label class="cap-field">
                <span>Specialist Name</span>
                <input v-model="poolName" class="cap-input" placeholder="e.g. DB Migration Auditor" />
              </label>
              <label class="cap-field">
                <span>Role</span>
                <input v-model="poolRole" class="cap-input" placeholder="e.g. database-specialist" />
              </label>
              <label class="cap-field cap-field--full">
                <span>Specialty Description (helps main agents choose this specialist)</span>
                <input
                  v-model="poolDescription"
                  class="cap-input"
                  placeholder="Reviews SQLite/MongoDB schemas, indexes, and backup integrity"
                />
              </label>
              <label class="cap-field">
                <span>Capabilities (comma-separated)</span>
                <input v-model="poolCapabilities" class="cap-input" placeholder="sqlite, migrations, backups" />
              </label>
              <label class="cap-field">
                <span>Runtime</span>
                <select v-model="poolRuntime" class="cap-input">
                  <option value="claude">Claude</option>
                  <option value="agy">AGY</option>
                  <option value="codex">Codex</option>
                </select>
              </label>
              <label class="cap-field">
                <span>Security Mode</span>
                <select v-model="poolSecurity" class="cap-input">
                  <option value="isolated">Isolated</option>
                  <option value="guarded">Guarded</option>
                  <option value="spicy">Spicy (YOLO)</option>
                </select>
              </label>
              <label class="cap-field">
                <span>Residency Policy</span>
                <select v-model="poolResidency" class="cap-input">
                  <option value="warm_ttl">Warm TTL + Hibernate to Capsule</option>
                  <option value="always_warm">Always Warm (Auto-Recover)</option>
                  <option value="on_demand">On-Demand Capsule Spin-Up/Down</option>
                </select>
              </label>
              <label class="cap-field">
                <span>Warm TTL (seconds)</span>
                <input v-model.number="poolWarmTtl" type="number" min="60" class="cap-input" />
              </label>
              <label class="cap-check cap-check--inline">
                <input v-model="poolAutoClear" type="checkbox" />
                <span>Auto-clear scratch working dir every dispatch</span>
              </label>
              <label class="cap-field cap-field--full">
                <span>Initial Context / Handoff Notes</span>
                <textarea
                  v-model="poolInitialNotes"
                  rows="2"
                  class="cap-input"
                  placeholder="Durable context, conventions, or starting notes for this specialist"
                />
              </label>
            </div>
            <div class="cap-row cap-row--end">
              <button
                type="button"
                class="cap-btn cap-btn--primary"
                :disabled="creatingPool || !poolName.trim()"
                @click="handleRegisterPoolMember"
              >
                {{ creatingPool ? 'Registering…' : 'Register Specialist' }}
              </button>
            </div>
          </div>

          <div v-if="loadingPool" class="cap-empty">Loading subagent pool…</div>
          <div v-else-if="poolMembers.length === 0" class="cap-empty">
            No specialists in the pool yet. Click <strong>New Specialist</strong> or right-click a session and select
            <strong>Promote to Subagent Pool</strong>.
          </div>
          <div v-else class="cap-list">
            <div v-for="m in poolMembers" :key="m.pool_id" class="cap-item cap-item--col">
              <div class="cap-item__row">
                <div class="cap-item__main">
                  <div class="cap-item__top">
                    <span class="cap-item__title">{{ m.name }}</span>
                    <span class="cap-pill mono">{{ m.role }}</span>
                    <span class="cap-pill mono">{{ formatKind(m.runtime).toUpperCase() }}</span>
                    <span class="cap-pill" :class="`cap-pill--${m.security_profile}`">
                      {{ securityProfileLabel(m.security_profile) }}
                    </span>
                    <span class="cap-pill" :class="`cap-pill--${poolStateBadge(m.state, m.warm_cache_likely).tone}`">
                      {{ poolStateBadge(m.state, m.warm_cache_likely).label }}
                    </span>
                  </div>
                  <div v-if="m.description" class="cap-item__note">{{ m.description }}</div>
                  <div class="cap-item__meta mono">
                    <span>{{ residencyModeLabel(m.residency_mode) }}</span>
                    <span>Dispatches: {{ m.dispatch_count }}</span>
                    <span>{{ m.auto_clear_scratch ? 'Auto-clear scratch ON' : 'Persistent scratch' }}</span>
                    <span v-if="m.latest_capsule_id">Capsule: {{ m.latest_capsule_id.slice(0, 14) }}</span>
                  </div>
                  <div v-if="m.last_worked_on" class="cap-item__handoff">
                    <strong>Last worked on:</strong> {{ m.last_worked_on }}
                  </div>
                  <div v-if="m.handoff_notes" class="cap-item__handoff">
                    <strong>Handoff notes:</strong> {{ m.handoff_notes }}
                  </div>
                  <div v-if="m.capabilities.length" class="cap-tags">
                    <span v-for="c in m.capabilities" :key="c" class="cap-tag mono">{{ c }}</span>
                  </div>
                </div>
                <div class="cap-item__actions">
                  <button type="button" class="cap-btn cap-btn--primary" @click="openDispatchPanel(m)">
                    Dispatch
                  </button>
                  <button type="button" class="cap-btn" @click="openNotesPanel(m)">Notes</button>
                  <button
                    type="button"
                    class="cap-btn"
                    :disabled="busyPoolId === m.pool_id"
                    @click="handleHibernatePool(m)"
                  >
                    Hibernate
                  </button>
                  <button
                    type="button"
                    class="cap-btn"
                    :disabled="busyPoolId === m.pool_id"
                    @click="handleClearScratch(m)"
                  >
                    Clear Dir
                  </button>
                  <button
                    type="button"
                    class="cap-btn cap-btn--danger"
                    :disabled="busyPoolId === m.pool_id"
                    @click="handleDeletePool(m)"
                  >
                    Remove
                  </button>
                </div>
              </div>

              <!-- Inline Dispatch Panel -->
              <div v-if="dispatchingPoolId === m.pool_id" class="cap-subpanel">
                <div class="cap-grid">
                  <label class="cap-field cap-field--full">
                    <span>Task Prompt</span>
                    <textarea
                      v-model="dispatchPrompt"
                      rows="3"
                      class="cap-input"
                      placeholder="Describe the task for this specialist…"
                    />
                  </label>
                  <label class="cap-field">
                    <span>Wake Mode</span>
                    <select v-model="dispatchResumeMode" class="cap-input">
                      <option value="auto">Auto (Cache-Aware Capsule / Notes)</option>
                      <option value="resume_capsule">Always Resume Full Capsule</option>
                      <option value="fresh_with_notes">Fresh Session Seeded with Notes</option>
                    </select>
                  </label>
                  <label class="cap-field">
                    <span>Workspace</span>
                    <select v-model="dispatchWorkspaceMode" class="cap-input">
                      <option value="clean_scratch">Clean Auto-Cleared Scratch Dir</option>
                      <option value="project_worktree">Isolated Project Worktree</option>
                      <option value="project_workspace">Project Workspace</option>
                    </select>
                  </label>
                </div>
                <div class="cap-row cap-row--end">
                  <button
                    type="button"
                    class="cap-btn cap-btn--primary"
                    :disabled="dispatchBusy || !dispatchPrompt.trim()"
                    @click="handleDispatchPool(m)"
                  >
                    {{ dispatchBusy ? 'Dispatching…' : 'Send to Specialist' }}
                  </button>
                </div>
              </div>

              <!-- Inline Notes & Checkpoint Panel -->
              <div v-if="editingNotesPoolId === m.pool_id" class="cap-subpanel">
                <div class="cap-grid">
                  <label class="cap-field cap-field--full">
                    <span>Last Worked On</span>
                    <input v-model="notesLastWorkedOn" class="cap-input" placeholder="Short summary of latest task" />
                  </label>
                  <label class="cap-field cap-field--full">
                    <span>Handoff Notes</span>
                    <textarea v-model="notesHandoff" rows="3" class="cap-input" />
                  </label>
                  <label class="cap-field cap-field--full">
                    <span>Append Durable Fact (optional)</span>
                    <input v-model="notesAppendFact" class="cap-input" placeholder="One key domain fact to remember" />
                  </label>
                </div>
                <div class="cap-row cap-row--between">
                  <div class="cap-checks">
                    <label class="cap-check">
                      <input v-model="notesSnapshotCapsule" type="checkbox" />
                      <span>Snapshot Agent Capsule</span>
                    </label>
                    <label class="cap-check">
                      <input v-model="notesHibernate" type="checkbox" />
                      <span>Hibernate &amp; clear scratch now</span>
                    </label>
                  </div>
                  <button
                    type="button"
                    class="cap-btn cap-btn--primary"
                    :disabled="notesSaving"
                    @click="handleSavePoolNotes(m)"
                  >
                    {{ notesSaving ? 'Saving…' : 'Save Notes' }}
                  </button>
                </div>
              </div>
            </div>
          </div>
        </section>
      </div>
    </div>
  </Teleport>
</template>

<style scoped>
.cap-backdrop {
  position: fixed;
  inset: 0;
  z-index: 1400;
  background: rgba(6, 10, 18, 0.68);
  backdrop-filter: blur(8px);
  display: flex;
  align-items: center;
  justify-content: center;
  padding: 20px;
}

.cap-modal {
  width: min(980px, 100%);
  max-height: 88vh;
  display: flex;
  flex-direction: column;
  background: var(--ae-surface, #111622);
  border: 1px solid var(--ae-border, rgba(255, 255, 255, 0.1));
  border-radius: 14px;
  box-shadow: 0 24px 64px rgba(0, 0, 0, 0.48);
  color: var(--ae-text, #e8edf7);
  overflow: hidden;
}

.cap-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
  padding: 14px 18px;
  border-bottom: 1px solid var(--ae-border, rgba(255, 255, 255, 0.08));
}

.cap-head__title-group {
  display: flex;
  align-items: center;
  gap: 10px;
}

.cap-title {
  margin: 0;
  font-size: 15px;
  font-weight: 600;
}

.cap-tabs {
  display: flex;
  gap: 6px;
}

.cap-tab {
  background: transparent;
  border: 1px solid transparent;
  color: var(--ae-text-muted, #9aa6be);
  border-radius: 8px;
  padding: 6px 12px;
  font-size: 12.5px;
  font-weight: 500;
  cursor: pointer;
}

.cap-tab.is-active {
  background: var(--ae-surface-2, rgba(255, 255, 255, 0.06));
  border-color: var(--ae-border, rgba(255, 255, 255, 0.14));
  color: var(--ae-text, #e8edf7);
}

.cap-close {
  background: transparent;
  border: none;
  color: var(--ae-text-muted, #9aa6be);
  cursor: pointer;
  padding: 4px;
  border-radius: 6px;
}

.cap-body {
  padding: 16px 18px;
  overflow-y: auto;
  display: flex;
  flex-direction: column;
  gap: 14px;
}

.cap-toolbar {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
}

.cap-card {
  background: var(--ae-surface-2, rgba(255, 255, 255, 0.03));
  border: 1px solid var(--ae-border, rgba(255, 255, 255, 0.09));
  border-radius: 10px;
  padding: 14px;
  display: flex;
  flex-direction: column;
  gap: 12px;
}

.cap-card--accent {
  border-color: rgba(56, 189, 248, 0.42);
  background: rgba(56, 189, 248, 0.06);
}

.cap-card__title {
  font-size: 13.5px;
  font-weight: 600;
}

.cap-card__sub {
  font-size: 12px;
  color: var(--ae-text-muted, #9aa6be);
}

.cap-grid {
  display: grid;
  grid-template-columns: repeat(2, minmax(0, 1fr));
  gap: 10px;
}

.cap-field {
  display: flex;
  flex-direction: column;
  gap: 4px;
  font-size: 11.5px;
  color: var(--ae-text-muted, #9aa6be);
}

.cap-field--full {
  grid-column: 1 / -1;
}

.cap-input {
  background: var(--ae-bg, rgba(0, 0, 0, 0.28));
  border: 1px solid var(--ae-border, rgba(255, 255, 255, 0.12));
  border-radius: 7px;
  color: var(--ae-text, #e8edf7);
  padding: 7px 10px;
  font-size: 12.5px;
  font-family: inherit;
}

.cap-input--sm {
  padding: 5px 8px;
  font-size: 12px;
}

.cap-row {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 8px;
}

.cap-row--between {
  justify-content: space-between;
}

.cap-row--end {
  justify-content: flex-end;
}

.cap-checks {
  display: flex;
  flex-wrap: wrap;
  gap: 14px;
}

.cap-check {
  display: flex;
  align-items: center;
  gap: 6px;
  font-size: 12px;
  color: var(--ae-text, #e8edf7);
}

.cap-check--inline {
  align-self: end;
  padding-bottom: 6px;
}

.cap-btn {
  background: var(--ae-surface-2, rgba(255, 255, 255, 0.06));
  border: 1px solid var(--ae-border, rgba(255, 255, 255, 0.12));
  color: var(--ae-text, #e8edf7);
  border-radius: 7px;
  padding: 6px 11px;
  font-size: 12px;
  font-weight: 500;
  cursor: pointer;
}

.cap-btn:disabled {
  opacity: 0.55;
  cursor: not-allowed;
}

.cap-btn--primary {
  background: var(--ae-accent, #38bdf8);
  border-color: transparent;
  color: #07131e;
  font-weight: 600;
}

.cap-btn--ghost {
  background: transparent;
}

.cap-btn--danger {
  color: #f87171;
  border-color: rgba(248, 113, 113, 0.3);
}

.cap-list {
  display: flex;
  flex-direction: column;
  gap: 10px;
}

.cap-item {
  display: flex;
  align-items: flex-start;
  justify-content: space-between;
  gap: 12px;
  padding: 12px 14px;
  border-radius: 10px;
  border: 1px solid var(--ae-border, rgba(255, 255, 255, 0.09));
  background: var(--ae-surface-2, rgba(255, 255, 255, 0.025));
}

.cap-item--col {
  flex-direction: column;
}

.cap-item__row {
  width: 100%;
  display: flex;
  align-items: flex-start;
  justify-content: space-between;
  gap: 12px;
}

.cap-item__main {
  display: flex;
  flex-direction: column;
  gap: 5px;
  min-width: 0;
  flex: 1;
}

.cap-item__top {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 6px;
}

.cap-item__title {
  font-size: 13.5px;
  font-weight: 600;
}

.cap-item__meta {
  display: flex;
  flex-wrap: wrap;
  gap: 12px;
  font-size: 11px;
  color: var(--ae-text-muted, #9aa6be);
}

.cap-item__note,
.cap-item__handoff {
  font-size: 12px;
  color: var(--ae-text-muted, #b5c0d4);
}

.cap-item__actions {
  display: flex;
  flex-wrap: wrap;
  gap: 6px;
  flex-shrink: 0;
}

.cap-subpanel {
  width: 100%;
  margin-top: 8px;
  padding-top: 10px;
  border-top: 1px solid var(--ae-border, rgba(255, 255, 255, 0.08));
  display: flex;
  flex-direction: column;
  gap: 10px;
}

.cap-pill {
  font-size: 10.5px;
  padding: 2px 7px;
  border-radius: 999px;
  border: 1px solid var(--ae-border, rgba(255, 255, 255, 0.14));
  background: rgba(255, 255, 255, 0.05);
}

.cap-pill--spicy {
  border-color: rgba(249, 115, 22, 0.45);
  color: #fb923c;
  background: rgba(249, 115, 22, 0.12);
}

.cap-pill--isolated {
  border-color: rgba(56, 189, 248, 0.45);
  color: #38bdf8;
  background: rgba(56, 189, 248, 0.1);
}

.cap-pill--guarded,
.cap-pill--muted {
  color: var(--ae-text-muted, #9aa6be);
}

.cap-pill--ok {
  border-color: rgba(52, 211, 153, 0.45);
  color: #34d399;
  background: rgba(52, 211, 153, 0.12);
}

.cap-pill--accent {
  border-color: rgba(56, 189, 248, 0.45);
  color: #38bdf8;
  background: rgba(56, 189, 248, 0.14);
}

.cap-pill--warn {
  border-color: rgba(251, 191, 36, 0.45);
  color: #fbbf24;
  background: rgba(251, 191, 36, 0.12);
}

.cap-pill--danger {
  border-color: rgba(248, 113, 113, 0.45);
  color: #f87171;
  background: rgba(248, 113, 113, 0.12);
}

.cap-tags {
  display: flex;
  flex-wrap: wrap;
  gap: 5px;
}

.cap-tag {
  font-size: 10.5px;
  padding: 1px 6px;
  border-radius: 5px;
  background: rgba(255, 255, 255, 0.05);
  color: var(--ae-text-muted, #9aa6be);
}

.cap-empty {
  padding: 28px 16px;
  text-align: center;
  font-size: 13px;
  color: var(--ae-text-muted, #9aa6be);
}

.cap-sr-only {
  position: absolute;
  width: 1px;
  height: 1px;
  overflow: hidden;
  clip: rect(0 0 0 0);
}

.mono {
  font-family: var(--ae-font-mono, ui-monospace, SFMono-Regular, Menlo, monospace);
}
</style>
