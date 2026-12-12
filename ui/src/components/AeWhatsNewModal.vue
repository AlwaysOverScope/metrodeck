<script setup lang="ts">
import { computed, onMounted, ref, watch } from 'vue';
import { useAppStore } from '@/stores/app';
import { useSettingsStore } from '@/stores/settings';
import { APP_CHANGELOG_NOTES, APP_VERSION, formatShortVersion } from '@/services/version';
import { decideWhatsNew, resolveWhatsNewContent } from '@/utils/whatsNew';
import AeMarkdown from '@/components/AeMarkdown.vue';

/**
 * The "What's New" screen shown once after an update completes and the app comes back up.
 *
 * Mounted at the app root rather than in Updates, because by the time it is relevant the restart
 * has already dropped you back wherever you were working — Updates is the one place you are
 * least likely to be looking.
 *
 * Whether to show it at all is decided by `decideWhatsNew`, which is where every "do not show
 * this" rule lives (fresh install, rollback, opted out, notes not loaded yet).
 */

const app = useAppStore();
const settings = useSettingsStore();

const open = ref(false);
const dontShowAgain = ref(false);
/** Guard against a status refresh re-opening the screen in the same session after dismissal. */
const resolvedForVersion = ref<string | null>(null);
/** Snapshot the version & notes when opening so background server refreshes cannot blank the modal. */
const shownVersion = ref<string | null>(null);
const shownNotes = ref<string | null>(null);

const versionInfo = computed(() => app.systemUpdateStatus?.version_info ?? null);
const resolved = computed(() =>
  resolveWhatsNewContent({
    daemonVersion: versionInfo.value?.version ?? null,
    daemonNotes: versionInfo.value?.changelog_excerpt ?? null,
    appVersion: APP_VERSION,
    appNotes: APP_CHANGELOG_NOTES,
  })
);
const currentVersion = computed(() => resolved.value.version);
const notes = computed(() => resolved.value.notes);

function evaluate() {
  if (open.value) return;
  const version = currentVersion.value;
  if (!version || resolvedForVersion.value === version) return;

  const decision = decideWhatsNew({
    currentVersion: version,
    lastSeenVersion: settings.lastSeenWhatsNewVersion,
    optOut: settings.whatsNewOptOut,
    notes: notes.value,
    restartPending: app.updateRestartInFlight,
  });

  if (decision.recordSeen) {
    settings.markWhatsNewSeen(decision.recordSeen);
    // Recorded without showing (first run, rollback, opted out) — settled for this version.
    if (!decision.show) resolvedForVersion.value = version;
  }
  if (decision.show && notes.value?.trim()) {
    shownVersion.value = version;
    shownNotes.value = notes.value.trim();
    dontShowAgain.value = false;
    open.value = true;
  }
}

function dismiss() {
  if (dontShowAgain.value) {
    settings.setWhatsNewOptOut(true);
  }
  resolvedForVersion.value = shownVersion.value ?? currentVersion.value;
  open.value = false;
}

onMounted(() => {
  // The daemon version arrives with the first status refresh, which may already have happened.
  if (!app.systemUpdateStatus) {
    void app.refreshUpdateStatus(true);
  }
  evaluate();
});

// Re-run as the version and its notes arrive; `decideWhatsNew` holds off until both are present.
watch([currentVersion, notes], () => evaluate());

function onScrimKeydown(ev: KeyboardEvent) {
  if (ev.key === 'Escape') dismiss();
}
</script>

<template>
  <Transition name="ae-modal">
    <div
      v-if="open && shownNotes"
      class="ae-scrim"
      role="dialog"
      aria-modal="true"
      aria-labelledby="whats-new-title"
      tabindex="-1"
      @keydown="onScrimKeydown"
      @click.self="dismiss"
    >
      <div class="ae-modal wn-modal">
        <div class="wn-head">
          <span class="ae-pill ae-pill--info mono">{{ formatShortVersion(shownVersion) }}</span>
          <h2 id="whats-new-title" class="wn-title">What's New</h2>
        </div>

        <div class="wn-notes">
          <AeMarkdown :text="shownNotes" />
        </div>

        <div class="wn-foot">
          <label class="wn-optout">
            <input v-model="dontShowAgain" type="checkbox" />
            <span>Don't show this again</span>
          </label>
          <button type="button" class="ae-btn ae-btn--primary" @click="dismiss">Done</button>
        </div>
      </div>
    </div>
  </Transition>
</template>

<style scoped>
.wn-modal {
  max-width: 600px;
  display: flex;
  flex-direction: column;
  gap: 16px;
}

.wn-head {
  display: flex;
  align-items: center;
  gap: 10px;
  flex-shrink: 0;
}

.wn-title {
  margin: 0;
  font-size: 1.1rem;
  font-weight: 650;
  color: var(--ae-text-primary);
}

.wn-notes {
  min-height: 0;
  max-height: 52vh;
  overflow-y: auto;
  -webkit-overflow-scrolling: touch;
  padding: 14px 16px;
  border-radius: var(--ae-radius-md);
  background: var(--ae-bg-sunken);
  border: 1px solid var(--ae-border-subtle);
  font-size: 13px;
  line-height: 1.6;
}

.wn-foot {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
  flex-shrink: 0;
}

.wn-optout {
  display: inline-flex;
  align-items: center;
  gap: 7px;
  font-size: 12.5px;
  color: var(--ae-text-secondary);
  cursor: pointer;
  user-select: none;
}
</style>
