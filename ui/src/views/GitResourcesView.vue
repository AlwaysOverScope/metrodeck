<script setup lang="ts">
import { computed, onActivated, onMounted, onUnmounted, reactive, ref, watch } from 'vue';
import { useRouter } from 'vue-router';
import { useAppStore } from '@/stores/app';
import { useSettingsStore } from '@/stores/settings';
import {
  formatKind,
  type DiscoveredRepo,
  type GitFetchRequest,
  type GitProviderKind,
  type GitPullRequest,
  type GitPushRequest,
  type GitStatusResponse,
  type ProjectResource,
  type ProjectResourceKind,
} from '@/types/protocol';
import AeProjectGitFields, {
  buildProjectGitSetup,
  createDefaultGitFormState,
  type ProjectGitFormState,
} from '@/components/AeProjectGitFields.vue';

interface ProjectRepoGitStatusItem {
  resource_id?: string | null;
  label: string;
  is_primary?: boolean;
  configured: boolean;
  local_path?: string | null;
  branch?: string | null;
  remote_name?: string | null;
  remote_url?: string | null;
  provider?: GitProviderKind | null;
  integration_id?: string | null;
  ahead?: number;
  behind?: number;
  dirty?: boolean;
  changed_files?: string[];
  last_commit?: string | null;
  error?: string | null;
}

type ExtendedGitStatusResponse = GitStatusResponse & {
  repos?: ProjectRepoGitStatusItem[];
};

interface DisplayGitRepo {
  key: string;
  resource_id: string | null;
  label: string;
  is_primary: boolean;
  configured: boolean;
  local_path: string | null;
  branch: string | null;
  remote_name: string | null;
  remote_url: string | null;
  provider: string | null;
  integration_id: string | null;
  ahead: number;
  behind: number;
  dirty: boolean;
  changed_files: string[];
  last_commit: string | null;
  error: string | null;
  canSync: boolean;
}

const app = useAppStore();
const settings = useSettingsStore();
const router = useRouter();

const activeProject = computed(() => app.activeProject);
const projectResources = computed<ProjectResource[]>(
  () => activeProject.value?.resources ?? []
);

const gitStatus = ref<ExtendedGitStatusResponse | null>(null);
const discoveredRepos = ref<DiscoveredRepo[]>([]);
const loadingStatus = ref(true);
const hasLoadedStatus = ref(false);
const busyRepoAction = ref<{ key: string; action: 'fetch' | 'pull' | 'push' } | null>(null);
const busyInit = ref(false);
const repoOpOutputs = reactive<Record<string, string>>({});
const expandedChangedRepoKeys = ref<Set<string>>(new Set());
let statusReqSeq = 0;

function isChangedExpanded(key: string): boolean {
  return expandedChangedRepoKeys.value.has(key);
}

function toggleChangedExpanded(key: string) {
  const next = new Set(expandedChangedRepoKeys.value);
  if (next.has(key)) next.delete(key);
  else next.add(key);
  expandedChangedRepoKeys.value = next;
}

// GitHub / GitLab Account Switcher (project scope)
const connectedGitAccounts = computed(() =>
  app.integrations.filter((i) => {
    const p = formatKind(i.provider);
    return i.status === 'connected' && (p === 'github' || p === 'gitlab');
  })
);
const selectedGitAccountId = ref<string>('');
const switchingAccount = ref(false);
const accountSwitchNotice = ref<string | null>(null);
let accountNoticeTimer: ReturnType<typeof setTimeout> | null = null;

function syncSelectedAccount() {
  const fromStatus = gitStatus.value?.integration_id ?? '';
  const fromMeta = activeProject.value?.metadata?.git_integration_id ?? '';
  const candidate = fromStatus || fromMeta;
  if (candidate && connectedGitAccounts.value.some((i) => i.id === candidate)) {
    selectedGitAccountId.value = candidate;
  } else {
    selectedGitAccountId.value = '';
  }
}

async function onSwitchGitAccount(ev: Event) {
  const pid = activeProject.value?.id;
  const integrationId = (ev.target as HTMLSelectElement).value;
  if (!pid || !integrationId || switchingAccount.value) return;
  switchingAccount.value = true;
  accountSwitchNotice.value = null;
  try {
    const base = settings.serverUrl.replace(/\/+$/, '');
    const headers: Record<string, string> = {
      'Content-Type': 'application/json',
      Accept: 'application/json',
    };
    if (settings.authToken?.trim()) {
      headers.Authorization = `Bearer ${settings.authToken.trim()}`;
    }
    const resp = await fetch(`${base}/api/v1/projects/${encodeURIComponent(pid)}/git/account`, {
      method: 'POST',
      headers,
      body: JSON.stringify({
        integration_id: integrationId,
        scope: 'project',
      }),
    });
    if (!resp.ok) {
      let msg = `HTTP ${resp.status}`;
      try {
        const body = (await resp.json()) as { error?: string };
        if (body?.error) msg = body.error;
      } catch {
        // ignore parse error
      }
      throw new Error(msg);
    }
    selectedGitAccountId.value = integrationId;
    const picked = connectedGitAccounts.value.find((i) => i.id === integrationId);
    const label = picked ? (picked.account_label || picked.name) : integrationId;
    accountSwitchNotice.value = `Switched to ${label}`;
    if (accountNoticeTimer) clearTimeout(accountNoticeTimer);
    accountNoticeTimer = setTimeout(() => {
      accountSwitchNotice.value = null;
    }, 3500);
    app.addToast('success', 'Project Git account updated', label);
    await Promise.all([app.refreshAll(true).catch(() => {}), refreshGitStatus()]);
  } catch (err) {
    const msg = err instanceof Error ? err.message : String(err);
    app.addToast('danger', 'Failed to switch Git account', msg);
    syncSelectedAccount();
  } finally {
    switchingAccount.value = false;
  }
}

function normalizePathKey(p?: string | null): string {
  if (!p) return '';
  return p.trim().replace(/\\/g, '/').replace(/\/+$/, '').toLowerCase();
}

function normalizeRemoteKey(url?: string | null): string {
  if (!url) return '';
  return url
    .trim()
    .toLowerCase()
    .replace(/^https?:\/\//, '')
    .replace(/^ssh:\/\/git@/, '')
    .replace(/^git@/, '')
    .replace(':', '/')
    .replace(/\.git$/, '')
    .replace(/\/+$/, '');
}

function labelFromRemoteOrPath(remote?: string | null, localPath?: string | null, fallback = 'Repository'): string {
  if (remote) {
    const cleaned = remote
      .trim()
      .replace(/^https?:\/\/(github|gitlab)\.com\//i, '')
      .replace(/^ssh:\/\/git@(github|gitlab)\.com\//i, '')
      .replace(/^git@(github|gitlab)\.com:/i, '')
      .replace(/\.git$/i, '')
      .replace(/\/+$/, '');
    if (cleaned) return cleaned;
  }
  if (localPath) {
    const segs = localPath.trim().replace(/\\/g, '/').replace(/\/+$/, '').split('/');
    const last = segs[segs.length - 1];
    if (last) return last;
  }
  return fallback;
}

function providerFromRemote(remote?: string | null): string | null {
  if (!remote) return null;
  const low = remote.toLowerCase();
  if (low.includes('github.com')) return 'github';
  if (low.includes('gitlab.com') || low.includes('gitlab')) return 'gitlab';
  return 'generic';
}

const mergedRepos = computed<DisplayGitRepo[]>(() => {
  const out: DisplayGitRepo[] = [];
  const byResourceId = new Map<string, DisplayGitRepo>();
  const byPath = new Map<string, DisplayGitRepo>();
  const byRemote = new Map<string, DisplayGitRepo>();

  const registerKeys = (entry: DisplayGitRepo) => {
    if (entry.resource_id) byResourceId.set(entry.resource_id, entry);
    const pk = normalizePathKey(entry.local_path);
    if (pk) byPath.set(pk, entry);
    const rk = normalizeRemoteKey(entry.remote_url);
    if (rk) byRemote.set(rk, entry);
  };

  const findExisting = (
    resourceId?: string | null,
    localPath?: string | null,
    remoteUrl?: string | null
  ): DisplayGitRepo | undefined => {
    if (resourceId && byResourceId.has(resourceId)) return byResourceId.get(resourceId);
    const pk = normalizePathKey(localPath);
    if (pk && byPath.has(pk)) return byPath.get(pk);
    const rk = normalizeRemoteKey(remoteUrl);
    if (rk && byRemote.has(rk)) return byRemote.get(rk);
    return undefined;
  };

  const status = gitStatus.value;
  if (status) {
    const rawRepos = Array.isArray(status.repos) && status.repos.length > 0
      ? status.repos
      : status.configured
        ? [
            {
              resource_id: null,
              label: labelFromRemoteOrPath(status.remote_url, status.local_path, activeProject.value?.name || 'Primary Repository'),
              is_primary: true,
              configured: status.configured,
              local_path: status.local_path,
              branch: status.branch,
              remote_name: status.remote_name,
              remote_url: status.remote_url,
              provider: status.provider,
              integration_id: status.integration_id,
              ahead: status.ahead,
              behind: status.behind,
              dirty: status.dirty,
              changed_files: status.changed_files,
              last_commit: status.last_commit,
              error: status.error,
            } satisfies ProjectRepoGitStatusItem,
          ]
        : [];

    for (let i = 0; i < rawRepos.length; i++) {
      const r = rawRepos[i];
      const existing = findExisting(r.resource_id, r.local_path, r.remote_url);
      if (existing) {
        if (!existing.resource_id && r.resource_id) existing.resource_id = r.resource_id;
        if (!existing.local_path && r.local_path) existing.local_path = r.local_path;
        if (!existing.remote_url && r.remote_url) existing.remote_url = r.remote_url;
        if (!existing.branch && r.branch) existing.branch = r.branch;
        if (!existing.last_commit && r.last_commit) existing.last_commit = r.last_commit;
        registerKeys(existing);
        continue;
      }
      const entry: DisplayGitRepo = {
        key: r.resource_id || normalizePathKey(r.local_path) || normalizeRemoteKey(r.remote_url) || `status-${i}`,
        resource_id: r.resource_id ?? null,
        label: r.label || labelFromRemoteOrPath(r.remote_url, r.local_path),
        is_primary: Boolean(r.is_primary),
        configured: Boolean(r.configured),
        local_path: r.local_path ?? null,
        branch: r.branch ?? null,
        remote_name: r.remote_name ?? null,
        remote_url: r.remote_url ?? null,
        provider: r.provider ?? providerFromRemote(r.remote_url),
        integration_id: r.integration_id ?? null,
        ahead: r.ahead ?? 0,
        behind: r.behind ?? 0,
        dirty: Boolean(r.dirty),
        changed_files: Array.isArray(r.changed_files) ? r.changed_files : [],
        last_commit: r.last_commit ?? null,
        error: r.error ?? null,
        canSync: Boolean(r.configured || r.resource_id || r.is_primary),
      };
      out.push(entry);
      registerKeys(entry);
    }
  }

  // Merge Git repository resources linked to the project
  for (const res of projectResources.value) {
    if (!isRepoKind(res.kind)) continue;
    const localPath = res.metadata?.local_path ?? null;
    const remoteUrl = res.target || null;
    const kindStr = formatKind(res.kind);
    const provider =
      kindStr === 'github_repo' ? 'github' : kindStr === 'gitlab_repo' ? 'gitlab' : providerFromRemote(remoteUrl);
    const existing = findExisting(res.id, localPath, remoteUrl);
    if (existing) {
      if (!existing.resource_id) existing.resource_id = res.id;
      if (!existing.label && res.label) existing.label = res.label;
      if (!existing.local_path && localPath) existing.local_path = localPath;
      if (!existing.remote_url && remoteUrl) existing.remote_url = remoteUrl;
      if (!existing.branch && res.metadata?.branch) existing.branch = res.metadata.branch;
      if (!existing.provider && provider) existing.provider = provider;
      registerKeys(existing);
      continue;
    }
    const entry: DisplayGitRepo = {
      key: res.id,
      resource_id: res.id,
      label: res.label || labelFromRemoteOrPath(remoteUrl, localPath),
      is_primary: out.length === 0,
      configured: Boolean(localPath),
      local_path: localPath,
      branch: res.metadata?.branch ?? null,
      remote_name: 'origin',
      remote_url: remoteUrl,
      provider,
      integration_id: res.metadata?.integration_id ?? null,
      ahead: 0,
      behind: 0,
      dirty: false,
      changed_files: [],
      last_commit: null,
      error: null,
      canSync: true,
    };
    out.push(entry);
    registerKeys(entry);
  }

  // Merge discovered repos from projectWorkspaceInfo(pid)
  for (const d of discoveredRepos.value) {
    if (d.is_bare_container) continue;
    const existing = findExisting(null, d.abs_path, d.remote_url);
    if (existing) {
      if (!existing.local_path && d.abs_path) existing.local_path = d.abs_path;
      if (!existing.remote_url && d.remote_url) existing.remote_url = d.remote_url;
      if (!existing.branch && d.branch) existing.branch = d.branch;
      registerKeys(existing);
      continue;
    }
    const entry: DisplayGitRepo = {
      key: `ws:${normalizePathKey(d.abs_path) || d.rel_path || d.name}`,
      resource_id: null,
      label: d.name || labelFromRemoteOrPath(d.remote_url, d.abs_path),
      is_primary: out.length === 0,
      configured: true,
      local_path: d.abs_path,
      branch: d.branch ?? null,
      remote_name: d.remote_url ? 'origin' : null,
      remote_url: d.remote_url ?? null,
      provider: providerFromRemote(d.remote_url),
      integration_id: null,
      ahead: 0,
      behind: 0,
      dirty: false,
      changed_files: [],
      last_commit: null,
      error: null,
      canSync: out.length === 0,
    };
    out.push(entry);
    registerKeys(entry);
  }

  if (out.length > 0 && !out.some((r) => r.is_primary)) {
    out[0].is_primary = true;
  }

  return out;
});

const displayedRepoResourceIds = computed(() => {
  const ids = new Set<string>();
  for (const r of mergedRepos.value) {
    if (r.resource_id) ids.add(r.resource_id);
  }
  return ids;
});

const displayedRepoRemoteKeys = computed(() => {
  const keys = new Set<string>();
  for (const r of mergedRepos.value) {
    const rk = normalizeRemoteKey(r.remote_url);
    if (rk) keys.add(rk);
  }
  return keys;
});

const displayedRepoPathKeys = computed(() => {
  const keys = new Set<string>();
  for (const r of mergedRepos.value) {
    const pk = normalizePathKey(r.local_path);
    if (pk) keys.add(pk);
  }
  return keys;
});

const nonRepoResources = computed<ProjectResource[]>(() =>
  projectResources.value.filter((res) => {
    if (!isRepoKind(res.kind)) return true;
    if (displayedRepoResourceIds.value.has(res.id)) return false;
    const rk = normalizeRemoteKey(res.target);
    if (rk && displayedRepoRemoteKeys.value.has(rk)) return false;
    const pk = normalizePathKey(res.metadata?.local_path);
    if (pk && displayedRepoPathKeys.value.has(pk)) return false;
    return false;
  })
);

const linkedRepoHint = computed<string | null>(() => {
  const proj = activeProject.value;
  if (!proj) return null;
  const metaRemote = proj.metadata?.git_remote_url?.trim();
  if (metaRemote) {
    return metaRemote.replace(/^https?:\/\/(github|gitlab)\.com\//i, '').replace(/\.git$/i, '');
  }
  const repoRes = (proj.resources ?? []).find((r) => isRepoKind(r.kind));
  if (repoRes) {
    return repoRes.label || repoRes.target;
  }
  return null;
});

const showResourceModal = ref(false);
const showHookGitModal = ref(false);
const hookGitForm = ref<ProjectGitFormState>(createDefaultGitFormState('clone'));
const hookGitError = ref<string | null>(null);

const resourceForm = reactive({
  kind: 'github_repo' as
    | 'github_repo'
    | 'gitlab_repo'
    | 'git_repo'
    | 'lock_ai_sandbox'
    | 'lock_ai_host'
    | 'tool'
    | 'url',
  label: '',
  target: '',
});

const gitStatusCache = new Map<
  string,
  { status: ExtendedGitStatusResponse | null; discovered: DiscoveredRepo[] }
>();

async function refreshGitStatus(silent = false) {
  const pid = activeProject.value?.id;
  const reqId = ++statusReqSeq;
  if (!pid || pid.startsWith('offline_')) {
    gitStatus.value = null;
    discoveredRepos.value = [];
    loadingStatus.value = false;
    hasLoadedStatus.value = true;
    syncSelectedAccount();
    return;
  }
  const cached = gitStatusCache.get(pid);
  if (cached && !hasLoadedStatus.value) {
    gitStatus.value = cached.status;
    discoveredRepos.value = cached.discovered;
    hasLoadedStatus.value = true;
    loadingStatus.value = false;
    syncSelectedAccount();
  }
  if (!silent && !hasLoadedStatus.value) {
    loadingStatus.value = true;
  }
  try {
    const [statusRes, wsInfo] = await Promise.all([
      app.projectGitStatus(pid).catch(() => null),
      app.projectWorkspaceInfo(pid).catch(() => null),
    ]);
    if (reqId !== statusReqSeq) return;
    const nextStatus = statusRes as ExtendedGitStatusResponse | null;
    const nextDiscovered = wsInfo?.repos ?? [];
    gitStatusCache.set(pid, { status: nextStatus, discovered: nextDiscovered });
    gitStatus.value = nextStatus;
    discoveredRepos.value = nextDiscovered;
    syncSelectedAccount();
  } catch {
    if (reqId !== statusReqSeq) return;
    if (!cached) {
      gitStatus.value = null;
      discoveredRepos.value = [];
    }
  } finally {
    if (reqId === statusReqSeq) {
      loadingStatus.value = false;
      hasLoadedStatus.value = true;
    }
  }
}

watch(
  () => [activeProject.value?.id, activeProject.value?.workspace_seed],
  () => {
    for (const k of Object.keys(repoOpOutputs)) delete repoOpOutputs[k];
    const pid = activeProject.value?.id;
    const cached = pid ? gitStatusCache.get(pid) : undefined;
    if (cached) {
      gitStatus.value = cached.status;
      discoveredRepos.value = cached.discovered;
      hasLoadedStatus.value = true;
      loadingStatus.value = false;
      syncSelectedAccount();
      void refreshGitStatus(true);
    } else {
      gitStatus.value = null;
      discoveredRepos.value = [];
      hasLoadedStatus.value = false;
      void refreshGitStatus(false);
    }
  },
  { immediate: true }
);

onActivated(() => {
  void refreshGitStatus(true);
});

watch(connectedGitAccounts, () => {
  syncSelectedAccount();
});

function isRepoActionBusy(repoKey: string, action?: 'fetch' | 'pull' | 'push'): boolean {
  if (!busyRepoAction.value) return false;
  if (busyRepoAction.value.key !== repoKey) return false;
  return action ? busyRepoAction.value.action === action : true;
}

async function runRepoGitAction(repo: DisplayGitRepo, action: 'fetch' | 'pull' | 'push') {
  const pid = activeProject.value?.id;
  if (!pid || busyRepoAction.value || busyInit.value) return;
  busyRepoAction.value = { key: repo.key, action };
  repoOpOutputs[repo.key] = '';
  const payload: Record<string, unknown> = {};
  if (repo.resource_id) payload.resource_id = repo.resource_id;
  const activeAccount = selectedGitAccountId.value || repo.integration_id;
  if (activeAccount) payload.integration_id = activeAccount;

  try {
    const op =
      action === 'fetch'
        ? await app.projectGitFetch(pid, payload as GitFetchRequest)
        : action === 'pull'
          ? await app.projectGitPull(pid, payload as GitPullRequest)
          : await app.projectGitPush(pid, payload as GitPushRequest);
    repoOpOutputs[repo.key] =
      [op.stdout, op.stderr].filter(Boolean).join('\n') || `git ${action} succeeded.`;
    await refreshGitStatus();
  } catch (err) {
    const msg = err instanceof Error ? err.message : String(err);
    repoOpOutputs[repo.key] = `Error: ${msg}`;
    app.addToast('danger', `Git ${action} failed (${repo.label})`, msg);
  } finally {
    busyRepoAction.value = null;
  }
}

function openHookGit() {
  hookGitForm.value = createDefaultGitFormState('clone');
  hookGitError.value = null;
  showHookGitModal.value = true;
}

async function submitHookGit() {
  const pid = activeProject.value?.id;
  const setup = buildProjectGitSetup(hookGitForm.value);
  if (!pid || !setup || busyInit.value || busyRepoAction.value) return;
  busyInit.value = true;
  hookGitError.value = null;
  try {
    await app.projectGitInit(pid, setup);
    showHookGitModal.value = false;
    await refreshGitStatus();
  } catch (err) {
    hookGitError.value = err instanceof Error ? err.message : String(err);
  } finally {
    busyInit.value = false;
  }
}

async function submitLinkResource() {
  if (!activeProject.value || !resourceForm.target.trim()) return;
  const target = resourceForm.target.trim();
  const label =
    resourceForm.label.trim() ||
    target.replace(/^https?:\/\/(github|gitlab)\.com\//, '').replace(/\.git$/, '');
  await app.linkProjectResource(activeProject.value.id, {
    kind: resourceForm.kind,
    label,
    target,
  });
  resourceForm.label = '';
  resourceForm.target = '';
  showResourceModal.value = false;
  if (isRepoKind(resourceForm.kind)) {
    void refreshGitStatus();
  }
}

async function unlinkResource(res: ProjectResource) {
  if (!activeProject.value) return;
  await app.unlinkProjectResource(activeProject.value.id, res.id);
}

async function unlinkRepo(repo: DisplayGitRepo) {
  const proj = activeProject.value;
  if (!proj) return;
  if (repo.resource_id) {
    await app.unlinkProjectResource(proj.id, repo.resource_id);
  }
  if (repo.is_primary && proj.workspace_seed) {
    const seedKey = normalizePathKey(proj.workspace_seed);
    const repoPathKey = normalizePathKey(repo.local_path);
    if (!repo.resource_id || !repoPathKey || seedKey === repoPathKey) {
      await app.updateProject(proj.id, { workspace_seed: '' }).catch(() => {});
    }
  }
  void refreshGitStatus();
}

function resourceTag(kind: ProjectResourceKind): string {
  const k = formatKind(kind);
  if (k === 'github_repo') return 'GitHub';
  if (k === 'gitlab_repo') return 'GitLab';
  if (k === 'git_repo') return 'Git';
  if (k === 'lock_ai_sandbox') return 'Sandbox';
  if (k === 'lock_ai_host') return 'Machine';
  return k;
}

function isRepoKind(kind: ProjectResourceKind): boolean {
  const k = formatKind(kind);
  return k === 'github_repo' || k === 'gitlab_repo' || k === 'git_repo';
}

function handleGitKeydown(ev: KeyboardEvent) {
  if (ev.key !== 'Escape') return;
  if (showHookGitModal.value) showHookGitModal.value = false;
  else if (showResourceModal.value) showResourceModal.value = false;
}

onMounted(() => {
  window.addEventListener('keydown', handleGitKeydown);
});

onUnmounted(() => {
  window.removeEventListener('keydown', handleGitKeydown);
});
</script>

<template>
  <div class="git-view">
    <header class="ae-page-header">
      <div>
        <div style="display: flex; align-items: center; gap: 10px; flex-wrap: wrap">
          <h1 class="ae-page-title">Git &amp; Resources</h1>
          <span v-if="activeProject" class="ae-pill ae-pill--slate mono">
            {{ activeProject.name }}
          </span>
        </div>
        <p class="ae-page-subtitle">
          Repositories and linked resources for the active project selected in the top bar.
        </p>
      </div>
      <div style="display: flex; gap: 8px; align-items: center; flex-wrap: wrap">
        <RouterLink to="/integrations" class="ae-btn ae-btn--sm">
          GitHub / GitLab Accounts
        </RouterLink>
        <button
          v-if="activeProject"
          type="button"
          class="ae-btn ae-btn--primary ae-btn--sm"
          @click="showResourceModal = true"
        >
          + Link Resource
        </button>
      </div>
    </header>

    <div v-if="!activeProject" class="ae-empty">
      No active project selected. Choose or create a project from the top bar first.
    </div>

    <div v-else class="git-stack">
      <!-- Section 1: Git Repositories (Integrations-style line items) -->
      <section class="ae-card git-card">
        <div class="card-head">
          <div style="min-width: 0">
            <div style="display: flex; align-items: center; gap: 8px; flex-wrap: wrap">
              <h2 class="card-title">Git Repositories</h2>
              <span v-if="hasLoadedStatus && mergedRepos.length > 0" class="ae-pill ae-pill--cyan mono">
                {{ mergedRepos.length }}
              </span>
            </div>
            <p class="card-sub mono">
              <template v-if="loadingStatus || !hasLoadedStatus">
                {{ linkedRepoHint ? `Syncing ${linkedRepoHint} on host…` : 'Checking repository status…' }}
              </template>
              <template v-else-if="mergedRepos.length > 0">
                {{ activeProject.workspace_seed || mergedRepos[0]?.local_path || `${mergedRepos.length} linked repositories` }}
              </template>
              <template v-else>
                {{ activeProject.workspace_seed || 'No repositories linked yet' }}
              </template>
            </p>
          </div>
          <div class="card-head-actions">
            <div v-if="connectedGitAccounts.length > 0" class="git-account-switcher">
              <select
                class="ae-select git-account-select"
                :value="selectedGitAccountId"
                :disabled="switchingAccount"
                aria-label="Project GitHub or GitLab account"
                title="Switch active GitHub / GitLab account for this project"
                @change="onSwitchGitAccount"
              >
                <option value="" disabled>
                  {{ switchingAccount ? 'Switching…' : 'Git Account…' }}
                </option>
                <option
                  v-for="acc in connectedGitAccounts"
                  :key="acc.id"
                  :value="acc.id"
                >
                  {{ formatKind(acc.provider).toUpperCase() }}: {{ acc.account_label || acc.name }}
                </option>
              </select>
              <span v-if="accountSwitchNotice" class="ae-pill ae-pill--emerald account-notice">
                {{ accountSwitchNotice }}
              </span>
            </div>
            <button
              v-if="mergedRepos.length > 0"
              type="button"
              class="ae-btn ae-btn--ghost ae-btn--sm"
              :disabled="loadingStatus"
              @click="refreshGitStatus()"
            >
              Refresh
            </button>
            <button
              v-if="hasLoadedStatus && !loadingStatus"
              type="button"
              class="ae-btn ae-btn--sm"
              @click="openHookGit"
            >
              {{ mergedRepos.length > 0 ? '+ Add Git Repo' : '+ Hook up Git' }}
            </button>
          </div>
        </div>

        <div v-if="loadingStatus || !hasLoadedStatus" class="git-loading-state">
          <div class="git-loading-top">
            <span class="git-spinner" aria-hidden="true" />
            <div class="git-loading-copy">
              <div class="git-loading-title">
                {{ linkedRepoHint ? 'Syncing Git Repositories' : 'Checking Git Repositories' }}
              </div>
              <div class="muted git-loading-sub">
                <template v-if="linkedRepoHint">
                  Verifying or cloning <span class="mono">{{ linkedRepoHint }}</span> on this host…
                </template>
                <template v-else>
                  Inspecting workspace and linked remotes for {{ activeProject.name }}…
                </template>
              </div>
            </div>
          </div>
          <div class="git-skeleton-bars" aria-hidden="true">
            <span class="git-skel git-skel--pill" />
            <span class="git-skel git-skel--pill" />
            <span class="git-skel git-skel--line" />
          </div>
        </div>

        <div v-else-if="mergedRepos.length > 0" class="line-list">
          <div v-for="repo in mergedRepos" :key="repo.key" class="line-item-wrap">
            <div class="line-item">
              <div class="line-item__left">
                <span
                  class="ae-beacon"
                  :style="{
                    background: !repo.configured
                      ? 'var(--ae-text-muted)'
                      : repo.dirty
                        ? 'var(--ae-amber-fg)'
                        : 'var(--ae-emerald-fg)',
                  }"
                />
                <div class="line-item__copy">
                  <div class="line-item__title-row">
                    <span class="line-item__name">{{ repo.label }}</span>
                  </div>
                  <div
                    v-if="repo.last_commit || repo.local_path || repo.remote_url"
                    class="line-item__meta mono"
                    :title="repo.local_path || repo.remote_url || ''"
                  >
                    <span v-if="repo.last_commit">{{ repo.last_commit }}</span>
                    <span v-else-if="repo.local_path">{{ repo.local_path }}</span>
                    <span v-else>{{ repo.remote_url }}</span>
                  </div>
                </div>
              </div>

              <div class="line-item__right">
                <div class="line-item__badges">
                  <span v-if="repo.is_primary" class="ae-pill ae-pill--indigo">Primary</span>
                  <span class="ae-pill ae-pill--cyan mono">{{ repo.branch || 'main' }}</span>
                  <span v-if="repo.provider" class="cli-chip mono">{{ repo.provider }}</span>
                  <span v-if="repo.ahead > 0" class="ae-pill ae-pill--indigo mono">+{{ repo.ahead }}</span>
                  <span v-if="repo.behind > 0" class="ae-pill ae-pill--amber mono">-{{ repo.behind }}</span>
                  <button
                    v-if="repo.configured && repo.dirty && repo.changed_files.length > 0"
                    type="button"
                    class="ae-pill ae-pill--amber mono changed-toggle-pill"
                    :title="`Toggle uncommitted working tree changes for ${repo.label}`"
                    @click="toggleChangedExpanded(repo.key)"
                  >
                    <span>{{ repo.changed_files.length }} changed</span>
                    <svg
                      width="10"
                      height="10"
                      viewBox="0 0 12 12"
                      fill="none"
                      class="changed-toggle-pill__chev"
                      :class="{ 'changed-toggle-pill__chev--open': isChangedExpanded(repo.key) }"
                      aria-hidden="true"
                    >
                      <path d="M3 4.5L6 7.5L9 4.5" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"/>
                    </svg>
                  </button>
                  <span
                    v-else-if="repo.configured"
                    class="ae-pill mono"
                    :class="repo.dirty ? 'ae-pill--amber' : 'ae-pill--emerald'"
                  >
                    {{ repo.dirty ? `${repo.changed_files.length} changed` : 'Clean' }}
                  </span>
                  <span v-else class="ae-pill ae-pill--amber">Not cloned</span>
                </div>

                <div class="line-item__actions">
                  <template v-if="repo.canSync">
                    <button
                      type="button"
                      class="ae-btn ae-btn--ghost ae-btn--sm"
                      :disabled="Boolean(busyRepoAction) || busyInit"
                      @click="runRepoGitAction(repo, 'fetch')"
                    >
                      {{ isRepoActionBusy(repo.key, 'fetch') ? 'Fetching…' : 'Fetch' }}
                    </button>
                    <button
                      type="button"
                      class="ae-btn ae-btn--ghost ae-btn--sm"
                      :disabled="Boolean(busyRepoAction) || busyInit"
                      @click="runRepoGitAction(repo, 'pull')"
                    >
                      {{ isRepoActionBusy(repo.key, 'pull') ? 'Pulling…' : 'Pull' }}
                    </button>
                    <button
                      type="button"
                      class="ae-btn ae-btn--primary ae-btn--sm"
                      :disabled="Boolean(busyRepoAction) || busyInit"
                      @click="runRepoGitAction(repo, 'push')"
                    >
                      {{ isRepoActionBusy(repo.key, 'push') ? 'Pushing…' : 'Push' }}
                    </button>
                  </template>
                  <button
                    v-if="repo.resource_id || repo.is_primary"
                    type="button"
                    class="ae-btn ae-btn--ghost ae-btn--sm"
                    @click="unlinkRepo(repo)"
                  >
                    Unlink
                  </button>
                </div>
              </div>
            </div>

            <div v-if="repo.error" class="err-box" style="margin-top: 6px">{{ repo.error }}</div>
            <div
              v-if="repo.changed_files.length > 0 && isChangedExpanded(repo.key)"
              class="changed-box"
              style="margin-top: 6px"
            >
              <div class="changed-head mono">
                Working Tree Changes · {{ repo.label }} ({{ repo.changed_files.length }})
              </div>
              <div v-for="f in repo.changed_files.slice(0, 20)" :key="f" class="changed-file mono">
                {{ f }}
              </div>
            </div>
            <pre v-if="repoOpOutputs[repo.key]" class="op-output mono" style="margin-top: 6px">{{ repoOpOutputs[repo.key] }}</pre>
          </div>
        </div>

        <div v-else class="git-unhooked">
          <div v-if="gitStatus?.error" class="err-box" style="margin-bottom: 10px">
            {{ gitStatus.error }}
          </div>
          <p class="muted" style="margin: 0 0 12px; font-size: 13px">
            <template v-if="linkedRepoHint">
              <strong>{{ linkedRepoHint }}</strong> is linked to {{ activeProject.name }}, but isn't synced on this host yet.
            </template>
            <template v-else>
              Hook <strong>{{ activeProject.name }}</strong> up to GitHub, GitLab, or a local Git repository so agents can automatically push, pull, and fetch.
            </template>
          </p>
          <div style="display: flex; gap: 8px; flex-wrap: wrap">
            <button
              v-if="linkedRepoHint"
              type="button"
              class="ae-btn ae-btn--primary"
              @click="refreshGitStatus()"
            >
              Sync Repository Now
            </button>
            <button
              type="button"
              class="ae-btn"
              :class="{ 'ae-btn--primary': !linkedRepoHint }"
              @click="openHookGit"
            >
              {{ linkedRepoHint ? 'Re-link Git Repository' : '+ Hook up Git Repository' }}
            </button>
          </div>
        </div>
      </section>

      <!-- Section 2: Linked Resources (Integrations-style line items) -->
      <section class="ae-card git-card">
        <div class="card-head">
          <div>
            <div style="display: flex; align-items: center; gap: 8px; flex-wrap: wrap">
              <h2 class="card-title">Linked Resources</h2>
              <span v-if="nonRepoResources.length > 0" class="ae-pill ae-pill--slate mono">
                {{ nonRepoResources.length }}
              </span>
            </div>
            <p class="card-sub">
              Machines, <span class="mono">lock-ai</span> sandboxes, tools, and docs
            </p>
          </div>
          <button
            type="button"
            class="ae-btn ae-btn--sm"
            @click="showResourceModal = true"
          >
            + Link
          </button>
        </div>

        <div v-if="nonRepoResources.length === 0" class="git-unhooked">
          <p class="muted" style="margin: 0; font-size: 13px">
            No additional resources linked to {{ activeProject.name }} yet.
          </p>
        </div>

        <div v-else class="line-list">
          <div v-for="res in nonRepoResources" :key="res.id" class="line-item">
            <div class="line-item__left">
              <span class="ae-beacon" style="background: var(--ae-accent-primary)" />
              <div class="line-item__copy">
                <div class="line-item__title-row">
                  <span class="line-item__name">{{ res.label }}</span>
                </div>
                <div class="line-item__meta mono" :title="res.target">
                  {{ res.target }}
                  <template v-if="res.metadata?.local_path"> · {{ res.metadata.local_path }}</template>
                </div>
              </div>
            </div>
            <div class="line-item__right">
              <div class="line-item__badges">
                <span class="ae-pill mono">{{ resourceTag(res.kind) }}</span>
                <span v-if="res.metadata?.branch" class="ae-pill ae-pill--emerald mono">
                  {{ res.metadata.branch }}
                </span>
              </div>
              <div class="line-item__actions">
                <button
                  v-if="formatKind(res.kind) === 'lock_ai_host' || formatKind(res.kind) === 'lock_ai_sandbox'"
                  type="button"
                  class="ae-btn ae-btn--primary ae-btn--sm"
                  @click="
                    router.push({
                      path: '/',
                      query: { openVmTerminal: res.metadata?.host_id || res.target },
                    })
                  "
                >
                  Terminal
                </button>
                <button
                  type="button"
                  class="ae-btn ae-btn--ghost ae-btn--sm"
                  @click="unlinkResource(res)"
                >
                  Unlink
                </button>
              </div>
            </div>
          </div>
        </div>
      </section>
    </div>

    <!-- Hook up Git Modal -->
    <Teleport to="body">
      <div v-if="showHookGitModal" class="ae-scrim" @click.self="showHookGitModal = false">
        <form class="ae-modal modal-wide" @submit.prevent="submitHookGit">
          <div class="ae-section-header">
            <h2 style="margin: 0; font-size: 16px">Hook up Git · {{ activeProject?.name }}</h2>
            <button
              type="button"
              class="ae-btn ae-btn--ghost ae-btn--sm"
              @click="showHookGitModal = false"
            >
              Close
            </button>
          </div>
          <div style="display: flex; flex-direction: column; gap: 12px">
            <AeProjectGitFields
              v-model="hookGitForm"
              :allow-none="false"
              :project-name-hint="activeProject?.name ?? ''"
            />
            <div v-if="hookGitError" class="err-box">{{ hookGitError }}</div>
            <div style="display: flex; justify-content: flex-end; gap: 8px">
              <button type="button" class="ae-btn" @click="showHookGitModal = false">Cancel</button>
              <button
                type="submit"
                class="ae-btn ae-btn--primary"
                :disabled="busyInit"
              >
                {{ busyInit ? 'Setting up Git…' : 'Hook up Git' }}
              </button>
            </div>
          </div>
        </form>
      </div>
    </Teleport>

    <!-- Link Resource Modal -->
    <Teleport to="body">
      <div v-if="showResourceModal" class="ae-scrim" @click.self="showResourceModal = false">
        <form class="ae-modal" @submit.prevent="submitLinkResource">
          <div class="ae-section-header">
            <h2 style="margin: 0; font-size: 16px">Link Resource · {{ activeProject?.name }}</h2>
            <button
              type="button"
              class="ae-btn ae-btn--ghost ae-btn--sm"
              @click="showResourceModal = false"
            >
              Close
            </button>
          </div>
          <div style="display: flex; flex-direction: column; gap: 12px">
            <div class="ae-field">
              <label class="ae-label">Type</label>
              <select v-model="resourceForm.kind" class="ae-select">
                <option value="github_repo">GitHub Repository</option>
                <option value="gitlab_repo">GitLab Repository</option>
                <option value="git_repo">Git Repository</option>
                <option value="lock_ai_sandbox">lock-ai Sandbox / Session</option>
                <option value="lock_ai_host">lock-ai Host</option>
                <option value="tool">Tool Capability</option>
                <option value="url">Link / Documentation</option>
              </select>
            </div>
            <div class="ae-field">
              <label class="ae-label">Target</label>
              <input
                v-model="resourceForm.target"
                type="text"
                class="ae-input mono"
                placeholder="https://github.com/org/repo or sbx-id"
                required
              />
            </div>
            <div class="ae-field">
              <label class="ae-label">Display Label (optional)</label>
              <input
                v-model="resourceForm.label"
                type="text"
                class="ae-input"
                placeholder="Auto-filled from target"
              />
            </div>
            <div style="display: flex; justify-content: flex-end; gap: 8px">
              <button type="button" class="ae-btn" @click="showResourceModal = false">Cancel</button>
              <button type="submit" class="ae-btn ae-btn--primary">Link</button>
            </div>
          </div>
        </form>
      </div>
    </Teleport>
  </div>
</template>

<style scoped>
.git-view {
  display: flex;
  flex-direction: column;
  gap: 16px;
  max-width: 1120px;
  width: 100%;
  margin: 0 auto;
}

.git-stack {
  display: flex;
  flex-direction: column;
  gap: 14px;
}

.git-card {
  display: flex;
  flex-direction: column;
  gap: 12px;
  padding: 16px 18px;
}

.card-head {
  display: flex;
  align-items: flex-start;
  justify-content: space-between;
  gap: 10px;
  flex-wrap: wrap;
}

.card-head-actions {
  display: flex;
  align-items: center;
  gap: 6px;
  flex-wrap: wrap;
}

.git-account-switcher {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  flex-wrap: wrap;
}

.git-account-select {
  min-height: 29px;
  height: 29px;
  padding: 2px 8px;
  font-size: 11.5px;
  max-width: 210px;
}

.account-notice {
  font-size: 11px;
}

/* Integrations-style compact line items */
.line-list {
  display: flex;
  flex-direction: column;
  gap: 6px;
}

.line-item-wrap {
  display: flex;
  flex-direction: column;
}

.line-item {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
  padding: 9px 12px;
  border-radius: var(--ae-radius-sm);
  border: 1px solid var(--ae-border-subtle);
  background: var(--ae-bg-sunken);
  transition: border-color 140ms ease, background-color 140ms ease;
}

.line-item:hover {
  border-color: var(--ae-border-default);
  background: var(--ae-bg-surface-hover);
}

.line-item__left {
  display: flex;
  align-items: center;
  gap: 10px;
  min-width: 0;
  flex: 1;
}

.line-item__copy {
  display: flex;
  flex-direction: column;
  gap: 2px;
  min-width: 0;
  flex: 1;
}

.line-item__title-row {
  display: flex;
  align-items: center;
  gap: 7px;
  flex-wrap: wrap;
  min-width: 0;
}

.line-item__name {
  font-size: 13px;
  font-weight: 600;
  color: var(--ae-text-primary);
  word-break: break-word;
}

.line-item__meta {
  font-size: 11.5px;
  color: var(--ae-text-muted);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.line-item__right {
  display: flex;
  align-items: center;
  justify-content: flex-end;
  gap: 10px;
  flex-shrink: 0;
  flex-wrap: wrap;
}

.line-item__badges {
  display: flex;
  align-items: center;
  justify-content: flex-end;
  gap: 6px;
  flex-wrap: wrap;
}

.line-item__actions {
  display: flex;
  align-items: center;
  justify-content: flex-end;
  gap: 4px;
  flex-shrink: 0;
  flex-wrap: wrap;
}

.changed-toggle-pill {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  cursor: pointer;
  transition: filter 120ms ease;
}

.changed-toggle-pill:hover {
  filter: brightness(1.12);
}

.changed-toggle-pill__chev {
  transition: transform 140ms ease;
}

.changed-toggle-pill__chev--open {
  transform: rotate(180deg);
}

.cli-chip {
  font-size: 10.5px;
  padding: 1px 6px;
  border-radius: var(--ae-radius-xs);
  border: 1px solid var(--ae-border-subtle);
  background: var(--ae-bg-surface);
  color: var(--ae-text-secondary);
}

.card-title {
  margin: 0;
  font-size: 15px;
  font-weight: 650;
}

.card-sub {
  margin: 3px 0 0;
  font-size: 11.5px;
  color: var(--ae-text-muted);
  word-break: break-all;
}

.status-strip {
  display: flex;
  gap: 6px;
  flex-wrap: wrap;
}

.info-row {
  display: flex;
  align-items: baseline;
  gap: 10px;
  font-size: 12px;
}

.info-label {
  color: var(--ae-text-muted);
  min-width: 48px;
}

.info-val {
  color: var(--ae-text-primary);
  word-break: break-all;
}

.action-bar {
  display: flex;
  gap: 8px;
  flex-wrap: wrap;
}

.changed-box {
  padding: 9px 11px;
  border-radius: var(--ae-radius-sm);
  border: 1px solid var(--ae-border-subtle);
  background: var(--ae-bg-sunken);
  display: flex;
  flex-direction: column;
  gap: 4px;
}

.changed-head {
  font-size: 11px;
  color: var(--ae-amber-fg);
  font-weight: 600;
}

.changed-file {
  font-size: 11.5px;
  color: var(--ae-text-secondary);
}

.op-output {
  margin: 0;
  padding: 10px 12px;
  border-radius: var(--ae-radius-sm);
  background: var(--ae-bg-sunken);
  border: 1px solid var(--ae-border-subtle);
  font-size: 11.5px;
  white-space: pre-wrap;
  word-break: break-word;
  max-height: 180px;
  overflow: auto;
}

.git-unhooked {
  padding: 18px 14px;
  border-radius: var(--ae-radius-sm);
  border: 1px dashed var(--ae-border-default);
  background: var(--ae-bg-sunken);
}

.git-loading-state {
  display: flex;
  flex-direction: column;
  gap: 14px;
  padding: 20px 16px;
  border-radius: var(--ae-radius-sm);
  border: 1px solid var(--ae-border-subtle);
  background: var(--ae-bg-sunken);
}

.git-loading-top {
  display: flex;
  align-items: center;
  gap: 12px;
}

.git-spinner {
  width: 20px;
  height: 20px;
  flex-shrink: 0;
  border-radius: 999px;
  border: 2px solid var(--ae-border-default);
  border-top-color: var(--ae-accent-primary);
  animation: git-spin 0.8s linear infinite;
}

.git-loading-copy {
  display: flex;
  flex-direction: column;
  gap: 3px;
  min-width: 0;
}

.git-loading-title {
  font-size: 13px;
  font-weight: 600;
  color: var(--ae-text-primary);
}

.git-loading-sub {
  font-size: 12px;
  word-break: break-word;
}

.git-skeleton-bars {
  display: flex;
  flex-wrap: wrap;
  gap: 8px;
}

.git-skel {
  display: block;
  border-radius: 6px;
  background: linear-gradient(
    90deg,
    rgba(148, 163, 184, 0.08) 0%,
    rgba(148, 163, 184, 0.18) 50%,
    rgba(148, 163, 184, 0.08) 100%
  );
  background-size: 200% 100%;
  animation: git-shimmer 1.4s ease-in-out infinite;
}

.git-skel--pill {
  width: 78px;
  height: 22px;
}

.git-skel--line {
  width: 100%;
  height: 14px;
  margin-top: 2px;
}

@keyframes git-spin {
  to {
    transform: rotate(360deg);
  }
}

@keyframes git-shimmer {
  0% {
    background-position: 200% 0;
  }
  100% {
    background-position: -200% 0;
  }
}

.res-list {
  display: flex;
  flex-direction: column;
  gap: 8px;
}

.res-item {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
  padding: 10px 12px;
  border-radius: var(--ae-radius-sm);
  border: 1px solid var(--ae-border-subtle);
  background: var(--ae-bg-sunken);
  flex-wrap: wrap;
}

.res-item__main {
  display: flex;
  flex-direction: column;
  gap: 4px;
  min-width: 0;
}

.res-item__top {
  display: flex;
  align-items: center;
  gap: 7px;
}

.res-item__label {
  font-size: 13px;
  font-weight: 600;
}

.res-item__target {
  font-size: 11.5px;
  color: var(--ae-text-muted);
  word-break: break-all;
}

.res-item__actions {
  display: flex;
  gap: 6px;
}

.modal-wide {
  max-width: 560px;
  width: min(560px, 94vw);
}

.err-box {
  padding: 9px 11px;
  border-radius: var(--ae-radius-sm);
  background: var(--ae-rose-bg);
  border: 1px solid var(--ae-rose-border);
  color: var(--ae-rose-fg);
  font-size: 12px;
}

@media (max-width: 760px) {
  .git-card {
    padding: 12px;
    gap: 10px;
  }

  .git-account-select {
    min-height: 38px;
    height: auto;
    padding: 6px 10px;
    font-size: 14px;
    max-width: 100%;
  }

  .line-item {
    flex-direction: column;
    align-items: stretch;
    gap: 8px;
    padding: 10px 11px;
  }

  .line-item__actions {
    justify-content: flex-end;
  }
}
</style>
