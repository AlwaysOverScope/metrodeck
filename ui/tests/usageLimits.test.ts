import test from 'node:test';
import assert from 'node:assert/strict';
import {
  filterUsedApiSpendSegments,
  filterUsedLimitWindows,
  formatUsageWindowTag,
  isUsageBarActive,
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
