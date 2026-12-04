<script setup lang="ts">
import { computed, ref } from 'vue';
import { useRouter } from 'vue-router';
import { useAppStore } from '@/stores/app';
import { useSettingsStore } from '@/stores/settings';
import type { SyncIdentityProvider } from '@/types/protocol';
import AeQrScanner from '@/components/AeQrScanner.vue';
import AeBrandLogo from '@/components/AeBrandLogo.vue';
import {
  getAndroidDeviceInfo,
  isAndroidNativeApp,
  openAuthBrowser,
  triggerHaptic,
} from '@/services/androidBridge';
import {
  loadSavedInfras,
  normalizeEndpointUrl,
  parsePairingPayload,
  probeRemoteInfra,
  removeSavedInfraProfile,
  saveInfraProfile,
  type DetectedAuthMode,
  type RemoteInfraProbeResult,
  type SavedInfraProfile,
} from '@/services/pairing';
import { raceInfraEndpoints } from '@/services/endpointRace';
import {
  createBrokerOAuthStartUrl,
  fetchBrokerProviders,
  type BrokerProvider,
} from '@/services/authBroker';

const router = useRouter();
const app = useAppStore();
const settings = useSettingsStore();

type ConnectMode = 'landing' | 'signin' | 'qr' | 'manual';
type SignInProvider = Exclude<SyncIdentityProvider, 'local'>;

const mode = ref<ConnectMode>('landing');

// Never default to localhost on Android — only prefill if user previously connected a real host
const initialConfiguredUrl =
  settings.setupComplete && settings.serverUrl && !settings.serverUrl.includes('127.0.0.1')
    ? settings.serverUrl
    : '';

const endpointInput = ref(initialConfiguredUrl);
const tokenInput = ref(settings.setupComplete ? settings.authToken || '' : '');
const nameInput = ref('');
const oidcTokenInput = ref('');

// Standard Browser / Chrome Custom Tabs OAuth sign-in state (no internal username/password forms)
const oidcSetupOpen = ref(false);
const manualOptionsOpen = ref(false);
const oidcIssuerUrl = ref('');
const oidcClientId = ref('');
const launchingProvider = ref<SignInProvider | null>(null);
const signInNotice = ref('');

// Connection / probe state
const probing = ref(false);
const connecting = ref(false);
const probeResult = ref<RemoteInfraProbeResult | null>(null);
const connectError = ref('');
const savedInfras = ref<SavedInfraProfile[]>(loadSavedInfras());

const deviceInfo = getAndroidDeviceInfo();
const isNative = isAndroidNativeApp();

const detectedAuthMode = computed<DetectedAuthMode>(
  () => probeResult.value?.authMode ?? (tokenInput.value.trim() ? 'pairing_token' : 'unknown')
);

const canConnect = computed(
  () => normalizeEndpointUrl(endpointInput.value).length > 0 && !connecting.value
);

function openQrMode() {
  connectError.value = '';
  mode.value = 'qr';
  triggerHaptic('tick');
}

function openManualMode() {
  connectError.value = '';
  mode.value = 'manual';
  triggerHaptic('tick');
}

function openSignInMode() {
  connectError.value = '';
  signInNotice.value = '';
  oidcSetupOpen.value = false;
  mode.value = 'signin';
  triggerHaptic('tick');
}

function backToLanding() {
  connectError.value = '';
  signInNotice.value = '';
  oidcSetupOpen.value = false;
  mode.value = 'landing';
  triggerHaptic('tick');
}

async function finalizeAndEnterWorkspace(label?: string, latencyMs?: number) {
  const url = normalizeEndpointUrl(endpointInput.value);
  settings.setServerUrl(url);
  settings.authToken = tokenInput.value.trim();
  settings.setupComplete = true;
  settings.setSimulatedOffline(false);

  savedInfras.value = saveInfraProfile({
    name: label || nameInput.value.trim() || probeResult.value?.name || new URL(url).host,
    url,
    endpoints: probeResult.value?.endpoints,
    token: settings.authToken,
    authMode: probeResult.value?.authMode ?? (settings.authToken ? 'pairing_token' : 'disabled'),
    lastConnectedAt: new Date().toISOString(),
    lastLatencyMs: latencyMs ?? probeResult.value?.latencyMs,
  });

  await app.refreshAll();
  await app.refreshAccountProfile();
  await app.syncSetupBundleNow(true).catch(() => {});
  triggerHaptic('success');
  await router.replace('/');
}

/**
 * Standard OAuth2 + PKCE browser / Chrome Custom Tabs sign-in.
 * - For Google / GitHub / GitLab: uses the live stateless Auto-Entity OAuth broker directly
 *   (zero desktop server URL or QR required!), or the scanned target host if custom-configured.
 * - For OIDC / SSO: opens the custom setup fields (Server URL + OIDC Issuer URL + Client ID)
 *   and launches standard browser OIDC.
 */
async function startBrowserOAuth(provider: SignInProvider) {
  connectError.value = '';
  signInNotice.value = '';

  if (provider === 'oidc' && !oidcSetupOpen.value) {
    oidcSetupOpen.value = true;
    triggerHaptic('tick');
    return;
  }

  triggerHaptic('click');
  launchingProvider.value = provider;
  try {
    const targetUrl = normalizeEndpointUrl(endpointInput.value);

    // Direct stateless PKCE broker flow for Google / GitHub / GitLab (works with zero server URL!)
    if (provider !== 'oidc') {
      const brokerProvider = provider as BrokerProvider;
      const providers = await fetchBrokerProviders();

      if (providers && providers[brokerProvider]) {
        const { authUrl } = await createBrokerOAuthStartUrl(brokerProvider, {
          targetServerUrl: targetUrl || undefined,
        });
        signInNotice.value =
          'Complete sign-in in your browser — Auto-Entity will sync automatically on return.';
        openAuthBrowser(authUrl);
        return;
      }

      // If not enabled on public broker yet, try custom host OAuth if a server URL was provided
      if (!targetUrl) {
        signInNotice.value = `${provider.charAt(0).toUpperCase() + provider.slice(1)} sign-in is not enabled on the public auth broker yet. Use Continue with Google, Scan QR Code, or Manual Input.`;
        triggerHaptic('warning');
        return;
      }
    }

    // Custom OIDC / self-hosted server OAuth flow
    if (!targetUrl) {
      connectError.value = 'Enter your Machine URL for custom OIDC sign-in.';
      triggerHaptic('warning');
      return;
    }
    if (provider === 'oidc' && !oidcIssuerUrl.value.trim()) {
      connectError.value = 'Enter your custom OIDC Issuer URL (e.g. https://auth.yourdomain.com).';
      triggerHaptic('warning');
      return;
    }

    settings.setServerUrl(targetUrl);
    const resp = await fetch(`${targetUrl}/api/v1/account/oauth/start`, {
      method: 'POST',
      headers: {
        'Content-Type': 'application/json',
        Accept: 'application/json',
      },
      body: JSON.stringify({
        provider,
        client_id: provider === 'oidc' && oidcClientId.value.trim() ? oidcClientId.value.trim() : undefined,
        oidc_issuer_url:
          provider === 'oidc' && oidcIssuerUrl.value.trim() ? oidcIssuerUrl.value.trim() : undefined,
        save_client_config:
          provider === 'oidc' && Boolean(oidcClientId.value.trim() || oidcIssuerUrl.value.trim()),
        redirect_base_url: targetUrl,
        mobile_redirect_uri: 'autoentity://auth/callback',
      }),
    });

    const data = (await resp.json().catch(() => ({}))) as {
      ok?: boolean;
      oauth_ready?: boolean;
      auth_url?: string;
      message?: string;
      error?: string;
    };

    if (!resp.ok) {
      connectError.value = data.error || data.message || `Server returned HTTP ${resp.status}`;
      triggerHaptic('deny');
      return;
    }

    if (data.oauth_ready && data.auth_url) {
      signInNotice.value =
        'Complete sign-in in your browser — you will return to Auto-Entity automatically.';
      openAuthBrowser(data.auth_url);
    } else {
      signInNotice.value =
        data.message ||
        `${provider.toUpperCase()} OAuth is not configured on this server yet.`;
      triggerHaptic('warning');
    }
  } catch (err) {
    connectError.value =
      err instanceof Error ? err.message : 'Unable to launch browser sign-in.';
    triggerHaptic('deny');
  } finally {
    launchingProvider.value = null;
  }
}

async function runProbe() {
  connectError.value = '';
  const url = normalizeEndpointUrl(endpointInput.value);
  if (!url) {
    connectError.value = 'Enter a LAN IP, Tailscale/NetBird URL, or scan a QR code.';
    return;
  }
  probing.value = true;
  try {
    const res = await probeRemoteInfra(url, tokenInput.value || oidcTokenInput.value);
    probeResult.value = res;
    if (res.authMode === 'pairing_token' || res.authMode === 'oidc') {
      manualOptionsOpen.value = true;
    }
    if (res.reachable) {
      triggerHaptic('tick');
      if (!nameInput.value.trim() && res.name) {
        nameInput.value = res.name;
      }
    } else {
      triggerHaptic('warning');
    }
  } finally {
    probing.value = false;
  }
}

async function checkHostRequiresAccountLogin(url: string, token?: string): Promise<{
  requiresLogin: boolean;
  provider?: SignInProvider;
  reason?: string;
}> {
  try {
    const headers: Record<string, string> = { Accept: 'application/json' };
    if (token?.trim()) headers.Authorization = `Bearer ${token.trim()}`;
    const resp = await fetch(`${url}/api/v1/account/profile`, { headers });
    if (resp.status === 401 || resp.status === 403) {
      return {
        requiresLogin: true,
        reason: 'This Auto-Entity server requires sign-in before syncing.',
      };
    }
    if (!resp.ok) return { requiresLogin: false };
    const data = (await resp.json()) as {
      profile?: {
        storage_mode?: string;
        linked_accounts?: Array<{ provider?: string; is_primary?: boolean }>;
      };
    };
    const profile = data.profile;
    const primary =
      profile?.linked_accounts?.find((a) => a.is_primary) ?? profile?.linked_accounts?.[0];
    if (profile?.storage_mode === 'account_sync' && primary?.provider) {
      const prov = primary.provider as SignInProvider;
      if (prov === 'google' || prov === 'github' || prov === 'gitlab' || prov === 'oidc') {
        return {
          requiresLogin: true,
          provider: prov,
          reason: `This desktop requires ${prov.toUpperCase()} sign-in to authorize your Android device.`,
        };
      }
    }
  } catch {
    // ignore if endpoint is absent on standalone ae-infra
  }
  return { requiresLogin: false };
}

async function handleQrDetected(raw: string) {
  connectError.value = '';
  signInNotice.value = '';
  const parsed = parsePairingPayload(raw);
  if (!parsed) {
    connectError.value =
      'Unrecognized QR / pairing payload. Expected a Machine URL or autoentity:// link.';
    mode.value = 'manual';
    triggerHaptic('warning');
    return;
  }
  endpointInput.value = parsed.url;
  if (parsed.token) tokenInput.value = parsed.token;
  if (parsed.name) nameInput.value = parsed.name;
  if (parsed.oidcIssuer) oidcIssuerUrl.value = parsed.oidcIssuer;

  const probe = await probeRemoteInfra(parsed.url, parsed.token);
  probeResult.value = probe;

  if (!probe.reachable) {
    connectError.value = probe.error || 'Scanned host is unreachable. Check Wi-Fi or Tailscale.';
    mode.value = 'manual';
    triggerHaptic('warning');
    return;
  }

  if (probe.oidcIssuer) oidcIssuerUrl.value = probe.oidcIssuer;
  if (probe.oidcClientId) oidcClientId.value = probe.oidcClientId;

  // Enforce proper sign-in whenever the desktop/Infra requires OIDC or Account Login
  const authMode = parsed.authMode ?? probe.authMode;
  const accountCheck = await checkHostRequiresAccountLogin(parsed.url, parsed.token);

  if (authMode === 'oidc' || accountCheck.requiresLogin) {
    mode.value = 'signin';
    if (authMode === 'oidc' || accountCheck.provider === 'oidc') {
      oidcSetupOpen.value = true;
    }
    signInNotice.value =
      accountCheck.reason ||
      'This host requires browser sign-in to authorize your Android device.';
    triggerHaptic('warning');
    return;
  }

  if (probe.requiresAuth && !tokenInput.value.trim()) {
    mode.value = 'manual';
    connectError.value = 'This Machine requires a pairing token.';
    triggerHaptic('warning');
    return;
  }

  await connectNow();
}

async function connectNow() {
  connectError.value = '';
  const url = normalizeEndpointUrl(endpointInput.value);
  if (!url) {
    connectError.value = 'Please enter your Machine URL first.';
    return;
  }

  connecting.value = true;
  try {
    const activeToken =
      detectedAuthMode.value === 'oidc'
        ? oidcTokenInput.value.trim() || tokenInput.value.trim()
        : tokenInput.value.trim();

    tokenInput.value = activeToken;
    const probe = await probeRemoteInfra(url, activeToken);
    probeResult.value = probe;

    if (!probe.reachable) {
      connectError.value = probe.error || 'Could not reach this Machine. Check Wi-Fi / Tailscale.';
      triggerHaptic('warning');
      return;
    }

    if (probe.authMode === 'oidc' && !activeToken) {
      if (probe.oidcIssuer) oidcIssuerUrl.value = probe.oidcIssuer;
      if (probe.oidcClientId) oidcClientId.value = probe.oidcClientId;
      mode.value = 'signin';
      oidcSetupOpen.value = true;
      signInNotice.value = 'This Machine requires OIDC browser sign-in to authorize this device.';
      triggerHaptic('warning');
      return;
    }

    const accountCheck = await checkHostRequiresAccountLogin(url, activeToken);
    if (accountCheck.requiresLogin && !activeToken) {
      mode.value = 'signin';
      if (accountCheck.provider === 'oidc') oidcSetupOpen.value = true;
      signInNotice.value =
        accountCheck.reason || 'This Machine requires sign-in to authorize your mobile device.';
      triggerHaptic('warning');
      return;
    }

    await finalizeAndEnterWorkspace(nameInput.value.trim() || probe.name, probe.latencyMs);
    app.addToast(
      'success',
      'Connected to Machine',
      `${nameInput.value.trim() || probe.name} (${probe.latencyMs}ms)`
    );
  } catch (err) {
    connectError.value = err instanceof Error ? err.message : String(err);
    triggerHaptic('deny');
  } finally {
    connecting.value = false;
  }
}

async function quickConnectSaved(profile: SavedInfraProfile) {
  triggerHaptic('click');
  tokenInput.value = profile.token;
  nameInput.value = profile.name;

  // Race Tailscale -> LAN -> Public endpoints in parallel (filtering out unreachable localhost on Android)
  const raceCandidates = (profile.endpoints ?? []).filter(
    (c) => !isAndroidNativeApp() || c.kind !== 'localhost'
  );
  if (raceCandidates.length > 1) {
    connecting.value = true;
    try {
      const race = await raceInfraEndpoints(raceCandidates, profile.token || undefined, 2400, {
        preferTailscale: isAndroidNativeApp(),
      });
      endpointInput.value = race.reachable ? race.url : profile.url;
    } finally {
      connecting.value = false;
    }
  } else {
    endpointInput.value = profile.url;
  }

  await connectNow();
}

function deleteSaved(id: string) {
  triggerHaptic('tick');
  savedInfras.value = removeSavedInfraProfile(id);
}
</script>

<template>
  <div class="connect-page">
    <header class="connect-hero">
      <div class="connect-brand-badge">
        <AeBrandLogo :size="30" />
      </div>
      <div class="connect-hero__copy">
        <h1 class="connect-title">MetroDeck</h1>
        <p class="connect-sub">
          Sign in or pair a Machine over Tailscale, NetBird, or LAN.
        </p>
      </div>
    </header>

    <!-- LANDING MODE: Sign In · Scan QR Code · Manual Input -->
    <section v-show="mode === 'landing'" class="ae-card connect-card">
      <button type="button" class="ae-btn ae-btn--primary primary-cta" @click="openSignInMode">
        <svg viewBox="0 0 20 20" width="18" height="18" fill="none" aria-hidden="true">
          <circle cx="10" cy="6.5" r="3.2" stroke="currentColor" stroke-width="1.65" />
          <path
            d="M3.8 16.5a6.2 6.2 0 0 1 12.4 0"
            stroke="currentColor"
            stroke-width="1.65"
            stroke-linecap="round"
          />
        </svg>
        Sign In
      </button>

      <button type="button" class="ae-btn secondary-cta" @click="openQrMode">
        <svg viewBox="0 0 20 20" width="18" height="18" fill="none" aria-hidden="true">
          <path
            d="M3 7V4.5A1.5 1.5 0 0 1 4.5 3H7M13 3h2.5A1.5 1.5 0 0 1 17 4.5V7M17 13v2.5a1.5 1.5 0 0 1-1.5 1.5H13M7 17H4.5A1.5 1.5 0 0 1 3 15.5V13"
            stroke="currentColor"
            stroke-width="1.7"
            stroke-linecap="round"
          />
          <rect x="6.5" y="6.5" width="3" height="3" rx="0.6" fill="currentColor" />
          <rect x="10.5" y="6.5" width="3" height="3" rx="0.6" fill="currentColor" opacity="0.6" />
          <rect x="6.5" y="10.5" width="3" height="3" rx="0.6" fill="currentColor" opacity="0.6" />
          <rect x="10.5" y="10.5" width="3" height="3" rx="0.6" fill="currentColor" />
        </svg>
        Scan QR Code
      </button>

      <button type="button" class="ae-btn subtle-cta" @click="openManualMode">
        <svg viewBox="0 0 20 20" width="16" height="16" fill="none" aria-hidden="true">
          <path
            d="M3.5 14.5 13.8 4.2a1.7 1.7 0 0 1 2.4 2.4L5.9 16.9 2.5 17.5l1-3Z"
            stroke="currentColor"
            stroke-width="1.55"
            stroke-linejoin="round"
          />
        </svg>
        Connect by URL
      </button>
    </section>

    <!-- SIGN IN MODE: Standard Browser OAuth Provider Rows (Zero Server URL Required!) -->
    <section v-show="mode === 'signin'" class="ae-card connect-card">
      <div class="mode-header">
        <span class="connect-section-title">Sign In</span>
        <button type="button" class="ae-btn ae-btn--sm" @click="backToLanding">
          ← Back
        </button>
      </div>

      <!-- Vertical Stack of Standard Browser OAuth Provider Rows -->
      <div class="provider-rows">
        <!-- Google -->
        <button
          type="button"
          class="provider-row provider-row--google"
          :disabled="launchingProvider !== null"
          @click="startBrowserOAuth('google')"
        >
          <span class="provider-row__icon provider-icon--google" aria-hidden="true">
            <svg viewBox="0 0 24 24" width="20" height="20">
              <path fill="#4285F4" d="M22.56 12.25c0-.78-.07-1.53-.2-2.25H12v4.26h5.92c-.26 1.37-1.04 2.53-2.21 3.31v2.77h3.57c2.08-1.92 3.28-4.74 3.28-8.09z"/>
              <path fill="#34A853" d="M12 23c2.97 0 5.46-.98 7.28-2.66l-3.57-2.77c-.98.66-2.23 1.06-3.71 1.06-2.86 0-5.29-1.93-6.16-4.53H2.18v2.84C3.99 20.53 7.7 23 12 23z"/>
              <path fill="#FBBC05" d="M5.84 14.09c-.22-.66-.35-1.36-.35-2.09s.13-1.43.35-2.09V7.07H2.18C1.43 8.55 1 10.22 1 12s.43 3.45 1.18 4.93l2.85-2.22.81-.62z"/>
              <path fill="#EA4335" d="M12 5.38c1.62 0 3.06.56 4.21 1.64l3.15-3.15C17.45 2.09 14.97 1 12 1 7.7 1 3.99 3.47 2.18 7.07l3.66 2.84c.87-2.6 3.3-4.53 6.16-4.53z"/>
            </svg>
          </span>
          <span class="provider-row__body">
            <span class="provider-row__title">
              {{ launchingProvider === 'google' ? 'Opening Google…' : 'Continue with Google' }}
            </span>
            <span class="provider-row__sub">Sign in via browser · Unified data storage</span>
          </span>
          <span class="provider-row__chev" aria-hidden="true">↗</span>
        </button>

        <!-- GitHub -->
        <button
          type="button"
          class="provider-row provider-row--github"
          :disabled="launchingProvider !== null"
          @click="startBrowserOAuth('github')"
        >
          <span class="provider-row__icon provider-icon--github" aria-hidden="true">
            <svg viewBox="0 0 24 24" width="20" height="20" fill="currentColor">
              <path d="M12 .5C5.65.5.5 5.65.5 12c0 5.08 3.29 9.39 7.86 10.91.58.11.79-.25.79-.56 0-.28-.01-1.02-.02-2-3.2.69-3.88-1.54-3.88-1.54-.52-1.33-1.28-1.69-1.28-1.69-1.05-.71.08-.7.08-.7 1.16.08 1.77 1.19 1.77 1.19 1.03 1.76 2.7 1.25 3.36.96.1-.75.4-1.25.73-1.54-2.55-.29-5.24-1.28-5.24-5.69 0-1.26.45-2.29 1.19-3.1-.12-.29-.52-1.46.11-3.05 0 0 .97-.31 3.18 1.18a11.1 11.1 0 0 1 5.79 0c2.21-1.49 3.18-1.18 3.18-1.18.63 1.59.23 2.76.11 3.05.74.81 1.19 1.84 1.19 3.1 0 4.42-2.69 5.39-5.26 5.68.41.36.78 1.06.78 2.14 0 1.55-.01 2.79-.01 3.17 0 .31.21.67.8.56A11.51 11.51 0 0 0 23.5 12C23.5 5.65 18.35.5 12 .5Z"/>
            </svg>
          </span>
          <span class="provider-row__body">
            <span class="provider-row__title">
              {{ launchingProvider === 'github' ? 'Opening GitHub…' : 'Continue with GitHub' }}
            </span>
            <span class="provider-row__sub">Sign in via browser · Unified data storage</span>
          </span>
          <span class="provider-row__chev" aria-hidden="true">↗</span>
        </button>

        <!-- GitLab -->
        <button
          type="button"
          class="provider-row provider-row--gitlab"
          :disabled="launchingProvider !== null"
          @click="startBrowserOAuth('gitlab')"
        >
          <span class="provider-row__icon provider-icon--gitlab" aria-hidden="true">
            <svg viewBox="0 0 24 24" width="20" height="20">
              <path fill="#E24329" d="m22.65 14.39-1.26-3.89-2.51-7.72a.44.44 0 0 0-.84 0l-2.51 7.72H8.47L5.96 2.78a.44.44 0 0 0-.84 0L2.61 10.5l-1.26 3.89a.88.88 0 0 0 .32.98L12 22.88l10.33-7.51a.88.88 0 0 0 .32-.98Z"/>
              <path fill="#FC6D26" d="M12 22.88 15.53 10.5h5.86L12 22.88Z"/>
              <path fill="#FCA326" d="M21.39 10.5l1.26 3.89a.88.88 0 0 1-.32.98L12 22.88 21.39 10.5Z"/>
              <path fill="#FC6D26" d="M12 22.88 8.47 10.5H2.61L12 22.88Z"/>
              <path fill="#FCA326" d="M2.61 10.5 1.35 14.39a.88.88 0 0 0 .32.98L12 22.88 2.61 10.5Z"/>
            </svg>
          </span>
          <span class="provider-row__body">
            <span class="provider-row__title">
              {{ launchingProvider === 'gitlab' ? 'Opening GitLab…' : 'Continue with GitLab' }}
            </span>
            <span class="provider-row__sub">Sign in via browser · Unified data storage</span>
          </span>
          <span class="provider-row__chev" aria-hidden="true">↗</span>
        </button>

        <!-- OIDC / SSO (Custom Setup) -->
        <button
          type="button"
          class="provider-row provider-row--oidc"
          :class="{ 'provider-row--selected': oidcSetupOpen }"
          :disabled="launchingProvider !== null"
          @click="startBrowserOAuth('oidc')"
        >
          <span class="provider-row__icon provider-icon--oidc" aria-hidden="true">
            <svg viewBox="0 0 24 24" width="20" height="20" fill="none">
              <path d="M12 3 4.5 6.2v5.4c0 4.6 3.2 8.2 7.5 9.4 4.3-1.2 7.5-4.8 7.5-9.4V6.2L12 3Z" stroke="currentColor" stroke-width="1.8" stroke-linejoin="round"/>
              <circle cx="12" cy="11.2" r="2.2" stroke="currentColor" stroke-width="1.7"/>
              <path d="M12 13.4v3" stroke="currentColor" stroke-width="1.7" stroke-linecap="round"/>
            </svg>
          </span>
          <span class="provider-row__body">
            <span class="provider-row__title-row">
              <span class="provider-row__title">Continue with OIDC / SSO</span>
              <span class="provider-custom-badge">Custom setup</span>
            </span>
            <span class="provider-row__sub">Custom OIDC issuer & storage setup</span>
          </span>
          <span class="provider-row__chev" aria-hidden="true">{{ oidcSetupOpen ? '⌄' : '›' }}</span>
        </button>
      </div>

      <!-- Custom OIDC Issuer Config (Browser OAuth, no passwords) -->
      <div v-if="oidcSetupOpen" class="oidc-custom-box">
        <div class="field-group">
          <label class="field-label" for="ae-oidc-host">Machine URL</label>
          <input
            id="ae-oidc-host"
            v-model="endpointInput"
            type="url"
            inputmode="url"
            autocapitalize="off"
            autocomplete="off"
            spellcheck="false"
            class="ae-input"
            placeholder="https://mybox.ts.net or http://192.168.1.50:8420"
          />
        </div>
        <div class="field-group">
          <label class="field-label" for="ae-oidc-issuer">OIDC Issuer URL</label>
          <input
            id="ae-oidc-issuer"
            v-model="oidcIssuerUrl"
            type="url"
            inputmode="url"
            autocapitalize="off"
            spellcheck="false"
            class="ae-input"
            placeholder="https://auth.yourdomain.com"
          />
        </div>
        <div class="field-group">
          <label class="field-label" for="ae-oidc-client">OIDC Client ID (optional)</label>
          <input
            id="ae-oidc-client"
            v-model="oidcClientId"
            type="text"
            autocapitalize="off"
            spellcheck="false"
            class="ae-input"
            placeholder="auto-entity-mobile"
          />
        </div>
        <button
          type="button"
          class="ae-btn ae-btn--primary primary-cta"
          :disabled="launchingProvider !== null"
          @click="startBrowserOAuth('oidc')"
        >
          {{ launchingProvider === 'oidc' ? 'Opening OIDC Browser…' : 'Open Browser Sign-In' }}
        </button>
      </div>

      <p v-if="signInNotice" class="signin-notice">{{ signInNotice }}</p>
      <p v-if="connectError" class="connect-error">{{ connectError }}</p>
    </section>

    <!-- QR SCANNER MODE -->
    <section v-if="mode === 'qr'" class="ae-card connect-card">
      <div class="mode-header">
        <span class="connect-section-title">Scan Pairing QR Code</span>
        <button type="button" class="ae-btn ae-btn--sm" @click="openManualMode">
          Manual Input
        </button>
      </div>
      <AeQrScanner @detected="handleQrDetected" @close="backToLanding" />
    </section>

    <!-- MANUAL INPUT MODE -->
    <section v-show="mode === 'manual'" class="ae-card connect-card">
      <div class="mode-header">
        <span class="connect-section-title">Manual Machine Connection</span>
        <button type="button" class="ae-btn ae-btn--sm" @click="backToLanding">
          ← Back
        </button>
      </div>

      <div class="field-group">
        <label class="field-label" for="ae-mobile-url">Machine or PC URL</label>
        <div class="url-row">
          <input
            id="ae-mobile-url"
            v-model="endpointInput"
            type="url"
            inputmode="url"
            autocapitalize="off"
            autocomplete="off"
            spellcheck="false"
            class="ae-input"
            placeholder="http://192.168.1.50:8420 or https://mybox.ts.net"
            @keydown.enter="runProbe"
          />
          <button
            type="button"
            class="ae-btn"
            :disabled="probing || !endpointInput.trim()"
            @click="runProbe"
          >
            {{ probing ? 'Testing…' : 'Test' }}
          </button>
        </div>
      </div>

      <div
        v-if="probeResult"
        class="probe-banner"
        :class="probeResult.reachable ? 'probe-banner--ok' : 'probe-banner--err'"
      >
        <div class="probe-banner__top">
          <strong>
            {{ probeResult.reachable ? probeResult.name : 'Unreachable' }}
          </strong>
          <span v-if="probeResult.reachable" class="mono probe-latency">
            {{ probeResult.latencyMs }}ms
          </span>
        </div>
        <div class="probe-banner__meta">
          <template v-if="probeResult.reachable">
            <span class="probe-chip">{{ probeResult.kind }}</span>
            <span class="probe-chip">
              auth: {{ probeResult.authMode === 'disabled' ? 'open LAN' : probeResult.authMode }}
            </span>
            <span v-if="probeResult.version" class="probe-chip mono">v{{ probeResult.version }}</span>
          </template>
          <span v-else>{{ probeResult.error }}</span>
        </div>
      </div>

      <div class="manual-options-wrap">
        <button
          type="button"
          class="manual-options-toggle"
          @click="manualOptionsOpen = !manualOptionsOpen"
        >
          <span>{{ manualOptionsOpen ? '▾' : '▸' }}</span>
          <span>Token &amp; nickname</span>
          <span class="muted" style="font-weight: 400">(optional)</span>
        </button>

        <div v-if="manualOptionsOpen" class="manual-options-body">
          <div v-if="detectedAuthMode === 'oidc'" class="field-group">
            <label class="field-label" for="ae-mobile-oidc">
              OIDC Tenant Access Token
              <span v-if="probeResult?.oidcIssuer" class="muted">({{ probeResult.oidcIssuer }})</span>
            </label>
            <input
              id="ae-mobile-oidc"
              v-model="oidcTokenInput"
              type="password"
              class="ae-input"
              placeholder="Paste OIDC JWT / Bearer token"
            />
          </div>

          <div v-else class="field-group">
            <label class="field-label" for="ae-mobile-token">
              Pairing Token
              <span class="muted">
                {{ detectedAuthMode === 'disabled' ? '(optional — open LAN)' : '(if required)' }}
              </span>
            </label>
            <input
              id="ae-mobile-token"
              v-model="tokenInput"
              type="password"
              autocomplete="off"
              class="ae-input"
              placeholder="aei_..."
            />
          </div>

          <div class="field-group">
            <label class="field-label" for="ae-mobile-label">Nickname</label>
            <input
              id="ae-mobile-label"
              v-model="nameInput"
              type="text"
              class="ae-input"
              placeholder="Home PC, Homelab, GPU Box…"
            />
          </div>
        </div>
      </div>

      <p v-if="connectError" class="connect-error">{{ connectError }}</p>

      <button
        type="button"
        class="ae-btn ae-btn--primary primary-cta"
        :disabled="!canConnect"
        @click="connectNow"
      >
        {{ connecting ? 'Connecting & Syncing…' : 'Connect & Sync' }}
      </button>
    </section>

    <!-- Saved Stations Quick Switcher -->
    <section v-if="savedInfras.length > 0" class="ae-card connect-card">
      <div class="connect-section-title">Saved Machines</div>
      <div class="saved-list">
        <div
          v-for="item in savedInfras"
          :key="item.id"
          class="saved-item"
          :class="{ 'saved-item--active': settings.serverUrl === item.url }"
        >
          <button type="button" class="saved-item__main" @click="quickConnectSaved(item)">
            <span class="saved-item__name">{{ item.name }}</span>
            <span class="saved-item__url mono">{{ item.url }}</span>
          </button>
          <span v-if="item.lastLatencyMs !== undefined" class="saved-item__ms mono">
            {{ item.lastLatencyMs }}ms
          </span>
          <button
            type="button"
            class="saved-item__del"
            aria-label="Remove saved Machine"
            @click="deleteSaved(item.id)"
          >
            ✕
          </button>
        </div>
      </div>
    </section>

    <footer v-if="isNative && deviceInfo" class="connect-footer">
      <div class="device-meta mono">
        Android {{ deviceInfo.release }} (API {{ deviceInfo.sdkInt }}) · {{ deviceInfo.manufacturer }} {{ deviceInfo.model }}
      </div>
    </footer>
  </div>
</template>

<style scoped>
.connect-page {
  display: flex;
  flex-direction: column;
  gap: 16px;
  max-width: 520px;
  margin: 0 auto;
  padding: 14px 2px 28px;
}

.manual-options-wrap {
  display: flex;
  flex-direction: column;
  gap: 10px;
  padding-top: 2px;
}

.manual-options-toggle {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  background: transparent;
  border: none;
  padding: 0;
  color: var(--ae-text-muted);
  font-size: 12px;
  font-weight: 600;
  cursor: pointer;
}

.manual-options-body {
  display: flex;
  flex-direction: column;
  gap: 12px;
}

.connect-hero {
  display: flex;
  flex-direction: column;
  align-items: center;
  text-align: center;
  gap: 12px;
  padding: 6px 6px 2px;
}

.connect-brand-badge {
  width: 54px;
  height: 54px;
  border-radius: 16px;
  background: var(--ae-accent-primary-soft);
  border: 1px solid var(--ae-accent-border);
  color: var(--ae-accent-primary);
  display: inline-flex;
  align-items: center;
  justify-content: center;
}

.connect-hero__copy {
  display: flex;
  flex-direction: column;
  gap: 5px;
}

.connect-title {
  margin: 0;
  font-size: 22px;
  font-weight: 700;
  letter-spacing: -0.02em;
}

.connect-sub {
  margin: 0;
  font-size: 13.5px;
  color: var(--ae-text-secondary);
  line-height: 1.45;
  max-width: 340px;
}

.connect-card {
  display: flex;
  flex-direction: column;
  gap: 12px;
  padding: 16px;
}

.mode-header {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
}

.connect-section-title {
  font-size: 14.5px;
  font-weight: 650;
  color: var(--ae-text-primary);
}

.primary-cta,
.secondary-cta {
  width: 100%;
  min-height: 50px;
  font-size: 15px;
  font-weight: 650;
  justify-content: center;
  gap: 9px;
}

.subtle-cta {
  width: 100%;
  min-height: 44px;
  font-size: 13.5px;
  font-weight: 600;
  justify-content: center;
  gap: 8px;
  background: transparent;
  border-color: var(--ae-border-subtle);
  color: var(--ae-text-secondary);
}

/* Branded Provider Sign-In Rows */
.provider-rows {
  display: flex;
  flex-direction: column;
  gap: 10px;
}

.provider-row {
  width: 100%;
  min-height: 62px;
  padding: 11px 14px;
  border-radius: var(--ae-radius-md);
  border: 1px solid var(--ae-border-default);
  background: var(--ae-bg-elevated);
  color: var(--ae-text-primary);
  display: flex;
  align-items: center;
  gap: 12px;
  text-align: left;
  cursor: pointer;
}

.provider-row:active {
  transform: scale(0.985);
}

.provider-row--google {
  border-color: rgba(66, 133, 244, 0.34);
  background: linear-gradient(135deg, rgba(66, 133, 244, 0.09), var(--ae-bg-elevated));
}

.provider-row--github {
  border-color: rgba(244, 246, 250, 0.18);
  background: linear-gradient(135deg, rgba(255, 255, 255, 0.06), var(--ae-bg-elevated));
}

.provider-row--gitlab {
  border-color: rgba(252, 109, 38, 0.34);
  background: linear-gradient(135deg, rgba(252, 109, 38, 0.1), var(--ae-bg-elevated));
}

.provider-row--oidc {
  border-color: rgba(155, 135, 255, 0.36);
  background: linear-gradient(135deg, rgba(155, 135, 255, 0.1), var(--ae-bg-elevated));
}

.provider-row--selected {
  border-color: var(--ae-accent-primary);
  box-shadow: 0 0 0 1px var(--ae-accent-primary);
}

.provider-row__icon {
  width: 38px;
  height: 38px;
  border-radius: 10px;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  flex-shrink: 0;
}

.provider-icon--google {
  background: #ffffff;
}

.provider-icon--github {
  background: #161b22;
  color: #f4f6fa;
  border: 1px solid rgba(255, 255, 255, 0.12);
}

.provider-icon--gitlab {
  background: rgba(252, 109, 38, 0.14);
}

.provider-icon--oidc {
  background: rgba(155, 135, 255, 0.16);
  color: var(--ae-accent-voice);
}

.provider-row__body {
  flex: 1;
  min-width: 0;
  display: flex;
  flex-direction: column;
  gap: 2px;
}

.provider-row__title-row {
  display: flex;
  align-items: center;
  gap: 7px;
  flex-wrap: wrap;
}

.provider-custom-badge {
  font-size: 10px;
  font-weight: 650;
  padding: 2px 6px;
  border-radius: 999px;
  background: rgba(155, 135, 255, 0.16);
  border: 1px solid rgba(155, 135, 255, 0.35);
  color: var(--ae-accent-voice);
  text-transform: uppercase;
  letter-spacing: 0.04em;
}

.provider-row__title {
  font-size: 14.5px;
  font-weight: 650;
  color: var(--ae-text-primary);
}

.provider-row__sub {
  font-size: 11.5px;
  color: var(--ae-text-secondary);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.provider-row__chev {
  font-size: 16px;
  line-height: 1;
  color: var(--ae-text-muted);
  flex-shrink: 0;
}

.oidc-custom-box {
  display: flex;
  flex-direction: column;
  gap: 10px;
  padding-top: 10px;
  border-top: 1px solid var(--ae-border-subtle);
}

.signin-notice {
  margin: 0;
  padding: 9px 11px;
  border-radius: var(--ae-radius-sm);
  background: var(--ae-amber-bg);
  border: 1px solid var(--ae-amber-border);
  color: var(--ae-amber-fg);
  font-size: 12px;
  line-height: 1.45;
}

.field-group {
  display: flex;
  flex-direction: column;
  gap: 5px;
}

.field-label {
  font-size: 12px;
  font-weight: 550;
  color: var(--ae-text-secondary);
}

.url-row {
  display: flex;
  gap: 8px;
}

.url-row .ae-input {
  flex: 1;
  min-width: 0;
  min-height: 44px;
}

.connect-card .ae-input {
  min-height: 44px;
  font-size: 16px;
}

.probe-banner {
  padding: 10px 12px;
  border-radius: var(--ae-radius-sm);
  border: 1px solid;
  display: flex;
  flex-direction: column;
  gap: 6px;
}

.probe-banner--ok {
  background: var(--ae-emerald-bg);
  border-color: var(--ae-emerald-border);
  color: var(--ae-emerald-fg);
}

.probe-banner--err {
  background: var(--ae-rose-bg);
  border-color: var(--ae-rose-border);
  color: var(--ae-rose-fg);
}

.probe-banner__top {
  display: flex;
  align-items: center;
  justify-content: space-between;
  font-size: 13px;
}

.probe-latency {
  font-size: 11.5px;
  opacity: 0.9;
}

.probe-banner__meta {
  display: flex;
  flex-wrap: wrap;
  gap: 6px;
  font-size: 11.5px;
}

.probe-chip {
  padding: 2px 7px;
  border-radius: 999px;
  background: rgba(0, 0, 0, 0.18);
  font-size: 11px;
}

.connect-error {
  margin: 0;
  padding: 9px 11px;
  border-radius: var(--ae-radius-sm);
  background: var(--ae-rose-bg);
  border: 1px solid var(--ae-rose-border);
  color: var(--ae-rose-fg);
  font-size: 12.5px;
}

.saved-list {
  display: flex;
  flex-direction: column;
  gap: 8px;
}

.saved-item {
  display: flex;
  align-items: center;
  gap: 8px;
  padding: 10px 12px;
  border-radius: var(--ae-radius-sm);
  background: var(--ae-bg-sunken);
  border: 1px solid var(--ae-border-subtle);
}

.saved-item--active {
  border-color: var(--ae-accent-border);
  background: var(--ae-accent-primary-soft);
}

.saved-item__main {
  flex: 1;
  min-width: 0;
  text-align: left;
  background: transparent;
  border: 0;
  padding: 0;
  cursor: pointer;
  display: flex;
  flex-direction: column;
  gap: 2px;
}

.saved-item__name {
  font-size: 13.5px;
  font-weight: 600;
  color: var(--ae-text-primary);
}

.saved-item__url {
  font-size: 11.5px;
  color: var(--ae-text-secondary);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.saved-item__ms {
  font-size: 11px;
  color: var(--ae-text-muted);
}

.saved-item__del {
  width: 34px;
  height: 34px;
  border-radius: 8px;
  border: 1px solid transparent;
  background: transparent;
  color: var(--ae-text-muted);
  cursor: pointer;
  display: inline-flex;
  align-items: center;
  justify-content: center;
}

.connect-footer {
  display: flex;
  justify-content: center;
}

.device-meta {
  font-size: 11px;
  color: var(--ae-text-muted);
  text-align: center;
}
</style>
