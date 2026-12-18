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
