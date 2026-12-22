export type AttachmentUploadStatus = 'pending' | 'uploading' | 'uploaded' | 'error';

export interface AttachmentUploadResult {
  path: string;
  url?: string;
}

export interface PastedAttachmentLike {
  id: string;
  name: string;
  mimeType: string;
  sizeBytes: number;
  dataUrl: string;
  status: AttachmentUploadStatus;
  progress: number;
  uploadedPath?: string | null;
  uploadedUrl?: string | null;
  uploadedForAgentId?: string | null;
  uploadError?: string | null;
  uploadPromise?: Promise<AttachmentUploadResult> | null;
}

/**
 * Compute SVG stroke-dasharray / stroke-dashoffset values for a circular upload progress ring.
 */
export function computeProgressRingMetrics(
  progressPct: number,
  radius = 12
): { circumference: number; dashoffset: number; clampedPct: number } {
  const clampedPct = Math.max(0, Math.min(100, Number.isFinite(progressPct) ? progressPct : 0));
  const circumference = 2 * Math.PI * radius;
  const dashoffset = circumference * (1 - clampedPct / 100);
  return { circumference, dashoffset, clampedPct };
}

/**
 * Smooth asymptotic progress stepper used while an attachment upload (potentially crossing
 * local daemon -> federated peer) is in flight. Advances rapidly at first, then eases toward
 * 92% until the server confirms completion (100%).
 */
export function nextSimulatedUploadProgress(currentPct: number): number {
  const cur = Math.max(0, Math.min(92, Number.isFinite(currentPct) ? currentPct : 0));
  if (cur < 35) return Math.min(92, cur + 14);
  if (cur < 65) return Math.min(92, cur + 8);
  if (cur < 82) return Math.min(92, cur + 4);
  return Math.min(92, cur + 1.5);
}

/**
 * Resolve all pasted attachments for sending to `targetEntityId`:
 * - Already uploaded for `targetEntityId` -> returns `uploadedPath` immediately (0ms, no re-upload).
 * - Currently uploading for `targetEntityId` -> awaits the in-flight `uploadPromise` (no duplicate upload).
 * - Pending, failed, or uploaded for a different agent -> starts a fresh upload via `uploadFn`.
 */
export async function resolveAttachmentsForSend<T extends PastedAttachmentLike>(
  items: ReadonlyArray<T>,
  targetEntityId: string,
  uploadFn: (item: T, entityId: string) => Promise<AttachmentUploadResult>
): Promise<AttachmentUploadResult[]> {
  return Promise.all(
    items.map(async (item) => {
      if (
        item.status === 'uploaded' &&
        item.uploadedPath &&
        item.uploadedForAgentId === targetEntityId
      ) {
        return {
          path: item.uploadedPath,
          url: item.uploadedUrl ?? undefined,
        };
      }
      if (
        item.status === 'uploading' &&
        item.uploadPromise &&
        item.uploadedForAgentId === targetEntityId
      ) {
        return await item.uploadPromise;
      }
      return await uploadFn(item, targetEntityId);
    })
  );
}
