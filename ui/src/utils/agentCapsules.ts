import type {
  AgentSecurityProfile,
  CapsuleReplicationState,
  SubagentPoolState,
  SubagentResidencyMode,
} from '@/types/protocol';

export function formatCapsuleBytes(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes <= 0) return '0 B';
  if (bytes < 1024) return `${Math.round(bytes)} B`;
  const kb = bytes / 1024;
  if (kb < 1024) return `${kb.toFixed(1)} KB`;
  const mb = kb / 1024;
  return `${mb.toFixed(2)} MB`;
}

export function securityProfileLabel(profile: AgentSecurityProfile): string {
  switch (profile) {
    case 'spicy':
      return 'Spicy (YOLO)';
    case 'isolated':
      return 'Isolated';
    case 'guarded':
    default:
      return 'Guarded';
  }
}

export function replicationStatusBadge(rep?: CapsuleReplicationState | null): {
  label: string;
  tone: 'ok' | 'muted' | 'warn' | 'danger';
} {
  if (!rep || !rep.status || rep.status === 'local_only') {
    return { label: 'Local DB', tone: 'muted' };
  }
  if (rep.status === 'replicated') {
    const backend = rep.backend ? rep.backend.replace(/_/g, ' ') : 'remote';
    return { label: `Synced (${backend})`, tone: 'ok' };
  }
  if (rep.status === 'pending') {
    return { label: 'Syncing', tone: 'warn' };
  }
  return { label: 'Sync Error', tone: 'danger' };
}

export function poolStateBadge(
  state: SubagentPoolState,
  warmCacheLikely: boolean
): {
  label: string;
  tone: 'ok' | 'accent' | 'muted' | 'warn';
} {
  switch (state) {
    case 'busy':
      return { label: 'Working', tone: 'accent' };
    case 'warm_idle':
      return {
        label: warmCacheLikely ? 'Warm (Cache Hot)' : 'Warm Idle',
        tone: 'ok',
      };
    case 'recovering':
      return { label: 'Recovering', tone: 'warn' };
    case 'dormant_capsule':
    default:
      return { label: 'Dormant Capsule', tone: 'muted' };
  }
}

export function residencyModeLabel(mode: SubagentResidencyMode): string {
  switch (mode) {
    case 'always_warm':
      return 'Always Warm';
    case 'on_demand':
      return 'On-Demand Capsule';
    case 'warm_ttl':
    default:
      return 'Warm TTL + Hibernate';
  }
}

export function arrayBufferToBase64(buf: ArrayBuffer): string {
  const bytes = new Uint8Array(buf);
  let binary = '';
  const chunkSize = 0x8000;
  for (let i = 0; i < bytes.length; i += chunkSize) {
    const chunk = bytes.subarray(i, i + chunkSize);
    binary += String.fromCharCode(...chunk);
  }
  return btoa(binary);
}

export function base64ToUint8Array(b64: string): Uint8Array {
  const binary = atob(b64);
  const out = new Uint8Array(binary.length);
  for (let i = 0; i < binary.length; i++) {
    out[i] = binary.charCodeAt(i);
  }
  return out;
}
