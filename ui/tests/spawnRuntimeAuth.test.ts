import assert from 'node:assert/strict';
import { describe, it } from 'node:test';
import {
  evaluateSpawnRuntimeAvailability,
  pickPreferredEnabledRuntime,
} from '../src/utils/spawnRuntimeAuth.ts';
import type { HostEnvironmentCapabilities, ProviderIntegration } from '../src/types/protocol.ts';

function makeIntegration(
  provider: 'anthropic' | 'gemini' | 'openai',
  status: 'connected' | 'disconnected' | 'expired',
  account_label?: string
): ProviderIntegration {
  const runtime = provider === 'anthropic' ? 'claude' : provider === 'gemini' ? 'agy' : 'codex';
  return {
    id: `int_${provider}`,
    name: provider,
    provider,
    auth_method: 'cli_oauth',
    status,
    is_default: true,
    account_label: account_label ?? null,
    isolate_from_host_user: true,
    supported_runtimes: [runtime],
    metadata: {},
    created_at: '2026-12-17T00:00:00Z',
    updated_at: '2026-12-17T00:00:00Z',
  };
}

const winWithWslEnv: HostEnvironmentCapabilities = {
  daemon_os: 'windows',
  windows_interop_available: true,
  windows_clis: { claude: 'C:\\Users\\sorre\\.local\\bin\\claude.exe', agy: null, codex: null },
  wsl_clis: { claude: '/home/devuser/.local/bin/claude', agy: '/home/devuser/.local/bin/agy', codex: null },
  wsl_available: true,
  wsl_distros: ['Ubuntu'],
  supported_targets: ['native', 'wsl', 'windows'],
};

describe('spawnRuntimeAuth per-machine availability', () => {
  it('enables Claude on Windows when signed in, marks AGY as WSL-only with switch hint, and disables Codex as not installed', () => {
    const localIntegrations = [
      makeIntegration('anthropic', 'connected', 'alex@example.com'),
      makeIntegration('gemini', 'disconnected'),
      makeIntegration('openai', 'disconnected'),
    ];

    const claudeWin = evaluateSpawnRuntimeAvailability({
      runtime: 'claude',
      targetKind: 'local',
      targetId: 'local-pc',
      targetLabel: 'Local PC',
      targetOffline: false,
      executionTarget: 'native',
      localIntegrations,
      peerIntegrationsByInfra: {},
      hostEnv: winWithWslEnv,
    });
    assert.equal(claudeWin.enabled, true);
    assert.equal(claudeWin.reason, 'ready');
    assert.equal(claudeWin.accountLabel, 'alex@example.com');

    const agyWin = evaluateSpawnRuntimeAvailability({
      runtime: 'agy',
      targetKind: 'local',
      targetId: 'local-pc',
      targetLabel: 'Local PC',
      targetOffline: false,
      executionTarget: 'native',
      localIntegrations,
      peerIntegrationsByInfra: {},
      hostEnv: winWithWslEnv,
    });
    assert.equal(agyWin.enabled, false);
    assert.equal(agyWin.reason, 'wsl_only');
    assert.equal(agyWin.switchToWslHint, true);

    const agyWsl = evaluateSpawnRuntimeAvailability({
      runtime: 'agy',
      targetKind: 'local',
      targetId: 'local-pc',
      targetLabel: 'Local PC',
      targetOffline: false,
      executionTarget: 'wsl',
      localIntegrations,
      peerIntegrationsByInfra: {},
      hostEnv: winWithWslEnv,
    });
    assert.equal(agyWsl.enabled, false);
    assert.equal(agyWsl.reason, 'not_signed_in');
    assert.equal(agyWsl.canSignIn, true);
  });

  it('uses peerIntegrationsByInfra for homelab so signed-in homelab agents are enabled even when Windows is signed out', () => {
    const localDisconnected = [
      makeIntegration('anthropic', 'disconnected'),
      makeIntegration('gemini', 'disconnected'),
      makeIntegration('openai', 'disconnected'),
    ];
    const peerIntegrationsByInfra = {
      'infra-homelab': [
        makeIntegration('anthropic', 'connected', 'homelab-claude'),
        makeIntegration('gemini', 'connected', 'homelab-agy'),
        makeIntegration('openai', 'disconnected'),
      ],
    };

    const homelabClaude = evaluateSpawnRuntimeAvailability({
      runtime: 'claude',
      targetKind: 'infra',
      targetId: 'infra-homelab',
      targetLabel: 'homelab',
      targetOffline: false,
      executionTarget: 'native',
      localIntegrations: localDisconnected,
      peerIntegrationsByInfra,
      hostEnv: winWithWslEnv,
    });
    assert.equal(homelabClaude.enabled, true);
    assert.equal(homelabClaude.accountLabel, 'homelab-claude');

    const homelabAgy = evaluateSpawnRuntimeAvailability({
      runtime: 'agy',
      targetKind: 'infra',
      targetId: 'infra-homelab',
      targetLabel: 'homelab',
      targetOffline: false,
      executionTarget: 'native',
      localIntegrations: localDisconnected,
      peerIntegrationsByInfra,
      hostEnv: winWithWslEnv,
    });
    assert.equal(homelabAgy.enabled, true);

    const homelabCodex = evaluateSpawnRuntimeAvailability({
      runtime: 'codex',
      targetKind: 'infra',
      targetId: 'infra-homelab',
      targetLabel: 'homelab',
      targetOffline: false,
      executionTarget: 'native',
      localIntegrations: localDisconnected,
      peerIntegrationsByInfra,
      hostEnv: winWithWslEnv,
    });
    assert.equal(homelabCodex.enabled, false);
    assert.equal(homelabCodex.reason, 'not_signed_in');
    assert.equal(homelabCodex.canSignIn, true);

    const picked = pickPreferredEnabledRuntime('codex', {
      claude: homelabClaude,
      agy: homelabAgy,
      codex: homelabCodex,
      custom: evaluateSpawnRuntimeAvailability({
        runtime: 'custom',
        targetKind: 'infra',
        targetId: 'infra-homelab',
        targetLabel: 'homelab',
        targetOffline: false,
        executionTarget: 'native',
        localIntegrations: localDisconnected,
        peerIntegrationsByInfra,
        hostEnv: winWithWslEnv,
      }),
    });
    assert.equal(picked, 'claude');
  });

  it('enables Claude on Windows and Claude + AGY in WSL when native host CLI logins are detected', () => {
    const localDisconnected = [
      makeIntegration('anthropic', 'disconnected'),
      makeIntegration('gemini', 'disconnected'),
      makeIntegration('openai', 'disconnected'),
    ];
    const hostAuthedEnv: HostEnvironmentCapabilities = {
      ...winWithWslEnv,
      windows_cli_auth: { claude: true, agy: false, codex: false },
      wsl_cli_auth: { claude: true, agy: true, codex: false },
      local_cli_auth: { claude: true, agy: false, codex: false },
    };

    const winClaude = evaluateSpawnRuntimeAvailability({
      runtime: 'claude',
      targetKind: 'local',
      targetId: 'local-pc',
      targetLabel: 'Local PC',
      targetOffline: false,
      executionTarget: 'native',
      localIntegrations: localDisconnected,
      peerIntegrationsByInfra: {},
      hostEnv: hostAuthedEnv,
    });
    assert.equal(winClaude.enabled, true);
    assert.equal(winClaude.reason, 'ready');
    assert.equal(winClaude.accountLabel, 'Windows login');

    const winAgy = evaluateSpawnRuntimeAvailability({
      runtime: 'agy',
      targetKind: 'local',
      targetId: 'local-pc',
      targetLabel: 'Local PC',
      targetOffline: false,
      executionTarget: 'native',
      localIntegrations: localDisconnected,
      peerIntegrationsByInfra: {},
      hostEnv: hostAuthedEnv,
    });
    assert.equal(winAgy.enabled, false);
    assert.equal(winAgy.reason, 'wsl_only');
    assert.equal(winAgy.statusLabel, 'WSL ready');
    assert.equal(winAgy.switchToWslHint, true);

    const wslClaude = evaluateSpawnRuntimeAvailability({
      runtime: 'claude',
      targetKind: 'local',
      targetId: 'local-pc',
      targetLabel: 'Local PC',
      targetOffline: false,
      executionTarget: 'wsl',
      localIntegrations: localDisconnected,
      peerIntegrationsByInfra: {},
      hostEnv: hostAuthedEnv,
    });
    assert.equal(wslClaude.enabled, true);
    assert.equal(wslClaude.accountLabel, 'WSL login');

    const wslAgy = evaluateSpawnRuntimeAvailability({
      runtime: 'agy',
      targetKind: 'local',
      targetId: 'local-pc',
      targetLabel: 'Local PC',
      targetOffline: false,
      executionTarget: 'wsl',
      localIntegrations: localDisconnected,
      peerIntegrationsByInfra: {},
      hostEnv: hostAuthedEnv,
    });
    assert.equal(wslAgy.enabled, true);
    assert.equal(wslAgy.accountLabel, 'WSL login');
  });
});
