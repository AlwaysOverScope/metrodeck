import test from 'node:test';
import assert from 'node:assert/strict';
import {
  buildMigratedRemoteInfraPayload,
  canCoreHostLocalSessions,
  DESKTOP_LOCAL_CORE_URL,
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
