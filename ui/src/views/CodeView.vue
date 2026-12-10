<script setup lang="ts">
import { computed, onMounted, onUnmounted, ref, watch } from 'vue';
import { useRoute, useRouter } from 'vue-router';
import { useAppStore } from '@/stores/app';
import { useSettingsStore } from '@/stores/settings';
import { isAndroidNativeApp, openAuthBrowser } from '@/services/androidBridge';
import { safeHttpUrl, safeVsCodeIframeUrl } from '@/utils/urlSafety';
import { copyTextWithToast, openContextMenu, type ContextMenuItem } from '@/composables/useContextMenu';
import AeReviewSummary from '@/components/AeReviewSummary.vue';
import AeDiffViewer from '@/components/AeDiffViewer.vue';
import type {
  ApprovalItem,
  CodeFileDiffResponse,
  CodeFileItem,
  CodeReviewAction,
  CodeReviewPreview,
  FilePreviewResponse,
  ProjectCodeOverview,
  TouchedCodeFile,
  VsCodeStatusResponse,
} from '@/types/protocol';

const app = useAppStore();
const settings = useSettingsStore();
const route = useRoute();
const router = useRouter();
const isAndroid = isAndroidNativeApp();

function openExternalLink(url: string, ev?: Event) {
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

const safeVsCodeUrl = computed(() =>
  safeVsCodeIframeUrl(
    vsStatus.value?.folder_url,
    typeof window !== 'undefined' ? window.location.origin : null,
    settings.serverUrl
  )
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

// --- Built-in read-only Code View state (Multi-Repo + Touched + Full Recursive Tree + Live Diffs) ---
const codeOverview = ref<ProjectCodeOverview | null>(null);
const selectedRepoId = ref<string | null>(null);
const filesRailMode = ref<'touched' | 'all'>('touched');
const filesLoading = ref(false);
const fileFilter = ref('');
const activeFilePath = ref<string | null>(null);
const activeFileViewMode = ref<'source' | 'diff'>('source');
const activeDiffScope = ref<'working' | 'commit'>('working');
const activeDiffCommitSha = ref<string | null>(null);
const filePreview = ref<FilePreviewResponse | null>(null);
const fileDiffPreview = ref<CodeFileDiffResponse | null>(null);
const fileReadLoading = ref(false);
const codeWrap = ref(false);
const copiedCode = ref(false);
const collapsedDirs = ref<Record<string, boolean>>({});
let copyCodeTimer: ReturnType<typeof setTimeout> | null = null;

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

const execResult = computed<Record<string, unknown> | null>(() => {
  const res = selectedReview.value?.execution_result;
  if (res && typeof res === 'object' && !Array.isArray(res)) {
    return res as Record<string, unknown>;
  }
  return null;
});

const deliveryBadge = computed<{ label: string; cls: string } | null>(() => {
  const exec = execResult.value;
  if (!exec) return null;
  const mode = typeof exec.delivery_mode === 'string' ? exec.delivery_mode : '';
  const agent =
    (typeof exec.notified_agent_name === 'string' && exec.notified_agent_name) ||
    (typeof exec.notified_agent_id === 'string' && exec.notified_agent_id) ||
    'agent';
  if (mode === 'sent') return { label: `Sent to ${agent}`, cls: 'ae-pill--success' };
  if (mode === 'queued') return { label: `Queued for ${agent}`, cls: 'ae-pill--violet' };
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
    codeOverview.value = null;
    selectedRepoId.value = null;
    activeFilePath.value = null;
    filePreview.value = null;
    fileDiffPreview.value = null;
    mobileFileOpen.value = false;
    if (activeTab.value === 'vscode') void refreshVsCodeStatus();
    if (activeTab.value === 'files') void loadWorkspaceFiles();
  }
);

watch(activeTab, (tab) => {
  if (tab === 'vscode') void refreshVsCodeStatus();
  if (tab === 'files' && !codeOverview.value) void loadWorkspaceFiles();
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
  deciding.value = true;
  try {
    await app.decideApproval(item.id, {
      approve,
      note: reviewNote.value.trim() || undefined,
      override_args: approve ? { action: reviewAction.value } : undefined,
    });
    reviewNote.value = '';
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

async function loadWorkspaceFiles(repoOverride?: string | null) {
  const pid = activeProject.value?.id;
  if (!pid) return;
  filesLoading.value = true;
  try {
    const reqRepo = repoOverride !== undefined ? repoOverride : selectedRepoId.value;
    const overview = await app.projectCodeOverview(pid, reqRepo);
    codeOverview.value = overview;
    selectedRepoId.value = overview.active_repo_id ?? null;

    const totalTouched = overview.working_changes.length + overview.recent_changes.length;
    if (totalTouched === 0 && filesRailMode.value === 'touched') {
      filesRailMode.value = 'all';
    } else if (overview.working_changes.length > 0 && !activeFilePath.value) {
      filesRailMode.value = 'touched';
    }

    // On desktop, auto-select a sensible starting file so the Code View pane is immediately populated
    if (
      !activeFilePath.value &&
      typeof window !== 'undefined' &&
      window.innerWidth > 900
    ) {
      if (overview.working_changes.length > 0) {
        void openTouchedFile(overview.working_changes[0], 'working', false);
      } else if (overview.recent_changes.length > 0) {
        void openTouchedFile(overview.recent_changes[0], 'commit', false);
      } else if (overview.files.length > 0) {
        const preferred =
          overview.files.find((f) => f.rel_path.toLowerCase() === 'readme.md') ??
          overview.files.find((f) => /\.(rs|ts|vue|tsx|py|go)$/i.test(f.rel_path)) ??
          overview.files[0];
        if (preferred) {
          void openFilePreview(preferred.rel_path, false);
        }
      }
    }
  } finally {
    filesLoading.value = false;
  }
}

async function selectCodeRepo(repoId: string) {
  if (selectedRepoId.value === repoId && codeOverview.value) return;
  selectedRepoId.value = repoId;
  activeFilePath.value = null;
  filePreview.value = null;
  fileDiffPreview.value = null;
  collapsedDirs.value = {};
  await loadWorkspaceFiles(repoId);
}

const filteredWorkingChanges = computed<TouchedCodeFile[]>(() => {
  const list = codeOverview.value?.working_changes ?? [];
  const q = fileFilter.value.trim().toLowerCase();
  if (!q) return list;
  return list.filter((c) => c.rel_path.toLowerCase().includes(q));
});

const filteredRecentChanges = computed<TouchedCodeFile[]>(() => {
  const workingSet = new Set((codeOverview.value?.working_changes ?? []).map((c) => c.rel_path));
  const list = (codeOverview.value?.recent_changes ?? []).filter((c) => !workingSet.has(c.rel_path));
  const q = fileFilter.value.trim().toLowerCase();
  if (!q) return list;
  return list.filter(
    (c) =>
      c.rel_path.toLowerCase().includes(q) ||
      (c.commit_subject ?? '').toLowerCase().includes(q)
  );
});

const totalTouchedCount = computed(() => {
  const working = codeOverview.value?.working_changes ?? [];
  const workingSet = new Set(working.map((c) => c.rel_path));
  const recent = (codeOverview.value?.recent_changes ?? []).filter((c) => !workingSet.has(c.rel_path));
  return working.length + recent.length;
});

const workingDirtyCount = computed(() => codeOverview.value?.working_changes.length ?? 0);

const activeFileTouchedInfo = computed<{
  scope: 'working' | 'commit';
  file: TouchedCodeFile;
} | null>(() => {
  const path = activeFilePath.value;
  if (!path || !codeOverview.value) return null;
  const w = codeOverview.value.working_changes.find((c) => c.rel_path === path);
  if (w) return { scope: 'working', file: w };
  const r = codeOverview.value.recent_changes.find((c) => c.rel_path === path);
  if (r) return { scope: 'commit', file: r };
  return null;
});

const filteredFiles = computed<CodeFileItem[]>(() => {
  const files = codeOverview.value?.files ?? [];
  const q = fileFilter.value.trim().toLowerCase();
  if (!q) return files;
  return files.filter((e) => e.rel_path.toLowerCase().includes(q));
});

function fileExtBadge(relPath: string): { label: string; tone: string } {
  const ext = relPath.split('.').pop()?.toLowerCase() ?? '';
  switch (ext) {
    case 'rs':
      return { label: 'RS', tone: 'amber' };
    case 'ts':
    case 'tsx':
      return { label: 'TS', tone: 'cyan' };
    case 'js':
    case 'jsx':
    case 'mjs':
      return { label: 'JS', tone: 'amber' };
    case 'vue':
      return { label: 'VUE', tone: 'emerald' };
    case 'css':
    case 'scss':
      return { label: 'CSS', tone: 'violet' };
    case 'html':
      return { label: 'HTM', tone: 'amber' };
    case 'json':
      return { label: 'JSON', tone: 'cyan' };
    case 'toml':
    case 'yaml':
    case 'yml':
      return { label: ext.toUpperCase().slice(0, 4), tone: 'violet' };
    case 'md':
      return { label: 'MD', tone: 'slate' };
    case 'sh':
    case 'bash':
      return { label: 'SH', tone: 'emerald' };
    case 'py':
      return { label: 'PY', tone: 'cyan' };
    case 'go':
      return { label: 'GO', tone: 'cyan' };
    case 'sql':
      return { label: 'SQL', tone: 'violet' };
    default:
      return { label: ext ? ext.slice(0, 4).toUpperCase() : 'TXT', tone: 'slate' };
  }
}

function formatByteSize(bytes?: number | null): string {
  if (bytes == null || bytes < 0) return '';
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
}

interface GroupedFileDir {
  dir: string;
  files: Array<{
    rel_path: string;
    name: string;
    badge: { label: string; tone: string };
    sizeLabel: string;
    gitStatus?: string | null;
  }>;
}

const groupedFiles = computed<GroupedFileDir[]>(() => {
  const map = new Map<string, GroupedFileDir['files']>();
  for (const entry of filteredFiles.value) {
    const clean = entry.rel_path.replace(/\\/g, '/');
    const slash = clean.lastIndexOf('/');
    const dir = slash >= 0 ? clean.slice(0, slash) : '.';
    const name = slash >= 0 ? clean.slice(slash + 1) : clean;
    if (!map.has(dir)) map.set(dir, []);
    map.get(dir)!.push({
      rel_path: entry.rel_path,
      name,
      badge: fileExtBadge(entry.rel_path),
      sizeLabel: formatByteSize(entry.size_bytes),
      gitStatus: entry.git_status ?? null,
    });
  }
  const dirs = Array.from(map.entries()).sort(([a], [b]) => {
    if (a === '.') return -1;
    if (b === '.') return 1;
    return a.localeCompare(b);
  });
  return dirs.map(([dir, files]) => ({
    dir,
    files: files.sort((a, b) => a.name.localeCompare(b.name)),
  }));
});

function toggleDir(dir: string) {
  collapsedDirs.value = {
    ...collapsedDirs.value,
    [dir]: !collapsedDirs.value[dir],
  };
}

function isDirCollapsed(dir: string): boolean {
  if (fileFilter.value.trim()) return false;
  return Boolean(collapsedDirs.value[dir]);
}

function languageForPath(path?: string | null): string {
  if (!path) return 'Plain Text';
  const ext = path.split('.').pop()?.toLowerCase() ?? '';
  const map: Record<string, string> = {
    rs: 'Rust',
    ts: 'TypeScript',
    tsx: 'TSX',
    js: 'JavaScript',
    jsx: 'JSX',
    mjs: 'JavaScript',
    vue: 'Vue',
    css: 'CSS',
    scss: 'SCSS',
    html: 'HTML',
    json: 'JSON',
    toml: 'TOML',
    yaml: 'YAML',
    yml: 'YAML',
    md: 'Markdown',
    sh: 'Shell',
    bash: 'Shell',
    py: 'Python',
    go: 'Go',
    sql: 'SQL',
    kt: 'Kotlin',
    java: 'Java',
    xml: 'XML',
  };
  return map[ext] ?? 'Plain Text';
}

function escapeHtml(raw: string): string {
  return raw
    .replace(/&/g, '&amp;')
    .replace(/</g, '&lt;')
    .replace(/>/g, '&gt;')
    .replace(/"/g, '&quot;')
    .replace(/'/g, '&#39;');
}

const CODE_KEYWORDS = new Set([
  'fn', 'pub', 'struct', 'enum', 'impl', 'trait', 'let', 'mut', 'const', 'static', 'use', 'mod',
  'match', 'if', 'else', 'for', 'while', 'loop', 'return', 'async', 'await', 'where', 'type',
  'true', 'false', 'self', 'Self', 'super', 'crate', 'move', 'ref', 'as', 'in', 'break', 'continue',
  'import', 'export', 'from', 'default', 'function', 'class', 'interface', 'extends', 'implements',
  'new', 'var', 'try', 'catch', 'finally', 'throw', 'switch', 'case', 'typeof', 'keyof', 'readonly',
  'null', 'undefined', 'void', 'def', 'elif', 'pass', 'with', 'lambda', 'yield', 'None', 'True', 'False',
  'package', 'func', 'go', 'defer', 'chan', 'select', 'range', 'map', 'SELECT', 'FROM', 'WHERE', 'INSERT', 'UPDATE', 'DELETE',
]);

function highlightCodeLine(rawLine: string, lang: string): string {
  if (!rawLine) return ' ';
  const escaped = escapeHtml(rawLine);
  const trimmed = rawLine.trimStart();

  // Whole-line comments
  if (
    trimmed.startsWith('//') ||
    trimmed.startsWith('#') && !['CSS', 'SCSS', 'Markdown'].includes(lang) ||
    trimmed.startsWith('--') && lang === 'SQL' ||
    trimmed.startsWith('/*') ||
    trimmed.startsWith('* ')
  ) {
    return `<span class="tok-comment">${escaped}</span>`;
  }

  // Markdown headings
  if (lang === 'Markdown' && /^#{1,6}\s/.test(trimmed)) {
    return `<span class="tok-keyword">${escaped}</span>`;
  }

  // Lightweight inline token pass (strings, comments, numbers, keywords, PascalCase types)
  const tokenRe =
    /(\/\/.*$|&quot;(?:\\.|(?!&quot;)[^\\])*&quot;|&#39;(?:\\.|(?!&#39;)[^\\])*&#39;|`(?:\\.|[^`\\])*`|\b\d+(?:\.\d+)?\b|\b[A-Za-z_][A-Za-z0-9_]*\b)/g;

  return escaped.replace(tokenRe, (tok) => {
    if (tok.startsWith('//')) return `<span class="tok-comment">${tok}</span>`;
    if (tok.startsWith('&quot;') || tok.startsWith('&#39;') || tok.startsWith('`')) {
      return `<span class="tok-string">${tok}</span>`;
    }
    if (/^\d/.test(tok)) return `<span class="tok-number">${tok}</span>`;
    if (CODE_KEYWORDS.has(tok)) return `<span class="tok-keyword">${tok}</span>`;
    if (/^[A-Z][A-Za-z0-9_]+$/.test(tok)) return `<span class="tok-type">${tok}</span>`;
    return tok;
  });
}

const activeFileLanguage = computed(() => languageForPath(activeFilePath.value));

const activeFileBreadcrumbs = computed(() =>
  activeFilePath.value ? activeFilePath.value.replace(/\\/g, '/').split('/') : []
);

const highlightedCodeLines = computed(() => {
  const content = filePreview.value?.content;
  if (content == null) return [];
  const rawLines = content.split('\n');
  const lang = activeFileLanguage.value;
  const maxLines = 4000;
  const slice = rawLines.length > maxLines ? rawLines.slice(0, maxLines) : rawLines;
  return slice.map((line, idx) => ({
    num: idx + 1,
    html: highlightCodeLine(line, lang),
  }));
});

const totalCodeLines = computed(() => {
  const content = filePreview.value?.content;
  if (content == null) return 0;
  return content.split('\n').length;
});

async function copyActiveFileContent() {
  const txt =
    activeFileViewMode.value === 'diff'
      ? fileDiffPreview.value?.diff
      : filePreview.value?.content;
  if (!txt || typeof navigator === 'undefined' || !navigator.clipboard) return;
  try {
    await navigator.clipboard.writeText(txt);
    copiedCode.value = true;
    if (copyCodeTimer) clearTimeout(copyCodeTimer);
    copyCodeTimer = setTimeout(() => {
      copiedCode.value = false;
    }, 1800);
  } catch {
    app.addToast('warning', 'Copy failed', 'Clipboard access unavailable');
  }
}

async function openFilePreview(path: string, openMobileDetail = true) {
  const pid = activeProject.value?.id;
  if (!pid) return;
  activeFilePath.value = path;
  activeFileViewMode.value = 'source';
  fileDiffPreview.value = null;
  if (openMobileDetail) {
    mobileFileOpen.value = true;
  }
  fileReadLoading.value = true;
  try {
    filePreview.value = await app.projectReadFile(pid, path, selectedRepoId.value);
  } catch (e) {
    filePreview.value = null;
    app.addToast('warning', 'Cannot read file', e instanceof Error ? e.message : String(e));
  } finally {
    fileReadLoading.value = false;
  }
}

async function openTouchedFile(
  item: TouchedCodeFile,
  scope: 'working' | 'commit',
  openMobileDetail = true
) {
  const pid = activeProject.value?.id;
  if (!pid) return;
  activeFilePath.value = item.rel_path;
  activeFileViewMode.value = 'diff';
  activeDiffScope.value = scope;
  activeDiffCommitSha.value = item.commit_sha ?? null;
  filePreview.value = null;
  if (openMobileDetail) {
    mobileFileOpen.value = true;
  }
  fileReadLoading.value = true;
  try {
    fileDiffPreview.value = await app.projectCodeDiff(pid, item.rel_path, {
      repo: selectedRepoId.value,
      scope,
      sha: item.commit_sha ?? null,
    });
  } catch (e) {
    fileDiffPreview.value = null;
    app.addToast('warning', 'Cannot load diff', e instanceof Error ? e.message : String(e));
  } finally {
    fileReadLoading.value = false;
  }
}

async function switchActiveFileViewMode(mode: 'source' | 'diff') {
  const path = activeFilePath.value;
  if (!path || activeFileViewMode.value === mode) return;
  if (mode === 'source') {
    await openFilePreview(path, false);
    return;
  }
  const info = activeFileTouchedInfo.value;
  if (info) {
    await openTouchedFile(info.file, info.scope, false);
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
  if (st === 'A' || st === 'U') return 'fstat--add';
  if (st === 'D') return 'fstat--del';
  if (st === 'R') return 'fstat--ren';
  return 'fstat--mod';
}

function activeRepoAbsPath(): string {
  const repo = codeOverview.value?.repos.find((r) => r.id === selectedRepoId.value);
  return repo?.abs_path || activeProject.value?.workspace_seed || '';
}

function openCodeRepoContextMenu(ev: MouseEvent, repo: ProjectCodeOverview['repos'][number]) {
  const items: ContextMenuItem[] = [
    {
      id: 'select-repo',
      label: 'Switch to Repository',
      icon: 'code',
      action: () => void selectCodeRepo(repo.id),
    },
    {
      id: 'refresh-repo',
      label: 'Refresh Files & Diffs',
      icon: 'refresh',
      action: () => void loadWorkspaceFiles(repo.id),
    },
  ];
  if (!isAndroid) {
    items.push({
      id: 'vscode-repo',
      label: 'Open in VS Code',
      icon: 'external',
      action: () => void openDesktopVsCode({ path: repo.abs_path }),
    });
  }
  items.push({
    id: 'copy-repo-path',
    label: 'Copy Repository Path',
    icon: 'copy',
    separatorBefore: true,
    action: () => void copyTextWithToast(repo.abs_path, 'Repository Path', app.addToast),
  });
  openContextMenu(ev, {
    title: repo.name,
    subtitle: repo.branch || repo.abs_path,
    items,
  });
}

function openTouchedFileContextMenu(
  ev: MouseEvent,
  item: TouchedCodeFile,
  scope: 'working' | 'commit'
) {
  const base = activeRepoAbsPath().replace(/\/+$/, '');
  const fullPath = base ? `${base}/${item.rel_path}` : item.rel_path;
  const items: ContextMenuItem[] = [
    {
      id: 'view-diff',
      label: 'View Diff',
      icon: 'code',
      action: () => void openTouchedFile(item, scope, true),
    },
    {
      id: 'view-source',
      label: 'Open Source File',
      icon: 'open',
      action: () => void openFilePreview(item.rel_path, true),
    },
  ];
  if (!isAndroid) {
    items.push({
      id: 'open-vscode',
      label: 'Open in VS Code',
      icon: 'external',
      action: () => void openDesktopVsCode({ path: base || undefined, file: item.rel_path }),
    });
  }
  items.push({
    id: 'copy-rel',
    label: 'Copy Relative Path',
    icon: 'copy',
    separatorBefore: true,
    action: () => void copyTextWithToast(item.rel_path, 'File Path', app.addToast),
  });
  if (base) {
    items.push({
      id: 'copy-full',
      label: 'Copy Full Path',
      icon: 'folder',
      action: () => void copyTextWithToast(fullPath, 'Full Path', app.addToast),
    });
  }
  if (item.commit_sha) {
    items.push({
      id: 'copy-sha',
      label: 'Copy Commit SHA',
      hint: item.commit_sha.slice(0, 8),
      icon: 'copy',
      action: () => void copyTextWithToast(item.commit_sha!, 'Commit SHA', app.addToast),
    });
  }
  openContextMenu(ev, {
    title: item.rel_path.split('/').pop() || item.rel_path,
    subtitle: item.rel_path,
    items,
  });
}

function openCodeFileContextMenu(ev: MouseEvent, relPath: string) {
  const base = activeRepoAbsPath().replace(/\/+$/, '');
  const fullPath = base ? `${base}/${relPath}` : relPath;
  const items: ContextMenuItem[] = [
    {
      id: 'open-source',
      label: 'Open Source File',
      icon: 'open',
      action: () => void openFilePreview(relPath, true),
    },
  ];
  if (!isAndroid) {
    items.push({
      id: 'open-vscode',
      label: 'Open in VS Code',
      icon: 'external',
      action: () => void openDesktopVsCode({ path: base || undefined, file: relPath }),
    });
  }
  items.push({
    id: 'copy-rel',
    label: 'Copy Relative Path',
    icon: 'copy',
    separatorBefore: true,
    action: () => void copyTextWithToast(relPath, 'File Path', app.addToast),
  });
  if (base) {
    items.push({
      id: 'copy-full',
      label: 'Copy Full Path',
      icon: 'folder',
      action: () => void copyTextWithToast(fullPath, 'Full Path', app.addToast),
    });
  }
  openContextMenu(ev, {
    title: relPath.split('/').pop() || relPath,
    subtitle: relPath,
    items,
  });
}

function openReviewFileContextMenu(ev: MouseEvent, filePath: string) {
  const repoPath = activePreview.value?.repo_path;
  const items: ContextMenuItem[] = [
    {
      id: 'inspect-diff',
      label: 'Inspect File Diff',
      icon: 'code',
      action: () => void selectFileDiff(filePath),
    },
  ];
  if (!isAndroid) {
    items.push({
      id: 'vscode-file',
      label: 'Open in VS Code',
      icon: 'external',
      action: () => void openDesktopVsCode({ path: repoPath, file: filePath }),
    });
  }
  items.push({
    id: 'copy-path',
    label: 'Copy Relative Path',
    icon: 'copy',
    separatorBefore: true,
    action: () => void copyTextWithToast(filePath, 'File Path', app.addToast),
  });
  openContextMenu(ev, {
    title: filePath.split('/').pop() || filePath,
    subtitle: filePath,
    items,
  });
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
            :class="{ 'code-tab--active': activeTab === 'files' }"
            @click="activeTab = 'files'"
          >
            <span>Code View</span>
            <span v-if="workingDirtyCount > 0" class="tab-badge mono">{{ workingDirtyCount }}</span>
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
              class="pipe-btn pipe-btn--protected"
              :class="{ 'pipe-btn--active': currentPipelineMode === 'branch_approval' }"
              :disabled="pipelineSaving"
              @click="setPipelineMode('branch_approval')"
            >
              PR (Approval)
            </button>
            <button
              type="button"
              class="pipe-btn"
              :class="{ 'pipe-btn--active': currentPipelineMode === 'direct' }"
              :disabled="pipelineSaving"
              @click="setPipelineMode('direct')"
            >
              Direct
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
              <div v-if="selectedReview.summary" class="detail-summary-wrap">
                <AeReviewSummary :text="selectedReview.summary" :collapsed-height="112" />
              </div>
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
              <span v-else-if="execResult?.pr_error" class="outcome-note mono">
                ({{ execResult.pr_error }})
              </span>
              <span v-if="deliveryBadge" class="ae-pill mono outcome-delivery-pill" :class="deliveryBadge.cls">
                {{ deliveryBadge.label }}
              </span>
            </div>
            <div class="outcome-links">
              <a
                v-if="typeof execResult?.pr_url === 'string' && safeHttpUrl(execResult.pr_url)"
                :href="safeHttpUrl(String(execResult.pr_url)) ?? undefined"
                target="_blank"
                rel="noopener noreferrer"
                class="ae-btn ae-btn--primary ae-btn--sm"
                @click="openExternalLink(String(execResult.pr_url), $event)"
              >
                Open Pull Request ↗
              </a>
              <a
                v-else-if="typeof execResult?.compare_url === 'string' && safeHttpUrl(execResult.compare_url)"
                :href="safeHttpUrl(String(execResult.compare_url)) ?? undefined"
                target="_blank"
                rel="noopener noreferrer"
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
                  @contextmenu="openReviewFileContextMenu($event, f.path)"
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
              <div v-else class="diff-viewer-scroll">
                <AeDiffViewer
                  :diff="displayedDiff"
                  :default-file-name="selectedDiffFile"
                  :truncated="!selectedDiffFile && Boolean(activePreview.diff_truncated)"
                  :show-vs-code-button="!isAndroid"
                  @open-vscode="(p) => openDesktopVsCode({ path: activePreview?.repo_path, file: p })"
                />
              </div>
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
              placeholder="Note or change-request feedback (sent immediately to agent, or queued if busy)…"
              @keydown.enter.ctrl="decideSelected(true)"
              @keydown.enter.meta="decideSelected(true)"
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
              v-if="safeHttpUrl(vsStatus.folder_url)"
              :href="safeHttpUrl(vsStatus.folder_url) ?? undefined"
              target="_blank"
              rel="noopener noreferrer"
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
                type="button"
                class="ae-btn ae-btn--primary"
                @click="activeTab = 'files'"
              >
                Use Built-In Code View
              </button>
              <button
                v-if="!isAndroid"
                type="button"
                class="ae-btn"
                @click="openDesktopVsCode()"
              >
                Open in Desktop VS Code
              </button>
              <button
                type="button"
                class="ae-btn ae-btn--ghost"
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
            v-if="safeVsCodeUrl"
            :key="`${iframeKey}-${safeVsCodeUrl}`"
            :src="safeVsCodeUrl"
            class="vscode-iframe"
            :class="{ 'vscode-iframe--ready': iframeLoaded }"
            title="Integrated VS Code"
            sandbox="allow-scripts allow-same-origin allow-forms allow-popups allow-modals allow-downloads"
            allow="clipboard-write"
            referrerpolicy="no-referrer"
            @load="iframeLoaded = true"
          />
          <div v-else class="vscode-iframe-veil">
            <span class="mono">Blocked unsafe or same-origin VS Code URL</span>
          </div>
        </div>
      </div>

      <div v-else class="vscode-launch-card">
        <div class="vs-logo">VS</div>
        <h2>Visual Studio Code Web (Optional Install)</h2>
        <p class="vs-desc">
          Preparing Visual Studio Code downloads and starts a local VS Code Server bundle on demand.
          For fast, zero-install read-only code inspection on Desktop or Android, use MetroDeck's Built-In Code View instead.
        </p>

        <div v-if="vsStatus?.project_path" class="vs-path mono">
          Workspace: {{ vsStatus.project_path }}
        </div>
        <div v-if="vsError" class="vs-error">{{ vsError }}</div>
        <div v-else-if="vsStatus && !vsStatus.web_available" class="vs-hint">
          No VS Code Web server binary detected (`code-tunnel` / `code-server` / `openvscode-server`).
          Use the Built-In Code View or Desktop VS Code below.
        </div>

        <div class="vs-cta-row">
          <button
            v-if="vsStatus?.web_available"
            type="button"
            class="ae-btn ae-btn--primary"
            :disabled="vsStarting"
            @click="launchVsCodeWeb"
          >
            {{ vsStarting ? 'Installing & Preparing VS Code…' : 'Install & Launch VS Code Web' }}
          </button>
          <button
            type="button"
            class="ae-btn"
            :class="{ 'ae-btn--primary': !vsStatus?.web_available }"
            @click="activeTab = 'files'"
          >
            Use Built-In Code View
          </button>
          <button
            type="button"
            class="ae-btn ae-btn--ghost"
            @click="activeTab = 'reviews'"
          >
            PR Reviews
          </button>
          <button v-if="!isAndroid" type="button" class="ae-btn ae-btn--ghost" @click="openDesktopVsCode()">
            Desktop VS Code
          </button>
        </div>
        <p v-if="vsStatus?.web_backend" class="vs-meta-foot mono">
          Detected web backend: {{ vsStatus.web_backend }}
          <span v-if="vsStatus.desktop_available"> • Desktop CLI ready</span>
        </p>
      </div>
    </section>

    <!-- TAB 2: BUILT-IN READ-ONLY CODE VIEW (Multi-Repo + Touched Changes + Full Recursive Repo Files) -->
    <section
      v-else
      class="files-layout"
      :class="{ 'files-layout--detail': mobileFileOpen && Boolean(activeFilePath) }"
    >
      <aside class="files-rail">
        <!-- Multi-Repo Switcher (when project links or contains multiple repos) -->
        <div v-if="(codeOverview?.repos.length ?? 0) > 1" class="code-repo-strip" role="tablist" aria-label="Project Repositories">
          <button
            v-for="repo in codeOverview!.repos"
            :key="repo.id"
            type="button"
            role="tab"
            class="code-repo-pill mono"
            :class="{ 'code-repo-pill--active': selectedRepoId === repo.id }"
            :title="repo.abs_path"
            @click="selectCodeRepo(repo.id)"
            @contextmenu="openCodeRepoContextMenu($event, repo)"
          >
            <span>{{ repo.name }}</span>
            <span v-if="repo.dirty_count > 0" class="code-repo-dirty">{{ repo.dirty_count }}</span>
          </button>
        </div>

        <div class="files-rail-head">
          <div class="code-rail-modes" role="tablist" aria-label="Code View Filter">
            <button
              type="button"
              role="tab"
              class="code-rail-mode-btn"
              :class="{ 'code-rail-mode-btn--active': filesRailMode === 'touched' }"
              @click="filesRailMode = 'touched'"
            >
              <span>Touched</span>
              <span class="code-rail-mode-cnt mono">{{ totalTouchedCount }}</span>
            </button>
            <button
              type="button"
              role="tab"
              class="code-rail-mode-btn"
              :class="{ 'code-rail-mode-btn--active': filesRailMode === 'all' }"
              @click="filesRailMode = 'all'"
            >
              <span>All Files</span>
              <span class="code-rail-mode-cnt mono">{{ codeOverview?.total_files ?? 0 }}</span>
            </button>
          </div>

          <div class="files-search-wrap">
            <svg viewBox="0 0 16 16" width="13" height="13" fill="none" class="files-search-icon" aria-hidden="true">
              <circle cx="7" cy="7" r="4.8" stroke="currentColor" stroke-width="1.4" />
              <path d="M10.7 10.7 14 14" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" />
            </svg>
            <input
              v-model="fileFilter"
              type="text"
              class="ae-input ae-input--sm files-search-input"
              placeholder="Filter files…"
            />
          </div>
          <div class="files-rail-meta">
            <span class="mono">
              <template v-if="codeOverview?.active_repo_branch">
                {{ codeOverview.active_repo_branch }} ·
              </template>
              {{ filesRailMode === 'touched' ? `${filteredWorkingChanges.length + filteredRecentChanges.length} touched` : `${filteredFiles.length} files` }}
              <template v-if="filesRailMode === 'all' && codeOverview?.truncated">
                (of {{ codeOverview.total_files }})
              </template>
            </span>
            <button
              type="button"
              class="link-btn"
              :disabled="filesLoading"
              @click="loadWorkspaceFiles()"
            >
              Refresh
            </button>
          </div>
        </div>

        <div v-if="filesLoading" class="diff-loading">Scanning repository…</div>

        <!-- MODE A: TOUCHED CODE (Uncommitted Working Changes + Recent Commits) -->
        <div v-else-if="filesRailMode === 'touched'" class="files-list">
          <div
            v-if="filteredWorkingChanges.length === 0 && filteredRecentChanges.length === 0"
            class="empty-rail"
          >
            <p class="empty-title">No touched files</p>
            <p class="empty-sub">
              {{
                fileFilter.trim()
                  ? 'No touched files match your search filter.'
                  : 'Working tree is clean. Switch to All Files to browse the full repository.'
              }}
            </p>
            <button
              v-if="!fileFilter.trim()"
              type="button"
              class="ae-btn ae-btn--sm"
              @click="filesRailMode = 'all'"
            >
              Browse All Files
            </button>
          </div>

          <template v-else>
            <div v-if="filteredWorkingChanges.length > 0" class="touched-section">
              <div class="touched-section-head">
                <span class="overline">Uncommitted Changes</span>
                <span class="dir-count mono">{{ filteredWorkingChanges.length }}</span>
              </div>
              <button
                v-for="item in filteredWorkingChanges"
                :key="`w:${item.rel_path}`"
                type="button"
                class="touched-row"
                :class="{ 'touched-row--active': activeFilePath === item.rel_path && activeDiffScope === 'working' }"
                @click="openTouchedFile(item, 'working', true)"
                @contextmenu="openTouchedFileContextMenu($event, item, 'working')"
              >
                <span class="fstat mono" :class="fileStatusClass(item.status)">{{ item.status }}</span>
                <span class="touched-row__info">
                  <span class="touched-row__name mono" :title="item.rel_path">
                    {{ item.rel_path.split('/').pop() }}
                  </span>
                  <span class="touched-row__dir mono" :title="item.rel_path">
                    {{ item.rel_path.includes('/') ? item.rel_path.slice(0, item.rel_path.lastIndexOf('/')) : '.' }}
                  </span>
                </span>
                <span class="cf-counts mono">
                  <span v-if="item.insertions" class="stat-ins">+{{ item.insertions }}</span>
                  <span v-if="item.deletions" class="stat-del">-{{ item.deletions }}</span>
                </span>
              </button>
            </div>

            <div v-if="filteredRecentChanges.length > 0" class="touched-section">
              <div class="touched-section-head">
                <span class="overline">Recently Committed</span>
                <span class="dir-count mono">{{ filteredRecentChanges.length }}</span>
              </div>
              <button
                v-for="item in filteredRecentChanges"
                :key="`c:${item.commit_sha}:${item.rel_path}`"
                type="button"
                class="touched-row"
                :class="{ 'touched-row--active': activeFilePath === item.rel_path && activeDiffScope === 'commit' }"
                @click="openTouchedFile(item, 'commit', true)"
                @contextmenu="openTouchedFileContextMenu($event, item, 'commit')"
              >
                <span class="fstat mono" :class="fileStatusClass(item.status)">{{ item.status }}</span>
                <span class="touched-row__info">
                  <span class="touched-row__name mono" :title="item.rel_path">
                    {{ item.rel_path.split('/').pop() }}
                  </span>
                  <span class="touched-row__dir mono" :title="item.commit_subject || item.rel_path">
                    <template v-if="item.commit_sha">{{ item.commit_sha }} · </template>
                    {{ item.rel_path.includes('/') ? item.rel_path.slice(0, item.rel_path.lastIndexOf('/')) : '.' }}
                  </span>
                </span>
                <span class="cf-counts mono">
                  <span v-if="item.insertions" class="stat-ins">+{{ item.insertions }}</span>
                  <span v-if="item.deletions" class="stat-del">-{{ item.deletions }}</span>
                </span>
              </button>
            </div>
          </template>
        </div>

        <!-- MODE B: ALL REPO FILES (Full Recursive Tree) -->
        <div v-else-if="groupedFiles.length === 0" class="empty-rail">
          <p class="empty-title">No files found</p>
          <p class="empty-sub">
            {{
              fileFilter.trim()
                ? 'Try clearing your search filter.'
                : 'Select a project with a cloned repository on the top bar to browse its code.'
            }}
          </p>
        </div>
        <div v-else class="files-list">
          <div v-for="group in groupedFiles" :key="group.dir" class="file-dir-group">
            <button
              type="button"
              class="file-dir-row"
              @click="toggleDir(group.dir)"
            >
              <svg
                viewBox="0 0 12 12"
                width="10"
                height="10"
                fill="none"
                class="dir-chev"
                :class="{ 'dir-chev--closed': isDirCollapsed(group.dir) }"
                aria-hidden="true"
              >
                <path d="M3 4.5 6 7.5 9 4.5" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round" />
              </svg>
              <svg viewBox="0 0 16 16" width="13" height="13" fill="none" class="dir-icon" aria-hidden="true">
                <path
                  d="M2.2 4.2A1.2 1.2 0 0 1 3.4 3h3l1.3 1.5h4.9a1.2 1.2 0 0 1 1.2 1.2v6.1a1.2 1.2 0 0 1-1.2 1.2H3.4a1.2 1.2 0 0 1-1.2-1.2V4.2Z"
                  stroke="currentColor"
                  stroke-width="1.25"
                />
              </svg>
              <span class="dir-name mono" :title="group.dir">
                {{ group.dir === '.' ? (codeOverview?.active_repo_name || activeProject?.name || 'root') : group.dir }}
              </span>
              <span class="dir-count mono">{{ group.files.length }}</span>
            </button>

            <div v-if="!isDirCollapsed(group.dir)" class="file-dir-items">
              <button
                v-for="f in group.files"
                :key="f.rel_path"
                type="button"
                class="file-item"
                :class="{ 'file-item--active': activeFilePath === f.rel_path }"
                @click="openFilePreview(f.rel_path, true)"
                @contextmenu="openCodeFileContextMenu($event, f.rel_path)"
              >
                <span class="file-ext-tag mono" :class="`file-ext-tag--${f.badge.tone}`">
                  {{ f.badge.label }}
                </span>
                <span class="file-name mono" :title="f.rel_path">{{ f.name }}</span>
                <span
                  v-if="f.gitStatus"
                  class="fstat mono"
                  :class="fileStatusClass(f.gitStatus)"
                >
                  {{ f.gitStatus }}
                </span>
                <span v-else-if="f.sizeLabel" class="file-size mono">{{ f.sizeLabel }}</span>
              </button>
            </div>
          </div>
        </div>
      </aside>

      <div class="file-viewer">
        <div v-if="!activeFilePath" class="empty-detail">
          <p class="empty-title">Built-In Code View</p>
          <p class="empty-sub">
            Inspect touched diffs or browse every file across your project's repositories in read-only mode.
          </p>
        </div>
        <template v-else>
          <div class="code-view-bar">
            <div class="code-view-bar__left">
              <button
                type="button"
                class="ae-btn ae-btn--ghost ae-btn--sm mobile-back-btn"
                @click="mobileFileOpen = false"
              >
                ‹ Files
              </button>
              <div class="code-breadcrumbs mono" :title="activeFilePath">
                <template v-for="(seg, i) in activeFileBreadcrumbs" :key="i">
                  <span v-if="i > 0" class="crumb-sep">/</span>
                  <span :class="{ 'crumb-leaf': i === activeFileBreadcrumbs.length - 1 }">{{ seg }}</span>
                </template>
              </div>
            </div>
            <div class="code-view-bar__right">
              <div v-if="activeFileTouchedInfo" class="code-mode-seg" role="tablist" aria-label="File Display Mode">
                <button
                  type="button"
                  role="tab"
                  class="code-mode-seg__btn"
                  :class="{ 'code-mode-seg__btn--active': activeFileViewMode === 'diff' }"
                  @click="switchActiveFileViewMode('diff')"
                >
                  Diff
                </button>
                <button
                  type="button"
                  role="tab"
                  class="code-mode-seg__btn"
                  :class="{ 'code-mode-seg__btn--active': activeFileViewMode === 'source' }"
                  @click="switchActiveFileViewMode('source')"
                >
                  Source
                </button>
              </div>
              <span class="ae-pill ae-pill--slate mono">{{ activeFileLanguage }}</span>
              <span
                v-if="activeFileViewMode === 'diff' && activeDiffCommitSha"
                class="ae-pill ae-pill--slate mono"
              >
                {{ activeDiffCommitSha }}
              </span>
              <span v-if="activeFileViewMode === 'source' && filePreview" class="code-meta-stat mono">
                {{ totalCodeLines }} lines
                <template v-if="filePreview.size_bytes != null"> · {{ formatByteSize(filePreview.size_bytes) }}</template>
              </span>
              <button
                v-if="activeFileViewMode === 'source'"
                type="button"
                class="ae-btn ae-btn--ghost ae-btn--sm"
                :class="{ 'code-tool-active': codeWrap }"
                @click="codeWrap = !codeWrap"
              >
                Wrap
              </button>
              <button
                type="button"
                class="ae-btn ae-btn--ghost ae-btn--sm"
                :disabled="activeFileViewMode === 'diff' ? !fileDiffPreview?.diff : !filePreview?.content"
                @click="copyActiveFileContent"
              >
                {{ copiedCode ? 'Copied' : 'Copy' }}
              </button>
            </div>
          </div>

          <div v-if="fileReadLoading" class="diff-loading">
            {{ activeFileViewMode === 'diff' ? 'Loading diff…' : 'Loading file…' }}
          </div>

          <!-- DIFF VIEW FOR TOUCHED FILES -->
          <div
            v-else-if="activeFileViewMode === 'diff'"
            class="code-canvas code-canvas--diff"
          >
            <div v-if="fileDiffPreview?.diff" class="code-diff-pad">
              <AeDiffViewer
                :diff="fileDiffPreview.diff"
                :default-file-name="activeFilePath"
                :truncated="Boolean(fileDiffPreview.truncated)"
                :hide-single-file-header="true"
              />
            </div>
            <div v-else class="empty-detail">
              <p class="empty-title">No text diff available</p>
              <p class="empty-sub">This file may be binary, empty, or identical to HEAD.</p>
              <button
                type="button"
                class="ae-btn ae-btn--sm"
                @click="switchActiveFileViewMode('source')"
              >
                View Source
              </button>
            </div>
          </div>

          <!-- SOURCE VIEW -->
          <div
            v-else-if="filePreview"
            class="code-canvas"
            :class="{ 'code-canvas--wrap': codeWrap }"
          >
            <div v-if="filePreview.truncated || totalCodeLines > 4000" class="code-trunc-banner mono">
              Showing first {{ highlightedCodeLines.length }} lines (read-only preview)
            </div>
            <div class="code-table mono" role="region" :aria-label="`Code preview for ${activeFilePath}`">
              <div v-for="row in highlightedCodeLines" :key="row.num" class="code-row">
                <span class="code-ln" aria-hidden="true">{{ row.num }}</span>
                <span class="code-tx" v-html="row.html" />
              </div>
            </div>
          </div>
          <div v-else class="empty-detail">
            <p class="empty-title">Unable to preview this file</p>
            <p class="empty-sub">Binary, deleted, or unreadable file content.</p>
          </div>
        </template>
      </div>
    </section>

    <!-- Manual Submit Review Modal -->
    <div v-if="submitModalOpen" class="modal-backdrop" @click.self="submitModalOpen = false">
      <div class="modal-card">
        <h3>Submit Branch for Code Review</h3>
        <p class="modal-sub">
          MetroDeck will isolate your edits onto a feature branch (if on main/master), commit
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

.detail-title-col {
  min-width: 0;
  flex: 1;
}

.detail-title {
  margin: 0;
  font-size: 16px;
  font-weight: 650;
}

.detail-summary-wrap {
  margin-top: 6px;
  min-width: 0;
}

.outcome-delivery-pill {
  margin-left: 8px;
}

.diff-viewer-scroll {
  flex: 1;
  min-height: 0;
  overflow: auto;
  padding: 10px 12px;
  background: var(--ae-bg-canvas, var(--ae-bg-sunken));
}

.code-canvas--diff {
  overflow: auto;
}

.code-diff-pad {
  padding: 10px 12px;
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

/* Built-In Read-Only Code View */
.files-layout {
  display: grid;
  grid-template-columns: 292px minmax(0, 1fr);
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

.files-rail-head {
  padding: 10px 10px 8px;
  border-bottom: 1px solid var(--ae-border-subtle);
  display: flex;
  flex-direction: column;
  gap: 6px;
}

.files-search-wrap {
  position: relative;
  display: flex;
  align-items: center;
}

.files-search-icon {
  position: absolute;
  left: 9px;
  color: var(--ae-text-muted);
  pointer-events: none;
}

.files-search-input {
  width: 100%;
  padding-left: 28px !important;
}

.files-rail-meta {
  display: flex;
  align-items: center;
  justify-content: space-between;
  font-size: 11px;
  color: var(--ae-text-muted);
  padding: 0 2px;
}

.files-list {
  overflow-y: auto;
  -webkit-overflow-scrolling: touch;
  flex: 1;
  padding: 6px 0 12px;
}

.file-dir-group {
  display: flex;
  flex-direction: column;
}

.file-dir-row {
  width: 100%;
  display: flex;
  align-items: center;
  gap: 6px;
  border: none;
  background: transparent;
  color: var(--ae-text-secondary);
  padding: 6px 10px;
  font-size: 11.5px;
  font-weight: 600;
  cursor: pointer;
  text-align: left;
}

.file-dir-row:hover {
  background: var(--ae-bg-hover);
  color: var(--ae-text-primary);
}

.dir-chev {
  flex-shrink: 0;
  color: var(--ae-text-muted);
  transition: transform 140ms ease;
}

.dir-chev--closed {
  transform: rotate(-90deg);
}

.dir-icon {
  flex-shrink: 0;
  color: var(--ae-accent-primary);
  opacity: 0.85;
}

.dir-name {
  flex: 1;
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.dir-count {
  font-size: 10.5px;
  color: var(--ae-text-muted);
  flex-shrink: 0;
}

.file-dir-items {
  display: flex;
  flex-direction: column;
}

.file-item {
  width: 100%;
  display: flex;
  align-items: center;
  gap: 7px;
  text-align: left;
  border: none;
  background: transparent;
  color: var(--ae-text-secondary);
  padding: 5px 10px 5px 24px;
  font-size: 12px;
  cursor: pointer;
  transition: background-color 110ms ease, color 110ms ease;
}

.file-item:hover {
  background: var(--ae-bg-hover);
  color: var(--ae-text-primary);
}

.file-item--active {
  background: var(--ae-accent-primary-soft);
  color: var(--ae-text-primary);
}

.file-ext-tag {
  font-size: 9.5px;
  font-weight: 700;
  padding: 1px 4px;
  border-radius: 4px;
  flex-shrink: 0;
  min-width: 28px;
  text-align: center;
  border: 1px solid var(--ae-border-subtle);
  background: var(--ae-bg-sunken);
  color: var(--ae-text-muted);
}

.file-ext-tag--emerald {
  color: var(--ae-emerald-fg);
  border-color: var(--ae-emerald-border);
  background: var(--ae-emerald-bg);
}

.file-ext-tag--cyan {
  color: var(--ae-cyan-fg);
  border-color: var(--ae-cyan-border);
  background: var(--ae-cyan-bg);
}

.file-ext-tag--amber {
  color: var(--ae-amber-fg);
  border-color: var(--ae-amber-border);
  background: var(--ae-amber-bg);
}

.file-ext-tag--violet {
  color: var(--ae-violet-fg);
  border-color: var(--ae-violet-border);
  background: var(--ae-violet-bg);
}

.file-name {
  flex: 1;
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.file-size {
  font-size: 10.5px;
  color: var(--ae-text-muted);
  flex-shrink: 0;
}

.file-viewer {
  display: flex;
  flex-direction: column;
  min-height: 0;
  min-width: 0;
  background: var(--ae-term-bg, var(--ae-bg-sunken));
}

.code-view-bar {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
  padding: 8px 14px;
  border-bottom: 1px solid var(--ae-border-subtle);
  background: var(--ae-bg-surface);
  flex-shrink: 0;
  flex-wrap: wrap;
}

.code-view-bar__left,
.code-view-bar__right {
  display: flex;
  align-items: center;
  gap: 8px;
  min-width: 0;
  flex-wrap: wrap;
}

.code-view-bar__left {
  flex: 1;
}

.code-breadcrumbs {
  font-size: 12px;
  color: var(--ae-text-muted);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.crumb-sep {
  margin: 0 4px;
  opacity: 0.5;
}

.crumb-leaf {
  color: var(--ae-text-primary);
  font-weight: 600;
}

.code-meta-stat {
  font-size: 11px;
  color: var(--ae-text-muted);
}

.code-tool-active {
  color: var(--ae-accent-primary) !important;
  background: var(--ae-accent-primary-soft) !important;
}

.code-canvas {
  flex: 1;
  min-height: 0;
  overflow: auto;
  -webkit-overflow-scrolling: touch;
  background: var(--ae-term-bg, var(--ae-bg-sunken));
}

.code-trunc-banner {
  padding: 6px 14px;
  font-size: 11px;
  color: var(--ae-amber-fg);
  background: var(--ae-amber-bg);
  border-bottom: 1px solid var(--ae-amber-border);
}

.code-table {
  display: table;
  width: 100%;
  padding: 10px 0 24px;
  font-size: 12.5px;
  line-height: 1.58;
  color: var(--ae-term-fg, var(--ae-text-primary));
  tab-size: 2;
}

.code-row {
  display: table-row;
}

.code-row:hover {
  background: rgba(255, 255, 255, 0.032);
}

.code-ln {
  display: table-cell;
  width: 1%;
  min-width: 44px;
  padding: 0 12px 0 10px;
  text-align: right;
  color: var(--ae-text-muted);
  opacity: 0.65;
  user-select: none;
  -webkit-user-select: none;
  vertical-align: top;
  border-right: 1px solid var(--ae-border-subtle);
}

.code-tx {
  display: table-cell;
  padding: 0 16px 0 14px;
  white-space: pre;
  vertical-align: top;
}

.code-canvas--wrap .code-tx {
  white-space: pre-wrap;
  word-break: break-word;
}

.code-canvas :deep(.tok-comment) {
  color: var(--ae-text-muted);
  font-style: italic;
}

.code-canvas :deep(.tok-string) {
  color: var(--ae-emerald-fg);
}

.code-canvas :deep(.tok-keyword) {
  color: var(--ae-accent-primary);
  font-weight: 560;
}

.code-canvas :deep(.tok-type) {
  color: var(--ae-cyan-fg);
}

.code-canvas :deep(.tok-number) {
  color: var(--ae-amber-fg);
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

  .files-layout:not(.files-layout--detail) .file-viewer {
    display: none;
  }

  .files-layout.files-layout--detail .files-rail {
    display: none;
  }

  .files-rail {
    max-height: none;
    height: 100%;
    overflow-y: auto;
    border-right: none;
    border-bottom: none;
  }

  .file-dir-row {
    min-height: 40px;
    padding: 8px 12px;
    font-size: 12.5px;
  }

  .file-item {
    min-height: 42px;
    padding: 9px 12px 9px 22px;
    font-size: 13px;
  }

  .code-view-bar {
    padding: 8px 10px;
    gap: 6px;
  }

  .code-meta-stat {
    display: none;
  }

  .code-table {
    font-size: 12px;
    line-height: 1.55;
  }

  .code-ln {
    min-width: 36px;
    padding: 0 8px 0 6px;
  }

  .code-tx {
    padding: 0 12px 0 10px;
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

.code-repo-strip {
  display: flex;
  align-items: center;
  gap: 5px;
  padding: 8px 10px 6px;
  border-bottom: 1px solid var(--ae-border-subtle);
  overflow-x: auto;
  scrollbar-width: none;
  flex-shrink: 0;
}

.code-repo-strip::-webkit-scrollbar {
  display: none;
}

.code-repo-pill {
  display: inline-flex;
  align-items: center;
  gap: 5px;
  padding: 4px 9px;
  border-radius: 999px;
  border: 1px solid var(--ae-border-subtle);
  background: var(--ae-bg-surface);
  color: var(--ae-text-secondary);
  font-size: 11px;
  white-space: nowrap;
  cursor: pointer;
  flex-shrink: 0;
  transition: all var(--ae-duration-fast) ease;
}

.code-repo-pill:hover {
  border-color: var(--ae-border-default);
  color: var(--ae-text-primary);
}

.code-repo-pill--active {
  border-color: var(--ae-accent-border);
  background: var(--ae-accent-primary-soft);
  color: var(--ae-accent-primary);
  font-weight: 600;
}

.code-repo-dirty {
  padding: 0 5px;
  border-radius: 999px;
  background: var(--ae-amber-bg);
  color: var(--ae-amber-fg);
  font-size: 10px;
  font-weight: 600;
}

.code-rail-modes {
  display: grid;
  grid-template-columns: 1fr 1fr;
  gap: 4px;
  padding: 3px;
  border-radius: 7px;
  background: var(--ae-bg-surface);
  border: 1px solid var(--ae-border-subtle);
  margin-bottom: 8px;
}

.code-rail-mode-btn {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  gap: 6px;
  padding: 5px 8px;
  border: none;
  border-radius: 5px;
  background: transparent;
  color: var(--ae-text-muted);
  font-size: 11.5px;
  font-weight: 550;
  cursor: pointer;
  transition: all var(--ae-duration-fast) ease;
}

.code-rail-mode-btn:hover {
  color: var(--ae-text-primary);
}

.code-rail-mode-btn--active {
  background: var(--ae-bg-elevated);
  color: var(--ae-text-primary);
  box-shadow: 0 1px 2px rgba(0, 0, 0, 0.25);
}

.code-rail-mode-cnt {
  font-size: 10px;
  padding: 0 5px;
  border-radius: 999px;
  background: var(--ae-bg-hover);
  color: var(--ae-text-secondary);
}

.touched-section {
  display: flex;
  flex-direction: column;
  padding-bottom: 6px;
}

.touched-section-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  padding: 8px 12px 4px;
}

.touched-row {
  width: 100%;
  display: flex;
  align-items: center;
  gap: 8px;
  padding: 7px 12px;
  border: none;
  background: transparent;
  color: var(--ae-text-secondary);
  text-align: left;
  cursor: pointer;
  transition: background var(--ae-duration-fast) ease;
}

.touched-row:hover {
  background: var(--ae-bg-hover);
  color: var(--ae-text-primary);
}

.touched-row--active {
  background: var(--ae-accent-primary-soft);
  color: var(--ae-text-primary);
}

.touched-row__info {
  flex: 1;
  min-width: 0;
  display: flex;
  flex-direction: column;
  gap: 1px;
}

.touched-row__name {
  font-size: 12px;
  font-weight: 550;
  color: inherit;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.touched-row__dir {
  font-size: 10.5px;
  color: var(--ae-text-muted);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.code-mode-seg {
  display: inline-flex;
  align-items: center;
  padding: 2px;
  border-radius: 6px;
  background: var(--ae-bg-surface);
  border: 1px solid var(--ae-border-subtle);
}

.code-mode-seg__btn {
  padding: 3px 9px;
  border: none;
  border-radius: 4px;
  background: transparent;
  color: var(--ae-text-muted);
  font-size: 11px;
  font-weight: 550;
  cursor: pointer;
}

.code-mode-seg__btn--active {
  background: var(--ae-accent-primary-soft);
  color: var(--ae-accent-primary);
}
</style>
