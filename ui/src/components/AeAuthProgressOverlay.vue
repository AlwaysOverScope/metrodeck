<script setup lang="ts">
import { computed } from 'vue';
import AeBrandLogo from '@/components/AeBrandLogo.vue';
import type { OAuthFlowState } from '@/stores/app';

const props = defineProps<{
  flow: OAuthFlowState;
}>();

const emit = defineEmits<{
  (e: 'reopen'): void;
  (e: 'cancel'): void;
}>();

const providerLabel = computed(() => {
  const p = (props.flow.provider || '').toLowerCase();
  if (p === 'google') return 'Google';
  if (p === 'github') return 'GitHub';
  if (p === 'gitlab') return 'GitLab';
  if (p === 'oidc') return 'SSO';
  return p ? p.charAt(0).toUpperCase() + p.slice(1) : 'Account';
});

const stepIndex = computed(() => {
  switch (props.flow.phase) {
    case 'waiting_browser':
      return 0;
    case 'exchanging':
      return 1;
    case 'syncing':
      return 2;
    case 'connecting':
      return 3;
    default:
      return -1;
  }
});

const steps = [
  { key: 'browser', label: 'Sign in' },
  { key: 'verify', label: 'Verify' },
  { key: 'sync', label: 'Sync' },
  { key: 'connect', label: 'Connect' },
];

const isError = computed(() => props.flow.phase === 'error');
const isWaitingBrowser = computed(() => props.flow.phase === 'waiting_browser');
</script>

<template>
  <div class="auth-progress-overlay" role="dialog" aria-modal="true" :aria-label="flow.title">
    <div class="auth-progress-card">
      <div class="auth-progress-emblem" :class="{ 'auth-progress-emblem--error': isError }">
        <span v-if="!isError" class="auth-progress-ring" aria-hidden="true" />
        <span class="auth-progress-logo">
          <AeBrandLogo :size="36" />
        </span>
      </div>

      <div class="auth-progress-copy">
        <span class="auth-progress-kicker">{{ providerLabel }}</span>
        <h2 class="auth-progress-title">{{ flow.title }}</h2>
        <p class="auth-progress-detail">{{ flow.detail }}</p>
      </div>

      <div v-if="!isError" class="auth-progress-steps" aria-label="Sign-in progress">
        <div
          v-for="(s, idx) in steps"
          :key="s.key"
          class="auth-step"
          :class="{
            'auth-step--done': idx < stepIndex,
            'auth-step--active': idx === stepIndex,
          }"
        >
          <span class="auth-step__dot" aria-hidden="true">
            <svg
              v-if="idx < stepIndex"
              viewBox="0 0 12 12"
              width="9"
              height="9"
              fill="none"
            >
              <path
                d="M2.5 6.2 4.8 8.5 9.5 3.6"
                stroke="currentColor"
                stroke-width="1.8"
                stroke-linecap="round"
                stroke-linejoin="round"
              />
            </svg>
          </span>
          <span class="auth-step__label">{{ s.label }}</span>
        </div>
      </div>

      <div v-if="isError && flow.error" class="auth-progress-error" role="alert">
        {{ flow.error }}
      </div>

      <div class="auth-progress-actions">
        <button
          v-if="isWaitingBrowser && flow.authUrl"
          type="button"
          class="ae-btn ae-btn--primary auth-progress-btn"
          @click="emit('reopen')"
        >
          Open Browser Again ↗
        </button>

        <button
          v-if="isError"
          type="button"
          class="ae-btn ae-btn--primary auth-progress-btn"
          @click="emit('cancel')"
        >
          Back to Sign In
        </button>

        <button
          v-else
          type="button"
          class="ae-btn ae-btn--ghost auth-progress-cancel"
          @click="emit('cancel')"
        >
          Cancel
        </button>
      </div>
    </div>
  </div>
</template>

<style scoped>
.auth-progress-overlay {
  position: fixed;
  inset: 0;
  z-index: 1200;
  display: flex;
  align-items: center;
  justify-content: center;
  padding: 24px 20px;
  background: var(--ae-bg-canvas, #060608);
  backdrop-filter: blur(14px);
}

.auth-progress-card {
  width: min(390px, 100%);
  display: flex;
  flex-direction: column;
  align-items: center;
  text-align: center;
  gap: 20px;
  padding: 32px 24px 26px;
  border-radius: 18px;
  background: var(--ae-bg-surface, #101116);
  border: 1px solid var(--ae-border-default, rgba(255, 255, 255, 0.1));
  box-shadow: 0 24px 64px rgba(0, 0, 0, 0.42);
}

.auth-progress-emblem {
  position: relative;
  width: 72px;
  height: 72px;
  display: flex;
  align-items: center;
  justify-content: center;
}

.auth-progress-ring {
  position: absolute;
  inset: 0;
  border-radius: 50%;
  border: 2px solid var(--ae-border-subtle, rgba(255, 255, 255, 0.08));
  border-top-color: var(--ae-accent-primary, #8b7dff);
  border-right-color: var(--ae-emerald-fg, #34d399);
  animation: ae-auth-spin 1.15s linear infinite;
}

.auth-progress-emblem--error .auth-progress-logo {
  border-color: var(--ae-rose-border, rgba(244, 63, 94, 0.45));
  background: var(--ae-rose-bg, rgba(244, 63, 94, 0.12));
}

.auth-progress-logo {
  width: 56px;
  height: 56px;
  border-radius: 16px;
  display: flex;
  align-items: center;
  justify-content: center;
  background: var(--ae-bg-elevated, #171820);
  border: 1px solid var(--ae-border-subtle, rgba(255, 255, 255, 0.08));
}

.auth-progress-copy {
  display: flex;
  flex-direction: column;
  align-items: center;
  gap: 6px;
}

.auth-progress-kicker {
  font-size: 11px;
  font-weight: 600;
  letter-spacing: 0.08em;
  text-transform: uppercase;
  color: var(--ae-accent-primary, #8b7dff);
}

.auth-progress-title {
  margin: 0;
  font-size: 18px;
  font-weight: 650;
  letter-spacing: -0.02em;
  color: var(--ae-text-primary, #f3f4fa);
}

.auth-progress-detail {
  margin: 0;
  font-size: 13px;
  line-height: 1.48;
  color: var(--ae-text-secondary, #a2a6b8);
  max-width: 300px;
}

.auth-progress-steps {
  width: 100%;
  display: grid;
  grid-template-columns: repeat(4, 1fr);
  gap: 6px;
  padding: 10px 8px;
  border-radius: 12px;
  background: var(--ae-bg-sunken, rgba(0, 0, 0, 0.24));
  border: 1px solid var(--ae-border-subtle, rgba(255, 255, 255, 0.06));
}

.auth-step {
  display: flex;
  flex-direction: column;
  align-items: center;
  gap: 5px;
  color: var(--ae-text-muted, #6f7488);
  font-size: 11px;
  font-weight: 500;
}

.auth-step__dot {
  width: 18px;
  height: 18px;
  border-radius: 50%;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  border: 1.5px solid var(--ae-border-default, rgba(255, 255, 255, 0.16));
  background: transparent;
  transition: background 180ms ease, border-color 180ms ease;
}

.auth-step--active {
  color: var(--ae-text-primary, #f3f4fa);
  font-weight: 600;
}

.auth-step--active .auth-step__dot {
  border-color: var(--ae-accent-primary, #8b7dff);
  background: color-mix(in srgb, var(--ae-accent-primary, #8b7dff) 22%, transparent);
  box-shadow: 0 0 0 3px color-mix(in srgb, var(--ae-accent-primary, #8b7dff) 16%, transparent);
}

.auth-step--done {
  color: var(--ae-emerald-fg, #34d399);
}

.auth-step--done .auth-step__dot {
  border-color: var(--ae-emerald-fg, #34d399);
  background: color-mix(in srgb, var(--ae-emerald-fg, #34d399) 18%, transparent);
  color: var(--ae-emerald-fg, #34d399);
}

.auth-progress-error {
  width: 100%;
  padding: 10px 12px;
  border-radius: 10px;
  background: var(--ae-rose-bg, rgba(244, 63, 94, 0.12));
  border: 1px solid var(--ae-rose-border, rgba(244, 63, 94, 0.35));
  color: var(--ae-rose-fg, #fb7185);
  font-size: 12.5px;
  line-height: 1.45;
  word-break: break-word;
}

.auth-progress-actions {
  width: 100%;
  display: flex;
  flex-direction: column;
  gap: 8px;
  margin-top: 2px;
}

.auth-progress-btn {
  width: 100%;
  justify-content: center;
  min-height: 42px;
}

.auth-progress-cancel {
  width: 100%;
  justify-content: center;
  min-height: 36px;
  color: var(--ae-text-muted, #8a8fa3);
}

@keyframes ae-auth-spin {
  to {
    transform: rotate(360deg);
  }
}
</style>
