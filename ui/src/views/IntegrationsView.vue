<script setup lang="ts">
import { computed, onActivated, onDeactivated, onMounted, onUnmounted, reactive, ref, watch } from 'vue';
import { useRoute, useRouter } from 'vue-router';
import { useAppStore } from '@/stores/app';
import { useSettingsStore } from '@/stores/settings';
import {
  formatKind,
  type AgentRuntime,
  type AiProviderKind,
  type McpAccessPolicy,
  type McpServerIntegration,
  type ProviderIntegration,
  type ProviderLoginSession,
} from '@/types/protocol';
import {
  isAndroidNativeApp,
  openAuthBrowser,
  triggerHaptic,
} from '@/services/androidBridge';
import {
  cancelCliOAuthLoopbackRelay,
  isTauriRuntime,
  listenCliOAuthLoopbackRelay,
  openExternalUrl,
} from '@/services/tauriBridge';
import {
  extractLoopbackRedirectTarget,
  shouldRequestRemoteOAuthClient,
} from '@/utils/oauthHelpers';
import { safeHttpUrl } from '@/utils/urlSafety';
import AeProviderLogo from '@/components/AeProviderLogo.vue';
import { accountsLinkedElsewhere, linkedElsewhereHeadline } from '@/utils/linkedAccounts';
import {
  accountInfraId,
  peerAccountsForGroup,
  sessionsForAccountMachine,
} from '@/utils/accountSessionSync';
import AeUsageLimitsPanel from '@/components/AeUsageLimitsPanel.vue';
import AeMcpEditorModal from '@/components/AeMcpEditorModal.vue';

const app = useAppStore();
const settings = useSettingsStore();
const route = useRoute();
const router = useRouter();

const isAndroid = computed(() => isAndroidNativeApp());
const isRemoteClient = computed(() => {
  if (isAndroid.value) return true;
  const u = (settings.serverUrl || '').toLowerCase();
  return !(u.includes('127.0.0.1') || u.includes('localhost') || u.includes('[::1]'));
});
const autoOpenedAuthUrl = ref<string | null>(null);

interface IntegrationGroup {
  key: string;
  title: string;
  category: 'ai' | 'git';
  provider: AiProviderKind;
  defaultRuntimes: AgentRuntime[];
  defaultCli?: string;
  defaultHostname?: string;
  accounts: ProviderIntegration[];
  allSlots: ProviderIntegration[];
}

const BUILTIN_GROUPS: Array<{
  key: string;
  title: string;
  category: 'ai' | 'git';
  provider: AiProviderKind;
  defaultRuntimes: AgentRuntime[];
  defaultCli: string;
  defaultHostname?: string;
}> = [
  {
    key: 'anthropic',
    title: 'Claude Code',
    category: 'ai',
    provider: 'anthropic',
    defaultRuntimes: ['claude'],
    defaultCli: 'claude',
  },
  {
    key: 'gemini',
    title: 'Gemini Antigravity',
    category: 'ai',
    provider: 'gemini',
    defaultRuntimes: ['agy'],
    defaultCli: 'agy',
  },
  {
    key: 'openai',
    title: 'OpenAI Codex',
    category: 'ai',
    provider: 'openai',
    defaultRuntimes: ['codex'],
    defaultCli: 'codex',
  },
  {
    key: 'github',
    title: 'GitHub',
    category: 'git',
    provider: 'github',
    defaultRuntimes: [],
    defaultCli: 'gh',
    defaultHostname: 'github.com',
  },
  {
    key: 'gitlab',
    title: 'GitLab',
    category: 'git',
    provider: 'gitlab',
    defaultRuntimes: [],
    defaultCli: 'glab',
    defaultHostname: 'gitlab.com',
  },
];

const BUILTIN_SLOT_IDS = new Set([
  'int_anthropic',
  'int_gemini',
  'int_openai',
  'int_github',
  'int_gitlab',
]);

function isGitProviderKey(key: string): boolean {
  return key === 'github' || key === 'gitlab';
}

const groups = computed<IntegrationGroup[]>(() => {
  const byKey = new Map<string, IntegrationGroup>();

  for (const b of BUILTIN_GROUPS) {
    byKey.set(b.key, {
      key: b.key,
      title: b.title,
      category: b.category,
      provider: b.provider,
      defaultRuntimes: b.defaultRuntimes,
      defaultCli: b.defaultCli,
      defaultHostname: b.defaultHostname,
      accounts: [],
      allSlots: [],
    });
  }

  for (const item of app.integrations) {
    const key = formatKind(item.provider);
    if (!byKey.has(key)) {
      byKey.set(key, {
        key,
        title: item.name || key,
        category: isGitProviderKey(key) ? 'git' : 'ai',
        provider: item.provider,
        defaultRuntimes: item.supported_runtimes,
        defaultCli: item.cli_binary ?? undefined,
        accounts: [],
        allSlots: [],
      });
    }
    const g = byKey.get(key)!;
    g.allSlots.push(item);
    // Show logged-in accounts (plus any actively signing-in or errored attempts) underneath
    if (item.status !== 'disconnected') {
      g.accounts.push(item);
    }
  }

  return Array.from(byKey.values());
});

const aiGroups = computed(() => groups.value.filter((g) => g.category === 'ai'));
const gitGroups = computed(() => groups.value.filter((g) => g.category === 'git'));

const busyKey = ref<string | null>(null);
const loginModalId = ref<string | null>(null);
const apiKeyTargetGroup = ref<IntegrationGroup | null>(null);
const apiKeyEditingAccountId = ref<string | null>(null);
const showCustomModal = ref(false);
const showMcpModal = ref(false);
const editingMcp = ref<McpServerIntegration | null>(null);
const mcpBusyId = ref<string | null>(null);
const showLogs = ref(false);

function openAddMcp() {
  editingMcp.value = null;
  showMcpModal.value = true;
}

function openEditMcp(mcp: McpServerIntegration) {
  editingMcp.value = mcp;
  showMcpModal.value = true;
}

async function setMcpAccessPolicy(mcp: McpServerIntegration, policy: McpAccessPolicy) {
  if (mcp.access_policy === policy) return;
  mcpBusyId.value = mcp.id;
  try {
    await app.patchMcpIntegration(mcp.id, { access_policy: policy });
  } finally {
    mcpBusyId.value = null;
  }
}

async function toggleMcpEnabled(mcp: McpServerIntegration) {
  mcpBusyId.value = mcp.id;
  try {
    await app.patchMcpIntegration(mcp.id, { enabled: !mcp.enabled });
  } finally {
    mcpBusyId.value = null;
  }
}

async function toggleMcpAllowedAgent(mcp: McpServerIntegration, agentId: string) {
  mcpBusyId.value = mcp.id;
  try {
    const cur = new Set(mcp.allowed_agent_ids || []);
    if (cur.has(agentId)) cur.delete(agentId);
    else cur.add(agentId);
    await app.patchMcpIntegration(mcp.id, {
      access_policy: 'selective_agents',
      allowed_agent_ids: Array.from(cur),
    });
  } finally {
    mcpBusyId.value = null;
  }
}

async function handleDeleteMcp(mcp: McpServerIntegration) {
  if (!window.confirm(`Remove MCP server "${mcp.name}"? Its host vault secrets will also be deleted.`)) {
    return;
  }
  mcpBusyId.value = mcp.id;
  try {
    await app.deleteMcpIntegration(mcp.id);
  } finally {
    mcpBusyId.value = null;
  }
}

function mcpEndpointPreview(mcp: McpServerIntegration): string {
  if (mcp.transport === 'http') {
    return mcp.url || '';
  }
  return [mcp.command || '', ...(mcp.args || [])].filter(Boolean).join(' ');
}

function mcpSecretCount(mcp: McpServerIntegration): number {
  return (mcp.configured_secret_env_keys?.length ?? 0) + (mcp.configured_secret_header_keys?.length ?? 0);
}

const loginMode = ref<string>('claudeai');
const loginHostname = ref<string>('');
const loginInputText = ref<string>('');
const loginStartError = ref<string | null>(null);
const copiedField = ref<string | null>(null);

const keyForm = reactive({
  sourceMode: 'external_ref' as 'external_ref' | 'save_to_bitwarden' | 'local_vault',
  secret: '',
  external_secret_ref: '',
  bws_key_name: '',
  bws_project_id: '',
  account_label: '',
  default_model: '',
  hostname: '',
  git_user_name: '',
  git_user_email: '',
});
const keyError = ref<string | null>(null);

const customForm = reactive({
  name: '',
  providerSlug: '',
  cli_binary: '',
  default_model: '',
});

const activeLoginIntegration = computed<ProviderIntegration | null>(
  () => app.integrations.find((i) => i.id === loginModalId.value) ?? null
);

const activeLoginGroupTitle = computed(() => {
  const item = activeLoginIntegration.value;
  if (!item) return '';
  const key = formatKind(item.provider);
  return groups.value.find((g) => g.key === key)?.title ?? item.name;
});

const activeLoginSession = computed<ProviderLoginSession | null>(() => {
  if (!loginModalId.value) return null;
  return app.activeLogins[loginModalId.value] ?? null;
});

watch(
  () => activeLoginSession.value?.status,
  (st) => {
    if (st === 'succeeded' && activeLoginIntegration.value) {
      if (isAndroid.value) triggerHaptic('success');
      app.addToast('success', `${activeLoginGroupTitle.value} signed in`);
      void app.refreshIntegrations();
    }
  }
);

// On Android, automatically launch Chrome Custom Tabs for direct browser OAuth URLs,
// EXCEPT device-code flows (GitHub / Codex / GitLab device auth) where the user needs to
// copy the one-time code first via the 1-tap "Copy Code & Open Browser" button!
const isDeviceCodeFlow = computed(() => {
  const sess = activeLoginSession.value;
  if (!sess) return false;
  if (sess.user_code) return true;
  const u = (sess.auth_url ?? '').toLowerCase();
  return (
    u.includes('/login/device') ||
    u.includes('/codex/device') ||
    u.includes('/oauth/device')
  );
});

let activeRelayKey: string | null = null;

async function armLocalLoopbackRelayForUrl(integrationId: string, url: string): Promise<void> {
  // Arm on ANY Tauri runtime (Android, remote Desktop -> Homelab, AND Windows Desktop -> WSL2):
  // if the CLI already bound the port locally, the Tauri listener cleanly yields (AddrInUse);
  // if the CLI is on a remote host or inside WSL2 without IPv4/IPv6 localhost forwarding,
  // our dual-stack listener catches Chrome/Edge's localhost redirect and relays it to the daemon!
  if (!isTauriRuntime()) return;
  const target = extractLoopbackRedirectTarget(url);
  if (!target) return;
  const key = `${integrationId}:${target.port}:${target.path}`;
  if (activeRelayKey === key) return;
  activeRelayKey = key;

  void listenCliOAuthLoopbackRelay(target.port, target.path)
    .then(async (callbackUrl) => {
      if (activeRelayKey === key) activeRelayKey = null;
      if (!callbackUrl) return;
      if (isAndroid.value) triggerHaptic('tick');
      app.addToast('info', 'Completing sign-in…', 'Relaying browser callback to host');
      try {
        await app.sendIntegrationLoginInput(integrationId, callbackUrl);
        await app.pollIntegrationLogin(integrationId).catch(() => {});
      } catch (err) {
        app.addToast(
          'warning',
          'Could not relay callback',
          err instanceof Error ? err.message : String(err)
        );
      }
    })
    .catch(() => {
      if (activeRelayKey === key) activeRelayKey = null;
    });

  // Give the local loopback TCP socket a brief moment to bind before opening the browser
  await new Promise((resolve) => setTimeout(resolve, 140));
}

async function launchLocalLoginBrowser(url: string): Promise<void> {
  const safe = safeHttpUrl(url);
  if (!safe) return;
  if (isAndroid.value) {
    triggerHaptic('click');
    openAuthBrowser(safe);
    return;
  }
  if (isTauriRuntime()) {
    try {
      await openExternalUrl(safe);
      return;
    } catch {
      // fall through to window.open
    }
  }
  openAuthBrowser(safe);
}

watch(
  () => activeLoginSession.value?.auth_url,
  (url) => {
    if (!url || !loginModalId.value) return;
    if (isDeviceCodeFlow.value) return;
    const targetId = loginModalId.value;
    const key = `${activeLoginSession.value?.session_id ?? loginModalId.value}:${url}`;
    if (autoOpenedAuthUrl.value === key) return;
    if (isAndroid.value || isTauriRuntime()) {
      autoOpenedAuthUrl.value = key;
      // Arm the dual-stack localhost callback relay FIRST, then automatically open the OS
      // browser via native Tauri `open_external_url` (Desktop) or Chrome Custom Tabs (Android).
      void armLocalLoopbackRelayForUrl(targetId, url).then(() => {
        void launchLocalLoginBrowser(url);
      });
    }
  }
);

watch(loginModalId, (nextId) => {
  if (!nextId) {
    activeRelayKey = null;
    void cancelCliOAuthLoopbackRelay();
  }
});

async function copyCodeAndOpenBrowser() {
  const code = activeLoginSession.value?.user_code;
  if (code) {
    await copyText('code', code);
  }
  await openActiveLoginBrowser();
}

let pollTimer: ReturnType<typeof setInterval> | null = null;
let viewActive = true;

function collectActiveLoginIds(): Set<string> {
  const activeIds = new Set<string>();
  if (loginModalId.value) activeIds.add(loginModalId.value);
  for (const item of app.integrations) {
    if (item.status === 'logging_in') activeIds.add(item.id);
  }
  for (const [id, sess] of Object.entries(app.activeLogins)) {
    if (sess.status === 'starting' || sess.status === 'awaiting_user') {
      activeIds.add(id);
    }
  }
  return activeIds;
}

function stopPolling() {
  if (pollTimer) {
    clearInterval(pollTimer);
    pollTimer = null;
  }
}

function syncLoginPolling() {
  const hasActive = viewActive && collectActiveLoginIds().size > 0;
  if (!hasActive) {
    stopPolling();
    return;
  }
  if (pollTimer) return;
  pollTimer = setInterval(() => {
    if (!viewActive || (typeof document !== 'undefined' && document.hidden)) return;
    const activeIds = collectActiveLoginIds();
    if (activeIds.size === 0) {
      stopPolling();
      return;
    }
    for (const id of activeIds) {
      void app.pollIntegrationLogin(id).catch(() => {});
    }
  }, 1000);
}

watch(
  [
    loginModalId,
    () => app.integrations.some((i) => i.status === 'logging_in'),
    () =>
      Object.values(app.activeLogins).some(
        (s) => s.status === 'starting' || s.status === 'awaiting_user'
      ),
  ],
  () => syncLoginPolling()
);

function onIntegrationsKeydown(e: KeyboardEvent) {
  if (e.key !== 'Escape') return;
  if (showBitwardenModal.value) {
    e.preventDefault();
    showBitwardenModal.value = false;
  } else if (showOnePasswordModal.value) {
    e.preventDefault();
    showOnePasswordModal.value = false;
  } else if (showHashiCorpModal.value) {
    e.preventDefault();
    showHashiCorpModal.value = false;
  } else if (apiKeyTargetGroup.value) {
    e.preventDefault();
    apiKeyTargetGroup.value = null;
  } else if (showCustomModal.value) {
    e.preventDefault();
    showCustomModal.value = false;
  } else if (loginModalId.value) {
    e.preventDefault();
    loginModalId.value = null;
  }
}

function handleVisibilityReturn() {
  if (typeof document !== 'undefined' && document.visibilityState !== 'visible') return;
  if (loginModalId.value) {
    void app.pollIntegrationLogin(loginModalId.value).catch(() => {});
  }
  void app.refreshIntegrations().catch(() => {});
}

function applyIntegrationsRouteAction() {
  const action = typeof route.query.action === 'string' ? route.query.action : '';
  const loginProvider = typeof route.query.login === 'string' ? route.query.login.trim().toLowerCase() : '';
  if (loginProvider) {
    const group = groups.value.find(
      (g) =>
        g.key.toLowerCase() === loginProvider ||
        String(g.provider).toLowerCase() === loginProvider
    );
    if (group) {
      void router.replace({ path: route.path, query: {} });
      void addAndLoginAccount(group);
      return;
    }
  }
  if (action === 'bitwarden') {
    openBitwardenModal('secrets');
    void router.replace({ path: route.path, query: {} });
  } else if (action === 'onepassword' || action === 'one_password') {
    openOnePasswordModal();
    void router.replace({ path: route.path, query: {} });
  } else if (action === 'hashicorp-vault' || action === 'hashicorp_vault') {
    openHashiCorpModal();
    void router.replace({ path: route.path, query: {} });
  }
}

watch(
  () => [route.query.action, route.query.login, app.integrations.length] as const,
  () => {
    applyIntegrationsRouteAction();
  }
);

onMounted(() => {
  viewActive = true;
  window.addEventListener('keydown', onIntegrationsKeydown);
  document.addEventListener('visibilitychange', handleVisibilityReturn);
  void app.refreshIntegrations().catch(() => {});
  void app.refreshBitwardenStatus().catch(() => {});
  void app.refreshOnePasswordStatus().catch(() => {});
  void app.refreshHashiCorpVaultStatus().catch(() => {});
  void app.refreshDefaultSecretVault().catch(() => {});
  void loadSessionSyncPolicy();
  syncLoginPolling();
  applyIntegrationsRouteAction();
});

onActivated(() => {
  viewActive = true;
  syncLoginPolling();
});

onDeactivated(() => {
  viewActive = false;
  stopPolling();
});

onUnmounted(() => {
  viewActive = false;
  activeRelayKey = null;
  void cancelCliOAuthLoopbackRelay();
  window.removeEventListener('keydown', onIntegrationsKeydown);
  document.removeEventListener('visibilitychange', handleVisibilityReturn);
  stopPolling();
});

function defaultLoginModeFor(p: AiProviderKind): string {
  const k = formatKind(p);
  if (k === 'anthropic') return 'claudeai';
  if (k === 'openai') return 'device_auth';
  if (k === 'github') return 'https';
  if (k === 'gitlab') return isRemoteClient.value ? 'device_auth' : 'web';
  return 'oauth';
}

function defaultHostnameFor(p: AiProviderKind): string {
  const k = formatKind(p);
  if (k === 'github') return 'github.com';
  if (k === 'gitlab') return 'gitlab.com';
  return '';
}

function accountDisplay(acc: ProviderIntegration): string {
  const peerSuffix =
    acc.metadata?.read_only_peer === 'true' && acc.metadata?.infra_name
      ? ` · via ${acc.metadata.infra_name}`
      : '';
  if (acc.account_label && acc.account_label.trim()) return `${acc.account_label}${peerSuffix}`;
  if (
    acc.credential_hint &&
    acc.credential_hint.trim() &&
    !/^oauth(\s*\(.*\))?$/i.test(acc.credential_hint.trim())
  ) {
    return `${acc.credential_hint}${peerSuffix}`;
  }
  if (acc.status === 'logging_in') return 'Signing in…';
  return `${acc.name || acc.id}${peerSuffix}`;
}

/** Reuse an unused disconnected slot if one exists, otherwise create a fresh account profile. */
async function acquireAccountSlot(group: IntegrationGroup): Promise<ProviderIntegration> {
  const unused = group.allSlots.find((s) => s.status === 'disconnected');
  if (unused) return unused;

  const hasConnected = group.accounts.some((a) => a.status === 'connected');
  return app.upsertIntegration({
    name: group.title,
    provider: group.provider,
    is_default: !hasConnected,
    cli_binary: group.defaultCli ?? null,
    supported_runtimes: group.defaultRuntimes,
  });
}

async function addAndLoginAccount(group: IntegrationGroup) {
  if (app.daemonClientOnly) {
    app.addToast(
      'info',
      'Read-only on mobile core',
      'Sign in to AI providers on your desktop or homelab machine — connected providers sync here automatically.'
    );
    return;
  }
  if (isAndroid.value && app.syncState === 'offline') {
    app.addToast(
      'warning',
      'No daemon connected',
      'Connect to your Homelab Daemon or desktop over Tailscale/LAN to add CLI accounts.'
    );
    return;
  }
  busyKey.value = group.key;
  loginStartError.value = null;
  autoOpenedAuthUrl.value = null;
  showLogs.value = false;
  try {
    const slot = await acquireAccountSlot(group);
    loginModalId.value = slot.id;
    loginMode.value = defaultLoginModeFor(slot.provider);
    loginHostname.value = slot.metadata?.hostname || defaultHostnameFor(slot.provider);
    loginInputText.value = '';
    await app.startIntegrationLogin(slot.id, {
      mode: loginMode.value || null,
      hostname: loginHostname.value.trim() || null,
      remote_client: shouldRequestRemoteOAuthClient(isRemoteClient.value, isTauriRuntime()),
    });
  } catch (err) {
    const msg = err instanceof Error ? err.message : String(err);
    loginStartError.value = msg;
    app.addToast('danger', `Failed to add ${group.title} account`, msg);
  } finally {
    busyKey.value = null;
  }
}

// Accounts synced from another device that are not signed in here. OAuth sessions are never
// copied between devices (see utils/linkedAccounts.ts for why), so each needs a sign-in here.
const linkedElsewhere = computed(() => accountsLinkedElsewhere(app.integrations));

// Per-device switch: carry CLI sign-ins in the encrypted vault (off by default for the
// terms-of-service reasons in utils/linkedAccounts.ts). Can be enabled per agent/provider.
const SESSION_SYNC_PROVIDERS: Array<{ id: import('@/types/protocol').CliSessionProvider; label: string }> = [
  { id: 'anthropic', label: 'Claude Code' },
  { id: 'openai', label: 'OpenAI Codex' },
  { id: 'gemini', label: 'Gemini / AGY' },
  { id: 'github', label: 'GitHub CLI' },
  { id: 'gitlab', label: 'GitLab CLI' },
];
const sessionSyncPolicy = ref<import('@/types/protocol').CliSessionSyncPolicy | null>(null);
const sessionSyncSaving = ref(false);

function sessionSyncAllowed(id: import('@/types/protocol').CliSessionProvider): boolean {
  const p = sessionSyncPolicy.value;
  if (!p) return false;
  return p.per_provider[id] ?? p.sync_cli_sessions;
}

async function loadSessionSyncPolicy() {
  try {
    sessionSyncPolicy.value = await app.getCliSessionSyncPolicy();
  } catch {
    sessionSyncPolicy.value = null; // older daemon without the setting
  }
}

async function toggleSessionSync(id: import('@/types/protocol').CliSessionProvider, on: boolean) {
  const cur = sessionSyncPolicy.value;
  if (!cur) return;
  sessionSyncSaving.value = true;
  try {
    const per_provider = { ...cur.per_provider };
    if (on === cur.sync_cli_sessions) delete per_provider[id];
    else per_provider[id] = on;
    sessionSyncPolicy.value = await app.setCliSessionSyncPolicy({
      sync_cli_sessions: cur.sync_cli_sessions,
      per_provider,
    });
  } catch (err) {
    app.addToast('danger', err instanceof Error ? err.message : String(err));
  } finally {
    sessionSyncSaving.value = false;
  }
}

async function resetSessionSync() {
  sessionSyncSaving.value = true;
  try {
    sessionSyncPolicy.value = await app.setCliSessionSyncPolicy({
      sync_cli_sessions: false,
      per_provider: {},
    });
  } catch (err) {
    app.addToast('danger', err instanceof Error ? err.message : String(err));
  } finally {
    sessionSyncSaving.value = false;
  }
}

async function reloginAccount(acc: ProviderIntegration) {
  if (acc.auth_method === 'api_key' || acc.metadata?.external_secret_ref) {
    const key = formatKind(acc.provider);
    const grp = groups.value.find((g) => g.key === key);
    if (grp) {
      openApiKeyForGroup(grp, acc);
      return;
    }
  }
  if (isAndroid.value && app.syncState === 'offline') {
    app.addToast(
      'warning',
      'No daemon connected',
      'Connect to your Homelab Daemon or desktop over Tailscale/LAN to sign in.'
    );
    return;
  }
  busyKey.value = acc.id;
  loginModalId.value = acc.id;
  loginMode.value = defaultLoginModeFor(acc.provider);
  loginHostname.value = acc.metadata?.hostname || defaultHostnameFor(acc.provider);
  loginInputText.value = '';
  loginStartError.value = null;
  autoOpenedAuthUrl.value = null;
  showLogs.value = false;
  try {
    await app.startIntegrationLogin(acc.id, {
      mode: loginMode.value || null,
      hostname: loginHostname.value.trim() || null,
      remote_client: shouldRequestRemoteOAuthClient(isRemoteClient.value, isTauriRuntime()),
    });
  } catch (err) {
    loginStartError.value = err instanceof Error ? err.message : String(err);
  } finally {
    busyKey.value = null;
  }
}

async function restartActiveLogin() {
  const item = activeLoginIntegration.value;
  if (!item) return;
  busyKey.value = item.id;
  loginStartError.value = null;
  autoOpenedAuthUrl.value = null;
  try {
    await app.startIntegrationLogin(item.id, {
      mode: loginMode.value || null,
      hostname: loginHostname.value.trim() || null,
      remote_client: shouldRequestRemoteOAuthClient(isRemoteClient.value, isTauriRuntime()),
    });
  } catch (err) {
    loginStartError.value = err instanceof Error ? err.message : String(err);
  } finally {
    busyKey.value = null;
  }
}

async function submitLoginInput() {
  const item = activeLoginIntegration.value;
  const text = loginInputText.value.trim();
  if (!item || !text) return;
  try {
    await app.sendIntegrationLoginInput(item.id, text);
    loginInputText.value = '';
  } catch (err) {
    app.addToast('danger', 'Failed to send code', String(err));
  }
}

async function cancelActiveLogin() {
  const item = activeLoginIntegration.value;
  if (!item) return;
  try {
    await app.cancelIntegrationLogin(item.id);
    if (!BUILTIN_SLOT_IDS.has(item.id) && item.status !== 'connected') {
      await app.deleteIntegration(item.id).catch(() => {});
    }
    loginModalId.value = null;
  } catch (err) {
    app.addToast('danger', 'Cancel failed', String(err));
  }
}

const migratingToDefaultVault = ref(false);
async function quickMigrateAllToDefaultVault() {
  if (migratingToDefaultVault.value) return;
  migratingToDefaultVault.value = true;
  try {
    const target = app.defaultSecretVault?.default_secret_vault || 'bitwarden';
    const res = await app.migrateIntegrationsToVault({
      target_vault: target,
      include_project_secrets: true,
    });
    const moved = res.migrated_integrations.length + res.migrated_project_secrets.length;
    app.addToast(
      res.errors.length > 0 ? 'warning' : 'success',
      `Migrated ${moved} secret(s) to ${target}`,
      'Synced secret-free pointers across devices · zero plaintext left on disk'
    );
  } catch (err) {
    app.addToast('danger', 'Vault migration failed', err instanceof Error ? err.message : String(err));
  } finally {
    migratingToDefaultVault.value = false;
  }
}

const bwsConnected = computed(
  () => bwStatus.value?.mode === 'secrets_manager' && Boolean(bwStatus.value?.connected)
);

const allAvailableBwsSecrets = computed(() =>
  bwsSecretsList.value.length > 0 ? bwsSecretsList.value : app.bitwardenSmSecrets
);

function suggestedBwsKeyName(groupKey: string): string {
  switch (groupKey) {
    case 'github':
      return 'GITHUB_PAT';
    case 'gitlab':
      return 'GITLAB_PAT';
    case 'anthropic':
      return 'ANTHROPIC_API_KEY';
    case 'gemini':
      return 'GEMINI_API_KEY';
    case 'openai':
      return 'OPENAI_API_KEY';
    default:
      return `${groupKey.toUpperCase().replace(/[^A-Z0-9]+/g, '_')}_API_KEY`;
  }
}

function providerTokenCreateUrl(groupKey: string): { label: string; url: string } | null {
  switch (groupKey) {
    case 'github':
      return {
        label: 'Create fine-grained GitHub PAT ↗',
        url: 'https://github.com/settings/personal-access-tokens/new',
      };
    case 'gitlab':
      return {
        label: 'Create GitLab PAT ↗',
        url: 'https://gitlab.com/-/user_settings/personal_access_tokens',
      };
    case 'anthropic':
      return {
        label: 'Create Anthropic API key ↗',
        url: 'https://console.anthropic.com/settings/keys',
      };
    case 'openai':
      return {
        label: 'Create OpenAI API key ↗',
        url: 'https://platform.openai.com/api-keys',
      };
    case 'gemini':
      return {
        label: 'Create Gemini API key ↗',
        url: 'https://aistudio.google.com/apikey',
      };
    default:
      return null;
  }
}

const suggestedBwsMatches = computed(() => {
  const g = apiKeyTargetGroup.value;
  if (!g) return [];
  const patterns: Record<string, string[]> = {
    github: ['github', 'gh_pat', 'gh_token', 'gh_'],
    gitlab: ['gitlab', 'glab', 'glpat'],
    anthropic: ['anthropic', 'claude'],
    gemini: ['gemini', 'google_api', 'agy'],
    openai: ['openai', 'codex'],
  };
  const needles = patterns[g.key] ?? [g.key];
  return allAvailableBwsSecrets.value.filter((s) => {
    const lower = s.key.toLowerCase();
    return needles.some((n) => lower.includes(n));
  });
});

function onPickBitwardenApiKeyRef(ev: Event) {
  const val = (ev.target as HTMLSelectElement).value;
  if (val) keyForm.external_secret_ref = val;
}

function openApiKeyForGroup(group: IntegrationGroup, existing?: ProviderIntegration) {
  apiKeyTargetGroup.value = group;
  apiKeyEditingAccountId.value = existing?.id ?? null;

  const hasExistingRef = Boolean(existing?.metadata?.external_secret_ref);
  const bwReady = Boolean(bwStatus.value?.connected);
  keyForm.sourceMode = hasExistingRef || bwReady ? 'external_ref' : 'local_vault';
  keyForm.secret = '';
  keyForm.external_secret_ref = existing?.metadata?.external_secret_ref ?? '';
  keyForm.bws_key_name = suggestedBwsKeyName(group.key);
  const defaultProj =
    bwsProjectsList.value.find((p) => p.write)?.id ?? bwsProjectsList.value[0]?.id ?? '';
  keyForm.bws_project_id = defaultProj;
  keyForm.account_label = existing?.account_label ?? '';
  keyForm.default_model = existing?.default_model ?? '';
  keyForm.hostname = existing?.metadata?.hostname || group.defaultHostname || '';
  keyForm.git_user_name = existing?.metadata?.git_user_name ?? '';
  keyForm.git_user_email = existing?.metadata?.git_user_email ?? '';
  keyError.value = null;

  if (bwsConnected.value) {
    void loadBwsSecretsPreview().then(() => {
      if (!keyForm.bws_project_id && bwsProjectsList.value.length > 0) {
        const writable = bwsProjectsList.value.find((p) => p.write) ?? bwsProjectsList.value[0];
        keyForm.bws_project_id = writable.id;
      }
      if (!keyForm.external_secret_ref && suggestedBwsMatches.value.length === 1) {
        keyForm.external_secret_ref = suggestedBwsMatches.value[0].ref_by_key;
      }
    });
  }
}

function switchLoginToApiKey() {
  const item = activeLoginIntegration.value;
  loginModalId.value = null;
  if (!item) return;
  const key = formatKind(item.provider);
  const g = groups.value.find((grp) => grp.key === key);
  if (g) openApiKeyForGroup(g);
}

async function submitApiKey() {
  const group = apiKeyTargetGroup.value;
  if (!group) return;
  const mode = keyForm.sourceMode;
  if (mode === 'external_ref' && !keyForm.external_secret_ref.trim()) {
    keyError.value = 'Pick a Bitwarden secret or enter a vault URI (bws://, bw://, op://, vault://, env://)';
    return;
  }
  if (mode === 'save_to_bitwarden') {
    if (!keyForm.bws_key_name.trim()) {
      keyError.value = 'Enter a secret name to save in Bitwarden (e.g. GITHUB_PAT)';
      return;
    }
    if (!keyForm.secret.trim()) {
      keyError.value = 'Paste the token or API key to store in Bitwarden';
      return;
    }
  }
  if (mode === 'local_vault' && !keyForm.secret.trim()) return;

  busyKey.value = group.key;
  keyError.value = null;
  try {
    let resolvedExtRef: string | null =
      mode === 'external_ref' ? keyForm.external_secret_ref.trim() : null;

    if (mode === 'save_to_bitwarden') {
      const created = await app.createBitwardenSmSecret({
        key: keyForm.bws_key_name.trim(),
        value: keyForm.secret.trim(),
        project_id: keyForm.bws_project_id || null,
        note: `MetroDeck ${group.title} credential`,
      });
      resolvedExtRef = created.secret.ref_by_key;
      void loadBwsSecretsPreview();
      void app.refreshBitwardenStatus();
    }

    const slot = apiKeyEditingAccountId.value
      ? app.integrations.find((i) => i.id === apiKeyEditingAccountId.value) ??
        (await acquireAccountSlot(group))
      : await acquireAccountSlot(group);

    await app.setIntegrationCredentials(slot.id, {
      secret: resolvedExtRef ? '' : keyForm.secret.trim(),
      external_secret_ref: resolvedExtRef,
      account_label: keyForm.account_label.trim() || null,
      default_model: group.category === 'ai' ? keyForm.default_model.trim() || null : null,
      hostname: group.category === 'git' ? keyForm.hostname.trim() || null : null,
      git_user_name: group.category === 'git' ? keyForm.git_user_name.trim() || null : null,
      git_user_email: group.category === 'git' ? keyForm.git_user_email.trim() || null : null,
    });
    if (mode === 'save_to_bitwarden' && resolvedExtRef) {
      app.addToast(
        'success',
        `Saved to Bitwarden & connected ${group.title}`,
        `${resolvedExtRef} · zero plaintext stored on disk`
      );
    }
    keyForm.secret = '';
    keyForm.external_secret_ref = '';
    apiKeyEditingAccountId.value = null;
    apiKeyTargetGroup.value = null;
  } catch (err) {
    keyError.value = err instanceof Error ? err.message : String(err);
  } finally {
    busyKey.value = null;
  }
}

async function handleVerifyAccount(acc: ProviderIntegration) {
  busyKey.value = acc.id;
  try {
    await app.verifyIntegration(acc.id);
  } catch (err) {
    app.addToast('danger', 'Verification failed', String(err));
  } finally {
    busyKey.value = null;
  }
}

function groupSessionLabel(group: IntegrationGroup): string {
  if (group.key === 'anthropic') return 'Claude';
  if (group.key === 'gemini') return 'AGY';
  if (group.key === 'openai') return 'Codex';
  return group.title;
}

/** Machines whose sessions are federated in from a peer daemon (not run by this one). */
const peerInfraIds = computed(() => {
  const ids = new Set(Object.keys(app.peerIntegrationsByInfra));
  for (const g of groups.value) {
    for (const acc of g.accounts) {
      const id = accountInfraId(acc);
      if (id) ids.add(id);
    }
  }
  return ids;
});

function infraName(infraId: string): string {
  return app.managedInfras.find((m) => m.id === infraId)?.name || infraId;
}

/** Sessions "Sync all" on `acc` switches: those on the account's own machine. */
function matchingSessionCount(group: IntegrationGroup, acc: ProviderIntegration): number {
  return sessionsForAccountMachine(
    app.agents,
    group.key,
    group.defaultRuntimes,
    accountInfraId(acc),
    peerInfraIds.value
  );
}

/** Accounts signed in on peer machines (their sessions can only use their own accounts). */
function peerAccounts(group: IntegrationGroup): ProviderIntegration[] {
  if (group.defaultRuntimes.length === 0) return [];
  const listed = new Set(
    group.accounts.map((a) => accountInfraId(a)).filter((id): id is string => Boolean(id))
  );
  return peerAccountsForGroup(app.peerIntegrationsByInfra, group.key, infraName, listed);
}

async function handleSyncAllSessions(acc: ProviderIntegration) {
  const key = `${accountInfraId(acc) ?? 'local'}::${acc.id}`;
  busyKey.value = key;
  try {
    await app.syncIntegrationSessions(acc.id, accountInfraId(acc));
  } catch (err) {
    app.addToast('danger', 'Sync failed', err instanceof Error ? err.message : String(err));
  } finally {
    busyKey.value = null;
  }
}

function syncBusy(acc: ProviderIntegration): boolean {
  return busyKey.value === `${accountInfraId(acc) ?? 'local'}::${acc.id}`;
}

async function handleSetDefault(acc: ProviderIntegration) {
  busyKey.value = acc.id;
  try {
    await app.upsertIntegration({
      id: acc.id,
      name: acc.name,
      provider: acc.provider,
      is_default: true,
      cli_binary: acc.cli_binary ?? null,
      default_model: acc.default_model ?? null,
      supported_runtimes: acc.supported_runtimes,
      metadata: acc.metadata,
    });
  } catch (err) {
    app.addToast('danger', 'Failed to set default', String(err));
  } finally {
    busyKey.value = null;
  }
}

async function handleRemoveAccount(acc: ProviderIntegration) {
  busyKey.value = acc.id;
  try {
    await app.logoutIntegration(acc.id);
    if (!BUILTIN_SLOT_IDS.has(acc.id)) {
      await app.deleteIntegration(acc.id);
    }
  } catch (err) {
    app.addToast('danger', 'Log out failed', String(err));
  } finally {
    busyKey.value = null;
  }
}

async function submitCustomIntegration() {
  const slug = customForm.providerSlug.trim() || customForm.name.trim().toLowerCase().replace(/\s+/g, '-');
  if (!slug) return;
  try {
    await app.upsertIntegration({
      name: customForm.name.trim() || slug,
      provider: { custom: slug },
      is_default: true,
      cli_binary: customForm.cli_binary.trim() || null,
      default_model: customForm.default_model.trim() || null,
      supported_runtimes: [{ custom: customForm.cli_binary.trim() || slug }],
    });
    customForm.name = '';
    customForm.providerSlug = '';
    customForm.cli_binary = '';
    customForm.default_model = '';
    showCustomModal.value = false;
  } catch (err) {
    app.addToast('danger', 'Failed to add integration', String(err));
  }
}

async function copyText(key: string, val: string) {
  try {
    await navigator.clipboard.writeText(val);
    copiedField.value = key;
    setTimeout(() => {
      if (copiedField.value === key) copiedField.value = null;
    }, 1500);
  } catch {
    app.addToast('info', 'Copy manually');
  }
}

async function openActiveLoginBrowser() {
  const item = activeLoginIntegration.value;
  const url = activeLoginSession.value?.auth_url;
  if (!item || !url) return;
  // Always arm our local dual-stack loopback relay before launching the browser so
  // OAuth redirects to http://localhost:<port>/callback succeed across both remote
  // homelabs and Windows -> WSL2.
  await armLocalLoopbackRelayForUrl(item.id, url);
  // On Android (Chrome Custom Tabs), Desktop Tauri (native `open_external_url`), or any
  // remote browser client, open directly on THIS device instead of popping a window on the daemon host!
  if (isAndroid.value || isTauriRuntime() || isRemoteClient.value) {
    await launchLocalLoginBrowser(url);
    return;
  }
  try {
    await app.openIntegrationLoginBrowser(item.id);
  } catch {
    openAuthBrowser(url);
  }
}

function isAccountExpired(acc: ProviderIntegration): boolean {
  if (acc.status === 'expired' || acc.metadata?.auth_expired === 'true') {
    return true;
  }
  // Cross-check live subscription quota probe for OAuth AI accounts: if the server ran an
  // authoritative quota check and returned zero windows (re-auth state), surface it here too.
  if (acc.status === 'connected' && acc.auth_method === 'cli_oauth') {
    const prov = formatKind(acc.provider);
    if (prov === 'anthropic' || prov === 'gemini') {
      const sub = app.usageSummary?.subscriptions?.find((s) => s.integration_id === acc.id);
      if (sub) {
        const hasAnyWindow =
          (sub.windows && sub.windows.length > 0) ||
          Boolean(sub.session_window) ||
          Boolean(sub.weekly_window);
        if (!hasAnyWindow) return true;
      }
    }
  }
  return false;
}

function expiredCount(group: IntegrationGroup): number {
  return group.accounts.filter((a) => isAccountExpired(a)).length;
}

const expiredAccounts = computed(() =>
  app.integrations.filter((i) => isAccountExpired(i))
);

function brandAccentVars(providerKey: string, title = ''): Record<string, string> {
  const hay = `${providerKey} ${title}`.toLowerCase();
  if (hay.includes('anthropic') || hay.includes('claude')) {
    return {
      '--brand-accent': '#E07A57',
      '--brand-glow': 'rgba(217, 119, 87, 0.14)',
      '--brand-border': 'rgba(217, 119, 87, 0.34)',
    };
  }
  if (hay.includes('gemini') || hay.includes('antigravity') || hay === 'agy') {
    return {
      '--brand-accent': '#6E8EFF',
      '--brand-glow': 'rgba(99, 128, 255, 0.15)',
      '--brand-border': 'rgba(110, 142, 255, 0.36)',
    };
  }
  if (hay.includes('openai') || hay.includes('codex')) {
    return {
      '--brand-accent': '#10A37F',
      '--brand-glow': 'rgba(16, 163, 127, 0.14)',
      '--brand-border': 'rgba(16, 163, 127, 0.34)',
    };
  }
  if (hay.includes('openrouter')) {
    return {
      '--brand-accent': '#7C7FFF',
      '--brand-glow': 'rgba(100, 103, 242, 0.14)',
      '--brand-border': 'rgba(100, 103, 242, 0.34)',
    };
  }
  if (hay.includes('mistral')) {
    return {
      '--brand-accent': '#FF7A1A',
      '--brand-glow': 'rgba(255, 112, 0, 0.13)',
      '--brand-border': 'rgba(255, 112, 0, 0.34)',
    };
  }
  if (hay.includes('deepseek')) {
    return {
      '--brand-accent': '#5C7CFA',
      '--brand-glow': 'rgba(77, 107, 254, 0.14)',
      '--brand-border': 'rgba(77, 107, 254, 0.34)',
    };
  }
  if (hay.includes('github')) {
    return {
      '--brand-accent': '#E6EDF3',
      '--brand-glow': 'rgba(139, 148, 158, 0.14)',
      '--brand-border': 'rgba(139, 148, 158, 0.34)',
    };
  }
  if (hay.includes('gitlab')) {
    return {
      '--brand-accent': '#FC6D26',
      '--brand-glow': 'rgba(252, 109, 38, 0.14)',
      '--brand-border': 'rgba(252, 109, 38, 0.36)',
    };
  }
  if (hay.includes('groq')) {
    return {
      '--brand-accent': '#F55036',
      '--brand-glow': 'rgba(245, 80, 54, 0.13)',
      '--brand-border': 'rgba(245, 80, 54, 0.34)',
    };
  }
  return {
    '--brand-accent': 'var(--ae-accent-primary)',
    '--brand-glow': 'rgba(46, 139, 255, 0.11)',
    '--brand-border': 'var(--ae-accent-border)',
  };
}

function connectedCount(group: IntegrationGroup): number {
  return group.accounts.filter((a) => a.status === 'connected' && !isAccountExpired(a)).length;
}

// --------------------------------------------------------------------------
// Bitwarden / Vaultwarden Secret Manager Integration (Guided Onboarding)
// --------------------------------------------------------------------------
const showBitwardenModal = ref(false);
const bwShowGuide = ref(false);
const bwShowTest = ref(false);
const keyAdvancedOpen = ref(false);
const bwBusy = ref(false);
const bwInstalling = ref(false);
const bwTesting = ref(false);
const bwError = ref<string | null>(null);
const bwTestRef = ref('');
const bwTestResult = ref<{ ok: boolean; text: string } | null>(null);
const bwConfirmDisconnect = ref(false);
const bwSelfHosted = ref(false);
const bwAuthMethod = ref<'email' | 'apikey' | 'session'>('email');
const bwEditSettings = ref(false);
const bwConnectedTab = ref<'secrets' | 'add'>('secrets');
const bwsSecretsList = ref<Array<{ id: string; key: string; ref_by_key: string; ref_by_id: string }>>([]);
const bwsProjectsList = ref<Array<{ id: string; name: string; read: boolean; write: boolean }>>([]);
const bwsLoadingList = ref(false);
const bwsSearch = ref('');
const bwsConfirmDeleteId = ref<string | null>(null);
let bwsDeleteTimer: ReturnType<typeof setTimeout> | null = null;
const bwsAddBusy = ref(false);
const bwsAddError = ref<string | null>(null);
const bwsRevealValue = ref(false);
const bwsAddForm = reactive({
  kind: 'ssh_key' as 'ssh_key' | 'api_token' | 'env_var' | 'generic',
  key: '',
  value: '',
  note: '',
  bws_project_id: '',
  bind_ae_project: '__global__' as string, // '__global__' | project.id | '__none__'
});
let bwDisconnectTimer: ReturnType<typeof setTimeout> | null = null;

const bwForm = reactive({
  mode: 'secrets_manager' as 'vault' | 'secrets_manager',
  server_url: 'https://vault.bitwarden.com',
  email: '',
  client_id: '',
  client_secret: '',
  master_password: '',
  totp_code: '',
  session_key: '',
  bws_access_token: '',
});

const bwStatus = computed(() => app.bitwardenStatus);
// Bulk check that every stored Bitwarden reference resolves on this host.
const bwAccessCheck = ref<import('@/types/protocol').SecretAccessCheckResponse | null>(null);
const bwAccessChecking = ref(false);
const bwAccessFailures = computed(() => bwAccessCheck.value?.items.filter((i) => !i.ok) ?? []);

async function verifyBitwardenAccess() {
  bwAccessChecking.value = true;
  try {
    bwAccessCheck.value = await app.verifyAllSecrets('bitwarden');
  } catch {
    bwAccessCheck.value = null;
  } finally {
    bwAccessChecking.value = false;
  }
}

const bwServerHost = computed(() => {
  const raw = bwStatus.value?.server_url || 'https://vault.bitwarden.com';
  try {
    return new URL(raw).host;
  } catch {
    return raw;
  }
});

const bwStateSummary = computed(() => {
  const st = bwStatus.value;
  if (!st) return 'Checking…';
  if (st.mode === 'secrets_manager') {
    if (st.connected) {
      const n = st.bws_secret_count ?? 0;
      if (n === 0) return 'Secrets Manager · connected, but no secrets visible';
      return `Secrets Manager · ${n} secret${n === 1 ? '' : 's'}`;
    }
    return 'Not connected';
  }
  if (st.unlocked) {
    return st.email ? `Unlocked · ${st.email}` : 'Unlocked';
  }
  if (!st.bw_installed) return 'Ready to install CLI';
  if (st.cli_status === 'locked') {
    return st.email ? `Locked · ${st.email}` : 'Locked';
  }
  return 'Not connected';
});

const filteredBwsSecrets = computed(() => {
  const q = bwsSearch.value.trim().toLowerCase();
  if (!q) return bwsSecretsList.value;
  return bwsSecretsList.value.filter(
    (s) => s.key.toLowerCase().includes(q) || s.id.toLowerCase().includes(q)
  );
});

async function loadBwsSecretsPreview() {
  if (bwStatus.value?.mode !== 'secrets_manager' || !bwStatus.value?.connected) {
    bwsSecretsList.value = [];
    bwsProjectsList.value = [];
    return;
  }
  bwsLoadingList.value = true;
  try {
    const [secRes, projRes] = await Promise.all([
      app.listBitwardenSmSecrets(),
      app.listBitwardenSmProjects().catch(() => ({ ok: true, projects: [] })),
    ]);
    bwsSecretsList.value = secRes.secrets ?? [];
    bwsProjectsList.value = projRes.projects ?? [];
    if (!bwsAddForm.bws_project_id && bwsProjectsList.value.length > 0) {
      const writable = bwsProjectsList.value.find((p) => p.write) ?? bwsProjectsList.value[0];
      bwsAddForm.bws_project_id = writable.id;
    }
  } catch {
    bwsSecretsList.value = [];
  } finally {
    bwsLoadingList.value = false;
  }
}

function resetBwsAddForm() {
  bwsAddForm.key = '';
  bwsAddForm.value = '';
  bwsAddForm.note = '';
  bwsAddError.value = null;
  bwsRevealValue.value = false;
}

function openBitwardenModal(initialTab: 'secrets' | 'add' = 'secrets') {
  bwError.value = null;
  bwTestResult.value = null;
  bwsAddError.value = null;
  bwsSearch.value = '';
  const st = bwStatus.value;
  bwForm.mode = isAndroid.value ? 'secrets_manager' : st?.mode === 'vault' ? 'vault' : 'secrets_manager';
  const srv = st?.server_url || 'https://vault.bitwarden.com';
  bwForm.server_url = srv;
  bwSelfHosted.value = srv !== 'https://vault.bitwarden.com';
  bwForm.email = st?.email || '';
  bwForm.client_id = '';
  bwForm.client_secret = '';
  bwForm.master_password = '';
  bwForm.totp_code = '';
  bwForm.session_key = '';
  bwForm.bws_access_token = '';
  bwAuthMethod.value = st?.has_api_key ? 'apikey' : 'email';
  bwEditSettings.value = !st?.connected;
  bwConnectedTab.value = initialTab;
  showBitwardenModal.value = true;
  void loadBwsSecretsPreview();
}

async function submitNewBwsSecret() {
  const key = bwsAddForm.key.trim();
  if (!key || !bwsAddForm.value) return;
  bwsAddBusy.value = true;
  bwsAddError.value = null;
  try {
    const res = await app.createBitwardenSmSecret({
      key,
      value: bwsAddForm.value,
      project_id: bwsAddForm.bws_project_id || null,
      note: bwsAddForm.note.trim() || null,
    });
    // Optionally register a secret-free `bws://KEY` pointer in MetroDeck's Project Secrets Vault
    if (bwsAddForm.bind_ae_project !== '__none__') {
      const ownerProj =
        bwsAddForm.bind_ae_project === '__global__' ? null : bwsAddForm.bind_ae_project;
      const isSsh = bwsAddForm.kind === 'ssh_key';
      await app
        .createProjectSecret({
          name: key,
          kind: bwsAddForm.kind,
          source: 'bitwarden',
          external_ref: res.secret.ref_by_key,
          injection_mode: isSsh ? 'host_broker_only' : 'scoped_agent_env',
          env_var_name: isSsh ? null : key,
          owner_project_id: ownerProj,
          description: bwsAddForm.note.trim() || undefined,
        })
        .catch(() => {});
    }
    resetBwsAddForm();
    bwConnectedTab.value = 'secrets';
    await loadBwsSecretsPreview();
    await app.refreshBitwardenStatus();
  } catch (err) {
    bwsAddError.value = err instanceof Error ? err.message : String(err);
  } finally {
    bwsAddBusy.value = false;
  }
}

function isBwsSecretLinkedToSystem(sec: { key: string; ref_by_key: string }): boolean {
  return app.projectSecrets.some(
    (s) =>
      s.source === 'bitwarden' &&
      (s.external_ref === sec.ref_by_key || s.name.toLowerCase() === sec.key.toLowerCase())
  );
}

const unlinkedBwsCount = computed(
  () => bwsSecretsList.value.filter((s) => !isBwsSecretLinkedToSystem(s)).length
);

async function linkOneBwsSecret(sec: { key: string; ref_by_key: string }) {
  try {
    await app.linkBitwardenSecretToVault(sec, { owner_project_id: null });
    app.addToast('success', `Linked ${sec.key} to MetroDeck`, 'Available in Machines SSH, Projects & Agents');
  } catch (err) {
    app.addToast('danger', 'Link failed', err instanceof Error ? err.message : String(err));
  }
}

async function linkAllBwsSecrets() {
  let count = 0;
  for (const sec of bwsSecretsList.value) {
    if (!isBwsSecretLinkedToSystem(sec)) {
      await app.linkBitwardenSecretToVault(sec, { owner_project_id: null }).catch(() => {});
      count += 1;
    }
  }
  if (count > 0) {
    app.addToast('success', `Linked ${count} Bitwarden secret${count === 1 ? '' : 's'}`, 'Now available across Machines, Projects & Agents');
  }
}

async function handleDeleteBwsSecret(id: string) {
  if (bwsConfirmDeleteId.value !== id) {
    bwsConfirmDeleteId.value = id;
    if (bwsDeleteTimer) clearTimeout(bwsDeleteTimer);
    bwsDeleteTimer = setTimeout(() => {
      if (bwsConfirmDeleteId.value === id) bwsConfirmDeleteId.value = null;
    }, 3500);
    return;
  }
  bwsConfirmDeleteId.value = null;
  try {
    await app.deleteBitwardenSmSecret(id);
    await loadBwsSecretsPreview();
    await app.refreshBitwardenStatus();
  } catch (err) {
    app.addToast('danger', 'Failed to delete secret', err instanceof Error ? err.message : String(err));
  }
}

async function handleInstallBitwardenCli() {
  bwInstalling.value = true;
  bwError.value = null;
  try {
    await app.installBitwardenCli();
  } catch (err) {
    bwError.value = err instanceof Error ? err.message : String(err);
  } finally {
    bwInstalling.value = false;
  }
}

async function saveAndConnectBitwarden() {
  bwBusy.value = true;
  bwError.value = null;
  try {
    const serverUrl = bwSelfHosted.value
      ? bwForm.server_url.trim() || 'https://vault.bitwarden.com'
      : 'https://vault.bitwarden.com';

    if (bwForm.mode === 'secrets_manager') {
      await app.configureBitwarden({
        mode: 'secrets_manager',
        server_url: serverUrl,
        bws_access_token: bwForm.bws_access_token.trim() || null,
      });
      bwForm.bws_access_token = '';
      bwEditSettings.value = false;
      await app.refreshProjectSecrets();
      await loadBwsSecretsPreview();
      await verifyBitwardenAccess();
      return;
    }

    // Fast path: vault is already logged in and just locked
    if (bwStatus.value?.cli_status === 'locked' && !bwEditSettings.value && bwForm.master_password) {
      await app.unlockBitwarden({ master_password: bwForm.master_password });
      bwForm.master_password = '';
      await app.refreshProjectSecrets();
      await verifyBitwardenAccess();
      return;
    }

    await app.configureBitwarden({
      mode: 'vault',
      server_url: serverUrl,
      email: bwAuthMethod.value === 'email' ? bwForm.email.trim() || null : null,
      client_id: bwAuthMethod.value === 'apikey' ? bwForm.client_id.trim() || null : null,
      client_secret: bwAuthMethod.value === 'apikey' ? bwForm.client_secret.trim() || null : null,
      session_key: bwAuthMethod.value === 'session' ? bwForm.session_key.trim() || null : null,
    });

    if (bwAuthMethod.value !== 'session' && bwForm.master_password) {
      await app.unlockBitwarden({
        master_password: bwForm.master_password,
        totp_code: bwAuthMethod.value === 'email' ? bwForm.totp_code.trim() || null : null,
      });
    }

    bwForm.client_id = '';
    bwForm.client_secret = '';
    bwForm.master_password = '';
    bwForm.totp_code = '';
    bwForm.session_key = '';
    await app.refreshProjectSecrets();
    if (bwStatus.value?.connected) {
      bwEditSettings.value = false;
      await verifyBitwardenAccess();
    }
  } catch (err) {
    bwError.value = err instanceof Error ? err.message : String(err);
  } finally {
    bwBusy.value = false;
  }
}

async function handleDisconnectBitwarden() {
  if (!bwConfirmDisconnect.value) {
    bwConfirmDisconnect.value = true;
    if (bwDisconnectTimer) clearTimeout(bwDisconnectTimer);
    bwDisconnectTimer = setTimeout(() => {
      bwConfirmDisconnect.value = false;
    }, 3500);
    return;
  }
  bwConfirmDisconnect.value = false;
  bwBusy.value = true;
  try {
    await app.disconnectBitwarden();
  } finally {
    bwBusy.value = false;
  }
}

async function runBitwardenRefTest() {
  const refStr = bwTestRef.value.trim();
  if (!refStr) return;
  bwTesting.value = true;
  bwTestResult.value = null;
  try {
    const res = await app.testBitwardenRef(refStr);
    bwTestResult.value = res.ok
      ? { ok: true, text: res.message || `Resolved (${res.resolved_bytes ?? 0} bytes)` }
      : { ok: false, text: res.error || 'Could not resolve reference' };
  } catch (err) {
    bwTestResult.value = {
      ok: false,
      text: err instanceof Error ? err.message : String(err),
    };
  } finally {
    bwTesting.value = false;
  }
}

// ============================================================================
// 1Password Secret Manager (Connect Server HTTP API + Service Account / CLI)
// ============================================================================

const showOnePasswordModal = ref(false);
const opBusy = ref(false);
const opEditSettings = ref(false);
const opConfirmDisconnect = ref(false);
let opConfirmTimer: ReturnType<typeof setTimeout> | null = null;
const opVaults = ref<Array<{ id: string; name: string; items?: number }>>([]);
const opVaultsLoading = ref(false);
const opTestRef = ref('');
const opTesting = ref(false);
const opTestResult = ref<{ ok: boolean; text: string } | null>(null);

const opForm = reactive({
  mode: 'connect' as 'connect' | 'service_account' | 'desktop_cli',
  connect_host: '',
  default_vault: 'Private',
  account: '',
  token: '',
  tls_skip_verify: false,
});

const opStatus = computed(() => app.onePasswordStatus);
const opStateSummary = computed(() => {
  if (!opStatus.value) return 'Not configured';
  if (opStatus.value.connected) return opStatus.value.detail || 'Connected';
  return opStatus.value.detail || 'Not connected';
});

function openOnePasswordModal() {
  const st = opStatus.value;
  if (st) {
    opForm.mode =
      st.mode === 'service_account' || st.mode === 'desktop_cli' ? st.mode : 'connect';
    opForm.connect_host = st.connect_host || '';
    opForm.default_vault = st.default_vault || 'Private';
    opForm.account = st.account || '';
    opForm.tls_skip_verify = Boolean(st.tls_skip_verify);
  }
  opForm.token = '';
  opTestResult.value = null;
  opEditSettings.value = !Boolean(st?.connected);
  showOnePasswordModal.value = true;
  if (st?.connected) {
    void loadOnePasswordVaults();
  }
}

async function loadOnePasswordVaults() {
  opVaultsLoading.value = true;
  try {
    const res = await app.listOnePasswordVaults();
    opVaults.value = res.vaults ?? [];
  } catch {
    opVaults.value = [];
  } finally {
    opVaultsLoading.value = false;
  }
}

async function saveAndConnectOnePassword() {
  opBusy.value = true;
  opTestResult.value = null;
  try {
    const res = await app.configureOnePassword({
      mode: opForm.mode,
      connect_host: opForm.connect_host.trim(),
      default_vault: opForm.default_vault.trim() || 'Private',
      account: opForm.account.trim(),
      tls_skip_verify: opForm.tls_skip_verify,
      token: opForm.token.trim() || undefined,
    });
    opForm.token = '';
    opVaults.value = res.vaults ?? [];
    opEditSettings.value = false;
    app.addToast('success', '1Password connected', `${res.vault_count} vault(s) reachable`);
  } catch (err) {
    app.addToast(
      'danger',
      '1Password connection failed',
      err instanceof Error ? err.message : String(err)
    );
  } finally {
    opBusy.value = false;
  }
}

async function runOnePasswordTest() {
  opTesting.value = true;
  opTestResult.value = null;
  try {
    const res = await app.testOnePassword(opTestRef.value.trim() || undefined);
    opTestResult.value = { ok: true, text: res.detail };
  } catch (err) {
    opTestResult.value = {
      ok: false,
      text: err instanceof Error ? err.message : String(err),
    };
  } finally {
    opTesting.value = false;
  }
}

async function handleDisconnectOnePassword() {
  if (!opConfirmDisconnect.value) {
    opConfirmDisconnect.value = true;
    if (opConfirmTimer) clearTimeout(opConfirmTimer);
    opConfirmTimer = setTimeout(() => {
      opConfirmDisconnect.value = false;
    }, 3500);
    return;
  }
  opConfirmDisconnect.value = false;
  opBusy.value = true;
  try {
    await app.disconnectOnePassword();
    opVaults.value = [];
    opEditSettings.value = true;
    app.addToast('info', '1Password disconnected');
  } catch (err) {
    app.addToast('danger', 'Failed to disconnect 1Password', String(err));
  } finally {
    opBusy.value = false;
  }
}

// ============================================================================
// HashiCorp Vault / OpenBao (Pure-Rust HTTP KV v2/v1 + Token/AppRole)
// ============================================================================

const showHashiCorpModal = ref(false);
const hvBusy = ref(false);
const hvEditSettings = ref(false);
const hvConfirmDisconnect = ref(false);
let hvConfirmTimer: ReturnType<typeof setTimeout> | null = null;
const hvSecrets = ref<Array<{ key: string; path: string; ref: string }>>([]);
const hvSecretsLoading = ref(false);
const hvTestRef = ref('');
const hvTesting = ref(false);
const hvTestResult = ref<{ ok: boolean; text: string } | null>(null);

const hvForm = reactive({
  address: '',
  namespace: '',
  kv_mount: 'secret',
  kv_version: 2 as 1 | 2,
  path_prefix: 'metrodeck',
  auth_method: 'token' as 'token' | 'approle',
  approle_mount: 'approle',
  role_id: '',
  token: '',
  tls_skip_verify: false,
});

const hvStatus = computed(() => app.hashiCorpVaultStatus);
const hvServerHost = computed(() => {
  const raw = hvStatus.value?.address || '';
  if (!raw) return 'HTTP API';
  try {
    return new URL(raw).host;
  } catch {
    return raw;
  }
});
const hvStateSummary = computed(() => {
  if (!hvStatus.value) return 'Not configured';
  return hvStatus.value.detail || (hvStatus.value.connected ? 'Connected' : 'Not connected');
});

function openHashiCorpModal() {
  const st = hvStatus.value;
  if (st) {
    hvForm.address = st.address || '';
    hvForm.namespace = st.namespace || '';
    hvForm.kv_mount = st.kv_mount || 'secret';
    hvForm.kv_version = st.kv_version === 1 ? 1 : 2;
    hvForm.path_prefix = st.path_prefix || 'metrodeck';
    hvForm.auth_method = st.auth_method === 'approle' ? 'approle' : 'token';
    hvForm.approle_mount = st.approle_mount || 'approle';
    hvForm.role_id = st.role_id || '';
    hvForm.tls_skip_verify = Boolean(st.tls_skip_verify);
  }
  hvForm.token = '';
  hvTestResult.value = null;
  hvEditSettings.value = !Boolean(st?.connected);
  showHashiCorpModal.value = true;
  if (st?.connected) {
    void loadHashiCorpSecrets();
  }
}

async function loadHashiCorpSecrets() {
  hvSecretsLoading.value = true;
  try {
    const res = await app.listHashiCorpVaultSecrets();
    hvSecrets.value = res.secrets ?? [];
  } catch {
    hvSecrets.value = [];
  } finally {
    hvSecretsLoading.value = false;
  }
}

async function saveAndConnectHashiCorpVault() {
  hvBusy.value = true;
  hvTestResult.value = null;
  try {
    await app.configureHashiCorpVault({
      address: hvForm.address.trim(),
      namespace: hvForm.namespace.trim(),
      kv_mount: hvForm.kv_mount.trim() || 'secret',
      kv_version: hvForm.kv_version,
      path_prefix: hvForm.path_prefix.trim(),
      auth_method: hvForm.auth_method,
      approle_mount: hvForm.approle_mount.trim() || 'approle',
      role_id: hvForm.role_id.trim(),
      tls_skip_verify: hvForm.tls_skip_verify,
      token: hvForm.auth_method === 'token' ? hvForm.token.trim() || undefined : undefined,
      secret_id: hvForm.auth_method === 'approle' ? hvForm.token.trim() || undefined : undefined,
    });
    hvForm.token = '';
    hvEditSettings.value = false;
    void loadHashiCorpSecrets();
    app.addToast('success', 'HashiCorp Vault connected', hvForm.address.trim());
  } catch (err) {
    app.addToast(
      'danger',
      'HashiCorp Vault connection failed',
      err instanceof Error ? err.message : String(err)
    );
  } finally {
    hvBusy.value = false;
  }
}

async function runHashiCorpTest() {
  hvTesting.value = true;
  hvTestResult.value = null;
  try {
    const res = await app.testHashiCorpVault(hvTestRef.value.trim() || undefined);
    hvTestResult.value = { ok: true, text: res.detail };
  } catch (err) {
    hvTestResult.value = {
      ok: false,
      text: err instanceof Error ? err.message : String(err),
    };
  } finally {
    hvTesting.value = false;
  }
}

async function handleDisconnectHashiCorpVault() {
  if (!hvConfirmDisconnect.value) {
    hvConfirmDisconnect.value = true;
    if (hvConfirmTimer) clearTimeout(hvConfirmTimer);
    hvConfirmTimer = setTimeout(() => {
      hvConfirmDisconnect.value = false;
    }, 3500);
    return;
  }
  hvConfirmDisconnect.value = false;
  hvBusy.value = true;
  try {
    await app.disconnectHashiCorpVault();
    hvSecrets.value = [];
    hvEditSettings.value = true;
    app.addToast('info', 'HashiCorp Vault disconnected');
  } catch (err) {
    app.addToast('danger', 'Failed to disconnect HashiCorp Vault', String(err));
  } finally {
    hvBusy.value = false;
  }
}

function defaultVaultDisplayName(v?: string | null): string {
  if (v === 'bitwarden') return 'Bitwarden';
  if (v === 'one_password') return '1Password';
  if (v === 'hashicorp_vault') return 'HashiCorp Vault';
  return v || 'Vault';
}

const defaultVaultIsConnected = computed(() => {
  const v = app.defaultSecretVault?.default_secret_vault;
  if (v === 'bitwarden') return Boolean(app.defaultSecretVault?.bitwarden_connected);
  if (v === 'one_password') return Boolean(app.defaultSecretVault?.onepassword_connected);
  if (v === 'hashicorp_vault') return Boolean(app.defaultSecretVault?.hashicorp_vault_connected);
  return false;
});
</script>

<template>
  <div class="integrations-view">
    <header class="ae-page-header">
      <h1 class="ae-page-title">Integrations</h1>
      <div style="display: flex; align-items: center; gap: 8px">
        <button type="button" class="ae-btn ae-btn--primary ae-btn--sm" @click="openAddMcp">
          + Add MCP
        </button>
        <button type="button" class="ae-btn ae-btn--sm" @click="showCustomModal = true">
          + Custom
        </button>
      </div>
    </header>

    <div v-if="expiredAccounts.length > 0" class="ae-card expired-banner">
      <div class="expired-banner__copy">
        <strong>
          {{ expiredAccounts.length }}
          {{ expiredAccounts.length === 1 ? 'account login expired' : 'account logins expired' }}
        </strong>
        <span class="muted">
          {{ expiredAccounts.map((a) => accountDisplay(a)).join(', ') }} — sign in again to restore sessions and live usage.
        </span>
      </div>
    </div>

    <div v-if="linkedElsewhere.length > 0" class="ae-card expired-banner linked-banner">
      <div class="expired-banner__copy">
        <strong>{{ linkedElsewhereHeadline(linkedElsewhere.length) }}</strong>
        <span class="muted">
          Sign-ins stay on the device where they were made. Sign in to each account here to use
          it on this device, or remove it if you don't need it here.
        </span>
      </div>
      <ul class="linked-banner__list">
        <li v-for="acc in linkedElsewhere" :key="acc.id" class="linked-banner__item">
          <AeProviderLogo :provider="formatKind(acc.provider)" :name="acc.name" size="sm" />
          <span class="linked-banner__name">
            {{ acc.name }}
            <span v-if="acc.account_label" class="muted">· {{ acc.account_label }}</span>
          </span>
          <button
            type="button"
            class="ae-btn ae-btn--primary ae-btn--sm"
            :disabled="busyKey === acc.id"
            @click="reloginAccount(acc)"
          >
            Sign in
          </button>
          <button
            type="button"
            class="ae-btn ae-btn--ghost ae-btn--sm"
            :disabled="busyKey === acc.id"
            @click="handleRemoveAccount(acc)"
          >
            Remove
          </button>
        </li>
      </ul>
    </div>

    <div class="integrations-usage-desktop">
      <AeUsageLimitsPanel :show-empty-cta="false" />
    </div>
    <RouterLink to="/usage" class="integrations-usage-mobile-link">
      <span>Limits &amp; Spend</span>
      <span class="muted">View quotas &amp; budgets ›</span>
    </RouterLink>

    <div class="section-label">Git &amp; Code Hosting</div>
    <div class="groups-stack">
      <section
        v-for="group in gitGroups"
        :key="group.key"
        class="ae-card group-card"
        :class="{ 'group-card--connected': connectedCount(group) > 0 }"
        :style="brandAccentVars(group.key, group.title)"
      >
        <div class="group-head">
          <div class="group-identity">
            <AeProviderLogo :provider="group.key" :name="group.title" size="md" />
            <div class="group-title-wrap">
              <div class="group-title-row">
                <h2 class="group-title">{{ group.title }}</h2>
                <span v-if="group.defaultCli" class="cli-chip mono">{{ group.defaultCli }}</span>
              </div>
              <div class="group-sub">
                <span
                  class="ae-beacon"
                  :class="{ 'ae-beacon--live': connectedCount(group) > 0 }"
                  :style="{
                    background:
                      connectedCount(group) > 0
                        ? 'var(--brand-accent)'
                        : 'var(--ae-text-muted)',
                    width: '6px',
                    height: '6px',
                  }"
                />
                <span>
                  {{
                    connectedCount(group) > 0
                      ? `${connectedCount(group)} account${connectedCount(group) > 1 ? 's' : ''} connected · Agents can fetch, pull & push`
                      : 'Not connected · Connect for agent git push/pull/fetch & project repo creation'
                  }}
                </span>
              </div>
            </div>
          </div>

          <div class="group-actions">
            <button
              type="button"
              class="ae-btn ae-btn--primary ae-btn--sm"
              :disabled="busyKey === group.key"
              @click="addAndLoginAccount(group)"
            >
              {{ group.accounts.length > 0 ? '+ Add Account' : 'Connect' }}
            </button>
            <button
              type="button"
              class="ae-btn ae-btn--sm"
              :disabled="busyKey === group.key"
              @click="openApiKeyForGroup(group)"
            >
              API Key / Token
            </button>
          </div>
        </div>

        <TransitionGroup
          v-if="group.accounts.length > 0"
          name="ae-list"
          tag="div"
          class="account-list"
        >
          <div
            v-for="acc in group.accounts"
            :key="acc.id"
            class="account-row"
            :class="{ 'account-row--expired': isAccountExpired(acc) }"
          >
            <div class="account-row__left">
              <span
                class="ae-beacon"
                :class="{
                  'ae-beacon--live': acc.status === 'logging_in',
                }"
                :style="{
                  background: isAccountExpired(acc)
                    ? 'var(--ae-amber-fg)'
                    : acc.status === 'connected'
                      ? 'var(--ae-emerald-fg)'
                      : acc.status === 'logging_in'
                        ? 'var(--ae-accent-primary)'
                        : 'var(--ae-rose-fg)',
                }"
              />
              <span class="account-label">{{ accountDisplay(acc) }}</span>
              <span
                v-if="acc.metadata?.hostname"
                class="cli-chip mono"
              >
                {{ acc.metadata.hostname }}
              </span>
              <span v-if="acc.is_default && group.accounts.length > 1" class="ae-pill ae-pill--cyan">
                Default
              </span>
              <span
                v-if="acc.metadata?.external_secret_ref"
                class="ae-pill ae-pill--violet mono"
                :title="`${acc.metadata.external_secret_ref} · Zero plaintext on disk (RAM-only JIT cache)`"
              >
                Vault · Zero-disk
              </span>
              <span v-if="isAccountExpired(acc)" class="ae-pill ae-pill--amber">
                Login Expired
              </span>
              <span v-if="acc.status === 'logging_in'" class="muted" style="font-size: 11.5px">
                Signing in…
              </span>
              <span v-if="acc.last_error" class="err-inline">{{ acc.last_error }}</span>
            </div>

            <div class="account-row__actions">
              <button
                v-if="acc.status === 'connected'"
                type="button"
                class="ae-btn ae-btn--ghost ae-btn--sm"
                :disabled="busyKey === acc.id"
                @click="handleVerifyAccount(acc)"
              >
                Verify
              </button>
              <button
                v-if="!acc.is_default && acc.status === 'connected'"
                type="button"
                class="ae-btn ae-btn--ghost ae-btn--sm"
                :disabled="busyKey === acc.id"
                @click="handleSetDefault(acc)"
              >
                Set Default
              </button>
              <button
                type="button"
                class="ae-btn ae-btn--sm"
                :class="isAccountExpired(acc) ? 'ae-btn--primary' : 'ae-btn--ghost'"
                :disabled="busyKey === acc.id"
                @click="reloginAccount(acc)"
              >
                {{
                  acc.status === 'logging_in'
                    ? 'Open'
                    : acc.auth_method === 'api_key' || acc.metadata?.external_secret_ref
                      ? isAccountExpired(acc)
                        ? 'Update Key'
                        : 'Edit / Vault'
                      : isAccountExpired(acc)
                        ? 'Sign In Again'
                        : 'Re-login'
                }}
              </button>
              <button
                type="button"
                class="ae-btn ae-btn--ghost ae-btn--sm"
                :disabled="busyKey === acc.id"
                @click="handleRemoveAccount(acc)"
              >
                Log out
              </button>
            </div>
          </div>
        </TransitionGroup>
      </section>
    </div>

    <div class="section-label" style="margin-top: 6px">AI Coding Agents</div>
    <div class="groups-stack">
      <section
        v-for="group in aiGroups"
        :key="group.key"
        class="ae-card group-card"
        :class="{ 'group-card--connected': connectedCount(group) > 0 }"
        :style="brandAccentVars(group.key, group.title)"
      >
        <div class="group-head">
          <div class="group-identity">
            <AeProviderLogo :provider="group.key" :name="group.title" size="md" />
            <div class="group-title-wrap">
              <div class="group-title-row">
                <h2 class="group-title">{{ group.title }}</h2>
                <span v-if="group.defaultCli" class="cli-chip mono">{{ group.defaultCli }}</span>
              </div>
              <div class="group-sub">
                <span
                  class="ae-beacon"
                  :class="{ 'ae-beacon--live': connectedCount(group) > 0 }"
                  :style="{
                    background:
                      connectedCount(group) > 0
                        ? 'var(--brand-accent)'
                        : 'var(--ae-text-muted)',
                    width: '6px',
                    height: '6px',
                  }"
                />
                <span>
                  {{
                    connectedCount(group) > 0
                      ? expiredCount(group) > 0
                        ? `${connectedCount(group)} connected · ${expiredCount(group)} login expired`
                        : `${connectedCount(group)} account${connectedCount(group) > 1 ? 's' : ''} connected`
                      : expiredCount(group) > 0
                        ? `${expiredCount(group)} login expired · Sign in again`
                        : 'Not connected'
                  }}
                </span>
              </div>
            </div>
          </div>

          <div class="group-actions">
            <button
              type="button"
              class="ae-btn ae-btn--primary ae-btn--sm"
              :disabled="busyKey === group.key"
              @click="addAndLoginAccount(group)"
            >
              {{ group.accounts.length > 0 ? '+ Add Account' : 'Log in' }}
            </button>
            <button
              type="button"
              class="ae-btn ae-btn--sm"
              :disabled="busyKey === group.key"
              @click="openApiKeyForGroup(group)"
            >
              API Key
            </button>
          </div>
        </div>

        <TransitionGroup
          v-if="group.accounts.length > 0"
          name="ae-list"
          tag="div"
          class="account-list"
        >
          <div
            v-for="acc in group.accounts"
            :key="acc.id"
            class="account-row"
            :class="{ 'account-row--expired': isAccountExpired(acc) }"
          >
            <div class="account-row__left">
              <span
                class="ae-beacon"
                :class="{
                  'ae-beacon--live': acc.status === 'logging_in',
                }"
                :style="{
                  background: isAccountExpired(acc)
                    ? 'var(--ae-amber-fg)'
                    : acc.status === 'connected'
                      ? 'var(--ae-emerald-fg)'
                      : acc.status === 'logging_in'
                        ? 'var(--ae-accent-primary)'
                        : 'var(--ae-rose-fg)',
                }"
              />
              <span class="account-label">{{ accountDisplay(acc) }}</span>
              <span v-if="acc.is_default && group.accounts.length > 1" class="ae-pill ae-pill--cyan">
                Default
              </span>
              <span
                v-if="acc.metadata?.external_secret_ref"
                class="ae-pill ae-pill--violet mono"
                :title="`${acc.metadata.external_secret_ref} · Zero plaintext on disk (RAM-only JIT cache)`"
              >
                Vault · Zero-disk
              </span>
              <span v-if="isAccountExpired(acc)" class="ae-pill ae-pill--amber">
                Login Expired
              </span>
              <span v-if="acc.status === 'logging_in'" class="muted" style="font-size: 11.5px">
                Signing in…
              </span>
              <span v-if="acc.last_error" class="err-inline">{{ acc.last_error }}</span>
            </div>

            <div class="account-row__actions">
              <button
                v-if="acc.status === 'connected' && group.defaultRuntimes.length > 0"
                type="button"
                class="ae-btn ae-btn--sm"
                :disabled="syncBusy(acc)"
                :title="`Set as default and switch all ${groupSessionLabel(group)} sessions on ${
                  accountInfraId(acc) ? infraName(accountInfraId(acc)!) : 'this machine'
                } to this account`"
                @click="handleSyncAllSessions(acc)"
              >
                Sync all {{ groupSessionLabel(group)
                }}{{ matchingSessionCount(group, acc) > 0 ? ` (${matchingSessionCount(group, acc)})` : '' }}
              </button>
              <button
                v-if="!acc.is_default && acc.status === 'connected'"
                type="button"
                class="ae-btn ae-btn--ghost ae-btn--sm"
                :disabled="busyKey === acc.id"
                @click="handleSetDefault(acc)"
              >
                Set Default
              </button>
              <button
                type="button"
                class="ae-btn ae-btn--sm"
                :class="isAccountExpired(acc) ? 'ae-btn--primary' : 'ae-btn--ghost'"
                :disabled="busyKey === acc.id"
                @click="reloginAccount(acc)"
              >
                {{
                  acc.status === 'logging_in'
                    ? 'Open'
                    : acc.auth_method === 'api_key' || acc.metadata?.external_secret_ref
                      ? isAccountExpired(acc)
                        ? 'Update Key'
                        : 'Edit / Vault'
                      : isAccountExpired(acc)
                        ? 'Sign In Again'
                        : 'Re-login'
                }}
              </button>
              <button
                type="button"
                class="ae-btn ae-btn--ghost ae-btn--sm"
                :disabled="busyKey === acc.id"
                @click="handleRemoveAccount(acc)"
              >
                Log out
              </button>
            </div>
          </div>
        </TransitionGroup>

        <div v-if="peerAccounts(group).length > 0" class="account-list account-list--peer">
          <div
            v-for="acc in peerAccounts(group)"
            :key="`${accountInfraId(acc)}::${acc.id}`"
            class="account-row"
          >
            <div class="account-row__left">
              <span class="ae-beacon" style="background: var(--ae-emerald-fg)" />
              <span class="account-label">{{ accountDisplay(acc) }}</span>
              <span class="ae-pill">On {{ acc.metadata?.infra_name }}</span>
              <span v-if="acc.is_default" class="ae-pill ae-pill--cyan">Default there</span>
            </div>
            <div class="account-row__actions">
              <button
                type="button"
                class="ae-btn ae-btn--sm"
                :disabled="syncBusy(acc)"
                :title="`Set as default on ${acc.metadata?.infra_name} and switch its ${groupSessionLabel(group)} sessions to this account`"
                @click="handleSyncAllSessions(acc)"
              >
                Sync all {{ groupSessionLabel(group) }} on {{ acc.metadata?.infra_name
                }}{{ matchingSessionCount(group, acc) > 0 ? ` (${matchingSessionCount(group, acc)})` : '' }}
              </button>
            </div>
          </div>
        </div>
      </section>
    </div>

    <div class="section-label mcp-section-head" style="margin-top: 6px">
      <span>MCP Servers</span>
      <button type="button" class="ae-btn ae-btn--ghost ae-btn--xs" @click="openAddMcp">
        + Add MCP Server
      </button>
    </div>
    <div v-if="app.mcpIntegrations.length === 0" class="ae-card mcp-empty-card">
      <div class="mcp-empty-copy">
        <div class="mcp-empty-title">No external MCP servers configured yet</div>
        <div class="muted" style="font-size: 12px">
          Add stdio or Streamable HTTP MCP servers (Playwright, Context7, Linear, Postgres, etc.) and choose whether all agents, selected sessions, or no agents have access. Agents can also request access via Inbox.
        </div>
      </div>
      <button type="button" class="ae-btn ae-btn--primary ae-btn--sm" @click="openAddMcp">
        + Add MCP Server
      </button>
    </div>
    <div v-else class="groups-stack">
      <section
        v-for="mcp in app.mcpIntegrations"
        :key="mcp.id"
        class="ae-card mcp-card"
        :class="{ 'mcp-card--disabled': !mcp.enabled }"
      >
        <div class="group-head">
          <div class="group-identity">
            <div class="mcp-icon-badge" aria-hidden="true">
              <svg viewBox="0 0 20 20" width="18" height="18" fill="none">
                <path
                  d="M7 4v4m6-4v4M5 8h10v2a5 5 0 0 1-10 0V8Zm5 7v2"
                  stroke="currentColor"
                  stroke-width="1.5"
                  stroke-linecap="round"
                  stroke-linejoin="round"
                />
              </svg>
            </div>
            <div class="group-title-wrap">
              <div class="group-title-row">
                <h2 class="group-title">{{ mcp.name }}</h2>
                <span class="cli-chip mono">{{ mcp.server_key }}</span>
                <span class="mcp-transport-pill mono">{{ mcp.transport }}</span>
                <span v-if="mcpSecretCount(mcp) > 0" class="mcp-secret-pill mono">
                  {{ mcpSecretCount(mcp) }} secret{{ mcpSecretCount(mcp) === 1 ? '' : 's' }} vaulted
                </span>
              </div>
              <div class="group-sub">
                <span
                  class="ae-beacon"
                  :class="{ 'ae-beacon--live': mcp.enabled && mcp.access_policy !== 'no_agents' }"
                  :style="{
                    background: !mcp.enabled
                      ? 'var(--ae-text-muted)'
                      : mcp.access_policy === 'all_agents'
                        ? 'var(--ae-green, #22c55e)'
                        : mcp.access_policy === 'selective_agents'
                          ? 'var(--ae-accent, #6366f1)'
                          : 'var(--ae-amber, #f59e0b)',
                    width: '6px',
                    height: '6px',
                  }"
                />
                <span class="mono" style="font-size: 11.5px">{{ mcpEndpointPreview(mcp) }}</span>
              </div>
              <div v-if="mcp.description" class="muted" style="font-size: 12px; margin-top: 2px">
                {{ mcp.description }}
              </div>
            </div>
          </div>

          <div class="group-actions mcp-card-actions">
            <div class="mcp-policy-seg" role="radiogroup" :aria-label="`Access policy for ${mcp.name}`">
              <button
                type="button"
                class="mcp-policy-btn"
                :class="{ 'mcp-policy-btn--active': mcp.access_policy === 'all_agents' }"
                :disabled="mcpBusyId === mcp.id"
                @click="setMcpAccessPolicy(mcp, 'all_agents')"
              >
                All Agents
              </button>
              <button
                type="button"
                class="mcp-policy-btn"
                :class="{ 'mcp-policy-btn--active': mcp.access_policy === 'selective_agents' }"
                :disabled="mcpBusyId === mcp.id"
                @click="setMcpAccessPolicy(mcp, 'selective_agents')"
              >
                Selected
              </button>
              <button
                type="button"
                class="mcp-policy-btn"
                :class="{ 'mcp-policy-btn--active mcp-policy-btn--none': mcp.access_policy === 'no_agents' }"
                :disabled="mcpBusyId === mcp.id"
                @click="setMcpAccessPolicy(mcp, 'no_agents')"
              >
                None
              </button>
            </div>
            <button
              type="button"
              class="ae-btn ae-btn--ghost ae-btn--sm"
              :disabled="mcpBusyId === mcp.id"
              @click="toggleMcpEnabled(mcp)"
            >
              {{ mcp.enabled ? 'Disable' : 'Enable' }}
            </button>
            <button
              type="button"
              class="ae-btn ae-btn--sm"
              :disabled="mcpBusyId === mcp.id"
              @click="openEditMcp(mcp)"
            >
              Edit
            </button>
            <button
              type="button"
              class="ae-btn ae-btn--ghost ae-btn--sm"
              :disabled="mcpBusyId === mcp.id"
              @click="handleDeleteMcp(mcp)"
            >
              Remove
            </button>
          </div>
        </div>

        <!-- Selective Agent Session Picker -->
        <div v-if="mcp.access_policy === 'selective_agents'" class="mcp-selective-bar">
          <span class="mcp-selective-label">Allowed sessions:</span>
          <span v-if="app.agents.length === 0" class="muted" style="font-size: 11.5px">
            No active sessions — attach from the Sessions tab or approve agent requests in Inbox.
          </span>
          <div v-else class="mcp-selective-chips">
            <button
              v-for="ag in app.agents"
              :key="ag.entity_id"
              type="button"
              class="mcp-session-chip"
              :class="{ 'mcp-session-chip--on': (mcp.allowed_agent_ids || []).includes(ag.entity_id) }"
              :disabled="mcpBusyId === mcp.id"
              @click="toggleMcpAllowedAgent(mcp, ag.entity_id)"
            >
              <span>{{ ag.name || ag.entity_id }}</span>
            </button>
          </div>
        </div>
      </section>
    </div>

    <div class="section-label" style="margin-top: 6px">Secret Managers</div>
    <div
      v-if="
        app.defaultSecretVault?.summary.split_brained &&
        app.defaultSecretVault.default_secret_vault !== 'local_host' &&
        defaultVaultIsConnected
      "
      class="ae-card"
      style="
        display: flex;
        align-items: center;
        justify-content: space-between;
        gap: 12px;
        flex-wrap: wrap;
        padding: 10px 14px;
        border-color: rgba(245, 158, 11, 0.35);
        background: rgba(245, 158, 11, 0.06);
      "
    >
      <div style="font-size: 12.5px">
        <strong>{{ app.defaultSecretVault.summary.migratable_count }} secret(s)</strong>
        still stored locally or outside your default vault
        ({{ defaultVaultDisplayName(app.defaultSecretVault.default_secret_vault) }}).
      </div>
      <div style="display: flex; align-items: center; gap: 8px">
        <button
          type="button"
          class="ae-btn ae-btn--primary ae-btn--sm"
          :disabled="migratingToDefaultVault"
          @click="quickMigrateAllToDefaultVault"
        >
          {{
            migratingToDefaultVault
              ? 'Migrating…'
              : `Migrate All to ${defaultVaultDisplayName(app.defaultSecretVault.default_secret_vault)}`
          }}
        </button>
      </div>
    </div>
    <div class="groups-stack">
      <section
        class="ae-card group-card"
        :class="{ 'group-card--connected': Boolean(bwStatus?.connected) }"
        :style="{
          '--brand-accent': '#175DDC',
          '--brand-glow': 'rgba(23, 93, 220, 0.16)',
          '--brand-border': 'rgba(23, 93, 220, 0.42)',
        }"
      >
        <div class="group-head">
          <div class="group-identity">
            <div class="bw-logo" aria-hidden="true">
              <svg viewBox="0 0 24 24" width="18" height="18" fill="none">
                <path
                  d="M12 3L4.5 6.2v5.4c0 4.7 3.2 8.7 7.5 9.9 4.3-1.2 7.5-5.2 7.5-9.9V6.2L12 3Z"
                  stroke="currentColor"
                  stroke-width="1.8"
                  stroke-linejoin="round"
                />
                <path
                  d="M12 3.4v17.7"
                  stroke="currentColor"
                  stroke-width="1.6"
                  opacity="0.7"
                />
              </svg>
            </div>
            <div class="group-title-wrap">
              <div class="group-title-row">
                <h2 class="group-title">Bitwarden / Vaultwarden</h2>
                <span class="cli-chip mono">
                  {{ bwStatus?.mode === 'secrets_manager' ? 'bws://' : 'bw://' }}
                </span>
                <span class="cli-chip mono">{{ bwServerHost }}</span>
              </div>
              <div class="group-sub">
                <span
                  class="ae-beacon"
                  :class="{ 'ae-beacon--live': Boolean(bwStatus?.connected) }"
                  :style="{
                    background: bwStatus?.connected
                      ? 'var(--ae-emerald-fg)'
                      : bwStatus?.cli_status === 'locked'
                        ? 'var(--ae-amber-fg)'
                        : 'var(--ae-text-muted)',
                    width: '6px',
                    height: '6px',
                  }"
                />
                <span>{{ bwStateSummary }}</span>
              </div>
            </div>
          </div>

          <div class="group-actions">
            <button
              v-if="bwStatus?.connected && bwStatus.mode === 'secrets_manager'"
              type="button"
              class="ae-btn ae-btn--primary ae-btn--sm"
              :disabled="bwBusy"
              @click="openBitwardenModal('add')"
            >
              + Add Secret
            </button>
            <button
              type="button"
              class="ae-btn ae-btn--sm"
              :class="bwStatus?.connected && bwStatus.mode === 'secrets_manager' ? '' : 'ae-btn--primary'"
              :disabled="bwBusy"
              @click="openBitwardenModal('secrets')"
            >
              {{ bwStatus?.connected ? 'Manage' : bwStatus?.cli_status === 'locked' ? 'Unlock' : 'Set up' }}
            </button>
            <button
              v-if="bwStatus?.connected || bwStatus?.has_session || bwStatus?.has_bws_token || bwStatus?.has_api_key"
              type="button"
              class="ae-btn ae-btn--sm"
              :class="bwConfirmDisconnect ? 'ae-btn--danger' : 'ae-btn--ghost'"
              :disabled="bwBusy"
              @click="handleDisconnectBitwarden"
            >
              {{ bwConfirmDisconnect ? 'Confirm Lock?' : 'Lock' }}
            </button>
          </div>
        </div>
      </section>

      <!-- 1Password Card -->
      <section
        class="ae-card group-card"
        :class="{ 'group-card--connected': Boolean(opStatus?.connected) }"
        :style="{
          '--brand-accent': '#0572EC',
          '--brand-glow': 'rgba(5, 114, 236, 0.16)',
          '--brand-border': 'rgba(5, 114, 236, 0.42)',
        }"
      >
        <div class="group-head">
          <div class="group-identity">
            <div class="bw-logo" aria-hidden="true">
              <svg viewBox="0 0 24 24" width="18" height="18" fill="none">
                <circle cx="12" cy="12" r="8.5" stroke="currentColor" stroke-width="1.8" />
                <circle cx="12" cy="12" r="3.5" stroke="currentColor" stroke-width="1.6" />
                <path
                  d="M12 7.2v1.6M12 15.2v1.6"
                  stroke="currentColor"
                  stroke-width="1.8"
                  stroke-linecap="round"
                />
              </svg>
            </div>
            <div class="group-title-wrap">
              <div class="group-title-row">
                <h2 class="group-title">1Password</h2>
                <span class="cli-chip mono">op://</span>
                <span v-if="opStatus?.default_vault" class="cli-chip mono">
                  {{ opStatus.default_vault }}
                </span>
              </div>
              <div class="group-sub">
                <span
                  class="ae-beacon"
                  :class="{ 'ae-beacon--live': Boolean(opStatus?.connected) }"
                  :style="{
                    background: opStatus?.connected
                      ? 'var(--ae-emerald-fg)'
                      : 'var(--ae-text-muted)',
                    width: '6px',
                    height: '6px',
                  }"
                />
                <span>{{ opStateSummary }}</span>
              </div>
            </div>
          </div>

          <div class="group-actions">
            <button
              type="button"
              class="ae-btn ae-btn--sm"
              :class="opStatus?.connected ? '' : 'ae-btn--primary'"
              :disabled="opBusy"
              @click="openOnePasswordModal"
            >
              {{ opStatus?.connected ? 'Manage' : 'Set up' }}
            </button>
            <button
              v-if="opStatus?.connected || opStatus?.has_token"
              type="button"
              class="ae-btn ae-btn--sm"
              :class="opConfirmDisconnect ? 'ae-btn--danger' : 'ae-btn--ghost'"
              :disabled="opBusy"
              @click="handleDisconnectOnePassword"
            >
              {{ opConfirmDisconnect ? 'Confirm?' : 'Disconnect' }}
            </button>
          </div>
        </div>
      </section>

      <!-- HashiCorp Vault / OpenBao Card -->
      <section
        class="ae-card group-card"
        :class="{ 'group-card--connected': Boolean(hvStatus?.connected) }"
        :style="{
          '--brand-accent': '#D9A404',
          '--brand-glow': 'rgba(217, 164, 4, 0.16)',
          '--brand-border': 'rgba(217, 164, 4, 0.42)',
        }"
      >
        <div class="group-head">
          <div class="group-identity">
            <div class="bw-logo" aria-hidden="true">
              <svg viewBox="0 0 24 24" width="18" height="18" fill="none">
                <path
                  d="M4.2 5.5L12 20l7.8-14.5H4.2Z"
                  stroke="currentColor"
                  stroke-width="1.8"
                  stroke-linejoin="round"
                />
                <circle cx="12" cy="10.2" r="1.4" fill="currentColor" />
              </svg>
            </div>
            <div class="group-title-wrap">
              <div class="group-title-row">
                <h2 class="group-title">HashiCorp Vault / OpenBao</h2>
                <span class="cli-chip mono">vault://</span>
                <span class="cli-chip mono">{{ hvServerHost }}</span>
              </div>
              <div class="group-sub">
                <span
                  class="ae-beacon"
                  :class="{ 'ae-beacon--live': Boolean(hvStatus?.connected) }"
                  :style="{
                    background: hvStatus?.connected
                      ? 'var(--ae-emerald-fg)'
                      : hvStatus?.cli_fallback_ready
                        ? 'var(--ae-amber-fg)'
                        : 'var(--ae-text-muted)',
                    width: '6px',
                    height: '6px',
                  }"
                />
                <span>{{ hvStateSummary }}</span>
              </div>
            </div>
          </div>

          <div class="group-actions">
            <button
              type="button"
              class="ae-btn ae-btn--sm"
              :class="hvStatus?.connected ? '' : 'ae-btn--primary'"
              :disabled="hvBusy"
              @click="openHashiCorpModal"
            >
              {{ hvStatus?.connected ? 'Manage' : 'Set up' }}
            </button>
            <button
              v-if="hvStatus?.connected || hvStatus?.has_token"
              type="button"
              class="ae-btn ae-btn--sm"
              :class="hvConfirmDisconnect ? 'ae-btn--danger' : 'ae-btn--ghost'"
              :disabled="hvBusy"
              @click="handleDisconnectHashiCorpVault"
            >
              {{ hvConfirmDisconnect ? 'Confirm?' : 'Disconnect' }}
            </button>
          </div>
        </div>
      </section>
    </div>

    <section v-if="sessionSyncPolicy" class="ae-card session-sync-card">
      <div class="session-sync-card__head">
        <strong>Sign-in sync across devices</strong>
        <span class="muted">
          Off by default: each device signs in to agent CLIs on its own, because providers treat
          these sign-ins as personal to one device. Turn one on to carry it in your encrypted
          vault again. The receiving device must allow it too.
        </span>
      </div>
      <label v-for="p in SESSION_SYNC_PROVIDERS" :key="p.id" class="check-inline session-sync-card__row">
        <input
          type="checkbox"
          :checked="sessionSyncAllowed(p.id)"
          :disabled="sessionSyncSaving"
          @change="toggleSessionSync(p.id, ($event.target as HTMLInputElement).checked)"
        />
        <span>{{ p.label }}</span>
      </label>
      <div>
        <button
          type="button"
          class="ae-btn ae-btn--ghost ae-btn--sm"
          :disabled="sessionSyncSaving"
          @click="resetSessionSync"
        >
          Reset to per-device sign-in
        </button>
      </div>
    </section>

    <!-- 1Password Configuration & Vaults Modal -->
    <Teleport to="body">
      <Transition name="ae-modal">
        <div
          v-if="showOnePasswordModal"
          class="ae-scrim"
          @click.self="showOnePasswordModal = false"
        >
          <div class="ae-modal" style="max-width: 500px">
            <div class="ae-section-header">
              <div style="display: flex; align-items: center; gap: 8px">
                <h2 style="margin: 0; font-size: 15.5px; font-weight: 650">1Password</h2>
                <span v-if="opStatus?.connected" class="ae-pill ae-pill--emerald">Connected</span>
              </div>
              <button
                type="button"
                class="ae-icon-btn"
                aria-label="Close"
                @click="showOnePasswordModal = false"
              >
                <svg viewBox="0 0 16 16" width="14" height="14" fill="none">
                  <path
                    d="M4 4l8 8M12 4l-8 8"
                    stroke="currentColor"
                    stroke-width="1.5"
                    stroke-linecap="round"
                  />
                </svg>
              </button>
            </div>

            <div style="display: flex; flex-direction: column; gap: 12px">
              <template v-if="opStatus?.connected && !opEditSettings">
                <div class="bw-ready-bar">
                  <div>
                    <div style="font-size: 13px; font-weight: 600">{{ opStateSummary }}</div>
                    <div class="muted mono" style="font-size: 11.5px">
                      Default vault: {{ opStatus.default_vault }}
                    </div>
                  </div>
                  <button
                    type="button"
                    class="ae-btn ae-btn--ghost ae-btn--sm"
                    @click="opEditSettings = true"
                  >
                    Settings
                  </button>
                </div>

                <div v-if="opVaults.length > 0" style="display: flex; flex-direction: column; gap: 6px">
                  <div class="ae-label" style="margin: 0">Accessible Vaults</div>
                  <div class="bw-keys-list">
                    <div v-for="v in opVaults" :key="v.id" class="bw-key-row">
                      <span style="font-size: 12.5px; font-weight: 500">{{ v.name }}</span>
                      <span class="muted mono" style="font-size: 11px">{{ v.id }}</span>
                    </div>
                  </div>
                </div>
                <div v-else-if="opVaultsLoading" class="muted" style="font-size: 12px">
                  Loading vaults…
                </div>

                <div class="bw-test-box">
                  <div class="ae-label" style="margin-bottom: 6px">Test secret resolution</div>
                  <div style="display: flex; gap: 6px">
                    <input
                      v-model="opTestRef"
                      type="text"
                      class="ae-input mono"
                      placeholder="op://Private/ItemName/password (blank to verify vaults)"
                    />
                    <button
                      type="button"
                      class="ae-btn ae-btn--sm"
                      :disabled="opTesting"
                      @click="runOnePasswordTest"
                    >
                      {{ opTesting ? 'Testing…' : 'Test' }}
                    </button>
                  </div>
                  <div
                    v-if="opTestResult"
                    class="mono"
                    style="font-size: 11.5px; margin-top: 6px"
                    :style="{ color: opTestResult.ok ? 'var(--ae-emerald-fg)' : 'var(--ae-rose-fg)' }"
                  >
                    {{ opTestResult.text }}
                  </div>
                </div>

                <div style="display: flex; justify-content: space-between; align-items: center">
                  <button
                    type="button"
                    class="ae-btn ae-btn--sm"
                    :class="opConfirmDisconnect ? 'ae-btn--danger' : 'ae-btn--ghost'"
                    :disabled="opBusy"
                    @click="handleDisconnectOnePassword"
                  >
                    {{ opConfirmDisconnect ? 'Confirm Disconnect?' : 'Disconnect' }}
                  </button>
                  <button
                    type="button"
                    class="ae-btn ae-btn--primary ae-btn--sm"
                    @click="showOnePasswordModal = false"
                  >
                    Done
                  </button>
                </div>
              </template>

              <form
                v-else
                style="display: flex; flex-direction: column; gap: 12px"
                @submit.prevent="saveAndConnectOnePassword"
              >
                <div class="ae-segmented">
                  <button
                    type="button"
                    class="ae-segmented__btn"
                    :class="{ 'ae-segmented__btn--active': opForm.mode === 'connect' }"
                    @click="opForm.mode = 'connect'"
                  >
                    Connect Server
                  </button>
                  <button
                    type="button"
                    class="ae-segmented__btn"
                    :class="{ 'ae-segmented__btn--active': opForm.mode === 'service_account' }"
                    @click="opForm.mode = 'service_account'"
                  >
                    Service Account
                  </button>
                  <button
                    type="button"
                    class="ae-segmented__btn"
                    :class="{ 'ae-segmented__btn--active': opForm.mode === 'desktop_cli' }"
                    @click="opForm.mode = 'desktop_cli'"
                  >
                    Desktop CLI
                  </button>
                </div>

                <p class="muted" style="margin: 0; font-size: 12px; line-height: 1.45">
                  <template v-if="opForm.mode === 'connect'">
                    Talks directly to your self-hosted 1Password Connect Server over HTTP — no
                    <code class="mono">op</code> CLI binary required.
                  </template>
                  <template v-else-if="opForm.mode === 'service_account'">
                    Stores your <code class="mono">OP_SERVICE_ACCOUNT_TOKEN</code> strictly on this
                    host (<code class="mono">0600</code>) and invokes <code class="mono">op</code>
                    just-in-time.
                  </template>
                  <template v-else>
                    Uses your locally signed-in <code class="mono">op</code> CLI (with 1Password
                    desktop biometric unlock).
                  </template>
                </p>

                <div v-if="opForm.mode === 'connect'" class="ae-field">
                  <label class="ae-label">Connect Server URL</label>
                  <input
                    v-model="opForm.connect_host"
                    type="url"
                    class="ae-input mono"
                    placeholder="http://127.0.0.1:8080"
                    required
                  />
                </div>

                <div v-if="opForm.mode !== 'desktop_cli'" class="ae-field">
                  <label class="ae-label">
                    {{
                      opForm.mode === 'connect'
                        ? 'Connect Access Token'
                        : 'Service Account Token (ops_...)'
                    }}
                  </label>
                  <input
                    v-model="opForm.token"
                    type="password"
                    class="ae-input mono"
                    :placeholder="
                      opStatus?.has_token
                        ? 'Saved in host vault (leave blank to keep)'
                        : opForm.mode === 'connect'
                          ? 'eyJhbGciOi...'
                          : 'ops_eyJ...'
                    "
                    autocomplete="off"
                  />
                </div>

                <div class="ae-grid-2">
                  <div class="ae-field">
                    <label class="ae-label">Default Vault Name</label>
                    <input
                      v-model="opForm.default_vault"
                      type="text"
                      class="ae-input mono"
                      placeholder="Private"
                    />
                  </div>
                  <div v-if="opForm.mode === 'desktop_cli'" class="ae-field">
                    <label class="ae-label">Account Shorthand (optional)</label>
                    <input
                      v-model="opForm.account"
                      type="text"
                      class="ae-input mono"
                      placeholder="my.1password.com"
                    />
                  </div>
                </div>

                <label v-if="opForm.mode === 'connect'" class="check-inline" style="font-size: 12px">
                  <input v-model="opForm.tls_skip_verify" type="checkbox" />
                  <span>Allow self-signed TLS certificate</span>
                </label>

                <div style="display: flex; justify-content: flex-end; gap: 8px; padding-top: 4px">
                  <button
                    v-if="opStatus?.connected"
                    type="button"
                    class="ae-btn ae-btn--ghost ae-btn--sm"
                    @click="opEditSettings = false"
                  >
                    Back
                  </button>
                  <button
                    type="submit"
                    class="ae-btn ae-btn--primary ae-btn--sm"
                    :disabled="opBusy"
                  >
                    {{ opBusy ? 'Verifying…' : 'Verify & Connect' }}
                  </button>
                </div>
              </form>
            </div>
          </div>
        </div>
      </Transition>
    </Teleport>

    <!-- HashiCorp Vault / OpenBao Configuration & Secrets Modal -->
    <Teleport to="body">
      <Transition name="ae-modal">
        <div
          v-if="showHashiCorpModal"
          class="ae-scrim"
          @click.self="showHashiCorpModal = false"
        >
          <div class="ae-modal" style="max-width: 520px">
            <div class="ae-section-header">
              <div style="display: flex; align-items: center; gap: 8px">
                <h2 style="margin: 0; font-size: 15.5px; font-weight: 650">
                  HashiCorp Vault / OpenBao
                </h2>
                <span v-if="hvStatus?.connected" class="ae-pill ae-pill--emerald">Connected</span>
              </div>
              <button
                type="button"
                class="ae-icon-btn"
                aria-label="Close"
                @click="showHashiCorpModal = false"
              >
                <svg viewBox="0 0 16 16" width="14" height="14" fill="none">
                  <path
                    d="M4 4l8 8M12 4l-8 8"
                    stroke="currentColor"
                    stroke-width="1.5"
                    stroke-linecap="round"
                  />
                </svg>
              </button>
            </div>

            <div style="display: flex; flex-direction: column; gap: 12px">
              <template v-if="hvStatus?.connected && !hvEditSettings">
                <div class="bw-ready-bar">
                  <div>
                    <div style="font-size: 13px; font-weight: 600">{{ hvStateSummary }}</div>
                    <div class="muted mono" style="font-size: 11.5px">
                      Prefix: {{ hvStatus.kv_mount }}/{{ hvStatus.path_prefix || '' }}
                    </div>
                  </div>
                  <button
                    type="button"
                    class="ae-btn ae-btn--ghost ae-btn--sm"
                    @click="hvEditSettings = true"
                  >
                    Settings
                  </button>
                </div>

                <div style="display: flex; flex-direction: column; gap: 6px">
                  <div style="display: flex; justify-content: space-between; align-items: center">
                    <span class="ae-label" style="margin: 0">Secrets under prefix</span>
                    <button
                      type="button"
                      class="ae-btn ae-btn--ghost ae-btn--sm"
                      :disabled="hvSecretsLoading"
                      @click="loadHashiCorpSecrets"
                    >
                      {{ hvSecretsLoading ? 'Refreshing…' : 'Refresh' }}
                    </button>
                  </div>
                  <div v-if="hvSecrets.length === 0" class="muted" style="font-size: 12px">
                    No keys listed under this prefix yet.
                  </div>
                  <div v-else class="bw-keys-list">
                    <div v-for="sec in hvSecrets" :key="sec.path" class="bw-key-row">
                      <span class="mono" style="font-size: 12px">{{ sec.key }}</span>
                      <button
                        type="button"
                        class="ae-btn ae-btn--ghost ae-btn--sm"
                        @click="copyText(`hv-${sec.path}`, sec.ref)"
                      >
                        {{ copiedField === `hv-${sec.path}` ? 'Copied' : 'Copy ref' }}
                      </button>
                    </div>
                  </div>
                </div>

                <div class="bw-test-box">
                  <div class="ae-label" style="margin-bottom: 6px">Test secret resolution</div>
                  <div style="display: flex; gap: 6px">
                    <input
                      v-model="hvTestRef"
                      type="text"
                      class="ae-input mono"
                      placeholder="vault://secret/metrodeck/key#value (blank to verify token)"
                    />
                    <button
                      type="button"
                      class="ae-btn ae-btn--sm"
                      :disabled="hvTesting"
                      @click="runHashiCorpTest"
                    >
                      {{ hvTesting ? 'Testing…' : 'Test' }}
                    </button>
                  </div>
                  <div
                    v-if="hvTestResult"
                    class="mono"
                    style="font-size: 11.5px; margin-top: 6px"
                    :style="{ color: hvTestResult.ok ? 'var(--ae-emerald-fg)' : 'var(--ae-rose-fg)' }"
                  >
                    {{ hvTestResult.text }}
                  </div>
                </div>

                <div style="display: flex; justify-content: space-between; align-items: center">
                  <button
                    type="button"
                    class="ae-btn ae-btn--sm"
                    :class="hvConfirmDisconnect ? 'ae-btn--danger' : 'ae-btn--ghost'"
                    :disabled="hvBusy"
                    @click="handleDisconnectHashiCorpVault"
                  >
                    {{ hvConfirmDisconnect ? 'Confirm Disconnect?' : 'Disconnect' }}
                  </button>
                  <button
                    type="button"
                    class="ae-btn ae-btn--primary ae-btn--sm"
                    @click="showHashiCorpModal = false"
                  >
                    Done
                  </button>
                </div>
              </template>

              <form
                v-else
                style="display: flex; flex-direction: column; gap: 12px"
                @submit.prevent="saveAndConnectHashiCorpVault"
              >
                <p class="muted" style="margin: 0; font-size: 12px; line-height: 1.45">
                  Connects directly to HashiCorp Vault or OpenBao over HTTP — no CLI binary
                  required. Credentials stay strictly in this host's <code class="mono">0600</code>
                  vault.
                </p>

                <div class="ae-grid-2">
                  <div class="ae-field">
                    <label class="ae-label">Vault / OpenBao URL</label>
                    <input
                      v-model="hvForm.address"
                      type="url"
                      class="ae-input mono"
                      placeholder="https://vault.example.com:8200"
                      required
                    />
                  </div>
                  <div class="ae-field">
                    <label class="ae-label">Namespace (optional)</label>
                    <input
                      v-model="hvForm.namespace"
                      type="text"
                      class="ae-input mono"
                      placeholder="admin (HCP / Enterprise)"
                    />
                  </div>
                </div>

                <div class="ae-segmented">
                  <button
                    type="button"
                    class="ae-segmented__btn"
                    :class="{ 'ae-segmented__btn--active': hvForm.auth_method === 'token' }"
                    @click="hvForm.auth_method = 'token'"
                  >
                    Token Auth
                  </button>
                  <button
                    type="button"
                    class="ae-segmented__btn"
                    :class="{ 'ae-segmented__btn--active': hvForm.auth_method === 'approle' }"
                    @click="hvForm.auth_method = 'approle'"
                  >
                    AppRole
                  </button>
                </div>

                <div v-if="hvForm.auth_method === 'token'" class="ae-field">
                  <label class="ae-label">Vault Token</label>
                  <input
                    v-model="hvForm.token"
                    type="password"
                    class="ae-input mono"
                    :placeholder="
                      hvStatus?.has_token
                        ? 'Saved in host vault (leave blank to keep)'
                        : 'hvs.CAES...'
                    "
                    autocomplete="off"
                  />
                </div>

                <div v-else class="ae-grid-2">
                  <div class="ae-field">
                    <label class="ae-label">Role ID</label>
                    <input
                      v-model="hvForm.role_id"
                      type="text"
                      class="ae-input mono"
                      placeholder="approle role_id"
                      required
                    />
                  </div>
                  <div class="ae-field">
                    <label class="ae-label">Secret ID</label>
                    <input
                      v-model="hvForm.token"
                      type="password"
                      class="ae-input mono"
                      :placeholder="
                        hvStatus?.has_token
                          ? 'Saved in host vault (leave blank to keep)'
                          : 'approle secret_id'
                      "
                      autocomplete="off"
                    />
                  </div>
                </div>

                <div class="ae-grid-2">
                  <div class="ae-field">
                    <label class="ae-label">KV Mount</label>
                    <input
                      v-model="hvForm.kv_mount"
                      type="text"
                      class="ae-input mono"
                      placeholder="secret"
                    />
                  </div>
                  <div class="ae-field">
                    <label class="ae-label">Path Prefix</label>
                    <input
                      v-model="hvForm.path_prefix"
                      type="text"
                      class="ae-input mono"
                      placeholder="metrodeck"
                    />
                  </div>
                </div>

                <div style="display: flex; align-items: center; justify-content: space-between; gap: 10px; flex-wrap: wrap">
                  <div class="ae-segmented" style="max-width: 170px">
                    <button
                      type="button"
                      class="ae-segmented__btn"
                      :class="{ 'ae-segmented__btn--active': hvForm.kv_version === 2 }"
                      @click="hvForm.kv_version = 2"
                    >
                      KV v2
                    </button>
                    <button
                      type="button"
                      class="ae-segmented__btn"
                      :class="{ 'ae-segmented__btn--active': hvForm.kv_version === 1 }"
                      @click="hvForm.kv_version = 1"
                    >
                      KV v1
                    </button>
                  </div>
                  <label class="check-inline" style="font-size: 12px">
                    <input v-model="hvForm.tls_skip_verify" type="checkbox" />
                    <span>Allow self-signed TLS</span>
                  </label>
                </div>

                <div style="display: flex; justify-content: flex-end; gap: 8px; padding-top: 4px">
                  <button
                    v-if="hvStatus?.connected"
                    type="button"
                    class="ae-btn ae-btn--ghost ae-btn--sm"
                    @click="hvEditSettings = false"
                  >
                    Back
                  </button>
                  <button
                    type="submit"
                    class="ae-btn ae-btn--primary ae-btn--sm"
                    :disabled="hvBusy"
                  >
                    {{ hvBusy ? 'Verifying…' : 'Verify & Connect' }}
                  </button>
                </div>
              </form>
            </div>
          </div>
        </div>
      </Transition>
    </Teleport>

    <!-- Bitwarden / Vaultwarden Guided Onboarding Modal -->
    <Teleport to="body">
      <Transition name="ae-modal">
        <div
          v-if="showBitwardenModal"
          class="ae-scrim"
          @click.self="showBitwardenModal = false"
        >
          <div class="ae-modal" style="max-width: 480px">
            <div class="ae-section-header">
              <div style="display: flex; align-items: center; gap: 8px">
                <h2 style="margin: 0; font-size: 15.5px; font-weight: 650">Bitwarden</h2>
                <span
                  v-if="bwStatus?.connected"
                  class="ae-pill ae-pill--emerald"
                >
                  Connected
                </span>
              </div>
              <button
                type="button"
                class="ae-icon-btn"
                aria-label="Close"
                @click="showBitwardenModal = false"
              >
                <svg viewBox="0 0 16 16" width="14" height="14" fill="none">
                  <path d="M4 4l8 8M12 4l-8 8" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" />
                </svg>
              </button>
            </div>

            <div style="display: flex; flex-direction: column; gap: 12px">
              <!-- State A: Already Connected — Manage Secrets / Add Secret / Test -->
              <template v-if="bwStatus?.connected && !bwEditSettings">
                <div class="bw-ready-bar">
                  <div>
                    <div style="font-size: 13px; font-weight: 600">{{ bwStateSummary }}</div>
                    <div class="muted mono" style="font-size: 11.5px">{{ bwServerHost }}</div>
                  </div>
                  <div style="display: flex; gap: 6px">
                    <button
                      type="button"
                      class="ae-btn ae-btn--ghost ae-btn--sm"
                      :disabled="bwAccessChecking"
                      @click="verifyBitwardenAccess"
                    >
                      {{ bwAccessChecking ? 'Checking…' : 'Verify access' }}
                    </button>
                    <button
                      type="button"
                      class="ae-btn ae-btn--ghost ae-btn--sm"
                      @click="bwEditSettings = true"
                    >
                      Connection
                    </button>
                  </div>
                </div>

                <div v-if="bwStatus.detail" class="err-inline">{{ bwStatus.detail }}</div>
                <div v-if="bwAccessCheck" :class="bwAccessCheck.ok ? 'muted' : 'err-inline'" style="font-size: 11.5px">
                  <div>{{ bwAccessCheck.message }}</div>
                  <ul v-if="bwAccessFailures.length" style="margin: 4px 0 0; padding-left: 16px">
                    <li v-for="item in bwAccessFailures" :key="item.kind + item.id">
                      <strong>{{ item.name }}</strong>
                      <span v-if="item.reference" class="mono"> · {{ item.reference }}</span>
                      <div v-if="item.hint">{{ item.hint }}</div>
                    </li>
                  </ul>
                </div>

                <!-- Secrets Manager Tabs: Secrets List vs + Add Secret -->
                <div v-if="bwStatus.mode === 'secrets_manager'" class="ae-segmented">
                  <button
                    type="button"
                    class="ae-segmented__btn"
                    :class="{ 'ae-segmented__btn--active': bwConnectedTab === 'secrets' }"
                    @click="bwConnectedTab = 'secrets'"
                  >
                    Secrets ({{ bwsSecretsList.length }})
                  </button>
                  <button
                    type="button"
                    class="ae-segmented__btn"
                    :class="{ 'ae-segmented__btn--active': bwConnectedTab === 'add' }"
                    @click="bwConnectedTab = 'add'"
                  >
                    + Add Secret
                  </button>
                </div>

                <!-- Tab 1: Add Secret (SSH Key, API Key, Key/Value, Note) -->
                <form
                  v-if="bwStatus.mode === 'secrets_manager' && bwConnectedTab === 'add'"
                  style="display: flex; flex-direction: column; gap: 10px"
                  @submit.prevent="submitNewBwsSecret"
                >
                  <div class="bw-inline-toggle">
                    <button
                      type="button"
                      class="bw-chip"
                      :class="{ 'bw-chip--on': bwsAddForm.kind === 'ssh_key' }"
                      @click="bwsAddForm.kind = 'ssh_key'"
                    >
                      SSH Key
                    </button>
                    <button
                      type="button"
                      class="bw-chip"
                      :class="{ 'bw-chip--on': bwsAddForm.kind === 'api_token' }"
                      @click="bwsAddForm.kind = 'api_token'"
                    >
                      API Key
                    </button>
                    <button
                      type="button"
                      class="bw-chip"
                      :class="{ 'bw-chip--on': bwsAddForm.kind === 'env_var' }"
                      @click="bwsAddForm.kind = 'env_var'"
                    >
                      Key / Value
                    </button>
                    <button
                      type="button"
                      class="bw-chip"
                      :class="{ 'bw-chip--on': bwsAddForm.kind === 'generic' }"
                      @click="bwsAddForm.kind = 'generic'"
                    >
                      Note / Other
                    </button>
                  </div>

                  <div class="ae-grid-2">
                    <div class="ae-field">
                      <label class="ae-label">Key Name</label>
                      <input
                        v-model="bwsAddForm.key"
                        type="text"
                        class="ae-input mono"
                        :placeholder="
                          bwsAddForm.kind === 'ssh_key'
                            ? 'PROD_VM_SSH_KEY'
                            : bwsAddForm.kind === 'api_token'
                              ? 'ANTHROPIC_API_KEY'
                              : bwsAddForm.kind === 'env_var'
                                ? 'DATABASE_URL'
                                : 'MY_SECRET'
                        "
                        required
                      />
                    </div>
                    <div class="ae-field">
                      <label class="ae-label">Bitwarden Project</label>
                      <select
                        v-if="bwsProjectsList.length > 0"
                        v-model="bwsAddForm.bws_project_id"
                        class="ae-select"
                        required
                      >
                        <option v-for="bp in bwsProjectsList" :key="bp.id" :value="bp.id">
                          {{ bp.name }}{{ bp.write ? '' : ' (read-only)' }}
                        </option>
                      </select>
                      <input
                        v-else
                        v-model="bwsAddForm.bws_project_id"
                        type="text"
                        class="ae-input mono"
                        placeholder="Bitwarden Project UUID"
                        required
                      />
                    </div>
                  </div>

                  <div class="ae-field">
                    <div style="display: flex; justify-content: space-between; align-items: center">
                      <label class="ae-label">
                        {{ bwsAddForm.kind === 'ssh_key' ? 'Private Key (PEM / OpenSSH)' : 'Value' }}
                      </label>
                      <button
                        v-if="bwsAddForm.kind !== 'ssh_key' && bwsAddForm.kind !== 'generic'"
                        type="button"
                        class="bw-link-btn"
                        style="font-size: 11px"
                        @click="bwsRevealValue = !bwsRevealValue"
                      >
                        {{ bwsRevealValue ? 'Hide' : 'Show' }}
                      </button>
                    </div>
                    <textarea
                      v-if="bwsAddForm.kind === 'ssh_key' || bwsAddForm.kind === 'generic'"
                      v-model="bwsAddForm.value"
                      class="ae-textarea mono"
                      rows="4"
                      :placeholder="
                        bwsAddForm.kind === 'ssh_key'
                          ? '-----BEGIN OPENSSH PRIVATE KEY-----\n...'
                          : 'Secret value or multiline text'
                      "
                      required
                    />
                    <input
                      v-else
                      v-model="bwsAddForm.value"
                      :type="bwsRevealValue ? 'text' : 'password'"
                      class="ae-input mono"
                      placeholder="Paste secret value"
                      required
                    />
                  </div>

                  <div class="ae-grid-2">
                    <div class="ae-field">
                      <label class="ae-label">Note (optional)</label>
                      <input
                        v-model="bwsAddForm.note"
                        type="text"
                        class="ae-input"
                        :placeholder="bwsAddForm.kind === 'ssh_key' ? 'e.g. root@10.0.0.5' : 'Optional description'"
                      />
                    </div>
                    <div class="ae-field">
                      <label class="ae-label">Link to MetroDeck</label>
                      <select v-model="bwsAddForm.bind_ae_project" class="ae-select">
                        <option value="__none__">Bitwarden only</option>
                        <option value="__global__">All Projects (Global)</option>
                        <option v-for="proj in app.projects" :key="proj.id" :value="proj.id">
                          {{ proj.name }}
                        </option>
                      </select>
                    </div>
                  </div>

                  <div v-if="bwsAddError" class="err-inline">{{ bwsAddError }}</div>

                  <div style="display: flex; justify-content: flex-end; gap: 8px">
                    <button
                      type="button"
                      class="ae-btn ae-btn--sm"
                      @click="bwConnectedTab = 'secrets'"
                    >
                      Cancel
                    </button>
                    <button
                      type="submit"
                      class="ae-btn ae-btn--primary ae-btn--sm"
                      :disabled="bwsAddBusy || !bwsAddForm.key.trim() || !bwsAddForm.value"
                    >
                      {{ bwsAddBusy ? 'Encrypting & Saving…' : 'Save to Bitwarden' }}
                    </button>
                  </div>
                </form>

                <!-- Tab 2: Secrets List + Live Test -->
                <template v-else>
                  <div
                    v-if="bwStatus.mode === 'secrets_manager'"
                    class="bw-keys-box"
                  >
                    <div style="display: flex; justify-content: space-between; align-items: center; gap: 8px; margin-bottom: 6px">
                      <input
                        v-if="bwsSecretsList.length > 3"
                        v-model="bwsSearch"
                        type="text"
                        class="ae-input"
                        style="height: 28px; font-size: 12px"
                        placeholder="Filter secrets…"
                      />
                      <span v-else class="muted" style="font-size: 11.5px">
                        Bitwarden secrets ({{ bwsSecretsList.length }})
                      </span>
                      <div style="display: flex; align-items: center; gap: 10px; flex-shrink: 0">
                        <button
                          v-if="unlinkedBwsCount > 0"
                          type="button"
                          class="bw-link-btn"
                          title="Register all Bitwarden secrets as secret-free pointers in MetroDeck"
                          @click="linkAllBwsSecrets"
                        >
                          Link all ({{ unlinkedBwsCount }})
                        </button>
                        <button
                          type="button"
                          class="bw-link-btn"
                          :disabled="bwsLoadingList"
                          @click="loadBwsSecretsPreview"
                        >
                          {{ bwsLoadingList ? 'Loading…' : 'Refresh' }}
                        </button>
                      </div>
                    </div>
                    <div v-if="filteredBwsSecrets.length === 0 && !bwsLoadingList" class="muted" style="font-size: 12px; padding: 6px 0">
                      No secrets yet — click <strong>+ Add Secret</strong> to add an SSH key, API key, or value.
                    </div>
                    <div v-else class="bw-keys-list">
                      <div v-for="sec in filteredBwsSecrets" :key="sec.id" class="bw-key-row">
                        <span class="mono" style="font-size: 12px; overflow: hidden; text-overflow: ellipsis; white-space: nowrap">
                          {{ sec.key }}
                        </span>
                        <div style="display: flex; align-items: center; gap: 4px; flex-shrink: 0">
                          <span
                            v-if="isBwsSecretLinkedToSystem(sec)"
                            class="ae-pill ae-pill--emerald"
                            style="font-size: 10px; padding: 1px 6px"
                          >
                            Linked ✓
                          </span>
                          <button
                            v-else
                            type="button"
                            class="ae-btn ae-btn--ghost ae-btn--sm"
                            title="Make available in Machines SSH, Projects & Agents"
                            @click="linkOneBwsSecret(sec)"
                          >
                            Link
                          </button>
                          <button
                            type="button"
                            class="ae-btn ae-btn--ghost ae-btn--sm"
                            @click="copyText(`bws-${sec.id}`, sec.ref_by_key)"
                          >
                            {{ copiedField === `bws-${sec.id}` ? 'Copied ✓' : 'Copy' }}
                          </button>
                          <button
                            type="button"
                            class="ae-btn ae-btn--sm"
                            :class="bwsConfirmDeleteId === sec.id ? 'ae-btn--danger' : 'ae-btn--ghost'"
                            @click="handleDeleteBwsSecret(sec.id)"
                          >
                            {{ bwsConfirmDeleteId === sec.id ? 'Confirm?' : '×' }}
                          </button>
                        </div>
                      </div>
                    </div>
                  </div>

                  <div class="bw-test-box">
                    <button
                      type="button"
                      class="bw-link-btn"
                      style="display: inline-flex; align-items: center; gap: 5px; font-size: 11.5px"
                      @click="bwShowTest = !bwShowTest"
                    >
                      <span>{{ bwShowTest ? '▾' : '▸' }}</span>
                      <span>Test secret resolution</span>
                    </button>
                    <div v-if="bwShowTest" style="margin-top: 8px">
                      <div style="display: flex; gap: 6px">
                        <input
                          v-model="bwTestRef"
                          type="text"
                          class="ae-input mono"
                          :placeholder="bwStatus.mode === 'secrets_manager' ? 'bws://PROD_VM_SSH_KEY' : 'bw://MyItem#password'"
                        />
                        <button
                          type="button"
                          class="ae-btn ae-btn--sm"
                          :disabled="bwTesting || !bwTestRef.trim()"
                          @click="runBitwardenRefTest"
                        >
                          {{ bwTesting ? 'Testing…' : 'Test' }}
                        </button>
                      </div>
                      <div
                        v-if="bwTestResult"
                        class="mono"
                        style="font-size: 11.5px; margin-top: 6px"
                        :style="{ color: bwTestResult.ok ? 'var(--ae-emerald-fg)' : 'var(--ae-rose-fg)' }"
                      >
                        {{ bwTestResult.text }}
                      </div>
                    </div>
                  </div>

                  <div style="display: flex; justify-content: space-between; align-items: center">
                    <button
                      type="button"
                      class="ae-btn ae-btn--sm"
                      :class="bwConfirmDisconnect ? 'ae-btn--danger' : 'ae-btn--ghost'"
                      :disabled="bwBusy"
                      @click="handleDisconnectBitwarden"
                    >
                      {{ bwConfirmDisconnect ? 'Confirm Lock?' : 'Lock Vault' }}
                    </button>
                    <button
                      type="button"
                      class="ae-btn ae-btn--primary ae-btn--sm"
                      @click="showBitwardenModal = false"
                    >
                      Done
                    </button>
                  </div>
                </template>
              </template>

              <!-- State B: Setup / Sign In / Unlock -->
              <form v-else style="display: flex; flex-direction: column; gap: 12px" @submit.prevent="saveAndConnectBitwarden">
                <div v-if="!isAndroid && !bwStatus?.native_sdk" class="ae-segmented">
                  <button
                    type="button"
                    class="ae-segmented__btn"
                    :class="{ 'ae-segmented__btn--active': bwForm.mode === 'secrets_manager' }"
                    @click="bwForm.mode = 'secrets_manager'"
                  >
                    Secrets Manager
                  </button>
                  <button
                    type="button"
                    class="ae-segmented__btn"
                    :class="{ 'ae-segmented__btn--active': bwForm.mode === 'vault' }"
                    @click="bwForm.mode = 'vault'"
                  >
                    Personal / Vaultwarden
                  </button>
                </div>

                <!-- Mode 1: Personal Vault / Vaultwarden -->
                <template v-if="bwForm.mode === 'vault'">
                  <!-- Step 1: 1-Click CLI Install if missing -->
                  <div v-if="bwStatus && !bwStatus.bw_installed" class="bw-step-card">
                    <div class="bw-step-title">Step 1 of 2 · Install Bitwarden CLI</div>
                    <p class="muted" style="font-size: 12px; margin: 4px 0 10px">
                      MetroDeck installs <span class="mono">@bitwarden/cli</span> locally inside its isolated folder — no terminal needed.
                    </p>
                    <button
                      type="button"
                      class="ae-btn ae-btn--primary ae-btn--sm"
                      :disabled="bwInstalling"
                      @click="handleInstallBitwardenCli"
                    >
                      {{ bwInstalling ? 'Installing CLI… (takes ~15s)' : 'Install Bitwarden CLI' }}
                    </button>
                  </div>

                  <!-- Step 2a: Already logged in, just Locked (1 field!) -->
                  <template v-else-if="bwStatus?.cli_status === 'locked' && !bwEditSettings">
                    <div class="muted" style="font-size: 12px">
                      Signed in as <strong>{{ bwStatus.email || bwServerHost }}</strong>. Enter your master password to unlock.
                    </div>
                    <div class="ae-field">
                      <label class="ae-label">Master Password</label>
                      <input
                        v-model="bwForm.master_password"
                        type="password"
                        class="ae-input"
                        placeholder="Never saved to disk"
                        required
                      />
                    </div>
                    <button
                      type="button"
                      class="bw-link-btn"
                      @click="bwEditSettings = true"
                    >
                      Change account or server
                    </button>
                  </template>

                  <!-- Step 2b: Clean Sign-In -->
                  <template v-else>
                    <div class="bw-inline-toggle">
                      <button
                        type="button"
                        class="bw-chip"
                        :class="{ 'bw-chip--on': !bwSelfHosted }"
                        @click="bwSelfHosted = false"
                      >
                        Bitwarden Cloud
                      </button>
                      <button
                        type="button"
                        class="bw-chip"
                        :class="{ 'bw-chip--on': bwSelfHosted }"
                        @click="bwSelfHosted = true"
                      >
                        Self-hosted / Vaultwarden
                      </button>
                    </div>

                    <div v-if="bwSelfHosted" class="ae-field">
                      <label class="ae-label">Vaultwarden URL</label>
                      <input
                        v-model="bwForm.server_url"
                        type="url"
                        class="ae-input mono"
                        placeholder="https://vault.yourdomain.com"
                        required
                      />
                    </div>

                    <div class="bw-inline-toggle">
                      <button
                        type="button"
                        class="bw-chip"
                        :class="{ 'bw-chip--on': bwAuthMethod === 'email' }"
                        @click="bwAuthMethod = 'email'"
                      >
                        Email &amp; Password
                      </button>
                      <button
                        type="button"
                        class="bw-chip"
                        :class="{ 'bw-chip--on': bwAuthMethod === 'apikey' }"
                        @click="bwAuthMethod = 'apikey'"
                      >
                        API Key (2FA)
                      </button>
                      <button
                        type="button"
                        class="bw-chip"
                        :class="{ 'bw-chip--on': bwAuthMethod === 'session' }"
                        @click="bwAuthMethod = 'session'"
                      >
                        Session Key
                      </button>
                    </div>

                    <template v-if="bwAuthMethod === 'email'">
                      <div class="ae-field">
                        <label class="ae-label">Email</label>
                        <input
                          v-model="bwForm.email"
                          type="email"
                          class="ae-input"
                          placeholder="you@example.com"
                          required
                        />
                      </div>
                      <div class="ae-grid-2">
                        <div class="ae-field">
                          <label class="ae-label">Master Password</label>
                          <input
                            v-model="bwForm.master_password"
                            type="password"
                            class="ae-input"
                            placeholder="Never saved"
                            required
                          />
                        </div>
                        <div class="ae-field">
                          <label class="ae-label">2FA Code (if enabled)</label>
                          <input
                            v-model="bwForm.totp_code"
                            type="text"
                            inputmode="numeric"
                            class="ae-input mono"
                            placeholder="Optional 6-digit"
                          />
                        </div>
                      </div>
                    </template>

                    <template v-else-if="bwAuthMethod === 'apikey'">
                      <div class="bw-guide-line">
                        In Bitwarden Web Vault: <strong>Settings → Security → Keys → View API Key</strong>
                      </div>
                      <div class="ae-grid-2">
                        <div class="ae-field">
                          <label class="ae-label">Client ID</label>
                          <input
                            v-model="bwForm.client_id"
                            type="text"
                            class="ae-input mono"
                            :placeholder="bwStatus?.has_api_key ? 'Saved' : 'user.xxxx'"
                          />
                        </div>
                        <div class="ae-field">
                          <label class="ae-label">Client Secret</label>
                          <input
                            v-model="bwForm.client_secret"
                            type="password"
                            class="ae-input mono"
                            :placeholder="bwStatus?.has_api_key ? 'Saved' : '••••••••'"
                          />
                        </div>
                      </div>
                      <div class="ae-field">
                        <label class="ae-label">Master Password (to unlock)</label>
                        <input
                          v-model="bwForm.master_password"
                          type="password"
                          class="ae-input"
                          placeholder="Never saved to disk"
                        />
                      </div>
                    </template>

                    <template v-else>
                      <div class="bw-guide-line">
                        Run <span class="mono">bw unlock --raw</span> and paste the session token below.
                      </div>
                      <div class="ae-field">
                        <label class="ae-label">BW_SESSION</label>
                        <input
                          v-model="bwForm.session_key"
                          type="password"
                          class="ae-input mono"
                          placeholder="Paste session key"
                          required
                        />
                      </div>
                    </template>
                  </template>
                </template>

                <!-- Mode 2: Bitwarden Secrets Manager (bws) — Clean 1-Field Flow -->
                <template v-else>
                  <div class="ae-field">
                    <div style="display: flex; align-items: center; justify-content: space-between; gap: 8px">
                      <label class="ae-label" style="margin: 0">Machine Account Access Token</label>
                      <button
                        type="button"
                        class="bw-link-btn"
                        style="font-size: 11px"
                        @click="bwShowGuide = !bwShowGuide"
                      >
                        {{ bwShowGuide ? 'Hide steps' : 'How to get a token' }}
                      </button>
                    </div>
                    <input
                      v-model="bwForm.bws_access_token"
                      type="password"
                      class="ae-input mono"
                      :placeholder="bwStatus?.has_bws_token ? 'Saved (paste new token to rotate)' : '0.xxxx.xxxx:xxxx'"
                      :required="!bwStatus?.has_bws_token"
                    />
                  </div>
                  <ol v-if="bwShowGuide" class="bw-steps-ol">
                    <li>Open Bitwarden → switch to <strong>Secrets Manager</strong>.</li>
                    <li>Create a <strong>Machine Account</strong> and grant access to your project(s).</li>
                    <li>Go to <strong>Access Tokens → Create</strong> and paste it above.</li>
                  </ol>
                  <div class="muted" style="font-size: 11.5px">
                    <template v-if="isAndroid || bwStatus?.native_sdk">
                      Decrypts directly on this device over HTTPS. Token stays strictly private on this device.
                    </template>
                    <template v-else>
                      Connect once on your control plane — remote Machines automatically use rotating leases instead of this token.
                    </template>
                  </div>
                  <label style="display: inline-flex; align-items: center; gap: 6px; font-size: 12px" class="muted">
                    <input v-model="bwSelfHosted" type="checkbox" />
                    Self-hosted Bitwarden / Vaultwarden server
                  </label>
                  <div v-if="bwSelfHosted" class="ae-field">
                    <input
                      v-model="bwForm.server_url"
                      type="url"
                      class="ae-input mono"
                      placeholder="https://vault.yourdomain.com"
                    />
                  </div>
                </template>

                <div v-if="bwError" class="err-inline">{{ bwError }}</div>

                <div style="display: flex; justify-content: flex-end; gap: 8px">
                  <button
                    type="button"
                    class="ae-btn ae-btn--sm"
                    @click="showBitwardenModal = false"
                  >
                    Cancel
                  </button>
                  <button
                    v-if="bwForm.mode === 'secrets_manager' || bwStatus?.bw_installed"
                    type="submit"
                    class="ae-btn ae-btn--primary ae-btn--sm"
                    :disabled="bwBusy"
                  >
                    {{
                      bwBusy
                        ? 'Connecting…'
                        : bwForm.mode === 'secrets_manager'
                          ? 'Connect'
                          : bwForm.master_password
                            ? 'Sign In & Unlock'
                            : 'Save'
                    }}
                  </button>
                </div>
              </form>
            </div>
          </div>
        </div>
      </Transition>
    </Teleport>

    <!-- Interactive Login Modal -->
    <Teleport to="body">
      <Transition name="ae-modal">
        <div
          v-if="activeLoginIntegration"
          class="ae-scrim"
          @click.self="loginModalId = null"
        >
          <div class="ae-modal login-modal">
            <div class="ae-section-header">
              <div style="display: flex; align-items: center; gap: 10px">
                <AeProviderLogo
                  :provider="formatKind(activeLoginIntegration.provider)"
                  :name="activeLoginGroupTitle"
                  size="sm"
                />
                <h2 style="margin: 0; font-size: 15.5px; font-weight: 650">
                  {{ activeLoginGroupTitle }}
                </h2>
                <span
                  v-if="activeLoginSession"
                  class="ae-pill"
                  :class="
                    activeLoginSession.status === 'succeeded'
                      ? 'ae-pill--emerald'
                      : activeLoginSession.status === 'failed'
                        ? 'ae-pill--rose'
                        : 'ae-pill--indigo'
                  "
                >
                  {{
                    activeLoginSession.status === 'awaiting_user'
                      ? 'Waiting for browser sign-in…'
                      : activeLoginSession.status
                  }}
                </span>
              </div>
              <button
                type="button"
                class="ae-icon-btn"
                aria-label="Close"
                @click="loginModalId = null"
              >
                <svg viewBox="0 0 16 16" width="14" height="14" fill="none">
                  <path d="M4 4l8 8M12 4l-8 8" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" />
                </svg>
              </button>
            </div>

            <template v-if="activeLoginSession?.status === 'succeeded'">
              <div class="login-success-box">
                <span class="login-success-icon" aria-hidden="true">✓</span>
                <div class="login-success-copy">
                  <div class="login-success-title">Succeeded</div>
                  <div class="muted" style="font-size: 12px">
                    {{
                      activeLoginIntegration.account_label
                        ? `Connected as ${activeLoginIntegration.account_label}`
                        : `${activeLoginIntegration.name} is connected and ready.`
                    }}
                  </div>
                </div>
              </div>

              <div class="modal-foot modal-foot--end">
                <button
                  type="button"
                  class="ae-btn ae-btn--primary ae-btn--sm"
                  @click="loginModalId = null"
                >
                  Close
                </button>
              </div>
            </template>

            <template v-else>
              <div
                v-if="
                  formatKind(activeLoginIntegration.provider) === 'anthropic' ||
                  formatKind(activeLoginIntegration.provider) === 'openai' ||
                  formatKind(activeLoginIntegration.provider) === 'github' ||
                  formatKind(activeLoginIntegration.provider) === 'gitlab'
                "
                class="mode-row"
              >
                <select
                  v-if="formatKind(activeLoginIntegration.provider) === 'anthropic'"
                  v-model="loginMode"
                  class="ae-select"
                  @change="restartActiveLogin"
                >
                  <option value="claudeai">Claude.ai</option>
                  <option value="console">Anthropic Console</option>
                  <option value="sso">SSO</option>
                </select>
                <select
                  v-else-if="formatKind(activeLoginIntegration.provider) === 'openai'"
                  v-model="loginMode"
                  class="ae-select"
                  @change="restartActiveLogin"
                >
                  <option value="device_auth">Device Code</option>
                  <option value="browser">Browser OAuth</option>
                </select>
                <select
                  v-else-if="formatKind(activeLoginIntegration.provider) === 'github'"
                  v-model="loginMode"
                  class="ae-select"
                  @change="restartActiveLogin"
                >
                  <option value="https">HTTPS (gh web OAuth)</option>
                  <option value="ssh">SSH (gh web OAuth)</option>
                </select>
                <select
                  v-else
                  v-model="loginMode"
                  class="ae-select"
                  @change="restartActiveLogin"
                >
                  <option value="web">Browser OAuth (glab)</option>
                  <option value="device_auth">Device Code (glab)</option>
                </select>
                <input
                  v-if="
                    formatKind(activeLoginIntegration.provider) === 'github' ||
                    formatKind(activeLoginIntegration.provider) === 'gitlab'
                  "
                  v-model="loginHostname"
                  type="text"
                  class="ae-input mono"
                  style="max-width: 190px"
                  :placeholder="
                    formatKind(activeLoginIntegration.provider) === 'github'
                      ? 'github.com'
                      : 'gitlab.com'
                  "
                />
                <button
                  type="button"
                  class="ae-btn ae-btn--sm"
                  :disabled="busyKey === activeLoginIntegration.id"
                  @click="restartActiveLogin"
                >
                  Restart
                </button>
              </div>

              <div v-if="loginStartError" class="err-box">{{ loginStartError }}</div>

              <div v-if="activeLoginSession?.user_code" class="oauth-box">
                <div class="device-row">
                  <span class="device-code mono">{{ activeLoginSession.user_code }}</span>
                  <button
                    type="button"
                    class="ae-btn ae-btn--sm"
                    @click="copyText('code', activeLoginSession.user_code!)"
                  >
                    {{ copiedField === 'code' ? 'Copied' : 'Copy Code' }}
                  </button>
                </div>
                <button
                  v-if="activeLoginSession.auth_url"
                  type="button"
                  class="ae-btn ae-btn--primary"
                  style="width: 100%; justify-content: center"
                  @click="copyCodeAndOpenBrowser"
                >
                  Copy Code &amp; Open Browser ↗
                </button>
              </div>

              <div v-if="activeLoginSession?.auth_url && !activeLoginSession?.user_code" class="oauth-box">
                <div class="oauth-actions">
                  <button
                    type="button"
                    class="ae-btn ae-btn--primary"
                    @click="openActiveLoginBrowser"
                  >
                    {{ isAndroid ? 'Open in Phone Browser ↗' : 'Open Browser Login ↗' }}
                  </button>
                  <button
                    type="button"
                    class="ae-btn"
                    @click="copyText('auth_url', activeLoginSession.auth_url!)"
                  >
                    {{ copiedField === 'auth_url' ? 'Copied' : 'Copy Link' }}
                  </button>
                </div>
                <a
                  v-if="safeHttpUrl(activeLoginSession.auth_url)"
                  :href="safeHttpUrl(activeLoginSession.auth_url) ?? undefined"
                  target="_blank"
                  rel="noopener noreferrer"
                  class="mono oauth-link"
                  @click.prevent="openActiveLoginBrowser"
                >
                  {{ activeLoginSession.auth_url }}
                </a>
              </div>

              <div
                v-else-if="
                  !activeLoginSession?.user_code &&
                  activeLoginSession &&
                  ['starting', 'awaiting_user'].includes(activeLoginSession.status)
                "
                class="waiting-box muted"
              >
                Opening browser…
              </div>

              <form
                v-if="
                  activeLoginSession &&
                  ['starting', 'awaiting_user'].includes(activeLoginSession.status)
                "
                class="stdin-row"
                @submit.prevent="submitLoginInput"
              >
                <input
                  v-model="loginInputText"
                  type="text"
                  class="ae-input mono"
                  placeholder="Paste code or localhost callback URL…"
                />
                <button type="submit" class="ae-btn ae-btn--primary ae-btn--sm">Submit</button>
              </form>

              <div v-if="activeLoginSession?.output_lines?.length" class="logs-toggle-wrap">
                <button
                  type="button"
                  class="ae-btn ae-btn--ghost ae-btn--sm"
                  @click="showLogs = !showLogs"
                >
                  {{ showLogs ? 'Hide output' : 'Show output' }}
                </button>
                <div v-if="showLogs" class="ae-terminal login-terminal">
                  <div v-for="(line, idx) in activeLoginSession.output_lines" :key="idx">
                    {{ line }}
                  </div>
                </div>
              </div>

              <div class="modal-foot">
                <button
                  type="button"
                  class="ae-btn ae-btn--ghost ae-btn--sm"
                  @click="switchLoginToApiKey"
                >
                  Use API Key
                </button>
                <div style="display: flex; gap: 8px">
                  <button
                    v-if="
                      activeLoginSession &&
                      ['starting', 'awaiting_user'].includes(activeLoginSession.status)
                    "
                    type="button"
                    class="ae-btn ae-btn--danger ae-btn--sm"
                    @click="cancelActiveLogin"
                  >
                    Cancel
                  </button>
                  <button
                    v-else
                    type="button"
                    class="ae-btn ae-btn--primary ae-btn--sm"
                    @click="loginModalId = null"
                  >
                    Close
                  </button>
                </div>
              </div>
            </template>
          </div>
        </div>
      </Transition>
    </Teleport>

    <!-- API Key Modal -->
    <Teleport to="body">
      <Transition name="ae-modal">
        <div
          v-if="apiKeyTargetGroup"
          class="ae-scrim"
          @click.self="apiKeyTargetGroup = null"
        >
          <form class="ae-modal" @submit.prevent="submitApiKey">
            <div class="ae-section-header">
              <div style="display: flex; align-items: center; gap: 10px">
                <AeProviderLogo
                  :provider="apiKeyTargetGroup.key"
                  :name="apiKeyTargetGroup.title"
                  size="sm"
                />
                <h2 style="margin: 0; font-size: 15.5px; font-weight: 650">
                  {{ apiKeyTargetGroup.title }} —
                  {{ apiKeyTargetGroup.category === 'git' ? 'Personal Access Token' : 'API Key' }}
                </h2>
              </div>
              <button
                type="button"
                class="ae-icon-btn"
                aria-label="Close"
                @click="apiKeyTargetGroup = null"
              >
                <svg viewBox="0 0 16 16" width="14" height="14" fill="none">
                  <path d="M4 4l8 8M12 4l-8 8" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" />
                </svg>
              </button>
            </div>

            <div style="display: flex; flex-direction: column; gap: 12px">
              <div class="key-source-toggle" style="flex-wrap: wrap">
                <button
                  type="button"
                  class="ae-btn ae-btn--sm"
                  :class="keyForm.sourceMode === 'external_ref' ? 'ae-btn--primary' : 'ae-btn--ghost'"
                  @click="keyForm.sourceMode = 'external_ref'"
                >
                  {{ bwStatus?.connected ? 'External Vault' : 'Vault Reference' }}
                </button>
                <button
                  v-if="bwsConnected"
                  type="button"
                  class="ae-btn ae-btn--sm"
                  :class="keyForm.sourceMode === 'save_to_bitwarden' ? 'ae-btn--primary' : 'ae-btn--ghost'"
                  @click="keyForm.sourceMode = 'save_to_bitwarden'"
                >
                  + Save to Bitwarden
                </button>
                <button
                  type="button"
                  class="ae-btn ae-btn--sm"
                  :class="keyForm.sourceMode === 'local_vault' ? 'ae-btn--primary' : 'ae-btn--ghost'"
                  @click="keyForm.sourceMode = 'local_vault'"
                >
                  Local Host File (0600)
                </button>
              </div>

              <!-- Mode 1: Pick Existing Vault Secret or Enter URI (Zero-disk RAM-only) -->
              <div v-if="keyForm.sourceMode === 'external_ref'" class="ae-field">
                <div style="display: flex; justify-content: space-between; align-items: center; gap: 8px">
                  <label class="ae-label" style="margin: 0">
                    Secret Vault Reference
                  </label>
                  <span class="ae-pill ae-pill--emerald" style="font-size: 10px; padding: 1px 6px">
                    Zero plaintext on disk
                  </span>
                </div>

                <!-- 1-Click Suggested Matches from Bitwarden -->
                <div
                  v-if="suggestedBwsMatches.length > 0"
                  style="display: flex; align-items: center; gap: 6px; flex-wrap: wrap; margin: 6px 0"
                >
                  <span class="muted" style="font-size: 11px">Suggested:</span>
                  <button
                    v-for="sec in suggestedBwsMatches"
                    :key="sec.id"
                    type="button"
                    class="ae-btn ae-btn--sm mono"
                    :class="keyForm.external_secret_ref === sec.ref_by_key ? 'ae-btn--primary' : 'ae-btn--ghost'"
                    @click="keyForm.external_secret_ref = sec.ref_by_key"
                  >
                    {{ sec.key }}
                  </button>
                </div>

                <select
                  v-if="allAvailableBwsSecrets.length > 0"
                  class="ae-select mono"
                  style="margin-bottom: 6px"
                  :value="allAvailableBwsSecrets.some((s) => s.ref_by_key === keyForm.external_secret_ref) ? keyForm.external_secret_ref : ''"
                  @change="onPickBitwardenApiKeyRef"
                >
                  <option value="">Pick from Bitwarden Secrets Manager…</option>
                  <option v-for="sec in allAvailableBwsSecrets" :key="sec.id" :value="sec.ref_by_key">
                    {{ sec.key }} ({{ sec.ref_by_key }})
                  </option>
                </select>
                <input
                  v-model="keyForm.external_secret_ref"
                  type="text"
                  class="ae-input mono"
                  :placeholder="`bws://${suggestedBwsKeyName(apiKeyTargetGroup.key)} · bw://Item#password · op://Vault/Item/field`"
                  required
                />
                <div
                  v-if="!bwStatus?.connected"
                  class="muted"
                  style="font-size: 11.5px; margin-top: 5px; display: flex; align-items: center; gap: 6px"
                >
                  <span>Want 1-click Bitwarden picking &amp; zero-disk storage?</span>
                  <button
                    type="button"
                    class="bw-link-btn"
                    @click="
                      apiKeyTargetGroup = null;
                      openBitwardenModal('secrets');
                    "
                  >
                    Connect Bitwarden →
                  </button>
                </div>
              </div>

              <!-- Mode 2: 1-Step Create in Bitwarden & Link (Zero-disk!) -->
              <div v-else-if="keyForm.sourceMode === 'save_to_bitwarden'" style="display: flex; flex-direction: column; gap: 10px">
                <div class="ae-grid-2">
                  <div class="ae-field">
                    <label class="ae-label">Bitwarden Secret Name</label>
                    <input
                      v-model="keyForm.bws_key_name"
                      type="text"
                      class="ae-input mono"
                      :placeholder="suggestedBwsKeyName(apiKeyTargetGroup.key)"
                      required
                    />
                  </div>
                  <div v-if="bwsProjectsList.length > 0" class="ae-field">
                    <label class="ae-label">Bitwarden Project</label>
                    <select v-model="keyForm.bws_project_id" class="ae-select">
                      <option v-for="p in bwsProjectsList" :key="p.id" :value="p.id">
                        {{ p.name }}{{ p.write ? '' : ' (read-only)' }}
                      </option>
                    </select>
                  </div>
                </div>
                <div class="ae-field">
                  <div style="display: flex; justify-content: space-between; align-items: center; gap: 8px">
                    <label class="ae-label" style="margin: 0">
                      {{ apiKeyTargetGroup.category === 'git' ? 'Personal Access Token' : 'API Key' }}
                    </label>
                    <a
                      v-if="safeHttpUrl(providerTokenCreateUrl(apiKeyTargetGroup.key)?.url)"
                      :href="safeHttpUrl(providerTokenCreateUrl(apiKeyTargetGroup.key)?.url) ?? undefined"
                      target="_blank"
                      rel="noopener noreferrer"
                      class="bw-link-btn"
                      style="font-size: 11px"
                      @click="
                        isAndroid &&
                          ($event.preventDefault(),
                          openAuthBrowser(providerTokenCreateUrl(apiKeyTargetGroup.key)!.url))
                      "
                    >
                      {{ providerTokenCreateUrl(apiKeyTargetGroup.key)?.label }}
                    </a>
                  </div>
                  <input
                    v-model="keyForm.secret"
                    type="password"
                    class="ae-input mono"
                    :placeholder="
                      apiKeyTargetGroup.key === 'github'
                        ? 'github_pat_... or ghp_...'
                        : apiKeyTargetGroup.key === 'gitlab'
                          ? 'glpat-...'
                          : 'sk-...'
                    "
                    required
                  />
                  <div class="muted" style="font-size: 11px; margin-top: 4px">
                    Saves directly into Bitwarden Secrets Manager and links <span class="mono">bws://{{ keyForm.bws_key_name.trim() || suggestedBwsKeyName(apiKeyTargetGroup.key) }}</span> — never written to local disk.
                  </div>
                </div>
              </div>

              <!-- Mode 3: Local 0600 Host File -->
              <div v-else class="ae-field">
                <div style="display: flex; justify-content: space-between; align-items: center; gap: 8px">
                  <label class="ae-label" style="margin: 0">
                    {{ apiKeyTargetGroup.category === 'git' ? 'Access Token' : 'API Key' }}
                  </label>
                  <a
                    v-if="safeHttpUrl(providerTokenCreateUrl(apiKeyTargetGroup.key)?.url)"
                    :href="safeHttpUrl(providerTokenCreateUrl(apiKeyTargetGroup.key)?.url) ?? undefined"
                    target="_blank"
                    rel="noopener noreferrer"
                    class="bw-link-btn"
                    style="font-size: 11px"
                    @click="
                      isAndroid &&
                        ($event.preventDefault(),
                        openAuthBrowser(providerTokenCreateUrl(apiKeyTargetGroup.key)!.url))
                    "
                  >
                    {{ providerTokenCreateUrl(apiKeyTargetGroup.key)?.label }}
                  </a>
                </div>
                <input
                  v-model="keyForm.secret"
                  type="password"
                  class="ae-input mono"
                  :placeholder="
                    apiKeyTargetGroup.key === 'github'
                      ? 'github_pat_... or ghp_...'
                      : apiKeyTargetGroup.key === 'gitlab'
                        ? 'glpat-...'
                        : 'sk-...'
                  "
                  required
                />
              </div>
              <div style="border-top: 1px solid var(--ae-border-subtle, var(--ae-border)); padding-top: 8px">
                <button
                  type="button"
                  class="bw-link-btn"
                  style="display: inline-flex; align-items: center; gap: 5px; font-size: 11.5px"
                  @click="keyAdvancedOpen = !keyAdvancedOpen"
                >
                  <span>{{ keyAdvancedOpen ? '▾' : '▸' }}</span>
                  <span>
                    {{ apiKeyTargetGroup.category === 'git' ? 'Hostname & Git author options' : 'Account label & default model' }}
                  </span>
                  <span class="muted" style="font-weight: 400">(optional)</span>
                </button>

                <div v-if="keyAdvancedOpen" style="display: flex; flex-direction: column; gap: 10px; margin-top: 10px">
                  <template v-if="apiKeyTargetGroup.category === 'git'">
                    <div class="ae-grid-2">
                      <div class="ae-field">
                        <label class="ae-label">Hostname</label>
                        <input
                          v-model="keyForm.hostname"
                          type="text"
                          class="ae-input mono"
                          :placeholder="apiKeyTargetGroup.defaultHostname || 'github.com'"
                        />
                      </div>
                      <div class="ae-field">
                        <label class="ae-label">Account Label</label>
                        <input
                          v-model="keyForm.account_label"
                          type="text"
                          class="ae-input"
                          placeholder="Auto-detected from token"
                        />
                      </div>
                    </div>
                    <div class="ae-grid-2">
                      <div class="ae-field">
                        <label class="ae-label">Git Author Name</label>
                        <input
                          v-model="keyForm.git_user_name"
                          type="text"
                          class="ae-input"
                          placeholder="Optional (auto-detected)"
                        />
                      </div>
                      <div class="ae-field">
                        <label class="ae-label">Git Author Email</label>
                        <input
                          v-model="keyForm.git_user_email"
                          type="email"
                          class="ae-input"
                          placeholder="Optional (auto-detected)"
                        />
                      </div>
                    </div>
                  </template>
                  <div v-else class="ae-grid-2">
                    <div class="ae-field">
                      <label class="ae-label">Account Name</label>
                      <input v-model="keyForm.account_label" type="text" class="ae-input" placeholder="e.g. Work Key" />
                    </div>
                    <div class="ae-field">
                      <label class="ae-label">Model</label>
                      <input v-model="keyForm.default_model" type="text" class="ae-input mono" placeholder="Optional" />
                    </div>
                  </div>
                </div>
              </div>
              <div v-if="keyError" class="err-box">{{ keyError }}</div>
              <div style="display: flex; justify-content: flex-end; gap: 8px">
                <button type="button" class="ae-btn" @click="apiKeyTargetGroup = null">Cancel</button>
                <button
                  type="submit"
                  class="ae-btn ae-btn--primary"
                  :disabled="
                    (keyForm.sourceMode === 'external_ref'
                      ? !keyForm.external_secret_ref.trim()
                      : keyForm.sourceMode === 'save_to_bitwarden'
                        ? !keyForm.secret.trim() || !keyForm.bws_key_name.trim()
                        : !keyForm.secret.trim()) ||
                    busyKey === apiKeyTargetGroup.key
                  "
                >
                  {{
                    keyForm.sourceMode === 'save_to_bitwarden'
                      ? 'Save to Bitwarden & Connect'
                      : keyForm.sourceMode === 'external_ref'
                        ? 'Link Vault Secret'
                        : 'Save'
                  }}
                </button>
              </div>
            </div>
          </form>
        </div>
      </Transition>
    </Teleport>

    <!-- Custom Integration Modal -->
    <Teleport to="body">
      <Transition name="ae-modal">
        <div v-if="showCustomModal" class="ae-scrim" @click.self="showCustomModal = false">
          <form class="ae-modal" @submit.prevent="submitCustomIntegration">
            <div class="ae-section-header">
              <div style="display: flex; align-items: center; gap: 10px">
                <AeProviderLogo
                  :provider="customForm.providerSlug || customForm.name || 'custom'"
                  :name="customForm.name || customForm.providerSlug || 'AI'"
                  size="sm"
                />
                <h2 style="margin: 0; font-size: 15.5px; font-weight: 650">Custom Integration</h2>
              </div>
              <button
                type="button"
                class="ae-icon-btn"
                aria-label="Close"
                @click="showCustomModal = false"
              >
                <svg viewBox="0 0 16 16" width="14" height="14" fill="none">
                  <path d="M4 4l8 8M12 4l-8 8" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" />
                </svg>
              </button>
            </div>

            <div style="display: flex; flex-direction: column; gap: 12px">
              <div class="ae-grid-2">
                <div class="ae-field">
                  <label class="ae-label">Name</label>
                  <input v-model="customForm.name" type="text" class="ae-input" placeholder="e.g. OpenRouter" required />
                </div>
                <div class="ae-field">
                  <label class="ae-label">ID</label>
                  <input v-model="customForm.providerSlug" type="text" class="ae-input mono" placeholder="openrouter" />
                </div>
              </div>
              <div class="ae-grid-2">
                <div class="ae-field">
                  <label class="ae-label">CLI Binary</label>
                  <input v-model="customForm.cli_binary" type="text" class="ae-input mono" placeholder="Optional" />
                </div>
                <div class="ae-field">
                  <label class="ae-label">Default Model</label>
                  <input v-model="customForm.default_model" type="text" class="ae-input mono" placeholder="Optional" />
                </div>
              </div>
              <div style="display: flex; justify-content: flex-end; gap: 8px">
                <button type="button" class="ae-btn" @click="showCustomModal = false">Cancel</button>
                <button type="submit" class="ae-btn ae-btn--primary">Add</button>
              </div>
            </div>
          </form>
        </div>
      </Transition>
    </Teleport>

    <AeMcpEditorModal
      :open="showMcpModal"
      :editing="editingMcp"
      @close="showMcpModal = false"
    />
  </div>
</template>

<style scoped>
.integrations-view {
  display: flex;
  flex-direction: column;
  gap: 18px;
  max-width: 1120px;
  width: 100%;
  margin: 0 auto;
}

.mcp-section-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
}

.mcp-empty-card {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 14px;
  flex-wrap: wrap;
  padding: 14px 16px;
}

.mcp-empty-copy {
  display: flex;
  flex-direction: column;
  gap: 3px;
  max-width: 660px;
}

.mcp-empty-title {
  font-size: 13.5px;
  font-weight: 600;
}

.mcp-card--disabled {
  opacity: 0.65;
}

.mcp-icon-badge {
  width: 36px;
  height: 36px;
  border-radius: 10px;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  background: var(--ae-accent-soft, rgba(99, 102, 241, 0.14));
  color: var(--ae-accent, #818cf8);
  border: 1px solid var(--ae-border-subtle);
  flex-shrink: 0;
}

.mcp-transport-pill,
.mcp-secret-pill {
  font-size: 10.5px;
  padding: 1px 7px;
  border-radius: 999px;
  border: 1px solid var(--ae-border-subtle);
  color: var(--ae-text-muted);
}

.mcp-secret-pill {
  border-color: rgba(34, 197, 94, 0.3);
  color: var(--ae-green, #22c55e);
}

.mcp-card-actions {
  flex-wrap: wrap;
}

.mcp-policy-seg {
  display: inline-flex;
  gap: 2px;
  padding: 2px;
  border-radius: 8px;
  background: var(--ae-bg-elevated, rgba(255, 255, 255, 0.04));
  border: 1px solid var(--ae-border-subtle);
}

.mcp-policy-btn {
  border: none;
  background: transparent;
  color: var(--ae-text-muted);
  font-size: 11.5px;
  font-weight: 550;
  padding: 4px 9px;
  border-radius: 6px;
  cursor: pointer;
}

.mcp-policy-btn--active {
  background: var(--ae-accent-soft, rgba(99, 102, 241, 0.2));
  color: var(--ae-text-primary);
}

.mcp-policy-btn--none {
  background: rgba(245, 158, 11, 0.16);
  color: var(--ae-amber, #f59e0b);
}

.mcp-selective-bar {
  display: flex;
  align-items: center;
  gap: 8px;
  flex-wrap: wrap;
  margin-top: 10px;
  padding-top: 10px;
  border-top: 1px solid var(--ae-border-subtle);
}

.mcp-selective-label {
  font-size: 11.5px;
  font-weight: 600;
  color: var(--ae-text-muted);
}

.mcp-selective-chips {
  display: flex;
  flex-wrap: wrap;
  gap: 6px;
}

.mcp-session-chip {
  border: 1px solid var(--ae-border-subtle);
  background: transparent;
  color: var(--ae-text-muted);
  font-size: 11.5px;
  padding: 3px 9px;
  border-radius: 999px;
  cursor: pointer;
}

.mcp-session-chip--on {
  border-color: var(--ae-accent, #6366f1);
  background: var(--ae-accent-soft, rgba(99, 102, 241, 0.16));
  color: var(--ae-text-primary);
}

.expired-banner {
  border-color: var(--ae-amber-border);
  background: var(--ae-amber-bg);
  padding: 12px 16px;
}

.expired-banner__copy {
  display: flex;
  flex-direction: column;
  gap: 2px;
  font-size: 12.5px;
}

.section-label {
  font-size: 11.5px;
  font-weight: 650;
  text-transform: uppercase;
  letter-spacing: 0.06em;
  color: var(--ae-text-muted);
  margin-bottom: -8px;
}

.groups-stack {
  display: flex;
  flex-direction: column;
  gap: 12px;
}

.group-card {
  position: relative;
  padding: 0;
  overflow: hidden;
  background-image: radial-gradient(
    320px circle at 28px 34px,
    var(--brand-glow, transparent),
    transparent 72%
  );
  transition:
    border-color var(--ae-duration-fast) var(--ae-ease-standard),
    box-shadow var(--ae-duration-normal) var(--ae-ease-out-expo),
    transform var(--ae-duration-normal) var(--ae-ease-out-expo);
}

.group-card:hover {
  border-color: var(--brand-border, var(--ae-border-strong));
  box-shadow: var(--ae-shadow-card-hover);
}

.group-card:hover :deep(.provider-logo--framed) {
  transform: scale(1.04);
}

.group-card--connected {
  border-color: var(--brand-border, var(--ae-border-default));
}

.group-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 14px;
  padding: 15px 18px;
  flex-wrap: wrap;
}

.group-identity {
  display: flex;
  align-items: center;
  gap: 13px;
  min-width: 0;
}

.group-title-wrap {
  display: flex;
  flex-direction: column;
  gap: 3px;
  min-width: 0;
}

.group-title-row {
  display: flex;
  align-items: center;
  gap: 8px;
  flex-wrap: wrap;
}

.group-title {
  margin: 0;
  font-size: 15px;
  font-weight: 650;
  letter-spacing: -0.015em;
}

.cli-chip {
  font-size: 10.5px;
  font-weight: 600;
  padding: 1px 7px;
  border-radius: var(--ae-radius-full);
  background: var(--ae-bg-sunken);
  border: 1px solid var(--ae-border-subtle);
  color: var(--ae-text-muted);
}

.group-sub {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  font-size: 12px;
  color: var(--ae-text-muted);
}

.group-actions {
  display: flex;
  align-items: center;
  gap: 7px;
}

.account-list {
  border-top: 1px solid var(--ae-border-subtle);
  background: var(--ae-bg-sunken);
}

.account-row {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
  padding: 10px 18px;
  border-bottom: 1px solid var(--ae-border-subtle);
  flex-wrap: wrap;
  transition: background-color var(--ae-duration-instant) var(--ae-ease-standard);
}

.account-row:hover {
  background: var(--ae-bg-hover);
}

.account-row--expired {
  background: var(--ae-amber-bg);
}

.account-row:last-child {
  border-bottom: none;
}

.account-row__left {
  display: flex;
  align-items: center;
  gap: 9px;
  min-width: 0;
  flex-wrap: wrap;
}

.account-label {
  font-size: 13px;
  font-weight: 550;
}

.session-sync-card {
  display: flex;
  flex-direction: column;
  gap: 8px;
  padding: 12px 16px;
}
.session-sync-card__head {
  display: flex;
  flex-direction: column;
  gap: 4px;
  font-size: 12.5px;
}
.session-sync-card__row {
  font-size: 12.5px;
}

.linked-banner {
  display: flex;
  flex-direction: column;
  align-items: stretch;
  gap: 10px;
}
.linked-banner__list {
  margin: 0;
  padding: 0;
  list-style: none;
  display: flex;
  flex-direction: column;
  gap: 6px;
}
.linked-banner__item {
  display: flex;
  align-items: center;
  gap: 8px;
}
.linked-banner__name {
  flex: 1;
  min-width: 0;
  font-size: 13px;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.err-inline {
  font-size: 11.5px;
  color: var(--ae-rose-fg);
}

.bw-logo {
  width: 36px;
  height: 36px;
  border-radius: 10px;
  display: grid;
  place-items: center;
  color: #4f8cff;
  background: rgba(23, 93, 220, 0.14);
  border: 1px solid rgba(23, 93, 220, 0.34);
  flex-shrink: 0;
}

.bw-cli-note {
  padding: 8px 10px;
  border-radius: 8px;
  font-size: 11.5px;
  color: var(--ae-amber-fg);
  background: rgba(251, 191, 36, 0.08);
  border: 1px solid rgba(251, 191, 36, 0.25);
}

.bw-test-box {
  padding: 10px;
  border-radius: 8px;
  background: rgba(255, 255, 255, 0.025);
  border: 1px solid var(--ae-border-subtle);
}

.bw-step-card {
  padding: 12px;
  border-radius: 9px;
  background: rgba(23, 93, 220, 0.08);
  border: 1px solid rgba(79, 140, 255, 0.26);
}

.bw-step-title {
  font-size: 13px;
  font-weight: 600;
  color: var(--ae-text-primary);
}

.bw-ready-bar {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
  padding: 10px 12px;
  border-radius: 8px;
  background: rgba(52, 211, 153, 0.08);
  border: 1px solid rgba(52, 211, 153, 0.25);
}

.bw-inline-toggle {
  display: flex;
  gap: 6px;
  flex-wrap: wrap;
}

.bw-chip {
  padding: 4px 10px;
  border-radius: 999px;
  border: 1px solid var(--ae-border-subtle);
  background: transparent;
  color: var(--ae-text-muted);
  font-size: 11.5px;
  font-weight: 550;
  cursor: pointer;
}

.bw-chip:hover {
  color: var(--ae-text-primary);
}

.bw-chip--on {
  color: var(--ae-text-primary);
  background: var(--ae-bg-hover);
  border-color: var(--ae-border-default);
}

.bw-guide-line {
  font-size: 12px;
  color: var(--ae-text-secondary);
  padding: 7px 10px;
  border-radius: 7px;
  background: rgba(255, 255, 255, 0.03);
  border: 1px solid var(--ae-border-subtle);
}

.bw-link-btn {
  align-self: flex-start;
  padding: 0;
  border: none;
  background: transparent;
  color: var(--ae-accent-primary);
  font-size: 12px;
  cursor: pointer;
}

.bw-link-btn:hover {
  text-decoration: underline;
}

.bw-steps-ol {
  margin: 0;
  padding: 9px 12px 9px 26px;
  border-radius: 8px;
  background: rgba(255, 255, 255, 0.03);
  border: 1px solid var(--ae-border-subtle);
  font-size: 12px;
  color: var(--ae-text-secondary);
  display: flex;
  flex-direction: column;
  gap: 4px;
}

.bw-keys-box {
  padding: 10px;
  border-radius: 8px;
  background: rgba(255, 255, 255, 0.02);
  border: 1px solid var(--ae-border-subtle);
}

.bw-keys-list {
  display: flex;
  flex-direction: column;
  gap: 4px;
  max-height: 150px;
  overflow-y: auto;
}

.bw-key-row {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  padding: 4px 6px;
  border-radius: 6px;
  background: rgba(255, 255, 255, 0.025);
}

.account-row__actions {
  display: flex;
  align-items: center;
  gap: 4px;
}

.login-modal {
  max-width: 540px;
  width: min(540px, 94vw);
  display: flex;
  flex-direction: column;
  gap: 12px;
}

.mode-row {
  display: flex;
  gap: 8px;
  align-items: center;
}

.oauth-box {
  display: flex;
  flex-direction: column;
  gap: 8px;
  padding: 12px;
  border-radius: var(--ae-radius-sm);
  background: var(--ae-bg-sunken);
  border: 1px solid var(--ae-accent-border);
}

.oauth-actions {
  display: flex;
  gap: 8px;
  flex-wrap: wrap;
}

.oauth-link {
  font-size: 11px;
  color: var(--ae-accent-primary);
  word-break: break-all;
  text-decoration: underline;
}

.waiting-box {
  padding: 14px 12px;
  border-radius: var(--ae-radius-sm);
  background: var(--ae-bg-sunken);
  font-size: 12.5px;
}

.device-row {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
}

.device-code {
  font-size: 18px;
  font-weight: 700;
  letter-spacing: 0.12em;
  color: var(--ae-accent-primary);
}

.stdin-row {
  display: flex;
  gap: 8px;
}

.logs-toggle-wrap {
  display: flex;
  flex-direction: column;
  gap: 6px;
  align-items: flex-start;
}

.login-terminal {
  width: 100%;
  max-height: 150px;
  min-height: 60px;
  font-size: 11px;
  overflow-y: auto;
}

.modal-foot {
  display: flex;
  justify-content: space-between;
  align-items: center;
  padding-top: 8px;
  border-top: 1px solid var(--ae-border-subtle);
}

.modal-foot--end {
  justify-content: flex-end;
}

.login-success-box {
  display: flex;
  align-items: center;
  gap: 12px;
  padding: 14px 12px;
  border-radius: var(--ae-radius-sm);
  background: var(--ae-emerald-bg);
  border: 1px solid var(--ae-emerald-border);
}

.login-success-icon {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  width: 26px;
  height: 26px;
  border-radius: 999px;
  background: var(--ae-emerald-fg);
  color: #0b1116;
  font-size: 14px;
  font-weight: 800;
  flex-shrink: 0;
}

.login-success-copy {
  display: flex;
  flex-direction: column;
  gap: 2px;
}

.login-success-title {
  font-size: 13.5px;
  font-weight: 700;
  color: var(--ae-emerald-fg);
}

.err-box {
  padding: 8px 10px;
  border-radius: var(--ae-radius-sm);
  background: var(--ae-rose-bg);
  border: 1px solid var(--ae-rose-border);
  color: var(--ae-rose-fg);
  font-size: 12px;
}

.key-source-toggle {
  display: flex;
  flex-wrap: wrap;
  gap: 6px;
}

.integrations-usage-mobile-link {
  display: none;
}

@media (max-width: 760px) {
  .integrations-view {
    gap: 14px;
  }

  .group-head {
    padding: 13px 14px;
    gap: 10px;
  }

  .group-actions {
    width: 100%;
    flex-wrap: wrap;
  }

  .group-actions .ae-btn {
    flex: 1 1 auto;
    justify-content: center;
  }

  .account-row {
    padding: 10px 14px;
    gap: 8px;
  }

  .account-row__actions {
    width: 100%;
    flex-wrap: wrap;
    gap: 6px;
  }

  .ae-modal,
  .login-modal {
    width: min(100%, calc(100vw - 20px));
    max-width: none !important;
    max-height: 86dvh;
    overflow-y: auto;
    -webkit-overflow-scrolling: touch;
    padding: 16px;
  }

  .mode-row {
    flex-wrap: wrap;
  }

  .mode-row .ae-select,
  .mode-row .ae-input {
    max-width: none !important;
    flex: 1 1 140px;
  }

  .key-source-toggle {
    display: grid;
    grid-template-columns: 1fr 1fr;
  }

  .key-source-toggle .ae-btn:last-child:nth-child(odd) {
    grid-column: 1 / -1;
  }

  .bw-key-row {
    flex-wrap: wrap;
    gap: 6px;
  }

  .integrations-usage-desktop {
    display: none;
  }

  .integrations-usage-mobile-link {
    display: flex;
    align-items: center;
    justify-content: space-between;
    padding: 11px 14px;
    border-radius: var(--ae-radius-md);
    border: 1px solid var(--ae-border-subtle);
    background: var(--ae-bg-surface);
    color: var(--ae-text-primary);
    font-size: 13px;
    font-weight: 600;
    text-decoration: none;
  }

  .key-source-toggle .ae-btn {
    justify-content: center;
  }

  .ae-grid-2 {
    grid-template-columns: 1fr !important;
  }

  .stdin-row {
    flex-wrap: wrap;
  }

  .stdin-row .ae-input {
    flex: 1 1 180px;
  }

  .modal-foot {
    flex-wrap: wrap;
    gap: 8px;
  }

  .ae-input,
  .ae-select,
  .ae-textarea {
    font-size: 16px;
  }
}
</style>
