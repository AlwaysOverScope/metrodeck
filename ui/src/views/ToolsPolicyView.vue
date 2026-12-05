<script setup lang="ts">
import { computed, onMounted, onUnmounted, reactive, ref, watch } from 'vue';
import { useAppStore } from '@/stores/app';
import { useSettingsStore } from '@/stores/settings';
import { isAndroidNativeApp } from '@/services/androidBridge';
import type {
  ExtensionActionSpec,
  ExtensionCatalogItem,
  ExtensionPackage,
  ExtensionPermissionMode,
  ExtensionRuntime,
  ExtensionScope,
  JsonValue,
  PermissionRule,
  PolicyEffect,
} from '@/types/protocol';
import AeStatusBadge from '@/components/AeStatusBadge.vue';

const app = useAppStore();
const settings = useSettingsStore();
const isAndroid = isAndroidNativeApp();

// ============================================================================
// Persistent Always-Allow Agent Tool Rules (Claude / AGY / Codex)
// ============================================================================

interface ToolAllowRuleItem {
  id: string;
  scope: string;
  runtime: string;
  tool_pattern: string;
  created_at?: string;
}

const toolAllowRules = ref<ToolAllowRuleItem[]>([]);
const loadingToolRules = ref(false);
const savingToolRule = ref(false);
const deletingToolRuleId = ref<string | null>(null);
const toolRulesError = ref<string | null>(null);

const toolAllowForm = reactive({
  runtime: 'all' as 'all' | 'claude' | 'agy' | 'codex',
  scopeType: 'global' as 'global' | 'project',
  projectId: '',
  tool_pattern: '',
});

const TOOL_ALLOW_PRESETS: Array<{ label: string; pattern: string }> = [
  { label: 'git', pattern: 'Bash(git *)' },
  { label: 'cargo', pattern: 'Bash(cargo *)' },
  { label: 'npm', pattern: 'Bash(npm *)' },
  { label: 'mcp__metrodeck__*', pattern: 'mcp__metrodeck__*' },
];

watch(
  () => app.activeProject?.id,
  (pid) => {
    if (pid && !toolAllowForm.projectId) {
      toolAllowForm.projectId = pid;
    }
  },
  { immediate: true }
);

function toolPermissionsHeaders(): Record<string, string> {
  const h: Record<string, string> = {
    'Content-Type': 'application/json',
    Accept: 'application/json',
  };
  const tok = settings.authToken?.trim();
  if (tok) h.Authorization = `Bearer ${tok}`;
  return h;
}

function toolPermissionsBase(): string {
  return settings.serverUrl.replace(/\/+$/, '');
}

async function fetchToolAllowRules() {
  loadingToolRules.value = true;
  toolRulesError.value = null;
  try {
    const resp = await fetch(`${toolPermissionsBase()}/api/v1/tool-permissions`, {
      headers: toolPermissionsHeaders(),
    });
    if (!resp.ok) {
      let msg = `HTTP ${resp.status}`;
      try {
        const body = (await resp.json()) as { error?: string };
        if (body?.error) msg = body.error;
      } catch {
        // ignore parse failure
      }
      throw new Error(msg);
    }
    const data = (await resp.json()) as
      | ToolAllowRuleItem[]
      | { rules?: ToolAllowRuleItem[]; permissions?: ToolAllowRuleItem[] };
    if (Array.isArray(data)) {
      toolAllowRules.value = data;
    } else {
      toolAllowRules.value = data.rules ?? data.permissions ?? [];
    }
  } catch (err) {
    toolRulesError.value = err instanceof Error ? err.message : String(err);
  } finally {
    loadingToolRules.value = false;
  }
}

function resolvedToolRuleScope(): string {
  if (toolAllowForm.scopeType === 'project') {
    const pid = toolAllowForm.projectId || app.activeProject?.id || app.projects[0]?.id;
    if (pid) return `project:${pid}`;
  }
  return 'global';
}

async function addToolAllowRule(patternOverride?: string) {
  const pattern = (patternOverride ?? toolAllowForm.tool_pattern).trim();
  if (!pattern || savingToolRule.value) return;
  savingToolRule.value = true;
  toolRulesError.value = null;
  try {
    const resp = await fetch(`${toolPermissionsBase()}/api/v1/tool-permissions`, {
      method: 'POST',
      headers: toolPermissionsHeaders(),
      body: JSON.stringify({
        runtime: toolAllowForm.runtime,
        scope: resolvedToolRuleScope(),
        tool_pattern: pattern,
      }),
    });
    if (!resp.ok) {
      let msg = `HTTP ${resp.status}`;
      try {
        const body = (await resp.json()) as { error?: string };
        if (body?.error) msg = body.error;
      } catch {
        // ignore parse failure
      }
      throw new Error(msg);
    }
    if (!patternOverride) {
      toolAllowForm.tool_pattern = '';
    }
    await fetchToolAllowRules();
  } catch (err) {
    const msg = err instanceof Error ? err.message : String(err);
    toolRulesError.value = msg;
    app.addToast('danger', 'Failed to add tool allow rule', msg);
  } finally {
    savingToolRule.value = false;
  }
}

async function deleteToolAllowRule(id: string) {
  if (!id || deletingToolRuleId.value) return;
  deletingToolRuleId.value = id;
  toolRulesError.value = null;
  try {
    const resp = await fetch(
      `${toolPermissionsBase()}/api/v1/tool-permissions/${encodeURIComponent(id)}`,
      {
        method: 'DELETE',
        headers: toolPermissionsHeaders(),
      }
    );
    if (!resp.ok) {
      let msg = `HTTP ${resp.status}`;
      try {
        const body = (await resp.json()) as { error?: string };
        if (body?.error) msg = body.error;
      } catch {
        // ignore parse failure
      }
      throw new Error(msg);
    }
    toolAllowRules.value = toolAllowRules.value.filter((r) => r.id !== id);
  } catch (err) {
    const msg = err instanceof Error ? err.message : String(err);
    toolRulesError.value = msg;
    app.addToast('danger', 'Failed to delete tool allow rule', msg);
  } finally {
    deletingToolRuleId.value = null;
  }
}

function formatToolRuleRuntime(rt: string): string {
  const low = (rt || 'all').toLowerCase();
  if (low === 'claude') return 'Claude';
  if (low === 'agy') return 'AGY';
  if (low === 'codex') return 'Codex';
  return 'All';
}

function formatToolRuleScope(scope: string): string {
  if (!scope || scope === 'global') return 'Global';
  if (scope.startsWith('project:')) {
    const pid = scope.slice('project:'.length);
    const found = app.projects.find((p) => p.id === pid);
    return found ? `Project: ${found.name}` : `Project: ${pid}`;
  }
  return scope;
}

function hasPresetRule(pattern: string): boolean {
  const scope = resolvedToolRuleScope();
  return toolAllowRules.value.some(
    (r) =>
      r.tool_pattern === pattern &&
      (r.runtime === toolAllowForm.runtime || r.runtime === 'all') &&
      (r.scope === scope || r.scope === 'global')
  );
}

const extSearchQuery = ref('');
const showCustomBuilder = ref(false);
const customBuilderTab = ref<'mcp' | 'script' | 'import'>('mcp');
const showBuilderAdvanced = ref(false);
const showAutoManagedRules = ref(false);
const drawerTab = ref<'settings' | 'test'>('settings');

function handleToolsKeydown(ev: KeyboardEvent) {
  if (ev.key !== 'Escape') return;
  if (selectedExtId.value) {
    selectedExtId.value = null;
  } else if (showCustomBuilder.value) {
    showCustomBuilder.value = false;
  }
}

onMounted(() => {
  window.addEventListener('keydown', handleToolsKeydown);
  void fetchToolAllowRules();
});

onUnmounted(() => {
  window.removeEventListener('keydown', handleToolsKeydown);
});

watch(
  () => settings.serverUrl,
  () => {
    void fetchToolAllowRules();
  }
);

const activeTab = ref<'installed' | 'catalog' | 'policy'>('installed');
const installedStatusFilter = ref<'all' | 'enabled' | 'disabled'>('all');
const busyId = ref<string | null>(null);
const upgradingExtId = ref<string | null>(null);
const upgradingAllExts = ref(false);
const busy = ref(false);

async function handleUpgradeExtension(ext: ExtensionPackage) {
  if (upgradingExtId.value) return;
  upgradingExtId.value = ext.id;
  try {
    const res = await app.upgradeExtension(ext.id);
    if (selectedExtId.value === ext.id && res.extension) {
      syncDrawerFromExt(res.extension);
    }
  } catch (err) {
    app.addToast('danger', `Failed to update ${ext.name}`, String(err));
  } finally {
    upgradingExtId.value = null;
  }
}

async function handleUpgradeAllExtensions() {
  if (upgradingAllExts.value) return;
  upgradingAllExts.value = true;
  try {
    await app.upgradeAllExtensions();
    if (selectedExt.value) {
      syncDrawerFromExt(selectedExt.value);
    }
  } catch (err) {
    app.addToast('danger', 'Failed to update tools', String(err));
  } finally {
    upgradingAllExts.value = false;
  }
}
const activeSttBackend = computed<string>(() => {
  const raw = drawerDraft.config_values?.backend;
  if (typeof raw === 'string' && (raw === 'whisper_cli' || raw === 'openai_compat')) {
    return raw;
  }
  return 'whisper_cli';
});

const sttBackendPipelineInfo = computed<{
  badge: string;
  tone: 'emerald' | 'cyan';
  title: string;
  summary: string;
  detail: string;
}>(() => {
  if (activeSttBackend.value === 'openai_compat') {
    return {
      badge: 'HTTP Multipart · API',
      tone: 'cyan',
      title: 'OpenAI-Compatible Transcription Server',
      summary: 'Captures audio via MediaRecorder and POSTs multipart/form-data to your configured endpoint using your Vault STT_API_KEY.',
      detail: 'Works with OpenAI Whisper, Groq Whisper, or a self-hosted faster-whisper / speaches server on your homelab.',
    };
  }
  return {
    badge: '100% Offline · Local Host',
    tone: 'emerald',
    title: 'Local Whisper CLI',
    summary: 'Captures audio via MediaRecorder, writes a temporary file on the daemon host, and runs the local whisper-cli binary.',
    detail: 'No audio leaves your machine. Set Model Name to your ggml model file path (e.g. /path/to/ggml-base.en.bin) if required.',
  };
});

const VOICE_HOTKEY_PRESETS = ['Alt+Space', 'Ctrl+Shift+V', 'F9', 'Alt+V'];

const hasCoreSttInstalled = computed(() => app.extensions.some((e) => e.id === 'core.stt'));

function matchesInstalledStatus(ext: ExtensionPackage): boolean {
  if (installedStatusFilter.value === 'enabled') return ext.enabled;
  if (installedStatusFilter.value === 'disabled') return !ext.enabled;
  return true;
}

function matchesExtSearch(name: string, id: string, desc: string, tags?: string[]): boolean {
  const q = extSearchQuery.value.trim().toLowerCase();
  if (!q) return true;
  return (
    name.toLowerCase().includes(q) ||
    id.toLowerCase().includes(q) ||
    desc.toLowerCase().includes(q) ||
    (tags ?? []).some((t) => t.toLowerCase().includes(q))
  );
}

const coreExtensions = computed(() =>
  app.extensions.filter(
    (e) =>
      e.kind === 'core' &&
      matchesInstalledStatus(e) &&
      matchesExtSearch(e.name, e.id, e.description, e.tags)
  )
);
const customExtensions = computed(() =>
  app.extensions.filter(
    (e) =>
      e.kind === 'custom' &&
      matchesInstalledStatus(e) &&
      matchesExtSearch(e.name, e.id, e.description, e.tags)
  )
);

async function toggleLocalVoiceFallback() {
  const next = !settings.voiceEnabled;
  settings.voiceEnabled = next;
  const catalogItem = app.extensionCatalog.find((c) => c.id === 'core.stt');
  if (catalogItem && !hasCoreSttInstalled.value) {
    try {
      busyId.value = 'core.stt';
      await app.installExtension({ catalog_id: 'core.stt' });
      await app.updateExtension('core.stt', { enabled: next });
    } catch {
      // keep local toggle working seamlessly on older daemons
    } finally {
      busyId.value = null;
    }
  }
  app.addToast(
    'info',
    `Voice & Speech ${next ? 'enabled' : 'disabled'}`,
    next ? `Hotkey: ${settings.voiceHotkey}` : 'Mic controls and voice hotkeys hidden'
  );
}
const filteredCatalog = computed(() =>
  app.extensionCatalog.filter((c) => matchesExtSearch(c.name, c.id, c.description, c.tags))
);

const manualPermissionRules = computed(() =>
  app.permissions.filter((r) => !r.id.startsWith('ext_'))
);
const autoManagedPermissionRules = computed(() =>
  app.permissions.filter((r) => r.id.startsWith('ext_'))
);
const displayedPermissionRules = computed(() =>
  showAutoManagedRules.value ? app.permissions : manualPermissionRules.value
);

function missingRequiredSecretsCount(ext: ExtensionPackage): number {
  return (ext.secret_fields ?? []).filter((s) => s.required && !s.is_set).length;
}

function permHelpText(pm: ExtensionPermissionMode): string {
  if (pm === 'auto_allow') return 'Agents can run this extension automatically without asking.';
  if (pm === 'ask_approval') return 'Agents must request approval in your Inbox before running actions.';
  return 'Blocked — agents cannot invoke this extension.';
}

function runtimeLabel(rt: ExtensionRuntime): string {
  switch (rt) {
    case 'builtin':
      return 'Core Built-in';
    case 'script':
      return 'Script / CLI';
    case 'http':
      return 'HTTP / Webhook';
    case 'mcp_stdio':
      return 'MCP (stdio)';
    case 'mcp_http':
      return 'MCP (HTTP)';
  }
}

function permLabel(pm: ExtensionPermissionMode): string {
  if (pm === 'auto_allow') return 'Auto-Allow';
  if (pm === 'ask_approval') return 'Ask Approval';
  return 'Off';
}

function permPillClass(pm: ExtensionPermissionMode): string {
  if (pm === 'auto_allow') return 'ae-pill--emerald';
  if (pm === 'ask_approval') return 'ae-pill--amber';
  return '';
}

function infraDisplayName(infraId?: string | null): string {
  if (!infraId) return isAndroidNativeApp() ? 'Default Machine' : 'Local Daemon';
  const found = app.managedInfras.find((i) => i.id === infraId);
  return found ? `Machine: ${found.name}` : `Machine: ${infraId}`;
}

// ============================================================================
// Extension Slide-Over Drawer (Configure, Permissions, Vault Secrets, Test Run)
// ============================================================================

const selectedExtId = ref<string | null>(null);
const selectedExt = computed<ExtensionPackage | null>(
  () => app.extensions.find((e) => e.id === selectedExtId.value) ?? null
);

const drawerDraft = reactive({
  enabled: true,
  permission_mode: 'ask_approval' as ExtensionPermissionMode,
  scope: 'all_projects' as ExtensionScope,
  project_ids: [] as string[],
  target_infra_id: '',
  endpoint: '',
  args_text: '',
  config_values: {} as Record<string, string>,
  secret_inputs: {} as Record<string, string>,
});

const savingDrawer = ref(false);
const copiedManifest = ref(false);

// Live Test Runner inside Drawer
const testActionName = ref('');
const testArgsJson = ref('{}');
const testingAction = ref(false);
const testOutput = ref<string | null>(null);
const testError = ref<string | null>(null);

function openExtensionDrawer(ext: ExtensionPackage, initialTab: 'settings' | 'test' = 'settings') {
  selectedExtId.value = ext.id;
  drawerTab.value = initialTab;
  syncDrawerFromExt(ext);
}

function syncDrawerFromExt(ext: ExtensionPackage) {
  drawerDraft.enabled = ext.enabled;
  drawerDraft.permission_mode = ext.permission_mode;
  drawerDraft.scope = ext.scope;
  drawerDraft.project_ids = [...(ext.project_ids ?? [])];
  drawerDraft.target_infra_id = ext.target_infra_id ?? '';
  drawerDraft.endpoint = ext.endpoint ?? '';
  drawerDraft.args_text = (ext.args ?? []).join(' ');

  const cfgMap: Record<string, string> = {};
  for (const field of ext.config_schema ?? []) {
    const cur = ext.config_values?.[field.key] ?? field.default_value ?? '';
    let val = cur === null || cur === undefined ? '' : String(cur);
    if (ext.id === 'core.stt' && field.key === 'backend' && (!val || val === 'mock')) {
      val = 'whisper_cli';
    }
    cfgMap[field.key] = val;
  }
  drawerDraft.config_values = cfgMap;

  const secMap: Record<string, string> = {};
  for (const sf of ext.secret_fields ?? []) {
    secMap[sf.key] = '';
  }
  drawerDraft.secret_inputs = secMap;

  const firstAction = ext.actions?.[0];
  testActionName.value = firstAction?.name ?? '';
  testArgsJson.value = firstAction?.args_hint?.trim().startsWith('{')
    ? firstAction.args_hint
    : '{}';
  testOutput.value = null;
  testError.value = null;
}

watch(selectedExt, (ext) => {
  if (ext && !savingDrawer.value) {
    // Refresh action selection if MCP discovery added new actions
    if (!testActionName.value && ext.actions.length > 0) {
      testActionName.value = ext.actions[0].name;
      testArgsJson.value = ext.actions[0].args_hint?.trim().startsWith('{')
        ? ext.actions[0].args_hint
        : '{}';
    }
  }
});

function selectTestAction(action: ExtensionActionSpec) {
  testActionName.value = action.name;
  testArgsJson.value = action.args_hint?.trim().startsWith('{') ? action.args_hint : '{}';
  testOutput.value = null;
  testError.value = null;
}

function toggleProjectInScope(projectId: string) {
  const idx = drawerDraft.project_ids.indexOf(projectId);
  if (idx >= 0) {
    drawerDraft.project_ids.splice(idx, 1);
  } else {
    drawerDraft.project_ids.push(projectId);
  }
}

async function quickToggleExtension(ext: ExtensionPackage) {
  busyId.value = ext.id;
  const nextEnabled = !ext.enabled;
  try {
    await app.updateExtension(ext.id, { enabled: nextEnabled });
    if (ext.id === 'core.stt') {
      settings.voiceEnabled = nextEnabled;
    }
    app.addToast(
      'success',
      `${ext.name} ${nextEnabled ? 'enabled' : 'disabled'}`,
      nextEnabled ? `Mode: ${permLabel(ext.permission_mode)}` : 'All actions paused'
    );
  } catch (err) {
    app.addToast('danger', 'Failed to toggle extension', String(err));
  } finally {
    busyId.value = null;
  }
}

async function saveDrawerChanges() {
  const ext = selectedExt.value;
  if (!ext) return;
  savingDrawer.value = true;
  try {
    const cfgOut: Record<string, JsonValue> = {};
    for (const f of ext.config_schema ?? []) {
      const raw = drawerDraft.config_values[f.key] ?? '';
      if (f.field_type === 'number') {
        const n = Number(raw);
        cfgOut[f.key] = Number.isFinite(n) ? n : raw;
      } else if (f.field_type === 'boolean') {
        cfgOut[f.key] = raw === 'true';
      } else {
        cfgOut[f.key] = raw;
      }
    }

    const secretUpdates: Record<string, string> = {};
    for (const [k, v] of Object.entries(drawerDraft.secret_inputs)) {
      if (v.trim() !== '') {
        secretUpdates[k] = v.trim();
      }
    }

    const argsList = drawerDraft.args_text
      .split(/\s+/)
      .map((s) => s.trim())
      .filter(Boolean);

    const res = await app.updateExtension(ext.id, {
      enabled: drawerDraft.enabled,
      permission_mode: drawerDraft.permission_mode,
      scope: drawerDraft.scope,
      project_ids: drawerDraft.project_ids,
      target_infra_id: drawerDraft.target_infra_id,
      endpoint: ext.kind === 'custom' ? drawerDraft.endpoint : undefined,
      args: ext.kind === 'custom' ? argsList : undefined,
      config_values: Object.keys(cfgOut).length > 0 ? cfgOut : undefined,
      secrets: Object.keys(secretUpdates).length > 0 ? secretUpdates : undefined,
    });

    if (ext.id === 'core.stt') {
      settings.voiceEnabled = drawerDraft.enabled;
    }

    // Clear password inputs after storing into Vault
    for (const k of Object.keys(drawerDraft.secret_inputs)) {
      drawerDraft.secret_inputs[k] = '';
    }
    syncDrawerFromExt(res.extension);
    app.addToast('success', `Saved "${ext.name}"`, 'Synced permissions, config & local Vault');
  } catch (err) {
    app.addToast('danger', 'Failed to save extension', String(err));
  } finally {
    savingDrawer.value = false;
  }
}

async function runDiscover(ext: ExtensionPackage) {
  busyId.value = ext.id;
  try {
    const res = await app.discoverExtension(ext.id);
    if (selectedExtId.value === ext.id) {
      syncDrawerFromExt(res.extension);
    }
  } catch (err) {
    app.addToast('danger', 'Health check / discovery failed', String(err));
  } finally {
    busyId.value = null;
  }
}

const confirmUninstallId = ref<string | null>(null);
const confirmDeleteRuleId = ref<string | null>(null);
let confirmToolsTimer: ReturnType<typeof setTimeout> | null = null;

async function runUninstall(ext: ExtensionPackage) {
  if (confirmUninstallId.value !== ext.id) {
    confirmUninstallId.value = ext.id;
    if (confirmToolsTimer) clearTimeout(confirmToolsTimer);
    confirmToolsTimer = setTimeout(() => {
      if (confirmUninstallId.value === ext.id) confirmUninstallId.value = null;
    }, 3500);
    return;
  }
  confirmUninstallId.value = null;
  busyId.value = ext.id;
  try {
    await app.deleteExtension(ext.id);
    if (selectedExtId.value === ext.id) {
      selectedExtId.value = null;
    }
  } catch (err) {
    app.addToast('danger', 'Uninstall failed', String(err));
  } finally {
    busyId.value = null;
  }
}

async function handleDeletePermissionRule(id: string) {
  if (confirmDeleteRuleId.value !== id) {
    confirmDeleteRuleId.value = id;
    if (confirmToolsTimer) clearTimeout(confirmToolsTimer);
    confirmToolsTimer = setTimeout(() => {
      if (confirmDeleteRuleId.value === id) confirmDeleteRuleId.value = null;
    }, 3500);
    return;
  }
  confirmDeleteRuleId.value = null;
  await app.deletePermission(id);
}

async function copyExtensionManifest(ext: ExtensionPackage) {
  try {
    const clean = { ...ext, secret_fields: ext.secret_fields.map((s) => ({ ...s, is_set: false })) };
    await navigator.clipboard.writeText(JSON.stringify(clean, null, 2));
    copiedManifest.value = true;
    setTimeout(() => {
      copiedManifest.value = false;
    }, 1800);
  } catch {
    app.addToast('info', 'Clipboard unavailable');
  }
}

async function runActionTest() {
  const ext = selectedExt.value;
  if (!ext || !testActionName.value) return;
  testingAction.value = true;
  testOutput.value = null;
  testError.value = null;
  try {
    const parsedArgs = testArgsJson.value.trim() ? JSON.parse(testArgsJson.value) : {};
    const res = await app.testExtensionAction(ext.id, {
      action_name: testActionName.value,
      args: parsedArgs,
      project_id: app.activeProject?.id ?? null,
      direct_operator_test: true,
    });
    testOutput.value = JSON.stringify(res.result ?? res, null, 2);
  } catch (err) {
    testError.value = err instanceof Error ? err.message : String(err);
  } finally {
    testingAction.value = false;
  }
}

// ============================================================================
// Tab 2: 1-Click Core Catalog, Guided Custom Extension Builder, URL Import
// ============================================================================

async function installCatalogItem(item: ExtensionCatalogItem) {
  busyId.value = item.id;
  try {
    const res = await app.installExtension({ catalog_id: item.id });
    showCustomBuilder.value = false;
    activeTab.value = 'installed';
    openExtensionDrawer(res.extension);
  } catch (err) {
    app.addToast('danger', `Failed to install ${item.name}`, String(err));
  } finally {
    busyId.value = null;
  }
}

const manifestImportUrl = ref('');
const importingManifest = ref(false);

async function submitManifestUrlImport() {
  if (!manifestImportUrl.value.trim()) return;
  importingManifest.value = true;
  try {
    const res = await app.installExtension({ manifest_url: manifestImportUrl.value.trim() });
    manifestImportUrl.value = '';
    showCustomBuilder.value = false;
    activeTab.value = 'installed';
    openExtensionDrawer(res.extension);
  } catch (err) {
    app.addToast('danger', 'Manifest import failed', String(err));
  } finally {
    importingManifest.value = false;
  }
}

// Lightweight Custom Extension Builder (2 inputs by default, optional Advanced)
const builder = reactive({
  name: '',
  target: '',
  description: '',
  extends_core: [] as string[],
  target_infra_id: '',
  permission_mode: 'ask_approval' as ExtensionPermissionMode,
  actions: [] as Array<{ name: string; description: string; args_hint: string; expose_to_lockai: boolean }>,
  secrets: [] as Array<{ key: string; value: string }>,
});
const creatingCustom = ref(false);

function splitCommandLine(raw: string): string[] {
  const out: string[] = [];
  let cur = '';
  let quote: '"' | "'" | null = null;
  for (let i = 0; i < raw.length; i += 1) {
    const ch = raw[i];
    if (quote) {
      if (ch === quote) {
        quote = null;
      } else {
        cur += ch;
      }
    } else if (ch === '"' || ch === "'") {
      quote = ch;
    } else if (/\s/.test(ch)) {
      if (cur) {
        out.push(cur);
        cur = '';
      }
    } else {
      cur += ch;
    }
  }
  if (cur) out.push(cur);
  return out;
}

const parsedBuilderTarget = computed<{
  runtime: ExtensionRuntime;
  endpoint: string;
  args: string[];
  summary: string;
}>(() => {
  const raw = builder.target.trim();
  const isUrl = /^https?:\/\//i.test(raw);
  if (customBuilderTab.value === 'mcp') {
    if (isUrl) {
      return {
        runtime: 'mcp_http',
        endpoint: raw,
        args: [],
        summary: 'Streamable HTTP MCP · actions auto-discovered on install',
      };
    }
    const tokens = splitCommandLine(raw);
    return {
      runtime: 'mcp_stdio',
      endpoint: tokens[0] ?? '',
      args: tokens.slice(1),
      summary:
        tokens.length > 0
          ? `MCP stdio · ${tokens[0]}${tokens.length > 1 ? ` (${tokens.length - 1} arg${tokens.length > 2 ? 's' : ''})` : ''} · actions auto-discovered`
          : '',
    };
  }
  if (isUrl) {
    return {
      runtime: 'http',
      endpoint: raw,
      args: [],
      summary: 'HTTP webhook endpoint',
    };
  }
  const tokens = splitCommandLine(raw);
  return {
    runtime: 'script',
    endpoint: tokens[0] ?? '',
    args: tokens.slice(1),
    summary:
      tokens.length > 0
        ? `Local script · ${tokens[0]}${tokens.length > 1 ? ` (${tokens.length - 1} arg${tokens.length > 2 ? 's' : ''})` : ''}`
        : '',
  };
});

function toggleCoreDep(coreId: string) {
  const idx = builder.extends_core.indexOf(coreId);
  if (idx >= 0) builder.extends_core.splice(idx, 1);
  else builder.extends_core.push(coreId);
}

function addBuilderActionRow() {
  builder.actions.push({ name: '', description: '', args_hint: '{}', expose_to_lockai: true });
}

function removeBuilderActionRow(idx: number) {
  builder.actions.splice(idx, 1);
}

function addBuilderSecretRow() {
  builder.secrets.push({ key: '', value: '' });
}

function removeBuilderSecretRow(idx: number) {
  builder.secrets.splice(idx, 1);
}

async function submitCustomExtension() {
  const parsed = parsedBuilderTarget.value;
  if (!builder.name.trim() || !parsed.endpoint) return;
  creatingCustom.value = true;
  try {
    const slug = builder.name
      .trim()
      .toLowerCase()
      .replace(/[^a-z0-9]+/g, '_')
      .replace(/^_+|_+$/g, '') || 'custom';

    const isMcp = parsed.runtime === 'mcp_stdio' || parsed.runtime === 'mcp_http';
    const actions: ExtensionActionSpec[] = isMcp
      ? builder.actions
          .filter((a) => a.name.trim())
          .map((a) => ({
            name: a.name.trim(),
            description: a.description.trim(),
            args_hint: a.args_hint.trim() || '{}',
            expose_to_lockai: a.expose_to_lockai,
          }))
      : builder.actions
          .filter((a) => a.name.trim())
          .map((a) => ({
            name: a.name.trim().includes('.') ? a.name.trim() : `${slug}.${a.name.trim()}`,
            description: a.description.trim() || `Run ${a.name.trim()}`,
            args_hint: a.args_hint.trim() || '{}',
            expose_to_lockai: a.expose_to_lockai,
          }));

    if (actions.length === 0 && !isMcp) {
      actions.push({
        name: `${slug}.run`,
        description: builder.description.trim() || `Run ${builder.name.trim()}`,
        args_hint: '{}',
        expose_to_lockai: true,
      });
    }

    const secret_fields = builder.secrets
      .filter((s) => s.key.trim())
      .map((s) => ({
        key: s.key.trim().toUpperCase(),
        label: s.key.trim().toUpperCase(),
        required: true,
        description: 'Stored strictly in local Vault',
        is_set: false,
      }));

    const secrets: Record<string, string> = {};
    for (const s of builder.secrets) {
      if (s.key.trim() && s.value.trim()) {
        secrets[s.key.trim().toUpperCase()] = s.value.trim();
      }
    }

    const res = await app.installExtension({
      name: builder.name.trim(),
      description: builder.description.trim(),
      runtime: parsed.runtime,
      extends_core: [...builder.extends_core],
      endpoint: parsed.endpoint,
      args: parsed.args,
      target_infra_id: builder.target_infra_id || null,
      permission_mode: builder.permission_mode,
      actions,
      secret_fields,
      secrets,
    });

    // Reset builder
    builder.name = '';
    builder.target = '';
    builder.description = '';
    builder.extends_core = [];
    builder.target_infra_id = '';
    builder.permission_mode = 'ask_approval';
    builder.actions = [];
    builder.secrets = [];
    showBuilderAdvanced.value = false;

    showCustomBuilder.value = false;
    activeTab.value = 'installed';
    openExtensionDrawer(res.extension);
  } catch (err) {
    app.addToast('danger', 'Failed to create extension', String(err));
  } finally {
    creatingCustom.value = false;
  }
}

// ============================================================================
// Tab 3: Advanced Policy Prover, Scoped Rules & Audit Log
// ============================================================================

const ruleForm = reactive({
  subject: '*',
  capability: 'invoice.create_draft',
  effect: 'allow' as PolicyEffect,
  reason: '',
});

async function submitRule() {
  if (!ruleForm.subject.trim() || !ruleForm.capability.trim()) return;
  busy.value = true;
  try {
    const rule: PermissionRule = {
      id: `rule_${Date.now().toString(36)}`,
      subject: ruleForm.subject.trim(),
      capability: ruleForm.capability.trim(),
      effect: ruleForm.effect,
      expires_at: null,
      reason: ruleForm.reason.trim() || 'Added via Advanced Policy',
    };
    await app.upsertPermission(rule);
    ruleForm.reason = '';
  } catch (err) {
    app.addToast('danger', 'Failed to save rule', String(err));
  } finally {
    busy.value = false;
  }
}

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
</script>

<template>
  <div class="ext-view">
    <header class="ae-page-header ext-header">
      <div>
        <h1 class="ae-page-title">Extensions &amp; Tools</h1>
        <p class="ae-page-subtitle">
          Install capabilities for agents, configure per-extension permissions, and manage CLI auto-allow rules.
        </p>
      </div>

      <div class="ext-header__controls">
        <div class="ae-segmented">
          <button
            type="button"
            class="ae-segmented__btn"
            :class="{ 'ae-segmented__btn--active': activeTab === 'installed' }"
            @click="activeTab = 'installed'"
          >
            Installed <span class="mono muted">{{ app.extensions.length }}</span>
          </button>
          <button
            type="button"
            class="ae-segmented__btn"
            :class="{ 'ae-segmented__btn--active': activeTab === 'catalog' }"
            @click="activeTab = 'catalog'"
          >
            Catalog <span class="mono muted">{{ app.extensionCatalog.length }}</span>
          </button>
          <button
            type="button"
            class="ae-segmented__btn"
            :class="{ 'ae-segmented__btn--active': activeTab === 'policy' }"
            @click="activeTab = 'policy'"
          >
            Permissions <span class="mono muted">{{ toolAllowRules.length + manualPermissionRules.length }}</span>
          </button>
        </div>

        <button
          v-if="!isAndroid"
          type="button"
          class="ae-btn ae-btn--primary ae-btn--sm"
          @click="
            showCustomBuilder = true;
            showBuilderAdvanced = false;
          "
        >
          + Custom Extension
        </button>
      </div>
    </header>

    <!-- Clean Inline Search & Quick Status Filter on Installed & Catalog tabs -->
    <div v-if="activeTab === 'installed' || activeTab === 'catalog'" class="ext-toolbar">
      <input
        v-model="extSearchQuery"
        type="search"
        class="ae-input ext-search-input"
        :placeholder="
          activeTab === 'installed'
            ? 'Filter installed extensions…'
            : 'Search catalog (e.g. Android, GitHub, Voice, Browser)…'
        "
      />
      <div v-if="activeTab === 'installed'" class="ae-segmented ext-status-filter">
        <button
          type="button"
          class="ae-segmented__btn"
          :class="{ 'ae-segmented__btn--active': installedStatusFilter === 'all' }"
          @click="installedStatusFilter = 'all'"
        >
          All
        </button>
        <button
          type="button"
          class="ae-segmented__btn"
          :class="{ 'ae-segmented__btn--active': installedStatusFilter === 'enabled' }"
          @click="installedStatusFilter = 'enabled'"
        >
          Enabled
        </button>
        <button
          type="button"
          class="ae-segmented__btn"
          :class="{ 'ae-segmented__btn--active': installedStatusFilter === 'disabled' }"
          @click="installedStatusFilter = 'disabled'"
        >
          Disabled
        </button>
      </div>
      <button
        v-if="extSearchQuery"
        type="button"
        class="ae-btn ae-btn--ghost ae-btn--sm"
        @click="extSearchQuery = ''"
      >
        Clear
      </button>
    </div>

    <!-- ================================================================== -->
    <!-- TAB 1: INSTALLED EXTENSIONS (Calm, Scannable Cards)                 -->
    <!-- ================================================================== -->
    <template v-if="activeTab === 'installed'">
      <div v-if="app.outdatedExtensions.length > 0" class="ae-card ext-upgrade-banner">
        <div>
          <strong>
            {{ app.outdatedExtensions.length }}
            {{ app.outdatedExtensions.length === 1 ? 'tool update' : 'tool updates' }} available
          </strong>
          <div class="muted mono" style="font-size: 11.5px; margin-top: 2px">
            {{
              app.outdatedExtensions
                .map((e) => `${e.name} (v${e.version} → v${app.extensionAvailableVersion(e) ?? '?'})`)
                .join(' · ')
            }}
          </div>
        </div>
        <button
          type="button"
          class="ae-btn ae-btn--primary ae-btn--sm"
          :disabled="upgradingAllExts"
          @click="handleUpgradeAllExtensions"
        >
          {{ upgradingAllExts ? 'Updating…' : `Update All (${app.outdatedExtensions.length})` }}
        </button>
      </div>

      <div v-if="app.extensions.length === 0" class="ae-card empty-custom">
        <div>
          <strong>No extensions installed yet</strong>
          <div class="muted" style="font-size: 12.5px; margin-top: 3px">
            Browse the Catalog to add Android Dev Deploy, GitHub, GitLab, Voice STT, or Invoicing in one click.
          </div>
        </div>
        <button
          type="button"
          class="ae-btn ae-btn--primary ae-btn--sm"
          @click="activeTab = 'catalog'"
        >
          Browse Catalog →
        </button>
      </div>

      <template v-else>
        <!-- Custom & Add-on Extensions First (user-installed highlight) -->
        <section v-if="customExtensions.length > 0" class="ext-section">
          <div class="section-row">
            <span class="overline">Custom &amp; Add-on Extensions ({{ customExtensions.length }})</span>
          </div>

          <div class="ext-grid">
            <article
              v-for="ext in customExtensions"
              :key="ext.id"
              class="ae-card ext-card"
              :class="{ 'ext-card--disabled': !ext.enabled }"
              @click="openExtensionDrawer(ext, 'settings')"
            >
              <div class="ext-card-top">
                <div style="min-width: 0">
                  <div class="ext-title-row">
                    <h3 class="ext-name">{{ ext.name }}</h3>
                    <span class="ae-pill mono">{{ runtimeLabel(ext.runtime) }}</span>
                    <span class="ae-pill mono">v{{ ext.version }}</span>
                  </div>
                </div>

                <button
                  type="button"
                  class="toggle-switch"
                  :class="{ 'toggle-switch--on': ext.enabled }"
                  :disabled="busyId === ext.id"
                  :title="ext.enabled ? 'Disable extension' : 'Enable extension'"
                  @click.stop="quickToggleExtension(ext)"
                >
                  <span class="toggle-knob" />
                </button>
              </div>

              <p class="ext-desc">{{ ext.description || 'Custom MetroDeck extension.' }}</p>

              <div class="ext-pills">
                <span class="ae-pill" :class="permPillClass(ext.permission_mode)">
                  {{ permLabel(ext.permission_mode) }}
                </span>
                <span class="ae-pill mono">{{ ext.actions.length }} actions</span>
                <span
                  v-if="ext.compatibility?.uses_apis?.length"
                  class="ae-pill mono"
                  :title="`Uses: ${ext.compatibility.uses_apis.join(', ')}`"
                >
                  Uses {{ ext.compatibility.uses_apis.length }} APIs
                </span>
                <span
                  v-if="ext.compatibility_report?.compatible === false || ext.auto_disabled_reason"
                  class="ae-pill ae-pill--danger"
                  :title="ext.auto_disabled_reason || ext.compatibility_report?.reasons?.join('; ')"
                >
                  Disabled · Incompatible
                </span>
                <span
                  v-if="missingRequiredSecretsCount(ext) > 0"
                  class="ae-pill ae-pill--amber"
                >
                  Needs {{ missingRequiredSecretsCount(ext) }} secret(s)
                </span>
              </div>

              <div class="ext-card-foot" @click.stop>
                <span class="ext-card-state">
                  <span class="ext-state-dot" :class="ext.enabled ? 'ext-state-dot--on' : 'ext-state-dot--off'" />
                  <span>{{ ext.enabled ? 'Active' : 'Disabled' }}</span>
                </span>
                <div style="display: flex; align-items: center; gap: 6px">
                  <button
                    v-if="app.isExtensionUpdateAvailable(ext)"
                    type="button"
                    class="ae-btn ae-btn--primary ae-btn--sm"
                    :disabled="upgradingExtId === ext.id"
                    @click="handleUpgradeExtension(ext)"
                  >
                    {{ upgradingExtId === ext.id ? 'Updating…' : `Update → v${app.extensionAvailableVersion(ext)}` }}
                  </button>
                  <button
                    type="button"
                    class="ae-btn ae-btn--ghost ae-btn--sm"
                    @click="openExtensionDrawer(ext, 'settings')"
                  >
                    Configure →
                  </button>
                </div>
              </div>
            </article>
          </div>
        </section>

        <!-- Core Extensions -->
        <section v-if="coreExtensions.length > 0 || !hasCoreSttInstalled" class="ext-section">
          <div class="section-row">
            <span class="overline">Core Extensions ({{ coreExtensions.length + (hasCoreSttInstalled ? 0 : 1) }})</span>
          </div>

          <div class="ext-grid">
            <!-- Built-in Voice & Speech card fallback when connected to an older daemon before core.stt is seeded -->
            <article
              v-if="
                !hasCoreSttInstalled &&
                (installedStatusFilter === 'all' ||
                  (installedStatusFilter === 'enabled' && settings.voiceEnabled) ||
                  (installedStatusFilter === 'disabled' && !settings.voiceEnabled)) &&
                matchesExtSearch('Voice & Speech (Mic / STT)', 'core.stt', 'Push-to-talk microphone input and voice hotkeys', ['voice', 'mic', 'stt', 'speak'])
              "
              class="ae-card ext-card"
              :class="{ 'ext-card--disabled': !settings.voiceEnabled }"
              @click="toggleLocalVoiceFallback"
            >
              <div class="ext-card-top">
                <div style="min-width: 0">
                  <div class="ext-title-row">
                    <h3 class="ext-name">Voice &amp; Speech (Mic / STT)</h3>
                    <span class="ae-pill ae-pill--cyan">Core</span>
                  </div>
                </div>
                <button
                  type="button"
                  class="toggle-switch"
                  :class="{ 'toggle-switch--on': settings.voiceEnabled }"
                  :disabled="busyId === 'core.stt'"
                  :title="settings.voiceEnabled ? 'Disable Voice & Speech' : 'Enable Voice & Speech'"
                  @click.stop="toggleLocalVoiceFallback"
                >
                  <span class="toggle-knob" />
                </button>
              </div>
              <p class="ext-desc">
                Push-to-talk and toggle microphone input in Chat and Tmux, plus speech-to-text transcription. Disable to hide mic controls and voice hotkeys.
              </p>
              <div class="ext-pills">
                <span class="ae-pill mono">{{ settings.voiceMode === 'hold' ? 'Hold' : 'Toggle' }} · {{ settings.voiceHotkey }}</span>
              </div>
              <div class="ext-card-foot" @click.stop>
                <span class="ext-card-state">
                  <span class="ext-state-dot" :class="settings.voiceEnabled ? 'ext-state-dot--on' : 'ext-state-dot--off'" />
                  <span>{{ settings.voiceEnabled ? 'Active' : 'Disabled' }}</span>
                </span>
                <button
                  type="button"
                  class="ae-btn ae-btn--ghost ae-btn--sm"
                  @click="toggleLocalVoiceFallback"
                >
                  {{ settings.voiceEnabled ? 'Disable' : 'Enable' }}
                </button>
              </div>
            </article>

            <article
              v-for="ext in coreExtensions"
              :key="ext.id"
              class="ae-card ext-card"
              :class="{ 'ext-card--disabled': !ext.enabled }"
              @click="openExtensionDrawer(ext, 'settings')"
            >
              <div class="ext-card-top">
                <div style="min-width: 0">
                  <div class="ext-title-row">
                    <h3 class="ext-name">{{ ext.name }}</h3>
                    <span class="ae-pill ae-pill--cyan">Core</span>
                    <span
                      class="ae-pill mono"
                      :class="app.isExtensionUpdateAvailable(ext) ? 'ae-pill--amber' : ''"
                    >
                      v{{ ext.version }}<template v-if="app.isExtensionUpdateAvailable(ext)"> → v{{ app.extensionAvailableVersion(ext) }}</template>
                    </span>
                  </div>
                </div>

                <button
                  type="button"
                  class="toggle-switch"
                  :class="{ 'toggle-switch--on': ext.enabled }"
                  :disabled="busyId === ext.id"
                  :title="ext.enabled ? 'Disable extension' : 'Enable extension'"
                  @click.stop="quickToggleExtension(ext)"
                >
                  <span class="toggle-knob" />
                </button>
              </div>

              <p class="ext-desc">{{ ext.description }}</p>

              <div class="ext-pills">
                <span class="ae-pill" :class="permPillClass(ext.permission_mode)">
                  {{ permLabel(ext.permission_mode) }}
                </span>
                <span class="ae-pill mono">{{ ext.actions.length }} {{ ext.actions.length === 1 ? 'tool' : 'tools' }}</span>
                <span
                  v-if="ext.compatibility?.uses_apis?.length"
                  class="ae-pill mono"
                  :title="`Uses: ${ext.compatibility.uses_apis.join(', ')}`"
                >
                  Uses {{ ext.compatibility.uses_apis.length }} APIs
                </span>
                <span
                  v-if="ext.compatibility_report?.compatible === false || ext.auto_disabled_reason"
                  class="ae-pill ae-pill--danger"
                  :title="ext.auto_disabled_reason || ext.compatibility_report?.reasons?.join('; ')"
                >
                  Disabled · Incompatible
                </span>
                <span
                  v-if="missingRequiredSecretsCount(ext) > 0"
                  class="ae-pill ae-pill--amber"
                >
                  Needs {{ missingRequiredSecretsCount(ext) }} secret(s)
                </span>
              </div>

              <div class="ext-card-foot" @click.stop>
                <span class="ext-card-state">
                  <span class="ext-state-dot" :class="ext.enabled ? 'ext-state-dot--on' : 'ext-state-dot--off'" />
                  <span>{{ ext.enabled ? 'Active' : 'Disabled' }}</span>
                </span>
                <div style="display: flex; align-items: center; gap: 6px">
                  <button
                    v-if="app.isExtensionUpdateAvailable(ext)"
                    type="button"
                    class="ae-btn ae-btn--primary ae-btn--sm"
                    :disabled="upgradingExtId === ext.id"
                    @click="handleUpgradeExtension(ext)"
                  >
                    {{ upgradingExtId === ext.id ? 'Updating…' : `Update → v${app.extensionAvailableVersion(ext)}` }}
                  </button>
                  <button
                    type="button"
                    class="ae-btn ae-btn--ghost ae-btn--sm"
                    @click="openExtensionDrawer(ext, 'settings')"
                  >
                    Configure →
                  </button>
                </div>
              </div>
            </article>
          </div>
        </section>

        <div
          v-if="coreExtensions.length === 0 && customExtensions.length === 0 && extSearchQuery"
          class="ae-empty"
        >
          No installed extensions match “{{ extSearchQuery }}”.
        </div>
      </template>
    </template>

    <!-- ================================================================== -->
    <!-- TAB 2: 1-CLICK CATALOG                                              -->
    <!-- ================================================================== -->
    <template v-else-if="activeTab === 'catalog'">
      <!-- 1-Click Extensions Catalog Grid -->
      <section class="ext-section">
        <div class="section-row">
          <span class="overline">Available Extensions ({{ filteredCatalog.length }})</span>
          <span class="muted" style="font-size: 12px">1-click install with automatic agent MCP discovery</span>
        </div>

        <div v-if="filteredCatalog.length === 0" class="ae-empty">
          No catalog extensions match “{{ extSearchQuery }}”.
        </div>

        <div v-else class="ext-grid">
          <article
            v-for="item in filteredCatalog"
            :key="item.id"
            class="ae-card ext-card"
          >
            <div class="ext-card-top">
              <div style="min-width: 0">
                <div class="ext-title-row">
                  <h3 class="ext-name">{{ item.name }}</h3>
                  <span
                    class="ae-pill"
                    :class="item.kind === 'core' ? 'ae-pill--cyan' : 'ae-pill--indigo'"
                  >
                    {{ item.kind === 'core' ? 'Core' : 'Installable' }}
                  </span>
                  <span class="ae-pill mono">v{{ item.version }}</span>
                </div>
              </div>
              <button
                v-if="item.installed"
                type="button"
                class="ae-btn ae-btn--ghost ae-btn--sm"
                @click="
                  () => {
                    const found = app.extensions.find((e) => e.id === item.id);
                    activeTab = 'installed';
                    if (found) openExtensionDrawer(found, 'settings');
                  }
                "
              >
                Configure →
              </button>
              <button
                v-else
                type="button"
                class="ae-btn ae-btn--primary ae-btn--sm"
                :disabled="busyId === item.id"
                @click="installCatalogItem(item)"
              >
                {{ busyId === item.id ? 'Installing…' : '+ Install' }}
              </button>
            </div>

            <p class="ext-desc">{{ item.description }}</p>

            <div class="ext-pills">
              <span v-for="a in item.actions.slice(0, 3)" :key="a.name" class="ae-pill mono">
                {{ a.name }}
              </span>
              <span v-if="item.actions.length > 3" class="ae-pill mono muted">
                +{{ item.actions.length - 3 }} more
              </span>
              <span
                v-if="item.compatibility?.uses_apis?.length"
                class="ae-pill mono muted"
                :title="`Uses: ${item.compatibility.uses_apis.join(', ')}`"
              >
                Uses {{ item.compatibility.uses_apis.length }} APIs
              </span>
            </div>
          </article>
        </div>
      </section>
    </template>

    <!-- ================================================================== -->
    <!-- TAB 3: UNIFIED PERMISSIONS (CLI Always-Allow + Policy Overrides)    -->
    <!-- ================================================================== -->
    <template v-else>
      <!-- Section A: Agent CLI Always-Allow Rules (Claude / AGY / Codex) -->
      <section class="ae-card allow-tools-card">
        <div class="section-row">
          <div>
            <div style="display: flex; align-items: center; gap: 8px; flex-wrap: wrap">
              <h2 class="allow-tools-title">Agent CLI Auto-Allow</h2>
              <span class="ae-pill ae-pill--emerald mono">{{ toolAllowRules.length }} active</span>
            </div>
            <p class="muted" style="margin: 4px 0 0; font-size: 12.5px">
              Commands agents can run inside Claude, AGY, and Codex sessions without prompting every time.
            </p>
          </div>
          <button
            type="button"
            class="ae-btn ae-btn--ghost ae-btn--sm"
            :disabled="loadingToolRules"
            @click="fetchToolAllowRules"
          >
            {{ loadingToolRules ? 'Refreshing…' : 'Refresh' }}
          </button>
        </div>

        <form class="allow-tools-form" @submit.prevent="addToolAllowRule()">
          <div class="ae-field">
            <label class="ae-label">Runtime</label>
            <select v-model="toolAllowForm.runtime" class="ae-select">
              <option value="all">All (Claude / AGY / Codex)</option>
              <option value="claude">Claude</option>
              <option value="agy">AGY</option>
              <option value="codex">Codex</option>
            </select>
          </div>

          <div class="ae-field">
            <label class="ae-label">Scope</label>
            <div class="allow-scope-row">
              <select v-model="toolAllowForm.scopeType" class="ae-select">
                <option value="global">Global</option>
                <option value="project" :disabled="app.projects.length === 0">Project</option>
              </select>
              <select
                v-if="toolAllowForm.scopeType === 'project' && app.projects.length > 0"
                v-model="toolAllowForm.projectId"
                class="ae-select"
                aria-label="Target project"
              >
                <option v-for="p in app.projects" :key="p.id" :value="p.id">
                  {{ p.name }}
                </option>
              </select>
            </div>
          </div>

          <div class="ae-field allow-pattern-field">
            <label class="ae-label">Tool Pattern</label>
            <div class="allow-pattern-row">
              <input
                v-model="toolAllowForm.tool_pattern"
                type="text"
                class="ae-input mono"
                placeholder="Bash(git *), Edit, mcp__metrodeck__*"
                required
              />
              <button
                type="submit"
                class="ae-btn ae-btn--primary ae-btn--sm"
                :disabled="savingToolRule || !toolAllowForm.tool_pattern.trim()"
              >
                {{ savingToolRule ? 'Adding…' : '+ Add' }}
              </button>
            </div>
          </div>
        </form>

        <div class="allow-presets-row">
          <span class="muted" style="font-size: 11.5px">One-click presets:</span>
          <button
            v-for="preset in TOOL_ALLOW_PRESETS"
            :key="preset.pattern"
            type="button"
            class="ae-btn ae-btn--sm mono"
            :class="hasPresetRule(preset.pattern) ? 'ae-btn--ghost' : ''"
            :disabled="savingToolRule || hasPresetRule(preset.pattern)"
            :title="`Add ${preset.pattern}`"
            @click="addToolAllowRule(preset.pattern)"
          >
            {{ hasPresetRule(preset.pattern) ? `${preset.label} ✓` : `+ ${preset.label}` }}
          </button>
        </div>

        <div v-if="toolRulesError" class="allow-err-strip">
          {{ toolRulesError }}
        </div>

        <div v-if="loadingToolRules && toolAllowRules.length === 0" class="muted" style="font-size: 12.5px">
          Loading auto-allow rules…
        </div>
        <div v-else-if="toolAllowRules.length === 0" class="allow-empty muted">
          No CLI auto-allow rules yet. Pick a preset above to reduce repetitive approval prompts.
        </div>
        <div v-else class="allow-rules-list">
          <div v-for="rule in toolAllowRules" :key="rule.id" class="allow-rule-row">
            <div class="allow-rule-main">
              <span class="ae-pill ae-pill--cyan">{{ formatToolRuleRuntime(rule.runtime) }}</span>
              <span class="ae-pill">{{ formatToolRuleScope(rule.scope) }}</span>
              <code class="allow-rule-pattern mono">{{ rule.tool_pattern }}</code>
            </div>
            <button
              type="button"
              class="ae-btn ae-btn--ghost ae-btn--sm"
              :disabled="deletingToolRuleId === rule.id"
              @click="deleteToolAllowRule(rule.id)"
            >
              {{ deletingToolRuleId === rule.id ? 'Removing…' : 'Delete' }}
            </button>
          </div>
        </div>
      </section>

      <!-- Section B: Tool & Extension Policy Overrides -->
      <section class="ae-card" style="display: flex; flex-direction: column; gap: 14px">
        <div class="section-row">
          <div>
            <h2 class="allow-tools-title">Extension &amp; Tool Policy Overrides</h2>
            <p class="muted" style="margin: 3px 0 0; font-size: 12.5px">
              Most permissions are easiest to set per extension on the <strong>Installed</strong> tab. Add explicit rules here for granular overrides.
            </p>
          </div>
          <label
            v-if="autoManagedPermissionRules.length > 0"
            class="muted"
            style="display: inline-flex; align-items: center; gap: 6px; font-size: 12px; cursor: pointer"
          >
            <input v-model="showAutoManagedRules" type="checkbox" />
            Show {{ autoManagedPermissionRules.length }} auto-managed rules
          </label>
        </div>

        <form @submit.prevent="submitRule">
          <div class="rule-form-grid">
            <div class="ae-field">
              <label class="ae-label">Subject</label>
              <input
                v-model="ruleForm.subject"
                type="text"
                class="ae-input mono"
                placeholder="*, entity:<id>, project:<id>"
                required
              />
            </div>
            <div class="ae-field">
              <label class="ae-label">Action / Tool Glob</label>
              <input
                v-model="ruleForm.capability"
                type="text"
                class="ae-input mono"
                placeholder="android.*, github.*"
                required
              />
            </div>
            <div class="ae-field">
              <label class="ae-label">Decision</label>
              <select v-model="ruleForm.effect" class="ae-select mono">
                <option value="deny">deny</option>
                <option value="require_approval">require_approval</option>
                <option value="allow">allow</option>
              </select>
            </div>
            <div class="ae-field">
              <label class="ae-label">Reason</label>
              <input v-model="ruleForm.reason" type="text" class="ae-input" placeholder="Optional note…" />
            </div>
          </div>
          <div style="margin-top: 10px; display: flex; justify-content: flex-end">
            <button type="submit" class="ae-btn ae-btn--primary ae-btn--sm" :disabled="busy">
              + Add Override Rule
            </button>
          </div>
        </form>

        <div class="ae-table-wrap">
          <table class="ae-table">
            <thead>
              <tr>
                <th>Subject</th>
                <th>Action / Tool</th>
                <th>Decision</th>
                <th>Reason</th>
                <th style="width: 78px" />
              </tr>
            </thead>
            <tbody>
              <tr v-for="r in displayedPermissionRules" :key="r.id">
                <td class="mono">{{ r.subject }}</td>
                <td class="mono">{{ r.capability }}</td>
                <td><AeStatusBadge :value="r.effect" variant="policy" /></td>
                <td class="muted">{{ r.reason }}</td>
                <td>
                  <button
                    type="button"
                    class="ae-btn ae-btn--sm"
                    :class="confirmDeleteRuleId === r.id ? 'ae-btn--danger' : 'ae-btn--ghost'"
                    @click="handleDeletePermissionRule(r.id)"
                  >
                    {{ confirmDeleteRuleId === r.id ? 'Confirm?' : 'Delete' }}
                  </button>
                </td>
              </tr>
              <tr class="baseline-row">
                <td class="mono">* (Default)</td>
                <td class="mono">*</td>
                <td><AeStatusBadge value="deny" variant="policy" /></td>
                <td class="muted">Fail-closed least-privilege fallback</td>
                <td />
              </tr>
            </tbody>
          </table>
        </div>
      </section>

      <!-- Collapsible Advanced Diagnostics (Policy Simulator + Audit Log) -->
      <details class="ae-card collapsible-diag">
        <summary class="collapsible-diag__summary">
          <span class="overline">Policy Simulator &amp; Audit Log</span>
          <span class="muted mono" style="font-size: 11px">{{ app.eventLog.length }} recent events</span>
        </summary>
        <div style="display: flex; flex-direction: column; gap: 16px; margin-top: 14px">
          <div class="sim-row">
            <div class="ae-field" style="flex: 1; min-width: 180px">
              <label class="ae-label">Test Subject</label>
              <input v-model="simSubject" type="text" class="ae-input mono" />
            </div>
            <div class="ae-field" style="flex: 1; min-width: 180px">
              <label class="ae-label">Test Capability</label>
              <input v-model="simCapability" type="text" class="ae-input mono" />
            </div>
            <div
              class="sim-result"
              :class="`sim-result--${simulatedDecision.effect}`"
            >
              <AeStatusBadge :value="simulatedDecision.effect" variant="policy" />
              <div class="mono muted" style="font-size: 11px; margin-top: 5px">
                {{ simulatedDecision.ruleId }} — {{ simulatedDecision.reason }}
              </div>
            </div>
          </div>

          <div class="audit-list mono">
            <div v-if="app.eventLog.length === 0" class="muted">No audit events cached yet.</div>
            <details v-for="ev in app.eventLog.slice(0, 30)" :key="ev.seq" class="audit-item">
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
        </div>
      </details>
    </template>

    <!-- ================================================================== -->
    <!-- EXTENSION CONFIGURATION, VAULT SECRETS & LIVE TEST DRAWER           -->
    <!-- ================================================================== -->
    <Teleport to="body">
      <div v-if="selectedExt" class="drawer-scrim" @click.self="selectedExtId = null">
        <aside class="drawer-panel">
          <div class="drawer-head">
            <div>
              <div style="display: flex; align-items: center; gap: 6px; flex-wrap: wrap">
                <span class="ae-pill ae-pill--cyan">{{
                  selectedExt.kind === 'core' ? 'Core Extension' : runtimeLabel(selectedExt.runtime)
                }}</span>
                <AeStatusBadge :value="selectedExt.health" variant="health" />
              </div>
              <h2 style="margin: 4px 0 0; font-size: 16.5px">{{ selectedExt.name }}</h2>
              <div class="muted mono" style="font-size: 11px; margin-top: 2px; display: flex; align-items: center; gap: 8px; flex-wrap: wrap">
                <span>{{ selectedExt.id }} · v{{ selectedExt.version }}</span>
                <button
                  v-if="app.isExtensionUpdateAvailable(selectedExt)"
                  type="button"
                  class="ae-btn ae-btn--primary ae-btn--xs"
                  :disabled="upgradingExtId === selectedExt.id"
                  @click="handleUpgradeExtension(selectedExt)"
                >
                  {{ upgradingExtId === selectedExt.id ? 'Updating…' : `Update → v${app.extensionAvailableVersion(selectedExt)}` }}
                </button>
              </div>
            </div>
            <button
              type="button"
              class="ae-btn ae-btn--ghost ae-btn--sm"
              @click="selectedExtId = null"
            >
              Close
            </button>
          </div>

          <div class="drawer-tabs">
            <div class="ae-segmented" style="width: 100%">
              <button
                type="button"
                class="ae-segmented__btn"
                style="flex: 1; justify-content: center"
                :class="{ 'ae-segmented__btn--active': drawerTab === 'settings' }"
                @click="drawerTab = 'settings'"
              >
                Settings
              </button>
              <button
                type="button"
                class="ae-segmented__btn"
                style="flex: 1; justify-content: center"
                :class="{ 'ae-segmented__btn--active': drawerTab === 'test' }"
                @click="drawerTab = 'test'"
              >
                Actions &amp; Test ({{ selectedExt.actions.length }})
              </button>
            </div>
          </div>

          <div class="drawer-body">
            <template v-if="drawerTab === 'settings'">
            <!-- Enable + Quick Actions -->
            <div class="drawer-box" style="display: flex; align-items: center; justify-content: space-between; gap: 10px">
              <div>
                <strong style="font-size: 13px">Extension Enabled</strong>
                <div class="muted" style="font-size: 11.5px">
                  {{ selectedExt.health_detail || 'Active and callable by agents via MCP' }}
                </div>
              </div>
              <button
                type="button"
                class="toggle-switch"
                :class="{ 'toggle-switch--on': drawerDraft.enabled }"
                :disabled="selectedExt.compatibility_report?.compatible === false && !drawerDraft.enabled"
                :title="
                  selectedExt.compatibility_report?.compatible === false
                    ? 'Incompatible with current daemon — update to a compatible version to re-enable'
                    : undefined
                "
                @click="drawerDraft.enabled = !drawerDraft.enabled"
              >
                <span class="toggle-knob" />
              </button>
            </div>

            <!-- Declared Compatibility & Daemon APIs Used -->
            <div class="drawer-box">
              <div style="display: flex; align-items: center; justify-content: space-between; gap: 8px; margin-bottom: 8px; flex-wrap: wrap">
                <span class="overline">Compatibility &amp; APIs Used</span>
                <span
                  class="ae-pill mono"
                  :class="
                    selectedExt.compatibility_report?.state === 'auto_upgrade_available'
                      ? 'ae-pill--amber'
                      : selectedExt.compatibility_report?.compatible === false || selectedExt.auto_disabled_reason
                        ? 'ae-pill--danger'
                        : 'ae-pill--emerald'
                  "
                >
                  {{
                    selectedExt.compatibility_report?.state === 'auto_upgrade_available'
                      ? `Update → v${selectedExt.compatibility_report.auto_upgrade_version}`
                      : selectedExt.compatibility_report?.compatible === false || selectedExt.auto_disabled_reason
                        ? 'Incompatible · Auto-Disabled'
                        : 'Compatible'
                  }}
                </span>
              </div>

              <div class="mono muted" style="font-size: 11px; display: flex; gap: 10px; flex-wrap: wrap; margin-bottom: 8px">
                <span v-if="selectedExt.compatibility?.min_daemon_version">
                  Min Daemon: v{{ selectedExt.compatibility.min_daemon_version }}
                </span>
                <span v-if="selectedExt.compatibility?.max_daemon_version">
                  Max Daemon: v{{ selectedExt.compatibility.max_daemon_version }}
                </span>
                <span>Protocol: v{{ selectedExt.compatibility?.protocol_version ?? 1 }}</span>
              </div>

              <div v-if="selectedExt.compatibility?.uses_apis?.length" style="display: flex; gap: 5px; flex-wrap: wrap">
                <span
                  v-for="apiName in selectedExt.compatibility.uses_apis"
                  :key="apiName"
                  class="ae-pill mono"
                  :class="
                    selectedExt.compatibility_report?.missing_apis?.includes(apiName)
                      ? 'ae-pill--danger'
                      : 'ae-pill--emerald'
                  "
                >
                  {{ apiName }}
                </span>
              </div>
              <div v-else class="muted" style="font-size: 11.5px">
                No explicit API list declared (uses baseline runtime contract).
              </div>

              <div
                v-if="selectedExt.auto_disabled_reason || (selectedExt.compatibility_report && !selectedExt.compatibility_report.compatible)"
                class="compat-alert mono"
              >
                <div>
                  {{ selectedExt.auto_disabled_reason || selectedExt.compatibility_report?.reasons?.join('; ') }}
                </div>
                <button
                  v-if="app.isExtensionUpdateAvailable(selectedExt)"
                  type="button"
                  class="ae-btn ae-btn--primary ae-btn--xs"
                  style="margin-top: 8px"
                  :disabled="upgradingExtId === selectedExt.id"
                  @click="handleUpgradeExtension(selectedExt)"
                >
                  {{
                    upgradingExtId === selectedExt.id
                      ? 'Updating…'
                      : `Update to Compatible v${app.extensionAvailableVersion(selectedExt)}`
                  }}
                </button>
              </div>
            </div>

            <!-- Dedicated Desktop Voice Hotkey Controls when configuring core.stt -->
            <div v-if="selectedExt.id === 'core.stt'" class="drawer-box">
              <div class="overline" style="margin-bottom: 8px">Desktop Voice Input</div>
              <div class="ext-voice-row">
                <span class="muted" style="font-size: 12px">Activation Mode</span>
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
              <div class="ext-voice-row" style="margin-top: 8px">
                <span class="muted" style="font-size: 12px">Hotkey</span>
                <div style="display: flex; gap: 5px; flex-wrap: wrap">
                  <button
                    v-for="preset in VOICE_HOTKEY_PRESETS"
                    :key="preset"
                    type="button"
                    class="ae-pill mono"
                    :class="{ 'ae-pill--accent': settings.voiceHotkey === preset }"
                    style="cursor: pointer"
                    @click="settings.voiceHotkey = preset"
                  >
                    {{ preset }}
                  </button>
                </div>
              </div>
              <label style="display: flex; align-items: center; gap: 8px; margin-top: 10px; font-size: 12px; color: var(--ae-text-secondary); cursor: pointer">
                <input v-model="settings.voiceAutoSend" type="checkbox" />
                <span>Send automatically after speaking</span>
              </label>

              <!-- Live STT Processing Pipeline Explainer -->
              <div class="stt-pipeline-box" :class="`stt-pipeline-box--${sttBackendPipelineInfo.tone}`">
                <div class="stt-pipeline-box__head">
                  <span class="stt-pipeline-box__title">{{ sttBackendPipelineInfo.title }}</span>
                  <span class="ae-pill mono" :class="`ae-pill--${sttBackendPipelineInfo.tone}`">
                    {{ sttBackendPipelineInfo.badge }}
                  </span>
                </div>
                <p class="stt-pipeline-box__desc">{{ sttBackendPipelineInfo.summary }}</p>
                <p class="stt-pipeline-box__detail muted">{{ sttBackendPipelineInfo.detail }}</p>
              </div>
            </div>

            <!-- Visual Permissions & Scope (No raw globs!) -->
            <div class="drawer-box">
              <div class="overline" style="margin-bottom: 8px">Permissions &amp; Project Scope</div>

              <div class="ae-segmented" style="margin-bottom: 6px">
                <button
                  type="button"
                  class="ae-segmented__btn"
                  :class="{ 'ae-segmented__btn--active': drawerDraft.permission_mode === 'off' }"
                  @click="drawerDraft.permission_mode = 'off'"
                >
                  Off
                </button>
                <button
                  type="button"
                  class="ae-segmented__btn"
                  :class="{ 'ae-segmented__btn--active': drawerDraft.permission_mode === 'ask_approval' }"
                  @click="drawerDraft.permission_mode = 'ask_approval'"
                >
                  Ask Approval
                </button>
                <button
                  type="button"
                  class="ae-segmented__btn"
                  :class="{ 'ae-segmented__btn--active': drawerDraft.permission_mode === 'auto_allow' }"
                  @click="drawerDraft.permission_mode = 'auto_allow'"
                >
                  Auto-Allow
                </button>
              </div>
              <p class="muted" style="margin: 0 0 10px; font-size: 11.5px">
                {{ permHelpText(drawerDraft.permission_mode) }}
              </p>

              <div style="display: flex; gap: 12px; font-size: 12.5px; margin-bottom: 8px">
                <label style="display: inline-flex; align-items: center; gap: 5px">
                  <input
                    v-model="drawerDraft.scope"
                    type="radio"
                    value="all_projects"
                  />
                  All Projects
                </label>
                <label style="display: inline-flex; align-items: center; gap: 5px">
                  <input
                    v-model="drawerDraft.scope"
                    type="radio"
                    value="selected_projects"
                  />
                  Selected Projects Only
                </label>
              </div>

              <div
                v-if="drawerDraft.scope === 'selected_projects'"
                style="display: flex; flex-wrap: wrap; gap: 6px; margin-top: 6px"
              >
                <label
                  v-for="p in app.projects"
                  :key="p.id"
                  class="core-check-chip"
                  :class="{ 'core-check-chip--active': drawerDraft.project_ids.includes(p.id) }"
                >
                  <input
                    type="checkbox"
                    :checked="drawerDraft.project_ids.includes(p.id)"
                    @change="toggleProjectInScope(p.id)"
                  />
                  <span>{{ p.name }}</span>
                </label>
              </div>
            </div>

            <!-- Execution Target Host (Local Daemon vs Managed Infra) -->
            <div class="drawer-box">
              <label class="ae-label">Execution Target</label>
              <select v-model="drawerDraft.target_infra_id" class="ae-select">
                <option value="">
                  {{ isAndroidNativeApp() ? 'Default Machine (auto)' : 'Local metrodeck-daemon (default)' }}
                </option>
                <option v-for="inf in app.managedInfras" :key="inf.id" :value="inf.id">
                  Machine: {{ inf.name }} ({{ inf.mode }})
                </option>
              </select>
              <div
                v-if="selectedExt.extends_core.length > 0"
                style="display: flex; gap: 6px; flex-wrap: wrap; margin-top: 8px"
              >
                <span class="muted" style="font-size: 11.5px">Extends Core:</span>
                <span
                  v-for="dep in selectedExt.extends_core"
                  :key="dep"
                  class="ae-pill ae-pill--indigo mono"
                >
                  {{ dep }}
                </span>
              </div>
            </div>

            <!-- Custom Runtime Command / URL -->
            <div v-if="selectedExt.kind === 'custom'" class="drawer-box">
              <div class="overline" style="margin-bottom: 8px">Runtime Endpoint</div>
              <div class="ae-field" style="margin-bottom: 8px">
                <label class="ae-label">Command or URL</label>
                <input v-model="drawerDraft.endpoint" type="text" class="ae-input mono" />
              </div>
              <div
                v-if="selectedExt.runtime === 'script' || selectedExt.runtime === 'mcp_stdio'"
                class="ae-field"
              >
                <label class="ae-label">Arguments</label>
                <input v-model="drawerDraft.args_text" type="text" class="ae-input mono" />
              </div>
            </div>

            <!-- Configuration Fields -->
            <div v-if="selectedExt.config_schema.length > 0" class="drawer-box">
              <div class="overline" style="margin-bottom: 8px">Configuration</div>
              <div style="display: flex; flex-direction: column; gap: 10px">
                <div v-for="field in selectedExt.config_schema" :key="field.key" class="ae-field">
                  <div
                    v-if="field.field_type === 'boolean'"
                    style="display: flex; align-items: center; justify-content: space-between; gap: 10px"
                  >
                    <div>
                      <label class="ae-label">{{ field.label }}</label>
                      <div v-if="field.description" class="muted" style="font-size: 11px">
                        {{ field.description }}
                      </div>
                    </div>
                    <button
                      type="button"
                      class="toggle-switch"
                      :class="{ 'toggle-switch--on': drawerDraft.config_values[field.key] === 'true' }"
                      @click="
                        drawerDraft.config_values[field.key] =
                          drawerDraft.config_values[field.key] === 'true' ? 'false' : 'true'
                      "
                    >
                      <span class="toggle-knob" />
                    </button>
                  </div>
                  <template v-else>
                    <label class="ae-label">{{ field.label }}</label>
                    <select
                      v-if="field.field_type === 'select'"
                      v-model="drawerDraft.config_values[field.key]"
                      class="ae-select mono"
                    >
                      <option
                        v-for="opt in selectedExt.id === 'core.stt' && field.key === 'backend'
                          ? field.options.filter((o) => o !== 'mock')
                          : field.options"
                        :key="opt"
                        :value="opt"
                      >
                        {{ opt }}
                      </option>
                    </select>
                    <input
                      v-else
                      v-model="drawerDraft.config_values[field.key]"
                      :type="field.field_type === 'number' ? 'number' : 'text'"
                      class="ae-input mono"
                      :placeholder="field.description"
                    />
                    <div v-if="field.description" class="muted" style="font-size: 11px">
                      {{ field.description }}
                    </div>
                  </template>
                </div>
              </div>
            </div>

            <!-- Local Vault Secrets -->
            <div v-if="selectedExt.secret_fields.length > 0" class="drawer-box">
              <div class="section-row" style="margin-bottom: 8px">
                <span class="overline">Local Vault Secrets</span>
                <span class="ae-pill ae-pill--emerald">Never synced to Git</span>
              </div>
              <div style="display: flex; flex-direction: column; gap: 10px">
                <div v-for="sf in selectedExt.secret_fields" :key="sf.key" class="ae-field">
                  <div style="display: flex; justify-content: space-between; align-items: center">
                    <label class="ae-label">{{ sf.label }} <span class="mono">({{ sf.key }})</span></label>
                    <span
                      class="ae-pill"
                      :class="sf.is_set ? 'ae-pill--emerald' : 'ae-pill--amber'"
                    >
                      {{ sf.is_set ? 'Configured' : 'Not Set' }}
                    </span>
                  </div>
                  <input
                    v-model="drawerDraft.secret_inputs[sf.key]"
                    type="password"
                    class="ae-input mono"
                    :placeholder="sf.is_set ? '•••••••• (enter new value to rotate)' : 'Paste secret value'"
                  />
                </div>
              </div>
            </div>

            </template>

            <!-- TAB B: Actions & Live Test Runner -->
            <template v-else>
            <div class="drawer-box">
              <div class="overline" style="margin-bottom: 8px">
                Actions &amp; Live Test Runner ({{ selectedExt.actions.length }})
              </div>

              <div v-if="selectedExt.actions.length === 0" class="muted" style="font-size: 12px">
                No actions discovered yet. Click <strong>Rediscover MCP Tools</strong> or add actions.
              </div>

              <template v-else>
                <div style="display: flex; gap: 6px; flex-wrap: wrap; margin-bottom: 10px">
                  <button
                    v-for="act in selectedExt.actions"
                    :key="act.name"
                    type="button"
                    class="ae-btn ae-btn--sm mono"
                    :class="testActionName === act.name ? 'ae-btn--primary' : 'ae-btn--ghost'"
                    @click="selectTestAction(act)"
                  >
                    {{ act.name }}
                  </button>
                </div>

                <p
                  v-if="selectedExt.actions.find((a) => a.name === testActionName)?.description"
                  class="muted"
                  style="font-size: 12px; margin: 0 0 10px"
                >
                  {{ selectedExt.actions.find((a) => a.name === testActionName)?.description }}
                </p>

                <div class="ae-field" style="margin-bottom: 8px">
                  <label class="ae-label">Arguments (JSON)</label>
                  <textarea
                    v-model="testArgsJson"
                    rows="4"
                    class="ae-textarea mono"
                    style="font-size: 11.5px"
                  />
                </div>

                <button
                  type="button"
                  class="ae-btn ae-btn--primary ae-btn--sm"
                  :disabled="testingAction || !testActionName"
                  @click="runActionTest"
                >
                  {{ testingAction ? 'Running…' : `Run ${testActionName}` }}
                </button>

                <div v-if="testError" class="ae-pill ae-pill--rose" style="margin-top: 8px; display: block">
                  {{ testError }}
                </div>
                <pre v-if="testOutput" class="test-pre mono">{{ testOutput }}</pre>
              </template>
            </div>
            </template>
          </div>

          <!-- Sticky Drawer Footer -->
          <div class="drawer-footer">
            <button
              type="button"
              class="ae-btn ae-btn--primary ae-btn--sm"
              :disabled="savingDrawer"
              @click="saveDrawerChanges"
            >
              {{ savingDrawer ? 'Saving…' : 'Save Changes' }}
            </button>
            <button
              type="button"
              class="ae-btn ae-btn--sm"
              :disabled="busyId === selectedExt.id"
              @click="runDiscover(selectedExt)"
            >
              {{
                selectedExt.runtime === 'mcp_stdio' || selectedExt.runtime === 'mcp_http'
                  ? 'Rediscover'
                  : 'Health'
              }}
            </button>
            <button
              type="button"
              class="ae-btn ae-btn--ghost ae-btn--sm"
              @click="copyExtensionManifest(selectedExt)"
            >
              {{ copiedManifest ? 'Copied' : 'Export' }}
            </button>
            <button
              type="button"
              class="ae-btn ae-btn--danger ae-btn--sm"
              style="margin-left: auto"
              :disabled="busyId === selectedExt.id"
              @click="runUninstall(selectedExt)"
            >
              {{ confirmUninstallId === selectedExt.id ? 'Confirm?' : 'Uninstall' }}
            </button>
          </div>
        </aside>
      </div>
    </Teleport>

    <!-- ================================================================== -->
    <!-- COMPACT ADD CUSTOM EXTENSION MODAL                                  -->
    <!-- ================================================================== -->
    <Teleport to="body">
      <div
        v-if="showCustomBuilder"
        class="custom-modal-backdrop"
        @click.self="showCustomBuilder = false"
      >
        <div class="custom-modal" role="dialog" aria-label="Add Custom Extension">
          <div class="custom-modal__head">
            <h3 class="custom-modal__title">Add Custom Extension</h3>
            <button
              type="button"
              class="ae-btn ae-btn--ghost ae-btn--sm"
              @click="showCustomBuilder = false"
            >
              ×
            </button>
          </div>

          <div class="ae-segmented custom-modal__tabs">
            <button
              type="button"
              class="ae-segmented__btn"
              :class="{ 'ae-segmented__btn--active': customBuilderTab === 'mcp' }"
              @click="customBuilderTab = 'mcp'"
            >
              MCP Server
            </button>
            <button
              type="button"
              class="ae-segmented__btn"
              :class="{ 'ae-segmented__btn--active': customBuilderTab === 'script' }"
              @click="customBuilderTab = 'script'"
            >
              Script / Webhook
            </button>
            <button
              type="button"
              class="ae-segmented__btn"
              :class="{ 'ae-segmented__btn--active': customBuilderTab === 'import' }"
              @click="customBuilderTab = 'import'"
            >
              Import URL
            </button>
          </div>

          <!-- Mode 3: Import Manifest JSON URL -->
          <form
            v-if="customBuilderTab === 'import'"
            class="custom-modal__form"
            @submit.prevent="submitManifestUrlImport"
          >
            <div class="ae-field">
              <label class="ae-label">Manifest URL</label>
              <input
                v-model="manifestImportUrl"
                type="url"
                class="ae-input mono"
                placeholder="https://raw.githubusercontent.com/org/repo/main/metrodeck-extension.json"
                required
                autofocus
              />
            </div>

            <div class="custom-modal__foot">
              <button
                type="button"
                class="ae-btn ae-btn--ghost ae-btn--sm"
                @click="showCustomBuilder = false"
              >
                Cancel
              </button>
              <button
                type="submit"
                class="ae-btn ae-btn--primary ae-btn--sm"
                :disabled="importingManifest"
              >
                {{ importingManifest ? 'Importing…' : 'Import' }}
              </button>
            </div>
          </form>

          <!-- Mode 1 & 2: MCP Server or Script / Webhook (2 fields + optional Advanced) -->
          <form v-else class="custom-modal__form" @submit.prevent="submitCustomExtension">
            <div class="ae-field">
              <label class="ae-label">Name</label>
              <input
                v-model="builder.name"
                type="text"
                class="ae-input"
                :placeholder="
                  customBuilderTab === 'mcp' ? 'e.g. Linear MCP' : 'e.g. Android Dev Deploy'
                "
                required
                autofocus
              />
            </div>

            <div class="ae-field">
              <label class="ae-label">
                {{ customBuilderTab === 'mcp' ? 'Command or MCP URL' : 'Command or Webhook URL' }}
              </label>
              <input
                v-model="builder.target"
                type="text"
                class="ae-input mono"
                :placeholder="
                  customBuilderTab === 'mcp'
                    ? 'npx -y @modelcontextprotocol/server-filesystem /srv/data'
                    : 'python3 /path/to/extension.py'
                "
                required
              />
              <span v-if="parsedBuilderTarget.summary" class="custom-modal__hint mono">
                {{ parsedBuilderTarget.summary }}
              </span>
            </div>

            <button
              type="button"
              class="custom-modal__adv-toggle"
              @click="showBuilderAdvanced = !showBuilderAdvanced"
            >
              <span>{{ showBuilderAdvanced ? 'Hide advanced options' : 'Advanced options' }}</span>
              <span class="mono muted" style="font-size: 11px">
                {{ showBuilderAdvanced ? '▴' : '▾' }}
              </span>
            </button>

            <div v-if="showBuilderAdvanced" class="custom-modal__advanced">
              <div class="ae-field">
                <label class="ae-label">Description</label>
                <input
                  v-model="builder.description"
                  type="text"
                  class="ae-input"
                  placeholder="Optional short note for agents"
                />
              </div>

              <div class="ae-grid-2">
                <div class="ae-field">
                  <label class="ae-label">Permissions</label>
                  <select v-model="builder.permission_mode" class="ae-select">
                    <option value="ask_approval">Ask Approval</option>
                    <option value="auto_allow">Auto-Allow</option>
                    <option value="off">Off (Test Only)</option>
                  </select>
                </div>
                <div class="ae-field">
                  <label class="ae-label">Run On</label>
                  <select v-model="builder.target_infra_id" class="ae-select">
                    <option value="">Local daemon</option>
                    <option v-for="inf in app.managedInfras" :key="inf.id" :value="inf.id">
                      {{ inf.name }}
                    </option>
                  </select>
                </div>
              </div>

              <div class="ae-field">
                <div class="section-row">
                  <label class="ae-label" style="margin: 0">Vault Secrets</label>
                  <button
                    type="button"
                    class="ae-btn ae-btn--ghost ae-btn--sm"
                    @click="addBuilderSecretRow"
                  >
                    + Add secret
                  </button>
                </div>
                <div v-for="(sec, idx) in builder.secrets" :key="idx" class="custom-modal__pair">
                  <input
                    v-model="sec.key"
                    type="text"
                    class="ae-input mono"
                    placeholder="API_KEY"
                  />
                  <input
                    v-model="sec.value"
                    type="password"
                    class="ae-input mono"
                    placeholder="Value (optional)"
                  />
                  <button
                    type="button"
                    class="ae-btn ae-btn--ghost ae-btn--sm"
                    @click="removeBuilderSecretRow(idx)"
                  >
                    ×
                  </button>
                </div>
              </div>

              <div v-if="customBuilderTab === 'script'" class="ae-field">
                <div class="section-row">
                  <label class="ae-label" style="margin: 0">Actions (defaults to .run)</label>
                  <button
                    type="button"
                    class="ae-btn ae-btn--ghost ae-btn--sm"
                    @click="addBuilderActionRow"
                  >
                    + Add action
                  </button>
                </div>
                <div v-for="(act, idx) in builder.actions" :key="idx" class="custom-modal__pair">
                  <input
                    v-model="act.name"
                    type="text"
                    class="ae-input mono"
                    placeholder="action_name"
                  />
                  <input
                    v-model="act.description"
                    type="text"
                    class="ae-input"
                    placeholder="Description"
                  />
                  <button
                    type="button"
                    class="ae-btn ae-btn--ghost ae-btn--sm"
                    @click="removeBuilderActionRow(idx)"
                  >
                    ×
                  </button>
                </div>
              </div>

              <div v-if="app.extensionCatalog.length > 0" class="ae-field">
                <label class="ae-label">Extends Core (Optional)</label>
                <div style="display: flex; gap: 6px; flex-wrap: wrap">
                  <label
                    v-for="core in app.extensionCatalog"
                    :key="core.id"
                    class="core-check-chip"
                    :class="{ 'core-check-chip--active': builder.extends_core.includes(core.id) }"
                  >
                    <input
                      type="checkbox"
                      :checked="builder.extends_core.includes(core.id)"
                      @change="toggleCoreDep(core.id)"
                    />
                    <span>{{ core.name }}</span>
                  </label>
                </div>
              </div>
            </div>

            <div class="custom-modal__foot">
              <button
                type="button"
                class="ae-btn ae-btn--ghost ae-btn--sm"
                @click="showCustomBuilder = false"
              >
                Cancel
              </button>
              <button
                type="submit"
                class="ae-btn ae-btn--primary ae-btn--sm"
                :disabled="creatingCustom || !builder.name.trim() || !parsedBuilderTarget.endpoint"
              >
                {{ creatingCustom ? 'Installing…' : 'Install' }}
              </button>
            </div>
          </form>
        </div>
      </div>
    </Teleport>
  </div>
</template>

<style scoped>
.ext-view {
  display: flex;
  flex-direction: column;
  gap: 18px;
  max-width: 1120px;
  width: 100%;
  margin: 0 auto;
}

.ext-status-filter {
  flex-shrink: 0;
}

.ext-upgrade-banner {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
  flex-wrap: wrap;
  border-color: var(--ae-amber-border);
  background: var(--ae-amber-bg);
}

.ext-card-state {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  font-size: 11.5px;
  color: var(--ae-text-muted);
}

.ext-state-dot {
  width: 7px;
  height: 7px;
  border-radius: 99px;
  flex-shrink: 0;
}

.ext-state-dot--on {
  background: var(--ae-emerald-fg);
}

.ext-state-dot--off {
  background: var(--ae-text-muted);
  opacity: 0.55;
}

.ext-voice-row {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
  flex-wrap: wrap;
}

.stt-pipeline-box {
  margin-top: 12px;
  padding: 10px 12px;
  border-radius: 8px;
  border: 1px solid var(--ae-border-subtle);
  background: var(--ae-bg-sunken);
  display: flex;
  flex-direction: column;
  gap: 5px;
}

.stt-pipeline-box--amber {
  border-color: var(--ae-amber-border);
  background: var(--ae-amber-bg);
}

.stt-pipeline-box--emerald {
  border-color: var(--ae-emerald-border);
  background: var(--ae-emerald-bg);
}

.stt-pipeline-box--cyan {
  border-color: var(--ae-cyan-border, var(--ae-accent-border));
  background: var(--ae-cyan-bg, var(--ae-accent-bg));
}

.stt-pipeline-box__head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  flex-wrap: wrap;
}

.stt-pipeline-box__title {
  font-size: 12px;
  font-weight: 600;
  color: var(--ae-text-primary);
}

.stt-pipeline-box__desc {
  margin: 0;
  font-size: 11.5px;
  line-height: 1.45;
  color: var(--ae-text-primary);
}

.stt-pipeline-box__detail {
  margin: 0;
  font-size: 11px;
  line-height: 1.4;
}

.ext-section {
  display: flex;
  flex-direction: column;
  gap: 10px;
}

.section-row {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
  flex-wrap: wrap;
}

.ext-grid {
  display: grid;
  grid-template-columns: repeat(auto-fill, minmax(min(310px, 100%), 1fr));
  gap: 14px;
}

.ext-card {
  display: flex;
  flex-direction: column;
  gap: 10px;
  cursor: pointer;
  transition: border-color 140ms ease, background 140ms ease, opacity 140ms ease;
}

.ext-card:hover {
  border-color: var(--ae-accent-border);
  background: var(--ae-bg-elevated);
}

.ext-card--disabled {
  opacity: 0.68;
}

.ext-card-top {
  display: flex;
  align-items: flex-start;
  justify-content: space-between;
  gap: 10px;
}

.ext-title-row {
  display: flex;
  align-items: center;
  gap: 7px;
  flex-wrap: wrap;
}

.ext-name {
  margin: 0;
  font-size: 14.5px;
  font-weight: 650;
}

.ext-desc {
  margin: 0;
  font-size: 12.5px;
  color: var(--ae-text-secondary);
  line-height: 1.45;
}

.ext-pills {
  display: flex;
  gap: 6px;
  flex-wrap: wrap;
}

.ext-card-foot {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  padding-top: 8px;
  margin-top: auto;
  border-top: 1px solid var(--ae-border-subtle);
}

.toggle-switch {
  position: relative;
  width: 38px;
  height: 22px;
  border-radius: 999px;
  border: 1px solid var(--ae-border-default);
  background: var(--ae-bg-sunken);
  cursor: pointer;
  flex-shrink: 0;
  padding: 0;
  transition: background 150ms ease, border-color 150ms ease;
}

.toggle-switch--on {
  background: var(--ae-accent-primary);
  border-color: var(--ae-accent-primary);
}

.toggle-knob {
  position: absolute;
  top: 2px;
  left: 2px;
  width: 16px;
  height: 16px;
  border-radius: 50%;
  background: #fff;
  transition: transform 150ms ease;
}

.toggle-switch--on .toggle-knob {
  transform: translateX(16px);
}

.empty-custom {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 14px;
  flex-wrap: wrap;
}

.builder-card {
  display: flex;
  flex-direction: column;
  gap: 14px;
}

.sub-box {
  display: flex;
  flex-direction: column;
  gap: 8px;
  padding: 12px;
  border-radius: 8px;
  background: var(--ae-bg-sunken);
  border: 1px solid var(--ae-border-subtle);
}

.row-3col {
  display: grid;
  grid-template-columns: repeat(3, minmax(0, 1fr));
  gap: 8px;
}

@media (max-width: 760px) {
  .row-3col {
    grid-template-columns: 1fr;
  }
}

.core-check-chip {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  padding: 5px 10px;
  border-radius: 999px;
  border: 1px solid var(--ae-border-subtle);
  background: var(--ae-bg-sunken);
  font-size: 12px;
  cursor: pointer;
}

.core-check-chip--active {
  border-color: var(--ae-accent-border);
  background: var(--ae-accent-primary-soft);
  color: var(--ae-accent-primary);
}

.drawer-scrim {
  position: fixed;
  inset: 0;
  background: var(--ae-bg-overlay);
  backdrop-filter: blur(4px);
  z-index: 70;
  display: flex;
  justify-content: flex-end;
}

.drawer-panel {
  width: min(540px, 100vw);
  height: 100%;
  padding-top: env(safe-area-inset-top, 0px);
  padding-bottom: env(safe-area-inset-bottom, 0px);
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
  padding: 16px 18px;
  overflow-y: auto;
  flex: 1;
  display: flex;
  flex-direction: column;
  gap: 14px;
}

.drawer-box {
  padding: 12px 14px;
  border-radius: 8px;
  background: var(--ae-bg-sunken);
  border: 1px solid var(--ae-border-subtle);
}

.test-pre {
  margin: 10px 0 0;
  padding: 10px;
  border-radius: 6px;
  background: var(--ae-bg-base);
  border: 1px solid var(--ae-border-subtle);
  font-size: 11px;
  max-height: 220px;
  overflow: auto;
  white-space: pre-wrap;
}

.sim-card {
  display: flex;
  flex-direction: column;
  gap: 12px;
}

.sim-row {
  display: flex;
  gap: 12px;
  align-items: flex-end;
  flex-wrap: wrap;
}

.sim-result {
  flex: 1.3;
  min-width: 230px;
  padding: 10px 12px;
  border-radius: var(--ae-radius-sm);
  background: var(--ae-bg-sunken);
  border: 1px solid var(--ae-border-subtle);
}

.sim-result--allow {
  border-color: var(--ae-emerald-border);
}
.sim-result--require_approval {
  border-color: var(--ae-amber-border);
}
.sim-result--deny {
  border-color: var(--ae-rose-border);
}

.rule-form-grid {
  display: grid;
  grid-template-columns: repeat(4, minmax(0, 1fr));
  gap: 10px;
}

@media (max-width: 900px) {
  .rule-form-grid {
    grid-template-columns: repeat(2, minmax(0, 1fr));
  }
}

@media (max-width: 560px) {
  .rule-form-grid {
    grid-template-columns: 1fr;
  }
}

.baseline-row {
  background: var(--ae-bg-sunken);
}

.audit-list {
  display: flex;
  flex-direction: column;
  gap: 6px;
  max-height: 360px;
  overflow-y: auto;
  font-size: 12px;
}

.audit-item {
  background: var(--ae-bg-sunken);
  border: 1px solid var(--ae-border-subtle);
  border-radius: var(--ae-radius-sm);
  padding: 8px 11px;
}

.audit-summary {
  display: flex;
  gap: 8px;
  cursor: pointer;
  align-items: center;
}

.audit-pre {
  margin: 8px 0 0;
  font-size: 11px;
  overflow-x: auto;
  color: var(--ae-text-secondary);
}

/* Persistent Always-Allow Agent Tool Rules */
.allow-tools-card {
  display: flex;
  flex-direction: column;
  gap: 12px;
  padding: 16px 18px;
}

.allow-tools-title {
  margin: 0;
  font-size: 15px;
  font-weight: 650;
  letter-spacing: -0.015em;
}

.allow-tools-form {
  display: grid;
  grid-template-columns: minmax(160px, 0.9fr) minmax(180px, 1.1fr) minmax(240px, 2fr);
  gap: 10px;
  align-items: end;
}

@media (max-width: 900px) {
  .allow-tools-form {
    grid-template-columns: 1fr;
  }
}

.allow-scope-row {
  display: flex;
  gap: 6px;
}

.allow-pattern-row {
  display: flex;
  gap: 8px;
  align-items: center;
}

.allow-pattern-row .ae-input {
  flex: 1;
  min-width: 0;
}

.allow-presets-row {
  display: flex;
  align-items: center;
  gap: 6px;
  flex-wrap: wrap;
}

.allow-err-strip {
  padding: 8px 11px;
  border-radius: var(--ae-radius-sm);
  background: var(--ae-rose-bg);
  border: 1px solid var(--ae-rose-border);
  color: var(--ae-rose-fg);
  font-size: 12px;
}

.allow-empty {
  padding: 12px 14px;
  border-radius: var(--ae-radius-sm);
  border: 1px dashed var(--ae-border-default);
  background: var(--ae-bg-sunken);
  font-size: 12.5px;
}

.allow-rules-list {
  display: flex;
  flex-direction: column;
  gap: 6px;
}

.allow-rule-row {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
  flex-wrap: wrap;
  padding: 8px 11px;
  border-radius: var(--ae-radius-sm);
  border: 1px solid var(--ae-border-subtle);
  background: var(--ae-bg-sunken);
}

.allow-rule-main {
  display: flex;
  align-items: center;
  gap: 8px;
  flex-wrap: wrap;
  min-width: 0;
}

.allow-rule-pattern {
  font-size: 12.5px;
  font-weight: 600;
  color: var(--ae-text-primary);
  word-break: break-all;
}

.ext-header__controls {
  display: flex;
  align-items: center;
  gap: 10px;
  flex-wrap: wrap;
}

.ext-toolbar {
  display: flex;
  align-items: center;
  gap: 8px;
}

.ext-search-input {
  max-width: 380px;
}

.collapsible-diag__summary {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
  cursor: pointer;
  list-style: none;
}

.collapsible-diag__summary::-webkit-details-marker {
  display: none;
}

.drawer-tabs {
  padding: 10px 18px 0;
  flex-shrink: 0;
}

.drawer-footer {
  padding: 12px 18px;
  border-top: 1px solid var(--ae-border-subtle);
  background: var(--ae-bg-elevated);
  display: flex;
  align-items: center;
  gap: 8px;
  flex-wrap: wrap;
  flex-shrink: 0;
}

/* Compact Add Custom Extension Modal */
.custom-modal-backdrop {
  position: fixed;
  inset: 0;
  z-index: 65;
  background: rgba(5, 8, 16, 0.56);
  backdrop-filter: blur(4px);
  display: flex;
  align-items: center;
  justify-content: center;
  padding: 16px;
}

.custom-modal {
  width: min(500px, 100%);
  max-height: min(86vh, 720px);
  overflow-y: auto;
  background: var(--ae-bg-surface);
  border: 1px solid var(--ae-border-strong);
  border-radius: var(--ae-radius-lg, 14px);
  padding: 18px 20px;
  display: flex;
  flex-direction: column;
  gap: 14px;
  box-shadow: 0 24px 60px rgba(0, 0, 0, 0.42);
}

.custom-modal__head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
}

.custom-modal__title {
  margin: 0;
  font-size: 15.5px;
  font-weight: 650;
  letter-spacing: -0.015em;
}

.custom-modal__tabs {
  align-self: flex-start;
}

.custom-modal__form {
  display: flex;
  flex-direction: column;
  gap: 12px;
}

.custom-modal__hint {
  font-size: 11px;
  color: var(--ae-text-muted);
  margin-top: 2px;
}

.custom-modal__adv-toggle {
  align-self: flex-start;
  display: inline-flex;
  align-items: center;
  gap: 6px;
  padding: 3px 0;
  background: none;
  border: none;
  color: var(--ae-text-secondary);
  font-size: 12px;
  font-weight: 500;
  cursor: pointer;
}

.custom-modal__adv-toggle:hover {
  color: var(--ae-text-primary);
}

.custom-modal__advanced {
  display: flex;
  flex-direction: column;
  gap: 12px;
  padding-top: 10px;
  border-top: 1px solid var(--ae-border-subtle);
}

.custom-modal__pair {
  display: grid;
  grid-template-columns: 1fr 1fr auto;
  gap: 6px;
  align-items: center;
}

.custom-modal__foot {
  display: flex;
  justify-content: flex-end;
  gap: 8px;
  padding-top: 6px;
  border-top: 1px solid var(--ae-border-subtle);
}

.compat-alert {
  margin-top: 10px;
  padding: 8px 10px;
  border-radius: 6px;
  font-size: 11.5px;
  color: #fb7185;
  background: rgba(244, 63, 94, 0.1);
  border: 1px solid rgba(244, 63, 94, 0.28);
}

@media (max-width: 760px) {
  .ext-search-input {
    max-width: none;
    flex: 1;
  }

  .sim-result {
    min-width: 0;
  }

  .allow-tools-card {
    padding: 12px;
  }
}
</style>
