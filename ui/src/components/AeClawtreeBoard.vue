<script setup lang="ts">
import { computed, reactive, ref } from 'vue';
import type { ClawtreeSession, ClawtreeStatus } from '@/types/protocol';
import AeStatusBadge from './AeStatusBadge.vue';

const props = defineProps<{
  sessions: ClawtreeSession[];
}>();

const emit = defineEmits<{
  (e: 'send-message', payload: { to: string; message: string }): void;
  (e: 'select-entity', entityId: string): void;
}>();

const filterStatus = ref<ClawtreeStatus | 'all'>('all');
const drafts = reactive<Record<string, string>>({});

const statusOrder: ClawtreeStatus[] = [
  'needs_input',
  'working',
  'waiting_on_subagents',
  'idle',
];

const filteredSessions = computed(() => {
  const list =
    filterStatus.value === 'all'
      ? props.sessions
      : props.sessions.filter((s) => s.status === filterStatus.value);
  return [...list].sort(
    (a, b) => statusOrder.indexOf(a.status) - statusOrder.indexOf(b.status)
  );
});

function countBy(st: ClawtreeStatus) {
  return props.sessions.filter((s) => s.status === st).length;
}

function submitMessage(session: ClawtreeSession) {
  const msg = (drafts[session.name] ?? '').trim();
  if (!msg) return;
  emit('send-message', { to: session.name, message: msg });
  drafts[session.name] = '';
}
</script>

<template>
  <div class="clawtree-board">
    <div class="ae-segmented clawtree-filters">
      <button
        type="button"
        class="ae-segmented__btn"
        :class="{ 'ae-segmented__btn--active': filterStatus === 'all' }"
        @click="filterStatus = 'all'"
      >
        All <span class="mono muted">{{ sessions.length }}</span>
      </button>
      <button
        type="button"
        class="ae-segmented__btn"
        :class="{ 'ae-segmented__btn--active': filterStatus === 'needs_input' }"
        @click="filterStatus = 'needs_input'"
      >
        Needs Input <span class="mono muted">{{ countBy('needs_input') }}</span>
      </button>
      <button
        type="button"
        class="ae-segmented__btn"
        :class="{ 'ae-segmented__btn--active': filterStatus === 'working' }"
        @click="filterStatus = 'working'"
      >
        Working <span class="mono muted">{{ countBy('working') }}</span>
      </button>
      <button
        type="button"
        class="ae-segmented__btn"
        :class="{ 'ae-segmented__btn--active': filterStatus === 'waiting_on_subagents' }"
        @click="filterStatus = 'waiting_on_subagents'"
      >
        Subagents <span class="mono muted">{{ countBy('waiting_on_subagents') }}</span>
      </button>
      <button
        type="button"
        class="ae-segmented__btn"
        :class="{ 'ae-segmented__btn--active': filterStatus === 'idle' }"
        @click="filterStatus = 'idle'"
      >
        Idle <span class="mono muted">{{ countBy('idle') }}</span>
      </button>
    </div>

    <div v-if="filteredSessions.length === 0" class="ae-empty">
      No Clawtree sessions match this filter.
    </div>

    <TransitionGroup v-else name="ae-list" tag="div" class="ae-grid-2">
      <article
        v-for="s in filteredSessions"
        :key="s.name"
        class="ae-card ct-card"
        :class="{
          'ae-card--rail-warning': s.status === 'needs_input',
          'ae-card--rail-agent': s.status === 'working',
        }"
      >
        <div class="ct-head">
          <div style="min-width: 0">
            <div class="ct-title">{{ s.nickname || s.name }}</div>
            <div class="mono muted" style="font-size: 11px">{{ s.name }}</div>
          </div>
          <div class="ct-pills">
            <span class="ae-pill ae-pill--indigo mono">{{ s.agent }}</span>
            <AeStatusBadge :value="s.status" variant="clawtree" />
          </div>
        </div>

        <div class="ct-meta mono">
          <svg viewBox="0 0 16 16" width="13" height="13" fill="none" aria-hidden="true" style="flex-shrink: 0">
            <path
              d="M2.2 4.2c0-.7.5-1.2 1.2-1.2h3l1.3 1.4h4.9c.7 0 1.2.5 1.2 1.2v6.2c0 .7-.5 1.2-1.2 1.2H3.4c-.7 0-1.2-.5-1.2-1.2V4.2z"
              stroke="currentColor"
              stroke-width="1.3"
            />
          </svg>
          <span class="ct-folder">{{ s.folder }}</span>
          <span v-if="s.project_id" class="muted">· {{ s.project_id }}</span>
        </div>

        <form class="ct-prompt-bar" @submit.prevent="submitMessage(s)">
          <input
            v-model="drafts[s.name]"
            type="text"
            class="ae-input"
            :placeholder="`Message ${s.nickname || s.name}…`"
          />
          <button
            type="submit"
            class="ae-btn ae-btn--primary"
            :disabled="!(drafts[s.name] ?? '').trim()"
          >
            Send
          </button>
        </form>

        <div v-if="s.entity_id" class="ct-footer">
          <button
            type="button"
            class="ae-btn ae-btn--ghost ae-btn--sm"
            @click="emit('select-entity', s.entity_id!)"
          >
            Open Shell →
          </button>
        </div>
      </article>
    </TransitionGroup>
  </div>
</template>

<style scoped>
.clawtree-board {
  display: flex;
  flex-direction: column;
  gap: 16px;
}

.clawtree-filters {
  align-self: flex-start;
  flex-wrap: wrap;
}

.ct-card {
  display: flex;
  flex-direction: column;
  gap: 12px;
}

.ct-head {
  display: flex;
  justify-content: space-between;
  align-items: flex-start;
  gap: 10px;
  flex-wrap: wrap;
}

.ct-title {
  font-weight: 650;
  font-size: 14.5px;
  letter-spacing: -0.015em;
}

.ct-pills {
  display: flex;
  gap: 6px;
  align-items: center;
  flex-wrap: wrap;
}

.ct-meta {
  display: flex;
  align-items: center;
  gap: 6px;
  font-size: 11.5px;
  color: var(--ae-text-muted);
  min-width: 0;
}

.ct-folder {
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.ct-prompt-bar {
  display: flex;
  gap: 8px;
  align-items: center;
}

.ct-footer {
  display: flex;
  justify-content: flex-end;
  padding-top: 2px;
}
</style>
