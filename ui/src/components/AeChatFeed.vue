<script setup lang="ts">
import { computed, ref } from 'vue';
import AeMarkdown from '@/components/AeMarkdown.vue';
import AeSpecialMessageCard from '@/components/AeSpecialMessageCard.vue';
import { interruptTagLabel, type InterruptKind } from '@/utils/chatInterrupted';
import type { SpecialChatMessage } from '@/utils/specialChatMessages';
import {
  formatChatTime,
  parseUserMessageParts,
  summarizeActivityCalls,
  type ChatFeedItem,
} from '@/utils/chatMessage';

/**
 * The agent chat transcript: tool calls, reasoning, notes, images, timestamps, structured
 * non-user cards and queued state.
 *
 * Lifted out of WorkView so SpecFlow can render the same thing. SpecFlow has its own minimal
 * reimplementation that draws only `text`, so you watch an agent work with everything except its
 * work — no Bash, no file reads, no reasoning. Two renderers means two things to keep in sync,
 * which is how they diverged, so this is a shared component rather than a second copy.
 *
 * Presentational only. It owns disclosure state (which work logs and tool calls are open, which
 * message was just copied) because that is view state with no meaning outside the feed, and
 * raises everything else — context menu, queued edit/revoke — to the host.
 */
type FeedItem = ChatFeedItem<InterruptKind, SpecialChatMessage>;

const props = defineProps<{
  /** Already-correlated turns. The host decides how transcript, queue and outbox combine. */
  items: FeedItem[];
  /** What to call the agent in a turn header, e.g. the runtime name. */
  agentLabel: string;
  /** True while the agent's own turn is in flight; drives the live work-log spinner. */
  working?: boolean;
  /** Base URL for resolving image attachments. Empty is valid (Android on a local daemon). */
  attachmentBaseUrl?: string;
  /**
   * Host hook for queued messages. Returning truthy shows Edit/Revoke on a queued bubble; the
   * host resolves the text back to its own queue entry. Omitted means queued actions are hidden,
   * the correct default for a view with no prompt queue.
   */
  canManageQueued?: (text: string) => unknown;
}>();

const emit = defineEmits<{
  (e: 'turn-contextmenu', ev: MouseEvent, item: FeedItem): void;
  (e: 'edit-queued', text: string): void;
  (e: 'revoke-queued', text: string): void;
  (e: 'resend-pending', item: FeedItem): void;
  (e: 'dismiss-pending', item: FeedItem): void;
}>();

function sendStatusLabel(status: NonNullable<FeedItem['sendStatus']>): string {
  switch (status) {
    case 'queued_offline':
      return 'queued offline · will send on reconnect';
    case 'sending':
      return 'sending…';
    case 'verifying':
      return 'verifying delivery…';
    case 'sent':
      return 'delivered · waiting for agent';
    case 'failed':
      return 'failed to send';
  }
}

function sendStatusTitle(item: FeedItem): string {
  switch (item.sendStatus) {
    case 'queued_offline':
      return 'Saved safely on this device and will automatically send when connected';
    case 'sending':
      return 'Waiting for the daemon to acknowledge this prompt';
    case 'verifying':
      return 'Connection dropped mid-send; verifying delivery idempotently on reconnect so it cannot duplicate';
    case 'sent':
      return 'The daemon accepted this prompt; waiting for the agent session to pick it up';
    case 'failed':
      return item.sendError || 'Delivery failed. Your message is preserved — click Retry to send again.';
    default:
      return '';
  }
}

function sendStatusDotClass(status: NonNullable<FeedItem['sendStatus']>): string {
  switch (status) {
    case 'queued_offline':
      return 'sdot--amber sdot--pulse';
    case 'sending':
      return 'sdot--blue sdot--working';
    case 'verifying':
      return 'sdot--amber sdot--working';
    case 'sent':
      return 'sdot--emerald';
    case 'failed':
      return 'sdot--rose';
  }
}

const expandedActivityIds = ref<Set<string>>(new Set());
const expandedToolKey = ref<string | null>(null);
const copiedMsgId = ref<string | null>(null);

/** Only the final turn can be the one currently being worked on. */
function isLastAndWorking(idx: number): boolean {
  return Boolean(props.working) && idx === props.items.length - 1;
}

// Parsing a user message walks every line and the template needs it several times per turn,
// so it is memoised per item rather than recomputed on each access.
const userPartsCache = computed(() => {
  const base = props.attachmentBaseUrl ?? '';
  const map = new Map<string, ReturnType<typeof parseUserMessageParts>>();
  for (const item of props.items) {
    if (item.role !== 'user') continue;
    map.set(item.id, parseUserMessageParts(item.text, item.images, base));
  }
  return map;
});

const EMPTY_PARTS = { text: '', images: [] as ReturnType<typeof parseUserMessageParts>['images'] };

function userParts(item: FeedItem) {
  return userPartsCache.value.get(item.id) ?? EMPTY_PARTS;
}

const activitySummaryCache = computed(() => {
  const map = new Map<string, string>();
  for (const item of props.items) {
    if (item.calls.length === 0 && item.thoughts.length === 0) continue;
    map.set(item.id, summarizeActivityCalls(item.calls, item.thoughts.length > 0));
  }
  return map;
});

function activitySummary(item: FeedItem): string {
  return activitySummaryCache.value.get(item.id) ?? 'Thought process';
}

function toggleActivityGroup(id: string) {
  const next = new Set(expandedActivityIds.value);
  if (next.has(id)) next.delete(id);
  else next.add(id);
  expandedActivityIds.value = next;
}

async function copyMessageText(id: string, text: string) {
  try {
    await navigator.clipboard.writeText(text);
    copiedMsgId.value = id;
    setTimeout(() => {
      if (copiedMsgId.value === id) copiedMsgId.value = null;
    }, 1500);
  } catch {
    // ignore clipboard errors
  }
}

// WorkView's turn context menu offers "Expand / Collapse Work Log", so the host drives this too.
// Exposed rather than two-way bound: a `v-model` over a Set would make every host responsible
// for cloning it correctly.
defineExpose({
  toggleActivityGroup,
  isActivityExpanded: (id: string) => expandedActivityIds.value.has(id),
});
</script>

<template>
    <div
      v-for="(item, itemIdx) in items"
      :key="item.id"
      v-memo="[
        item,
        item.text,
        item.calls.length,
        item.thoughts.length,
        item.notes.length,
        item.queued,
        item.sendStatus,
        item.sendError,
        item.unconfirmed,
        item.interruptedKind,
        item.systemNotice,
        item.created_at,
        isLastAndWorking(itemIdx),
        expandedActivityIds.has(item.id),
        expandedActivityIds.has(item.id) ? expandedToolKey : null,
        copiedMsgId === item.id,
        agentLabel,
        item.queued ? Boolean(canManageQueued?.(item.text)) : false,
        attachmentBaseUrl,
      ]"
      :data-turn-id="item.id"
      class="t3-turn"
      :class="
        item.specialMessage
          ? 't3-turn--special'
          : `t3-turn--${item.role === 'assistant' ? 'agent' : item.role}`
      "
      @contextmenu="emit('turn-contextmenu', $event, item)"
    >
      <!-- Unread boundary: where reading left off last visit -->
      <template v-if="item.unreadDivider">
        <div class="t3-unread-divider" role="separator" aria-label="New messages">
          <span class="t3-unread-divider__line" aria-hidden="true" />
          <span class="t3-unread-divider__label mono">New</span>
        </div>
      </template>

      <!-- Standalone Interrupted Event: compact non-bubble divider -->
      <template v-else-if="item.role === 'system' && item.interruptedKind">
        <div class="t3-interrupt-event" role="status">
          <span class="t3-interrupt-event__line" aria-hidden="true" />
          <span class="t3-interrupt-event__pill mono">
            <svg viewBox="0 0 12 12" width="11" height="11" fill="none" aria-hidden="true">
              <circle cx="6" cy="6" r="4.75" stroke="currentColor" stroke-width="1.2" />
              <rect x="4.25" y="4.25" width="3.5" height="3.5" rx="0.6" fill="currentColor" />
            </svg>
            <span>{{ item.text }}</span>
          </span>
          <span class="t3-interrupt-event__line" aria-hidden="true" />
        </div>
      </template>

      <!-- Non-User / Special Message (Code Review, Agent Message, Approval, Goal, System Notice) -->
      <template v-else-if="item.specialMessage">
        <div v-if="item.systemNotice" class="t3-attached-notice" role="status">
          <svg viewBox="0 0 16 16" width="12" height="12" fill="none" aria-hidden="true">
            <circle cx="8" cy="8" r="5.6" stroke="currentColor" stroke-width="1.3" />
            <path d="M8 5.2v.4M8 7.4v3.4" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" />
          </svg>
          <span>{{ item.systemNotice }}</span>
        </div>
        <AeSpecialMessageCard
          :message="item.specialMessage"
          :timestamp="item.created_at ? formatChatTime(item.created_at) : null"
          :queued="item.queued"
        />
      </template>

      <!-- User Message: Clean right-aligned T3 Code pill -->
      <template v-else-if="item.role === 'user'">
        <div v-if="item.systemNotice" class="t3-attached-notice" role="status">
          <svg viewBox="0 0 16 16" width="12" height="12" fill="none" aria-hidden="true">
            <circle cx="8" cy="8" r="5.6" stroke="currentColor" stroke-width="1.3" />
            <path d="M8 5.2v.4M8 7.4v3.4" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" />
          </svg>
          <span>{{ item.systemNotice }}</span>
        </div>
        <div
          class="t3-user-bubble"
          :class="{
            't3-user-bubble--queued': item.queued,
            't3-user-bubble--unconfirmed': item.unconfirmed,
            't3-user-bubble--failed': item.sendStatus === 'failed',
          }"
        >
          <div
            v-if="item.sendStatus && !item.unconfirmed"
            class="t3-bubble-sending-tag mono"
            :class="{ 't3-bubble-sending-tag--failed': item.sendStatus === 'failed' }"
            role="status"
            aria-live="polite"
            :title="sendStatusTitle(item)"
          >
            <span
              class="sdot"
              :class="sendStatusDotClass(item.sendStatus)"
              aria-hidden="true"
            />
            <span>{{ sendStatusLabel(item.sendStatus) }}</span>
            <span v-if="item.sendStatus === 'failed' && item.sendError" class="t3-bubble-error-detail">
              · {{ item.sendError }}
            </span>
            <template v-if="item.sendStatus === 'failed'">
              <button
                type="button"
                class="t3-bubble-inline-action"
                @click.stop="emit('resend-pending', item)"
              >
                Retry
              </button>
              <button
                type="button"
                class="t3-bubble-inline-action t3-bubble-inline-action--muted"
                @click.stop="emit('dismiss-pending', item)"
              >
                Dismiss
              </button>
            </template>
          </div>
          <div
            v-if="item.unconfirmed"
            class="t3-bubble-unconfirmed-tag mono"
            role="status"
            title="The agent has not confirmed this message yet. Your text is safe — click Resend or Copy."
          >
            <svg viewBox="0 0 12 12" width="10" height="10" fill="none" aria-hidden="true">
              <circle cx="6" cy="6" r="4.75" stroke="currentColor" stroke-width="1.25" />
              <path d="M6 3.6v2.6M6 7.9v.5" stroke="currentColor" stroke-width="1.3" stroke-linecap="round" />
            </svg>
            <span>not confirmed by agent</span>
            <button
              type="button"
              class="t3-bubble-inline-action"
              @click.stop="emit('resend-pending', item)"
            >
              Resend
            </button>
            <button
              type="button"
              class="t3-bubble-inline-action t3-bubble-inline-action--muted"
              @click.stop="emit('dismiss-pending', item)"
            >
              Dismiss
            </button>
          </div>
          <div
            v-if="item.interruptedKind"
            class="t3-bubble-interrupt-tag mono"
            title="This message interrupted the previous in-flight turn"
          >
            <svg viewBox="0 0 12 12" width="10" height="10" fill="none" aria-hidden="true">
              <circle cx="6" cy="6" r="4.75" stroke="currentColor" stroke-width="1.25" />
              <rect x="4.3" y="4.3" width="3.4" height="3.4" rx="0.55" fill="currentColor" />
            </svg>
            <span>{{ interruptTagLabel(item.interruptedKind, true) }}</span>
          </div>
          <div
            v-if="userParts(item).images.length > 0"
            class="t3-bubble-img-chips"
          >
            <span
              v-for="img in userParts(item).images"
              :key="`${img.path}:${img.name}`"
              class="t3-img-chip mono"
              :title="img.path"
            >
              [image: {{ img.name }}]
            </span>
          </div>
          <div v-if="userParts(item).text" class="msg-line__body">
            {{ userParts(item).text }}
          </div>
        </div>
        <div
          v-if="item.queued"
          class="t3-turn-meta t3-turn-meta--right t3-turn-meta--queued mono"
        >
          <span>queued</span>
          <template v-if="canManageQueued?.(item.text)">
            <button
              type="button"
              class="t3-queued-inline-btn"
              @click="emit('edit-queued', item.text)"
            >
              Edit
            </button>
            <button
              type="button"
              class="t3-queued-inline-btn t3-queued-inline-btn--danger"
              @click="emit('revoke-queued', item.text)"
            >
              Revoke
            </button>
          </template>
        </div>
        <div v-else-if="item.created_at" class="t3-turn-meta t3-turn-meta--right mono">
          {{ formatChatTime(item.created_at) }}
        </div>
      </template>

      <!-- Assistant / Error / System Message: Clean borderless editorial stream -->
      <template v-else>
        <div class="t3-agent-head">
          <span class="t3-agent-dot" :class="{ 't3-agent-dot--err': item.role === 'error' }" />
          <span class="t3-agent-name">
            {{ item.role === 'error' ? `${agentLabel} · error` : agentLabel }}
          </span>
          <span v-if="item.model" class="t3-agent-model mono">{{ item.model }}</span>
          <span v-if="item.created_at" class="t3-agent-ts mono">
            {{ formatChatTime(item.created_at) }}
          </span>
        </div>

        <!-- T3 Code Minimal Collapsible Work Log (Tool calls + Thinking) -->
        <div
          v-if="item.calls.length > 0 || item.thoughts.length > 0"
          class="t3-worklog"
          :class="{ 't3-worklog--with-text': Boolean(item.text) }"
        >
          <button
            type="button"
            class="t3-worklog-trigger"
            :class="{
              't3-worklog-trigger--working':
                isLastAndWorking(itemIdx),
            }"
            @click="toggleActivityGroup(item.id)"
          >
            <svg
              viewBox="0 0 12 12"
              width="10"
              height="10"
              fill="none"
              class="t3-chevron"
              :class="{ 't3-chevron--open': expandedActivityIds.has(item.id) }"
            >
              <path
                d="M4.2 2.5L7.8 6L4.2 9.5"
                stroke="currentColor"
                stroke-width="1.4"
                stroke-linecap="round"
                stroke-linejoin="round"
              />
            </svg>
            <span
              v-if="
                isLastAndWorking(itemIdx)
              "
              class="sdot sdot--blue sdot--working"
            />
            <span
              class="t3-worklog-summary"
              :class="{ 'ae-shimmer-text': isLastAndWorking(itemIdx) }"
            >
              {{
                isLastAndWorking(itemIdx)
                  ? `Working · ${activitySummary(item)}`
                  : item.calls.length > 0
                    ? `Worked · ${activitySummary(item)}`
                    : 'Thought process'
              }}
            </span>
            <span
              v-if="
                !expandedActivityIds.has(item.id) &&
                item.calls[item.calls.length - 1]?.summary
              "
              class="t3-worklog-latest mono"
            >
              {{ item.calls[item.calls.length - 1].name }}
              {{ item.calls[item.calls.length - 1].summary }}
            </span>
          </button>

          <div v-if="expandedActivityIds.has(item.id)" class="t3-worklog-rail">
            <div
              v-for="(th, tIdx) in item.thoughts"
              :key="`${item.id}-th-${tIdx}`"
              class="t3-thought"
            >
              {{ th }}
            </div>
            <div
              v-for="(note, nIdx) in item.notes"
              :key="`${item.id}-n-${nIdx}`"
              class="t3-note"
            >
              {{ note }}
            </div>
            <div v-if="item.calls.length > 0" class="t3-tool-list">
              <div
                v-for="(tc, idx) in item.calls"
                :key="`${item.id}-tc-${idx}`"
                class="t3-tool-item"
              >
                <button
                  type="button"
                  class="t3-tool-row mono"
                  @click="
                    expandedToolKey =
                      expandedToolKey === `${item.id}-${idx}` ? null : `${item.id}-${idx}`
                  "
                >
                  <span class="t3-tool-name">{{ tc.name }}</span>
                  <span v-if="tc.summary" class="t3-tool-sum">{{ tc.summary }}</span>
                </button>
                <pre
                  v-if="expandedToolKey === `${item.id}-${idx}` && tc.args"
                  class="tool-pill__args mono"
                >{{ JSON.stringify(tc.args, null, 2) }}</pre>
              </div>
            </div>
          </div>
        </div>

        <div class="t3-agent-body" :class="{ 't3-agent-body--error': item.role === 'error' }">
          <AeMarkdown
            v-if="item.text && item.role === 'assistant'"
            :text="item.text"
          />
          <div v-else-if="item.text" class="msg-line__body">{{ item.text }}</div>
        </div>

        <div
          v-if="
            item.text &&
            item.role === 'assistant' &&
            !(isLastAndWorking(itemIdx))
          "
          class="t3-agent-actions"
        >
          <button
            type="button"
            class="t3-action-btn"
            title="Copy response"
            @click="copyMessageText(item.id, item.text)"
          >
            {{ copiedMsgId === item.id ? 'Copied' : 'Copy' }}
          </button>
        </div>
      </template>
    </div>
</template>

<style scoped>
/* `.sdot` and its variants are global — see styles/global.css. */

.t3-turn {
  display: flex;
  flex-direction: column;
  gap: 6px;
  min-width: 0;
  max-width: 100%;
  content-visibility: auto;
  contain-intrinsic-size: auto 96px;
}

.t3-turn--user {
  align-items: flex-end;
}

.t3-turn--special {
  align-items: stretch;
}

.t3-attached-notice {
  align-self: stretch;
  display: inline-flex;
  align-items: flex-start;
  gap: 6px;
  margin-bottom: 6px;
  padding: 5px 10px;
  border-radius: 7px;
  border: 1px solid var(--ae-border-subtle);
  background: var(--ae-bg-sunken);
  color: var(--ae-text-muted);
  font-size: 11.5px;
  line-height: 1.4;
}

.t3-attached-notice svg {
  flex-shrink: 0;
  margin-top: 2px;
}

.t3-user-bubble {
  max-width: min(82%, 100%);
  min-width: 0;
  padding: 11px 15px;
  border-radius: 14px 14px 4px 14px;
  background: color-mix(in srgb, var(--ae-accent-primary) 16%, var(--ae-bg-elevated));
  border: 1px solid color-mix(in srgb, var(--ae-accent-primary) 34%, var(--ae-border-default));
  box-shadow: 0 2px 10px -4px rgba(0, 0, 0, 0.24);
  color: var(--ae-text-primary);
  font-size: 15px;
  line-height: 1.58;
  overflow-wrap: anywhere;
  word-break: break-word;
}

.t3-user-bubble--queued {
  border-style: dashed;
  border-color: var(--ae-amber-border);
  background: color-mix(in srgb, var(--ae-amber-bg) 48%, var(--ae-bg-elevated));
  color: var(--ae-text-primary);
}

/*
 * A prompt the agent never acknowledged. Deliberately quiet rather than alarming: in the common
 * case where the transcript is just slow, this appears for a moment and then the bubble settles,
 * so it has to read as "waiting, longer than expected" rather than as an error.
 */
.t3-user-bubble--unconfirmed {
  border-color: var(--ae-amber-fg, #d8a657);
}

.t3-user-bubble--failed {
  border-color: var(--ae-danger, #e5534b);
}

/**
 * A prompt still in flight. Quieter than the unconfirmed tag on purpose — this is the ordinary
 * case and appears on every send, so it has to read as reassurance rather than as a warning.
 */
.t3-bubble-sending-tag {
  display: inline-flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 5px;
  margin-bottom: 4px;
  font-size: 10.5px;
  letter-spacing: 0.02em;
  color: var(--ae-text-dim, #9aa0a6);
}

.t3-bubble-sending-tag--failed {
  color: var(--ae-danger, #e5534b);
}

.t3-bubble-error-detail {
  opacity: 0.85;
  max-width: 280px;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.t3-bubble-inline-action {
  appearance: none;
  border: 1px solid currentColor;
  background: transparent;
  color: inherit;
  border-radius: 4px;
  padding: 1px 6px;
  font-size: 10px;
  font-family: inherit;
  cursor: pointer;
  margin-left: 4px;
  line-height: 1.4;
}

.t3-bubble-inline-action:hover {
  background: rgba(255, 255, 255, 0.08);
}

.t3-bubble-inline-action--muted {
  opacity: 0.72;
  border-color: transparent;
}

.t3-bubble-unconfirmed-tag {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  margin-bottom: 4px;
  font-size: 10.5px;
  letter-spacing: 0.02em;
  color: var(--ae-amber-fg, #d8a657);
}

.t3-bubble-interrupt-tag {
  display: inline-flex;
  align-items: center;
  gap: 5px;
  margin-bottom: 6px;
  padding: 2px 7px;
  border-radius: 999px;
  font-size: 10.5px;
  font-weight: 500;
  letter-spacing: 0.01em;
  line-height: 1.3;
  color: var(--ae-amber-text);
  background: color-mix(in srgb, var(--ae-amber-bg) 70%, transparent);
  border: 1px solid color-mix(in srgb, var(--ae-amber-border) 75%, transparent);
}

/*
 * The "new messages" line. Reads as a boundary rather than an alert: it marks where to start, and
 * the reader is already looking at it, so it does not need to shout.
 */
.t3-unread-divider {
  display: flex;
  align-items: center;
  gap: 8px;
  margin: 2px 0 6px;
}

.t3-unread-divider__line {
  flex: 1;
  height: 1px;
  background: var(--ae-amber-fg, #d8a657);
  opacity: 0.55;
}

.t3-unread-divider__label {
  flex-shrink: 0;
  font-size: 10px;
  letter-spacing: 0.08em;
  text-transform: uppercase;
  color: var(--ae-amber-fg, #d8a657);
}

.t3-interrupt-event {
  display: flex;
  align-items: center;
  gap: 10px;
  width: 100%;
  margin: 2px 0;
}

.t3-interrupt-event__line {
  flex: 1;
  height: 1px;
  background: color-mix(in srgb, var(--ae-amber-border) 42%, transparent);
}

.t3-interrupt-event__pill {
  display: inline-flex;
  align-items: center;
  gap: 5px;
  padding: 3px 9px;
  border-radius: 999px;
  font-size: 11px;
  color: var(--ae-amber-text);
  background: color-mix(in srgb, var(--ae-amber-bg) 52%, var(--ae-bg-surface));
  border: 1px solid color-mix(in srgb, var(--ae-amber-border) 62%, transparent);
  white-space: nowrap;
}

.t3-turn-meta {
  font-size: 11.5px;
  color: var(--ae-text-muted);
  opacity: 0;
  transition: opacity 0.14s ease;
}

.t3-turn-meta--queued {
  opacity: 0.92;
  color: var(--ae-amber-fg);
}

.t3-turn:hover .t3-turn-meta {
  opacity: 0.85;
}

.t3-turn-meta--right {
  padding-right: 4px;
}

.t3-turn--agent {
  align-items: stretch;
  gap: 12px;
}

.t3-agent-head {
  display: flex;
  align-items: center;
  gap: 7px;
  font-size: 12.5px;
  color: var(--ae-text-muted);
}

.t3-agent-dot {
  width: 7px;
  height: 7px;
  border-radius: 99px;
  background: var(--ae-accent-primary);
  flex-shrink: 0;
}

.t3-agent-dot--err {
  background: var(--ae-rose-fg);
}

.t3-agent-name {
  font-weight: 600;
  color: var(--ae-text-primary);
}

.t3-agent-model {
  font-size: 11.5px;
  color: var(--ae-text-muted);
  opacity: 0.9;
}

.t3-agent-ts {
  margin-left: auto;
  font-size: 11.5px;
  color: var(--ae-text-muted);
  opacity: 0;
  transition: opacity 0.14s ease;
}

.t3-turn:hover .t3-agent-ts {
  opacity: 0.85;
}

.t3-agent-body {
  padding-left: 13px;
  min-width: 0;
  max-width: 100%;
  overflow-wrap: anywhere;
  word-break: break-word;
}

.t3-agent-body--error {
  padding: 10px 13px;
  border-radius: 8px;
  background: var(--ae-rose-bg);
  border: 1px solid var(--ae-rose-border);
  color: var(--ae-rose-fg);
}

.t3-agent-actions {
  padding-left: 13px;
  margin-top: 2px;
  display: flex;
  gap: 6px;
  opacity: 0;
  transition: opacity 0.14s ease;
}

.t3-turn:hover .t3-agent-actions {
  opacity: 1;
}

.t3-action-btn {
  padding: 2px 7px;
  border-radius: 4px;
  border: 1px solid transparent;
  background: transparent;
  color: var(--ae-text-muted);
  font-size: 11px;
  cursor: pointer;
}

.t3-action-btn:hover {
  background: var(--ae-bg-hover);
  border-color: var(--ae-border-subtle);
  color: var(--ae-text-primary);
}

/* ---- T3 Code Minimal Collapsible Work Log ---- */
.t3-worklog {
  margin-left: 13px;
  padding: 9px 12px;
  border-radius: 9px;
  background: var(--ae-bg-surface);
  border: 1px solid var(--ae-border-subtle);
  display: flex;
  flex-direction: column;
  gap: 8px;
  min-width: 0;
  max-width: 100%;
}

.t3-worklog--with-text {
  margin-bottom: 6px;
}

.t3-worklog-trigger {
  width: 100%;
  max-width: 100%;
  display: flex;
  align-items: center;
  gap: 7px;
  padding: 3px 4px;
  border: none;
  border-radius: 6px;
  background: transparent;
  color: var(--ae-text-secondary);
  font-size: 13px;
  cursor: pointer;
  text-align: left;
  transition: background 0.12s ease, color 0.12s ease;
}

.t3-worklog-trigger:hover {
  background: var(--ae-bg-hover);
  color: var(--ae-text-primary);
}

.t3-worklog-trigger--working {
  color: var(--ae-accent-primary);
}

.t3-chevron {
  flex-shrink: 0;
  transition: transform 0.14s ease;
}

.t3-chevron--open {
  transform: rotate(90deg);
}

.t3-worklog-summary {
  font-weight: 500;
  white-space: nowrap;
}

.t3-worklog-latest {
  font-size: 12px;
  color: var(--ae-text-muted);
  opacity: 0.92;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  min-width: 0;
}

.t3-worklog-rail {
  margin-left: 6px;
  padding: 6px 0 4px 12px;
  border-left: 2px solid var(--ae-border-default);
  display: flex;
  flex-direction: column;
  gap: 7px;
  min-width: 0;
  max-width: 100%;
}

.t3-thought {
  font-size: 13px;
  line-height: 1.55;
  color: var(--ae-text-secondary);
  padding: 8px 10px;
  border-radius: 7px;
  background: var(--ae-bg-elevated);
  border: 1px solid var(--ae-border-subtle);
  white-space: pre-wrap;
  overflow-wrap: anywhere;
  word-break: break-word;
  min-width: 0;
  max-width: 100%;
}

.t3-note {
  font-size: 13px;
  color: var(--ae-text-secondary);
  overflow-wrap: anywhere;
  word-break: break-word;
  min-width: 0;
  max-width: 100%;
}

.t3-tool-list {
  display: flex;
  flex-direction: column;
  gap: 6px;
  min-width: 0;
  max-width: 100%;
}

.t3-tool-item {
  display: flex;
  flex-direction: column;
  gap: 6px;
  min-width: 0;
  max-width: 100%;
}

.t3-tool-row {
  align-self: flex-start;
  max-width: 100%;
  min-width: 0;
  display: inline-flex;
  align-items: baseline;
  gap: 8px;
  padding: 6px 9px;
  border: 1px solid var(--ae-border-subtle);
  border-radius: 6px;
  background: var(--ae-bg-elevated);
  color: var(--ae-text-secondary);
  font-size: 12px;
  cursor: pointer;
  text-align: left;
  overflow: hidden;
  transition: background 0.12s ease, border-color 0.12s ease, color 0.12s ease;
}

.t3-tool-row:hover {
  background: var(--ae-bg-elevated);
  border-color: var(--ae-border-default);
  color: var(--ae-text-primary);
}

.t3-tool-name {
  font-weight: 600;
  color: var(--ae-text-primary);
  flex-shrink: 0;
}

.t3-tool-sum {
  color: var(--ae-text-muted);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.msg-line__body {
  word-break: break-word;
  white-space: pre-wrap;
}

.tool-pill__args {
  margin: 0;
  padding: 8px 10px;
  border-radius: 5px;
  background: var(--ae-bg-sunken);
  border: 1px solid var(--ae-border-subtle);
  font-size: 11px;
  color: var(--ae-text-secondary);
  max-width: 100%;
  white-space: pre-wrap;
  overflow-wrap: anywhere;
  word-break: break-word;
  overflow-x: hidden;
}

.msg-line__body {
  white-space: pre-wrap;
  overflow-wrap: anywhere;
  word-break: break-word;
  min-width: 0;
  max-width: 100%;
}

/* Compact Monochrome Image Attachment Chips */
.t3-bubble-img-chips {
  display: flex;
  flex-wrap: wrap;
  gap: 5px;
  margin-bottom: 5px;
}

.t3-bubble-img-chips:last-child {
  margin-bottom: 0;
}

.t3-img-chip {
  display: inline-flex;
  align-items: center;
  padding: 2px 7px;
  border-radius: 5px;
  background: var(--ae-bg-sunken);
  border: 1px solid var(--ae-border-default);
  color: var(--ae-text-secondary);
  font-size: 11px;
  line-height: 1.35;
  max-width: 100%;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

/* Inline Queued Bubble Edit & Revoke */
.t3-turn-meta--queued {
  display: inline-flex;
  align-items: center;
  gap: 8px;
}

.t3-queued-inline-btn {
  border: none;
  background: transparent;
  color: var(--ae-text-secondary);
  font-size: 10.5px;
  font-family: inherit;
  padding: 1px 4px;
  border-radius: 4px;
  cursor: pointer;
  text-decoration: underline;
  text-underline-offset: 2px;
}

.t3-queued-inline-btn:hover {
  color: var(--ae-text-primary);
  background: var(--ae-bg-hover);
}

.t3-queued-inline-btn--danger:hover {
  color: var(--ae-rose-fg);
  background: var(--ae-rose-bg);
}
@media (max-width: 820px) {
  .t3-agent-body, .t3-agent-actions { padding-left: 4px; }
  .t3-worklog { margin-left: 4px; padding: 6px 8px; }
  .t3-user-bubble { max-width: 88%; }
}

@media (hover: none), (pointer: coarse) {
  .t3-agent-actions, .t3-turn-meta, .t3-agent-ts { opacity: 0.85; }
}
</style>
