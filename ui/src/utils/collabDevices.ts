import type { CollabActor } from '@/types/protocol';
import type { CollabConnectionState } from '@/services/collabClient';

export interface CollabDeviceEntry {
  actor: CollabActor;
  isSelf: boolean;
  isSameAccount: boolean;
  deviceLabel: string;
  platformKind: 'desktop' | 'web' | 'android';
  platformLabel: string;
  accountHint: string | null;
}

export interface CollabDeviceSummary {
  devices: CollabDeviceEntry[];
  totalCount: number;
  otherCount: number;
}

export function normalizePlatformKind(raw: string | null | undefined): 'desktop' | 'web' | 'android' {
  const p = (raw ?? '').trim().toLowerCase();
  if (p === 'android') return 'android';
  if (p === 'web') return 'web';
  return 'desktop';
}

export function formatPlatformLabel(raw: string | null | undefined): string {
  const kind = normalizePlatformKind(raw);
  if (kind === 'android') return 'Android';
  if (kind === 'web') return 'Browser';
  return 'Desktop';
}

/**
 * Derive a clear, human-readable label for the *local* client device.
 * Only uses the daemon's Tailscale hostname when talking to a localhost daemon
 * so remote clients connected to Homelab (e.g. Mac + Windows PC) don't both report
 * the Homelab server's hostname.
 */
export function detectClientDeviceName(opts: {
  isLocalDaemon: boolean;
  tailscaleDnsName?: string | null;
  androidManufacturer?: string | null;
  androidModel?: string | null;
  userAgent?: string | null;
  isAndroid: boolean;
  isTauri: boolean;
}): string {
  if (opts.isAndroid) {
    const mfr = (opts.androidManufacturer ?? '').trim();
    const model = (opts.androidModel ?? '').trim();
    if (model) {
      if (mfr && !model.toLowerCase().startsWith(mfr.toLowerCase())) {
        return `${mfr} ${model}`;
      }
      return model;
    }
    return 'Android';
  }
  if (opts.isLocalDaemon) {
    const tsHost = (opts.tailscaleDnsName ?? '').split('.')[0]?.trim();
    if (tsHost) return tsHost;
  }
  const ua = opts.userAgent ?? '';
  if (/Macintosh|Mac OS/i.test(ua)) return 'Mac';
  if (/Windows/i.test(ua)) return 'Windows PC';
  if (/Linux/i.test(ua)) return 'Linux PC';
  return opts.isTauri ? 'Desktop' : 'Browser';
}

export function formatCollabHubHost(rawUrl: string | null | undefined): string | null {
  const trimmed = (rawUrl ?? '').trim();
  if (!trimmed) return null;
  try {
    const u = new URL(trimmed);
    return u.host || null;
  } catch {
    return null;
  }
}

export function buildCollabDeviceList(opts: {
  peers: CollabActor[];
  selfActor: CollabActor | null;
  selfClientId: string;
  connectionState: CollabConnectionState;
  connectedPeers: number;
}): CollabDeviceSummary {
  if (opts.connectionState !== 'connected') {
    return { devices: [], totalCount: 0, otherCount: 0 };
  }

  const byClientId = new Map<string, CollabActor>();
  for (const peer of opts.peers) {
    if (!peer || !peer.client_id) continue;
    byClientId.set(peer.client_id, peer);
  }
  if (byClientId.size === 0 && opts.selfActor?.client_id) {
    byClientId.set(opts.selfActor.client_id, opts.selfActor);
  }

  const selfClientIds = new Set<string>();
  if (opts.selfActor?.client_id) selfClientIds.add(opts.selfActor.client_id);
  if (opts.selfClientId.trim()) selfClientIds.add(opts.selfClientId.trim());

  const selfUserId = opts.selfActor?.user_id?.trim() || null;
  const selfEmail = opts.selfActor?.email?.trim().toLowerCase() || null;

  const entries: CollabDeviceEntry[] = Array.from(byClientId.values()).map((actor) => {
    const isSelf = selfClientIds.has(actor.client_id);
    const peerEmail = actor.email?.trim().toLowerCase() || null;
    const isSameAccount =
      isSelf ||
      Boolean(selfUserId && actor.user_id === selfUserId) ||
      Boolean(selfEmail && peerEmail && selfEmail === peerEmail);
    const platformKind = normalizePlatformKind(actor.platform);
    const deviceLabel = (actor.device_name || '').trim() || formatPlatformLabel(actor.platform);
    const accountHint =
      (actor.email || '').trim() || (actor.display_name || '').trim() || null;

    return {
      actor,
      isSelf,
      isSameAccount,
      deviceLabel,
      platformKind,
      platformLabel: formatPlatformLabel(actor.platform),
      accountHint,
    };
  });

  entries.sort((a, b) => {
    if (a.isSelf !== b.isSelf) return a.isSelf ? -1 : 1;
    if (a.isSameAccount !== b.isSameAccount) return a.isSameAccount ? -1 : 1;
    const labelCmp = a.deviceLabel.localeCompare(b.deviceLabel, undefined, { sensitivity: 'base' });
    if (labelCmp !== 0) return labelCmp;
    return a.actor.client_id.localeCompare(b.actor.client_id);
  });

  const totalCount = Math.max(entries.length, Math.max(0, Math.floor(opts.connectedPeers)), 1);
  const hasSelf = entries.some((e) => e.isSelf);
  const otherCount = Math.max(0, totalCount - (hasSelf ? 1 : 0));

  return {
    devices: entries,
    totalCount,
    otherCount,
  };
}
