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

const allowToolsExpanded = ref(typeof window === 'undefined' ? true : window.innerWidth > 760);

function handleToolsKeydown(ev: KeyboardEvent) {
  if (ev.key === 'Escape' && selectedExtId.value) {
    selectedExtId.value = null;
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
const busyId = ref<string | null>(null);
const busy = ref(false);

const coreExtensions = computed(() => app.extensions.filter((e) => e.kind === 'core'));
const customExtensions = computed(() => app.extensions.filter((e) => e.kind === 'custom'));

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

function openExtensionDrawer(ext: ExtensionPackage) {
  selectedExtId.value = ext.id;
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
    cfgMap[field.key] = cur === null || cur === undefined ? '' : String(cur);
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
  try {
    await app.updateExtension(ext.id, { enabled: !ext.enabled });
    app.addToast(
      'success',
      `${ext.name} ${!ext.enabled ? 'enabled' : 'disabled'}`,
      !ext.enabled ? `Mode: ${permLabel(ext.permission_mode)}` : 'All actions paused'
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
    activeTab.value = 'installed';
    openExtensionDrawer(res.extension);
  } catch (err) {
    app.addToast('danger', 'Manifest import failed', String(err));
  } finally {
    importingManifest.value = false;
  }
}

// Guided Custom Extension Builder (Zero raw JSON!)
const builder = reactive({
  name: '',
  description: '',
  runtime: 'script' as ExtensionRuntime,
  extends_core: [] as string[],
  endpoint: '',
  args_text: '',
  target_infra_id: '',
  permission_mode: 'ask_approval' as ExtensionPermissionMode,
  actions: [
    {
      name: '',
      description: '',
      args_hint: '{}',
      expose_to_lockai: true,
    },
  ],
  secrets: [] as Array<{ key: string; label: string; value: string }>,
});
const creatingCustom = ref(false);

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
  builder.secrets.push({ key: '', label: '', value: '' });
}

function removeBuilderSecretRow(idx: number) {
  builder.secrets.splice(idx, 1);
}

async function submitCustomExtension() {
  if (!builder.name.trim()) return;
  creatingCustom.value = true;
  try {
    const slug = builder.name
      .trim()
      .toLowerCase()
      .replace(/[^a-z0-9]+/g, '_')
      .replace(/^_+|_+$/g, '') || 'custom';

    const actions: ExtensionActionSpec[] =
      builder.runtime === 'mcp_stdio' || builder.runtime === 'mcp_http'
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

    if (
      actions.length === 0 &&
      builder.runtime !== 'mcp_stdio' &&
      builder.runtime !== 'mcp_http'
    ) {
      actions.push({
        name: `${slug}.run`,
        description: builder.description.trim() || `Execute ${builder.name.trim()}`,
        args_hint: '{}',
        expose_to_lockai: true,
      });
    }

    const secret_fields = builder.secrets
      .filter((s) => s.key.trim())
      .map((s) => ({
        key: s.key.trim().toUpperCase(),
        label: s.label.trim() || s.key.trim().toUpperCase(),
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

    const args = builder.args_text
      .split(/\s+/)
      .map((s) => s.trim())
      .filter(Boolean);

    const res = await app.installExtension({
      name: builder.name.trim(),
      description: builder.description.trim(),
      runtime: builder.runtime,
      extends_core: [...builder.extends_core],
      endpoint: builder.endpoint.trim(),
      args,
      target_infra_id: builder.target_infra_id || null,
      permission_mode: builder.permission_mode,
      actions,
      secret_fields,
      secrets,
    });

    // Reset builder
    builder.name = '';
    builder.description = '';
    builder.endpoint = '';
    builder.args_text = '';
    builder.extends_core = [];
    builder.actions = [{ name: '', description: '', args_hint: '{}', expose_to_lockai: true }];
    builder.secrets = [];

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
    <header class="ae-page-header">
      <div>
        <h1 class="ae-page-title">Extensions &amp; Tools</h1>
        <p class="ae-page-subtitle">
          Core extensions (GitHub, GitLab, Git, Invoicing, Voice) and custom extensions built on top of them, with Vault secrets and per-extension approvals.
        </p>
      </div>

      <div style="display: flex; align-items: center; gap: 10px; flex-wrap: wrap">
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
            Catalog &amp; Create
          </button>
          <button
            type="button"
            class="ae-segmented__btn"
            :class="{ 'ae-segmented__btn--active': activeTab === 'policy' }"
            @click="activeTab = 'policy'"
          >
            Advanced Policy <span class="mono muted">{{ app.permissions.length }}</span>
          </button>
        </div>

        <button
          v-if="activeTab !== 'catalog'"
          type="button"
          class="ae-btn ae-btn--primary ae-btn--sm"
          @click="activeTab = 'catalog'"
        >
          + Add Extension
        </button>
      </div>
    </header>

    <!-- ================================================================== -->
    <!-- PERSISTENT ALWAYS-ALLOW AGENT TOOLS (CLAUDE / AGY / CODEX)          -->
    <!-- ================================================================== -->
    <section class="ae-card allow-tools-card">
      <div class="section-row" style="cursor: pointer" @click="allowToolsExpanded = !allowToolsExpanded">
        <div>
          <div style="display: flex; align-items: center; gap: 8px; flex-wrap: wrap">
            <h2 class="allow-tools-title">Always-Allow Agent Tools</h2>
            <span class="ae-pill ae-pill--emerald mono">{{ toolAllowRules.length }} rules</span>
          </div>
          <p class="ae-page-subtitle" style="margin: 4px 0 0; font-size: 12.5px">
            Rules persist across restarts and sync into isolated Claude, AGY, and Codex configs automatically.
          </p>
        </div>
        <div style="display: flex; align-items: center; gap: 6px" @click.stop>
          <button
            v-if="allowToolsExpanded"
            type="button"
            class="ae-btn ae-btn--ghost ae-btn--sm"
            :disabled="loadingToolRules"
            @click="fetchToolAllowRules"
          >
            {{ loadingToolRules ? 'Refreshing…' : 'Refresh' }}
          </button>
          <button
            type="button"
            class="ae-btn ae-btn--ghost ae-btn--sm"
            @click="allowToolsExpanded = !allowToolsExpanded"
          >
            {{ allowToolsExpanded ? 'Hide' : 'Show' }}
          </button>
        </div>
      </div>

      <template v-if="allowToolsExpanded">
      <!-- Quick Add Form -->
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
              {{ savingToolRule ? 'Adding…' : '+ Add Rule' }}
            </button>
          </div>
        </div>
      </form>

      <!-- Preset Quick-Add Buttons -->
      <div class="allow-presets-row">
        <span class="muted" style="font-size: 11.5px">Quick presets:</span>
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
          {{ hasPresetRule(preset.pattern) ? `${preset.label} (Active)` : `+ ${preset.label}` }}
        </button>
      </div>

      <div v-if="toolRulesError" class="allow-err-strip">
        {{ toolRulesError }}
      </div>

      <!-- Persisted Rules List -->
      <div v-if="loadingToolRules && toolAllowRules.length === 0" class="muted" style="font-size: 12.5px">
        Loading persisted always-allow rules…
      </div>
      <div v-else-if="toolAllowRules.length === 0" class="allow-empty muted">
        No persistent always-allow tool rules yet. Add a pattern above or click a preset to pre-authorize tools across Claude, AGY, and Codex.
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
      </template>
    </section>

    <!-- ================================================================== -->
    <!-- TAB 1: INSTALLED EXTENSIONS (Core + Custom)                         -->
    <!-- ================================================================== -->
    <template v-if="activeTab === 'installed'">
      <!-- Core Extensions -->
      <section class="ext-section">
        <div class="section-row">
          <span class="overline">Core Extensions ({{ coreExtensions.length }})</span>
          <span class="muted" style="font-size: 12px">
            First-party capabilities that custom extensions can compose against
          </span>
        </div>

        <div v-if="coreExtensions.length === 0" class="ae-card muted" style="font-size: 13px">
          No Core extensions installed. Open <strong>Catalog &amp; Create</strong> to install GitHub, GitLab, Local Git, Invoicing, or Voice STT in 1 click.
        </div>

        <div v-else class="ext-grid">
          <article
            v-for="ext in coreExtensions"
            :key="ext.id"
            class="ae-card ext-card"
            :class="{ 'ext-card--disabled': !ext.enabled }"
            @click="openExtensionDrawer(ext)"
          >
            <div class="ext-card-top">
              <div style="min-width: 0">
                <div class="ext-title-row">
                  <h3 class="ext-name">{{ ext.name }}</h3>
                  <span class="ae-pill ae-pill--cyan">Core</span>
                </div>
                <div class="muted mono" style="font-size: 11px">{{ ext.id }} · v{{ ext.version }}</div>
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
              <span class="ae-pill mono">{{ ext.actions.length }} actions</span>
              <span class="ae-pill">{{ infraDisplayName(ext.target_infra_id) }}</span>
              <span
                v-if="ext.scope === 'selected_projects'"
                class="ae-pill ae-pill--indigo"
              >
                {{ ext.project_ids.length }} project(s)
              </span>
            </div>

            <div class="ext-card-foot" @click.stop>
              <span class="muted mono" style="font-size: 11px">
                {{
                  ext.secret_fields.length > 0
                    ? `Vault: ${ext.secret_fields.filter((s) => s.is_set).length}/${ext.secret_fields.length} secrets`
                    : 'No secrets required'
                }}
              </span>
              <button
                type="button"
                class="ae-btn ae-btn--ghost ae-btn--sm"
                @click="openExtensionDrawer(ext)"
              >
                Configure →
              </button>
            </div>
          </article>
        </div>
      </section>

      <!-- Custom Extensions -->
      <section class="ext-section">
        <div class="section-row">
          <span class="overline">Custom Extensions ({{ customExtensions.length }})</span>
          <button
            type="button"
            class="ae-btn ae-btn--ghost ae-btn--sm"
            @click="activeTab = 'catalog'"
          >
            + Create Custom Extension
          </button>
        </div>

        <div v-if="customExtensions.length === 0" class="ae-card empty-custom">
          <div>
            <strong>No custom extensions yet</strong>
            <div class="muted" style="font-size: 12.5px; margin-top: 3px">
              Build custom scripts, webhooks, or MCP servers on top of Core extensions (like GitHub or GitLab) using the guided builder — no raw JSON required.
            </div>
          </div>
          <button
            type="button"
            class="ae-btn ae-btn--primary ae-btn--sm"
            @click="activeTab = 'catalog'"
          >
            Create Custom Extension →
          </button>
        </div>

        <div v-else class="ext-grid">
          <article
            v-for="ext in customExtensions"
            :key="ext.id"
            class="ae-card ext-card"
            :class="{ 'ext-card--disabled': !ext.enabled }"
            @click="openExtensionDrawer(ext)"
          >
            <div class="ext-card-top">
              <div style="min-width: 0">
                <div class="ext-title-row">
                  <h3 class="ext-name">{{ ext.name }}</h3>
                  <span class="ae-pill mono">{{ runtimeLabel(ext.runtime) }}</span>
                </div>
                <div class="muted mono" style="font-size: 11px">{{ ext.id }} · v{{ ext.version }}</div>
              </div>

              <button
                type="button"
                class="toggle-switch"
                :class="{ 'toggle-switch--on': ext.enabled }"
                :disabled="busyId === ext.id"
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
              <span
                v-for="dep in ext.extends_core"
                :key="dep"
                class="ae-pill ae-pill--indigo mono"
              >
                extends {{ dep }}
              </span>
              <span class="ae-pill mono">{{ ext.actions.length }} actions</span>
              <span class="ae-pill">{{ infraDisplayName(ext.target_infra_id) }}</span>
            </div>

            <div class="ext-card-foot" @click.stop>
              <AeStatusBadge :value="ext.health" variant="health" />
              <div style="display: flex; gap: 6px">
                <button
                  type="button"
                  class="ae-btn ae-btn--ghost ae-btn--sm"
                  :disabled="busyId === ext.id"
                  @click="runDiscover(ext)"
                >
                  Check
                </button>
                <button
                  type="button"
                  class="ae-btn ae-btn--ghost ae-btn--sm"
                  @click="openExtensionDrawer(ext)"
                >
                  Configure →
                </button>
              </div>
            </div>
          </article>
        </div>
      </section>
    </template>

    <!-- ================================================================== -->
    <!-- TAB 2: CORE CATALOG + GUIDED CUSTOM EXTENSION BUILDER + URL IMPORT  -->
    <!-- ================================================================== -->
    <template v-else-if="activeTab === 'catalog'">
      <!-- 1-Click Core Extensions Catalog -->
      <section class="ext-section">
        <div class="section-row">
          <span class="overline">Core Extensions Catalog</span>
          <span class="muted" style="font-size: 12px">1-click install, zero manual CLI setup</span>
        </div>

        <div class="ext-grid">
          <article
            v-for="item in app.extensionCatalog"
            :key="item.id"
            class="ae-card ext-card"
          >
            <div class="ext-card-top">
              <div>
                <div class="ext-title-row">
                  <h3 class="ext-name">{{ item.name }}</h3>
                  <span class="ae-pill ae-pill--cyan">Core</span>
                </div>
                <div class="muted mono" style="font-size: 11px">{{ item.id }}</div>
              </div>
              <button
                v-if="item.installed"
                type="button"
                class="ae-btn ae-btn--ghost ae-btn--sm"
                @click="
                  () => {
                    const found = app.extensions.find((e) => e.id === item.id);
                    activeTab = 'installed';
                    if (found) openExtensionDrawer(found);
                  }
                "
              >
                Installed · Configure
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
              <span v-for="a in item.actions" :key="a.name" class="ae-pill mono">
                {{ a.name }}
              </span>
            </div>
          </article>
        </div>
      </section>

      <!-- Guided Custom Extension Builder -->
      <form class="ae-card builder-card" @submit.prevent="submitCustomExtension">
        <div class="section-row">
          <div>
            <div class="overline">Create Custom Extension</div>
            <p class="muted" style="font-size: 12.5px; margin: 4px 0 0">
              Build your own extension on top of Core extensions (GitHub, GitLab, Git, Invoicing, STT) using a local script, HTTP webhook, or standard MCP server.
            </p>
          </div>
          <span class="ae-pill ae-pill--emerald">Secrets stay in local Vault</span>
        </div>

        <div class="ae-grid-2">
          <div class="ae-field">
            <label class="ae-label">Extension Name</label>
            <input
              v-model="builder.name"
              type="text"
              class="ae-input"
              placeholder="e.g. GitHub Release Notes / Linear MCP / NAS Backup"
              required
            />
          </div>
          <div class="ae-field">
            <label class="ae-label">Runtime</label>
            <select v-model="builder.runtime" class="ae-select">
              <option value="script">Local Script / CLI (JSON stdin/stdout + Vault env)</option>
              <option value="http">HTTP / Webhook Endpoint</option>
              <option value="mcp_stdio">Standard MCP Server (stdio: npx / uvx / binary)</option>
              <option value="mcp_http">Standard MCP Server (Streamable HTTP URL)</option>
            </select>
          </div>
        </div>

        <div class="ae-field">
          <label class="ae-label">Description</label>
          <input
            v-model="builder.description"
            type="text"
            class="ae-input"
            placeholder="What does this extension do for your agents?"
          />
        </div>

        <!-- Compose against Core Extensions -->
        <div class="ae-field">
          <label class="ae-label">Builds Against Core Extensions (Optional)</label>
          <div style="display: flex; gap: 8px; flex-wrap: wrap">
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
              <span class="mono muted" style="font-size: 10.5px">{{ core.id }}</span>
            </label>
          </div>
        </div>

        <div class="ae-grid-2">
          <div class="ae-field">
            <label class="ae-label">
              {{
                builder.runtime === 'http' || builder.runtime === 'mcp_http'
                  ? 'Endpoint URL'
                  : 'Command / Script Path'
              }}
            </label>
            <input
              v-model="builder.endpoint"
              type="text"
              class="ae-input mono"
              :placeholder="
                builder.runtime === 'mcp_stdio'
                  ? 'npx'
                  : builder.runtime === 'http'
                    ? 'https://hooks.internal.example/action'
                    : builder.runtime === 'mcp_http'
                      ? 'https://mcp.internal.example/mcp'
                      : 'python3'
              "
              required
            />
          </div>
          <div
            v-if="builder.runtime === 'script' || builder.runtime === 'mcp_stdio'"
            class="ae-field"
          >
            <label class="ae-label">Arguments (space-separated)</label>
            <input
              v-model="builder.args_text"
              type="text"
              class="ae-input mono"
              :placeholder="
                builder.runtime === 'mcp_stdio'
                  ? '-y @modelcontextprotocol/server-filesystem /srv/data'
                  : '/path/to/my_extension.py'
              "
            />
          </div>
          <div v-else class="ae-field">
            <label class="ae-label">Execution Host</label>
            <select v-model="builder.target_infra_id" class="ae-select">
              <option value="">{{ isAndroid ? 'Active Machine (default)' : 'Local metrodeck-daemon (default)' }}</option>
              <option v-for="inf in app.managedInfras" :key="inf.id" :value="inf.id">
                Machine: {{ inf.name }} ({{ inf.mode }})
              </option>
            </select>
          </div>
        </div>

        <div class="ae-grid-2">
          <div class="ae-field">
            <label class="ae-label">Default Permission Mode</label>
            <select v-model="builder.permission_mode" class="ae-select">
              <option value="ask_approval">Ask Approval (Desktop / Android card)</option>
              <option value="auto_allow">Auto-Allow (within project scope)</option>
              <option value="off">Off (operator Test Run only)</option>
            </select>
          </div>
          <div
            v-if="builder.runtime === 'script' || builder.runtime === 'mcp_stdio'"
            class="ae-field"
          >
            <label class="ae-label">Execution Host</label>
            <select v-model="builder.target_infra_id" class="ae-select">
              <option value="">{{ isAndroid ? 'Active Machine (default)' : 'Local metrodeck-daemon (default)' }}</option>
              <option v-for="inf in app.managedInfras" :key="inf.id" :value="inf.id">
                Machine: {{ inf.name }} ({{ inf.mode }})
              </option>
            </select>
          </div>
        </div>

        <!-- Actions (auto-discovered for MCP, form-defined for Script / HTTP) -->
        <div class="sub-box">
          <div class="section-row">
            <strong style="font-size: 12.5px">
              Actions
              <span
                v-if="builder.runtime === 'mcp_stdio' || builder.runtime === 'mcp_http'"
                class="muted"
                style="font-weight: 400"
              >
                (auto-discovered via MCP tools/list on install)
              </span>
            </strong>
            <button
              type="button"
              class="ae-btn ae-btn--ghost ae-btn--sm"
              @click="addBuilderActionRow"
            >
              + Add Action
            </button>
          </div>

          <div
            v-for="(act, idx) in builder.actions"
            :key="idx"
            class="row-3col"
          >
            <input
              v-model="act.name"
              type="text"
              class="ae-input mono"
              placeholder="action name (e.g. create_release)"
            />
            <input
              v-model="act.description"
              type="text"
              class="ae-input"
              placeholder="Short description for agents"
            />
            <div style="display: flex; gap: 6px">
              <input
                v-model="act.args_hint"
                type="text"
                class="ae-input mono"
                placeholder='{"tag":"v1.0"}'
              />
              <button
                v-if="builder.actions.length > 1"
                type="button"
                class="ae-btn ae-btn--ghost ae-btn--sm"
                @click="removeBuilderActionRow(idx)"
              >
                ×
              </button>
            </div>
          </div>
        </div>

        <!-- Local Vault Secrets -->
        <div class="sub-box">
          <div class="section-row">
            <strong style="font-size: 12.5px">Vault Secrets (Optional — Host-Only)</strong>
            <button
              type="button"
              class="ae-btn ae-btn--ghost ae-btn--sm"
              @click="addBuilderSecretRow"
            >
              + Add Secret Key
            </button>
          </div>

          <div v-if="builder.secrets.length === 0" class="muted" style="font-size: 12px">
            Add API keys or webhook tokens here. They are saved strictly in local <span class="mono">vault/extensions/</span> and injected as env vars / bearer headers only when running.
          </div>

          <div
            v-for="(sec, idx) in builder.secrets"
            :key="idx"
            class="row-3col"
          >
            <input
              v-model="sec.key"
              type="text"
              class="ae-input mono"
              placeholder="ENV_KEY (e.g. LINEAR_API_KEY)"
            />
            <input
              v-model="sec.label"
              type="text"
              class="ae-input"
              placeholder="Display label"
            />
            <div style="display: flex; gap: 6px">
              <input
                v-model="sec.value"
                type="password"
                class="ae-input mono"
                placeholder="Secret value (optional now)"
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
        </div>

        <div style="display: flex; justify-content: flex-end; gap: 8px">
          <button type="submit" class="ae-btn ae-btn--primary" :disabled="creatingCustom">
            {{ creatingCustom ? 'Installing…' : 'Install Custom Extension' }}
          </button>
        </div>
      </form>

      <!-- Import from Manifest URL -->
      <form class="ae-card" style="display: flex; flex-direction: column; gap: 10px" @submit.prevent="submitManifestUrlImport">
        <div class="overline">Import Extension from URL / GitHub Raw Manifest</div>
        <div style="display: flex; gap: 8px; flex-wrap: wrap">
          <input
            v-model="manifestImportUrl"
            type="url"
            class="ae-input mono"
            style="flex: 1; min-width: 260px"
            placeholder="https://raw.githubusercontent.com/org/repo/main/metrodeck-extension.json"
            required
          />
          <button type="submit" class="ae-btn ae-btn--primary" :disabled="importingManifest">
            {{ importingManifest ? 'Importing…' : 'Import Manifest' }}
          </button>
        </div>
      </form>
    </template>

    <!-- ================================================================== -->
    <!-- TAB 3: ADVANCED POLICY PROVER, RULES & AUDIT LOG                    -->
    <!-- ================================================================== -->
    <template v-else>
      <section class="ae-card sim-card">
        <div class="overline">Live Policy Prover Simulator</div>
        <div class="sim-row">
          <div class="ae-field" style="flex: 1; min-width: 180px">
            <label class="ae-label">Subject</label>
            <input v-model="simSubject" type="text" class="ae-input mono" />
          </div>
          <div class="ae-field" style="flex: 1; min-width: 180px">
            <label class="ae-label">Capability</label>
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
      </section>

      <form class="ae-card" @submit.prevent="submitRule">
        <div class="overline" style="margin-bottom: 12px">Add Explicit Override Rule</div>
        <div class="rule-form-grid">
          <div class="ae-field">
            <label class="ae-label">Subject Pattern</label>
            <input
              v-model="ruleForm.subject"
              type="text"
              class="ae-input mono"
              placeholder="*, entity:<id>, project:<id>"
              required
            />
          </div>
          <div class="ae-field">
            <label class="ae-label">Capability Glob</label>
            <input
              v-model="ruleForm.capability"
              type="text"
              class="ae-input mono"
              placeholder="github.*, invoice.create_draft"
              required
            />
          </div>
          <div class="ae-field">
            <label class="ae-label">Effect</label>
            <select v-model="ruleForm.effect" class="ae-select mono">
              <option value="deny">deny</option>
              <option value="require_approval">require_approval</option>
              <option value="allow">allow</option>
            </select>
          </div>
          <div class="ae-field">
            <label class="ae-label">Reason</label>
            <input v-model="ruleForm.reason" type="text" class="ae-input" placeholder="Audit note…" />
          </div>
        </div>
        <div style="margin-top: 14px; display: flex; justify-content: flex-end">
          <button type="submit" class="ae-btn ae-btn--primary" :disabled="busy">
            + Add Rule
          </button>
        </div>
      </form>

      <section class="ae-card" style="padding: 4px 0">
        <div class="ae-table-wrap">
          <table class="ae-table">
            <thead>
              <tr>
                <th>Rule</th>
                <th>Subject</th>
                <th>Capability</th>
                <th>Effect</th>
                <th>Reason</th>
                <th style="width: 70px" />
              </tr>
            </thead>
            <tbody>
              <tr v-for="r in app.permissions" :key="r.id">
                <td class="mono muted">{{ r.id }}</td>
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
                <td class="mono muted">baseline</td>
                <td class="mono">* (Implicit)</td>
                <td class="mono">*</td>
                <td><AeStatusBadge value="deny" variant="policy" /></td>
                <td class="muted">Locked least-permissible fallback</td>
                <td />
              </tr>
            </tbody>
          </table>
        </div>
      </section>

      <section class="ae-card" style="display: flex; flex-direction: column; gap: 10px">
        <div class="overline">Audit Log ({{ app.eventLog.length }})</div>
        <div class="audit-list mono">
          <div v-if="app.eventLog.length === 0" class="muted">No audit events cached yet.</div>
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
              <div class="muted mono" style="font-size: 11px; margin-top: 2px">
                {{ selectedExt.id }} · v{{ selectedExt.version }}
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

          <div class="drawer-body">
            <!-- Enable + Quick Actions -->
            <div class="drawer-box" style="display: flex; align-items: center; justify-content: space-between; gap: 10px">
              <div>
                <strong style="font-size: 13px">Extension Enabled</strong>
                <div class="muted" style="font-size: 11.5px">
                  {{ selectedExt.health_detail || 'Active and registered with agent SPI' }}
                </div>
              </div>
              <button
                type="button"
                class="toggle-switch"
                :class="{ 'toggle-switch--on': drawerDraft.enabled }"
                @click="drawerDraft.enabled = !drawerDraft.enabled"
              >
                <span class="toggle-knob" />
              </button>
            </div>

            <!-- Visual Permissions & Scope (No raw globs!) -->
            <div class="drawer-box">
              <div class="overline" style="margin-bottom: 8px">Permissions &amp; Project Scope</div>

              <div class="ae-segmented" style="margin-bottom: 10px">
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
                  <label class="ae-label">{{ field.label }}</label>
                  <select
                    v-if="field.field_type === 'select'"
                    v-model="drawerDraft.config_values[field.key]"
                    class="ae-select mono"
                  >
                    <option v-for="opt in field.options" :key="opt" :value="opt">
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

            <!-- Save & Lifecycle Buttons -->
            <div style="display: flex; gap: 8px; flex-wrap: wrap">
              <button
                type="button"
                class="ae-btn ae-btn--primary"
                :disabled="savingDrawer"
                @click="saveDrawerChanges"
              >
                {{ savingDrawer ? 'Saving…' : 'Save Changes' }}
              </button>
              <button
                type="button"
                class="ae-btn"
                :disabled="busyId === selectedExt.id"
                @click="runDiscover(selectedExt)"
              >
                {{
                  selectedExt.runtime === 'mcp_stdio' || selectedExt.runtime === 'mcp_http'
                    ? 'Rediscover MCP Tools'
                    : 'Health Check'
                }}
              </button>
              <button
                type="button"
                class="ae-btn ae-btn--ghost"
                @click="copyExtensionManifest(selectedExt)"
              >
                {{ copiedManifest ? 'Copied JSON' : 'Export Manifest' }}
              </button>
              <button
                type="button"
                class="ae-btn ae-btn--danger"
                style="margin-left: auto"
                :disabled="busyId === selectedExt.id"
                @click="runUninstall(selectedExt)"
              >
                {{ confirmUninstallId === selectedExt.id ? 'Confirm Uninstall?' : 'Uninstall' }}
              </button>
            </div>

            <!-- Actions & Live Test Runner -->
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

                <div class="ae-field" style="margin-bottom: 8px">
                  <label class="ae-label">Test Arguments (JSON)</label>
                  <textarea
                    v-model="testArgsJson"
                    rows="3"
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
                  {{ testingAction ? 'Running…' : `Test Run ${testActionName}` }}
                </button>

                <div v-if="testError" class="ae-pill ae-pill--rose" style="margin-top: 8px; display: block">
                  {{ testError }}
                </div>
                <pre v-if="testOutput" class="test-pre mono">{{ testOutput }}</pre>
              </template>
            </div>
          </div>
        </aside>
      </div>
    </Teleport>
  </div>
</template>

<style scoped>
.ext-view {
  display: flex;
  flex-direction: column;
  gap: 18px;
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

@media (max-width: 760px) {
  .sim-result {
    min-width: 0;
  }

  .allow-tools-card {
    padding: 12px;
  }
}
</style>
