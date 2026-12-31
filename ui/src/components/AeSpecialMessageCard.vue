<script setup lang="ts">
import { ref } from 'vue';
import AeMarkdown from './AeMarkdown.vue';
import type { SpecialChatMessage } from '@/utils/specialChatMessages';

const props = defineProps<{
  message: SpecialChatMessage;
  timestamp?: string | null;
  queued?: boolean;
}>();

const expanded = ref(!props.message.collapsible);
</script>

<template>
  <div
    class="special-msg"
    :class="[
      `special-msg--${message.tone}`,
      { 'special-msg--queued': queued },
    ]"
  >
    <div class="special-msg__head">
      <div class="special-msg__head-left">
        <!-- Crisp monoline icon per special message category -->
        <span class="special-msg__icon" aria-hidden="true">
          <!-- Code Review (branch/PR) -->
          <svg v-if="message.kind === 'code_review'" viewBox="0 0 16 16" width="13" height="13" fill="none">
            <circle cx="4.5" cy="3.8" r="1.6" stroke="currentColor" stroke-width="1.35" />
            <circle cx="4.5" cy="12.2" r="1.6" stroke="currentColor" stroke-width="1.35" />
            <circle cx="11.5" cy="6.2" r="1.6" stroke="currentColor" stroke-width="1.35" />
            <path d="M4.5 5.4v5.2M6.1 11.4c2.8-.6 5.4-1.5 5.4-3.6" stroke="currentColor" stroke-width="1.3" stroke-linecap="round" />
          </svg>
          <!-- Agent / Orchestrator Message -->
          <svg
            v-else-if="message.kind === 'agent_message' || message.kind === 'orchestrator'"
            viewBox="0 0 16 16"
            width="13"
            height="13"
            fill="none"
          >
            <rect x="2.5" y="4" width="11" height="8" rx="2" stroke="currentColor" stroke-width="1.3" />
            <path d="M8 2v2M5.8 8h.01M10.2 8h.01" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" />
          </svg>
          <!-- Inbox Q&A Answer -->
          <svg v-else-if="message.kind === 'approval_answer'" viewBox="0 0 16 16" width="13" height="13" fill="none">
            <path
              d="M2.5 3.5h11a1 1 0 0 1 1 1v6.2a1 1 0 0 1-1 1H6.2L3 14v-2.3h-.5a1 1 0 0 1-1-1V4.5a1 1 0 0 1 1-1Z"
              stroke="currentColor"
              stroke-width="1.3"
              stroke-linejoin="round"
            />
            <path d="M5.5 7.5 7.2 9.2 10.6 5.8" stroke="currentColor" stroke-width="1.35" stroke-linecap="round" stroke-linejoin="round" />
          </svg>
          <!-- Access / Approval Granted -->
          <svg v-else-if="message.kind === 'access_granted'" viewBox="0 0 16 16" width="13" height="13" fill="none">
            <path
              d="M8 1.8 13.2 4v3.9c0 3-2.1 5.4-5.2 6.3C4.9 13.3 2.8 10.9 2.8 7.9V4L8 1.8Z"
              stroke="currentColor"
              stroke-width="1.3"
              stroke-linejoin="round"
            />
            <path d="M5.8 8.1 7.3 9.6 10.4 6.4" stroke="currentColor" stroke-width="1.35" stroke-linecap="round" stroke-linejoin="round" />
          </svg>
          <!-- Autonomous /goal -->
          <svg v-else-if="message.kind === 'goal'" viewBox="0 0 16 16" width="13" height="13" fill="none">
            <circle cx="8" cy="8" r="5.5" stroke="currentColor" stroke-width="1.3" />
            <circle cx="8" cy="8" r="2.5" stroke="currentColor" stroke-width="1.3" />
            <circle cx="8" cy="8" r="0.8" fill="currentColor" />
          </svg>
          <!-- Context Compacted / Continuation Summary -->
          <svg v-else-if="message.kind === 'context_compaction'" viewBox="0 0 16 16" width="13" height="13" fill="none">
            <path d="M2.5 8h11" stroke="currentColor" stroke-width="1.3" stroke-linecap="round" />
            <path d="M8 2.2v3.6m0 0-2-1.8m2 1.8 2-1.8" stroke="currentColor" stroke-width="1.3" stroke-linecap="round" stroke-linejoin="round" />
            <path d="M8 13.8v-3.6m0 0-2 1.8m2-1.8 2 1.8" stroke="currentColor" stroke-width="1.3" stroke-linecap="round" stroke-linejoin="round" />
          </svg>
          <!-- System Notice -->
          <svg v-else viewBox="0 0 16 16" width="13" height="13" fill="none">
            <circle cx="8" cy="8" r="5.6" stroke="currentColor" stroke-width="1.3" />
            <path d="M8 5.2v.4M8 7.4v3.4" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" />
          </svg>
        </span>

        <span class="special-msg__badge">{{ message.badge }}</span>
        <span v-if="message.subBadge" class="special-msg__sub mono">{{ message.subBadge }}</span>
        <span v-if="message.meta" class="special-msg__meta mono">{{ message.meta }}</span>
        <span v-if="queued" class="special-msg__queued mono">queued</span>
      </div>

      <div class="special-msg__head-right">
        <span v-if="timestamp" class="special-msg__ts mono">{{ timestamp }}</span>
        <button
          v-if="message.collapsible"
          type="button"
          class="special-msg__toggle"
          @click="expanded = !expanded"
        >
          {{ expanded ? 'Collapse' : 'Expand' }}
        </button>
      </div>
    </div>

    <div v-if="message.title" class="special-msg__title">
      {{ message.title }}
    </div>

    <div v-if="message.body && expanded" class="special-msg__body">
      <AeMarkdown :text="message.body" />
    </div>
    <div v-else-if="message.body && !expanded" class="special-msg__preview">
      {{ message.body.replace(/\s+/g, ' ').slice(0, 140) }}{{ message.body.length > 140 ? '…' : '' }}
    </div>
  </div>
</template>

<style scoped>
.special-msg {
  --sm-accent: var(--ae-text-muted);
  --sm-bg: var(--ae-bg-surface);
  --sm-border: var(--ae-border-subtle);
  --sm-badge-bg: rgba(148, 163, 184, 0.14);

  width: 100%;
  max-width: 100%;
  border-radius: 10px;
  border: 1px solid var(--sm-border);
  border-left: 3px solid var(--sm-accent);
  background: var(--sm-bg);
  padding: 9px 12px;
  display: flex;
  flex-direction: column;
  gap: 5px;
  box-sizing: border-box;
}

.special-msg--emerald {
  --sm-accent: var(--ae-emerald-fg, #34d399);
  --sm-bg: rgba(16, 185, 129, 0.06);
  --sm-border: rgba(16, 185, 129, 0.22);
  --sm-badge-bg: rgba(16, 185, 129, 0.16);
}

.special-msg--amber {
  --sm-accent: var(--ae-amber-fg, #fbbf24);
  --sm-bg: rgba(245, 158, 11, 0.07);
  --sm-border: rgba(245, 158, 11, 0.26);
  --sm-badge-bg: rgba(245, 158, 11, 0.16);
}

.special-msg--rose {
  --sm-accent: var(--ae-rose-fg, #fb7185);
  --sm-bg: rgba(244, 63, 94, 0.07);
  --sm-border: rgba(244, 63, 94, 0.26);
  --sm-badge-bg: rgba(244, 63, 94, 0.16);
}

.special-msg--violet {
  --sm-accent: var(--ae-violet-fg, #a78bfa);
  --sm-bg: rgba(139, 92, 246, 0.07);
  --sm-border: rgba(139, 92, 246, 0.24);
  --sm-badge-bg: rgba(139, 92, 246, 0.16);
}

.special-msg--cyan {
  --sm-accent: var(--ae-cyan-fg, #38bdf8);
  --sm-bg: rgba(14, 165, 233, 0.07);
  --sm-border: rgba(14, 165, 233, 0.24);
  --sm-badge-bg: rgba(14, 165, 233, 0.16);
}

.special-msg--indigo {
  --sm-accent: var(--ae-accent-primary, #60a5fa);
  --sm-bg: rgba(59, 130, 246, 0.07);
  --sm-border: rgba(59, 130, 246, 0.24);
  --sm-badge-bg: rgba(59, 130, 246, 0.16);
}

.special-msg--slate {
  --sm-accent: var(--ae-text-muted, #94a3b8);
  --sm-bg: var(--ae-bg-sunken, rgba(148, 163, 184, 0.06));
  --sm-border: var(--ae-border-subtle);
  --sm-badge-bg: rgba(148, 163, 184, 0.14);
}

.special-msg--queued {
  border-style: dashed;
  border-left-style: solid;
  opacity: 0.88;
}

.special-msg__head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  flex-wrap: wrap;
}

.special-msg__head-left,
.special-msg__head-right {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  flex-wrap: wrap;
  min-width: 0;
}

.special-msg__icon {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  color: var(--sm-accent);
  flex-shrink: 0;
}

.special-msg__badge {
  font-size: 11px;
  font-weight: 650;
  letter-spacing: 0.02em;
  text-transform: uppercase;
  color: var(--sm-accent);
}

.special-msg__sub {
  font-size: 10.5px;
  font-weight: 600;
  padding: 1px 6px;
  border-radius: 999px;
  background: var(--sm-badge-bg);
  color: var(--sm-accent);
}

.special-msg__meta {
  font-size: 10.5px;
  padding: 1px 6px;
  border-radius: 5px;
  background: var(--ae-bg-sunken);
  border: 1px solid var(--ae-border-subtle);
  color: var(--ae-text-muted);
  max-width: 240px;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.special-msg__queued {
  font-size: 10px;
  padding: 1px 6px;
  border-radius: 999px;
  background: rgba(139, 92, 246, 0.16);
  color: var(--ae-violet-fg, #a78bfa);
}

.special-msg__ts {
  font-size: 10.5px;
  color: var(--ae-text-muted);
}

.special-msg__toggle {
  border: none;
  background: transparent;
  color: var(--ae-accent-primary, #60a5fa);
  font-size: 11px;
  font-weight: 550;
  cursor: pointer;
  padding: 0 2px;
}

.special-msg__toggle:hover {
  text-decoration: underline;
}

.special-msg__title {
  font-size: 13px;
  font-weight: 620;
  color: var(--ae-text-primary);
  line-height: 1.35;
}

.special-msg__body {
  font-size: 12.5px;
  line-height: 1.5;
  color: var(--ae-text-secondary);
}

.special-msg__body :deep(p) {
  margin: 0 0 6px;
}

.special-msg__body :deep(p:last-child) {
  margin-bottom: 0;
}

.special-msg__preview {
  font-size: 12px;
  color: var(--ae-text-muted);
  line-height: 1.4;
}
</style>
