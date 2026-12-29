/**
 * "Sync all <runtime> sessions" to one signed-in account, across machines.
 *
 * Sessions and signed-in accounts belong to the daemon that runs them, and integration ids are
 * only unique per daemon (every daemon seeds `int_anthropic`). So "Sync all" for an account acts
 * on the sessions of that account's machine, and a peer machine's account is applied by that
 * peer (the daemon forwards when the request names the peer's infra id).
 *
 * Federated sessions carry the peer's infra id in `infra_id`, the same key the daemon uses for
 * `peer_integrations`, so that key is what tells a peer's sessions from this machine's.
 */
import {
  formatKind,
  type AgentRuntime,
  type AgentSessionSpec,
  type ProviderIntegration,
} from '../types/protocol.ts';

/** The machine an account lives on: a peer's infra id, or `null` for this daemon. */
export function accountInfraId(acc: Pick<ProviderIntegration, 'metadata'>): string | null {
  const id = acc.metadata?.infra_id?.trim();
  return id ? id : null;
}

function runtimeMatchesGroup(
  runtime: AgentRuntime,
  groupKey: string,
  defaultRuntimes: readonly AgentRuntime[]
): boolean {
  const rt = formatKind(runtime);
  if (groupKey === 'anthropic') return rt === 'claude';
  if (groupKey === 'gemini') return rt === 'agy';
  if (groupKey === 'openai') return rt === 'codex';
  return defaultRuntimes.some((r) => formatKind(r) === rt);
}

/**
 * Sessions that "Sync all" on an account on `infraId` (null = this machine) would switch.
 * `peerInfraIds` are the machines whose sessions are federated in, so they are not local.
 */
export function sessionsForAccountMachine(
  agents: readonly Pick<AgentSessionSpec, 'runtime' | 'infra_id'>[],
  groupKey: string,
  defaultRuntimes: readonly AgentRuntime[],
  infraId: string | null,
  peerInfraIds: ReadonlySet<string>
): number {
  return agents.filter((a) => {
    if (!runtimeMatchesGroup(a.runtime, groupKey, defaultRuntimes)) return false;
    const on = a.infra_id?.trim() || null;
    if (infraId) return on === infraId;
    return !on || !peerInfraIds.has(on);
  }).length;
}

/**
 * Connected accounts for `groupKey` signed in on peer machines, tagged with the machine so
 * "Sync all" goes to the right daemon. Machines in `skipInfraIds` are left out (their accounts
 * are already listed, e.g. promoted on a client-only device).
 */
export function peerAccountsForGroup(
  peerIntegrationsByInfra: Readonly<Record<string, readonly ProviderIntegration[] | undefined>>,
  groupKey: string,
  infraName: (infraId: string) => string,
  skipInfraIds: ReadonlySet<string> = new Set()
): ProviderIntegration[] {
  const out: ProviderIntegration[] = [];
  for (const [infraId, list] of Object.entries(peerIntegrationsByInfra)) {
    if (skipInfraIds.has(infraId)) continue;
    for (const acc of list ?? []) {
      if (acc.status !== 'connected' || formatKind(acc.provider) !== groupKey) continue;
      out.push({
        ...acc,
        metadata: {
          ...(acc.metadata ?? {}),
          infra_id: infraId,
          infra_name: acc.metadata?.infra_name || infraName(infraId),
        },
      });
    }
  }
  return out;
}
