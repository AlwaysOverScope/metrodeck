<script lang="ts">
import type { ProjectGitMode, ProjectGitSetup } from '@/types/protocol';

export interface ProjectGitFormState {
  mode: 'none' | ProjectGitMode;
  integration_id: string;
  remote_url: string;
  additional_remote_urls: string[];
  repo_name: string;
  namespace: string;
  private: boolean;
  default_branch: string;
  local_path: string;
  create_readme: boolean;
  push_initial_commit: boolean;
}

export function createDefaultGitFormState(
  initialMode: 'none' | ProjectGitMode = 'none'
): ProjectGitFormState {
  return {
    mode: initialMode,
    integration_id: '',
    remote_url: '',
    additional_remote_urls: [],
    repo_name: '',
    namespace: '',
    private: true,
    default_branch: 'main',
    local_path: '',
    create_readme: true,
    push_initial_commit: true,
  };
}

export function buildProjectGitSetup(state: ProjectGitFormState): ProjectGitSetup | null {
  if (state.mode === 'none') return null;

  // Deduplicate primary + additional clone URLs cleanly.
  const urls: string[] = [];
  const pushUnique = (raw?: string | null) => {
    const u = (raw ?? '').trim();
    if (!u) return;
    if (!urls.some((existing) => existing.toLowerCase() === u.toLowerCase())) {
      urls.push(u);
    }
  };
  pushUnique(state.remote_url);
  for (const extra of state.additional_remote_urls ?? []) {
    pushUnique(extra);
  }

  const primaryUrl = urls[0] ?? null;
  const extraUrls = urls.slice(1);

  return {
    mode: state.mode,
    integration_id: state.integration_id.trim() || null,
    remote_url: primaryUrl,
    additional_remote_urls: extraUrls.length > 0 ? extraUrls : undefined,
    repo_name: state.repo_name.trim() || null,
    namespace: state.namespace.trim() || null,
    private: state.private,
    default_branch: state.default_branch.trim() || 'main',
    local_path: state.local_path.trim() || null,
    create_readme: state.create_readme,
    push_initial_commit: state.push_initial_commit,
  };
}
</script>

<script setup lang="ts">
import { computed, ref, watch } from 'vue';
import { useAppStore } from '@/stores/app';
import type { GitRepoSummary } from '@/types/protocol';

const props = withDefaults(
  defineProps<{
    modelValue: ProjectGitFormState;
    allowNone?: boolean;
    projectNameHint?: string;
  }>(),
  {
    allowNone: true,
    projectNameHint: '',
  }
);

const emit = defineEmits<{
  (e: 'update:modelValue', v: ProjectGitFormState): void;
}>();

const app = useAppStore();

const loadingRepos = ref(false);
const reposError = ref<string | null>(null);
const remoteRepos = ref<GitRepoSummary[]>([]);

// Repository Browser Modal state
const showRepoPicker = ref(false);
const repoSearch = ref('');
const repoVisibility = ref<'all' | 'private' | 'public'>('all');
const pickerDraftUrls = ref<string[]>([]);
const customUrlDraft = ref('');

const form = computed({
  get: () => props.modelValue,
  set: (v) => emit('update:modelValue', v),
});

function patch(partial: Partial<ProjectGitFormState>) {
  emit('update:modelValue', { ...props.modelValue, ...partial });
}

const gitAccounts = computed(() => app.connectedGitIntegrations);

const defaultGitAccount = computed(() => {
  return gitAccounts.value.find((a) => a.is_default) ?? gitAccounts.value[0] ?? null;
});

const selectedIntegrationId = computed(() => {
  if (
    props.modelValue.integration_id &&
    gitAccounts.value.some((a) => a.id === props.modelValue.integration_id)
  ) {
    return props.modelValue.integration_id;
  }
  return defaultGitAccount.value?.id ?? '';
});

// Automatically select the default connected GitHub/GitLab account without showing a "Default" option.
watch(
  () => [props.modelValue.mode, defaultGitAccount.value?.id, props.modelValue.integration_id] as const,
  ([mode, defId, currentId]) => {
    if (mode !== 'none' && defId && !currentId) {
      patch({ integration_id: defId });
    }
  },
  { immediate: true }
);

async function loadReposForAccount(intId: string) {
  if (!intId) {
    remoteRepos.value = [];
    return;
  }
  loadingRepos.value = true;
  reposError.value = null;
  try {
    remoteRepos.value = await app.listIntegrationRepos(intId);
  } catch (err) {
    reposError.value = err instanceof Error ? err.message : String(err);
    remoteRepos.value = [];
  } finally {
    loadingRepos.value = false;
  }
}

watch(
  () => [props.modelValue.mode, selectedIntegrationId.value] as const,
  ([mode, intId]) => {
    if (mode === 'clone' && intId) {
      void loadReposForAccount(intId);
    }
  },
  { immediate: true }
);

// Combined ordered list of repositories queued to clone (index 0 = primary workspace, 1+ = sibling .bare worktrees)
const selectedCloneUrls = computed<string[]>(() => {
  const out: string[] = [];
  const push = (raw?: string | null) => {
    const u = (raw ?? '').trim();
    if (!u) return;
    if (!out.some((x) => x.toLowerCase() === u.toLowerCase())) {
      out.push(u);
    }
  };
  push(props.modelValue.remote_url);
  for (const extra of props.modelValue.additional_remote_urls ?? []) {
    push(extra);
  }
  return out;
});

function setCloneUrls(urls: string[]) {
  const deduped: string[] = [];
  for (const raw of urls) {
    const u = raw.trim();
    if (u && !deduped.some((x) => x.toLowerCase() === u.toLowerCase())) {
      deduped.push(u);
    }
  }
  const primary = deduped[0] ?? '';
  const extras = deduped.slice(1);
  const pickedPrimary = remoteRepos.value.find(
    (r) => r.clone_url.toLowerCase() === primary.toLowerCase()
  );
  patch({
    remote_url: primary,
    additional_remote_urls: extras,
    default_branch: pickedPrimary?.default_branch || props.modelValue.default_branch || 'main',
  });
}

function repoLabelForUrl(url: string): string {
  const found = remoteRepos.value.find((r) => r.clone_url.toLowerCase() === url.toLowerCase());
  if (found) return found.full_name;
  return url
    .trim()
    .replace(/\/+$/, '')
    .replace(/\.git$/i, '')
    .replace(/^https?:\/\/[^/]+\//i, '')
    .replace(/^ssh:\/\/[^/]+\//i, '')
    .replace(/^git@[^:]+:/i, '');
}

function removeCloneUrl(url: string) {
  setCloneUrls(selectedCloneUrls.value.filter((u) => u.toLowerCase() !== url.toLowerCase()));
}

function makePrimaryUrl(url: string) {
  const rest = selectedCloneUrls.value.filter((u) => u.toLowerCase() !== url.toLowerCase());
  setCloneUrls([url, ...rest]);
}

function addCustomUrl() {
  const u = customUrlDraft.value.trim();
  if (!u) return;
  setCloneUrls([...selectedCloneUrls.value, u]);
  customUrlDraft.value = '';
}

function onCustomUrlBlur() {
  if (selectedCloneUrls.value.length === 0 && customUrlDraft.value.trim()) {
    addCustomUrl();
  }
}

function openRepoPicker() {
  pickerDraftUrls.value = [...selectedCloneUrls.value];
  repoSearch.value = '';
  repoVisibility.value = 'all';
  showRepoPicker.value = true;
  if (selectedIntegrationId.value && remoteRepos.value.length === 0 && !loadingRepos.value) {
    void loadReposForAccount(selectedIntegrationId.value);
  }
}

function isDraftSelected(url: string): boolean {
  return pickerDraftUrls.value.some((u) => u.toLowerCase() === url.toLowerCase());
}

function toggleDraftRepo(repo: GitRepoSummary) {
  if (isDraftSelected(repo.clone_url)) {
    pickerDraftUrls.value = pickerDraftUrls.value.filter(
      (u) => u.toLowerCase() !== repo.clone_url.toLowerCase()
    );
  } else {
    pickerDraftUrls.value = [...pickerDraftUrls.value, repo.clone_url];
  }
}

function applyRepoPicker() {
  setCloneUrls(pickerDraftUrls.value);
  showRepoPicker.value = false;
}

const filteredRepos = computed(() => {
  const q = repoSearch.value.trim().toLowerCase();
  return remoteRepos.value.filter((r) => {
    if (repoVisibility.value === 'private' && !r.private) return false;
    if (repoVisibility.value === 'public' && r.private) return false;
    if (!q) return true;
    return (
      r.full_name.toLowerCase().includes(q) ||
      r.name.toLowerCase().includes(q) ||
      (r.description ?? '').toLowerCase().includes(q)
    );
  });
});
</script>

<template>
  <div class="git-setup-box">
    <div class="git-setup-head">
      <label class="ae-label" style="margin: 0">Git Repository</label>
      <div class="ae-segmented">
        <button
          v-if="allowNone"
          type="button"
          class="ae-segmented__btn"
          :class="{ 'ae-segmented__btn--active': form.mode === 'none' }"
          @click="patch({ mode: 'none' })"
        >
          None
        </button>
        <button
          type="button"
          class="ae-segmented__btn"
          :class="{ 'ae-segmented__btn--active': form.mode === 'clone' }"
          @click="patch({ mode: 'clone' })"
        >
          Clone
        </button>
        <button
          type="button"
          class="ae-segmented__btn"
          :class="{ 'ae-segmented__btn--active': form.mode === 'create_remote' }"
          @click="patch({ mode: 'create_remote' })"
        >
          New Remote
        </button>
        <button
          type="button"
          class="ae-segmented__btn"
          :class="{ 'ae-segmented__btn--active': form.mode === 'init_local' }"
          @click="patch({ mode: 'init_local' })"
        >
          Local Init
        </button>
      </div>
    </div>

    <div v-if="form.mode !== 'none'" class="git-setup-body">
      <!-- Connected GitHub / GitLab Account Picker (default selected automatically, no "Default" placeholder) -->
      <div class="ae-field">
        <label class="ae-label">GitHub / GitLab Account</label>
        <div v-if="gitAccounts.length > 0" class="account-pick-row">
          <select
            :value="selectedIntegrationId"
            class="ae-select"
            @change="patch({ integration_id: ($event.target as HTMLSelectElement).value })"
          >
            <option v-for="acc in gitAccounts" :key="acc.id" :value="acc.id">
              {{ acc.name }} —
              {{
                acc.account_label ||
                (acc.credential_hint && !/^oauth(\s*\(.*\))?$/i.test(acc.credential_hint.trim())
                  ? acc.credential_hint
                  : acc.id)
              }}
              {{ acc.metadata?.hostname ? `(${acc.metadata.hostname})` : '' }}
            </option>
          </select>
          <button
            v-if="form.mode === 'clone' && selectedIntegrationId"
            type="button"
            class="ae-btn ae-btn--sm"
            :disabled="loadingRepos"
            @click="loadReposForAccount(selectedIntegrationId)"
          >
            {{ loadingRepos ? 'Loading…' : 'Refresh' }}
          </button>
        </div>
        <div v-else class="git-warn-banner">
          <span>
            {{
              form.mode === 'create_remote'
                ? 'Connect GitHub or GitLab first to create a remote repository.'
                : 'No GitHub/GitLab account connected (public repos & local init still work).'
            }}
          </span>
          <RouterLink to="/integrations" class="ae-btn ae-btn--sm">Connect →</RouterLink>
        </div>
      </div>

      <!-- Clone Mode (Multi-Repo Support + Easy-to-Navigate Repository Browser Button) -->
      <template v-if="form.mode === 'clone'">
        <div class="ae-field">
          <div class="repo-header-row">
            <label class="ae-label" style="margin: 0">
              Repositories to Clone
              <span v-if="selectedCloneUrls.length > 0" class="repo-count-badge mono">
                {{ selectedCloneUrls.length }}
              </span>
            </label>
            <button
              v-if="gitAccounts.length > 0"
              type="button"
              class="ae-btn ae-btn--primary ae-btn--sm"
              @click="openRepoPicker"
            >
              {{
                loadingRepos
                  ? 'Loading Repositories…'
                  : remoteRepos.length > 0
                    ? `Browse Repositories (${remoteRepos.length})`
                    : 'Browse Repositories'
              }}
            </button>
          </div>

          <div v-if="reposError" class="git-err-inline">{{ reposError }}</div>

          <!-- Selected Repositories Queue -->
          <div v-if="selectedCloneUrls.length > 0" class="selected-repos-list">
            <div
              v-for="(url, idx) in selectedCloneUrls"
              :key="url"
              class="selected-repo-row"
            >
              <div class="selected-repo-main">
                <div class="selected-repo-top">
                  <span
                    class="ae-pill mono"
                    :class="idx === 0 ? 'ae-pill--cyan' : 'ae-pill--neutral'"
                  >
                    {{ idx === 0 ? 'Primary' : `Repo ${idx + 1}` }}
                  </span>
                  <span class="selected-repo-name">{{ repoLabelForUrl(url) }}</span>
                </div>
                <div class="selected-repo-url mono">{{ url }}</div>
              </div>
              <div class="selected-repo-actions">
                <button
                  v-if="idx > 0"
                  type="button"
                  class="ae-btn ae-btn--ghost ae-btn--xs"
                  title="Use this repository as the primary project workspace"
                  @click="makePrimaryUrl(url)"
                >
                  Set Primary
                </button>
                <button
                  type="button"
                  class="ae-btn ae-btn--ghost ae-btn--xs"
                  aria-label="Remove repository"
                  @click="removeCloneUrl(url)"
                >
                  ×
                </button>
              </div>
            </div>
          </div>

          <!-- Add / Paste Repository Clone URL -->
          <div class="add-url-row">
            <input
              v-model="customUrlDraft"
              type="text"
              class="ae-input mono"
              :placeholder="
                selectedCloneUrls.length > 0
                  ? 'Add another repo URL (https://github.com/org/repo.git)…'
                  : 'https://github.com/org/repo.git or click Browse Repositories'
              "
              :required="selectedCloneUrls.length === 0"
              @keydown.enter.prevent="addCustomUrl"
              @blur="onCustomUrlBlur"
            />
            <button
              type="button"
              class="ae-btn ae-btn--sm"
              :disabled="!customUrlDraft.trim()"
              @click="addCustomUrl"
            >
              + Add
            </button>
          </div>
          <div class="clone-layout-hint">
            Each repository is cloned as a Clawtree-style <span class="mono">.bare</span> worktree.
          </div>
        </div>
      </template>

      <!-- Create Remote Repo Mode -->
      <template v-else-if="form.mode === 'create_remote'">
        <div class="ae-grid-2">
          <div class="ae-field">
            <label class="ae-label">Repository Name</label>
            <input
              :value="form.repo_name"
              type="text"
              class="ae-input mono"
              :placeholder="projectNameHint ? projectNameHint.toLowerCase().replace(/[^a-z0-9]+/g, '-') : 'my-new-repo'"
              @input="patch({ repo_name: ($event.target as HTMLInputElement).value })"
            />
          </div>
          <div class="ae-field">
            <label class="ae-label">Org / Group (optional)</label>
            <input
              :value="form.namespace"
              type="text"
              class="ae-input mono"
              placeholder="Personal account"
              @input="patch({ namespace: ($event.target as HTMLInputElement).value })"
            />
          </div>
        </div>
        <div class="git-toggles">
          <label class="git-check">
            <input
              :checked="form.private"
              type="checkbox"
              @change="patch({ private: ($event.target as HTMLInputElement).checked })"
            />
            <span>Private repository</span>
          </label>
          <label class="git-check">
            <input
              :checked="form.create_readme"
              type="checkbox"
              @change="patch({ create_readme: ($event.target as HTMLInputElement).checked })"
            />
            <span>Initial README &amp; commit</span>
          </label>
          <label class="git-check">
            <input
              :checked="form.push_initial_commit"
              type="checkbox"
              @change="patch({ push_initial_commit: ($event.target as HTMLInputElement).checked })"
            />
            <span>Push to origin immediately</span>
          </label>
        </div>
      </template>

      <!-- Local Git Init Mode -->
      <template v-else-if="form.mode === 'init_local'">
        <div class="ae-field">
          <label class="ae-label">Origin Remote URL (optional)</label>
          <input
            :value="form.remote_url"
            type="text"
            class="ae-input mono"
            placeholder="Optional: https://github.com/org/repo.git"
            @input="patch({ remote_url: ($event.target as HTMLInputElement).value })"
          />
        </div>
        <div class="git-toggles">
          <label class="git-check">
            <input
              :checked="form.create_readme"
              type="checkbox"
              @change="patch({ create_readme: ($event.target as HTMLInputElement).checked })"
            />
            <span>Create starter README.md &amp; initial commit</span>
          </label>
        </div>
      </template>

      <div class="ae-grid-2">
        <div class="ae-field">
          <label class="ae-label">Default Branch</label>
          <input
            :value="form.default_branch"
            type="text"
            class="ae-input mono"
            placeholder="main"
            @input="patch({ default_branch: ($event.target as HTMLInputElement).value })"
          />
        </div>
        <div class="ae-field">
          <label class="ae-label">Local Workspace Path (optional)</label>
          <input
            :value="form.local_path"
            type="text"
            class="ae-input mono"
            placeholder="Auto-managed in data/workspaces/"
            @input="patch({ local_path: ($event.target as HTMLInputElement).value })"
          />
        </div>
      </div>
    </div>

    <!-- Searchable Multi-Select Repository Browser Modal -->
    <Teleport to="body">
      <Transition name="ae-modal">
        <div
          v-if="showRepoPicker"
          class="ae-scrim repo-picker-scrim"
          @click.self="showRepoPicker = false"
        >
          <div class="ae-modal repo-picker-modal">
            <div class="repo-picker-head">
              <div>
                <h3 class="repo-picker-title">Select Repositories to Clone</h3>
                <p class="repo-picker-sub">
                  Pick one or more repositories. The first becomes your primary workspace; additional repos clone alongside as linked <span class="mono">.bare</span> worktrees.
                </p>
              </div>
              <button
                type="button"
                class="ae-icon-btn"
                aria-label="Close"
                @click="showRepoPicker = false"
              >
                ×
              </button>
            </div>

            <div class="repo-picker-controls">
              <input
                v-model="repoSearch"
                type="text"
                class="ae-input"
                placeholder="Search repositories by name, owner, or description…"
                autofocus
              />
              <div class="ae-segmented">
                <button
                  type="button"
                  class="ae-segmented__btn"
                  :class="{ 'ae-segmented__btn--active': repoVisibility === 'all' }"
                  @click="repoVisibility = 'all'"
                >
                  All
                </button>
                <button
                  type="button"
                  class="ae-segmented__btn"
                  :class="{ 'ae-segmented__btn--active': repoVisibility === 'private' }"
                  @click="repoVisibility = 'private'"
                >
                  Private
                </button>
                <button
                  type="button"
                  class="ae-segmented__btn"
                  :class="{ 'ae-segmented__btn--active': repoVisibility === 'public' }"
                  @click="repoVisibility = 'public'"
                >
                  Public
                </button>
              </div>
              <button
                type="button"
                class="ae-btn ae-btn--sm"
                :disabled="loadingRepos || !selectedIntegrationId"
                @click="loadReposForAccount(selectedIntegrationId)"
              >
                {{ loadingRepos ? '…' : '↻' }}
              </button>
            </div>

            <div v-if="reposError" class="git-err-inline">{{ reposError }}</div>

            <div class="repo-picker-list">
              <div v-if="loadingRepos && remoteRepos.length === 0" class="repo-picker-empty">
                Loading repositories…
              </div>
              <div v-else-if="filteredRepos.length === 0" class="repo-picker-empty">
                No repositories match "{{ repoSearch }}".
              </div>
              <button
                v-for="repo in filteredRepos"
                :key="repo.clone_url"
                type="button"
                class="repo-picker-item"
                :class="{ 'repo-picker-item--selected': isDraftSelected(repo.clone_url) }"
                @click="toggleDraftRepo(repo)"
              >
                <span
                  class="repo-checkbox"
                  :class="{ 'repo-checkbox--checked': isDraftSelected(repo.clone_url) }"
                  aria-hidden="true"
                >
                  {{ isDraftSelected(repo.clone_url) ? '✓' : '' }}
                </span>
                <div class="repo-item-body">
                  <div class="repo-item-top">
                    <span class="repo-item-name mono">{{ repo.full_name }}</span>
                    <span
                      class="ae-pill mono"
                      :class="repo.private ? 'ae-pill--amber' : 'ae-pill--emerald'"
                    >
                      {{ repo.private ? 'private' : 'public' }}
                    </span>
                    <span v-if="repo.default_branch" class="ae-pill ae-pill--neutral mono">
                      {{ repo.default_branch }}
                    </span>
                  </div>
                  <div v-if="repo.description" class="repo-item-desc">
                    {{ repo.description }}
                  </div>
                </div>
              </button>
            </div>

            <div class="repo-picker-foot">
              <div class="repo-picker-summary">
                <strong>{{ pickerDraftUrls.length }}</strong>
                {{ pickerDraftUrls.length === 1 ? 'repository' : 'repositories' }} selected
              </div>
              <div class="repo-picker-foot-actions">
                <button
                  v-if="pickerDraftUrls.length > 0"
                  type="button"
                  class="ae-btn ae-btn--ghost ae-btn--sm"
                  @click="pickerDraftUrls = []"
                >
                  Clear
                </button>
                <button
                  type="button"
                  class="ae-btn ae-btn--ghost ae-btn--sm"
                  @click="showRepoPicker = false"
                >
                  Cancel
                </button>
                <button
                  type="button"
                  class="ae-btn ae-btn--primary ae-btn--sm"
                  @click="applyRepoPicker"
                >
                  Use Selected ({{ pickerDraftUrls.length }})
                </button>
              </div>
            </div>
          </div>
        </div>
      </Transition>
    </Teleport>
  </div>
</template>

<style scoped>
.git-setup-box {
  display: flex;
  flex-direction: column;
  gap: 10px;
  padding: 11px 12px;
  border-radius: var(--ae-radius-md);
  border: 1px solid var(--ae-border-subtle);
  background: var(--ae-bg-sunken);
}

.git-setup-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  flex-wrap: wrap;
}

.git-setup-body {
  display: flex;
  flex-direction: column;
  gap: 10px;
  padding-top: 6px;
  border-top: 1px solid var(--ae-border-subtle);
}

.account-pick-row {
  display: flex;
  gap: 6px;
  align-items: center;
}

.repo-header-row {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  flex-wrap: wrap;
  margin-bottom: 6px;
}

.repo-count-badge {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  margin-left: 5px;
  padding: 0 6px;
  height: 18px;
  border-radius: var(--ae-radius-full);
  background: var(--ae-accent-primary-soft);
  color: var(--ae-accent-primary);
  font-size: 11px;
  font-weight: 700;
}

.selected-repos-list {
  display: flex;
  flex-direction: column;
  gap: 6px;
  margin-bottom: 6px;
}

.selected-repo-row {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  padding: 7px 9px;
  border-radius: var(--ae-radius-sm);
  background: var(--ae-bg-surface);
  border: 1px solid var(--ae-border-subtle);
}

.selected-repo-main {
  display: flex;
  flex-direction: column;
  gap: 2px;
  min-width: 0;
}

.selected-repo-top {
  display: flex;
  align-items: center;
  gap: 6px;
  min-width: 0;
}

.selected-repo-name {
  font-size: 12.5px;
  font-weight: 600;
  color: var(--ae-text-primary);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.selected-repo-url {
  font-size: 11px;
  color: var(--ae-text-muted);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.selected-repo-actions {
  display: flex;
  align-items: center;
  gap: 4px;
  flex-shrink: 0;
}

.add-url-row {
  display: flex;
  gap: 6px;
  align-items: center;
}

.clone-layout-hint {
  margin-top: 4px;
  font-size: 11px;
  color: var(--ae-text-muted);
}

.git-warn-banner {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
  padding: 8px 10px;
  border-radius: 6px;
  background: var(--ae-amber-bg);
  border: 1px solid var(--ae-amber-border);
  font-size: 12px;
  color: var(--ae-amber-fg);
}

.git-err-inline {
  font-size: 11.5px;
  color: var(--ae-rose-fg);
}

.git-toggles {
  display: flex;
  flex-wrap: wrap;
  gap: 12px;
}

.git-check {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  font-size: 12px;
  color: var(--ae-text-secondary);
  cursor: pointer;
}

/* Repository Picker Modal */
.repo-picker-scrim {
  z-index: 140;
}

.repo-picker-modal {
  width: min(640px, 94vw);
  max-height: min(76vh, 660px);
  display: flex;
  flex-direction: column;
  gap: 12px;
}

.repo-picker-head {
  display: flex;
  align-items: flex-start;
  justify-content: space-between;
  gap: 12px;
}

.repo-picker-title {
  margin: 0;
  font-size: 15.5px;
  font-weight: 700;
  color: var(--ae-text-primary);
}

.repo-picker-sub {
  margin: 4px 0 0;
  font-size: 12px;
  color: var(--ae-text-secondary);
  line-height: 1.45;
}

.repo-picker-controls {
  display: flex;
  align-items: center;
  gap: 8px;
  flex-wrap: wrap;
}

.repo-picker-controls .ae-input {
  flex: 1 1 220px;
}

.repo-picker-list {
  flex: 1 1 auto;
  min-height: 220px;
  max-height: 390px;
  overflow-y: auto;
  display: flex;
  flex-direction: column;
  gap: 6px;
  padding: 6px;
  border-radius: var(--ae-radius-md);
  background: var(--ae-bg-sunken);
  border: 1px solid var(--ae-border-subtle);
}

.repo-picker-empty {
  padding: 28px 16px;
  text-align: center;
  font-size: 12.5px;
  color: var(--ae-text-muted);
}

.repo-picker-item {
  width: 100%;
  display: flex;
  align-items: flex-start;
  gap: 10px;
  text-align: left;
  padding: 9px 11px;
  border-radius: var(--ae-radius-sm);
  background: var(--ae-bg-surface);
  border: 1px solid var(--ae-border-subtle);
  cursor: pointer;
  color: var(--ae-text-primary);
  transition: border-color 0.14s ease, background 0.14s ease;
}

.repo-picker-item:hover {
  border-color: var(--ae-border-strong);
  background: var(--ae-bg-surface-hover);
}

.repo-picker-item--selected {
  border-color: var(--ae-accent-border);
  background: var(--ae-accent-primary-soft);
}

.repo-checkbox {
  width: 17px;
  height: 17px;
  margin-top: 2px;
  border-radius: 5px;
  border: 1.5px solid var(--ae-border-strong);
  background: var(--ae-bg-sunken);
  color: var(--ae-text-inverse);
  font-size: 11px;
  font-weight: 800;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  flex-shrink: 0;
}

.repo-checkbox--checked {
  background: var(--ae-accent-primary);
  border-color: var(--ae-accent-primary);
}

.repo-item-body {
  display: flex;
  flex-direction: column;
  gap: 3px;
  min-width: 0;
  flex: 1 1 auto;
}

.repo-item-top {
  display: flex;
  align-items: center;
  gap: 6px;
  flex-wrap: wrap;
}

.repo-item-name {
  font-size: 12.5px;
  font-weight: 600;
  color: var(--ae-text-primary);
}

.repo-item-desc {
  font-size: 11.5px;
  color: var(--ae-text-secondary);
  line-height: 1.4;
  overflow: hidden;
  display: -webkit-box;
  -webkit-line-clamp: 2;
  -webkit-box-orient: vertical;
}

.repo-picker-foot {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
  padding-top: 8px;
  border-top: 1px solid var(--ae-border-subtle);
}

.repo-picker-summary {
  font-size: 12px;
  color: var(--ae-text-secondary);
}

.repo-picker-foot-actions {
  display: flex;
  align-items: center;
  gap: 6px;
}
</style>
