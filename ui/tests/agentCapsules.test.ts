import assert from 'node:assert/strict';
import test from 'node:test';
import {
  arrayBufferToBase64,
  base64ToUint8Array,
  formatCapsuleBytes,
  poolStateBadge,
  replicationStatusBadge,
  residencyModeLabel,
  securityProfileLabel,
} from '../src/utils/agentCapsules.ts';

test('formatCapsuleBytes formats B, KB, and MB cleanly', () => {
  assert.equal(formatCapsuleBytes(0), '0 B');
  assert.equal(formatCapsuleBytes(512), '512 B');
  assert.equal(formatCapsuleBytes(1536), '1.5 KB');
  assert.equal(formatCapsuleBytes(2 * 1024 * 1024), '2.00 MB');
});

test('securityProfileLabel and residencyModeLabel return clean zero-emoji labels', () => {
  assert.equal(securityProfileLabel('spicy'), 'Spicy (YOLO)');
  assert.equal(securityProfileLabel('guarded'), 'Guarded');
  assert.equal(securityProfileLabel('isolated'), 'Isolated');

  assert.equal(residencyModeLabel('always_warm'), 'Always Warm');
  assert.equal(residencyModeLabel('warm_ttl'), 'Warm TTL + Hibernate');
  assert.equal(residencyModeLabel('on_demand'), 'On-Demand Capsule');
});

test('replicationStatusBadge reflects local, synced, and error states', () => {
  assert.deepEqual(replicationStatusBadge(null), { label: 'Local DB', tone: 'muted' });
  assert.deepEqual(
    replicationStatusBadge({ backend: 'google_drive', status: 'replicated' }),
    { label: 'Synced (google drive)', tone: 'ok' }
  );
  assert.deepEqual(
    replicationStatusBadge({ backend: 'external_http', status: 'error' }),
    { label: 'Sync Error', tone: 'danger' }
  );
});

test('poolStateBadge highlights warm prompt cache status', () => {
  assert.deepEqual(poolStateBadge('warm_idle', true), {
    label: 'Warm (Cache Hot)',
    tone: 'ok',
  });
  assert.deepEqual(poolStateBadge('warm_idle', false), {
    label: 'Warm Idle',
    tone: 'ok',
  });
  assert.deepEqual(poolStateBadge('dormant_capsule', false), {
    label: 'Dormant Capsule',
    tone: 'muted',
  });
  assert.deepEqual(poolStateBadge('busy', true), {
    label: 'Working',
    tone: 'accent',
  });
});

test('arrayBufferToBase64 and base64ToUint8Array roundtrip binary .mdk-agent bytes', () => {
  const sample = new Uint8Array([77, 68, 75, 65, 71, 78, 84, 49, 0, 255, 128, 42]);
  const b64 = arrayBufferToBase64(sample.buffer);
  const decoded = base64ToUint8Array(b64);
  assert.deepEqual(Array.from(decoded), Array.from(sample));
});
