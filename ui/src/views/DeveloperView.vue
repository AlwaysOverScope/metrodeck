<script setup lang="ts">
import { computed, onMounted, reactive, ref } from 'vue';
import { useRouter } from 'vue-router';
import { useAppStore } from '@/stores/app';
import { useSettingsStore } from '@/stores/settings';
import { APP_BUILD_TIME, APP_GIT_SHA, APP_VERSION, formatShortVersion } from '@/services/version';
import AeStatusBadge from '@/components/AeStatusBadge.vue';
import type {
  CompatibilityReconciliationResult,
  CompatibilitySelfTestReport,
  PolicyEffect,
} from '@/types/protocol';

const app = useAppStore();
const settings = useSettingsStore();
const router = useRouter();

const activeTab = ref<'compat' | 'policy' | 'runtime'>('compat');

// ============================================================================
// Tab 1: Compatibility & Breaking-Change Lab
// ============================================================================

const reconcilingCompat = ref(false);
const runningSelfTest = ref(false);
const simulatingCompat = ref(false);
const selfTestReport = ref<CompatibilitySelfTestReport | null>(null);
const simResult = ref<CompatibilityReconciliationResult | null>(null);

const info = computed(() => app.systemUpdateStatus?.version_info ?? null);

const simForm = reactive({
  target_daemon_version: '2.0.0',
  target_protocol_version: 1,
  removed_apis: [] as string[],
});

const supportedApisList = computed<string[]>(() => {
  if (app.daemonSupportedApis.length > 0) return app.daemonSupportedApis;
  return info.value?.supported_apis ?? [];
});

function toggleSimRemovedApi(apiName: string) {
  const idx = simForm.removed_apis.indexOf(apiName);
  if (idx >= 0) {
    simForm.removed_apis.splice(idx, 1);
  } else {
    simForm.removed_apis.push(apiName);
  }
}

async function handleRunSelfTest() {
  if (runningSelfTest.value) return;
  runningSelfTest.value = true;
  try {
    const res = await app.runCompatibilitySelfTest();
    selfTestReport.value = res.self_test;
    app.addToast(
      res.ok ? 'success' : 'danger',
      res.ok ? 'Compatibility self-test passed' : 'Compatibility self-test failed',
      `${res.self_test.scenarios.filter((s) => s.passed).length}/${res.self_test.scenarios.length} scenarios (${res.self_test.duration_ms}ms)`
    );
  } catch (err) {
    app.addToast('danger', 'Self-test failed', String(err));
  } finally {
    runningSelfTest.value = false;
  }
}

async function handleRunSimulation() {
  if (simulatingCompat.value) return;
  simulatingCompat.value = true;
  try {
    const res = await app.simulateUpdateCompatibility({
      target_daemon_version: simForm.target_daemon_version.trim() || undefined,
      target_protocol_version: Number(simForm.target_protocol_version) || 1,
      removed_apis: [...simForm.removed_apis],
      apply: false,
      fetch_remote: true,
    });
    simResult.value = res.report;
  } catch (err) {
    app.addToast('danger', 'Simulation failed', String(err));
  } finally {
    simulatingCompat.value = false;
  }
}

function resetSimulation() {
  simForm.target_daemon_version = '2.0.0';
  simForm.target_protocol_version = info.value?.protocol_version ?? 1;
  simForm.removed_apis = [];
  simResult.value = null;
}

async function handleReconcileCompat() {
  if (reconcilingCompat.value) return;
  reconcilingCompat.value = true;
  try {
    await app.reconcileExtensions();
  } catch (err) {
    app.addToast('danger', 'Compatibility check failed', String(err));
  } finally {
    reconcilingCompat.value = false;
  }
}

function compatActionLabel(action: string, upgradedTo?: string | null): string {
  switch (action) {
    case 'kept':
      return 'Compatible';
    case 're_enabled':
      return 'Re-enabled';
    case 'would_upgrade':
      return `Will Auto-Update → v${upgradedTo ?? '?'}`;
    case 'upgraded':
      return `Auto-Updated → v${upgradedTo ?? '?'}`;
    case 'would_disable':
      return 'Will Auto-Disable';
    case 'disabled':
      return 'Auto-Disabled';
    case 'already_disabled':
      return 'Disabled (Incompatible)';
    default:
      return action;
  }
}

function compatActionPillClass(action: string): string {
  if (action === 'kept' || action === 're_enabled') return 'ae-pill--success';
  if (action === 'would_upgrade' || action === 'upgraded') return 'ae-pill--warning';
  return 'ae-pill--danger';
}

// ============================================================================
// Tab 2: Policy Prover Simulator & Event Audit Log
// ============================================================================

const simSubject = ref('entity:agy-worker');
const simCapability = ref('github.list_repos');

function matchPattern(pattern: string, value: string): boolean {
  if (pattern === '*') return true;
  if (pattern.endsWith('*')) return value.startsWith(pattern.slice(0, -1));
  return pattern === value;
}

const simulatedDecision = computed(() => {
  const subj = simSubject.value.trim();
  const cap = simCapability.value.trim();
  const matching = app.permissions.filter(
    (r) => matchPattern(r.subject, subj) && matchPattern(r.capability, cap)
  );
  const deny = matching.find((r) => r.effect === 'deny');
  if (deny) return { effect: 'deny' as PolicyEffect, ruleId: deny.id, reason: deny.reason };
  const reqAppr = matching.find((r) => r.effect === 'require_approval');
  if (reqAppr) {
    return {
      effect: 'require_approval' as PolicyEffect,
      ruleId: reqAppr.id,
      reason: reqAppr.reason,
    };
  }
  const allow = matching.find((r) => r.effect === 'allow');
  if (allow) return { effect: 'allow' as PolicyEffect, ruleId: allow.id, reason: allow.reason };

  const tool = app.tools.find((t) => t.name === cap);
  if (tool && tool.enabled && tool.default_effect !== 'deny') {
    return {
      effect: tool.default_effect,
      ruleId: `tool:${tool.name}`,
      reason: `Matched enabled extension action (${tool.default_effect})`,
    };
  }
  return {
    effect: 'deny' as PolicyEffect,
    ruleId: 'implicit-baseline',
    reason: 'Least-permissible default: no matching allow rule.',
  };
});

// ============================================================================
// Tab 3: Runtime, Sync & Release CLI Helpers
// ============================================================================

const RELEASE_COMMANDS = [
  { label: 'Cut Patch Release', cmd: './scripts/bump-version.sh patch --tag' },
  { label: 'Cut Minor Release', cmd: './scripts/bump-version.sh minor --tag' },
  { label: 'Check Daemon Updates (CLI)', cmd: 'metrodeck update --check' },
  { label: 'Atomic Homelab Deploy', cmd: 'bash scripts/safe-deploy-homelab.sh' },
];

function copyText(text: string) {
  void navigator.clipboard?.writeText(text);
  app.addToast('info', 'Copied to clipboard', text);
}

function exitDeveloperMode() {
  settings.setDeveloperMode(false);
  void router.push('/updates');
}

onMounted(() => {
  void app.refreshUpdateStatus(true);
  void app.getUpdateCompatibility().catch(() => {});
});
</script>

<template>
  <div class="dev-view">
    <header class="ae-page-header dev-header">
      <div>
        <div class="dev-title-row">
          <h1 class="ae-page-title">Developer Tools</h1>
          <span class="ae-pill ae-pill--warning mono">DEV MODE</span>
        </div>
        <p class="ae-page-subtitle">
          Internal compatibility testing, policy prover diagnostics, sync controls, and release tooling.
        </p>
      </div>

      <div class="dev-header__actions">
        <div class="ae-segmented">
          <button
            type="button"
            class="ae-segmented__btn"
            :class="{ 'ae-segmented__btn--active': activeTab === 'compat' }"
            @click="activeTab = 'compat'"
          >
            Compatibility Lab
          </button>
          <button
            type="button"
            class="ae-segmented__btn"
            :class="{ 'ae-segmented__btn--active': activeTab === 'policy' }"
            @click="activeTab = 'policy'"
          >
            Policy &amp; Events
          </button>
          <button
            type="button"
            class="ae-segmented__btn"
            :class="{ 'ae-segmented__btn--active': activeTab === 'runtime' }"
            @click="activeTab = 'runtime'"
          >
            Sync &amp; Release
          </button>
        </div>

        <button
          type="button"
          class="ae-btn ae-btn--ghost ae-btn--sm"
          @click="exitDeveloperMode"
        >
          Disable Dev Mode
        </button>
      </div>
    </header>

    <!-- ================================================================== -->
    <!-- TAB 1: COMPATIBILITY & BREAKING-CHANGE LAB                          -->
    <!-- ================================================================== -->
    <template v-if="activeTab === 'compat'">
      <section class="ae-card dev-card">
        <div class="card-head">
          <div>
            <h2 class="card-title">Compatibility &amp; Breaking-Change Test Lab</h2>
            <p class="muted" style="font-size: 12px; margin: 3px 0 0">
              Verify that breaking daemon updates auto-upgrade extensions with compatible releases
              and auto-disable any tool or extension that lacks one.
            </p>
          </div>
          <div style="display: flex; gap: 8px; flex-wrap: wrap">
            <button
              type="button"
              class="ae-btn ae-btn--ghost ae-btn--sm"
              :disabled="reconcilingCompat"
              @click="handleReconcileCompat"
            >
              {{ reconcilingCompat ? 'Enforcing…' : 'Enforce Now' }}
            </button>
            <button
              type="button"
              class="ae-btn ae-btn--primary ae-btn--sm"
              :disabled="runningSelfTest"
              @click="handleRunSelfTest"
            >
              {{ runningSelfTest ? 'Running Self-Test…' : 'Run Isolated Self-Test' }}
            </button>
          </div>
        </div>

        <!-- Isolated Self-Test Results -->
        <div v-if="selfTestReport" class="selftest-box">
          <div class="selftest-head">
            <span
              class="ae-pill mono"
              :class="selfTestReport.ok ? 'ae-pill--success' : 'ae-pill--danger'"
            >
              {{ selfTestReport.ok ? 'ALL 5 SCENARIOS PASSED' : 'SELF-TEST FAILED' }}
            </span>
            <span class="muted mono" style="font-size: 11px">
              Simulated daemon v{{ selfTestReport.simulated_target.daemon_version }} (proto v{{
                selfTestReport.simulated_target.protocol_version
              }}) · {{ selfTestReport.duration_ms }}ms · zero live DB mutations
            </span>
          </div>
          <div class="selftest-list">
            <div v-for="sc in selfTestReport.scenarios" :key="sc.id" class="selftest-row">
              <span
                class="ae-pill mono"
                :class="sc.passed ? 'ae-pill--success' : 'ae-pill--danger'"
              >
                {{ sc.passed ? 'PASS' : 'FAIL' }}
              </span>
              <div class="selftest-copy">
                <div class="selftest-title">{{ sc.title }}</div>
                <div class="muted mono" style="font-size: 11px">Result: {{ sc.actual }}</div>
              </div>
            </div>
          </div>
        </div>

        <!-- Dry-Run Breaking Update Simulator -->
        <div class="sim-box">
          <div class="overline" style="margin-bottom: 6px">
            Dry-Run Breaking Update Simulator (Installed Extensions &amp; Tools)
          </div>
          <div class="sim-controls">
            <div class="ae-field">
              <label class="ae-label">Simulated Target Daemon Version</label>
              <input
                v-model="simForm.target_daemon_version"
                type="text"
                class="ae-input mono"
                placeholder="2.0.0"
              />
            </div>
            <div class="ae-field">
              <label class="ae-label">Simulated Protocol Version</label>
              <input
                v-model.number="simForm.target_protocol_version"
                type="number"
                min="1"
                class="ae-input mono"
              />
            </div>
            <div class="sim-btn-group">
              <button
                type="button"
                class="ae-btn ae-btn--primary ae-btn--sm"
                :disabled="simulatingCompat"
                @click="handleRunSimulation"
              >
                {{ simulatingCompat ? 'Simulating…' : 'Simulate Update (Dry-Run)' }}
              </button>
              <button
                type="button"
                class="ae-btn ae-btn--ghost ae-btn--sm"
                @click="resetSimulation"
              >
                Reset
              </button>
            </div>
          </div>

          <div v-if="supportedApisList.length > 0" class="sim-apis-block">
            <div class="muted" style="font-size: 11.5px; margin-bottom: 6px">
              Click any daemon API below to simulate removing it in the target release
              <span v-if="simForm.removed_apis.length > 0" class="mono" style="color: #fb7185">
                ({{ simForm.removed_apis.length }} removed)
              </span>
            </div>
            <div class="sim-apis-grid">
              <button
                v-for="apiName in supportedApisList"
                :key="apiName"
                type="button"
                class="api-toggle mono"
                :class="{ 'api-toggle--removed': simForm.removed_apis.includes(apiName) }"
                @click="toggleSimRemovedApi(apiName)"
              >
                {{ simForm.removed_apis.includes(apiName) ? '× ' : '' }}{{ apiName }}
              </button>
            </div>
          </div>

          <div v-if="simResult" class="sim-results">
            <div class="sim-summary mono">
              <span>
                Target: v{{ simResult.target.daemon_version }} (proto v{{
                  simResult.target.protocol_version
                }})
              </span>
              <span class="ok-text">{{ simResult.summary.compatible_count }} compatible</span>
              <span class="warn-text">{{ simResult.summary.auto_upgraded_count }} auto-update</span>
              <span style="color: #fb7185">{{ simResult.summary.auto_disabled_count }} auto-disable</span>
            </div>

            <div class="sim-rows">
              <div v-for="item in simResult.extensions" :key="`ext-${item.id}`" class="sim-row">
                <div class="sim-row__head">
                  <span class="item-name">{{ item.name }}</span>
                  <span class="muted mono" style="font-size: 11px">
                    {{ item.id }} · v{{ item.current_version }}
                  </span>
                  <span class="ae-pill mono" :class="compatActionPillClass(item.action_taken)">
                    {{ compatActionLabel(item.action_taken, item.upgraded_to) }}
                  </span>
                </div>
                <div v-if="item.report.reasons.length > 0" class="compat-reason mono">
                  {{ item.report.reasons.join('; ') }}
                </div>
              </div>

              <div v-for="tool in simResult.tools" :key="`tool-${tool.name}`" class="sim-row">
                <div class="sim-row__head">
                  <span class="item-name">{{ tool.name }}</span>
                  <span class="muted mono" style="font-size: 11px">
                    tool · {{ tool.provider_id }} · v{{ tool.version }}
                  </span>
                  <span class="ae-pill mono" :class="compatActionPillClass(tool.action_taken)">
                    {{ compatActionLabel(tool.action_taken) }}
                  </span>
                </div>
                <div v-if="tool.report.reasons.length > 0" class="compat-reason mono">
                  {{ tool.report.reasons.join('; ') }}
                </div>
              </div>
            </div>
          </div>
        </div>
      </section>

      <!-- Declared API Usage Matrix -->
      <section class="ae-card dev-card">
        <div class="card-head">
          <h2 class="card-title">Declared Extension API Surface ({{ app.extensions.length }})</h2>
          <span class="muted mono" style="font-size: 11px">
            {{ supportedApisList.length }} daemon APIs advertised
          </span>
        </div>
        <div class="api-matrix">
          <div v-for="ext in app.extensions" :key="ext.id" class="api-matrix-row">
            <div class="api-matrix-head">
              <span class="item-name">{{ ext.name }}</span>
              <span class="muted mono" style="font-size: 11px">{{ ext.id }} · v{{ ext.version }}</span>
              <span
                class="ae-pill mono"
                :class="
                  ext.compatibility_report?.compatible === false || ext.auto_disabled_reason
                    ? 'ae-pill--danger'
                    : 'ae-pill--success'
                "
              >
                {{
                  ext.compatibility_report?.compatible === false || ext.auto_disabled_reason
                    ? 'Incompatible'
                    : 'Compatible'
                }}
              </span>
            </div>
            <div class="api-chips mono">
              <span
                v-for="apiName in ext.compatibility?.uses_apis ?? []"
                :key="apiName"
                class="api-chip"
                :class="{
                  'api-chip--missing': ext.compatibility_report?.missing_apis?.includes(apiName),
                }"
              >
                {{ apiName }}
              </span>
              <span v-if="ext.compatibility?.min_daemon_version" class="api-chip api-chip--bound">
                daemon &gt;= v{{ ext.compatibility.min_daemon_version }}
              </span>
              <span v-if="ext.compatibility?.max_daemon_version" class="api-chip api-chip--bound">
                daemon &lt;= v{{ ext.compatibility.max_daemon_version }}
              </span>
              <span class="api-chip api-chip--bound">
                proto v{{ ext.compatibility?.protocol_version ?? 1 }}
              </span>
            </div>
          </div>
        </div>
      </section>
    </template>

    <!-- ================================================================== -->
    <!-- TAB 2: POLICY PROVER SIMULATOR & LIVE EVENT LOG                     -->
    <!-- ================================================================== -->
    <template v-else-if="activeTab === 'policy'">
      <section class="ae-card dev-card">
        <div class="card-head">
          <h2 class="card-title">Policy Prover Simulator</h2>
          <span class="muted mono" style="font-size: 11px">
            {{ app.permissions.length }} rules · {{ app.tools.length }} tools
          </span>
        </div>
        <div class="policy-sim-row">
          <div class="ae-field" style="flex: 1; min-width: 180px">
            <label class="ae-label">Test Subject</label>
            <input v-model="simSubject" type="text" class="ae-input mono" />
          </div>
          <div class="ae-field" style="flex: 1; min-width: 180px">
            <label class="ae-label">Test Capability</label>
            <input v-model="simCapability" type="text" class="ae-input mono" />
          </div>
          <div class="policy-sim-result">
            <AeStatusBadge :value="simulatedDecision.effect" variant="policy" />
            <div class="mono muted" style="font-size: 11px; margin-top: 5px">
              {{ simulatedDecision.ruleId }} — {{ simulatedDecision.reason }}
            </div>
          </div>
        </div>
      </section>

      <section class="ae-card dev-card">
        <div class="card-head">
          <h2 class="card-title">Daemon Event Stream Log</h2>
          <span class="muted mono" style="font-size: 11px">
            {{ app.eventLog.length }} cached events · seq #{{ app.lastSeenSeq }}
          </span>
        </div>
        <div class="audit-list mono">
          <div v-if="app.eventLog.length === 0" class="muted">No events cached yet.</div>
          <details v-for="ev in app.eventLog.slice(0, 40)" :key="ev.seq" class="audit-item">
            <summary class="audit-summary">
              <span style="color: var(--ae-accent-primary); font-weight: 600">#{{ ev.seq }}</span>
              <span>{{ ev.event_type }}</span>
              <span class="muted" style="margin-left: auto">
                {{ new Date(ev.created_at).toLocaleTimeString() }}
              </span>
            </summary>
            <pre class="audit-pre">{{ JSON.stringify(ev.payload, null, 2) }}</pre>
          </details>
        </div>
      </section>
    </template>

    <!-- ================================================================== -->
    <!-- TAB 3: SYNC, RUNTIME DIAGNOSTICS & RELEASE CLI                      -->
    <!-- ================================================================== -->
    <template v-else>
      <div class="dev-grid-2">
        <section class="ae-card dev-card">
          <div class="card-head">
            <h2 class="card-title">Sync &amp; Connection Controls</h2>
            <span
              class="ae-pill mono"
              :class="settings.simulatedOffline ? 'ae-pill--warning' : 'ae-pill--success'"
            >
              {{ settings.simulatedOffline ? 'SIMULATED OFFLINE' : app.syncState }}
            </span>
          </div>

          <dl class="kv-list mono">
            <div>
              <dt>Server URL</dt>
              <dd>{{ settings.serverUrl }}</dd>
            </div>
            <div>
              <dt>Client ID</dt>
              <dd>{{ settings.clientId }}</dd>
            </div>
            <div>
              <dt>UI Build</dt>
              <dd>{{ formatShortVersion(APP_VERSION) }} · {{ APP_GIT_SHA }} ({{ APP_BUILD_TIME }})</dd>
            </div>
            <div>
              <dt>Daemon Build</dt>
              <dd>
                {{ formatShortVersion(info?.version) }} · {{ info?.git_sha ?? '—' }} (proto v{{
                  info?.protocol_version ?? 1
                }})
              </dd>
            </div>
            <div>
              <dt>Outbox / Seq</dt>
              <dd>{{ app.outbox.length }} queued · seq #{{ app.lastSeenSeq }}</dd>
            </div>
            <div v-if="info?.schema_versions">
              <dt>Data Schemas</dt>
              <dd>
                SQLite v{{ info.schema_versions.sqlite_schema_version }} · Portable v{{
                  info.schema_versions.portable_tree_schema_version
                }}
                · Bundle v{{ info.schema_versions.sync_bundle_schema_version }} · Vault v{{
                  info.schema_versions.vault_archive_version
                }}
              </dd>
            </div>
          </dl>

          <div style="display: flex; gap: 8px; flex-wrap: wrap; margin-top: 8px">
            <button
              type="button"
              class="ae-btn ae-btn--sm"
              :class="settings.simulatedOffline ? 'ae-btn--primary' : 'ae-btn--ghost'"
              @click="settings.toggleSimulatedOffline()"
            >
              {{ settings.simulatedOffline ? 'Disable Offline Simulation' : 'Simulate Offline Mode' }}
            </button>
            <button
              type="button"
              class="ae-btn ae-btn--ghost ae-btn--sm"
              @click="app.forceReconnect()"
            >
              Force Reconnect
            </button>
            <button
              type="button"
              class="ae-btn ae-btn--ghost ae-btn--sm"
              @click="app.syncNow()"
            >
              Sync Now
            </button>
          </div>
        </section>

        <section class="ae-card dev-card">
          <div class="card-head">
            <h2 class="card-title">Release &amp; Deploy CLI Helpers</h2>
          </div>
          <div style="display: flex; flex-direction: column; gap: 10px">
            <div v-for="item in RELEASE_COMMANDS" :key="item.cmd">
              <div class="overline">{{ item.label }}</div>
              <div class="cmd-row mono">
                <code>{{ item.cmd }}</code>
                <button
                  type="button"
                  class="ae-btn ae-btn--ghost ae-btn--sm"
                  @click="copyText(item.cmd)"
                >
                  Copy
                </button>
              </div>
            </div>
          </div>
        </section>
      </div>

      <section v-if="info?.pqc_status" class="ae-card dev-card">
        <div class="card-head">
          <h2 class="card-title">Post-Quantum Cryptography Posture</h2>
          <span
            class="ae-pill mono"
            :class="info.pqc_status.tls_outbound_pqc_active ? 'ae-pill--success' : 'ae-pill--warning'"
          >
            {{
              info.pqc_status.tls_outbound_pqc_active
                ? 'HYBRID PQ TLS 1.3 ACTIVE'
                : 'CLASSICAL TLS FALLBACK'
            }}
          </span>
        </div>

        <dl class="kv-list mono">
          <div>
            <dt>TLS Key Exchange</dt>
            <dd>{{ info.pqc_status.tls_kx_groups.join(' → ') }}</dd>
          </div>
          <div>
            <dt>Daemon Native TLS</dt>
            <dd>
              {{
                info.pqc_status.daemon_tls_enabled
                  ? 'Enabled (TLS 1.3 X25519MLKEM768)'
                  : 'Reverse-proxy / loopback mode (set --tls-cert & --tls-key to terminate natively)'
              }}
            </dd>
          </div>
          <div>
            <dt>Vault At-Rest</dt>
            <dd>{{ info.pqc_status.vault_at_rest }}</dd>
          </div>
          <div>
            <dt>Vault Asymmetric KEM</dt>
            <dd>{{ info.pqc_status.vault_asymmetric_kem }}</dd>
          </div>
          <div>
            <dt>OIDC Verifier</dt>
            <dd>{{ info.pqc_status.oidc_supported_algs.join(', ') }}</dd>
          </div>
          <div>
            <dt>Release Signing</dt>
            <dd>
              {{ info.pqc_status.release_signing }}
              ({{
                info.pqc_status.release_signing_key_configured
                  ? info.pqc_status.release_signature_required
                    ? 'key pinned · required'
                    : 'key pinned · optional'
                  : 'no verifying key pinned'
              }})
            </dd>
          </div>
          <div>
            <dt>Native SSH KEX</dt>
            <dd>{{ info.pqc_status.ssh_kex_preferred }} (NIST FIPS 203)</dd>
          </div>
        </dl>
      </section>
    </template>
  </div>
</template>

<style scoped>
.dev-view {
  display: flex;
  flex-direction: column;
  gap: 18px;
  max-width: 1060px;
  width: 100%;
  margin: 0 auto;
}

.dev-header {
  align-items: flex-start;
  flex-wrap: wrap;
  gap: 12px;
}

.dev-title-row {
  display: flex;
  align-items: center;
  gap: 10px;
  flex-wrap: wrap;
}

.dev-header__actions {
  display: flex;
  align-items: center;
  gap: 10px;
  flex-wrap: wrap;
}

.dev-card {
  display: flex;
  flex-direction: column;
  gap: 14px;
}

.dev-grid-2 {
  display: grid;
  grid-template-columns: repeat(2, minmax(0, 1fr));
  gap: 16px;
}

.card-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
  flex-wrap: wrap;
}

.card-title {
  margin: 0;
  font-size: 14.5px;
  font-weight: 600;
}

.selftest-box {
  display: flex;
  flex-direction: column;
  gap: 10px;
  padding: 10px 12px;
  border-radius: 8px;
  background: var(--ae-bg-sunken);
  border: 1px solid var(--ae-border-subtle);
}

.selftest-head {
  display: flex;
  align-items: center;
  gap: 10px;
  flex-wrap: wrap;
}

.selftest-list {
  display: flex;
  flex-direction: column;
  gap: 7px;
}

.selftest-row {
  display: flex;
  align-items: flex-start;
  gap: 10px;
}

.selftest-copy {
  display: flex;
  flex-direction: column;
  gap: 2px;
  min-width: 0;
}

.selftest-title {
  font-size: 12.5px;
  font-weight: 550;
}

.sim-box {
  display: flex;
  flex-direction: column;
  gap: 10px;
  padding-top: 10px;
  border-top: 1px solid var(--ae-border-subtle);
}

.sim-controls {
  display: grid;
  grid-template-columns: repeat(2, minmax(0, 1fr)) auto;
  gap: 10px;
  align-items: end;
}

.sim-btn-group {
  display: flex;
  gap: 8px;
  align-items: center;
}

.sim-apis-block {
  display: flex;
  flex-direction: column;
}

.sim-apis-grid {
  display: flex;
  flex-wrap: wrap;
  gap: 5px;
}

.api-toggle {
  padding: 3px 8px;
  border-radius: 5px;
  font-size: 10.5px;
  cursor: pointer;
  border: 1px solid var(--ae-border-subtle);
  background: var(--ae-bg-sunken);
  color: var(--ae-text-secondary);
  transition: border-color 0.12s, background 0.12s, color 0.12s;
}

.api-toggle:hover {
  border-color: var(--ae-border);
}

.api-toggle--removed {
  border-color: rgba(244, 63, 94, 0.5);
  background: rgba(244, 63, 94, 0.15);
  color: #fda4af;
  text-decoration: line-through;
}

.sim-results {
  display: flex;
  flex-direction: column;
  gap: 8px;
  padding: 10px 12px;
  border-radius: 8px;
  background: var(--ae-bg-sunken);
  border: 1px solid var(--ae-border-subtle);
}

.sim-summary {
  display: flex;
  gap: 14px;
  flex-wrap: wrap;
  font-size: 11.5px;
  padding-bottom: 6px;
  border-bottom: 1px solid var(--ae-border-subtle);
}

.sim-rows {
  display: flex;
  flex-direction: column;
  gap: 6px;
}

.sim-row {
  display: flex;
  flex-direction: column;
  gap: 4px;
}

.sim-row__head {
  display: flex;
  align-items: center;
  gap: 8px;
  flex-wrap: wrap;
}

.item-name {
  font-size: 13px;
  font-weight: 550;
  color: var(--ae-text-primary);
}

.compat-reason {
  font-size: 11px;
  color: #fb7185;
  padding: 4px 8px;
  border-radius: 5px;
  background: rgba(244, 63, 94, 0.09);
  border: 1px solid rgba(244, 63, 94, 0.24);
}

.api-matrix {
  display: flex;
  flex-direction: column;
  gap: 8px;
}

.api-matrix-row {
  display: flex;
  flex-direction: column;
  gap: 6px;
  padding: 9px 11px;
  border-radius: 8px;
  border: 1px solid var(--ae-border-subtle);
  background: var(--ae-bg-sunken);
}

.api-matrix-head {
  display: flex;
  align-items: center;
  gap: 8px;
  flex-wrap: wrap;
}

.api-chips {
  display: flex;
  flex-wrap: wrap;
  gap: 5px;
  font-size: 10.5px;
}

.api-chip {
  padding: 1px 6px;
  border-radius: 4px;
  background: var(--ae-bg-elevated, rgba(148, 163, 184, 0.1));
  border: 1px solid var(--ae-border-subtle);
  color: var(--ae-text-secondary);
}

.api-chip--bound {
  color: var(--ae-text-muted);
}

.api-chip--missing {
  border-color: rgba(244, 63, 94, 0.45);
  background: rgba(244, 63, 94, 0.14);
  color: #fda4af;
}

.policy-sim-row {
  display: flex;
  gap: 12px;
  flex-wrap: wrap;
  align-items: flex-end;
}

.policy-sim-result {
  flex: 1;
  min-width: 220px;
  padding: 10px 12px;
  border-radius: 8px;
  background: var(--ae-bg-sunken);
  border: 1px solid var(--ae-border-subtle);
}

.audit-list {
  display: flex;
  flex-direction: column;
  gap: 6px;
  max-height: 420px;
  overflow: auto;
  font-size: 11.5px;
}

.audit-item {
  padding: 6px 10px;
  border-radius: 6px;
  background: var(--ae-bg-sunken);
  border: 1px solid var(--ae-border-subtle);
}

.audit-summary {
  display: flex;
  align-items: center;
  gap: 8px;
  cursor: pointer;
}

.audit-pre {
  margin: 8px 0 0;
  padding: 8px;
  border-radius: 5px;
  background: rgba(0, 0, 0, 0.3);
  overflow: auto;
  font-size: 11px;
}

.kv-list {
  margin: 0;
  display: flex;
  flex-direction: column;
  gap: 7px;
  font-size: 12px;
}

.kv-list > div {
  display: flex;
  justify-content: space-between;
  gap: 12px;
}

.kv-list dt {
  color: var(--ae-text-muted);
  flex-shrink: 0;
}

.kv-list dd {
  margin: 0;
  text-align: right;
  word-break: break-all;
}

.cmd-row {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  margin-top: 5px;
  padding: 6px 10px;
  border-radius: 6px;
  background: var(--ae-bg-sunken);
  border: 1px solid var(--ae-border-subtle);
  font-size: 11.5px;
}

.ok-text {
  color: #34d399;
}

.warn-text {
  color: #fbbf24;
}

@media (max-width: 820px) {
  .dev-grid-2,
  .sim-controls {
    grid-template-columns: 1fr;
  }
}
</style>
