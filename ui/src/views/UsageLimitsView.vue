<script setup lang="ts">
import { computed, onMounted } from 'vue';
import { useAppStore } from '@/stores/app';
import { formatKind, type IntegrationUsageSummary } from '@/types/protocol';
import AeUsageLimitsPanel from '@/components/AeUsageLimitsPanel.vue';
import AeProviderLogo from '@/components/AeProviderLogo.vue';

const app = useAppStore();

onMounted(() => {
  void app.loadUsage().catch(() => {});
});

const allRows = computed<IntegrationUsageSummary[]>(() => {
  const s = app.usageSummary;
  if (!s) return [];
  return [...s.subscriptions, ...s.api_integrations];
});

function formatUsd(val: number): string {
  if (!Number.isFinite(val)) return '$0.00';
  if (val > 0 && val < 0.01) return `$${val.toFixed(4)}`;
  return `$${val.toFixed(2)}`;
}

function formatTokens(n: number): string {
  if (n >= 1_000_000) return `${(n / 1_000_000).toFixed(2)}M`;
  if (n >= 1_000) return `${(n / 1_000).toFixed(1)}k`;
  return String(n);
}

function accountDisplayName(row: IntegrationUsageSummary): string {
  const raw = row.account_label?.trim();
  if (raw) {
    const emailMatch = raw.match(/^([^\s(]+@[^\s(]+)\s*\(.*\)$/);
    if (emailMatch) return emailMatch[1];
    return raw;
  }
  return row.name || row.integration_id;
}
</script>

<template>
  <div class="usage-view">
    <header class="ae-page-header">
      <div>
        <h1 class="ae-page-title">Limits &amp; Spend</h1>
        <p class="ae-page-subtitle">
          Track rolling subscription session limits and unified API spend across Claude, Gemini, and OpenAI.
        </p>
      </div>
      <RouterLink to="/integrations" class="ae-btn ae-btn--sm">
        Manage Accounts →
      </RouterLink>
    </header>

    <AeUsageLimitsPanel />

    <section v-if="allRows.length > 0" class="ae-card" style="padding: 14px 0 6px">
      <div style="padding: 0 18px 10px; display: flex; justify-content: space-between; align-items: center">
        <h2 style="margin: 0; font-size: 14px; font-weight: 650">Account Usage Breakdown</h2>
        <span class="muted mono" style="font-size: 11px">{{ allRows.length }} active accounts</span>
      </div>
      <div class="ae-table-wrap">
        <table class="ae-table">
          <thead>
            <tr>
              <th>Account</th>
              <th>Billing</th>
              <th>Limit / Spend</th>
              <th>Tokens (In / Out)</th>
              <th>Turns</th>
            </tr>
          </thead>
          <tbody>
            <tr v-for="row in allRows" :key="row.integration_id">
              <td>
                <div style="display: flex; align-items: center; gap: 9px">
                  <AeProviderLogo
                    :provider="formatKind(row.provider)"
                    :name="accountDisplayName(row)"
                    size="sm"
                  />
                  <div>
                    <div style="font-weight: 600; font-size: 13px">{{ accountDisplayName(row) }}</div>
                  </div>
                </div>
              </td>
              <td>
                <span
                  class="ae-pill mono"
                  :class="row.billing_mode === 'subscription' ? 'ae-pill--indigo' : 'ae-pill--cyan'"
                >
                  {{ row.billing_mode === 'subscription' ? row.plan_label || 'Sub' : 'API Key' }}
                </span>
              </td>
              <td class="mono">
                <template v-if="row.billing_mode === 'subscription' && row.windows && row.windows.length > 0">
                  <template v-for="(win, idx) in row.windows" :key="`${idx}:${win.label}`">
                    <span v-if="idx > 0" class="muted"> · </span>
                    <strong>{{ win.used_pct.toFixed(0) }}%</strong>
                    <span class="muted"> {{ win.label }}</span>
                  </template>
                </template>
                <template v-else-if="row.billing_mode === 'subscription' && (row.session_window || row.weekly_window)">
                  <template v-if="row.session_window">
                    <strong>{{ row.session_window.used_pct.toFixed(0) }}% used</strong>
                    <span class="muted"> ({{ row.session_window.label }})</span>
                  </template>
                  <template v-if="row.session_window && row.weekly_window">
                    <span class="muted"> · </span>
                  </template>
                  <template v-if="row.weekly_window">
                    <strong>{{ row.weekly_window.used_pct.toFixed(0) }}% used</strong>
                    <span class="muted"> ({{ row.weekly_window.label }})</span>
                  </template>
                </template>
                <template v-else>
                  <strong>{{ formatUsd(row.period_spend_usd) }}</strong>
                </template>
              </td>
              <td class="mono muted">
                {{ formatTokens(row.input_tokens) }} / {{ formatTokens(row.output_tokens) }}
              </td>
              <td class="mono muted">{{ row.request_count }}</td>
            </tr>
          </tbody>
        </table>
      </div>
    </section>
  </div>
</template>

<style scoped>
.usage-view {
  display: flex;
  flex-direction: column;
  gap: 16px;
}

@media (max-width: 760px) {
  .usage-view {
    gap: 12px;
  }

  .ae-table thead {
    display: none;
  }

  .ae-table,
  .ae-table tbody,
  .ae-table tr,
  .ae-table td {
    display: block;
    width: 100%;
  }

  .ae-table tr {
    padding: 10px 14px;
    border-bottom: 1px solid var(--ae-border-subtle);
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 6px 10px;
  }

  .ae-table td {
    padding: 0;
    border: 0;
    width: auto;
  }

  .ae-table td:first-child {
    flex: 1 1 auto;
  }
}
</style>
