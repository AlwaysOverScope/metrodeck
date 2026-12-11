<script setup lang="ts">
import { computed, onMounted, onUnmounted, reactive, ref, watch } from 'vue';
import { useRouter } from 'vue-router';
import { useAppStore } from '@/stores/app';
import { useSettingsStore } from '@/stores/settings';
import type {
  AiProviderKind,
  SecretAccessBackend,
  SecretAccessCheckResponse,
  SecretSource,
  SyncIdentityProvider,
} from '@/types/protocol';
import { isAndroidNativeApp, openAuthBrowser } from '@/services/androidBridge';
import { createBrokerOAuthStartUrl } from '@/services/authBroker';
import { isLocalhostUrl } from '@/services/endpointRace';
import { isTauriRuntime } from '@/services/tauriBridge';
import AeBrandLogo from './AeBrandLogo.vue';
import { accountsLinkedElsewhere, linkedElsewhereHeadline } from '@/utils/linkedAccounts';

const isAndroid = isAndroidNativeApp();

const props = defineProps<{
  open: boolean;
  dismissible?: boolean;
  sessionExpired?: boolean;
}>();

const emit = defineEmits<{
  (e: 'close'): void;
}>();

const app = useAppStore();
const settings = useSettingsStore();
const router = useRouter();

type ModalStep = 'datastore' | 'setup' | 'waiting' | 'secrets' | 'relink' | 'ai';

const step = ref<ModalStep>('datastore');
const selectedProvider = ref<SyncIdentityProvider | null>(null);
const nasFolderExpanded = ref(false);
const nasFolderPath = ref('');
const localOnlyChosen = ref(false);
const busy = ref(false);
const syncingPostSignIn = ref(false);
const activeAuthUrl = ref<string | null>(null);
const copiedRedirect = ref(false);
const localError = ref<string | null>(null);

// Step 2: Secrets manager state
const bwMode = ref<'secrets_manager' | 'vault'>('secrets_manager');
const bwsAccessToken = ref('');
const bwVaultSecret = ref('');
const vaultPassphrase = ref('');
const bwsExpanded = ref(false);
const showAllVaultChoices = ref(false);
const selectedVaultNotice = ref<string | null>(null);
// Result of resolving every stored secret after a vault is connected (failures block auto-advance).
const accessCheck = ref<SecretAccessCheckResponse | null>(null);
const accessCheckBackend = ref<SecretAccessBackend | null>(null);
const accessCheckFailures = computed(() => accessCheck.value?.items.filter((i) => !i.ok) ?? []);

const oauthForm = reactive({
  client_id: '',
  client_secret: '',
  oidc_issuer_url: '',
});

const isExistingAccountSignIn = ref(false);

const canDismiss = computed(() =>
  Boolean(!props.sessionExpired && (props.dismissible || step.value === 'secrets' || step.value === 'ai'))
);

const bitwardenSecrets = computed(() =>
  app.projectSecrets.filter(
    (s) =>
      s.source === 'bitwarden' ||
      s.external_ref?.startsWith('bws://') ||
      s.external_ref?.startsWith('bw://')
  )
);

const bitwardenSshCount = computed(
  () => bitwardenSecrets.value.filter((s) => s.kind === 'ssh_key').length
);

const bwConnected = computed(() =>
  Boolean(app.bitwardenStatus?.connected || app.bitwardenStatus?.unlocked)
);

const bwVaultIsLockedOnly = computed(
  () => app.bitwardenStatus?.cli_status === 'locked'
);

const missingLocalVaultSecrets = computed(() =>
  app.projectSecrets.filter((s) => s.source === 'local_vault' && !s.is_set)
);

const detectedSyncedVault = computed<
  'bitwarden' | 'one_password' | 'hashicorp_vault' | 'infisical' | 'local_e2ee' | null
>(() => {
  if (showAllVaultChoices.value) return null;
  const defVault = app.defaultSecretVault?.default_secret_vault;
  if (bitwardenSecrets.value.length > 0 || defVault === 'bitwarden') {
    return 'bitwarden';
  }
  if (
    defVault === 'one_password' ||
    app.projectSecrets.some((s) => s.source === 'one_password')
  ) {
    return 'one_password';
  }
  if (
    defVault === 'hashicorp_vault' ||
    app.projectSecrets.some((s) => s.source === 'hashicorp_vault')
  ) {
    return 'hashicorp_vault';
  }
  if (
    defVault === 'infisical' ||
    app.projectSecrets.some((s) => s.source === 'infisical')
  ) {
    return 'infisical';
  }
  if (missingLocalVaultSecrets.value.length > 0) {
    return 'local_e2ee';
  }
  return null;
});

const bitwardenSummaryText = computed(() => {
  const total = bitwardenSecrets.value.length;
  const ssh = bitwardenSshCount.value;
  if (total === 0) {
    return 'Your synced workspace uses Bitwarden. Unlock or connect your vault to verify access.';
  }
  const secretWord = total === 1 ? 'secret' : 'secrets';
  if (ssh > 0) {
    const keyWord = ssh === 1 ? 'key' : 'keys';
    return `Detected ${total} synced ${secretWord} (including ${ssh} SSH ${keyWord}) in Bitwarden. Sign in to verify access matches.`;
  }
  return `Detected ${total} synced ${secretWord} in Bitwarden. Sign in to verify access matches.`;
});

const missingLocalVaultNotice = computed(() => {
  const count = missingLocalVaultSecrets.value.length;
  return count === 1
    ? '1 secret was stored in Local Vault on another device.'
    : `${count} secrets were stored in Local Vault on another device.`;
});

const redirectUri = computed(() => {
  if (app.accountProfileRes?.oauth_redirect_uri) {
    return app.accountProfileRes.oauth_redirect_uri;
  }
  if (isAndroid && isLocalhostUrl(settings.serverUrl)) {
    return 'metrodeck://auth/callback';
  }
  const base = (settings.serverUrl || 'http://127.0.0.1:8420').replace(/\/+$/, '');
  return `${base}/api/v1/account/oauth/callback`;
});

interface AiProviderCardSpec {
  id: 'anthropic' | 'gemini' | 'openai';
  title: string;
  subtitle: string;
  connected: boolean;
  accountLabel?: string | null;
}

// Accounts synced from another device that are not signed in here. Their OAuth sessions are
// never copied between devices (see utils/linkedAccounts.ts for why), so the user must sign in
// to each one on this device.
const linkedElsewhere = computed(() => accountsLinkedElsewhere(app.integrations));

function findProviderIntegration(kind: AiProviderKind) {
  return app.integrations.find(
    (i) => i.provider === kind && i.status === 'connected'
  );
}

const aiProviders = computed<AiProviderCardSpec[]>(() => {
  const claude = findProviderIntegration('anthropic');
  const gemini = findProviderIntegration('gemini');
  const openai = findProviderIntegration('openai');
  return [
    {
      id: 'anthropic',
      title: 'Claude Code',
      subtitle: 'Anthropic Claude CLI & API runtime',
      connected: Boolean(claude),
      accountLabel: claude?.account_label || claude?.default_model || null,
    },
    {
      id: 'gemini',
      title: 'Gemini Antigravity (AGY)',
      subtitle: 'Google Gemini & AGY coding agent',
      connected: Boolean(gemini),
      accountLabel: gemini?.account_label || gemini?.default_model || null,
    },
    {
      id: 'openai',
      title: 'OpenAI Codex',
      subtitle: 'OpenAI Codex CLI & API runtime',
      connected: Boolean(openai),
      accountLabel: openai?.account_label || openai?.default_model || null,
    },
  ];
});

let pollTimer: ReturnType<typeof setInterval> | null = null;
let finishingOAuth = false;

function stopPolling() {
  if (pollTimer) {
    clearInterval(pollTimer);
    pollTimer = null;
  }
}

function advanceToSecretsStep() {
  localError.value = null;
  selectedVaultNotice.value = null;
  showAllVaultChoices.value = false;
  bwsExpanded.value = false;
  bwsAccessToken.value = '';
  bwVaultSecret.value = '';
  vaultPassphrase.value = '';

  const hasBwsRef = bitwardenSecrets.value.some((s) =>
    s.external_ref?.startsWith('bws://')
  );
  const hasBwRef = bitwardenSecrets.value.some((s) =>
    s.external_ref?.startsWith('bw://')
  );
  bwMode.value = hasBwRef && !hasBwsRef ? 'vault' : 'secrets_manager';
  step.value = 'secrets';
}

/**
 * Resolve every stored secret for the vault just connected. Advance only when all of them are
 * readable on this host; otherwise keep the user on this step with the failures listed.
 */
async function verifyAccessThenAdvance(backend: SecretAccessBackend | null) {
  accessCheckBackend.value = backend;
  try {
    const res = await app.verifyAllSecrets(backend);
    accessCheck.value = res;
    if (res.ok) advanceToAiStep();
  } catch (err) {
    // An older daemon without the check endpoint must not block onboarding.
    accessCheck.value = null;
    advanceToAiStep();
    void err;
  }
}

async function recheckAccess() {
  if (busy.value) return;
  busy.value = true;
  try {
    await verifyAccessThenAdvance(accessCheckBackend.value);
  } finally {
    busy.value = false;
  }
}

function continueDespiteAccessFailures() {
  accessCheck.value = null;
  advanceToAiStep();
}

async function advanceToAiStep() {
  localError.value = null;
  // Restored accounts must be signed in again on this device before onboarding ends.
  await app.refreshIntegrations().catch(() => {});
  if (linkedElsewhere.value.length > 0) {
    step.value = 'relink';
    return;
  }
  if (isExistingAccountSignIn.value) {
    emit('close');
    return;
  }
  step.value = 'ai';
}

async function goSignInLinkedAccounts() {
  if (busy.value) return;
  busy.value = true;
  try {
    await ensureOnboardingMarkedComplete();
    emit('close');
    await router.push({ path: '/integrations', query: { relink: '1' } });
  } finally {
    busy.value = false;
  }
}

let oauthStartFingerprint = '';
let oauthStartedWithAccount = false;

function currentAccountFingerprint(
  prof:
    | {
        updated_at?: string;
        linked_accounts?: Array<{ id: string; linked_at?: string; has_vault_token?: boolean }>;
      }
    | null
    | undefined
): string {
  if (!prof) return '';
  const accts = (prof.linked_accounts ?? [])
    .map((a) => `${a.id}@${a.linked_at ?? ''}#${a.has_vault_token ? 1 : 0}`)
    .join(',');
  return `${prof.updated_at ?? ''}|${accts}`;
}

function hasFreshOAuthCompletion(
  prof:
    | {
        onboarding_completed?: boolean;
        updated_at?: string;
        linked_accounts?: Array<{ id: string; linked_at?: string; has_vault_token?: boolean }>;
      }
    | null
    | undefined
): boolean {
  if (!prof?.onboarding_completed || (prof.linked_accounts?.length ?? 0) === 0) {
    return false;
  }
  if (!oauthStartedWithAccount) return true;
  return currentAccountFingerprint(prof) !== oauthStartFingerprint;
}

async function handleOAuthCompleted() {
  if (finishingOAuth) return;
  finishingOAuth = true;
  stopPolling();
  syncingPostSignIn.value = true;
  localError.value = null;
  try {
    // Always pull & refresh remote account/storage/workspace state FIRST on sign-in / relog
    // before pushing any local preferences, so relogging never overwrites synced data.
    await app.refreshAccountProfile().catch(() => null);
    await app.refreshStorageStatus().catch(() => null);
    await app.refreshAll(true).catch(() => {});
    await app.refreshBitwardenStatus().catch(() => null);
    await app.refreshDefaultSecretVault().catch(() => null);

    const hasExistingWorkspace =
      app.projects.length > 0 ||
      app.managedInfras.some((i) => i.id !== 'local-pc') ||
      app.projectSecrets.length > 0 ||
      app.integrations.some((i) => i.status === 'connected');

    isExistingAccountSignIn.value = hasExistingWorkspace;

    const needsSecretAction =
      (bitwardenSecrets.value.length > 0 && !bwConnected.value) ||
      (app.e2eeVaultPresent && missingLocalVaultSecrets.value.length > 0);

    if (hasExistingWorkspace && !needsSecretAction) {
      emit('close');
      return;
    }

    advanceToSecretsStep();
  } finally {
    syncingPostSignIn.value = false;
    finishingOAuth = false;
  }
}

function startPollingForOAuthCompletion() {
  stopPolling();
  oauthStartedWithAccount = (app.accountProfile?.linked_accounts.length ?? 0) > 0;
  oauthStartFingerprint = currentAccountFingerprint(app.accountProfile);
  pollTimer = setInterval(async () => {
    try {
      const res = await app.refreshAccountProfile();
      if (hasFreshOAuthCompletion(res?.profile)) {
        await handleOAuthCompleted();
      }
    } catch {
      // keep polling silently
    }
  }, 1500);
}

watch(
  () => props.open,
  (isOpen, prevOpen) => {
    if (!isOpen) {
      stopPolling();
      return;
    }
    if (isOpen && !prevOpen) {
      finishingOAuth = false;
      syncingPostSignIn.value = false;
      isExistingAccountSignIn.value = false;
      step.value = 'datastore';
      selectedProvider.value = null;
      nasFolderExpanded.value = false;
      nasFolderPath.value = app.storageStatus?.config.replicated_dir || '';
      localOnlyChosen.value = false;
      activeAuthUrl.value = null;
      localError.value = null;
      selectedVaultNotice.value = null;
      bwsAccessToken.value = '';
      bwVaultSecret.value = '';
      vaultPassphrase.value = '';
      bwsExpanded.value = false;
      showAllVaultChoices.value = false;
    }
  }
);

watch(
  () =>
    [
      props.open,
      app.accountProfile?.onboarding_completed,
      app.accountProfile?.updated_at,
      app.accountProfile?.linked_accounts.length,
    ] as const,
  ([isOpen]) => {
    if (!isOpen) {
      stopPolling();
      return;
    }
    if (step.value === 'waiting' && hasFreshOAuthCompletion(app.accountProfile)) {
      void handleOAuthCompleted();
    }
  }
);

function onModalKeydown(e: KeyboardEvent) {
  if (e.key === 'Escape' && props.open && canDismiss.value) {
    e.preventDefault();
    emit('close');
  }
}

onMounted(() => {
  window.addEventListener('keydown', onModalKeydown);
});

onUnmounted(() => {
  window.removeEventListener('keydown', onModalKeydown);
  stopPolling();
});

function providerTitle(p: SyncIdentityProvider): string {
  if (p === 'google') return 'Google Drive';
  if (p === 'github') return 'GitHub';
  if (p === 'gitlab') return 'GitLab';
  if (p === 'oidc') return 'OIDC';
  return 'Local';
}

function prefillProviderConfig(p: SyncIdentityProvider) {
  const ids = app.accountProfileRes?.oauth_client_ids;
  oauthForm.client_secret = '';
  if (p === 'google') oauthForm.client_id = ids?.google || '';
  else if (p === 'github') oauthForm.client_id = ids?.github || '';
  else if (p === 'gitlab') oauthForm.client_id = ids?.gitlab || '';
  else if (p === 'oidc') {
    oauthForm.client_id = ids?.oidc || '';
    oauthForm.oidc_issuer_url = ids?.oidc_issuer_url || '';
  }
}

function resetToDatastore() {
  stopPolling();
  finishingOAuth = false;
  syncingPostSignIn.value = false;
  isExistingAccountSignIn.value = false;
  step.value = 'datastore';
  selectedProvider.value = null;
  activeAuthUrl.value = null;
  localError.value = null;
}

async function handleSignOutFromExpiredModal() {
  if (busy.value) return;
  busy.value = true;
  localError.value = null;
  try {
    await app.signOutAccount();
  } catch (err) {
    localError.value = err instanceof Error ? err.message : String(err);
  } finally {
    busy.value = false;
  }
}

async function chooseLocalOnly() {
  if (busy.value) return;
  busy.value = true;
  localError.value = null;
  try {
    if (!isLocalhostUrl(settings.serverUrl)) {
      await app.switchToLocalWorkspace();
    }
    await app
      .completeOnboarding({
        storage_mode: 'local_only',
        auto_sync_android: true,
      })
      .catch(() => {});
    localOnlyChosen.value = true;
    await app.refreshBitwardenStatus().catch(() => null);
    await app.refreshDefaultSecretVault().catch(() => null);
    advanceToSecretsStep();
  } catch (err) {
    localError.value = err instanceof Error ? err.message : String(err);
  } finally {
    busy.value = false;
  }
}

async function chooseNasFolder() {
  if (busy.value) return;
  const dir = nasFolderPath.value.trim();
  if (!dir) {
    localError.value = 'Enter a mounted NAS or shared folder path.';
    return;
  }
  busy.value = true;
  localError.value = null;
  try {
    await app.migrateStorage({
      backend: 'replicated_dir',
      replicated_dir: dir,
      auto_sync_enabled: true,
      sync_now: true,
    });
    await app.completeOnboarding({
      storage_mode: 'replicated_dir',
      auto_sync_android: true,
    });
    localOnlyChosen.value = true;
    await app.refreshBitwardenStatus().catch(() => null);
    await app.refreshDefaultSecretVault().catch(() => null);
    advanceToSecretsStep();
  } catch (err) {
    localError.value = err instanceof Error ? err.message : String(err);
  } finally {
    busy.value = false;
  }
}

async function selectProvider(p: SyncIdentityProvider) {
  if (busy.value) return;
  selectedProvider.value = p;
  localError.value = null;
  prefillProviderConfig(p);
  busy.value = true;
  try {
    if (
      isAndroid &&
      (p === 'google' || p === 'github' || p === 'gitlab') &&
      (props.sessionExpired || app.syncAuthExpired || !isLocalhostUrl(settings.serverUrl))
    ) {
      const { authUrl } = await createBrokerOAuthStartUrl(p, {
        targetServerUrl: settings.serverUrl,
      });
      activeAuthUrl.value = authUrl;
      app.beginOAuthFlow(p, authUrl);
      openAuthBrowser(authUrl);
      step.value = 'waiting';
      return;
    }
    if (
      isTauriRuntime() &&
      !isAndroid &&
      (p === 'google' || p === 'github' || p === 'gitlab') &&
      (props.sessionExpired || app.syncAuthExpired || !isLocalhostUrl(settings.serverUrl))
    ) {
      step.value = 'waiting';
      const result = await app.signInWithBroker(p, { showOverlay: false });
      if (result.ok) {
        await handleOAuthCompleted();
        return;
      }
      localError.value = result.error || 'Browser sign-in failed.';
      step.value = 'setup';
      return;
    }
    const res = await app.startOAuthLink({
      provider: p,
      open_host_browser: !isAndroid,
    });
    if (res.oauth_ready && res.auth_url) {
      activeAuthUrl.value = res.auth_url;
      if (isAndroid || !res.browser_opened) {
        openAuthBrowser(res.auth_url);
      }
      step.value = 'waiting';
      startPollingForOAuthCompletion();
    } else {
      step.value = 'setup';
    }
  } catch (err) {
    const msg = err instanceof Error ? err.message : String(err);
    if (
      isTauriRuntime() &&
      !isAndroid &&
      (p === 'google' || p === 'github' || p === 'gitlab') &&
      /401|missing Authorization|unauthorized/i.test(msg)
    ) {
      step.value = 'waiting';
      const result = await app.signInWithBroker(p, { showOverlay: false });
      if (result.ok) {
        await handleOAuthCompleted();
        return;
      }
      localError.value = result.error || msg;
      step.value = 'setup';
      return;
    }
    localError.value = msg;
    step.value = 'setup';
  } finally {
    busy.value = false;
  }
}

async function submitOAuthSetupAndLaunch() {
  if (!selectedProvider.value || busy.value) return;
  const cid = oauthForm.client_id.trim();
  if (!cid) return;
  busy.value = true;
  localError.value = null;
  try {
    const res = await app.startOAuthLink({
      provider: selectedProvider.value,
      client_id: cid,
      client_secret: oauthForm.client_secret.trim() || null,
      oidc_issuer_url:
        selectedProvider.value === 'oidc' ? oauthForm.oidc_issuer_url.trim() || null : null,
      save_client_config: true,
      open_host_browser: !isAndroid,
    });
    if (res.oauth_ready && res.auth_url) {
      activeAuthUrl.value = res.auth_url;
      if (isAndroid || !res.browser_opened) {
        openAuthBrowser(res.auth_url);
      }
      step.value = 'waiting';
      startPollingForOAuthCompletion();
    } else {
      localError.value = res.message || 'Could not start browser OAuth flow.';
    }
  } catch (err) {
    localError.value = err instanceof Error ? err.message : String(err);
  } finally {
    busy.value = false;
  }
}

async function reopenBrowser() {
  if (!selectedProvider.value || busy.value) return;
  busy.value = true;
  try {
    const res = await app.startOAuthLink({
      provider: selectedProvider.value,
      open_host_browser: !isAndroid,
    });
    if (res.auth_url) {
      activeAuthUrl.value = res.auth_url;
      if (isAndroid || !res.browser_opened) {
        openAuthBrowser(res.auth_url);
      }
    }
  } finally {
    busy.value = false;
  }
}

async function copyRedirectUri() {
  try {
    await navigator.clipboard.writeText(redirectUri.value);
    copiedRedirect.value = true;
    setTimeout(() => {
      copiedRedirect.value = false;
    }, 1500);
  } catch {
    // ignore clipboard failures
  }
}

async function submitConnectBitwarden() {
  if (busy.value) return;
  localError.value = null;

  if (bwMode.value === 'secrets_manager') {
    const token = bwsAccessToken.value.trim();
    if (!token) {
      localError.value = 'Enter your Bitwarden Secrets Manager access token.';
      return;
    }
    busy.value = true;
    try {
      await app.configureBitwarden({
        mode: 'secrets_manager',
        bws_access_token: token,
      });
      await app.setDefaultSecretVault('bitwarden').catch(() => {});
      bwsAccessToken.value = '';
      await app.refreshProjectSecrets().catch(() => {});
      await app.refreshBitwardenStatus().catch(() => null);
      await verifyAccessThenAdvance('bitwarden');
    } catch (err) {
      localError.value = err instanceof Error ? err.message : String(err);
    } finally {
      busy.value = false;
    }
    return;
  }

  const secret = bwVaultSecret.value.trim();
  if (!secret) {
    localError.value = bwVaultIsLockedOnly.value
      ? 'Enter your Bitwarden master password.'
      : 'Enter your Bitwarden session key (BW_SESSION).';
    return;
  }
  busy.value = true;
  try {
    if (bwVaultIsLockedOnly.value) {
      await app.unlockBitwarden({ master_password: secret });
    } else {
      await app.configureBitwarden({
        mode: 'vault',
        session_key: secret,
      });
    }
    await app.setDefaultSecretVault('bitwarden').catch(() => {});
    bwVaultSecret.value = '';
    await app.refreshProjectSecrets().catch(() => {});
    await app.refreshBitwardenStatus().catch(() => null);
    await verifyAccessThenAdvance('bitwarden');
  } catch (err) {
    localError.value = err instanceof Error ? err.message : String(err);
  } finally {
    busy.value = false;
  }
}

async function submitUnlockE2eeVault() {
  if (busy.value) return;
  const pass = vaultPassphrase.value;
  if (!pass.trim()) {
    localError.value = 'Enter your vault passphrase.';
    return;
  }
  busy.value = true;
  localError.value = null;
  try {
    await app.importE2eeVault(pass);
    vaultPassphrase.value = '';
    await verifyAccessThenAdvance('local_vault');
  } catch (err) {
    localError.value = err instanceof Error ? err.message : String(err);
  } finally {
    busy.value = false;
  }
}

async function pickVaultProvider(vault: SecretSource) {
  if (busy.value) return;
  localError.value = null;
  selectedVaultNotice.value = null;

  if (vault === 'bitwarden') {
    if (bwConnected.value) {
      busy.value = true;
      try {
        await app.setDefaultSecretVault('bitwarden').catch(() => {});
        await verifyAccessThenAdvance('bitwarden');
      } finally {
        busy.value = false;
      }
    } else {
      bwsExpanded.value = !bwsExpanded.value;
    }
    return;
  }

  busy.value = true;
  try {
    await app.setDefaultSecretVault(vault).catch(() => {});
    await verifyAccessThenAdvance(vault as SecretAccessBackend);
  } catch (err) {
    localError.value = err instanceof Error ? err.message : String(err);
  } finally {
    busy.value = false;
  }
}

function vaultDisplayName(v: string): string {
  if (v === 'bitwarden') return 'Bitwarden Secrets Manager';
  if (v === 'one_password') return '1Password';
  if (v === 'hashicorp_vault') return 'HashiCorp Vault';
  if (v === 'infisical') return 'Infisical';
  return 'Local Vault';
}

function vaultCliDetected(v: string): boolean {
  if (v === 'one_password') return Boolean(app.externalSecretClis.one_password);
  if (v === 'hashicorp_vault') return Boolean(app.externalSecretClis.hashicorp_vault);
  if (v === 'infisical') return Boolean(app.externalSecretClis.infisical);
  if (v === 'bitwarden') return Boolean(app.externalSecretClis.bitwarden || bwConnected.value);
  return true;
}

async function ensureOnboardingMarkedComplete() {
  if (!app.accountProfile?.onboarding_completed) {
    await app
      .completeOnboarding({
        storage_mode: 'local_only',
        auto_sync_android: true,
      })
      .catch(() => {});
  }
}

async function openProviderSetup(providerId: 'anthropic' | 'gemini' | 'openai') {
  if (busy.value) return;
  busy.value = true;
  try {
    await ensureOnboardingMarkedComplete();
    emit('close');
    await router.push({ path: '/integrations', query: { provider: providerId } });
  } finally {
    busy.value = false;
  }
}

async function finishStartWorkingLocally() {
  if (busy.value) return;
  busy.value = true;
  try {
    await ensureOnboardingMarkedComplete();
    emit('close');
  } finally {
    busy.value = false;
  }
}
</script>

<template>
  <Teleport to="body">
    <div v-if="props.open" class="login-scrim" @click.self="canDismiss ? emit('close') : undefined">
      <div
        class="login-card"
        role="dialog"
        aria-modal="true"
        aria-label="MetroDeck Onboarding"
      >
        <button
          v-if="canDismiss"
          type="button"
          class="login-close-btn"
          aria-label="Close"
          @click="emit('close')"
        >
          ×
        </button>

        <!-- Brand Header -->
        <div class="login-brand">
          <div class="login-logo" aria-hidden="true">
            <svg v-if="step === 'secrets'" viewBox="0 0 24 24" width="20" height="20" fill="none">
              <path
                d="M12 3 4.5 6.2v5.4c0 4.5 3.1 8.4 7.5 9.4 4.4-1 7.5-4.9 7.5-9.4V6.2L12 3Z"
                stroke="currentColor"
                stroke-width="1.75"
                stroke-linejoin="round"
              />
              <path
                d="M9.5 11.8V10a2.5 2.5 0 0 1 5 0v1.8M8.8 11.8h6.4a.8.8 0 0 1 .8.8v3.1a.8.8 0 0 1-.8.8H8.8a.8.8 0 0 1-.8-.8v-3.1a.8.8 0 0 1 .8-.8Z"
                stroke="currentColor"
                stroke-width="1.5"
                stroke-linejoin="round"
              />
            </svg>
            <svg v-else-if="step === 'relink'" viewBox="0 0 24 24" width="20" height="20" fill="none">
              <rect x="4" y="11" width="16" height="9" rx="2" stroke="currentColor" stroke-width="1.6" />
              <path d="M8 11V8a4 4 0 0 1 8 0v3" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" />
            </svg>
            <svg v-else-if="step === 'ai'" viewBox="0 0 24 24" width="20" height="20" fill="none">
              <path
                d="M12 3.5v4M12 16.5v4M3.5 12h4M16.5 12h4M6 6l2.8 2.8M15.2 15.2 18 18M18 6l-2.8 2.8M8.8 15.2 6 18"
                stroke="currentColor"
                stroke-width="1.7"
                stroke-linecap="round"
              />
              <circle cx="12" cy="12" r="2.6" fill="currentColor" />
            </svg>
            <AeBrandLogo v-else :size="28" />
          </div>

          <h1 class="login-title">
            {{
              step === 'secrets'
                ? detectedSyncedVault
                  ? `Unlock ${vaultDisplayName(detectedSyncedVault)}`
                  : 'Choose Secrets Manager'
                : step === 'relink'
                  ? linkedElsewhereHeadline(linkedElsewhere.length)
                  : step === 'ai'
                    ? 'Connect an AI Provider'
                    : props.sessionExpired
                      ? 'Session expired'
                      : 'Welcome to MetroDeck'
            }}
          </h1>
          <p class="login-subtitle">
            {{
              step === 'secrets'
                ? detectedSyncedVault === 'bitwarden'
                  ? bitwardenSummaryText
                  : detectedSyncedVault === 'local_e2ee'
                    ? missingLocalVaultNotice
                    : 'Choose where SSH keys, API tokens, and project secrets are stored.'
                : step === 'relink'
                  ? 'Sign-ins stay on the device where they were made, so sign in to each account on this device to use it here.'
                  : step === 'ai'
                    ? 'Jump into a coding agent now, or start working locally right away.'
                    : props.sessionExpired
                      ? 'Sign in again to resume cloud sync. All your synced projects, notes, and machines are preserved.'
                      : 'Choose where your workspace lives.'
            }}
          </p>
        </div>

        <!-- ==================== STEP 1: DATA STORE (ACCOUNT) ==================== -->
        <template v-if="step === 'datastore'">
          <div class="login-stack">
            <!-- Google Drive -->
            <button
              type="button"
              class="choice-card"
              :disabled="busy"
              @click="selectProvider('google')"
            >
              <span class="choice-card__icon choice-card__icon--google" aria-hidden="true">
                <svg viewBox="0 0 24 24" width="18" height="18">
                  <path fill="#4285F4" d="M22.56 12.25c0-.78-.07-1.53-.2-2.25H12v4.26h5.92a5.06 5.06 0 0 1-2.2 3.32v2.77h3.57c2.08-1.92 3.28-4.74 3.28-8.1Z" />
                  <path fill="#34A853" d="M12 23c2.97 0 5.46-.98 7.28-2.66l-3.57-2.77c-.98.66-2.23 1.06-3.71 1.06-2.86 0-5.29-1.93-6.16-4.53H2.18v2.84C3.99 20.53 7.7 23 12 23Z" />
                  <path fill="#FBBC05" d="M5.84 14.09c-.22-.66-.35-1.36-.35-2.09s.13-1.43.35-2.09V7.07H2.18C1.43 8.55 1 10.22 1 12s.43 3.45 1.18 4.93l2.85-2.22.81-.62Z" />
                  <path fill="#EA4335" d="M12 5.38c1.62 0 3.06.56 4.21 1.64l3.15-3.15C17.45 2.09 14.97 1 12 1 7.7 1 3.99 3.47 2.18 7.07l3.66 2.84c.87-2.6 3.3-4.53 6.16-4.53Z" />
                </svg>
              </span>
              <span class="choice-card__body">
                <span class="choice-card__head">
                  <span class="choice-card__title">Google Drive</span>
                </span>
                <span class="choice-card__desc">Cloud sync across devices</span>
              </span>
              <svg class="option-card__chevron" viewBox="0 0 16 16" width="14" height="14" fill="none" aria-hidden="true">
                <path d="M6 4.5 9.8 8 6 11.5" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round" />
              </svg>
            </button>

            <!-- Apple iCloud Drive (Disabled — Coming Soon) -->
            <button
              type="button"
              class="choice-card choice-card--disabled"
              disabled
              aria-disabled="true"
            >
              <span class="choice-card__icon" aria-hidden="true">
                <svg viewBox="0 0 24 24" width="17" height="17" fill="none">
                  <path
                    d="M7.2 18.2h10.1a3.7 3.7 0 0 0 .5-7.36A5.2 5.2 0 0 0 7.7 9.4a4.2 4.2 0 0 0-.5 8.8Z"
                    stroke="currentColor"
                    stroke-width="1.65"
                    stroke-linejoin="round"
                  />
                </svg>
              </span>
              <span class="choice-card__body">
                <span class="choice-card__head">
                  <span class="choice-card__title">Apple iCloud Drive</span>
                  <span class="step-badge step-badge--muted">Coming Soon</span>
                </span>
              </span>
            </button>

            <!-- Local or NAS / Shared Folder -->
            <div class="option-card" :class="{ 'option-card--expanded': nasFolderExpanded }">
              <button
                type="button"
                class="option-card__head"
                :disabled="busy"
                @click="chooseLocalOnly"
              >
                <span class="option-card__icon option-card__icon--neutral" aria-hidden="true">
                  <svg viewBox="0 0 24 24" width="17" height="17" fill="none">
                    <rect x="3" y="4.5" width="18" height="12" rx="2" stroke="currentColor" stroke-width="1.65" />
                    <path d="M8 20h8M12 16.5V20" stroke="currentColor" stroke-width="1.65" stroke-linecap="round" />
                  </svg>
                </span>
                <span class="option-card__body">
                  <span class="choice-card__head">
                    <span class="option-card__title">{{ busy ? 'Setting up…' : 'Local' }}</span>
                    <span class="step-badge step-badge--muted">No Account</span>
                  </span>
                  <span class="option-card__desc">Store data on this machine</span>
                </span>
                <svg class="option-card__chevron" viewBox="0 0 16 16" width="14" height="14" fill="none" aria-hidden="true">
                  <path d="M6 4.5 9.8 8 6 11.5" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round" />
                </svg>
              </button>

              <button
                type="button"
                class="nas-toggle-row"
                :disabled="busy"
                :aria-expanded="nasFolderExpanded"
                @click="nasFolderExpanded = !nasFolderExpanded"
              >
                <span>Or use a NAS / shared folder</span>
                <svg
                  class="nas-toggle-row__chevron"
                  :class="{ 'nas-toggle-row__chevron--open': nasFolderExpanded }"
                  viewBox="0 0 16 16"
                  width="13"
                  height="13"
                  fill="none"
                  aria-hidden="true"
                >
                  <path
                    d="M6 4.5 9.8 8 6 11.5"
                    stroke="currentColor"
                    stroke-width="1.5"
                    stroke-linecap="round"
                    stroke-linejoin="round"
                  />
                </svg>
              </button>

              <form
                v-if="nasFolderExpanded"
                class="option-card__drawer"
                @submit.prevent="chooseNasFolder"
              >
                <input
                  v-model="nasFolderPath"
                  type="text"
                  class="ae-input login-input mono"
                  placeholder="/mnt/nas/metrodeck  or  \\NAS\metrodeck"
                  autocomplete="off"
                />
                <button
                  type="submit"
                  class="login-btn login-btn--primary"
                  :disabled="busy || !nasFolderPath.trim()"
                >
                  {{ busy ? 'Connecting…' : 'Use Shared Folder' }}
                </button>
              </form>
            </div>
          </div>

          <p class="datastore-footnote">
            * Remote clients require shared storage (cloud account or NAS folder) to stay in sync.
          </p>

          <div v-if="localError" class="login-error">
            {{ localError }}
          </div>

          <div class="alt-signin-row">
            <span class="alt-signin-label">Other accounts:</span>
            <button type="button" class="alt-signin-pill" :disabled="busy" @click="selectProvider('github')">
              GitHub
            </button>
            <button type="button" class="alt-signin-pill" :disabled="busy" @click="selectProvider('gitlab')">
              GitLab
            </button>
            <button type="button" class="alt-signin-pill" :disabled="busy" @click="selectProvider('oidc')">
              OIDC
            </button>
            <button
              v-if="props.sessionExpired"
              type="button"
              class="alt-signin-pill"
              :disabled="busy"
              @click="handleSignOutFromExpiredModal"
            >
              Sign out
            </button>
          </div>
        </template>

        <!-- Step 1B: One-Time OAuth App Credentials (only when no Client ID configured yet) -->
        <form
          v-else-if="step === 'setup' && selectedProvider"
          class="login-form"
          @submit.prevent="submitOAuthSetupAndLaunch"
        >
          <div class="login-step-bar">
            <button type="button" class="login-back-btn" :disabled="busy" @click="resetToDatastore">
              ← Back
            </button>
            <span class="login-step-title">{{ providerTitle(selectedProvider) }} OAuth</span>
            <span style="width: 44px" />
          </div>

          <button
            type="button"
            class="redirect-chip mono"
            title="Click to copy Redirect URI"
            @click="copyRedirectUri"
          >
            <span class="redirect-chip__url">{{ redirectUri }}</span>
            <span class="redirect-chip__tag">{{ copiedRedirect ? 'Copied' : 'Copy URI' }}</span>
          </button>

          <input
            v-if="selectedProvider === 'oidc'"
            v-model="oauthForm.oidc_issuer_url"
            type="url"
            class="ae-input login-input mono"
            placeholder="OIDC Issuer URL (https://…)"
            required
          />

          <input
            v-model="oauthForm.client_id"
            type="text"
            class="ae-input login-input mono"
            :placeholder="`${providerTitle(selectedProvider)} Client ID`"
            autocomplete="off"
            required
          />

          <input
            v-model="oauthForm.client_secret"
            type="password"
            class="ae-input login-input mono"
            placeholder="Client Secret (optional — stored in 0600 Vault)"
            autocomplete="off"
          />

          <div v-if="localError || app.lastOAuthError" class="login-error">
            {{ localError || app.lastOAuthError }}
          </div>

          <button type="submit" class="login-btn login-btn--primary" :disabled="busy">
            {{ busy ? 'Opening Browser…' : `Continue with ${providerTitle(selectedProvider)}` }}
          </button>
        </form>

        <!-- Step 1C: Waiting for Browser OAuth Redirect -->
        <div v-else-if="step === 'waiting' && selectedProvider" class="login-waiting">
          <div class="login-step-bar">
            <button type="button" class="login-back-btn" :disabled="syncingPostSignIn" @click="resetToDatastore">
              ← Back
            </button>
            <span class="login-step-title">{{ providerTitle(selectedProvider) }}</span>
            <button type="button" class="login-back-btn" :disabled="syncingPostSignIn" @click="step = 'setup'">
              Config
            </button>
          </div>

          <div class="waiting-pill">
            <span class="waiting-dot" />
            <span>{{ syncingPostSignIn ? 'Syncing workspace…' : 'Continue in your browser…' }}</span>
          </div>

          <div v-if="localError || app.lastOAuthError" class="login-error">
            {{ localError || app.lastOAuthError }}
          </div>

          <button
            v-if="!syncingPostSignIn"
            type="button"
            class="login-btn login-btn--primary"
            :disabled="busy"
            @click="reopenBrowser"
          >
            Open Browser Again ↗
          </button>
        </div>

        <!-- ==================== STEP 2: SECRETS MANAGER ==================== -->
        <div v-else-if="step === 'secrets'" class="login-stack">
          <div v-if="accessCheck && !accessCheck.ok" class="access-check" role="alert">
            <p class="access-check__title">{{ accessCheck.message }}</p>
            <p class="access-check__sub">
              The vault connected, but these secrets can't be read on this device yet:
            </p>
            <ul class="access-check__list">
              <li v-for="item in accessCheckFailures" :key="item.kind + item.id">
                <span class="access-check__name">{{ item.name }}</span>
                <span v-if="item.reference" class="access-check__ref">{{ item.reference }}</span>
                <span v-if="item.hint" class="access-check__hint">{{ item.hint }}</span>
                <span v-if="item.error" class="access-check__err">{{ item.error }}</span>
              </li>
            </ul>
            <div class="access-check__actions">
              <button type="button" class="login-btn login-btn--primary" :disabled="busy" @click="recheckAccess">
                {{ busy ? 'Checking…' : 'Check again' }}
              </button>
              <button
                type="button"
                class="login-quiet-btn"
                :disabled="busy"
                @click="continueDespiteAccessFailures"
              >
                Continue anyway
              </button>
            </div>
          </div>
          <!-- Auto-Detected Synced Vault: Bitwarden -->
          <template v-if="detectedSyncedVault === 'bitwarden'">
            <div v-if="bwConnected" class="secrets-note secrets-note--ok">
              <span v-if="accessCheck && !accessCheck.ok">Bitwarden is connected, but some secrets aren't accessible.</span>
              <span v-else>Bitwarden vault is connected on this device.</span>
            </div>
            <form v-else class="login-form" @submit.prevent="submitConnectBitwarden">
              <div class="mode-toggle" role="tablist" aria-label="Bitwarden mode">
                <button
                  type="button"
                  role="tab"
                  class="mode-toggle__btn"
                  :class="{ 'mode-toggle__btn--active': bwMode === 'secrets_manager' }"
                  :aria-selected="bwMode === 'secrets_manager'"
                  :disabled="busy"
                  @click="bwMode = 'secrets_manager'; localError = null"
                >
                  Secrets Manager
                </button>
                <button
                  type="button"
                  role="tab"
                  class="mode-toggle__btn"
                  :class="{ 'mode-toggle__btn--active': bwMode === 'vault' }"
                  :aria-selected="bwMode === 'vault'"
                  :disabled="busy"
                  @click="bwMode = 'vault'; localError = null"
                >
                  Personal Vault
                </button>
              </div>

              <input
                v-if="bwMode === 'secrets_manager'"
                v-model="bwsAccessToken"
                type="password"
                class="ae-input login-input mono"
                placeholder="BWS Access Token (0.xxxx...)"
                autocomplete="off"
                required
              />
              <input
                v-else
                v-model="bwVaultSecret"
                type="password"
                class="ae-input login-input mono"
                :placeholder="bwVaultIsLockedOnly ? 'Bitwarden Master Password' : 'Bitwarden Session Key (BW_SESSION)'"
                autocomplete="off"
                required
              />

              <div v-if="localError" class="login-error">{{ localError }}</div>

              <button type="submit" class="login-btn login-btn--primary" :disabled="busy">
                {{ busy ? 'Verifying…' : 'Unlock & Verify Bitwarden' }}
              </button>
            </form>

            <button
              v-if="bwConnected"
              type="button"
              class="login-btn login-btn--primary"
              @click="advanceToAiStep"
            >
              {{ isExistingAccountSignIn ? 'Continue to Workspace →' : 'Continue to AI Provider →' }}
            </button>

            <div class="step-footer-links">
              <button type="button" class="login-quiet-btn" :disabled="busy" @click="showAllVaultChoices = true">
                Use a different vault
              </button>
              <button type="button" class="login-quiet-btn" :disabled="busy" @click="advanceToAiStep">
                Skip for now
              </button>
            </div>
          </template>

          <!-- Auto-Detected Synced Vault: Local E2EE vault.enc -->
          <form
            v-else-if="detectedSyncedVault === 'local_e2ee'"
            class="login-form"
            @submit.prevent="app.e2eeVaultPresent ? submitUnlockE2eeVault() : advanceToAiStep()"
          >
            <template v-if="app.e2eeVaultPresent">
              <div class="secrets-note">
                <span>Encrypted backup <span class="mono">vault.enc</span> detected. Enter your passphrase to restore secrets locally.</span>
              </div>
              <input
                v-model="vaultPassphrase"
                type="password"
                class="ae-input login-input"
                placeholder="Vault passphrase"
                autocomplete="off"
                required
              />
              <div v-if="localError" class="login-error">{{ localError }}</div>
              <button type="submit" class="login-btn login-btn--primary" :disabled="busy">
                {{ busy ? 'Unlocking…' : 'Unlock vault.enc' }}
              </button>
            </template>
            <template v-else>
              <div class="secrets-note">
                <span>Local Vault values stay strictly on the device where they were entered. You can re-enter them anytime in Project Info or switch to an external vault.</span>
              </div>
              <button type="submit" class="login-btn login-btn--primary">
                {{ isExistingAccountSignIn ? 'Continue to Workspace →' : 'Continue to AI Provider →' }}
              </button>
            </template>
            <div class="step-footer-links">
              <button type="button" class="login-quiet-btn" :disabled="busy" @click="showAllVaultChoices = true">
                Choose external vault
              </button>
              <button type="button" class="login-quiet-btn" :disabled="busy" @click="advanceToAiStep">
                Skip
              </button>
            </div>
          </form>

          <!-- Auto-Detected External Vault (1Password / HashiCorp Vault / Infisical) -->
          <div v-else-if="detectedSyncedVault" class="login-form">
            <div class="secrets-note">
              <span>
                Synced workspace references <strong>{{ vaultDisplayName(detectedSyncedVault) }}</strong>.
                {{
                  vaultCliDetected(detectedSyncedVault)
                    ? 'CLI detected on this machine — sign in to verify vault access matches.'
                    : 'Install and sign in to its CLI on this machine so secret pointers resolve automatically.'
                }}
              </span>
            </div>
            <button
              type="button"
              class="login-btn login-btn--primary"
              :disabled="busy"
              @click="pickVaultProvider(detectedSyncedVault as SecretSource)"
            >
              Confirm {{ vaultDisplayName(detectedSyncedVault) }} &amp; Continue →
            </button>
            <div class="step-footer-links">
              <button type="button" class="login-quiet-btn" :disabled="busy" @click="showAllVaultChoices = true">
                Choose a different vault
              </button>
              <button type="button" class="login-quiet-btn" :disabled="busy" @click="advanceToAiStep">
                Skip
              </button>
            </div>
          </div>

          <!-- Standard Vault Picker (5 Options) -->
          <template v-else>
            <!-- Bitwarden Secrets Manager -->
            <div class="option-card" :class="{ 'option-card--expanded': bwsExpanded }">
              <button
                type="button"
                class="option-card__head"
                :disabled="busy"
                @click="pickVaultProvider('bitwarden')"
              >
                <span class="option-card__icon" aria-hidden="true">
                  <svg viewBox="0 0 20 20" width="16" height="16" fill="none">
                    <path
                      d="M10 2.8 4 5.4v4.5c0 3.7 2.6 7 6 7.8 3.4-.8 6-4.1 6-7.8V5.4L10 2.8Z"
                      stroke="currentColor"
                      stroke-width="1.55"
                      stroke-linejoin="round"
                    />
                  </svg>
                </span>
                <span class="option-card__body">
                  <span class="choice-card__head">
                    <span class="option-card__title">Bitwarden Secrets Manager</span>
                    <span v-if="bwConnected" class="step-badge step-badge--emerald">Connected</span>
                    <span v-else class="step-badge step-badge--cyan">Multi-Device</span>
                  </span>
                  <span class="option-card__desc">Sync SSH keys &amp; API tokens across all Machines</span>
                </span>
              </button>

              <form
                v-if="bwsExpanded && !bwConnected"
                class="option-card__drawer"
                @submit.prevent="submitConnectBitwarden"
              >
                <div class="mode-toggle" role="tablist" aria-label="Bitwarden mode">
                  <button
                    type="button"
                    role="tab"
                    class="mode-toggle__btn"
                    :class="{ 'mode-toggle__btn--active': bwMode === 'secrets_manager' }"
                    @click="bwMode = 'secrets_manager'; localError = null"
                  >
                    Secrets Manager
                  </button>
                  <button
                    type="button"
                    role="tab"
                    class="mode-toggle__btn"
                    :class="{ 'mode-toggle__btn--active': bwMode === 'vault' }"
                    @click="bwMode = 'vault'; localError = null"
                  >
                    Personal Vault
                  </button>
                </div>
                <input
                  v-if="bwMode === 'secrets_manager'"
                  v-model="bwsAccessToken"
                  type="password"
                  class="ae-input login-input mono"
                  placeholder="BWS Access Token (0.xxxx...)"
                  autocomplete="off"
                  required
                />
                <input
                  v-else
                  v-model="bwVaultSecret"
                  type="password"
                  class="ae-input login-input mono"
                  :placeholder="bwVaultIsLockedOnly ? 'Bitwarden Master Password' : 'Bitwarden Session Key (BW_SESSION)'"
                  autocomplete="off"
                  required
                />
                <button type="submit" class="login-btn login-btn--primary" :disabled="busy">
                  {{ busy ? 'Connecting…' : 'Connect Bitwarden' }}
                </button>
              </form>
            </div>

            <!-- External CLI Vaults Row: 1Password, HashiCorp Vault, Infisical -->
            <div class="vault-compact-grid">
              <button
                type="button"
                class="vault-chip-card"
                :disabled="busy"
                @click="pickVaultProvider('one_password')"
              >
                <span class="vault-chip-card__title">1Password</span>
                <span class="vault-chip-card__sub">
                  {{ app.externalSecretClis.one_password ? 'op CLI detected' : 'op:// references' }}
                </span>
              </button>
              <button
                type="button"
                class="vault-chip-card"
                :disabled="busy"
                @click="pickVaultProvider('hashicorp_vault')"
              >
                <span class="vault-chip-card__title">HashiCorp Vault</span>
                <span class="vault-chip-card__sub">
                  {{ app.externalSecretClis.hashicorp_vault ? 'vault CLI detected' : 'vault:// KV' }}
                </span>
              </button>
              <button
                type="button"
                class="vault-chip-card"
                :disabled="busy"
                @click="pickVaultProvider('infisical')"
              >
                <span class="vault-chip-card__title">Infisical</span>
                <span class="vault-chip-card__sub">
                  {{ app.externalSecretClis.infisical ? 'CLI detected' : 'infisical:// sync' }}
                </span>
              </button>
            </div>

            <!-- Local Vault -->
            <div class="option-card">
              <button
                type="button"
                class="option-card__head"
                :disabled="busy"
                @click="pickVaultProvider('local_vault')"
              >
                <span class="option-card__icon option-card__icon--neutral" aria-hidden="true">
                  <svg viewBox="0 0 20 20" width="16" height="16" fill="none">
                    <rect x="4" y="9" width="12" height="8" rx="1.8" stroke="currentColor" stroke-width="1.5" />
                    <path d="M7 9V6.5a3 3 0 0 1 6 0V9" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" />
                  </svg>
                </span>
                <span class="option-card__body">
                  <span class="option-card__title">Local Vault (0600)</span>
                  <span class="option-card__desc">Fast local encrypted secret store</span>
                </span>
                <svg class="option-card__chevron" viewBox="0 0 16 16" width="14" height="14" fill="none" aria-hidden="true">
                  <path d="M6 4.5 9.8 8 6 11.5" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round" />
                </svg>
              </button>
              <div class="inline-callout">
                Local vault secrets stay on this device only unless synced via an external vault.
              </div>
            </div>

            <div v-if="localError" class="login-error">{{ localError }}</div>

            <div class="step-footer-links">
              <button type="button" class="login-quiet-btn" :disabled="busy" @click="resetToDatastore">
                ← Back
              </button>
              <button type="button" class="login-quiet-btn" :disabled="busy" @click="advanceToAiStep">
                Skip for now →
              </button>
            </div>
          </template>
        </div>

        <!-- ==================== STEP 3: AI PROVIDER ==================== -->
        <div v-else-if="step === 'relink'" class="login-stack">
          <ul class="relink-list">
            <li v-for="acct in linkedElsewhere" :key="acct.id" class="relink-list__item">
              <span class="relink-list__name">{{ acct.name }}</span>
              <span v-if="acct.account_label" class="relink-list__label">{{ acct.account_label }}</span>
            </li>
          </ul>
          <button
            type="button"
            class="login-btn login-btn--primary"
            :disabled="busy"
            @click="goSignInLinkedAccounts"
          >
            {{ busy ? 'Opening…' : 'Sign in on this device' }}
          </button>
        </div>

        <div v-else-if="step === 'ai'" class="login-stack">
          <button
            v-for="p in aiProviders"
            :key="p.id"
            type="button"
            class="choice-card"
            :class="{ 'choice-card--connected': p.connected }"
            :disabled="busy"
            @click="openProviderSetup(p.id)"
          >
            <span class="choice-card__icon choice-card__icon--ai" aria-hidden="true">
              <svg v-if="p.id === 'anthropic'" viewBox="0 0 20 20" width="16" height="16" fill="none">
                <path d="M6.2 15.5 10 4.5l3.8 11M7.6 12h4.8" stroke="currentColor" stroke-width="1.65" stroke-linecap="round" stroke-linejoin="round" />
              </svg>
              <svg v-else-if="p.id === 'gemini'" viewBox="0 0 20 20" width="16" height="16" fill="none">
                <path d="M10 3.2c.6 3.5 3.3 6.2 6.8 6.8-3.5.6-6.2 3.3-6.8 6.8-.6-3.5-3.3-6.2-6.8-6.8 3.5-.6 6.2-3.3 6.8-6.8Z" stroke="currentColor" stroke-width="1.55" stroke-linejoin="round" />
              </svg>
              <svg v-else viewBox="0 0 20 20" width="16" height="16" fill="none">
                <circle cx="10" cy="10" r="6" stroke="currentColor" stroke-width="1.55" />
                <path d="M7.5 10h5M10 7.5v5" stroke="currentColor" stroke-width="1.55" stroke-linecap="round" />
              </svg>
            </span>
            <span class="choice-card__body">
              <span class="choice-card__head">
                <span class="choice-card__title">{{ p.title }}</span>
                <span
                  class="step-badge"
                  :class="p.connected ? 'step-badge--emerald' : 'step-badge--muted'"
                >
                  {{ p.connected ? 'Connected' : 'Configure ↗' }}
                </span>
              </span>
              <span class="choice-card__desc">
                {{ p.connected && p.accountLabel ? p.accountLabel : p.subtitle }}
              </span>
            </span>
          </button>

          <button
            type="button"
            class="login-btn login-btn--primary"
            style="margin-top: 4px"
            :disabled="busy"
            @click="finishStartWorkingLocally"
          >
            {{ busy ? 'Opening Workspace…' : 'Start Working Locally' }}
          </button>

          <div class="step-footer-links">
            <button type="button" class="login-quiet-btn" :disabled="busy" @click="step = 'secrets'">
              ← Back
            </button>
            <button type="button" class="login-quiet-btn" :disabled="busy" @click="finishStartWorkingLocally">
              Skip for now
            </button>
          </div>
        </div>
      </div>
    </div>
  </Teleport>
</template>

<style scoped>
.login-scrim {
  position: fixed;
  top: var(--ae-titlebar-height, 0px);
  right: 0;
  bottom: 0;
  left: 0;
  z-index: 950;
  display: flex;
  align-items: center;
  justify-content: center;
  padding: 20px;
  background: var(--ae-bg-overlay, rgba(8, 10, 15, 0.72));
  backdrop-filter: blur(14px);
  -webkit-backdrop-filter: blur(14px);
}

.login-card {
  position: relative;
  width: 100%;
  max-width: 440px;
  max-height: calc(100vh - 48px);
  overflow-y: auto;
  padding: 24px 24px 22px;
  border-radius: 16px;
  background: var(--ae-bg-surface);
  border: 1px solid var(--ae-border-default);
  box-shadow: 0 24px 64px rgba(0, 0, 0, 0.45);
  display: flex;
  flex-direction: column;
  gap: 16px;
}

.login-close-btn {
  position: absolute;
  top: 12px;
  right: 12px;
  width: 28px;
  height: 28px;
  border-radius: 8px;
  border: none;
  background: transparent;
  color: var(--ae-text-muted);
  font-size: 18px;
  line-height: 1;
  cursor: pointer;
  display: inline-flex;
  align-items: center;
  justify-content: center;
}

.login-close-btn:hover {
  color: var(--ae-text-primary);
  background: var(--ae-bg-elevated);
}

.login-brand {
  display: flex;
  flex-direction: column;
  align-items: center;
  gap: 8px;
}

.login-logo {
  width: 42px;
  height: 42px;
  border-radius: 12px;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  background: var(--ae-accent-primary-soft);
  border: 1px solid var(--ae-accent-border);
  color: var(--ae-accent-primary);
}

.login-title {
  margin: 0;
  font-size: 18.5px;
  font-weight: 650;
  letter-spacing: -0.02em;
  color: var(--ae-text-primary);
  text-align: center;
  line-height: 1.25;
}

.login-subtitle {
  margin: 0;
  font-size: 12.5px;
  line-height: 1.45;
  color: var(--ae-text-secondary);
  text-align: center;
}

.choice-card {
  width: 100%;
  display: flex;
  align-items: center;
  gap: 11px;
  padding: 12px 13px;
  border-radius: 11px;
  border: 1px solid var(--ae-border-default);
  background: var(--ae-bg-elevated);
  color: var(--ae-text-primary);
  text-align: left;
  cursor: pointer;
  transition: border-color 140ms ease, background 140ms ease;
}

.choice-card:hover:not(:disabled) {
  border-color: var(--ae-accent-border);
  background: var(--ae-bg-hover);
}

.choice-card--disabled {
  opacity: 0.52;
  cursor: not-allowed;
  background: var(--ae-bg-surface);
  border-color: var(--ae-border-subtle);
}

.choice-card--connected {
  border-color: var(--ae-emerald-border);
}

.choice-card__icon {
  width: 34px;
  height: 34px;
  border-radius: 9px;
  flex-shrink: 0;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  background: var(--ae-bg-sunken);
  border: 1px solid var(--ae-border-subtle);
  color: var(--ae-text-primary);
}

.choice-card__icon--google {
  background: #ffffff;
  border-color: rgba(15, 23, 42, 0.12);
}

.choice-card__icon--ai {
  background: var(--ae-accent-primary-soft);
  border-color: var(--ae-accent-border);
  color: var(--ae-accent-primary);
}

.choice-card__body {
  flex: 1;
  min-width: 0;
  display: flex;
  flex-direction: column;
  gap: 3px;
}

.choice-card__head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
}

.choice-card__title {
  font-size: 13.5px;
  font-weight: 600;
  color: var(--ae-text-primary);
}

.choice-card__desc {
  font-size: 11.5px;
  line-height: 1.4;
  color: var(--ae-text-secondary);
}

.step-badge {
  font-size: 10px;
  font-weight: 650;
  padding: 2px 7px;
  border-radius: 999px;
  white-space: nowrap;
  flex-shrink: 0;
}

.step-badge--emerald {
  background: var(--ae-emerald-bg);
  border: 1px solid var(--ae-emerald-border);
  color: var(--ae-emerald-fg);
}

.step-badge--cyan {
  background: var(--ae-cyan-bg);
  border: 1px solid var(--ae-cyan-border);
  color: var(--ae-cyan-fg);
}

.step-badge--muted {
  background: var(--ae-slate-bg);
  border: 1px solid var(--ae-border-subtle);
  color: var(--ae-text-secondary);
}

.inline-callout {
  padding: 8px 13px 10px;
  border-top: 1px solid var(--ae-border-subtle);
  background: var(--ae-bg-sunken);
  font-size: 11.5px;
  line-height: 1.45;
  color: var(--ae-text-secondary);
}

.nas-toggle-row {
  width: 100%;
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  padding: 8px 13px;
  border: none;
  border-top: 1px solid var(--ae-border-subtle);
  background: color-mix(in srgb, var(--ae-bg-elevated) 55%, var(--ae-bg-surface));
  color: var(--ae-text-secondary);
  font-size: 11.5px;
  font-weight: 500;
  cursor: pointer;
  text-align: left;
  transition: color 120ms ease, background 120ms ease;
}

.nas-toggle-row:hover:not(:disabled) {
  color: var(--ae-text-primary);
  background: var(--ae-bg-hover);
}

.nas-toggle-row__chevron {
  flex-shrink: 0;
  color: var(--ae-text-muted);
  transition: transform 140ms ease, color 120ms ease;
}

.nas-toggle-row:hover:not(:disabled) .nas-toggle-row__chevron {
  color: var(--ae-text-primary);
}

.nas-toggle-row__chevron--open {
  transform: rotate(90deg);
}

.datastore-footnote {
  margin: -2px 4px 0;
  font-size: 11px;
  line-height: 1.45;
  color: var(--ae-text-muted);
  text-align: center;
}

.callout-text {
  margin: 0;
  font-size: 12px;
  line-height: 1.45;
  color: var(--ae-text-secondary);
}

.alt-signin-row {
  display: flex;
  align-items: center;
  justify-content: center;
  gap: 6px;
  flex-wrap: wrap;
  padding-top: 2px;
}

.alt-signin-label {
  font-size: 11.5px;
  color: var(--ae-text-muted);
}

.alt-signin-pill {
  border: 1px solid var(--ae-border-subtle);
  background: transparent;
  color: var(--ae-text-secondary);
  border-radius: 999px;
  padding: 3px 10px;
  font-size: 11.5px;
  font-weight: 550;
  cursor: pointer;
}

.alt-signin-pill:hover:not(:disabled) {
  border-color: var(--ae-accent-border);
  color: var(--ae-text-primary);
}

.vault-compact-grid {
  display: grid;
  grid-template-columns: repeat(3, minmax(0, 1fr));
  gap: 8px;
}

@media (max-width: 460px) {
  .vault-compact-grid {
    grid-template-columns: 1fr;
  }
}

.vault-chip-card {
  display: flex;
  flex-direction: column;
  gap: 3px;
  padding: 10px 10px;
  border-radius: 10px;
  border: 1px solid var(--ae-border-default);
  background: var(--ae-bg-elevated);
  color: var(--ae-text-primary);
  text-align: left;
  cursor: pointer;
  transition: border-color 140ms ease, background 140ms ease;
}

.vault-chip-card:hover:not(:disabled) {
  border-color: var(--ae-accent-border);
  background: var(--ae-bg-hover);
}

.vault-chip-card__title {
  font-size: 12px;
  font-weight: 600;
}

.vault-chip-card__sub {
  font-size: 10.5px;
  color: var(--ae-text-muted);
}

.step-footer-links {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
}

.mode-toggle {
  display: grid;
  grid-template-columns: 1fr 1fr;
  gap: 4px;
  padding: 3px;
  border-radius: 10px;
  background: var(--ae-bg-sunken);
  border: 1px solid var(--ae-border-subtle);
}

.mode-toggle__btn {
  height: 32px;
  border: none;
  border-radius: 7px;
  background: transparent;
  color: var(--ae-text-muted);
  font-size: 12px;
  font-weight: 560;
  cursor: pointer;
  transition: background 140ms ease, color 140ms ease;
}

.mode-toggle__btn:hover:not(:disabled) {
  color: var(--ae-text-primary);
}

.mode-toggle__btn--active {
  background: var(--ae-bg-elevated);
  color: var(--ae-text-primary);
  box-shadow: 0 1px 3px rgba(0, 0, 0, 0.2);
}

.login-quiet-btn {
  height: 32px;
  padding: 0 10px;
  border: none;
  border-radius: 8px;
  background: transparent;
  color: var(--ae-text-muted);
  font-size: 12px;
  font-weight: 550;
  cursor: pointer;
  transition: color 140ms ease, background 140ms ease;
}

.login-quiet-btn:hover:not(:disabled) {
  color: var(--ae-text-primary);
  background: var(--ae-bg-elevated);
}

.secrets-note {
  display: flex;
  align-items: flex-start;
  gap: 10px;
  padding: 11px 12px;
  border-radius: 10px;
  background: var(--ae-bg-sunken);
  border: 1px solid var(--ae-border-subtle);
  color: var(--ae-text-secondary);
  font-size: 12px;
  line-height: 1.45;
}

.secrets-note--ok {
  background: var(--ae-emerald-bg);
  border-color: var(--ae-emerald-border);
  color: var(--ae-emerald-fg);
}

.option-card {
  width: 100%;
  border-radius: 11px;
  border: 1px solid var(--ae-border-default);
  background: var(--ae-bg-elevated);
  color: var(--ae-text-primary);
  overflow: hidden;
  transition: border-color 140ms ease, background 140ms ease;
}

.option-card--expanded {
  border-color: var(--ae-accent-border);
}

.option-card__head {
  width: 100%;
  display: flex;
  align-items: center;
  gap: 11px;
  padding: 11px 13px;
  border: none;
  background: transparent;
  color: inherit;
  text-align: left;
  cursor: pointer;
}

.option-card__head:hover:not(:disabled) {
  background: var(--ae-bg-hover);
}

.option-card__icon {
  width: 32px;
  height: 32px;
  border-radius: 8px;
  flex-shrink: 0;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  background: var(--ae-accent-primary-soft);
  border: 1px solid var(--ae-accent-border);
  color: var(--ae-accent-primary);
}

.option-card__icon--neutral {
  background: var(--ae-bg-sunken);
  border-color: var(--ae-border-subtle);
  color: var(--ae-text-secondary);
}

.option-card__body {
  flex: 1;
  min-width: 0;
  display: flex;
  flex-direction: column;
  gap: 2px;
}

.option-card__title {
  font-size: 13px;
  font-weight: 600;
  color: var(--ae-text-primary);
}

.option-card__desc {
  font-size: 11.5px;
  color: var(--ae-text-secondary);
}

.option-card__chevron {
  flex-shrink: 0;
  color: var(--ae-text-muted);
}

.option-card__drawer {
  display: flex;
  flex-direction: column;
  gap: 10px;
  padding: 11px 13px 13px;
  border-top: 1px solid var(--ae-border-subtle);
  background: var(--ae-bg-sunken);
}

.login-stack {
  display: flex;
  flex-direction: column;
  gap: 10px;
}

.login-btn {
  width: 100%;
  height: 40px;
  padding: 0 16px;
  border-radius: 10px;
  border: 1px solid var(--ae-border-default);
  background: var(--ae-bg-elevated);
  color: var(--ae-text-primary);
  font-size: 13px;
  font-weight: 560;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  gap: 8px;
  cursor: pointer;
  transition: background 140ms ease, border-color 140ms ease, transform 100ms ease;
}

.login-btn:hover:not(:disabled) {
  border-color: var(--ae-accent-border);
  background: var(--ae-bg-hover);
}

.login-btn:disabled {
  opacity: 0.6;
  cursor: not-allowed;
}

.login-btn--primary {
  background: var(--ae-accent-primary);
  color: var(--ae-text-inverse);
  border-color: transparent;
}

.login-btn--primary:hover:not(:disabled) {
  background: var(--ae-accent-primary-hover);
  border-color: transparent;
}

.login-form,
.login-waiting {
  display: flex;
  flex-direction: column;
  gap: 11px;
}

.login-step-bar {
  display: flex;
  align-items: center;
  justify-content: space-between;
}

.login-back-btn {
  border: none;
  background: transparent;
  color: var(--ae-text-secondary);
  font-size: 12.5px;
  font-weight: 550;
  padding: 4px 0;
  cursor: pointer;
}

.login-back-btn:hover {
  color: var(--ae-text-primary);
}

.login-step-title {
  font-size: 13.5px;
  font-weight: 600;
  color: var(--ae-text-primary);
}

.redirect-chip {
  width: 100%;
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  padding: 8px 10px;
  border-radius: 9px;
  border: 1px solid var(--ae-border-subtle);
  background: var(--ae-bg-sunken);
  color: var(--ae-text-secondary);
  font-size: 11px;
  cursor: pointer;
  text-align: left;
}

.redirect-chip:hover {
  border-color: var(--ae-accent-border);
}

.redirect-chip__url {
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.redirect-chip__tag {
  flex-shrink: 0;
  color: var(--ae-accent-primary);
  font-weight: 600;
}

.login-input {
  height: 40px;
  font-size: 13px;
  border-radius: 10px;
}

@media (max-width: 760px) {
  .login-input {
    font-size: 16px;
  }
}

.waiting-pill {
  display: flex;
  align-items: center;
  justify-content: center;
  gap: 10px;
  padding: 16px 12px;
  border-radius: 10px;
  background: var(--ae-bg-sunken);
  border: 1px solid var(--ae-border-subtle);
  color: var(--ae-text-secondary);
  font-size: 13px;
  font-weight: 550;
}

.waiting-dot {
  width: 8px;
  height: 8px;
  border-radius: 50%;
  background: var(--ae-accent-primary);
  animation: pulse-dot 1.4s ease-in-out infinite;
}

@keyframes pulse-dot {
  0%,
  100% {
    opacity: 0.35;
    transform: scale(0.9);
  }
  50% {
    opacity: 1;
    transform: scale(1.15);
  }
}

.relink-list {
  margin: 0;
  padding: 0;
  list-style: none;
  display: flex;
  flex-direction: column;
  gap: 6px;
}
.relink-list__item {
  display: flex;
  flex-direction: column;
  gap: 2px;
  padding: 9px 11px;
  border-radius: 9px;
  background: var(--ae-bg-elevated);
  border: 1px solid var(--ae-border-default);
}
.relink-list__name {
  font-size: 13px;
  font-weight: 600;
}
.relink-list__label {
  font-size: 11.5px;
  color: var(--ae-text-muted);
}

.access-check {
  display: flex;
  flex-direction: column;
  gap: 8px;
  padding: 10px 12px;
  border-radius: 9px;
  background: var(--ae-rose-bg);
  border: 1px solid var(--ae-rose-border);
  color: var(--ae-rose-fg);
  font-size: 12px;
  line-height: 1.4;
}
.access-check__title {
  margin: 0;
  font-weight: 600;
}
.access-check__sub {
  margin: 0;
}
.access-check__list {
  margin: 0;
  padding-left: 16px;
  display: flex;
  flex-direction: column;
  gap: 6px;
}
.access-check__list li {
  display: flex;
  flex-direction: column;
  gap: 2px;
}
.access-check__name {
  font-weight: 600;
}
.access-check__ref,
.access-check__err {
  font-family: var(--ae-font-mono, ui-monospace, monospace);
  font-size: 11px;
  opacity: 0.85;
  word-break: break-all;
}
.access-check__actions {
  display: flex;
  gap: 10px;
  align-items: center;
}

.login-error {
  padding: 9px 11px;
  border-radius: 9px;
  background: var(--ae-rose-bg);
  border: 1px solid var(--ae-rose-border);
  color: var(--ae-rose-fg);
  font-size: 12px;
  line-height: 1.4;
}
</style>
