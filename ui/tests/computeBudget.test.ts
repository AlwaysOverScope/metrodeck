import { test } from 'node:test';
import assert from 'node:assert/strict';
import {
  describeBudgetUsage,
  gibFieldToMib,
  mibToGibField,
  parseOptionalLimit,
} from '../src/utils/computeBudget.ts';

test('a blank or invalid limit field means no limit', () => {
  assert.equal(parseOptionalLimit(''), null);
  assert.equal(parseOptionalLimit('  '), null);
  assert.equal(parseOptionalLimit(null), null);
  assert.equal(parseOptionalLimit('-4'), null);
  assert.equal(parseOptionalLimit('abc'), null);
  assert.equal(parseOptionalLimit('60'), 60);
  assert.equal(parseOptionalLimit(75), 75);
});

test('gigabyte fields round-trip through the daemon’s MiB', () => {
  assert.equal(gibFieldToMib('24'), 24576);
  assert.equal(gibFieldToMib('1.5'), 1536);
  assert.equal(gibFieldToMib(''), null);
  assert.equal(mibToGibField(24576), '24');
  assert.equal(mibToGibField(1536), '1.5');
  assert.equal(mibToGibField(null), '');
});

test('the usage line names only what is limited', () => {
  assert.equal(describeBudgetUsage({ cpus: null, memory_mb: null, disk_mb: null }, null), '');
  assert.equal(
    describeBudgetUsage(
      { cpus: 9, memory_mb: 24576, disk_mb: null },
      { jobs: 2, cpus: 6, memory_mb: 12288, disk_mb: 4096 }
    ),
    '2 builds running · 6 of 9 cores · 12 of 24 GiB memory'
  );
  assert.equal(
    describeBudgetUsage({ cpus: 4.5, memory_mb: null, disk_mb: 102400 }, null),
    'No builds running · 0 of 4.5 cores · 0 of 100 GiB disk'
  );
});
