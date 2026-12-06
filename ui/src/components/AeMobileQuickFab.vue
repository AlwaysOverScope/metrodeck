<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref } from 'vue';
import { useAppStore } from '@/stores/app';
import { isAndroidNativeApp, triggerHaptic } from '@/services/androidBridge';

const app = useAppStore();
const isAndroid = isAndroidNativeApp();

const sheetOpen = ref(false);
const draft = ref('');
const selectedAgentId = ref<string>('');
const immediateSend = ref(false);
const recording = ref(false);
const sending = ref(false);
const voiceHint = ref('');

interface SpeechRecognitionLike {
  lang: string;
  continuous: boolean;
  interimResults: boolean;
  onresult: ((ev: { results: ArrayLike<{ 0: { transcript: string }; isFinal?: boolean }> }) => void) | null;
  onerror: ((ev: { error?: string }) => void) | null;
  onend: (() => void) | null;
  start(): void;
  stop(): void;
}

let recognition: SpeechRecognitionLike | null = null;

const projectAgents = computed(() => {
  const pid = app.activeProject?.id;
  if (!pid) return app.agents;
  const scoped = app.agents.filter((a) => a.project_id === pid);
  return scoped.length > 0 ? scoped : app.agents;
});

const targetAgentId = computed(() => {
  if (selectedAgentId.value && app.agents.some((a) => a.entity_id === selectedAgentId.value)) {
    return selectedAgentId.value;
  }
  return projectAgents.value[0]?.entity_id ?? '';
});

const targetAgentOfflineInfra = computed(() => {
  const agent = app.agents.find((a) => a.entity_id === targetAgentId.value);
  if (!agent?.infra_id) return null;
  const inf = app.managedInfras.find((m) => m.id === agent.infra_id);
  return inf && inf.health === 'offline' ? inf : null;
});

function openSheet() {
  triggerHaptic('click');
  sheetOpen.value = true;
}

function closeSheet() {
  stopVoice();
  sheetOpen.value = false;
}

function toggleVoice() {
  if (recording.value) {
    stopVoice();
    return;
  }
  voiceHint.value = '';
  const win = window as unknown as {
    SpeechRecognition?: new () => SpeechRecognitionLike;
    webkitSpeechRecognition?: new () => SpeechRecognitionLike;
  };
  const Ctor = win.SpeechRecognition || win.webkitSpeechRecognition;
  if (!Ctor) {
    voiceHint.value = 'On-device SpeechRecognition unavailable — use your Android keyboard mic.';
    triggerHaptic('warning');
    return;
  }
  try {
    recognition = new Ctor();
    recognition.lang = navigator.language || 'en-US';
    recognition.continuous = true;
    recognition.interimResults = true;
    const baseText = draft.value.trim();
    recognition.onresult = (ev) => {
      const parts: string[] = [];
      for (let i = 0; i < ev.results.length; i++) {
        parts.push(ev.results[i][0].transcript);
      }
      const combined = parts.join(' ').trim();
      draft.value = baseText ? `${baseText} ${combined}` : combined;
    };
    recognition.onerror = (ev) => {
      voiceHint.value = ev.error ? `Voice error: ${ev.error}` : 'Voice capture interrupted.';
      recording.value = false;
    };
    recognition.onend = () => {
      recording.value = false;
    };
    recognition.start();
    recording.value = true;
    triggerHaptic('heavy');
  } catch {
    voiceHint.value = 'Microphone permission needed or unsupported.';
    recording.value = false;
  }
}

function stopVoice() {
  if (recognition) {
    try {
      recognition.stop();
    } catch {
      // ignore
    }
    recognition = null;
  }
  if (recording.value) {
    recording.value = false;
    triggerHaptic('tick');
  }
}

async function submitQuickAction() {
  const text = draft.value.trim();
  if (!text || sending.value) return;
  stopVoice();
  sending.value = true;
  try {
    if (targetAgentId.value) {
      await app.promptAgent(targetAgentId.value, {
        prompt: text,
        source: 'android_quick_fab',
        metadata: immediateSend.value ? { immediate: 'true' } : {},
      });
      triggerHaptic('success');
      app.addToast(
        'success',
        app.syncState === 'offline' ? 'Prompt Queued (Subway Outbox)' : 'Prompt Sent',
        text.slice(0, 60)
      );
    } else {
      app.addToast('warning', 'No agent selected', 'Start or connect to an agent session first.');
      return;
    }
    draft.value = '';
    sheetOpen.value = false;
  } catch (err) {
    triggerHaptic('deny');
    app.addToast('danger', 'Action failed', err instanceof Error ? err.message : String(err));
  } finally {
    sending.value = false;
  }
}

function onKeyDown(ev: KeyboardEvent) {
  if (ev.key === 'Escape' && sheetOpen.value) {
    closeSheet();
  }
}

onMounted(() => {
  window.addEventListener('keydown', onKeyDown);
});

onBeforeUnmount(() => {
  window.removeEventListener('keydown', onKeyDown);
  stopVoice();
});
</script>

<template>
  <!-- Thumb-zone Quick Prompt FAB -->
  <button
    type="button"
    class="ae-mobile-fab"
    :aria-label="isAndroid ? 'Quick Prompt' : 'Quick Voice Prompt'"
    :title="isAndroid ? 'Quick Prompt' : 'Quick Voice Prompt'"
    @click="openSheet"
  >
    <svg v-if="isAndroid" viewBox="0 0 24 24" width="22" height="22" fill="none" aria-hidden="true">
      <path d="M12 5v14M5 12h14" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" />
    </svg>
    <svg v-else viewBox="0 0 24 24" width="22" height="22" fill="none" aria-hidden="true">
      <rect x="9" y="3.5" width="6" height="10.5" rx="3" stroke="currentColor" stroke-width="2" />
      <path d="M5.5 11.5a6.5 6.5 0 0 0 13 0M12 18v3M8.5 21h7" stroke="currentColor" stroke-width="2" stroke-linecap="round" />
    </svg>
  </button>

  <Teleport to="body">
    <div v-if="sheetOpen" class="fab-backdrop" @click.self="closeSheet">
      <div class="fab-sheet" role="dialog" aria-label="Quick Prompt">
        <div class="fab-sheet__handle" aria-hidden="true" />
        <div class="fab-sheet__head">
          <span class="fab-title">Prompt Agent</span>
          <button type="button" class="ae-btn ae-btn--sm" @click="closeSheet">Done</button>
        </div>

        <div class="fab-agent-row">
          <select v-model="selectedAgentId" class="ae-input fab-select">
            <option v-if="projectAgents.length === 0" value="">No active agents</option>
            <option v-for="a in projectAgents" :key="a.entity_id" :value="a.entity_id">
              {{ a.name }} ({{ a.status }})
            </option>
          </select>
          <label class="fab-imm">
            <input v-model="immediateSend" type="checkbox" />
            <span>Send now</span>
          </label>
        </div>

        <p v-if="targetAgentOfflineInfra" class="fab-hint">
          {{ targetAgentOfflineInfra.name }} is offline — prompt will queue &amp; auto-drain on reconnect.
        </p>

        <textarea
          v-model="draft"
          rows="4"
          class="ae-input fab-textarea"
          placeholder="Type an instruction..."
        />

        <p v-if="!isAndroid && voiceHint" class="fab-hint">{{ voiceHint }}</p>

        <div class="fab-actions">
          <button
            v-if="!isAndroid"
            type="button"
            class="ae-btn fab-mic-btn"
            :class="{ 'fab-mic-btn--live': recording }"
            @click="toggleVoice"
          >
            {{ recording ? 'Stop Mic' : 'Voice Input' }}
          </button>
          <button
            type="button"
            class="ae-btn ae-btn--primary fab-send-btn"
            :disabled="!draft.trim() || sending || !targetAgentId"
            @click="submitQuickAction"
          >
            {{
              sending
                ? 'Sending…'
                : app.syncState === 'offline'
                  ? 'Queue Offline'
                  : targetAgentOfflineInfra
                    ? 'Queue for Reconnect'
                    : 'Send'
            }}
          </button>
        </div>
      </div>
    </div>
  </Teleport>
</template>

<style scoped>
.ae-mobile-fab {
  position: fixed;
  right: 16px;
  bottom: calc(72px + var(--ae-safe-bottom, env(safe-area-inset-bottom, 0px)));
  width: 54px;
  height: 54px;
  border-radius: 999px;
  border: 1px solid rgba(255, 255, 255, 0.16);
  background: linear-gradient(135deg, var(--ae-accent-primary), var(--ae-accent-voice));
  color: var(--ae-text-inverse);
  box-shadow: var(--ae-shadow-fab);
  display: inline-flex;
  align-items: center;
  justify-content: center;
  cursor: pointer;
  z-index: 48;
  transition: transform 140ms ease;
}

.ae-mobile-fab:active {
  transform: scale(0.94);
}

.fab-backdrop {
  position: fixed;
  inset: 0;
  background: var(--ae-bg-overlay);
  z-index: 95;
  display: flex;
  align-items: flex-end;
}

.fab-sheet {
  width: 100%;
  background: var(--ae-bg-elevated);
  border-top: 1px solid var(--ae-border-default);
  border-radius: 18px 18px 0 0;
  padding: 10px 16px calc(22px + var(--ae-safe-bottom, env(safe-area-inset-bottom, 0px)));
  display: flex;
  flex-direction: column;
  gap: 12px;
}

.fab-sheet__handle {
  width: 38px;
  height: 4px;
  border-radius: 999px;
  background: var(--ae-border-strong);
  margin: 0 auto;
}

.fab-sheet__head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
}

.fab-title {
  font-size: 14px;
  font-weight: 650;
  color: var(--ae-text-primary);
}

.fab-agent-row {
  display: flex;
  align-items: center;
  gap: 10px;
}

.fab-select {
  flex: 1;
  min-height: 42px;
}

.fab-imm {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  font-size: 12.5px;
  color: var(--ae-text-secondary);
  white-space: nowrap;
}

.fab-textarea {
  width: 100%;
  min-height: 96px;
  resize: none;
  font-size: 16px;
  line-height: 1.45;
}

.fab-hint {
  margin: 0;
  font-size: 12px;
  color: var(--ae-amber-fg);
}

.fab-actions {
  display: flex;
  gap: 10px;
}

.fab-mic-btn {
  flex: 1;
}

.fab-send-btn {
  flex: 1.3;
}

.fab-mic-btn,
.fab-send-btn {
  min-height: 48px;
  justify-content: center;
  font-size: 14.5px;
  font-weight: 650;
}

.fab-mic-btn--live {
  background: var(--ae-rose-bg);
  border-color: var(--ae-rose-border);
  color: var(--ae-rose-fg);
}
</style>
