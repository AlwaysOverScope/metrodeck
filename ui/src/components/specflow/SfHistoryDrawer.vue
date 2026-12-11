<script setup lang="ts">
import { computed, ref, watch } from 'vue';
import { useSpecFlowStore } from '@/stores/specflow';
import AeProviderLogo from '@/components/AeProviderLogo.vue';
import type { NoteVersionItem } from '@/types/protocol';

const props = defineProps<{
  target: 'doc' | 'context';
  filePath: string | null;
}>();

const emit = defineEmits<{
  (e: 'close'): void;
  (e: 'open-agent', agentId: string): void;
}>();

const sf = useSpecFlowStore();

const expandedVersionId = ref<string | null>(null);

const isBoard = computed(() => sf.isBoardPath(props.filePath));
const versions = computed<NoteVersionItem[]>(() => sf.getHistoryItems(props.filePath));
const canUndo = computed(() => sf.canUndoPath(props.filePath));
const canRedo = computed(() => sf.canRedoPath(props.filePath));

const liveAgentIds = computed(() => new Set(sf.projectAgents.map((a) => a.entity_id)));

function providerForRuntime(raw?: string | null): string {
  const s = (raw || '').toLowerCase();
  if (s.includes('claude') || s.includes('anthropic')) return 'anthropic';
  if (s.includes('codex') || s.includes('openai') || s.includes('gpt')) return 'openai';
  return 'gemini';
}

function formatTimestamp(iso: string): string {
  try {
    const d = new Date(iso);
    const today = new Date();
    const sameDay =
      d.getFullYear() === today.getFullYear() &&
      d.getMonth() === today.getMonth() &&
      d.getDate() === today.getDate();
    if (sameDay) {
      return d.toLocaleTimeString([], { hour: '2-digit', minute: '2-digit', second: '2-digit' });
    }
    return d.toLocaleString([], {
      month: 'short',
      day: 'numeric',
      hour: '2-digit',
      minute: '2-digit',
    });
  } catch {
    return iso;
  }
}

async function refresh() {
  if (!props.filePath) return;
  const list = await sf.fetchHistoryForPath(props.filePath);
  if (
    !expandedVersionId.value &&
    !isBoard.value &&
    list[0] &&
    list[0].diff_lines.length > 0
  ) {
    expandedVersionId.value = list[0].version_id;
  }
}

async function handleUndo() {
  const ok = await sf.undoTarget(props.target);
  if (ok && props.filePath) {
    setTimeout(() => {
      if (props.filePath) void sf.fetchHistoryForPath(props.filePath);
    }, 650);
  }
}

async function handleRedo() {
  const ok = await sf.redoTarget(props.target);
  if (ok && props.filePath) {
    setTimeout(() => {
      if (props.filePath) void sf.fetchHistoryForPath(props.filePath);
    }, 650);
  }
}

async function handleRestore(v: NoteVersionItem) {
  await sf.restoreHistoryVersion(props.target, v);
}

watch(
  () => props.filePath,
  (nextPath) => {
    expandedVersionId.value = null;
    if (nextPath) void refresh();
  },
  { immediate: true }
);
</script>

<template>
  <aside class="sf-hist-drawer" aria-label="Version History">
    <header class="sf-hist-head">
      <div class="sf-hist-head__title-wrap">
        <span class="sf-hist-head__title">Version History</span>
        <span v-if="filePath" class="sf-hist-file mono" :title="filePath">
          {{ filePath.split('/').pop() }}
        </span>
      </div>
      <div class="sf-hist-head__acts">
        <button
          type="button"
          class="sf-hist-icon-btn"
          title="Refresh history"
          :disabled="sf.loadingHistory || !filePath"
          @click="refresh"
        >
          <svg
            width="13"
            height="13"
            viewBox="0 0 16 16"
            fill="none"
            :class="{ 'is-spin': sf.loadingHistory }"
          >
            <path
              d="M13.2 8a5.2 5.2 0 1 1-1.3-3.4M13.2 2.8v2.6h-2.6"
              stroke="currentColor"
              stroke-width="1.45"
              stroke-linecap="round"
              stroke-linejoin="round"
            />
          </svg>
        </button>
        <button
          type="button"
          class="sf-hist-icon-btn"
          aria-label="Close history"
          @click="emit('close')"
        >
          <svg width="13" height="13" viewBox="0 0 16 16" fill="none">
            <path
              d="M4 4l8 8M12 4l-8 8"
              stroke="currentColor"
              stroke-width="1.5"
              stroke-linecap="round"
            />
          </svg>
        </button>
      </div>
    </header>

    <!-- Quick Undo / Redo Strip -->
    <div class="sf-hist-toolbar">
      <button
        type="button"
        class="sf-hist-action"
        :disabled="!canUndo || sf.restoringHistory"
        title="Undo (Ctrl+Z)"
        @click="handleUndo"
      >
        <svg width="13" height="13" viewBox="0 0 16 16" fill="none">
          <path
            d="M5.5 4.2 2.4 7.3l3.1 3.1M2.7 7.3h6.4a3.6 3.6 0 1 1 0 7.2H7.5"
            stroke="currentColor"
            stroke-width="1.4"
            stroke-linecap="round"
            stroke-linejoin="round"
          />
        </svg>
        <span>Undo</span>
      </button>
      <button
        type="button"
        class="sf-hist-action"
        :disabled="!canRedo || sf.restoringHistory"
        title="Redo (Ctrl+Shift+Z)"
        @click="handleRedo"
      >
        <svg width="13" height="13" viewBox="0 0 16 16" fill="none">
          <path
            d="M10.5 4.2 13.6 7.3l-3.1 3.1M13.3 7.3H6.9a3.6 3.6 0 1 0 0 7.2h1.6"
            stroke="currentColor"
            stroke-width="1.4"
            stroke-linecap="round"
            stroke-linejoin="round"
          />
        </svg>
        <span>Redo</span>
      </button>
      <span class="sf-hist-count mono">
        {{ versions.length }} snapshot{{ versions.length === 1 ? '' : 's' }}
      </span>
    </div>

    <div class="sf-hist-body">
      <div v-if="!filePath" class="sf-hist-empty">
        Select a spec note, canvas board, or context file to view its version history.
      </div>

      <div v-else-if="sf.loadingHistory && versions.length === 0" class="sf-hist-empty">
        Loading version history…
      </div>

      <div v-else-if="versions.length === 0" class="sf-hist-empty">
        No saved snapshots yet. Versions appear automatically as you or agents edit this
        {{ isBoard ? 'canvas' : target === 'context' ? 'twin .context file' : 'spec' }}.
      </div>

      <div v-else class="sf-hist-list">
        <article
          v-for="(v, vIdx) in versions"
          :key="v.version_id"
          class="sf-ver-card"
          :class="{
            'sf-ver-card--session': v.author_kind === 'session',
            'sf-ver-card--current': vIdx === 0,
          }"
        >
          <div
            class="sf-ver-head"
            @click="
              expandedVersionId =
                expandedVersionId === v.version_id ? null : v.version_id
            "
          >
            <div class="sf-ver-author">
              <AeProviderLogo
                v-if="v.author_kind === 'session'"
                :provider="providerForRuntime(v.runtime || v.author_label)"
                size="sm"
              />
              <span
                v-else
                class="sf-ver-dot"
                :class="`sf-ver-dot--${v.author_kind}`"
              />
              <div class="sf-ver-meta">
                <div class="sf-ver-name-row">
                  <span class="sf-ver-name">{{ v.author_label }}</span>
                  <span v-if="vIdx === 0" class="sf-ver-pill sf-ver-pill--cur">
                    Current
                  </span>
                  <span
                    v-else-if="v.author_kind === 'restore'"
                    class="sf-ver-pill"
                  >
                    Restored
                  </span>
                  <span
                    v-else-if="v.author_kind === 'checkpoint'"
                    class="sf-ver-pill"
                  >
                    Checkpoint
                  </span>
                </div>
                <div class="sf-ver-summary">{{ v.summary }}</div>
              </div>
            </div>

            <div class="sf-ver-stats mono">
              <span v-if="v.added_lines > 0" class="sf-stat-add">+{{ v.added_lines }}</span>
              <span v-if="v.removed_lines > 0" class="sf-stat-del">-{{ v.removed_lines }}</span>
            </div>
          </div>

          <!-- Expandable Diff Preview -->
          <div
            v-if="expandedVersionId === v.version_id && v.diff_lines.length > 0"
            class="sf-diff-box mono"
          >
            <div
              v-for="(line, lIdx) in v.diff_lines.slice(0, 90)"
              :key="lIdx"
              class="sf-diff-line"
              :class="`sf-diff-line--${line.kind}`"
            >
              <span class="sf-diff-sign">
                {{ line.kind === 'add' ? '+' : line.kind === 'del' ? '-' : ' ' }}
              </span>
              <span class="sf-diff-text">{{ line.text || ' ' }}</span>
            </div>
            <div v-if="v.diff_lines.length > 90" class="sf-diff-more">
              … {{ v.diff_lines.length - 90 }} more lines
            </div>
          </div>

          <div class="sf-ver-foot">
            <span class="sf-ver-time mono">{{ formatTimestamp(v.created_at) }}</span>
            <div class="sf-ver-foot-acts">
              <button
                v-if="
                  v.author_kind === 'session' &&
                  v.session_id &&
                  liveAgentIds.has(v.session_id)
                "
                type="button"
                class="sf-ver-btn"
                @click="emit('open-agent', v.session_id!)"
              >
                Agent
              </button>
              <button
                v-if="v.diff_lines.length > 0"
                type="button"
                class="sf-ver-btn"
                @click="
                  expandedVersionId =
                    expandedVersionId === v.version_id ? null : v.version_id
                "
              >
                {{
                  expandedVersionId === v.version_id
                    ? 'Hide diff'
                    : isBoard
                      ? 'JSON diff'
                      : 'Diff'
                }}
              </button>
              <button
                v-if="vIdx > 0"
                type="button"
                class="sf-ver-btn sf-ver-btn--restore"
                :disabled="sf.restoringHistory"
                @click="handleRestore(v)"
              >
                Restore
              </button>
            </div>
          </div>
        </article>
      </div>
    </div>
  </aside>
</template>

<style scoped>
.sf-hist-drawer {
  width: 360px;
  max-width: 100vw;
  flex-shrink: 0;
  display: flex;
  flex-direction: column;
  border-left: 1px solid var(--ae-border-subtle, rgba(255, 255, 255, 0.08));
  background: var(--ae-bg-elevated, #10121a);
  min-height: 0;
}

.sf-hist-head {
  height: 48px;
  padding: 0 14px;
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  border-bottom: 1px solid var(--ae-border-subtle, rgba(255, 255, 255, 0.08));
  flex-shrink: 0;
}

.sf-hist-head__title-wrap {
  display: flex;
  align-items: center;
  gap: 8px;
  min-width: 0;
}

.sf-hist-head__title {
  font-size: 13px;
  font-weight: 700;
  color: var(--ae-text-primary, #f3f4fa);
  white-space: nowrap;
}

.sf-hist-file {
  font-size: 11px;
  padding: 1px 6px;
  border-radius: 5px;
  background: rgba(255, 255, 255, 0.06);
  color: var(--ae-text-muted, #8a92a6);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.sf-hist-head__acts {
  display: flex;
  align-items: center;
  gap: 4px;
}

.sf-hist-icon-btn {
  width: 26px;
  height: 26px;
  border-radius: 6px;
  border: 1px solid var(--ae-border-subtle, rgba(255, 255, 255, 0.09));
  background: transparent;
  color: var(--ae-text-secondary, #b5bccb);
  display: inline-flex;
  align-items: center;
  justify-content: center;
  cursor: pointer;
}

.sf-hist-icon-btn:hover:not(:disabled) {
  background: rgba(255, 255, 255, 0.07);
  color: var(--ae-text-primary, #f3f4fa);
}

.sf-hist-icon-btn:disabled {
  opacity: 0.45;
  cursor: default;
}

.is-spin {
  animation: sf-hist-spin 0.9s linear infinite;
}

@keyframes sf-hist-spin {
  to {
    transform: rotate(360deg);
  }
}

.sf-hist-toolbar {
  display: flex;
  align-items: center;
  gap: 6px;
  padding: 9px 14px;
  border-bottom: 1px solid var(--ae-border-subtle, rgba(255, 255, 255, 0.07));
  flex-shrink: 0;
}

.sf-hist-action {
  height: 27px;
  padding: 0 9px;
  border-radius: 6px;
  border: 1px solid var(--ae-border-subtle, rgba(255, 255, 255, 0.11));
  background: rgba(255, 255, 255, 0.03);
  color: var(--ae-text-primary, #f3f4fa);
  font-size: 12px;
  font-weight: 600;
  display: inline-flex;
  align-items: center;
  gap: 5px;
  cursor: pointer;
}

.sf-hist-action:hover:not(:disabled) {
  background: rgba(255, 255, 255, 0.08);
}

.sf-hist-action:disabled {
  opacity: 0.38;
  cursor: default;
}

.sf-hist-count {
  margin-left: auto;
  font-size: 11px;
  color: var(--ae-text-muted, #8a92a6);
}

.sf-hist-body {
  flex: 1 1 auto;
  overflow-y: auto;
  padding: 12px;
}

.sf-hist-empty {
  padding: 20px 10px;
  font-size: 12.5px;
  line-height: 1.5;
  color: var(--ae-text-muted, #8a92a6);
  text-align: center;
}

.sf-hist-list {
  display: flex;
  flex-direction: column;
  gap: 9px;
}

.sf-ver-card {
  border-radius: 9px;
  border: 1px solid var(--ae-border-subtle, rgba(255, 255, 255, 0.08));
  background: var(--ae-bg-base, #0b0d12);
  padding: 10px 11px;
  display: flex;
  flex-direction: column;
  gap: 8px;
}

.sf-ver-card--session {
  border-color: color-mix(in srgb, var(--ae-accent-primary, #8b7dff) 30%, transparent);
}

.sf-ver-card--current {
  border-color: color-mix(in srgb, var(--ae-emerald-fg, #34d399) 34%, transparent);
}

.sf-ver-head {
  display: flex;
  align-items: flex-start;
  justify-content: space-between;
  gap: 8px;
  cursor: pointer;
}

.sf-ver-author {
  display: flex;
  align-items: flex-start;
  gap: 8px;
  min-width: 0;
}

.sf-ver-dot {
  width: 8px;
  height: 8px;
  border-radius: 50%;
  margin-top: 5px;
  flex-shrink: 0;
  background: var(--ae-text-muted, #8a92a6);
}

.sf-ver-dot--user {
  background: var(--ae-accent-primary, #8b7dff);
}

.sf-ver-dot--restore {
  background: var(--ae-amber-fg, #f59e0b);
}

.sf-ver-dot--checkpoint {
  background: var(--ae-accent-cyan, #38bdf8);
}

.sf-ver-dot--external {
  background: var(--ae-emerald-fg, #34d399);
}

.sf-ver-meta {
  min-width: 0;
}

.sf-ver-name-row {
  display: flex;
  align-items: center;
  gap: 6px;
  flex-wrap: wrap;
}

.sf-ver-name {
  font-size: 12.5px;
  font-weight: 600;
  color: var(--ae-text-primary, #f3f4fa);
}

.sf-ver-pill {
  font-size: 10px;
  font-weight: 600;
  padding: 1px 5px;
  border-radius: 4px;
  background: rgba(255, 255, 255, 0.08);
  color: var(--ae-text-secondary, #b5bccb);
}

.sf-ver-pill--cur {
  background: color-mix(in srgb, var(--ae-emerald-fg, #34d399) 18%, transparent);
  color: var(--ae-emerald-fg, #34d399);
}

.sf-ver-summary {
  margin-top: 2px;
  font-size: 12px;
  line-height: 1.4;
  color: var(--ae-text-secondary, #b5bccb);
  word-break: break-word;
}

.sf-ver-stats {
  display: flex;
  align-items: center;
  gap: 5px;
  font-size: 11px;
  flex-shrink: 0;
}

.sf-stat-add {
  color: var(--ae-emerald-fg, #34d399);
}

.sf-stat-del {
  color: var(--ae-danger-fg, #f87171);
}

.sf-diff-box {
  max-height: 220px;
  overflow: auto;
  border-radius: 6px;
  border: 1px solid var(--ae-border-subtle, rgba(255, 255, 255, 0.08));
  background: rgba(0, 0, 0, 0.22);
  font-size: 11px;
  line-height: 1.5;
  padding: 5px 0;
}

.sf-diff-line {
  display: flex;
  padding: 0 8px;
  white-space: pre-wrap;
  word-break: break-word;
}

.sf-diff-line--add {
  background: color-mix(in srgb, var(--ae-emerald-fg, #34d399) 14%, transparent);
  color: var(--ae-emerald-fg, #6ee7b7);
}

.sf-diff-line--del {
  background: color-mix(in srgb, var(--ae-danger-fg, #f87171) 14%, transparent);
  color: var(--ae-danger-fg, #fca5a5);
}

.sf-diff-line--same {
  color: var(--ae-text-muted, #8a92a6);
}

.sf-diff-sign {
  width: 14px;
  flex-shrink: 0;
  user-select: none;
  opacity: 0.8;
}

.sf-diff-text {
  flex: 1 1 auto;
  min-width: 0;
}

.sf-diff-more {
  padding: 4px 8px 2px;
  font-size: 10.5px;
  color: var(--ae-text-muted, #8a92a6);
}

.sf-ver-foot {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
}

.sf-ver-time {
  font-size: 10.5px;
  color: var(--ae-text-muted, #8a92a6);
}

.sf-ver-foot-acts {
  display: flex;
  align-items: center;
  gap: 5px;
}

.sf-ver-btn {
  height: 23px;
  padding: 0 8px;
  border-radius: 5px;
  border: 1px solid var(--ae-border-subtle, rgba(255, 255, 255, 0.1));
  background: transparent;
  color: var(--ae-text-secondary, #b5bccb);
  font-size: 11px;
  font-weight: 600;
  cursor: pointer;
}

.sf-ver-btn:hover:not(:disabled) {
  background: rgba(255, 255, 255, 0.08);
  color: var(--ae-text-primary, #f3f4fa);
}

.sf-ver-btn--restore {
  border-color: color-mix(in srgb, var(--ae-accent-primary, #8b7dff) 44%, transparent);
  background: color-mix(in srgb, var(--ae-accent-primary, #8b7dff) 14%, transparent);
  color: var(--ae-text-primary, #f3f4fa);
}

.sf-ver-btn--restore:hover:not(:disabled) {
  background: color-mix(in srgb, var(--ae-accent-primary, #8b7dff) 24%, transparent);
}

.sf-ver-btn:disabled {
  opacity: 0.45;
  cursor: default;
}

@media (max-width: 959px) {
  .sf-hist-drawer {
    position: fixed;
    top: calc(50px + var(--ae-safe-top, 0px));
    right: 0;
    bottom: calc(var(--ae-bottom-nav-height, 58px) + var(--ae-safe-bottom, 0px));
    z-index: 45;
    box-shadow: -8px 0 28px rgba(0, 0, 0, 0.45);
  }
}
</style>
