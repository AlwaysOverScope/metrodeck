<script setup lang="ts">
import { computed, reactive, ref, watch } from 'vue';
import { useAppStore } from '@/stores/app';
import { useSettingsStore } from '@/stores/settings';
import type {
  InfraLeaseAuditEvent,
  InfraTokenFamilyInfo,
  IssueInfraLeaseResponse,
} from '@/types/protocol';

const props = defineProps<{
  infraId: string;
  infraName: string;
}>();

const app = useAppStore();
const settings = useSettingsStore();

const loading = ref(false);
const errorMsg = ref<string | null>(null);
const families = ref<InfraTokenFamilyInfo[]>([]);
const auditEvents = ref<InfraLeaseAuditEvent[]>([]);
const showCustomIssuer = ref(false);
const showCliSnippet = ref(false);
const showLeaseAudit = ref(false);
const issuing = ref(false);
const revokingId = ref<string | null>(null);
const newlyIssued = ref<IssueInfraLeaseResponse | null>(null);
const copiedField = ref<string | null>(null);

const form = reactive({
  label: '',
  access_ttl_secs: 900,
  refresh_ttl_secs: 604800,
  allowed_project_ids: [] as string[],
  allowed_secret_ids: [] as string[],
});

const activeFamilies = computed(() =>
  families.value.filter((f) => f.status === 'active')
);
const activeCount = computed(() => activeFamilies.value.length);
const totalRotations = computed(() =>
  activeFamilies.value.reduce((acc, f) => acc + (f.rotation_count || 0), 0)
);
const compromisedCount = computed(
  () => families.value.filter((f) => f.status === 'compromised_reuse_detected').length
);

const controlPlaneBaseUrl = computed(() =>
  (settings.serverUrl || 'http://127.0.0.1:8420').replace(/\/+$/, '')
);

const availableSecrets = computed(() =>
  (app.projectSecrets ?? []).filter((s) => !s.require_approval)
);

async function refreshLeases() {
  if (!props.infraId) return;
  loading.value = true;
  errorMsg.value = null;
  try {
    const res = await app.listInfraLeases(props.infraId);
    families.value = res.families ?? [];
    auditEvents.value = res.audit ?? [];
  } catch (err) {
    errorMsg.value = err instanceof Error ? err.message : String(err);
  } finally {
    loading.value = false;
  }
}

watch(
  () => props.infraId,
  () => {
    newlyIssued.value = null;
    showCustomIssuer.value = false;
    showCliSnippet.value = false;
    void refreshLeases();
  },
  { immediate: true }
);

function toggleSelection(list: string[], id: string) {
  const idx = list.indexOf(id);
  if (idx >= 0) {
    list.splice(idx, 1);
  } else {
    list.push(id);
  }
}

async function mintLease(useCustom: boolean) {
  if (issuing.value) return;
  issuing.value = true;
  errorMsg.value = null;
  try {
    const res = await app.issueInfraLease(props.infraId, {
      label:
        (useCustom && form.label.trim()) ||
        `${props.infraName} rotating lease`,
      access_ttl_secs: useCustom ? form.access_ttl_secs : 900,
      refresh_ttl_secs: useCustom ? form.refresh_ttl_secs : 604800,
      allowed_project_ids: useCustom ? [...form.allowed_project_ids] : [],
      allowed_secret_ids: useCustom ? [...form.allowed_secret_ids] : [],
      allowed_scopes: ['secrets:read'],
    });
    newlyIssued.value = res;
    showCustomIssuer.value = false;
    showCliSnippet.value = false;
    form.label = '';
    form.allowed_project_ids = [];
    form.allowed_secret_ids = [];
    app.addToast('success', 'Issued rotating secret lease');
    await refreshLeases();
  } catch (err) {
    errorMsg.value = err instanceof Error ? err.message : String(err);
    app.addToast('danger', `Failed to issue lease: ${errorMsg.value}`);
  } finally {
    issuing.value = false;
  }
}

async function revokeFamily(familyId?: string) {
  const key = familyId ?? '__all__';
  if (revokingId.value) return;
  revokingId.value = key;
  errorMsg.value = null;
  try {
    const res = await app.revokeInfraLeases(props.infraId, {
      family_id: familyId ?? null,
      reason: familyId
        ? 'Revoked from Machine drawer'
        : 'All leases revoked from Machine drawer',
    });
    families.value = res.families ?? [];
    if (
      newlyIssued.value &&
      (!familyId || newlyIssued.value.family.family_id === familyId)
    ) {
      newlyIssued.value = null;
    }
    app.addToast(
      'info',
      res.revoked_count === 1
        ? 'Revoked 1 active lease'
        : `Revoked ${res.revoked_count} active leases`
    );
    await refreshLeases();
  } catch (err) {
    errorMsg.value = err instanceof Error ? err.message : String(err);
  } finally {
    revokingId.value = null;
  }
}

async function copyText(key: string, text: string) {
  try {
    await navigator.clipboard.writeText(text);
    copiedField.value = key;
    setTimeout(() => {
      if (copiedField.value === key) copiedField.value = null;
    }, 1800);
  } catch {
    app.addToast('danger', 'Clipboard copy failed');
  }
}

const cliSnippet = computed(() => {
  if (!newlyIssued.value) return '';
  const base = controlPlaneBaseUrl.value;
  return [
    `# Auto-enroll a remote daemon (rotates automatically & survives reboots)`,
    `MDT_HUB_URL="${base}" MDT_HUB_REFRESH_TOKEN="${newlyIssued.value.refresh_token}" metrodeck-daemon`,
    ``,
    `# Or resolve a scoped secret directly via HTTP`,
    `curl -sS -X POST "${base}/api/v1/infra-leases/secrets/resolve" \\`,
    `  -H "Authorization: Bearer ${newlyIssued.value.access_token}" \\`,
    `  -H "Content-Type: application/json" \\`,
    `  -d '{"secret_name":"MY_SECRET"}'`,
  ].join('\n');
});

function formatTtl(secs: number): string {
  if (secs >= 86400) return `${Math.round(secs / 86400)}d`;
  if (secs >= 3600) return `${Math.round(secs / 3600)}h`;
  return `${Math.round(secs / 60)}m`;
}

function formatRelative(iso?: string | null): string {
  if (!iso) return 'never';
  const diffSec = Math.round((Date.now() - new Date(iso).getTime()) / 1000);
  if (Math.abs(diffSec) < 60) return 'just now';
  if (diffSec < 3600) return `${Math.floor(diffSec / 60)}m ago`;
  if (diffSec < 86400) return `${Math.floor(diffSec / 3600)}h ago`;
  return `${Math.floor(diffSec / 86400)}d ago`;
}

function statusPillClass(status: InfraTokenFamilyInfo['status']): string {
  if (status === 'active') return 'ae-pill--emerald';
  if (status === 'compromised_reuse_detected') return 'ae-pill--rose';
  return '';
}

function statusLabel(status: InfraTokenFamilyInfo['status']): string {
  if (status === 'active') return 'Active';
  if (status === 'compromised_reuse_detected') return 'Reuse Locked';
  return 'Revoked';
}

function projectNameById(id: string): string {
  return app.projects.find((p) => p.id === id)?.name ?? id;
}

function secretNameById(id: string): string {
  return app.projectSecrets.find((s) => s.id === id)?.name ?? id;
}
</script>

<template>
  <div class="leases-card">
    <div class="leases-card__head">
      <div class="leases-card__title-wrap">
        <svg class="leases-icon" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8">
          <path d="M12 2L4 5v6c0 5.25 3.4 10.1 8 11 4.6-.9 8-5.75 8-11V5l-8-3z" />
          <path d="M9.5 12a2.5 2.5 0 1 0 5 0 2.5 2.5 0 0 0-5 0z" />
          <path d="M12 9.5V7" />
        </svg>
        <div>
          <div class="leases-card__title-row">
            <strong>Rotating Secret Lease</strong>
            <span
              class="ae-pill mono"
              :class="activeCount > 0 ? 'ae-pill--emerald' : ''"
              style="font-size: 10px"
            >
              {{
                activeCount > 0
                  ? `Active · ${totalRotations} rot`
                  : 'Not enrolled'
              }}
            </span>
            <span v-if="compromisedCount > 0" class="ae-pill ae-pill--rose" style="font-size: 10px">
              Reuse Alert
            </span>
          </div>
          <div class="muted leases-card__sub">
            Short-lived tokens auto-rotated by this control plane across your configured vault.
          </div>
        </div>
      </div>

      <div class="leases-card__actions">
        <button
          type="button"
          class="ae-btn ae-btn--primary ae-btn--sm"
          :disabled="issuing"
          @click="mintLease(false)"
        >
          {{ issuing ? 'Issuing…' : activeCount > 0 ? 'Re-issue' : 'Issue Lease' }}
        </button>
        <button
          type="button"
          class="ae-btn ae-btn--ghost ae-btn--sm"
          @click="showCustomIssuer = !showCustomIssuer"
        >
          {{ showCustomIssuer ? 'Close' : 'Scope' }}
        </button>
        <button
          v-if="activeCount > 0"
          type="button"
          class="ae-btn ae-btn--ghost ae-btn--sm leases-danger-btn"
          :disabled="revokingId !== null"
          @click="revokeFamily()"
        >
          {{ revokingId === '__all__' ? 'Revoking…' : 'Revoke All' }}
        </button>
      </div>
    </div>

    <div v-if="compromisedCount > 0" class="leases-alert">
      <svg class="leases-alert__icon" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9">
        <path d="M10.29 3.86L1.82 18a2 2 0 0 0 1.71 3h16.94a2 2 0 0 0 1.71-3L13.71 3.86a2 2 0 0 0-3.42 0z" />
        <line x1="12" y1="9" x2="12" y2="13" />
        <line x1="12" y1="17" x2="12.01" y2="17" />
      </svg>
      <span>
        Refresh token reuse was detected on this machine. The compromised family was automatically locked.
      </span>
    </div>

    <div v-if="errorMsg" class="leases-error mono">{{ errorMsg }}</div>

    <!-- Compact one-time credential handoff -->
    <div v-if="newlyIssued" class="leases-handoff">
      <div class="leases-handoff__top">
        <strong>Lease Ready (shown once)</strong>
        <div style="display: flex; gap: 6px">
          <button
            type="button"
            class="ae-btn ae-btn--primary ae-btn--sm"
            @click="copyText('refresh', newlyIssued.refresh_token)"
          >
            {{ copiedField === 'refresh' ? 'Copied Refresh' : 'Copy Refresh Token' }}
          </button>
          <button
            type="button"
            class="ae-btn ae-btn--sm"
            @click="copyText('access', newlyIssued.access_token)"
          >
            {{ copiedField === 'access' ? 'Copied Access' : 'Copy Access' }}
          </button>
          <button type="button" class="ae-btn ae-btn--ghost ae-btn--sm" @click="newlyIssued = null">
            Done
          </button>
        </div>
      </div>

      <div class="leases-handoff__foot">
        <span class="muted" style="font-size: 11px">
          15m RAM access · 7d single-use refresh · reuse auto-locks family.
        </span>
        <button
          type="button"
          class="leases-inline-link"
          @click="showCliSnippet = !showCliSnippet"
        >
          {{ showCliSnippet ? 'Hide CLI' : 'Manual CLI' }}
        </button>
      </div>

      <template v-if="showCliSnippet">
        <div class="leases-snippet-head">
          <span class="muted" style="font-size: 11px">Enroll or resolve manually</span>
          <button type="button" class="ae-btn ae-btn--ghost ae-btn--sm" @click="copyText('cli', cliSnippet)">
            {{ copiedField === 'cli' ? 'Copied' : 'Copy' }}
          </button>
        </div>
        <pre class="leases-snippet mono">{{ cliSnippet }}</pre>
      </template>
    </div>

    <!-- Collapsible custom scope & TTL builder -->
    <form v-if="showCustomIssuer" class="leases-form" @submit.prevent="mintLease(true)">
      <div class="leases-form__grid">
        <label class="leases-field">
          <span>Label</span>
          <input
            v-model="form.label"
            type="text"
            class="ae-input ae-input--sm"
            :placeholder="`${infraName} worker lease`"
          />
        </label>

        <label class="leases-field">
          <span>Access TTL</span>
          <select v-model.number="form.access_ttl_secs" class="ae-select">
            <option :value="300">5 min</option>
            <option :value="900">15 min (Default)</option>
            <option :value="1800">30 min</option>
            <option :value="3600">1 hour</option>
          </select>
        </label>

        <label class="leases-field">
          <span>Refresh TTL</span>
          <select v-model.number="form.refresh_ttl_secs" class="ae-select">
            <option :value="86400">1 day</option>
            <option :value="604800">7 days (Default)</option>
            <option :value="2592000">30 days</option>
          </select>
        </label>
      </div>

      <div v-if="app.projects.length > 0" class="leases-scope-group">
        <div class="leases-scope-label">
          Project Scope <span class="muted">(optional)</span>
        </div>
        <div class="leases-chip-wrap">
          <button
            v-for="proj in app.projects"
            :key="proj.id"
            type="button"
            class="leases-chip"
            :class="{ 'leases-chip--selected': form.allowed_project_ids.includes(proj.id) }"
            @click="toggleSelection(form.allowed_project_ids, proj.id)"
          >
            {{ proj.name }}
          </button>
        </div>
      </div>

      <div v-if="availableSecrets.length > 0" class="leases-scope-group">
        <div class="leases-scope-label">
          Pin Secrets <span class="muted">(optional allowlist)</span>
        </div>
        <div class="leases-chip-wrap">
          <button
            v-for="sec in availableSecrets"
            :key="sec.id"
            type="button"
            class="leases-chip mono"
            :class="{ 'leases-chip--selected': form.allowed_secret_ids.includes(sec.id) }"
            @click="toggleSelection(form.allowed_secret_ids, sec.id)"
          >
            {{ sec.name }}
          </button>
        </div>
      </div>

      <div style="display: flex; justify-content: flex-end; gap: 6px">
        <button type="button" class="ae-btn ae-btn--ghost ae-btn--sm" @click="showCustomIssuer = false">
          Cancel
        </button>
        <button type="submit" class="ae-btn ae-btn--primary ae-btn--sm" :disabled="issuing">
          {{ issuing ? 'Issuing…' : 'Mint Scoped Lease' }}
        </button>
      </div>
    </form>

    <!-- Existing per-infra token families (compact line items) -->
    <div v-if="loading && families.length === 0" class="muted" style="font-size: 11.5px">
      Loading leases…
    </div>
    <div v-else-if="families.length > 0" class="leases-list">
      <div v-for="fam in families" :key="fam.family_id" class="lease-row">
        <div class="lease-row__main">
          <div class="lease-row__top">
            <strong style="font-size: 12px">{{ fam.label }}</strong>
            <span class="ae-pill" :class="statusPillClass(fam.status)" style="font-size: 10px">
              {{ statusLabel(fam.status) }}
            </span>
            <span class="muted mono" style="font-size: 10.5px">
              {{ formatTtl(fam.access_ttl_secs) }}/{{ formatTtl(fam.refresh_ttl_secs) }} · {{ fam.rotation_count }} rot · {{ formatRelative(fam.last_used_at) }}
            </span>
          </div>

          <div
            v-if="fam.allowed_project_ids.length > 0 || fam.allowed_secret_ids.length > 0"
            class="lease-row__scopes"
          >
            <span
              v-for="pid in fam.allowed_project_ids"
              :key="`p-${pid}`"
              class="ae-pill"
              style="font-size: 10px"
            >
              {{ projectNameById(pid) }}
            </span>
            <span
              v-for="sid in fam.allowed_secret_ids"
              :key="`s-${sid}`"
              class="ae-pill mono"
              style="font-size: 10px"
            >
              {{ secretNameById(sid) }}
            </span>
          </div>

          <div v-if="fam.revoked_reason" class="lease-row__reason">
            {{ fam.revoked_reason }}
          </div>
        </div>

        <button
          v-if="fam.status === 'active'"
          type="button"
          class="ae-btn ae-btn--ghost ae-btn--sm leases-danger-btn"
          :disabled="revokingId !== null"
          @click="revokeFamily(fam.family_id)"
        >
          {{ revokingId === fam.family_id ? 'Revoking…' : 'Revoke' }}
        </button>
      </div>
    </div>

    <!-- Collapsible security trail -->
    <div v-if="auditEvents.length > 0" class="leases-audit-wrap">
      <button
        type="button"
        class="leases-audit-toggle"
        @click="showLeaseAudit = !showLeaseAudit"
      >
        <span>{{ showLeaseAudit ? '▾' : '▸' }}</span>
        <span>Lease Security Trail</span>
        <span class="ae-pill mono" style="font-size: 10px">{{ auditEvents.length }}</span>
      </button>

      <div v-if="showLeaseAudit" class="leases-audit-list">
        <div v-for="ev in auditEvents.slice(0, 25)" :key="ev.id" class="leases-audit-row">
          <span
            class="ae-pill mono"
            style="font-size: 10px"
            :class="
              ev.action === 'reuse_detected' || ev.action === 'denied'
                ? 'ae-pill--rose'
                : ev.action === 'secret_resolved' || ev.action === 'rotated' || ev.action === 'issued'
                  ? 'ae-pill--emerald'
                  : ''
            "
          >
            {{ ev.action }}
          </span>
          <span class="leases-audit-detail">{{ ev.detail }}</span>
          <span class="muted mono" style="font-size: 10px; white-space: nowrap">
            {{ formatRelative(ev.created_at) }}
          </span>
        </div>
      </div>
    </div>
  </div>
</template>

<style scoped>
.leases-card {
  display: flex;
  flex-direction: column;
  gap: 8px;
  padding: 11px 12px;
  border-radius: 10px;
  border: 1px solid var(--ae-border);
  background: var(--ae-surface-2, rgba(255, 255, 255, 0.02));
}

.leases-card__head {
  display: flex;
  align-items: flex-start;
  justify-content: space-between;
  gap: 10px;
  flex-wrap: wrap;
}

.leases-card__title-wrap {
  display: flex;
  align-items: flex-start;
  gap: 8px;
  flex: 1;
  min-width: 190px;
}

.leases-icon {
  width: 16px;
  height: 16px;
  margin-top: 2px;
  flex-shrink: 0;
  color: var(--ae-accent);
}

.leases-card__title-row {
  display: flex;
  align-items: center;
  gap: 6px;
  flex-wrap: wrap;
  font-size: 12.5px;
}

.leases-card__sub {
  font-size: 11px;
  margin-top: 2px;
  line-height: 1.35;
}

.leases-card__actions {
  display: flex;
  align-items: center;
  gap: 5px;
  flex-shrink: 0;
}

.leases-danger-btn {
  color: var(--ae-rose, #f43f5e);
}

.leases-inline-link {
  background: transparent;
  border: none;
  padding: 0;
  color: var(--ae-accent, #8b7dff);
  font-size: 11px;
  cursor: pointer;
}

.leases-alert {
  display: flex;
  align-items: flex-start;
  gap: 8px;
  padding: 7px 10px;
  border-radius: 8px;
  border: 1px solid rgba(244, 63, 94, 0.35);
  background: rgba(244, 63, 94, 0.08);
  color: var(--ae-rose, #fda4af);
  font-size: 11.5px;
  line-height: 1.4;
}

.leases-alert__icon {
  width: 15px;
  height: 15px;
  flex-shrink: 0;
  margin-top: 1px;
}

.leases-error {
  font-size: 11px;
  color: var(--ae-rose, #f43f5e);
}

.leases-handoff {
  display: flex;
  flex-direction: column;
  gap: 7px;
  padding: 9px 10px;
  border-radius: 8px;
  border: 1px solid rgba(16, 185, 129, 0.32);
  background: rgba(16, 185, 129, 0.05);
}

.leases-handoff__top {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  flex-wrap: wrap;
  font-size: 12px;
}

.leases-handoff__foot {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  flex-wrap: wrap;
}

.leases-snippet-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
}

.leases-snippet {
  margin: 0;
  padding: 8px;
  border-radius: 6px;
  background: var(--ae-surface-1, rgba(0, 0, 0, 0.4));
  border: 1px solid var(--ae-border);
  font-size: 10.5px;
  line-height: 1.45;
  overflow-x: auto;
  white-space: pre;
}

.leases-form {
  display: flex;
  flex-direction: column;
  gap: 9px;
  padding: 10px;
  border-radius: 8px;
  border: 1px solid var(--ae-border);
  background: var(--ae-surface-1, rgba(0, 0, 0, 0.25));
}

.leases-form__grid {
  display: grid;
  grid-template-columns: repeat(auto-fit, minmax(130px, 1fr));
  gap: 8px;
}

.leases-field {
  display: flex;
  flex-direction: column;
  gap: 4px;
  font-size: 11px;
  color: var(--ae-text-muted);
}

.leases-scope-group {
  display: flex;
  flex-direction: column;
  gap: 5px;
}

.leases-scope-label {
  font-size: 11px;
}

.leases-chip-wrap {
  display: flex;
  flex-wrap: wrap;
  gap: 5px;
}

.leases-chip {
  font-size: 11px;
  padding: 3px 8px;
  border-radius: 999px;
  border: 1px solid var(--ae-border);
  background: transparent;
  color: var(--ae-text-muted);
  cursor: pointer;
}

.leases-chip--selected {
  border-color: var(--ae-accent);
  background: rgba(139, 125, 255, 0.14);
  color: var(--ae-text);
}

.leases-list {
  display: flex;
  flex-direction: column;
  gap: 5px;
}

.lease-row {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  padding: 7px 9px;
  border-radius: 8px;
  border: 1px solid var(--ae-border);
  background: var(--ae-surface-1, rgba(0, 0, 0, 0.2));
}

.lease-row__main {
  display: flex;
  flex-direction: column;
  gap: 3px;
  min-width: 0;
  flex: 1;
}

.lease-row__top {
  display: flex;
  align-items: center;
  gap: 6px;
  flex-wrap: wrap;
}

.lease-row__scopes {
  display: flex;
  align-items: center;
  gap: 4px;
  flex-wrap: wrap;
}

.lease-row__reason {
  font-size: 11px;
  color: var(--ae-rose, #fda4af);
}

.leases-audit-wrap {
  border-top: 1px solid var(--ae-border);
  padding-top: 7px;
  display: flex;
  flex-direction: column;
  gap: 6px;
}

.leases-audit-toggle {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  background: transparent;
  border: none;
  padding: 0;
  color: var(--ae-text);
  font-size: 11.5px;
  font-weight: 600;
  cursor: pointer;
}

.leases-audit-list {
  display: flex;
  flex-direction: column;
  gap: 4px;
  max-height: 170px;
  overflow-y: auto;
}

.leases-audit-row {
  display: flex;
  align-items: center;
  gap: 8px;
  font-size: 11px;
  padding: 4px 6px;
  border-radius: 6px;
  background: var(--ae-surface-1, rgba(0, 0, 0, 0.2));
}

.leases-audit-detail {
  flex: 1;
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
</style>
