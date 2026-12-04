<script setup lang="ts">
import { onBeforeUnmount, onMounted, ref } from 'vue';

const props = defineProps<{
  status: string;
  progress: number;
  serverUrl?: string;
}>();

const emit = defineEmits<{
  (e: 'skip'): void;
}>();

const showSkipOption = ref(false);
let skipTimer: ReturnType<typeof setTimeout> | null = null;

onMounted(() => {
  skipTimer = setTimeout(() => {
    showSkipOption.value = true;
  }, 2600);
});

onBeforeUnmount(() => {
  if (skipTimer) clearTimeout(skipTimer);
});
</script>

<template>
  <div class="ae-boot" role="status" aria-live="polite" aria-busy="true">
    <div class="ae-boot__glow" aria-hidden="true" />

    <div class="ae-boot__center">
      <!-- Brand emblem with subtle orbital ring -->
      <div class="ae-boot__emblem" aria-hidden="true">
        <span class="ae-boot__ring ae-boot__ring--outer" />
        <span class="ae-boot__ring ae-boot__ring--spinner" />
        <div class="ae-boot__mark">
          <svg viewBox="0 0 24 24" width="24" height="24" fill="none">
            <circle
              cx="12"
              cy="12"
              r="9.25"
              stroke="currentColor"
              stroke-width="1.65"
              opacity="0.32"
            />
            <path
              d="M7.5 12a4.5 4.5 0 0 1 9 0"
              stroke="currentColor"
              stroke-width="1.9"
              stroke-linecap="round"
            />
            <circle cx="12" cy="12" r="2.2" fill="currentColor" />
            <path
              d="M12 14.2v4.3"
              stroke="currentColor"
              stroke-width="1.75"
              stroke-linecap="round"
            />
          </svg>
        </div>
      </div>

      <div class="ae-boot__wordmark">METRODECK</div>

      <!-- Precision progress bar -->
      <div class="ae-boot__track" aria-hidden="true">
        <div
          class="ae-boot__fill"
          :style="{ width: `${Math.max(8, Math.min(100, props.progress))}%` }"
        />
      </div>

      <div class="ae-boot__status mono">{{ props.status }}</div>

      <Transition name="skip-reveal">
        <div v-if="showSkipOption" class="ae-boot__fallback">
          <span v-if="props.serverUrl" class="ae-boot__endpoint mono">
            {{ props.serverUrl }}
          </span>
          <button type="button" class="ae-boot__skip" @click="emit('skip')">
            Continue offline
          </button>
        </div>
      </Transition>
    </div>
  </div>
</template>

<style scoped>
.ae-boot {
  position: absolute;
  inset: 0;
  z-index: 60;
  display: flex;
  align-items: center;
  justify-content: center;
  padding-top: env(safe-area-inset-top, 0px);
  padding-bottom: env(safe-area-inset-bottom, 0px);
  background: var(--ae-bg-canvas);
  overflow: hidden;
  user-select: none;
}

.ae-boot__glow {
  position: absolute;
  inset: 0;
  background:
    radial-gradient(ellipse 52% 38% at 50% 46%, rgba(46, 139, 255, 0.11), transparent 72%),
    var(--ae-bg-canvas-glow);
  pointer-events: none;
}

.ae-boot__center {
  position: relative;
  display: flex;
  flex-direction: column;
  align-items: center;
  gap: 14px;
  padding: 24px;
}

.ae-boot__emblem {
  position: relative;
  width: 64px;
  height: 64px;
  display: flex;
  align-items: center;
  justify-content: center;
  margin-bottom: 2px;
}

.ae-boot__ring {
  position: absolute;
  inset: 0;
  border-radius: 9999px;
}

.ae-boot__ring--outer {
  border: 1px solid var(--ae-border-subtle);
  background: var(--ae-bg-surface);
  box-shadow: var(--ae-shadow-card);
}

.ae-boot__ring--spinner {
  inset: -1px;
  border: 1.5px solid transparent;
  border-top-color: var(--ae-accent-primary);
  border-right-color: rgba(46, 139, 255, 0.35);
  animation: ae-boot-spin 1.15s cubic-bezier(0.45, 0.05, 0.55, 0.95) infinite;
}

.ae-boot__mark {
  position: relative;
  width: 44px;
  height: 44px;
  border-radius: 9999px;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  color: var(--ae-accent-primary);
  background: var(--ae-accent-primary-soft);
}

.ae-boot__wordmark {
  font-size: 12.5px;
  font-weight: 700;
  letter-spacing: 0.16em;
  color: var(--ae-text-primary);
}

.ae-boot__track {
  position: relative;
  width: 176px;
  height: 2.5px;
  border-radius: 9999px;
  background: var(--ae-border-subtle);
  overflow: hidden;
}

.ae-boot__fill {
  position: relative;
  height: 100%;
  border-radius: 9999px;
  background: linear-gradient(90deg, var(--ae-accent-primary), var(--ae-accent-primary-hover));
  box-shadow: 0 0 10px rgba(46, 139, 255, 0.55);
  transition: width 240ms var(--ae-ease-out-expo);
}

.ae-boot__fill::after {
  content: '';
  position: absolute;
  inset: 0;
  background: linear-gradient(
    90deg,
    transparent 0%,
    rgba(255, 255, 255, 0.45) 50%,
    transparent 100%
  );
  animation: ae-boot-shimmer 1.3s ease-in-out infinite;
}

.ae-boot__status {
  font-size: 11px;
  color: var(--ae-text-muted);
  letter-spacing: 0.01em;
  min-height: 16px;
}

.ae-boot__fallback {
  margin-top: 8px;
  display: flex;
  flex-direction: column;
  align-items: center;
  gap: 8px;
}

.ae-boot__endpoint {
  font-size: 10.5px;
  color: var(--ae-text-muted);
  opacity: 0.8;
}

.ae-boot__skip {
  min-height: 40px;
  padding: 0 16px;
  border-radius: var(--ae-radius-sm);
  border: 1px solid var(--ae-border-default);
  background: var(--ae-bg-surface);
  color: var(--ae-text-secondary);
  font-size: 12.5px;
  font-weight: 500;
  cursor: pointer;
  transition:
    background var(--ae-duration-fast) var(--ae-ease-standard),
    color var(--ae-duration-fast) var(--ae-ease-standard),
    border-color var(--ae-duration-fast) var(--ae-ease-standard);
}

.ae-boot__skip:hover {
  background: var(--ae-bg-hover);
  color: var(--ae-text-primary);
  border-color: var(--ae-border-strong);
}

@keyframes ae-boot-spin {
  to {
    transform: rotate(360deg);
  }
}

@keyframes ae-boot-shimmer {
  0% {
    transform: translateX(-100%);
  }
  100% {
    transform: translateX(180%);
  }
}

.skip-reveal-enter-active {
  transition: opacity 220ms var(--ae-ease-out-expo), transform 220ms var(--ae-ease-out-expo);
}

.skip-reveal-enter-from {
  opacity: 0;
  transform: translateY(4px);
}
</style>
