<script setup lang="ts">
import { computed, nextTick, onMounted, onUnmounted, reactive, ref, watch } from 'vue';
import { useRoute, useRouter } from 'vue-router';
import { useAppStore, type QueuedPromptItem } from '@/stores/app';
import { useSettingsStore } from '@/stores/settings';
import { durableStorage } from '@/services/storage';
import { isAndroidNativeApp, triggerHaptic } from '@/services/androidBridge';
import { isLocalhostUrl } from '@/services/endpointRace';
import { isTauriRuntime } from '@/services/tauriBridge';
import {
  eventToHotkeyString,
  formatHotkeyLabel,
  matchesHotkeyDown,
  matchesHotkeyUp,
} from '@/services/voiceHotkey';
import {
  formatKind,
  type AgentRuntime,
  type ClawtreeStatus,
  type GitStatusResponse,
  type ProjectResource,
  type ProjectResourceKind,
  type ProjectVmTarget,
  type SessionExecutionTarget,
} from '@/types/protocol';
import AeTmuxTerminal from '@/components/AeTmuxTerminal.vue';
import AeMarkdown from '@/components/AeMarkdown.vue';
import AeUsageLimitsPanel from '@/components/AeUsageLimitsPanel.vue';
import AeProjectGitFields, {
  buildProjectGitSetup,
  createDefaultGitFormState,
  type ProjectGitFormState,
} from '@/components/AeProjectGitFields.vue';

const app = useAppStore();
const settings = useSettingsStore();
const route = useRoute();
const router = useRouter();

const isAndroidMobile = computed(
  () => isAndroidNativeApp() || Boolean(app.platform?.is_mobile)
);

interface UnifiedSession {
  key: string;
  label: string;
  runtime: string;
  status: ClawtreeStatus;
  entityId?: string;
  clawtreeName?: string;
  hostId?: string;
  sandboxId?: string;
  infraId?: string | null;
  environmentId?: string | null;
  integrationId?: string | null;
  role?: string;
  folder?: string;
  projectId?: string | null;
  executionTarget?: SessionExecutionTarget;
  executionDistro?: string | null;
}

function mapEntityStatusToClawtree(s: string): ClawtreeStatus {
  if (s === 'working' || s === 'provisioning') return 'working';
  if (s === 'needs_input') return 'needs_input';
  return 'idle';
}

function isRuntimeAuthenticated(rt: string): boolean {
  const normalized = rt.toLowerCase();
  if (normalized !== 'agy' && normalized !== 'claude' && normalized !== 'codex') {
    return true;
  }
  return app.connectedIntegrations.some((i) => {
    const p = formatKind(i.provider);
    if (normalized === 'claude') return p === 'anthropic' || i.supported_runtimes.includes('claude');
    if (normalized === 'agy') return p === 'gemini' || i.supported_runtimes.includes('agy');
    if (normalized === 'codex') return p === 'openai' || i.supported_runtimes.includes('codex');
    return false;
  });
}

// Track Clawtree-style "Completed" highlight: when a session finishes a turn (working -> idle),
// highlight it in emerald until the user selects/views it.
const completedKeys = ref<Set<string>>(new Set());
const prevStatusByKey = new Map<string, ClawtreeStatus>();

function isCompleted(s: UnifiedSession): boolean {
  return s.status === 'idle' && completedKeys.value.has(s.key);
}

// Custom Right-Click Context Menu for Sessions
const sessionCtxMenu = ref<{
  x: number;
  y: number;
  session: UnifiedSession;
} | null>(null);
const ctxBusyShutdown = ref(false);
const ctxBusyFork = ref(false);
const showRenameModal = ref(false);
const renameTargetSession = ref<UnifiedSession | null>(null);
const renameDraft = ref('');
const renamingSession = ref(false);
const spawningOrchestrator = ref(false);
const interrupting = ref(false);

const projectOrchestrator = computed(() =>
  app.getProjectOrchestrator(activeProject.value?.id ?? null)
);

const projectDefaultSessionId = computed(
  () => app.getDefaultSessionForProject(activeProject.value?.id ?? null)?.entity_id ?? null
);

async function handleSpawnOrchestrator() {
  const pid = activeProject.value?.id;
  if (!pid || spawningOrchestrator.value) return;
  spawningOrchestrator.value = true;
  try {
    const { agent } = await app.spawnProjectOrchestrator(pid);
    selectSession(`agent:${agent.entity_id}`);
  } catch (err) {
    app.addToast('danger', 'Failed to spawn Project Orchestrator', String(err));
  } finally {
    spawningOrchestrator.value = false;
  }
}

function ctxSetAsDefaultSession() {
  const s = sessionCtxMenu.value?.session;
  closeSessionContextMenu();
  if (!s?.entityId) return;
  app.setDefaultSessionForProject(activeProject.value?.id ?? null, s.entityId);
  app.addToast(
    'success',
    `Default quick-send target: ${s.label}`,
    'Selecting text + Ctrl+Space or Space sends directly here'
  );
}

async function interruptActiveSession(targetEntityId?: string) {
  const entityId = targetEntityId ?? activeSession.value?.entityId;
  if (!entityId || interrupting.value) return;
  interrupting.value = true;
  try {
    if (localPendingPrompts[entityId]) {
      localPendingPrompts[entityId] = [];
    }
    await app.interruptAgent(entityId);
    if (activeSession.value?.entityId === entityId) {
      void fetchLiveTranscript(entityId, false);
    }
  } catch (err) {
    app.addToast('danger', 'Interrupt failed', String(err));
  } finally {
    interrupting.value = false;
  }
}

async function ctxForkSession() {
  const s = sessionCtxMenu.value?.session;
  if (!s?.entityId || ctxBusyFork.value) return;
  ctxBusyFork.value = true;
  try {
    const forked = await app.forkAgent(s.entityId);
    closeSessionContextMenu();
    selectSession(`agent:${forked.entity_id}`);
  } catch (err) {
    app.addToast('danger', 'Fork failed', String(err));
  } finally {
    ctxBusyFork.value = false;
  }
}

function openSessionContextMenu(e: MouseEvent, session: UnifiedSession) {
  const menuW = 220;
  const menuH = 240;
  const x = Math.min(e.clientX, Math.max(8, window.innerWidth - menuW - 8));
  const y = Math.min(e.clientY, Math.max(8, window.innerHeight - menuH - 8));
  sessionCtxMenu.value = { x, y, session };
}

function closeSessionContextMenu() {
  sessionCtxMenu.value = null;
}

function ctxOpenMode(mode: 'chat' | 'tmux') {
  const s = sessionCtxMenu.value?.session;
  closeSessionContextMenu();
  if (!s) return;
  selectSession(s.key);
  workMode.value = mode;
}

async function ctxCopyText(label: string, text: string) {
  closeSessionContextMenu();
  try {
    await navigator.clipboard.writeText(text);
    app.addToast('success', `Copied ${label}`, text);
  } catch {
    app.addToast('warning', 'Copy failed', text);
  }
}

function ctxOpenAgentsConfig() {
  closeSessionContextMenu();
  void router.push('/config/agents');
}

async function ctxShutdownSession() {
  const s = sessionCtxMenu.value?.session;
  if (!s?.entityId || ctxBusyShutdown.value) return;
  ctxBusyShutdown.value = true;
  try {
    await app.shutdownAgent(s.entityId);
    if (selectedKey.value === s.key) {
      const fallbackKey = sessions.value.find((item) => item.key !== s.key)?.key ?? null;
      selectedKey.value = fallbackKey;
      settings.setSelectedSessionForProject(activeProject.value?.id ?? null, fallbackKey);
    }
    closeSessionContextMenu();
  } catch (err) {
    app.addToast('danger', 'Shutdown failed', String(err));
  } finally {
    ctxBusyShutdown.value = false;
  }
}

function openRenameModal(session?: UnifiedSession) {
  const s = session ?? sessionCtxMenu.value?.session ?? activeSession.value;
  closeSessionContextMenu();
  if (!s) return;
  renameTargetSession.value = s;
  renameDraft.value = s.label;
  showRenameModal.value = true;
}

async function submitRenameSession() {
  const s = renameTargetSession.value;
  const nextName = renameDraft.value.trim();
  if (!s || !nextName || renamingSession.value) return;
  renamingSession.value = true;
  try {
    if (s.entityId && !settings.simulatedOffline && !(isAndroidMobile.value && isLocalhostUrl(settings.serverUrl))) {
      const base = settings.serverUrl.replace(/\/+$/, '');
      const headers: Record<string, string> = { 'Content-Type': 'application/json' };
      if (settings.authToken) headers.Authorization = `Bearer ${settings.authToken}`;
      const resp = await fetch(`${base}/api/v1/agents/${encodeURIComponent(s.entityId)}`, {
        method: 'PATCH',
        headers,
        body: JSON.stringify({ name: nextName }),
      });
      if (!resp.ok && resp.status !== 404 && resp.status !== 405) {
        throw new Error(`Rename failed (${resp.status})`);
      }
    }
    if (s.entityId) {
      const target = app.agents.find((a) => a.entity_id === s.entityId);
      if (target) target.name = nextName;
    }
    showRenameModal.value = false;
    renameTargetSession.value = null;
    app.addToast('success', 'Session renamed', nextName);
  } catch (err) {
    app.addToast('danger', 'Rename failed', err instanceof Error ? err.message : String(err));
  } finally {
    renamingSession.value = false;
  }
}

function selectSession(key: string) {
  if (editingQueuedTarget.value) {
    cancelEditingQueued();
  }
  if (selectedKey.value && selectedKey.value !== key) {
    flushDraftSync(selectedKey.value, promptText.value);
  }
  selectedKey.value = key;
  settings.setSelectedSessionForProject(activeProject.value?.id ?? null, key);
  isUserNearBottom.value = true;
  unseenMessagesCount.value = 0;
  if (completedKeys.value.has(key)) {
    const next = new Set(completedKeys.value);
    next.delete(key);
    completedKeys.value = next;
  }
  if (typeof window !== 'undefined' && window.innerWidth <= 820) {
    railOpen.value = false;
  }
}

const activeProject = computed(() => app.activeProject);

// Project-scoped sessions (all sessions linked to activeProject; if no projects exist, show unscoped)
const sessions = computed<UnifiedSession[]>(() => {
  const pid = activeProject.value?.id ?? null;
  const out: UnifiedSession[] = [];
  const seenEntityIds = new Set<string>();
  const seenClawtreeKeys = new Set<string>();

  for (const a of app.agents) {
    if (pid && a.project_id !== pid) continue;
    const ct = app.clawtreeSessions.find((c) => c.entity_id === a.entity_id);
    const displayLabel = a.name?.trim() || ct?.nickname || a.clawtree_session || a.entity_id;
    seenEntityIds.add(a.entity_id);
    if (ct) seenClawtreeKeys.add(ct.name);
    if (a.clawtree_session) seenClawtreeKeys.add(a.clawtree_session);
    out.push({
      key: `agent:${a.entity_id}`,
      label: displayLabel,
      runtime: formatKind(a.runtime),
      status: ct?.status ?? mapEntityStatusToClawtree(a.status),
      entityId: a.entity_id,
      clawtreeName: ct?.name ?? a.clawtree_session ?? undefined,
      hostId: a.host_id,
      sandboxId: a.sandbox_id,
      infraId: a.infra_id ?? null,
      environmentId: a.environment_id ?? null,
      integrationId: a.integration_id,
      role: a.role,
      folder: ct?.folder,
      projectId: a.project_id,
      executionTarget: a.execution_target ?? 'native',
      executionDistro: a.execution_distro ?? null,
    });
  }

  for (const c of app.clawtreeSessions) {
    if (c.entity_id && seenEntityIds.has(c.entity_id)) continue;
    if (seenClawtreeKeys.has(c.name)) continue;
    if (pid && c.project_id !== pid) continue;
    out.push({
      key: `ct:${c.name}`,
      label: c.nickname || c.name,
      runtime: c.agent,
      status: c.status,
      entityId: c.entity_id ?? undefined,
      clawtreeName: c.name,
      folder: c.folder,
      projectId: c.project_id,
    });
  }

  const order: ClawtreeStatus[] = ['needs_input', 'working', 'waiting_on_subagents', 'idle'];
  return out.sort((a, b) => {
    const aOrch = app.isOrchestratorRole(a.role);
    const bOrch = app.isOrchestratorRole(b.role);
    if (aOrch !== bOrch) return aOrch ? -1 : 1;
    return order.indexOf(a.status) - order.indexOf(b.status);
  });
});

const projectResources = computed<ProjectResource[]>(
  () => activeProject.value?.resources ?? []
);

// Integration IDs actively used by sessions in the currently selected project
const activeProjectIntegrationIds = computed<string[]>(() => {
  const ids = new Set<string>();
  const defaultByProvider = new Map<string, string>();
  for (const intg of app.integrations) {
    if (intg.status !== 'connected') continue;
    const k = formatKind(intg.provider);
    if (!defaultByProvider.has(k)) {
      defaultByProvider.set(k, intg.id);
    }
  }
  for (const s of sessions.value) {
    if (s.integrationId) {
      ids.add(s.integrationId);
    } else {
      const rt = s.runtime.toLowerCase();
      const prov =
        rt === 'claude'
          ? 'anthropic'
          : rt === 'agy' || rt === 'gemini'
            ? 'gemini'
            : rt === 'codex'
              ? 'openai'
              : null;
      const fallback = prov ? defaultByProvider.get(prov) : undefined;
      if (fallback) ids.add(fallback);
    }
  }
  return Array.from(ids);
});

const selectedKey = ref<string | null>(
  settings.getSelectedSessionForProject(activeProject.value?.id ?? null)
);
const workMode = ref<'chat' | 'tmux'>(settings.lastWorkMode);

watch(workMode, (mode) => {
  settings.setLastWorkMode(mode);
});

watch(
  () => activeProject.value?.id ?? null,
  (pid) => {
    const remembered = settings.getSelectedSessionForProject(pid);
    if (remembered && sessions.value.some((s) => s.key === remembered)) {
      selectedKey.value = remembered;
    }
  }
);

// Honor `?session=<entity_id>` when jumping directly from a Scratchpad bubble or Runs rail
watch(
  () => [route.query.session, sessions.value.length] as const,
  ([sessionParam]) => {
    const targetId = typeof sessionParam === 'string' ? sessionParam.trim() : '';
    if (!targetId) return;
    const match = sessions.value.find(
      (s) => s.entityId === targetId || s.key === `agent:${targetId}` || s.clawtreeName === targetId
    );
    if (match) {
      selectSession(match.key);
    }
  },
  { immediate: true }
);
const railOpen = ref(typeof window === 'undefined' ? true : window.innerWidth > 820);
const showDetails = ref(false);
const showSpawnModal = ref(false);
const showProjectModal = ref(false);
const showResourceModal = ref(false);
const inspectingResource = ref<ProjectResource | null>(null);
const promptText = ref('');
const composerEl = ref<HTMLTextAreaElement | null>(null);
const copiedMsgId = ref<string | null>(null);

function autoResizeComposer() {
  const el = composerEl.value;
  if (!el) return;
  el.style.height = 'auto';
  el.style.height = `${Math.min(el.scrollHeight, 180)}px`;
}

function onComposerFocus() {
  if (!isUserNearBottom.value) return;
  setTimeout(() => {
    scrollChatToBottom(true);
  }, 120);
}

interface PastedImageItem {
  id: string;
  name: string;
  mimeType: string;
  sizeBytes: number;
  dataUrl: string;
}

const pastedImages = ref<PastedImageItem[]>([]);
const uploadingImages = ref(false);
const dragOverComposer = ref(false);
const imageInputEl = ref<HTMLInputElement | null>(null);
const lightboxImageUrl = ref<string | null>(null);

function readFileAsDataUrl(file: File): Promise<string> {
  return new Promise((resolve, reject) => {
    const reader = new FileReader();
    reader.onload = () => resolve(String(reader.result ?? ''));
    reader.onerror = () => reject(reader.error ?? new Error('Failed to read image'));
    reader.readAsDataURL(file);
  });
}

async function addImageFiles(files: FileList | File[]) {
  const arr = Array.from(files).filter((f) => f.type.startsWith('image/'));
  if (arr.length === 0) return;
  for (const file of arr) {
    if (file.size > 20 * 1024 * 1024) {
      app.addToast('warning', 'Image too large', `${file.name || 'Image'} exceeds 20 MB limit`);
      continue;
    }
    try {
      const dataUrl = await readFileAsDataUrl(file);
      if (!dataUrl) continue;
      pastedImages.value.push({
        id: `img-${Date.now()}-${Math.random().toString(36).slice(2, 7)}`,
        name: file.name || `pasted-image.${(file.type.split('/')[1] || 'png').replace('jpeg', 'jpg')}`,
        mimeType: file.type || 'image/png',
        sizeBytes: file.size,
        dataUrl,
      });
    } catch {
      app.addToast('danger', 'Failed to read pasted image');
    }
  }
}

function removePastedImage(id: string) {
  pastedImages.value = pastedImages.value.filter((img) => img.id !== id);
}

function triggerImagePicker() {
  imageInputEl.value?.click();
}

function onImageFilePicked(e: Event) {
  const input = e.target as HTMLInputElement | null;
  if (input?.files && input.files.length > 0) {
    void addImageFiles(input.files);
    input.value = '';
  }
}

function onComposerPaste(e: ClipboardEvent) {
  const cd = e.clipboardData;
  if (!cd) return;
  const imgFiles: File[] = [];
  if (cd.items) {
    for (let i = 0; i < cd.items.length; i++) {
      const item = cd.items[i];
      if (item.kind === 'file' && item.type.startsWith('image/')) {
        const f = item.getAsFile();
        if (f) imgFiles.push(f);
      }
    }
  }
  if (imgFiles.length === 0 && cd.files && cd.files.length > 0) {
    for (let i = 0; i < cd.files.length; i++) {
      if (cd.files[i].type.startsWith('image/')) imgFiles.push(cd.files[i]);
    }
  }
  if (imgFiles.length > 0) {
    const plain = cd.getData('text/plain');
    if (!plain) {
      e.preventDefault();
    }
    void addImageFiles(imgFiles);
  }
}

function onComposerDragOver(e: DragEvent) {
  if (e.dataTransfer?.types.includes('Files')) {
    e.preventDefault();
    dragOverComposer.value = true;
  }
}

function onComposerDragLeave(e: DragEvent) {
  const el = e.currentTarget as HTMLElement | null;
  if (el && e.relatedTarget instanceof Node && el.contains(e.relatedTarget)) return;
  dragOverComposer.value = false;
}

function onComposerDrop(e: DragEvent) {
  dragOverComposer.value = false;
  const files = e.dataTransfer?.files;
  if (files && files.length > 0) {
    const imgs = Array.from(files).filter((f) => f.type.startsWith('image/'));
    if (imgs.length > 0) {
      e.preventDefault();
      void addImageFiles(imgs);
    }
  }
}

async function onWindowPaste(e: ClipboardEvent) {
  if (workMode.value !== 'tmux' || !activeSession.value?.entityId) return;
  const target = e.target as HTMLElement | null;
  if (target && (target.tagName === 'INPUT' || target.tagName === 'TEXTAREA')) return;
  const cd = e.clipboardData;
  if (!cd || cd.getData('text/plain')) return;
  const imgFiles: File[] = [];
  if (cd.items) {
    for (let i = 0; i < cd.items.length; i++) {
      const item = cd.items[i];
      if (item.kind === 'file' && item.type.startsWith('image/')) {
        const f = item.getAsFile();
        if (f) imgFiles.push(f);
      }
    }
  }
  if (imgFiles.length === 0) return;
  e.preventDefault();
  const entityId = activeSession.value.entityId;
  try {
    const paths: string[] = [];
    for (const f of imgFiles) {
      const dataUrl = await readFileAsDataUrl(f);
      const res = await app.uploadAgentAttachment(entityId, {
        filename: f.name || undefined,
        mime_type: f.type || 'image/png',
        data_base64: dataUrl,
      });
      paths.push(res.path);
    }
    if (isAndroidMobile.value && isLocalhostUrl(settings.serverUrl)) return;
    const base = settings.serverUrl.replace(/\/+$/, '');
    const headers: Record<string, string> = { 'Content-Type': 'application/json' };
    if (settings.authToken) headers.Authorization = `Bearer ${settings.authToken}`;
    for (const p of paths) {
      await fetch(`${base}/api/v1/agents/${encodeURIComponent(entityId)}/tmux/send`, {
        method: 'POST',
        headers,
        body: JSON.stringify({ keys: p, enter: false, bracketed_paste: true }),
      });
    }
    app.addToast('success', 'Pasted image into tmux', paths[0]);
  } catch (err) {
    app.addToast('danger', 'Image paste failed', err instanceof Error ? err.message : String(err));
  }
}

const ATTACH_IMAGE_LINE_RE = /^\[Attached image:\s*(.+?)\]\s*$/i;

function stripAttachedImageLines(s: string): string {
  return s
    .replace(/\r\n/g, '\n')
    .split('\n')
    .filter((line) => !ATTACH_IMAGE_LINE_RE.test(line.trim()))
    .join('\n');
}

function parseUserMessageParts(
  raw: string,
  extraImages?: string[]
): {
  text: string;
  images: Array<{ url: string; path: string; name: string }>;
} {
  const base =
    isAndroidMobile.value && isLocalhostUrl(settings.serverUrl)
      ? ''
      : settings.serverUrl.replace(/\/+$/, '');
  const images: Array<{ url: string; path: string; name: string }> = [];
  const seenKeys = new Set<string>();
  const keptLines: string[] = [];

  if (extraImages && extraImages.length > 0) {
    for (let i = 0; i < extraImages.length; i++) {
      const src = extraImages[i];
      if (!src) continue;
      const segs = src.replace(/\\/g, '/').split('/').filter(Boolean);
      const basename =
        src.startsWith('data:')
          ? `image-${i + 1}.png`
          : segs[segs.length - 1] || `image-${i + 1}.png`;
      const url = src.startsWith('data:') || src.startsWith('http://') || src.startsWith('https://')
        ? src
        : `${base}${src.startsWith('/') ? '' : '/'}${src}`;
      const key = `${basename}:${src}`;
      if (!seenKeys.has(key)) {
        seenKeys.add(key);
        images.push({ url, path: src, name: basename });
      }
    }
  }

  for (const line of raw.split(/\r?\n/)) {
    const m = line.trim().match(ATTACH_IMAGE_LINE_RE);
    if (m) {
      const p = m[1].trim();
      const segs = p.replace(/\\/g, '/').split('/').filter(Boolean);
      const uploadsIdx = segs.lastIndexOf('uploads');
      const fileSeg =
        uploadsIdx !== -1 && uploadsIdx + 2 < segs.length
          ? segs[uploadsIdx + 2]
          : segs[segs.length - 1] || p;
      const url =
        uploadsIdx !== -1 && uploadsIdx + 2 < segs.length
          ? `${base}/api/v1/attachments/${encodeURIComponent(segs[uploadsIdx + 1])}/${encodeURIComponent(fileSeg)}`
          : p;
      const key = `${fileSeg}:${p}`;
      if (!seenKeys.has(key)) {
        seenKeys.add(key);
        images.push({ url, path: p, name: fileSeg });
      }
      continue;
    }
    keptLines.push(line);
  }
  return {
    text: keptLines.join('\n').trim(),
    images,
  };
}

function onComposerKeydown(e: KeyboardEvent) {
  if (e.key === 'Escape' && editingQueuedTarget.value) {
    e.preventDefault();
    cancelEditingQueued();
    return;
  }
  if (e.key === 'Enter' && (e.ctrlKey || e.metaKey)) {
    e.preventDefault();
    if (editingQueuedTarget.value) {
      void saveActiveQueuedEdit();
    } else {
      void sendPrompt(true);
    }
    return;
  }
  if (e.key === 'Enter' && !e.shiftKey) {
    e.preventDefault();
    if (editingQueuedTarget.value) {
      void saveActiveQueuedEdit();
    } else {
      void sendPrompt(false);
    }
  }
}

async function copyMessageText(id: string, text: string) {
  try {
    await navigator.clipboard.writeText(text);
    copiedMsgId.value = id;
    setTimeout(() => {
      if (copiedMsgId.value === id) copiedMsgId.value = null;
    }, 1500);
  } catch {
    // ignore clipboard errors
  }
}
const recordingVoice = ref(false);
const voiceProcessing = ref(false);
const voiceInterim = ref('');
const voiceEngine = ref<'speech' | 'media' | null>(null);
const showVoicePopover = ref(false);
const capturingHotkey = ref(false);
const hotkeyHeld = ref(false);
const VOICE_HOTKEY_PRESETS = ['Alt+Space', 'Ctrl+Shift+V', 'F9', 'Alt+V'];

watch(
  sessions,
  (list) => {
    let nextCompleted: Set<string> | null = null;
    for (const s of list) {
      const prev = prevStatusByKey.get(s.key);
      if (prev === 'working' && s.status === 'idle') {
        if (!nextCompleted) nextCompleted = new Set(completedKeys.value);
        nextCompleted.add(s.key);
      } else if (s.status === 'working' && completedKeys.value.has(s.key)) {
        if (!nextCompleted) nextCompleted = new Set(completedKeys.value);
        nextCompleted.delete(s.key);
      }
      prevStatusByKey.set(s.key, s.status);
    }
    if (nextCompleted) {
      completedKeys.value = nextCompleted;
    }

    const hasExplicitTargetQuery = Boolean(
      (typeof route.query.agent === 'string' && route.query.agent.trim()) ||
        (typeof route.query.session === 'string' && route.query.session.trim())
    );
    if (hasExplicitTargetQuery) {
      return;
    }

    const remembered = settings.getSelectedSessionForProject(activeProject.value?.id ?? null);
    if (!selectedKey.value && list.length > 0) {
      selectedKey.value =
        remembered && list.some((s) => s.key === remembered) ? remembered : list[0].key;
    } else if (selectedKey.value && !list.some((s) => s.key === selectedKey.value)) {
      if (list.length > 0) {
        selectedKey.value =
          remembered && list.some((s) => s.key === remembered) ? remembered : list[0].key;
      } else {
        selectedKey.value = null;
      }
    }
  },
  { immediate: true }
);

// Support deep-linking from Ops Dashboard: /?project=<id>&agent=<entityId>&mode=chat|tmux
watch(
  () => [route.query.project, route.query.agent, route.query.mode, sessions.value] as const,
  ([qProject, qAgent, qMode, list]) => {
    const projId = typeof qProject === 'string' && qProject.trim() ? qProject.trim() : null;
    const agentId = typeof qAgent === 'string' && qAgent.trim() ? qAgent.trim() : null;
    const mode = qMode === 'tmux' || qMode === 'chat' ? qMode : null;

    if (!projId && !agentId && !mode) return;

    if (projId && app.activeProject?.id !== projId && app.projects.some((p) => p.id === projId)) {
      app.setActiveProject(projId);
      return; // wait for sessions computed to recompute for the new project
    }

    if (mode) {
      workMode.value = mode;
    }

    if (agentId) {
      const target = list.find(
        (s) => s.entityId === agentId || s.key === agentId || s.clawtreeName === agentId
      );
      if (target) {
        selectSession(target.key);
        void router.replace({ path: route.path, query: {} });
      }
    } else {
      void router.replace({ path: route.path, query: {} });
    }
  },
  { immediate: true }
);

const activeSession = computed(
  () => sessions.value.find((s) => s.key === selectedKey.value) ?? null
);

const activeSessionNeedsAuth = computed(() => {
  const s = activeSession.value;
  if (!s) return false;
  return !isRuntimeAuthenticated(s.runtime);
});

const streamEl = ref<HTMLElement | null>(null);

interface TranscriptToolCall {
  name: string;
  summary: string;
  args?: unknown;
}

interface TranscriptMessage {
  id: string;
  role: 'user' | 'assistant' | 'error' | 'system';
  text: string;
  thinking?: string;
  tool_calls?: TranscriptToolCall[];
  model?: string;
  created_at?: string;
  queued?: boolean;
  images?: string[];
}

interface LocalPendingPrompt {
  id: string;
  text: string;
  createdAt: string;
  sentAt: number;
  baseUserCount: number;
}

interface AgentGoalState {
  id: string;
  objective: string;
  criteria?: string | null;
  status: 'active' | 'paused' | 'completed' | 'failed' | 'cancelled' | string;
  iteration: number;
  max_iterations: number;
  delay_secs?: number;
  started_at?: string;
  updated_at?: string;
  last_summary?: string | null;
}

interface AgentBackgroundShell {
  id: string;
  pid: number;
  command: string;
  status: string;
  tmux_window?: string | null;
  output_preview?: string | null;
}

interface AgentSubagentInfo {
  id: string;
  name: string;
  kind: string;
  status: string;
  summary?: string | null;
  updated_at?: string | null;
}

interface AgentBackgroundActivity {
  agent_id: string;
  shells: AgentBackgroundShell[];
  subagents: AgentSubagentInfo[];
  active_count: number;
}

interface InteractivePromptInfo {
  kind: string;
  prompt_text: string;
  options?: string[];
  tool_name?: string | null;
}

interface CachedTranscript {
  source: 'agy_jsonl' | 'claude_jsonl' | 'codex_jsonl' | 'events' | string | null;
  messages: TranscriptMessage[];
  fingerprint: string;
}

const transcriptCache = reactive<Record<string, CachedTranscript>>({});
const transcriptLoadingIds = ref<Set<string>>(new Set());
const transcriptReloadingIds = ref<Set<string>>(new Set());
const transcriptFetchedIds = ref<Set<string>>(new Set());
const reloadShowTimers = new Map<string, ReturnType<typeof setTimeout>>();
const reloadHideTimers = new Map<string, ReturnType<typeof setTimeout>>();
const reloadShownAt = new Map<string, number>();
const reloadPendingTokens = new Map<string, number>();
const RELOAD_PILL_DELAY_MS = 140;
const RELOAD_PILL_MIN_VISIBLE_MS = 380;
const localPendingPrompts = reactive<Record<string, LocalPendingPrompt[]>>({});
const activeGoalByAgent = reactive<Record<string, AgentGoalState | null>>({});
const liveInteractivePrompts = reactive<Record<string, InteractivePromptInfo | null>>({});
const dismissedInteractivePromptKey = ref<string | null>(null);
const isFinalizingResponse = ref(false);
let finalizingResetTimer: ReturnType<typeof setTimeout> | null = null;
const isUserNearBottom = ref(true);
const unseenMessagesCount = ref(0);
const expandedToolKey = ref<string | null>(null);
const expandedActivityIds = ref<Set<string>>(new Set());
const sessionPreviews = reactive<Record<string, { role: string; snippet: string }>>({});
let transcriptTimer: ReturnType<typeof setTimeout> | null = null;
let activeTranscriptAbort: AbortController | null = null;
const inFlightPrefetches = new Set<string>();
const transcriptStablePolls = new Map<string, number>();
const activeFetchTokenByAgent = new Map<string, number>();
let nextFetchToken = 0;

function isClientOffline(): boolean {
  return (
    settings.simulatedOffline ||
    (typeof navigator !== 'undefined' && navigator.onLine === false)
  );
}

function setTranscriptLoading(agentId: string, isLoading: boolean) {
  const has = transcriptLoadingIds.value.has(agentId);
  if (has === isLoading) return;
  const next = new Set(transcriptLoadingIds.value);
  if (isLoading) next.add(agentId);
  else next.delete(agentId);
  transcriptLoadingIds.value = next;
}

function setTranscriptReloadingImmediate(agentId: string, isReloading: boolean) {
  const has = transcriptReloadingIds.value.has(agentId);
  if (has === isReloading) return;
  const next = new Set(transcriptReloadingIds.value);
  if (isReloading) {
    next.add(agentId);
    reloadShownAt.set(agentId, Date.now());
  } else {
    next.delete(agentId);
    reloadShownAt.delete(agentId);
  }
  transcriptReloadingIds.value = next;
}

function beginTranscriptReloadIndicator(agentId: string, token: number) {
  reloadPendingTokens.set(agentId, token);
  const existingHide = reloadHideTimers.get(agentId);
  if (existingHide) {
    clearTimeout(existingHide);
    reloadHideTimers.delete(agentId);
  }
  if (transcriptReloadingIds.value.has(agentId)) return;
  const existingShow = reloadShowTimers.get(agentId);
  if (existingShow) {
    clearTimeout(existingShow);
  }
  const timer = setTimeout(() => {
    reloadShowTimers.delete(agentId);
    if (reloadPendingTokens.has(agentId)) {
      setTranscriptReloadingImmediate(agentId, true);
    }
  }, RELOAD_PILL_DELAY_MS);
  reloadShowTimers.set(agentId, timer);
}

function finishTranscriptReloadIndicator(agentId: string) {
  reloadPendingTokens.delete(agentId);
  const existingShow = reloadShowTimers.get(agentId);
  if (existingShow) {
    clearTimeout(existingShow);
    reloadShowTimers.delete(agentId);
  }
  if (!transcriptReloadingIds.value.has(agentId)) return;
  const shownAt = reloadShownAt.get(agentId) ?? 0;
  const remaining = Math.max(0, RELOAD_PILL_MIN_VISIBLE_MS - (Date.now() - shownAt));
  const existingHide = reloadHideTimers.get(agentId);
  if (existingHide) {
    clearTimeout(existingHide);
    reloadHideTimers.delete(agentId);
  }
  if (remaining === 0) {
    setTranscriptReloadingImmediate(agentId, false);
    return;
  }
  const timer = setTimeout(() => {
    reloadHideTimers.delete(agentId);
    if (!reloadPendingTokens.has(agentId)) {
      setTranscriptReloadingImmediate(agentId, false);
    }
  }, remaining);
  reloadHideTimers.set(agentId, timer);
}

function clearAllTranscriptReloadTimers() {
  for (const timer of reloadShowTimers.values()) clearTimeout(timer);
  reloadShowTimers.clear();
  for (const timer of reloadHideTimers.values()) clearTimeout(timer);
  reloadHideTimers.clear();
  reloadPendingTokens.clear();
  reloadShownAt.clear();
}

function markTranscriptFetched(agentId: string) {
  if (transcriptFetchedIds.value.has(agentId)) return;
  const next = new Set(transcriptFetchedIds.value);
  next.add(agentId);
  transcriptFetchedIds.value = next;
}

function hydratePrefetchedTranscript(agentId: string | undefined) {
  if (!agentId) return;
  const pre = app.prefetchedTranscripts[agentId];
  if (!pre) return;
  const msgs = (pre.messages ?? []) as TranscriptMessage[];
  const existing = transcriptCache[agentId];
  if (existing && (existing.messages.length > 0 || msgs.length === 0)) return;
  const src = (pre.source ?? null) as CachedTranscript['source'];
  transcriptCache[agentId] = {
    source: src,
    messages: msgs,
    fingerprint: fingerprintTranscript(src, msgs),
  };
  const prevBlock = extractLastBlockPreview(msgs);
  if (prevBlock) {
    sessionPreviews[agentId] = prevBlock;
  }
  markTranscriptFetched(agentId);
}

// Reactively hydrate cached/prefetched transcripts as soon as app.init() or offline snapshot populates them
watch(
  () => app.prefetchedTranscripts,
  (map) => {
    if (!map) return;
    for (const preId of Object.keys(map)) {
      hydratePrefetchedTranscript(preId);
    }
  },
  { deep: true, immediate: true }
);

function normalizePromptText(s: string): string {
  return stripAttachedImageLines(s)
    .replace(/\r\n/g, '\n')
    .split('\n')
    .map((l) => l.trim())
    .filter(Boolean)
    .join('\n');
}

function pruneLocalPendingForAgent(agentId: string, messages: TranscriptMessage[]) {
  const list = localPendingPrompts[agentId];
  if (!list || list.length === 0) return;
  const now = Date.now();
  const userMsgs = messages.filter((m) => m.role === 'user');
  const remaining: LocalPendingPrompt[] = [];
  for (const item of list) {
    if (now - item.sentAt > 15000) continue;
    const norm = normalizePromptText(item.text);
    const tailUsers = userMsgs.slice(Math.max(0, item.baseUserCount));
    const reflected = tailUsers.some((u) => {
      const uNorm = normalizePromptText(u.text);
      return uNorm === norm || uNorm.split('\n').includes(norm);
    });
    if (!reflected) {
      remaining.push(item);
    }
  }
  if (remaining.length !== list.length) {
    localPendingPrompts[agentId] = remaining;
  }
}

function fingerprintTranscript(
  source: CachedTranscript['source'],
  messages: TranscriptMessage[]
): string {
  const n = messages.length;
  if (n === 0) return `${source ?? 'none'}:0`;
  const first = messages[0];
  const last = messages[n - 1];
  const lastText = last.text ?? '';
  const tail = lastText.length > 64 ? lastText.slice(-64) : lastText;
  const toolLen = last.tool_calls?.length ?? 0;
  let queuedCount = 0;
  for (let i = 0; i < n; i++) {
    if (messages[i].queued) queuedCount++;
  }
  return `${source ?? 'none'}:${n}:q${queuedCount}:${first.id}:${last.id}:${lastText.length}:${toolLen}:${tail}`;
}

function extractLastBlockPreview(
  messages: TranscriptMessage[]
): { role: string; snippet: string } | null {
  for (let i = messages.length - 1; i >= 0; i--) {
    const m = messages[i];
    if (m.role === 'system') continue;
    const raw = (m.text || '').trim();
    if (!raw) continue;
    const firstLines = raw
      .split(/\r?\n/)
      .map((l) => l.replace(/^[#>*\-\s`]+/, '').trim())
      .filter(Boolean)
      .slice(0, 2)
      .join(' ');
    if (firstLines) {
      return { role: m.role, snippet: firstLines.slice(0, 140) };
    }
  }
  return null;
}

function sessionPreviewFor(s: UnifiedSession): { role: string; snippet: string } | null {
  const key = s.entityId || s.key;
  if (sessionPreviews[key]) return sessionPreviews[key];
  // Instant fallback from local durable eventLog before transcript fetch completes
  for (let i = 0; i < app.eventLog.length; i++) {
    const ev = app.eventLog[i];
    if (
      ev.event_type !== 'agent.output' &&
      ev.event_type !== 'agent.prompted' &&
      ev.event_type !== 'clawtree.message_sent'
    ) {
      continue;
    }
    const matches =
      (s.entityId && ev.entity_id === s.entityId) ||
      (s.clawtreeName && ev.entity_id === s.clawtreeName);
    if (!matches) continue;
    const f = formatEventLine(ev);
    const firstLines = (f.text || '')
      .split(/\r?\n/)
      .map((l) => l.replace(/^[#>*\-\s`]+/, '').trim())
      .filter(Boolean)
      .slice(0, 2)
      .join(' ');
    if (firstLines) {
      return {
        role: f.kind === 'user' ? 'user' : 'assistant',
        snippet: firstLines.slice(0, 140),
      };
    }
  }
  return null;
}

const SESSION_SKELETON_WIDTHS = ['58%', '72%', '64%', '78%', '52%', '68%'];

function sessionSkeletonWidth(key: string): string {
  let hash = 0;
  for (let i = 0; i < key.length; i++) {
    hash = (hash * 31 + key.charCodeAt(i)) >>> 0;
  }
  return SESSION_SKELETON_WIDTHS[hash % SESSION_SKELETON_WIDTHS.length];
}

function isSessionPreviewLoading(s: UnifiedSession): boolean {
  if (!s.entityId) return false;
  if (transcriptFetchedIds.value.has(s.entityId)) return false;
  if (isClientOffline()) return false;
  if (isAndroidMobile.value && isLocalhostUrl(settings.serverUrl)) return false;
  return true;
}

async function prefetchSessionPreviews() {
  const targets = sessions.value
    .filter((s) => s.entityId && s.entityId !== activeSession.value?.entityId)
    .slice(0, 12);
  await Promise.all(
    targets.map((s) =>
      s.entityId ? fetchLiveTranscript(s.entityId, false, true) : Promise.resolve()
    )
  );
}

watch(
  () => sessions.value.map((s) => s.entityId).filter(Boolean).join(','),
  () => {
    void prefetchSessionPreviews();
  },
  { immediate: true }
);

function toggleActivityGroup(id: string) {
  const next = new Set(expandedActivityIds.value);
  if (next.has(id)) next.delete(id);
  else next.add(id);
  expandedActivityIds.value = next;
}

async function fetchLiveTranscript(
  agentId: string | undefined,
  forceScroll = false,
  prefetchOnly = false,
  showReloadStatus = false
) {
  if (!agentId) return;
  if (isClientOffline()) {
    if (!prefetchOnly) {
      markTranscriptFetched(agentId);
      finishTranscriptReloadIndicator(agentId);
    }
    return;
  }
  if (isAndroidMobile.value && isLocalhostUrl(settings.serverUrl)) {
    if (!prefetchOnly) {
      markTranscriptFetched(agentId);
      finishTranscriptReloadIndicator(agentId);
    }
    return;
  }
  let fetchToken = 0;
  if (prefetchOnly) {
    if (inFlightPrefetches.has(agentId)) return;
    inFlightPrefetches.add(agentId);
  } else {
    fetchToken = ++nextFetchToken;
    activeFetchTokenByAgent.set(agentId, fetchToken);
    if (!transcriptCache[agentId]) {
      setTranscriptLoading(agentId, true);
    }
    if (showReloadStatus) {
      beginTranscriptReloadIndicator(agentId, fetchToken);
    }
    activeTranscriptAbort?.abort();
    activeTranscriptAbort = new AbortController();
  }
  const signal = prefetchOnly ? undefined : activeTranscriptAbort?.signal;
  try {
    const base = settings.serverUrl.replace(/\/+$/, '');
    const headers: Record<string, string> = {};
    if (settings.authToken) headers.Authorization = `Bearer ${settings.authToken}`;
    const resp = await fetch(
      `${base}/api/v1/agents/${encodeURIComponent(agentId)}/transcript`,
      { headers, signal }
    );
    if (!resp.ok) {
      if (!prefetchOnly) markTranscriptFetched(agentId);
      return;
    }
    const data = (await resp.json()) as {
      source?: 'agy_jsonl' | 'claude_jsonl' | 'codex_jsonl' | 'events' | string;
      messages?: TranscriptMessage[];
      queued_prompts?: QueuedPromptItem[];
      status?: (typeof app.agents)[number]['status'];
      active_goal?: AgentGoalState | null;
      interactive_prompt?: InteractivePromptInfo | null;
    };
    const nextMsgs = data.messages ?? [];
    if (data.active_goal !== undefined) {
      activeGoalByAgent[agentId] = data.active_goal ?? null;
    }
    if (data.interactive_prompt !== undefined) {
      liveInteractivePrompts[agentId] = data.interactive_prompt ?? null;
    } else if (data.status && data.status !== 'needs_input') {
      liveInteractivePrompts[agentId] = null;
    }
    if (Array.isArray(data.queued_prompts)) {
      const serverItems = data.queued_prompts;
      const nowMs = Date.now();
      const serverNorms = new Set(serverItems.map((q) => normalizePromptText(q.prompt)));
      const tailUserNorms = new Set(
        nextMsgs
          .slice(-6)
          .filter((m) => m.role === 'user')
          .map((m) => normalizePromptText(m.text))
      );
      const retainedOptimistic = (app.agentQueues[agentId] ?? []).filter((q) => {
        if (!q.id.startsWith('opt-q-')) return false;
        const ageMs = nowMs - Date.parse(q.created_at);
        if (Number.isNaN(ageMs) || ageMs > 4000) return false;
        const n = normalizePromptText(q.prompt);
        return !serverNorms.has(n) && !tailUserNorms.has(n);
      });
      app.setAgentQueue(agentId, [...serverItems, ...retainedOptimistic]);
    }
    const nextSource = data.source ?? null;
    const nextFp = fingerprintTranscript(nextSource, nextMsgs);
    const prev = transcriptCache[agentId];
    const shouldApply =
      nextMsgs.length > 0 || !prev || prev.messages.length === 0;
    const changed = shouldApply && (!prev || prev.fingerprint !== nextFp);

    if (changed) {
      transcriptCache[agentId] = {
        source: nextSource,
        messages: nextMsgs,
        fingerprint: nextFp,
      };
      transcriptStablePolls.set(agentId, 0);
      const prevBlock = extractLastBlockPreview(nextMsgs);
      if (prevBlock) {
        sessionPreviews[agentId] = prevBlock;
      }
      const persistSrc =
        nextSource === 'agy_jsonl' || nextSource === 'claude_jsonl' || nextSource === 'events'
          ? nextSource
          : 'events';
      void durableStorage.saveTranscriptSnapshot(agentId, {
        source: persistSrc,
        messages: nextMsgs,
        fingerprint: nextFp,
      });
    } else {
      transcriptStablePolls.set(agentId, (transcriptStablePolls.get(agentId) ?? 0) + 1);
    }
    markTranscriptFetched(agentId);
    pruneLocalPendingForAgent(agentId, nextMsgs);

    // Keep live agent status in sync so Chat never gets stuck showing "working…" after tmux finishes
    const liveAg = app.agents.find((a) => a.entity_id === agentId);
    if (liveAg) {
      const lastMsg = nextMsgs[nextMsgs.length - 1];
      const hasQueued = (app.agentQueues[agentId]?.length ?? 0) > 0;
      const stableCount = transcriptStablePolls.get(agentId) ?? 0;
      const transcriptLooksFinished = Boolean(
        lastMsg &&
          lastMsg.role === 'assistant' &&
          lastMsg.text?.trim() &&
          !hasQueued &&
          stableCount >= 2
      );

      if (data.status && data.status !== 'working' && liveAg.status !== data.status) {
        liveAg.status = data.status;
      } else if (transcriptLooksFinished && liveAg.status === 'working') {
        liveAg.status = 'idle';
      } else if (data.status && !transcriptLooksFinished && liveAg.status !== data.status) {
        liveAg.status = data.status;
      }
    }

    if (
      !prefetchOnly &&
      activeSession.value?.entityId === agentId &&
      workMode.value === 'chat' &&
      (forceScroll || changed)
    ) {
      scrollChatToBottom(forceScroll);
    }
  } catch {
    // Aborted or offline/unreachable: keep warm cache / fall back to local durable eventLog
    if (!signal?.aborted) {
      markTranscriptFetched(agentId);
    }
  } finally {
    if (prefetchOnly) {
      inFlightPrefetches.delete(agentId);
    } else if (activeFetchTokenByAgent.get(agentId) === fetchToken) {
      setTranscriptLoading(agentId, false);
      finishTranscriptReloadIndicator(agentId);
      if (activeSession.value?.entityId === agentId && isFinalizingResponse.value) {
        isFinalizingResponse.value = false;
        if (finalizingResetTimer) {
          clearTimeout(finalizingResetTimer);
          finalizingResetTimer = null;
        }
      }
    }
  }
}

const sessionEvents = computed(() => {
  const s = activeSession.value;
  if (!s) return [];
  return [...app.eventLog]
    .filter((ev) => {
      if (
        ev.event_type !== 'agent.prompted' &&
        ev.event_type !== 'agent.output' &&
        ev.event_type !== 'clawtree.message_sent'
      ) {
        return false;
      }
      if (s.entityId) return ev.entity_id === s.entityId;
      if (s.clawtreeName && ev.entity_id === s.clawtreeName) return true;
      return false;
    })
    .sort((a, b) => a.seq - b.seq);
});

const displayMessages = computed<TranscriptMessage[]>(() => {
  const entityId = activeSession.value?.entityId;
  const cached = entityId ? transcriptCache[entityId] : undefined;
  if (cached && cached.messages.length > 0) {
    return cached.messages;
  }
  return sessionEvents.value.map((ev) => {
    const f = formatEventLine(ev);
    return {
      id: `ev-${ev.seq}`,
      role: f.kind === 'user' ? 'user' : f.kind === 'error' ? 'error' : f.kind === 'sys' ? 'system' : 'assistant',
      text: f.text,
      model: f.meta,
      created_at: ev.created_at,
    };
  });
});

interface CorrelatedTurnItem {
  id: string;
  role: 'user' | 'assistant' | 'error' | 'system';
  text: string;
  calls: TranscriptToolCall[];
  thoughts: string[];
  notes: string[];
  model?: string;
  created_at?: string;
  queued?: boolean;
  images?: string[];
}

function summarizeActivityCalls(calls: TranscriptToolCall[], hasThoughts = false): string {
  if (calls.length === 0 && hasThoughts) return 'Thought process';
  const counts = new Map<string, number>();
  for (const c of calls) {
    counts.set(c.name, (counts.get(c.name) ?? 0) + 1);
  }
  const top = Array.from(counts.entries())
    .sort((a, b) => b[1] - a[1])
    .slice(0, 3)
    .map(([name, n]) => (n > 1 ? `${n} ${name}` : name))
    .join(', ');
  const label = calls.length === 1 ? '1 tool' : `${calls.length} tools`;
  return top ? `${label} · ${top}` : label;
}

// Correlate consecutive assistant thinking + tool calls + final reply into ONE unified
// response block right underneath the prompt (handles both Gemini AGY & Claude multi-step turns).
const feedItems = computed<CorrelatedTurnItem[]>(() => {
  const items: CorrelatedTurnItem[] = [];
  let pending: CorrelatedTurnItem | null = null;

  const flushPending = () => {
    if (pending) {
      items.push(pending);
      pending = null;
    }
  };

  for (let i = 0; i < displayMessages.value.length; i++) {
    const msg = displayMessages.value[i];
    if (msg.role !== 'assistant') {
      const trimmedUser = (msg.text || '').trimStart();
      if (
        msg.role === 'user' &&
        (trimmedUser.startsWith('<task-notification>') ||
          trimmedUser.startsWith('<system-reminder>') ||
          trimmedUser.startsWith('<local-command') ||
          trimmedUser.startsWith('<command-name>'))
      ) {
        continue;
      }
      flushPending();
      items.push({
        id: msg.id,
        role: msg.role,
        text: msg.text,
        calls: [],
        thoughts: [],
        notes: [],
        model: msg.model,
        created_at: msg.created_at,
        queued: Boolean(msg.queued),
        images: msg.images,
      });
      continue;
    }

    const hasTools = Boolean(msg.tool_calls && msg.tool_calls.length > 0);
    const hasThought = Boolean(msg.thinking && msg.thinking.trim());
    const trimmedText = (msg.text || '').trim();
    const nextMsg = displayMessages.value[i + 1];
    const nextIsAssistantTool =
      nextMsg?.role === 'assistant' &&
      (Boolean(nextMsg.tool_calls && nextMsg.tool_calls.length > 0) ||
        Boolean(nextMsg.thinking && nextMsg.thinking.trim()));

    if (!pending) {
      pending = {
        id: msg.id,
        role: 'assistant',
        text: '',
        calls: [],
        thoughts: [],
        notes: [],
        model: msg.model,
        created_at: msg.created_at,
      };
    }

    if (msg.model && !pending.model) pending.model = msg.model;
    if (msg.created_at) pending.created_at = msg.created_at;
    if (hasThought && msg.thinking) pending.thoughts.push(msg.thinking.trim());
    if (hasTools && msg.tool_calls) pending.calls.push(...msg.tool_calls);

    if (trimmedText) {
      // If followed by more tool calls in the same turn, fold brief transition text into activity notes;
      // otherwise attach it as the correlated response body of this assistant block!
      if ((hasTools || nextIsAssistantTool) && trimmedText.length < 180) {
        pending.notes.push(trimmedText);
      } else {
        pending.text = pending.text ? `${pending.text}\n\n${trimmedText}` : trimmedText;
        // If no further tool calls follow, close this correlated assistant block so subsequent
        // async wakeups (e.g. 10s timer notifications!) still appear as crisp separate replies.
        if (!nextIsAssistantTool) {
          flushPending();
        }
      }
    }
  }

  flushPending();

  const entityId = activeSession.value?.entityId;
  const localList = entityId ? localPendingPrompts[entityId] ?? [] : [];
  if (localList.length > 0) {
    const userMsgs = displayMessages.value.filter((m) => m.role === 'user');
    for (const lp of localList) {
      const norm = normalizePromptText(lp.text);
      const tailUsers = userMsgs.slice(Math.max(0, lp.baseUserCount));
      const reflected = tailUsers.some((u) => {
        const uNorm = normalizePromptText(u.text);
        return uNorm === norm || uNorm.split('\n').includes(norm);
      });
      if (!reflected) {
        items.push({
          id: lp.id,
          role: 'user',
          text: lp.text,
          calls: [],
          thoughts: [],
          notes: [],
          created_at: lp.createdAt,
          queued: false,
        });
      }
    }
  }

  return items;
});

function onStreamScroll() {
  const el = streamEl.value;
  if (!el) return;
  const dist = el.scrollHeight - el.scrollTop - el.clientHeight;
  const near = dist < 90;
  isUserNearBottom.value = near;
  if (near && unseenMessagesCount.value > 0) {
    unseenMessagesCount.value = 0;
  }
}

function scrollChatToBottom(force = false) {
  if (!force && !isUserNearBottom.value) return;
  void nextTick(() => {
    const el = streamEl.value;
    if (!el) return;
    if (!force) {
      const dist = el.scrollHeight - el.scrollTop - el.clientHeight;
      if (!isUserNearBottom.value && dist >= 90) return;
    }
    el.scrollTop = el.scrollHeight;
    isUserNearBottom.value = true;
    unseenMessagesCount.value = 0;
  });
}

function jumpToBottomSmooth() {
  unseenMessagesCount.value = 0;
  isUserNearBottom.value = true;
  void nextTick(() => {
    const el = streamEl.value;
    if (!el) return;
    el.scrollTo({ top: el.scrollHeight, behavior: 'smooth' });
  });
}

// Automatically ensure & reconnect tmux sessions for all agents in the currently open project
// in the background so dormant/dead sessions recover immediately without waiting to open Tmux tab.
const ensuredTmuxAt = new Map<string, number>();

async function ensureProjectTmuxSessions(agentIds: string[]) {
  if (settings.simulatedOffline || agentIds.length === 0) return;
  if (isAndroidMobile.value && isLocalhostUrl(settings.serverUrl)) return;
  const now = Date.now();
  const base = settings.serverUrl.replace(/\/+$/, '');
  const headers: Record<string, string> = {};
  if (settings.authToken) headers.Authorization = `Bearer ${settings.authToken}`;

  for (const agentId of agentIds) {
    const prev = ensuredTmuxAt.get(agentId) ?? 0;
    if (now - prev < 15000) continue;
    ensuredTmuxAt.set(agentId, now);
    void fetch(`${base}/api/v1/agents/${encodeURIComponent(agentId)}/tmux/ensure`, {
      method: 'POST',
      headers,
    }).catch(() => {
      // allow retry on next trigger if daemon was momentarily unreachable
      ensuredTmuxAt.delete(agentId);
    });
  }
}

watch(
  () => [
    activeProject.value?.id ?? '',
    sessions.value
      .map((s) => s.entityId)
      .filter((id): id is string => Boolean(id))
      .join(','),
  ] as const,
  ([projId, idsStr], prev) => {
    if (!projId || !idsStr) return;
    const prevProjId = prev?.[0];
    const ids = idsStr.split(',').filter(Boolean);
    if (projId !== prevProjId) {
      // Clear cooldown for this project's sessions on project switch so reconnect runs immediately
      for (const id of ids) ensuredTmuxAt.delete(id);
    }
    void ensureProjectTmuxSessions(ids);
  },
  { immediate: true }
);

// Keep per-session transcript cache warm without ever wiping messages to empty on switch!
watch(
  () => [workMode.value, activeSession.value?.entityId] as const,
  ([mode, entityId], prev) => {
    const prevEntityId = prev?.[1];
    if (entityId !== prevEntityId) {
      isFinalizingResponse.value = false;
      if (finalizingResetTimer) {
        clearTimeout(finalizingResetTimer);
        finalizingResetTimer = null;
      }
      isUserNearBottom.value = true;
      unseenMessagesCount.value = 0;
    }
    if (mode === 'chat' && typeof entityId === 'string') {
      hydratePrefetchedTranscript(entityId);
      const cached = transcriptCache[entityId];
      if (cached) {
        scrollChatToBottom(true);
      }
      void fetchLiveTranscript(entityId, true, false, true);
    }
  },
  { immediate: true }
);

const isSessionTranscriptLoading = computed(() => {
  const s = activeSession.value;
  if (!s?.entityId) return false;
  if (feedItems.value.length > 0 || pendingPrompts.value.length > 0) return false;
  if (isClientOffline()) return false;
  if (transcriptLoadingIds.value.has(s.entityId)) return true;
  if (
    !transcriptFetchedIds.value.has(s.entityId) &&
    !transcriptCache[s.entityId] &&
    app.syncState !== 'offline'
  ) {
    return true;
  }
  return false;
});

const isSessionHistoryReloading = computed(() => {
  const s = activeSession.value;
  if (!s?.entityId) return false;
  if (isSessionTranscriptLoading.value) return false;
  if (isClientOffline()) return false;
  return transcriptReloadingIds.value.has(s.entityId);
});

const isWorkspaceHydrating = computed(
  () =>
    !isClientOffline() &&
    sessions.value.length === 0 &&
    (app.loading || app.attachingInfra || app.cloudSyncing || !app.initialSyncDone)
);

watch(
  () => [settings.serverUrl, app.syncState] as const,
  ([, nextSync], [, prevSync]) => {
    const entityId = activeSession.value?.entityId;
    if (
      workMode.value === 'chat' &&
      entityId &&
      !isClientOffline() &&
      (nextSync === 'live_sse' || nextSync === 'syncing') &&
      (prevSync === 'offline' || prevSync === 'reconnecting' || prevSync === 'ambiguous_retry')
    ) {
      void fetchLiveTranscript(entityId, !transcriptCache[entityId], false, true);
    }
  }
);

watch(
  () => app.outbox.length,
  (nextLen, prevLen) => {
    const entityId = activeSession.value?.entityId;
    if (
      typeof prevLen === 'number' &&
      nextLen < prevLen &&
      workMode.value === 'chat' &&
      entityId &&
      !isClientOffline()
    ) {
      void fetchLiveTranscript(entityId, false);
    }
  }
);

watch(
  () => [
    workMode.value,
    selectedKey.value,
    feedItems.value.length,
    activeSession.value?.status,
  ] as const,
  ([mode, key, nextFeedLen], prev) => {
    const prevKey = prev?.[1];
    const prevFeedLen = typeof prev?.[2] === 'number' ? prev[2] : nextFeedLen;
    if (mode !== 'chat') return;
    if (key !== prevKey) {
      scrollChatToBottom(true);
      return;
    }
    if (nextFeedLen > prevFeedLen && !isUserNearBottom.value) {
      unseenMessagesCount.value += nextFeedLen - prevFeedLen;
      return;
    }
    scrollChatToBottom(false);
  },
  { flush: 'post', immediate: true }
);

// Detect working -> idle transition on active session to show "Syncing final response…" while fetching
watch(
  () => [activeSession.value?.entityId, activeSession.value?.status] as const,
  ([entityId, nextStatus], prev) => {
    const prevId = prev?.[0];
    const prevStatus = prev?.[1];
    if (
      entityId &&
      entityId === prevId &&
      prevStatus === 'working' &&
      nextStatus === 'idle' &&
      workMode.value === 'chat' &&
      !isClientOffline()
    ) {
      isFinalizingResponse.value = true;
      if (finalizingResetTimer) clearTimeout(finalizingResetTimer);
      finalizingResetTimer = setTimeout(() => {
        isFinalizingResponse.value = false;
        finalizingResetTimer = null;
      }, 4500);
      void fetchLiveTranscript(entityId, false);
    }
  }
);

// React to SSE events for live transcript refresh, interactive prompts, and /goal updates
watch(
  () => [app.eventLog.length, activeSession.value?.status] as const,
  () => {
    const entityId = activeSession.value?.entityId;
    if (entityId && app.eventLog.length > 0) {
      const latest = app.eventLog[0];
      if (latest && latest.entity_id === entityId && latest.payload && typeof latest.payload === 'object') {
        const p = latest.payload as Record<string, unknown>;
        if (latest.event_type === 'agent.goal_updated' && 'goal' in p) {
          activeGoalByAgent[entityId] = (p.goal as AgentGoalState | null) ?? null;
        } else if (latest.event_type === 'agent.interactive_prompt') {
          liveInteractivePrompts[entityId] = {
            kind: String(p.kind ?? 'permission'),
            prompt_text: String(p.prompt_text ?? p.prompt ?? p.message ?? 'Agent is waiting for approval'),
            options: Array.isArray(p.options) ? p.options.map(String) : undefined,
            tool_name: typeof p.tool_name === 'string' ? p.tool_name : null,
          };
          dismissedInteractivePromptKey.value = null;
        } else if (
          latest.event_type === 'agent.interactive_prompt_cleared' ||
          latest.event_type === 'agent.output' ||
          latest.event_type === 'agent.prompted' ||
          latest.event_type === 'agent.approval_responded' ||
          (latest.event_type === 'agent.status_changed' &&
            typeof p.status === 'string' &&
            p.status !== 'needs_input')
        ) {
          if (liveInteractivePrompts[entityId]) {
            liveInteractivePrompts[entityId] = null;
          }
        }
      }
    }
    if (workMode.value === 'chat' && entityId && !isClientOffline()) {
      void fetchLiveTranscript(entityId, false);
    }
  }
);

const pendingPrompts = computed(() => {
  const s = activeSession.value;
  if (!s) return [];
  // Show durable outbox items whenever offline/reconnecting/ambiguous_retry (e.g. subway tunnel)
  // without flashing transient "queued" bubbles on healthy instant online sends.
  const isDisconnected =
    settings.simulatedOffline ||
    app.syncState === 'offline' ||
    app.syncState === 'reconnecting' ||
    app.syncState === 'ambiguous_retry';
  const localTexts = new Set(
    (s.entityId ? localPendingPrompts[s.entityId] ?? [] : []).map((p) => normalizePromptText(p.text))
  );
  const recentDeliveredTexts = new Set(
    displayMessages.value
      .slice(-6)
      .filter((m) => m.role === 'user')
      .map((m) => normalizePromptText(m.text))
  );
  return app.outbox
    .filter((e) => {
      if (!isDisconnected && e.status !== 'ambiguous_retry') return false;
      if (e.command.action.type === 'prompt_agent' && s.entityId) {
        if (e.command.action.agent_id !== s.entityId) return false;
        const norm = normalizePromptText(e.command.action.request.prompt);
        return !localTexts.has(norm) && !recentDeliveredTexts.has(norm);
      }
      if (e.command.action.type === 'clawtree_send' && s.clawtreeName) {
        return e.command.action.to === s.clawtreeName;
      }
      return false;
    })
    .map((e) => {
      const text =
        e.command.action.type === 'prompt_agent'
          ? e.command.action.request.prompt
          : e.command.action.type === 'clawtree_send'
            ? e.command.action.message
            : e.summary;
      return { id: e.command.command_id, text };
    });
});

interface BrowserSpeechRecognition {
  lang: string;
  continuous: boolean;
  interimResults: boolean;
  onresult: ((ev: {
    resultIndex: number;
    results: ArrayLike<{ isFinal: boolean; 0: { transcript: string } }>;
  }) => void) | null;
  onerror: ((ev: { error?: string }) => void) | null;
  onend: (() => void) | null;
  start: () => void;
  stop: () => void;
}

let activeRecognition: BrowserSpeechRecognition | null = null;
let activeRecorder: MediaRecorder | null = null;
let activeStream: MediaStream | null = null;
let mediaChunks: BlobPart[] = [];
let sessionFinalTranscript = '';
let stopGraceTimer: ReturnType<typeof setTimeout> | null = null;
let keepAliveWhileHeld = false;

function clearStopGraceTimer() {
  if (stopGraceTimer) {
    clearTimeout(stopGraceTimer);
    stopGraceTimer = null;
  }
}

async function commitVoiceTranscript(text: string) {
  const cleaned = text.trim();
  if (!cleaned) return;

  if (workMode.value === 'tmux' && activeSession.value?.entityId) {
    try {
      const base = settings.serverUrl.replace(/\/+$/, '');
      const headers: Record<string, string> = { 'Content-Type': 'application/json' };
      if (settings.authToken) headers.Authorization = `Bearer ${settings.authToken}`;
      await fetch(
        `${base}/api/v1/agents/${encodeURIComponent(activeSession.value.entityId)}/tmux/send`,
        {
          method: 'POST',
          headers,
          body: JSON.stringify({ keys: cleaned, enter: settings.voiceAutoSend }),
        }
      );
    } catch {
      app.addToast('warning', 'Voice → Tmux', 'Could not deliver voice input to tmux.');
    }
    return;
  }

  promptText.value = promptText.value ? `${promptText.value.trimEnd()} ${cleaned}` : cleaned;
  if (settings.voiceAutoSend && activeSession.value) {
    await sendPrompt();
  }
}

async function startMediaFallback(): Promise<boolean> {
  if (!navigator.mediaDevices?.getUserMedia || typeof MediaRecorder === 'undefined') {
    app.addToast(
      'info',
      'Voice Input',
      'No browser speech recognition or microphone access available.'
    );
    return false;
  }
  try {
    const stream = await navigator.mediaDevices.getUserMedia({ audio: true });
    activeStream = stream;
    mediaChunks = [];
    const recorder = new MediaRecorder(stream);
    activeRecorder = recorder;
    voiceEngine.value = 'media';
    recordingVoice.value = true;
    voiceProcessing.value = false;
    voiceInterim.value = '';

    recorder.ondataavailable = (ev) => {
      if (ev.data && ev.data.size > 0) mediaChunks.push(ev.data);
    };
    recorder.onstop = async () => {
      const mimeType = recorder.mimeType || 'audio/webm';
      const blob = new Blob(mediaChunks, { type: mimeType });
      mediaChunks = [];
      activeStream?.getTracks().forEach((t) => t.stop());
      activeStream = null;
      activeRecorder = null;
      voiceEngine.value = null;
      recordingVoice.value = false;

      if (blob.size < 200) {
        voiceProcessing.value = false;
        return;
      }
      voiceProcessing.value = true;
      try {
        const buf = await blob.arrayBuffer();
        const bytes = new Uint8Array(buf);
        let bin = '';
        for (let i = 0; i < bytes.length; i++) bin += String.fromCharCode(bytes[i]);
        const audio_base64 = btoa(bin);
        await app.invokeToolQueued('stt.transcribe', {
          audio_base64,
          mime_type: mimeType,
          language: 'en',
          agent_id: activeSession.value?.entityId ?? null,
        });
        app.addToast('info', 'Voice Captured', 'Sent audio clip to stt.transcribe.');
      } finally {
        voiceProcessing.value = false;
      }
    };

    recorder.start();
    return true;
  } catch {
    voiceProcessing.value = false;
    app.addToast('warning', 'Microphone Blocked', 'Allow microphone access to use voice input.');
    return false;
  }
}

function startVoice() {
  if (isAndroidMobile.value) return;
  if (!activeSession.value) return;
  // If user re-presses during the post-release grace window, keep the active capture alive!
  if (stopGraceTimer) {
    clearStopGraceTimer();
    recordingVoice.value = true;
    voiceProcessing.value = false;
    keepAliveWhileHeld = settings.voiceMode === 'hold';
    return;
  }
  if (recordingVoice.value || voiceProcessing.value) return;

  keepAliveWhileHeld = settings.voiceMode === 'hold';

  const SpeechRecognitionCtor =
    (window as unknown as Record<string, unknown>).SpeechRecognition ||
    (window as unknown as Record<string, unknown>).webkitSpeechRecognition;

  if (typeof SpeechRecognitionCtor === 'function') {
    try {
      const rec = new (SpeechRecognitionCtor as new () => BrowserSpeechRecognition)();
      rec.lang = 'en-US';
      rec.continuous = true;
      rec.interimResults = true;
      sessionFinalTranscript = '';
      voiceInterim.value = '';
      voiceEngine.value = 'speech';
      recordingVoice.value = true;
      voiceProcessing.value = false;
      activeRecognition = rec;

      let committedBeforeRestart = '';

      rec.onresult = (ev) => {
        let finals = '';
        let interim = '';
        for (let i = 0; i < ev.results.length; i++) {
          const res = ev.results[i];
          const text = res?.[0]?.transcript ?? '';
          if (res.isFinal) {
            finals = finals ? `${finals} ${text.trim()}` : text.trim();
          } else {
            interim += text;
          }
        }
        sessionFinalTranscript = [committedBeforeRestart, finals].filter(Boolean).join(' ').trim();
        voiceInterim.value = interim.trim();
      };

      rec.onerror = (ev) => {
        const err = ev?.error ?? '';
        // Ignore benign no-speech while user is still holding the key
        if (err === 'no-speech' && keepAliveWhileHeld && recordingVoice.value) {
          return;
        }
        clearStopGraceTimer();
        keepAliveWhileHeld = false;
        const shouldFallback = err === 'service-not-allowed' || err === 'network';
        activeRecognition = null;
        recordingVoice.value = false;
        voiceProcessing.value = false;
        voiceEngine.value = null;
        voiceInterim.value = '';
        if (shouldFallback) {
          void startMediaFallback();
        } else if (err === 'not-allowed') {
          app.addToast('warning', 'Microphone Blocked', 'Allow microphone permission to talk.');
        }
      };

      rec.onend = () => {
        // Some WebView/Chrome engines auto-stop continuous recognition after a pause;
        // if the user is STILL holding the hotkey, keep capturing seamlessly!
        if (keepAliveWhileHeld && recordingVoice.value && activeRecognition === rec) {
          committedBeforeRestart = [sessionFinalTranscript, voiceInterim.value]
            .filter(Boolean)
            .join(' ')
            .trim();
          voiceInterim.value = '';
          try {
            rec.start();
            return;
          } catch {
            // fall through and finalize
          }
        }

        clearStopGraceTimer();
        const combined = [sessionFinalTranscript, voiceInterim.value]
          .filter(Boolean)
          .join(' ')
          .trim();
        sessionFinalTranscript = '';
        voiceInterim.value = '';
        activeRecognition = null;
        voiceEngine.value = null;
        recordingVoice.value = false;
        voiceProcessing.value = false;
        if (combined) {
          void commitVoiceTranscript(combined);
        }
      };

      rec.start();
      return;
    } catch {
      recordingVoice.value = false;
      voiceProcessing.value = false;
      activeRecognition = null;
    }
  }

  void startMediaFallback();
}

function finalizeVoiceCaptureNow() {
  clearStopGraceTimer();
  if (activeRecognition) {
    try {
      activeRecognition.stop();
    } catch {
      recordingVoice.value = false;
      voiceProcessing.value = false;
      activeRecognition = null;
    }
    return;
  }
  if (activeRecorder && activeRecorder.state !== 'inactive') {
    activeRecorder.stop();
    return;
  }
  recordingVoice.value = false;
  voiceProcessing.value = false;
  voiceInterim.value = '';
  voiceEngine.value = null;
}

function stopVoice(immediate = false) {
  hotkeyHeld.value = false;
  keepAliveWhileHeld = false;
  if (!recordingVoice.value && !activeRecognition && !activeRecorder) {
    voiceProcessing.value = false;
    return;
  }

  // Transition immediately to "Processing voice..." and keep capturing trailing audio for
  // 750ms (hold mode) / 350ms (toggle mode) so the last syllable is never cut off!
  recordingVoice.value = false;
  voiceProcessing.value = true;

  if (immediate) {
    finalizeVoiceCaptureNow();
    return;
  }

  clearStopGraceTimer();
  const graceMs = settings.voiceMode === 'hold' ? 750 : 350;
  stopGraceTimer = setTimeout(() => {
    finalizeVoiceCaptureNow();
  }, graceMs);
}

function toggleVoice() {
  if (recordingVoice.value) {
    stopVoice();
  } else {
    startVoice();
  }
}

function onMicPointerDown(e: PointerEvent) {
  if (e.button !== 0) return;
  if (settings.voiceMode === 'hold') {
    e.preventDefault();
    startVoice();
  }
}

function onMicPointerUp() {
  if (settings.voiceMode === 'hold' && recordingVoice.value) {
    stopVoice();
  }
}

function onMicClick() {
  if (settings.voiceMode === 'toggle') {
    toggleVoice();
  }
}

function onKeyDown(e: KeyboardEvent) {
  if (capturingHotkey.value) {
    e.preventDefault();
    e.stopPropagation();
    if (e.key === 'Escape') {
      capturingHotkey.value = false;
      return;
    }
    const combo = eventToHotkeyString(e);
    if (combo) {
      settings.voiceHotkey = combo;
      capturingHotkey.value = false;
    }
    return;
  }

  if (e.key === 'Escape' && sessionCtxMenu.value) {
    e.preventDefault();
    closeSessionContextMenu();
    return;
  }

  // Pressing Esc in Chat mode while the agent is actively working interrupts the turn!
  if (e.key === 'Escape' && lightboxImageUrl.value) {
    e.preventDefault();
    lightboxImageUrl.value = null;
    return;
  }

  if (e.key === 'Escape' && showRenameModal.value) {
    e.preventDefault();
    showRenameModal.value = false;
    return;
  }
  if (e.key === 'Escape' && showNotesDrawer.value) {
    e.preventDefault();
    showNotesDrawer.value = false;
    return;
  }
  if (e.key === 'Escape' && showSpawnModal.value) {
    e.preventDefault();
    showSpawnModal.value = false;
    return;
  }
  if (e.key === 'Escape' && showHookGitModal.value) {
    e.preventDefault();
    showHookGitModal.value = false;
    return;
  }
  if (e.key === 'Escape' && showProjectModal.value) {
    e.preventDefault();
    showProjectModal.value = false;
    return;
  }
  if (e.key === 'Escape' && showResourceModal.value) {
    e.preventDefault();
    showResourceModal.value = false;
    return;
  }
  if (e.key === 'Escape' && showVoicePopover.value) {
    e.preventDefault();
    showVoicePopover.value = false;
    return;
  }

  if (
    e.key === 'Escape' &&
    workMode.value === 'chat' &&
    activeSession.value?.status === 'working' &&
    activeSession.value?.entityId &&
    !showSpawnModal.value &&
    !showProjectModal.value &&
    !showResourceModal.value &&
    !showHookGitModal.value &&
    !showVoicePopover.value &&
    !showRenameModal.value &&
    !showNotesDrawer.value &&
    !inspectingResource.value
  ) {
    e.preventDefault();
    void interruptActiveSession(activeSession.value.entityId);
    return;
  }

  if ((e.ctrlKey || e.metaKey) && e.key === '\\') {
    e.preventDefault();
    railOpen.value = !railOpen.value;
    return;
  }

  if (activeSession.value && matchesHotkeyDown(e, settings.voiceHotkey)) {
    e.preventDefault();
    e.stopPropagation();
    if (e.repeat) return;

    if (settings.voiceMode === 'hold') {
      if (!hotkeyHeld.value) {
        hotkeyHeld.value = true;
        startVoice();
      }
    } else {
      toggleVoice();
    }
  }
}

function onKeyUp(e: KeyboardEvent) {
  if (settings.voiceMode === 'hold' && hotkeyHeld.value && matchesHotkeyUp(e, settings.voiceHotkey)) {
    e.preventDefault();
    stopVoice();
  }
}

function onWindowBlur() {
  if (settings.voiceMode === 'hold' && recordingVoice.value) {
    stopVoice();
  }
}

// --- Active Goal State & /goal Support ---
const activeSessionGoal = computed<AgentGoalState | null>(() => {
  const entityId = activeSession.value?.entityId;
  if (!entityId) return null;
  const ag = app.agents.find((a) => a.entity_id === entityId) as
    | ((typeof app.agents)[number] & { active_goal?: AgentGoalState | null })
    | undefined;
  return activeGoalByAgent[entityId] ?? ag?.active_goal ?? null;
});

const isTypingGoalCommand = computed(() => /^\s*\/goal(?:\s|$)/i.test(promptText.value));
const goalActionBusy = ref<'pause' | 'resume' | 'stop' | null>(null);

function apiBaseAndHeaders(json = false): { base: string; headers: Record<string, string> } {
  const base = settings.serverUrl.replace(/\/+$/, '');
  const headers: Record<string, string> = {};
  if (json) headers['Content-Type'] = 'application/json';
  if (settings.authToken) headers.Authorization = `Bearer ${settings.authToken}`;
  return { base, headers };
}

async function controlActiveGoal(action: 'pause' | 'resume' | 'stop') {
  const entityId = activeSession.value?.entityId;
  if (!entityId || goalActionBusy.value) return;
  goalActionBusy.value = action;
  try {
    const { base, headers } = apiBaseAndHeaders(action !== 'stop');
    const url = `${base}/api/v1/agents/${encodeURIComponent(entityId)}/goal`;
    let resp: Response | null = null;
    if (!isClientOffline() && !(isAndroidMobile.value && isLocalhostUrl(settings.serverUrl))) {
      resp = await fetch(url, {
        method: action === 'stop' ? 'DELETE' : 'POST',
        headers,
        body: action === 'stop' ? undefined : JSON.stringify({ action }),
      }).catch(() => null);
    }
    if (resp && resp.ok) {
      const payload = await resp.json().catch(() => null);
      if (action === 'stop') {
        activeGoalByAgent[entityId] = null;
      } else if (payload && typeof payload === 'object' && 'goal' in payload) {
        activeGoalByAgent[entityId] = (payload as { goal?: AgentGoalState | null }).goal ?? null;
      } else if (activeSessionGoal.value) {
        activeGoalByAgent[entityId] = {
          ...activeSessionGoal.value,
          status: action === 'pause' ? 'paused' : 'active',
        };
      }
    } else {
      // Fallback via prompt command interception (supported by daemon engine)
      const cmd = action === 'stop' ? '/goal stop' : action === 'pause' ? '/goal pause' : '/goal resume';
      await app.promptAgent(entityId, { prompt: cmd, source: 'workspace' });
      if (action === 'stop') {
        activeGoalByAgent[entityId] = null;
      } else if (activeSessionGoal.value) {
        activeGoalByAgent[entityId] = {
          ...activeSessionGoal.value,
          status: action === 'pause' ? 'paused' : 'active',
        };
      }
    }
    void app.refreshAll(true);
    void fetchLiveTranscript(entityId, false);
  } catch (err) {
    app.addToast('danger', `Goal ${action} failed`, err instanceof Error ? err.message : String(err));
  } finally {
    goalActionBusy.value = null;
  }
}

// --- Adaptive Fast Polling + Resume Refresh ---
function desiredPollIntervalMs(): number {
  const st = activeSession.value?.status;
  const hasActiveGoal = activeSessionGoal.value?.status === 'active';
  if (
    st === 'working' ||
    st === 'waiting_on_subagents' ||
    hasActiveGoal ||
    isFinalizingResponse.value
  ) {
    return 750;
  }
  return 4500;
}

function clearTranscriptPoll() {
  if (transcriptTimer) {
    clearTimeout(transcriptTimer);
    transcriptTimer = null;
  }
}

function scheduleTranscriptPoll() {
  clearTranscriptPoll();
  if (typeof document !== 'undefined' && document.visibilityState === 'hidden') return;
  if (isClientOffline()) return;
  const delay = desiredPollIntervalMs();
  transcriptTimer = setTimeout(async () => {
    transcriptTimer = null;
    if (typeof document !== 'undefined' && document.visibilityState === 'hidden') return;
    if (isClientOffline()) return;
    const entityId = activeSession.value?.entityId;
    if (workMode.value === 'chat' && entityId) {
      await fetchLiveTranscript(entityId, false);
    }
    if (
      entityId &&
      (showBgPanel.value ||
        activeSession.value?.status === 'working' ||
        activeSession.value?.status === 'waiting_on_subagents')
    ) {
      void fetchBackgroundActivity(entityId);
    }
    scheduleTranscriptPoll();
  }, delay);
}

watch(
  () => [
    activeSession.value?.entityId,
    activeSession.value?.status,
    activeSessionGoal.value?.status,
    workMode.value,
    settings.simulatedOffline,
    isFinalizingResponse.value,
  ],
  () => {
    scheduleTranscriptPoll();
  }
);

function handleWorkResumeSync() {
  if (typeof document !== 'undefined' && document.visibilityState === 'hidden') return;
  if (isClientOffline()) return;
  void app.refreshAll(true);
  const entityId = activeSession.value?.entityId;
  if (entityId) {
    void fetchLiveTranscript(entityId, false, false, true);
    if (showBgPanel.value) {
      void fetchBackgroundActivity(entityId);
    }
  }
  scheduleTranscriptPoll();
}

function onWorkVisibilityChange() {
  if (typeof document !== 'undefined' && document.visibilityState === 'hidden') {
    clearTranscriptPoll();
    return;
  }
  handleWorkResumeSync();
}

function onWindowOnline() {
  handleWorkResumeSync();
}

function onWindowBeforeUnload() {
  if (selectedKey.value) {
    flushDraftSync(selectedKey.value, promptText.value);
  }
}

function onAndroidBackClearPrompt(ev: Event) {
  if (editingQueuedTarget.value) {
    cancelEditingQueued();
    ev.preventDefault();
    return;
  }
  if (promptText.value.trim().length > 0) {
    promptText.value = '';
    if (selectedKey.value) {
      flushDraftSync(selectedKey.value, '');
    }
    void nextTick(() => autoResizeComposer());
    ev.preventDefault();
  }
}

onMounted(() => {
  window.addEventListener('keydown', onKeyDown, true);
  window.addEventListener('keyup', onKeyUp, true);
  window.addEventListener('blur', onWindowBlur);
  window.addEventListener('paste', onWindowPaste);
  window.addEventListener('online', onWindowOnline);
  window.addEventListener('beforeunload', onWindowBeforeUnload);
  window.addEventListener('ae-android-back-clear-prompt', onAndroidBackClearPrompt);
  document.addEventListener('visibilitychange', onWorkVisibilityChange);
  scheduleTranscriptPoll();
});

onUnmounted(() => {
  if (selectedKey.value) {
    flushDraftSync(selectedKey.value, promptText.value);
  }
  window.removeEventListener('keydown', onKeyDown, true);
  window.removeEventListener('keyup', onKeyUp, true);
  window.removeEventListener('blur', onWindowBlur);
  window.removeEventListener('paste', onWindowPaste);
  window.removeEventListener('online', onWindowOnline);
  window.removeEventListener('beforeunload', onWindowBeforeUnload);
  window.removeEventListener('ae-android-back-clear-prompt', onAndroidBackClearPrompt);
  document.removeEventListener('visibilitychange', onWorkVisibilityChange);
  clearTranscriptPoll();
  clearAllTranscriptReloadTimers();
  clearSwipeTimers();
  if (finalizingResetTimer) {
    clearTimeout(finalizingResetTimer);
    finalizingResetTimer = null;
  }
  if (draftTimer) {
    clearTimeout(draftTimer);
    draftTimer = null;
  }
  clearHeaderLongPress();
  activeTranscriptAbort?.abort();
  activeTranscriptAbort = null;
  if (recordingVoice.value) stopVoice();
});

// --- Race-Free Per-Session Prompt Drafts (sync in-memory + localStorage + IDB) ---
const draftCache: Record<string, string> = {};
let draftLoadSeq = 0;
let suppressDraftWatch = false;
let draftTimer: ReturnType<typeof setTimeout> | null = null;

function lsDraftKey(sessionKey: string): string {
  return `ae_draft:${sessionKey}`;
}

function readSyncDraft(sessionKey: string): string | undefined {
  if (Object.prototype.hasOwnProperty.call(draftCache, sessionKey)) {
    return draftCache[sessionKey];
  }
  try {
    const raw = localStorage.getItem(lsDraftKey(sessionKey));
    if (raw !== null) {
      draftCache[sessionKey] = raw;
      return raw;
    }
  } catch {
    // ignore storage errors
  }
  return undefined;
}

function flushDraftSync(sessionKey: string | null | undefined, text: string) {
  if (!sessionKey) return;
  if (draftTimer) {
    clearTimeout(draftTimer);
    draftTimer = null;
  }
  draftCache[sessionKey] = text;
  try {
    if (text) {
      localStorage.setItem(lsDraftKey(sessionKey), text);
    } else {
      localStorage.removeItem(lsDraftKey(sessionKey));
    }
  } catch {
    // ignore storage quota errors
  }
  void durableStorage.saveDraft(`work:${sessionKey}`, text);
}

watch(selectedKey, async (nextKey, prevKey) => {
  // Synchronously flush previous session's draft BEFORE switching
  if (prevKey && prevKey !== nextKey) {
    const draftToSave = editingQueuedTarget.value
      ? editingQueuedTarget.value.savedComposerDraft
      : promptText.value;
    flushDraftSync(prevKey, draftToSave);
  }
  showDetails.value = false;
  pastedImages.value = [];
  editingQueuedTarget.value = null;

  const seq = ++draftLoadSeq;
  if (!nextKey) {
    suppressDraftWatch = true;
    promptText.value = '';
    suppressDraftWatch = false;
    return;
  }

  const syncDraft = readSyncDraft(nextKey);
  suppressDraftWatch = true;
  promptText.value = syncDraft ?? '';
  suppressDraftWatch = false;
  void nextTick(() => autoResizeComposer());

  if (syncDraft === undefined) {
    const loaded = await durableStorage.loadDraft(`work:${nextKey}`);
    if (seq !== draftLoadSeq || selectedKey.value !== nextKey) return;
    if (loaded && promptText.value === '') {
      draftCache[nextKey] = loaded;
      try {
        localStorage.setItem(lsDraftKey(nextKey), loaded);
      } catch {
        // ignore
      }
      suppressDraftWatch = true;
      promptText.value = loaded;
      suppressDraftWatch = false;
      void nextTick(() => autoResizeComposer());
    } else if (!Object.prototype.hasOwnProperty.call(draftCache, nextKey)) {
      draftCache[nextKey] = promptText.value;
    }
  }
});

watch(promptText, (val) => {
  void nextTick(() => autoResizeComposer());
  if (suppressDraftWatch || !selectedKey.value) return;
  const sessionKey = selectedKey.value;
  draftCache[sessionKey] = val;
  try {
    if (val) {
      localStorage.setItem(lsDraftKey(sessionKey), val);
    } else {
      localStorage.removeItem(lsDraftKey(sessionKey));
    }
  } catch {
    // ignore
  }
  const idbKey = `work:${sessionKey}`;
  if (draftTimer) clearTimeout(draftTimer);
  draftTimer = setTimeout(() => {
    draftTimer = null;
    void durableStorage.saveDraft(idbKey, val);
  }, 200);
});

// --- Unified Subway-Tunnel Offline Banner ---
const reconnectingNow = ref(false);
const showOfflineBanner = computed(
  () =>
    settings.simulatedOffline ||
    app.syncState === 'offline' ||
    app.syncState === 'reconnecting' ||
    app.syncState === 'ambiguous_retry'
);

const offlineBannerText = computed(() => {
  if (settings.simulatedOffline) return 'Simulated offline mode';
  if (app.autoStartingLocalDaemon) return 'Starting local MetroDeck daemon…';
  if (app.syncAuthExpired) return 'Daemon session expired — sign in to reconnect';
  if (app.syncState === 'reconnecting') {
    const sec = app.reconnectInSec;
    const base =
      sec && sec > 0 ? `Reconnecting to daemon in ${sec}s…` : 'Reconnecting to daemon…';
    return app.syncError ? `${base} (${app.syncError})` : base;
  }
  if (app.syncState === 'ambiguous_retry') return 'Verifying message delivery…';
  return 'Offline — messages queue safely until reconnected';
});

const signingInFromBanner = ref(false);
async function openReconnectSetup() {
  if (isTauriRuntime() && !isAndroidNativeApp()) {
    if (signingInFromBanner.value) return;
    signingInFromBanner.value = true;
    try {
      const res = await app.signInWithBroker('google');
      if (!res.ok) {
        app.addToast('danger', 'Sign-in failed', res.error || 'Open Setup to sign in');
        void router.push('/setup?step=1');
      }
    } finally {
      signingInFromBanner.value = false;
    }
    return;
  }
  void router.push(isAndroidNativeApp() ? '/connect' : '/setup?step=1');
}

const offlineQueuedCount = computed(() =>
  Math.max(app.pendingOutboxCount, pendingPrompts.value.length)
);

async function handleReconnectNow() {
  if (reconnectingNow.value) return;
  reconnectingNow.value = true;
  try {
    const maybeForce = (app as unknown as { forceReconnect?: () => Promise<void> | void })
      .forceReconnect;
    if (typeof maybeForce === 'function') {
      await maybeForce();
    } else {
      app.handleForegroundResume?.();
      await app.refreshAll(true);
    }
    if (activeSession.value?.entityId && !isClientOffline()) {
      void fetchLiveTranscript(activeSession.value.entityId, false, false, true);
    }
  } finally {
    reconnectingNow.value = false;
  }
}

// --- Inline Interactive Prompt & ask_user Q&A Bar ---
const activeSessionInteractiveApproval = computed(() => {
  const aid = activeSession.value?.entityId;
  if (!aid) return null;
  const candidates = app.approvals
    .filter((a) => a.status === 'pending' && a.requester_entity_id === aid)
    .filter((a) => formatKind(a.kind) !== 'code_review');
  if (candidates.length === 0) return null;
  const priority = (k: string) =>
    k === 'user_question' ? 0 : k === 'access_request' ? 1 : 2;
  return [...candidates].sort(
    (a, b) => priority(formatKind(a.kind)) - priority(formatKind(b.kind))
  )[0];
});

const activeLiveInteractivePrompt = computed<InteractivePromptInfo | null>(() => {
  const s = activeSession.value;
  const aid = s?.entityId;
  if (!aid || !s) return null;
  if (s.status && s.status !== 'needs_input') return null;
  const p = liveInteractivePrompts[aid];
  if (!p) return null;
  const key = `${aid}:${p.kind}:${p.prompt_text}`;
  if (dismissedInteractivePromptKey.value === key) return null;
  return p;
});

const formattedLiveInteractivePrompt = computed(() => {
  const p = activeLiveInteractivePrompt.value;
  if (!p) return null;

  const isNoiseLine = (line: string): boolean => {
    const low = line.toLowerCase();
    if (
      /\b\d+(?:\.\d+)?[kKmM]?\s+in\s*[|·]\s*\d+/i.test(line) ||
      low.includes('ctrl+o to expand') ||
      low.includes('ctrl+e to expand') ||
      low.includes('shift+tab to cycle') ||
      low.includes('? for shortcuts')
    ) {
      return true;
    }
    return /^[○✔✓⎿]\s+/.test(line);
  };

  let lines = (p.prompt_text || '')
    .split(/\r?\n/)
    .map((l) => l.trim())
    .filter((l) => l.length > 0 && !isNoiseLine(l));

  const anchorIdx = lines.reduce((acc, l, idx) => {
    const low = l.toLowerCase();
    if (
      low === 'mcp' ||
      low.startsWith('mcp tool') ||
      low === 'bash command' ||
      low === 'edit file' ||
      low === 'write file' ||
      low.startsWith('tool:')
    ) {
      return idx;
    }
    return acc;
  }, -1);
  if (anchorIdx > 0) {
    lines = lines.slice(anchorIdx);
  }

  let isMcp = false;
  let toolLabel = p.tool_name || '';

  if (lines.length > 0 && /^mcp(?:\s+tool)?$/i.test(lines[0])) {
    isMcp = true;
    lines = lines.slice(1);
    if (lines.length > 0 && /^[A-Za-z0-9_.-]+\/[A-Za-z0-9_.-]+$/.test(lines[0])) {
      toolLabel = lines[0];
      lines = lines.slice(1);
    }
  } else if (toolLabel.startsWith('mcp__') || toolLabel.includes('/')) {
    isMcp = true;
  }

  if (
    toolLabel &&
    lines.length > 1 &&
    lines[0].toLowerCase() === toolLabel.toLowerCase()
  ) {
    lines = lines.slice(1);
  }

  let headlineIdx = lines.findIndex((l) =>
    /allow calling this tool|do you want to proceed|allow tool call|yes, i accept|\?$/i.test(l)
  );
  if (headlineIdx === -1 && lines.length > 0) {
    headlineIdx = lines.length - 1;
  }

  const headline =
    headlineIdx >= 0
      ? lines[headlineIdx]
      : isMcp && toolLabel
        ? `Allow calling MCP tool ${toolLabel}?`
        : 'Agent is waiting for approval.';
  const detailLines = lines.filter((_l, idx) => idx !== headlineIdx);

  return {
    badge: p.kind === 'bypass_permissions' ? 'BYPASS MODE' : 'PERMISSION REQUIRED',
    category: isMcp ? 'MCP' : null,
    toolLabel: toolLabel || null,
    headline,
    details: detailLines.join('\n').trim() || null,
  };
});

const qaFreeAnswer = ref('');
const submittingInteractive = ref(false);
const recentlyAnsweredBanner = ref<{
  agentId: string;
  answer: string;
  sending: boolean;
} | null>(null);
let answeredBannerTimer: ReturnType<typeof setTimeout> | null = null;

function approvalPreviewObj(item: { preview: unknown }): Record<string, unknown> {
  if (item.preview && typeof item.preview === 'object' && !Array.isArray(item.preview)) {
    return item.preview as Record<string, unknown>;
  }
  return {};
}

function questionOptionSortKey(opt: string): [number, number] | null {
  const trimmed = opt.trim().replace(/^option\s+/i, '');
  const letterMatch = /^([A-Z])\s*[—–\-:.)]\s*/i.exec(trimmed);
  if (letterMatch) {
    return [0, letterMatch[1].toUpperCase().charCodeAt(0) - 65];
  }
  const numMatch = /^(\d{1,3})\s*[—–\-:.)]\s*/.exec(trimmed);
  if (numMatch) {
    return [1, parseInt(numMatch[1], 10)];
  }
  return null;
}

function isRecommendedOption(opt: string): boolean {
  return /\(recommended\)/i.test(opt);
}

function displayQuestionOptionLabel(opt: string): string {
  // Strip redundant leading numeric prefix since each button shows its 1-based number badge.
  return opt.trim().replace(/^\d{1,2}\s*[—–\-:.)]\s+/, '');
}

function approvalQuestionOptions(item: { preview: unknown }): string[] {
  const p = approvalPreviewObj(item);
  const raw = p.options ?? p.choices;
  if (!Array.isArray(raw)) return [];
  const parsed = raw
    .map((o) => {
      if (typeof o === 'string') return o.trim();
      if (o && typeof o === 'object') {
        const obj = o as Record<string, unknown>;
        return String(obj.label ?? obj.value ?? obj.title ?? '').trim();
      }
      return '';
    })
    .filter(Boolean);

  const indexed = parsed.map((text, idx) => ({
    text,
    idx,
    key: questionOptionSortKey(text),
  }));
  const keyed = indexed.filter((x) => x.key !== null);
  if (keyed.length < 2) return parsed;
  const unkeyed = indexed.filter((x) => x.key === null);
  keyed.sort((a, b) => {
    const ka = a.key!;
    const kb = b.key!;
    if (ka[0] !== kb[0]) return ka[0] - kb[0];
    if (ka[1] !== kb[1]) return ka[1] - kb[1];
    return a.idx - b.idx;
  });
  return [...keyed, ...unkeyed].map((x) => x.text);
}

async function submitUserQuestionAnswer(approvalId: string, answerText?: string) {
  const answer = (answerText ?? qaFreeAnswer.value).trim();
  if (!answer || submittingInteractive.value) return;
  const aid = activeSession.value?.entityId ?? null;
  submittingInteractive.value = true;
  qaFreeAnswer.value = '';
  if (answeredBannerTimer) clearTimeout(answeredBannerTimer);
  if (aid) {
    recentlyAnsweredBanner.value = { agentId: aid, answer, sending: true };
    // Optimistically mark agent working so the live indicator responds immediately.
    const aIdx = app.agents.findIndex((a) => a.entity_id === aid);
    if (aIdx >= 0 && app.agents[aIdx].status !== 'working') {
      const nextAgents = [...app.agents];
      nextAgents[aIdx] = { ...nextAgents[aIdx], status: 'working' };
      app.agents = nextAgents;
    }
  }
  try {
    await app.decideApproval(approvalId, {
      approve: true,
      note: answer,
      override_args: { answer },
    });
    if (recentlyAnsweredBanner.value && recentlyAnsweredBanner.value.agentId === aid) {
      recentlyAnsweredBanner.value = { agentId: aid!, answer, sending: false };
      answeredBannerTimer = setTimeout(() => {
        if (recentlyAnsweredBanner.value?.agentId === aid) {
          recentlyAnsweredBanner.value = null;
        }
      }, 2800);
    }
    if (aid) {
      setTimeout(() => void fetchLiveTranscript(aid, false), 350);
      setTimeout(() => void fetchLiveTranscript(aid, false), 1100);
    }
    void app.refreshAll(true);
  } catch (err) {
    recentlyAnsweredBanner.value = null;
    app.addToast('danger', 'Failed to send answer', err instanceof Error ? err.message : String(err));
  } finally {
    submittingInteractive.value = false;
  }
}

async function decideInlineApproval(approvalId: string, approve: boolean) {
  if (submittingInteractive.value) return;
  submittingInteractive.value = true;
  try {
    await app.decideApproval(approvalId, { approve });
    void app.refreshAll(true);
    if (activeSession.value?.entityId) {
      void fetchLiveTranscript(activeSession.value.entityId, false);
    }
  } catch (err) {
    app.addToast('danger', 'Approval decision failed', err instanceof Error ? err.message : String(err));
  } finally {
    submittingInteractive.value = false;
  }
}

async function respondLiveInteractivePrompt(choice: 'allow_once' | 'allow_always' | 'deny') {
  const aid = activeSession.value?.entityId;
  const promptInfo = activeLiveInteractivePrompt.value;
  if (!aid || !promptInfo || submittingInteractive.value) return;
  submittingInteractive.value = true;
  try {
    const { base, headers } = apiBaseAndHeaders(true);
    const resp = await fetch(
      `${base}/api/v1/agents/${encodeURIComponent(aid)}/approval-response`,
      {
        method: 'POST',
        headers,
        body: JSON.stringify({
          choice,
          always_allow: choice === 'allow_always',
          tool_pattern: promptInfo.tool_name || undefined,
        }),
      }
    );
    if (!resp.ok) {
      throw new Error(`Approval response failed (${resp.status})`);
    }
    liveInteractivePrompts[aid] = null;
    dismissedInteractivePromptKey.value = `${aid}:${promptInfo.kind}:${promptInfo.prompt_text}`;
    void fetchLiveTranscript(aid, false);
  } catch (err) {
    app.addToast('danger', 'Failed to respond to prompt', err instanceof Error ? err.message : String(err));
  } finally {
    submittingInteractive.value = false;
  }
}

// --- Background Shells & Subagents Panel ---
const showBgPanel = ref(false);
const bgActivityByAgent = reactive<Record<string, AgentBackgroundActivity>>({});
const bgLoading = ref(false);
const bgInputTargetId = ref<string | null>(null);
const bgInputText = ref('');
const bgSendingInput = ref(false);

const activeBgActivity = computed<AgentBackgroundActivity>(() => {
  const aid = activeSession.value?.entityId;
  if (!aid) return { agent_id: '', shells: [], subagents: [], active_count: 0 };
  return bgActivityByAgent[aid] ?? { agent_id: aid, shells: [], subagents: [], active_count: 0 };
});

async function fetchBackgroundActivity(agentId?: string, manual = false) {
  const aid = agentId ?? activeSession.value?.entityId;
  if (!aid || isClientOffline() || (isAndroidMobile.value && isLocalhostUrl(settings.serverUrl))) {
    return;
  }
  if (manual) {
    bgLoading.value = true;
  }
  try {
    const { base, headers } = apiBaseAndHeaders(false);
    const resp = await fetch(`${base}/api/v1/agents/${encodeURIComponent(aid)}/background`, {
      headers,
    });
    if (!resp.ok) return;
    const data = (await resp.json()) as Partial<AgentBackgroundActivity>;
    bgActivityByAgent[aid] = {
      agent_id: aid,
      shells: Array.isArray(data.shells) ? data.shells : [],
      subagents: Array.isArray(data.subagents) ? data.subagents : [],
      active_count:
        typeof data.active_count === 'number'
          ? data.active_count
          : (data.shells?.length ?? 0) + (data.subagents?.length ?? 0),
    };
  } catch {
    // ignore background poll errors
  } finally {
    if (manual) {
      bgLoading.value = false;
    }
  }
}

function toggleBgPanel() {
  showBgPanel.value = !showBgPanel.value;
  if (showBgPanel.value && activeSession.value?.entityId) {
    void fetchBackgroundActivity(activeSession.value.entityId);
  }
}

async function sendBgShellInput() {
  const aid = activeSession.value?.entityId;
  const keys = bgInputText.value;
  if (!aid || !keys.trim() || bgSendingInput.value) return;
  bgSendingInput.value = true;
  try {
    const { base, headers } = apiBaseAndHeaders(true);
    await fetch(`${base}/api/v1/agents/${encodeURIComponent(aid)}/tmux/send`, {
      method: 'POST',
      headers,
      body: JSON.stringify({ keys, enter: true }),
    });
    bgInputText.value = '';
    bgInputTargetId.value = null;
    app.addToast('success', 'Sent input to session');
  } catch (err) {
    app.addToast('danger', 'Failed to send input', err instanceof Error ? err.message : String(err));
  } finally {
    bgSendingInput.value = false;
  }
}

// --- Quick 1-Tap Spec Notepad Drawer ---
const showNotesDrawer = ref(false);
const notepadFiles = ref<Array<{ name: string; rel_path: string }>>([]);
const notepadSelectedPath = ref('Scratchpad.md');
const notepadContent = ref('');
const notepadSavedContent = ref('');
const notepadMode = ref<'edit' | 'preview'>('edit');
const notepadLoading = ref(false);
const notepadSaving = ref(false);
const notepadError = ref<string | null>(null);

const notepadDirty = computed(() => notepadContent.value !== notepadSavedContent.value);

async function loadNotepadList(autoSelect = true) {
  notepadLoading.value = true;
  notepadError.value = null;
  try {
    const pid = activeProject.value?.id ?? null;
    const res = await app.notesList(pid);
    const files = (res.entries ?? [])
      .filter((e) => e.kind === 'file')
      .map((e) => ({ name: e.name, rel_path: e.rel_path }));
    notepadFiles.value = files;
    if (autoSelect) {
      const preferred =
        files.find((f) => f.rel_path.toLowerCase() === 'scratchpad.md') ??
        files.find((f) => f.name.toLowerCase().includes('spec')) ??
        files[0];
      const nextPath = preferred?.rel_path ?? 'Scratchpad.md';
      notepadSelectedPath.value = nextPath;
      await loadNotepadFile(nextPath);
    }
  } catch (err) {
    notepadError.value = err instanceof Error ? err.message : String(err);
  } finally {
    notepadLoading.value = false;
  }
}

async function loadNotepadFile(relPath: string) {
  if (!relPath) return;
  notepadSelectedPath.value = relPath;
  notepadLoading.value = true;
  notepadError.value = null;
  try {
    const pid = activeProject.value?.id ?? null;
    const res = await app.notesReadFile(relPath, pid);
    notepadContent.value = res.content ?? '';
    notepadSavedContent.value = res.content ?? '';
  } catch {
    // File may not exist yet (e.g. fresh Scratchpad.md)
    notepadContent.value = '';
    notepadSavedContent.value = '';
  } finally {
    notepadLoading.value = false;
  }
}

async function saveNotepadFile() {
  if (notepadSaving.value || !notepadSelectedPath.value) return;
  notepadSaving.value = true;
  notepadError.value = null;
  try {
    const pid = activeProject.value?.id ?? null;
    await app.notesWriteFile(notepadSelectedPath.value, notepadContent.value, pid);
    notepadSavedContent.value = notepadContent.value;
    if (!notepadFiles.value.some((f) => f.rel_path === notepadSelectedPath.value)) {
      notepadFiles.value = [
        { name: notepadSelectedPath.value, rel_path: notepadSelectedPath.value },
        ...notepadFiles.value,
      ];
    }
    app.addToast('success', 'Saved note', notepadSelectedPath.value);
  } catch (err) {
    notepadError.value = err instanceof Error ? err.message : String(err);
  } finally {
    notepadSaving.value = false;
  }
}

function toggleNotesDrawer() {
  showNotesDrawer.value = !showNotesDrawer.value;
  if (showNotesDrawer.value) {
    void loadNotepadList(true);
  }
}

watch(
  () => activeProject.value?.id,
  () => {
    if (showNotesDrawer.value) {
      void loadNotepadList(true);
    }
  }
);

// --- Mobile Session Header Long-Press + Horizontal Swipe Session Switching ---
let headerLongPressTimer: ReturnType<typeof setTimeout> | null = null;
let headerLongPressFired = false;
let headerPressOrigin = { x: 0, y: 0 };

function clearHeaderLongPress() {
  if (headerLongPressTimer) {
    clearTimeout(headerLongPressTimer);
    headerLongPressTimer = null;
  }
}

function onSessionHeaderPointerDown(e: PointerEvent) {
  const s = activeSession.value;
  if (!s) return;
  headerLongPressFired = false;
  headerPressOrigin = { x: e.clientX, y: e.clientY };
  clearHeaderLongPress();
  headerLongPressTimer = setTimeout(() => {
    headerLongPressFired = true;
    headerLongPressTimer = null;
    const menuW = 220;
    const menuH = 260;
    const x = Math.min(headerPressOrigin.x, Math.max(8, window.innerWidth - menuW - 8));
    const y = Math.min(Math.max(52, headerPressOrigin.y + 8), Math.max(8, window.innerHeight - menuH - 8));
    sessionCtxMenu.value = { x, y, session: s };
  }, 450);
}

function onSessionHeaderPointerMove(e: PointerEvent) {
  if (!headerLongPressTimer) return;
  if (
    Math.abs(e.clientX - headerPressOrigin.x) > 10 ||
    Math.abs(e.clientY - headerPressOrigin.y) > 10
  ) {
    clearHeaderLongPress();
  }
}

function onSessionHeaderPointerUp() {
  clearHeaderLongPress();
}

function onSessionHeaderClick() {
  if (headerLongPressFired) {
    headerLongPressFired = false;
    return;
  }
  railOpen.value = !railOpen.value;
}

let swipeOrigin: {
  x: number;
  y: number;
  t: number;
  active: boolean;
  axis: 'none' | 'x' | 'y';
  hapticFired: boolean;
  targetIdx: number;
} = { x: 0, y: 0, t: 0, active: false, axis: 'none', hapticFired: false, targetIdx: -1 };

const swipeTrackEl = ref<HTMLElement | null>(null);
const swipeBarEl = ref<HTMLElement | null>(null);
const swipePeek = ref<{ dir: 'prev' | 'next'; label: string; ready: boolean } | null>(null);
let swipeCommitTimer: ReturnType<typeof setTimeout> | null = null;
let swipeCleanupTimer: ReturnType<typeof setTimeout> | null = null;
let swipeRafId: number | null = null;
let pendingSwipeX = 0;
let pendingSwipeOpacity = 1;

function clearSwipeTimers() {
  if (swipeCommitTimer) {
    clearTimeout(swipeCommitTimer);
    swipeCommitTimer = null;
  }
  if (swipeCleanupTimer) {
    clearTimeout(swipeCleanupTimer);
    swipeCleanupTimer = null;
  }
  if (swipeRafId !== null && typeof cancelAnimationFrame === 'function') {
    cancelAnimationFrame(swipeRafId);
    swipeRafId = null;
  }
}

function setSwipeStyles(
  x: number,
  opacity: number,
  transitionTrack: string,
  transitionBar: string
) {
  const track = swipeTrackEl.value;
  if (track) {
    track.style.willChange = 'transform, opacity';
    track.style.transition = transitionTrack;
    track.style.transform = `translate3d(${x}px, 0, 0)`;
    track.style.opacity = String(opacity);
  }
  const bar = swipeBarEl.value;
  if (bar) {
    bar.style.willChange = 'transform, opacity';
    bar.style.transition = transitionBar;
    bar.style.transform = `translate3d(${Math.round(x * 0.22)}px, 0, 0)`;
    bar.style.opacity = String(Math.max(0.45, opacity));
  }
}

function resetSwipeStyles() {
  const track = swipeTrackEl.value;
  if (track) {
    track.style.transition = '';
    track.style.transform = '';
    track.style.opacity = '';
    track.style.willChange = '';
  }
  const bar = swipeBarEl.value;
  if (bar) {
    bar.style.transition = '';
    bar.style.transform = '';
    bar.style.opacity = '';
    bar.style.willChange = '';
  }
}

function flushSwipeDragFrame() {
  swipeRafId = null;
  setSwipeStyles(pendingSwipeX, pendingSwipeOpacity, 'none', 'none');
}

function updateSwipePeekIfChanged(dir: 'prev' | 'next', label: string, ready: boolean) {
  const cur = swipePeek.value;
  if (cur && cur.dir === dir && cur.label === label && cur.ready === ready) return;
  swipePeek.value = { dir, label, ready };
}

function onSessionSwipeStart(e: TouchEvent, checkScrollableChild = false) {
  if (e.touches.length !== 1 || sessions.value.length <= 1) {
    swipeOrigin.active = false;
    return;
  }
  if (checkScrollableChild) {
    const target = e.target as HTMLElement | null;
    if (target?.closest('.md-table-wrap, .md-pre, pre, table, input, textarea, select')) {
      swipeOrigin.active = false;
      return;
    }
  }
  clearSwipeTimers();
  resetSwipeStyles();
  if (swipePeek.value) swipePeek.value = null;
  const t = e.touches[0];
  swipeOrigin = {
    x: t.clientX,
    y: t.clientY,
    t: Date.now(),
    active: true,
    axis: 'none',
    hapticFired: false,
    targetIdx: -1,
  };
}

function onSessionSwipeMove(e: TouchEvent) {
  if (!swipeOrigin.active || e.touches.length !== 1) return;
  const list = sessions.value;
  if (list.length <= 1) return;
  const t = e.touches[0];
  const dx = t.clientX - swipeOrigin.x;
  const dy = t.clientY - swipeOrigin.y;

  if (swipeOrigin.axis === 'none') {
    if (Math.hypot(dx, dy) < 10) return;
    if (Math.abs(dx) > Math.abs(dy) * 1.35) {
      swipeOrigin.axis = 'x';
    } else {
      swipeOrigin.axis = 'y';
      swipeOrigin.active = false;
      return;
    }
  }
  if (swipeOrigin.axis !== 'x') return;

  if (e.cancelable) {
    e.preventDefault();
  }

  const vw = typeof window !== 'undefined' ? window.innerWidth : 390;
  const maxDrag = Math.min(vw * 0.62, 260);
  const clamped = Math.max(-maxDrag, Math.min(maxDrag, dx * 0.88));
  pendingSwipeX = clamped;
  pendingSwipeOpacity = Math.max(0.58, 1 - Math.abs(clamped) / (vw * 1.45));
  if (swipeRafId === null) {
    swipeRafId = requestAnimationFrame(flushSwipeDragFrame);
  }

  const curIdx = list.findIndex((s) => s.key === selectedKey.value);
  const baseIdx = curIdx >= 0 ? curIdx : 0;
  const nextIdx =
    dx < 0 ? (baseIdx + 1) % list.length : (baseIdx - 1 + list.length) % list.length;
  swipeOrigin.targetIdx = nextIdx;
  const ready = Math.abs(dx) >= 60;
  if (ready && !swipeOrigin.hapticFired) {
    swipeOrigin.hapticFired = true;
    triggerHaptic('tick');
  } else if (!ready && swipeOrigin.hapticFired) {
    swipeOrigin.hapticFired = false;
  }
  updateSwipePeekIfChanged(dx < 0 ? 'next' : 'prev', list[nextIdx].label, ready);
}

function snapSwipeBack() {
  clearSwipeTimers();
  if (swipePeek.value) swipePeek.value = null;
  const spring = 'transform 200ms cubic-bezier(0.22, 1, 0.36, 1), opacity 160ms ease-out';
  setSwipeStyles(0, 1, spring, spring);
  swipeCleanupTimer = setTimeout(() => {
    swipeCleanupTimer = null;
    resetSwipeStyles();
  }, 210);
}

function onSessionSwipeCancel() {
  if (!swipeOrigin.active && !swipePeek.value) return;
  swipeOrigin.active = false;
  swipeOrigin.axis = 'none';
  snapSwipeBack();
}

function onSessionSwipeEnd(e: TouchEvent) {
  if (!swipeOrigin.active || e.changedTouches.length === 0) return;
  const axis = swipeOrigin.axis;
  const startX = swipeOrigin.x;
  const startY = swipeOrigin.y;
  const startT = swipeOrigin.t;
  const hapticAlreadyFired = swipeOrigin.hapticFired;
  swipeOrigin.active = false;
  swipeOrigin.axis = 'none';
  if (swipePeek.value) swipePeek.value = null;

  const list = sessions.value;
  if (list.length <= 1) {
    clearSwipeTimers();
    resetSwipeStyles();
    return;
  }
  const t = e.changedTouches[0];
  const dx = t.clientX - startX;
  const dy = t.clientY - startY;
  const dt = Math.max(1, Date.now() - startT);
  const vx = Math.abs(dx) / dt;
  const shouldCommit =
    (axis === 'x' && (Math.abs(dx) >= 60 || (Math.abs(dx) >= 32 && vx >= 0.38))) ||
    (axis === 'none' && Math.abs(dx) > 65 && Math.abs(dx) > Math.abs(dy) * 1.8);

  if (!shouldCommit) {
    if (axis === 'x') snapSwipeBack();
    else resetSwipeStyles();
    return;
  }

  const curIdx = list.findIndex((s) => s.key === selectedKey.value);
  const baseIdx = curIdx >= 0 ? curIdx : 0;
  const nextIdx =
    dx < 0 ? (baseIdx + 1) % list.length : (baseIdx - 1 + list.length) % list.length;
  const targetKey = list[nextIdx].key;
  const vw = typeof window !== 'undefined' ? window.innerWidth : 390;
  const exitX = dx < 0 ? -Math.min(vw * 0.42, 180) : Math.min(vw * 0.42, 180);
  const enterX = dx < 0 ? 44 : -44;

  if (!hapticAlreadyFired) {
    triggerHaptic('tick');
  }
  clearSwipeTimers();
  const exitCurve = 'transform 125ms cubic-bezier(0.32, 0.72, 0, 1), opacity 110ms ease-in';
  setSwipeStyles(exitX, 0, exitCurve, exitCurve);

  swipeCommitTimer = setTimeout(() => {
    swipeCommitTimer = null;
    selectSession(targetKey);
    void nextTick(() => {
      setSwipeStyles(enterX, 0, 'none', 'none');
      void swipeTrackEl.value?.offsetWidth;
      swipeRafId = requestAnimationFrame(() => {
        swipeRafId = null;
        const enterCurve = 'transform 210ms cubic-bezier(0.22, 1, 0.36, 1), opacity 170ms ease-out';
        setSwipeStyles(0, 1, enterCurve, enterCurve);
        swipeCleanupTimer = setTimeout(() => {
          swipeCleanupTimer = null;
          resetSwipeStyles();
        }, 220);
      });
    });
  }, 125);
}

// --- Queued Prompts (Server Queue + Offline Pending Bubbles) Composer-Reused Edit & Revoke ---
const sendingQueueId = ref<string | null>(null);
const savingQueueEdit = ref(false);
const editingQueuedTarget = ref<{
  kind: 'server' | 'pending';
  id: string;
  originalText: string;
  savedComposerDraft: string;
} | null>(null);

const editingQueueId = computed(() =>
  editingQueuedTarget.value?.kind === 'server' ? editingQueuedTarget.value.id : null
);
const editingPendingId = computed(() =>
  editingQueuedTarget.value?.kind === 'pending' ? editingQueuedTarget.value.id : null
);

function focusComposerAtEnd() {
  void nextTick(() => {
    autoResizeComposer();
    const el = composerEl.value;
    if (!el) return;
    el.focus();
    const len = el.value.length;
    try {
      el.setSelectionRange(len, len);
    } catch {
      // ignore selection errors on detached elements
    }
  });
}

function beginComposerQueuedEdit(kind: 'server' | 'pending', id: string, text: string) {
  const savedComposerDraft = editingQueuedTarget.value
    ? editingQueuedTarget.value.savedComposerDraft
    : promptText.value;
  editingQueuedTarget.value = {
    kind,
    id,
    originalText: text,
    savedComposerDraft,
  };
  suppressDraftWatch = true;
  promptText.value = text;
  suppressDraftWatch = false;
  focusComposerAtEnd();
}

function cancelEditingQueued() {
  const target = editingQueuedTarget.value;
  if (!target) return;
  editingQueuedTarget.value = null;
  suppressDraftWatch = true;
  promptText.value = target.savedComposerDraft;
  suppressDraftWatch = false;
  void nextTick(() => autoResizeComposer());
}

const activeQueuedPrompts = computed<QueuedPromptItem[]>(() => {
  const entityId = activeSession.value?.entityId;
  if (!entityId) return [];
  return app.agentQueues[entityId] ?? [];
});

async function quickSendQueuedPrompt(item: QueuedPromptItem) {
  const entityId = activeSession.value?.entityId;
  if (!entityId || sendingQueueId.value) return;
  sendingQueueId.value = item.id;
  try {
    const existingUsers = displayMessages.value.filter((m) => m.role === 'user').length;
    if (!localPendingPrompts[entityId]) {
      localPendingPrompts[entityId] = [];
    }
    localPendingPrompts[entityId].push({
      id: `local-q-${Date.now()}-${Math.random().toString(36).slice(2, 6)}`,
      text: item.prompt,
      createdAt: new Date().toISOString(),
      sentAt: Date.now(),
      baseUserCount: existingUsers,
    });
    scrollChatToBottom(true);

    if (item.id.startsWith('opt-q-')) {
      app.setAgentQueue(
        entityId,
        (app.agentQueues[entityId] ?? []).filter((q) => q.id !== item.id)
      );
      await app.promptAgent(entityId, {
        prompt: item.prompt,
        source: 'workspace',
        metadata: { immediate: 'true' },
      });
    } else {
      await app.sendQueuedPromptNow(entityId, item.id);
    }
    void fetchLiveTranscript(entityId, true);
    setTimeout(() => {
      if (activeSession.value?.entityId === entityId && workMode.value === 'chat') {
        void fetchLiveTranscript(entityId, false);
      }
    }, 450);
  } catch (err) {
    app.addToast('danger', 'Quick send failed', err instanceof Error ? err.message : String(err));
  } finally {
    sendingQueueId.value = null;
  }
}

function startEditQueuedPrompt(item: QueuedPromptItem) {
  beginComposerQueuedEdit('server', item.id, item.prompt);
}

async function saveEditQueuedPrompt(item: QueuedPromptItem, nextPromptRaw: string) {
  const entityId = activeSession.value?.entityId;
  const nextPrompt = nextPromptRaw.trim();
  if (!entityId || !nextPrompt || savingQueueEdit.value) return;
  savingQueueEdit.value = true;
  try {
    if (item.id.startsWith('opt-q-')) {
      app.setAgentQueue(
        entityId,
        (app.agentQueues[entityId] ?? []).map((q) =>
          q.id === item.id ? { ...q, prompt: nextPrompt } : q
        )
      );
      cancelEditingQueued();
      return;
    }
    const { base, headers } = apiBaseAndHeaders(true);
    const resp = await fetch(
      `${base}/api/v1/agents/${encodeURIComponent(entityId)}/queue/${encodeURIComponent(item.id)}`,
      {
        method: 'PATCH',
        headers,
        body: JSON.stringify({ prompt: nextPrompt }),
      }
    );
    if (resp.ok) {
      app.setAgentQueue(
        entityId,
        (app.agentQueues[entityId] ?? []).map((q) =>
          q.id === item.id ? { ...q, prompt: nextPrompt } : q
        )
      );
      cancelEditingQueued();
    } else if (resp.status === 404 || resp.status === 405) {
      // Fallback for daemons without PATCH: revoke + re-queue
      await app.deleteQueuedPrompt(entityId, item.id);
      await app.promptAgent(entityId, { prompt: nextPrompt, source: 'workspace' });
      cancelEditingQueued();
      void fetchLiveTranscript(entityId, false);
    } else {
      throw new Error(`Update queued prompt failed (${resp.status})`);
    }
  } catch (err) {
    app.addToast('danger', 'Could not edit queued message', err instanceof Error ? err.message : String(err));
  } finally {
    savingQueueEdit.value = false;
  }
}

async function removeQueuedPrompt(item: QueuedPromptItem) {
  const entityId = activeSession.value?.entityId;
  if (!entityId) return;
  if (editingQueueId.value === item.id) {
    cancelEditingQueued();
  }
  try {
    if (item.id.startsWith('opt-q-')) {
      app.setAgentQueue(
        entityId,
        (app.agentQueues[entityId] ?? []).filter((q) => q.id !== item.id)
      );
    } else {
      await app.deleteQueuedPrompt(entityId, item.id);
    }
  } catch (err) {
    app.addToast('danger', 'Could not remove queued message', err instanceof Error ? err.message : String(err));
  }
}

function startEditPendingBubble(id: string, text: string) {
  beginComposerQueuedEdit('pending', id, text);
}

async function saveEditPendingBubble(commandId: string, nextTextRaw: string, originalText: string) {
  const nextText = nextTextRaw.trim();
  if (!nextText) return;
  const entry = app.outbox.find((e) => e.command.command_id === commandId);
  if (entry) {
    if (entry.command.action.type === 'prompt_agent') {
      entry.command.action.request.prompt = nextText;
    } else if (entry.command.action.type === 'clawtree_send') {
      entry.command.action.message = nextText;
    }
    await durableStorage.upsertOutboxEntry(entry);
    cancelEditingQueued();
    return;
  }
  // If it matched a server-queued bubble from transcript
  const matchQ = activeQueuedPrompts.value.find(
    (q) => q.id === commandId || normalizePromptText(q.prompt) === normalizePromptText(originalText)
  );
  if (matchQ) {
    await saveEditQueuedPrompt(matchQ, nextText);
    return;
  }
  cancelEditingQueued();
}

async function saveActiveQueuedEdit() {
  const target = editingQueuedTarget.value;
  if (!target) return;
  const nextText = promptText.value.trim();
  if (!nextText || savingQueueEdit.value) return;
  if (target.kind === 'server') {
    const item = activeQueuedPrompts.value.find((q) => q.id === target.id);
    if (!item) {
      cancelEditingQueued();
      return;
    }
    await saveEditQueuedPrompt(item, nextText);
  } else {
    await saveEditPendingBubble(target.id, nextText, target.originalText);
  }
}

async function revokePendingBubble(commandId: string) {
  if (editingPendingId.value === commandId) {
    cancelEditingQueued();
  }
  const inOutbox = app.outbox.some((e) => e.command.command_id === commandId);
  if (inOutbox) {
    await app.cancelQueuedCommand(commandId);
  }
}

function findMatchingServerQueueItem(text: string): QueuedPromptItem | null {
  const norm = normalizePromptText(text);
  return activeQueuedPrompts.value.find((q) => normalizePromptText(q.prompt) === norm) ?? null;
}

async function sendPrompt(immediate = false) {
  if (editingQueuedTarget.value) {
    await saveActiveQueuedEdit();
    return;
  }
  const s = activeSession.value;
  const rawText = promptText.value.trim();
  const imagesToUpload = [...pastedImages.value];
  if (!s || (!rawText && imagesToUpload.length === 0) || uploadingImages.value) return;

  let text = rawText;
  if (imagesToUpload.length > 0 && s.entityId) {
    uploadingImages.value = true;
    try {
      const uploaded = await Promise.all(
        imagesToUpload.map((img) =>
          app.uploadAgentAttachment(s.entityId!, {
            filename: img.name,
            mime_type: img.mimeType,
            data_base64: img.dataUrl,
          })
        )
      );
      const attachLines = uploaded.map((u) => `[Attached image: ${u.path}]`).join('\n');
      text = text ? `${text}\n\n${attachLines}` : attachLines;
    } catch (err) {
      app.addToast(
        'danger',
        'Failed to upload image',
        err instanceof Error ? err.message : String(err)
      );
      return;
    } finally {
      uploadingImages.value = false;
    }
  }

  suppressDraftWatch = true;
  promptText.value = '';
  suppressDraftWatch = false;
  pastedImages.value = [];
  flushDraftSync(s.key, '');
  void nextTick(() => autoResizeComposer());

  if (s.entityId) {
    const targetId = s.entityId;
    transcriptStablePolls.set(targetId, 0);
    const isWorking = isSessionActivelyWorking.value;
    const isGoalCmd = /^\s*\/goal(?:\s|$)/i.test(text);

    if (isWorking && !immediate && !isGoalCmd) {
      // Optimistically add directly into the docked Queue Tray above the composer (0ms feedback)
      const currentQueue = app.agentQueues[targetId] ?? [];
      app.setAgentQueue(targetId, [
        ...currentQueue,
        {
          id: `opt-q-${Date.now()}-${Math.random().toString(36).slice(2, 6)}`,
          agent_id: targetId,
          prompt: text,
          source: 'workspace',
          created_at: new Date().toISOString(),
        },
      ]);
      await app.promptAgent(targetId, { prompt: text, source: 'workspace' });
      void fetchLiveTranscript(targetId, false);
      setTimeout(() => {
        if (activeSession.value?.entityId === targetId && workMode.value === 'chat') {
          void fetchLiveTranscript(targetId, false);
        }
      }, 350);
    } else {
      const existingUsers = displayMessages.value.filter((m) => m.role === 'user').length;
      if (!localPendingPrompts[targetId]) {
        localPendingPrompts[targetId] = [];
      }
      localPendingPrompts[targetId].push({
        id: `local-q-${Date.now()}-${Math.random().toString(36).slice(2, 6)}`,
        text,
        createdAt: new Date().toISOString(),
        sentAt: Date.now(),
        baseUserCount: existingUsers,
      });
      scrollChatToBottom(true);

      await app.promptAgent(targetId, {
        prompt: text,
        source: 'workspace',
        metadata: immediate ? { immediate: 'true' } : undefined,
      });
      if (isGoalCmd) {
        void app.refreshAll(true);
      }
      void fetchLiveTranscript(targetId, true);
      setTimeout(() => {
        if (activeSession.value?.entityId === targetId && workMode.value === 'chat') {
          void fetchLiveTranscript(targetId, false);
        }
      }, 450);
    }
  } else if (s.clawtreeName) {
    await app.clawtreeSend({ to: s.clawtreeName, message: text });
  }
}

function projectTabStatus(projectId: string): ClawtreeStatus | null {
  const projAgents = app.agents.filter((a) => a.project_id === projectId);
  if (projAgents.length === 0) return null;
  if (projAgents.some((a) => a.status === 'needs_input' || a.status === 'error')) {
    return 'needs_input';
  }
  if (projAgents.some((a) => a.status === 'working' || a.status === 'provisioning')) {
    return 'working';
  }
  return 'idle';
}

function projectSessionCount(projectId: string): number {
  return app.agents.filter((a) => a.project_id === projectId).length;
}

const isSessionActivelyWorking = computed(() => {
  const s = activeSession.value;
  if (!s || s.status !== 'working') return false;
  if (feedItems.value.length === 0 && pendingPrompts.value.length === 0) return false;
  return true;
});

function statusDotClass(st: ClawtreeStatus, completed = false) {
  if (st === 'needs_input') return 'sdot--amber sdot--pulse';
  if (st === 'working') return 'sdot--blue sdot--working';
  if (st === 'waiting_on_subagents') return 'sdot--violet sdot--pulse';
  if (completed) return 'sdot--emerald sdot--completed';
  return 'sdot--idle';
}

function statusLabel(st: ClawtreeStatus, completed = false) {
  if (st === 'needs_input') return 'Needs input';
  if (st === 'working') return 'Working';
  if (st === 'waiting_on_subagents') return 'Waiting on subagents';
  if (completed) return 'Completed';
  return 'Ready';
}

function resourceKindTag(k: ProjectResourceKind): string {
  const s = formatKind(k);
  if (s === 'github_repo') return 'github';
  if (s === 'gitlab_repo') return 'gitlab';
  if (s === 'git_repo') return 'git';
  if (s === 'lock_ai_host') return 'host';
  if (s === 'lock_ai_sandbox') return 'sandbox';
  return s;
}

function isRepoResource(k: ProjectResourceKind): boolean {
  const s = formatKind(k);
  return s === 'github_repo' || s === 'gitlab_repo' || s === 'git_repo';
}

function cleanAgentOutput(raw: string): string {
  const lines = raw.split('\n').map((l) => l.trimEnd());
  const isRule = (s: string) => {
    const t = s.trim();
    return t.length > 0 && /^[─━═╌┄\-_╭╮╰╯│┃\s]+$/.test(t);
  };
  const isChrome = (s: string) => {
    const t = s.trim();
    if (!t || isRule(t)) return true;
    if (/^[❯>›$%]+$/.test(t)) return true;
    const low = t.toLowerCase();
    return (
      low.includes('shift+tab to cycle') ||
      low.includes('? for shortcuts') ||
      low.includes('esc to interrupt') ||
      low.includes('auto mode on') ||
      low.includes('accept edits on') ||
      low.includes('bypass permissions') ||
      (low.includes('· done ') && /^[✳✻✶*·]/.test(t))
    );
  };

  while (lines.length > 0 && isChrome(lines[lines.length - 1])) {
    lines.pop();
  }
  while (lines.length > 0 && (!lines[0].trim() || isRule(lines[0]))) {
    lines.shift();
  }

  const out: string[] = [];
  let prevBlank = false;
  for (const l of lines) {
    if (!l.trim()) {
      if (!prevBlank) out.push('');
      prevBlank = true;
    } else {
      prevBlank = false;
      out.push(l);
    }
  }
  if (out.length > 0) {
    out[0] = out[0].replace(/^\s*[●•]\s+/, '');
  }
  return out.join('\n').trim() || raw.trim();
}

function formatEventLine(ev: { event_type: string; payload: unknown }) {
  if (ev.payload && typeof ev.payload === 'object') {
    const p = ev.payload as Record<string, unknown>;
    if (ev.event_type === 'agent.output' && typeof p.output === 'string') {
      const dur =
        typeof p.duration_seconds === 'number' ? `${p.duration_seconds.toFixed(1)}s` : undefined;
      return {
        kind: p.ok === false ? 'error' : 'agent',
        text: cleanAgentOutput(p.output),
        meta: dur,
      };
    }
    if (typeof p.prompt === 'string') return { kind: 'user', text: p.prompt, meta: undefined };
    if (typeof p.message === 'string') return { kind: 'user', text: p.message, meta: undefined };
  }
  return { kind: 'sys', text: ev.event_type, meta: undefined };
}

function formatTime(iso: string) {
  try {
    return new Date(iso).toLocaleTimeString([], { hour: '2-digit', minute: '2-digit' });
  } catch {
    return '';
  }
}

const CLAUDE_MODEL_OPTIONS = [
  { value: '', label: 'Default' },
  { value: 'claude-sonnet-4-6', label: 'Sonnet 4.6' },
  { value: 'claude-opus-4-6', label: 'Opus 4.6' },
  { value: 'claude-haiku-4-5', label: 'Haiku 4.5' },
  { value: 'sonnet', label: 'Sonnet (latest)' },
  { value: 'opus', label: 'Opus (latest)' },
  { value: 'haiku', label: 'Haiku (latest)' },
];

const CLAUDE_EFFORT_OPTIONS = [
  { value: '', label: 'Default' },
  { value: 'low', label: 'Low' },
  { value: 'medium', label: 'Medium' },
  { value: 'high', label: 'High' },
  { value: 'max', label: 'Max' },
];

const AGY_MODEL_OPTIONS = [
  { value: '', label: 'Default' },
  { value: 'gemini-4-neon', label: 'Gemini 4 Neon' },
  { value: 'gemini-4-carbon', label: 'Gemini 4 Carbon' },
  { value: 'gemini-4-argon', label: 'Gemini 4 Argon' },
  { value: 'gemini-4-hydrogen', label: 'Gemini 4 Hydrogen' },
  { value: 'gemini-3.8-flash', label: 'Gemini 3.8 Flash' },
  { value: 'claude-opus-5-5', label: 'Claude Opus 5.5' },
  { value: 'claude-sonnet-5-5', label: 'Claude Sonnet 5.5' },
  { value: 'gemini-pro-orchestrator-neon', label: 'Orchestrator (Neon)' },
  { value: 'gemini-pro-orchestrator', label: 'Orchestrator (Carbon)' },
  { value: 'gpt-oss-120b-medium', label: 'GPT-OSS 120B' },
];

const AGY_EFFORT_OPTIONS = [
  { value: '', label: 'Default' },
  { value: 'low', label: 'Low' },
  { value: 'medium', label: 'Medium' },
  { value: 'high', label: 'High' },
  { value: 'xhigh', label: 'XHigh' },
  { value: 'max', label: 'Max' },
];

const SPAWN_MODEL_PREFS_KEY = 'ae_spawn_model_prefs_v1';
function loadSpawnModelPrefs(): {
  claude_model: string;
  claude_effort: string;
  agy_model: string;
  agy_effort: string;
} {
  try {
    const raw = localStorage.getItem(SPAWN_MODEL_PREFS_KEY);
    if (raw) {
      const p = JSON.parse(raw) as Record<string, string>;
      return {
        claude_model: p.claude_model ?? '',
        claude_effort: p.claude_effort ?? '',
        agy_model: p.agy_model ?? '',
        agy_effort: p.agy_effort ?? '',
      };
    }
  } catch {
    // ignore
  }
  return { claude_model: '', claude_effort: '', agy_model: '', agy_effort: '' };
}

const initialModelPrefs = loadSpawnModelPrefs();

// Spawn Session Modal (Execution Mode on top, Station + Options middle, Runtime + Start bottom)
const SPAWN_RUNTIME_PREF_KEY = 'ae_spawn_runtime_pref_v1';
function loadPreferredSpawnRuntime(): 'agy' | 'claude' | 'codex' | 'custom' {
  try {
    const v = localStorage.getItem(SPAWN_RUNTIME_PREF_KEY);
    if (v === 'agy' || v === 'claude' || v === 'codex' || v === 'custom') return v;
  } catch {
    // ignore
  }
  return 'claude';
}

const showSpawnOptions = ref(false);
const spawningRuntime = ref<string | null>(null);
const selectedSpawnRuntime = ref<'agy' | 'claude' | 'codex' | 'custom'>(loadPreferredSpawnRuntime());
const spawnForm = reactive({
  name: '',
  customRuntime: '',
  role: 'worker',
  integration_id: '',
  infra_id: '',
  target_key: 'local',
  sandbox_id: '',
  workspace_seed: '',
  initial_prompt: '',
  yolo: false,
  permission_mode: 'default' as 'default' | 'auto' | 'yolo',
  execution_target: 'native' as SessionExecutionTarget,
  execution_distro: '',
  claude_model: initialModelPrefs.claude_model,
  claude_effort: initialModelPrefs.claude_effort,
  agy_model: initialModelPrefs.agy_model,
  agy_effort: initialModelPrefs.agy_effort,
});

function setSpawnPermissionMode(mode: 'default' | 'auto' | 'yolo') {
  spawnForm.permission_mode = mode;
  spawnForm.yolo = mode === 'yolo';
}

watch(selectedSpawnRuntime, (rt) => {
  try {
    localStorage.setItem(SPAWN_RUNTIME_PREF_KEY, rt);
  } catch {
    // ignore
  }
});

watch(
  () => [
    spawnForm.claude_model,
    spawnForm.claude_effort,
    spawnForm.agy_model,
    spawnForm.agy_effort,
  ],
  ([cm, ce, am, ae]) => {
    try {
      localStorage.setItem(
        SPAWN_MODEL_PREFS_KEY,
        JSON.stringify({
          claude_model: cm,
          claude_effort: ce,
          agy_model: am,
          agy_effort: ae,
        })
      );
    } catch {
      // ignore
    }
  }
);

function resolveAgyModelArg(baseModel: string, effort: string): string | null {
  const m = baseModel.trim();
  if (!m) return null;
  // Orchestrator / already-qualified model IDs are passed directly
  if (
    m.startsWith('gemini-pro-orchestrator') ||
    m.endsWith('-low') ||
    m.endsWith('-medium') ||
    m.endsWith('-high') ||
    m.endsWith('-xhigh')
  ) {
    return m;
  }
  const hasXhigh = m === 'gemini-4-neon' || m === 'gemini-4-hydrogen';
  const eff = effort.trim().toLowerCase();
  if (eff === 'low' || eff === 'medium' || eff === 'high') {
    return `${m}-${eff}`;
  }
  if (eff === 'xhigh' || eff === 'max') {
    return `${m}-${hasXhigh ? 'xhigh' : 'high'}`;
  }
  return `${m}-medium`;
}

interface SpawnTargetOption {
  key: string;
  kind: 'local' | 'infra' | 'host';
  targetRole: 'local' | 'direct_machine' | 'vm_orchestrator';
  id: string;
  label: string;
  detail: string;
  isOffline: boolean;
  isDefault: boolean;
  allocationMode?: string;
}

const ORCHESTRATOR_PROVIDERS_OR_DRIVERS = new Set([
  'proxmox',
  'docker',
  'podman',
  'digitalocean',
  'digital_ocean',
  'cloud_vm',
  'kubernetes',
  'k8s',
  'firecracker',
  'qemu',
  'libvirt',
  'aws',
  'gcp',
  'hetzner',
]);

const spawnProjectVms = ref<ProjectVmTarget[]>([]);
const spawnInfraEnvs = ref<
  Array<{
    id: string;
    name: string;
    driver?: string;
    allocation_mode?: string;
    status?: string;
  }>
>([]);
const loadingSpawnInfraEnvs = ref(false);
const spawnInfraEnvsWarning = ref<string | null>(null);

function shortHostFromEndpoint(endpoint?: string | null): string {
  if (!endpoint) return '';
  try {
    const u = new URL(endpoint);
    return u.hostname || endpoint;
  } catch {
    return endpoint.replace(/^https?:\/\//, '').split('/')[0] || endpoint;
  }
}

const hostEnv = computed(() => app.hostEnvironments);

const crossBoundaryEnvAvailable = computed(() => {
  const env = hostEnv.value;
  if (!env) return false;
  if (env.daemon_os === 'wsl' && env.windows_interop_available) return true;
  if (env.daemon_os === 'windows' && env.wsl_available) return true;
  return false;
});

const windowsDetectedCliNames = computed(() => {
  const clis = hostEnv.value?.windows_clis ?? {};
  return (['claude', 'agy', 'codex'] as const)
    .filter((k) => Boolean(clis[k]))
    .map((k) => `${k}.exe`);
});

function spawnWindowsCliHint(rt: 'agy' | 'claude' | 'codex' | 'custom'): string | null {
  if (
    selectedSpawnTarget.value.kind !== 'local' ||
    spawnForm.execution_target !== 'windows' ||
    hostEnv.value?.daemon_os !== 'wsl'
  ) {
    return null;
  }
  if (rt === 'custom') return 'PowerShell';
  const found = hostEnv.value?.windows_clis?.[rt];
  return found ? `${rt}.exe` : 'PowerShell fallback';
}

function sessionEnvBadge(
  s: UnifiedSession
): { label: string; title: string; tone: 'win' | 'wsl' | 'vm' } | null {
  if (s.infraId && s.infraId !== 'local-pc') {
    const inf = app.managedInfras.find((m) => m.id === s.infraId);
    const name = (inf?.name || s.infraId).slice(0, 14);
    const envPart = s.environmentId || s.sandboxId;
    return {
      label: name,
      title: `Running on Machine ${inf?.name || s.infraId}${envPart ? ` · ${envPart}` : ''}`,
      tone: 'vm',
    };
  }
  if (
    s.hostId &&
    s.hostId !== 'local-default' &&
    s.hostId !== 'local-workspace' &&
    s.hostId !== 'local-pc' &&
    s.hostId !== 'windows-host'
  ) {
    const host = app.hosts.find((h) => h.id === s.hostId);
    const inf = app.managedInfras.find((m) => m.id === s.hostId);
    const name = (host?.name || inf?.name || s.hostId).slice(0, 14);
    return {
      label: name,
      title: `Running on VM / Host ${host?.name || inf?.name || s.hostId}${s.sandboxId ? ` · ${s.sandboxId}` : ''}`,
      tone: 'vm',
    };
  }
  if (s.executionTarget === 'windows') {
    return {
      label: 'WIN',
      title: 'Running in Windows Host environment',
      tone: 'win',
    };
  }
  if (s.executionTarget === 'wsl') {
    const d = s.executionDistro ? ` (${s.executionDistro})` : '';
    return {
      label: 'WSL',
      title: `Running in WSL Linux environment${d}`,
      tone: 'wsl',
    };
  }
  return null;
}

const activeProjectInfraBindings = computed(() => {
  const bindings = activeProject.value?.infra_bindings ?? [];
  return bindings.map((b) => {
    const inf = app.managedInfras.find((m) => m.id === b.infra_id);
    const mode = inf?.mode || 'host_node';
    const locallyOnline = Boolean(inf && app.isInfraReachableLocally(inf));
    const health = locallyOnline ? 'healthy' : inf?.health ?? 'unknown';
    const isOffline = Boolean(inf && !locallyOnline && mode !== 'local_hosted' && health === 'offline');
    return {
      infra_id: b.infra_id,
      label: b.label || inf?.name || b.infra_id,
      workspace_path: b.workspace_path || null,
      mode,
      health,
      isOffline,
    };
  });
});

const spawnTargetOptions = computed<SpawnTargetOption[]>(() => {
  const proj = activeProject.value;
  const bindingMap = new Map((proj?.infra_bindings ?? []).map((b) => [b.infra_id, b]));
  const seenInfraIds = new Set<string>();
  const out: SpawnTargetOption[] = [];

  // Android cannot run local agent CLIs (Claude/Codex/Gemini) locally — only include
  // the desktop daemon target on desktop, or on mobile when actively connected to a PC daemon
  // that isn't already represented in managedInfras (like Homelab Daemon).
  const serverUrlNormalized = settings.serverUrl.trim().replace(/\/+$/, '').toLowerCase();
  const serverMatchesManagedInfra = app.managedInfras.some(
    (m) =>
      m.mode !== 'local_hosted' &&
      m.id !== 'local-pc' &&
      (m.endpoint.trim().replace(/\/+$/, '').toLowerCase() === serverUrlNormalized ||
        (m.endpoints ?? []).some(
          (e) => e.url.trim().replace(/\/+$/, '').toLowerCase() === serverUrlNormalized
        ))
  );
  const hasDesktopDaemon =
    !isAndroidMobile.value ||
    (app.syncState === 'live_sse' &&
      Boolean(hostEnv.value?.daemon_os) &&
      !serverMatchesManagedInfra);

  if (hasDesktopDaemon) {
    const localDetail =
      hostEnv.value?.daemon_os === 'wsl'
        ? `WSL${hostEnv.value.current_wsl_distro ? ` · ${hostEnv.value.current_wsl_distro}` : ''}`
        : hostEnv.value?.daemon_os === 'windows'
          ? 'Windows'
          : isAndroidMobile.value
            ? 'Remote Daemon'
            : 'Local Daemon';
    out.push({
      key: 'local',
      kind: 'local',
      targetRole: 'local',
      id: 'local-pc',
      label: isAndroidMobile.value ? 'Host Daemon' : 'Local PC',
      detail: localDetail,
      isOffline: false,
      isDefault:
        !isAndroidMobile.value &&
        (!proj?.default_infra_id || proj.default_infra_id === 'local-pc'),
    });
  }

  for (const inf of app.managedInfras) {
    if (inf.mode === 'local_hosted' || inf.id === 'local-pc') continue;
    seenInfraIds.add(inf.id);
    const b = bindingMap.get(inf.id);
    const liveEp = app.infraLiveEndpoints[inf.id];
    const locallyOnline = app.isInfraReachableLocally(inf);
    const preferredEpUrl =
      liveEp?.online
        ? liveEp.url
        : isAndroidMobile.value
          ? inf.endpoints?.find((e) => e.kind === 'tailscale' || e.kind === 'netbird')?.url ?? inf.endpoint
          : inf.endpoint;
    const hostHint = shortHostFromEndpoint(preferredEpUrl);
    const healthLabel = liveEp?.online
      ? `${liveEp.kind} · ${liveEp.latencyMs}ms`
      : locallyOnline
        ? 'connected'
        : inf.health === 'offline'
          ? 'offline'
          : inf.health || 'online';
    const isVmOrchestrator = Boolean(
      (inf.allocation_mode && inf.allocation_mode !== 'shared_host') ||
      (inf.drivers ?? []).some((d) =>
        ORCHESTRATOR_PROVIDERS_OR_DRIVERS.has(d.trim().toLowerCase())
      )
    );
    out.push({
      key: `infra:${inf.id}`,
      kind: 'infra',
      targetRole: isVmOrchestrator ? 'vm_orchestrator' : 'direct_machine',
      id: inf.id,
      label: b?.label || inf.name || inf.id,
      detail: hostHint ? `${hostHint} · ${healthLabel}` : healthLabel,
      isOffline: !locallyOnline && inf.health === 'offline',
      isDefault: proj?.default_infra_id === inf.id,
      allocationMode: inf.allocation_mode,
    });
  }

  // Include any project-bound infra IDs not yet in managedInfras
  for (const b of proj?.infra_bindings ?? []) {
    if (b.infra_id === 'local-pc' || seenInfraIds.has(b.infra_id)) continue;
    seenInfraIds.add(b.infra_id);
    out.push({
      key: `infra:${b.infra_id}`,
      kind: 'infra',
      targetRole: 'direct_machine',
      id: b.infra_id,
      label: b.label || b.infra_id,
      detail: 'bound machine',
      isOffline: false,
      isDefault: proj?.default_infra_id === b.infra_id,
    });
  }

  // Include registered non-local compute Hosts / VMs (Proxmox, Docker, SSH, AWS, GCP, etc.)
  const skipHostIds = new Set(['local-default', 'local-workspace', 'local-pc', 'windows-host']);
  const seenHostIds = new Set<string>(seenInfraIds);
  for (const vm of spawnProjectVms.value) {
    if (skipHostIds.has(vm.host_id) || seenHostIds.has(vm.host_id)) continue;
    seenHostIds.add(vm.host_id);
    const prov = String(vm.provider);
    const isOrch = ORCHESTRATOR_PROVIDERS_OR_DRIVERS.has(prov.trim().toLowerCase());
    out.push({
      key: `host:${vm.host_id}`,
      kind: 'host',
      targetRole: isOrch ? 'vm_orchestrator' : 'direct_machine',
      id: vm.host_id,
      label: vm.name,
      detail: vm.ssh_target ? `${prov} · ${vm.ssh_target}` : prov,
      isOffline: false,
      isDefault: proj?.default_host_id === vm.host_id,
    });
  }
  for (const h of app.hosts) {
    if (skipHostIds.has(h.id) || seenHostIds.has(h.id)) continue;
    seenHostIds.add(h.id);
    const prov = String(h.provider);
    const isOrch =
      ORCHESTRATOR_PROVIDERS_OR_DRIVERS.has(prov.trim().toLowerCase()) ||
      ORCHESTRATOR_PROVIDERS_OR_DRIVERS.has(String(h.default_driver || '').trim().toLowerCase());
    out.push({
      key: `host:${h.id}`,
      kind: 'host',
      targetRole: isOrch ? 'vm_orchestrator' : 'direct_machine',
      id: h.id,
      label: h.name,
      detail: `${prov} · ${h.default_driver}`,
      isOffline: false,
      isDefault: proj?.default_host_id === h.id,
    });
  }

  // On Android, if no target is marked default yet, mark the first remote Infra/Host as default
  if (isAndroidMobile.value && out.length > 0 && !out.some((o) => o.isDefault)) {
    const firstOnline = out.find((o) => !o.isOffline) ?? out[0];
    firstOnline.isDefault = true;
  }

  if (out.length === 0) {
    out.push({
      key: 'none',
      kind: 'infra',
      targetRole: 'direct_machine',
      id: '',
      label: 'No Machine Host',
      detail: 'Add a Machine in Settings → Machines',
      isOffline: true,
      isDefault: true,
    });
  }

  return out;
});

const spawnDirectTargets = computed(() =>
  spawnTargetOptions.value.filter((t) => t.targetRole !== 'vm_orchestrator')
);

const spawnOrchestratorTargets = computed(() =>
  spawnTargetOptions.value.filter((t) => t.targetRole === 'vm_orchestrator')
);

const selectedSpawnTarget = computed<SpawnTargetOption>(() => {
  return (
    spawnTargetOptions.value.find((t) => t.key === spawnForm.target_key) ??
    spawnTargetOptions.value[0]
  );
});

const selectedSpawnTargetRoleMeta = computed(() => {
  const role = selectedSpawnTarget.value.targetRole;
  if (role === 'vm_orchestrator') {
    return {
      badge: 'VM Orchestrator',
      tone: 'amber' as const,
      summary: 'Negotiates & boots an isolated VM / sandbox',
    };
  }
  if (role === 'local') {
    return {
      badge: 'Direct Host',
      tone: 'cyan' as const,
      summary: 'Runs directly on this machine OS',
    };
  }
  return {
    badge: 'Direct Machine',
    tone: 'cyan' as const,
    summary: 'Static OS host · runs directly on shared filesystem',
  };
});

const spawnSubVmOptions = computed<Array<{ id: string; label: string }>>(() => {
  const target = selectedSpawnTarget.value;
  if (target.kind === 'local') return [];

  const out: Array<{ id: string; label: string }> = [];
  const seen = new Set<string>();

  if (target.kind === 'infra') {
    for (const env of spawnInfraEnvs.value) {
      if (!env.id || seen.has(env.id)) continue;
      seen.add(env.id);
      const parts = [env.name || env.id];
      if (env.driver) parts.push(env.driver);
      if (env.status) parts.push(env.status);
      out.push({ id: env.id, label: parts.join(' · ') });
    }
  }

  // Also include any discovered sandbox IDs on this VM/host from project VMs or existing agents
  const vmMatch = spawnProjectVms.value.find((v) => v.host_id === target.id);
  for (const sb of vmMatch?.sandbox_ids ?? []) {
    if (!sb || sb === 'host-default' || seen.has(sb)) continue;
    seen.add(sb);
    out.push({ id: sb, label: sb });
  }
  for (const a of app.agents) {
    const matchesTarget =
      (target.kind === 'infra' && a.infra_id === target.id) ||
      (target.kind === 'host' && a.host_id === target.id);
    const sb = a.environment_id || a.sandbox_id;
    if (matchesTarget && sb && sb !== 'host-default' && !seen.has(sb)) {
      seen.add(sb);
      out.push({ id: sb, label: `${sb} (${a.name || a.entity_id})` });
    }
  }

  return out;
});

async function loadSpawnInfraEnvs(infraId: string) {
  if (!infraId || infraId === 'local-pc') {
    spawnInfraEnvs.value = [];
    spawnInfraEnvsWarning.value = null;
    return;
  }
  loadingSpawnInfraEnvs.value = true;
  spawnInfraEnvsWarning.value = null;
  try {
    const res = await app.listInfraEnvironments(infraId);
    // Ignore stale response if user already switched targets
    if (selectedSpawnTarget.value.kind !== 'infra' || selectedSpawnTarget.value.id !== infraId) {
      return;
    }
    spawnInfraEnvs.value = res.environments ?? [];
    spawnInfraEnvsWarning.value = res.warning ?? null;
  } catch (err) {
    if (selectedSpawnTarget.value.kind === 'infra' && selectedSpawnTarget.value.id === infraId) {
      spawnInfraEnvs.value = [];
      spawnInfraEnvsWarning.value = err instanceof Error ? err.message : String(err);
    }
  } finally {
    loadingSpawnInfraEnvs.value = false;
  }
}

const spawnSeedManuallyEdited = ref(false);

function isLocalPcPath(p?: string | null): boolean {
  const s = (p ?? '').trim();
  if (!s) return false;
  return s.startsWith('/mnt/') || /^[a-zA-Z]:[\\/]/.test(s);
}

function isRemoteRepoUrl(p?: string | null): boolean {
  const s = (p ?? '').trim();
  return (
    s.startsWith('http://') ||
    s.startsWith('https://') ||
    s.startsWith('ssh://') ||
    s.startsWith('git@')
  );
}

const activeProjectRemoteRepoUrl = computed<string>(() => {
  const proj = activeProject.value;
  if (!proj) return '';
  const metaUrl = proj.metadata?.git_remote_url?.trim();
  if (metaUrl && isRemoteRepoUrl(metaUrl)) return metaUrl;
  const repoRes = projectResources.value.find(
    (r) => isRepoResource(r.kind) && isRemoteRepoUrl(r.target)
  );
  return repoRes?.target?.trim() ?? '';
});

function resolveDefaultWorkspaceSeedForTarget(
  target: SpawnTargetOption,
  seedOverride?: string
): string {
  const proj = activeProject.value;
  const trimmedOverride = (seedOverride ?? '').trim();
  if (target.kind === 'local') {
    if (trimmedOverride) return trimmedOverride;
    const firstRepo = projectResources.value.find((r) => isRepoResource(r.kind));
    return proj?.workspace_seed?.trim() || firstRepo?.target?.trim() || '';
  }

  // Remote VM / Infra target: NEVER default to a local-PC-only path (e.g. /mnt/m/... or M:\...)
  if (trimmedOverride && !isLocalPcPath(trimmedOverride)) {
    return trimmedOverride;
  }
  if (target.kind === 'infra') {
    const bindingPath = proj?.infra_bindings
      ?.find((b) => b.infra_id === target.id)
      ?.workspace_path?.trim();
    if (bindingPath) return bindingPath;
  }
  if (activeProjectRemoteRepoUrl.value) {
    return activeProjectRemoteRepoUrl.value;
  }
  const projSeed = proj?.workspace_seed?.trim() ?? '';
  if (projSeed && isRemoteRepoUrl(projSeed)) {
    return projSeed;
  }
  return '';
}

const spawnSeedLooksLocalOnRemote = computed(() => {
  if (selectedSpawnTarget.value.kind === 'local') return false;
  return isLocalPcPath(spawnForm.workspace_seed);
});

const spawnSeedShortLabel = computed(() => {
  const s = spawnForm.workspace_seed.trim();
  if (!s) return '';
  if (isRemoteRepoUrl(s)) {
    return s.replace(/^https?:\/\/[^/]+\//, '').replace(/^git@[^:]+:/, '');
  }
  const parts = s.replace(/\\/g, '/').split('/').filter(Boolean);
  return parts.length > 2 ? `…/${parts.slice(-2).join('/')}` : s;
});

watch(
  () => spawnForm.target_key,
  (nextKey) => {
    spawnForm.sandbox_id = '';
    if (nextKey.startsWith('infra:')) {
      const infraId = nextKey.slice('infra:'.length);
      spawnForm.infra_id = infraId;
      void loadSpawnInfraEnvs(infraId);
    } else {
      spawnForm.infra_id = '';
      spawnInfraEnvs.value = [];
      spawnInfraEnvsWarning.value = null;
    }

    const nextTarget =
      spawnTargetOptions.value.find((t) => t.key === nextKey) ?? spawnTargetOptions.value[0];
    if (
      !spawnSeedManuallyEdited.value ||
      (nextTarget.kind !== 'local' && isLocalPcPath(spawnForm.workspace_seed))
    ) {
      spawnForm.workspace_seed = resolveDefaultWorkspaceSeedForTarget(nextTarget);
      spawnSeedManuallyEdited.value = false;
    }
  }
);

const activeSessionOfflineInfra = computed(() => {
  const entityId = activeSession.value?.entityId;
  if (!entityId) return null;
  const agent = app.agents.find((a) => a.entity_id === entityId);
  if (!agent?.infra_id) return null;
  const inf = app.managedInfras.find((m) => m.id === agent.infra_id);
  if (
    inf &&
    inf.mode !== 'local_hosted' &&
    inf.health === 'offline' &&
    !app.isInfraReachableLocally(inf)
  ) {
    return inf;
  }
  return null;
});

const healthyFallbackInfra = computed(() => {
  return activeProjectInfraBindings.value.find((b) => !b.isOffline) ?? null;
});

const selectedSpawnInfraOffline = computed(() => {
  const t = selectedSpawnTarget.value;
  if (t.kind !== 'infra' || !t.isOffline) return null;
  return { infra_id: t.id, label: t.label };
});

const probingOfflineInfra = ref(false);
async function retryOfflineInfraProbe(infraId: string) {
  if (probingOfflineInfra.value) return;
  probingOfflineInfra.value = true;
  try {
    await app.probeManagedInfra(infraId);
    if (selectedSpawnTarget.value.kind === 'infra' && selectedSpawnTarget.value.id === infraId) {
      void loadSpawnInfraEnvs(infraId);
    }
  } finally {
    probingOfflineInfra.value = false;
  }
}

function openSpawnModalOnInfra(infraId: string) {
  openSpawnModal();
  if (infraId && infraId !== 'local-pc') {
    spawnForm.target_key = `infra:${infraId}`;
    spawnForm.infra_id = infraId;
  } else {
    spawnForm.target_key = 'local';
    spawnForm.infra_id = '';
  }
}

const SPAWN_AGENT_OPTIONS: Array<{
  id: 'agy' | 'claude' | 'codex' | 'custom';
  title: string;
  accent: 'blue' | 'amber' | 'emerald' | 'muted';
}> = [
  { id: 'agy', title: 'Gemini AGY', accent: 'blue' },
  { id: 'claude', title: 'Claude Code', accent: 'amber' },
  { id: 'codex', title: 'Codex', accent: 'emerald' },
  { id: 'custom', title: 'Custom Shell', accent: 'muted' },
];

function integrationsForRuntime(rt: 'agy' | 'claude' | 'codex' | 'custom') {
  return app.connectedIntegrations.filter((i) => {
    const p = formatKind(i.provider);
    if (rt === 'claude') return p === 'anthropic' || i.supported_runtimes.includes('claude');
    if (rt === 'agy') return p === 'gemini' || i.supported_runtimes.includes('agy');
    if (rt === 'codex') return p === 'openai' || i.supported_runtimes.includes('codex');
    return true;
  });
}

const allAiConnectedIntegrations = computed(() =>
  app.connectedIntegrations.filter((i) => {
    const p = formatKind(i.provider);
    return p === 'anthropic' || p === 'gemini' || p === 'openai' || i.supported_runtimes.length > 0;
  })
);

function nextDefaultSessionName(): string {
  const baseRaw = activeProject.value?.name?.trim() || 'session';
  const slug = baseRaw
    .toLowerCase()
    .replace(/[^a-z0-9]+/g, '-')
    .replace(/^-+|-+$/g, '')
    .slice(0, 20) || 'session';
  const count = sessions.value.length + 1;
  return `${slug}-${count}`;
}

function openSpawnModal(seedOverride?: string) {
  spawnForm.name = nextDefaultSessionName();
  spawnForm.role = 'worker';
  spawnForm.integration_id = '';
  spawnForm.sandbox_id = '';
  spawnSeedManuallyEdited.value = false;

  const preferredDefault = activeProject.value?.default_infra_id ?? '';
  const preferredHost = activeProject.value?.default_host_id ?? '';
  const defaultBinding = activeProjectInfraBindings.value.find((b) => b.infra_id === preferredDefault);
  const firstHealthyBinding = activeProjectInfraBindings.value.find((b) => !b.isOffline);
  const linkedResourceInfra = activeProject.value?.resources
    ?.filter((r) => r.kind === 'lock_ai_host')
    .map((r) =>
      app.managedInfras.find(
        (m) => m.id === r.target || m.name.toLowerCase() === r.target.toLowerCase()
      )
    )
    .find((m) => Boolean(m && m.mode !== 'local_hosted' && m.health !== 'offline'));
  const firstRemoteInfra = app.managedInfras.find(
    (m) => m.mode !== 'local_hosted' && m.id !== 'local-pc' && m.health !== 'offline'
  ) ?? app.managedInfras.find((m) => m.mode !== 'local_hosted' && m.id !== 'local-pc');

  const defaultInfraId =
    (defaultBinding && !defaultBinding.isOffline ? defaultBinding.infra_id : null) ??
    firstHealthyBinding?.infra_id ??
    (preferredDefault && preferredDefault !== 'local-pc' ? preferredDefault : null) ??
    (isAndroidMobile.value ? linkedResourceInfra?.id ?? firstRemoteInfra?.id ?? null : null) ??
    '';

  if (defaultInfraId && defaultInfraId !== 'local-pc') {
    spawnForm.target_key = `infra:${defaultInfraId}`;
    spawnForm.infra_id = defaultInfraId;
    void loadSpawnInfraEnvs(defaultInfraId);
  } else if (
    preferredHost &&
    !['local-default', 'local-workspace', 'local-pc', 'windows-host'].includes(preferredHost)
  ) {
    spawnForm.target_key = `host:${preferredHost}`;
    spawnForm.infra_id = '';
  } else if (isAndroidMobile.value) {
    const fallbackOpt = spawnTargetOptions.value[0];
    spawnForm.target_key = fallbackOpt?.key ?? 'none';
    spawnForm.infra_id = fallbackOpt?.kind === 'infra' ? fallbackOpt.id : '';
    if (fallbackOpt?.kind === 'infra' && fallbackOpt.id) {
      void loadSpawnInfraEnvs(fallbackOpt.id);
    }
  } else {
    spawnForm.target_key = 'local';
    spawnForm.infra_id = '';
  }

  const initialTarget =
    spawnTargetOptions.value.find((t) => t.key === spawnForm.target_key) ??
    spawnTargetOptions.value[0];
  spawnForm.workspace_seed = resolveDefaultWorkspaceSeedForTarget(initialTarget, seedOverride);

  spawnForm.initial_prompt = '';
  spawnForm.customRuntime = '';
  spawnForm.yolo = false;
  spawnForm.permission_mode = 'default';
  spawnForm.execution_target = 'native';
  spawnForm.execution_distro = hostEnv.value?.wsl_distros?.[0] ?? '';
  if (!hostEnv.value) {
    void app.refreshHostEnvironments();
  }
  if (activeProject.value?.id) {
    const pid = activeProject.value.id;
    void app
      .listProjectVms(pid)
      .then((list) => {
        if (activeProject.value?.id === pid) {
          spawnProjectVms.value = list;
        }
      })
      .catch(() => {});
  } else {
    spawnProjectVms.value = [];
  }
  showSpawnOptions.value = false;
  spawningRuntime.value = null;
  showSpawnModal.value = true;
}

async function spawnWithRuntime(rt: 'agy' | 'claude' | 'codex' | 'custom') {
  if (spawningRuntime.value) return;
  spawningRuntime.value = rt;
  try {
    const runtime: AgentRuntime =
      rt === 'custom'
        ? { custom: spawnForm.customRuntime.trim() || 'shell' }
        : rt;

    const chosenName = spawnForm.name.trim() || `${rt}-${sessions.value.length + 1}`;
    // Only apply an explicit account override if it's compatible with the chosen agent runtime
    const compatIds = new Set(integrationsForRuntime(rt).map((i) => i.id));
    const chosenIntegration =
      spawnForm.integration_id && compatIds.has(spawnForm.integration_id)
        ? spawnForm.integration_id
        : null;

    const prevIds = new Set(app.agents.map((a) => a.entity_id));
    const target = selectedSpawnTarget.value;
    if (target.key === 'none' || (isAndroidMobile.value && target.kind === 'infra' && !target.id)) {
      app.addToast(
        'warning',
        'No Machine configured',
        'Add a homelab or remote Machine in Settings → Machines to run coding agents from Android.'
      );
      return;
    }

    const chosenInfraId = target.kind === 'infra' ? target.id : 'local-pc';
    const chosenHostId =
      target.kind === 'host'
        ? target.id
        : target.kind === 'infra'
          ? target.id
          : null;
    const chosenSandboxId =
      target.kind === 'local' ? null : spawnForm.sandbox_id.trim() || null;

    const bindingWorkspace =
      target.kind === 'infra'
        ? activeProject.value?.infra_bindings?.find((b) => b.infra_id === target.id)
            ?.workspace_path ?? null
        : null;

    const rawSeed = spawnForm.workspace_seed.trim();
    const resolvedSeed =
      target.kind === 'local'
        ? rawSeed || null
        : (rawSeed && !isLocalPcPath(rawSeed) ? rawSeed : null) ||
          bindingWorkspace ||
          activeProjectRemoteRepoUrl.value ||
          null;

    const chosenModel =
      rt === 'claude'
        ? spawnForm.claude_model.trim() || null
        : rt === 'agy'
          ? resolveAgyModelArg(spawnForm.agy_model, spawnForm.agy_effort)
          : null;
    const chosenEffort =
      rt === 'claude'
        ? spawnForm.claude_effort.trim() || null
        : rt === 'agy'
          ? spawnForm.agy_effort.trim() || null
          : null;

    const spawnPayload = {
      name: chosenName,
      runtime,
      role: spawnForm.role.trim() || 'worker',
      host_id: chosenHostId,
      sandbox_id: chosenSandboxId,
      project_id: activeProject.value?.id ?? null,
      integration_id: chosenIntegration,
      infra_id: chosenInfraId,
      workspace_seed: resolvedSeed,
      initial_prompt: spawnForm.initial_prompt.trim() || null,
      yolo: spawnForm.permission_mode === 'yolo',
      permission_mode: spawnForm.permission_mode,
      execution_target: target.kind === 'local' ? spawnForm.execution_target : 'native',
      execution_distro:
        target.kind === 'local' && spawnForm.execution_target === 'wsl'
          ? spawnForm.execution_distro.trim() || null
          : null,
      model: chosenModel,
      effort: chosenEffort,
    };
    await app.spawnAgent(spawnPayload as Parameters<typeof app.spawnAgent>[0]);

    showSpawnModal.value = false;
    spawnForm.name = '';
    spawnForm.initial_prompt = '';
    spawnForm.yolo = false;
    spawnForm.permission_mode = 'default';

    // Auto-select the newly spawned session once refreshed
    setTimeout(async () => {
      await app.refreshAll(true);
      const newest = app.agents.find((a) => !prevIds.has(a.entity_id));
      if (newest) {
        selectedKey.value = `agent:${newest.entity_id}`;
      }
    }, 320);
  } finally {
    spawningRuntime.value = null;
  }
}

// Create Project Modal (with optional Git hookup: Clone / New Remote / Local Init)
const projectForm = reactive({
  name: '',
  description: '',
});
const projectGitForm = ref<ProjectGitFormState>(createDefaultGitFormState('none'));
const creatingProject = ref(false);
const createProjectError = ref<string | null>(null);

async function submitProject() {
  if (!projectForm.name.trim() || creatingProject.value) return;
  creatingProject.value = true;
  createProjectError.value = null;
  try {
    const git = buildProjectGitSetup(projectGitForm.value);
    await app.createProject({
      name: projectForm.name.trim(),
      description: projectForm.description.trim(),
      workspace_seed: null,
      resources: [],
      git,
    });
    projectForm.name = '';
    projectForm.description = '';
    projectGitForm.value = createDefaultGitFormState('none');
    showProjectModal.value = false;
    await refreshProjectGitStatus();
  } catch (err) {
    createProjectError.value = err instanceof Error ? err.message : String(err);
  } finally {
    creatingProject.value = false;
  }
}

// Active Project Git Status & Quick Actions (Fetch / Pull / Push / Hook up Git)
const projectGitStatus = ref<GitStatusResponse | null>(null);
const gitBusyAction = ref<'status' | 'fetch' | 'pull' | 'push' | 'init' | null>(null);
const showHookGitModal = ref(false);
const hookGitForm = ref<ProjectGitFormState>(createDefaultGitFormState('clone'));
const hookGitError = ref<string | null>(null);

async function refreshProjectGitStatus() {
  const pid = activeProject.value?.id;
  if (!pid || pid.startsWith('offline_') || app.syncState === 'offline') {
    projectGitStatus.value = null;
    return;
  }
  try {
    projectGitStatus.value = await app.projectGitStatus(pid);
  } catch {
    projectGitStatus.value = null;
  }
}

watch(
  () => [activeProject.value?.id, activeProject.value?.workspace_seed],
  () => {
    void refreshProjectGitStatus();
  },
  { immediate: true }
);

async function runProjectGitAction(action: 'fetch' | 'pull' | 'push') {
  const pid = activeProject.value?.id;
  if (!pid || gitBusyAction.value) return;
  gitBusyAction.value = action;
  try {
    if (action === 'fetch') await app.projectGitFetch(pid);
    else if (action === 'pull') await app.projectGitPull(pid);
    else await app.projectGitPush(pid);
    await refreshProjectGitStatus();
  } catch (err) {
    app.addToast(
      'danger',
      `Git ${action} failed`,
      err instanceof Error ? err.message : String(err)
    );
  } finally {
    gitBusyAction.value = null;
  }
}

function openHookGitModal() {
  hookGitForm.value = createDefaultGitFormState('clone');
  hookGitError.value = null;
  showHookGitModal.value = true;
}

async function submitHookGit() {
  const pid = activeProject.value?.id;
  const setup = buildProjectGitSetup(hookGitForm.value);
  if (!pid || !setup || gitBusyAction.value) return;
  gitBusyAction.value = 'init';
  hookGitError.value = null;
  try {
    await app.projectGitInit(pid, setup);
    showHookGitModal.value = false;
    await refreshProjectGitStatus();
  } catch (err) {
    hookGitError.value = err instanceof Error ? err.message : String(err);
  } finally {
    gitBusyAction.value = null;
  }
}

// Link Resource Modal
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

async function submitLinkResource() {
  if (!activeProject.value || !resourceForm.target.trim()) return;
  const target = resourceForm.target.trim();
  const label =
    resourceForm.label.trim() ||
    target
      .replace(/^https?:\/\/(github|gitlab)\.com\//, '')
      .replace(/\.git$/, '');
  await app.linkProjectResource(activeProject.value.id, {
    kind: resourceForm.kind,
    label,
    target,
  });
  resourceForm.label = '';
  resourceForm.target = '';
  showResourceModal.value = false;
}

async function unlinkResource(res: ProjectResource) {
  if (!activeProject.value) return;
  await app.unlinkProjectResource(activeProject.value.id, res.id);
  inspectingResource.value = null;
}

// Per-session account switcher for the active session
const switchingAccount = ref(false);

const activeSessionCompatibleAccounts = computed(() => {
  const s = activeSession.value;
  if (!s?.entityId) return [];
  const rt = s.runtime;
  return app.connectedIntegrations.filter((i) => {
    const p = formatKind(i.provider);
    if (rt === 'claude') return p === 'anthropic' || i.supported_runtimes.includes('claude');
    if (rt === 'agy') return p === 'gemini' || i.supported_runtimes.includes('agy');
    if (rt === 'codex') return p === 'openai' || i.supported_runtimes.includes('codex');
    return i.supported_runtimes.some((r) => formatKind(r) === rt);
  });
});

async function handleActiveSessionAccountChange(nextId: string) {
  const s = activeSession.value;
  if (!s?.entityId) return;
  switchingAccount.value = true;
  try {
    await app.setAgentIntegration(s.entityId, nextId || null);
  } catch (err) {
    app.addToast('danger', 'Failed to switch account', String(err));
  } finally {
    switchingAccount.value = false;
  }
}

// --- VS Code & Branch-Approval Code Review Pipeline controls inside Session Stage ---
const togglingPipelineMode = ref(false);
const submittingSessionReview = ref(false);
const quickApprovingReviewId = ref<string | null>(null);

const activeProjectPipelineMode = computed<'direct' | 'branch_approval'>(() =>
  app.projectPipelineMode(activeProject.value?.id)
);

const activeSessionPendingReviews = computed(() => {
  const pid = activeProject.value?.id;
  const aid = activeSession.value?.entityId;
  return app.approvals
    .filter((a) => a.status === 'pending' && a.kind === 'code_review')
    .filter((a) => {
      if (aid && a.requester_entity_id === aid) return true;
      if (pid && a.project_id === pid) return true;
      return false;
    })
    .sort((a, b) => {
      const aOwn = aid && a.requester_entity_id === aid ? 1 : 0;
      const bOwn = aid && b.requester_entity_id === aid ? 1 : 0;
      if (aOwn !== bOwn) return bOwn - aOwn;
      return b.created_at.localeCompare(a.created_at);
    });
});

function sessionPendingReviewCount(entityId?: string): number {
  if (!entityId) return 0;
  return app.approvals.filter(
    (a) => a.status === 'pending' && a.kind === 'code_review' && a.requester_entity_id === entityId
  ).length;
}

function reviewPreview(item: { preview: unknown }) {
  if (item.preview && typeof item.preview === 'object' && !Array.isArray(item.preview)) {
    return item.preview as Record<string, unknown>;
  }
  return {} as Record<string, unknown>;
}

async function toggleProjectPipelineMode() {
  const pid = activeProject.value?.id;
  if (!pid || togglingPipelineMode.value) return;
  togglingPipelineMode.value = true;
  try {
    const next = activeProjectPipelineMode.value === 'branch_approval' ? 'direct' : 'branch_approval';
    await app.setProjectPipelineMode(pid, next);
  } catch (err) {
    app.addToast('danger', 'Failed to toggle pipeline mode', String(err));
  } finally {
    togglingPipelineMode.value = false;
  }
}

async function handleOpenProjectVsCode(ev?: MouseEvent) {
  if (ev?.shiftKey) {
    void router.push({ path: '/code', query: { tab: 'vscode' } });
    return;
  }
  try {
    await app.openInVsCode({
      project_id: activeProject.value?.id,
      mode: 'desktop',
    });
  } catch (err) {
    app.addToast('warning', 'VS Code launch failed', String(err));
  }
}

async function handleSessionSubmitReview() {
  const pid = activeProject.value?.id;
  if (!pid || submittingSessionReview.value) return;
  submittingSessionReview.value = true;
  try {
    const s = activeSession.value;
    const res = await app.submitCodeReview({
      project_id: pid,
      agent_id: s?.entityId,
      agent_name: s?.label,
      title: s ? `Changes from ${s.label}` : undefined,
    });
    if (res.approval) {
      void router.push({ path: '/code', query: { review: res.approval.id } });
    }
  } catch (err) {
    app.addToast('warning', 'Could not submit code review', String(err));
  } finally {
    submittingSessionReview.value = false;
  }
}

async function quickApproveSessionReview(approvalId: string) {
  if (quickApprovingReviewId.value) return;
  quickApprovingReviewId.value = approvalId;
  try {
    await app.decideApproval(approvalId, { approve: true });
    await app.refreshAll(true);
  } finally {
    quickApprovingReviewId.value = null;
  }
}
</script>

<template>
  <div class="work-root">
    <div class="work-canvas" :class="{ 'work-canvas--rail-hidden': !railOpen }">
      <!-- Tap-outside backdrop for mobile slide-over session rail -->
      <div
        v-if="railOpen"
        class="mobile-rail-scrim"
        aria-hidden="true"
        @click="railOpen = false"
      />
      <!-- Collapsible Project-Scoped Sidebar (Sessions & Usage) -->
      <aside v-if="railOpen" class="session-rail" aria-label="Project Workspace">

      <!-- Rail Sections Scoped Strictly to the Selected Project -->
      <div class="rail-scroll">
        <!-- 1. Project Sessions (lock-ai + Clawtree) -->
        <div class="rail-section">
          <div class="rail-section__head">
            <span class="rail-heading">Sessions</span>
            <div style="display: flex; align-items: center; gap: 3px">
              <button
                v-if="activeProject && !projectOrchestrator"
                type="button"
                class="orch-spawn-pill"
                :disabled="spawningOrchestrator"
                title="Spawn Project Orchestrator — routes prompts directly into project sessions like Clawtree"
                @click="handleSpawnOrchestrator"
              >
                <svg viewBox="0 0 16 16" width="11" height="11" fill="none" aria-hidden="true">
                  <circle cx="8" cy="3.5" r="1.8" stroke="currentColor" stroke-width="1.35" />
                  <circle cx="3.5" cy="12" r="1.8" stroke="currentColor" stroke-width="1.35" />
                  <circle cx="12.5" cy="12" r="1.8" stroke="currentColor" stroke-width="1.35" />
                  <path d="M7.2 5.1 4.4 10.4M8.8 5.1l2.8 5.3" stroke="currentColor" stroke-width="1.2" stroke-linecap="round" />
                </svg>
                <span>{{ spawningOrchestrator ? 'Spawning…' : 'Orchestrator' }}</span>
              </button>
              <button
                type="button"
                class="rail-mini-btn"
                title="New session in this project"
                @click="openSpawnModal()"
              >
                +
              </button>
            </div>
          </div>

          <div v-if="sessions.length === 0" class="rail-muted">
            {{ isWorkspaceHydrating ? 'Loading sessions…' : 'No sessions yet' }}
          </div>

          <div v-else class="session-list">
            <button
              v-for="s in sessions"
              :key="s.key"
              type="button"
              class="session-row"
              :class="{
                'session-row--active': selectedKey === s.key,
                'session-row--completed': isCompleted(s),
                'session-row--orchestrator': app.isOrchestratorRole(s.role),
              }"
              :title="`${s.label}${app.isOrchestratorRole(s.role) ? ' (Project Orchestrator)' : ''} — ${statusLabel(s.status, isCompleted(s))}`"
              @click="selectSession(s.key)"
              @contextmenu.prevent="openSessionContextMenu($event, s)"
            >
              <div class="session-row__top">
                <span class="sdot" :class="statusDotClass(s.status, isCompleted(s))" />
                <span class="session-row__name">{{ s.label }}</span>
                <span
                  v-if="app.isOrchestratorRole(s.role)"
                  class="orch-badge mono"
                  title="Project Orchestrator"
                >
                  orch
                </span>
                <span
                  v-else-if="s.entityId && s.entityId === projectDefaultSessionId"
                  class="default-target-badge mono"
                  title="Default quick-send session"
                >
                  def
                </span>
                <span
                  v-if="sessionEnvBadge(s)"
                  class="env-badge mono"
                  :class="`env-badge--${sessionEnvBadge(s)?.tone}`"
                  :title="sessionEnvBadge(s)?.title"
                >
                  {{ sessionEnvBadge(s)?.label }}
                </span>
                <span
                  v-if="sessionPendingReviewCount(s.entityId) > 0"
                  class="review-pill-mini mono"
                  :title="`${sessionPendingReviewCount(s.entityId)} pending code review(s)`"
                >
                  PR {{ sessionPendingReviewCount(s.entityId) }}
                </span>
                <span
                  class="session-row__state mono"
                  :class="isCompleted(s) ? 'state-text--completed' : `state-text--${s.status}`"
                >
                  {{
                    s.status === 'working'
                      ? 'working'
                      : s.status === 'needs_input'
                        ? 'input'
                        : s.status === 'waiting_on_subagents'
                          ? 'waiting'
                          : isCompleted(s)
                            ? 'done'
                            : s.runtime
                  }}
                </span>
              </div>
              <div class="session-row__preview">
                <template v-if="sessionPreviewFor(s)">
                  <span v-if="sessionPreviewFor(s)?.role === 'user'" class="preview-you">You:</span>
                  <span class="session-row__preview-text">{{ sessionPreviewFor(s)?.snippet }}</span>
                </template>
                <span
                  v-else-if="isSessionPreviewLoading(s)"
                  class="session-row__skeleton"
                  :style="{ width: sessionSkeletonWidth(s.key) }"
                  aria-hidden="true"
                />
                <span v-else class="session-row__preview-empty">No messages yet</span>
              </div>
            </button>
          </div>
        </div>
      </div>

      <!-- Pinned Clawtree-Inspired Session Limits & Unified API Spend Footer -->
      <AeUsageLimitsPanel
        compact
        :filter-integration-ids="activeProjectIntegrationIds"
        :project-scoped="true"
      />
    </aside>

    <!-- Primary Uncluttered Focus Area (Maximum FOV) -->
    <section class="focus-stage">
      <!-- Slim Stage Header (Horizontal Swipe Switches Sessions on Touch) -->
      <div
        class="stage-bar"
        @touchstart.passive="onSessionSwipeStart($event, false)"
        @touchmove="onSessionSwipeMove"
        @touchend.passive="onSessionSwipeEnd"
        @touchcancel="onSessionSwipeCancel"
      >
        <div
          ref="swipeBarEl"
          class="stage-bar__left"
        >
          <button
            type="button"
            class="stage-icon-btn stage-desktop-only"
            :title="railOpen ? 'Hide sidebar (Ctrl+\\)' : 'Show sidebar (Ctrl+\\)'"
            @click="railOpen = !railOpen"
          >
            <svg viewBox="0 0 16 16" width="14" height="14" fill="none">
              <rect x="2" y="2.5" width="12" height="11" rx="1.6" stroke="currentColor" stroke-width="1.35" />
              <path d="M6 2.5v11" stroke="currentColor" stroke-width="1.35" />
            </svg>
          </button>

          <template v-if="activeSession">
            <button
              type="button"
              class="stage-session-trigger"
              :title="`${activeSession.label} — tap for sessions, hold or right-click for actions`"
              @click="onSessionHeaderClick"
              @pointerdown="onSessionHeaderPointerDown"
              @pointermove="onSessionHeaderPointerMove"
              @pointerup="onSessionHeaderPointerUp"
              @pointercancel="onSessionHeaderPointerUp"
              @contextmenu.prevent="openSessionContextMenu($event, activeSession)"
            >
              <span class="sdot" :class="statusDotClass(activeSession.status, isCompleted(activeSession))" />
              <span class="stage-title">{{ activeSession.label }}</span>
              <svg
                viewBox="0 0 12 12"
                width="10"
                height="10"
                fill="none"
                class="stage-trigger-chev stage-mobile-only"
                aria-hidden="true"
              >
                <path d="M3 4.5L6 7.5L9 4.5" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round" />
              </svg>
            </button>
            <span class="stage-rt mono">{{ activeSession.runtime }}</span>
            <select
              v-if="activeSession.entityId && activeSessionCompatibleAccounts.length > 0"
              :value="activeSession.integrationId ?? ''"
              class="stage-account-select"
              :disabled="switchingAccount"
              title="Switch account for this session"
              aria-label="Session Account"
              @change="handleActiveSessionAccountChange(($event.target as HTMLSelectElement).value)"
            >
              <option value="">
                Default ({{
                  activeSessionCompatibleAccounts.find((a) => a.is_default)?.account_label ||
                  activeSessionCompatibleAccounts[0].account_label ||
                  activeSessionCompatibleAccounts[0].name
                }})
              </option>
              <option
                v-for="acc in activeSessionCompatibleAccounts"
                :key="acc.id"
                :value="acc.id"
              >
                {{
                  acc.account_label ||
                  (acc.credential_hint && !/^oauth(\s*\(.*\))?$/i.test(acc.credential_hint.trim())
                    ? acc.credential_hint
                    : acc.name)
                }}
              </option>
            </select>
            <span
              class="stage-status"
              :class="isCompleted(activeSession) ? 'state-text--completed' : `state-text--${activeSession.status}`"
            >
              {{ statusLabel(activeSession.status, isCompleted(activeSession)) }}
            </span>
          </template>
          <button
            v-else
            type="button"
            class="stage-session-trigger"
            @click="railOpen = !railOpen"
          >
            <span class="stage-title muted">
              {{ activeProject ? activeProject.name : 'Workspace' }}
            </span>
          </button>
        </div>

        <div class="stage-bar__right">
          <!-- Tmux Mode Top-Bar Speech-to-Text Controls & Live Indicator (Desktop only; Android uses Gboard) -->
          <div v-if="activeSession && workMode === 'tmux' && !isAndroidMobile" class="topbar-voice">
            <div
              v-if="recordingVoice || voiceProcessing"
              class="topbar-voice-pill"
              :class="{ 'topbar-voice-pill--proc': voiceProcessing && !recordingVoice }"
            >
              <span
                class="voice-live-dot"
                :class="{ 'voice-live-dot--processing': voiceProcessing && !recordingVoice }"
              />
              <span class="topbar-voice-text">
                {{
                  voiceProcessing && !recordingVoice
                    ? 'Processing…'
                    : voiceInterim
                      ? `“${voiceInterim}”`
                      : settings.voiceMode === 'hold'
                        ? `Listening (release ${formatHotkeyLabel(settings.voiceHotkey)})`
                        : 'Listening…'
                }}
              </span>
            </div>

            <button
              type="button"
              class="topbar-mic-btn"
              :class="{
                'topbar-mic-btn--rec': recordingVoice,
                'topbar-mic-btn--proc': voiceProcessing && !recordingVoice,
              }"
              :title="
                settings.voiceMode === 'hold'
                  ? `Hold to speak into tmux (${formatHotkeyLabel(settings.voiceHotkey)})`
                  : `Toggle voice to tmux (${formatHotkeyLabel(settings.voiceHotkey)})`
              "
              @pointerdown="onMicPointerDown"
              @pointerup="onMicPointerUp"
              @pointerleave="onMicPointerUp"
              @pointercancel="onMicPointerUp"
              @click="onMicClick"
            >
              <svg viewBox="0 0 16 16" width="13" height="13" fill="none">
                <rect x="5.75" y="2" width="4.5" height="7.5" rx="2.25" stroke="currentColor" stroke-width="1.4" />
                <path
                  d="M3.5 7.5a4.5 4.5 0 0 0 9 0M8 12v2.2"
                  stroke="currentColor"
                  stroke-width="1.4"
                  stroke-linecap="round"
                />
              </svg>
              <span class="mono" style="font-size: 10px">{{ formatHotkeyLabel(settings.voiceHotkey) }}</span>
            </button>
          </div>

          <!-- Desktop: 2-button Chat | Tmux switch -->
          <div
            v-if="activeSession?.entityId"
            class="ae-segmented stage-desktop-only"
            role="tablist"
            aria-label="Session Mode"
          >
            <button
              type="button"
              class="ae-segmented__btn"
              :class="{ 'ae-segmented__btn--active': workMode === 'chat' }"
              title="Clean message view of this tmux session"
              @click="workMode = 'chat'"
            >
              Chat
            </button>
            <button
              type="button"
              class="ae-segmented__btn"
              :class="{ 'ae-segmented__btn--active': workMode === 'tmux' }"
              title="Live interactive tmux terminal (same session)"
              @click="workMode = 'tmux'"
            >
              Tmux
            </button>
          </div>

          <!-- Mobile: compact single-word Chat / Tmux mode swap button -->
          <button
            v-if="activeSession?.entityId"
            type="button"
            class="stage-mode-swap-btn stage-mobile-only"
            :class="{ 'stage-mode-swap-btn--tmux': workMode === 'tmux' }"
            :title="workMode === 'chat' ? 'Switch to Tmux terminal' : 'Switch to Chat view'"
            :aria-label="workMode === 'chat' ? 'Chat mode — tap to switch to Tmux' : 'Tmux mode — tap to switch to Chat'"
            @click="workMode = workMode === 'chat' ? 'tmux' : 'chat'"
          >
            <span class="stage-mode-swap-dot" />
            <span>{{ workMode === 'chat' ? 'Chat' : 'Tmux' }}</span>
          </button>

          <!-- Background Shells & Subagents Toggle -->
          <button
            v-if="activeSession?.entityId"
            type="button"
            class="ae-btn ae-btn--ghost ae-btn--sm stage-bg-btn"
            :class="{
              'stage-bg-btn--open': showBgPanel,
              'stage-bg-btn--active': activeBgActivity.active_count > 0,
            }"
            title="Background shells & subagents"
            aria-label="Background shells and subagents"
            @click="toggleBgPanel"
          >
            <svg viewBox="0 0 16 16" width="12" height="12" fill="none" aria-hidden="true">
              <rect x="2" y="2.8" width="12" height="10.4" rx="1.8" stroke="currentColor" stroke-width="1.35" />
              <path d="M4.8 6.4 7 8.2 4.8 10M8.2 10h3" stroke="currentColor" stroke-width="1.3" stroke-linecap="round" stroke-linejoin="round" />
            </svg>
            <span class="stage-bg-label">Bg</span>
            <span v-if="activeBgActivity.active_count > 0" class="stage-bg-count mono">
              {{ activeBgActivity.active_count }}
            </span>
          </button>

          <!-- Quick 1-Tap Spec Notepad Drawer Trigger (Desktop + Mobile) -->
          <button
            type="button"
            class="ae-btn ae-btn--ghost ae-btn--sm stage-notes-btn"
            :class="{ 'stage-notes-btn--open': showNotesDrawer }"
            title="Open Quick Spec Notepad"
            @click="toggleNotesDrawer"
          >
            <svg viewBox="0 0 16 16" width="12" height="12" fill="none" aria-hidden="true">
              <rect x="3" y="2" width="10" height="12" rx="1.6" stroke="currentColor" stroke-width="1.35" />
              <path d="M5.5 5.5h5M5.5 8h5M5.5 10.5h3.2" stroke="currentColor" stroke-width="1.25" stroke-linecap="round" />
            </svg>
            <span>Notes</span>
          </button>

          <button
            v-if="activeProject"
            type="button"
            class="stage-pipeline-pill stage-desktop-only mono"
            :class="{
              'stage-pipeline-pill--protected': activeProjectPipelineMode === 'branch_approval',
            }"
            :disabled="togglingPipelineMode"
            :title="
              activeProjectPipelineMode === 'branch_approval'
                ? 'Branch → Approval pipeline active: direct git push is blocked and sessions must submit branches for approval. Click to switch to Direct Push.'
                : 'Direct Push mode: click to enable Branch → Approval pipeline so sessions must branch and submit for approval.'
            "
            @click="toggleProjectPipelineMode"
          >
            {{ activeProjectPipelineMode === 'branch_approval' ? 'Branch → Approval' : 'Direct Push' }}
          </button>
          <button
            v-if="activeProject && !isAndroidMobile"
            type="button"
            class="ae-btn ae-btn--ghost ae-btn--sm stage-desktop-only"
            title="Open workspace in Desktop VS Code (Shift+Click for embedded VS Code tab)"
            @click="handleOpenProjectVsCode($event)"
          >
            VS Code
          </button>
          <button
            v-if="activeProject && activeProjectPipelineMode === 'branch_approval'"
            type="button"
            class="ae-btn ae-btn--ghost ae-btn--sm stage-desktop-only"
            :disabled="submittingSessionReview"
            title="Create branch from current edits & submit for review"
            @click="handleSessionSubmitReview"
          >
            {{ submittingSessionReview ? 'Submitting…' : 'Submit PR' }}
          </button>
          <button
            v-if="activeSession"
            type="button"
            class="ae-btn ae-btn--ghost ae-btn--sm stage-info-btn"
            @click="showDetails = !showDetails"
          >
            {{ showDetails ? 'Hide Info' : 'Info' }}
          </button>
          <button
            type="button"
            class="ae-btn ae-btn--primary ae-btn--sm stage-session-btn stage-mobile-only"
            title="New session"
            aria-label="New session"
            @click="openSpawnModal()"
          >
            <svg viewBox="0 0 16 16" width="14" height="14" fill="none" aria-hidden="true">
              <path d="M8 3.2v9.6M3.2 8h9.6" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" />
            </svg>
          </button>
        </div>
      </div>

      <!-- On-Demand Session Details Strip -->
      <div v-if="activeSession && showDetails" class="stage-details mono">
        <span v-if="activeSession.entityId">id: {{ activeSession.entityId }}</span>
        <span v-if="activeProject">project: {{ activeProject.name }}</span>
        <span v-if="activeSession.folder">{{ activeSession.folder }}</span>
        <span v-if="activeSession.hostId">host: {{ activeSession.hostId }}</span>
        <span v-if="activeSession.sandboxId">sandbox: {{ activeSession.sandboxId }}</span>
        <span v-if="activeSession.integrationId">creds: {{ activeSession.integrationId }}</span>
      </div>

      <!-- Active /goal Status Strip -->
      <div
        v-if="
          activeSession?.entityId &&
          activeSessionGoal &&
          (activeSessionGoal.status === 'active' || activeSessionGoal.status === 'paused')
        "
        class="goal-strip"
        :class="{ 'goal-strip--paused': activeSessionGoal.status === 'paused' }"
      >
        <div class="goal-strip__left">
          <span
            class="sdot"
            :class="activeSessionGoal.status === 'active' ? 'sdot--blue sdot--working' : 'sdot--amber'"
          />
          <span class="goal-strip__badge mono">
            {{ activeSessionGoal.status === 'paused' ? 'GOAL PAUSED' : 'GOAL' }}
          </span>
          <span class="goal-strip__obj" :title="activeSessionGoal.objective">
            {{ activeSessionGoal.objective }}
          </span>
          <span class="goal-strip__iter mono">
            iter {{ activeSessionGoal.iteration }}/{{ activeSessionGoal.max_iterations }}
          </span>
        </div>
        <div class="goal-strip__actions">
          <button
            v-if="activeSessionGoal.status === 'active'"
            type="button"
            class="ae-btn ae-btn--ghost ae-btn--sm"
            :disabled="goalActionBusy !== null"
            @click="controlActiveGoal('pause')"
          >
            {{ goalActionBusy === 'pause' ? 'Pausing…' : 'Pause' }}
          </button>
          <button
            v-else
            type="button"
            class="ae-btn ae-btn--primary ae-btn--sm"
            :disabled="goalActionBusy !== null"
            @click="controlActiveGoal('resume')"
          >
            {{ goalActionBusy === 'resume' ? 'Resuming…' : 'Resume' }}
          </button>
          <button
            type="button"
            class="ae-btn ae-btn--ghost ae-btn--sm goal-stop-btn"
            :disabled="goalActionBusy !== null"
            @click="controlActiveGoal('stop')"
          >
            {{ goalActionBusy === 'stop' ? 'Stopping…' : 'Stop' }}
          </button>
        </div>
      </div>

      <!-- Collapsible Background Shells & Subagents Panel -->
      <div v-if="showBgPanel && activeSession?.entityId" class="bg-panel">
        <div class="bg-panel__head">
          <span class="bg-panel__title">
            Background Activity
            <span class="mono muted">
              ({{ activeBgActivity.shells.length }} shells · {{ activeBgActivity.subagents.length }} subagents)
            </span>
          </span>
          <div class="bg-panel__head-actions">
            <button
              type="button"
              class="ae-btn ae-btn--ghost ae-btn--sm bg-panel__refresh-btn"
              :disabled="bgLoading"
              @click="fetchBackgroundActivity(activeSession.entityId, true)"
            >
              {{ bgLoading ? 'Refreshing…' : 'Refresh' }}
            </button>
            <button
              type="button"
              class="ae-btn ae-btn--ghost ae-btn--sm"
              @click="workMode = 'tmux'"
            >
              Open in Tmux
            </button>
            <button
              type="button"
              class="ae-btn ae-btn--ghost ae-btn--sm"
              @click="showBgPanel = false"
            >
              Close
            </button>
          </div>
        </div>

        <div
          v-if="activeBgActivity.shells.length === 0 && activeBgActivity.subagents.length === 0"
          class="bg-panel__empty"
        >
          No active background shells or subagents detected for this session.
        </div>

        <div v-else class="bg-panel__grid">
          <div v-if="activeBgActivity.shells.length > 0" class="bg-panel__section">
            <div class="bg-panel__subhead mono">SHELLS</div>
            <div v-for="sh in activeBgActivity.shells" :key="sh.id" class="bg-item">
              <div class="bg-item__row">
                <span class="sdot" :class="sh.status === 'running' ? 'sdot--blue sdot--working' : 'sdot--idle'" />
                <span class="bg-item__cmd mono" :title="sh.command">{{ sh.command }}</span>
                <span class="bg-item__meta mono">pid {{ sh.pid }} · {{ sh.status || 'running' }}</span>
                <div class="bg-item__btns">
                  <button
                    type="button"
                    class="ae-btn ae-btn--ghost ae-btn--xs"
                    @click="bgInputTargetId = bgInputTargetId === sh.id ? null : sh.id"
                  >
                    Input
                  </button>
                  <button
                    type="button"
                    class="ae-btn ae-btn--ghost ae-btn--xs"
                    @click="workMode = 'tmux'"
                  >
                    Tmux
                  </button>
                </div>
              </div>
              <pre v-if="sh.output_preview" class="bg-item__preview mono">{{ sh.output_preview }}</pre>
              <form
                v-if="bgInputTargetId === sh.id"
                class="bg-input-row"
                @submit.prevent="sendBgShellInput"
              >
                <input
                  v-model="bgInputText"
                  type="text"
                  class="ae-input mono bg-input-field"
                  placeholder="Send keys to tmux…"
                />
                <button
                  type="submit"
                  class="ae-btn ae-btn--primary ae-btn--xs"
                  :disabled="bgSendingInput || !bgInputText.trim()"
                >
                  Send
                </button>
              </form>
            </div>
          </div>

          <div v-if="activeBgActivity.subagents.length > 0" class="bg-panel__section">
            <div class="bg-panel__subhead mono">SUBAGENTS</div>
            <div v-for="sa in activeBgActivity.subagents" :key="sa.id" class="bg-item">
              <div class="bg-item__row">
                <span
                  class="sdot"
                  :class="sa.status === 'working' || sa.status === 'running' ? 'sdot--violet sdot--pulse' : 'sdot--idle'"
                />
                <span class="bg-item__name">{{ sa.name }}</span>
                <span v-if="sa.kind" class="bg-item__tag mono">{{ sa.kind }}</span>
                <span class="bg-item__meta mono">{{ sa.status || 'active' }}</span>
                <button
                  type="button"
                  class="ae-btn ae-btn--ghost ae-btn--xs"
                  @click="workMode = 'tmux'"
                >
                  Tmux
                </button>
              </div>
              <div v-if="sa.summary" class="bg-item__summary">{{ sa.summary }}</div>
            </div>
          </div>
        </div>
      </div>

      <!-- Inline Session Code Review Strip (viewable directly from the session itself!) -->
      <div
        v-if="activeSessionPendingReviews.length > 0"
        class="session-review-strip"
      >
        <div class="srs-left">
          <span class="srs-badge mono">REVIEW PENDING</span>
          <span class="srs-title">{{ activeSessionPendingReviews[0].title }}</span>
          <span
            v-if="reviewPreview(activeSessionPendingReviews[0]).branch"
            class="srs-branch mono"
          >
            {{ reviewPreview(activeSessionPendingReviews[0]).base_branch ?? 'main' }} ←
            {{ reviewPreview(activeSessionPendingReviews[0]).branch }}
          </span>
          <span class="srs-stats mono">
            <span class="srs-ins">+{{ reviewPreview(activeSessionPendingReviews[0]).total_insertions ?? 0 }}</span>
            <span class="srs-del">-{{ reviewPreview(activeSessionPendingReviews[0]).total_deletions ?? 0 }}</span>
            <span v-if="activeSessionPendingReviews.length > 1" class="muted">
              (+{{ activeSessionPendingReviews.length - 1 }} more)
            </span>
          </span>
        </div>
        <div class="srs-actions">
          <button
            type="button"
            class="ae-btn ae-btn--primary ae-btn--sm"
            @click="router.push({ path: '/code', query: { review: activeSessionPendingReviews[0].id } })"
          >
            Inspect Diff
          </button>
          <button
            type="button"
            class="ae-btn ae-btn--ghost ae-btn--sm"
            @click="router.push({ path: '/approvals', query: { id: activeSessionPendingReviews[0].id } })"
          >
            Approval Link
          </button>
          <button
            v-if="!isAndroidMobile"
            type="button"
            class="ae-btn ae-btn--ghost ae-btn--sm"
            @click="
              app.openInVsCode({
                project_id: activeProject?.id,
                path: String(reviewPreview(activeSessionPendingReviews[0]).repo_path ?? '') || undefined,
                mode: 'desktop',
              })
            "
          >
            VS Code
          </button>
          <button
            type="button"
            class="ae-btn ae-btn--success ae-btn--sm"
            :disabled="quickApprovingReviewId === activeSessionPendingReviews[0].id"
            @click="quickApproveSessionReview(activeSessionPendingReviews[0].id)"
          >
            {{ quickApprovingReviewId === activeSessionPendingReviews[0].id ? 'Running…' : 'Approve' }}
          </button>
        </div>
      </div>

      <!-- Unauthenticated Runtime Guard Banner -->
      <div v-if="activeSession && activeSessionNeedsAuth" class="unauth-banner">
        <span>
          <strong class="mono">{{ activeSession.runtime }}</strong> is not signed in yet. Sign in under
          Configuration → Integrations to launch the agent.
        </span>
        <RouterLink to="/integrations" class="ae-btn ae-btn--primary ae-btn--sm">
          Log in →
        </RouterLink>
      </div>

      <!-- Voice Live Bar (Chat mode on Desktop; Android uses native keyboard dictation) -->
      <div
        v-if="activeSession && workMode === 'chat' && !isAndroidMobile && (recordingVoice || voiceProcessing)"
        class="voice-live-bar"
        :class="{ 'voice-live-bar--processing': voiceProcessing && !recordingVoice }"
      >
        <span
          class="voice-live-dot"
          :class="{ 'voice-live-dot--processing': voiceProcessing && !recordingVoice }"
        />
        <span class="voice-live-state">
          {{
            voiceProcessing && !recordingVoice
              ? 'Processing voice…'
              : settings.voiceMode === 'hold'
                ? `Listening · release ${formatHotkeyLabel(settings.voiceHotkey)} when done`
                : `Listening · press ${formatHotkeyLabel(settings.voiceHotkey)} to stop`
          }}
        </span>
        <span v-if="voiceInterim" class="voice-live-interim">“{{ voiceInterim }}”</span>
        <button
          v-if="recordingVoice"
          type="button"
          class="ae-btn ae-btn--ghost ae-btn--sm"
          style="margin-left: auto"
          @click="stopVoice(true)"
        >
          Finish
        </button>
      </div>

      <!-- Stacked Stage Body: Tmux & Chat stay mounted with preserved geometry for 0ms flicker-free switching -->
      <div class="stage-body">
        <div
          v-if="swipePeek"
          class="session-swipe-peek"
          :class="[
            swipePeek.dir === 'next' ? 'session-swipe-peek--next' : 'session-swipe-peek--prev',
            { 'session-swipe-peek--ready': swipePeek.ready },
          ]"
          aria-hidden="true"
        >
          <span v-if="swipePeek.dir === 'prev'" class="session-swipe-peek__arrow">‹</span>
          <span class="session-swipe-peek__label">{{ swipePeek.label }}</span>
          <span v-if="swipePeek.dir === 'next'" class="session-swipe-peek__arrow">›</span>
        </div>

        <div
          ref="swipeTrackEl"
          class="stage-swipe-track"
        >
        <AeTmuxTerminal
          class="stage-layer"
          :class="{ 'stage-layer--active': Boolean(activeSession?.entityId && workMode === 'tmux') }"
          :agent-id="activeSession?.entityId ?? ''"
          :session-label="activeSession?.label"
          :visible="Boolean(activeSession?.entityId && workMode === 'tmux')"
        />

        <div
          v-if="activeSession"
          class="chat-pane stage-layer"
          :class="{ 'stage-layer--active': workMode !== 'tmux' || !activeSession.entityId }"
        >
        <Transition name="chat-history-sync">
          <div
            v-if="isSessionHistoryReloading"
            class="chat-history-sync-wrap"
            role="status"
            aria-live="polite"
            aria-busy="true"
          >
            <div class="chat-history-sync-pill">
              <span class="stream-loading__spinner" aria-hidden="true" />
              <span>Reloading chat history…</span>
            </div>
          </div>
        </Transition>
        <div
          ref="streamEl"
          class="stage-stream"
          @scroll="onStreamScroll"
          @touchstart.passive="onSessionSwipeStart($event, true)"
          @touchmove="onSessionSwipeMove"
          @touchend.passive="onSessionSwipeEnd"
          @touchcancel="onSessionSwipeCancel"
        >
            <div
              v-if="isSessionTranscriptLoading"
              class="stream-loading"
              role="status"
              aria-live="polite"
              aria-busy="true"
            >
              <div class="stream-loading__head">
                <span class="stream-loading__spinner" aria-hidden="true" />
                <span class="stream-loading__text">Loading chat history…</span>
              </div>
              <div class="stream-skeleton" aria-hidden="true">
                <div class="skel-turn skel-turn--user">
                  <span class="skel-bar skel-bar--user" />
                </div>
                <div class="skel-turn skel-turn--agent">
                  <span class="skel-bar skel-bar--meta" />
                  <span class="skel-bar skel-bar--lg" />
                  <span class="skel-bar skel-bar--md" />
                  <span class="skel-bar skel-bar--sm" />
                </div>
                <div class="skel-turn skel-turn--user">
                  <span class="skel-bar skel-bar--user-sm" />
                </div>
                <div class="skel-turn skel-turn--agent">
                  <span class="skel-bar skel-bar--meta" />
                  <span class="skel-bar skel-bar--md" />
                  <span class="skel-bar skel-bar--lg" />
                </div>
              </div>
            </div>

            <div
              v-else-if="
                feedItems.length === 0 &&
                pendingPrompts.length === 0 &&
                !isSessionActivelyWorking
              "
              class="stream-welcome"
            >
              <div class="welcome-mark mono">{{ activeSession.runtime }}</div>
              <div class="welcome-name">{{ activeSession.label }}</div>
            </div>

          <div v-else class="stream-feed">
            <div
              v-for="(item, itemIdx) in feedItems"
              :key="item.id"
              class="t3-turn"
              :class="`t3-turn--${item.role === 'assistant' ? 'agent' : item.role}`"
            >
              <!-- User Message: Clean right-aligned T3 Code pill -->
              <template v-if="item.role === 'user'">
                <div class="t3-user-bubble" :class="{ 't3-user-bubble--queued': item.queued }">
                  <div
                    v-if="parseUserMessageParts(item.text, item.images).images.length > 0"
                    class="t3-bubble-img-chips"
                  >
                    <span
                      v-for="img in parseUserMessageParts(item.text, item.images).images"
                      :key="`${img.path}:${img.name}`"
                      class="t3-img-chip mono"
                      :title="img.path"
                    >
                      [image: {{ img.name }}]
                    </span>
                  </div>
                  <div v-if="parseUserMessageParts(item.text, item.images).text" class="msg-line__body">
                    {{ parseUserMessageParts(item.text, item.images).text }}
                  </div>
                </div>
                <div
                  v-if="item.queued"
                  class="t3-turn-meta t3-turn-meta--right t3-turn-meta--queued mono"
                >
                  <span>queued</span>
                  <template v-if="findMatchingServerQueueItem(item.text)">
                    <button
                      type="button"
                      class="t3-queued-inline-btn"
                      @click="startEditQueuedPrompt(findMatchingServerQueueItem(item.text)!)"
                    >
                      Edit
                    </button>
                    <button
                      type="button"
                      class="t3-queued-inline-btn t3-queued-inline-btn--danger"
                      @click="removeQueuedPrompt(findMatchingServerQueueItem(item.text)!)"
                    >
                      Revoke
                    </button>
                  </template>
                </div>
                <div v-else-if="item.created_at" class="t3-turn-meta t3-turn-meta--right mono">
                  {{ formatTime(item.created_at) }}
                </div>
              </template>

              <!-- Assistant / Error / System Message: Clean borderless editorial stream -->
              <template v-else>
                <div class="t3-agent-head">
                  <span class="t3-agent-dot" :class="{ 't3-agent-dot--err': item.role === 'error' }" />
                  <span class="t3-agent-name">
                    {{ item.role === 'error' ? `${activeSession.runtime} · error` : activeSession.runtime }}
                  </span>
                  <span v-if="item.model" class="t3-agent-model mono">{{ item.model }}</span>
                  <span v-if="item.created_at" class="t3-agent-ts mono">
                    {{ formatTime(item.created_at) }}
                  </span>
                </div>

                <!-- T3 Code Minimal Collapsible Work Log (Tool calls + Thinking) -->
                <div
                  v-if="item.calls.length > 0 || item.thoughts.length > 0"
                  class="t3-worklog"
                  :class="{ 't3-worklog--with-text': Boolean(item.text) }"
                >
                  <button
                    type="button"
                    class="t3-worklog-trigger"
                    :class="{
                      't3-worklog-trigger--working':
                        activeSession.status === 'working' &&
                        itemIdx === feedItems.length - 1,
                    }"
                    @click="toggleActivityGroup(item.id)"
                  >
                    <svg
                      viewBox="0 0 12 12"
                      width="10"
                      height="10"
                      fill="none"
                      class="t3-chevron"
                      :class="{ 't3-chevron--open': expandedActivityIds.has(item.id) }"
                    >
                      <path
                        d="M4.2 2.5L7.8 6L4.2 9.5"
                        stroke="currentColor"
                        stroke-width="1.4"
                        stroke-linecap="round"
                        stroke-linejoin="round"
                      />
                    </svg>
                    <span
                      v-if="
                        activeSession.status === 'working' &&
                        itemIdx === feedItems.length - 1
                      "
                      class="sdot sdot--blue sdot--working"
                    />
                    <span class="t3-worklog-summary">
                      {{
                        activeSession.status === 'working' &&
                        itemIdx === feedItems.length - 1
                          ? `Working · ${summarizeActivityCalls(item.calls, item.thoughts.length > 0)}`
                          : item.calls.length > 0
                            ? `Worked · ${summarizeActivityCalls(item.calls, item.thoughts.length > 0)}`
                            : 'Thought process'
                      }}
                    </span>
                    <span
                      v-if="
                        !expandedActivityIds.has(item.id) &&
                        item.calls[item.calls.length - 1]?.summary
                      "
                      class="t3-worklog-latest mono"
                    >
                      {{ item.calls[item.calls.length - 1].name }}
                      {{ item.calls[item.calls.length - 1].summary }}
                    </span>
                  </button>

                  <div v-if="expandedActivityIds.has(item.id)" class="t3-worklog-rail">
                    <div
                      v-for="(th, tIdx) in item.thoughts"
                      :key="`${item.id}-th-${tIdx}`"
                      class="t3-thought"
                    >
                      {{ th }}
                    </div>
                    <div
                      v-for="(note, nIdx) in item.notes"
                      :key="`${item.id}-n-${nIdx}`"
                      class="t3-note"
                    >
                      {{ note }}
                    </div>
                    <div v-if="item.calls.length > 0" class="t3-tool-list">
                      <div
                        v-for="(tc, idx) in item.calls"
                        :key="`${item.id}-tc-${idx}`"
                        class="t3-tool-item"
                      >
                        <button
                          type="button"
                          class="t3-tool-row mono"
                          @click="
                            expandedToolKey =
                              expandedToolKey === `${item.id}-${idx}` ? null : `${item.id}-${idx}`
                          "
                        >
                          <span class="t3-tool-name">{{ tc.name }}</span>
                          <span v-if="tc.summary" class="t3-tool-sum">{{ tc.summary }}</span>
                        </button>
                        <pre
                          v-if="expandedToolKey === `${item.id}-${idx}` && tc.args"
                          class="tool-pill__args mono"
                        >{{ JSON.stringify(tc.args, null, 2) }}</pre>
                      </div>
                    </div>
                  </div>
                </div>

                <div class="t3-agent-body" :class="{ 't3-agent-body--error': item.role === 'error' }">
                  <AeMarkdown
                    v-if="item.text && item.role === 'assistant'"
                    :text="item.text"
                  />
                  <div v-else-if="item.text" class="msg-line__body">{{ item.text }}</div>
                </div>

                <div
                  v-if="
                    item.text &&
                    item.role === 'assistant' &&
                    !(activeSession.status === 'working' && itemIdx === feedItems.length - 1)
                  "
                  class="t3-agent-actions"
                >
                  <button
                    type="button"
                    class="t3-action-btn"
                    title="Copy response"
                    @click="copyMessageText(item.id, item.text)"
                  >
                    {{ copiedMsgId === item.id ? 'Copied' : 'Copy' }}
                  </button>
                </div>
              </template>
            </div>

            <div
              v-for="pq in pendingPrompts"
              :key="pq.id"
              class="t3-turn t3-turn--user"
            >
              <div
                class="t3-user-bubble t3-user-bubble--queued"
                :class="{ 't3-user-bubble--editing': editingPendingId === pq.id }"
              >
                <div
                  v-if="parseUserMessageParts(pq.text).images.length > 0"
                  class="t3-bubble-img-chips"
                >
                  <span
                    v-for="img in parseUserMessageParts(pq.text).images"
                    :key="`${img.path}:${img.name}`"
                    class="t3-img-chip mono"
                    :title="img.path"
                  >
                    [image: {{ img.name }}]
                  </span>
                </div>
                <div v-if="parseUserMessageParts(pq.text).text" class="msg-line__body">
                  {{ parseUserMessageParts(pq.text).text }}
                </div>
              </div>
              <div class="t3-turn-meta t3-turn-meta--right t3-turn-meta--queued mono">
                <span>{{ editingPendingId === pq.id ? 'editing' : 'queued' }}</span>
                <button
                  v-if="editingPendingId !== pq.id"
                  type="button"
                  class="t3-queued-inline-btn"
                  @click="startEditPendingBubble(pq.id, pq.text)"
                >
                  Edit
                </button>
                <button
                  v-else
                  type="button"
                  class="t3-queued-inline-btn"
                  @click="cancelEditingQueued"
                >
                  Cancel
                </button>
                <button
                  type="button"
                  class="t3-queued-inline-btn t3-queued-inline-btn--danger"
                  @click="revokePendingBubble(pq.id)"
                >
                  Revoke
                </button>
              </div>
            </div>

            <div v-if="isSessionActivelyWorking" class="t3-working-row">
              <span class="sdot sdot--blue sdot--working" />
              <span>{{ activeSession.runtime }} is working…</span>
              <button
                v-if="activeSession.entityId"
                type="button"
                class="t3-interrupt-link"
                :disabled="interrupting"
                title="Interrupt current turn (Esc)"
                @click="interruptActiveSession()"
              >
                {{ interrupting ? 'Stopping…' : 'Esc to interrupt' }}
              </button>
            </div>
            <div v-else-if="isFinalizingResponse" class="t3-finalizing-pill" role="status" aria-live="polite">
              <span class="stream-loading__spinner" aria-hidden="true" />
              <span>Syncing final response…</span>
            </div>
          </div>
        </div>

        <!-- Floating Non-Forcing Scroll Jump-to-Bottom Toast -->
        <div v-if="!isUserNearBottom && feedItems.length > 0" class="t3-jump-wrap">
          <button
            type="button"
            class="t3-jump-pill"
            @click="jumpToBottomSmooth"
          >
            <svg viewBox="0 0 12 12" width="11" height="11" fill="none" aria-hidden="true">
              <path d="M2.5 4.5L6 8L9.5 4.5" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round" />
            </svg>
            <span>
              {{
                unseenMessagesCount > 0
                  ? `New messages (${unseenMessagesCount}) · Jump to bottom`
                  : 'Jump to bottom'
              }}
            </span>
          </button>
        </div>

        <!-- Floating T3 Code Multi-Line Composer Dock + Queued Chats Tray -->
        <div class="t3-composer-shell">
          <!-- Unified Subway-Tunnel Offline / Reconnecting Banner -->
          <div v-if="showOfflineBanner" class="t3-offline-banner" role="status" aria-live="polite">
            <div class="t3-offline-banner__left">
              <span class="sdot sdot--amber sdot--pulse" />
              <span class="t3-offline-banner__text">{{ offlineBannerText }}</span>
              <span v-if="offlineQueuedCount > 0" class="t3-offline-banner__queue mono">
                {{ offlineQueuedCount }} queued
              </span>
            </div>
            <div style="display: inline-flex; align-items: center; gap: 6px; flex-shrink: 0">
              <button
                v-if="app.syncAuthExpired"
                type="button"
                class="ae-btn ae-btn--sm ae-btn--primary"
                :disabled="signingInFromBanner"
                @click="openReconnectSetup"
              >
                {{ signingInFromBanner ? 'Signing in…' : 'Sign in' }}
              </button>
              <button
                type="button"
                class="ae-btn ae-btn--sm t3-offline-reconnect-btn"
                :disabled="reconnectingNow || settings.simulatedOffline"
                @click="handleReconnectNow"
              >
                {{ reconnectingNow ? 'Reconnecting…' : 'Reconnect now' }}
              </button>
            </div>
          </div>

          <!-- Disconnected-Station Guard Banner: session lives on a currently offline remote Station -->
          <div
            v-if="activeSessionOfflineInfra"
            class="t3-station-offline-banner"
          >
            <div class="t3-station-offline-banner__left">
              <span class="sdot sdot--amber sdot--pulse" />
              <span>
                <strong>{{ activeSessionOfflineInfra.name }}</strong> is offline — prompts sent here queue safely on the server and auto-run when it reconnects.
              </span>
            </div>
            <div class="t3-station-offline-banner__actions">
              <button
                type="button"
                class="ae-btn ae-btn--sm"
                :disabled="probingOfflineInfra"
                @click="retryOfflineInfraProbe(activeSessionOfflineInfra.id)"
              >
                {{ probingOfflineInfra ? 'Probing…' : 'Retry Probe' }}
              </button>
              <button
                v-if="healthyFallbackInfra"
                type="button"
                class="ae-btn ae-btn--primary ae-btn--sm"
                @click="openSpawnModalOnInfra(healthyFallbackInfra.infra_id)"
              >
                New on {{ healthyFallbackInfra.label }}
              </button>
            </div>
          </div>

          <!-- Instant Answer-Sent Confirmation Pill -->
          <div
            v-if="
              recentlyAnsweredBanner &&
              recentlyAnsweredBanner.agentId === activeSession.entityId &&
              !activeSessionInteractiveApproval
            "
            class="t3-answered-pill"
            role="status"
          >
            <span
              class="sdot"
              :class="recentlyAnsweredBanner.sending ? 'sdot--blue sdot--working' : 'sdot--emerald'"
            />
            <span class="t3-answered-pill__label">
              {{ recentlyAnsweredBanner.sending ? 'Sending answer:' : 'Answer sent:' }}
            </span>
            <span class="t3-answered-pill__text">{{ recentlyAnsweredBanner.answer }}</span>
          </div>

          <!-- Inline Interactive Approval / ask_user Q&A Bar -->
          <div
            v-if="activeSessionInteractiveApproval"
            class="t3-interactive-card"
            role="region"
            aria-label="Interactive session request"
          >
            <div class="t3-interactive-card__head">
              <span class="sdot sdot--amber sdot--pulse" />
              <span class="t3-interactive-badge mono">
                {{
                  formatKind(activeSessionInteractiveApproval.kind) === 'user_question'
                    ? 'QUESTION'
                    : formatKind(activeSessionInteractiveApproval.kind) === 'access_request'
                      ? 'ACCESS REQUEST'
                      : 'APPROVAL'
                }}
              </span>
              <span class="t3-interactive-title">
                {{ activeSessionInteractiveApproval.title }}
              </span>
            </div>

            <div
              v-if="
                String(
                  approvalPreviewObj(activeSessionInteractiveApproval).question ||
                    activeSessionInteractiveApproval.summary ||
                    ''
                ).trim()
              "
              class="t3-interactive-body"
            >
              {{
                String(
                  approvalPreviewObj(activeSessionInteractiveApproval).question ||
                    activeSessionInteractiveApproval.summary
                )
              }}
            </div>

            <!-- Case 1: user_question Q&A options + free-text answer -->
            <template v-if="formatKind(activeSessionInteractiveApproval.kind) === 'user_question'">
              <div
                v-if="approvalQuestionOptions(activeSessionInteractiveApproval).length > 0"
                class="t3-qa-options"
              >
                <button
                  v-for="(opt, optIdx) in approvalQuestionOptions(activeSessionInteractiveApproval)"
                  :key="opt"
                  type="button"
                  class="t3-qa-opt-btn"
                  :class="{ 't3-qa-opt-btn--recommended': isRecommendedOption(opt) }"
                  :disabled="submittingInteractive"
                  @click="submitUserQuestionAnswer(activeSessionInteractiveApproval.id, opt)"
                >
                  <span class="t3-qa-opt-num mono">{{ optIdx + 1 }}</span>
                  <span class="t3-qa-opt-label">{{ displayQuestionOptionLabel(opt) }}</span>
                </button>
              </div>
              <form
                class="t3-qa-form"
                @submit.prevent="submitUserQuestionAnswer(activeSessionInteractiveApproval.id)"
              >
                <input
                  v-model="qaFreeAnswer"
                  type="text"
                  class="ae-input t3-qa-input"
                  placeholder="Type your answer…"
                  :disabled="submittingInteractive"
                />
                <button
                  type="submit"
                  class="ae-btn ae-btn--primary ae-btn--sm"
                  :disabled="submittingInteractive || !qaFreeAnswer.trim()"
                >
                  {{ submittingInteractive ? 'Sending…' : 'Submit' }}
                </button>
                <button
                  type="button"
                  class="ae-btn ae-btn--ghost ae-btn--sm"
                  :disabled="submittingInteractive"
                  @click="decideInlineApproval(activeSessionInteractiveApproval.id, false)"
                >
                  Dismiss
                </button>
              </form>
            </template>

            <!-- Case 2: access_request / generic approval -->
            <div v-else class="t3-interactive-actions">
              <button
                type="button"
                class="ae-btn ae-btn--primary ae-btn--sm"
                :disabled="submittingInteractive"
                @click="decideInlineApproval(activeSessionInteractiveApproval.id, true)"
              >
                Allow
              </button>
              <button
                type="button"
                class="ae-btn ae-btn--ghost ae-btn--sm t3-deny-btn"
                :disabled="submittingInteractive"
                @click="decideInlineApproval(activeSessionInteractiveApproval.id, false)"
              >
                Deny
              </button>
              <button
                type="button"
                class="ae-btn ae-btn--ghost ae-btn--sm"
                @click="workMode = 'tmux'"
              >
                Open in Tmux
              </button>
            </div>
          </div>

          <!-- Live TUI Interactive Approval Prompt (Auto mode / permission prompt) -->
          <div
            v-else-if="activeLiveInteractivePrompt && formattedLiveInteractivePrompt"
            class="t3-interactive-card"
            role="region"
            aria-label="Live terminal permission prompt"
          >
            <div class="t3-interactive-card__head">
              <span class="sdot sdot--amber sdot--pulse" />
              <span class="t3-interactive-badge mono">{{ formattedLiveInteractivePrompt.badge }}</span>
              <span
                v-if="formattedLiveInteractivePrompt.category"
                class="t3-interactive-cat mono"
              >
                {{ formattedLiveInteractivePrompt.category }}
              </span>
              <span
                v-if="formattedLiveInteractivePrompt.toolLabel"
                class="t3-interactive-tool mono"
              >
                {{ formattedLiveInteractivePrompt.toolLabel }}
              </span>
            </div>
            <div class="t3-interactive-headline">
              {{ formattedLiveInteractivePrompt.headline }}
            </div>
            <pre
              v-if="formattedLiveInteractivePrompt.details"
              class="t3-interactive-details mono"
            >{{ formattedLiveInteractivePrompt.details }}</pre>
            <div class="t3-interactive-actions">
              <button
                type="button"
                class="ae-btn ae-btn--primary ae-btn--sm"
                :disabled="submittingInteractive"
                @click="respondLiveInteractivePrompt('allow_once')"
              >
                Allow Once
              </button>
              <button
                type="button"
                class="ae-btn ae-btn--sm t3-always-allow-btn"
                :disabled="submittingInteractive"
                @click="respondLiveInteractivePrompt('allow_always')"
              >
                Always Allow
              </button>
              <button
                type="button"
                class="ae-btn ae-btn--ghost ae-btn--sm t3-deny-btn"
                :disabled="submittingInteractive"
                @click="respondLiveInteractivePrompt('deny')"
              >
                Deny
              </button>
              <button
                type="button"
                class="ae-btn ae-btn--ghost ae-btn--sm"
                @click="workMode = 'tmux'"
              >
                Open in Tmux
              </button>
            </div>
          </div>

          <!-- Docked Queued Chats Tray (always visible above composer with Quick Send / Inline Edit / Revoke) -->
          <div v-if="activeQueuedPrompts.length > 0" class="t3-queue-tray">
            <div class="t3-queue-tray__head">
              <div class="t3-queue-tray__title">
                <span class="sdot sdot--amber sdot--pulse" />
                <span>Queued ({{ activeQueuedPrompts.length }})</span>
              </div>
              <span class="t3-queue-tray__hint">
                {{
                  activeSessionOfflineInfra
                    ? 'Waiting for Machine to reconnect — drains automatically'
                    : activeSession.status === 'working'
                      ? 'Runs automatically when turn finishes'
                      : 'Paused — click Send now to run'
                }}
              </span>
            </div>

            <div class="t3-queue-list">
              <div
                v-for="(qItem, qIdx) in activeQueuedPrompts"
                :key="qItem.id"
                class="t3-queue-item"
                :class="{ 't3-queue-item--editing': editingQueueId === qItem.id }"
              >
                <span class="t3-queue-idx mono">{{ qIdx + 1 }}</span>

                <span class="t3-queue-text" :title="qItem.prompt">{{ qItem.prompt }}</span>
                <span
                  v-if="editingQueueId === qItem.id"
                  class="ae-pill ae-pill--cyan"
                  style="font-size: 10px; padding: 1px 6px; flex-shrink: 0"
                >
                  editing
                </span>
                <span
                  v-else-if="qItem.waiting_for_infra"
                  class="ae-pill ae-pill--amber"
                  style="font-size: 10px; padding: 1px 6px; flex-shrink: 0"
                >
                  waiting for machine
                </span>
                <div class="t3-queue-actions">
                  <button
                    v-if="editingQueueId !== qItem.id"
                    type="button"
                    class="t3-queue-send-btn"
                    :disabled="sendingQueueId === qItem.id"
                    title="Interrupt current turn & send immediately"
                    @click="quickSendQueuedPrompt(qItem)"
                  >
                    <svg viewBox="0 0 16 16" width="11" height="11" fill="none" aria-hidden="true">
                      <path d="M9.2 1.8L3.8 9h4l-1 5.2L12.2 7h-4l1-5.2Z" stroke="currentColor" stroke-width="1.4" stroke-linejoin="round" />
                    </svg>
                    <span>{{ sendingQueueId === qItem.id ? 'Sending…' : 'Send now' }}</span>
                  </button>
                  <button
                    type="button"
                    class="t3-queue-icon-btn"
                    :class="{ 't3-queue-icon-btn--active': editingQueueId === qItem.id }"
                    :title="editingQueueId === qItem.id ? 'Cancel edit' : 'Edit queued prompt'"
                    :aria-label="editingQueueId === qItem.id ? 'Cancel edit' : 'Edit queued prompt'"
                    @click="editingQueueId === qItem.id ? cancelEditingQueued() : startEditQueuedPrompt(qItem)"
                  >
                    <svg viewBox="0 0 16 16" width="12" height="12" fill="none" aria-hidden="true">
                      <path d="M11.3 2.5a1.5 1.5 0 0 1 2.2 2.1l-7.2 7.3-3 .8.8-3 7.2-7.2Z" stroke="currentColor" stroke-width="1.35" stroke-linejoin="round" />
                    </svg>
                  </button>
                  <button
                    type="button"
                    class="t3-queue-icon-btn t3-queue-icon-btn--danger"
                    title="Revoke from queue"
                    aria-label="Revoke queued prompt"
                    @click="removeQueuedPrompt(qItem)"
                  >
                    <svg viewBox="0 0 16 16" width="12" height="12" fill="none" aria-hidden="true">
                      <path d="M4.5 4.5l7 7M11.5 4.5l-7 7" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" />
                    </svg>
                  </button>
                </div>
              </div>
            </div>
          </div>

          <form
            class="t3-composer-box"
            :class="{
              't3-composer-box--drag': dragOverComposer,
              't3-composer-box--editing': Boolean(editingQueuedTarget),
            }"
            @submit.prevent="sendPrompt(false)"
            @dragover="onComposerDragOver"
            @dragleave="onComposerDragLeave"
            @drop="onComposerDrop"
          >
            <!-- Messaging-App Style Edit Banner when Editing a Queued Message -->
            <div v-if="editingQueuedTarget" class="t3-edit-banner" role="status" aria-live="polite">
              <div class="t3-edit-banner__bar" aria-hidden="true" />
              <div class="t3-edit-banner__body">
                <div class="t3-edit-banner__label">
                  <svg viewBox="0 0 16 16" width="12" height="12" fill="none" aria-hidden="true">
                    <path d="M11.3 2.5a1.5 1.5 0 0 1 2.2 2.1l-7.2 7.3-3 .8.8-3 7.2-7.2Z" stroke="currentColor" stroke-width="1.4" stroke-linejoin="round" />
                  </svg>
                  <span>Editing queued message</span>
                </div>
                <div class="t3-edit-banner__preview">{{ editingQueuedTarget.originalText }}</div>
              </div>
              <button
                type="button"
                class="t3-edit-banner__close"
                title="Cancel edit (Esc)"
                aria-label="Cancel edit"
                @click="cancelEditingQueued"
              >
                <svg viewBox="0 0 16 16" width="13" height="13" fill="none" aria-hidden="true">
                  <path d="M4.5 4.5l7 7M11.5 4.5l-7 7" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" />
                </svg>
              </button>
            </div>

            <!-- Subtle /goal Command Hint Pill -->
            <div v-if="isTypingGoalCommand" class="t3-goal-hint-bar">
              <span class="t3-goal-hint-pill mono">/goal</span>
              <span class="t3-goal-hint-desc">
                Autonomous continuation loop · also supports <span class="mono">/goal pause</span>, <span class="mono">resume</span>, <span class="mono">stop</span>
              </span>
            </div>
            <!-- Pasted / Attached Image Thumbnails -->
            <div v-if="pastedImages.length > 0" class="t3-attach-strip">
              <div v-for="img in pastedImages" :key="img.id" class="t3-attach-thumb">
                <img
                  :src="img.dataUrl"
                  :alt="img.name"
                  class="t3-attach-thumb__img"
                  @click="lightboxImageUrl = img.dataUrl"
                />
                <button
                  type="button"
                  class="t3-attach-thumb__remove"
                  title="Remove image"
                  aria-label="Remove image"
                  @click="removePastedImage(img.id)"
                >
                  ×
                </button>
              </div>
            </div>

            <textarea
              ref="composerEl"
              v-model="promptText"
              rows="1"
              class="t3-composer-textarea"
              placeholder=""
              aria-label="Message"
              @focus="onComposerFocus"
              @keydown="onComposerKeydown"
              @paste="onComposerPaste"
              @input="autoResizeComposer"
            />

            <input
              ref="imageInputEl"
              type="file"
              accept="image/*"
              multiple
              style="display: none"
              @change="onImageFilePicked"
            />

            <div class="t3-composer-bar">
              <div class="t3-composer-bar__left">
                <button
                  type="button"
                  class="t3-dock-btn"
                  title="Attach image (or paste with Ctrl+V / drag & drop)"
                  aria-label="Attach image"
                  @click="triggerImagePicker"
                >
                  <svg viewBox="0 0 16 16" width="14" height="14" fill="none" aria-hidden="true">
                    <rect x="2" y="2.6" width="12" height="10.8" rx="2" stroke="currentColor" stroke-width="1.35" />
                    <circle cx="5.6" cy="6.1" r="1.1" fill="currentColor" />
                    <path d="M2.6 11.4l3.1-3 2.3 2.2 1.9-1.8 3.5 3.2" stroke="currentColor" stroke-width="1.3" stroke-linecap="round" stroke-linejoin="round" />
                  </svg>
                </button>

                <div v-if="!isAndroidMobile" class="voice-group">
                  <button
                    type="button"
                    class="t3-dock-btn"
                    :class="{
                      't3-dock-btn--rec': recordingVoice,
                      't3-dock-btn--proc': voiceProcessing && !recordingVoice,
                    }"
                    :title="
                      settings.voiceMode === 'hold'
                        ? `Hold to talk (${formatHotkeyLabel(settings.voiceHotkey)})`
                        : `Toggle voice (${formatHotkeyLabel(settings.voiceHotkey)})`
                    "
                    @pointerdown="onMicPointerDown"
                    @pointerup="onMicPointerUp"
                    @pointerleave="onMicPointerUp"
                    @pointercancel="onMicPointerUp"
                    @click="onMicClick"
                  >
                    <svg viewBox="0 0 16 16" width="14" height="14" fill="none">
                      <rect x="5.75" y="2" width="4.5" height="7.5" rx="2.25" stroke="currentColor" stroke-width="1.4" />
                      <path
                        d="M3.5 7.5a4.5 4.5 0 0 0 9 0M8 12v2.2"
                        stroke="currentColor"
                        stroke-width="1.4"
                        stroke-linecap="round"
                      />
                    </svg>
                  </button>

                  <button
                    type="button"
                    class="t3-hotkey-pill mono"
                    :class="{ 't3-hotkey-pill--open': showVoicePopover }"
                    title="Voice hotkey & Hold/Toggle mode"
                    @click="
                      showVoicePopover = !showVoicePopover;
                      capturingHotkey = false;
                    "
                  >
                    <span>{{ settings.voiceMode === 'hold' ? 'Hold' : 'Toggle' }}</span>
                    <span class="t3-hotkey-kbd">{{ formatHotkeyLabel(settings.voiceHotkey) }}</span>
                  </button>

                  <!-- Voice Hotkey Settings Popover -->
                  <div v-if="showVoicePopover" class="voice-popover">
                    <div class="voice-popover__head">
                      <span>Voice Hotkey</span>
                      <button
                        type="button"
                        class="ae-btn ae-btn--ghost ae-btn--sm"
                        @click="
                          showVoicePopover = false;
                          capturingHotkey = false;
                        "
                      >
                        Done
                      </button>
                    </div>

                    <div class="voice-popover__row">
                      <span class="voice-popover__label">Mode</span>
                      <div class="ae-segmented">
                        <button
                          type="button"
                          class="ae-segmented__btn"
                          :class="{ 'ae-segmented__btn--active': settings.voiceMode === 'hold' }"
                          @click="settings.voiceMode = 'hold'"
                        >
                          Hold
                        </button>
                        <button
                          type="button"
                          class="ae-segmented__btn"
                          :class="{ 'ae-segmented__btn--active': settings.voiceMode === 'toggle' }"
                          @click="settings.voiceMode = 'toggle'"
                        >
                          Toggle
                        </button>
                      </div>
                    </div>

                    <div class="voice-popover__row">
                      <span class="voice-popover__label">Keybinding</span>
                      <button
                        type="button"
                        class="hotkey-capture-btn mono"
                        :class="{ 'hotkey-capture-btn--active': capturingHotkey }"
                        @click="capturingHotkey = !capturingHotkey"
                      >
                        {{
                          capturingHotkey
                            ? 'Press keys… (Esc)'
                            : formatHotkeyLabel(settings.voiceHotkey)
                        }}
                      </button>
                    </div>

                    <div class="voice-presets">
                      <button
                        v-for="preset in VOICE_HOTKEY_PRESETS"
                        :key="preset"
                        type="button"
                        class="voice-preset-chip mono"
                        :class="{ 'voice-preset-chip--active': settings.voiceHotkey === preset }"
                        @click="
                          settings.voiceHotkey = preset;
                          capturingHotkey = false;
                        "
                      >
                        {{ formatHotkeyLabel(preset) }}
                      </button>
                    </div>

                    <label class="voice-autosend">
                      <input v-model="settings.voiceAutoSend" type="checkbox" />
                      <span>Send automatically after speaking</span>
                    </label>
                  </div>
                </div>

                <span class="t3-dock-meta mono">{{ activeSession.runtime }}</span>
              </div>

              <div class="t3-composer-bar__right">
                <template v-if="editingQueuedTarget">
                  <button
                    type="button"
                    class="ae-btn ae-btn--ghost ae-btn--sm"
                    @click="cancelEditingQueued"
                  >
                    Cancel
                  </button>
                  <button
                    type="submit"
                    class="t3-send-btn t3-send-btn--save"
                    :disabled="!promptText.trim() || savingQueueEdit"
                    title="Save edited message (Enter)"
                    aria-label="Save edited message"
                  >
                    <svg viewBox="0 0 16 16" width="14" height="14" fill="none" aria-hidden="true">
                      <path
                        d="M3.2 8.4l3.1 3.1 6.5-6.8"
                        stroke="currentColor"
                        stroke-width="1.9"
                        stroke-linecap="round"
                        stroke-linejoin="round"
                      />
                    </svg>
                  </button>
                </template>
                <template v-else>
                <button
                  v-if="isSessionActivelyWorking && activeSession.entityId"
                  type="button"
                  class="t3-stop-btn"
                  :disabled="interrupting"
                  title="Interrupt current turn (Esc)"
                  @click="interruptActiveSession()"
                >
                  <span class="t3-stop-square" />
                  <span>{{ interrupting ? 'Stopping' : 'Stop' }}</span>
                </button>

                <button
                  v-if="
                    isSessionActivelyWorking &&
                    activeSession.entityId &&
                    (promptText.trim() || pastedImages.length > 0)
                  "
                  type="button"
                  class="t3-quick-send-btn"
                  :disabled="uploadingImages"
                  title="Interrupt current turn & send immediately (Ctrl+Enter)"
                  @click="sendPrompt(true)"
                >
                  <svg viewBox="0 0 16 16" width="12" height="12" fill="none" aria-hidden="true">
                    <path d="M9.2 1.8L3.8 9h4l-1 5.2L12.2 7h-4l1-5.2Z" stroke="currentColor" stroke-width="1.45" stroke-linejoin="round" />
                  </svg>
                  <span class="t3-quick-send-label">{{ uploadingImages ? 'Uploading…' : 'Send now' }}</span>
                  <span class="t3-quick-send-short">{{ uploadingImages ? '…' : 'Now' }}</span>
                </button>

                <button
                  v-if="promptText.trim() || pastedImages.length > 0 || !isSessionActivelyWorking"
                  type="submit"
                  class="t3-send-btn"
                  :class="{ 't3-send-btn--queue': isSessionActivelyWorking }"
                  :disabled="(!promptText.trim() && pastedImages.length === 0) || uploadingImages"
                  :title="isSessionActivelyWorking ? 'Queue follow-up (Enter)' : 'Send message (Enter)'"
                >
                  <svg viewBox="0 0 16 16" width="14" height="14" fill="none">
                    <path
                      d="M8 12.5V3.5M8 3.5L4.2 7.3M8 3.5L11.8 7.3"
                      stroke="currentColor"
                      stroke-width="1.75"
                      stroke-linecap="round"
                      stroke-linejoin="round"
                    />
                  </svg>
                </button>
                </template>
              </div>
            </div>
          </form>
        </div>
        </div>

        <!-- Clean Centered Empty State -->
        <div v-else class="stage-empty stage-layer stage-layer--active">
          <div v-if="isWorkspaceHydrating" class="stage-hydrating" role="status" aria-live="polite" aria-busy="true">
            <span class="stream-loading__spinner stream-loading__spinner--lg" aria-hidden="true" />
            <div class="stage-hydrating__title">Loading workspace…</div>
          </div>
          <div v-else class="empty-card">
            <template v-if="!activeProject">
              <h2 style="margin: 0; font-size: 18px; font-weight: 600">Select or Create a Project</h2>
              <p class="muted" style="margin: 6px 0 18px; font-size: 13px">
                Link GitHub repos and <span class="mono">lock-ai</span> sessions to each project.
              </p>
              <button type="button" class="ae-btn ae-btn--primary" @click="showProjectModal = true">
                + New Project
              </button>
            </template>
            <template v-else>
              <h2 style="margin: 0; font-size: 18px; font-weight: 600">{{ activeProject.name }}</h2>
              <p class="muted" style="margin: 6px 0 18px; font-size: 13px">
                Start an agent session or link a GitHub repo / <span class="mono">lock-ai</span> sandbox.
              </p>
              <div style="display: flex; gap: 8px; justify-content: center">
                <button type="button" class="ae-btn ae-btn--primary" @click="openSpawnModal()">
                  + Start Session
                </button>
                <button type="button" class="ae-btn" @click="showResourceModal = true">
                  + Link Resource
                </button>
              </div>
            </template>
          </div>
        </div>
        </div>
      </div>
    </section>

    <!-- Custom Session Context Menu (Right-click or Mobile Header Long-press) -->
    <Teleport to="body">
      <div
        v-if="sessionCtxMenu"
        class="ctx-backdrop"
        @click="closeSessionContextMenu"
        @contextmenu.prevent="closeSessionContextMenu"
      >
        <div
          class="ctx-menu"
          :style="{ left: `${sessionCtxMenu.x}px`, top: `${sessionCtxMenu.y}px` }"
          @click.stop
        >
          <div class="ctx-menu__header">
            <span class="ctx-menu__title">{{ sessionCtxMenu.session.label }}</span>
            <span class="ctx-menu__sub mono">
              {{ sessionCtxMenu.session.entityId || sessionCtxMenu.session.runtime }}
            </span>
          </div>

          <button type="button" class="ctx-item" @click="openRenameModal(sessionCtxMenu.session)">
            <span>Rename Session</span>
          </button>
          <button type="button" class="ctx-item" @click="ctxOpenMode('chat')">
            <span>Open in Chat</span>
          </button>
          <button
            v-if="sessionCtxMenu.session.entityId"
            type="button"
            class="ctx-item"
            @click="ctxOpenMode('tmux')"
          >
            <span>Open in Tmux</span>
          </button>
          <button
            v-if="sessionCtxMenu.session.entityId"
            type="button"
            class="ctx-item"
            @click="
              selectSession(sessionCtxMenu.session.key);
              showBgPanel = true;
              void fetchBackgroundActivity(sessionCtxMenu.session.entityId, false);
              closeSessionContextMenu();
            "
          >
            <span>Background Shells &amp; Subagents</span>
          </button>
          <button
            v-if="sessionCtxMenu.session.entityId && sessionCtxMenu.session.status === 'working'"
            type="button"
            class="ctx-item"
            @click="
              interruptActiveSession(sessionCtxMenu.session.entityId);
              closeSessionContextMenu();
            "
          >
            <span>Interrupt Turn</span>
          </button>
          <button
            v-if="sessionCtxMenu.session.entityId"
            type="button"
            class="ctx-item"
            :disabled="ctxBusyFork"
            @click="ctxForkSession"
          >
            <span>{{ ctxBusyFork ? 'Forking…' : 'Fork Session' }}</span>
          </button>
          <button
            v-if="sessionCtxMenu.session.entityId"
            type="button"
            class="ctx-item"
            @click="ctxSetAsDefaultSession"
          >
            <span>
              {{
                sessionCtxMenu.session.entityId === projectDefaultSessionId
                  ? 'Default Quick-Send Target ✓'
                  : 'Set as Default Quick-Send Target'
              }}
            </span>
          </button>

          <div class="ctx-sep" />

          <button
            v-if="sessionCtxMenu.session.entityId"
            type="button"
            class="ctx-item"
            @click="ctxCopyText('Session ID', sessionCtxMenu.session.entityId)"
          >
            <span>Copy Session ID</span>
          </button>
          <button
            v-if="sessionCtxMenu.session.entityId"
            type="button"
            class="ctx-item"
            @click="
              ctxCopyText(
                'tmux attach',
                `tmux attach -t ae-${sessionCtxMenu.session.entityId.toLowerCase()}`
              )
            "
          >
            <span>Copy tmux attach</span>
          </button>
          <button type="button" class="ctx-item" @click="ctxOpenAgentsConfig">
            <span>Inspect in Agents</span>
          </button>

          <template v-if="sessionCtxMenu.session.entityId">
            <div class="ctx-sep" />
            <button
              type="button"
              class="ctx-item ctx-item--danger"
              :disabled="ctxBusyShutdown"
              @click="ctxShutdownSession"
            >
              <span>{{ ctxBusyShutdown ? 'Shutting down…' : 'Shut Down Session' }}</span>
            </button>
          </template>
        </div>
      </div>
    </Teleport>

    <!-- Resource Detail Slide-Over Drawer (Click any linked resource) -->
    <Teleport to="body">
      <div
        v-if="inspectingResource"
        class="drawer-scrim"
        @click.self="inspectingResource = null"
      >
        <aside class="drawer-panel">
          <header class="drawer-head">
            <div>
              <div class="muted" style="font-size: 11px; text-transform: uppercase">
                {{ resourceKindTag(inspectingResource.kind) }}
              </div>
              <h2 style="margin: 2px 0 0; font-size: 16px">{{ inspectingResource.label }}</h2>
            </div>
            <button
              type="button"
              class="ae-btn ae-btn--ghost ae-btn--sm"
              @click="inspectingResource = null"
            >
              Close
            </button>
          </header>
          <div class="drawer-body">
            <div class="ae-field">
              <label class="ae-label">Target</label>
              <div class="target-box mono">{{ inspectingResource.target }}</div>
            </div>
            <div style="display: flex; gap: 8px; flex-wrap: wrap">
              <button
                v-if="isRepoResource(inspectingResource.kind)"
                type="button"
                class="ae-btn ae-btn--primary"
                @click="
                  openSpawnModal(inspectingResource.target);
                  inspectingResource = null;
                "
              >
                + Start Session with Repo
              </button>
              <button
                type="button"
                class="ae-btn ae-btn--danger"
                @click="unlinkResource(inspectingResource)"
              >
                Unlink Resource
              </button>
            </div>
          </div>
        </aside>
      </div>
    </Teleport>

    <!-- Link Resource Modal -->
    <Teleport to="body">
      <div v-if="showResourceModal" class="ae-scrim" @click.self="showResourceModal = false">
        <form class="ae-modal" @submit.prevent="submitLinkResource">
          <div class="ae-section-header">
            <h2 style="margin: 0; font-size: 16px">
              Link Resource to {{ activeProject?.name }}
            </h2>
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
              <label class="ae-label">
                {{
                  resourceForm.kind === 'github_repo' ||
                  resourceForm.kind === 'gitlab_repo' ||
                  resourceForm.kind === 'git_repo'
                    ? 'Repository URL'
                    : resourceForm.kind === 'lock_ai_sandbox'
                      ? 'Sandbox ID'
                      : resourceForm.kind === 'lock_ai_host'
                        ? 'Host ID'
                        : resourceForm.kind === 'tool'
                          ? 'Tool Name'
                          : 'URL'
                }}
              </label>
              <input
                v-model="resourceForm.target"
                type="text"
                class="ae-input mono"
                :placeholder="
                  resourceForm.kind === 'github_repo'
                    ? 'https://github.com/org/repo'
                    : resourceForm.kind === 'gitlab_repo'
                      ? 'https://gitlab.com/group/repo'
                      : resourceForm.kind === 'git_repo'
                        ? 'https://git.example.com/org/repo.git'
                        : resourceForm.kind === 'lock_ai_sandbox'
                          ? 'sbx-contract-a'
                          : resourceForm.kind === 'lock_ai_host'
                            ? 'pve-lockai-01'
                            : resourceForm.kind === 'tool'
                              ? 'invoice.create_draft'
                              : 'https://docs.example.com'
                "
                required
              />
            </div>
            <div class="ae-field">
              <label class="ae-label">Display Label (optional)</label>
              <input
                v-model="resourceForm.label"
                type="text"
                class="ae-input"
                placeholder="Auto-filled from target if blank"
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

    <!-- New Project Modal (with GitHub / GitLab / Local Git Hookup) -->
    <Teleport to="body">
      <div v-if="showProjectModal" class="ae-scrim" @click.self="showProjectModal = false">
        <form class="ae-modal project-modal-wide" @submit.prevent="submitProject">
          <div class="ae-section-header">
            <h2 style="margin: 0; font-size: 16px">New Project</h2>
            <button
              type="button"
              class="ae-btn ae-btn--ghost ae-btn--sm"
              @click="showProjectModal = false"
            >
              Close
            </button>
          </div>
          <div style="display: flex; flex-direction: column; gap: 12px">
            <div class="ae-field">
              <label class="ae-label">Project Name</label>
              <input
                v-model="projectForm.name"
                type="text"
                class="ae-input"
                placeholder="e.g. MetroDeck"
                required
              />
            </div>
            <div class="ae-field">
              <label class="ae-label">Notes (optional)</label>
              <textarea v-model="projectForm.description" class="ae-textarea" rows="2" />
            </div>

            <AeProjectGitFields
              v-model="projectGitForm"
              :project-name-hint="projectForm.name"
            />

            <div v-if="createProjectError" class="git-err-box">{{ createProjectError }}</div>

            <div style="display: flex; justify-content: flex-end; gap: 8px">
              <button type="button" class="ae-btn" @click="showProjectModal = false">Cancel</button>
              <button
                type="submit"
                class="ae-btn ae-btn--primary"
                :disabled="creatingProject"
              >
                {{
                  creatingProject
                    ? projectGitForm.mode === 'none'
                      ? 'Creating…'
                      : 'Setting up Git…'
                    : projectGitForm.mode === 'none'
                      ? 'Create'
                      : 'Create & Hook up Git'
                }}
              </button>
            </div>
          </div>
        </form>
      </div>
    </Teleport>

    <!-- Hook up Git to Existing Project Modal -->
    <Teleport to="body">
      <div v-if="showHookGitModal" class="ae-scrim" @click.self="showHookGitModal = false">
        <form class="ae-modal project-modal-wide" @submit.prevent="submitHookGit">
          <div class="ae-section-header">
            <h2 style="margin: 0; font-size: 16px">
              Hook up Git · {{ activeProject?.name }}
            </h2>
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
            <div v-if="hookGitError" class="git-err-box">{{ hookGitError }}</div>
            <div style="display: flex; justify-content: flex-end; gap: 8px">
              <button type="button" class="ae-btn" @click="showHookGitModal = false">Cancel</button>
              <button
                type="submit"
                class="ae-btn ae-btn--primary"
                :disabled="gitBusyAction === 'init'"
              >
                {{ gitBusyAction === 'init' ? 'Setting up Git…' : 'Hook up Git' }}
              </button>
            </div>
          </div>
        </form>
      </div>
    </Teleport>

    <!-- Spawn Session Modal (Reordered: Execution Mode Top -> Station + Options -> Runtime + Start Bottom) -->
    <Teleport to="body">
      <div v-if="showSpawnModal" class="ae-scrim" @click.self="showSpawnModal = false">
        <div class="ae-modal spawn-modal-quick" role="dialog" aria-modal="true" aria-label="New Session">
          <div class="ae-section-header">
            <div>
              <h2 style="margin: 0; font-size: 16px; font-weight: 650">
                New Session{{ activeProject ? ` · ${activeProject.name}` : '' }}
              </h2>
              <div class="muted" style="font-size: 12px; margin-top: 2px">
                Configure mode, machine, and agent runtime
              </div>
            </div>
            <button
              type="button"
              class="ae-btn ae-btn--ghost ae-btn--sm"
              @click="showSpawnModal = false"
            >
              Close
            </button>
          </div>

          <!-- 1. Execution Mode / YOLO Segmented Selector on TOP -->
          <div class="spawn-mode-box">
            <div class="spawn-env-row">
              <span class="spawn-env-label">Execution Mode</span>
              <div class="spawn-mode-seg" role="radiogroup" aria-label="Execution Mode">
                <button
                  type="button"
                  class="spawn-mode-btn"
                  :class="{ 'spawn-mode-btn--active': spawnForm.permission_mode === 'default' }"
                  @click="setSpawnPermissionMode('default')"
                >
                  Default
                </button>
                <button
                  type="button"
                  class="spawn-mode-btn"
                  :class="{ 'spawn-mode-btn--active': spawnForm.permission_mode === 'auto' }"
                  @click="setSpawnPermissionMode('auto')"
                >
                  Auto
                </button>
                <button
                  type="button"
                  class="spawn-mode-btn"
                  :class="{
                    'spawn-mode-btn--active spawn-mode-btn--yolo': spawnForm.permission_mode === 'yolo',
                  }"
                  @click="setSpawnPermissionMode('yolo')"
                >
                  YOLO
                </button>
              </div>
            </div>
            <div class="spawn-env-hint mono">
              {{
                spawnForm.permission_mode === 'yolo'
                  ? 'Bypass all permission prompts automatically'
                  : spawnForm.permission_mode === 'auto'
                    ? 'Auto-approve safe actions; prompt only when needed'
                    : 'Prompt before running privileged tools or edits'
              }}
            </div>
          </div>

          <!-- 2. Target Station / VM & Environment Selector -->
          <div
            v-if="spawnTargetOptions.length > 1 || crossBoundaryEnvAvailable"
            class="spawn-env-box"
          >
            <div v-if="spawnTargetOptions.length > 1" class="spawn-env-row">
              <span class="spawn-env-label">Target Machine</span>
              <div style="display: flex; align-items: center; gap: 6px; flex: 1; justify-content: flex-end; min-width: 0">
                <select
                  v-model="spawnForm.target_key"
                  class="ae-select spawn-env-select"
                  aria-label="Target Machine or Host"
                  style="max-width: 290px; width: 100%"
                >
                  <template v-if="spawnOrchestratorTargets.length > 0">
                    <optgroup v-if="spawnDirectTargets.length > 0" label="Direct Machines">
                      <option v-for="t in spawnDirectTargets" :key="t.key" :value="t.key">
                        {{ t.isDefault ? '★ ' : '' }}{{ t.label }} ({{ t.detail }})
                      </option>
                    </optgroup>
                    <optgroup label="VM Orchestrators">
                      <option v-for="t in spawnOrchestratorTargets" :key="t.key" :value="t.key">
                        {{ t.isDefault ? '★ ' : '' }}{{ t.label }} ({{ t.detail }})
                      </option>
                    </optgroup>
                  </template>
                  <template v-else>
                    <option v-for="t in spawnTargetOptions" :key="t.key" :value="t.key">
                      {{ t.isDefault ? '★ ' : '' }}{{ t.label }} ({{ t.detail }})
                    </option>
                  </template>
                </select>
              </div>
            </div>

            <!-- Execution mode badge: Direct Host / Machine vs VM Orchestrator -->
            <div
              v-if="spawnTargetOptions.length > 1 && selectedSpawnTarget.key !== 'none' && !selectedSpawnInfraOffline"
              class="spawn-target-role-row"
            >
              <span
                class="spawn-target-role-pill"
                :class="`spawn-target-role-pill--${selectedSpawnTargetRoleMeta.tone}`"
              >
                {{ selectedSpawnTargetRoleMeta.badge }}
              </span>
              <span class="spawn-env-hint">{{ selectedSpawnTargetRoleMeta.summary }}</span>
            </div>

            <!-- Offline warning for unreachable remote Station -->
            <div
              v-if="selectedSpawnInfraOffline"
              class="spawn-offline-warn"
            >
              <span><strong>{{ selectedSpawnInfraOffline.label }}</strong> is offline</span>
              <button
                type="button"
                class="ae-btn ae-btn--sm"
                :disabled="probingOfflineInfra"
                @click="retryOfflineInfraProbe(selectedSpawnInfraOffline.infra_id)"
              >
                {{ probingOfflineInfra ? 'Probing…' : 'Retry' }}
              </button>
            </div>

            <!-- Remote Managed Station: pick Auto new VM, Shared Host, or an existing VM/Environment -->
            <div
              v-else-if="selectedSpawnTarget.kind === 'infra'"
              class="spawn-env-row"
            >
              <span class="spawn-env-label">
                {{ selectedSpawnTarget.targetRole === 'vm_orchestrator' ? 'VM / Env' : 'Run In' }}
              </span>
              <div style="display: flex; align-items: center; gap: 6px; flex: 1; justify-content: flex-end; min-width: 0">
                <select
                  v-model="spawnForm.sandbox_id"
                  class="ae-select spawn-env-select"
                  aria-label="VM or Environment on target Machine"
                  style="max-width: 256px; width: 100%"
                >
                  <option value="">
                    {{
                      selectedSpawnTarget.targetRole === 'vm_orchestrator'
                        ? `Negotiate new VM (Auto${selectedSpawnTarget.allocationMode ? ` · ${selectedSpawnTarget.allocationMode}` : ''})`
                        : `${selectedSpawnTarget.label} (Shared Host)`
                    }}
                  </option>
                  <option v-if="selectedSpawnTarget.targetRole === 'vm_orchestrator'" value="host-default">
                    Shared Host (direct)
                  </option>
                  <option v-for="env in spawnSubVmOptions" :key="env.id" :value="env.id">
                    {{ env.label }}
                  </option>
                </select>
                <button
                  type="button"
                  class="ae-btn ae-btn--ghost ae-btn--sm"
                  style="padding: 3px 7px; min-width: 28px"
                  title="Refresh VMs on this Machine"
                  :disabled="loadingSpawnInfraEnvs"
                  @click="loadSpawnInfraEnvs(selectedSpawnTarget.id)"
                >
                  {{ loadingSpawnInfraEnvs ? '…' : '↻' }}
                </button>
              </div>
            </div>
            <div
              v-if="selectedSpawnTarget.kind === 'infra' && spawnInfraEnvsWarning"
              class="spawn-env-hint mono"
              style="color: var(--ae-amber, #f59e0b)"
            >
              {{ spawnInfraEnvsWarning }}
            </div>

            <!-- Registered Direct Host / VM Orchestrator: pick Auto new VM/sandbox or existing sandbox -->
            <div
              v-if="selectedSpawnTarget.kind === 'host'"
              class="spawn-env-row"
            >
              <span class="spawn-env-label">
                {{ selectedSpawnTarget.targetRole === 'vm_orchestrator' ? 'VM / Sandbox' : 'Sandbox' }}
              </span>
              <select
                v-model="spawnForm.sandbox_id"
                class="ae-select spawn-env-select"
                aria-label="Sandbox on target Host"
                style="max-width: 290px; width: 100%"
              >
                <option value="">
                  {{
                    selectedSpawnTarget.targetRole === 'vm_orchestrator'
                      ? 'Negotiate new VM / Sandbox (Auto)'
                      : 'New Sandbox (Auto)'
                  }}
                </option>
                <option v-for="sb in spawnSubVmOptions" :key="sb.id" :value="sb.id">
                  {{ sb.label }}
                </option>
              </select>
            </div>

            <!-- Local PC Cross-Boundary Execution Environment Selector (WSL ↔ Windows) -->
            <template v-if="selectedSpawnTarget.kind === 'local' && crossBoundaryEnvAvailable">
              <div class="spawn-env-row">
                <span class="spawn-env-label">Environment</span>
                <div class="spawn-env-seg" role="group" aria-label="Session execution environment">
                  <template v-if="hostEnv?.daemon_os === 'wsl'">
                    <button
                      type="button"
                      class="spawn-env-btn"
                      :class="{ 'spawn-env-btn--active': spawnForm.execution_target === 'native' }"
                      @click="spawnForm.execution_target = 'native'"
                    >
                      WSL{{ hostEnv.current_wsl_distro ? ` (${hostEnv.current_wsl_distro})` : '' }}
                    </button>
                    <button
                      type="button"
                      class="spawn-env-btn"
                      :class="{ 'spawn-env-btn--active': spawnForm.execution_target === 'windows' }"
                      @click="spawnForm.execution_target = 'windows'"
                    >
                      Windows Host
                    </button>
                  </template>
                  <template v-else-if="hostEnv?.daemon_os === 'windows'">
                    <button
                      type="button"
                      class="spawn-env-btn"
                      :class="{ 'spawn-env-btn--active': spawnForm.execution_target === 'native' }"
                      @click="spawnForm.execution_target = 'native'"
                    >
                      Windows
                    </button>
                    <button
                      type="button"
                      class="spawn-env-btn"
                      :class="{ 'spawn-env-btn--active': spawnForm.execution_target === 'wsl' }"
                      @click="
                        spawnForm.execution_target = 'wsl';
                        if (!spawnForm.execution_distro && hostEnv.wsl_distros.length > 0) {
                          spawnForm.execution_distro = hostEnv.wsl_distros[0];
                        }
                      "
                    >
                      WSL Linux
                    </button>
                  </template>
                </div>
              </div>

              <div
                v-if="
                  hostEnv?.daemon_os === 'windows' &&
                  spawnForm.execution_target === 'wsl' &&
                  hostEnv.wsl_distros.length > 1
                "
                class="spawn-env-distro"
              >
                <label class="spawn-env-hint">Distro:</label>
                <select v-model="spawnForm.execution_distro" class="ae-select spawn-env-select">
                  <option v-for="d in hostEnv.wsl_distros" :key="d" :value="d">{{ d }}</option>
                </select>
              </div>

              <div v-if="spawnForm.execution_target === 'windows' && hostEnv?.daemon_os === 'wsl'" class="spawn-env-hint mono">
                <template v-if="windowsDetectedCliNames.length > 0">
                  Windows ready: {{ windowsDetectedCliNames.join(', ') }}
                </template>
                <template v-else>
                  Bridging to Windows Host via PowerShell
                </template>
              </div>
              <div v-else-if="spawnForm.execution_target === 'wsl' && hostEnv?.daemon_os === 'windows'" class="spawn-env-hint mono">
                WSL{{ spawnForm.execution_distro ? ` · ${spawnForm.execution_distro}` : '' }}
              </div>
            </template>
          </div>

          <!-- Collapsible Options & Advanced (Includes Model & Reasoning Effort) -->
          <div class="spawn-opts-wrap">
            <button
              type="button"
              class="spawn-opts-toggle"
              :aria-expanded="showSpawnOptions"
              @click="showSpawnOptions = !showSpawnOptions"
            >
              <svg
                viewBox="0 0 12 12"
                width="10"
                height="10"
                fill="none"
                class="t3-chevron"
                :class="{ 't3-chevron--open': showSpawnOptions }"
                aria-hidden="true"
              >
                <path d="M4.2 2.5L7.8 6L4.2 9.5" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round" />
              </svg>
              <span>Options &amp; Advanced</span>
              <span class="spawn-opts-summary mono">
                {{ spawnForm.name || 'auto' }}{{ spawnSeedShortLabel ? ` · ${spawnSeedShortLabel}` : '' }}{{ spawnForm.claude_effort || spawnForm.agy_effort ? ` · ${spawnForm.claude_effort || spawnForm.agy_effort}` : '' }}{{ spawnForm.initial_prompt.trim() ? ' · prompt' : '' }}
              </span>
            </button>

            <div v-if="showSpawnOptions" class="spawn-opts-body">
              <!-- Model Version & Reasoning Effort (Inside Collapsible Advanced) -->
              <div class="spawn-model-box">
                <div class="spawn-model-row">
                  <span class="spawn-model-tag spawn-model-tag--amber">Claude</span>
                  <select
                    v-model="spawnForm.claude_model"
                    class="ae-select spawn-model-select"
                    aria-label="Claude model version"
                  >
                    <option v-for="m in CLAUDE_MODEL_OPTIONS" :key="m.value" :value="m.value">
                      {{ m.value ? m.label : 'Model: Default' }}
                    </option>
                  </select>
                  <select
                    v-model="spawnForm.claude_effort"
                    class="ae-select spawn-effort-select"
                    aria-label="Claude reasoning effort"
                  >
                    <option v-for="e in CLAUDE_EFFORT_OPTIONS" :key="e.value" :value="e.value">
                      {{ e.value ? `Effort: ${e.label}` : 'Effort: Default' }}
                    </option>
                  </select>
                </div>
                <div class="spawn-model-row">
                  <span class="spawn-model-tag spawn-model-tag--indigo">AGY</span>
                  <select
                    v-model="spawnForm.agy_model"
                    class="ae-select spawn-model-select"
                    aria-label="AGY model version"
                  >
                    <option v-for="m in AGY_MODEL_OPTIONS" :key="m.value" :value="m.value">
                      {{ m.value ? m.label : 'Model: Default' }}
                    </option>
                  </select>
                  <select
                    v-model="spawnForm.agy_effort"
                    class="ae-select spawn-effort-select"
                    aria-label="AGY reasoning effort"
                  >
                    <option v-for="e in AGY_EFFORT_OPTIONS" :key="e.value" :value="e.value">
                      {{ e.value ? `Effort: ${e.label}` : 'Effort: Default' }}
                    </option>
                  </select>
                </div>
              </div>

              <div class="ae-grid-2">
                <div class="ae-field">
                  <label class="ae-label">Session Name (optional)</label>
                  <input
                    v-model="spawnForm.name"
                    type="text"
                    class="ae-input"
                    placeholder="Auto-filled"
                  />
                </div>
                <div class="ae-field">
                  <label class="ae-label">Role (optional)</label>
                  <input v-model="spawnForm.role" type="text" class="ae-input" placeholder="worker" />
                </div>
              </div>

              <div v-if="allAiConnectedIntegrations.length > 0" class="ae-field">
                <label class="ae-label">Account (optional)</label>
                <select v-model="spawnForm.integration_id" class="ae-select">
                  <option value="">Default account for chosen agent</option>
                  <option v-for="intg in allAiConnectedIntegrations" :key="intg.id" :value="intg.id">
                    [{{ formatKind(intg.provider) }}]
                    {{
                      intg.account_label ||
                      (intg.credential_hint && !/^oauth(\s*\(.*\))?$/i.test(intg.credential_hint.trim())
                        ? intg.credential_hint
                        : intg.name)
                    }}
                  </option>
                </select>
              </div>

              <div class="ae-field">
                <label class="ae-label">
                  {{
                    selectedSpawnTarget.kind === 'local'
                      ? 'Local Workspace Path / Repo (optional)'
                      : `Remote Path or Git Repo on ${selectedSpawnTarget.label} (optional)`
                  }}
                </label>
                <input
                  v-model="spawnForm.workspace_seed"
                  type="text"
                  class="ae-input mono"
                  :placeholder="
                    selectedSpawnTarget.kind === 'local'
                      ? 'Pre-filled from project'
                      : 'https://github.com/org/repo.git or ~/projects/repo'
                  "
                  @input="spawnSeedManuallyEdited = true"
                />
                <div
                  v-if="spawnSeedLooksLocalOnRemote"
                  style="display: flex; align-items: center; justify-content: space-between; gap: 6px; margin-top: 4px; font-size: 11px; color: var(--ae-amber, #f59e0b)"
                >
                  <span>Desktop path won't exist on {{ selectedSpawnTarget.label }}</span>
                  <button
                    type="button"
                    class="ae-btn ae-btn--ghost ae-btn--xs"
                    @click="
                      spawnForm.workspace_seed = resolveDefaultWorkspaceSeedForTarget(selectedSpawnTarget);
                      spawnSeedManuallyEdited = false;
                    "
                  >
                    {{ activeProjectRemoteRepoUrl ? 'Use Git URL' : 'Clear' }}
                  </button>
                </div>
              </div>

              <div class="ae-field">
                <label class="ae-label">Custom Command (optional, for Custom Shell)</label>
                <input
                  v-model="spawnForm.customRuntime"
                  type="text"
                  class="ae-input mono"
                  placeholder="shell"
                />
              </div>

              <div class="ae-field">
                <label class="ae-label">First Prompt (optional)</label>
                <textarea
                  v-model="spawnForm.initial_prompt"
                  class="ae-textarea"
                  rows="2"
                  placeholder="What should this agent work on?"
                />
              </div>
            </div>
          </div>

          <!-- 3. Agent Runtime Cards & Start Session Submit at the BOTTOM -->
          <div class="spawn-bottom-area">
            <div class="spawn-agent-grid">
              <button
                v-for="opt in SPAWN_AGENT_OPTIONS"
                :key="opt.id"
                type="button"
                class="spawn-agent-card"
                :class="[
                  `spawn-agent-card--${opt.accent}`,
                  {
                    'spawn-agent-card--selected': selectedSpawnRuntime === opt.id,
                    'spawn-agent-card--busy': spawningRuntime === opt.id,
                  },
                ]"
                :disabled="Boolean(spawningRuntime) || Boolean(selectedSpawnInfraOffline)"
                @click="selectedSpawnRuntime = opt.id"
                @dblclick="spawnWithRuntime(opt.id)"
              >
                <div class="spawn-agent-icon" :class="`spawn-agent-icon--${opt.accent}`" aria-hidden="true">
                  <!-- AGY Spark Icon -->
                  <svg v-if="opt.id === 'agy'" viewBox="0 0 20 20" width="18" height="18" fill="none">
                    <path
                      d="M10 2.2l2.1 5.7 5.7 2.1-5.7 2.1L10 17.8l-2.1-5.7-5.7-2.1 5.7-2.1L10 2.2Z"
                      stroke="currentColor"
                      stroke-width="1.5"
                      stroke-linejoin="round"
                    />
                  </svg>
                  <!-- Claude Sunburst Icon -->
                  <svg v-else-if="opt.id === 'claude'" viewBox="0 0 20 20" width="18" height="18" fill="none">
                    <path
                      d="M10 2.5v15M2.5 10h15M4.7 4.7l10.6 10.6M15.3 4.7L4.7 15.3"
                      stroke="currentColor"
                      stroke-width="1.6"
                      stroke-linecap="round"
                    />
                  </svg>
                  <!-- Codex Code Icon -->
                  <svg v-else-if="opt.id === 'codex'" viewBox="0 0 20 20" width="18" height="18" fill="none">
                    <path
                      d="M7 5.5L2.8 10 7 14.5M13 5.5L17.2 10 13 14.5M11.2 4.2L8.8 15.8"
                      stroke="currentColor"
                      stroke-width="1.55"
                      stroke-linecap="round"
                      stroke-linejoin="round"
                    />
                  </svg>
                  <!-- Custom Terminal Icon -->
                  <svg v-else viewBox="0 0 20 20" width="18" height="18" fill="none">
                    <path
                      d="M3.5 6l4.2 4-4.2 4M10 14h6.5"
                      stroke="currentColor"
                      stroke-width="1.6"
                      stroke-linecap="round"
                      stroke-linejoin="round"
                    />
                  </svg>
                </div>

                <div class="spawn-agent-info">
                  <div class="spawn-agent-title">
                    <span>{{ opt.title }}</span>
                    <span v-if="spawningRuntime === opt.id" class="spawn-agent-creating mono">Starting…</span>
                    <span
                      v-else-if="spawnWindowsCliHint(opt.id)"
                      class="spawn-win-chip mono"
                      :class="{ 'spawn-win-chip--ready': spawnWindowsCliHint(opt.id)?.endsWith('.exe') }"
                    >
                      {{ spawnWindowsCliHint(opt.id) }}
                    </span>
                  </div>
                </div>
              </button>
            </div>

            <button
              type="button"
              class="ae-btn ae-btn--primary spawn-start-btn"
              :disabled="Boolean(spawningRuntime) || Boolean(selectedSpawnInfraOffline)"
              @click="spawnWithRuntime(selectedSpawnRuntime)"
            >
              {{
                spawningRuntime
                  ? 'Starting Session…'
                  : `Start ${SPAWN_AGENT_OPTIONS.find((o) => o.id === selectedSpawnRuntime)?.title ?? 'Session'}`
              }}
            </button>
          </div>
        </div>
      </div>
    </Teleport>

    <!-- Rename Session Modal -->
    <Teleport to="body">
      <div v-if="showRenameModal" class="ae-scrim" @click.self="showRenameModal = false">
        <form class="ae-modal rename-modal" @submit.prevent="submitRenameSession">
          <div class="ae-section-header">
            <h2 style="margin: 0; font-size: 16px">Rename Session</h2>
            <button
              type="button"
              class="ae-btn ae-btn--ghost ae-btn--sm"
              @click="showRenameModal = false"
            >
              Close
            </button>
          </div>
          <div class="ae-field">
            <label class="ae-label">Session Name</label>
            <input
              v-model="renameDraft"
              type="text"
              class="ae-input"
              placeholder="Session name"
              required
              autofocus
            />
          </div>
          <div style="display: flex; justify-content: flex-end; gap: 8px; margin-top: 12px">
            <button type="button" class="ae-btn" @click="showRenameModal = false">Cancel</button>
            <button
              type="submit"
              class="ae-btn ae-btn--primary"
              :disabled="renamingSession || !renameDraft.trim()"
            >
              {{ renamingSession ? 'Saving…' : 'Save Name' }}
            </button>
          </div>
        </form>
      </div>
    </Teleport>

    <!-- Quick 1-Tap Spec Notepad Slide-Over Drawer -->
    <Teleport to="body">
      <div
        v-if="showNotesDrawer"
        class="drawer-scrim"
        @click.self="showNotesDrawer = false"
      >
        <aside class="drawer-panel notepad-drawer" aria-label="Quick Spec Notepad">
          <header class="drawer-head notepad-drawer__head">
            <div class="notepad-drawer__title-group">
              <div class="notepad-drawer__eyebrow mono">SPEC NOTEPAD</div>
              <div class="notepad-drawer__file-bar">
                <select
                  :value="notepadSelectedPath"
                  class="ae-select notepad-file-select mono"
                  aria-label="Select note or spec file"
                  @change="loadNotepadFile(($event.target as HTMLSelectElement).value)"
                >
                  <option
                    v-if="!notepadFiles.some((f) => f.rel_path === 'Scratchpad.md')"
                    value="Scratchpad.md"
                  >
                    Scratchpad.md
                  </option>
                  <option v-for="f in notepadFiles" :key="f.rel_path" :value="f.rel_path">
                    {{ f.rel_path }}
                  </option>
                </select>
              </div>
            </div>
            <div class="notepad-drawer__head-actions">
              <button
                type="button"
                class="ae-btn ae-btn--ghost ae-btn--sm"
                @click="
                  showNotesDrawer = false;
                  router.push('/projects');
                "
              >
                Full Notes
              </button>
              <button
                type="button"
                class="ae-btn ae-btn--ghost ae-btn--sm"
                @click="showNotesDrawer = false"
              >
                Close
              </button>
            </div>
          </header>

          <div class="notepad-toolbar">
            <div class="ae-segmented">
              <button
                type="button"
                class="ae-segmented__btn"
                :class="{ 'ae-segmented__btn--active': notepadMode === 'edit' }"
                @click="notepadMode = 'edit'"
              >
                Edit
              </button>
              <button
                type="button"
                class="ae-segmented__btn"
                :class="{ 'ae-segmented__btn--active': notepadMode === 'preview' }"
                @click="notepadMode = 'preview'"
              >
                Preview
              </button>
            </div>

            <div class="notepad-toolbar__right">
              <span v-if="notepadDirty" class="notepad-dirty-pill mono">unsaved</span>
              <button
                type="button"
                class="ae-btn ae-btn--primary ae-btn--sm"
                :disabled="notepadSaving || !notepadDirty"
                @click="saveNotepadFile"
              >
                {{ notepadSaving ? 'Saving…' : 'Save' }}
              </button>
            </div>
          </div>

          <div v-if="notepadError" class="notepad-error">{{ notepadError }}</div>

          <div class="notepad-body">
            <div v-if="notepadLoading" class="notepad-loading muted">Loading note…</div>
            <textarea
              v-else-if="notepadMode === 'edit'"
              v-model="notepadContent"
              class="notepad-editor mono"
              placeholder="Write project specs, scratchpad notes, or requirements…"
              @keydown.ctrl.s.prevent="saveNotepadFile"
              @keydown.meta.s.prevent="saveNotepadFile"
            />
            <div v-else class="notepad-preview">
              <AeMarkdown
                v-if="notepadContent.trim()"
                :text="notepadContent"
              />
              <div v-else class="muted" style="font-size: 12.5px">Empty note. Switch to Edit to write.</div>
            </div>
          </div>
        </aside>
      </div>
    </Teleport>

    <!-- Click-to-Zoom Image Attachment Lightbox -->
    <Teleport to="body">
      <div
        v-if="lightboxImageUrl"
        class="t3-lightbox"
        @click.self="lightboxImageUrl = null"
      >
        <button
          type="button"
          class="t3-lightbox__close"
          aria-label="Close image preview"
          @click="lightboxImageUrl = null"
        >
          ×
        </button>
        <img :src="lightboxImageUrl" alt="Attachment preview" class="t3-lightbox__img" />
      </div>
    </Teleport>
    </div>
  </div>
</template>

<style scoped>
.work-root {
  height: 100%;
  display: flex;
  flex-direction: column;
  min-height: 0;
  background: var(--ae-bg-canvas);
}

/* Chrome-style Pinned Project Tabs Strip */
.project-tabbar {
  height: 36px;
  min-height: 36px;
  background: var(--ae-bg-chrome);
  border-bottom: 1px solid var(--ae-border-subtle);
  display: flex;
  align-items: flex-end;
  justify-content: space-between;
  padding: 4px 8px 0 8px;
  gap: 8px;
  flex-shrink: 0;
}

.project-tabbar__tabs {
  display: flex;
  align-items: flex-end;
  gap: 2px;
  min-width: 0;
  flex: 1;
  overflow-x: auto;
  scrollbar-width: none;
}

.project-tabbar__tabs::-webkit-scrollbar {
  display: none;
}

.chrome-tab {
  position: relative;
  height: 31px;
  max-width: 210px;
  min-width: 96px;
  padding: 0 12px;
  border: 1px solid transparent;
  border-bottom: none;
  border-radius: 8px 8px 0 0;
  background: transparent;
  color: var(--ae-text-secondary);
  font-size: 12px;
  font-weight: 500;
  display: inline-flex;
  align-items: center;
  gap: 7px;
  cursor: pointer;
  flex-shrink: 0;
  transition: background var(--ae-duration-fast) var(--ae-ease-standard),
    color var(--ae-duration-fast) var(--ae-ease-standard);
}

.chrome-tab:hover:not(.chrome-tab--active) {
  background: var(--ae-bg-hover);
  color: var(--ae-text-primary);
}

.chrome-tab--active {
  background: var(--ae-bg-canvas);
  border-color: var(--ae-border-subtle);
  color: var(--ae-text-primary);
  font-weight: 600;
  margin-bottom: -1px;
  padding-bottom: 1px;
}

.chrome-tab__dot {
  flex-shrink: 0;
}

.chrome-tab__name {
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.chrome-tab__count {
  font-size: 10px;
  padding: 0 5px;
  border-radius: 99px;
  background: var(--ae-bg-sunken);
  color: var(--ae-text-muted);
  flex-shrink: 0;
}

.chrome-tab-add {
  width: 26px;
  height: 26px;
  margin: 0 0 3px 4px;
  border-radius: 6px;
  border: none;
  background: transparent;
  color: var(--ae-text-muted);
  font-size: 16px;
  line-height: 1;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  cursor: pointer;
  flex-shrink: 0;
}

.chrome-tab-add:hover {
  background: var(--ae-bg-hover);
  color: var(--ae-text-primary);
}

.tab-pin-btn {
  width: 26px;
  height: 26px;
  margin-bottom: 4px;
  border-radius: 6px;
  border: 1px solid transparent;
  background: transparent;
  color: var(--ae-text-muted);
  display: inline-flex;
  align-items: center;
  justify-content: center;
  cursor: pointer;
  flex-shrink: 0;
}

.tab-pin-btn:hover {
  background: var(--ae-bg-hover);
  color: var(--ae-text-primary);
}

.tab-pin-btn--pinned {
  color: var(--ae-accent-primary);
  background: var(--ae-accent-primary-soft);
  border-color: var(--ae-accent-border);
}

.work-canvas {
  position: relative;
  flex: 1;
  display: flex;
  min-height: 0;
  overflow: hidden;
  background: var(--ae-bg-canvas);
}

.mobile-rail-scrim {
  display: none;
}

/* Slim Project-Scoped Rail */
.session-rail {
  width: 236px;
  flex-shrink: 0;
  background: var(--ae-bg-rail);
  border-right: 1px solid var(--ae-border-subtle);
  display: flex;
  flex-direction: column;
  min-height: 0;
}

.project-picker-bar {
  height: 44px;
  padding: 0 8px;
  border-bottom: 1px solid var(--ae-border-subtle);
  display: flex;
  align-items: center;
  gap: 6px;
  flex-shrink: 0;
}

.project-select {
  flex: 1;
  min-width: 0;
  height: 28px;
  padding: 0 8px;
  border-radius: 5px;
  border: 1px solid var(--ae-border-subtle);
  background: var(--ae-bg-surface);
  color: var(--ae-text-primary);
  font-size: 12.5px;
  font-weight: 600;
  cursor: pointer;
}

.project-select:focus {
  outline: none;
  border-color: var(--ae-accent-primary);
}

.project-empty-btn {
  flex: 1;
  height: 28px;
  border-radius: 5px;
  border: 1px dashed var(--ae-border-default);
  background: transparent;
  color: var(--ae-accent-primary);
  font-size: 12px;
  font-weight: 600;
  cursor: pointer;
}

.rail-add-btn {
  width: 26px;
  height: 26px;
  border-radius: 5px;
  border: 1px solid var(--ae-border-subtle);
  background: transparent;
  color: var(--ae-text-secondary);
  font-size: 15px;
  line-height: 1;
  cursor: pointer;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  flex-shrink: 0;
}

.rail-add-btn:hover {
  background: var(--ae-bg-hover);
  color: var(--ae-text-primary);
}

.rail-scroll {
  flex: 1;
  overflow-y: auto;
  padding: 10px 6px;
  display: flex;
  flex-direction: column;
  gap: 16px;
}

.rail-section {
  display: flex;
  flex-direction: column;
  gap: 4px;
}

.rail-section__head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  padding: 0 6px 2px;
}

.rail-heading {
  font-size: 11px;
  font-weight: 600;
  text-transform: uppercase;
  letter-spacing: 0.06em;
  color: var(--ae-text-muted);
}

.rail-mini-btn {
  width: 20px;
  height: 20px;
  border-radius: 4px;
  border: none;
  background: transparent;
  color: var(--ae-text-muted);
  font-size: 14px;
  line-height: 1;
  cursor: pointer;
  display: inline-flex;
  align-items: center;
  justify-content: center;
}

.rail-mini-btn:hover {
  background: var(--ae-bg-hover);
  color: var(--ae-text-primary);
}

.orch-spawn-pill {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  height: 21px;
  padding: 0 7px;
  border-radius: var(--ae-radius-full);
  border: 1px solid var(--ae-violet-border);
  background: var(--ae-violet-bg);
  color: var(--ae-violet-fg);
  font-size: 10.5px;
  font-weight: 600;
  cursor: pointer;
  transition: all var(--ae-duration-instant) var(--ae-ease-standard);
}

.orch-spawn-pill:hover:not(:disabled) {
  filter: brightness(1.1);
}

.orch-spawn-pill:disabled {
  opacity: 0.6;
  cursor: default;
}

.session-row--orchestrator {
  border: 1px solid var(--ae-violet-border);
  background: color-mix(in srgb, var(--ae-violet-bg) 55%, transparent);
}

.orch-badge {
  font-size: 9.5px;
  font-weight: 700;
  text-transform: uppercase;
  letter-spacing: 0.04em;
  padding: 1px 5px;
  border-radius: 4px;
  background: var(--ae-violet-bg);
  color: var(--ae-violet-fg);
  border: 1px solid var(--ae-violet-border);
  flex-shrink: 0;
}

.default-target-badge {
  font-size: 9.5px;
  font-weight: 600;
  text-transform: uppercase;
  letter-spacing: 0.04em;
  padding: 1px 4px;
  border-radius: 4px;
  background: var(--ae-accent-primary-soft);
  color: var(--ae-accent-primary);
  flex-shrink: 0;
}

.rail-muted {
  padding: 6px 8px;
  font-size: 12px;
  color: var(--ae-text-muted);
}

.session-list {
  display: flex;
  flex-direction: column;
  gap: 2px;
}

.session-row {
  width: 100%;
  text-align: left;
  border: 1px solid transparent;
  background: transparent;
  padding: 7px 9px;
  border-radius: 7px;
  display: flex;
  flex-direction: column;
  gap: 3px;
  cursor: pointer;
  color: var(--ae-text-secondary);
  transition: background var(--ae-duration-instant) var(--ae-ease-standard),
    border-color var(--ae-duration-instant) var(--ae-ease-standard);
}

.session-row__top {
  width: 100%;
  display: flex;
  align-items: center;
  gap: 8px;
  min-width: 0;
}

.session-row__preview {
  padding-left: 15px;
  height: 15px;
  min-height: 15px;
  display: flex;
  align-items: center;
  gap: 3px;
  font-size: 11px;
  line-height: 15px;
  color: var(--ae-text-muted);
  overflow: hidden;
  max-width: 100%;
}

.session-row__preview-text {
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.session-row__preview-empty {
  opacity: 0.55;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.session-row__skeleton {
  display: inline-block;
  height: 8px;
  border-radius: 4px;
  background: linear-gradient(
    90deg,
    var(--ae-bg-sunken, rgba(255, 255, 255, 0.06)) 25%,
    var(--ae-bg-hover, rgba(255, 255, 255, 0.13)) 50%,
    var(--ae-bg-sunken, rgba(255, 255, 255, 0.06)) 75%
  );
  background-size: 200% 100%;
  animation: ae-session-shimmer 1.35s ease-in-out infinite;
}

@keyframes ae-session-shimmer {
  0% { background-position: 200% 0; }
  100% { background-position: -200% 0; }
}

.preview-you {
  color: var(--ae-text-secondary);
  font-weight: 600;
  flex-shrink: 0;
}

.resource-row {
  width: 100%;
  text-align: left;
  border: none;
  background: transparent;
  padding: 7px 8px;
  border-radius: 6px;
  display: flex;
  align-items: center;
  gap: 8px;
  cursor: pointer;
  color: var(--ae-text-secondary);
  transition: background var(--ae-duration-instant) var(--ae-ease-standard);
}

.session-row:hover,
.resource-row:hover {
  background: var(--ae-bg-surface);
  border-color: var(--ae-border-subtle);
  color: var(--ae-text-primary);
}

.session-row--active {
  background: color-mix(in srgb, var(--ae-accent-primary) 16%, var(--ae-bg-elevated));
  border-color: color-mix(in srgb, var(--ae-accent-primary) 40%, var(--ae-border-default));
  box-shadow: inset 3px 0 0 var(--ae-accent-primary);
  color: var(--ae-text-primary);
}

.session-row--active .session-row__name {
  font-weight: 600;
}

.res-icon {
  width: 14px;
  height: 14px;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  color: var(--ae-text-muted);
  flex-shrink: 0;
}

.session-row__name {
  flex: 1;
  font-size: 12.5px;
  font-weight: 500;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.session-row__rt,
.session-row__state {
  font-size: 10px;
  color: var(--ae-text-muted);
}

.state-text--working { color: var(--ae-accent-primary); font-weight: 600; }
.state-text--needs_input { color: var(--ae-amber-fg); font-weight: 600; }
.state-text--waiting_on_subagents { color: var(--ae-violet-fg); font-weight: 600; }
.state-text--completed { color: var(--ae-emerald-fg); font-weight: 600; }
.state-text--idle { color: var(--ae-text-muted); }

.session-row--completed {
  background: var(--ae-emerald-bg);
  border-left: 2px solid var(--ae-emerald-fg);
  color: var(--ae-text-primary);
}

.sdot--completed {
  box-shadow: 0 0 0 3px var(--ae-emerald-bg);
  animation: ae-pulse 1.6s ease-in-out infinite;
}

.unauth-banner {
  padding: 8px 16px;
  background: var(--ae-amber-bg);
  border-bottom: 1px solid var(--ae-amber-border);
  color: var(--ae-amber-fg);
  font-size: 12.5px;
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
  flex-shrink: 0;
}

.stage-status {
  font-size: 11.5px;
  font-weight: 500;
}

.sdot {
  width: 8px;
  height: 8px;
  border-radius: 99px;
  flex-shrink: 0;
}

.sdot--emerald { background: var(--ae-emerald-fg); }
.sdot--blue { background: var(--ae-accent-primary); }
.sdot--amber { background: var(--ae-amber-fg); }
.sdot--violet { background: var(--ae-violet-fg); }
.sdot--idle { background: var(--ae-text-muted); opacity: 0.6; }

.sdot--pulse {
  animation: ae-pulse 1.5s ease-in-out infinite;
}

.sdot--working {
  box-shadow: 0 0 0 3px var(--ae-accent-primary-soft);
  animation: ae-pulse 1.1s ease-in-out infinite;
}

/* Main Uncluttered Focus Stage */
.focus-stage {
  flex: 1;
  min-width: 0;
  display: flex;
  flex-direction: column;
  min-height: 0;
  overflow: hidden;
}

.stage-bar {
  height: 44px;
  padding: 0 14px;
  border-bottom: 1px solid var(--ae-border-default);
  background: var(--ae-bg-surface);
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
  flex-shrink: 0;
}

.stage-bar__left,
.stage-bar__right {
  display: flex;
  align-items: center;
  gap: 8px;
  min-width: 0;
}

.stage-icon-btn {
  width: 28px;
  height: 28px;
  border-radius: 5px;
  border: 1px solid transparent;
  background: transparent;
  color: var(--ae-text-secondary);
  display: inline-flex;
  align-items: center;
  justify-content: center;
  cursor: pointer;
}

.stage-icon-btn:hover {
  background: var(--ae-bg-hover);
  color: var(--ae-text-primary);
}

.stage-title {
  font-size: 13.5px;
  font-weight: 600;
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
}

.stage-rt {
  font-size: 11px;
  padding: 1px 6px;
  border-radius: 4px;
  background: var(--ae-bg-surface);
  border: 1px solid var(--ae-border-subtle);
  color: var(--ae-text-secondary);
}

.stage-account-select {
  height: 24px;
  max-width: 190px;
  padding: 0 7px;
  border-radius: 5px;
  border: 1px solid var(--ae-border-subtle);
  background: var(--ae-bg-surface);
  color: var(--ae-text-secondary);
  font-size: 11.5px;
  cursor: pointer;
}

.stage-account-select:hover {
  border-color: var(--ae-border-strong);
  color: var(--ae-text-primary);
}

.stage-details {
  padding: 7px 16px;
  background: var(--ae-bg-sunken);
  border-bottom: 1px solid var(--ae-border-subtle);
  font-size: 11px;
  color: var(--ae-text-muted);
  display: flex;
  gap: 16px;
  flex-wrap: wrap;
}

.stage-body {
  position: relative;
  flex: 1;
  min-height: 0;
  display: flex;
  flex-direction: column;
  overflow: hidden;
}

.stage-swipe-track {
  position: absolute;
  inset: 0;
  contain: layout style;
}

.session-swipe-peek {
  position: absolute;
  top: 50%;
  transform: translateY(-50%);
  z-index: 12;
  pointer-events: none;
  display: inline-flex;
  align-items: center;
  gap: 6px;
  max-width: 62vw;
  padding: 7px 12px;
  border-radius: 999px;
  background: var(--ae-bg-elevated);
  border: 1px solid var(--ae-border-default);
  color: var(--ae-text-secondary);
  font-size: 12px;
  font-weight: 600;
  box-shadow: var(--ae-shadow-popover);
  transition:
    border-color 120ms ease,
    background-color 120ms ease,
    color 120ms ease;
}

.session-swipe-peek--prev {
  left: 12px;
}

.session-swipe-peek--next {
  right: 12px;
}

.session-swipe-peek--ready {
  border-color: var(--ae-accent-border);
  background: var(--ae-accent-primary-soft);
  color: var(--ae-accent-primary);
}

.session-swipe-peek__label {
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.session-swipe-peek__arrow {
  font-size: 15px;
  line-height: 1;
}

.stage-layer {
  position: absolute;
  inset: 0;
  visibility: hidden;
  opacity: 0;
  pointer-events: none;
  z-index: 0;
}

.stage-layer--active {
  visibility: visible;
  opacity: 1;
  pointer-events: auto;
  z-index: 2;
}

.chat-pane {
  display: flex;
  flex-direction: column;
  overflow: hidden;
}

.chat-history-sync-wrap {
  position: absolute;
  top: 10px;
  left: 0;
  right: 0;
  display: flex;
  justify-content: center;
  pointer-events: none;
  z-index: 14;
  padding: 0 12px;
}

.chat-history-sync-pill {
  display: inline-flex;
  align-items: center;
  gap: 8px;
  padding: 5px 12px;
  border-radius: 999px;
  background: var(--ae-bg-elevated);
  border: 1px solid var(--ae-border-default);
  box-shadow: var(--ae-shadow-card);
  backdrop-filter: blur(12px);
  -webkit-backdrop-filter: blur(12px);
  color: var(--ae-text-secondary);
  font-size: 11.5px;
  font-weight: 500;
}

.chat-history-sync-enter-active,
.chat-history-sync-leave-active {
  transition: opacity 160ms var(--ae-ease-standard), transform 160ms var(--ae-ease-out-expo);
}

.chat-history-sync-enter-from,
.chat-history-sync-leave-to {
  opacity: 0;
  transform: translateY(-6px);
}

.stage-stream {
  flex: 1;
  min-width: 0;
  overflow-y: auto;
  overflow-x: hidden;
  padding: 20px 24px;
  display: flex;
  flex-direction: column;
}

.stream-welcome {
  margin: auto;
  text-align: center;
  display: flex;
  flex-direction: column;
  align-items: center;
  gap: 8px;
  max-width: 420px;
}

.welcome-mark {
  padding: 4px 10px;
  border-radius: 5px;
  background: var(--ae-accent-primary-soft);
  color: var(--ae-accent-primary);
  font-size: 12px;
  font-weight: 600;
}

.welcome-name {
  font-size: 18px;
  font-weight: 600;
}

.stream-loading {
  max-width: 780px;
  width: 100%;
  margin: 0 auto;
  padding-top: 8px;
  display: flex;
  flex-direction: column;
  gap: 24px;
}

.stream-loading__head {
  display: inline-flex;
  align-items: center;
  gap: 10px;
  align-self: center;
  padding: 6px 12px;
  border-radius: 999px;
  background: var(--ae-bg-surface);
  border: 1px solid var(--ae-border-subtle);
  color: var(--ae-text-secondary);
  font-size: 12px;
  font-weight: 500;
}

.stream-loading__text {
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  max-width: 240px;
}

.stream-loading__spinner {
  width: 14px;
  height: 14px;
  border-radius: 999px;
  border: 1.75px solid var(--ae-border-default);
  border-top-color: var(--ae-accent-primary);
  animation: ae-stream-spin 0.85s linear infinite;
  flex-shrink: 0;
}

.stream-loading__spinner--lg {
  width: 24px;
  height: 24px;
  border-width: 2px;
}

.stage-hydrating {
  margin: auto;
  display: flex;
  flex-direction: column;
  align-items: center;
  gap: 12px;
  color: var(--ae-text-muted);
}

.stage-hydrating__title {
  font-size: 13px;
  font-weight: 500;
  color: var(--ae-text-secondary);
}

.stream-skeleton {
  display: flex;
  flex-direction: column;
  gap: 22px;
}

.skel-turn {
  display: flex;
  flex-direction: column;
  gap: 9px;
}

.skel-turn--user {
  align-items: flex-end;
}

.skel-turn--agent {
  align-items: flex-start;
}

.skel-bar {
  display: block;
  border-radius: 8px;
  background: linear-gradient(
    90deg,
    var(--ae-bg-surface) 0%,
    var(--ae-bg-hover) 50%,
    var(--ae-bg-surface) 100%
  );
  background-size: 200% 100%;
  animation: ae-skel-shimmer 1.4s ease-in-out infinite;
}

.skel-bar--user {
  width: 58%;
  max-width: 320px;
  height: 38px;
  border-radius: 14px 14px 4px 14px;
}

.skel-bar--user-sm {
  width: 42%;
  max-width: 220px;
  height: 34px;
  border-radius: 14px 14px 4px 14px;
}

.skel-bar--meta {
  width: 96px;
  height: 11px;
  border-radius: 5px;
  opacity: 0.7;
}

.skel-bar--lg {
  width: 92%;
  height: 14px;
}

.skel-bar--md {
  width: 74%;
  height: 14px;
}

.skel-bar--sm {
  width: 48%;
  height: 14px;
}

@keyframes ae-stream-spin {
  to {
    transform: rotate(360deg);
  }
}

@keyframes ae-skel-shimmer {
  0% {
    background-position: 200% 0;
  }
  100% {
    background-position: -200% 0;
  }
}

.stream-feed {
  max-width: min(920px, 100%);
  width: 100%;
  min-width: 0;
  margin: 0 auto;
  display: flex;
  flex-direction: column;
  gap: 18px;
  padding-bottom: 18px;
  box-sizing: border-box;
}

/* ---- T3 Code Editorial Chat Turns ---- */
.t3-turn {
  display: flex;
  flex-direction: column;
  gap: 6px;
  min-width: 0;
  max-width: 100%;
}

.t3-turn--user {
  align-items: flex-end;
}

.t3-user-bubble {
  max-width: min(82%, 100%);
  min-width: 0;
  padding: 11px 15px;
  border-radius: 14px 14px 4px 14px;
  background: color-mix(in srgb, var(--ae-accent-primary) 16%, var(--ae-bg-elevated));
  border: 1px solid color-mix(in srgb, var(--ae-accent-primary) 34%, var(--ae-border-default));
  box-shadow: 0 2px 10px -4px rgba(0, 0, 0, 0.24);
  color: var(--ae-text-primary);
  font-size: 15px;
  line-height: 1.58;
  overflow-wrap: anywhere;
  word-break: break-word;
}

.t3-user-bubble--queued {
  border-style: dashed;
  border-color: var(--ae-amber-border);
  background: color-mix(in srgb, var(--ae-amber-bg) 48%, var(--ae-bg-elevated));
  color: var(--ae-text-primary);
}

.t3-turn-meta {
  font-size: 11.5px;
  color: var(--ae-text-muted);
  opacity: 0;
  transition: opacity 0.14s ease;
}

.t3-turn-meta--queued {
  opacity: 0.92;
  color: var(--ae-amber-fg);
}

.t3-turn:hover .t3-turn-meta {
  opacity: 0.85;
}

.t3-turn-meta--right {
  padding-right: 4px;
}

.t3-turn--agent {
  align-items: stretch;
  gap: 10px;
  padding: 16px 20px;
  border-radius: 12px;
  background: var(--ae-bg-surface);
  border: 1px solid var(--ae-border-subtle);
  box-shadow: 0 1px 3px rgba(0, 0, 0, 0.14);
}

.t3-agent-head {
  display: flex;
  align-items: center;
  gap: 7px;
  padding-bottom: 7px;
  border-bottom: 1px solid var(--ae-border-subtle);
  font-size: 12.5px;
  color: var(--ae-text-muted);
}

.t3-agent-dot {
  width: 7px;
  height: 7px;
  border-radius: 99px;
  background: var(--ae-accent-primary);
  flex-shrink: 0;
}

.t3-agent-dot--err {
  background: var(--ae-rose-fg);
}

.t3-agent-name {
  font-weight: 600;
  color: var(--ae-text-primary);
}

.t3-agent-model {
  font-size: 11.5px;
  color: var(--ae-text-muted);
  opacity: 0.9;
}

.t3-agent-ts {
  margin-left: auto;
  font-size: 11.5px;
  color: var(--ae-text-muted);
  opacity: 0;
  transition: opacity 0.14s ease;
}

.t3-turn:hover .t3-agent-ts {
  opacity: 0.85;
}

.t3-agent-body {
  padding-left: 2px;
  min-width: 0;
  max-width: 100%;
  overflow-wrap: anywhere;
  word-break: break-word;
}

.t3-agent-body--error {
  padding: 10px 13px;
  border-radius: 8px;
  background: var(--ae-rose-bg);
  border: 1px solid var(--ae-rose-border);
  color: var(--ae-rose-fg);
}

.t3-agent-actions {
  padding-left: 2px;
  margin-top: 2px;
  display: flex;
  gap: 6px;
  opacity: 0;
  transition: opacity 0.14s ease;
}

.t3-turn:hover .t3-agent-actions {
  opacity: 1;
}

.t3-action-btn {
  padding: 2px 7px;
  border-radius: 4px;
  border: 1px solid transparent;
  background: transparent;
  color: var(--ae-text-muted);
  font-size: 11px;
  cursor: pointer;
}

.t3-action-btn:hover {
  background: var(--ae-bg-hover);
  border-color: var(--ae-border-subtle);
  color: var(--ae-text-primary);
}

/* ---- T3 Code Minimal Collapsible Work Log ---- */
.t3-worklog {
  padding: 6px 10px;
  border-radius: 9px;
  background: color-mix(in srgb, var(--ae-bg-canvas) 74%, var(--ae-bg-sunken));
  border: 1px solid var(--ae-border-subtle);
  display: flex;
  flex-direction: column;
  gap: 6px;
  min-width: 0;
  max-width: 100%;
}

.t3-worklog--with-text {
  margin-bottom: 4px;
}

.t3-worklog-trigger {
  width: 100%;
  max-width: 100%;
  display: flex;
  align-items: center;
  gap: 7px;
  padding: 3px 4px;
  border: none;
  border-radius: 6px;
  background: transparent;
  color: var(--ae-text-secondary);
  font-size: 13px;
  cursor: pointer;
  text-align: left;
  transition: background 0.12s ease, color 0.12s ease;
}

.t3-worklog-trigger:hover {
  background: var(--ae-bg-hover);
  color: var(--ae-text-primary);
}

.t3-worklog-trigger--working {
  color: var(--ae-accent-primary);
}

.t3-chevron {
  flex-shrink: 0;
  transition: transform 0.14s ease;
}

.t3-chevron--open {
  transform: rotate(90deg);
}

.t3-worklog-summary {
  font-weight: 500;
  white-space: nowrap;
}

.t3-worklog-latest {
  font-size: 12px;
  color: var(--ae-text-muted);
  opacity: 0.92;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  min-width: 0;
}

.t3-worklog-rail {
  margin-left: 6px;
  padding: 6px 0 4px 12px;
  border-left: 2px solid var(--ae-border-default);
  display: flex;
  flex-direction: column;
  gap: 7px;
  min-width: 0;
  max-width: 100%;
}

.t3-thought {
  font-size: 13px;
  line-height: 1.55;
  color: var(--ae-text-secondary);
  padding: 8px 10px;
  border-radius: 7px;
  background: var(--ae-bg-surface);
  border: 1px solid var(--ae-border-subtle);
  white-space: pre-wrap;
  overflow-wrap: anywhere;
  word-break: break-word;
  min-width: 0;
  max-width: 100%;
}

.t3-note {
  font-size: 13px;
  color: var(--ae-text-secondary);
  overflow-wrap: anywhere;
  word-break: break-word;
  min-width: 0;
  max-width: 100%;
}

.t3-tool-list {
  display: flex;
  flex-direction: column;
  gap: 4px;
  min-width: 0;
  max-width: 100%;
}

.t3-tool-item {
  display: flex;
  flex-direction: column;
  gap: 4px;
  min-width: 0;
  max-width: 100%;
}

.t3-tool-row {
  align-self: flex-start;
  max-width: 100%;
  min-width: 0;
  display: inline-flex;
  align-items: baseline;
  gap: 8px;
  padding: 4px 8px;
  border: 1px solid var(--ae-border-subtle);
  border-radius: 6px;
  background: var(--ae-bg-surface);
  color: var(--ae-text-secondary);
  font-size: 12px;
  cursor: pointer;
  text-align: left;
  overflow: hidden;
  transition: background 0.12s ease, border-color 0.12s ease, color 0.12s ease;
}

.t3-tool-row:hover {
  background: var(--ae-bg-elevated);
  border-color: var(--ae-border-default);
  color: var(--ae-text-primary);
}

.t3-tool-name {
  font-weight: 600;
  color: var(--ae-text-primary);
  flex-shrink: 0;
}

.t3-tool-sum {
  color: var(--ae-text-muted);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.t3-working-row {
  display: inline-flex;
  align-items: center;
  gap: 8px;
  padding: 2px 13px;
  font-size: 12px;
  color: var(--ae-text-muted);
}

.t3-interrupt-link {
  border: none;
  background: transparent;
  color: var(--ae-text-muted);
  font-size: 11.5px;
  padding: 2px 6px;
  border-radius: 4px;
  cursor: pointer;
  text-decoration: underline;
  text-underline-offset: 2px;
}

.t3-interrupt-link:hover {
  color: var(--ae-rose-fg);
}

/* ---- T3 Code Floating Multi-Line Composer Dock + Queued Chats Tray ---- */
.t3-composer-shell {
  padding: 10px 20px 16px;
  border-top: 1px solid var(--ae-border-subtle);
  background: color-mix(in srgb, var(--ae-bg-rail) 68%, var(--ae-bg-canvas));
  flex-shrink: 0;
  display: flex;
  flex-direction: column;
  gap: 8px;
}

.t3-queue-tray {
  max-width: 920px;
  width: 100%;
  margin: 0 auto;
  border-radius: 12px;
  background: var(--ae-bg-surface);
  border: 1px solid var(--ae-amber-border);
  box-shadow: 0 3px 14px rgba(0, 0, 0, 0.16);
  overflow: hidden;
}

.t3-queue-tray__head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
  padding: 7px 12px;
  background: color-mix(in srgb, var(--ae-amber-bg) 45%, var(--ae-bg-sunken));
  border-bottom: 1px solid var(--ae-border-subtle);
}

.t3-queue-tray__title {
  display: inline-flex;
  align-items: center;
  gap: 7px;
  font-size: 11.5px;
  font-weight: 650;
  color: var(--ae-amber-fg);
}

.t3-queue-tray__hint {
  font-size: 11px;
  color: var(--ae-text-muted);
}

.t3-queue-list {
  display: flex;
  flex-direction: column;
  max-height: 156px;
  overflow-y: auto;
}

.t3-queue-item {
  display: flex;
  align-items: center;
  gap: 9px;
  padding: 7px 10px 7px 12px;
  border-bottom: 1px solid var(--ae-border-subtle);
  transition: background-color 110ms ease;
}

.t3-queue-item:last-child {
  border-bottom: none;
}

.t3-queue-item:hover {
  background: var(--ae-bg-hover);
}

.t3-queue-idx {
  width: 18px;
  height: 18px;
  border-radius: 5px;
  background: var(--ae-bg-sunken);
  border: 1px solid var(--ae-border-subtle);
  color: var(--ae-text-muted);
  font-size: 10.5px;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  flex-shrink: 0;
}

.t3-queue-text {
  flex: 1;
  min-width: 0;
  font-size: 12.5px;
  line-height: 1.4;
  color: var(--ae-text-primary);
  display: -webkit-box;
  -webkit-line-clamp: 2;
  -webkit-box-orient: vertical;
  overflow: hidden;
  word-break: break-word;
}

.t3-queue-actions {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  flex-shrink: 0;
}

.t3-queue-send-btn {
  height: 24px;
  padding: 0 9px;
  border-radius: 6px;
  border: 1px solid var(--ae-accent-border);
  background: var(--ae-accent-primary-soft);
  color: var(--ae-accent-primary);
  font-size: 11px;
  font-weight: 600;
  font-family: inherit;
  display: inline-flex;
  align-items: center;
  gap: 4px;
  cursor: pointer;
  transition: background-color 110ms ease, color 110ms ease;
}

.t3-queue-send-btn:hover:not(:disabled) {
  background: var(--ae-accent-primary);
  border-color: var(--ae-accent-primary);
  color: #ffffff;
}

.t3-queue-send-btn:disabled {
  opacity: 0.55;
  cursor: default;
}

.t3-queue-icon-btn {
  width: 24px;
  height: 24px;
  border-radius: 6px;
  border: 1px solid transparent;
  background: transparent;
  color: var(--ae-text-muted);
  display: inline-flex;
  align-items: center;
  justify-content: center;
  cursor: pointer;
  transition: background-color 110ms ease, color 110ms ease;
}

.t3-queue-icon-btn:hover {
  background: var(--ae-bg-sunken);
  border-color: var(--ae-border-subtle);
  color: var(--ae-text-primary);
}

.t3-queue-icon-btn--danger:hover {
  background: var(--ae-rose-bg);
  border-color: var(--ae-rose-border);
  color: var(--ae-rose-fg);
}

.t3-composer-box {
  max-width: 920px;
  width: 100%;
  margin: 0 auto;
  border-radius: 14px;
  background: var(--ae-bg-elevated);
  border: 1px solid var(--ae-border-default);
  box-shadow: 0 4px 20px rgba(0, 0, 0, 0.24);
  display: flex;
  flex-direction: column;
  transition: border-color 0.14s ease, box-shadow 0.14s ease;
}

.t3-composer-box:focus-within {
  border-color: var(--ae-border-strong);
  box-shadow: 0 4px 24px rgba(0, 0, 0, 0.28), 0 0 0 1px var(--ae-accent-primary-soft);
}

.t3-composer-box--drag {
  border-color: var(--ae-accent-primary);
  box-shadow: 0 0 0 2px var(--ae-accent-primary-soft);
}

.t3-composer-box--editing {
  border-color: var(--ae-accent-border);
  box-shadow: 0 4px 22px rgba(0, 0, 0, 0.24), 0 0 0 1px var(--ae-accent-primary-soft);
}

.t3-edit-banner {
  display: flex;
  align-items: center;
  gap: 9px;
  padding: 8px 10px 7px 12px;
  border-bottom: 1px solid var(--ae-border-subtle);
  background: color-mix(in srgb, var(--ae-accent-primary-soft) 55%, transparent);
  border-radius: 13px 13px 0 0;
}

.t3-edit-banner__bar {
  width: 2.5px;
  align-self: stretch;
  border-radius: 99px;
  background: var(--ae-accent-primary);
  flex-shrink: 0;
}

.t3-edit-banner__body {
  flex: 1;
  min-width: 0;
  display: flex;
  flex-direction: column;
  gap: 1px;
}

.t3-edit-banner__label {
  display: inline-flex;
  align-items: center;
  gap: 5px;
  font-size: 11px;
  font-weight: 650;
  color: var(--ae-accent-primary);
}

.t3-edit-banner__preview {
  font-size: 11.5px;
  color: var(--ae-text-muted);
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
}

.t3-edit-banner__close {
  width: 28px;
  height: 28px;
  border-radius: 7px;
  border: 0;
  background: transparent;
  color: var(--ae-text-muted);
  display: inline-flex;
  align-items: center;
  justify-content: center;
  cursor: pointer;
  flex-shrink: 0;
}

.t3-edit-banner__close:hover {
  background: var(--ae-bg-hover);
  color: var(--ae-text-primary);
}

.t3-queue-item--editing {
  background: color-mix(in srgb, var(--ae-accent-primary-soft) 65%, transparent);
}

.t3-queue-icon-btn--active {
  background: var(--ae-accent-primary-soft);
  border-color: var(--ae-accent-border);
  color: var(--ae-accent-primary);
}

.t3-user-bubble--editing {
  box-shadow: 0 0 0 1.5px var(--ae-accent-primary);
}

.t3-send-btn--save {
  background: var(--ae-accent-primary);
  color: #ffffff;
}

.t3-attach-strip {
  display: flex;
  flex-wrap: wrap;
  gap: 8px;
  padding: 10px 12px 2px;
}

.t3-attach-thumb {
  position: relative;
  width: 58px;
  height: 58px;
  border-radius: 8px;
  overflow: visible;
  border: 1px solid var(--ae-border-default);
  background: var(--ae-bg-sunken);
  flex-shrink: 0;
}

.t3-attach-thumb__img {
  width: 100%;
  height: 100%;
  object-fit: cover;
  border-radius: 7px;
  cursor: zoom-in;
  display: block;
}

.t3-attach-thumb__remove {
  position: absolute;
  top: -6px;
  right: -6px;
  width: 18px;
  height: 18px;
  border-radius: 99px;
  border: 1px solid var(--ae-border-default);
  background: var(--ae-bg-elevated);
  color: var(--ae-text-primary);
  font-size: 12px;
  line-height: 1;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  cursor: pointer;
}

.t3-attach-thumb__remove:hover {
  background: var(--ae-rose-solid);
  border-color: var(--ae-rose-solid);
  color: #ffffff;
}

.t3-bubble-images {
  display: flex;
  flex-wrap: wrap;
  gap: 6px;
  margin-bottom: 6px;
}

.t3-bubble-images:last-child {
  margin-bottom: 0;
}

.t3-bubble-img-btn {
  padding: 0;
  border: 1px solid var(--ae-border-default);
  border-radius: 8px;
  overflow: hidden;
  background: var(--ae-bg-sunken);
  cursor: zoom-in;
  display: block;
}

.t3-bubble-img {
  display: block;
  max-width: 240px;
  max-height: 180px;
  object-fit: cover;
}

.t3-composer-textarea {
  width: 100%;
  min-height: 44px;
  max-height: 180px;
  padding: 12px 15px 6px;
  border: none;
  background: transparent;
  color: var(--ae-text-primary);
  font-family: inherit;
  font-size: 15px;
  line-height: 1.54;
  resize: none;
  outline: none;
}

.t3-composer-textarea::placeholder {
  color: var(--ae-text-muted);
}

.t3-composer-bar {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  padding: 6px 10px 9px;
  overflow: hidden;
}

.t3-composer-bar__left {
  display: flex;
  align-items: center;
  gap: 6px;
  min-width: 0;
  flex: 1 1 auto;
  overflow: hidden;
}

.t3-composer-bar__right {
  display: flex;
  align-items: center;
  gap: 6px;
  flex: 0 0 auto;
}

.t3-quick-send-short {
  display: none;
}

.spawn-model-box {
  display: flex;
  flex-direction: column;
  gap: 7px;
  padding: 9px 10px;
  border-radius: 9px;
  background: var(--ae-bg-sunken);
  border: 1px solid var(--ae-border-subtle);
}

.spawn-model-row {
  display: grid;
  grid-template-columns: 56px minmax(0, 1.35fr) minmax(0, 1fr);
  align-items: center;
  gap: 6px;
}

.spawn-model-tag {
  font-size: 11px;
  font-weight: 700;
  letter-spacing: 0.01em;
  color: var(--ae-text-secondary);
}

.spawn-model-tag--amber {
  color: var(--ae-amber-fg, #f5b025);
}

.spawn-model-tag--indigo {
  color: var(--ae-indigo-fg, #818cf8);
}

.spawn-model-select,
.spawn-effort-select {
  height: 30px;
  padding: 0 8px;
  font-size: 12px;
  min-width: 0;
  width: 100%;
}

.t3-dock-btn {
  width: 28px;
  height: 28px;
  border-radius: 7px;
  border: 1px solid transparent;
  background: transparent;
  color: var(--ae-text-muted);
  display: inline-flex;
  align-items: center;
  justify-content: center;
  cursor: pointer;
}

.t3-dock-btn:hover {
  background: var(--ae-bg-hover);
  color: var(--ae-text-primary);
}

.t3-dock-btn--rec {
  background: var(--ae-rose-solid);
  color: #ffffff;
  box-shadow: 0 0 0 3px var(--ae-rose-bg);
}

.t3-dock-btn--proc {
  background: var(--ae-accent-primary-soft);
  color: var(--ae-accent-primary);
}

.t3-hotkey-pill {
  height: 26px;
  padding: 0 7px;
  border-radius: 6px;
  border: 1px solid transparent;
  background: transparent;
  color: var(--ae-text-muted);
  font-size: 10.5px;
  display: inline-flex;
  align-items: center;
  gap: 5px;
  cursor: pointer;
}

.t3-hotkey-pill:hover,
.t3-hotkey-pill--open {
  background: var(--ae-bg-hover);
  border-color: var(--ae-border-subtle);
  color: var(--ae-text-primary);
}

.t3-hotkey-kbd {
  padding: 0 4px;
  border-radius: 4px;
  background: var(--ae-bg-sunken);
  border: 1px solid var(--ae-border-subtle);
  color: var(--ae-text-secondary);
  font-size: 10px;
}

.t3-dock-meta {
  font-size: 11px;
  color: var(--ae-text-muted);
  padding: 0 4px;
  opacity: 0.75;
}

.t3-stop-btn {
  height: 28px;
  padding: 0 10px;
  border-radius: 99px;
  border: 1px solid var(--ae-rose-border);
  background: var(--ae-rose-bg);
  color: var(--ae-rose-fg);
  font-size: 11.5px;
  font-weight: 600;
  display: inline-flex;
  align-items: center;
  gap: 6px;
  cursor: pointer;
}

.t3-stop-btn:hover {
  background: var(--ae-rose-solid);
  border-color: var(--ae-rose-solid);
  color: #ffffff;
}

.t3-stop-square {
  width: 7px;
  height: 7px;
  border-radius: 1.5px;
  background: currentColor;
}

.t3-quick-send-btn {
  height: 28px;
  padding: 0 10px;
  border-radius: 99px;
  border: 1px solid var(--ae-accent-border);
  background: var(--ae-accent-primary-soft);
  color: var(--ae-accent-primary);
  font-size: 11.5px;
  font-weight: 600;
  font-family: inherit;
  display: inline-flex;
  align-items: center;
  gap: 5px;
  cursor: pointer;
  transition: background-color 110ms ease, color 110ms ease;
}

.t3-quick-send-btn:hover {
  background: var(--ae-accent-primary);
  border-color: var(--ae-accent-primary);
  color: #ffffff;
}

.t3-send-btn {
  width: 28px;
  height: 28px;
  border-radius: 99px;
  border: none;
  background: var(--ae-accent-primary);
  color: #ffffff;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  cursor: pointer;
  transition: opacity 0.12s ease, transform 0.1s ease;
}

.t3-send-btn--queue {
  background: var(--ae-amber-fg);
  color: #101218;
}

.t3-send-btn:hover:not(:disabled) {
  opacity: 0.92;
}

.t3-send-btn:disabled {
  background: var(--ae-bg-elevated);
  color: var(--ae-text-muted);
  cursor: default;
}

.msg-line {
  display: flex;
  align-items: flex-start;
  justify-content: space-between;
  gap: 14px;
  padding: 11px 14px;
  border-radius: 7px;
  background: var(--ae-bg-surface);
  border: 1px solid var(--ae-border-subtle);
  font-size: 13.5px;
  line-height: 1.55;
}

.msg-line__content {
  min-width: 0;
  flex: 1;
}

.msg-line__who {
  font-size: 11px;
  font-weight: 600;
  color: var(--ae-text-muted);
  margin-bottom: 4px;
}

.msg-line--user {
  border-left: 2px solid var(--ae-accent-primary);
}

.msg-line--agent {
  background: var(--ae-bg-elevated);
}

.msg-line--error {
  border-left: 2px solid var(--ae-rose-fg);
  background: var(--ae-rose-bg);
}

.working-indicator {
  display: inline-flex;
  align-items: center;
  gap: 9px;
  padding: 10px 14px;
  font-size: 12.5px;
  color: var(--ae-text-secondary);
}

.msg-line--sys {
  background: transparent;
  border-color: transparent;
  padding: 4px 8px;
  font-size: 11.5px;
  color: var(--ae-text-muted);
}

.msg-line--queued {
  border-style: dashed;
  border-color: var(--ae-amber-border);
  color: var(--ae-amber-fg);
}

.msg-line__body {
  word-break: break-word;
  white-space: pre-wrap;
}

.activity-group {
  border-radius: 7px;
  border: 1px solid var(--ae-border-subtle);
  background: var(--ae-bg-sunken);
  overflow: hidden;
}

.activity-group--with-text {
  margin-bottom: 10px;
}

.activity-thought {
  font-size: 13px;
  line-height: 1.55;
  color: var(--ae-text-secondary);
  white-space: pre-wrap;
  padding: 6px 8px;
  border-radius: 5px;
  background: rgba(255, 255, 255, 0.02);
  border-left: 2px solid var(--ae-border-strong);
}

.topbar-voice {
  display: inline-flex;
  align-items: center;
  gap: 6px;
}

.topbar-voice-pill {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  max-width: 240px;
  padding: 3px 9px;
  border-radius: 99px;
  background: var(--ae-rose-bg);
  border: 1px solid var(--ae-rose-border);
  color: var(--ae-rose-fg);
  font-size: 11px;
  font-weight: 600;
}

.topbar-voice-pill--proc {
  background: var(--ae-accent-primary-soft);
  border-color: var(--ae-accent-border);
  color: var(--ae-accent-primary);
}

.topbar-voice-text {
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.topbar-mic-btn {
  height: 28px;
  padding: 0 8px;
  border-radius: 6px;
  border: 1px solid var(--ae-border-subtle);
  background: var(--ae-bg-surface);
  color: var(--ae-text-secondary);
  display: inline-flex;
  align-items: center;
  gap: 5px;
  cursor: pointer;
}

.topbar-mic-btn:hover {
  border-color: var(--ae-border-strong);
  color: var(--ae-text-primary);
}

.topbar-mic-btn--rec {
  background: var(--ae-rose-solid);
  border-color: var(--ae-rose-solid);
  color: #ffffff;
}

.topbar-mic-btn--proc {
  background: var(--ae-accent-primary-soft);
  border-color: var(--ae-accent-primary);
  color: var(--ae-accent-primary);
}

.activity-toggle {
  width: 100%;
  display: flex;
  align-items: center;
  gap: 8px;
  padding: 7px 12px;
  border: none;
  background: transparent;
  color: var(--ae-text-secondary);
  font-size: 12px;
  cursor: pointer;
  text-align: left;
}

.activity-toggle:hover {
  background: var(--ae-bg-hover);
  color: var(--ae-text-primary);
}

.activity-toggle--working {
  color: var(--ae-accent-primary);
}

.activity-chevron {
  font-size: 11px;
  color: var(--ae-text-muted);
  transition: transform 0.14s ease;
  display: inline-block;
}

.activity-chevron--open {
  transform: rotate(90deg);
}

.activity-label {
  font-weight: 600;
  white-space: nowrap;
}

.activity-latest {
  font-size: 11px;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  min-width: 0;
}

.activity-body {
  padding: 8px 12px 10px;
  border-top: 1px solid var(--ae-border-subtle);
  display: flex;
  flex-direction: column;
  gap: 8px;
}

.activity-note {
  font-size: 12px;
  color: var(--ae-text-secondary);
  font-style: italic;
}

.tool-pills {
  display: flex;
  flex-direction: column;
  gap: 5px;
  margin-bottom: 6px;
}

.tool-pill-wrap {
  display: flex;
  flex-direction: column;
  gap: 4px;
}

.tool-pill {
  align-self: flex-start;
  display: inline-flex;
  align-items: center;
  gap: 7px;
  padding: 4px 9px;
  border-radius: 5px;
  border: 1px solid var(--ae-border-subtle);
  background: var(--ae-bg-sunken);
  color: var(--ae-text-secondary);
  font-size: 11px;
  cursor: pointer;
  max-width: 100%;
}

.tool-pill:hover {
  border-color: var(--ae-border-strong);
  color: var(--ae-text-primary);
}

.tool-pill__dot {
  width: 6px;
  height: 6px;
  border-radius: 99px;
  background: var(--ae-accent-primary);
  flex-shrink: 0;
}

.tool-pill__name {
  font-weight: 600;
  color: var(--ae-text-primary);
}

.tool-pill__sum {
  color: var(--ae-text-muted);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.tool-pill__args {
  margin: 0;
  padding: 8px 10px;
  border-radius: 5px;
  background: var(--ae-bg-sunken);
  border: 1px solid var(--ae-border-subtle);
  font-size: 11px;
  color: var(--ae-text-secondary);
  max-width: 100%;
  white-space: pre-wrap;
  overflow-wrap: anywhere;
  word-break: break-word;
  overflow-x: hidden;
}

.msg-line__body {
  white-space: pre-wrap;
  overflow-wrap: anywhere;
  word-break: break-word;
  min-width: 0;
  max-width: 100%;
}

.msg-line__ts {
  font-size: 10.5px;
  color: var(--ae-text-muted);
  flex-shrink: 0;
}

.stage-composer {
  padding: 12px 18px 16px;
  border-top: 1px solid var(--ae-border-subtle);
  background: var(--ae-bg-canvas);
  display: flex;
  align-items: center;
  gap: 8px;
  max-width: 920px;
  width: 100%;
  margin: 0 auto;
}

.composer-mic {
  width: 36px;
  height: 36px;
  border-radius: 6px;
  border: 1px solid var(--ae-border-default);
  background: var(--ae-bg-surface);
  color: var(--ae-text-secondary);
  display: inline-flex;
  align-items: center;
  justify-content: center;
  cursor: pointer;
  flex-shrink: 0;
}

.composer-mic:hover {
  color: var(--ae-text-primary);
  border-color: var(--ae-border-strong);
}

.composer-mic--rec {
  background: var(--ae-rose-solid);
  border-color: var(--ae-rose-solid);
  color: #ffffff;
  box-shadow: 0 0 0 3px var(--ae-rose-bg);
}

.composer-mic--proc {
  background: var(--ae-accent-primary-soft);
  border-color: var(--ae-accent-primary);
  color: var(--ae-accent-primary);
}

.voice-live-bar {
  display: flex;
  align-items: center;
  gap: 10px;
  padding: 7px 16px;
  background: var(--ae-rose-bg);
  border-bottom: 1px solid var(--ae-rose-border);
  font-size: 12px;
  color: var(--ae-rose-fg);
  flex-shrink: 0;
}

.voice-live-bar--processing {
  background: var(--ae-accent-primary-soft);
  border-bottom-color: var(--ae-accent-border);
  color: var(--ae-accent-primary);
}

.voice-live-dot {
  width: 8px;
  height: 8px;
  border-radius: 99px;
  background: var(--ae-rose-solid);
  animation: ae-pulse 1s ease-in-out infinite;
  flex-shrink: 0;
}

.voice-live-dot--processing {
  background: var(--ae-accent-primary);
}

.voice-live-state {
  font-weight: 600;
  white-space: nowrap;
}

.voice-live-interim {
  color: var(--ae-text-primary);
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
  min-width: 0;
}

.voice-group {
  position: relative;
  display: inline-flex;
  align-items: center;
  gap: 4px;
  flex-shrink: 0;
}

.voice-hotkey-chip {
  height: 36px;
  padding: 0 8px;
  border-radius: 6px;
  border: 1px solid var(--ae-border-subtle);
  background: var(--ae-bg-surface);
  color: var(--ae-text-muted);
  font-size: 10.5px;
  display: inline-flex;
  align-items: center;
  gap: 5px;
  cursor: pointer;
}

.voice-hotkey-chip:hover,
.voice-hotkey-chip--open {
  border-color: var(--ae-border-strong);
  color: var(--ae-text-primary);
  background: var(--ae-bg-hover);
}

.voice-hotkey-kbd {
  padding: 1px 5px;
  border-radius: 4px;
  background: var(--ae-bg-sunken);
  border: 1px solid var(--ae-border-subtle);
  color: var(--ae-text-secondary);
  font-size: 10px;
}

.voice-popover {
  position: absolute;
  bottom: calc(100% + 8px);
  left: 0;
  width: 280px;
  padding: 12px;
  border-radius: 8px;
  background: var(--ae-bg-elevated);
  border: 1px solid var(--ae-border-default);
  box-shadow: var(--ae-shadow-popover);
  display: flex;
  flex-direction: column;
  gap: 10px;
  z-index: 45;
}

.voice-popover__head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  font-size: 12.5px;
  font-weight: 600;
}

.voice-popover__row {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
}

.voice-popover__label {
  font-size: 12px;
  color: var(--ae-text-secondary);
}

.hotkey-capture-btn {
  padding: 5px 10px;
  border-radius: 5px;
  border: 1px solid var(--ae-border-default);
  background: var(--ae-bg-sunken);
  color: var(--ae-text-primary);
  font-size: 11.5px;
  cursor: pointer;
}

.hotkey-capture-btn--active {
  border-color: var(--ae-accent-primary);
  background: var(--ae-accent-primary-soft);
  color: var(--ae-accent-primary);
}

.voice-presets {
  display: flex;
  flex-wrap: wrap;
  gap: 4px;
}

.voice-preset-chip {
  padding: 3px 7px;
  border-radius: 4px;
  border: 1px solid var(--ae-border-subtle);
  background: var(--ae-bg-surface);
  color: var(--ae-text-muted);
  font-size: 10.5px;
  cursor: pointer;
}

.voice-preset-chip:hover {
  color: var(--ae-text-primary);
  border-color: var(--ae-border-strong);
}

.voice-preset-chip--active {
  border-color: var(--ae-accent-primary);
  color: var(--ae-accent-primary);
  background: var(--ae-accent-primary-soft);
}

.voice-autosend {
  display: flex;
  align-items: center;
  gap: 8px;
  font-size: 12px;
  color: var(--ae-text-secondary);
  cursor: pointer;
  padding-top: 4px;
  border-top: 1px solid var(--ae-border-subtle);
}

.composer-input {
  flex: 1;
  height: 36px;
  background: var(--ae-bg-surface);
  border: 1px solid var(--ae-border-default);
  border-radius: 6px;
  padding: 0 12px;
  font-size: 13.5px;
  color: var(--ae-text-primary);
}

.composer-input:focus {
  outline: none;
  border-color: var(--ae-accent-primary);
  box-shadow: 0 0 0 3px var(--ae-accent-primary-soft);
}

.stage-empty {
  flex: 1;
  display: flex;
  align-items: center;
  justify-content: center;
  padding: 24px;
}

.empty-card {
  text-align: center;
  max-width: 380px;
}

/* Mobile-only & Interactive Session Header Trigger */
.stage-mobile-only {
  display: none;
}

.stage-session-trigger {
  display: inline-flex;
  align-items: center;
  gap: 8px;
  min-width: 0;
  max-width: 100%;
  padding: 4px 8px 4px 6px;
  border-radius: 7px;
  border: 1px solid transparent;
  background: transparent;
  color: var(--ae-text-primary);
  cursor: pointer;
  user-select: none;
  -webkit-user-select: none;
  touch-action: manipulation;
  transition: background var(--ae-duration-fast) var(--ae-ease-standard),
    border-color var(--ae-duration-fast) var(--ae-ease-standard);
}

.stage-session-trigger:hover {
  background: var(--ae-bg-hover);
  border-color: var(--ae-border-subtle);
}

.stage-trigger-chev {
  color: var(--ae-text-muted);
  flex-shrink: 0;
}

.stage-mode-swap-btn {
  display: none;
  align-items: center;
  gap: 5px;
  height: 28px;
  padding: 0 9px;
  border-radius: 7px;
  border: 1px solid var(--ae-border-default);
  background: var(--ae-bg-surface);
  color: var(--ae-text-primary);
  font-size: 12px;
  font-weight: 600;
  cursor: pointer;
  flex-shrink: 0;
  white-space: nowrap;
}

.stage-mode-swap-btn--tmux {
  border-color: var(--ae-accent-border);
  background: var(--ae-accent-primary-soft);
  color: var(--ae-accent-primary);
}

.stage-mode-swap-dot {
  width: 6px;
  height: 6px;
  border-radius: 99px;
  background: var(--ae-accent-primary);
}

.stage-bg-btn,
.stage-notes-btn {
  display: inline-flex;
  align-items: center;
  gap: 5px;
  white-space: nowrap;
  flex-shrink: 0;
}

.stage-bg-btn--open,
.stage-notes-btn--open {
  background: var(--ae-accent-primary-soft);
  border-color: var(--ae-accent-border);
  color: var(--ae-accent-primary);
}

.stage-bg-btn--active {
  border-color: var(--ae-accent-border);
  color: var(--ae-text-primary);
}

.stage-bg-count {
  padding: 0 5px;
  border-radius: 99px;
  background: var(--ae-accent-primary-soft);
  color: var(--ae-accent-primary);
  font-size: 10px;
  font-weight: 700;
}

/* Active /goal Status Strip */
.goal-strip {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
  padding: 7px 14px;
  background: color-mix(in srgb, var(--ae-accent-primary-soft) 55%, var(--ae-bg-sunken));
  border-bottom: 1px solid var(--ae-accent-border);
  flex-shrink: 0;
  flex-wrap: wrap;
}

.goal-strip--paused {
  background: color-mix(in srgb, var(--ae-amber-bg) 45%, var(--ae-bg-sunken));
  border-bottom-color: var(--ae-amber-border);
}

.goal-strip__left {
  display: flex;
  align-items: center;
  gap: 8px;
  min-width: 0;
  flex: 1;
}

.goal-strip__badge {
  font-size: 10px;
  font-weight: 700;
  padding: 1px 6px;
  border-radius: 4px;
  background: var(--ae-accent-primary-soft);
  color: var(--ae-accent-primary);
  border: 1px solid var(--ae-accent-border);
  flex-shrink: 0;
}

.goal-strip--paused .goal-strip__badge {
  background: var(--ae-amber-bg);
  color: var(--ae-amber-fg);
  border-color: var(--ae-amber-border);
}

.goal-strip__obj {
  font-size: 12.5px;
  font-weight: 500;
  color: var(--ae-text-primary);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  min-width: 0;
}

.goal-strip__iter {
  font-size: 11px;
  color: var(--ae-text-muted);
  flex-shrink: 0;
}

.goal-strip__actions {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  flex-shrink: 0;
}

.goal-stop-btn:hover {
  color: var(--ae-rose-fg);
  border-color: var(--ae-rose-border);
  background: var(--ae-rose-bg);
}

/* Collapsible Background Shells & Subagents Panel */
.bg-panel {
  position: relative;
  z-index: 4;
  border-top: 1px solid var(--ae-border-default);
  border-bottom: 2px solid var(--ae-accent-border);
  background: color-mix(in srgb, var(--ae-accent-primary) 5%, var(--ae-bg-elevated));
  box-shadow: 0 10px 26px -6px rgba(0, 0, 0, 0.48);
  padding: 10px 14px 12px;
  display: flex;
  flex-direction: column;
  gap: 8px;
  max-height: 240px;
  overflow-y: auto;
  flex-shrink: 0;
}

.stage-session-btn {
  display: none;
  min-width: 30px;
  width: 30px;
  padding: 0;
  justify-content: center;
  flex-shrink: 0;
}

.bg-panel__head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  flex-wrap: wrap;
}

.bg-panel__title {
  font-size: 12px;
  font-weight: 600;
  color: var(--ae-text-primary);
}

.bg-panel__head-actions {
  display: inline-flex;
  align-items: center;
  gap: 5px;
  flex-wrap: wrap;
}

.bg-panel__refresh-btn {
  min-width: 72px;
  justify-content: center;
}

.bg-panel__empty {
  font-size: 12px;
  color: var(--ae-text-muted);
  padding: 4px 0;
}

.bg-panel__grid {
  display: flex;
  flex-direction: column;
  gap: 8px;
}

.bg-panel__section {
  display: flex;
  flex-direction: column;
  gap: 5px;
}

.bg-panel__subhead {
  font-size: 10px;
  font-weight: 700;
  letter-spacing: 0.06em;
  color: var(--ae-accent-primary);
}

.bg-item {
  padding: 8px 10px;
  border-radius: 8px;
  background: var(--ae-bg-surface);
  border: 1px solid var(--ae-border-default);
  box-shadow: 0 1px 4px rgba(0, 0, 0, 0.16);
  display: flex;
  flex-direction: column;
  gap: 5px;
}

.bg-item__row {
  display: flex;
  align-items: center;
  gap: 8px;
  min-width: 0;
}

.bg-item__cmd,
.bg-item__name {
  font-size: 12px;
  font-weight: 600;
  color: var(--ae-text-primary);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  flex: 1;
  min-width: 0;
}

.bg-item__tag {
  font-size: 10px;
  padding: 1px 5px;
  border-radius: 4px;
  background: var(--ae-bg-sunken);
  border: 1px solid var(--ae-border-subtle);
  color: var(--ae-text-secondary);
  flex-shrink: 0;
}

.bg-item__meta {
  font-size: 10.5px;
  color: var(--ae-text-muted);
  flex-shrink: 0;
}

.bg-item__btns {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  flex-shrink: 0;
}

.bg-item__summary {
  font-size: 11.5px;
  color: var(--ae-text-secondary);
  line-height: 1.4;
}

.bg-item__preview {
  margin: 0;
  padding: 6px 8px;
  border-radius: 5px;
  background: var(--ae-bg-canvas);
  border: 1px solid var(--ae-border-subtle);
  font-size: 10.5px;
  color: var(--ae-text-secondary);
  max-height: 60px;
  overflow: auto;
  white-space: pre-wrap;
}

.bg-input-row {
  display: flex;
  align-items: center;
  gap: 6px;
}

.bg-input-field {
  flex: 1;
  height: 26px;
  font-size: 11.5px;
}

/* Compact Monochrome Image Attachment Chips */
.t3-bubble-img-chips {
  display: flex;
  flex-wrap: wrap;
  gap: 5px;
  margin-bottom: 5px;
}

.t3-bubble-img-chips:last-child {
  margin-bottom: 0;
}

.t3-img-chip {
  display: inline-flex;
  align-items: center;
  padding: 2px 7px;
  border-radius: 5px;
  background: var(--ae-bg-sunken);
  border: 1px solid var(--ae-border-default);
  color: var(--ae-text-secondary);
  font-size: 11px;
  line-height: 1.35;
  max-width: 100%;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

/* Inline Queued Bubble Edit & Revoke */
.t3-turn-meta--queued {
  display: inline-flex;
  align-items: center;
  gap: 8px;
}

.t3-queued-inline-btn {
  border: none;
  background: transparent;
  color: var(--ae-text-secondary);
  font-size: 10.5px;
  font-family: inherit;
  padding: 1px 4px;
  border-radius: 4px;
  cursor: pointer;
  text-decoration: underline;
  text-underline-offset: 2px;
}

.t3-queued-inline-btn:hover {
  color: var(--ae-text-primary);
  background: var(--ae-bg-hover);
}

.t3-queued-inline-btn--danger:hover {
  color: var(--ae-rose-fg);
  background: var(--ae-rose-bg);
}

.t3-queued-edit-form {
  display: flex;
  flex-direction: column;
  gap: 6px;
  min-width: 220px;
}

.t3-queued-edit-input {
  font-size: 13px;
  padding: 6px 8px;
}

.t3-queued-edit-actions {
  display: flex;
  justify-content: flex-end;
  gap: 6px;
}

.t3-queue-edit-form {
  flex: 1;
  display: flex;
  align-items: center;
  gap: 6px;
  min-width: 0;
}

.t3-queue-edit-input {
  flex: 1;
  min-width: 0;
  height: 26px;
  padding: 0 8px;
  font-size: 12px;
}

/* Finalizing Syncing Status Pill */
.t3-finalizing-pill {
  display: inline-flex;
  align-items: center;
  gap: 8px;
  align-self: flex-start;
  margin-left: 13px;
  padding: 4px 10px;
  border-radius: 999px;
  background: var(--ae-bg-surface);
  border: 1px solid var(--ae-border-subtle);
  color: var(--ae-text-secondary);
  font-size: 11.5px;
}

/* Floating Bottom Jump-to-Bottom Pill */
.t3-jump-wrap {
  position: relative;
  height: 0;
  display: flex;
  justify-content: center;
  pointer-events: none;
  z-index: 12;
}

.t3-jump-pill {
  position: absolute;
  bottom: 10px;
  pointer-events: auto;
  display: inline-flex;
  align-items: center;
  gap: 6px;
  padding: 6px 12px;
  border-radius: 999px;
  border: 1px solid var(--ae-accent-border);
  background: var(--ae-bg-elevated);
  color: var(--ae-text-primary);
  font-size: 12px;
  font-weight: 550;
  box-shadow: var(--ae-shadow-popover);
  cursor: pointer;
  transition: transform 110ms ease, background-color 110ms ease, border-color 110ms ease;
}

.t3-jump-pill:hover {
  background: var(--ae-accent-primary-soft);
  border-color: var(--ae-accent-primary);
  color: var(--ae-accent-primary);
  transform: translateY(-1px);
}

/* Unified Subway-Tunnel Offline Banner & Station Offline Banner */
.t3-offline-banner,
.t3-station-offline-banner {
  max-width: 780px;
  width: 100%;
  margin: 0 auto;
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
  flex-wrap: wrap;
  padding: 7px 12px;
  border-radius: 10px;
  border: 1px solid var(--ae-amber-border);
  background: color-mix(in srgb, var(--ae-amber-bg) 55%, var(--ae-bg-surface));
  font-size: 12px;
  color: var(--ae-text-primary);
}

.t3-offline-banner__left,
.t3-station-offline-banner__left {
  display: flex;
  align-items: center;
  gap: 8px;
  min-width: 0;
  flex: 1;
}

.t3-offline-banner__text {
  font-weight: 500;
}

.t3-offline-banner__queue {
  font-size: 10.5px;
  padding: 1px 6px;
  border-radius: 99px;
  background: var(--ae-amber-bg);
  border: 1px solid var(--ae-amber-border);
  color: var(--ae-amber-fg);
  flex-shrink: 0;
}

.t3-offline-reconnect-btn {
  flex-shrink: 0;
}

.t3-station-offline-banner__actions {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  flex-shrink: 0;
}

/* Inline Interactive Approval / ask_user Q&A Card */
.t3-interactive-card {
  max-width: 920px;
  width: 100%;
  margin: 0 auto;
  padding: 12px 15px;
  border-radius: 12px;
  background: var(--ae-bg-elevated);
  border: 1px solid var(--ae-amber-border);
  box-shadow: 0 6px 20px rgba(0, 0, 0, 0.24);
  display: flex;
  flex-direction: column;
  gap: 9px;
}

.t3-interactive-card__head {
  display: flex;
  align-items: center;
  gap: 7px;
  min-width: 0;
  flex-wrap: wrap;
}

.t3-interactive-badge {
  font-size: 10.5px;
  font-weight: 700;
  padding: 2px 7px;
  border-radius: 5px;
  background: var(--ae-amber-bg);
  color: var(--ae-amber-fg);
  border: 1px solid var(--ae-amber-border);
  flex-shrink: 0;
}

.t3-interactive-cat {
  font-size: 10.5px;
  font-weight: 700;
  padding: 2px 7px;
  border-radius: 5px;
  background: var(--ae-cyan-bg);
  color: var(--ae-cyan-fg);
  border: 1px solid var(--ae-cyan-border);
  flex-shrink: 0;
}

.t3-interactive-tool {
  font-size: 12px;
  font-weight: 600;
  padding: 2px 8px;
  border-radius: 5px;
  background: var(--ae-bg-canvas);
  border: 1px solid var(--ae-border-default);
  color: var(--ae-text-primary);
  overflow-wrap: anywhere;
}

.t3-interactive-headline {
  font-size: 14px;
  font-weight: 600;
  line-height: 1.45;
  color: var(--ae-text-primary);
}

.t3-interactive-details {
  margin: 0;
  padding: 8px 11px;
  border-radius: 7px;
  background: var(--ae-bg-canvas);
  border: 1px solid var(--ae-border-subtle);
  font-size: 12.5px;
  line-height: 1.5;
  color: var(--ae-text-secondary);
  white-space: pre-wrap;
  word-break: break-word;
  max-height: 120px;
  overflow-y: auto;
}

.t3-interactive-title {
  font-size: 12.5px;
  font-weight: 600;
  color: var(--ae-text-primary);
}

.t3-interactive-body {
  font-size: 12.5px;
  line-height: 1.45;
  color: var(--ae-text-secondary);
  white-space: pre-wrap;
  max-height: 120px;
  overflow-y: auto;
}

.t3-qa-options {
  display: flex;
  flex-wrap: wrap;
  gap: 6px;
}

.t3-qa-opt-btn {
  display: inline-flex;
  align-items: center;
  gap: 7px;
  padding: 5px 10px 5px 7px;
  border-radius: 7px;
  border: 1px solid var(--ae-accent-border);
  background: var(--ae-accent-primary-soft);
  color: var(--ae-accent-primary);
  font-size: 12px;
  font-weight: 550;
  text-align: left;
  cursor: pointer;
  transition: background-color 110ms ease, color 110ms ease;
}

.t3-qa-opt-num {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  min-width: 19px;
  height: 19px;
  padding: 0 5px;
  border-radius: 5px;
  background: rgba(255, 255, 255, 0.14);
  border: 1px solid currentColor;
  font-size: 11px;
  font-weight: 700;
  line-height: 1;
  flex-shrink: 0;
}

.t3-qa-opt-label {
  line-height: 1.35;
}

.t3-qa-opt-btn:hover:not(:disabled) {
  background: var(--ae-accent-primary);
  color: #ffffff;
}

.t3-qa-opt-btn--recommended {
  border-color: var(--ae-emerald-border);
  background: var(--ae-emerald-bg);
  color: var(--ae-emerald-fg);
}

.t3-qa-opt-btn--recommended:hover:not(:disabled) {
  background: var(--ae-emerald-fg);
  color: #ffffff;
}

.t3-answered-pill {
  max-width: 780px;
  width: 100%;
  margin: 0 auto;
  padding: 7px 12px;
  border-radius: 9px;
  background: var(--ae-bg-surface);
  border: 1px solid var(--ae-emerald-border);
  display: flex;
  align-items: center;
  gap: 8px;
  font-size: 12px;
  color: var(--ae-text-secondary);
}

.t3-answered-pill__label {
  font-weight: 600;
  color: var(--ae-emerald-fg);
  flex-shrink: 0;
}

.t3-answered-pill__text {
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  color: var(--ae-text-primary);
}

.t3-qa-form {
  display: flex;
  align-items: center;
  gap: 6px;
}

.t3-qa-input {
  flex: 1;
  min-width: 0;
  height: 30px;
  font-size: 12.5px;
}

.t3-interactive-actions {
  display: flex;
  align-items: center;
  gap: 6px;
  flex-wrap: wrap;
}

.t3-always-allow-btn {
  border-color: var(--ae-emerald-border);
  background: var(--ae-emerald-bg);
  color: var(--ae-emerald-fg);
}

.t3-always-allow-btn:hover:not(:disabled) {
  filter: brightness(1.08);
}

.t3-deny-btn:hover:not(:disabled) {
  border-color: var(--ae-rose-border);
  background: var(--ae-rose-bg);
  color: var(--ae-rose-fg);
}

/* Composer /goal Hint Strip */
.t3-goal-hint-bar {
  display: flex;
  align-items: center;
  gap: 8px;
  padding: 6px 12px 0;
  font-size: 11.5px;
  color: var(--ae-text-muted);
}

.t3-goal-hint-pill {
  padding: 1px 6px;
  border-radius: 4px;
  background: var(--ae-accent-primary-soft);
  border: 1px solid var(--ae-accent-border);
  color: var(--ae-accent-primary);
  font-size: 10.5px;
  font-weight: 700;
}

.t3-goal-hint-desc {
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

/* Custom Session Context Menu */
.ctx-backdrop {
  position: fixed;
  inset: 0;
  z-index: 90;
}

.ctx-menu {
  position: fixed;
  width: 220px;
  padding: 6px;
  border-radius: 8px;
  background: var(--ae-bg-elevated);
  border: 1px solid var(--ae-border-default);
  box-shadow: var(--ae-shadow-popover);
  display: flex;
  flex-direction: column;
  gap: 2px;
}

.ctx-menu__header {
  padding: 5px 8px 7px;
  border-bottom: 1px solid var(--ae-border-subtle);
  margin-bottom: 3px;
  display: flex;
  flex-direction: column;
  gap: 2px;
}

.ctx-menu__title {
  font-size: 12.5px;
  font-weight: 600;
  color: var(--ae-text-primary);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.ctx-menu__sub {
  font-size: 10px;
  color: var(--ae-text-muted);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.ctx-item {
  width: 100%;
  padding: 7px 9px;
  border: none;
  border-radius: 5px;
  background: transparent;
  color: var(--ae-text-secondary);
  font-size: 12.5px;
  text-align: left;
  cursor: pointer;
  display: flex;
  align-items: center;
  justify-content: space-between;
  transition: background var(--ae-duration-fast) var(--ae-ease-standard);
}

.ctx-item:hover:not(:disabled) {
  background: var(--ae-bg-hover);
  color: var(--ae-text-primary);
}

.ctx-item--danger {
  color: var(--ae-rose-fg);
}

.ctx-item--danger:hover:not(:disabled) {
  background: var(--ae-rose-bg);
  color: var(--ae-rose-fg);
}

.ctx-sep {
  height: 1px;
  background: var(--ae-border-subtle);
  margin: 4px 2px;
}

/* Resource Detail Drawer */
.drawer-scrim {
  position: fixed;
  inset: 0;
  background: var(--ae-bg-overlay);
  backdrop-filter: blur(4px);
  z-index: 65;
  display: flex;
  justify-content: flex-end;
}

.drawer-panel {
  width: min(420px, 100vw);
  height: 100%;
  background: var(--ae-bg-elevated);
  border-left: 1px solid var(--ae-border-default);
  display: flex;
  flex-direction: column;
}

.drawer-head {
  padding: 16px 18px;
  border-bottom: 1px solid var(--ae-border-subtle);
  display: flex;
  align-items: flex-start;
  justify-content: space-between;
  gap: 12px;
}

.drawer-body {
  padding: 18px;
  display: flex;
  flex-direction: column;
  gap: 16px;
}

.target-box {
  padding: 10px 12px;
  border-radius: 6px;
  background: var(--ae-bg-sunken);
  border: 1px solid var(--ae-border-subtle);
  font-size: 12px;
  word-break: break-all;
}

.git-rail-card {
  display: flex;
  flex-direction: column;
  gap: 6px;
  padding: 8px 9px;
  border-radius: var(--ae-radius-sm);
  border: 1px solid var(--ae-border-subtle);
  background: var(--ae-bg-sunken);
}

.git-rail-branch-row {
  display: flex;
  align-items: center;
  gap: 6px;
  flex-wrap: wrap;
}

.git-branch-chip {
  font-size: 11px;
  font-weight: 600;
  color: var(--ae-text-primary);
  background: var(--ae-bg-hover);
  padding: 1px 6px;
  border-radius: 4px;
  max-width: 120px;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.git-delta-chip {
  font-size: 10.5px;
  color: var(--ae-accent-primary);
}

.git-dirty-chip {
  font-size: 10.5px;
  color: var(--ae-amber-fg);
}

.git-rail-commit {
  font-size: 10.5px;
  color: var(--ae-text-muted);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.git-rail-actions {
  display: grid;
  grid-template-columns: repeat(3, 1fr);
  gap: 4px;
}

.git-hook-btn {
  width: 100%;
  text-align: left;
  padding: 7px 9px;
  font-size: 12px;
  border-radius: var(--ae-radius-sm);
  border: 1px dashed var(--ae-border-default);
  background: transparent;
  color: var(--ae-text-secondary);
  cursor: pointer;
  transition: all var(--ae-duration-fast) var(--ae-ease-standard);
}

.git-hook-btn:hover {
  border-color: var(--ae-accent-border);
  color: var(--ae-accent-primary);
  background: var(--ae-accent-primary-soft);
}

.project-modal-wide {
  max-width: 560px;
  width: min(560px, 94vw);
}

.git-err-box {
  padding: 9px 11px;
  border-radius: var(--ae-radius-sm);
  background: var(--ae-rose-bg);
  border: 1px solid var(--ae-rose-border);
  color: var(--ae-rose-fg);
  font-size: 12px;
}

@media (max-width: 820px) {
  .mobile-rail-scrim {
    display: block;
    position: absolute;
    inset: 0;
    z-index: 28;
    background: var(--ae-bg-overlay);
    backdrop-filter: blur(2px);
    -webkit-backdrop-filter: blur(2px);
  }

  .session-rail {
    position: absolute;
    z-index: 30;
    top: 0;
    bottom: 0;
    left: 0;
    width: min(300px, 84vw);
    box-shadow: var(--ae-shadow-popover);
  }

  .stage-mobile-only {
    display: inline-flex;
  }

  .stage-mode-swap-btn {
    display: inline-flex;
  }

  .stage-bar {
    height: 46px;
    padding: 0 10px;
    gap: 6px;
    overflow: hidden;
  }

  .stage-stream {
    padding: 14px 12px;
  }

  .t3-turn--agent {
    padding: 11px 12px;
  }

  .t3-agent-body {
    padding-left: 0;
  }

  .t3-worklog {
    padding: 6px 8px;
  }

  .t3-user-bubble {
    max-width: 88%;
  }

  .t3-composer-shell {
    padding: 4px 10px 10px;
  }

  .stage-bar__left {
    flex: 1 1 auto;
    min-width: 0;
    overflow: hidden;
  }

  .stage-bar__right {
    flex: 0 0 auto;
    gap: 6px;
  }

  .stage-desktop-only {
    display: none !important;
  }

  /* On narrow mobile bars, keep Background compact (icon + count only when active/open;
     always reachable from the session long-press menu). */
  .stage-bg-btn:not(.stage-bg-btn--active):not(.stage-bg-btn--open) {
    display: none;
  }

  .stage-bg-btn {
    padding: 0 7px;
    gap: 4px;
  }

  .stage-bg-label {
    display: none;
  }

  .stage-notes-btn {
    padding: 0 8px;
  }

  .bg-panel {
    max-height: 44vh;
    padding: 8px 10px 10px;
  }

  .topbar-mic-btn .mono {
    display: none;
  }

  .stage-compact-btn {
    white-space: nowrap;
    flex-shrink: 0;
    padding-left: 10px;
    padding-right: 10px;
  }

  .stage-session-btn {
    display: inline-flex;
    width: 34px;
    min-width: 34px;
    height: 34px;
    padding: 0;
    flex-shrink: 0;
  }

  .stage-icon-btn {
    width: 34px;
    height: 34px;
    flex-shrink: 0;
  }

  .stage-account-select {
    display: none;
  }

  .composer-input {
    font-size: 16px;
  }

  .t3-composer-bar {
    gap: 5px;
    padding: 5px 8px 8px;
  }

  .t3-composer-bar__left {
    gap: 4px;
  }

  .t3-composer-bar__right {
    gap: 5px;
  }

  .t3-hotkey-pill {
    display: none !important;
  }

  .t3-dock-meta {
    display: none;
  }

  .t3-stop-btn {
    padding: 0 8px;
    font-size: 11.5px;
    white-space: nowrap;
  }

  .t3-quick-send-btn {
    padding: 0 8px;
    font-size: 11.5px;
    white-space: nowrap;
  }

  .t3-quick-send-label {
    display: none;
  }

  .t3-quick-send-short {
    display: inline;
  }

  .spawn-model-row {
    grid-template-columns: 50px minmax(0, 1.25fr) minmax(0, 1fr);
    gap: 5px;
  }

  .spawn-model-select,
  .spawn-effort-select {
    height: 40px;
    font-size: 16px;
  }
}

@media (hover: none), (pointer: coarse) {
  .t3-agent-actions,
  .t3-turn-meta,
  .t3-agent-ts {
    opacity: 0.85;
  }
}

@media (max-width: 560px) {
  .stage-rt,
  .stage-status,
  .stage-info-btn {
    display: none;
  }
}
</style>

<style>
.t3-lightbox {
  position: fixed;
  inset: 0;
  z-index: 1500;
  background: rgba(6, 8, 12, 0.84);
  backdrop-filter: blur(4px);
  display: flex;
  align-items: center;
  justify-content: center;
  padding: 32px;
}

.t3-lightbox__img {
  max-width: min(92vw, 1280px);
  max-height: 88vh;
  border-radius: 10px;
  box-shadow: 0 18px 50px rgba(0, 0, 0, 0.55);
  border: 1px solid var(--ae-border-default);
  object-fit: contain;
}

.t3-lightbox__close {
  position: fixed;
  top: 18px;
  right: 22px;
  width: 34px;
  height: 34px;
  border-radius: 99px;
  border: 1px solid var(--ae-border-default);
  background: var(--ae-bg-elevated);
  color: var(--ae-text-primary);
  font-size: 20px;
  line-height: 1;
  cursor: pointer;
}

.t3-lightbox__close:hover {
  background: var(--ae-bg-hover);
}

/* ---- 1-Click New Session Modal ---- */
.spawn-modal-quick {
  max-width: 470px;
  width: min(470px, 94vw);
  max-height: 90vh;
  overflow-y: auto;
  display: flex;
  flex-direction: column;
  gap: 12px;
}

.spawn-mode-box {
  display: flex;
  flex-direction: column;
  gap: 6px;
  padding: 9px 11px;
  border-radius: 10px;
  border: 1px solid var(--ae-border-subtle);
  background: var(--ae-bg-sunken);
}

.spawn-mode-seg {
  display: inline-flex;
  padding: 2px;
  border-radius: 8px;
  background: var(--ae-bg-surface);
  border: 1px solid var(--ae-border-subtle);
  gap: 2px;
}

.spawn-mode-btn {
  border: none;
  background: transparent;
  color: var(--ae-text-secondary);
  font-size: 11.5px;
  font-weight: 600;
  padding: 4px 11px;
  border-radius: 6px;
  cursor: pointer;
  transition: background-color 120ms ease, color 120ms ease;
}

.spawn-mode-btn:hover {
  color: var(--ae-text-primary);
}

.spawn-mode-btn--active {
  background: var(--ae-accent-primary);
  color: #ffffff;
}

.spawn-mode-btn--yolo {
  background: var(--ae-amber-fg);
  color: #101218;
}

.spawn-offline-warn {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  padding: 6px 9px;
  border-radius: 7px;
  border: 1px solid var(--ae-amber-border);
  background: var(--ae-amber-bg);
  font-size: 11.5px;
}

.spawn-bottom-area {
  border-top: 1px solid var(--ae-border-subtle);
  padding-top: 11px;
  display: flex;
  flex-direction: column;
  gap: 10px;
}

.spawn-agent-card--selected {
  border-color: var(--ae-accent-primary);
  background: var(--ae-accent-primary-soft);
  box-shadow: 0 0 0 1px var(--ae-accent-border);
}

.spawn-start-btn {
  width: 100%;
  justify-content: center;
  height: 36px;
  font-size: 13px;
  font-weight: 600;
}

.rename-modal {
  max-width: 380px;
  width: min(380px, 92vw);
}

/* Quick 1-Tap Spec Notepad Drawer */
.notepad-drawer {
  width: min(520px, 100vw);
}

.notepad-drawer__head {
  align-items: center;
  padding: 12px 16px;
}

.notepad-drawer__title-group {
  display: flex;
  flex-direction: column;
  gap: 5px;
  min-width: 0;
  flex: 1;
}

.notepad-drawer__eyebrow {
  font-size: 10px;
  font-weight: 700;
  letter-spacing: 0.06em;
  color: var(--ae-text-muted);
}

.notepad-drawer__file-bar {
  display: flex;
  align-items: center;
  gap: 6px;
}

.notepad-file-select {
  height: 28px;
  font-size: 12px;
  max-width: 240px;
  width: 100%;
}

.notepad-drawer__head-actions {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  flex-shrink: 0;
}

.notepad-toolbar {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  padding: 8px 16px;
  border-bottom: 1px solid var(--ae-border-subtle);
  background: var(--ae-bg-sunken);
}

.notepad-toolbar__right {
  display: inline-flex;
  align-items: center;
  gap: 8px;
}

.notepad-dirty-pill {
  font-size: 10px;
  padding: 1px 6px;
  border-radius: 99px;
  background: var(--ae-amber-bg);
  border: 1px solid var(--ae-amber-border);
  color: var(--ae-amber-fg);
}

.notepad-error {
  padding: 8px 16px;
  background: var(--ae-rose-bg);
  border-bottom: 1px solid var(--ae-rose-border);
  color: var(--ae-rose-fg);
  font-size: 12px;
}

.notepad-body {
  flex: 1;
  min-height: 0;
  display: flex;
  flex-direction: column;
  overflow: hidden;
}

.notepad-loading {
  padding: 20px 16px;
  font-size: 12.5px;
}

.notepad-editor {
  flex: 1;
  width: 100%;
  min-height: 0;
  padding: 14px 16px;
  border: none;
  background: var(--ae-bg-canvas);
  color: var(--ae-text-primary);
  font-size: 13px;
  line-height: 1.55;
  resize: none;
  outline: none;
}

.notepad-preview {
  flex: 1;
  min-height: 0;
  overflow-y: auto;
  padding: 14px 16px;
  background: var(--ae-bg-canvas);
}

.spawn-env-box {
  display: flex;
  flex-direction: column;
  gap: 6px;
  padding: 9px 11px;
  border-radius: 10px;
  border: 1px solid var(--ae-border-subtle);
  background: var(--ae-bg-sunken);
}

.spawn-env-row {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
}

.spawn-target-role-row {
  display: flex;
  align-items: center;
  gap: 7px;
  flex-wrap: wrap;
}

.spawn-target-role-pill {
  display: inline-flex;
  align-items: center;
  padding: 1px 7px;
  border-radius: 999px;
  font-size: 10.5px;
  font-weight: 600;
  letter-spacing: 0.02em;
  border: 1px solid transparent;
  white-space: nowrap;
}

.spawn-target-role-pill--cyan {
  color: var(--ae-cyan, #22d3ee);
  background: color-mix(in srgb, var(--ae-cyan, #22d3ee) 10%, transparent);
  border-color: color-mix(in srgb, var(--ae-cyan, #22d3ee) 26%, transparent);
}

.spawn-target-role-pill--amber {
  color: var(--ae-amber, #f59e0b);
  background: color-mix(in srgb, var(--ae-amber, #f59e0b) 12%, transparent);
  border-color: color-mix(in srgb, var(--ae-amber, #f59e0b) 28%, transparent);
}

.spawn-env-label {
  font-size: 12px;
  font-weight: 600;
  color: var(--ae-text-secondary);
}

.spawn-env-seg {
  display: inline-flex;
  padding: 2px;
  border-radius: 8px;
  background: var(--ae-bg-surface);
  border: 1px solid var(--ae-border-subtle);
  gap: 2px;
}

.spawn-env-btn {
  border: none;
  background: transparent;
  color: var(--ae-text-secondary);
  font-size: 11.5px;
  font-weight: 550;
  padding: 4px 10px;
  border-radius: 6px;
  cursor: pointer;
  transition: background-color 120ms ease, color 120ms ease;
}

.spawn-env-btn:hover {
  color: var(--ae-text-primary);
}

.spawn-env-btn--active {
  background: var(--ae-accent-primary);
  color: #ffffff;
}

.spawn-env-distro {
  display: flex;
  align-items: center;
  gap: 8px;
}

.spawn-env-select {
  height: 28px;
  padding: 2px 8px;
  font-size: 12px;
}

.spawn-env-hint {
  font-size: 10.5px;
  color: var(--ae-text-muted);
  line-height: 1.35;
}

.spawn-win-chip {
  font-size: 9.5px;
  padding: 1px 5px;
  border-radius: 4px;
  background: var(--ae-bg-hover);
  color: var(--ae-text-muted);
  border: 1px solid var(--ae-border-subtle);
}

.spawn-win-chip--ready {
  background: color-mix(in srgb, var(--ae-accent-primary) 16%, transparent);
  color: var(--ae-accent-primary);
  border-color: color-mix(in srgb, var(--ae-accent-primary) 35%, transparent);
}

.env-badge {
  font-size: 9px;
  font-weight: 700;
  padding: 1px 4px;
  border-radius: 4px;
  letter-spacing: 0.03em;
  flex-shrink: 0;
}

.env-badge--win {
  background: color-mix(in srgb, #38bdf8 18%, transparent);
  color: #38bdf8;
  border: 1px solid color-mix(in srgb, #38bdf8 35%, transparent);
}

.env-badge--wsl {
  background: color-mix(in srgb, #a855f7 18%, transparent);
  color: #c084fc;
  border: 1px solid color-mix(in srgb, #a855f7 35%, transparent);
}

.env-badge--vm {
  background: color-mix(in srgb, #10b981 18%, transparent);
  color: #34d399;
  border: 1px solid color-mix(in srgb, #10b981 35%, transparent);
}

.spawn-agent-grid {
  display: grid;
  grid-template-columns: repeat(2, minmax(0, 1fr));
  gap: 9px;
}

.spawn-agent-card {
  display: flex;
  align-items: center;
  gap: 11px;
  padding: 12px 13px;
  border-radius: 10px;
  border: 1px solid var(--ae-border-default);
  background: var(--ae-bg-sunken);
  color: var(--ae-text-primary);
  text-align: left;
  cursor: pointer;
  transition:
    border-color 120ms ease,
    background-color 120ms ease,
    transform 100ms ease,
    box-shadow 120ms ease;
}

.spawn-agent-card:hover:not(:disabled) {
  background: var(--ae-bg-hover);
  border-color: var(--ae-accent-border);
  box-shadow: 0 3px 12px rgba(0, 0, 0, 0.22);
  transform: translateY(-1px);
}

.spawn-agent-card:active:not(:disabled) {
  transform: translateY(0);
}

.spawn-agent-card:disabled {
  opacity: 0.6;
  cursor: default;
}

.spawn-agent-card--busy {
  border-color: var(--ae-accent-primary);
  background: var(--ae-accent-primary-soft);
}

.spawn-agent-icon {
  width: 36px;
  height: 36px;
  border-radius: 9px;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  flex-shrink: 0;
  border: 1px solid var(--ae-border-subtle);
}

.spawn-agent-icon--blue {
  background: color-mix(in srgb, var(--ae-accent-primary) 16%, transparent);
  border-color: color-mix(in srgb, var(--ae-accent-primary) 35%, transparent);
  color: var(--ae-accent-primary);
}

.spawn-agent-icon--amber {
  background: var(--ae-amber-bg);
  border-color: var(--ae-amber-border);
  color: var(--ae-amber-fg);
}

.spawn-agent-icon--emerald {
  background: var(--ae-emerald-bg);
  border-color: var(--ae-emerald-border);
  color: var(--ae-emerald-fg);
}

.spawn-agent-icon--muted {
  background: var(--ae-bg-elevated);
  border-color: var(--ae-border-default);
  color: var(--ae-text-secondary);
}

.spawn-agent-info {
  min-width: 0;
  flex: 1;
  display: flex;
  flex-direction: column;
  gap: 2px;
}

.spawn-agent-title {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 6px;
  font-size: 13.5px;
  font-weight: 600;
  color: var(--ae-text-primary);
}

.spawn-agent-creating {
  font-size: 10.5px;
  color: var(--ae-accent-primary);
}

.spawn-opts-wrap {
  border-top: 1px solid var(--ae-border-subtle);
  padding-top: 10px;
  display: flex;
  flex-direction: column;
  gap: 10px;
}

.spawn-yolo-row {
  display: flex;
  align-items: center;
  gap: 8px;
  padding: 8px 11px;
  border-radius: 8px;
  border: 1px solid var(--ae-border-subtle);
  background: var(--ae-bg-sunken);
  cursor: pointer;
  user-select: none;
  transition: border-color 120ms ease, background-color 120ms ease;
}

.spawn-yolo-row:hover {
  border-color: var(--ae-border-default);
}

.spawn-yolo-row--active {
  border-color: var(--ae-amber-border);
  background: color-mix(in srgb, var(--ae-amber-bg) 55%, var(--ae-bg-sunken));
}

.spawn-yolo-check {
  width: 14px;
  height: 14px;
  margin: 0;
  accent-color: var(--ae-amber-fg);
  cursor: pointer;
}

.spawn-yolo-label {
  font-size: 12.5px;
  font-weight: 600;
  color: var(--ae-text-primary);
}

.spawn-yolo-row--active .spawn-yolo-label {
  color: var(--ae-amber-fg);
}

.spawn-yolo-hint {
  margin-left: auto;
  font-size: 10.5px;
  color: var(--ae-text-muted);
}

.spawn-opts-toggle {
  display: flex;
  align-items: center;
  gap: 7px;
  width: 100%;
  padding: 5px 7px;
  border-radius: 7px;
  border: 1px solid transparent;
  background: transparent;
  color: var(--ae-text-secondary);
  font-size: 12px;
  font-weight: 550;
  font-family: inherit;
  cursor: pointer;
  transition: background-color 110ms ease, color 110ms ease;
}

.spawn-opts-toggle:hover {
  background: var(--ae-bg-hover);
  color: var(--ae-text-primary);
}

.spawn-opts-summary {
  margin-left: auto;
  font-size: 11px;
  color: var(--ae-text-muted);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  max-width: 240px;
}

.spawn-opts-body {
  display: flex;
  flex-direction: column;
  gap: 10px;
  padding: 2px 2px 0;
}

.stage-pipeline-pill {
  padding: 3px 9px;
  border-radius: 999px;
  border: 1px solid var(--ae-border-subtle);
  background: transparent;
  color: var(--ae-text-muted);
  font-size: 10.5px;
  font-weight: 600;
  cursor: pointer;
  white-space: nowrap;
}

.stage-pipeline-pill:hover {
  color: var(--ae-text-primary);
  border-color: var(--ae-border);
}

.stage-pipeline-pill--protected {
  background: rgba(16, 185, 129, 0.14);
  border-color: rgba(16, 185, 129, 0.38);
  color: #34d399;
}

.review-pill-mini {
  padding: 1px 5px;
  border-radius: 4px;
  background: rgba(245, 158, 11, 0.18);
  color: #fbbf24;
  font-size: 9.5px;
  font-weight: 700;
  flex-shrink: 0;
}

.session-review-strip {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
  padding: 7px 14px;
  border-bottom: 1px solid rgba(245, 158, 11, 0.25);
  background: rgba(245, 158, 11, 0.08);
  flex-wrap: wrap;
}

.srs-left,
.srs-actions {
  display: flex;
  align-items: center;
  gap: 8px;
  flex-wrap: wrap;
}

.srs-badge {
  font-size: 10px;
  font-weight: 700;
  padding: 2px 6px;
  border-radius: 4px;
  background: rgba(245, 158, 11, 0.2);
  color: #fbbf24;
}

.srs-title {
  font-size: 12.5px;
  font-weight: 600;
}

.srs-branch {
  font-size: 11px;
  padding: 1px 6px;
  border-radius: 4px;
  background: rgba(59, 130, 246, 0.15);
  color: #60a5fa;
}

.srs-stats {
  display: inline-flex;
  gap: 5px;
  font-size: 11px;
}

.srs-ins {
  color: #34d399;
}

.srs-del {
  color: #fb7185;
}
</style>
