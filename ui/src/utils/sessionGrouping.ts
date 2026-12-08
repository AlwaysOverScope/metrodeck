import type { ManagedInfraSpec } from '@/types/protocol';

export interface ConnectedInfraMatchInput {
  serverUrl: string;
  lastConnectedServerUrl?: string;
  lastConnectedInfraId?: string | null;
  localInfraNodeName?: string | null;
  managedInfras: ManagedInfraSpec[];
  infraLiveEndpoints: Record<string, { url: string; online: boolean }>;
  isLocalhost: (url: string) => boolean;
  /** When explicitly `false` and `serverUrl` is localhost, ignore stale remote `lastConnected*` fallbacks. */
  isOffline?: boolean;
}

function normalizeUrl(url?: string | null): string {
  return (url ?? '').trim().replace(/\/+$/, '').toLowerCase();
}

function extractHost(url: string): string {
  if (!url) return '';
  try {
    return new URL(url).hostname.toLowerCase();
  } catch {
    return '';
  }
}

/**
 * Resolves which managed VM / Machine corresponds to the daemon serving native (`infra_id = null`)
 * sessions — working identically online AND offline (when `infraLiveEndpoints` is empty or
 * `settings.serverUrl` hasn't reconnected yet).
 */
export function resolveConnectedRemoteInfra(
  input: ConnectedInfraMatchInput
): ManagedInfraSpec | null {
  const candidates = input.managedInfras.filter((m) => m.id !== 'local-pc');
  if (candidates.length === 0) return null;

  const activeUrl = normalizeUrl(input.serverUrl);
  const isLiveLocalhost =
    input.isOffline === false && Boolean(activeUrl) && input.isLocalhost(activeUrl);

  if (!isLiveLocalhost) {
    const urlCandidates = [
      activeUrl,
      normalizeUrl(input.lastConnectedServerUrl),
    ].filter((u) => Boolean(u) && !input.isLocalhost(u));

    // 1. Exact URL or hostname match against active or last-connected remote daemon URL
    for (const targetUrl of urlCandidates) {
      const targetHost = extractHost(targetUrl);
      const byUrl = candidates.find((m) => {
        const mUrls = [
          m.endpoint,
          ...(m.endpoints ?? []).map((e) => e.url),
          input.infraLiveEndpoints[m.id]?.url ?? '',
        ]
          .map(normalizeUrl)
          .filter(Boolean);
        if (mUrls.includes(targetUrl)) return true;
        if (targetHost) {
          return mUrls.some((u) => extractHost(u) === targetHost);
        }
        return false;
      });
      if (byUrl) return byUrl;
    }

    // 2. Last known connected infra ID persisted in WorkspaceOfflineSnapshot
    if (input.lastConnectedInfraId && input.lastConnectedInfraId !== 'local-pc') {
      const byId = candidates.find((m) => m.id === input.lastConnectedInfraId);
      if (byId) return byId;
    }
  }

  // 3. Match daemon's reported `localInfra.node_name` against managed infras
  const localName = input.localInfraNodeName?.trim().toLowerCase();
  if (localName) {
    const byName = candidates.find((m) => m.name.trim().toLowerCase() === localName);
    if (byName) return byName;
  }

  return null;
}

/**
 * Pure helper to determine which seeded VM folder a native (`infra_id = null`) session should
 * belong to when offline or on a remote daemon, preventing agents from dumping into `"Local"`
 * while leaving their real VM folder empty.
 */
export function resolveFallbackVmFolderId(opts: {
  connectedRemoteInfraId: string | null;
  seededVmFolderIds: string[];
  projectDefaultInfraId?: string | null;
  isOfflineOrRemote: boolean;
  isAndroidMobile: boolean;
}): string | null {
  if (opts.connectedRemoteInfraId && opts.connectedRemoteInfraId !== 'local-pc') {
    return opts.connectedRemoteInfraId;
  }
  // On Android (which never runs local CLI agents) or when offline with a single bound VM
  // or explicit project default VM, keep orphaned native sessions under that VM instead of "Local".
  if (opts.isAndroidMobile || opts.isOfflineOrRemote) {
    if (
      opts.projectDefaultInfraId &&
      opts.projectDefaultInfraId !== 'local-pc' &&
      opts.seededVmFolderIds.includes(opts.projectDefaultInfraId)
    ) {
      return opts.projectDefaultInfraId;
    }
    if (opts.isAndroidMobile && opts.seededVmFolderIds.length === 1) {
      return opts.seededVmFolderIds[0];
    }
  }
  return null;
}
