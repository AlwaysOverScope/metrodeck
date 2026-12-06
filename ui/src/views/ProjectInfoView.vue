<script setup lang="ts">
import { computed, nextTick, ref, watch } from 'vue';
import { useRouter } from 'vue-router';
import { useAppStore } from '@/stores/app';
import {
  formatKind,
  type DiscoveredRepo,
  type FilePreviewResponse,
  type FsEntry,
  type ProjectInfraBinding,
  type ProjectSecretSpec,
  type ProjectWorkspaceInfo,
  type SecretInjectionMode,
  type SecretKind,
  type SecretSource,
  type SessionAllocationMode,
} from '@/types/protocol';
import { renderMarkdown } from '@/utils/markdown';
import AeDrawer from '@/components/AeDrawer.vue';
import AeAllocationModePicker from '@/components/AeAllocationModePicker.vue';
import { copyTextWithToast, openContextMenu, type ContextMenuItem } from '@/composables/useContextMenu';

const app = useAppStore();
const router = useRouter();

const activeProject = computed(() => app.activeProject ?? app.projects[0] ?? null);
const closingResources = ref(false);

const activeProjectAgentCount = computed(() => {
  const pid = activeProject.value?.id;
  if (!pid) return 0;
  return app.agents.filter((a) => a.project_id === pid).length;
});

const activeProjectBrowserTabCount = computed(() => {
  const pid = activeProject.value?.id;
  if (!pid) return 0;
  return app.browserTabs.filter((t) => t.project_id === pid).length;
});

async function handleCloseProjectResources() {
  const proj = activeProject.value;
  if (!proj || closingResources.value) return;
  closingResources.value = true;
  try {
    await app.closeProjectResources(proj.id);
  } catch (err) {
    app.addToast('danger', 'Failed to close project resources', err instanceof Error ? err.message : String(err));
  } finally {
    closingResources.value = false;
  }
}

function openRepoContextMenu(ev: MouseEvent, repo: DiscoveredRepo) {
  const items: ContextMenuItem[] = [
    {
      id: 'open-folder',
      label: 'Open Folder Here',
      icon: 'folder',
      action: () => navigateTo(repo.rel_path),
    },
    {
      id: 'open-code',
      label: 'Inspect in Code & Diffs',
      icon: 'code',
      action: () => void router.push('/code'),
    },
  ];
  if (!app.platform?.is_mobile) {
    items.push({
      id: 'open-vscode',
      label: 'Open in VS Code',
      icon: 'external',
      action: () =>
        void app.openInVsCode({
          project_id: activeProject.value?.id,
          path: repo.abs_path,
          mode: 'desktop',
        }),
    });
  }
  items.push(
    {
      id: 'copy-abs',
      label: 'Copy Full Path',
      icon: 'copy',
      separatorBefore: true,
      action: () => void copyTextWithToast(repo.abs_path, 'Repository Path', app.addToast),
    },
    ...(repo.remote_url
      ? [
          {
            id: 'copy-remote',
            label: 'Copy Remote URL',
            icon: 'copy' as const,
            action: () => void copyTextWithToast(repo.remote_url!, 'Remote URL', app.addToast),
          },
        ]
      : [])
  );
  openContextMenu(ev, {
    title: repo.name,
    subtitle: repo.branch ? `${repo.branch} · ${repo.rel_path || './'}` : repo.rel_path || './',
    items,
  });
}

function openFsEntryContextMenu(ev: MouseEvent, entry: FsEntry) {
  const basePath = info.value?.local_path?.replace(/\/+$/, '') || '';
  const absPath = basePath ? `${basePath}/${entry.rel_path}` : entry.rel_path;
  const items: ContextMenuItem[] = [
    {
      id: 'open-entry',
      label: entry.kind === 'dir' ? 'Open Folder' : 'Preview File',
      icon: entry.kind === 'dir' ? 'folder' : 'open',
      action: () => openEntry(entry),
    },
  ];
  if (!app.platform?.is_mobile && basePath) {
    items.push({
      id: 'open-vscode',
      label: 'Open in VS Code',
      icon: 'external',
      action: () =>
        void app.openInVsCode({
          project_id: activeProject.value?.id,
          path: absPath,
          mode: 'desktop',
        }),
    });
  }
  items.push(
    {
      id: 'copy-rel',
      label: 'Copy Relative Path',
      icon: 'copy',
      separatorBefore: true,
      action: () => void copyTextWithToast(entry.rel_path, 'Relative Path', app.addToast),
    },
    ...(basePath
      ? [
          {
            id: 'copy-abs',
            label: 'Copy Full Path',
            icon: 'folder' as const,
            action: () => void copyTextWithToast(absPath, 'Full Path', app.addToast),
          },
        ]
      : [])
  );
  openContextMenu(ev, {
    title: entry.name,
    subtitle: entry.rel_path,
    items,
  });
}

const info = ref<ProjectWorkspaceInfo | null>(null);
const loading = ref(true);
const loadError = ref<string | null>(null);
const currentSubpath = ref('');
const filterQuery = ref('');
const copiedPath = ref(false);
const copiedNotesPath = ref(false);

const notesSavePath = computed(() => {
  if (info.value?.notes_dir) return info.value.notes_dir;
  if (info.value?.is_local && info.value?.exists && info.value?.local_path) {
    return `${info.value.local_path.replace(/\/+$/, '')}/.metrodeck/notes`;
  }
  return null;
});

// File Preview Drawer
const previewFile = ref<FilePreviewResponse | null>(null);
const loadingFile = ref(false);
const fileError = ref<string | null>(null);
const copiedFile = ref(false);

async function fetchWorkspaceInfo(subpath = '') {
  const proj = activeProject.value;
  if (!proj) {
    info.value = null;
    return;
  }
  loading.value = true;
  loadError.value = null;
  try {
    const data = await app.projectWorkspaceInfo(proj.id, subpath || undefined);
    info.value = data;
    currentSubpath.value = data.current_subpath;
    filterQuery.value = '';
  } catch (err) {
    loadError.value = err instanceof Error ? err.message : String(err);
  } finally {
    loading.value = false;
  }
}

// Multi-Infra Bindings per Project
const draftDefaultInfraId = ref<string | null>(null);
const draftBindings = ref<ProjectInfraBinding[]>([]);
const addInfraSelectId = ref('');
const savingInfras = ref(false);

function syncInfraDraftsFromProject() {
  const proj = activeProject.value;
  if (!proj) {
    draftDefaultInfraId.value = null;
    draftBindings.value = [];
    return;
  }
  draftDefaultInfraId.value = proj.default_infra_id ?? null;
  draftBindings.value = (proj.infra_bindings ?? []).map((b) => ({
    infra_id: b.infra_id,
    label: b.label ?? null,
    workspace_path: b.workspace_path ?? null,
    allocation_mode: b.allocation_mode ?? null,
    tags: b.tags ? [...b.tags] : [],
  }));
}

watch(
  () => [activeProject.value?.id, activeProject.value?.updated_at],
  () => {
    syncInfraDraftsFromProject();
  },
  { immediate: true }
);

const availableInfrasToBind = computed(() => {
  const boundIds = new Set(draftBindings.value.map((b) => b.infra_id));
  return app.managedInfras.filter((inf) => !boundIds.has(inf.id));
});

function infraNameById(infraId: string): string {
  const found = app.managedInfras.find((i) => i.id === infraId);
  return found ? found.name : infraId;
}

function addInfraBinding() {
  const id = addInfraSelectId.value;
  if (!id) return;
  if (draftBindings.value.some((b) => b.infra_id === id)) return;
  const inf = app.managedInfras.find((i) => i.id === id);
  draftBindings.value.push({
    infra_id: id,
    label: inf?.name ?? null,
    workspace_path: null,
    allocation_mode: inf?.allocation_mode ?? null,
    tags: [],
  });
  if (!draftDefaultInfraId.value) {
    draftDefaultInfraId.value = id;
  }
  addInfraSelectId.value = '';
}

function removeInfraBinding(infraId: string) {
  draftBindings.value = draftBindings.value.filter((b) => b.infra_id !== infraId);
  if (draftDefaultInfraId.value === infraId) {
    draftDefaultInfraId.value = draftBindings.value[0]?.infra_id ?? null;
  }
}

async function saveProjectInfras() {
  const proj = activeProject.value;
  if (!proj) return;
  savingInfras.value = true;
  try {
    await app.updateProjectInfras(proj.id, {
      default_infra_id: draftDefaultInfraId.value,
      infra_bindings: draftBindings.value.map((b) => ({
        infra_id: b.infra_id,
        label: b.label || null,
        workspace_path: b.workspace_path?.trim() || null,
        allocation_mode: (b.allocation_mode || null) as SessionAllocationMode | null,
        tags: b.tags ?? [],
      })),
    });
  } catch (err) {
    app.addToast('danger', 'Failed to update project Machines', String(err));
  } finally {
    savingInfras.value = false;
  }
}

// Project & Cross-Project Secrets Vault
const showAddSecretForm = ref(false);
const showAllSharedSecrets = ref(false);
const savingSecret = ref(false);
const verifyingSecretId = ref<string | null>(null);
const deletingSecretId = ref<string | null>(null);
const confirmDeleteSecretId = ref<string | null>(null);
let confirmDeleteSecretTimer: ReturnType<typeof setTimeout> | null = null;
const secretForm = ref<{
  name: string;
  description: string;
  kind: SecretKind;
  source: SecretSource;
  injection_mode: SecretInjectionMode;
  env_var_name: string;
  external_ref: string;
  raw_value: string;
  ssh_host_hint: string;
  require_approval: boolean;
  is_shared_vault: boolean;
  shared_with_projects: string[];
}>({
  name: '',
  description: '',
  kind: 'ssh_key',
  source: 'one_password',
  injection_mode: 'host_broker_only',
  env_var_name: '',
  external_ref: '',
  raw_value: '',
  ssh_host_hint: '',
  require_approval: false,
  is_shared_vault: false,
  shared_with_projects: [],
});

const otherProjects = computed(() => {
  const pid = activeProject.value?.id;
  return app.projects.filter((p) => p.id !== pid);
});

const projectSecretsVisible = computed<ProjectSecretSpec[]>(() => {
  const pid = activeProject.value?.id;
  if (!pid) return [];
  if (showAllSharedSecrets.value) return app.projectSecrets;
  return app.projectSecrets.filter(
    (s) =>
      s.owner_project_id === pid ||
      s.owner_project_id === null ||
      s.shared_with_projects.includes(pid)
  );
});

function projectNameById(id: string | null | undefined): string {
  if (!id) return 'Shared Vault';
  return app.projects.find((p) => p.id === id)?.name ?? id;
}

const externalCliBadges = computed(() => [
  { key: 'op', label: 'op (1Password)', installed: app.externalSecretClis.one_password },
  { key: 'bw', label: 'bw (Bitwarden)', installed: app.externalSecretClis.bitwarden },
  { key: 'vault', label: 'vault (HashiCorp)', installed: app.externalSecretClis.hashicorp_vault },
  { key: 'infisical', label: 'infisical', installed: app.externalSecretClis.infisical },
]);

function secretKindLabel(k: SecretKind): string {
  switch (k) {
    case 'ssh_key':
      return 'SSH Key';
    case 'api_token':
      return 'API Token';
    case 'env_var':
      return 'Env Var';
    case 'certificate':
      return 'Certificate';
    default:
      return 'Generic';
  }
}

function secretSourceLabel(s: SecretSource): string {
  switch (s) {
    case 'one_password':
      return '1Password';
    case 'bitwarden':
      return 'Bitwarden';
    case 'hashicorp_vault':
      return 'Vault';
    case 'infisical':
      return 'Infisical';
    case 'host_env':
      return 'Host Env';
    default:
      return 'Local Vault';
  }
}

function secretModeLabel(m: SecretInjectionMode): string {
  switch (m) {
    case 'host_broker_only':
      return 'Host-Brokered';
    case 'ssh_agent_forward':
      return 'Scoped ssh-agent';
    case 'scoped_agent_env':
      return 'Scoped Env';
  }
}

function onPickBitwardenProjectSecret(ev: Event) {
  const val = (ev.target as HTMLSelectElement).value;
  const picked = app.bitwardenSmSecrets.find((s) => s.ref_by_key === val);
  if (picked) {
    secretForm.value.external_ref = picked.ref_by_key;
    if (!secretForm.value.name.trim()) secretForm.value.name = picked.key;
    if (!secretForm.value.env_var_name.trim()) secretForm.value.env_var_name = picked.key;
  }
}

function externalRefPlaceholder(src: SecretSource): string {
  switch (src) {
    case 'one_password':
      return 'op://Homelab/ProdVM/private_key';
    case 'bitwarden':
      return 'bws://PROD_VM_SSH_KEY or bw://ProdVM-SSH#notes';
    case 'hashicorp_vault':
      return 'vault://secret/prod/vm#ssh_key';
    case 'infisical':
      return 'infisical://prod/VM_SSH_KEY';
    case 'host_env':
      return 'env://PROD_VM_SSH_KEY';
    default:
      return '';
  }
}

function onSecretKindChange() {
  if (secretForm.value.kind === 'ssh_key') {
    secretForm.value.injection_mode = 'host_broker_only';
  } else if (secretForm.value.kind === 'env_var' || secretForm.value.kind === 'api_token') {
    secretForm.value.injection_mode = 'scoped_agent_env';
  }
}

function toggleShareProject(projId: string) {
  const list = secretForm.value.shared_with_projects;
  const idx = list.indexOf(projId);
  if (idx >= 0) {
    list.splice(idx, 1);
  } else {
    list.push(projId);
  }
}

async function submitNewSecret() {
  const proj = activeProject.value;
  if (!proj || savingSecret.value) return;
  const name = secretForm.value.name.trim();
  if (!name) {
    app.addToast('warning', 'Secret name required');
    return;
  }
  if (secretForm.value.source === 'local_vault' && !secretForm.value.raw_value.trim()) {
    app.addToast('warning', 'Enter a secret value for Local Vault storage');
    return;
  }
  if (secretForm.value.source !== 'local_vault' && !secretForm.value.external_ref.trim()) {
    app.addToast('warning', 'Enter an external secret reference URI');
    return;
  }

  savingSecret.value = true;
  try {
    await app.createProjectSecret({
      name,
      description: secretForm.value.description.trim() || undefined,
      owner_project_id: secretForm.value.is_shared_vault ? null : proj.id,
      shared_with_projects: secretForm.value.shared_with_projects,
      kind: secretForm.value.kind,
      source: secretForm.value.source,
      injection_mode: secretForm.value.injection_mode,
      env_var_name:
        secretForm.value.injection_mode === 'scoped_agent_env'
          ? secretForm.value.env_var_name.trim() || undefined
          : undefined,
      external_ref:
        secretForm.value.source !== 'local_vault'
          ? secretForm.value.external_ref.trim()
          : undefined,
      value:
        secretForm.value.source === 'local_vault'
          ? secretForm.value.raw_value
          : undefined,
      ssh_host_hint: secretForm.value.ssh_host_hint.trim() || undefined,
      require_approval: secretForm.value.require_approval,
    });
    secretForm.value.name = '';
    secretForm.value.description = '';
    secretForm.value.env_var_name = '';
    secretForm.value.external_ref = '';
    secretForm.value.raw_value = '';
    secretForm.value.ssh_host_hint = '';
    secretForm.value.shared_with_projects = [];
    secretForm.value.is_shared_vault = false;
    showAddSecretForm.value = false;
  } catch (err) {
    app.addToast('danger', 'Failed to save secret', err instanceof Error ? err.message : String(err));
  } finally {
    savingSecret.value = false;
  }
}

async function handleVerifySecret(id: string) {
  verifyingSecretId.value = id;
  try {
    await app.verifyProjectSecret(id);
  } finally {
    verifyingSecretId.value = null;
  }
}

async function handleDeleteSecret(id: string) {
  if (confirmDeleteSecretId.value !== id) {
    confirmDeleteSecretId.value = id;
    if (confirmDeleteSecretTimer) clearTimeout(confirmDeleteSecretTimer);
    confirmDeleteSecretTimer = setTimeout(() => {
      if (confirmDeleteSecretId.value === id) confirmDeleteSecretId.value = null;
    }, 3500);
    return;
  }
  confirmDeleteSecretId.value = null;
  deletingSecretId.value = id;
  try {
    await app.deleteProjectSecret(id);
  } finally {
    deletingSecretId.value = null;
  }
}

async function toggleGrantToCurrentProject(secret: ProjectSecretSpec) {
  const pid = activeProject.value?.id;
  if (!pid || secret.owner_project_id === pid || secret.owner_project_id === null) return;
  const current = new Set(secret.shared_with_projects);
  if (current.has(pid)) {
    current.delete(pid);
  } else {
    current.add(pid);
  }
  await app.updateProjectSecret(secret.id, {
    shared_with_projects: Array.from(current),
  });
}

// Inline Project Rename
const renamingProject = ref(false);
const renameDraft = ref('');
const savingRename = ref(false);
const renameInputEl = ref<HTMLInputElement | null>(null);

function startProjectRename() {
  const proj = activeProject.value;
  if (!proj) return;
  renameDraft.value = proj.name;
  renamingProject.value = true;
  void nextTick(() => {
    renameInputEl.value?.focus();
    renameInputEl.value?.select();
  });
}

function cancelProjectRename() {
  renamingProject.value = false;
  renameDraft.value = '';
}

async function commitProjectRename() {
  const proj = activeProject.value;
  if (!proj || savingRename.value) return;
  const nextName = renameDraft.value.trim();
  if (!nextName || nextName === proj.name) {
    cancelProjectRename();
    return;
  }
  savingRename.value = true;
  try {
    await app.updateProject(proj.id, { name: nextName });
    renamingProject.value = false;
  } catch (err) {
    app.addToast('danger', 'Failed to rename project', err instanceof Error ? err.message : String(err));
  } finally {
    savingRename.value = false;
  }
}

watch(
  () => activeProject.value?.id,
  (id) => {
    currentSubpath.value = '';
    previewFile.value = null;
    cancelProjectRename();
    info.value = null;
    if (id) {
      loading.value = true;
      void fetchWorkspaceInfo('');
    } else {
      loading.value = false;
    }
  },
  { immediate: true }
);

function navigateTo(subpath: string) {
  void fetchWorkspaceInfo(subpath);
}

function navigateUp() {
  if (!currentSubpath.value) return;
  const parts = currentSubpath.value.split('/').filter(Boolean);
  parts.pop();
  navigateTo(parts.join('/'));
}

async function openEntry(entry: FsEntry) {
  if (entry.kind === 'dir') {
    navigateTo(entry.rel_path);
    return;
  }
  const proj = activeProject.value;
  if (!proj) return;
  loadingFile.value = true;
  fileError.value = null;
  previewFile.value = {
    name: entry.name,
    rel_path: entry.rel_path,
    size_bytes: entry.size_bytes ?? 0,
    is_binary: false,
    truncated: false,
    content: '',
  };
  try {
    previewFile.value = await app.projectReadFile(proj.id, entry.rel_path);
  } catch (err) {
    fileError.value = err instanceof Error ? err.message : String(err);
  } finally {
    loadingFile.value = false;
  }
}

const filteredEntries = computed(() => {
  const list = info.value?.entries ?? [];
  const q = filterQuery.value.trim().toLowerCase();
  if (!q) return list;
  return list.filter((e) => e.name.toLowerCase().includes(q));
});

const dirCount = computed(() => (info.value?.entries ?? []).filter((e) => e.kind === 'dir').length);
const fileCount = computed(() => (info.value?.entries ?? []).filter((e) => e.kind !== 'dir').length);

const readmeHtml = computed(() =>
  info.value?.readme?.content ? renderMarkdown(info.value.readme.content) : ''
);

const previewIsMarkdown = computed(() =>
  Boolean(previewFile.value?.name.toLowerCase().endsWith('.md'))
);

const previewMarkdownHtml = computed(() =>
  previewFile.value && previewIsMarkdown.value ? renderMarkdown(previewFile.value.content) : ''
);

function isCurrentRepo(repo: DiscoveredRepo): boolean {
  return currentSubpath.value === repo.rel_path;
}

function shortRemote(url?: string | null): string {
  if (!url) return '';
  return url
    .replace(/^https?:\/\//, '')
    .replace(/^ssh:\/\/git@/, '')
    .replace(/^git@/, '')
    .replace(/\.git$/, '')
    .replace(':', '/');
}

function formatBytes(bytes?: number | null): string {
  if (bytes == null) return '—';
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
}

async function copyLocalPath() {
  const path = info.value?.local_path || activeProject.value?.workspace_seed;
  if (!path) return;
  try {
    await navigator.clipboard.writeText(path);
    copiedPath.value = true;
    setTimeout(() => {
      copiedPath.value = false;
    }, 1500);
  } catch {
    app.addToast('info', 'Copy manually', path);
  }
}

async function copyNotesPath() {
  const path = notesSavePath.value;
  if (!path) return;
  try {
    await navigator.clipboard.writeText(path);
    copiedNotesPath.value = true;
    setTimeout(() => {
      copiedNotesPath.value = false;
    }, 1500);
  } catch {
    app.addToast('info', 'Copy manually', path);
  }
}

async function copyPreviewContent() {
  if (!previewFile.value?.content) return;
  try {
    await navigator.clipboard.writeText(previewFile.value.content);
    copiedFile.value = true;
    setTimeout(() => {
      copiedFile.value = false;
    }, 1500);
  } catch {
    // ignore
  }
}
</script>

<template>
  <div class="pinfo-view">
    <!-- Top Header -->
    <header class="ae-page-header">
      <div class="pinfo-head-left">
        <h1 class="ae-page-title">Project Info</h1>
        <template v-if="activeProject">
          <form
            v-if="renamingProject"
            class="pinfo-rename-form"
            @submit.prevent="commitProjectRename"
          >
            <input
              ref="renameInputEl"
              v-model="renameDraft"
              type="text"
              class="ae-input pinfo-rename-input"
              placeholder="Project name"
              aria-label="Project name"
              :disabled="savingRename"
              @keydown.esc.prevent="cancelProjectRename"
            />
            <button
              type="submit"
              class="ae-btn ae-btn--primary ae-btn--sm"
              :disabled="savingRename || !renameDraft.trim()"
            >
              {{ savingRename ? 'Saving…' : 'Save' }}
            </button>
            <button
              type="button"
              class="ae-btn ae-btn--ghost ae-btn--sm"
              :disabled="savingRename"
              @click="cancelProjectRename"
            >
              Cancel
            </button>
          </form>
          <template v-else>
            <span
              class="ae-pill ae-pill--cyan pinfo-name-pill"
              title="Double-click to rename"
              @dblclick="startProjectRename"
            >
              {{ activeProject.name }}
            </span>
            <button
              type="button"
              class="ae-btn ae-btn--ghost ae-btn--sm"
              title="Rename project"
              @click="startProjectRename"
            >
              <svg viewBox="0 0 16 16" width="12" height="12" fill="none" aria-hidden="true">
                <path d="M11.3 2.5a1.5 1.5 0 0 1 2.2 2.1l-7.2 7.3-3 .8.8-3 7.2-7.2Z" stroke="currentColor" stroke-width="1.35" stroke-linejoin="round" />
              </svg>
              Rename
            </button>
          </template>
        </template>
      </div>

      <div class="pinfo-head-actions">
        <button
          v-if="activeProject"
          type="button"
          class="ae-btn ae-btn--ghost ae-btn--sm"
          :disabled="loading"
          @click="fetchWorkspaceInfo(currentSubpath)"
        >
          {{ loading ? 'Scanning…' : 'Refresh' }}
        </button>
        <button
          type="button"
          class="ae-btn ae-btn--sm"
          @click="router.push('/')"
        >
          Workspace →
        </button>
      </div>
    </header>

    <!-- No Projects Yet -->
    <div v-if="!activeProject" class="ae-empty">
      No project selected yet. Create a project in <strong>Workspace</strong> to inspect its local
      folder and repositories.
    </div>

    <template v-else>
      <!-- Location & Folder Summary Card -->
      <section class="ae-card location-card">
        <div class="location-top">
          <div class="location-badges">
            <span
              class="ae-pill"
              :class="
                loading && !info
                  ? 'ae-pill--cyan'
                  : info?.is_local && info?.exists
                    ? 'ae-pill--emerald'
                    : info?.is_local
                      ? 'ae-pill--amber'
                      : ''
              "
            >
              <span
                class="ae-beacon"
                :class="{ 'ae-beacon--live': loading && !info }"
                :style="{
                  background:
                    loading && !info
                      ? 'var(--ae-cyan-fg)'
                      : info?.is_local && info?.exists
                        ? 'var(--ae-emerald-fg)'
                        : info?.is_local
                          ? 'var(--ae-amber-fg)'
                          : 'var(--ae-text-muted)',
                  width: '6px',
                  height: '6px',
                }"
              />
              {{
                loading && !info
                  ? 'Scanning Workspace…'
                  : info?.is_local && info?.exists
                    ? 'Local Folder'
                    : info?.is_local
                      ? 'Local Path Missing'
                      : 'Remote / No Local Folder'
              }}
            </span>
            <span v-if="activeProject.default_host_id" class="ae-pill mono">
              machine: {{ activeProject.default_host_id }}
            </span>
          </div>

          <button
            v-if="info?.local_path || activeProject.workspace_seed"
            type="button"
            class="ae-btn ae-btn--ghost ae-btn--sm"
            @click="copyLocalPath"
          >
            {{ copiedPath ? 'Copied' : 'Copy Path' }}
          </button>
        </div>

        <div class="location-path-row">
          <svg viewBox="0 0 20 20" width="18" height="18" fill="none" class="folder-hero-icon" aria-hidden="true">
            <path
              d="M2.5 5.2c0-.9.7-1.7 1.7-1.7h4l1.7 1.8h6c.9 0 1.6.7 1.6 1.6v7.9c0 .9-.7 1.7-1.6 1.7H4.2c-.9 0-1.7-.8-1.7-1.7V5.2Z"
              stroke="currentColor"
              stroke-width="1.5"
              stroke-linejoin="round"
            />
          </svg>
          <span class="location-path mono">
            {{ info?.local_path || activeProject.workspace_seed || 'No workspace folder configured' }}
          </span>
        </div>

        <div v-if="notesSavePath" class="notes-path-row">
          <svg viewBox="0 0 20 20" width="16" height="16" fill="none" class="notes-hero-icon" aria-hidden="true">
            <path
              d="M4.5 3.5h8.2L15.5 6.3v10.2a1 1 0 0 1-1 1h-10a1 1 0 0 1-1-1v-12a1 1 0 0 1 1-1Z"
              stroke="currentColor"
              stroke-width="1.45"
              stroke-linejoin="round"
            />
            <path d="M12.2 3.5V6.5H15.5M6.8 10h6.4M6.8 13.2h4.6" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" />
          </svg>
          <span class="notes-path-label">Scratchpad Notes</span>
          <span class="notes-path-val mono">{{ notesSavePath }}</span>
          <div class="notes-path-actions">
            <button
              type="button"
              class="ae-btn ae-btn--ghost ae-btn--sm"
              @click="copyNotesPath"
            >
              {{ copiedNotesPath ? 'Copied' : 'Copy' }}
            </button>
            <button
              type="button"
              class="ae-btn ae-btn--ghost ae-btn--sm"
              @click="router.push('/projects')"
            >
              Open →
            </button>
          </div>
        </div>

        <p v-if="activeProject.description" class="location-desc">
          {{ activeProject.description }}
        </p>

        <div v-if="loadError" class="err-strip">{{ loadError }}</div>
      </section>

      <!-- Bound Stations (Multi-Station per Project) -->
      <section class="ae-card" style="display: flex; flex-direction: column; gap: 12px">
        <div style="display: flex; align-items: center; justify-content: space-between; gap: 10px; flex-wrap: wrap">
          <div>
            <div style="display: flex; align-items: center; gap: 8px">
              <strong style="font-size: 14px">Bound Machines (Multi-Machine)</strong>
              <span class="ae-pill ae-pill--cyan">{{ draftBindings.length }} bound</span>
            </div>
            <div class="muted" style="font-size: 12px; margin-top: 2px">
              Attach one or more Machines to this project. When 2+ Machines are bound, the New Session picker lets you choose where each agent runs.
            </div>
          </div>
          <div style="display: flex; gap: 6px; align-items: center">
            <button
              type="button"
              class="ae-btn ae-btn--ghost ae-btn--sm"
              @click="router.push('/infra')"
            >
              Manage Machines →
            </button>
            <button
              type="button"
              class="ae-btn ae-btn--primary ae-btn--sm"
              :disabled="savingInfras"
              @click="saveProjectInfras"
            >
              {{ savingInfras ? 'Saving…' : 'Save Machines' }}
            </button>
          </div>
        </div>

        <div v-if="draftBindings.length === 0" class="muted" style="font-size: 12px">
          Using default active Machine. Bind additional Machines below to route sessions across multiple machines or control planes.
        </div>

        <div v-else style="display: flex; flex-direction: column; gap: 8px">
          <div
            v-for="b in draftBindings"
            :key="b.infra_id"
            class="binding-row-grid"
          >
            <div style="display: flex; align-items: center; gap: 6px; min-width: 0">
              <strong style="font-size: 12.5px; overflow: hidden; text-overflow: ellipsis; white-space: nowrap">
                {{ infraNameById(b.infra_id) }}
              </strong>
              <span
                v-if="draftDefaultInfraId === b.infra_id"
                class="ae-pill ae-pill--emerald"
              >
                Default
              </span>
            </div>

            <input
              v-model="b.workspace_path"
              type="text"
              class="ae-input mono binding-path-input"
              placeholder="Optional workspace path on this Machine"
            />

            <AeAllocationModePicker
              v-model="b.allocation_mode"
              allow-default
              compact
            />

            <div style="display: flex; gap: 4px">
              <button
                v-if="draftDefaultInfraId !== b.infra_id"
                type="button"
                class="ae-btn ae-btn--ghost ae-btn--sm"
                @click="draftDefaultInfraId = b.infra_id"
              >
                Set Default
              </button>
              <button
                type="button"
                class="ae-btn ae-btn--ghost ae-btn--sm"
                @click="removeInfraBinding(b.infra_id)"
              >
                ×
              </button>
            </div>
          </div>
        </div>

        <div
          v-if="availableInfrasToBind.length > 0"
          style="display: flex; gap: 8px; align-items: center; flex-wrap: wrap"
        >
          <select v-model="addInfraSelectId" class="ae-select" style="max-width: 280px">
            <option value="">Select Machine to bind to this project…</option>
            <option
              v-for="inf in availableInfrasToBind"
              :key="inf.id"
              :value="inf.id"
            >
              {{ inf.name }} ({{ inf.mode }})
            </option>
          </select>
          <button
            type="button"
            class="ae-btn ae-btn--sm"
            :disabled="!addInfraSelectId"
            @click="addInfraBinding"
          >
            + Bind Machine
          </button>
        </div>
        <div v-else-if="app.managedInfras.length === 0" class="muted" style="font-size: 11.5px">
          No Managed Machines registered yet — add one in <strong>Machines</strong> to enable multi-Machine routing.
        </div>
      </section>

      <!-- Project & Cross-Project Secrets Vault -->
      <section class="ae-card" style="display: flex; flex-direction: column; gap: 12px; padding: 14px 16px">
        <div style="display: flex; align-items: center; justify-content: space-between; gap: 10px; flex-wrap: wrap">
          <div>
            <div class="overline">Project Secrets &amp; Cross-Project Access</div>
            <div class="muted" style="font-size: 12px">
              SSH keys, VM credentials, and API tokens. Raw secrets stay in the host vault or resolve lazily from 1Password / Bitwarden / Vault / Infisical — never synced in plaintext.
            </div>
          </div>
          <div style="display: flex; gap: 6px; align-items: center; flex-wrap: wrap">
            <label
              v-if="app.projects.length > 1"
              style="display: inline-flex; align-items: center; gap: 5px; font-size: 11.5px; cursor: pointer"
              class="muted"
            >
              <input v-model="showAllSharedSecrets" type="checkbox" />
              Show other projects' secrets
            </label>
            <button
              type="button"
              class="ae-btn ae-btn--primary ae-btn--sm"
              @click="showAddSecretForm = !showAddSecretForm"
            >
              {{ showAddSecretForm ? 'Cancel' : '+ Add Secret / Ref' }}
            </button>
          </div>
        </div>

        <!-- Detected External Secret Manager CLIs on Host -->
        <div
          style="display: flex; align-items: center; gap: 6px; flex-wrap: wrap; font-size: 11px"
        >
          <span class="muted">Host secret CLIs:</span>
          <span
            v-for="cli in externalCliBadges"
            :key="cli.key"
            class="ae-pill"
            :class="cli.installed ? 'ae-pill--emerald' : ''"
            style="font-size: 10.5px"
          >
            {{ cli.label }} {{ cli.installed ? '✓' : '—' }}
          </span>
        </div>

        <!-- Add Secret / External Reference Form -->
        <div
          v-if="showAddSecretForm"
          style="
            display: flex;
            flex-direction: column;
            gap: 10px;
            padding: 12px;
            border-radius: 10px;
            border: 1px solid var(--ae-border-subtle);
            background: var(--ae-bg-elevated, rgba(255, 255, 255, 0.02));
          "
        >
          <div class="ae-grid-2">
            <div class="ae-field">
              <label class="ae-label">Secret Name</label>
              <input
                v-model="secretForm.name"
                type="text"
                class="ae-input"
                placeholder="e.g. Prod VM Deploy SSH Key"
              />
            </div>
            <div class="ae-field">
              <label class="ae-label">Kind</label>
              <select v-model="secretForm.kind" class="ae-select" @change="onSecretKindChange">
                <option value="ssh_key">SSH Key (VM / Server Access)</option>
                <option value="api_token">API Token</option>
                <option value="env_var">Environment Variable</option>
                <option value="certificate">TLS / Client Certificate</option>
                <option value="generic">Generic Secret</option>
              </select>
            </div>
          </div>

          <div class="ae-grid-2">
            <div class="ae-field">
              <label class="ae-label">Storage / External Secret Manager</label>
              <select v-model="secretForm.source" class="ae-select">
                <option value="one_password">1Password CLI (op://)</option>
                <option value="bitwarden">Bitwarden (bws:// / bw://)</option>
                <option value="hashicorp_vault">HashiCorp Vault (vault://)</option>
                <option value="infisical">Infisical CLI (infisical://)</option>
                <option value="host_env">Host Environment Var (env://)</option>
                <option value="local_vault">Local Host Vault (0600 file)</option>
              </select>
            </div>
            <div class="ae-field">
              <label class="ae-label">Injection / Security Boundary</label>
              <select v-model="secretForm.injection_mode" class="ae-select">
                <option value="host_broker_only">Host-Brokered Only (Recommended for SSH — never in agent env)</option>
                <option value="ssh_agent_forward">Scoped ssh-agent Socket (no raw key exposure)</option>
                <option value="scoped_agent_env">Scoped Agent Env Var (only authorized project sessions)</option>
              </select>
            </div>
          </div>

          <div v-if="secretForm.source !== 'local_vault'" class="ae-field">
            <label class="ae-label">External Secret Reference URI (safe to sync across devices)</label>
            <select
              v-if="secretForm.source === 'bitwarden' && app.bitwardenSmSecrets.length > 0"
              class="ae-select mono"
              style="margin-bottom: 6px"
              :value="app.bitwardenSmSecrets.some((s) => s.ref_by_key === secretForm.external_ref) ? secretForm.external_ref : ''"
              @change="onPickBitwardenProjectSecret"
            >
              <option value="">Pick from Bitwarden Secrets Manager…</option>
              <option v-for="sec in app.bitwardenSmSecrets" :key="sec.id" :value="sec.ref_by_key">
                {{ sec.key }} ({{ sec.ref_by_key }})
              </option>
            </select>
            <input
              v-model="secretForm.external_ref"
              type="text"
              class="ae-input mono"
              :placeholder="externalRefPlaceholder(secretForm.source)"
            />
          </div>
          <div v-else class="ae-field">
            <label class="ae-label">Secret Value (stored strictly in host 0600 vault, never displayed again)</label>
            <textarea
              v-model="secretForm.raw_value"
              rows="3"
              class="ae-input mono"
              placeholder="Paste SSH private key or secret token…"
            />
          </div>

          <div class="ae-grid-2">
            <div v-if="secretForm.injection_mode === 'scoped_agent_env'" class="ae-field">
              <label class="ae-label">Environment Variable Name</label>
              <input
                v-model="secretForm.env_var_name"
                type="text"
                class="ae-input mono"
                placeholder="e.g. DEPLOY_API_TOKEN"
              />
            </div>
            <div v-if="secretForm.kind === 'ssh_key'" class="ae-field">
              <label class="ae-label">SSH Host Hint (Optional)</label>
              <input
                v-model="secretForm.ssh_host_hint"
                type="text"
                class="ae-input mono"
                placeholder="ubuntu@10.0.0.50:22"
              />
            </div>
          </div>

          <!-- Cross-Project Sharing -->
          <div style="display: flex; flex-direction: column; gap: 6px">
            <div style="display: flex; align-items: center; gap: 14px; flex-wrap: wrap; font-size: 12px">
              <label style="display: inline-flex; align-items: center; gap: 5px; cursor: pointer">
                <input v-model="secretForm.is_shared_vault" type="checkbox" />
                Save in <strong>Global Shared Vault</strong> (accessible to all projects)
              </label>
              <label style="display: inline-flex; align-items: center; gap: 5px; cursor: pointer">
                <input v-model="secretForm.require_approval" type="checkbox" />
                Require human approval before agent use
              </label>
            </div>

            <div
              v-if="!secretForm.is_shared_vault && otherProjects.length > 0"
              style="display: flex; align-items: center; gap: 8px; flex-wrap: wrap; font-size: 11.5px"
            >
              <span class="muted">Also grant read/use access to projects:</span>
              <label
                v-for="op in otherProjects"
                :key="op.id"
                style="display: inline-flex; align-items: center; gap: 4px; cursor: pointer"
              >
                <input
                  type="checkbox"
                  :checked="secretForm.shared_with_projects.includes(op.id)"
                  @change="toggleShareProject(op.id)"
                />
                <span>{{ op.name }}</span>
              </label>
            </div>
          </div>

          <div style="display: flex; justify-content: flex-end; gap: 8px">
            <button type="button" class="ae-btn ae-btn--ghost ae-btn--sm" @click="showAddSecretForm = false">
              Cancel
            </button>
            <button
              type="button"
              class="ae-btn ae-btn--primary ae-btn--sm"
              :disabled="savingSecret"
              @click="submitNewSecret"
            >
              {{ savingSecret ? 'Saving…' : 'Save Secret' }}
            </button>
          </div>
        </div>

        <!-- Secrets List -->
        <div v-if="projectSecretsVisible.length === 0" class="muted" style="font-size: 12px">
          No secrets configured for this project yet. Add an SSH key, external secret reference (<span class="mono">op://</span>, <span class="mono">bw://</span>, <span class="mono">vault://</span>), or cross-project shared token above.
        </div>

        <div v-else style="display: flex; flex-direction: column; gap: 8px">
          <div
            v-for="sec in projectSecretsVisible"
            :key="sec.id"
            style="
              display: flex;
              align-items: center;
              justify-content: space-between;
              gap: 10px;
              flex-wrap: wrap;
              padding: 9px 11px;
              border-radius: 9px;
              border: 1px solid var(--ae-border-subtle);
            "
          >
            <div style="display: flex; flex-direction: column; gap: 3px; min-width: 0">
              <div style="display: flex; align-items: center; gap: 6px; flex-wrap: wrap">
                <strong style="font-size: 12.5px">{{ sec.name }}</strong>
                <span class="ae-pill">{{ secretKindLabel(sec.kind) }}</span>
                <span class="ae-pill ae-pill--cyan">{{ secretSourceLabel(sec.source) }}</span>
                <span
                  class="ae-pill"
                  :class="sec.injection_mode === 'host_broker_only' ? 'ae-pill--emerald' : 'ae-pill--amber'"
                >
                  {{ secretModeLabel(sec.injection_mode) }}
                </span>
                <span
                  v-if="sec.owner_project_id === null"
                  class="ae-pill ae-pill--violet"
                >
                  Shared Vault
                </span>
                <span
                  v-else-if="sec.owner_project_id !== activeProject?.id"
                  class="ae-pill"
                >
                  From {{ projectNameById(sec.owner_project_id) }}
                </span>
                <span v-if="sec.require_approval" class="ae-pill ae-pill--amber">Approval Gate</span>
                <span v-if="sec.is_set === false" class="ae-pill ae-pill--amber">
                  {{ sec.source === 'bitwarden' ? 'Bitwarden disconnected' : 'Missing on this device' }}
                </span>
              </div>

              <div class="muted mono" style="font-size: 11px; display: flex; gap: 10px; flex-wrap: wrap">
                <span v-if="sec.external_ref">{{ sec.external_ref }}</span>
                <span v-else-if="sec.is_set">Local Vault (0600)</span>
                <span v-if="sec.env_var_name">→ ${{ sec.env_var_name }}</span>
                <span v-if="sec.ssh_host_hint">SSH: {{ sec.ssh_host_hint }}</span>
                <span v-if="sec.shared_with_projects.length > 0">
                  Shared with: {{ sec.shared_with_projects.map((p) => projectNameById(p)).join(', ') }}
                </span>
              </div>
            </div>

            <div style="display: flex; align-items: center; gap: 6px; flex-shrink: 0">
              <button
                v-if="sec.owner_project_id && sec.owner_project_id !== activeProject?.id"
                type="button"
                class="ae-btn ae-btn--ghost ae-btn--sm"
                @click="toggleGrantToCurrentProject(sec)"
              >
                {{
                  activeProject && sec.shared_with_projects.includes(activeProject.id)
                    ? 'Revoke Here'
                    : 'Grant to This Project'
                }}
              </button>
              <button
                type="button"
                class="ae-btn ae-btn--sm"
                :disabled="verifyingSecretId === sec.id"
                @click="handleVerifySecret(sec.id)"
              >
                {{ verifyingSecretId === sec.id ? 'Testing…' : 'Test Resolve' }}
              </button>
              <button
                type="button"
                class="ae-btn ae-btn--sm"
                :class="confirmDeleteSecretId === sec.id ? 'ae-btn--danger' : 'ae-btn--ghost'"
                :disabled="deletingSecretId === sec.id"
                :title="confirmDeleteSecretId === sec.id ? 'Click again to permanently delete secret' : 'Delete secret'"
                @click="handleDeleteSecret(sec.id)"
              >
                {{ confirmDeleteSecretId === sec.id ? 'Confirm?' : '×' }}
              </button>
            </div>
          </div>
        </div>
      </section>

      <!-- Discovered Git Repositories & Worktrees inside this Project Folder -->
      <section v-if="info?.exists && info.repos.length > 0" class="repos-section">
        <div class="section-bar">
          <span class="overline">Repositories in Folder ({{ info.repos.length }})</span>
          <span class="muted" style="font-size: 11.5px">Click a repo to open its folder</span>
        </div>

        <div class="repos-grid">
          <button
            v-for="repo in info.repos"
            :key="repo.abs_path"
            type="button"
            class="ae-card ae-card--interactive repo-card"
            :class="{ 'repo-card--active': isCurrentRepo(repo) }"
            @click="navigateTo(repo.rel_path)"
            @contextmenu="openRepoContextMenu($event, repo)"
          >
            <div class="repo-card__top">
              <div class="repo-name-wrap">
                <svg viewBox="0 0 18 18" width="15" height="15" fill="none" class="repo-icon" aria-hidden="true">
                  <circle cx="5.5" cy="4.5" r="2" stroke="currentColor" stroke-width="1.4" />
                  <circle cx="12.5" cy="6.5" r="2" stroke="currentColor" stroke-width="1.4" />
                  <circle cx="5.5" cy="13.5" r="2" stroke="currentColor" stroke-width="1.4" />
                  <path d="M5.5 6.5v5M12.5 8.5c0 2.2-1.8 3.2-5 3.5" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" />
                </svg>
                <span class="repo-name">{{ repo.name }}</span>
              </div>

              <div class="repo-pills">
                <span v-if="repo.branch" class="ae-pill ae-pill--cyan mono">{{ repo.branch }}</span>
                <span v-if="repo.is_worktree" class="ae-pill ae-pill--violet">worktree</span>
                <span v-else-if="repo.is_bare_container" class="ae-pill">bare</span>
              </div>
            </div>

            <div class="repo-rel mono">
              {{ repo.rel_path ? `./${repo.rel_path}` : './ (project root)' }}
            </div>

            <div v-if="repo.remote_url" class="repo-remote mono">
              {{ shortRemote(repo.remote_url) }}
            </div>
          </button>
        </div>
      </section>

      <!-- Navigable Subfolder & File Explorer -->
      <section v-if="info?.exists" class="ae-card explorer-card">
        <div class="explorer-toolbar">
          <div class="crumbs-bar">
            <button
              type="button"
              class="ae-icon-btn"
              :disabled="!currentSubpath"
              title="Up one folder"
              aria-label="Parent folder"
              @click="navigateUp"
            >
              <svg viewBox="0 0 16 16" width="14" height="14" fill="none">
                <path d="M8 12.5v-9M4.5 7L8 3.5 11.5 7" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round" />
              </svg>
            </button>

            <nav class="breadcrumbs" aria-label="Folder breadcrumbs">
              <template v-for="(c, idx) in info.breadcrumbs" :key="c.rel_path">
                <span v-if="idx > 0" class="crumb-sep">/</span>
                <button
                  type="button"
                  class="crumb-btn mono"
                  :class="{ 'crumb-btn--active': idx === info.breadcrumbs.length - 1 }"
                  @click="navigateTo(c.rel_path)"
                >
                  {{ c.name }}
                </button>
              </template>
            </nav>
          </div>

          <div class="explorer-right">
            <span class="mono muted" style="font-size: 11px">
              {{ dirCount }} folders · {{ fileCount }} files
            </span>
            <input
              v-model="filterQuery"
              type="text"
              class="ae-input filter-input"
              placeholder="Filter folder…"
            />
          </div>
        </div>

        <div v-if="filteredEntries.length === 0" class="explorer-empty muted">
          {{ filterQuery ? `No matches for "${filterQuery}"` : 'This folder is empty.' }}
        </div>

        <div v-else class="fs-list">
          <button
            v-for="entry in filteredEntries"
            :key="entry.rel_path"
            type="button"
            class="fs-row"
            @click="openEntry(entry)"
            @contextmenu="openFsEntryContextMenu($event, entry)"
          >
            <div class="fs-row__main">
              <!-- Folder / Git Repo Icon -->
              <svg
                v-if="entry.kind === 'dir'"
                viewBox="0 0 18 18"
                width="16"
                height="16"
                fill="none"
                class="fs-icon"
                :class="entry.is_git_repo ? 'fs-icon--repo' : 'fs-icon--dir'"
                aria-hidden="true"
              >
                <path
                  d="M2.2 4.8c0-.8.6-1.4 1.4-1.4h3.5l1.4 1.5h5.9c.8 0 1.4.6 1.4 1.4v7.1c0 .8-.6 1.4-1.4 1.4H3.6c-.8 0-1.4-.6-1.4-1.4V4.8Z"
                  stroke="currentColor"
                  stroke-width="1.4"
                  stroke-linejoin="round"
                />
              </svg>
              <!-- File Icon -->
              <svg
                v-else
                viewBox="0 0 18 18"
                width="16"
                height="16"
                fill="none"
                class="fs-icon fs-icon--file"
                aria-hidden="true"
              >
                <path
                  d="M4 2.5h6.5L14 6v9.5a1 1 0 0 1-1 1H4a1 1 0 0 1-1-1v-12a1 1 0 0 1 1-1Z"
                  stroke="currentColor"
                  stroke-width="1.35"
                  stroke-linejoin="round"
                />
                <path d="M10.5 2.5V6H14" stroke="currentColor" stroke-width="1.35" stroke-linejoin="round" />
              </svg>

              <span class="fs-name" :class="{ 'fs-name--dir': entry.kind === 'dir' }">
                {{ entry.name }}
              </span>

              <span v-if="entry.is_git_repo" class="ae-pill ae-pill--cyan mono">
                {{ entry.git_branch || 'git' }}
              </span>
              <span v-if="entry.is_worktree" class="ae-pill ae-pill--violet">worktree</span>
            </div>

            <div class="fs-row__meta mono">
              <span v-if="entry.kind === 'dir' && entry.child_count != null" class="muted">
                {{ entry.child_count }} items
              </span>
              <span v-else-if="entry.kind !== 'dir'" class="muted">
                {{ formatBytes(entry.size_bytes) }}
              </span>
              <span v-if="entry.kind === 'dir'" class="fs-arrow" aria-hidden="true">→</span>
            </div>
          </button>
        </div>
      </section>

      <!-- Workspace Loading State -->
      <section v-if="loading && !info?.exists" class="ae-card pinfo-loading-card">
        <div class="pinfo-loading-row">
          <span class="pinfo-spinner" aria-hidden="true" />
          <div>
            <div class="pinfo-loading-title">Scanning project workspace…</div>
            <div class="muted" style="font-size: 12px">
              Inspecting local folder, Git repositories, and files for {{ activeProject.name }}.
            </div>
          </div>
        </div>
        <div class="pinfo-skel-list" aria-hidden="true">
          <span class="pinfo-skel" style="width: 68%" />
          <span class="pinfo-skel" style="width: 92%" />
          <span class="pinfo-skel" style="width: 54%" />
        </div>
      </section>

      <!-- Non-Local / Missing Folder Info -->
      <section v-else-if="!loading && info && !info.exists" class="ae-card non-local-card">
        <div class="muted" style="font-size: 13px">
          <template v-if="info.is_local">
            The folder <span class="mono">{{ info.local_path }}</span> does not exist on this host yet.
          </template>
          <template v-else>
            This project is not bound to a local directory on the Machine host. Hook up a local Git
            folder or set a local <span class="mono">workspace_seed</span> path to browse its subfolders
            and repos here.
          </template>
        </div>
      </section>

      <!-- Folder README Preview (Automatic when README.md exists) -->
      <section v-if="info?.readme" class="ae-card readme-card">
        <div class="readme-head">
          <span class="overline">{{ info.readme.rel_path }}</span>
          <span class="mono muted" style="font-size: 11px">
            {{ formatBytes(info.readme.size_bytes) }}
          </span>
        </div>
        <div class="md-prose" v-html="readmeHtml" />
      </section>

      <!-- Linked Resources & Capabilities Footer -->
      <section
        v-if="(activeProject.resources?.length ?? 0) > 0 || activeProject.allowed_capabilities.length > 0"
        class="ae-grid-2"
      >
        <div v-if="(activeProject.resources?.length ?? 0) > 0" class="ae-card meta-card">
          <div class="overline" style="margin-bottom: 10px">
            Linked Resources ({{ activeProject.resources?.length }})
          </div>
          <div class="meta-list">
            <div v-for="r in activeProject.resources" :key="r.id" class="meta-row">
              <span class="ae-pill mono">{{ formatKind(r.kind) }}</span>
              <span style="font-weight: 550; font-size: 12.5px">{{ r.label }}</span>
              <span class="mono muted meta-target">{{ r.target }}</span>
            </div>
          </div>
        </div>

        <div v-if="activeProject.allowed_capabilities.length > 0" class="ae-card meta-card">
          <div class="overline" style="margin-bottom: 10px">Allowed Capabilities</div>
          <div style="display: flex; gap: 6px; flex-wrap: wrap">
            <span
              v-for="cap in activeProject.allowed_capabilities"
              :key="cap"
              class="ae-pill ae-pill--emerald mono"
            >
              {{ cap }}
            </span>
          </div>
        </div>
      </section>

      <!-- Project Lifecycle & Zero-Zombie Teardown -->
      <section class="ae-card pinfo-danger-card">
        <div class="pinfo-danger-head">
          <div>
            <div class="overline">Project Lifecycle &amp; Cleanup</div>
            <p class="pinfo-danger-desc">
              Close all active agent tmux sessions, queues, watchers, VM/SSH terminals, browser
              preview tabs, and pending approvals without leaving zombie processes. Local Git
              and workspace files on disk are always preserved.
            </p>
          </div>
          <div class="pinfo-danger-counts mono">
            <span>{{ activeProjectAgentCount }} session{{ activeProjectAgentCount === 1 ? '' : 's' }}</span>
            <span>·</span>
            <span>{{ activeProjectBrowserTabCount }} browser tab{{ activeProjectBrowserTabCount === 1 ? '' : 's' }}</span>
          </div>
        </div>
        <div class="pinfo-danger-actions">
          <button
            type="button"
            class="ae-btn ae-btn--ghost ae-btn--sm"
            :disabled="closingResources"
            @click="handleCloseProjectResources"
          >
            {{ closingResources ? 'Closing resources…' : 'Close All Active Resources' }}
          </button>
          <button
            type="button"
            class="ae-btn ae-btn--danger ae-btn--sm"
            :disabled="closingResources"
            @click="app.requestDeleteProject(activeProject)"
          >
            Delete Project &amp; Close Resources…
          </button>
        </div>
      </section>
    </template>

    <!-- File Preview Slide-Over Drawer -->
    <AeDrawer
      :open="Boolean(previewFile)"
      :title="previewFile?.name ?? 'File'"
      :subtitle="previewFile ? `${previewFile.rel_path} · ${formatBytes(previewFile.size_bytes)}` : undefined"
      width="620px"
      @close="previewFile = null"
    >
      <template v-if="loadingFile">
        <div class="muted" style="padding: 12px 0">Loading file…</div>
      </template>
      <template v-else-if="fileError">
        <div class="err-strip">{{ fileError }}</div>
      </template>
      <template v-else-if="previewFile">
        <div v-if="previewFile.is_binary" class="ae-empty">
          Binary file ({{ formatBytes(previewFile.size_bytes) }}) — preview unavailable.
        </div>
        <template v-else>
          <div style="display: flex; align-items: center; justify-content: space-between; gap: 8px">
            <span v-if="previewFile.truncated" class="ae-pill ae-pill--amber">
              Truncated to first 128 KB
            </span>
            <span v-else />
            <button
              type="button"
              class="ae-btn ae-btn--ghost ae-btn--sm"
              @click="copyPreviewContent"
            >
              {{ copiedFile ? 'Copied' : 'Copy' }}
            </button>
          </div>
          <div v-if="previewIsMarkdown" class="md-prose" v-html="previewMarkdownHtml" />
          <pre v-else class="file-pre mono">{{ previewFile.content }}</pre>
        </template>
      </template>
    </AeDrawer>
  </div>
</template>

<style scoped>
.pinfo-view {
  display: flex;
  flex-direction: column;
  gap: 18px;
}

.pinfo-head-left {
  display: flex;
  align-items: center;
  gap: 10px;
  flex-wrap: wrap;
}

.pinfo-name-pill {
  cursor: text;
}

.pinfo-rename-form {
  display: inline-flex;
  align-items: center;
  gap: 6px;
}

.pinfo-rename-input {
  width: 210px;
  min-height: 29px;
  padding: 4px 9px;
  font-size: 13px;
  font-weight: 550;
}

.proj-picker {
  width: auto;
  min-width: 180px;
  min-height: 32px;
  padding: 4px 10px;
  font-size: 13px;
  font-weight: 550;
}

.pinfo-head-actions {
  display: flex;
  align-items: center;
  gap: 8px;
}

.location-card {
  display: flex;
  flex-direction: column;
  gap: 11px;
}

.location-top {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
  flex-wrap: wrap;
}

.location-badges {
  display: flex;
  align-items: center;
  gap: 7px;
  flex-wrap: wrap;
}

.location-path-row {
  display: flex;
  align-items: center;
  gap: 10px;
  padding: 10px 13px;
  border-radius: var(--ae-radius-sm);
  background: var(--ae-bg-sunken);
  border: 1px solid var(--ae-border-subtle);
}

.folder-hero-icon {
  color: var(--ae-accent-primary);
  flex-shrink: 0;
}

.location-path {
  font-size: 13px;
  font-weight: 550;
  word-break: break-all;
}

.notes-path-row {
  display: flex;
  align-items: center;
  gap: 9px;
  padding: 8px 12px;
  border-radius: var(--ae-radius-sm);
  background: var(--ae-bg-sunken);
  border: 1px solid var(--ae-border-subtle);
  flex-wrap: wrap;
}

.notes-hero-icon {
  color: var(--ae-accent-secondary, var(--ae-text-muted));
  flex-shrink: 0;
}

.notes-path-label {
  font-size: 11.5px;
  font-weight: 600;
  color: var(--ae-text-muted);
  white-space: nowrap;
}

.notes-path-val {
  font-size: 12px;
  color: var(--ae-text-secondary);
  word-break: break-all;
  flex: 1;
  min-width: 180px;
}

.notes-path-actions {
  display: flex;
  align-items: center;
  gap: 4px;
  flex-shrink: 0;
}

.location-desc {
  margin: 0;
  font-size: 13px;
  color: var(--ae-text-secondary);
}

.err-strip {
  padding: 9px 12px;
  border-radius: var(--ae-radius-sm);
  background: var(--ae-rose-bg);
  border: 1px solid var(--ae-rose-border);
  color: var(--ae-rose-fg);
  font-size: 12px;
}

/* Discovered Repos Grid */
.repos-section {
  display: flex;
  flex-direction: column;
  gap: 10px;
}

.section-bar {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
}

.repos-grid {
  display: grid;
  grid-template-columns: repeat(auto-fill, minmax(260px, 1fr));
  gap: 12px;
}

.repo-card {
  text-align: left;
  padding: 14px 16px;
  display: flex;
  flex-direction: column;
  gap: 7px;
}

.pinfo-danger-card {
  display: flex;
  flex-direction: column;
  gap: 12px;
  border-color: color-mix(in srgb, var(--ae-rose-fg) 24%, var(--ae-border-subtle));
}

.pinfo-danger-head {
  display: flex;
  align-items: flex-start;
  justify-content: space-between;
  gap: 12px;
  flex-wrap: wrap;
}

.pinfo-danger-desc {
  margin: 6px 0 0;
  font-size: 12.5px;
  line-height: 1.5;
  color: var(--ae-text-secondary);
  max-width: 660px;
}

.pinfo-danger-counts {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  font-size: 11.5px;
  color: var(--ae-text-muted);
}

.pinfo-danger-actions {
  display: flex;
  align-items: center;
  justify-content: flex-end;
  gap: 8px;
  flex-wrap: wrap;
}

.repo-card--active {
  border-color: var(--ae-accent-border);
  background: var(--ae-accent-primary-soft);
}

.repo-card__top {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
}

.repo-name-wrap {
  display: flex;
  align-items: center;
  gap: 7px;
  min-width: 0;
}

.repo-icon {
  color: var(--ae-accent-primary);
  flex-shrink: 0;
}

.repo-name {
  font-size: 14px;
  font-weight: 650;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.repo-pills {
  display: flex;
  align-items: center;
  gap: 5px;
  flex-shrink: 0;
}

.repo-rel {
  font-size: 11.5px;
  color: var(--ae-text-secondary);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.repo-remote {
  font-size: 11px;
  color: var(--ae-text-muted);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

/* Navigable Folder Explorer */
.explorer-card {
  padding: 0;
  overflow: hidden;
}

.explorer-toolbar {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
  padding: 10px 14px;
  background: var(--ae-bg-sunken);
  border-bottom: 1px solid var(--ae-border-subtle);
  flex-wrap: wrap;
}

.crumbs-bar {
  display: flex;
  align-items: center;
  gap: 6px;
  min-width: 0;
  flex: 1;
}

.breadcrumbs {
  display: flex;
  align-items: center;
  gap: 4px;
  flex-wrap: wrap;
  min-width: 0;
}

.crumb-sep {
  color: var(--ae-text-muted);
  font-size: 12px;
}

.crumb-btn {
  border: none;
  background: transparent;
  color: var(--ae-text-secondary);
  font-size: 12px;
  font-weight: 500;
  padding: 3px 6px;
  border-radius: 5px;
  cursor: pointer;
  transition: all var(--ae-duration-instant) var(--ae-ease-standard);
}

.crumb-btn:hover {
  background: var(--ae-bg-hover);
  color: var(--ae-text-primary);
}

.crumb-btn--active {
  color: var(--ae-text-primary);
  font-weight: 650;
}

.explorer-right {
  display: flex;
  align-items: center;
  gap: 10px;
}

.filter-input {
  width: 170px;
  min-height: 28px;
  padding: 4px 9px;
  font-size: 12px;
}

.explorer-empty {
  padding: 28px 18px;
  text-align: center;
  font-size: 13px;
}

.fs-list {
  display: flex;
  flex-direction: column;
}

.fs-row {
  width: 100%;
  border: none;
  border-bottom: 1px solid var(--ae-border-subtle);
  background: transparent;
  padding: 10px 16px;
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
  text-align: left;
  cursor: pointer;
  transition: background-color var(--ae-duration-instant) var(--ae-ease-standard);
}

.fs-row:last-child {
  border-bottom: none;
}

.fs-row:hover {
  background: var(--ae-bg-hover);
}

.fs-row__main {
  display: flex;
  align-items: center;
  gap: 10px;
  min-width: 0;
}

.fs-icon {
  flex-shrink: 0;
}

.fs-icon--dir {
  color: var(--ae-accent-primary);
}

.fs-icon--repo {
  color: var(--ae-emerald-fg);
}

.fs-icon--file {
  color: var(--ae-text-muted);
}

.fs-name {
  font-size: 13px;
  color: var(--ae-text-primary);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.fs-name--dir {
  font-weight: 550;
}

.fs-row__meta {
  display: flex;
  align-items: center;
  gap: 10px;
  font-size: 11.5px;
  flex-shrink: 0;
}

.fs-arrow {
  color: var(--ae-text-muted);
  opacity: 0;
  transform: translateX(-3px);
  transition: all var(--ae-duration-fast) var(--ae-ease-out-expo);
}

.fs-row:hover .fs-arrow {
  opacity: 1;
  transform: translateX(0);
  color: var(--ae-accent-primary);
}

.non-local-card {
  padding: 20px;
}

/* README & Markdown Preview */
.readme-card {
  display: flex;
  flex-direction: column;
  gap: 12px;
}

.readme-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  padding-bottom: 10px;
  border-bottom: 1px solid var(--ae-border-subtle);
}

.md-prose {
  font-size: 13.5px;
  line-height: 1.65;
}

.md-prose :deep(.md-h1) { font-size: 20px; margin: 0 0 10px; }
.md-prose :deep(.md-h2) { font-size: 16px; margin: 18px 0 8px; }
.md-prose :deep(.md-h3) { font-size: 14px; margin: 14px 0 6px; }
.md-prose :deep(.md-p) { margin: 0 0 10px; }
.md-prose :deep(.md-ul),
.md-prose :deep(.md-ol) { margin: 0 0 10px; padding-left: 20px; }
.md-prose :deep(.md-inline-code) {
  font-family: var(--ae-font-mono);
  font-size: 0.855em;
  font-weight: 400;
  line-height: 1.3;
  padding: 0.08em 0.34em;
  border-radius: 4px;
  background: var(--ae-md-code-bg);
  border: none;
  color: var(--ae-md-code-fg);
}
.md-prose :deep(.md-code-wrap) {
  margin: 10px 0;
  border-radius: var(--ae-radius-sm);
  border: 1px solid var(--ae-border-default);
  background: var(--ae-md-block-bg);
  overflow: hidden;
}
.md-prose :deep(.md-code-lang) {
  font-size: 10.5px;
  color: var(--ae-text-secondary);
  background: var(--ae-md-block-header);
  padding: 4px 12px;
  border-bottom: 1px solid var(--ae-border-subtle);
  text-transform: uppercase;
  letter-spacing: 0.06em;
}
.md-prose :deep(.md-code-block) {
  margin: 0;
  padding: 10px 12px;
  overflow-x: auto;
  font-size: 12.5px;
  line-height: 1.55;
  color: var(--ae-md-block-fg);
}
.md-prose :deep(.md-quote) {
  margin: 8px 0;
  padding: 8px 14px;
  border-left: 3px solid var(--ae-md-quote-border);
  background: var(--ae-md-quote-bg);
  border-radius: 0 7px 7px 0;
  color: var(--ae-md-quote-fg);
}

.file-pre {
  margin: 0;
  padding: 14px;
  border-radius: var(--ae-radius-sm);
  background: var(--ae-term-bg);
  color: var(--ae-term-fg);
  border: 1px solid var(--ae-border-subtle);
  font-size: 12px;
  line-height: 1.55;
  overflow-x: auto;
  white-space: pre;
}

.meta-card {
  padding: 16px;
}

.meta-list {
  display: flex;
  flex-direction: column;
  gap: 8px;
}

.meta-row {
  display: flex;
  align-items: center;
  gap: 8px;
  flex-wrap: wrap;
}

.meta-target {
  font-size: 11.5px;
  margin-left: auto;
  overflow: hidden;
  text-overflow: ellipsis;
}

.binding-row-grid {
  display: grid;
  grid-template-columns: minmax(140px, 1.2fr) minmax(150px, 1.3fr) minmax(130px, 1fr) auto;
  gap: 8px;
  align-items: center;
  padding: 8px 10px;
  border-radius: 6px;
  background: var(--ae-bg-sunken);
  border: 1px solid var(--ae-border-subtle);
}

@media (max-width: 760px) {
  .binding-row-grid {
    grid-template-columns: 1fr;
  }

  .fs-arrow {
    opacity: 0.65;
    transform: none;
  }

  .pinfo-rename-form {
    flex-wrap: wrap;
  }

  .pinfo-rename-input,
  .filter-input {
    min-height: 40px;
    font-size: 16px;
    width: 100%;
    max-width: 100%;
  }

  .notes-path-val {
    min-width: 0;
    word-break: break-all;
  }

  .meta-target {
    margin-left: 0;
    width: 100%;
  }

  .repos-grid {
    grid-template-columns: 1fr;
  }

  .pinfo-name-pill {
    display: none;
  }
}

.pinfo-loading-card {
  display: flex;
  flex-direction: column;
  gap: 14px;
  padding: 18px;
}

.pinfo-loading-row {
  display: flex;
  align-items: center;
  gap: 12px;
}

.pinfo-loading-title {
  font-size: 13.5px;
  font-weight: 600;
  color: var(--ae-text-primary);
}

.pinfo-spinner {
  width: 18px;
  height: 18px;
  flex-shrink: 0;
  border-radius: 999px;
  border: 2px solid var(--ae-border-default);
  border-top-color: var(--ae-accent-primary);
  animation: pinfo-spin 0.8s linear infinite;
}

.pinfo-skel-list {
  display: flex;
  flex-direction: column;
  gap: 8px;
}

.pinfo-skel {
  display: block;
  height: 12px;
  border-radius: 6px;
  background: linear-gradient(
    90deg,
    rgba(148, 163, 184, 0.08) 0%,
    rgba(148, 163, 184, 0.18) 50%,
    rgba(148, 163, 184, 0.08) 100%
  );
  background-size: 200% 100%;
  animation: pinfo-shimmer 1.4s ease-in-out infinite;
}

@keyframes pinfo-spin {
  to {
    transform: rotate(360deg);
  }
}

@keyframes pinfo-shimmer {
  0% {
    background-position: 200% 0;
  }
  100% {
    background-position: -200% 0;
  }
}
</style>
