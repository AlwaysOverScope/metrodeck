import test from 'node:test';
import assert from 'node:assert/strict';
import {
  formatCompactDuration,
  formatRelativeAgeShort,
} from '../src/utils/sessionTiming.ts';

test('formatRelativeAgeShort formats seconds, minutes, hours, days, and guards invalid input', () => {
  const now = Date.UTC(2026, 11, 4, 21, 0, 0);
  assert.equal(formatRelativeAgeShort(now, now), 'just now');
  assert.equal(formatRelativeAgeShort(now - 30_000, now), 'just now');
  assert.equal(formatRelativeAgeShort(now + 5_000, now), 'just now');
  assert.equal(formatRelativeAgeShort(now - 45_000, now), '0m ago');
  assert.equal(formatRelativeAgeShort(now - 4 * 60_000, now), '4m ago');
  assert.equal(formatRelativeAgeShort(now - 3 * 3600_000, now), '3h ago');
  assert.equal(formatRelativeAgeShort(now - 2 * 86_400_000, now), '2d ago');
  assert.equal(formatRelativeAgeShort(now - 10 * 86_400_000, now), 'Nov 24');
  assert.equal(formatRelativeAgeShort(Number.NaN, now), '');
});

test('formatCompactDuration formats sub-10s, seconds, minutes, hours, and rejects non-positive', () => {
  assert.equal(formatCompactDuration(0), '');
  assert.equal(formatCompactDuration(-5), '');
  assert.equal(formatCompactDuration(Number.NaN), '');
  assert.equal(formatCompactDuration(2.34), '2.3s');
  assert.equal(formatCompactDuration(12.4), '12s');
  assert.equal(formatCompactDuration(60), '1m');
  assert.equal(formatCompactDuration(134), '2m 14s');
  assert.equal(formatCompactDuration(3600), '1h');
  assert.equal(formatCompactDuration(4080), '1h 8m');
});
