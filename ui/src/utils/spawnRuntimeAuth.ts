import {
  formatKind,
  type HostEnvironmentCapabilities,
  type ProviderIntegration,
  type SessionExecutionTarget,
} from '../types/protocol.ts';

export type SpawnRuntimeId = 'agy' | 'claude' | 'codex' | 'custom';

export type SpawnRuntimeReason =
  | 'ready'
  | 'not_signed_in'
  | 'not_installed'
  | 'wsl_only'
  | 'host_offline'
  | 'unknown';

export interface SpawnRuntimeAvailability {
  runtime: SpawnRuntimeId;
  enabled: boolean;
  reason: SpawnRuntimeReason;
  statusLabel: string | null;
  accountLabel: string | null;
  canSignIn: boolean;
  switchToWslHint: boolean;
  providerKey: 'anthropic' | 'gemini' | 'openai' | null;
}

export interface EvaluateSpawnRuntimeInput {
  runtime: SpawnRuntimeId;
  targetKind: 'local' | 'infra' | 'host';
  targetId: string;
  targetLabel: string;
  targetOffline: boolean;
  executionTarget: SessionExecutionTarget;
  localIntegrations: readonly ProviderIntegration[];
  peerIntegrationsByInfra: Record<string, readonly ProviderIntegration[] | undefined>;
  hostEnv?: HostEnvironmentCapabilities | null;
}

function providerKeyForRuntime(rt: SpawnRuntimeId): 'anthropic' | 'gemini' | 'openai' | null {
  if (rt === 'claude') return 'anthropic';
  if (rt === 'agy') return 'gemini';
  if (rt === 'codex') return 'openai';
  return null;
}

function findConnectedIntegration(
  list: readonly ProviderIntegration[],
  rt: SpawnRuntimeId
): ProviderIntegration | null {
  if (rt === 'custom') return null;
  const providerKey = providerKeyForRuntime(rt);
  if (!providerKey) return null;
  return (
    list.find((i) => {
      if (i.status !== 'connected') return false;
      const p = formatKind(i.provider);
      return p === providerKey || (i.supported_runtimes ?? []).includes(rt);
    }) ?? null
  );
}

/**
 * Evaluate whether an AI agent runtime (`claude`, `agy`, `codex`, `custom`) is enabled
 * for the currently selected New Session machine (`Local PC · Windows`, `Local PC · WSL`,
 * or a remote peer like `homelab`), and if disabled, what action (Sign in / Switch to WSL)
 * should be offered right inside the modal.
 */
export function evaluateSpawnRuntimeAvailability(
  input: EvaluateSpawnRuntimeInput
): SpawnRuntimeAvailability {
  const { runtime } = input;
  const providerKey = providerKeyForRuntime(runtime);

  if (runtime === 'custom') {
    if (input.targetOffline) {
      return {
        runtime,
        enabled: false,
        reason: 'host_offline',
        statusLabel: 'Host offline',
        accountLabel: null,
        canSignIn: false,
        switchToWslHint: false,
        providerKey: null,
      };
    }
    return {
      runtime,
      enabled: true,
      reason: 'ready',
      statusLabel: null,
      accountLabel: null,
      canSignIn: false,
      switchToWslHint: false,
      providerKey: null,
    };
  }

  if (input.targetOffline) {
    return {
      runtime,
      enabled: false,
      reason: 'host_offline',
      statusLabel: 'Offline',
      accountLabel: null,
      canSignIn: false,
      switchToWslHint: false,
      providerKey,
    };
  }

  // 1. Local PC (Windows / WSL / macOS / Linux)
  if (input.targetKind === 'local') {
    const env = input.hostEnv;
    const daemonOs = (env?.daemon_os || '').toLowerCase();
    const effectiveWindows =
      (daemonOs === 'windows' && input.executionTarget !== 'wsl') ||
      (daemonOs === 'wsl' && input.executionTarget === 'windows');
    const effectiveWsl =
      (daemonOs === 'windows' && input.executionTarget === 'wsl') ||
      (daemonOs === 'wsl' && input.executionTarget !== 'windows');

    const hasWinProbe = Boolean(env?.windows_clis && Object.keys(env.windows_clis).length > 0);
    const hasWslProbe = Boolean(env?.wsl_clis && Object.keys(env.wsl_clis).length > 0);
    const installedOnWin = hasWinProbe ? Boolean(env?.windows_clis?.[runtime]) : true;
    const installedOnWsl = hasWslProbe ? Boolean(env?.wsl_clis?.[runtime]) : true;

    if (effectiveWindows && hasWinProbe && !installedOnWin) {
      if (env?.wsl_available && hasWslProbe && installedOnWsl) {
        const wslAuthed = Boolean(env?.wsl_cli_auth?.[runtime]);
        return {
          runtime,
          enabled: false,
          reason: 'wsl_only',
          statusLabel: wslAuthed ? 'WSL ready' : 'WSL only',
          accountLabel: null,
          canSignIn: false,
          switchToWslHint: true,
          providerKey,
        };
      }
      return {
        runtime,
        enabled: false,
        reason: 'not_installed',
        statusLabel: 'Not installed',
        accountLabel: null,
        canSignIn: false,
        switchToWslHint: false,
        providerKey,
      };
    }

    if (effectiveWsl && hasWslProbe && !installedOnWsl) {
      return {
        runtime,
        enabled: false,
        reason: 'not_installed',
        statusLabel: 'Not in WSL',
        accountLabel: null,
        canSignIn: false,
        switchToWslHint: false,
        providerKey,
      };
    }

    const connected = findConnectedIntegration(input.localIntegrations, runtime);
    if (connected) {
      return {
        runtime,
        enabled: true,
        reason: 'ready',
        statusLabel: null,
        accountLabel: connected.account_label || null,
        canSignIn: false,
        switchToWslHint: false,
        providerKey,
      };
    }

    const hostCliSignedIn = effectiveWindows
      ? Boolean(
          env?.windows_cli_auth?.[runtime] ??
            (daemonOs === 'windows' ? env?.local_cli_auth?.[runtime] : false)
        )
      : effectiveWsl
        ? Boolean(
            env?.wsl_cli_auth?.[runtime] ??
              (daemonOs === 'wsl' ? env?.local_cli_auth?.[runtime] : false)
          )
        : Boolean(env?.local_cli_auth?.[runtime]);
    if (hostCliSignedIn) {
      return {
        runtime,
        enabled: true,
        reason: 'ready',
        statusLabel: null,
        accountLabel: effectiveWsl
          ? 'WSL login'
          : effectiveWindows
            ? 'Windows login'
            : 'Host login',
        canSignIn: false,
        switchToWslHint: false,
        providerKey,
      };
    }

    return {
      runtime,
      enabled: false,
      reason: 'not_signed_in',
      statusLabel: 'Sign in required',
      accountLabel: null,
      canSignIn: true,
      switchToWslHint: false,
      providerKey,
    };
  }

  // 2. Remote peer daemon (`homelab`, `Alexanders-MBP`, etc.)
  if (input.targetKind === 'infra') {
    const peerList = input.peerIntegrationsByInfra[input.targetId];
    if (!peerList) {
      // Peer integrations haven't loaded yet — don't falsely block spawning.
      return {
        runtime,
        enabled: true,
        reason: 'unknown',
        statusLabel: null,
        accountLabel: null,
        canSignIn: false,
        switchToWslHint: false,
        providerKey,
      };
    }
    const connected = findConnectedIntegration(peerList, runtime);
    if (connected) {
      return {
        runtime,
        enabled: true,
        reason: 'ready',
        statusLabel: null,
        accountLabel: connected.account_label || null,
        canSignIn: false,
        switchToWslHint: false,
        providerKey,
      };
    }
    return {
      runtime,
      enabled: false,
      reason: 'not_signed_in',
      statusLabel: 'Not signed in',
      accountLabel: null,
      canSignIn: true,
      switchToWslHint: false,
      providerKey,
    };
  }

  // Legacy lock-ai / SSH host
  return {
    runtime,
    enabled: true,
    reason: 'unknown',
    statusLabel: null,
    accountLabel: null,
    canSignIn: false,
    switchToWslHint: false,
    providerKey,
  };
}

export function pickPreferredEnabledRuntime(
  current: SpawnRuntimeId,
  availability: Record<SpawnRuntimeId, SpawnRuntimeAvailability>
): SpawnRuntimeId {
  if (availability[current]?.enabled) return current;
  for (const candidate of ['claude', 'agy', 'codex', 'custom'] as const) {
    if (availability[candidate]?.enabled) return candidate;
  }
  return current;
}
