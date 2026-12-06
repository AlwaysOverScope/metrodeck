<script setup lang="ts">
import { computed, onMounted, onUnmounted, reactive, ref, watch } from 'vue';
import { useAppStore } from '@/stores/app';
import { useSettingsStore } from '@/stores/settings';
import { APP_BUILD_TIME, APP_GIT_SHA, APP_VERSION, formatShortVersion } from '@/services/version';
import { isTauriRuntime, restartDesktopApp, restartLocalDaemon } from '@/services/tauriBridge';
import { isAndroidNativeApp, openAuthBrowser } from '@/services/androidBridge';
import { isLocalhostUrl } from '@/services/endpointRace';
import { safeHttpUrl } from '@/utils/urlSafety';
import AeMarkdown from '@/components/AeMarkdown.vue';
import type { UpdateChannel } from '@/types/protocol';

const app = useAppStore();
const settings = useSettingsStore();
const isAndroid = isAndroidNativeApp();
const inTauri = isTauriRuntime() && !isAndroid;

function openReleaseNotes(url?: string | null, ev?: Event) {
  const safe = safeHttpUrl(url);
  if (!safe) {
    ev?.preventDefault();
    return;
  }
  if (isAndroid) {
    ev?.preventDefault();
    openAuthBrowser(safe);
  }
}

const savingConfig = ref(false);
const applyingUpdate = ref(false);
const rollingBack = ref(false);
const restarting = ref(false);
const upgradingToolId = ref<string | null>(null);
const upgradingAllTools = ref(false);
const rebuildDashboard = ref(true);
const autoRestartAfterUpdate = ref(false);
const versionTapCount = ref(0);
let versionTapTimer: ReturnType<typeof setTimeout> | null = null;

function handleVersionPillTap() {
  versionTapCount.value += 1;
  if (versionTapTimer) clearTimeout(versionTapTimer);
  if (versionTapCount.value >= 5) {
    versionTapCount.value = 0;
    const next = !settings.developerMode;
    settings.setDeveloperMode(next);
    app.addToast(
      'info',
      next ? 'Developer Mode enabled' : 'Developer Mode disabled',
      next
        ? 'Developer Tools panel is now visible in Settings.'
        : 'Developer Tools panel has been hidden.'
    );
    return;
  }
  versionTapTimer = setTimeout(() => {
    versionTapCount.value = 0;
  }, 1500);
}

function toggleDeveloperMode() {
  const next = !settings.developerMode;
  settings.setDeveloperMode(next);
  app.addToast(
    'info',
    next ? 'Developer Mode enabled' : 'Developer Mode disabled',
    next
      ? 'Developer Tools panel is now visible in the sidebar.'
      : 'Developer Tools panel has been hidden.'
  );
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
const companionTools = computed(() => {
  const fromCheck = check.value?.companion_tools;
  if (fromCheck && fromCheck.length > 0) return fromCheck;
  return status.value?.companion_tools ?? [];
});
const installedCompanionCount = computed(
  () => companionTools.value.filter((t) => t.installed).length
);
const updatableCompanionCount = computed(
  () => companionTools.value.filter((t) => t.installed && t.update_available).length
);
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
});

onUnmounted(() => {
  if (pollTimer) {
    clearInterval(pollTimer);
    pollTimer = null;
  }
  if (versionTapTimer) {
    clearTimeout(versionTapTimer);
    versionTapTimer = null;
  }
});

async function handleCheckNow() {
  await app.checkForUpdates(false);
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
</script>

<template>
  <div class="updates-view">
    <header class="ae-page-header">
      <div class="header-title-group">
        <h1 class="ae-page-title">Versioning &amp; Updates</h1>
        <span
          class="ae-pill ae-pill--muted mono"
          style="cursor: pointer; user-select: none"
          @click="handleVersionPillTap"
        >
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
            v-if="safeHttpUrl(check?.release_url)"
            :href="safeHttpUrl(check?.release_url) ?? undefined"
            target="_blank"
            rel="noopener noreferrer"
            class="ae-btn ae-btn--ghost"
            @click="openReleaseNotes(check?.release_url, $event)"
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

    <!-- Supplied CLI & Companion Tools (auto-updated alongside Core when installed) -->
    <section v-if="companionTools.length > 0" class="ae-card tools-ver-card">
      <div class="card-head">
        <div style="display: flex; align-items: center; gap: 8px; flex-wrap: wrap">
          <h3 class="card-title">Supplied CLI &amp; Companion Tools</h3>
          <span class="ae-pill ae-pill--muted mono">
            {{ installedCompanionCount }}/{{ companionTools.length }} installed
          </span>
          <span
            v-if="updatableCompanionCount > 0"
            class="ae-pill ae-pill--warning mono"
          >
            {{ updatableCompanionCount }} auto-update with Core
          </span>
        </div>
        <span class="muted" style="font-size: 11.5px">
          Installed tools auto-update whenever Core updates
        </span>
      </div>

      <div class="tools-ver-list">
        <div
          v-for="tool in companionTools"
          :key="tool.name"
          class="tools-ver-row"
          :class="{
            'tools-ver-row--outdated': tool.installed && tool.update_available,
          }"
        >
          <div class="tools-ver-row__top">
            <div class="tools-ver-row__main">
              <span
                class="tools-ver-dot"
                :class="tool.installed ? 'tools-ver-dot--on' : 'tools-ver-dot--off'"
                :title="tool.installed ? `Installed at ${tool.installed_path ?? ''}` : 'Not installed'"
              />
              <span class="tools-ver-name mono">{{ tool.name }}</span>
              <span class="muted" style="font-size: 12px">{{ tool.description }}</span>
            </div>
            <div style="display: flex; align-items: center; gap: 8px; flex-wrap: wrap">
              <template v-if="tool.installed">
                <span class="ae-pill mono" :class="tool.update_available ? 'ae-pill--warning' : 'ae-pill--success'">
                  <template v-if="tool.update_available">
                    {{ formatShortVersion(tool.installed_version) }} → {{ formatShortVersion(tool.latest_version) }}
                  </template>
                  <template v-else>
                    {{ formatShortVersion(tool.installed_version ?? tool.latest_version) }} · up to date
                  </template>
                </span>
                <span
                  v-if="tool.last_update_result && tool.last_update_result !== 'not_installed'"
                  class="ae-pill ae-pill--info mono"
                >
                  {{ tool.last_update_result }}
                </span>
              </template>
              <template v-else>
                <span class="ae-pill ae-pill--muted mono">Not installed</span>
                <span v-if="tool.latest_version" class="ae-pill ae-pill--info mono">
                  Latest {{ formatShortVersion(tool.latest_version) }}
                </span>
                <a
                  v-if="safeHttpUrl(tool.download_url)"
                  :href="safeHttpUrl(tool.download_url) ?? undefined"
                  target="_blank"
                  rel="noopener noreferrer"
                  class="ae-btn ae-btn--ghost ae-btn--sm"
                  @click="openReleaseNotes(tool.download_url, $event)"
                >
                  Download
                </a>
              </template>
            </div>
          </div>
          <div v-if="tool.installed && tool.installed_path" class="muted mono" style="font-size: 11px; margin-top: 4px">
            {{ tool.installed_path }}
          </div>
        </div>
      </div>
    </section>

    <!-- Installed Tools & Extensions Versioning Matrix -->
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
            v-if="ext.auto_disabled_reason || (ext.compatibility_report && !ext.compatibility_report.compatible)"
            class="tools-ver-reason mono"
          >
            {{ ext.auto_disabled_reason || ext.compatibility_report?.reasons?.join('; ') }}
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
          <h3 class="card-title">Rollback &amp; Developer Mode</h3>
        </div>

        <div class="form-stack">
          <div>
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

          <div class="rollback-box">
            <div class="dev-mode-row">
              <div>
                <div class="overline">App Development Mode</div>
                <p class="muted" style="font-size: 12px; margin: 4px 0 0">
                  Unlocks the unified Developer Tools panel (Compatibility Test Lab, Policy Prover,
                  Sync Simulator &amp; Release CLI).
                </p>
              </div>
              <button
                type="button"
                class="ae-btn ae-btn--sm"
                :class="settings.developerMode ? 'ae-btn--primary' : 'ae-btn--ghost'"
                @click="toggleDeveloperMode"
              >
                {{ settings.developerMode ? 'Enabled' : 'Enable' }}
              </button>
            </div>
            <div v-if="settings.developerMode" style="margin-top: 10px">
              <RouterLink to="/developer" class="ae-btn ae-btn--ghost ae-btn--sm">
                Open Developer Tools →
              </RouterLink>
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

.tools-ver-reason {
  font-size: 11px;
  color: #fb7185;
  padding: 4px 8px;
  border-radius: 5px;
  background: rgba(244, 63, 94, 0.09);
  border: 1px solid rgba(244, 63, 94, 0.24);
}

.dev-mode-row {
  display: flex;
  align-items: flex-start;
  justify-content: space-between;
  gap: 12px;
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
