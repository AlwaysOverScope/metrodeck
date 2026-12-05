<script setup lang="ts">
import { computed, onMounted, onUnmounted, reactive, ref, watch } from 'vue';
import { useAppStore } from '@/stores/app';
import { useSettingsStore } from '@/stores/settings';
import { APP_BUILD_TIME, APP_GIT_SHA, APP_VERSION, formatShortVersion } from '@/services/version';
import { isTauriRuntime, restartDesktopApp, restartLocalDaemon } from '@/services/tauriBridge';
import { isAndroidNativeApp, openAuthBrowser } from '@/services/androidBridge';
import { isLocalhostUrl } from '@/services/endpointRace';
import AeMarkdown from '@/components/AeMarkdown.vue';
import type {
  CompatibilityReconciliationResult,
  CompatibilitySelfTestReport,
  UpdateChannel,
} from '@/types/protocol';

const app = useAppStore();
const settings = useSettingsStore();
const isAndroid = isAndroidNativeApp();
const inTauri = isTauriRuntime() && !isAndroid;

function openReleaseNotes(url?: string | null, ev?: Event) {
  if (!url) return;
  if (isAndroid) {
    ev?.preventDefault();
    openAuthBrowser(url);
  }
}

const savingConfig = ref(false);
const applyingUpdate = ref(false);
const rollingBack = ref(false);
const restarting = ref(false);
const upgradingToolId = ref<string | null>(null);
const upgradingAllTools = ref(false);
const reconcilingCompat = ref(false);
const runningSelfTest = ref(false);
const simulatingCompat = ref(false);
const compatReport = ref<CompatibilityReconciliationResult | null>(null);
const selfTestReport = ref<CompatibilitySelfTestReport | null>(null);
const simResult = ref<CompatibilityReconciliationResult | null>(null);
const rebuildDashboard = ref(true);
const autoRestartAfterUpdate = ref(false);

const simForm = reactive({
  target_daemon_version: '2.0.0',
  target_protocol_version: 1,
  removed_apis: [] as string[],
});

const supportedApisList = computed<string[]>(() => {
  if (app.daemonSupportedApis.length > 0) return app.daemonSupportedApis;
  return info.value?.supported_apis ?? [];
});

async function refreshCompatibilityReport() {
  try {
    const res = await app.getUpdateCompatibility();
    compatReport.value = res.report;
  } catch {
    // older daemons may not expose compatibility endpoint yet
  }
}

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
    const res = await app.reconcileExtensions();
    compatReport.value = res.report;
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

async function handleUpgradeTool(id: string) {
  if (upgradingToolId.value) return;
  upgradingToolId.value = id;
  try {
    await app.upgradeExtension(id);
  } catch (err) {
    app.addToast('danger', 'Tool update failed', String(err));
  } finally {
    upgradingToolId.value = null;
  }
}

async function handleUpgradeAllTools() {
  if (upgradingAllTools.value) return;
  upgradingAllTools.value = true;
  try {
    await app.upgradeAllExtensions();
  } catch (err) {
    app.addToast('danger', 'Could not update tools', String(err));
  } finally {
    upgradingAllTools.value = false;
  }
}

const configForm = reactive({
  channel: 'git' as UpdateChannel | string,
  auto_check: true,
  auto_apply: false,
  release_repo: 'AlwaysOverScope/metrodeck',
  dashboard_repo: 'AlwaysOverScope/metrodeck',
  custom_manifest_url: '',
});

const status = computed(() => app.systemUpdateStatus);
const info = computed(() => status.value?.version_info ?? null);
const check = computed(() => status.value?.last_check ?? null);
const job = computed(() => status.value?.job ?? null);
const backups = computed(() => status.value?.rollback_backups ?? []);

const jobInProgress = computed(() =>
  ['checking', 'downloading', 'pulling', 'building', 'installing'].includes(job.value?.state ?? '')
);

const isGitChannel = computed(() => configForm.channel === 'git');

function syncConfigForm() {
  const cfg = status.value?.config;
  if (!cfg) return;
  configForm.channel = cfg.channel;
  configForm.auto_check = cfg.auto_check;
  configForm.auto_apply = cfg.auto_apply;
  configForm.release_repo = cfg.release_repo;
  configForm.dashboard_repo = cfg.dashboard_repo;
  configForm.custom_manifest_url = cfg.custom_manifest_url ?? '';
}

watch(
  () => status.value?.config,
  () => syncConfigForm(),
  { immediate: true }
);

let pollTimer: ReturnType<typeof setInterval> | null = null;

function ensurePolling() {
  if (jobInProgress.value && !pollTimer) {
    pollTimer = setInterval(() => {
      void app.refreshUpdateStatus(true);
    }, 1200);
  } else if (!jobInProgress.value && pollTimer) {
    clearInterval(pollTimer);
    pollTimer = null;
  }
}

watch(jobInProgress, () => ensurePolling(), { immediate: true });

onMounted(async () => {
  await app.refreshUpdateStatus(true);
  syncConfigForm();
  ensurePolling();
  void refreshCompatibilityReport();
});

onUnmounted(() => {
  if (pollTimer) {
    clearInterval(pollTimer);
    pollTimer = null;
  }
});

async function handleCheckNow() {
  await app.checkForUpdates(false);
  void refreshCompatibilityReport();
}

async function handleSaveConfig() {
  savingConfig.value = true;
  try {
    await app.saveUpdateConfig({
      channel: configForm.channel,
      auto_check: configForm.auto_check,
      auto_apply: configForm.auto_apply,
      release_repo: configForm.release_repo.trim(),
      dashboard_repo: configForm.dashboard_repo.trim(),
      custom_manifest_url: configForm.custom_manifest_url.trim(),
    });
  } catch (err) {
    app.addToast('danger', 'Failed to save update config', String(err));
  } finally {
    savingConfig.value = false;
  }
}

async function handleApplyUpdate() {
  applyingUpdate.value = true;
  try {
    await app.applySystemUpdate({
      strategy: configForm.channel === 'git' ? 'git' : 'auto',
      rebuild_dashboard: isGitChannel.value && rebuildDashboard.value,
      auto_restart: autoRestartAfterUpdate.value,
    });
    ensurePolling();
  } catch (err) {
    app.addToast('danger', 'Could not start update', String(err));
  } finally {
    applyingUpdate.value = false;
  }
}

async function handleRollback() {
  rollingBack.value = true;
  try {
    await app.rollbackSystemUpdate();
  } catch (err) {
    app.addToast('danger', 'Rollback failed', String(err));
  } finally {
    rollingBack.value = false;
  }
}

async function waitForDaemonReady(prevInstanceId?: string, maxWaitMs = 15_000): Promise<boolean> {
  const deadline = Date.now() + maxWaitMs;
  await new Promise((r) => setTimeout(r, 1100));
  while (Date.now() < deadline) {
    const res = await app.checkDaemonHealth().catch(() => ({ ok: false, latencyMs: 0 }));
    if (res.ok) {
      const nextId = (res as { health?: { instance_id?: string } }).health?.instance_id;
      if (!prevInstanceId || !nextId || nextId !== prevInstanceId || Date.now() > deadline - 4000) {
        return true;
      }
    }
    await new Promise((r) => setTimeout(r, 500));
  }
  return false;
}

async function handleRestartDaemon() {
  if (restarting.value) return;
  restarting.value = true;
  const prevInstanceId = (info.value as { instance_id?: string } | null)?.instance_id;
  const targetingLocal = isLocalhostUrl(settings.serverUrl);
  try {
    if (inTauri && targetingLocal) {
      const st = await restartLocalDaemon();
      if (!st?.running) {
        await app.restartSystemDaemon();
      }
    } else {
      await app.restartSystemDaemon();
    }

    await waitForDaemonReady(prevInstanceId, 15_000);
    await app.forceReconnect().catch(() => {});
    await app.refreshUpdateStatus(true).catch(() => {});

    // Relaunch Desktop app (or reload Web/Android UI) so the frontend activates cleanly too
    if (inTauri) {
      await restartDesktopApp();
    } else if (typeof window !== 'undefined') {
      window.location.reload();
    }
  } catch (err) {
    app.addToast('danger', 'Daemon restart failed', String(err));
    restarting.value = false;
  }
}

function formatUptime(secs?: number): string {
  if (secs === undefined || secs === null) return '—';
  if (secs < 60) return `${secs}s`;
  const mins = Math.floor(secs / 60);
  if (mins < 60) return `${mins}m ${secs % 60}s`;
  const hrs = Math.floor(mins / 60);
  if (hrs < 24) return `${hrs}h ${mins % 60}m`;
  const days = Math.floor(hrs / 24);
  return `${days}d ${hrs % 24}h`;
}

function formatDate(iso?: string | null): string {
  if (!iso) return '—';
  try {
    return new Date(iso).toLocaleString([], {
      month: 'short',
      day: 'numeric',
      year: 'numeric',
      hour: '2-digit',
      minute: '2-digit',
    });
  } catch {
    return iso;
  }
}

function copyText(text: string) {
  void navigator.clipboard?.writeText(text);
  app.addToast('info', 'Copied to clipboard', text);
}
</script>

<template>
  <div class="updates-view">
    <header class="ae-page-header">
      <div class="header-title-group">
        <h1 class="ae-page-title">Versioning &amp; Updates</h1>
        <span class="ae-pill ae-pill--muted mono">
          {{ formatShortVersion(info?.version ?? APP_VERSION) }}
        </span>
        <span v-if="status?.config.channel" class="ae-pill ae-pill--info mono">
          channel: {{ status.config.channel }}
        </span>
      </div>
      <div class="header-actions">
        <button
          type="button"
          class="ae-btn ae-btn--ghost"
          :disabled="app.checkingUpdates"
          @click="handleCheckNow"
        >
          {{ app.checkingUpdates ? 'Checking…' : 'Check for Updates' }}
        </button>
      </div>
    </header>

    <!-- Hero Status Banner -->
    <section
      class="ae-card hero-card"
      :class="{
        'hero-card--restart': app.daemonRestartRequired,
        'hero-card--update': !app.daemonRestartRequired && app.updateAvailable,
        'hero-card--ok': !app.daemonRestartRequired && !app.updateAvailable,
      }"
    >
      <div class="hero-main">
        <div class="hero-copy">
          <div class="hero-eyebrow mono">
            <template v-if="app.daemonRestartRequired">RESTART REQUIRED</template>
            <template v-else-if="app.updateAvailable">UPDATE AVAILABLE</template>
            <template v-else>SYSTEM STATUS</template>
          </div>
          <h2 class="hero-title">
            <template v-if="app.daemonRestartRequired">
              Newer <code class="mono">metrodeck-daemon</code> build ready on disk
            </template>
            <template v-else-if="app.updateAvailable">
              {{ formatShortVersion(info?.version) }} →
              {{ formatShortVersion(check?.available_version ?? info?.version) }} available
            </template>
            <template v-else>
              MetroDeck {{ formatShortVersion(info?.version ?? APP_VERSION) }} is up to date
            </template>
          </h2>
          <p class="hero-sub">
            {{
              check?.status_message ??
              'Click "Check for Updates" to inspect GitHub releases, custom manifests, or your local git workspace.'
            }}
          </p>
          <div v-if="check?.checked_at" class="muted mono" style="font-size: 11px; margin-top: 6px">
            Last checked: {{ formatDate(check.checked_at) }} • source: {{ check.source }}
          </div>
        </div>

        <div class="hero-actions">
          <button
            v-if="app.daemonRestartRequired"
            type="button"
            class="ae-btn ae-btn--primary"
            :disabled="restarting"
            @click="handleRestartDaemon"
          >
            {{ restarting ? 'Restarting…' : 'Restart to Activate' }}
          </button>
          <button
            v-if="app.updateAvailable || jobInProgress"
            type="button"
            class="ae-btn"
            :class="!app.daemonRestartRequired ? 'ae-btn--primary' : ''"
            :disabled="applyingUpdate || jobInProgress"
            @click="handleApplyUpdate"
          >
            {{
              jobInProgress
                ? `Updating (${job?.state})…`
                : isGitChannel
                  ? 'Pull & Rebuild Daemon'
                  : 'Download & Install Update'
            }}
          </button>
          <a
            v-if="check?.release_url"
            :href="check.release_url"
            target="_blank"
            rel="noopener"
            class="ae-btn ae-btn--ghost"
            @click="openReleaseNotes(check.release_url, $event)"
          >
            Release Notes ↗
          </a>
        </div>
      </div>

      <!-- Optional build flags for git channel -->
      <div v-if="isGitChannel && (app.updateAvailable || jobInProgress)" class="hero-options">
        <label class="inline-check">
          <input v-model="rebuildDashboard" type="checkbox" />
          <span>Also rebuild UI (<code class="mono">ui/</code>)</span>
        </label>
        <label class="inline-check">
          <input v-model="autoRestartAfterUpdate" type="checkbox" />
          <span>Auto-restart daemon on completion</span>
        </label>
      </div>

      <!-- Incoming Commits or Release Notes -->
      <div v-if="check?.incoming_commits?.length" class="notes-panel">
        <div class="overline" style="margin-bottom: 6px">
          Incoming Commits ({{ check.incoming_commits.length }})
        </div>
        <div v-for="c in check.incoming_commits" :key="c.sha" class="commit-item mono">
          <span class="commit-sha">{{ c.sha }}</span>
          <span class="commit-subj">{{ c.subject }}</span>
          <span class="muted">{{ c.author }} · {{ c.date }}</span>
        </div>
      </div>
      <div v-else-if="check?.release_notes" class="notes-panel">
        <div class="overline" style="margin-bottom: 8px">Release Notes</div>
        <div class="notes-md">
          <AeMarkdown :text="check.release_notes" />
        </div>
      </div>
    </section>

    <!-- Live Update Job Output Console -->
    <section v-if="job && (job.state !== 'idle' || job.logs.length > 0)" class="ae-card job-card">
      <div class="card-head">
        <div style="display: flex; align-items: center; gap: 8px">
          <h3 class="card-title">Update Activity</h3>
          <span
            class="ae-pill mono"
            :class="
              job.state === 'completed'
                ? 'ae-pill--success'
                : job.state === 'failed'
                  ? 'ae-pill--danger'
                  : 'ae-pill--info'
            "
          >
            {{ job.state }}
          </span>
          <span v-if="job.strategy" class="muted mono" style="font-size: 11px">
            strategy: {{ job.strategy }}
          </span>
        </div>
        <span v-if="job.message" class="muted" style="font-size: 12px">{{ job.message }}</span>
      </div>
      <div v-if="job.error" class="job-error mono">{{ job.error }}</div>
      <pre v-if="job.logs.length" class="job-logs mono">{{ job.logs.join('\n') }}</pre>
    </section>

    <!-- Component Version Matrix -->
    <section class="version-grid">
      <!-- Core Daemon -->
      <article class="ae-card ver-card">
        <div class="card-head">
          <h3 class="card-title">Core Daemon</h3>
          <span class="ae-pill ae-pill--success mono">
            {{ formatShortVersion(info?.version) }}
          </span>
        </div>
        <dl class="kv-list mono">
          <div>
            <dt>Git Commit</dt>
            <dd>
              {{ info?.git_sha ?? '—' }}
              <span v-if="info?.git_branch">({{ info.git_branch }})</span>
              <span v-if="info?.git_dirty" class="dirty-tag">dirty</span>
            </dd>
          </div>
          <div>
            <dt>Profile / Target</dt>
            <dd>{{ info?.build_profile ?? '—' }} · {{ info?.target_triple ?? '—' }}</dd>
          </div>
          <div>
            <dt>Built At</dt>
            <dd>{{ formatDate(info?.build_time) }}</dd>
          </div>
          <div>
            <dt>Uptime</dt>
            <dd>{{ formatUptime(info?.uptime_secs) }}</dd>
          </div>
          <div>
            <dt>Protocol</dt>
            <dd>v{{ info?.protocol_version ?? 1 }}</dd>
          </div>
          <div v-if="info?.executable_path">
            <dt>Binary</dt>
            <dd class="path-val" :title="info.executable_path">{{ info.executable_path }}</dd>
          </div>
        </dl>
      </article>

      <!-- Dashboard App -->
      <article class="ae-card ver-card">
        <div class="card-head">
          <h3 class="card-title">Dashboard UI</h3>
          <span
            class="ae-pill mono"
            :class="app.versionMismatch ? 'ae-pill--warning' : 'ae-pill--success'"
          >
            {{ formatShortVersion(APP_VERSION) }}
          </span>
        </div>
        <dl class="kv-list mono">
          <div>
            <dt>Git Commit</dt>
            <dd>{{ APP_GIT_SHA }}</dd>
          </div>
          <div>
            <dt>Runtime</dt>
            <dd>{{ app.platform?.runtime ?? 'web-spa' }} ({{ app.platform?.os ?? 'web' }})</dd>
          </div>
          <div>
            <dt>Built At</dt>
            <dd>{{ formatDate(APP_BUILD_TIME) }}</dd>
          </div>
          <div>
            <dt>Compatibility</dt>
            <dd :class="app.versionMismatch ? 'warn-text' : 'ok-text'">
              {{
                app.versionMismatch
                  ? `Mismatch with daemon ${formatShortVersion(app.daemonVersion)}`
                  : 'Aligned with Core Daemon'
              }}
            </dd>
          </div>
          <div v-if="info?.dashboard_repo">
            <dt>Workspace Repo</dt>
            <dd>
              {{ info.dashboard_repo.branch }} @ {{ info.dashboard_repo.head_sha }}
              <span v-if="info.dashboard_repo.dirty" class="dirty-tag">dirty</span>
            </dd>
          </div>
        </dl>
      </article>
    </section>

    <!-- Installed Tools & Extensions Versioning & Compatibility Matrix -->
    <section class="ae-card tools-ver-card">
      <div class="card-head">
        <div style="display: flex; align-items: center; gap: 8px; flex-wrap: wrap">
          <h3 class="card-title">Tools &amp; Extensions</h3>
          <span
            class="ae-pill mono"
            :class="app.outdatedExtensions.length > 0 ? 'ae-pill--warning' : 'ae-pill--success'"
          >
            {{
              app.outdatedExtensions.length > 0
                ? `${app.outdatedExtensions.length} update${app.outdatedExtensions.length === 1 ? '' : 's'} available`
                : `${app.extensions.length} up to date`
            }}
          </span>
          <span
            v-if="app.incompatibleExtensions.length > 0"
            class="ae-pill ae-pill--danger mono"
          >
            {{ app.incompatibleExtensions.length }} incompatible
          </span>
        </div>
        <div style="display: flex; align-items: center; gap: 8px; flex-wrap: wrap">
          <button
            type="button"
            class="ae-btn ae-btn--ghost ae-btn--sm"
            :disabled="reconcilingCompat"
            title="Check compatibility and auto-update or auto-disable broken extensions"
            @click="handleReconcileCompat"
          >
            {{ reconcilingCompat ? 'Checking…' : 'Verify Compatibility' }}
          </button>
          <button
            v-if="app.outdatedExtensions.length > 0"
            type="button"
            class="ae-btn ae-btn--primary ae-btn--sm"
            :disabled="upgradingAllTools"
            @click="handleUpgradeAllTools"
          >
            {{ upgradingAllTools ? 'Updating…' : `Update All (${app.outdatedExtensions.length})` }}
          </button>
          <RouterLink to="/tools" class="ae-btn ae-btn--ghost ae-btn--sm">
            Manage →
          </RouterLink>
        </div>
      </div>

      <div v-if="app.extensions.length === 0" class="muted" style="font-size: 12.5px">
        No extensions installed yet.
      </div>
      <div v-else class="tools-ver-list">
        <div
          v-for="ext in app.extensions"
          :key="ext.id"
          class="tools-ver-row"
          :class="{
            'tools-ver-row--incompatible':
              ext.compatibility_report?.compatible === false || Boolean(ext.auto_disabled_reason),
            'tools-ver-row--outdated':
              ext.compatibility_report?.compatible !== false &&
              !ext.auto_disabled_reason &&
              app.isExtensionUpdateAvailable(ext),
          }"
        >
          <div class="tools-ver-row__top">
            <div class="tools-ver-row__main">
              <span
                class="tools-ver-dot"
                :class="
                  ext.compatibility_report?.compatible === false || ext.auto_disabled_reason
                    ? 'tools-ver-dot--danger'
                    : ext.enabled
                      ? 'tools-ver-dot--on'
                      : 'tools-ver-dot--off'
                "
                :title="
                  ext.auto_disabled_reason
                    ? `Auto-disabled: ${ext.auto_disabled_reason}`
                    : ext.enabled
                      ? 'Enabled'
                      : 'Disabled'
                "
              />
              <span class="tools-ver-name">{{ ext.name }}</span>
              <span class="tools-ver-id mono muted">{{ ext.id }}</span>
              <span
                v-if="ext.compatibility_report?.state === 'auto_upgrade_available'"
                class="ae-pill ae-pill--warning mono"
              >
                Auto-Update → v{{ ext.compatibility_report.auto_upgrade_version }}
              </span>
              <span
                v-else-if="
                  ext.compatibility_report?.compatible === false || ext.auto_disabled_reason
                "
                class="ae-pill ae-pill--danger mono"
              >
                Disabled · Incompatible
              </span>
              <span v-else class="ae-pill ae-pill--success mono">Compatible</span>
            </div>
            <div class="tools-ver-row__right">
              <span class="ae-pill mono">v{{ ext.version }}</span>
              <template v-if="app.isExtensionUpdateAvailable(ext)">
                <span class="muted mono" style="font-size: 11px">→</span>
                <span class="ae-pill ae-pill--warning mono">
                  v{{ app.extensionAvailableVersion(ext) }}
                </span>
                <button
                  type="button"
                  class="ae-btn ae-btn--primary ae-btn--xs"
                  :disabled="upgradingToolId === ext.id"
                  @click="handleUpgradeTool(ext.id)"
                >
                  {{ upgradingToolId === ext.id ? 'Updating…' : 'Update' }}
                </button>
              </template>
              <span v-else class="muted mono" style="font-size: 11px">
                {{ app.extensionAvailableVersion(ext) ? 'Up to date' : 'Custom' }}
              </span>
            </div>
          </div>

          <div
            v-if="ext.compatibility?.uses_apis?.length || ext.compatibility?.min_daemon_version || ext.compatibility?.max_daemon_version"
            class="tools-ver-apis mono"
          >
            <span class="muted">Uses:</span>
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
            <span v-if="ext.compatibility?.protocol_version" class="api-chip api-chip--bound">
              proto v{{ ext.compatibility.protocol_version }}
            </span>
          </div>

          <div
            v-if="ext.auto_disabled_reason || (ext.compatibility_report && !ext.compatibility_report.compatible)"
            class="tools-ver-reason mono"
          >
            {{ ext.auto_disabled_reason || ext.compatibility_report?.reasons?.join('; ') }}
          </div>
        </div>
      </div>
    </section>

    <!-- Compatibility & Breaking-Change Test Lab -->
    <section class="ae-card compat-lab-card">
      <div class="card-head">
        <div>
          <h3 class="card-title">Compatibility &amp; Breaking-Change Test Lab</h3>
          <p class="muted" style="font-size: 12px; margin: 3px 0 0">
            Verify that breaking updates automatically upgrade extensions with compatible releases
            and disable any tool or extension that lacks one.
          </p>
        </div>
        <button
          type="button"
          class="ae-btn ae-btn--primary ae-btn--sm"
          :disabled="runningSelfTest"
          @click="handleRunSelfTest"
        >
          {{ runningSelfTest ? 'Running Self-Test…' : 'Run Isolated Self-Test' }}
        </button>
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
              <div class="muted mono" style="font-size: 11px">
                Result: {{ sc.actual }}
              </div>
            </div>
          </div>
        </div>
      </div>

      <!-- Dry-Run Breaking Update Simulator Against Real Installed Extensions & Tools -->
      <div class="sim-box">
        <div class="overline" style="margin-bottom: 8px">
          Dry-Run Breaking Update Simulator (Tests Your Installed Extensions &amp; Tools)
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
            Click any daemon API below to simulate removing/breaking it in the target release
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
            <span>Target: v{{ simResult.target.daemon_version }} (proto v{{ simResult.target.protocol_version }})</span>
            <span class="ok-text">{{ simResult.summary.compatible_count }} compatible</span>
            <span class="warn-text">{{ simResult.summary.auto_upgraded_count }} auto-update</span>
            <span style="color: #fb7185">{{ simResult.summary.auto_disabled_count }} auto-disable</span>
          </div>

          <div class="sim-rows">
            <div v-for="item in simResult.extensions" :key="`ext-${item.id}`" class="sim-row">
              <div class="sim-row__head">
                <span class="tools-ver-name">{{ item.name }}</span>
                <span class="muted mono" style="font-size: 11px">{{ item.id }} · v{{ item.current_version }}</span>
                <span class="ae-pill mono" :class="compatActionPillClass(item.action_taken)">
                  {{ compatActionLabel(item.action_taken, item.upgraded_to) }}
                </span>
              </div>
              <div v-if="item.report.reasons.length > 0" class="tools-ver-reason mono">
                {{ item.report.reasons.join('; ') }}
              </div>
            </div>

            <div v-for="tool in simResult.tools" :key="`tool-${tool.name}`" class="sim-row">
              <div class="sim-row__head">
                <span class="tools-ver-name">{{ tool.name }}</span>
                <span class="muted mono" style="font-size: 11px">tool · {{ tool.provider_id }} · v{{ tool.version }}</span>
                <span class="ae-pill mono" :class="compatActionPillClass(tool.action_taken)">
                  {{ compatActionLabel(tool.action_taken) }}
                </span>
              </div>
              <div v-if="tool.report.reasons.length > 0" class="tools-ver-reason mono">
                {{ tool.report.reasons.join('; ') }}
              </div>
            </div>
          </div>
        </div>
      </div>
    </section>

    <!-- Update Preferences & Rollback -->
    <section class="settings-grid">
      <article class="ae-card">
        <div class="card-head">
          <h3 class="card-title">Update Channel &amp; Sources</h3>
        </div>

        <div class="form-stack">
          <div class="ae-field">
            <label class="ae-label">Release Channel</label>
            <div class="ae-segmented">
              <button
                v-for="ch in (['stable', 'beta', 'nightly', 'git'] as const)"
                :key="ch"
                type="button"
                class="ae-segmented__btn"
                :class="{ 'ae-segmented__btn--active': configForm.channel === ch }"
                @click="configForm.channel = ch"
              >
                {{ ch === 'git' ? 'Git Source' : ch.charAt(0).toUpperCase() + ch.slice(1) }}
              </button>
            </div>
          </div>

          <div class="ae-field">
            <label class="ae-label">GitHub Release Repository</label>
            <input
              v-model="configForm.release_repo"
              type="text"
              class="ae-input mono"
              placeholder="AlwaysOverScope/metrodeck"
            />
          </div>

          <div class="ae-field">
            <label class="ae-label">Custom Manifest URL (Optional — Private / Homelab LAN)</label>
            <input
              v-model="configForm.custom_manifest_url"
              type="text"
              class="ae-input mono"
              placeholder="https://updates.homelab.local/metrodeck/releases.json"
            />
          </div>

          <label class="inline-check">
            <input v-model="configForm.auto_check" type="checkbox" />
            <span>Automatically check for updates on launch</span>
          </label>

          <div style="display: flex; justify-content: flex-end; gap: 8px">
            <button
              type="button"
              class="ae-btn ae-btn--primary"
              :disabled="savingConfig"
              @click="handleSaveConfig"
            >
              {{ savingConfig ? 'Saving…' : 'Save Update Settings' }}
            </button>
          </div>
        </div>
      </article>

      <article v-if="!isAndroid" class="ae-card release-cli-card">
        <div class="card-head">
          <h3 class="card-title">Release Bump &amp; Rollback</h3>
        </div>

        <div class="form-stack">
          <div>
            <div class="overline">Unified SemVer Bump (Syncs Rust + Dashboard + Tauri)</div>
            <div class="cmd-row mono">
              <code>./scripts/bump-version.sh minor --tag</code>
              <button
                type="button"
                class="ae-btn ae-btn--ghost ae-btn--sm"
                @click="copyText('./scripts/bump-version.sh minor --tag')"
              >
                Copy
              </button>
            </div>
            <div class="cmd-row mono" style="margin-top: 6px">
              <code>metrodeck update --check</code>
              <button
                type="button"
                class="ae-btn ae-btn--ghost ae-btn--sm"
                @click="copyText('metrodeck update --check')"
              >
                Copy
              </button>
            </div>
          </div>

          <div class="rollback-box">
            <div class="overline">Binary Rollback Backups ({{ backups.length }})</div>
            <p v-if="backups.length === 0" class="muted" style="font-size: 12px; margin: 6px 0 0">
              Automatic backups are created before every release binary swap so you can roll back
              with one click.
            </p>
            <div v-else class="backup-list">
              <div v-for="b in backups" :key="b.path" class="backup-row mono">
                <span>v{{ b.version_label }}</span>
                <span class="muted">{{ formatDate(b.modified_at) }}</span>
              </div>
              <button
                type="button"
                class="ae-btn ae-btn--danger ae-btn--sm"
                :disabled="rollingBack"
                style="margin-top: 8px"
                @click="handleRollback"
              >
                {{ rollingBack ? 'Restoring…' : `Rollback to v${backups[0].version_label}` }}
              </button>
            </div>
          </div>
        </div>
      </article>
    </section>

    <!-- Local Changelog Excerpt -->
    <section v-if="info?.changelog_excerpt" class="ae-card">
      <div class="card-head">
        <h3 class="card-title">Changelog</h3>
      </div>
      <div class="changelog-md">
        <AeMarkdown :text="info.changelog_excerpt" />
      </div>
    </section>
  </div>
</template>

<style scoped>
.updates-view {
  display: flex;
  flex-direction: column;
  gap: 18px;
  max-width: 1040px;
  width: 100%;
  margin: 0 auto;
}

.header-title-group,
.header-actions {
  display: flex;
  align-items: center;
  gap: 10px;
  flex-wrap: wrap;
}

.hero-card {
  display: flex;
  flex-direction: column;
  gap: 14px;
  border-left: 3px solid var(--ae-border);
}

.hero-card--ok {
  border-left-color: #10b981;
}

.hero-card--update {
  border-left-color: #3b82f6;
}

.hero-card--restart {
  border-left-color: #f59e0b;
}

.hero-main {
  display: flex;
  align-items: flex-start;
  justify-content: space-between;
  gap: 16px;
  flex-wrap: wrap;
}

.hero-eyebrow {
  font-size: 10.5px;
  font-weight: 700;
  letter-spacing: 0.06em;
  color: var(--ae-text-muted);
}

.hero-title {
  margin: 4px 0 0;
  font-size: 18px;
  font-weight: 650;
}

.hero-sub {
  margin: 6px 0 0;
  font-size: 13px;
  color: var(--ae-text-secondary);
}

.hero-actions {
  display: flex;
  gap: 8px;
  flex-wrap: wrap;
}

.hero-options {
  display: flex;
  gap: 18px;
  flex-wrap: wrap;
  padding-top: 8px;
  border-top: 1px solid var(--ae-border-subtle);
}

.inline-check {
  display: inline-flex;
  align-items: center;
  gap: 7px;
  font-size: 12.5px;
  color: var(--ae-text-secondary);
  cursor: pointer;
}

.notes-panel {
  padding: 10px 12px;
  border-radius: var(--ae-radius-sm);
  background: var(--ae-bg-sunken);
  border: 1px solid var(--ae-border-subtle);
}

.commit-item {
  display: flex;
  gap: 8px;
  font-size: 11.5px;
  padding: 3px 0;
  flex-wrap: wrap;
}

.commit-sha {
  color: #60a5fa;
}

.commit-subj {
  flex: 1;
}

.notes-md,
.changelog-md {
  max-height: 320px;
  overflow: auto;
  padding-right: 4px;
  font-size: 13px;
  line-height: 1.55;
}

.notes-pre,
.changelog-pre,
.job-logs {
  margin: 0;
  font-size: 12px;
  line-height: 1.5;
  white-space: pre-wrap;
  word-break: break-word;
  max-height: 260px;
  overflow: auto;
}

.job-logs {
  padding: 10px 12px;
  border-radius: var(--ae-radius-sm);
  background: #0b0f17;
  color: #cbd5e1;
}

.job-error {
  padding: 8px 10px;
  border-radius: 6px;
  background: rgba(244, 63, 94, 0.14);
  color: #fda4af;
  font-size: 12px;
  white-space: pre-wrap;
}

.version-grid,
.settings-grid {
  display: grid;
  grid-template-columns: repeat(2, minmax(0, 1fr));
  gap: 16px;
}

.card-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
  margin-bottom: 12px;
}

.card-title {
  margin: 0;
  font-size: 14.5px;
  font-weight: 600;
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

.path-val {
  max-width: 280px;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.tools-ver-card {
  display: flex;
  flex-direction: column;
  gap: 12px;
}

.tools-ver-list {
  display: flex;
  flex-direction: column;
  gap: 6px;
}

.tools-ver-row {
  display: flex;
  flex-direction: column;
  gap: 6px;
  padding: 9px 11px;
  border-radius: 8px;
  border: 1px solid var(--ae-border-subtle);
  background: var(--ae-bg-sunken);
}

.tools-ver-row__top {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
  flex-wrap: wrap;
}

.tools-ver-row--outdated {
  border-color: var(--ae-amber-border);
  background: var(--ae-amber-bg);
}

.tools-ver-row--incompatible {
  border-color: rgba(244, 63, 94, 0.35);
  background: rgba(244, 63, 94, 0.06);
}

.tools-ver-dot--danger {
  background: #f43f5e;
}

.tools-ver-apis {
  display: flex;
  align-items: center;
  gap: 5px;
  flex-wrap: wrap;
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

.tools-ver-reason {
  font-size: 11px;
  color: #fb7185;
  padding: 4px 8px;
  border-radius: 5px;
  background: rgba(244, 63, 94, 0.09);
  border: 1px solid rgba(244, 63, 94, 0.24);
}

.compat-lab-card {
  display: flex;
  flex-direction: column;
  gap: 14px;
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
  padding-top: 8px;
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

.tools-ver-row__main {
  display: flex;
  align-items: center;
  gap: 8px;
  min-width: 0;
  flex: 1 1 220px;
}

.tools-ver-dot {
  width: 7px;
  height: 7px;
  border-radius: 99px;
  flex-shrink: 0;
}

.tools-ver-dot--on {
  background: var(--ae-emerald-fg);
}

.tools-ver-dot--off {
  background: var(--ae-text-muted);
  opacity: 0.5;
}

.tools-ver-name {
  font-size: 13px;
  font-weight: 550;
  color: var(--ae-text-primary);
}

.tools-ver-id {
  font-size: 11px;
}

.tools-ver-row__right {
  display: flex;
  align-items: center;
  gap: 7px;
  flex-shrink: 0;
}

.dirty-tag {
  margin-left: 4px;
  padding: 0 5px;
  border-radius: 4px;
  background: rgba(245, 158, 11, 0.18);
  color: #fbbf24;
  font-size: 10.5px;
}

.ok-text {
  color: #34d399;
}

.warn-text {
  color: #fbbf24;
}

.form-stack {
  display: flex;
  flex-direction: column;
  gap: 12px;
}

.cmd-row {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  margin-top: 6px;
  padding: 6px 10px;
  border-radius: 6px;
  background: var(--ae-bg-sunken);
  border: 1px solid var(--ae-border-subtle);
  font-size: 11.5px;
}

.rollback-box {
  padding-top: 10px;
  border-top: 1px solid var(--ae-border-subtle);
}

.backup-list {
  margin-top: 6px;
  display: flex;
  flex-direction: column;
  gap: 4px;
}

.backup-row {
  display: flex;
  justify-content: space-between;
  font-size: 11.5px;
}

@media (max-width: 820px) {
  .version-grid,
  .settings-grid,
  .sim-controls {
    grid-template-columns: 1fr;
  }

  .release-cli-card {
    display: none;
  }

  .kv-list > div {
    flex-wrap: wrap;
    gap: 4px;
  }

  .path-val {
    max-width: 100%;
    min-width: 0;
    word-break: break-all;
  }
}
</style>
