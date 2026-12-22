import assert from 'node:assert/strict';
import test from 'node:test';
import {
  computeProgressRingMetrics,
  nextSimulatedUploadProgress,
  resolveAttachmentsForSend,
  type PastedAttachmentLike,
} from '../src/utils/attachmentUpload.ts';

function makeItem(overrides: Partial<PastedAttachmentLike> = {}): PastedAttachmentLike {
  return {
    id: 'img-1',
    name: 'screenshot.png',
    mimeType: 'image/png',
    sizeBytes: 1024,
    dataUrl: 'data:image/png;base64,AAAA',
    status: 'pending',
    progress: 0,
    ...overrides,
  };
}

test('computeProgressRingMetrics maps 0..100 cleanly and clamps out-of-range values', () => {
  const zero = computeProgressRingMetrics(0, 10);
  assert.equal(zero.clampedPct, 0);
  assert.ok(Math.abs(zero.dashoffset - zero.circumference) < 1e-6);

  const half = computeProgressRingMetrics(50, 10);
  assert.equal(half.clampedPct, 50);
  assert.ok(Math.abs(half.dashoffset - half.circumference / 2) < 1e-6);

  const full = computeProgressRingMetrics(140, 10);
  assert.equal(full.clampedPct, 100);
  assert.ok(Math.abs(full.dashoffset) < 1e-6);
});

test('nextSimulatedUploadProgress advances smoothly and caps at 92 until server ack', () => {
  let pct = 10;
  for (let i = 0; i < 40; i++) {
    const next = nextSimulatedUploadProgress(pct);
    assert.ok(next >= pct);
    assert.ok(next <= 92);
    pct = next;
  }
  assert.equal(pct, 92);
});

test('resolveAttachmentsForSend reuses uploaded path, awaits in-flight upload, and uploads pending/mismatched items', async () => {
  let uploadCalls = 0;

  const alreadyUploaded = makeItem({
    id: 'img-done',
    status: 'uploaded',
    progress: 100,
    uploadedPath: '/peer/uploads/agt-1/done.png',
    uploadedForAgentId: 'agt-1',
  });

  let resolveInFlight!: (res: { path: string }) => void;
  const inFlightPromise = new Promise<{ path: string }>((r) => {
    resolveInFlight = r;
  });
  const inFlight = makeItem({
    id: 'img-inflight',
    status: 'uploading',
    progress: 55,
    uploadedForAgentId: 'agt-1',
    uploadPromise: inFlightPromise,
  });

  const wrongAgent = makeItem({
    id: 'img-other',
    status: 'uploaded',
    progress: 100,
    uploadedPath: '/peer/uploads/agt-other/old.png',
    uploadedForAgentId: 'agt-other',
  });

  const pending = makeItem({
    id: 'img-pending',
    status: 'pending',
    progress: 0,
  });

  const sendPromise = resolveAttachmentsForSend(
    [alreadyUploaded, inFlight, wrongAgent, pending],
    'agt-1',
    async (item, entityId) => {
      uploadCalls += 1;
      return { path: `/peer/uploads/${entityId}/${item.id}.png` };
    }
  );

  // Finish the in-flight screenshot upload after the user already clicked Send
  resolveInFlight({ path: '/peer/uploads/agt-1/inflight.png' });
  const results = await sendPromise;

  assert.equal(uploadCalls, 2, 'only wrongAgent and pending should trigger new uploads');
  assert.deepEqual(
    results.map((r) => r.path),
    [
      '/peer/uploads/agt-1/done.png',
      '/peer/uploads/agt-1/inflight.png',
      '/peer/uploads/agt-1/img-other.png',
      '/peer/uploads/agt-1/img-pending.png',
    ]
  );
});
