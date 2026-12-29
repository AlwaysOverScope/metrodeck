<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref, watch } from 'vue';
import { useRoute, useRouter } from 'vue-router';
import { prefetchAllRouteChunks, prefetchRoutePath } from '@/router';
import { useAppStore } from '@/stores/app';
import { useCollabStore } from '@/stores/collab';
import { THEME_PRESET_OPTIONS, useSettingsStore } from '@/stores/settings';
import AeWindowTitlebar, { type FocusArea } from '@/components/AeWindowTitlebar.vue';
import AeProjectTabsBar from '@/components/AeProjectTabsBar.vue';
import AeOutboxDrawer from '@/components/AeOutboxDrawer.vue';
import AeMobileTopBar from '@/components/AeMobileTopBar.vue';
import AeMobileBottomNav from '@/components/AeMobileBottomNav.vue';
import AeMobileQuickFab from '@/components/AeMobileQuickFab.vue';
import AeFirstRunSyncModal from '@/components/AeFirstRunSyncModal.vue';
import AeAuthProgressOverlay from '@/components/AeAuthProgressOverlay.vue';
import AeBootScreen from '@/components/AeBootScreen.vue';
import AeDesktopCoreSetup from '@/components/AeDesktopCoreSetup.vue';
import AeContextMenu from '@/components/AeContextMenu.vue';
import AeCommandPalette from '@/components/AeCommandPalette.vue';
import AePresentationOverlay from '@/components/AePresentationOverlay.vue';
import AeWhatsNewModal from '@/components/AeWhatsNewModal.vue';
import AeProjectDeleteModal from '@/components/AeProjectDeleteModal.vue';
import {
  isTauriRuntime as isTauriShell,
  onCoreStatusChanged,
  openExternalUrl,
} from '@/services/tauriBridge';
import { externalLinkToOpen } from '@/utils/externalLinks';
import {
  isProjectScopedArea,
  nextPathForProjectSwitch,
  shouldRememberPathForProject,
} from '@/utils/projectTabMemory';
import { shouldForceSessionReauth } from '@/utils/sessionExpiry';
import {
  isComputeAccessApproval,
  isMachinesSubRoute,
} from '@/utils/computeJobsBoard';
import MobileConnectView from '@/views/MobileConnectView.vue';
import {
  isAndroidNativeApp,
  openAuthBrowser,
  registerAndroidBackHandler,
  sendMobileNotification,
  subscribeDeepLinks,
  syncAndroidStatusBar,
  triggerHaptic,
  updateAndroidLiveStatus,
} from '@/services/androidBridge';
import { installAndroidSelectionAutoScroll } from '@/services/selectionAutoScroll';
import { parsePairingPayload, saveInfraProfile } from '@/services/pairing';
import {
  bootstrapFromGoogleDrive,
  collectInfraCandidates,
  DesktopNotSetUpError,
  isLocalhostUrl,
  isSafeBearerEndpoint,
  raceInfraEndpoints,
} from '@/services/endpointRace';
import {
  clearPendingPkce,
  consumePendingOAuthCallbackState,
  exchangeBrokerOAuthCode,
  loadPendingPkce,
} from '@/services/authBroker';
import {
  formatServerSwitchConfirmMessage,
  isExpectedOAuthCallbackOrigin,
  isSameHostLoopbackOrBranchServer,
  safeHttpUrl,
} from '@/utils/urlSafety';
import {
  createInitialCloudBundle,
  fetchGoogleUserInfo,
  getFreshCloudSession,
  hydrateAuthSessionsFromDurableStorage,
  pullDriveBundleDirect,
  pushDriveBundleDirect,
} from '@/services/driveSync';
import { durableStorage } from '@/services/storage';

const app = useAppStore();
const settings = useSettingsStore();
const collab = useCollabStore();
const route = useRoute();
const router = useRouter();

const viewportWidth = ref<number>(typeof window !== 'undefined' ? window.innerWidth : 1280);
const isMobileShell = computed(
  () =>
    isAndroidNativeApp() ||
    Boolean(app.platform?.is_mobile) ||
    viewportWidth.value <= 959
);

// Synchronous gate on Android: never flash the main UI before signing in / pairing,
// EXCEPT while checking IndexedDB backup recovery (handles WebView localStorage eviction offline).
const recoveringMobileSession = ref(isAndroidNativeApp() && !settings.setupComplete);
const needsMobileLogin = computed(
  () => isAndroidNativeApp() && !settings.setupComplete && !recoveringMobileSession.value
);

function handleResize() {
  viewportWidth.value = window.innerWidth;
}

const zoomHudVisible = ref(false);
let zoomHudTimer: ReturnType<typeof setTimeout> | null = null;

function flashZoomHud() {
  zoomHudVisible.value = true;
  if (zoomHudTimer) clearTimeout(zoomHudTimer);
  zoomHudTimer = setTimeout(() => {
    zoomHudVisible.value = false;
    zoomHudTimer = null;
  }, 1150);
}

function handleGlobalZoomKeydown(ev: KeyboardEvent) {
  if (isAndroidNativeApp() || ev.altKey) return;
  const isMac =
    typeof navigator !== 'undefined' &&
    /mac/i.test(navigator.platform || navigator.userAgent || '');
  const primaryMod = isMac ? ev.metaKey && !ev.ctrlKey : ev.ctrlKey && !ev.metaKey;
  if (!primaryMod) return;

  if (!ev.shiftKey && (ev.key === '.' || ev.code === 'Period')) {
    ev.preventDefault();
    app.outboxDrawerOpen = !app.outboxDrawerOpen;
    return;
  }

  // Command palette. Matched on `code` as well as `key` so it still fires on layouts where
  // the modifier rewrites the character (and on Dvorak, where KeyK is not 'k').
  if (!ev.shiftKey && (ev.key === 'k' || ev.key === 'K' || ev.code === 'KeyK')) {
    ev.preventDefault();
    ev.stopPropagation();
    app.commandPaletteOpen = !app.commandPaletteOpen;
    return;
  }

  // Presentation / Annotation Overlay (Laser, Draw, Highlight, Arrow, Erase): Cmd/Ctrl + Shift + L
  if (ev.shiftKey && (ev.key === 'l' || ev.key === 'L' || ev.code === 'KeyL')) {
    ev.preventDefault();
    ev.stopPropagation();
    app.presentationOverlayOpen = !app.presentationOverlayOpen;
    return;
  }

  const isZoomIn =
    ev.key === '+' || ev.key === '=' || ev.code === 'Equal' || ev.code === 'NumpadAdd';
  const isZoomOut =
    ev.key === '-' || ev.key === '_' || ev.code === 'Minus' || ev.code === 'NumpadSubtract';
  const isZoomReset =
    ev.key === '0' || ev.code === 'Digit0' || ev.code === 'Numpad0';

  if (!isZoomIn && !isZoomOut && !isZoomReset) return;

  ev.preventDefault();
  ev.stopPropagation();
  if (isZoomIn) {
    settings.zoomIn();
  } else if (isZoomOut) {
    settings.zoomOut();
  } else {
    settings.resetUiZoom();
  }
  flashZoomHud();
}

const mobileKeyboardOpen = ref(false);
let nativeImeVisible = false;
let keyboardBlurTimer: ReturnType<typeof setTimeout> | null = null;

function isEditableTarget(target: EventTarget | null): boolean {
  if (!(target instanceof HTMLElement)) return false;
  if (target.isContentEditable) return true;
  if (target instanceof HTMLTextAreaElement) {
    return !target.disabled && !target.readOnly;
  }
  if (target instanceof HTMLInputElement) {
    if (target.disabled || target.readOnly) return false;
    const nonTextTypes = new Set([
      'button',
      'submit',
      'reset',
      'checkbox',
      'radio',
      'range',
      'file',
      'color',
      'image',
      'hidden',
    ]);
    return !nonTextTypes.has((target.type || 'text').toLowerCase());
  }
  return false;
}

function handleNativeImeVisibility(ev: Event) {
  const visible = Boolean((ev as CustomEvent<boolean>).detail);
  nativeImeVisible = visible;
  if (keyboardBlurTimer) {
    clearTimeout(keyboardBlurTimer);
    keyboardBlurTimer = null;
  }
  if (!isMobileShell.value) {
    mobileKeyboardOpen.value = false;
    return;
  }
  mobileKeyboardOpen.value = visible;
}

function handleEditableFocusIn(ev: FocusEvent) {
  if (!isMobileShell.value) return;
  if (!isEditableTarget(ev.target)) return;
  if (keyboardBlurTimer) {
    clearTimeout(keyboardBlurTimer);
    keyboardBlurTimer = null;
  }
  mobileKeyboardOpen.value = true;
}

function handleEditableFocusOut() {
  if (!isMobileShell.value) {
    mobileKeyboardOpen.value = false;
    return;
  }
  if (keyboardBlurTimer) clearTimeout(keyboardBlurTimer);
  keyboardBlurTimer = setTimeout(() => {
    keyboardBlurTimer = null;
    if (nativeImeVisible) return;
    if (!isEditableTarget(document.activeElement)) {
      mobileKeyboardOpen.value = false;
    }
  }, 90);
}

watch(isMobileShell, (mobile) => {
  if (!mobile) {
    mobileKeyboardOpen.value = false;
  }
});

const mobilePageTransition = ref<'ae-slide-left' | 'ae-slide-right' | 'ae-page-fade'>('ae-page-fade');
const PRIMARY_MOBILE_TAB_ORDER = ['/', '/projects', '/approvals', '/code'];

function primaryMobileTabIndex(path: string): number {
  if (path === '/work') return 0;
  if (path === '/notes' || path === '/notepad') return 1;
  return PRIMARY_MOBILE_TAB_ORDER.indexOf(path);
}

watch(
  () => route.path,
  (toPath, fromPath) => {
    if (!nativeImeVisible && !isEditableTarget(document.activeElement)) {
      mobileKeyboardOpen.value = false;
    }
    if (!isMobileShell.value || !fromPath || toPath === fromPath) return;
    const fromIdx = primaryMobileTabIndex(fromPath);
    const toIdx = primaryMobileTabIndex(toPath);
    if (fromIdx !== -1 && toIdx !== -1 && fromIdx !== toIdx) {
      mobilePageTransition.value = toIdx > fromIdx ? 'ae-slide-left' : 'ae-slide-right';
    } else {
      mobilePageTransition.value = 'ae-page-fade';
    }
  },
  { flush: 'sync' }
);

let unsubDeepLinks: (() => void) | null = null;
let unsubBackHandler: (() => void) | null = null;
let unsubSelectionAutoScroll: (() => void) | null = null;
let driveAutoSyncTimer: ReturnType<typeof setInterval> | null = null;
const notifiedApprovalIds = new Set<string>();
const lastInfraHealth = new Map<string, string>();
let lastUpsEmergency = false;

function startDriveAutoSyncTimer() {
  if (driveAutoSyncTimer !== null) return;
  driveAutoSyncTimer = setInterval(() => {
    if (typeof document !== 'undefined' && document.hidden) return;
    if (needsMobileLogin.value) return;
    if (app.isCloudSyncMode && !app.cloudSyncing) {
      void app.checkCloudProviderForUpdates(false);
    } else if (app.cloudSession) {
      void app.ensureFreshSessionTokens(false).catch(() => null);
      void app.checkCloudProviderForUpdates(false);
    }
  }, 30_000);
}

function stopDriveAutoSyncTimer() {
  if (driveAutoSyncTimer !== null) {
    clearInterval(driveAutoSyncTimer);
    driveAutoSyncTimer = null;
  }
}

let lastHiddenAt = 0;

async function handleVisibilityOrOnlineSync(evt?: Event) {
  const isOnlineEvent = evt?.type === 'online';
  if (typeof document !== 'undefined') {
    document.documentElement.classList.toggle('ae-app-hidden', document.hidden);
    if (document.visibilityState === 'hidden') {
      lastHiddenAt = Date.now();
      stopDriveAutoSyncTimer();
      return;
    }
    startDriveAutoSyncTimer();
  }
  if (needsMobileLogin.value || !app.initialSyncDone) return;
  if (typeof navigator !== 'undefined' && navigator.onLine === false) return;
  const awayMs = lastHiddenAt > 0 ? Date.now() - lastHiddenAt : 0;
  // Short desktop alt-tabs (<10s) while live SSE is already connected should not trigger a
  // 25-request full refresh + 3 wake follow-up sweeps.
  const isShortHealthyTabSwitch =
    !isOnlineEvent && awayMs > 0 && awayMs < 10_000 && app.syncState === 'live_sse';
  if (app.isCloudSyncMode && !app.cloudSyncing) {
    app.handleForegroundResume();
    if (!isShortHealthyTabSwitch) {
      void app.checkCloudProviderForUpdates(false);
    }
  } else {
    if (app.cloudSession || settings.authToken) {
      await app.ensureFreshSessionTokens(false).catch(() => null);
    }
    if (app.isClientCloudNotesActive && !isShortHealthyTabSwitch) {
      void app.checkCloudProviderForUpdates(false);
    }
    if (!settings.simulatedOffline) {
      app.handleForegroundResume();
      if (!isShortHealthyTabSwitch) {
        void app.refreshAll(true);
      }
      if (isOnlineEvent || awayMs >= 20_000 || app.syncState !== 'live_sse') {
        scheduleWakeFollowUpRefreshes();
      }
    }
  }
}

// Right after waking from sleep, Wi-Fi and Tailscale take a few seconds to reconnect, so the
// first refresh can come back without remote sessions. Without polling the list would then stay
// that way until something else changed, so refresh again a few times while the network settles.
const WAKE_FOLLOW_UP_DELAYS_MS = [4000, 12000, 30000];
let wakeFollowUpTimers: ReturnType<typeof setTimeout>[] = [];
function scheduleWakeFollowUpRefreshes() {
  wakeFollowUpTimers.forEach(clearTimeout);
  wakeFollowUpTimers = WAKE_FOLLOW_UP_DELAYS_MS.map((delay) =>
    setTimeout(() => {
      if (typeof document !== 'undefined' && document.visibilityState === 'hidden') return;
      if (settings.simulatedOffline) return;
      void app.refreshAll(true);
    }, delay)
  );
}

function handleWindowFocusSync() {
  if (needsMobileLogin.value || !app.initialSyncDone) return;
  if (typeof navigator !== 'undefined' && navigator.onLine === false) return;
  if (app.isClientCloudNotesActive && !app.cloudSyncing) {
    void app.checkCloudProviderForUpdates(false);
  }
}
const firstRunDismissed = ref<boolean>(
  typeof sessionStorage !== 'undefined' && sessionStorage.getItem('ae_first_run_dismissed') === '1'
);

// Desktop first launch: install, start and connect to the bundled local Core daemon
// before anything else renders (including the sign-in picker). Remembered per machine.
const CORE_SETUP_KEY = 'md_desktop_core_setup_done_v1';
const coreSetupDone = ref<boolean>(
  typeof localStorage !== 'undefined' && localStorage.getItem(CORE_SETUP_KEY) === '1'
);
const showCoreSetup = computed(
  () =>
    !coreSetupDone.value &&
    isTauriShell() &&
    !isAndroidNativeApp() &&
    !app.platform?.is_mobile &&
    isLocalhostUrl(settings.serverUrl)
);
function finishCoreSetup() {
  coreSetupDone.value = true;
  if (typeof localStorage !== 'undefined') localStorage.setItem(CORE_SETUP_KEY, '1');
  if (!needsMobileLogin.value) {
    void app.init();
  }
}
function useRemoteInsteadOfCore() {
  finishCoreSetup();
  manualLoginModalOpen.value = false;
  app.clearLoginModalRequest();
  void router.push('/setup');
}

const showBootScreen = computed(
  () => !showCoreSetup.value && !app.initialSyncDone && route.path !== '/connect'
);

// Signed in, but either the daemon rejected our bearer/device session (401) OR the primary
// cloud account's sync token expired/was revoked: boot the user to Sign-In so they never sit
// in a silently failing workspace. Preserves all local & synced data until they sign back in.
const primarySessionExpired = computed(() => app.primaryAccountSessionExpired);

const sessionExpiredGate = computed(() =>
  shouldForceSessionReauth({
    showCoreSetup: showCoreSetup.value,
    initialSyncDone: app.initialSyncDone,
    syncAuthExpired: app.syncAuthExpired,
    primaryAccountExpired: primarySessionExpired.value,
    cloudSyncAuthExpired: app.cloudSyncAuthExpired,
  })
);

watch(
  sessionExpiredGate,
  (expired) => {
    if (expired) {
      firstRunDismissed.value = false;
      if (typeof sessionStorage !== 'undefined') {
        sessionStorage.removeItem('ae_first_run_dismissed');
      }
    }
  },
  { immediate: true }
);

const showFirstRunModal = computed(
  () =>
    !showCoreSetup.value &&
    app.initialSyncDone &&
    !isMobileShell.value &&
    !firstRunDismissed.value &&
    Boolean(app.accountProfile) &&
    app.accountProfile?.onboarding_completed === false
);

// Keep the first-run modal mounted through its post-sign-in "Connect Secrets" step
// even after OAuth flips `onboarding_completed` to true — UNLESS `onboarding_completed`
// turns `true` before the user interacted with the modal (e.g. live daemon profile arriving
// after an early/cached snapshot).
const firstRunLatched = ref(false);
const firstRunUserInteracted = ref(false);
watch(
  showFirstRunModal,
  (isOpen) => {
    if (isOpen) firstRunLatched.value = true;
  },
  { immediate: true }
);

watch(
  () => app.accountProfile?.onboarding_completed,
  (completed) => {
    if (
      completed === true &&
      firstRunLatched.value &&
      !firstRunUserInteracted.value &&
      app.oauthFlow.phase === 'idle'
    ) {
      firstRunLatched.value = false;
    }
  }
);

const manualLoginModalOpen = ref(false);

function handleOpenAccountFromTitlebar() {
  manualLoginModalOpen.value = true;
}

function dismissFirstRunModal() {
  firstRunLatched.value = false;
  firstRunUserInteracted.value = false;
  manualLoginModalOpen.value = false;
  app.clearLoginModalRequest();
  firstRunDismissed.value = true;
  if (typeof sessionStorage !== 'undefined') {
    sessionStorage.setItem('ae_first_run_dismissed', '1');
  }
}

/**
 * Each project remembers the tab it was left on.
 *
 * Switching projects used to keep whatever tab was open, so choosing Notes for one project meant
 * every project opened on Notes. Watched here rather than wired into the project switcher,
 * because a project can also change from the project list, the command palette, a deep link or a
 * sync restore — and all of those should behave the same.
 *
 * Only project-scoped areas are recorded, so Settings can never become a project's remembered
 * tab. Switching project from Settings therefore leaves you in Settings.
 */
function rememberCurrentTab(projectId: string | null | undefined) {
  if (
    shouldRememberPathForProject({ area: route.meta?.area, path: route.path, projectId })
  ) {
    settings.rememberProjectRoute(projectId, route.path);
  }
}

// Deliberately keyed on the PATH alone, not on the active project as well. A combined watcher
// also fires when the project changes, recording the outgoing project's tab against the incoming
// one — which overwrites the very value the switch below is about to read, leaving the whole
// feature a no-op.
watch(() => route.path, () => rememberCurrentTab(settings.activeProjectId), { immediate: true });

watch(
  () => settings.activeProjectId,
  (projectId, prevProjectId) => {
    if (!projectId || projectId === prevProjectId) return;
    const target = nextPathForProjectSwitch({
      currentIsProjectScoped: isProjectScopedArea(route.meta?.area),
      currentPath: route.path,
      rememberedPath: settings.lastRouteByProject[projectId],
    });
    if (target) {
      void router.push(target);
      return;
    }
    // Staying put is still a position worth recording, or a project first visited while already
    // on a tab would have no memory of it and would not restore on the way back.
    rememberCurrentTab(projectId);
  }
);

/**
 * Open `target="_blank"` links ourselves.
 *
 * The desktop webview has no tab to open one in and no new-window handler, so every such anchor
 * was simply dead — including every URL in a chat message. Delegated from the document rather
 * than wired per anchor: there were 24 of them across 8 files, and a link added tomorrow should
 * work without anyone remembering this.
 *
 * `externalLinkToOpen` decides what is safe to take over; bubble phase, so a handler closer to
 * the element (Android's browser hand-off, a file chip opening an editor) gets it first and this
 * sees `defaultPrevented`.
 */
function handleExternalLinkClick(ev: MouseEvent) {
  const anchor = (ev.target as HTMLElement | null)?.closest?.('a[href]') as
    | HTMLAnchorElement
    | null;
  if (!anchor) return;
  const url = externalLinkToOpen({
    href: anchor.getAttribute('href'),
    target: anchor.getAttribute('target'),
    defaultPrevented: ev.defaultPrevented,
    button: ev.button,
  });
  if (!url) return;
  ev.preventDefault();
  void openExternalUrl(url);
}

onMounted(() => {
  if (typeof document !== 'undefined') {
    document.addEventListener('click', handleExternalLinkClick);
  }
});

onBeforeUnmount(() => {
  if (typeof document !== 'undefined') {
    document.removeEventListener('click', handleExternalLinkClick);
  }
});

// Menu bar / tray changed Core (start, stop, Host mode): resync the window.
let unlistenCoreStatus: (() => void) | null = null;
onMounted(() => {
  void onCoreStatusChanged((error) => {
    if (error) app.addToast('danger', 'MetroDeck Core', error);
    void app.refreshAll(true);
  }).then((un) => {
    unlistenCoreStatus = un;
  });
});

function normalizeOriginOrUrl(raw: string): string {
  try {
    return new URL(raw).origin.toLowerCase();
  } catch {
    return raw.trim().replace(/\/+$/, '').toLowerCase();
  }
}

interface PendingDeepLinkConfirm {
  title: string;
  message: string;
  targetOrigin: string;
  resolve: (accepted: boolean) => void;
}
const pendingDeepLinkConfirm = ref<PendingDeepLinkConfirm | null>(null);

function resolveDeepLinkConfirm(accepted: boolean) {
  const current = pendingDeepLinkConfirm.value;
  pendingDeepLinkConfirm.value = null;
  current?.resolve(accepted);
}

function confirmDeepLinkServerChange(
  targetUrl: string,
  sourceLabel: string,
  opts?: { alwaysConfirm?: boolean; name?: string; trustedExpectedUrl?: string }
): Promise<boolean> {
  const safe = safeHttpUrl(targetUrl);
  if (!safe) {
    triggerHaptic('deny');
    app.addToast('danger', 'Invalid Server URL', 'Rejected deep link with unsupported URL scheme.');
    return Promise.resolve(false);
  }
  const currentNorm = normalizeOriginOrUrl(settings.serverUrl);
  const targetNorm = normalizeOriginOrUrl(safe);
  const expectedNorm = opts?.trustedExpectedUrl
    ? normalizeOriginOrUrl(opts.trustedExpectedUrl)
    : '';
  if (
    !opts?.alwaysConfirm &&
    (currentNorm === targetNorm || (expectedNorm && expectedNorm === targetNorm))
  ) {
    return Promise.resolve(true);
  }
  const message = formatServerSwitchConfirmMessage(safe, sourceLabel, { name: opts?.name });
  if (!message) return Promise.resolve(false);
  // Use an in-app modal instead of `window.confirm()` because Android & Tauri WebViews
  // silently suppress or return `false` for synchronous JS confirm dialogs inside deep links.
  if (pendingDeepLinkConfirm.value) {
    pendingDeepLinkConfirm.value.resolve(false);
  }
  return new Promise<boolean>((resolve) => {
    pendingDeepLinkConfirm.value = {
      title: `Confirm ${sourceLabel}`,
      message,
      targetOrigin: targetNorm,
      resolve,
    };
  });
}

onMounted(async () => {
  window.addEventListener('resize', handleResize);
  window.addEventListener('keydown', handleGlobalZoomKeydown, true);
  window.addEventListener('online', handleVisibilityOrOnlineSync);
  window.addEventListener('focus', handleWindowFocusSync);
  window.addEventListener('ae-ime-visibility', handleNativeImeVisibility);
  document.addEventListener('visibilitychange', handleVisibilityOrOnlineSync);
  document.addEventListener('focusin', handleEditableFocusIn, true);
  document.addEventListener('focusout', handleEditableFocusOut, true);
  void settings.applyUiZoom();
  if (isMobileShell.value && (window as unknown as { __aeImeVisible?: boolean }).__aeImeVisible) {
    nativeImeVisible = true;
    mobileKeyboardOpen.value = true;
  }
  if (typeof document === 'undefined' || document.visibilityState !== 'hidden') {
    startDriveAutoSyncTimer();
  }
  // Warm every lazy view once the first paint has settled so tab switches never block on a chunk.
  setTimeout(() => prefetchAllRouteChunks(), 1200);
  const activePreset =
    THEME_PRESET_OPTIONS.find((p) => p.id === settings.themePreset) ?? THEME_PRESET_OPTIONS[0];
  syncAndroidStatusBar(
    settings.theme,
    settings.theme === 'dark' ? activePreset.darkBg : activePreset.lightBg
  );

  if (isMobileShell.value) {
    unsubSelectionAutoScroll = installAndroidSelectionAutoScroll();
  }
  if (isAndroidNativeApp()) {
    unsubBackHandler = registerAndroidBackHandler(() => {
      // Allow active prompt composers to clear drafted text before closing modals/navigating
      const clearEv = new CustomEvent('ae-android-back-clear-prompt', { cancelable: true });
      window.dispatchEvent(clearEv);
      if (clearEv.defaultPrevented) {
        return true;
      }
      if (pendingDeepLinkConfirm.value) {
        resolveDeepLinkConfirm(false);
        return true;
      }
      if (app.oauthFlow.phase !== 'idle') {
        if (app.oauthFlow.phase === 'waiting_browser' || app.oauthFlow.phase === 'error') {
          cancelOAuthFlow();
        }
        return true;
      }
      if (app.outboxDrawerOpen) {
        app.outboxDrawerOpen = false;
        return true;
      }
      if (manualLoginModalOpen.value) {
        manualLoginModalOpen.value = false;
        return true;
      }
      // Let active views close open modals/sheets/popovers via synthetic Escape first
      const modalOpen = Boolean(
        document.querySelector(
          '.ae-modal-backdrop, .modal-backdrop, .fab-backdrop, .drawer-scrim, .ctx-backdrop, .sheet-backdrop, .t3-lightbox, .ae-scrim, .more-backdrop, .plist-popover, .mobile-rail-scrim, .mobile-project-modal-backdrop, .vault-mobile-scrim, .runs-mobile-scrim, .sf-backdrop, .sf-modal-overlay'
        )
      );
      if (modalOpen) {
        window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
        return true;
      }
      // Let drill-down views (e.g. Terminals, Code Reviews) step back one level before leaving the route
      const stepBackEv = new CustomEvent('ae-android-back-step', { cancelable: true });
      window.dispatchEvent(stepBackEv);
      if (stepBackEv.defaultPrevented) {
        return true;
      }
      if (route.path !== '/' && route.path !== '/work' && route.path !== '/connect') {
        if (window.history.length > 1) {
          router.back();
        } else {
          void router.replace('/');
        }
        return true;
      }
      return false;
    });
  }

  unsubDeepLinks = subscribeDeepLinks((link) => {
    // Return-to-app deep link from local Android CLI OAuth loopback relay (Claude Code / Codex / AGY)
    if (/^metrodeck:\/\/oauth-cli-callback/i.test(link)) {
      triggerHaptic('tick');
      return;
    }

    // Handle standard browser OAuth callback:
    // 1) Direct stateless broker PKCE callback: metrodeck://auth/callback?code=...&state=...
    // 2) Daemon-mediated callback: metrodeck://auth/callback?status=ok&provider=...&url=...&state=...
    if (/^metrodeck:\/\/auth\/callback/i.test(link)) {
      try {
        const u = new URL(link);
        const err = u.searchParams.get('error');
        const status = u.searchParams.get('status');
        const stateParam = u.searchParams.get('state')?.trim() || '';
        if (err || (status && status !== 'ok')) {
          const pendingPkce = loadPendingPkce();
          const pkceMatched = Boolean(pendingPkce && stateParam && pendingPkce.state === stateParam);
          const daemonCheck = pkceMatched ? { valid: false } : consumePendingOAuthCallbackState(stateParam);
          if (pkceMatched) clearPendingPkce();
          if (!pkceMatched && !daemonCheck.valid) {
            return;
          }
          triggerHaptic('deny');
          const msg = err || 'OAuth authentication was cancelled.';
          app.failOAuthFlow(msg);
          app.addToast('danger', 'Sign-In Failed', msg);
          return;
        }

        // Case 1: Direct stateless PKCE broker callback (`?code=...&state=...`)
        if (u.searchParams.get('code')) {
          const pendingPkce = loadPendingPkce();
          if (!pendingPkce || !stateParam || pendingPkce.state !== stateParam) {
            triggerHaptic('deny');
            app.addToast(
              'danger',
              'Sign-In Rejected',
              'Unsolicited or expired OAuth callback ignored.'
            );
            return;
          }
          app.advanceOAuthFlow(
            'exchanging',
            'Completing sign-in…',
            'Verifying your credentials with MetroDeck Auth.'
          );
          void (async () => {
            try {
              const tokens = await exchangeBrokerOAuthCode(link);
              // Never fall back to Google Drive accessToken as a MetroDeck daemon Bearer credential.
              const authBearer = tokens.idToken || '';

              // If a specific host was targeted (e.g., scanned QR requiring login or signing in from
              // /connect with a configured serverUrl), validate its scheme (from our verified PKCE
              // session) and ALWAYS persist Google's refreshToken / cloudSession first so mobile
              // stays signed in and can auto-refresh + enroll a rotating device session.
              if (tokens.targetServerUrl) {
                const safeTarget = safeHttpUrl(tokens.targetServerUrl);
                if (!safeTarget) {
                  triggerHaptic('deny');
                  app.addToast(
                    'danger',
                    'Invalid Server URL',
                    'Rejected OAuth target with unsupported URL scheme.'
                  );
                  app.clearOAuthFlow();
                  return;
                }
                let googleUserInfo: { email?: string; name?: string } | null = null;
                if (tokens.provider === 'google' && tokens.accessToken) {
                  googleUserInfo = await fetchGoogleUserInfo(tokens.accessToken).catch(() => null);
                  app.setCloudSession({
                    provider: 'google',
                    accessToken: tokens.accessToken,
                    refreshToken: tokens.refreshToken,
                    idToken: tokens.idToken,
                    expiresAt: Date.now() + (tokens.expiresIn ?? 3500) * 1000,
                    email: googleUserInfo?.email,
                    displayName: googleUserInfo?.name,
                  });
                }
                app.advanceOAuthFlow(
                  'connecting',
                  'Connecting to your Machine…',
                  `Attaching to ${new URL(safeTarget).host}.`,
                  tokens.provider
                );
                if (normalizeOriginOrUrl(safeTarget) !== normalizeOriginOrUrl(settings.serverUrl)) {
                  settings.clearAuthToken();
                }
                settings.setServerUrl(safeTarget);
                settings.authToken = authBearer;
                settings.setupComplete = true;
                settings.setSimulatedOffline(false);
                saveInfraProfile({
                  name: new URL(safeTarget).host,
                  url: safeTarget,
                  token: authBearer,
                  authMode: 'oidc',
                  lastConnectedAt: new Date().toISOString(),
                });
                void app.maybeEnrollDeviceSession(safeTarget, authBearer).catch(() => null);
                if (tokens.provider === 'google' && tokens.accessToken) {
                  await app.syncLinkedGoogleTokensQuietly({
                    provider: 'google',
                    email: googleUserInfo?.email ?? null,
                    display_name: googleUserInfo?.name ?? googleUserInfo?.email ?? null,
                    access_token: tokens.accessToken,
                    refresh_token: tokens.refreshToken ?? null,
                    id_token: tokens.idToken ?? null,
                    expires_in: tokens.expiresIn ?? null,
                    make_primary: true,
                  });
                }
                triggerHaptic('success');
                app.addToast('success', `Signed in with ${tokens.provider}`, safeTarget);
                await app.refreshAll();
                await app.refreshAccountProfile();
                await app.refreshStorageStatus().catch(() => null);
                await app.syncSetupBundleNow(true).catch(() => {});
                await router.replace('/');
                app.clearOAuthFlow();
                return;
              }

              // Serverless-first Google Drive appDataFolder sync + optional LAN -> Tailscale -> Public Infra attach
              if (tokens.provider === 'google') {
                app.advanceOAuthFlow(
                  'syncing',
                  'Syncing your workspace…',
                  'Loading your account and synced Machines from Google Drive.',
                  'google'
                );
                const userInfo = await fetchGoogleUserInfo(tokens.accessToken);
                app.setCloudSession({
                  provider: 'google',
                  accessToken: tokens.accessToken,
                  refreshToken: tokens.refreshToken,
                  idToken: tokens.idToken,
                  expiresAt: Date.now() + (tokens.expiresIn ?? 3500) * 1000,
                  email: userInfo?.email,
                  displayName: userInfo?.name,
                });

                let bundle;
                try {
                  const pulled = await pullDriveBundleDirect();
                  bundle = pulled.bundle;
                  app.desktopSetupMissing = false;
                } catch (pullErr) {
                  if (pullErr instanceof DesktopNotSetUpError) {
                    app.desktopSetupMissing = true;
                    bundle = createInitialCloudBundle({
                      email: userInfo?.email,
                      displayName: userInfo?.name,
                      clientId: settings.clientId,
                      deviceName: 'Android Device',
                      theme: settings.theme,
                    });
                    void pushDriveBundleDirect(bundle).catch(() => {});
                  } else {
                    throw pullErr;
                  }
                }

                app.hydrateFromCloudBundle(bundle);
                settings.authToken = authBearer;
                settings.setupComplete = true;
                settings.setSimulatedOffline(false);

                // Race any synced Infras in parallel without blocking entry if PC is off / no port-forward
                let attachedDaemonName: string | null = null;
                let attachedInfraName: string | null = null;
                let attachedKind: string | null = null;
                let attachedMs: number | null = null;
                const infras = bundle.managed_infras ?? [];
                if (infras.length > 0) {
                  app.advanceOAuthFlow(
                    'connecting',
                    'Connecting to your Machine…',
                    'Finding the fastest route over Tailscale, NetBird, or LAN.',
                    'google'
                  );
                }
                const preferTailscale = isAndroidNativeApp();
                const keepDesktopLocalDaemon =
                  isTauriShell() &&
                  !isAndroidNativeApp() &&
                  isLocalhostUrl(settings.serverUrl) &&
                  (await app.checkDaemonHealth('http://127.0.0.1:8420')).ok;
                for (const infra of infras) {
                  const candidates = collectInfraCandidates(infra).filter(
                    (c) => c.kind !== 'localhost'
                  );
                  if (candidates.length === 0) continue;
                  const race = await raceInfraEndpoints(candidates, authBearer || undefined, 2200, {
                    preferTailscale,
                  });
                  if (race.reachable) {
                    app.infraLiveEndpoints[infra.id] = {
                      url: race.url,
                      kind: race.kind,
                      latencyMs: race.latencyMs,
                      online: true,
                      isDaemon: race.isDaemon,
                      version: typeof race.info?.version === 'string' ? race.info.version : undefined,
                    };
                    if (!attachedInfraName) {
                      attachedInfraName = infra.name;
                      attachedKind = race.kind;
                      attachedMs = race.latencyMs;
                    }
                    // Only point settings.serverUrl at a core ae-daemon (/api/v1/*); never at standalone ae-infra (:8430),
                    // and never hijack Desktop Tauri off a healthy local daemon (127.0.0.1:8420).
                    if (race.isDaemon && !attachedDaemonName) {
                      if (!keepDesktopLocalDaemon) {
                        settings.setServerUrl(race.url);
                      }
                      attachedDaemonName = infra.name;
                      saveInfraProfile({
                        name: infra.name,
                        url: race.url,
                        endpoints: candidates,
                        token: authBearer,
                        authMode: infra.auth_mode,
                        lastConnectedAt: new Date().toISOString(),
                        lastLatencyMs: race.latencyMs,
                      });
                    }
                  }
                }

                triggerHaptic('success');
                if (attachedDaemonName) {
                  app.addToast(
                    'success',
                    `Connected via ${attachedKind?.toUpperCase() ?? 'Machine'}`,
                    `${attachedDaemonName}${attachedMs !== null ? ` (${attachedMs}ms)` : ''}`
                  );
                  await app.refreshAll();
                  await app.refreshAccountProfile();
                  await app.syncSetupBundleNow(true).catch(() => {});
                } else if (attachedInfraName) {
                  app.addToast(
                    'success',
                    `Signed in · ${attachedInfraName} online`,
                    `Reachable via ${attachedKind?.toUpperCase() ?? 'Tailscale'}${attachedMs !== null ? ` (${attachedMs}ms)` : ''}`
                  );
                } else if (app.desktopSetupMissing) {
                  app.addToast(
                    'info',
                    'Signed in with Google Drive',
                    'Workspace ready · Pair a desktop or homelab anytime'
                  );
                } else {
                  app.addToast(
                    'success',
                    'Signed in via Google Drive',
                    `${bundle.projects.length} projects synced · No Machine online right now.`
                  );
                }

                await router.replace('/');
                app.clearOAuthFlow();
                return;
              }

              app.clearOAuthFlow();
              app.addToast(
                'info',
                `Signed in with ${tokens.provider}`,
                'Scan a QR code or enter your Machine URL to attach your workspace.'
              );
            } catch (brokerErr) {
              if (brokerErr instanceof DesktopNotSetUpError) {
                triggerHaptic('success');
                settings.setupComplete = true;
                app.addToast(
                  'info',
                  'Signed in with Google Drive',
                  'Workspace ready · Pair a desktop or homelab anytime'
                );
                await router.replace('/');
                app.clearOAuthFlow();
                return;
              }
              triggerHaptic('deny');
              const errMsg = brokerErr instanceof Error ? brokerErr.message : String(brokerErr);
              app.failOAuthFlow(errMsg);
              app.addToast('danger', 'Sign-In Failed', errMsg);
            }
          })();
          return;
        }

        // Case 2: Daemon-mediated callback (`?status=ok&provider=...&url=...&state=...`)
        const stateCheck = consumePendingOAuthCallbackState(stateParam);
        if (!stateCheck.valid) {
          triggerHaptic('deny');
          app.addToast(
            'danger',
            'Sign-In Rejected',
            'Unsolicited or expired OAuth callback ignored.'
          );
          app.clearOAuthFlow();
          return;
        }

        const hostUrl = u.searchParams.get('url')?.trim();
        const token = u.searchParams.get('token')?.trim();
        const googleAccessToken =
          u.searchParams.get('google_access_token')?.trim() ||
          u.searchParams.get('access_token')?.trim();
        const oidcIdToken =
          u.searchParams.get('oidc_id_token')?.trim() ||
          u.searchParams.get('id_token')?.trim();
        const email = u.searchParams.get('email')?.trim();
        const provider = u.searchParams.get('provider')?.trim() || 'OAuth';

        // Zero-config Google Drive appDataFolder bootstrap + Multi-Endpoint Race (LAN -> Tailscale -> Public)
        if (!hostUrl && googleAccessToken && provider.toLowerCase() === 'google') {
          app.advanceOAuthFlow(
            'syncing',
            'Syncing your workspace…',
            'Loading synced Machines from Google Drive.',
            provider
          );
          void (async () => {
            try {
              const boot = await bootstrapFromGoogleDrive(googleAccessToken, oidcIdToken);
              const winnerUrl = boot.race?.reachable
                ? boot.race.url
                : boot.winningInfra?.endpoint;
              if (!winnerUrl) {
                app.clearOAuthFlow();
                app.addToast(
                  'warning',
                  'Signed in, no reachable Machine yet',
                  'Enable Host This Machine on your desktop or add a Machine.'
                );
                return;
              }
              const safeWinnerUrl = safeHttpUrl(winnerUrl);
              if (!safeWinnerUrl) {
                triggerHaptic('deny');
                app.clearOAuthFlow();
                return;
              }
              app.advanceOAuthFlow(
                'connecting',
                'Connecting to your Machine…',
                boot.winningInfra?.name || safeWinnerUrl,
                provider
              );
              if (normalizeOriginOrUrl(safeWinnerUrl) !== normalizeOriginOrUrl(settings.serverUrl)) {
                settings.clearAuthToken();
              }
              settings.setServerUrl(safeWinnerUrl);
              settings.authToken = oidcIdToken || token || '';
              settings.setupComplete = true;
              settings.setSimulatedOffline(false);
              if (boot.winningInfra) {
                saveInfraProfile({
                  name: boot.winningInfra.name,
                  url: winnerUrl,
                  endpoints: collectInfraCandidates(boot.winningInfra),
                  token: settings.authToken,
                  authMode: boot.winningInfra.auth_mode,
                  lastConnectedAt: new Date().toISOString(),
                  lastLatencyMs: boot.race?.latencyMs,
                });
              }
              triggerHaptic('success');
              app.addToast(
                'success',
                `Signed in via Google (${boot.race?.kind ?? 'cloud'})`,
                boot.winningInfra?.name || email || winnerUrl
              );
              await app.refreshAll();
              await app.refreshAccountProfile();
              await app.syncSetupBundleNow(true).catch(() => {});
              await router.replace('/');
              app.clearOAuthFlow();
            } catch (bootErr) {
              if (bootErr instanceof DesktopNotSetUpError) {
                triggerHaptic('success');
                settings.setupComplete = true;
                app.addToast(
                  'info',
                  'Signed in with Google Drive',
                  'Workspace ready · Pair a desktop or homelab anytime'
                );
                await router.replace('/');
                app.clearOAuthFlow();
                return;
              }
              triggerHaptic('deny');
              const errMsg = bootErr instanceof Error ? bootErr.message : String(bootErr);
              app.failOAuthFlow(errMsg, provider);
              app.addToast('danger', 'Google Drive Bootstrap Failed', errMsg);
            }
          })();
          return;
        }

        void (async () => {
          if (
            hostUrl &&
            !(await confirmDeepLinkServerChange(hostUrl, 'OAuth Sign-In Callback', {
              trustedExpectedUrl: stateCheck.targetServerUrl,
            }))
          ) {
            triggerHaptic('deny');
            app.clearOAuthFlow();
            return;
          }

          app.advanceOAuthFlow(
            'connecting',
            'Connecting to your Machine…',
            email || hostUrl || 'Finalizing workspace session.',
            provider
          );
          const nextOAuthToken = oidcIdToken || token || '';
          if (hostUrl) {
            if (normalizeOriginOrUrl(hostUrl) !== normalizeOriginOrUrl(settings.serverUrl)) {
              // Never carry previous server credentials onto a different origin.
              settings.clearAuthToken();
            }
            settings.setServerUrl(hostUrl);
          }
          if (nextOAuthToken) settings.authToken = nextOAuthToken;
          settings.setupComplete = true;
          settings.setSimulatedOffline(false);
          if (settings.serverUrl && !settings.serverUrl.includes('127.0.0.1')) {
            saveInfraProfile({
              name: email || new URL(settings.serverUrl).host,
              url: settings.serverUrl,
              token: settings.authToken,
              authMode: settings.authToken ? 'pairing_token' : 'oidc',
              lastConnectedAt: new Date().toISOString(),
            });
          }
          triggerHaptic('success');
          app.addToast('success', `Signed in with ${provider}`, email || settings.serverUrl);
          try {
            await app.refreshAll();
            await app.refreshAccountProfile();
            await app.syncSetupBundleNow(true).catch(() => {});
          } finally {
            await router.replace('/');
            app.clearOAuthFlow();
          }
        })();
      } catch {
        app.clearOAuthFlow();
      }
      return;
    }

    const parsed = parsePairingPayload(link);
    if (!parsed) return;
    void (async () => {
      const accepted = await confirmDeepLinkServerChange(parsed.url, 'Pairing Deep Link', {
        alwaysConfirm: true,
        name: parsed.name,
      });
      if (!accepted) {
        triggerHaptic('deny');
        return;
      }
      const isCrossOriginPairing =
        normalizeOriginOrUrl(parsed.url) !== normalizeOriginOrUrl(settings.serverUrl);
      // Never bypass login when a scanned pairing deep link targets an OIDC / login-required host
      if (parsed.authMode === 'oidc' || (!parsed.token && parsed.authMode === 'pairing_token')) {
        if (isCrossOriginPairing) {
          settings.clearAuthToken();
        }
        settings.setServerUrl(parsed.url);
        triggerHaptic('warning');
        app.addToast(
          'info',
          'Sign-In Required',
          'Complete browser sign-in to authorize this Android device.'
        );
        await router.replace('/connect');
        return;
      }
      if (isCrossOriginPairing) {
        // Clear any previous server's bearer/pairing/device token BEFORE switching origins!
        settings.clearAuthToken();
      }
      settings.setServerUrl(parsed.url);
      if (parsed.token) settings.authToken = parsed.token;
      settings.setupComplete = true;
      settings.setSimulatedOffline(false);
      saveInfraProfile({
        name: parsed.name || new URL(parsed.url).host,
        url: parsed.url,
        token: parsed.token || '',
        authMode: parsed.authMode ?? (parsed.token ? 'pairing_token' : 'disabled'),
        lastConnectedAt: new Date().toISOString(),
      });
      triggerHaptic('success');
      app.addToast('success', 'Paired via Deep Link', parsed.email || parsed.name || parsed.url);
      await app.refreshAll();
      await app.refreshAccountProfile();
      await app.syncSetupBundleNow(true).catch(() => {});
      await router.replace('/');
    })();
  });

  // On native Tauri Android, the in-process Embedded Mobile Core starts automatically on loopback,
  // eliminating the legacy "choose your Core Daemon" setup wall (MobileConnectView). Still restore
  // any IndexedDB auth/connection backup first so subway cold starts retain active sessions.
  if (recoveringMobileSession.value) {
    try {
      const [connBackup, restoredCloud] = await Promise.all([
        durableStorage.loadMobileConnectionBackup().catch(() => null),
        hydrateAuthSessionsFromDurableStorage().catch(() => null),
      ]);
      if (connBackup?.setupComplete || restoredCloud || isTauriShell()) {
        if (connBackup?.serverUrl) {
          settings.setServerUrl(connBackup.serverUrl);
        }
        if (connBackup?.activeProjectId && !settings.activeProjectId) {
          settings.activeProjectId = connBackup.activeProjectId;
        }
        settings.setupComplete = true;
      }
    } finally {
      recoveringMobileSession.value = false;
    }
  }

  if (!needsMobileLogin.value && !showCoreSetup.value) {
    await app.init();
  }
});

let collabStarted = false;
watch(
  () => app.initialSyncDone,
  (ready) => {
    if (ready && !collabStarted) {
      collabStarted = true;
      collab.start();
    }
  },
  { immediate: true }
);

watch(needsMobileLogin, (needs, prev) => {
  if (prev && !needs && !showCoreSetup.value) {
    void app.init();
  }
});

onBeforeUnmount(() => {
  unlistenCoreStatus?.();
  window.removeEventListener('resize', handleResize);
  window.removeEventListener('keydown', handleGlobalZoomKeydown, true);
  wakeFollowUpTimers.forEach(clearTimeout);
  window.removeEventListener('online', handleVisibilityOrOnlineSync);
  window.removeEventListener('focus', handleWindowFocusSync);
  window.removeEventListener('ae-ime-visibility', handleNativeImeVisibility);
  document.removeEventListener('visibilitychange', handleVisibilityOrOnlineSync);
  document.removeEventListener('focusin', handleEditableFocusIn, true);
  document.removeEventListener('focusout', handleEditableFocusOut, true);
  if (keyboardBlurTimer) clearTimeout(keyboardBlurTimer);
  if (zoomHudTimer) clearTimeout(zoomHudTimer);
  if (driveAutoSyncTimer) clearInterval(driveAutoSyncTimer);
  if (unsubDeepLinks) unsubDeepLinks();
  if (unsubBackHandler) unsubBackHandler();
  if (unsubSelectionAutoScroll) unsubSelectionAutoScroll();
  collab.stop();
});

watch(
  () => app.pendingApprovals,
  (list) => {
    if (!isMobileShell.value) return;
    for (const item of list) {
      if (!notifiedApprovalIds.has(item.id)) {
        notifiedApprovalIds.add(item.id);
        if (notifiedApprovalIds.size > 0 && app.lastSyncedAt) {
          sendMobileNotification(
            'Approval Required',
            item.title || 'An agent action is waiting for your review.',
            'approvals',
            `approval-${item.id}`
          );
          triggerHaptic('warning');
        }
      }
    }
  },
  { deep: true }
);

watch(
  () => app.managedInfras,
  (infras) => {
    // Keep lastInfraHealth map updated silently without noisy disconnect/queue popups
    for (const inf of infras) {
      const effectiveHealth = app.isInfraReachableLocally(inf) ? 'healthy' : inf.health;
      lastInfraHealth.set(inf.id, effectiveHealth);
    }
  },
  { deep: true }
);

watch(
  () => app.criticalUpsNodes,
  (nodes) => {
    const isLb = nodes.some((n) => (n.ups?.status ?? '').toUpperCase().includes('LB'));
    if (isLb && !lastUpsEmergency && isMobileShell.value) {
      sendMobileNotification(
        'UPS LOW BATTERY (OB LB)',
        'Graceful homelab shutdown imminent. Tap to inspect Machines.',
        'ups_alerts',
        'ups-ob-lb'
      );
      triggerHaptic('heavy');
    }
    lastUpsEmergency = isLb;
  },
  { deep: true }
);

// Always-on Android live status foreground notification watcher
const liveRunningCount = computed(
  () =>
    app.agents.filter(
      (a) => a.status === 'working' || a.status === 'waiting_on_subagents'
    ).length
);

const liveUnreadCount = computed(
  () =>
    app.pendingApprovals.length +
    app.agents.filter((a) => a.status === 'needs_input').length
);

const liveActiveGoalText = computed(() => {
  const goalAgent = app.agents.find((a) => a.active_goal?.status === 'active');
  const g = goalAgent?.active_goal;
  if (!g) return '';
  return `Goal (${g.iteration}/${g.max_iterations}): ${g.objective}`;
});

watch(
  [liveRunningCount, liveUnreadCount, liveActiveGoalText],
  ([running, unread, goalText]) => {
    if (!isAndroidNativeApp()) return;
    // Battery efficiency: only keep the foreground dataSync service active while agents or goals
    // are actively running (do not prevent Android Doze indefinitely just for static unread badges).
    const active = running > 0 || goalText.length > 0;
    updateAndroidLiveStatus({
      running,
      unread,
      goalText,
      active,
    });
  },
  { immediate: true }
);

const lastWorkPath = ref('/');
const lastConfigPath = ref('/overview');
const lastMainArea = ref<'work' | 'specflow' | 'dashboard'>('work');

const activeArea = computed<FocusArea>(() => {
  if (route.meta.area === 'dashboard') return 'dashboard';
  if (route.meta.area === 'specflow') return 'specflow';
  if (route.meta.area === 'config') return 'config';
  return 'work';
});

const isFullBleedWork = computed(
  () =>
    route.name === 'work' ||
    route.name === 'projects' ||
    route.name === 'terminals' ||
    route.name === 'code'
);

const isFullBleedContent = computed(
  () =>
    activeArea.value === 'dashboard' ||
    activeArea.value === 'specflow' ||
    (activeArea.value === 'work' && isFullBleedWork.value)
);

// --- Instant nav feedback ---
// Lazy routes only change `route.path` once their chunk has resolved, so without this the
// highlight lags a click behind. Track the click target and treat it as active right away.
const pendingNavPath = ref<string | null>(null);

function isNavItemActive(path: string): boolean {
  const effectivePath = pendingNavPath.value || route.path;
  return effectivePath === path;
}

const isMachinesSectionActive = computed(() =>
  isMachinesSubRoute(pendingNavPath.value || route.path)
);

const pendingComputeApprovalsCount = computed(
  () =>
    app.approvals.filter(
      (a) => a.status === 'pending' && isComputeAccessApproval(a)
    ).length
);

const machinesSubNavItems = computed(() => [
  {
    path: '/infra',
    label: 'Fleet',
    key: 'infra-fleet',
    badge: app.criticalUpsNodes.length + offlineInfrasCount.value,
    alert: app.criticalUpsNodes.length > 0 || offlineInfrasCount.value > 0,
  },
  {
    path: '/infra/jobs',
    label: 'Jobs Queue',
    key: 'infra-jobs',
    badge: pendingComputeApprovalsCount.value,
    alert: pendingComputeApprovalsCount.value > 0,
  },
]);

function beginNav(path: string) {
  pendingNavPath.value = path;
  prefetchRoutePath(path);
}

watch(
  () => route.path,
  () => {
    pendingNavPath.value = null;
  }
);

function switchArea(target: FocusArea) {
  if (activeArea.value === 'work') {
    lastWorkPath.value = route.path;
    lastMainArea.value = 'work';
  } else if (activeArea.value === 'specflow') {
    lastMainArea.value = 'specflow';
  } else if (activeArea.value === 'dashboard') {
    lastMainArea.value = 'dashboard';
  } else if (activeArea.value === 'config') {
    lastConfigPath.value = route.path;
  }

  if (target === 'dashboard') {
    lastMainArea.value = 'dashboard';
    void router.push('/dashboard');
  } else if (target === 'specflow') {
    lastMainArea.value = 'specflow';
    void router.push('/specflow');
  } else if (target === 'work') {
    lastMainArea.value = 'work';
    void router.push(lastWorkPath.value || '/');
  } else {
    void router.push(lastConfigPath.value || '/overview');
  }
}

function toggleBrandMode() {
  if (activeArea.value === 'config') {
    switchArea(lastMainArea.value);
  } else if (activeArea.value === 'work') {
    switchArea('specflow');
  } else if (activeArea.value === 'specflow') {
    switchArea('dashboard');
  } else {
    switchArea('work');
  }
}

function toggleSettings() {
  if (activeArea.value === 'config') {
    switchArea(lastMainArea.value);
  } else {
    switchArea('config');
  }
}

watch(
  () => app.pendingFocusBrowserTabId,
  (tabId) => {
    if (!tabId || isMobileShell.value) return;
    if (route.path !== '/' && route.path !== '/work') {
      lastMainArea.value = 'work';
      lastWorkPath.value = '/';
      void router.push('/');
    }
  }
);

const workNavItems = computed(() => [
  {
    path: '/',
    label: 'Workspace',
    key: 'work',
    badge: app.agentsNeedingInput,
    alert: app.agentsNeedingInput > 0,
  },
  {
    path: '/code',
    label: 'Code & PRs',
    key: 'code',
    badge: app.pendingCodeReviews.length,
    alert: app.pendingCodeReviews.length > 0,
  },
  {
    path: '/projects',
    label: 'Spec Notepad',
    key: 'projects',
    badge: 0,
    alert: false,
  },
  {
    path: '/git',
    label: 'Git & Resources',
    key: 'git',
    badge: 0,
    alert: false,
  },
  {
    path: '/terminals',
    label: 'Project VMs',
    key: 'terminals',
    badge: 0,
    alert: false,
  },
  {
    path: '/project-info',
    label: 'Project Info',
    key: 'project-info',
    badge: 0,
    alert: false,
  },
  {
    path: '/approvals',
    label: 'Inbox',
    key: 'approvals',
    badge: app.activeProjectPendingApprovals.length,
    alert: app.activeProjectPendingApprovals.length > 0,
  },
]);

const expiredIntegrationsCount = computed(
  () =>
    app.integrations.filter(
      (i) => i.status === 'expired' || i.metadata?.auth_expired === 'true'
    ).length
);

const offlineInfrasCount = computed(
  () =>
    app.managedInfras.filter(
      (m) => m.mode !== 'local_hosted' && !app.isInfraReachableLocally(m) && m.health === 'offline'
    ).length
);

const configNavItems = computed(() => [
  {
    path: '/overview',
    label: 'Overview',
    key: 'overview',
    badge: 0,
    alert: false,
  },
  {
    path: '/usage',
    label: 'Limits & Spend',
    key: 'usage',
    badge: 0,
    alert: false,
  },
  {
    path: '/infra',
    label: 'Machines',
    key: 'infra',
    badge:
      app.criticalUpsNodes.length +
      offlineInfrasCount.value +
      pendingComputeApprovalsCount.value,
    alert:
      app.criticalUpsNodes.length > 0 ||
      offlineInfrasCount.value > 0 ||
      pendingComputeApprovalsCount.value > 0,
  },
  {
    path: '/config/agents',
    label: 'Agents',
    key: 'agents',
    badge: 0,
    alert: false,
  },
  {
    path: '/integrations',
    label: 'Integrations',
    key: 'integrations',
    badge:
      expiredIntegrationsCount.value > 0
        ? expiredIntegrationsCount.value
        : app.connectedIntegrations.length === 0
          ? 1
          : 0,
    alert:
      expiredIntegrationsCount.value > 0 ||
      (app.connectedIntegrations.length === 0 && app.integrations.length > 0),
  },
  {
    path: '/tools',
    label: 'Tools & Policy',
    key: 'tools',
    badge: 0,
    alert: false,
  },
  {
    path: '/appearance',
    label: 'Appearance',
    key: 'appearance',
    badge: 0,
    alert: false,
  },
  {
    path: '/setup',
    label: 'Setup',
    key: 'setup',
    badge: 0,
    alert: false,
  },
  {
    path: '/updates',
    label: 'Updates',
    key: 'updates',
    badge: app.updateAvailable || app.daemonRestartRequired ? 1 : 0,
    alert: app.updateAvailable || app.daemonRestartRequired,
  },
  ...(settings.developerMode
    ? [
        {
          path: '/developer',
          label: 'Developer',
          key: 'developer',
          badge: 0,
          alert: false,
        },
      ]
    : []),
]);

const activeMobileTabs = computed(() =>
  activeArea.value === 'work' ? workNavItems.value : configNavItems.value
);

const dashboardHasAlert = computed(
  () =>
    app.pendingApprovals.length > 0 ||
    app.agentsNeedingInput > 0 ||
    app.criticalUpsNodes.length > 0
);

// The Work area lives under the project tab bar, so its alert must follow the active project.
const workHasAlert = computed(
  () =>
    app.activeProjectPendingApprovals.length > 0 ||
    app.activeProjectAgentsNeedingInput > 0
);

const configHasAlert = computed(
  () =>
    app.criticalUpsNodes.length > 0 ||
    offlineInfrasCount.value > 0 ||
    expiredIntegrationsCount.value > 0 ||
    app.updateAvailable ||
    app.daemonRestartRequired
);

const hasLowBatteryEmergency = computed(() =>
  app.criticalUpsNodes.some((n) => (n.ups?.status ?? '').toUpperCase().includes('LB'))
);

const returningFromBranch = ref(false);

// Bootstrap device-local Branch Preview context ONLY when opened via `/branch-ui/<slug>/#/?branch_server=...`
watch(
  () => [route.query.branch_server, route.query.branch_name, route.query.branch_mode] as const,
  ([bServer, bName, bMode]) => {
    const serverStr = typeof bServer === 'string' ? bServer.trim() : '';
    const nameStr = typeof bName === 'string' ? bName.trim() : '';
    const modeStr = typeof bMode === 'string' ? bMode.trim() : '';
    if (!nameStr && !serverStr) return;

    const currentLoc =
      typeof window !== 'undefined'
        ? { origin: window.location.origin, pathname: window.location.pathname }
        : null;
    const isBranchPreviewRoute = Boolean(currentLoc?.pathname.startsWith('/branch-ui/'));

    if (isBranchPreviewRoute) {
      if (
        serverStr &&
        isSameHostLoopbackOrBranchServer(serverStr, currentLoc) &&
        isSafeBearerEndpoint(serverStr)
      ) {
        let isCrossOrigin = true;
        try {
          isCrossOrigin = new URL(serverStr).origin !== new URL(settings.serverUrl).origin;
        } catch {
          isCrossOrigin = true;
        }
        if (!settings.branchReturnServerUrl && settings.serverUrl !== serverStr) {
          settings.branchReturnServerUrl = settings.serverUrl;
        }
        if (isCrossOrigin) {
          // Never forward live OIDC JWTs or session tokens across origins when switching to a sandbox port
          settings.clearAuthToken();
        }
        settings.setServerUrl(serverStr);
      }
      if (nameStr) {
        settings.activeBranchName = nameStr;
        settings.activeBranchMode = modeStr || 'ui_only';
      }
    }

    const nextQuery = { ...route.query };
    delete nextQuery.branch_server;
    delete nextQuery.branch_name;
    delete nextQuery.branch_mode;
    void router.replace({ path: route.path, query: nextQuery });
  },
  { immediate: true }
);

async function handleReturnToAlphaFromBanner() {
  if (returningFromBranch.value) return;
  returningFromBranch.value = true;
  try {
    const restoreLive = Boolean(app.branchesOverview?.alpha_fallback_available);
    await app.stopBranchAndReturnToAlpha(restoreLive);
    // If we are running inside a browser `/branch-ui/<slug>/` preview tab, redirect cleanly to /updates
    if (typeof window !== 'undefined' && window.location.pathname.startsWith('/branch-ui/')) {
      settings.activeBranchName = null;
      settings.activeBranchMode = null;
    }
    void router.push('/updates');
  } catch (err) {
    app.addToast('danger', 'Could not return to Alpha', String(err));
  } finally {
    returningFromBranch.value = false;
  }
}
function reopenOAuthBrowser() {
  const url = app.oauthFlow.authUrl;
  if (url) {
    triggerHaptic('click');
    openAuthBrowser(url);
  }
}

function cancelOAuthFlow() {
  triggerHaptic('tick');
  app.clearOAuthFlow(true);
}
</script>

<template>
  <!-- Dedicated Chrome-Free Android Login / Pairing Gate (Zero UI Flash on Cold Start or Resume) -->
  <div v-if="needsMobileLogin" class="unifi-frame ae-mobile-shell mobile-auth-gate">
    <main class="mobile-auth-gate__scroll">
      <MobileConnectView />
    </main>

    <div class="toast-stack" aria-live="polite">
      <div
        v-for="t in app.toasts"
        :key="t.id"
        class="toast"
        :class="`toast--${t.tone}`"
        @click="app.dismissToast(t.id)"
      >
        <div class="toast__title">{{ t.title }}</div>
        <div v-if="t.detail" class="toast__detail">{{ t.detail }}</div>
        <button
          v-if="t.actionLabel && t.onAction"
          type="button"
          class="toast__action"
          data-testid="toast-action-btn"
          @click.stop="
            t.onAction();
            app.dismissToast(t.id);
          "
        >
          {{ t.actionLabel }}
        </button>
      </div>
    </div>
  </div>

  <div
    v-else
    class="unifi-frame"
    :class="{
      'ae-mobile-shell': isMobileShell,
      'ae-keyboard-open': isMobileShell && mobileKeyboardOpen,
    }"
  >
    <!-- Mobile Native Top Bar (Android & Narrow Viewports, hidden on /connect and during boot) -->
    <AeMobileTopBar
      v-if="!showBootScreen && isMobileShell && route.path !== '/connect'"
      :area="activeArea"
      @toggle-brand-mode="toggleBrandMode"
    />

    <!-- Custom Frameless Ubiquiti Window Titlebar (Desktop) -->
    <AeWindowTitlebar
      v-else-if="!isMobileShell"
      :area="activeArea"
      :dashboard-alert="dashboardHasAlert"
      :work-alert="workHasAlert"
      :config-alert="configHasAlert"
      @switch-area="switchArea"
      @toggle-brand-mode="toggleBrandMode"
      @toggle-settings="toggleSettings"
      @open-account="handleOpenAccountFromTitlebar"
    />

    <!-- Critical UPS Low Battery Sticky Emergency Strip -->
    <div v-if="hasLowBatteryEmergency" class="emergency-banner" role="alert">
      <span>
        <strong>UPS LOW BATTERY (OB LB)</strong> — Graceful homelab shutdown imminent.
      </span>
      <button
        type="button"
        class="ae-btn ae-btn--sm"
        style="background: #fff; color: #b42318; border-color: #fff"
        @click="router.push('/infra')"
      >
        Inspect Machines →
      </button>
    </div>

    <!-- Device-local Branch Mode Strip (never synced to Android or other desktops) -->
    <div v-if="settings.activeBranchName" class="branch-dev-banner" role="status">
      <span class="mono branch-dev-banner__label">
        <strong>BRANCH</strong> {{ settings.activeBranchName }}
        <span class="ae-pill ae-pill--emerald mono" style="font-size: 10px; margin-left: 6px">
          {{ settings.activeBranchMode || 'preview' }}
        </span>
      </span>
      <div style="display: flex; align-items: center; gap: 6px">
        <button
          type="button"
          class="ae-btn ae-btn--ghost ae-btn--sm"
          @click="router.push('/updates')"
        >
          Manage
        </button>
        <button
          type="button"
          class="ae-btn ae-btn--sm"
          :disabled="returningFromBranch"
          @click="handleReturnToAlphaFromBanner"
        >
          {{ returningFromBranch ? 'Returning…' : 'Return to Alpha' }}
        </button>
      </div>
    </div>

    <div class="app-viewport">
      <!-- Desktop first launch: install & start the bundled Core before showing the app -->
      <AeDesktopCoreSetup
        v-if="showCoreSetup"
        @done="finishCoreSetup"
        @use-remote="useRemoteInsteadOfCore"
      />

      <!-- Quick Boot / Initial Sync Screen (prevents empty-state flash while hydrating) -->
      <Transition name="boot-fade">
        <AeBootScreen
          v-if="showBootScreen"
          :status="app.bootStatus"
          :progress="app.bootProgress"
          :server-url="
            isMobileShell && isLocalhostUrl(settings.serverUrl) ? '' : settings.serverUrl
          "
          @skip="app.skipBootScreen()"
        />
      </Transition>

      <template v-if="!showBootScreen && !showCoreSetup">
        <!-- UNIFIED PERSISTENT SHELL: Work, Settings (Config), SpecFlow, and Dashboard all share
             ONE <RouterView> + <KeepAlive> so toggling between Settings and Work (or any other
             focus area) never unmounts WorkView or drops cached chat/status/scroll/terminal state. -->
        <div class="work-area-wrap">
          <AeProjectTabsBar
            v-if="activeArea === 'work' && !isMobileShell && settings.projectSwitcherMode !== 'dropdown'"
          />
          <!-- Ghost landing preview when hovering "Show tabs" in the compact top-bar dropdown -->
          <Transition name="ghost-tabbar">
            <div
              v-if="
                activeArea === 'work' &&
                !isMobileShell &&
                settings.projectSwitcherMode === 'dropdown' &&
                settings.projectSwitcherPreview === 'tabs'
              "
              class="project-tabbar-ghost"
              aria-hidden="true"
            >
              <span class="project-tabbar-ghost__pill">Projects ▾</span>
              <span
                v-for="p in app.projects.slice(0, 4)"
                :key="p.id"
                class="project-tabbar-ghost__tab"
                :class="{ 'project-tabbar-ghost__tab--active': app.activeProject?.id === p.id }"
              >
                {{ p.name }}
              </span>
              <span class="project-tabbar-ghost__add">+</span>
            </div>
          </Transition>

          <div
            class="app-shell"
            :class="{
              'work-shell': activeArea === 'work',
              'config-shell': activeArea === 'config',
              'dashboard-shell': activeArea === 'dashboard',
              'specflow-shell': activeArea === 'specflow',
            }"
          >
            <!-- WORK MODE LEFT RAIL -->
            <aside v-if="activeArea === 'work'" class="work-icon-rail" aria-label="Work Navigation">
              <RouterLink
                v-for="item in workNavItems"
                :key="item.path"
                :to="item.path"
                class="icon-rail-link"
                :class="{ 'icon-rail-link--active': isNavItemActive(item.path) }"
                :title="item.label"
                :aria-label="item.label"
                @pointerenter="prefetchRoutePath(item.path)"
                @click="beginNav(item.path)"
              >
                <!-- Workspace / Terminal -->
                <svg v-if="item.key === 'work'" viewBox="0 0 20 20" width="18" height="18" fill="none">
                  <rect x="3" y="4" width="14" height="12" rx="2" stroke="currentColor" stroke-width="1.5" />
                  <path d="M6.5 8.5l2.2 1.8-2.2 1.8M10.5 12h3" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round" />
                </svg>
                <!-- Integrated VS Code & PR Reviews -->
                <svg v-else-if="item.key === 'code'" viewBox="0 0 20 20" width="18" height="18" fill="none">
                  <path d="M7.2 6.2 3.4 10l3.8 3.8M12.8 6.2 16.6 10l-3.8 3.8M11.2 4.5 8.8 15.5" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round" />
                </svg>
                <!-- Git & Resources (Dedicated Sidebar Section) -->
                <svg v-else-if="item.key === 'git'" viewBox="0 0 20 20" width="18" height="18" fill="none">
                  <circle cx="6" cy="4.5" r="2" stroke="currentColor" stroke-width="1.5" />
                  <circle cx="6" cy="15.5" r="2" stroke="currentColor" stroke-width="1.5" />
                  <circle cx="14" cy="7.5" r="2" stroke="currentColor" stroke-width="1.5" />
                  <path d="M6 6.5v7M14 9.5v1a3 3 0 0 1-3 3H6" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" />
                </svg>
                <!-- VM Terminals (Dedicated Interactive VM Shell View) -->
                <svg v-else-if="item.key === 'terminals'" viewBox="0 0 20 20" width="18" height="18" fill="none">
                  <rect x="2.5" y="3.5" width="15" height="10.5" rx="2" stroke="currentColor" stroke-width="1.5" />
                  <path d="M6 7.5l2.2 1.75L6 11M10 11h3.5M7 16.5h6M10 14v2.5" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round" />
                </svg>
                <!-- Spec Notepad -->
                <svg v-else-if="item.key === 'projects'" viewBox="0 0 20 20" width="18" height="18" fill="none">
                  <path
                    d="M4.5 3h7.5L15.5 6.5V16a1 1 0 0 1-1 1h-10a1 1 0 0 1-1-1V4a1 1 0 0 1 1-1Z"
                    stroke="currentColor"
                    stroke-width="1.5"
                    stroke-linejoin="round"
                  />
                  <path d="M12 3v3.5h3.5M7 10h6M7 13.2h4" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round" />
                </svg>
                <!-- Project Info / Local Folder & Repos -->
                <svg v-else-if="item.key === 'project-info'" viewBox="0 0 20 20" width="18" height="18" fill="none">
                  <path
                    d="M2.8 5.2c0-.9.7-1.6 1.6-1.6h3.8l1.6 1.7h5.8c.9 0 1.6.7 1.6 1.6v7.9c0 .9-.7 1.6-1.6 1.6H4.4c-.9 0-1.6-.7-1.6-1.6V5.2Z"
                    stroke="currentColor"
                    stroke-width="1.5"
                    stroke-linejoin="round"
                  />
                </svg>
                <!-- Inbox / Approvals -->
                <svg v-else viewBox="0 0 20 20" width="18" height="18" fill="none">
                  <path d="M4.5 10.5l3.5 3.5 7.5-8" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round" />
                  <rect x="2.5" y="2.5" width="15" height="15" rx="3" stroke="currentColor" stroke-width="1.4" opacity="0.5" />
                </svg>

                <span v-if="item.alert && item.badge > 0" class="icon-rail-badge mono">
                  {{ item.badge }}
                </span>
              </RouterLink>
            </aside>

            <!-- CONFIGURATION MODE LEFT SIDEBAR -->
            <aside v-else-if="activeArea === 'config'" class="ae-sidebar" aria-label="Configuration Navigation">
              <div class="sidebar-top-row">
                <span class="overline" style="padding-left: 8px">
                  Configuration
                </span>
              </div>

              <nav class="sidebar-nav">
                <div v-for="item in configNavItems" :key="item.path" class="sidebar-nav-group">
                  <RouterLink
                    :to="item.path"
                    class="nav-link"
                    :class="{
                      'nav-link--active': isNavItemActive(item.path),
                      'nav-link--parent-active':
                        item.key === 'infra' &&
                        isMachinesSectionActive &&
                        !isNavItemActive(item.path),
                    }"
                    @pointerenter="prefetchRoutePath(item.path)"
                    @click="beginNav(item.path)"
                  >
                    <span class="nav-icon" aria-hidden="true">
                      <svg v-if="item.key === 'overview'" viewBox="0 0 20 20" width="17" height="17" fill="none">
                        <rect x="3" y="3" width="6" height="6" rx="1.4" stroke="currentColor" stroke-width="1.5" />
                        <rect x="11" y="3" width="6" height="6" rx="1.4" stroke="currentColor" stroke-width="1.5" />
                        <rect x="3" y="11" width="6" height="6" rx="1.4" stroke="currentColor" stroke-width="1.5" />
                        <rect x="11" y="11" width="6" height="6" rx="1.4" stroke="currentColor" stroke-width="1.5" />
                      </svg>
                      <svg v-else-if="item.key === 'usage'" viewBox="0 0 20 20" width="17" height="17" fill="none">
                        <rect x="2.5" y="4" width="15" height="4" rx="2" stroke="currentColor" stroke-width="1.5" />
                        <path d="M8 4v4M13 4v4" stroke="currentColor" stroke-width="1.4" />
                        <path d="M3.5 13.5h13" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" opacity="0.45" />
                        <path d="M3.5 13.5h8.5" stroke="currentColor" stroke-width="2" stroke-linecap="round" />
                        <path d="M3.5 16.5h5" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" opacity="0.7" />
                      </svg>
                      <svg v-else-if="item.key === 'infra'" viewBox="0 0 20 20" width="17" height="17" fill="none">
                        <rect x="3" y="3.5" width="14" height="5" rx="1.3" stroke="currentColor" stroke-width="1.5" />
                        <rect x="3" y="11.5" width="14" height="5" rx="1.3" stroke="currentColor" stroke-width="1.5" />
                        <circle cx="6.2" cy="6" r="1" fill="currentColor" />
                        <circle cx="6.2" cy="14" r="1" fill="currentColor" />
                      </svg>
                      <svg v-else-if="item.key === 'agents'" viewBox="0 0 20 20" width="17" height="17" fill="none">
                        <rect x="3" y="4" width="14" height="12" rx="2" stroke="currentColor" stroke-width="1.5" />
                        <path d="M6.5 8.5l2.2 1.8-2.2 1.8M10.5 12h3" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round" />
                      </svg>
                      <svg v-else-if="item.key === 'integrations'" viewBox="0 0 20 20" width="17" height="17" fill="none">
                        <circle cx="7" cy="10" r="3.2" stroke="currentColor" stroke-width="1.5" />
                        <path d="M10.2 10H17M14.5 10v2.5M17 10v2" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" />
                      </svg>
                      <svg v-else-if="item.key === 'tools'" viewBox="0 0 20 20" width="17" height="17" fill="none">
                        <path
                          d="M10 2.8l6 2.4v4.6c0 3.7-2.5 6.4-6 7.5-3.5-1.1-6-3.8-6-7.5V5.2l6-2.4Z"
                          stroke="currentColor"
                          stroke-width="1.5"
                          stroke-linejoin="round"
                        />
                      </svg>
                      <svg v-else-if="item.key === 'appearance'" viewBox="0 0 20 20" width="17" height="17" fill="none">
                        <circle cx="10" cy="10" r="7" stroke="currentColor" stroke-width="1.5" />
                        <path d="M10 3v14" stroke="currentColor" stroke-width="1.4" opacity="0.55" />
                        <circle cx="7" cy="8" r="1.2" fill="currentColor" />
                        <circle cx="13" cy="8" r="1.2" fill="currentColor" />
                        <circle cx="13" cy="12" r="1.2" fill="currentColor" />
                      </svg>
                      <svg v-else-if="item.key === 'updates'" viewBox="0 0 20 20" width="17" height="17" fill="none">
                        <path
                          d="M15.6 10a5.6 5.6 0 1 1-1.65-3.95L16 8M16 4.2V8h-3.8"
                          stroke="currentColor"
                          stroke-width="1.5"
                          stroke-linecap="round"
                          stroke-linejoin="round"
                        />
                      </svg>
                      <svg v-else-if="item.key === 'developer'" viewBox="0 0 20 20" width="17" height="17" fill="none">
                        <path
                          d="M7 6.5 3.5 10 7 13.5M13 6.5 16.5 10 13 13.5M11.2 4.5 8.8 15.5"
                          stroke="currentColor"
                          stroke-width="1.5"
                          stroke-linecap="round"
                          stroke-linejoin="round"
                        />
                      </svg>
                      <svg v-else viewBox="0 0 20 20" width="17" height="17" fill="none">
                        <circle cx="10" cy="10" r="2.7" stroke="currentColor" stroke-width="1.5" />
                        <path
                          d="M10 3v2M10 15v2M3 10h2M15 10h2M5.1 5.1l1.4 1.4M13.5 13.5l1.4 1.4M14.9 5.1l-1.4 1.4M6.5 13.5l-1.4 1.4"
                          stroke="currentColor"
                          stroke-width="1.5"
                          stroke-linecap="round"
                        />
                      </svg>
                    </span>

                    <span class="nav-label">{{ item.label }}</span>
                    <span
                      v-if="item.alert && item.badge > 0 && !(item.key === 'infra' && isMachinesSectionActive)"
                      class="nav-badge nav-badge--alert mono"
                    >
                      {{ item.badge }}
                    </span>
                    <svg
                      v-if="item.key === 'infra'"
                      viewBox="0 0 16 16"
                      width="13"
                      height="13"
                      fill="none"
                      class="nav-chevron"
                      :class="{ 'nav-chevron--open': isMachinesSectionActive }"
                      aria-hidden="true"
                    >
                      <path
                        d="M6 4l4 4-4 4"
                        stroke="currentColor"
                        stroke-width="1.5"
                        stroke-linecap="round"
                        stroke-linejoin="round"
                      />
                    </svg>
                  </RouterLink>

                  <div
                    v-if="item.key === 'infra' && isMachinesSectionActive"
                    class="sidebar-subnav"
                    role="group"
                    aria-label="Machines sub-navigation"
                  >
                    <RouterLink
                      v-for="sub in machinesSubNavItems"
                      :key="sub.path"
                      :to="sub.path"
                      class="subnav-link"
                      :class="{ 'subnav-link--active': isNavItemActive(sub.path) }"
                      @pointerenter="prefetchRoutePath(sub.path)"
                      @click="beginNav(sub.path)"
                    >
                      <span class="subnav-icon" aria-hidden="true">
                        <svg v-if="sub.key === 'infra-fleet'" viewBox="0 0 16 16" width="13" height="13" fill="none">
                          <rect x="2.5" y="3" width="11" height="4" rx="1" stroke="currentColor" stroke-width="1.35" />
                          <rect x="2.5" y="9" width="11" height="4" rx="1" stroke="currentColor" stroke-width="1.35" />
                        </svg>
                        <svg v-else viewBox="0 0 16 16" width="13" height="13" fill="none">
                          <rect x="2" y="2.5" width="3.2" height="11" rx="0.9" stroke="currentColor" stroke-width="1.35" />
                          <rect x="6.4" y="2.5" width="3.2" height="8" rx="0.9" stroke="currentColor" stroke-width="1.35" />
                          <rect x="10.8" y="2.5" width="3.2" height="5.5" rx="0.9" stroke="currentColor" stroke-width="1.35" />
                        </svg>
                      </span>
                      <span class="nav-label">{{ sub.label }}</span>
                      <span
                        v-if="sub.alert && sub.badge > 0"
                        class="nav-badge nav-badge--alert mono"
                      >
                        {{ sub.badge }}
                      </span>
                    </RouterLink>
                  </div>
                </div>
              </nav>
            </aside>

            <main class="ae-content" :class="{ 'ae-content--flush': isFullBleedContent }">
              <div :class="isFullBleedContent ? 'flush-inner' : 'ae-content-inner'">
                <RouterView v-slot="{ Component, route: viewRoute }">
                  <Transition
                    :name="isMobileShell ? mobilePageTransition : undefined"
                    :css="isMobileShell"
                    :mode="isMobileShell ? 'out-in' : undefined"
                  >
                    <KeepAlive :max="24">
                      <component :is="Component" :key="String(viewRoute.name || viewRoute.path)" />
                    </KeepAlive>
                  </Transition>
                </RouterView>
              </div>
            </main>
          </div>
        </div>
      </template>
    </div>

    <!-- Mobile Thumb-Zone Bottom Navigation & Quick Voice/Task FAB (hidden while typing to maximize text space) -->
    <AeMobileBottomNav
      v-if="!showBootScreen && isMobileShell && !mobileKeyboardOpen && route.path !== '/connect'"
    />
    <AeMobileQuickFab
      v-if="
        !showBootScreen &&
        isMobileShell &&
        !mobileKeyboardOpen &&
        route.path !== '/connect' &&
        route.path !== '/dashboard' &&
        route.path !== '/specflow' &&
        route.path !== '/' &&
        route.path !== '/work' &&
        route.path !== '/terminals'
      "
    />

    <!-- Outbox Slide-Over Drawer -->
    <AeOutboxDrawer />

    <!-- Command Palette (Cmd/Ctrl + K) -->
    <AeCommandPalette :open="app.commandPaletteOpen" @close="app.commandPaletteOpen = false" />

    <!-- App-Wide Presentation & Annotation Overlay (Cmd/Ctrl + Shift + L) -->
    <AePresentationOverlay
      v-if="app.presentationOverlayOpen"
      @close="app.presentationOverlayOpen = false"
    />

    <!-- Post-Update "What's New" Screen (mounted at the root: the restart drops you back
         wherever you were working, not on the Updates page) -->
    <AeWhatsNewModal />

    <!-- Global Right-Click Context Menu & Zero-Zombie Project Delete Modal -->
    <AeContextMenu />
    <AeProjectDeleteModal />

    <!-- First-Launch Setup Sync Picker & Session-Expired Re-Auth Gate -->
    <AeFirstRunSyncModal
      :open="
        showFirstRunModal ||
        firstRunLatched ||
        sessionExpiredGate ||
        manualLoginModalOpen ||
        app.loginModalRequested
      "
      :dismissible="
        (manualLoginModalOpen || app.loginModalRequested) &&
        !showFirstRunModal &&
        !firstRunLatched &&
        !sessionExpiredGate
      "
      :session-expired="sessionExpiredGate"
      @pointerdown.capture="firstRunUserInteracted = true"
      @keydown.capture="firstRunUserInteracted = true"
      @close="dismissFirstRunModal"
    />

    <!-- Toast Notifications Stack -->
    <div class="toast-stack" aria-live="polite">
      <div
        v-for="t in app.toasts"
        :key="t.id"
        class="toast"
        :class="`toast--${t.tone}`"
        @click="app.dismissToast(t.id)"
      >
        <div class="toast__title">{{ t.title }}</div>
        <div v-if="t.detail" class="toast__detail">{{ t.detail }}</div>
        <button
          v-if="t.actionLabel && t.onAction"
          type="button"
          class="toast__action"
          data-testid="toast-action-btn"
          @click.stop="
            t.onAction();
            app.dismissToast(t.id);
          "
        >
          {{ t.actionLabel }}
        </button>
      </div>
    </div>

    <Transition name="ae-zoom-hud">
      <div v-if="zoomHudVisible" class="zoom-hud mono" role="status" aria-live="polite">
        <span>Zoom {{ Math.round(settings.uiZoom * 100) }}%</span>
        <button
          v-if="Math.abs(settings.uiZoom - 1) >= 0.001"
          type="button"
          class="zoom-hud__reset"
          @click="settings.resetUiZoom(); flashZoomHud()"
        >
          Reset
        </button>
      </div>
    </Transition>
  </div>

  <!-- Global Styled Sign-In Progress Overlay & Deep-Link Confirmation Modal -->
  <Teleport to="body">
    <Transition name="boot-fade">
      <AeAuthProgressOverlay
        v-if="app.oauthFlow.phase !== 'idle'"
        :flow="app.oauthFlow"
        @reopen="reopenOAuthBrowser"
        @cancel="cancelOAuthFlow"
      />
    </Transition>
    <div
      v-if="pendingDeepLinkConfirm"
      class="ae-modal-backdrop deeplink-confirm-backdrop"
      role="dialog"
      aria-modal="true"
      @click.self="resolveDeepLinkConfirm(false)"
    >
      <div class="deeplink-confirm-card">
        <div class="deeplink-confirm-card__title">{{ pendingDeepLinkConfirm.title }}</div>
        <pre class="deeplink-confirm-card__body">{{ pendingDeepLinkConfirm.message }}</pre>
        <div class="deeplink-confirm-card__actions">
          <button
            type="button"
            class="ae-btn ae-btn--ghost"
            @click="resolveDeepLinkConfirm(false)"
          >
            Cancel
          </button>
          <button
            type="button"
            class="ae-btn ae-btn--primary"
            @click="resolveDeepLinkConfirm(true)"
          >
            Connect
          </button>
        </div>
      </div>
    </div>
  </Teleport>
</template>

<style scoped>
.unifi-frame {
  height: 100vh;
  height: 100dvh;
  display: flex;
  flex-direction: column;
  background: var(--ae-bg-canvas);
  border: 1px solid var(--ae-border-subtle);
  overflow: hidden;
}

.app-viewport {
  position: relative;
  flex: 1;
  min-height: 0;
  display: flex;
  flex-direction: column;
  overflow: hidden;
}

.boot-fade-leave-active {
  transition:
    opacity 200ms var(--ae-ease-out-expo),
    transform 200ms var(--ae-ease-out-expo);
  pointer-events: none;
}

.boot-fade-leave-to {
  opacity: 0;
  transform: scale(1.012);
}

/* Mobile directional page slide transitions (GPU-accelerated, snappy with KeepAlive) */
.ae-slide-left-enter-active,
.ae-slide-right-enter-active,
.ae-page-fade-enter-active {
  transition:
    transform 130ms cubic-bezier(0.16, 1, 0.3, 1),
    opacity 110ms ease-out;
  will-change: transform, opacity;
}

.ae-slide-left-leave-active,
.ae-slide-right-leave-active,
.ae-page-fade-leave-active {
  transition:
    transform 75ms cubic-bezier(0.4, 0, 1, 1),
    opacity 65ms ease-in;
  will-change: transform, opacity;
}

.ae-slide-left-enter-from {
  opacity: 0;
  transform: translate3d(18px, 0, 0);
}
.ae-slide-left-leave-to {
  opacity: 0;
  transform: translate3d(-14px, 0, 0);
}

.ae-slide-right-enter-from {
  opacity: 0;
  transform: translate3d(-18px, 0, 0);
}
.ae-slide-right-leave-to {
  opacity: 0;
  transform: translate3d(14px, 0, 0);
}

.ae-page-fade-enter-from {
  opacity: 0;
  transform: translate3d(0, 4px, 0);
}
.ae-page-fade-leave-to {
  opacity: 0;
}

.ae-mobile-shell {
  border: none;
}

.mobile-auth-gate__scroll {
  flex: 1;
  min-height: 0;
  overflow-y: auto;
  -webkit-overflow-scrolling: touch;
  padding: 16px 16px 32px;
}

.cloud-notice-banner {
  background: var(--ae-accent-primary-soft);
  border-bottom: 1px solid var(--ae-accent-border);
  color: var(--ae-accent-primary);
  padding: 6px 12px;
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  font-size: 11.5px;
  font-weight: 550;
  flex-shrink: 0;
}

.cloud-notice-banner__close {
  border: 0;
  background: transparent;
  color: inherit;
  font-size: 13px;
  padding: 2px 6px;
  cursor: pointer;
}

.zoom-hud {
  position: fixed;
  top: 46px;
  right: 16px;
  z-index: 2100;
  display: inline-flex;
  align-items: center;
  gap: 8px;
  padding: 5px 10px;
  border-radius: 7px;
  background: var(--ae-bg-elevated, var(--ae-bg-surface));
  border: 1px solid var(--ae-border-default);
  color: var(--ae-text-primary);
  font-size: 11.5px;
  font-weight: 600;
  box-shadow: var(--ae-shadow-popover, 0 8px 24px rgba(0, 0, 0, 0.38));
  pointer-events: auto;
}

.zoom-hud__reset {
  border: none;
  background: var(--ae-accent-primary-soft);
  color: var(--ae-accent-primary);
  font-family: inherit;
  font-size: 10.5px;
  font-weight: 650;
  padding: 2px 6px;
  border-radius: 4px;
  cursor: pointer;
}

.zoom-hud__reset:hover {
  filter: brightness(1.1);
}

.ae-zoom-hud-enter-active,
.ae-zoom-hud-leave-active {
  transition: opacity 150ms ease, transform 150ms ease;
}

.ae-zoom-hud-enter-from,
.ae-zoom-hud-leave-to {
  opacity: 0;
  transform: translateY(-4px);
}

.emergency-banner {
  background: var(--ae-rose-solid);
  color: #ffffff;
  padding: 7px 16px;
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
  font-size: 12px;
  flex-shrink: 0;
}

/* ---- UNIFIED APP SHELL & AREA LAYOUTS ---- */
.app-shell {
  flex: 1;
  min-height: 0;
  overflow: hidden;
  display: grid;
  grid-template-rows: minmax(0, 1fr);
}

.dashboard-shell,
.specflow-shell {
  grid-template-columns: minmax(0, 1fr);
}

/* ---- WORK SHELL (Persistent Project Tabs + Maximum FOV slim 52px icon rail) ---- */
.work-area-wrap {
  position: relative;
  flex: 1;
  min-height: 0;
  display: flex;
  flex-direction: column;
  overflow: hidden;
}

.project-tabbar-ghost {
  position: absolute;
  top: 0;
  left: 0;
  right: 0;
  height: 36px;
  padding: 0 10px;
  display: flex;
  align-items: center;
  gap: 6px;
  background: var(--ae-accent-primary-soft);
  border-bottom: 1.5px dashed var(--ae-accent-primary);
  backdrop-filter: blur(6px);
  pointer-events: none;
  z-index: 45;
}

.project-tabbar-ghost__pill,
.project-tabbar-ghost__tab,
.project-tabbar-ghost__add {
  height: 24px;
  padding: 0 10px;
  border-radius: 6px;
  border: 1px dashed var(--ae-accent-border);
  background: rgba(16, 17, 22, 0.55);
  color: var(--ae-accent-primary);
  font-size: 11.5px;
  font-weight: 600;
  display: inline-flex;
  align-items: center;
}

.project-tabbar-ghost__tab--active {
  border-style: solid;
  border-color: var(--ae-accent-primary);
  background: rgba(139, 125, 255, 0.2);
}

.ghost-tabbar-enter-active,
.ghost-tabbar-leave-active {
  transition: opacity 140ms ease, transform 140ms ease;
}

.ghost-tabbar-enter-from,
.ghost-tabbar-leave-to {
  opacity: 0;
  transform: translateY(-4px);
}

.work-shell {
  flex: 1;
  min-height: 0;
  overflow: hidden;
  display: grid;
  grid-template-columns: 52px minmax(0, 1fr);
  grid-template-rows: minmax(0, 1fr);
}

.work-icon-rail {
  background: var(--ae-bg-chrome);
  border-right: 1px solid var(--ae-border-subtle);
  display: flex;
  flex-direction: column;
  align-items: center;
  padding: 10px 6px;
  gap: 6px;
}

.icon-rail-link {
  position: relative;
  width: 38px;
  height: 38px;
  border-radius: 7px;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  color: var(--ae-text-muted);
  transition: all var(--ae-duration-fast) var(--ae-ease-standard);
}

.icon-rail-link:hover {
  background: var(--ae-bg-hover);
  color: var(--ae-text-primary);
}

.icon-rail-link--active {
  background: var(--ae-accent-primary-soft);
  color: var(--ae-accent-primary);
}

.icon-rail-link--active::before {
  content: '';
  position: absolute;
  left: -6px;
  top: 8px;
  bottom: 8px;
  width: 3px;
  border-radius: 0 3px 3px 0;
  background: var(--ae-accent-primary);
}

.icon-rail-badge {
  position: absolute;
  top: 2px;
  right: 2px;
  font-size: 9px;
  min-width: 14px;
  height: 14px;
  padding: 0 3px;
  border-radius: 99px;
  background: var(--ae-amber-fg);
  color: #0b0d11;
  font-weight: 700;
  display: inline-flex;
  align-items: center;
  justify-content: center;
}

/* ---- CONFIGURATION SHELL ---- */
.config-shell {
  flex: 1;
  min-height: 0;
  overflow: hidden;
  display: grid;
  grid-template-columns: 216px minmax(0, 1fr);
  grid-template-rows: minmax(0, 1fr);
}

.ae-sidebar {
  background: var(--ae-bg-rail);
  border-right: 1px solid var(--ae-border-subtle);
  display: flex;
  flex-direction: column;
  padding: 10px 8px;
  gap: 8px;
  overflow-y: auto;
}

.branch-dev-banner {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
  padding: 5px 14px;
  font-size: 11.5px;
  background: color-mix(in srgb, var(--ae-emerald-fg) 12%, var(--ae-bg-surface));
  border-bottom: 1px solid color-mix(in srgb, var(--ae-emerald-fg) 35%, transparent);
  color: var(--ae-text-primary);
  flex-shrink: 0;
}

.branch-dev-banner__label {
  display: inline-flex;
  align-items: center;
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.sidebar-top-row {
  display: flex;
  align-items: center;
  justify-content: space-between;
  padding: 2px 2px 6px;
}

.sidebar-nav {
  display: flex;
  flex-direction: column;
  gap: 2px;
  flex: 1;
}

.sidebar-nav-group {
  display: flex;
  flex-direction: column;
}

.nav-link {
  position: relative;
  display: flex;
  align-items: center;
  gap: 10px;
  padding: 8px 10px;
  border-radius: 6px;
  color: var(--ae-text-secondary);
  font-size: 13px;
  font-weight: 500;
  transition: all var(--ae-duration-fast) var(--ae-ease-standard);
}

.nav-link:hover {
  background: var(--ae-bg-hover);
  color: var(--ae-text-primary);
}

.nav-link--active {
  background: var(--ae-accent-primary-soft);
  color: var(--ae-accent-primary);
  font-weight: 600;
}

.nav-link--active::before {
  content: '';
  position: absolute;
  left: -8px;
  top: 6px;
  bottom: 6px;
  width: 3px;
  border-radius: 0 3px 3px 0;
  background: var(--ae-accent-primary);
}

.nav-link--parent-active {
  color: var(--ae-text-primary);
  font-weight: 600;
}

.nav-chevron {
  flex-shrink: 0;
  color: var(--ae-text-muted);
  transition: transform var(--ae-duration-fast) var(--ae-ease-standard);
}

.nav-chevron--open {
  transform: rotate(90deg);
  color: var(--ae-accent-primary);
}

.sidebar-subnav {
  display: flex;
  flex-direction: column;
  gap: 2px;
  margin: 2px 0 4px 18px;
  padding-left: 10px;
  border-left: 1px solid var(--ae-border-subtle);
}

.subnav-link {
  position: relative;
  display: flex;
  align-items: center;
  gap: 8px;
  padding: 6px 8px;
  border-radius: 5px;
  color: var(--ae-text-secondary);
  font-size: 12.25px;
  font-weight: 500;
  transition: all var(--ae-duration-fast) var(--ae-ease-standard);
}

.subnav-link:hover {
  background: var(--ae-bg-hover);
  color: var(--ae-text-primary);
}

.subnav-link--active {
  background: var(--ae-accent-primary-soft);
  color: var(--ae-accent-primary);
  font-weight: 600;
}

.subnav-icon {
  width: 15px;
  height: 15px;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  flex-shrink: 0;
}

.nav-icon {
  width: 20px;
  height: 20px;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  flex-shrink: 0;
}

.nav-label {
  flex: 1;
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
}

.nav-badge {
  font-size: 10.5px;
  padding: 1px 6px;
  border-radius: 4px;
}

.nav-badge--alert {
  background: var(--ae-amber-bg);
  color: var(--ae-amber-fg);
  border: 1px solid var(--ae-amber-border);
}

/* Main Content */
.ae-content {
  overflow-y: auto;
  padding: 20px 24px 32px;
  min-width: 0;
  min-height: 0;
}

.ae-content--flush {
  padding: 0;
  overflow: hidden;
  display: flex;
  flex-direction: column;
}

.flush-inner {
  flex: 1;
  min-height: 0;
  height: 100%;
  width: 100%;
  display: flex;
  flex-direction: column;
  overflow: hidden;
}

.ae-content-inner {
  max-width: var(--ae-content-max);
  margin: 0 auto;
}

/* Mobile Bottom Nav */
.ae-bottom-nav {
  display: none;
}

@media (max-width: 959px) {
  .work-shell,
  .config-shell {
    grid-template-columns: 1fr;
  }

  .work-icon-rail,
  .ae-sidebar {
    display: none;
  }

  .ae-content:not(.ae-content--flush) {
    padding: 14px 14px calc(var(--ae-bottom-nav-height) + var(--ae-safe-bottom, env(safe-area-inset-bottom, 0px)) + 24px);
    -webkit-overflow-scrolling: touch;
  }

  .ae-content--flush {
    padding-bottom: calc(var(--ae-bottom-nav-height) + var(--ae-safe-bottom, env(safe-area-inset-bottom, 0px)));
  }

  .toast-stack {
    left: 12px;
    right: 12px;
    bottom: calc(var(--ae-bottom-nav-height) + var(--ae-safe-bottom, env(safe-area-inset-bottom, 0px)) + 12px);
    max-width: none;
  }

  .ae-keyboard-open {
    --ae-bottom-nav-height: 0px;
  }

  .ae-keyboard-open .ae-content:not(.ae-content--flush) {
    padding-bottom: 14px;
  }

  .ae-keyboard-open .ae-content--flush {
    padding-bottom: 0;
  }

  .ae-keyboard-open .toast-stack {
    bottom: 12px;
  }

  .ae-bottom-nav {
    display: grid;
    position: fixed;
    left: 0;
    right: 0;
    bottom: 0;
    min-height: var(--ae-bottom-nav-height);
    background: var(--ae-bg-chrome);
    border-top: 1px solid var(--ae-border-subtle);
    z-index: 45;
  }

  .bottom-tab {
    position: relative;
    display: flex;
    flex-direction: column;
    align-items: center;
    justify-content: center;
    min-height: 52px;
    color: var(--ae-text-secondary);
    font-size: 11.5px;
    font-weight: 600;
  }

  .bottom-tab--active {
    color: var(--ae-accent-primary);
    box-shadow: inset 0 2px 0 var(--ae-accent-primary);
  }

  .bottom-tab__badge {
    position: absolute;
    top: 6px;
    right: 16px;
    font-size: 9.5px;
    min-width: 15px;
    height: 15px;
    padding: 0 4px;
    border-radius: 9999px;
    background: var(--ae-amber-fg);
    color: #0b0d11;
    display: inline-flex;
    align-items: center;
    justify-content: center;
  }
}

/* Toasts */
.toast-stack {
  position: fixed;
  right: 16px;
  bottom: 16px;
  z-index: 80;
  display: flex;
  flex-direction: column;
  gap: 8px;
  max-width: min(360px, calc(100vw - 32px));
}

.toast {
  background: var(--ae-bg-elevated);
  border: 1px solid var(--ae-border-default);
  border-left-width: 3px;
  border-radius: var(--ae-radius-md);
  padding: 10px 13px;
  box-shadow: var(--ae-shadow-popover);
  cursor: pointer;
}

.toast--info { border-left-color: var(--ae-accent-primary); }
.toast--success { border-left-color: var(--ae-emerald-fg); }
.toast--warning { border-left-color: var(--ae-amber-fg); }
.toast--danger { border-left-color: var(--ae-rose-fg); }

.toast__title {
  font-weight: 600;
  font-size: 12px;
}

.toast__detail {
  margin-top: 2px;
  font-size: 11.5px;
  color: var(--ae-text-secondary);
  word-break: break-word;
}

.toast__action {
  margin-top: 7px;
  display: inline-flex;
  align-items: center;
  gap: 4px;
  padding: 3px 9px;
  font-size: 11px;
  font-weight: 600;
  color: var(--ae-text-primary);
  background: var(--ae-bg-subtle);
  border: 1px solid var(--ae-border-default);
  border-radius: var(--ae-radius-sm);
  cursor: pointer;
}

.toast__action:hover {
  background: var(--ae-bg-hover);
  border-color: var(--ae-border-strong);
}

:global(.deeplink-confirm-backdrop) {
  position: fixed;
  inset: 0;
  z-index: 120;
  display: flex;
  align-items: center;
  justify-content: center;
  padding: 20px;
  background: rgba(6, 8, 12, 0.72);
  backdrop-filter: blur(8px);
}

:global(.deeplink-confirm-card) {
  width: min(440px, 100%);
  background: var(--ae-bg-elevated);
  border: 1px solid var(--ae-border-default);
  border-radius: var(--ae-radius-lg);
  padding: 18px 20px;
  box-shadow: var(--ae-shadow-popover);
  color: var(--ae-text-primary);
}

:global(.deeplink-confirm-card__title) {
  font-size: 14px;
  font-weight: 600;
  margin-bottom: 10px;
}

:global(.deeplink-confirm-card__body) {
  margin: 0 0 16px;
  white-space: pre-wrap;
  word-break: break-word;
  font-family: inherit;
  font-size: 12.5px;
  line-height: 1.5;
  color: var(--ae-text-secondary);
}

:global(.deeplink-confirm-card__actions) {
  display: flex;
  justify-content: flex-end;
  gap: 8px;
}
</style>
