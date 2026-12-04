<script setup lang="ts">
import { computed, onMounted, onUnmounted, ref, watch } from 'vue';
import { useRoute, useRouter } from 'vue-router';
import { useAppStore } from '@/stores/app';
import { useSettingsStore } from '@/stores/settings';
import { isAndroidNativeApp, openAuthBrowser } from '@/services/androidBridge';
import type {
  ApprovalItem,
  CodeReviewAction,
  CodeReviewPreview,
  FilePreviewResponse,
  ProjectWorkspaceInfo,
  VsCodeStatusResponse,
} from '@/types/protocol';

const app = useAppStore();
const settings = useSettingsStore();
const route = useRoute();
const router = useRouter();
const isAndroid = isAndroidNativeApp();

function openExternalLink(url: string, ev?: Event) {
  if (!url) return;
  if (isAndroid) {
    ev?.preventDefault();
    openAuthBrowser(url);
  }
}

type CodeTab = 'reviews' | 'vscode' | 'files';
const activeTab = ref<CodeTab>('reviews');
const showAllProjects = ref(false);
const pipelineSaving = ref(false);

// --- Code Reviews state ---
const selectedReviewId = ref<string | null>(null);
const mobileReviewOpen = ref(false);
const mobileFileOpen = ref(false);
const selectedDiffFile = ref<string | null>(null);
const liveFileDiff = ref<string | null>(null);
const loadingFileDiff = ref(false);
const reviewAction = ref<CodeReviewAction>('create_pr');
const reviewNote = ref('');
const deciding = ref(false);

// --- Submit Review modal state ---
const submitModalOpen = ref(false);
const submitTitle = ref('');
const submitSummary = ref('');
const submitBranch = ref('');
const submitAction = ref<CodeReviewAction>('create_pr');
const submittingReview = ref(false);
const submitError = ref<string | null>(null);

// --- VS Code Web state ---
const vsStatus = ref<VsCodeStatusResponse | null>(null);
const vsLoading = ref(false);
const vsStarting = ref(false);
const vsError = ref<string | null>(null);
const iframeKey = ref(0);
const iframeLoaded = ref(false);
const vsBootSeconds = ref(0);
let vsPollTimer: ReturnType<typeof setInterval> | null = null;
let vsTickTimer: ReturnType<typeof setInterval> | null = null;

const isVsCodeBootstrapping = computed(() =>
  Boolean(vsStatus.value?.web_running && vsStatus.value?.web_ready === false)
);

function stopVsCodePolling() {
  if (vsPollTimer) {
    clearInterval(vsPollTimer);
    vsPollTimer = null;
  }
  if (vsTickTimer) {
    clearInterval(vsTickTimer);
    vsTickTimer = null;
  }
}

function syncVsCodePolling() {
  const shouldPoll = activeTab.value === 'vscode' && isVsCodeBootstrapping.value;
  if (!shouldPoll) {
    stopVsCodePolling();
    if (!isVsCodeBootstrapping.value) {
      vsBootSeconds.value = 0;
    }
    return;
  }
  if (!vsTickTimer) {
    vsTickTimer = setInterval(() => {
      vsBootSeconds.value += 1;
    }, 1000);
  }
  if (!vsPollTimer) {
    vsPollTimer = setInterval(async () => {
      try {
        const next = await app.getVsCodeStatus(activeProject.value?.id);
        const wasBooting = vsStatus.value?.web_ready === false;
        vsStatus.value = next;
        if (wasBooting && next.web_ready !== false) {
          iframeLoaded.value = false;
          iframeKey.value += 1;
          stopVsCodePolling();
        }
      } catch {
        // keep polling quietly while sidecar finishes downloading
      }
    }, 2000);
  }
}

function reloadVsCodeIframe() {
  iframeLoaded.value = false;
  iframeKey.value += 1;
  void refreshVsCodeStatus();
}

// --- Files explorer state ---
const workspaceInfo = ref<ProjectWorkspaceInfo | null>(null);
const filesLoading = ref(false);
const fileFilter = ref('');
const activeFilePath = ref<string | null>(null);
const filePreview = ref<FilePreviewResponse | null>(null);
const fileReadLoading = ref(false);

const activeProject = computed(() => app.activeProject);

const currentPipelineMode = computed<'direct' | 'branch_approval'>(() =>
  app.projectPipelineMode(activeProject.value?.id)
);

const codeReviews = computed<ApprovalItem[]>(() => {
  const pid = activeProject.value?.id;
  const list = app.approvals.filter((a) => a.kind === 'code_review');
  const filtered =
    showAllProjects.value || !pid ? list : list.filter((a) => !a.project_id || a.project_id === pid);
  return [...filtered].sort((a, b) => {
    if (a.status === 'pending' && b.status !== 'pending') return -1;
    if (b.status === 'pending' && a.status !== 'pending') return 1;
    return b.created_at.localeCompare(a.created_at);
  });
});

const pendingReviewCount = computed(
  () => codeReviews.value.filter((r) => r.status === 'pending').length
);

const selectedReview = computed<ApprovalItem | null>(() => {
  if (!codeReviews.value.length) return null;
  if (selectedReviewId.value) {
    const exact = codeReviews.value.find((r) => r.id === selectedReviewId.value);
    if (exact) return exact;
  }
  return codeReviews.value[0] ?? null;
});

function parsePreview(item: ApprovalItem | null): CodeReviewPreview | null {
  if (!item || !item.preview || typeof item.preview !== 'object' || Array.isArray(item.preview)) {
    return null;
  }
  return item.preview as unknown as CodeReviewPreview;
}

const activePreview = computed<CodeReviewPreview | null>(() => parsePreview(selectedReview.value));

const displayedDiff = computed(() => {
  if (selectedDiffFile.value && liveFileDiff.value !== null) {
    return liveFileDiff.value;
  }
  return activePreview.value?.diff_patch ?? '';
});

interface DiffLine {
  kind: 'meta' | 'hunk' | 'add' | 'del' | 'ctx';
  text: string;
}

const parsedDiffLines = computed<DiffLine[]>(() => {
  const raw = displayedDiff.value;
  if (!raw) return [];
  return raw.split('\n').map((line) => {
    if (
      line.startsWith('diff --git') ||
      line.startsWith('index ') ||
      line.startsWith('--- ') ||
      line.startsWith('+++ ') ||
      line.startsWith('new file') ||
      line.startsWith('deleted file')
    ) {
      return { kind: 'meta', text: line };
    }
    if (line.startsWith('@@')) return { kind: 'hunk', text: line };
    if (line.startsWith('+')) return { kind: 'add', text: line };
    if (line.startsWith('-')) return { kind: 'del', text: line };
    return { kind: 'ctx', text: line };
  });
});

const execResult = computed<Record<string, unknown> | null>(() => {
  const res = selectedReview.value?.execution_result;
  if (res && typeof res === 'object' && !Array.isArray(res)) {
    return res as Record<string, unknown>;
  }
  return null;
});

// --- Watchers & Route Sync ---

function syncFromQuery() {
  const qReview = typeof route.query.review === 'string' ? route.query.review : null;
  const qTab = typeof route.query.tab === 'string' ? route.query.tab : null;
  if (qReview) {
    // Make sure the review is visible even if it belongs to another project
    const match = app.approvals.find((a) => a.id === qReview);
    if (match && match.project_id && match.project_id !== activeProject.value?.id) {
      showAllProjects.value = true;
    }
    selectedReviewId.value = qReview;
    mobileReviewOpen.value = true;
    activeTab.value = 'reviews';
  }
  if (qTab === 'vscode' || qTab === 'files' || qTab === 'reviews') {
    activeTab.value = qTab;
  }
}

watch(
  () => [route.query.review, route.query.tab],
  () => syncFromQuery(),
  { immediate: true }
);

watch(
  selectedReview,
  (item) => {
    selectedDiffFile.value = null;
    liveFileDiff.value = null;
    reviewNote.value = '';
    const p = parsePreview(item);
    if (p?.action) {
      reviewAction.value = p.action as CodeReviewAction;
    } else if (p?.has_remote) {
      reviewAction.value = 'create_pr';
    } else {
      reviewAction.value = 'merge_local';
    }
  },
  { immediate: true }
);

watch(
  () => activeProject.value?.id,
  () => {
    if (activeTab.value === 'vscode') void refreshVsCodeStatus();
    if (activeTab.value === 'files') void loadWorkspaceFiles();
  }
);

watch(activeTab, (tab) => {
  if (tab === 'vscode') void refreshVsCodeStatus();
  if (tab === 'files' && !workspaceInfo.value) void loadWorkspaceFiles();
  syncVsCodePolling();
});

watch(isVsCodeBootstrapping, () => {
  syncVsCodePolling();
});

watch(
  () => settings.theme,
  () => {
    if (activeTab.value === 'vscode' || vsStatus.value?.web_running) {
      void refreshVsCodeStatus();
    }
  }
);

function handleCodeKeydown(ev: KeyboardEvent) {
  if (ev.key === 'Escape' && submitModalOpen.value) {
    submitModalOpen.value = false;
  }
}

function handleCodeAndroidBack(ev: Event) {
  if (submitModalOpen.value) {
    submitModalOpen.value = false;
    ev.preventDefault();
    return;
  }
  if (typeof window !== 'undefined' && window.innerWidth <= 900) {
    if (activeTab.value === 'reviews' && mobileReviewOpen.value) {
      mobileReviewOpen.value = false;
      ev.preventDefault();
      return;
    }
    if (activeTab.value === 'files' && mobileFileOpen.value) {
      mobileFileOpen.value = false;
      ev.preventDefault();
    }
  }
}

onMounted(() => {
  window.addEventListener('keydown', handleCodeKeydown);
  window.addEventListener('ae-android-back-step', handleCodeAndroidBack);
  syncFromQuery();
  void refreshVsCodeStatus();
  if (activeTab.value === 'files') {
    void loadWorkspaceFiles();
  }
});

onUnmounted(() => {
  window.removeEventListener('keydown', handleCodeKeydown);
  window.removeEventListener('ae-android-back-step', handleCodeAndroidBack);
  stopVsCodePolling();
});

// --- Actions ---

async function setPipelineMode(mode: 'direct' | 'branch_approval') {
  const pid = activeProject.value?.id;
  if (!pid || pipelineSaving.value || currentPipelineMode.value === mode) return;
  pipelineSaving.value = true;
  try {
    await app.setProjectPipelineMode(pid, mode);
  } finally {
    pipelineSaving.value = false;
  }
}

async function selectFileDiff(path: string | null) {
  selectedDiffFile.value = path;
  liveFileDiff.value = null;
  const item = selectedReview.value;
  if (!item || !path) return;
  loadingFileDiff.value = true;
  try {
    const res = await app.getApprovalDiff(item.id, path);
    liveFileDiff.value = res.diff ?? '';
  } catch (e) {
    app.addToast('warning', 'Could not load file diff', e instanceof Error ? e.message : String(e));
  } finally {
    loadingFileDiff.value = false;
  }
}

async function decideSelected(approve: boolean) {
  const item = selectedReview.value;
  if (!item || deciding.value) return;
  if (!approve && !reviewNote.value.trim()) {
    app.addToast(
      'warning',
      'Add review feedback',
      'Enter what changes you want so Auto-Entity can forward your feedback to the session.'
    );
    return;
  }
  deciding.value = true;
  try {
    await app.decideApproval(item.id, {
      approve,
      note: reviewNote.value.trim() || undefined,
      override_args: approve ? { action: reviewAction.value } : undefined,
    });
    await app.refreshAll(true);
  } finally {
    deciding.value = false;
  }
}

function openSubmitModal() {
  submitError.value = null;
  submitTitle.value = '';
  submitSummary.value = '';
  submitBranch.value = '';
  submitAction.value = 'create_pr';
  submitModalOpen.value = true;
}

async function submitManualReview() {
  if (!activeProject.value || submittingReview.value) return;
  submittingReview.value = true;
  submitError.value = null;
  try {
    const res = await app.submitCodeReview({
      project_id: activeProject.value.id,
      title: submitTitle.value.trim() || undefined,
      summary: submitSummary.value.trim() || undefined,
      branch_name: submitBranch.value.trim() || undefined,
      action: submitAction.value,
    });
    submitModalOpen.value = false;
    activeTab.value = 'reviews';
    selectedReviewId.value = res.approval.id;
  } catch (e) {
    submitError.value = e instanceof Error ? e.message : String(e);
  } finally {
    submittingReview.value = false;
  }
}

async function refreshVsCodeStatus() {
  vsLoading.value = true;
  vsError.value = null;
  try {
    vsStatus.value = await app.getVsCodeStatus(activeProject.value?.id);
  } catch (e) {
    vsError.value = e instanceof Error ? e.message : String(e);
  } finally {
    vsLoading.value = false;
  }
}

async function launchVsCodeWeb() {
  vsStarting.value = true;
  vsError.value = null;
  iframeLoaded.value = false;
  try {
    vsStatus.value = await app.startVsCodeWeb(activeProject.value?.id);
    iframeKey.value += 1;
    syncVsCodePolling();
    if (!vsStatus.value.web_running) {
      vsError.value =
        'VS Code Web server did not start. Ensure code-tunnel, code-server, or openvscode-server is installed, or use Open in Desktop VS Code.';
    }
  } catch (e) {
    vsError.value = e instanceof Error ? e.message : String(e);
  } finally {
    vsStarting.value = false;
  }
}

async function openDesktopVsCode(opts?: { path?: string | null; file?: string | null }) {
  try {
    await app.openInVsCode({
      project_id: activeProject.value?.id,
      path: opts?.path ?? undefined,
      file: opts?.file ?? undefined,
      mode: 'desktop',
    });
  } catch (e) {
    app.addToast('warning', 'VS Code launch failed', e instanceof Error ? e.message : String(e));
  }
}

async function loadWorkspaceFiles() {
  const pid = activeProject.value?.id;
  if (!pid) return;
  filesLoading.value = true;
  try {
    workspaceInfo.value = await app.projectWorkspaceInfo(pid);
  } finally {
    filesLoading.value = false;
  }
}

const filteredFiles = computed(() => {
  const entries = workspaceInfo.value?.entries ?? [];
  const q = fileFilter.value.trim().toLowerCase();
  const files = entries.filter((e) => e.kind === 'file');
  if (!q) return files;
  return files.filter((e) => e.rel_path.toLowerCase().includes(q));
});

async function openFilePreview(path: string) {
  const pid = activeProject.value?.id;
  if (!pid) return;
  activeFilePath.value = path;
  mobileFileOpen.value = true;
  fileReadLoading.value = true;
  try {
    filePreview.value = await app.projectReadFile(pid, path);
  } catch (e) {
    filePreview.value = null;
    app.addToast('warning', 'Cannot read file', e instanceof Error ? e.message : String(e));
  } finally {
    fileReadLoading.value = false;
  }
}

function formatTime(iso: string): string {
  try {
    return new Date(iso).toLocaleString([], {
      month: 'short',
      day: 'numeric',
      hour: '2-digit',
      minute: '2-digit',
    });
  } catch {
    return iso;
  }
}

function statusBadgeClass(status: string): string {
  if (status === 'pending') return 'ae-pill--warning';
  if (status === 'fulfilled' || status === 'approved') return 'ae-pill--success';
  if (status === 'denied') return 'ae-pill--danger';
  return 'ae-pill--muted';
}

function fileStatusClass(st: string): string {
  if (st === 'A') return 'fstat--add';
  if (st === 'D') return 'fstat--del';
  if (st === 'R') return 'fstat--ren';
  return 'fstat--mod';
}
</script>

<template>
  <div class="code-shell">
    <!-- Top IDE & Review Toolbar -->
    <header class="code-toolbar">
      <div class="code-toolbar-left">
        <div class="code-tabs" role="tablist">
          <button
            type="button"
            class="code-tab"
            :class="{ 'code-tab--active': activeTab === 'reviews' }"
            @click="activeTab = 'reviews'"
          >
            <span>PR Reviews</span>
            <span v-if="pendingReviewCount > 0" class="tab-badge mono">{{ pendingReviewCount }}</span>
          </button>
          <button
            type="button"
            class="code-tab"
            :class="{ 'code-tab--active': activeTab === 'vscode' }"
            @click="activeTab = 'vscode'"
          >
            <span>VS Code</span>
            <span v-if="vsStatus?.web_running" class="live-dot" title="VS Code Web running" />
          </button>
          <button
            type="button"
            class="code-tab"
            :class="{ 'code-tab--active': activeTab === 'files' }"
            @click="activeTab = 'files'"
          >
            <span>Files</span>
          </button>
        </div>

        <span v-if="activeProject" class="project-chip mono" :title="activeProject.workspace_seed ?? ''">
          {{ activeProject.name }}
        </span>
      </div>

      <div class="code-toolbar-right">
        <!-- Smart Branch-Approval Pipeline Switcher -->
        <div
          v-if="activeProject"
          class="pipeline-toggle"
          title="Controls whether agent sessions can push directly or must submit a branch for operator review"
        >
          <span class="pipeline-label">Git Pipeline</span>
          <div class="pipeline-seg">
            <button
              type="button"
              class="pipe-btn"
              :class="{ 'pipe-btn--active': currentPipelineMode === 'direct' }"
              :disabled="pipelineSaving"
              @click="setPipelineMode('direct')"
            >
              Direct
            </button>
            <button
              type="button"
              class="pipe-btn pipe-btn--protected"
              :class="{ 'pipe-btn--active': currentPipelineMode === 'branch_approval' }"
              :disabled="pipelineSaving"
              @click="setPipelineMode('branch_approval')"
            >
              Branch → Approval
            </button>
          </div>
        </div>

        <button
          v-if="activeProject"
          type="button"
          class="ae-btn ae-btn--sm"
          @click="openSubmitModal"
        >
          Submit Review
        </button>

        <button
          v-if="!isAndroid"
          type="button"
          class="ae-btn ae-btn--primary ae-btn--sm"
          @click="openDesktopVsCode()"
        >
          Open in VS Code
        </button>
      </div>
    </header>

    <!-- TAB 1: PR REVIEWS & DIFF WORKBENCH -->
    <section
      v-if="activeTab === 'reviews'"
      class="reviews-layout"
      :class="{ 'reviews-layout--detail': mobileReviewOpen && Boolean(selectedReview) }"
    >
      <!-- Left Review Queue -->
      <aside class="review-list-pane">
        <div class="pane-head">
          <span class="overline">Code Reviews ({{ codeReviews.length }})</span>
          <label class="all-toggle">
            <input v-model="showAllProjects" type="checkbox" />
            <span>All projects</span>
          </label>
        </div>

        <div v-if="codeReviews.length === 0" class="empty-rail">
          <p class="empty-title">No code reviews yet</p>
          <p class="empty-sub">
            Switch this project to <strong>Branch → Approval</strong> mode and sessions will
            automatically branch, commit, and submit diffs here instead of pushing directly.
          </p>
          <button
            v-if="activeProject"
            type="button"
            class="ae-btn ae-btn--sm"
            @click="openSubmitModal"
          >
            Submit Current Branch
          </button>
        </div>

        <div v-else class="review-items">
          <button
            v-for="item in codeReviews"
            :key="item.id"
            type="button"
            class="review-row"
            :class="{ 'review-row--active': selectedReview?.id === item.id }"
            @click="
              selectedReviewId = item.id;
              mobileReviewOpen = true;
            "
          >
            <div class="review-row-top">
              <span class="ae-pill mono" :class="statusBadgeClass(item.status)">
                {{ item.status }}
              </span>
              <span class="review-time mono">{{ formatTime(item.created_at) }}</span>
            </div>
            <div class="review-row-title">{{ item.title }}</div>
            <div v-if="parsePreview(item)" class="review-row-meta mono">
              <span class="branch-tag">{{ parsePreview(item)?.branch }}</span>
              <span class="stat-ins">+{{ parsePreview(item)?.total_insertions ?? 0 }}</span>
              <span class="stat-del">-{{ parsePreview(item)?.total_deletions ?? 0 }}</span>
            </div>
          </button>
        </div>
      </aside>

      <!-- Right Review Detail + File Tree + Diff -->
      <div class="review-detail-pane">
        <div v-if="!selectedReview || !activePreview" class="empty-detail">
          <p class="empty-title">Select a code review to inspect its diff</p>
          <p class="empty-sub">
            You can inspect unified diffs, jump to any changed file in VS Code, or approve to
            automatically create a PR / merge.
          </p>
        </div>

        <template v-else>
          <!-- Review Header -->
          <div class="detail-header">
            <button
              type="button"
              class="ae-btn ae-btn--ghost ae-btn--sm mobile-back-btn"
              @click="mobileReviewOpen = false"
            >
              ‹ Reviews
            </button>
            <div class="detail-title-col">
              <div class="detail-badges">
                <span class="ae-pill mono" :class="statusBadgeClass(selectedReview.status)">
                  {{ selectedReview.status }}
                </span>
                <span class="branch-pill mono">
                  {{ activePreview.base_branch }} ← {{ activePreview.branch }}
                </span>
                <span v-if="activePreview.session_name" class="session-pill">
                  Session: {{ activePreview.session_name }}
                </span>
                <span class="diff-totals mono">
                  <span class="stat-ins">+{{ activePreview.total_insertions }}</span>
                  <span class="stat-del">-{{ activePreview.total_deletions }}</span>
                  <span>({{ activePreview.files_changed.length }} files)</span>
                </span>
              </div>
              <h2 class="detail-title">{{ selectedReview.title }}</h2>
              <p v-if="selectedReview.summary" class="detail-summary">
                {{ selectedReview.summary }}
              </p>
            </div>

            <div class="detail-actions">
              <button
                type="button"
                class="ae-btn ae-btn--sm"
                @click="router.push({ path: '/approvals', query: { id: selectedReview.id } })"
              >
                Approval Link
              </button>
              <button
                v-if="!isAndroid"
                type="button"
                class="ae-btn ae-btn--sm"
                @click="openDesktopVsCode({ path: activePreview.repo_path })"
              >
                VS Code
              </button>
            </div>
          </div>

          <!-- Fulfilled / Denied Outcome Strip -->
          <div
            v-if="selectedReview.status !== 'pending'"
            class="outcome-banner"
            :class="
              selectedReview.status === 'denied'
                ? 'outcome-banner--denied'
                : 'outcome-banner--ok'
            "
          >
            <div class="outcome-main">
              <strong>
                {{
                  selectedReview.status === 'fulfilled'
                    ? 'Approved & Completed'
                    : selectedReview.status === 'denied'
                      ? 'Changes Requested'
                      : 'Approved'
                }}
              </strong>
              <span v-if="selectedReview.decision_note" class="outcome-note">
                — {{ selectedReview.decision_note }}
              </span>
              <span v-if="execResult?.error" class="outcome-err mono">
                Error: {{ execResult.error }}
              </span>
            </div>
            <div class="outcome-links">
              <a
                v-if="typeof execResult?.pr_url === 'string' && execResult.pr_url"
                :href="String(execResult.pr_url)"
                target="_blank"
                rel="noopener"
                class="ae-btn ae-btn--primary ae-btn--sm"
                @click="openExternalLink(String(execResult.pr_url), $event)"
              >
                Open Pull Request ↗
              </a>
              <a
                v-else-if="typeof execResult?.compare_url === 'string' && execResult.compare_url"
                :href="String(execResult.compare_url)"
                target="_blank"
                rel="noopener"
                class="ae-btn ae-btn--sm"
                @click="openExternalLink(String(execResult.compare_url), $event)"
              >
                Open Compare URL ↗
              </a>
            </div>
          </div>

          <!-- Split Changed Files + Diff Viewer -->
          <div class="diff-workbench">
            <aside class="changed-files-col">
              <div class="cf-head">
                <span>Changed Files</span>
                <button
                  v-if="selectedDiffFile"
                  type="button"
                  class="link-btn"
                  @click="selectFileDiff(null)"
                >
                  All
                </button>
              </div>
              <div class="cf-list">
                <div
                  v-for="f in activePreview.files_changed"
                  :key="f.path"
                  class="cf-row"
                  :class="{ 'cf-row--active': selectedDiffFile === f.path }"
                  @click="selectFileDiff(f.path)"
                >
                  <span class="fstat mono" :class="fileStatusClass(f.status)">{{ f.status }}</span>
                  <span class="cf-path mono" :title="f.path">{{ f.path }}</span>
                  <span class="cf-counts mono">
                    <span v-if="f.insertions" class="stat-ins">+{{ f.insertions }}</span>
                    <span v-if="f.deletions" class="stat-del">-{{ f.deletions }}</span>
                  </span>
                  <button
                    v-if="!isAndroid"
                    type="button"
                    class="cf-open-btn"
                    title="Open file in VS Code"
                    @click.stop="openDesktopVsCode({ path: activePreview.repo_path, file: f.path })"
                  >
                    ↗
                  </button>
                </div>
              </div>

              <div v-if="activePreview.commits?.length" class="commits-box">
                <div class="cf-head">Commits ({{ activePreview.commits.length }})</div>
                <div v-for="c in activePreview.commits" :key="c.sha" class="commit-row">
                  <span class="commit-sha mono">{{ c.short_sha }}</span>
                  <span class="commit-subj">{{ c.subject }}</span>
                </div>
              </div>
            </aside>

            <div class="diff-viewer-col">
              <div class="diff-viewer-head mono">
                <span>
                  {{ selectedDiffFile ? selectedDiffFile : 'Full Unified Diff' }}
                  <span v-if="!selectedDiffFile && activePreview.diff_truncated" class="trunc-tag">
                    (preview truncated — click any file on the left for full diff)
                  </span>
                </span>
                <button
                  v-if="selectedDiffFile && !isAndroid"
                  type="button"
                  class="link-btn"
                  @click="openDesktopVsCode({ path: activePreview.repo_path, file: selectedDiffFile })"
                >
                  Open file in VS Code ↗
                </button>
              </div>

              <div v-if="loadingFileDiff" class="diff-loading">Loading file diff…</div>
              <div v-else-if="!parsedDiffLines.length" class="diff-loading">
                No diff lines available for this selection.
              </div>
              <pre v-else class="diff-code mono"><div
                v-for="(line, idx) in parsedDiffLines"
                :key="idx"
                class="diff-line"
                :class="`diff-line--${line.kind}`"
              >{{ line.text }}</div></pre>
            </div>
          </div>

          <!-- Sticky Decision Footer (for Pending Reviews) -->
          <footer v-if="selectedReview.status === 'pending'" class="decision-bar">
            <select v-model="reviewAction" class="ae-input ae-input--sm action-select">
              <option value="create_pr" :disabled="!activePreview.has_remote">
                Approve → Push &amp; Create PR
              </option>
              <option value="merge_and_push" :disabled="!activePreview.has_remote">
                Approve → Merge into {{ activePreview.base_branch }} &amp; Push
              </option>
              <option value="push_branch" :disabled="!activePreview.has_remote">
                Approve → Push Branch Only
              </option>
              <option value="merge_local">
                Approve → Merge Locally into {{ activePreview.base_branch }}
              </option>
            </select>

            <input
              v-model="reviewNote"
              type="text"
              class="ae-input ae-input--sm note-input"
              placeholder="Optional note or change-request feedback (sent straight back to session on Request Changes)…"
              @keydown.enter.ctrl="decideSelected(true)"
            />

            <button
              type="button"
              class="ae-btn ae-btn--danger ae-btn--sm"
              :disabled="deciding"
              @click="decideSelected(false)"
            >
              Request Changes
            </button>
            <button
              type="button"
              class="ae-btn ae-btn--primary ae-btn--sm"
              :disabled="deciding"
              @click="decideSelected(true)"
            >
              {{ deciding ? 'Executing…' : 'Approve & Execute' }}
            </button>
          </footer>
        </template>
      </div>
    </section>

    <!-- TAB 2: INTEGRATED VS CODE WEB IDE -->
    <section v-else-if="activeTab === 'vscode'" class="vscode-pane">
      <div v-if="vsStatus?.web_running && vsStatus.folder_url" class="vscode-live-wrap">
        <div class="vscode-bar">
          <div class="vs-meta-wrap">
            <span
              class="vs-status-dot"
              :class="isVsCodeBootstrapping ? 'vs-status-dot--boot' : 'vs-status-dot--live'"
            />
            <span class="mono vs-meta">
              Integrated VS Code ({{ vsStatus.web_backend ?? 'web' }}) •
              {{ vsStatus.project_path }}
            </span>
          </div>
          <div class="vs-bar-actions">
            <button type="button" class="ae-btn ae-btn--sm" @click="reloadVsCodeIframe">
              Reload
            </button>
            <a
              :href="vsStatus.folder_url"
              target="_blank"
              rel="noopener"
              class="ae-btn ae-btn--sm"
              @click="openExternalLink(vsStatus.folder_url, $event)"
            >
              Pop Out ↗
            </a>
            <button
              v-if="!isAndroid"
              type="button"
              class="ae-btn ae-btn--primary ae-btn--sm"
              @click="openDesktopVsCode()"
            >
              Desktop VS Code
            </button>
          </div>
        </div>

        <!-- Sleek dark bootstrap screen while `code serve-web` downloads VS Code Server -->
        <div v-if="isVsCodeBootstrapping" class="vscode-boot-stage">
          <div class="vscode-boot-card">
            <div class="vs-boot-emblem" aria-hidden="true">
              <span class="vs-boot-ring vs-boot-ring--outer" />
              <span class="vs-boot-ring vs-boot-ring--inner" />
              <div class="vs-boot-badge">
                <svg viewBox="0 0 24 24" width="26" height="26" fill="none">
                  <path
                    d="M17.5 3.5L21 5.2v13.6l-3.5 1.7-8.4-6.9-4.1 3.1-1.8-.9V8.2l1.8-.9 4.1 3.1 8.4-6.9Z"
                    stroke="currentColor"
                    stroke-width="1.6"
                    stroke-linejoin="round"
                  />
                  <path d="M17.5 3.5v17" stroke="currentColor" stroke-width="1.5" opacity="0.65" />
                </svg>
              </div>
            </div>

            <div class="vs-boot-heading">
              <h2>Preparing Visual Studio Code</h2>
              <p class="vs-boot-sub">
                {{
                  vsStatus.web_status_message ||
                  'Downloading the latest Visual Studio Code Server bundle…'
                }}
              </p>
            </div>

            <div class="vs-progress-track" role="progressbar" aria-label="Downloading VS Code Server">
              <div class="vs-progress-bar" />
            </div>

            <ul class="vs-boot-steps">
              <li class="vs-boot-step vs-boot-step--done">
                <span class="vs-step-dot">✓</span>
                <span>Local server listening</span>
                <span class="mono vs-step-tag">{{ vsStatus.web_backend ?? 'code-serve-web' }}</span>
              </li>
              <li class="vs-boot-step vs-boot-step--active">
                <span class="vs-step-spinner" />
                <span>Downloading &amp; initializing VS Code Server</span>
                <span class="mono vs-step-tag">{{ vsBootSeconds }}s</span>
              </li>
              <li class="vs-boot-step">
                <span class="vs-step-dot">○</span>
                <span>Opening workspace</span>
                <span class="mono vs-step-tag vs-step-tag--path">
                  {{ vsStatus.project_path?.split('/').slice(-2).join('/') || 'workspace' }}
                </span>
              </li>
            </ul>

            <p class="vs-boot-footnote">
              One-time setup — VS Code Server is cached locally so future launches open instantly.
            </p>

            <div class="vs-cta-row">
              <button
                v-if="!isAndroid"
                type="button"
                class="ae-btn ae-btn--primary"
                @click="openDesktopVsCode()"
              >
                Open in Desktop VS Code
              </button>
              <button
                type="button"
                class="ae-btn"
                :disabled="vsLoading"
                @click="refreshVsCodeStatus"
              >
                {{ vsLoading ? 'Checking…' : 'Check Now' }}
              </button>
            </div>
          </div>
        </div>

        <!-- Ready VS Code workbench iframe with zero-white-flash dark veil -->
        <div v-else class="vscode-iframe-stage">
          <div v-if="!iframeLoaded" class="vscode-iframe-veil">
            <span class="vs-step-spinner vs-step-spinner--lg" />
            <span class="mono">Loading VS Code Workbench…</span>
          </div>
          <iframe
            :key="`${iframeKey}-${vsStatus.folder_url}`"
            :src="vsStatus.folder_url"
            class="vscode-iframe"
            :class="{ 'vscode-iframe--ready': iframeLoaded }"
            title="Integrated VS Code"
            allow="clipboard-read; clipboard-write"
            @load="iframeLoaded = true"
          />
        </div>
      </div>

      <div v-else class="vscode-launch-card">
        <div class="vs-logo">VS</div>
        <h2>Integrated VS Code Workspace</h2>
        <p class="vs-desc">
          Inspect code, browse git history, and review agent branches directly inside Auto-Entity or
          launch Desktop VS Code with one click.
        </p>

        <div v-if="vsStatus?.project_path" class="vs-path mono">
          Workspace: {{ vsStatus.project_path }}
        </div>
        <div v-if="vsError" class="vs-error">{{ vsError }}</div>
        <div v-else-if="vsStatus && !vsStatus.web_available" class="vs-hint">
          Install VS Code (`code-tunnel` / `code-server` / `openvscode-server`) to embed VS Code
          directly inside this tab, or use Desktop VS Code below.
        </div>

        <div class="vs-cta-row">
          <button
            v-if="vsStatus?.web_available"
            type="button"
            class="ae-btn ae-btn--primary"
            :disabled="vsStarting"
            @click="launchVsCodeWeb"
          >
            {{ vsStarting ? 'Starting VS Code Server…' : 'Launch Integrated VS Code' }}
          </button>
          <button v-if="!isAndroid" type="button" class="ae-btn" @click="openDesktopVsCode()">
            Open in Desktop VS Code
          </button>
          <a
            v-if="!isAndroid && vsStatus?.vscode_uri"
            :href="vsStatus.vscode_uri"
            class="ae-btn"
          >
            vscode:// URI
          </a>
        </div>
        <p v-if="vsStatus?.web_backend" class="vs-meta-foot mono">
          Detected web backend: {{ vsStatus.web_backend }}
          <span v-if="vsStatus.desktop_available"> • Desktop CLI ready</span>
        </p>
      </div>
    </section>

    <!-- TAB 3: FAST PROJECT FILES EXPLORER -->
    <section v-else class="files-layout">
      <aside class="files-rail">
        <div class="pane-head">
          <input
            v-model="fileFilter"
            type="text"
            class="ae-input ae-input--sm"
            placeholder="Filter files…"
            style="width: 100%"
          />
        </div>
        <div v-if="filesLoading" class="diff-loading">Scanning workspace…</div>
        <div v-else class="files-list">
          <button
            v-for="entry in filteredFiles"
            :key="entry.rel_path"
            type="button"
            class="file-item mono"
            :class="{ 'file-item--active': activeFilePath === entry.rel_path }"
            @click="openFilePreview(entry.rel_path)"
          >
            {{ entry.rel_path }}
          </button>
        </div>
      </aside>
      <div class="file-viewer">
        <div v-if="!activeFilePath" class="empty-detail">
          <p class="empty-title">Select a file to inspect</p>
        </div>
        <template v-else>
          <div class="diff-viewer-head mono">
            <span>{{ activeFilePath }}</span>
            <button
              v-if="!isAndroid"
              type="button"
              class="link-btn"
              @click="openDesktopVsCode({ file: activeFilePath })"
            >
              Edit in VS Code ↗
            </button>
          </div>
          <div v-if="fileReadLoading" class="diff-loading">Loading file…</div>
          <pre v-else-if="filePreview" class="code-readout mono">{{ filePreview.content }}</pre>
        </template>
      </div>
    </section>

    <!-- Manual Submit Review Modal -->
    <div v-if="submitModalOpen" class="modal-backdrop" @click.self="submitModalOpen = false">
      <div class="modal-card">
        <h3>Submit Branch for Code Review</h3>
        <p class="modal-sub">
          Auto-Entity will isolate your edits onto a feature branch (if on main/master), commit
          uncommitted changes, generate the diff, and queue an Approval item.
        </p>

        <label class="field-lbl">
          <span>Title</span>
          <input
            v-model="submitTitle"
            type="text"
            class="ae-input"
            placeholder="e.g. Add VS Code integration & review pipeline"
          />
        </label>

        <label class="field-lbl">
          <span>Summary</span>
          <textarea
            v-model="submitSummary"
            rows="3"
            class="ae-input"
            placeholder="What changed and how was it verified?"
          />
        </label>

        <div class="field-row">
          <label class="field-lbl" style="flex: 1">
            <span>Branch Name (optional)</span>
            <input
              v-model="submitBranch"
              type="text"
              class="ae-input mono"
              placeholder="auto: ae/<slug>-<hash>"
            />
          </label>
          <label class="field-lbl" style="flex: 1">
            <span>Default Action on Approval</span>
            <select v-model="submitAction" class="ae-input">
              <option value="create_pr">Push &amp; Create PR</option>
              <option value="merge_and_push">Merge &amp; Push</option>
              <option value="push_branch">Push Branch Only</option>
              <option value="merge_local">Merge Locally</option>
            </select>
          </label>
        </div>

        <div v-if="submitError" class="vs-error">{{ submitError }}</div>

        <div class="modal-actions">
          <button type="button" class="ae-btn" @click="submitModalOpen = false">Cancel</button>
          <button
            type="button"
            class="ae-btn ae-btn--primary"
            :disabled="submittingReview"
            @click="submitManualReview"
          >
            {{ submittingReview ? 'Submitting…' : 'Create Branch & Submit Review' }}
          </button>
        </div>
      </div>
    </div>
  </div>
</template>

<style scoped>
.code-shell {
  display: flex;
  flex-direction: column;
  height: 100%;
  min-height: 0;
  background: var(--ae-bg);
}

.code-toolbar {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
  padding: 8px 14px;
  border-bottom: 1px solid var(--ae-border-subtle);
  background: var(--ae-bg-surface);
  flex-shrink: 0;
  flex-wrap: wrap;
}

.code-toolbar-left,
.code-toolbar-right {
  display: flex;
  align-items: center;
  gap: 10px;
  flex-wrap: wrap;
}

.code-tabs {
  display: inline-flex;
  background: var(--ae-surface-2, rgba(255, 255, 255, 0.04));
  border: 1px solid var(--ae-border-subtle);
  border-radius: 8px;
  padding: 2px;
  gap: 2px;
}

.code-tab {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  padding: 5px 11px;
  border: none;
  border-radius: 6px;
  background: transparent;
  color: var(--ae-text-muted);
  font-size: 12.5px;
  font-weight: 500;
  cursor: pointer;
}

.code-tab--active {
  background: var(--ae-accent, #2563eb);
  color: #fff;
}

.tab-badge {
  background: rgba(255, 255, 255, 0.2);
  padding: 0 5px;
  border-radius: 999px;
  font-size: 11px;
}

.live-dot {
  width: 7px;
  height: 7px;
  border-radius: 50%;
  background: #22c55e;
}

.project-chip {
  font-size: 12px;
  color: var(--ae-text-muted);
  padding: 3px 8px;
  border-radius: 6px;
  background: var(--ae-surface-2, rgba(255, 255, 255, 0.04));
  border: 1px solid var(--ae-border-subtle);
}

.pipeline-toggle {
  display: inline-flex;
  align-items: center;
  gap: 7px;
}

.pipeline-label {
  font-size: 11px;
  text-transform: uppercase;
  letter-spacing: 0.04em;
  color: var(--ae-text-muted);
}

.pipeline-seg {
  display: inline-flex;
  border: 1px solid var(--ae-border-subtle);
  border-radius: 7px;
  overflow: hidden;
}

.pipe-btn {
  padding: 4px 9px;
  font-size: 11.5px;
  border: none;
  background: transparent;
  color: var(--ae-text-muted);
  cursor: pointer;
}

.pipe-btn--active {
  background: var(--ae-surface-3, rgba(255, 255, 255, 0.12));
  color: var(--ae-text-primary);
  font-weight: 600;
}

.pipe-btn--protected.pipe-btn--active {
  background: rgba(16, 185, 129, 0.2);
  color: #34d399;
}

/* Reviews Split */
.reviews-layout {
  display: grid;
  grid-template-columns: 280px 1fr;
  flex: 1;
  min-height: 0;
}

.review-list-pane {
  border-right: 1px solid var(--ae-border-subtle);
  display: flex;
  flex-direction: column;
  min-height: 0;
  background: var(--ae-bg-surface);
}

.pane-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  padding: 10px 12px;
  border-bottom: 1px solid var(--ae-border-subtle);
  gap: 8px;
}

.all-toggle {
  display: inline-flex;
  align-items: center;
  gap: 5px;
  font-size: 11.5px;
  color: var(--ae-text-muted);
  cursor: pointer;
}

.review-items {
  overflow-y: auto;
  flex: 1;
}

.review-row {
  width: 100%;
  text-align: left;
  border: none;
  border-bottom: 1px solid var(--ae-border-subtle);
  background: transparent;
  padding: 10px 12px;
  cursor: pointer;
  display: flex;
  flex-direction: column;
  gap: 5px;
  color: var(--ae-text-primary);
}

.review-row:hover {
  background: rgba(255, 255, 255, 0.03);
}

.review-row--active {
  background: rgba(37, 99, 235, 0.12);
  border-left: 3px solid var(--ae-accent, #3b82f6);
}

.review-row-top {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 6px;
}

.review-time {
  font-size: 10.5px;
  color: var(--ae-text-muted);
}

.review-row-title {
  font-size: 13px;
  font-weight: 600;
  line-height: 1.3;
}

.review-row-meta {
  display: flex;
  align-items: center;
  gap: 8px;
  font-size: 11px;
  color: var(--ae-text-muted);
}

.branch-tag {
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  max-width: 150px;
}

.stat-ins {
  color: #34d399;
}

.stat-del {
  color: #fb7185;
}

.review-detail-pane {
  display: flex;
  flex-direction: column;
  min-height: 0;
  overflow: hidden;
}

.detail-header {
  display: flex;
  justify-content: space-between;
  align-items: flex-start;
  gap: 14px;
  padding: 12px 16px;
  border-bottom: 1px solid var(--ae-border-subtle);
  background: var(--ae-bg-surface);
}

.detail-badges {
  display: flex;
  align-items: center;
  gap: 8px;
  flex-wrap: wrap;
  margin-bottom: 6px;
}

.branch-pill {
  font-size: 11.5px;
  padding: 2px 8px;
  border-radius: 6px;
  background: rgba(59, 130, 246, 0.14);
  color: #60a5fa;
}

.session-pill {
  font-size: 11.5px;
  padding: 2px 8px;
  border-radius: 6px;
  background: rgba(255, 255, 255, 0.06);
  color: var(--ae-text-muted);
}

.diff-totals {
  display: inline-flex;
  gap: 6px;
  font-size: 11.5px;
  color: var(--ae-text-muted);
}

.detail-title {
  margin: 0;
  font-size: 16px;
  font-weight: 650;
}

.detail-summary {
  margin: 4px 0 0;
  font-size: 12.5px;
  color: var(--ae-text-muted);
}

.detail-actions {
  display: flex;
  gap: 6px;
  flex-shrink: 0;
}

.outcome-banner {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
  padding: 8px 16px;
  font-size: 12.5px;
  border-bottom: 1px solid var(--ae-border-subtle);
}

.outcome-banner--ok {
  background: rgba(16, 185, 129, 0.12);
  color: #6ee7b7;
}

.outcome-banner--denied {
  background: rgba(244, 63, 94, 0.12);
  color: #fda4af;
}

.outcome-err {
  color: #fb7185;
  margin-left: 8px;
}

.diff-workbench {
  display: grid;
  grid-template-columns: 250px 1fr;
  flex: 1;
  min-height: 0;
}

.changed-files-col {
  border-right: 1px solid var(--ae-border-subtle);
  display: flex;
  flex-direction: column;
  min-height: 0;
  overflow-y: auto;
  background: var(--ae-bg-surface);
}

.cf-head {
  display: flex;
  justify-content: space-between;
  align-items: center;
  padding: 8px 10px;
  font-size: 11px;
  text-transform: uppercase;
  letter-spacing: 0.04em;
  color: var(--ae-text-muted);
  border-bottom: 1px solid var(--ae-border-subtle);
}

.cf-row {
  display: flex;
  align-items: center;
  gap: 6px;
  padding: 6px 8px;
  font-size: 11.5px;
  cursor: pointer;
  border-bottom: 1px solid rgba(255, 255, 255, 0.03);
}

.cf-row:hover {
  background: rgba(255, 255, 255, 0.04);
}

.cf-row--active {
  background: rgba(59, 130, 246, 0.15);
}

.fstat {
  width: 16px;
  text-align: center;
  font-weight: 700;
  font-size: 10.5px;
  flex-shrink: 0;
}

.fstat--add { color: #34d399; }
.fstat--del { color: #fb7185; }
.fstat--mod { color: #fbbf24; }
.fstat--ren { color: #60a5fa; }

.cf-path {
  flex: 1;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.cf-counts {
  display: inline-flex;
  gap: 4px;
  font-size: 10.5px;
  flex-shrink: 0;
}

.cf-open-btn {
  border: none;
  background: transparent;
  color: var(--ae-text-muted);
  cursor: pointer;
  padding: 0 3px;
  font-size: 11px;
}

.cf-open-btn:hover {
  color: var(--ae-text-primary);
}

.commits-box {
  margin-top: auto;
  border-top: 1px solid var(--ae-border-subtle);
}

.commit-row {
  display: flex;
  gap: 6px;
  padding: 5px 10px;
  font-size: 11.5px;
}

.commit-sha {
  color: #60a5fa;
  flex-shrink: 0;
}

.commit-subj {
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  color: var(--ae-text-muted);
}

.diff-viewer-col {
  display: flex;
  flex-direction: column;
  min-height: 0;
  overflow: hidden;
}

.diff-viewer-head {
  display: flex;
  justify-content: space-between;
  align-items: center;
  padding: 7px 12px;
  font-size: 11.5px;
  border-bottom: 1px solid var(--ae-border-subtle);
  background: rgba(255, 255, 255, 0.02);
  color: var(--ae-text-muted);
}

.trunc-tag {
  color: #fbbf24;
  margin-left: 6px;
}

.diff-code {
  margin: 0;
  padding: 8px 0;
  overflow: auto;
  flex: 1;
  font-size: 12px;
  line-height: 1.48;
  background: #0b0f17;
  color: #cbd5e1;
}

.diff-line {
  padding: 0 12px;
  white-space: pre;
}

.diff-line--add {
  background: rgba(16, 185, 129, 0.14);
  color: #a7f3d0;
}

.diff-line--del {
  background: rgba(244, 63, 94, 0.14);
  color: #fecdd3;
}

.diff-line--hunk {
  background: rgba(56, 189, 248, 0.12);
  color: #7dd3fc;
}

.diff-line--meta {
  color: #94a3b8;
  font-weight: 600;
}

.decision-bar {
  display: flex;
  align-items: center;
  gap: 8px;
  padding: 10px 14px;
  border-top: 1px solid var(--ae-border-subtle);
  background: var(--ae-bg-surface);
  flex-wrap: wrap;
}

.action-select {
  width: 245px;
}

.note-input {
  flex: 1;
  min-width: 200px;
}

/* Integrated VS Code Tab */
.vscode-pane {
  flex: 1;
  min-height: 0;
  display: flex;
  flex-direction: column;
}

.vscode-live-wrap {
  flex: 1;
  min-height: 0;
  display: flex;
  flex-direction: column;
}

.vscode-bar {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
  padding: 6px 12px;
  border-bottom: 1px solid var(--ae-border-subtle);
  background: var(--ae-bg-surface);
  font-size: 12px;
}

.vs-meta-wrap {
  display: flex;
  align-items: center;
  gap: 8px;
  min-width: 0;
}

.vs-meta {
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.vs-status-dot {
  width: 7px;
  height: 7px;
  border-radius: 999px;
  flex-shrink: 0;
}

.vs-status-dot--live {
  background: var(--ae-emerald-fg);
  box-shadow: 0 0 8px var(--ae-emerald-border);
}

.vs-status-dot--boot {
  background: var(--ae-accent-primary);
  box-shadow: 0 0 8px var(--ae-accent-border);
  animation: vsPulse 1.4s ease-in-out infinite;
}

.vs-bar-actions {
  display: flex;
  gap: 6px;
  flex-shrink: 0;
}

.vscode-iframe-stage {
  position: relative;
  flex: 1;
  min-height: 0;
  display: flex;
  background: var(--ae-bg-canvas);
}

.vscode-iframe-veil {
  position: absolute;
  inset: 0;
  display: flex;
  flex-direction: column;
  align-items: center;
  justify-content: center;
  gap: 12px;
  background: var(--ae-bg-canvas);
  color: var(--ae-text-secondary);
  font-size: 12px;
  z-index: 2;
}

.vscode-iframe {
  flex: 1;
  width: 100%;
  border: none;
  background: var(--ae-bg-canvas);
  opacity: 0;
  transition: opacity 0.22s ease;
}

.vscode-iframe--ready {
  opacity: 1;
}

.vscode-boot-stage {
  flex: 1;
  min-height: 0;
  display: flex;
  align-items: center;
  justify-content: center;
  padding: 28px;
  background: var(--ae-bg-canvas-glow), var(--ae-bg-canvas);
}

.vscode-boot-card {
  width: min(500px, 100%);
  padding: 30px 28px 26px;
  border-radius: var(--ae-radius-lg);
  background: var(--ae-bg-glass);
  border: 1px solid var(--ae-border-default);
  box-shadow: var(--ae-shadow-popover);
  backdrop-filter: blur(14px);
  display: flex;
  flex-direction: column;
  align-items: center;
  text-align: center;
  gap: 16px;
}

.vs-boot-emblem {
  position: relative;
  width: 72px;
  height: 72px;
  display: flex;
  align-items: center;
  justify-content: center;
}

.vs-boot-ring {
  position: absolute;
  inset: 0;
  border-radius: var(--ae-radius-full);
  border: 1px solid var(--ae-accent-border);
}

.vs-boot-ring--outer {
  animation: vsRingPulse 2.4s cubic-bezier(0.2, 0.7, 0.2, 1) infinite;
}

.vs-boot-ring--inner {
  inset: 8px;
  border-color: var(--ae-accent-border);
  animation: vsRingPulse 2.4s cubic-bezier(0.2, 0.7, 0.2, 1) 0.7s infinite;
}

.vs-boot-badge {
  position: relative;
  z-index: 1;
  width: 48px;
  height: 48px;
  border-radius: var(--ae-radius-md);
  background: linear-gradient(135deg, var(--ae-accent-primary) 0%, var(--ae-accent-primary-hover) 100%);
  color: var(--ae-text-inverse);
  display: flex;
  align-items: center;
  justify-content: center;
  box-shadow: var(--ae-accent-glow);
}

.vs-boot-heading {
  display: flex;
  flex-direction: column;
  gap: 5px;
}

.vs-boot-heading h2 {
  margin: 0;
  font-size: 17px;
  font-weight: 700;
  letter-spacing: -0.01em;
  color: var(--ae-text-primary);
}

.vs-boot-sub {
  margin: 0;
  font-size: 12.5px;
  color: var(--ae-text-secondary);
  line-height: 1.45;
}

.vs-progress-track {
  width: 100%;
  height: 5px;
  border-radius: var(--ae-radius-full);
  background: var(--ae-bg-sunken);
  border: 1px solid var(--ae-border-subtle);
  overflow: hidden;
  position: relative;
}

.vs-progress-bar {
  position: absolute;
  top: 0;
  bottom: 0;
  width: 42%;
  border-radius: var(--ae-radius-full);
  background: linear-gradient(90deg, var(--ae-accent-primary), var(--ae-cyan-fg));
  box-shadow: var(--ae-accent-glow);
  animation: vsIndeterminate 1.5s ease-in-out infinite;
}

.vs-boot-steps {
  list-style: none;
  margin: 0;
  padding: 10px 12px;
  width: 100%;
  border-radius: var(--ae-radius-md);
  background: var(--ae-bg-sunken);
  border: 1px solid var(--ae-border-subtle);
  display: flex;
  flex-direction: column;
  gap: 8px;
  text-align: left;
}

.vs-boot-step {
  display: flex;
  align-items: center;
  gap: 9px;
  font-size: 12px;
  color: var(--ae-text-muted);
}

.vs-boot-step--done {
  color: var(--ae-emerald-fg);
}

.vs-boot-step--active {
  color: var(--ae-text-primary);
  font-weight: 500;
}

.vs-step-dot {
  width: 14px;
  text-align: center;
  font-size: 11px;
  flex-shrink: 0;
}

.vs-step-spinner {
  width: 13px;
  height: 13px;
  border-radius: var(--ae-radius-full);
  border: 2px solid var(--ae-accent-primary-soft);
  border-top-color: var(--ae-accent-primary);
  flex-shrink: 0;
  animation: vsSpin 0.8s linear infinite;
}

.vs-step-spinner--lg {
  width: 24px;
  height: 24px;
  border-width: 2.5px;
}

.vs-step-tag {
  margin-left: auto;
  font-size: 10.5px;
  color: var(--ae-text-secondary);
  padding: 1px 6px;
  border-radius: var(--ae-radius-xs);
  background: var(--ae-bg-surface);
  border: 1px solid var(--ae-border-subtle);
}

.vs-step-tag--path {
  max-width: 170px;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.vs-boot-footnote {
  margin: 0;
  font-size: 11.5px;
  color: var(--ae-text-muted);
}

@keyframes vsSpin {
  to {
    transform: rotate(360deg);
  }
}

@keyframes vsPulse {
  0%,
  100% {
    opacity: 1;
  }
  50% {
    opacity: 0.4;
  }
}

@keyframes vsRingPulse {
  0% {
    transform: scale(0.86);
    opacity: 0.7;
  }
  100% {
    transform: scale(1.24);
    opacity: 0;
  }
}

@keyframes vsIndeterminate {
  0% {
    left: -42%;
  }
  100% {
    left: 100%;
  }
}

.vscode-launch-card {
  margin: auto;
  max-width: 520px;
  padding: 28px;
  border-radius: 12px;
  border: 1px solid var(--ae-border-subtle);
  background: var(--ae-bg-surface);
  text-align: center;
  display: flex;
  flex-direction: column;
  align-items: center;
  gap: 12px;
}

.vs-logo {
  width: 48px;
  height: 48px;
  border-radius: 12px;
  background: linear-gradient(135deg, #007acc, #1f9cf0);
  color: #fff;
  font-weight: 800;
  font-size: 20px;
  display: flex;
  align-items: center;
  justify-content: center;
}

.vs-desc {
  margin: 0;
  font-size: 13px;
  color: var(--ae-text-muted);
}

.vs-path {
  font-size: 11.5px;
  padding: 5px 10px;
  border-radius: 6px;
  background: rgba(255, 255, 255, 0.04);
  border: 1px solid var(--ae-border-subtle);
  word-break: break-all;
}

.vs-error {
  color: #fb7185;
  font-size: 12.5px;
}

.vs-hint {
  color: var(--ae-text-muted);
  font-size: 12px;
}

.vs-cta-row {
  display: flex;
  gap: 8px;
  flex-wrap: wrap;
  justify-content: center;
  margin-top: 6px;
}

.vs-meta-foot {
  font-size: 11px;
  color: var(--ae-text-muted);
  margin: 4px 0 0;
}

/* Files Tab */
.files-layout {
  display: grid;
  grid-template-columns: 280px 1fr;
  flex: 1;
  min-height: 0;
}

.files-rail {
  border-right: 1px solid var(--ae-border-subtle);
  display: flex;
  flex-direction: column;
  min-height: 0;
  background: var(--ae-bg-surface);
}

.files-list {
  overflow-y: auto;
  flex: 1;
}

.file-item {
  width: 100%;
  text-align: left;
  border: none;
  background: transparent;
  color: var(--ae-text-muted);
  padding: 6px 12px;
  font-size: 11.5px;
  cursor: pointer;
  display: block;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.file-item:hover {
  background: rgba(255, 255, 255, 0.04);
  color: var(--ae-text-primary);
}

.file-item--active {
  background: rgba(59, 130, 246, 0.14);
  color: var(--ae-text-primary);
}

.file-viewer {
  display: flex;
  flex-direction: column;
  min-height: 0;
}

.code-readout {
  margin: 0;
  padding: 14px;
  overflow: auto;
  flex: 1;
  font-size: 12px;
  line-height: 1.5;
  background: #0b0f17;
  color: #e2e8f0;
}

.empty-rail,
.empty-detail,
.diff-loading {
  padding: 24px 16px;
  color: var(--ae-text-muted);
  font-size: 12.5px;
}

.empty-title {
  font-weight: 600;
  color: var(--ae-text-primary);
  margin: 0 0 6px;
}

.empty-sub {
  margin: 0 0 12px;
  line-height: 1.45;
}

.link-btn {
  border: none;
  background: transparent;
  color: #60a5fa;
  cursor: pointer;
  font-size: 11.5px;
  padding: 0;
}

/* Modal */
.modal-backdrop {
  position: fixed;
  inset: 0;
  background: rgba(0, 0, 0, 0.65);
  display: flex;
  align-items: center;
  justify-content: center;
  padding: 16px 12px calc(16px + env(safe-area-inset-bottom, 0px));
  z-index: 60;
}

.modal-card {
  width: 500px;
  max-width: 94vw;
  max-height: 86dvh;
  overflow-y: auto;
  background: var(--ae-bg-surface);
  border: 1px solid var(--ae-border-subtle);
  border-radius: 12px;
  padding: 18px 20px;
  display: flex;
  flex-direction: column;
  gap: 12px;
}

.modal-card h3 {
  margin: 0;
  font-size: 16px;
}

.modal-sub {
  margin: 0;
  font-size: 12.5px;
  color: var(--ae-text-muted);
}

.field-lbl {
  display: flex;
  flex-direction: column;
  gap: 4px;
  font-size: 12px;
  color: var(--ae-text-muted);
}

.field-row {
  display: flex;
  gap: 10px;
  flex-wrap: wrap;
}

.modal-actions {
  display: flex;
  justify-content: flex-end;
  flex-wrap: wrap;
  gap: 8px;
  margin-top: 4px;
}

.mobile-back-btn {
  display: none;
}

@media (max-width: 900px) {
  .code-toolbar {
    padding: 8px 10px;
    gap: 8px;
  }

  .project-chip,
  .pipeline-label {
    display: none;
  }

  .code-toolbar-right {
    gap: 6px;
  }

  .mobile-back-btn {
    display: inline-flex;
    flex-shrink: 0;
  }

  .reviews-layout,
  .diff-workbench,
  .files-layout {
    grid-template-columns: minmax(0, 1fr);
  }

  .reviews-layout:not(.reviews-layout--detail) .review-detail-pane {
    display: none;
  }

  .reviews-layout.reviews-layout--detail .review-list-pane {
    display: none;
  }

  .review-list-pane {
    max-height: none;
    height: 100%;
    overflow-y: auto;
  }

  .review-detail-pane {
    overflow-y: auto;
    -webkit-overflow-scrolling: touch;
  }

  .diff-workbench {
    display: flex;
    flex-direction: column;
    overflow: visible;
    flex: 1 0 auto;
  }

  .changed-files-col {
    max-height: 140px;
    border-right: none;
    border-bottom: 1px solid var(--ae-border-subtle);
    overflow-y: auto;
    flex-shrink: 0;
  }

  .diff-viewer-col {
    min-height: 260px;
    overflow-x: auto;
  }

  .decision-bar {
    flex-wrap: wrap;
    padding: 10px;
    gap: 8px;
  }

  .action-select,
  .note-input {
    width: 100%;
    min-width: 0;
    flex: 1 1 100%;
  }

  .files-rail {
    max-height: 34dvh;
    overflow-y: auto;
    border-right: none;
    border-bottom: 1px solid var(--ae-border-subtle);
  }

  .detail-header,
  .vscode-bar {
    flex-wrap: wrap;
    gap: 8px;
    padding: 10px 12px;
  }

  .field-row {
    flex-direction: column;
  }
}
</style>
