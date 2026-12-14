<script setup lang="ts">
/**
 * First-launch gate for the desktop app: installs the bundled MetroDeck Core daemon,
 * starts it, and waits for it to answer before the main app (and the sign-in picker)
 * is shown. Nothing behind this screen renders until it emits `done`.
 */
import { computed, onMounted, ref } from 'vue';
import AeBrandLogo from './AeBrandLogo.vue';
import { useAppStore } from '@/stores/app';
import { useSettingsStore } from '@/stores/settings';
import { loadDeviceSession } from '@/services/driveSync';
import { DEFAULT_LOCAL_DAEMON_URL, resolveAuthTokenForServerSwitch } from '@/utils/serverUrl';
import {
  ensureLocalDaemon,
  getDaemonSupervisorStatus,
  installLocalDaemon,
  openDaemonLogs,
} from '@/services/tauriBridge';

const emit = defineEmits<{
  (e: 'done'): void;
  (e: 'use-remote'): void;
}>();

const app = useAppStore();
const settings = useSettingsStore();

type StepId = 'install' | 'start' | 'connect';
type StepState = 'pending' | 'active' | 'done' | 'error';

const STEPS: { id: StepId; title: string; idle: string }[] = [
  { id: 'install', title: 'Install MetroDeck Core', idle: 'Copies the bundled Core daemon to this computer' },
  { id: 'start', title: 'Start Core', idle: 'Launches Core on 127.0.0.1:8420' },
  { id: 'connect', title: 'Connect', idle: 'Loads your workspace from Core' },
];

const state = ref<Record<StepId, StepState>>({ install: 'pending', start: 'pending', connect: 'pending' });
const detail = ref<Record<StepId, string>>({ install: '', start: '', connect: '' });
const errorMessage = ref<string | null>(null);
const logPath = ref<string | null>(null);
const running = ref(false);

const hasError = computed(() => errorMessage.value !== null);

function sleep(ms: number) {
  return new Promise((resolve) => setTimeout(resolve, ms));
}

function message(err: unknown): string {
  if (typeof err === 'string') return err;
  if (err instanceof Error) return err.message;
  return String(err);
}

function fail(step: StepId, msg: string) {
  state.value[step] = 'error';
  detail.value[step] = msg;
  errorMessage.value = msg;
}

async function run() {
  if (running.value) return;
  running.value = true;
  errorMessage.value = null;
  for (const s of STEPS) {
    if (state.value[s.id] !== 'done') {
      state.value[s.id] = 'pending';
      detail.value[s.id] = '';
    }
  }

  try {
    // 1. Install (or upgrade) the bundled daemon into a writable location.
    if (state.value.install !== 'done') {
      state.value.install = 'active';
      try {
        const res = await installLocalDaemon();
        if (res && res.action === 'no_bundle' && !res.binary_path) {
          return fail(
            'install',
            "This build doesn't include MetroDeck Core and none is installed on this computer."
          );
        }
        detail.value.install = res?.detail ?? 'Ready';
        state.value.install = 'done';
      } catch (err) {
        return fail('install', message(err));
      }
    }

    // 2. Start it and wait until /health answers.
    state.value.start = 'active';
    detail.value.start = 'Starting…';
    try {
      let st = await ensureLocalDaemon();
      logPath.value = st?.log_path ?? null;
      // ensureLocalDaemon() already waits up to 8s and throws immediately on early crash;
      // only poll briefly if the daemon is still warming up on a cold boot.
      for (let i = 0; i < 16 && st && !st.running; i += 1) {
        await sleep(500);
        st = await getDaemonSupervisorStatus();
      }
      if (!st?.running) {
        return fail('start', st?.detail || 'Core did not respond on 127.0.0.1:8420.');
      }
      detail.value.start = `Running${st.running_version ? ` · v${st.running_version}` : ''}`;
      state.value.start = 'done';
    } catch (err) {
      const st = await getDaemonSupervisorStatus().catch(() => null);
      logPath.value = st?.log_path ?? logPath.value;
      return fail('start', message(err));
    }

    // 3. Load the workspace and account so the sign-in picker can open next.
    // Ensure serverUrl has a valid http:// scheme (never bare `127.0.0.1:8420`) and
    // drop any foreign daemon's `mdk_ds_` device session before probing local Core.
    const prevUrl = settings.serverUrl;
    const prevToken = settings.authToken;
    settings.setServerUrl(DEFAULT_LOCAL_DAEMON_URL);
    const localDev = loadDeviceSession(DEFAULT_LOCAL_DAEMON_URL);
    const usableLocalDevToken =
      localDev && localDev.accessExpiresAt > Date.now() + 30_000 ? localDev.accessToken : null;
    if (prevToken.trim().startsWith('mdk_ds_') && prevToken.trim() !== usableLocalDevToken) {
      settings.authToken = resolveAuthTokenForServerSwitch({
        previousUrl: prevUrl === DEFAULT_LOCAL_DAEMON_URL ? '' : prevUrl,
        nextUrl: DEFAULT_LOCAL_DAEMON_URL,
        inputToken: prevToken,
        currentToken: prevToken,
        targetDeviceAccessToken: usableLocalDevToken,
        fallbackCloudIdToken: app.cloudSession?.idToken ?? null,
      });
    }

    state.value.connect = 'active';
    detail.value.connect = 'Loading workspace…';
    for (let i = 0; i < 20; i += 1) {
      await app.refreshAll(true).catch(() => false);
      await app.refreshAccountProfile().catch(() => null);
      if (app.accountProfile) break;
      await sleep(750);
    }
    if (!app.accountProfile) {
      return fail('connect', 'Core is running but did not return an account profile.');
    }
    detail.value.connect = 'Connected';
    state.value.connect = 'done';
    await sleep(350);
    emit('done');
  } finally {
    running.value = false;
  }
}

async function openLogs() {
  try {
    await openDaemonLogs();
  } catch {
    /* tray menu offers the same action */
  }
}

onMounted(() => {
  void run();
});
</script>

<template>
  <div class="core-setup" role="status" aria-live="polite" :aria-busy="running">
    <div class="core-setup__glow" aria-hidden="true" />

    <section class="core-setup__card">
      <header class="core-setup__head">
        <span class="core-setup__mark" aria-hidden="true"><AeBrandLogo :size="26" /></span>
        <div>
          <h1 class="core-setup__title">Setting up MetroDeck</h1>
          <p class="core-setup__sub">
            MetroDeck runs a local Core service that keeps your agents, projects and secrets on this
            computer. This only takes a moment.
          </p>
        </div>
      </header>

      <ol class="core-setup__steps">
        <li
          v-for="(step, idx) in STEPS"
          :key="step.id"
          class="core-setup__step"
          :class="`is-${state[step.id]}`"
        >
          <span class="core-setup__icon" aria-hidden="true">
            <svg v-if="state[step.id] === 'done'" viewBox="0 0 24 24" width="14" height="14" fill="none" stroke="currentColor" stroke-width="2.4" stroke-linecap="round" stroke-linejoin="round"><polyline points="5 12.5 10 17 19 7.5" /></svg>
            <svg v-else-if="state[step.id] === 'error'" viewBox="0 0 24 24" width="13" height="13" fill="none" stroke="currentColor" stroke-width="2.4" stroke-linecap="round"><path d="M7 7l10 10M17 7L7 17" /></svg>
            <span v-else-if="state[step.id] === 'active'" class="core-setup__spinner" />
            <span v-else class="core-setup__num mono">{{ idx + 1 }}</span>
          </span>
          <div class="core-setup__copy">
            <div class="core-setup__step-title">{{ step.title }}</div>
            <div class="core-setup__step-detail mono">{{ detail[step.id] || step.idle }}</div>
          </div>
        </li>
      </ol>

      <div v-if="hasError" class="core-setup__error" role="alert">
        <div class="core-setup__error-title">MetroDeck Core couldn't start</div>
        <p class="core-setup__error-body mono">{{ errorMessage }}</p>
        <p v-if="logPath" class="core-setup__error-log mono">Log: {{ logPath }}</p>
        <div class="core-setup__actions">
          <button type="button" class="ae-btn ae-btn--primary" :disabled="running" @click="run">
            Try Again
          </button>
          <button type="button" class="ae-btn" @click="openLogs">Open Logs</button>
        </div>
      </div>

      <footer class="core-setup__footer">
        <button type="button" class="core-setup__link" @click="emit('use-remote')">
          Connect to another machine instead
        </button>
      </footer>
    </section>
  </div>
</template>

<style scoped>
.core-setup {
  position: absolute;
  inset: 0;
  z-index: 70;
  display: flex;
  align-items: center;
  justify-content: center;
  padding: 24px;
  background: var(--ae-bg-canvas);
  overflow: auto;
}

.core-setup__glow {
  position: absolute;
  inset: 0;
  pointer-events: none;
  background:
    radial-gradient(ellipse 48% 36% at 30% 28%, var(--ae-hero-glow-1, rgba(139, 125, 255, 0.13)), transparent 72%),
    radial-gradient(ellipse 44% 34% at 74% 76%, var(--ae-hero-glow-2, rgba(88, 180, 255, 0.09)), transparent 72%);
}

.core-setup__card {
  position: relative;
  width: 100%;
  max-width: 520px;
  padding: 26px 26px 22px;
  border-radius: var(--radius-xl, 20px);
  border: 1px solid var(--ae-border-default);
  background: var(--ae-bg-surface);
  box-shadow: var(--ae-shadow-frame, 0 28px 80px -24px rgba(0, 0, 0, 0.88));
}

.core-setup__head {
  display: flex;
  gap: 14px;
  align-items: flex-start;
  margin-bottom: 22px;
}

.core-setup__mark {
  flex-shrink: 0;
  width: 44px;
  height: 44px;
  border-radius: 12px;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  color: var(--ae-accent-primary);
  background: var(--ae-accent-primary-soft);
  border: 1px solid var(--ae-accent-border, rgba(139, 125, 255, 0.4));
}

.core-setup__title {
  margin: 0 0 6px;
  font-size: 18px;
  font-weight: 650;
  color: var(--ae-text-primary);
}

.core-setup__sub {
  margin: 0;
  font-size: 13px;
  line-height: 1.5;
  color: var(--ae-text-secondary);
}

.core-setup__steps {
  list-style: none;
  margin: 0;
  padding: 0;
  display: flex;
  flex-direction: column;
  gap: 4px;
}

.core-setup__step {
  position: relative;
  display: flex;
  gap: 12px;
  align-items: flex-start;
  padding: 10px 12px;
  border-radius: var(--radius-md, 10px);
  border: 1px solid transparent;
  transition: background-color 0.2s ease, border-color 0.2s ease;
}

.core-setup__step.is-active {
  background: var(--ae-bg-elevated);
  border-color: var(--ae-border-subtle);
}

.core-setup__step.is-error {
  background: var(--ae-deny-bg, rgba(250, 112, 130, 0.12));
  border-color: var(--ae-deny-border, rgba(250, 112, 130, 0.32));
}

.core-setup__icon {
  flex-shrink: 0;
  width: 24px;
  height: 24px;
  margin-top: 1px;
  border-radius: 9999px;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  border: 1px solid var(--ae-border-default);
  color: var(--ae-text-muted);
}

.is-active .core-setup__icon {
  border-color: var(--ae-accent-border, rgba(139, 125, 255, 0.4));
}

.is-done .core-setup__icon {
  color: var(--ae-ok-fg, #34d399);
  background: var(--ae-ok-bg, rgba(52, 211, 153, 0.12));
  border-color: var(--ae-ok-border, rgba(52, 211, 153, 0.3));
}

.is-error .core-setup__icon {
  color: var(--ae-deny-fg, #fa7082);
  border-color: var(--ae-deny-border, rgba(250, 112, 130, 0.32));
}

.core-setup__num {
  font-size: 11px;
}

.core-setup__spinner {
  width: 12px;
  height: 12px;
  border-radius: 9999px;
  border: 1.6px solid var(--ae-border-default);
  border-top-color: var(--ae-accent-primary);
  animation: core-setup-spin 0.9s linear infinite;
}

.core-setup__copy {
  min-width: 0;
}

.core-setup__step-title {
  font-size: 13.5px;
  font-weight: 600;
  color: var(--ae-text-primary);
}

.is-pending .core-setup__step-title {
  color: var(--ae-text-secondary);
}

.core-setup__step-detail {
  margin-top: 3px;
  font-size: 11.5px;
  color: var(--ae-text-muted);
  overflow-wrap: anywhere;
}

.core-setup__error {
  margin-top: 16px;
  padding: 14px;
  border-radius: var(--radius-md, 10px);
  border: 1px solid var(--ae-border-default);
  background: var(--ae-bg-sunken);
}

.core-setup__error-title {
  font-size: 13px;
  font-weight: 600;
  color: var(--ae-text-primary);
}

.core-setup__error-body,
.core-setup__error-log {
  margin: 6px 0 0;
  font-size: 11.5px;
  line-height: 1.5;
  color: var(--ae-text-secondary);
  overflow-wrap: anywhere;
}

.core-setup__error-log {
  color: var(--ae-text-muted);
}

.core-setup__actions {
  margin-top: 12px;
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 8px;
}

.core-setup__footer {
  margin-top: 16px;
  padding-top: 12px;
  border-top: 1px solid var(--ae-border-subtle);
  display: flex;
  justify-content: flex-end;
}

.core-setup__link {
  margin-left: auto;
  padding: 0;
  border: 0;
  background: none;
  font-size: 12px;
  color: var(--ae-text-secondary);
  text-decoration: underline;
  text-underline-offset: 3px;
  cursor: pointer;
}

.core-setup__link:hover {
  color: var(--ae-text-primary);
}

@keyframes core-setup-spin {
  to {
    transform: rotate(360deg);
  }
}

@media (prefers-reduced-motion: reduce) {
  .core-setup__spinner {
    animation-duration: 2.4s;
  }
}
</style>
