<script setup lang="ts">
import { computed, onActivated, onDeactivated, onMounted, onUnmounted, reactive, ref } from 'vue';
import { useAppStore } from '@/stores/app';
import {
  formatKind,
  type ApiSpendSegment,
  type IntegrationUsageSummary,
  type UsageLimitWindow,
} from '@/types/protocol';
import AeProviderLogo from '@/components/AeProviderLogo.vue';
import {
  filterProjectUsageSubscriptions,
  filterUsedApiSpendSegments,
  formatUsageWindowTag,
  isUsageBarActive,
} from '@/utils/usageLimits';

const props = withDefaults(
  defineProps<{
    compact?: boolean;
    showEmptyCta?: boolean;
    /** Restrict displayed subscriptions to these integration IDs (active project's accounts). */
    filterIntegrationIds?: string[];
    /** Provider keys active in the project (matches remote/host-native sessions cleanly). */
    filterProviders?: string[];
    /** True when scoped to the current project's active sessions. */
    projectScoped?: boolean;
  }>(),
  {
    compact: false,
    showEmptyCta: true,
    projectScoped: false,
  }
);

const app = useAppStore();

const summary = computed(() => app.usageSummary);
const allSubscriptions = computed(() => summary.value?.subscriptions ?? []);
const subscriptions = computed(() =>
  filterProjectUsageSubscriptions(allSubscriptions.value, {
    projectScoped: props.projectScoped,
    filterIntegrationIds: props.filterIntegrationIds,
    filterProviders: props.filterProviders,
  })
);
const apiCostBar = computed(() => summary.value?.api_cost_bar ?? null);
const apiSegments = computed<ApiSpendSegment[]>(() =>
  filterUsedApiSpendSegments(apiCostBar.value?.segments ?? [])
);
const hasApiData = computed(
  () =>
    (summary.value?.api_integrations.length ?? 0) > 0 ||
    (apiCostBar.value?.total_spend_usd ?? 0) > 0
);

const refreshing = ref(false);
const hoveredSegmentKey = ref<string | null>(null);
let usagePollTimer: ReturnType<typeof setInterval> | null = null;
let initialUsageTimer: ReturnType<typeof setTimeout> | null = null;
let hasActivatedOnce = false;

function handleUsageKeydown(ev: KeyboardEvent) {
  if (ev.key === 'Escape' && configuringSub.value) {
    configuringSub.value = null;
  }
}

const USAGE_POLL_INTERVAL_MS = 120_000;
let lastGlobalUsagePollAt = 0;

function pollUsageIfStale() {
  if (typeof document !== 'undefined' && document.hidden) return;
  const now = Date.now();
  if (now - lastGlobalUsagePollAt < 90_000) return;
  lastGlobalUsagePollAt = now;
  void app.loadUsage().catch(() => {});
}

function startUsagePoll() {
  if (usagePollTimer) return;
  usagePollTimer = setInterval(pollUsageIfStale, USAGE_POLL_INTERVAL_MS);
}

function stopUsagePoll() {
  if (initialUsageTimer) {
    clearTimeout(initialUsageTimer);
    initialUsageTimer = null;
  }
  if (usagePollTimer) {
    clearInterval(usagePollTimer);
    usagePollTimer = null;
  }
}

onMounted(() => {
  window.addEventListener('keydown', handleUsageKeydown);
  // Defer initial usage fetch by 1500ms so the active session's chat transcript & queue
  // always win the HTTP/1.1 connection pool first.
  initialUsageTimer = setTimeout(() => {
    initialUsageTimer = null;
    pollUsageIfStale();
  }, 1500);
  startUsagePoll();
});

onActivated(() => {
  if (!hasActivatedOnce) {
    hasActivatedOnce = true;
    return;
  }
  pollUsageIfStale();
  startUsagePoll();
});

onDeactivated(() => {
  stopUsagePoll();
});

onUnmounted(() => {
  window.removeEventListener('keydown', handleUsageKeydown);
  stopUsagePoll();
});

// Subscription plan & limit calibration modal
const configuringSub = ref<IntegrationUsageSummary | null>(null);
const subForm = reactive({
  plan_label: '',
  session_window_hours: 5,
  reported_used_pct: '',
  resets_in_minutes: '',
});

const PLAN_PRESETS: Record<string, Array<{ label: string; windowHours: number }>> = {
  anthropic: [
    { label: 'Pro', windowHours: 5 },
    { label: 'Max 5x', windowHours: 5 },
    { label: 'Max 20x', windowHours: 5 },
  ],
  openai: [
    { label: 'Plus', windowHours: 5 },
    { label: 'Pro', windowHours: 5 },
  ],
  gemini: [
    { label: 'AI Pro', windowHours: 5 },
    { label: 'AI Ultra', windowHours: 5 },
  ],
};

function accountDisplayName(item: IntegrationUsageSummary): string {
  const raw = item.account_label?.trim();
  if (raw) {
    // Strip redundant parenthetical org suffix like "email@x.com (email@x.com's Organization)"
    const emailMatch = raw.match(/^([^\s(]+@[^\s(]+)\s*\(.*\)$/);
    if (emailMatch) return emailMatch[1];
    return raw;
  }
  return item.name || item.integration_id;
}

function windowTag(win: UsageLimitWindow): string {
  return formatUsageWindowTag(win);
}

function activeWindows(
  sub: IntegrationUsageSummary
): Array<{ key: string; tag: string; win: UsageLimitWindow }> {
  if (sub.windows && sub.windows.length > 0) {
    return sub.windows.map((win, idx) => ({
      key: `${idx}:${win.label}`,
      tag: windowTag(win),
      win,
    }));
  }
  const out: Array<{ key: string; tag: string; win: UsageLimitWindow }> = [];
  if (sub.session_window) {
    out.push({ key: 'session', tag: windowTag(sub.session_window), win: sub.session_window });
  }
  if (sub.weekly_window) {
    out.push({ key: 'weekly', tag: windowTag(sub.weekly_window), win: sub.weekly_window });
  }
  return out;
}

function visibleWindows(
  sub: IntegrationUsageSummary
): Array<{ key: string; tag: string; win: UsageLimitWindow }> {
  return activeWindows(sub).filter((entry) => isUsageBarActive(entry.win.used_pct));
}

function windowTooltip(entry: { tag: string; win: UsageLimitWindow }): string {
  const pct = `${Math.round(entry.win.used_pct)}% used`;
  if (entry.win.resets_at) {
    return `${entry.tag}: ${pct} · ${formatResetCountdown(entry.win.resets_at)}`;
  }
  return `${entry.tag}: ${pct}`;
}

function showPlanBadge(sub: IntegrationUsageSummary): boolean {
  const plan = sub.plan_label?.trim();
  if (!plan) return false;
  return plan.toLowerCase() !== accountDisplayName(sub).trim().toLowerCase();
}

function compactTitle(sub: IntegrationUsageSummary): string {
  const wins = activeWindows(sub)
    .map((w) => windowTooltip(w))
    .join(' · ');
  const who = accountDisplayName(sub);
  return wins ? `${who} (${sub.plan_label || 'Sub'}) — ${wins}` : `${who} (${sub.plan_label || 'Sub'})`;
}

function providerColor(providerKey: string): string {
  if (providerKey === 'anthropic') return '#E07A57';
  if (providerKey === 'gemini') return '#6E8EFF';
  if (providerKey === 'openai') return '#10A37F';
  return '#A78BFA';
}

function limitBarTone(usedPct: number): string {
  if (usedPct >= 88) return 'var(--ae-rose-fg)';
  if (usedPct >= 70) return 'var(--ae-amber-fg)';
  return 'var(--ae-emerald-fg)';
}

function formatResetCountdown(iso?: string | null): string {
  if (!iso) return 'rolling';
  const diffMs = new Date(iso).getTime() - Date.now();
  if (!Number.isFinite(diffMs) || diffMs <= 0) return 'resetting…';
  const totalMin = Math.ceil(diffMs / 60000);
  if (totalMin < 60) return `resets in ${totalMin}m`;
  const h = Math.floor(totalMin / 60);
  const m = totalMin % 60;
  if (h >= 24) {
    const d = Math.floor(h / 24);
    const remH = h % 24;
    return remH > 0 ? `resets in ${d}d ${remH}h` : `resets in ${d}d`;
  }
  return m > 0 ? `resets in ${h}h ${m}m` : `resets in ${h}h`;
}

function formatUsd(val: number): string {
  if (!Number.isFinite(val)) return '$0.00';
  if (val > 0 && val < 0.01) return `$${val.toFixed(4)}`;
  return `$${val.toFixed(2)}`;
}

function formatTokens(n: number): string {
  if (n >= 1_000_000) return `${(n / 1_000_000).toFixed(1)}M`;
  if (n >= 1_000) return `${(n / 1_000).toFixed(1)}k`;
  return String(n);
}

/** Width percentage for each provider's share of total API spend on the unified spend bar. */
function segmentBarWidthPct(seg: ApiSpendSegment): number {
  const bar = apiCostBar.value;
  if (!bar || seg.spend_usd <= 0 || bar.total_spend_usd <= 0) return 0;
  return Math.max(2, (seg.spend_usd / bar.total_spend_usd) * 100);
}

async function handleRefresh() {
  if (refreshing.value) return;
  refreshing.value = true;
  try {
    await app.refreshUsage();
  } finally {
    refreshing.value = false;
  }
}

function openSubConfig(sub: IntegrationUsageSummary) {
  configuringSub.value = sub;
  subForm.plan_label = sub.plan_label ?? '';
  subForm.session_window_hours = Math.max(
    1,
    Math.round((sub.session_window?.window_minutes ?? 300) / 60)
  );
  subForm.reported_used_pct = '';
  subForm.resets_in_minutes = '';
}

async function saveSubConfig() {
  const target = configuringSub.value;
  if (!target) return;

  let reportedUsedPct: number | null = null;
  if (subForm.reported_used_pct.trim() !== '') {
    const used = Number(subForm.reported_used_pct);
    if (Number.isFinite(used)) {
      reportedUsedPct = Math.max(0, Math.min(100, used));
    }
  }
  let resetsAt: string | null = null;
  if (subForm.resets_in_minutes.trim() !== '') {
    const mins = Number(subForm.resets_in_minutes);
    if (Number.isFinite(mins) && mins > 0) {
      resetsAt = new Date(Date.now() + mins * 60_000).toISOString();
    }
  }

  await app.updateUsageConfig({
    integration_id: target.integration_id,
    plan_label: subForm.plan_label.trim() || null,
    session_window_hours: subForm.session_window_hours,
    reported_session_used_pct: reportedUsedPct,
    reported_session_resets_at: resetsAt,
  });
  configuringSub.value = null;
}

async function clearSubOverride() {
  const target = configuringSub.value;
  if (!target) return;
  await app.updateUsageConfig({
    integration_id: target.integration_id,
    clear_reported_override: true,
  });
  configuringSub.value = null;
}
</script>

<template>
  <!-- COMPACT CLAWTREE-INSPIRED RAIL FOOTER WIDGET -->
  <div v-if="compact" class="ct-compact-wrap">
    <div class="ct-compact-head">
      <span class="ct-compact-title">Limits &amp; Spend</span>
      <div class="ct-compact-actions">
        <button
          type="button"
          class="ct-mini-btn"
          title="Refresh limits & spend"
          :disabled="refreshing"
          @click="handleRefresh"
        >
          ↻
        </button>
        <RouterLink to="/usage" class="ct-mini-btn" title="Open full Limits & Spend">
          ↗
        </RouterLink>
      </div>
    </div>

    <!-- Compact Subscription Limit Rows -->
    <div v-if="subscriptions.length > 0" class="ct-compact-list">
      <RouterLink
        v-for="sub in subscriptions"
        :key="sub.integration_id"
        to="/usage"
        class="ct-sub-mini ct-sub-mini--themed"
        :style="{ '--provider-accent': providerColor(formatKind(sub.provider)) }"
        :title="compactTitle(sub)"
      >
        <div class="ct-sub-mini__top">
          <span class="ct-sub-mini__who">
            <span
              class="ct-dot"
              :style="{ background: providerColor(formatKind(sub.provider)) }"
            />
            <span class="ct-sub-mini__name">{{ accountDisplayName(sub) }}</span>
            <span v-if="showPlanBadge(sub)" class="ct-sub-mini__plan mono">{{ sub.plan_label }}</span>
          </span>
          <span v-if="activeWindows(sub).length === 0" class="mono muted ct-sub-mini__pct">re-auth</span>
          <span v-else-if="visibleWindows(sub).length === 0" class="mono muted ct-sub-mini__pct">0%</span>
        </div>
        <div v-if="visibleWindows(sub).length > 0" class="ct-inline-bars">
          <div
            v-for="entry in visibleWindows(sub)"
            :key="entry.key"
            class="ct-inline-bar mono"
            :title="windowTooltip(entry)"
          >
            <span class="ct-inline-bar__label">{{ entry.tag }}</span>
            <div class="ct-track ct-track--xs ct-inline-bar__track">
              <div
                class="ct-fill"
                :style="{
                  width: `${Math.min(100, Math.max(0, entry.win.used_pct))}%`,
                  background: limitBarTone(entry.win.used_pct),
                }"
              />
            </div>
            <span
              class="ct-inline-bar__pct"
              :style="{ color: limitBarTone(entry.win.used_pct) }"
            >
              {{ Math.round(entry.win.used_pct) }}%
            </span>
          </div>
        </div>
      </RouterLink>
    </div>

    <!-- Compact Unified Segmented API Spend Bar -->
    <RouterLink v-if="hasApiData && apiCostBar" to="/usage" class="ct-api-mini">
      <div class="ct-sub-mini__top">
        <span class="ct-sub-mini__who">
          <span class="ct-sub-mini__name">API Spend</span>
          <span class="ct-sub-mini__plan mono">{{ apiCostBar.period_label }}</span>
        </span>
        <span class="mono ct-api-mini__val">
          {{ formatUsd(apiCostBar.total_spend_usd) }}
        </span>
      </div>

      <div v-if="apiSegments.length > 0" class="ct-seg-bar ct-seg-bar--xs">
        <div
          v-for="seg in apiSegments"
          :key="seg.provider_key"
          class="ct-seg"
          :style="{
            width: `${segmentBarWidthPct(seg)}%`,
            background: seg.color,
          }"
          :title="`${seg.label}: ${formatUsd(seg.spend_usd)} (${seg.share_of_spend_pct}%)`"
        />
      </div>

      <div v-if="apiSegments.length > 0" class="ct-mini-legend mono">
        <span v-for="seg in apiSegments" :key="seg.provider_key" class="ct-mini-legend__item">
          <span class="ct-dot" :style="{ background: seg.color }" />
          {{ seg.label }} {{ formatUsd(seg.spend_usd) }}
        </span>
      </div>
    </RouterLink>

    <RouterLink
      v-if="subscriptions.length === 0 && !hasApiData"
      :to="projectScoped && allSubscriptions.length > 0 ? '/usage' : '/integrations'"
      class="ct-compact-empty"
    >
      {{
        projectScoped && allSubscriptions.length > 0
          ? 'No active accounts in this project'
          : 'Connect a provider to track limits & spend →'
      }}
    </RouterLink>
  </div>

  <!-- FULL CLAWTREE-INSPIRED LIMITS & SEGMENTED COST BAR PANEL -->
  <div v-else class="ct-panel">
    <!-- 1. SUBSCRIPTION SESSION LIMITS (shown whenever subscribed / OAuth providers exist) -->
    <section v-if="subscriptions.length > 0" class="ae-card ct-card">
      <div class="ct-card-head">
        <div>
          <h2 class="ct-card-title">Session Limits</h2>
          <p class="ct-card-sub">
            Rolling subscription usage across connected coding agents
          </p>
        </div>
        <button
          type="button"
          class="ae-btn ae-btn--ghost ae-btn--sm"
          :disabled="refreshing"
          @click="handleRefresh"
        >
          {{ refreshing ? 'Syncing…' : '↻ Refresh' }}
        </button>
      </div>

      <div class="ct-sub-grid">
        <div
          v-for="sub in subscriptions"
          :key="sub.integration_id"
          class="ct-sub-card ct-sub-card--themed"
          :style="{ '--provider-accent': providerColor(formatKind(sub.provider)) }"
        >
          <div class="ct-sub-card__head">
            <div class="ct-sub-card__id">
              <AeProviderLogo
                :provider="formatKind(sub.provider)"
                :name="accountDisplayName(sub)"
                size="sm"
              />
              <div class="ct-sub-card__meta">
                <div class="ct-sub-card__title-row">
                  <span class="ct-sub-card__name">{{ accountDisplayName(sub) }}</span>
                  <span class="ct-plan-chip mono">{{ sub.plan_label || 'Subscription' }}</span>
                </div>
              </div>
            </div>
            <button
              type="button"
              class="ae-btn ae-btn--ghost ae-btn--sm"
              title="Set plan tier or calibrate remaining limit"
              @click="openSubConfig(sub)"
            >
              Adjust
            </button>
          </div>

          <!-- Dynamic Limit Windows (hides 0% unused bars; label + % inline with each bar) -->
          <div
            v-for="(entry, idx) in visibleWindows(sub)"
            :key="entry.key"
            class="ct-meter-block"
            :class="{ 'ct-meter-block--secondary': idx > 0 }"
            :title="windowTooltip(entry)"
          >
            <div class="ct-inline-bar ct-inline-bar--full mono">
              <span class="ct-inline-bar__label ct-inline-bar__label--full">{{ entry.tag }}</span>
              <div class="ct-track ct-inline-bar__track">
                <div
                  class="ct-fill"
                  :style="{
                    width: `${Math.min(100, Math.max(0, entry.win.used_pct))}%`,
                    background: limitBarTone(entry.win.used_pct),
                  }"
                />
              </div>
              <span
                class="ct-inline-bar__pct ct-inline-bar__pct--full"
                :style="{ color: limitBarTone(entry.win.used_pct) }"
              >
                {{ Math.round(entry.win.used_pct) }}%
              </span>
            </div>
            <div
              v-if="entry.win.resets_at || (idx === 0 && (entry.win.used_tokens > 0 || entry.win.used_requests > 0))"
              class="ct-meter-foot mono"
            >
              <span v-if="entry.win.resets_at">
                {{ formatResetCountdown(entry.win.resets_at) }}
              </span>
              <span v-else />
              <span v-if="idx === 0 && (entry.win.used_tokens > 0 || entry.win.used_requests > 0)">
                {{ formatTokens(entry.win.used_tokens) }}
                <template v-if="entry.win.limit_tokens">
                  / {{ formatTokens(entry.win.limit_tokens) }} tok
                </template>
                <template v-if="entry.win.used_requests > 0">
                  · {{ entry.win.used_requests }} turns
                </template>
              </span>
            </div>
          </div>

          <div
            v-if="activeWindows(sub).length > 0 && visibleWindows(sub).length === 0"
            class="ct-meter-foot mono"
            style="padding-top: 2px"
          >
            <span class="muted">0% used across active windows</span>
          </div>

          <div
            v-else-if="activeWindows(sub).length === 0"
            class="ct-meter-foot mono"
            style="padding-top: 4px"
          >
            <span class="muted">Live quota unavailable — OAuth session expired or revoked</span>
            <RouterLink to="/integrations" class="ae-btn ae-btn--ghost ae-btn--sm">
              Re-authenticate →
            </RouterLink>
          </div>
        </div>
      </div>
    </section>

    <!-- 2. UNIFIED MULTI-PROVIDER API COST BAR (ONE bar with Claude, Gemini, OpenAI segments!) -->
    <section v-if="apiCostBar && (hasApiData || showEmptyCta)" class="ae-card ct-card">
      <div class="ct-card-head">
        <div>
          <h2 class="ct-card-title">API Spend · {{ apiCostBar.period_label }}</h2>
          <p class="ct-card-sub">
            Estimated pay-as-you-go spend across API-key providers — set hard caps in each provider's billing console
          </p>
        </div>
        <div class="ct-card-head-actions">
          <button
            type="button"
            class="ae-btn ae-btn--ghost ae-btn--sm"
            :disabled="refreshing"
            @click="handleRefresh"
          >
            ↻
          </button>
        </div>
      </div>

      <!-- Headline Total Spend + Soft Warning Indicator -->
      <div class="ct-cost-hero">
        <div class="ct-cost-hero__left">
          <span class="ct-cost-total mono">{{ formatUsd(apiCostBar.total_spend_usd) }}</span>
          <span class="ct-cost-of muted">estimated spend</span>
          <span
            v-if="apiCostBar.budget_usd > 0 && apiCostBar.total_spend_usd >= apiCostBar.budget_usd"
            class="ae-pill ae-pill--amber"
          >
            High spend warning
          </span>
        </div>
        <div class="ct-cost-hero__right muted" style="font-size: 11.5px">
          Warning only · billing limits managed per provider
        </div>
      </div>

      <!-- ONE UNIFIED SEGMENTED BAR (Claude + Gemini + OpenAI + Custom) -->
      <div
        v-if="apiSegments.length > 0"
        class="ct-seg-bar"
        role="img"
        :aria-label="`Estimated API spend ${formatUsd(apiCostBar.total_spend_usd)}`"
      >
        <div
          v-for="seg in apiSegments"
          :key="seg.provider_key"
          class="ct-seg"
          :class="{
            'ct-seg--dim': hoveredSegmentKey && hoveredSegmentKey !== seg.provider_key,
            'ct-seg--active': hoveredSegmentKey === seg.provider_key,
          }"
          :style="{
            width: `${segmentBarWidthPct(seg)}%`,
            background: seg.color,
          }"
          :title="`${seg.label}: ${formatUsd(seg.spend_usd)} (${seg.share_of_spend_pct}% of spend · ${formatTokens(seg.input_tokens + seg.output_tokens)} tok)`"
          @mouseenter="hoveredSegmentKey = seg.provider_key"
          @mouseleave="hoveredSegmentKey = null"
        />
      </div>

      <!-- Provider Breakdown Legend (Interactive hover highlights segment on the bar!) -->
      <div v-if="apiSegments.length > 0" class="ct-legend">
        <div
          v-for="seg in apiSegments"
          :key="seg.provider_key"
          class="ct-legend-chip"
          :class="{ 'ct-legend-chip--active': hoveredSegmentKey === seg.provider_key }"
          @mouseenter="hoveredSegmentKey = seg.provider_key"
          @mouseleave="hoveredSegmentKey = null"
        >
          <span class="ct-dot ct-dot--lg" :style="{ background: seg.color }" />
          <span class="ct-legend-name">{{ seg.label }}</span>
          <span class="ct-legend-usd mono">{{ formatUsd(seg.spend_usd) }}</span>
          <span class="ct-legend-share mono muted">
            {{ seg.share_of_spend_pct.toFixed(0) }}%
          </span>
          <span class="ct-legend-tok mono muted">
            · {{ formatTokens(seg.input_tokens + seg.output_tokens) }} tok
          </span>
        </div>
      </div>

      <div v-else class="ct-empty-note">
        No API-key spend recorded yet. Add an API key under
        <RouterLink to="/integrations" style="color: var(--ae-accent-primary)">Integrations</RouterLink>
        to see Claude, Gemini, and OpenAI spend segmented on this bar.
      </div>
    </section>

    <!-- Subscription Plan / Calibration Modal -->
    <Teleport to="body">
      <Transition name="ae-modal">
        <div
          v-if="configuringSub"
          class="ae-scrim"
          @click.self="configuringSub = null"
        >
          <form class="ae-modal" @submit.prevent="saveSubConfig">
            <div class="ae-section-header">
              <div style="display: flex; align-items: center; gap: 10px">
                <AeProviderLogo
                  :provider="formatKind(configuringSub.provider)"
                  :name="configuringSub.name"
                  size="sm"
                />
                <h2 style="margin: 0; font-size: 15.5px; font-weight: 650">
                  {{ configuringSub.name }} — Session Limits
                </h2>
              </div>
              <button
                type="button"
                class="ae-icon-btn"
                aria-label="Close"
                @click="configuringSub = null"
              >
                <svg viewBox="0 0 16 16" width="14" height="14" fill="none">
                  <path d="M4 4l8 8M12 4l-8 8" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" />
                </svg>
              </button>
            </div>

            <div style="display: flex; flex-direction: column; gap: 12px">
              <div
                v-if="PLAN_PRESETS[formatKind(configuringSub.provider)]"
                class="ae-field"
              >
                <label class="ae-label">Plan Tier</label>
                <div class="ct-budget-presets">
                  <button
                    v-for="p in PLAN_PRESETS[formatKind(configuringSub.provider)]"
                    :key="p.label"
                    type="button"
                    class="ct-preset-chip"
                    :class="{ 'ct-preset-chip--active': subForm.plan_label === p.label }"
                    @click="
                      subForm.plan_label = p.label;
                      subForm.session_window_hours = p.windowHours;
                    "
                  >
                    {{ p.label }} ({{ p.windowHours }}h)
                  </button>
                </div>
              </div>

              <div class="ae-grid-2">
                <div class="ae-field">
                  <label class="ae-label">Plan Label</label>
                  <input
                    v-model="subForm.plan_label"
                    type="text"
                    class="ae-input"
                    placeholder="e.g. Max 5x"
                  />
                </div>
                <div class="ae-field">
                  <label class="ae-label">Window (hours)</label>
                  <input
                    v-model.number="subForm.session_window_hours"
                    type="number"
                    min="1"
                    max="168"
                    class="ae-input mono"
                  />
                </div>
              </div>

              <div class="ae-grid-2">
                <div class="ae-field">
                  <label class="ae-label">Sync % Used (optional)</label>
                  <input
                    v-model="subForm.reported_used_pct"
                    type="number"
                    min="0"
                    max="100"
                    step="1"
                    class="ae-input mono"
                    placeholder="e.g. 32"
                  />
                </div>
                <div class="ae-field">
                  <label class="ae-label">Resets in (minutes, optional)</label>
                  <input
                    v-model="subForm.resets_in_minutes"
                    type="number"
                    min="1"
                    class="ae-input mono"
                    placeholder="e.g. 180"
                  />
                </div>
              </div>

              <div style="display: flex; justify-content: space-between; align-items: center; flex-wrap: wrap; gap: 8px; margin-top: 4px">
                <button
                  type="button"
                  class="ae-btn ae-btn--ghost ae-btn--sm"
                  @click="clearSubOverride"
                >
                  Reset to Auto-Tracked
                </button>
                <div style="display: flex; gap: 8px">
                  <button type="button" class="ae-btn" @click="configuringSub = null">Cancel</button>
                  <button type="submit" class="ae-btn ae-btn--primary">Save</button>
                </div>
              </div>
            </div>
          </form>
        </div>
      </Transition>
    </Teleport>
  </div>
</template>

<style scoped>
/* ---- Compact Clawtree Rail Footer ---- */
.ct-compact-wrap {
  display: flex;
  flex-direction: column;
  gap: 8px;
  padding: 10px 10px 11px;
  border-top: 1px solid var(--ae-border-subtle);
  background: var(--ae-bg-sunken);
  flex-shrink: 0;
}

.ct-compact-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 6px;
}

.ct-compact-title {
  font-size: 10.5px;
  font-weight: 650;
  text-transform: uppercase;
  letter-spacing: 0.06em;
  color: var(--ae-text-muted);
}

.ct-compact-actions {
  display: flex;
  align-items: center;
  gap: 3px;
}

.ct-mini-btn {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  width: 20px;
  height: 20px;
  border-radius: 5px;
  border: 1px solid transparent;
  background: transparent;
  color: var(--ae-text-muted);
  font-size: 11px;
  cursor: pointer;
  text-decoration: none;
  transition: all var(--ae-duration-fast) var(--ae-ease-standard);
}

.ct-mini-btn:hover {
  background: var(--ae-bg-hover);
  color: var(--ae-text-primary);
}

.ct-compact-list {
  display: flex;
  flex-direction: column;
  gap: 8px;
}

.ct-sub-mini,
.ct-api-mini {
  display: flex;
  flex-direction: column;
  gap: 4px;
  text-decoration: none;
  color: inherit;
  padding: 5px 7px;
  margin: 0 -2px;
  border-radius: 6px;
  transition: background var(--ae-duration-fast) var(--ae-ease-standard);
}

.ct-sub-mini--themed {
  border-left: 2.5px solid var(--provider-accent, var(--ae-border-strong));
  background: color-mix(in srgb, var(--provider-accent, transparent) 7%, transparent);
}

.ct-sub-mini:hover,
.ct-api-mini:hover {
  background: var(--ae-bg-hover);
}

.ct-sub-mini--themed:hover {
  background: color-mix(in srgb, var(--provider-accent, var(--ae-bg-hover)) 13%, transparent);
}

.ct-sub-card--themed {
  border-left: 3px solid var(--provider-accent, var(--ae-border-strong));
}

.ct-sub-mini__top {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 6px;
  font-size: 11.5px;
}

.ct-sub-mini__who {
  display: inline-flex;
  align-items: center;
  gap: 5px;
  min-width: 0;
  flex: 1;
}

.ct-sub-mini__name {
  font-weight: 600;
  color: var(--ae-text-primary);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.ct-sub-mini__plan {
  font-size: 9.5px;
  color: var(--provider-accent, var(--ae-text-muted));
  opacity: 0.9;
  flex-shrink: 0;
}

.ct-sub-mini__pct,
.ct-api-mini__val {
  font-size: 11px;
  font-weight: 600;
  white-space: nowrap;
}

.ct-sub-mini__foot {
  display: flex;
  justify-content: space-between;
  font-size: 10px;
  color: var(--ae-text-muted);
}

.ct-inline-bars {
  display: flex;
  flex-direction: column;
  gap: 5px;
  margin-top: 2px;
}

.ct-inline-bar {
  display: grid;
  grid-template-columns: minmax(28px, auto) 1fr 28px;
  align-items: center;
  gap: 7px;
  font-size: 10.5px;
  line-height: 1.1;
}

.ct-inline-bar--full {
  grid-template-columns: minmax(38px, auto) 1fr 34px;
  gap: 10px;
  font-size: 11.5px;
}

.ct-inline-bar__label {
  color: var(--ae-text-secondary);
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
  max-width: 68px;
}

.ct-inline-bar__label--full {
  font-weight: 500;
  max-width: 110px;
}

.ct-inline-bar__track {
  min-width: 0;
}

.ct-inline-bar__pct {
  text-align: right;
  font-weight: 650;
  font-variant-numeric: tabular-nums;
  white-space: nowrap;
}

.ct-inline-bar__pct--full {
  font-size: 12px;
}

.ct-mini-legend {
  display: flex;
  flex-wrap: wrap;
  gap: 6px;
  font-size: 10px;
  color: var(--ae-text-secondary);
}

.ct-mini-legend__item {
  display: inline-flex;
  align-items: center;
  gap: 4px;
}

.ct-compact-empty {
  font-size: 11.5px;
  color: var(--ae-text-muted);
  text-decoration: none;
}

.ct-compact-empty:hover {
  color: var(--ae-accent-primary);
}

/* ---- Full Panel ---- */
.ct-panel {
  display: flex;
  flex-direction: column;
  gap: 14px;
}

.ct-card {
  display: flex;
  flex-direction: column;
  gap: 14px;
  padding: 16px 18px;
}

.ct-card-head {
  display: flex;
  align-items: flex-start;
  justify-content: space-between;
  gap: 12px;
  flex-wrap: wrap;
}

.ct-card-head-actions {
  display: flex;
  align-items: center;
  gap: 6px;
}

.ct-card-title {
  margin: 0;
  font-size: 14.5px;
  font-weight: 650;
}

.ct-card-sub {
  margin: 3px 0 0;
  font-size: 12px;
  color: var(--ae-text-muted);
}

.ct-sub-grid {
  display: grid;
  grid-template-columns: repeat(auto-fit, minmax(260px, 1fr));
  gap: 12px;
}

.ct-sub-card {
  display: flex;
  flex-direction: column;
  gap: 10px;
  padding: 12px 13px;
  border-radius: var(--ae-radius-md);
  border: 1px solid var(--ae-border-subtle);
  background: var(--ae-bg-sunken);
}

.ct-sub-card__head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
}

.ct-sub-card__id {
  display: flex;
  align-items: center;
  gap: 9px;
  min-width: 0;
}

.ct-sub-card__meta {
  display: flex;
  flex-direction: column;
  gap: 1px;
  min-width: 0;
}

.ct-sub-card__title-row {
  display: flex;
  align-items: center;
  gap: 6px;
  flex-wrap: wrap;
}

.ct-sub-card__name {
  font-size: 13px;
  font-weight: 600;
}

.ct-plan-chip {
  font-size: 10px;
  padding: 1px 6px;
  border-radius: 99px;
  background: var(--ae-bg-hover);
  border: 1px solid var(--ae-border-subtle);
  color: var(--ae-text-secondary);
}

.ct-sub-card__acc {
  font-size: 11px;
  color: var(--ae-text-muted);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.ct-meter-block {
  display: flex;
  flex-direction: column;
  gap: 5px;
}

.ct-meter-block--secondary {
  padding-top: 6px;
  border-top: 1px solid var(--ae-border-subtle);
}

.ct-meter-row {
  display: flex;
  align-items: baseline;
  justify-content: space-between;
  gap: 8px;
  font-size: 11.5px;
}

.ct-meter-label {
  color: var(--ae-text-secondary);
  font-weight: 500;
}

.ct-meter-readout {
  font-size: 11.5px;
}

.ct-meter-foot {
  display: flex;
  justify-content: space-between;
  font-size: 10.5px;
  color: var(--ae-text-muted);
}

/* ---- Progress Tracks & Unified Segmented Cost Bar ---- */
.ct-track {
  height: 7px;
  width: 100%;
  border-radius: 99px;
  background: var(--ae-bg-hover);
  overflow: hidden;
}

.ct-track--xs {
  height: 4px;
}

.ct-fill {
  height: 100%;
  border-radius: 99px;
  transition: width 280ms var(--ae-ease-standard);
}

.ct-cost-hero {
  display: flex;
  align-items: baseline;
  justify-content: space-between;
  gap: 12px;
  flex-wrap: wrap;
}

.ct-cost-hero__left {
  display: flex;
  align-items: baseline;
  gap: 8px;
  flex-wrap: wrap;
}

.ct-cost-total {
  font-size: 24px;
  font-weight: 700;
  letter-spacing: -0.02em;
}

.ct-cost-of {
  font-size: 13px;
}

.ct-cost-hero__right {
  font-size: 12px;
  color: var(--ae-text-secondary);
}

.ct-seg-bar {
  display: flex;
  align-items: stretch;
  gap: 2px;
  height: 14px;
  width: 100%;
  border-radius: 99px;
  background: var(--ae-bg-sunken);
  border: 1px solid var(--ae-border-subtle);
  padding: 2px;
  overflow: hidden;
}

.ct-seg-bar--xs {
  height: 7px;
  padding: 1px;
  gap: 1px;
}

.ct-seg {
  height: 100%;
  border-radius: 99px;
  transition:
    width 300ms var(--ae-ease-standard),
    opacity 150ms ease,
    filter 150ms ease;
  cursor: pointer;
}

.ct-seg--dim {
  opacity: 0.35;
}

.ct-seg--active {
  filter: brightness(1.16);
}

.ct-legend {
  display: flex;
  flex-wrap: wrap;
  gap: 8px;
}

.ct-legend-chip {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  padding: 5px 10px;
  border-radius: var(--ae-radius-sm);
  border: 1px solid var(--ae-border-subtle);
  background: var(--ae-bg-sunken);
  font-size: 12px;
  transition: all var(--ae-duration-fast) var(--ae-ease-standard);
  cursor: default;
}

.ct-legend-chip--active {
  border-color: var(--ae-border-strong);
  background: var(--ae-bg-hover);
}

.ct-legend-name {
  font-weight: 600;
}

.ct-legend-usd {
  font-weight: 650;
}

.ct-legend-share,
.ct-legend-tok {
  font-size: 11px;
}

.ct-dot {
  width: 6px;
  height: 6px;
  border-radius: 99px;
  flex-shrink: 0;
}

.ct-dot--lg {
  width: 8px;
  height: 8px;
}

.ct-budget-bar {
  display: flex;
  align-items: center;
  gap: 10px;
  flex-wrap: wrap;
  padding: 9px 11px;
  border-radius: var(--ae-radius-sm);
  background: var(--ae-bg-sunken);
  border: 1px solid var(--ae-border-subtle);
}

.ct-budget-presets {
  display: flex;
  gap: 5px;
  flex-wrap: wrap;
}

.ct-preset-chip {
  padding: 4px 9px;
  border-radius: 99px;
  border: 1px solid var(--ae-border-default);
  background: transparent;
  color: var(--ae-text-secondary);
  font-size: 11.5px;
  cursor: pointer;
}

.ct-preset-chip--active,
.ct-preset-chip:hover {
  border-color: var(--ae-accent-border);
  background: var(--ae-accent-primary-soft);
  color: var(--ae-accent-primary);
}

.ct-budget-form {
  display: flex;
  align-items: center;
  gap: 6px;
  margin-left: auto;
}

.ct-empty-note {
  font-size: 12.5px;
  color: var(--ae-text-muted);
}
</style>
