import test from 'node:test';
import assert from 'node:assert/strict';
import {
  collapseUsageSubscriptions,
  filterProjectUsageSubscriptions,
  filterUsedApiSpendSegments,
  filterUsedLimitWindows,
  formatUsageWindowTag,
  isUsageBarActive,
  normalizeUsageAccountLabel,
  reconcileUsageSummary,
  USAGE_RECONCILE_GRACE_MS,
} from '../src/utils/usageLimits.ts';

test('isUsageBarActive hides 0% and sub-0.5% unused bars while keeping >= 1% bars', () => {
  assert.equal(isUsageBarActive(0), false);
  assert.equal(isUsageBarActive(-5), false);
  assert.equal(isUsageBarActive(0.4), false);
  assert.equal(isUsageBarActive(Number.NaN), false);
  assert.equal(isUsageBarActive(0.5), true);
  assert.equal(isUsageBarActive(5), true);
  assert.equal(isUsageBarActive(100), true);
});

test('filterUsedLimitWindows hides 0% windows and preserves order of used windows', () => {
  const windows = [
    { label: '5h', window_minutes: 300, used_pct: 5 },
    { label: '7d', window_minutes: 10080, used_pct: 7 },
    { label: '3p 7d', window_minutes: 10080, used_pct: 0 },
  ];
  assert.deepEqual(
    filterUsedLimitWindows(windows).map((w) => w.label),
    ['5h', '7d']
  );

  const allZero = [
    { label: '5h', window_minutes: 300, used_pct: 0 },
    { label: '7d', window_minutes: 10080, used_pct: 0 },
  ];
  assert.deepEqual(filterUsedLimitWindows(allZero), []);
});

test('filterUsedApiSpendSegments omits $0 segments', () => {
  const segs = [
    { provider_key: 'anthropic', spend_usd: 1.25 },
    { provider_key: 'openai', spend_usd: 0 },
    { provider_key: 'gemini', spend_usd: 0.04 },
  ];
  assert.deepEqual(
    filterUsedApiSpendSegments(segs).map((s) => s.provider_key),
    ['anthropic', 'gemini']
  );
});

test('formatUsageWindowTag strips verbose suffixes and falls back to duration', () => {
  assert.equal(formatUsageWindowTag({ label: '5h Session', window_minutes: 300 }), '5h');
  assert.equal(formatUsageWindowTag({ label: '7d Weekly', window_minutes: 10080 }), '7d');
  assert.equal(formatUsageWindowTag({ label: '3p 7d', window_minutes: 10080 }), '3p 7d');
  assert.equal(formatUsageWindowTag({ label: '', window_minutes: 300 }), '5h');
  assert.equal(formatUsageWindowTag({ label: null, window_minutes: 10080 }), '7d');
});

test('collapseUsageSubscriptions collapses same provider + account across local and remote hosts', () => {
  assert.equal(
    normalizeUsageAccountLabel("alex@example.com (alex@example.com's Organization)"),
    'alex@example.com'
  );
  const subs = [
    {
      integration_id: 'int_claude_local',
      name: 'Claude Code',
      provider: 'anthropic',
      account_label: "alex@example.com (alex@example.com's Organization)",
      plan_label: 'Max 20x',
      windows: [{ label: '5h', window_minutes: 300, used_pct: 0 }],
    },
    {
      integration_id: 'host-homelab::int_claude_hl',
      name: 'Claude Code (homelab)',
      provider: 'anthropic',
      account_label: 'alex@example.com',
      plan_label: 'Max 20x',
      windows: [
        { label: '5h', window_minutes: 300, used_pct: 28 },
        { label: '7d', window_minutes: 10080, used_pct: 12 },
      ],
    },
    {
      integration_id: 'host-homelab::int_agy_hl',
      name: 'Gemini AGY (homelab)',
      provider: 'gemini',
      account_label: 'alex@gmail.com',
      plan_label: 'AI Ultra',
      windows: [{ label: '5h', window_minutes: 300, used_pct: 15 }],
    },
  ];

  const collapsed = collapseUsageSubscriptions(subs);
  assert.equal(collapsed.length, 2);
  // Same Anthropic account collapsed into one row, taking homelab's richer 28% / 12% windows
  assert.equal(collapsed[0].item.name, 'Claude Code');
  assert.equal(collapsed[0].item.windows?.length, 2);
  assert.equal(collapsed[0].item.windows?.[0].used_pct, 28);
  assert.equal(collapsed[0].matchIds.has('int_claude_local'), true);
  assert.equal(collapsed[0].matchIds.has('host-homelab::int_claude_hl'), true);
  assert.equal(collapsed[0].matchIds.has('int_claude_hl'), true);
  // Distinct remote Gemini account preserved
  assert.equal(collapsed[1].item.name, 'Gemini AGY (homelab)');
});

test('filterProjectUsageSubscriptions shows remote host subscriptions via prefixed ID or provider fallback', () => {
  const subs = [
    {
      integration_id: 'host-homelab::int_claude_hl',
      name: 'Claude Code (homelab)',
      provider: 'anthropic',
      account_label: 'alex@example.com',
      windows: [{ label: '5h', window_minutes: 300, used_pct: 22 }],
    },
    {
      integration_id: 'host-homelab::int_agy_hl',
      name: 'Gemini AGY (homelab)',
      provider: 'gemini',
      account_label: 'alex@gmail.com',
      windows: [{ label: '5h', window_minutes: 300, used_pct: 14 }],
    },
  ];

  // Matches remote subscription even when session only carries unprefixed integrationId or runtime provider
  const filtered = filterProjectUsageSubscriptions(subs, {
    projectScoped: true,
    filterIntegrationIds: ['int_claude_hl'],
    filterProviders: ['anthropic', 'gemini'],
  });
  assert.deepEqual(
    filtered.map((s) => s.integration_id),
    ['host-homelab::int_claude_hl', 'host-homelab::int_agy_hl']
  );
});

test('reconcileUsageSummary preserves remote subscriptions and active windows across transient blips', () => {
  const nowMs = Date.parse('2026-12-18T12:00:00Z');
  const futureReset = '2026-12-18T16:00:00Z';
  const prev = {
    generated_at: '2026-12-18T11:59:00Z',
    subscriptions: [
      {
        integration_id: 'host-homelab::int_claude_hl',
        name: 'Claude Code (homelab)',
        provider: 'anthropic',
        account_label: 'alex@example.com',
        plan_label: 'Max 20x',
        windows: [{ label: '5h', window_minutes: 300, used_pct: 28, resets_at: futureReset }],
      },
      {
        integration_id: 'int_agy_local',
        name: 'Gemini AGY',
        provider: 'gemini',
        account_label: 'alex@gmail.com',
        plan_label: 'AI Ultra',
        windows: [{ label: '5h', window_minutes: 300, used_pct: 15, resets_at: futureReset }],
      },
    ],
    api_integrations: [
      {
        integration_id: 'host-homelab::int_openai_api',
        name: 'OpenAI API (homelab)',
        provider: 'openai',
      },
    ],
    api_cost_bar: {
      total_spend_usd: 4.5,
      segments: [{ spend_usd: 4.5 }],
    },
  };

  // Transient poll where homelab timed out and local Gemini temporarily lost windows
  const degraded = {
    generated_at: '2026-12-18T12:00:00Z',
    subscriptions: [
      {
        integration_id: 'int_agy_local',
        name: 'Gemini AGY',
        provider: 'gemini',
        account_label: 'alex@gmail.com',
        plan_label: null,
        windows: [],
      },
    ],
    api_integrations: [],
    api_cost_bar: {
      total_spend_usd: 0,
      segments: [],
    },
  };

  const reconciled = reconcileUsageSummary(prev, degraded, {
    nowMs,
    prevReceivedAtMs: nowMs - 60_000,
    knownInfraIds: new Set(['host-homelab']),
    connectedLocalIntegrationIds: new Set(['int_agy_local']),
  });

  // Both subscriptions kept with their unexpired windows, plus remote API spend retained
  assert.equal(reconciled.subscriptions.length, 2);
  assert.equal(reconciled.subscriptions[0].integration_id, 'int_agy_local');
  assert.equal(reconciled.subscriptions[0].windows?.length, 1);
  assert.equal(reconciled.subscriptions[0].windows?.[0].used_pct, 15);
  assert.equal(reconciled.subscriptions[1].integration_id, 'host-homelab::int_claude_hl');
  assert.equal(reconciled.api_cost_bar.total_spend_usd, 4.5);

  // If the remote machine was deleted, its subscription is NOT retained
  const afterDelete = reconcileUsageSummary(prev, degraded, {
    nowMs,
    prevReceivedAtMs: nowMs - 60_000,
    knownInfraIds: new Set(['other-host']),
    connectedLocalIntegrationIds: new Set(['int_agy_local']),
  });
  assert.equal(afterDelete.subscriptions.length, 1);
  assert.equal(afterDelete.subscriptions[0].integration_id, 'int_agy_local');
  assert.equal(afterDelete.api_cost_bar.total_spend_usd, 0);

  // Beyond grace TTL, degraded response replaces stale snapshot
  const afterGrace = reconcileUsageSummary(prev, degraded, {
    nowMs,
    prevReceivedAtMs: nowMs - USAGE_RECONCILE_GRACE_MS - 1_000,
    knownInfraIds: new Set(['host-homelab']),
    connectedLocalIntegrationIds: new Set(['int_agy_local']),
  });
  assert.equal(afterGrace.subscriptions.length, 1);
  assert.equal(afterGrace.subscriptions[0].windows?.length, 0);
});
