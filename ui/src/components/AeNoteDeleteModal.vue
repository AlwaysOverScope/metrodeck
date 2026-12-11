<script setup lang="ts">
import { computed, nextTick, onUnmounted, ref, watch } from 'vue';
import {
  analyzeNoteDeleteImpact,
  isNoteDeleteConfirmed,
  type NoteDeleteEntryLike,
} from '@/utils/noteDeleteGuard';

const props = withDefaults(
  defineProps<{
    target: NoteDeleteEntryLike | null;
    entries: readonly NoteDeleteEntryLike[];
    deleting?: boolean;
    errorMsg?: string;
    nounOverride?: string;
  }>(),
  {
    deleting: false,
    errorMsg: '',
    nounOverride: '',
  }
);

const emit = defineEmits<{
  (e: 'cancel'): void;
  (e: 'confirm'): void;
}>();

const typedName = ref('');
const cancelBtnRef = ref<HTMLButtonElement | null>(null);
const confirmInputRef = ref<HTMLInputElement | null>(null);

const impact = computed(() =>
  props.target ? analyzeNoteDeleteImpact(props.target, props.entries) : null
);

const effectiveLabel = computed(() => {
  if (!impact.value) return 'Note';
  if (props.nounOverride && impact.value.kind === 'note') return props.nounOverride;
  return impact.value.kindLabel;
});

const canConfirm = computed(() => {
  if (!impact.value || props.deleting) return false;
  return isNoteDeleteConfirmed(impact.value, typedName.value);
});

function close() {
  if (props.deleting) return;
  emit('cancel');
}

function submitConfirm() {
  if (!canConfirm.value) return;
  emit('confirm');
}

function onWindowKeydown(ev: KeyboardEvent) {
  if (!props.target) return;
  if (ev.key === 'Escape') {
    ev.preventDefault();
    ev.stopPropagation();
    close();
  }
}

watch(
  () => props.target,
  (next) => {
    typedName.value = '';
    if (typeof window !== 'undefined') {
      if (next) window.addEventListener('keydown', onWindowKeydown, true);
      else window.removeEventListener('keydown', onWindowKeydown, true);
    }
    if (next) {
      void nextTick(() => {
        if (impact.value?.requiresNameConfirmation) {
          confirmInputRef.value?.focus();
        } else {
          // Keep Cancel focused by default so an accidental Enter/Space cannot delete a note.
          cancelBtnRef.value?.focus();
        }
      });
    }
  },
  { immediate: true }
);

onUnmounted(() => {
  if (typeof window !== 'undefined') {
    window.removeEventListener('keydown', onWindowKeydown, true);
  }
});
</script>

<template>
  <Teleport to="body">
    <div
      v-if="target && impact"
      class="ndm-backdrop"
      role="dialog"
      aria-modal="true"
      aria-labelledby="ndm-title"
      @click.self="close"
    >
      <div class="ndm-card">
        <div class="ndm-head">
          <div class="ndm-icon" aria-hidden="true">
            <svg viewBox="0 0 18 18" width="16" height="16" fill="none">
              <path
                d="M3.5 5h11M6.8 5V3.6c0-.4.3-.8.8-.8h2.8c.4 0 .8.3.8.8V5M5 5l.7 9.4c0 .5.4.8.9.8h4.8c.5 0 .9-.3.9-.8L13 5"
                stroke="currentColor"
                stroke-width="1.45"
                stroke-linecap="round"
                stroke-linejoin="round"
              />
            </svg>
          </div>
          <div class="ndm-head-copy">
            <h3 id="ndm-title" class="ndm-title">
              Delete {{ effectiveLabel }} "{{ impact.displayName }}"?
            </h3>
            <div class="ndm-path mono">{{ impact.relPath }}</div>
          </div>
        </div>

        <p class="ndm-desc">
          <template v-if="impact.kind === 'folder'">
            <template v-if="impact.requiresNameConfirmation">
              This folder is not empty. Deleting it will permanently remove the folder and every
              nested item inside it from disk.
            </template>
            <template v-else>
              This empty folder will be permanently removed from your notes vault.
            </template>
          </template>
          <template v-else>
            This {{ effectiveLabel.toLowerCase() }} will be permanently removed from your notes
            vault. This action cannot be undone.
          </template>
        </p>

        <div
          v-if="impact.requiresNameConfirmation || impact.hasTwinContext"
          class="ndm-summary"
        >
          <div v-if="impact.nestedFilesCount > 0" class="ndm-row">
            <span>Nested files</span>
            <span class="mono">
              {{ impact.nestedFilesCount }}
              {{ impact.nestedFilesCount === 1 ? 'file' : 'files' }}
            </span>
          </div>
          <div v-if="impact.nestedFoldersCount > 0" class="ndm-row">
            <span>Nested subfolders</span>
            <span class="mono">
              {{ impact.nestedFoldersCount }}
              {{ impact.nestedFoldersCount === 1 ? 'folder' : 'folders' }}
            </span>
          </div>
          <div v-if="impact.hasTwinContext" class="ndm-row">
            <span>Companion context file</span>
            <span class="mono">Twin .context will also be removed</span>
          </div>
        </div>

        <div v-if="impact.requiresNameConfirmation" class="ndm-confirm-box">
          <label class="ndm-confirm-label" for="ndm-confirm-input">
            Type <code class="mono">{{ impact.confirmPhrase }}</code> to confirm permanent folder
            deletion:
          </label>
          <input
            id="ndm-confirm-input"
            ref="confirmInputRef"
            v-model="typedName"
            type="text"
            class="ndm-confirm-input mono"
            :placeholder="impact.confirmPhrase"
            autocomplete="off"
            spellcheck="false"
            @keydown.enter.prevent="submitConfirm"
          />
        </div>

        <div v-if="errorMsg" class="ndm-error">
          {{ errorMsg }}
        </div>

        <div class="ndm-actions">
          <button
            ref="cancelBtnRef"
            type="button"
            class="ae-btn ae-btn--ghost"
            :disabled="deleting"
            @click="close"
          >
            Cancel
          </button>
          <button
            type="button"
            class="ae-btn ae-btn--danger"
            :disabled="!canConfirm"
            @click="submitConfirm"
          >
            {{ deleting ? 'Deleting…' : `Delete ${effectiveLabel}` }}
          </button>
        </div>
      </div>
    </div>
  </Teleport>
</template>

<style scoped>
.ndm-backdrop {
  position: fixed;
  inset: 0;
  z-index: 290;
  display: flex;
  align-items: center;
  justify-content: center;
  padding: 20px;
  background: rgba(6, 8, 12, 0.72);
  backdrop-filter: blur(8px);
}

.ndm-card {
  width: min(460px, 100%);
  border-radius: 14px;
  border: 1px solid var(--ae-border-default);
  background: var(--ae-bg-elevated);
  box-shadow: 0 24px 64px rgba(0, 0, 0, 0.48);
  padding: 20px;
  display: flex;
  flex-direction: column;
  gap: 14px;
}

.ndm-head {
  display: flex;
  align-items: flex-start;
  gap: 12px;
}

.ndm-icon {
  width: 34px;
  height: 34px;
  border-radius: 10px;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  flex-shrink: 0;
  color: var(--ae-rose-fg);
  background: var(--ae-rose-bg);
  border: 1px solid color-mix(in srgb, var(--ae-rose-fg) 24%, transparent);
}

.ndm-head-copy {
  min-width: 0;
  flex: 1;
}

.ndm-title {
  margin: 0;
  font-size: 15px;
  font-weight: 650;
  line-height: 1.3;
  color: var(--ae-text-primary);
  word-break: break-word;
}

.ndm-path {
  margin-top: 3px;
  font-size: 11px;
  color: var(--ae-text-muted);
  word-break: break-all;
}

.ndm-desc {
  margin: 0;
  font-size: 13px;
  line-height: 1.5;
  color: var(--ae-text-secondary);
}

.ndm-summary {
  display: flex;
  flex-direction: column;
  gap: 6px;
  padding: 10px 12px;
  border-radius: 10px;
  border: 1px solid var(--ae-border-subtle);
  background: var(--ae-bg-surface);
}

.ndm-row {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
  font-size: 12px;
  color: var(--ae-text-secondary);
}

.ndm-row .mono {
  color: var(--ae-text-primary);
  font-weight: 550;
}

.ndm-confirm-box {
  display: flex;
  flex-direction: column;
  gap: 6px;
}

.ndm-confirm-label {
  font-size: 12px;
  color: var(--ae-text-secondary);
  line-height: 1.45;
}

.ndm-confirm-label code {
  padding: 1px 5px;
  border-radius: 4px;
  background: var(--ae-bg-surface);
  border: 1px solid var(--ae-border-subtle);
  color: var(--ae-text-primary);
}

.ndm-confirm-input {
  width: 100%;
  height: 34px;
  padding: 0 10px;
  border-radius: 8px;
  border: 1px solid var(--ae-border-default);
  background: var(--ae-bg-surface);
  color: var(--ae-text-primary);
  font-size: 12.5px;
  outline: none;
  transition: border-color 120ms ease, box-shadow 120ms ease;
}

.ndm-confirm-input:focus {
  border-color: var(--ae-rose-fg);
  box-shadow: 0 0 0 2px color-mix(in srgb, var(--ae-rose-fg) 22%, transparent);
}

.ndm-error {
  padding: 8px 10px;
  border-radius: 8px;
  background: var(--ae-rose-bg);
  color: var(--ae-rose-fg);
  font-size: 12px;
}

.ndm-actions {
  display: flex;
  justify-content: flex-end;
  gap: 8px;
  margin-top: 2px;
}
</style>
