<script setup lang="ts">
import { ref } from 'vue';
import { useAppStore } from '@/stores/app';
import { useSettingsStore } from '@/stores/settings';
import { isAndroidNativeApp } from '@/services/androidBridge';
import { isLocalhostUrl } from '@/services/endpointRace';
import type { OutboxEntry } from '@/types/protocol';
import { formatOutboxOriginHost, isOutboxEntryStranded } from '@/utils/syncReconcile';
import AeDrawer from './AeDrawer.vue';

const app = useAppStore();
const settings = useSettingsStore();
const isAndroid = isAndroidNativeApp();
const reconnecting = ref(false);
const reconnectFeedback = ref<{ tone: 'ok' | 'fail'; text: string } | null>(null);
let reconnectFeedbackTimer: ReturnType<typeof setTimeout> | null = null;

async function handleDrawerReconnect() {
  if (reconnecting.value || settings.simulatedOffline) return;
  reconnecting.value = true;
  reconnectFeedback.value = null;
  if (reconnectFeedbackTimer) {
    clearTimeout(reconnectFeedbackTimer);
    reconnectFeedbackTimer = null;
  }
  const startedAt = Date.now();
  try {
    const ok = await app.forceReconnect();
    const elapsed = Date.now() - startedAt;
    if (elapsed < 380) {
      await new Promise((r) => setTimeout(r, 380 - elapsed));
    }
    const connected = ok || app.syncState === 'live_sse';
    reconnectFeedback.value = connected
      ? { tone: 'ok', text: 'Connected' }
      : {
          tone: 'fail',
          text:
            typeof navigator !== 'undefined' && navigator.onLine === false
              ? 'Device is offline'
              : app.syncError || 'Still unreachable',
        };
    reconnectFeedbackTimer = setTimeout(() => {
      reconnectFeedback.value = null;
      reconnectFeedbackTimer = null;
    }, 3500);
  } finally {
    reconnecting.value = false;
  }
}

function formatTime(iso: string) {
  try {
    return new Date(iso).toLocaleTimeString([], {
      hour: '2-digit',
      minute: '2-digit',
      second: '2-digit',
    });
  } catch {
    return iso;
  }
}

function openSignInFromDrawer() {
  app.outboxDrawerOpen = false;
  app.requestLoginModal();
}

function statusPillClass(status: string) {
  if (status === 'queued') return 'ae-pill--amber';
  if (status === 'in_flight') return 'ae-pill--cyan';
  if (status === 'ambiguous_retry') return 'ae-pill--violet';
  if (status === 'failed') return 'ae-pill--rose';
  return '';
}

function isStrandedEntry(entry: OutboxEntry): boolean {
  return isOutboxEntryStranded(entry, settings.serverUrl);
}

function formatOrigin(origin?: string): string {
  return formatOutboxOriginHost(origin) || 'another server';
}
</script>

<template>
  <AeDrawer
    :open="app.outboxDrawerOpen"
    title="Sync & Outbox"
    subtitle="Local mutations queue safely offline with UUIDv7 deduplication."
    width="460px"
    @close="app.outboxDrawerOpen = false"
  >
    <template #subheader>
      <div class="sync-meta-strip">
        <div class="meta-cell">
          <span class="meta-label">Endpoint</span>
          <span class="mono meta-val">
            {{
              isAndroid && isLocalhostUrl(settings.serverUrl)
                ? 'Embedded Mobile Core'
                : settings.serverUrl.replace(/^https?:\/\//, '')
            }}
          </span>
        </div>
        <div class="meta-cell">
          <span class="meta-label">Cursor</span>
          <span class="mono meta-val">#{{ app.lastSeenSeq }}</span>
        </div>
        <div class="meta-cell">
          <span class="meta-label">Link</span>
          <span class="mono meta-val">{{ app.syncState.replace('_', ' ') }}</span>
        </div>
      </div>

      <div v-if="app.syncError && app.syncState !== 'live_sse'" class="sync-error-strip">
        <span class="mono">{{ app.syncError }}</span>
      </div>

      <div class="sync-controls">
        <button
          v-if="app.syncAuthExpired && app.syncState !== 'live_sse'"
          type="button"
          class="ae-btn ae-btn--primary ae-btn--sm"
          @click="openSignInFromDrawer"
        >
          Sign in / Switch Mode
        </button>

        <button
          type="button"
          class="ae-btn ae-btn--sm sync-reconnect-btn"
          :class="app.syncAuthExpired && app.syncState !== 'live_sse' ? 'ae-btn--ghost' : 'ae-btn--primary'"
          :disabled="reconnecting || app.syncState === 'syncing' || settings.simulatedOffline"
          @click="handleDrawerReconnect"
        >
          <span
            v-if="reconnecting || app.syncState === 'syncing' || app.autoStartingLocalDaemon"
            class="sync-btn-spinner"
            aria-hidden="true"
          />
          <span>
            {{
              app.autoStartingLocalDaemon
                ? 'Starting daemon…'
                : reconnecting
                  ? 'Reconnecting…'
                  : app.syncState === 'syncing'
                    ? 'Syncing…'
                    : app.syncState === 'live_sse'
                      ? 'Sync Now'
                      : 'Reconnect'
            }}
          </span>
        </button>

        <span
          v-if="reconnectFeedback"
          class="sync-reconnect-feedback"
          :class="
            reconnectFeedback.tone === 'ok'
              ? 'sync-reconnect-feedback--ok'
              : 'sync-reconnect-feedback--fail'
          "
        >
          {{ reconnectFeedback.text }}
        </span>

        <button
          v-if="settings.simulatedOffline"
          type="button"
          class="ae-btn ae-btn--ghost ae-btn--sm"
          @click="settings.setSimulatedOffline(false)"
        >
          Exit Offline Simulation
        </button>
        <span v-else-if="!reconnectFeedback" class="auto-offline-hint">Automatic offline queueing active</span>
      </div>
    </template>

    <section class="drawer-section">
      <div class="section-row">
        <span class="overline">Pending Queue</span>
        <span class="mono muted" style="font-size: 11px">{{ app.outbox.length }}</span>
      </div>

      <div v-if="app.outbox.length === 0" class="quiet-empty">
        All local changes have been acknowledged by the core daemon.
      </div>

      <TransitionGroup v-else name="ae-list" tag="div" class="outbox-list">
        <article
          v-for="entry in app.outbox"
          :key="entry.command.command_id"
          class="outbox-item"
          :class="{ 'outbox-item--failed': entry.status === 'failed' }"
        >
          <div class="outbox-item__top">
            <span class="ae-pill" :class="statusPillClass(entry.status)">
              {{ entry.status.replace('_', ' ') }}
            </span>
            <span
              v-if="isStrandedEntry(entry)"
              class="ae-pill ae-pill--amber"
              :title="`Recorded for ${formatOrigin(entry.serverOrigin)} — will not auto-send to ${formatOrigin(settings.serverUrl)}`"
            >
              other server
            </span>
            <span class="mono outbox-uuid" :title="entry.command.command_id">
              {{ entry.command.command_id.slice(0, 12) }}
            </span>
            <span class="muted outbox-time">{{ formatTime(entry.command.queued_at) }}</span>
          </div>

          <div class="outbox-item__summary">{{ entry.summary }}</div>
          <div class="outbox-item__sub mono">
            {{ entry.command.action.type }} · attempts: {{ entry.attempts }}<template v-if="entry.serverOrigin"> · {{ formatOrigin(entry.serverOrigin) }}</template>
          </div>

          <div v-if="isStrandedEntry(entry)" class="outbox-note outbox-note--stranded">
            Recorded for <span class="mono">{{ formatOrigin(entry.serverOrigin) }}</span> (active endpoint is
            <span class="mono">{{ formatOrigin(settings.serverUrl) }}</span>) — will not auto-send to this server.
          </div>

          <div v-else-if="entry.status === 'ambiguous_retry'" class="outbox-note">
            Idempotency key active — retrying safely without duplicate side effects.
          </div>

          <div v-if="entry.lastError" class="outbox-error">
            {{ entry.lastError }}
          </div>

          <div class="outbox-item__actions">
            <template v-if="isStrandedEntry(entry)">
              <button
                type="button"
                class="ae-btn ae-btn--sm ae-btn--ghost"
                @click="app.discardOutboxCommand(entry.command.command_id)"
              >
                Discard
              </button>
            </template>
            <button
              v-else-if="entry.status === 'queued'"
              type="button"
              class="ae-btn ae-btn--sm ae-btn--ghost"
              @click="app.cancelQueuedCommand(entry.command.command_id)"
            >
              Cancel
            </button>
            <template v-else-if="entry.status === 'ambiguous_retry'">
              <button
                type="button"
                class="ae-btn ae-btn--sm"
                :disabled="reconnecting || app.syncState === 'syncing' || settings.simulatedOffline"
                @click="handleDrawerReconnect"
              >
                Verify Now
              </button>
              <button
                type="button"
                class="ae-btn ae-btn--sm ae-btn--ghost"
                title="Remove from local outbox (command may have already reached the server)"
                @click="app.discardOutboxCommand(entry.command.command_id)"
              >
                Discard
              </button>
            </template>
            <template v-else-if="entry.status === 'in_flight'">
              <span class="muted" style="font-size: 11px">
                Transmitted — verifying server outcome
              </span>
              <button
                type="button"
                class="ae-btn ae-btn--sm ae-btn--ghost"
                title="Remove from local outbox (command may have already reached the server)"
                @click="app.discardOutboxCommand(entry.command.command_id)"
              >
                Discard
              </button>
            </template>
            <template v-else>
              <button
                type="button"
                class="ae-btn ae-btn--sm"
                @click="app.retryFailedWithNewId(entry.command.command_id)"
              >
                Retry
              </button>
              <button
                type="button"
                class="ae-btn ae-btn--sm ae-btn--ghost"
                @click="app.dismissFailedCommand(entry.command.command_id)"
              >
                Dismiss
              </button>
            </template>
          </div>
        </article>
      </TransitionGroup>
    </section>

    <section class="drawer-section">
      <div class="section-row">
        <span class="overline">Recent Acknowledgements</span>
        <span class="mono muted" style="font-size: 11px">{{ app.recentAcks.length }}</span>
      </div>

      <div v-if="app.recentAcks.length === 0" class="quiet-empty">
        No command acknowledgements yet in this session.
      </div>

      <div v-else class="ack-list">
        <div v-for="ack in app.recentAcks" :key="ack.command_id + ack.processed_at" class="ack-row">
          <div class="ack-row__left">
            <span class="ae-pill" :class="ack.ok ? 'ae-pill--emerald' : 'ae-pill--rose'">
              {{ ack.ok ? 'OK' : 'ERR' }}
            </span>
            <span v-if="ack.deduplicated" class="ae-pill ae-pill--violet">Deduplicated</span>
            <span class="mono" style="font-size: 11.5px">{{ ack.command_id.slice(0, 10) }}</span>
          </div>
          <div class="ack-row__right mono muted">
            <span v-if="ack.event_seq">#{{ ack.event_seq }}</span>
            <span>{{ formatTime(ack.processed_at) }}</span>
          </div>
        </div>
      </div>
    </section>
  </AeDrawer>
</template>

<style scoped>
.sync-meta-strip {
  display: grid;
  grid-template-columns: 1.5fr 0.7fr 1fr;
  gap: 10px;
  padding: 12px 20px;
  background: var(--ae-bg-sunken);
  border-bottom: 1px solid var(--ae-border-subtle);
}

.meta-cell {
  display: flex;
  flex-direction: column;
  gap: 2px;
  min-width: 0;
}

.meta-label {
  font-size: 10px;
  font-weight: 600;
  text-transform: uppercase;
  letter-spacing: 0.06em;
  color: var(--ae-text-muted);
}

.meta-val {
  font-size: 12px;
  color: var(--ae-text-primary);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.sync-controls {
  padding: 12px 20px;
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
  flex-wrap: wrap;
}

.sync-error-strip {
  padding: 8px 20px;
  font-size: 11.5px;
  color: var(--ae-amber-fg);
  background: var(--ae-amber-bg);
  border-bottom: 1px solid var(--ae-amber-border);
  word-break: break-word;
}

.auto-offline-hint {
  font-size: 11.5px;
  color: var(--ae-text-muted);
}

.sync-reconnect-btn {
  display: inline-flex;
  align-items: center;
  gap: 6px;
}

.sync-btn-spinner {
  width: 11px;
  height: 11px;
  border-radius: 50%;
  border: 1.7px solid currentColor;
  border-top-color: transparent;
  display: inline-block;
  animation: ae-drawer-spin 0.65s linear infinite;
}

@keyframes ae-drawer-spin {
  to {
    transform: rotate(360deg);
  }
}

.sync-reconnect-feedback {
  font-size: 11.5px;
  font-weight: 550;
}

.sync-reconnect-feedback--ok {
  color: var(--ae-emerald-fg);
}

.sync-reconnect-feedback--fail {
  color: var(--ae-amber-fg);
}

.toggle-pill {
  display: inline-flex;
  align-items: center;
  gap: 8px;
  border: 1px solid var(--ae-border-subtle);
  background: var(--ae-bg-sunken);
  color: var(--ae-text-secondary);
  padding: 5px 10px 5px 7px;
  border-radius: var(--ae-radius-full);
  font-size: 11.5px;
  font-weight: 550;
  cursor: pointer;
  transition: all var(--ae-duration-fast) var(--ae-ease-standard);
}

.toggle-pill--active {
  border-color: var(--ae-amber-border);
  background: var(--ae-amber-bg);
  color: var(--ae-amber-fg);
}

.toggle-track {
  width: 26px;
  height: 15px;
  border-radius: 99px;
  background: var(--ae-border-default);
  position: relative;
  transition: background-color var(--ae-duration-fast) var(--ae-ease-standard);
}

.toggle-pill--active .toggle-track {
  background: var(--ae-amber-fg);
}

.toggle-thumb {
  position: absolute;
  top: 2px;
  left: 2px;
  width: 11px;
  height: 11px;
  border-radius: 99px;
  background: #ffffff;
  transition: transform var(--ae-duration-fast) var(--ae-ease-spring);
}

.toggle-pill--active .toggle-thumb {
  transform: translateX(11px);
}

.drawer-section {
  display: flex;
  flex-direction: column;
  gap: 10px;
}

.section-row {
  display: flex;
  align-items: center;
  justify-content: space-between;
}

.quiet-empty {
  padding: 16px;
  border-radius: var(--ae-radius-sm);
  background: var(--ae-bg-sunken);
  border: 1px solid var(--ae-border-subtle);
  color: var(--ae-text-secondary);
  font-size: 12.5px;
}

.outbox-list,
.ack-list {
  display: flex;
  flex-direction: column;
  gap: 8px;
}

.outbox-item {
  background: var(--ae-bg-surface);
  border: 1px solid var(--ae-border-subtle);
  border-radius: var(--ae-radius-sm);
  padding: 12px;
  display: flex;
  flex-direction: column;
  gap: 6px;
}

.outbox-item--failed {
  border-color: var(--ae-rose-border);
}

.outbox-item__top {
  display: flex;
  align-items: center;
  gap: 8px;
  flex-wrap: wrap;
}

.outbox-uuid {
  font-size: 11px;
  color: var(--ae-text-muted);
}

.outbox-time {
  margin-left: auto;
  font-size: 11px;
}

.outbox-item__summary {
  font-weight: 600;
  font-size: 13px;
}

.outbox-item__sub {
  font-size: 11px;
  color: var(--ae-text-secondary);
}

.outbox-note {
  font-size: 11.5px;
  color: var(--ae-violet-fg);
  background: var(--ae-violet-bg);
  border-radius: 6px;
  padding: 6px 9px;
}

.outbox-note--stranded {
  color: var(--ae-amber-fg);
  background: var(--ae-amber-bg);
}

.outbox-error {
  font-size: 11.5px;
  color: var(--ae-rose-fg);
  background: var(--ae-rose-bg);
  border-radius: 6px;
  padding: 6px 9px;
}

.outbox-item__actions {
  display: flex;
  align-items: center;
  gap: 8px;
  margin-top: 2px;
}

.ack-row {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  padding: 8px 10px;
  border-bottom: 1px solid var(--ae-border-subtle);
  font-size: 12px;
}

.ack-row:last-child {
  border-bottom: none;
}

.ack-row__left,
.ack-row__right {
  display: flex;
  align-items: center;
  gap: 7px;
}
</style>
