import test from 'node:test';
import assert from 'node:assert/strict';
import {
  buildMigratedRemoteInfraPayload,
  canCoreHostLocalSessions,
  DESKTOP_LOCAL_CORE_URL,
  isLoopbackUrl,
  planLocalCoreInfraRegistrations,
  resolveManagedCoreBinding,
  shouldAutoManageCoreDaemon,
} from '../src/utils/localCorePolicy.ts';

test('Desktop Tauri binds to its own local core and migrates prior remote homelab URL', () => {
  const res = resolveManagedCoreBinding({
    isTauri: true,
    isAndroid: false,
    currentServerUrl: 'http://100.88.12.4:8420/',
  });

  assert.equal(res.mode, 'desktop_local_core');
  assert.equal(res.serverUrl, DESKTOP_LOCAL_CORE_URL);
  assert.equal(res.migratedRemoteUrl, 'http://100.88.12.4:8420');
  assert.equal(res.clientOnly, false);
  assert.equal(res.canHostLocalSessions, true);
});

test('Desktop Tauri preserves explicit developer remote override when enabled', () => {
  const res = resolveManagedCoreBinding({
    isTauri: true,
    isAndroid: false,
    currentServerUrl: 'http://homelab.ts.net:8420',
    allowRemoteOverride: true,
  });

  assert.equal(res.serverUrl, 'http://homelab.ts.net:8420');
  assert.equal(res.migratedRemoteUrl, null);
});

test('Desktop Tauri preserves localhost branch sandbox port', () => {
  const res = resolveManagedCoreBinding({
    isTauri: true,
    isAndroid: false,
    currentServerUrl: 'http://127.0.0.1:8499',
  });

  assert.equal(res.serverUrl, 'http://127.0.0.1:8499');
  assert.equal(res.migratedRemoteUrl, null);
});

test('Android Tauri binds to embedded client-only core and migrates prior remote URL', () => {
  const res = resolveManagedCoreBinding({
    isTauri: true,
    isAndroid: true,
    currentServerUrl: 'http://homelab.tail1234.ts.net:8420',
    embeddedCoreUrl: 'http://127.0.0.1:41982',
  });

  assert.equal(res.mode, 'mobile_embedded_core');
  assert.equal(res.serverUrl, 'http://127.0.0.1:41982');
  assert.equal(res.migratedRemoteUrl, 'http://homelab.tail1234.ts.net:8420');
  assert.equal(res.clientOnly, true);
  assert.equal(res.canHostLocalSessions, false);
});

test('Plain Web browser keeps configured daemon URL (Playwright E2E safe)', () => {
  const res = resolveManagedCoreBinding({
    isTauri: false,
    isAndroid: false,
    currentServerUrl: 'http://127.0.0.1:18420',
  });

  assert.equal(res.mode, 'web_remote_core');
  assert.equal(res.serverUrl, 'http://127.0.0.1:18420');
  assert.equal(res.migratedRemoteUrl, null);
  assert.equal(res.canHostLocalSessions, true);
});

test('Client-only cores and Android devices refuse local session hosting', () => {
  assert.equal(
    canCoreHostLocalSessions({
      daemonClientOnly: true,
      canHostLocalSessions: false,
      isAndroid: false,
    }),
    false
  );
  assert.equal(
    canCoreHostLocalSessions({
      daemonClientOnly: false,
      canHostLocalSessions: true,
      isAndroid: true,
    }),
    false
  );
  assert.equal(
    canCoreHostLocalSessions({
      daemonClientOnly: false,
      canHostLocalSessions: true,
      isAndroid: false,
    }),
    true
  );
});

test('Core Daemon picker is auto-managed on Tauri Desktop & Android and manual on Web', () => {
  assert.equal(shouldAutoManageCoreDaemon({ isTauri: true, isAndroid: false }), true);
  assert.equal(shouldAutoManageCoreDaemon({ isTauri: true, isAndroid: true }), true);
  assert.equal(shouldAutoManageCoreDaemon({ isTauri: false, isAndroid: false }), false);
});

test('Migrated remote infra payload extracts clean hostname and ignores localhost', () => {
  assert.equal(buildMigratedRemoteInfraPayload('http://127.0.0.1:8420'), null);
  assert.deepEqual(
    buildMigratedRemoteInfraPayload('http://homelab.tail8f1.ts.net:8420/'),
    {
      name: 'homelab',
      endpoint: 'http://homelab.tail8f1.ts.net:8420',
      mode: 'control_plane',
    }
  );
});

test('planLocalCoreInfraRegistrations registers cloud Homelab with OIDC auth when missing from fresh local daemon', () => {
  const planned = planLocalCoreInfraRegistrations({
    daemonInfras: [],
    cloudInfras: [
      {
        name: 'Homelab',
        endpoint: 'https://homelab.tail123.ts.net:8420',
        mode: 'control_plane',
        auth_mode: 'oidc',
        endpoints: [
          { kind: 'tailscale', url: 'https://homelab.tail123.ts.net:8420', priority: 1 },
          { kind: 'lan', url: 'http://192.168.1.50:8420', priority: 2 },
        ],
      },
    ],
    migratedRemoteUrl: 'https://homelab.tail123.ts.net:8420',
    hasCloudOidcSession: true,
  });

  assert.equal(planned.length, 1);
  assert.equal(planned[0].name, 'Homelab');
  assert.equal(planned[0].auth_mode, 'oidc');
  assert.equal(planned[0].use_account_oidc, true);
  assert.equal(planned[0].endpoints?.length, 2);
});

test('planLocalCoreInfraRegistrations attaches OIDC or saved pairing token to migrated legacy serverUrl', () => {
  const oidcPlanned = planLocalCoreInfraRegistrations({
    daemonInfras: [],
    migratedRemoteUrl: 'http://homelab.tail123.ts.net:8420/',
    hasCloudOidcSession: true,
  });
  assert.equal(oidcPlanned.length, 1);
  assert.equal(oidcPlanned[0].auth_mode, 'oidc');
  assert.equal(oidcPlanned[0].use_account_oidc, true);

  const tokenPlanned = planLocalCoreInfraRegistrations({
    daemonInfras: [],
    savedProfiles: [
      { name: 'Homelab LAN', url: 'http://192.168.1.50:8420', token: 'pair_secret_123' },
    ],
    migratedRemoteUrl: 'http://192.168.1.50:8420',
    hasCloudOidcSession: false,
  });
  assert.equal(tokenPlanned.length, 1);
  assert.equal(tokenPlanned[0].name, 'Homelab LAN');
  assert.equal(tokenPlanned[0].auth_mode, 'pairing_token');
  assert.equal(tokenPlanned[0].auth_token, 'pair_secret_123');
});

test('planLocalCoreInfraRegistrations skips infras already persisted on the local daemon', () => {
  const planned = planLocalCoreInfraRegistrations({
    daemonInfras: [
      {
        endpoint: 'http://192.168.1.50:8420',
        endpoints: [{ url: 'https://homelab.tail123.ts.net:8420' }],
      },
    ],
    cloudInfras: [
      { name: 'Homelab', endpoint: 'https://homelab.tail123.ts.net:8420', auth_mode: 'oidc' },
    ],
    migratedRemoteUrl: 'http://192.168.1.50:8420',
    hasCloudOidcSession: true,
  });

  assert.equal(planned.length, 0);
});

test('UI-R7-M1: isLoopbackUrl rejects prefix spoofs and embedded credentials', () => {
  assert.equal(isLoopbackUrl('http://127.0.0.1:8420'), true);
  assert.equal(isLoopbackUrl('http://localhost:8420'), true);
  assert.equal(isLoopbackUrl('http://[::1]:8420'), true);

  assert.equal(isLoopbackUrl('http://localhost.evil.com:8420'), false);
  assert.equal(isLoopbackUrl('http://127.0.0.1.evil.com:8420'), false);
  assert.equal(isLoopbackUrl('http://localhost@evil.com:8420'), false);
  assert.equal(isLoopbackUrl('http://user:pass@127.0.0.1:8420'), false);
  assert.equal(isLoopbackUrl('http://127.0.0.1:8420\r\n'), false);

  const bound = resolveManagedCoreBinding({
    isTauri: true,
    isAndroid: false,
    currentServerUrl: 'http://localhost.evil.com:8420',
  });
  assert.equal(bound.serverUrl, DESKTOP_LOCAL_CORE_URL);
  assert.equal(bound.migratedRemoteUrl, 'http://localhost.evil.com:8420');
});
