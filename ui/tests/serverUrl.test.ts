import test from 'node:test';
import assert from 'node:assert/strict';
import {
  DEFAULT_LOCAL_DAEMON_URL,
  normalizeServerUrl,
  resolveAuthTokenForServerSwitch,
  serverOriginOf,
} from '../src/utils/serverUrl.ts';

test('normalizeServerUrl prepends http:// to bare host:port inputs and strips trailing slashes', () => {
  assert.equal(normalizeServerUrl('127.0.0.1:8420'), 'http://127.0.0.1:8420');
  assert.equal(normalizeServerUrl('localhost:8420/'), 'http://localhost:8420');
  assert.equal(normalizeServerUrl(' 192.168.77.95:8420/// '), 'http://192.168.77.95:8420');
  assert.equal(normalizeServerUrl('[::1]:8420'), 'http://[::1]:8420');
  assert.equal(normalizeServerUrl('homelab.tailnet.ts.net:8420'), 'http://homelab.tailnet.ts.net:8420');
  assert.equal(normalizeServerUrl('//192.168.77.95:8420'), 'http://192.168.77.95:8420');
});

test('normalizeServerUrl preserves valid http/https schemes and rejects unsafe schemes, creds, control chars, and query/hash', () => {
  assert.equal(normalizeServerUrl('HTTP://192.168.77.95:8420/'), 'http://192.168.77.95:8420');
  assert.equal(normalizeServerUrl('HTTPS://deck.example.com/'), 'https://deck.example.com');
  assert.equal(normalizeServerUrl(''), DEFAULT_LOCAL_DAEMON_URL);
  assert.equal(normalizeServerUrl('   '), DEFAULT_LOCAL_DAEMON_URL);
  assert.equal(normalizeServerUrl('javascript:alert(1)'), DEFAULT_LOCAL_DAEMON_URL);
  assert.equal(normalizeServerUrl('ftp://192.168.77.95:8420'), DEFAULT_LOCAL_DAEMON_URL);
  assert.equal(normalizeServerUrl('file:///etc/passwd'), DEFAULT_LOCAL_DAEMON_URL);
  // UI-R7-M1: reject embedded credentials, control chars, and query/hash strings
  assert.equal(normalizeServerUrl('http://user:pass@127.0.0.1:8420'), DEFAULT_LOCAL_DAEMON_URL);
  assert.equal(normalizeServerUrl('https://token@deck.example.com'), DEFAULT_LOCAL_DAEMON_URL);
  assert.equal(normalizeServerUrl('http://127.0.0.1:8420\r\nX-Inject: 1'), DEFAULT_LOCAL_DAEMON_URL);
  assert.equal(normalizeServerUrl('http://127.0.0.1:8420\u0000'), DEFAULT_LOCAL_DAEMON_URL);
  assert.equal(normalizeServerUrl('http://127.0.0.1:8420?token=abc'), DEFAULT_LOCAL_DAEMON_URL);
  assert.equal(normalizeServerUrl('http://127.0.0.1:8420#frag'), DEFAULT_LOCAL_DAEMON_URL);
  assert.equal(normalizeServerUrl('http://127.0.0.1:8420?'), DEFAULT_LOCAL_DAEMON_URL);
});

test('serverOriginOf normalizes equivalent bare and schemed URLs to identical origins', () => {
  assert.equal(serverOriginOf('192.168.77.95:8420'), 'http://192.168.77.95:8420');
  assert.equal(serverOriginOf('http://192.168.77.95:8420/'), 'http://192.168.77.95:8420');
  assert.equal(serverOriginOf('https://Deck.Example.com/api'), 'https://deck.example.com');
});

test('resolveAuthTokenForServerSwitch swaps to target daemon device session and never leaks foreign mdk_ds_ tokens', () => {
  // Switching from MacBook to homelab when homelab has a saved device session
  assert.equal(
    resolveAuthTokenForServerSwitch({
      previousUrl: 'http://192.168.77.189:8420',
      nextUrl: 'http://192.168.77.95:8420',
      inputToken: 'mdk_ds_macbook_token',
      currentToken: 'mdk_ds_macbook_token',
      targetDeviceAccessToken: 'mdk_ds_homelab_token',
      fallbackCloudIdToken: 'eyJ.cloud.jwt',
    }),
    'mdk_ds_homelab_token'
  );

  // Switching to a trusted same-account daemon without a stored device session falls back to cloud ID token
  assert.equal(
    resolveAuthTokenForServerSwitch({
      previousUrl: 'http://192.168.77.189:8420',
      nextUrl: 'https://homelab.tailnet.ts.net:8420',
      inputToken: 'mdk_ds_macbook_token',
      currentToken: 'mdk_ds_macbook_token',
      targetDeviceAccessToken: null,
      fallbackCloudIdToken: 'eyJ.cloud.jwt',
      targetTrustedForCloudOidc: true,
    }),
    'eyJ.cloud.jwt'
  );

  // UI-R7-H3: Switching to an unverified third-party origin NEVER leaks fallbackCloudIdToken or static pairing token!
  assert.equal(
    resolveAuthTokenForServerSwitch({
      previousUrl: 'http://192.168.77.189:8420',
      nextUrl: 'https://untrusted.evil.example',
      inputToken: 'mdk_ds_macbook_token',
      currentToken: 'mdk_ds_macbook_token',
      targetDeviceAccessToken: null,
      fallbackCloudIdToken: 'eyJ.cloud.jwt',
    }),
    ''
  );
  assert.equal(
    resolveAuthTokenForServerSwitch({
      previousUrl: 'http://192.168.77.189:8420',
      nextUrl: 'https://untrusted.evil.example',
      inputToken: 'static-pairing-secret-abc',
      currentToken: 'static-pairing-secret-abc',
      targetDeviceAccessToken: null,
      fallbackCloudIdToken: 'eyJ.cloud.jwt',
    }),
    ''
  );

  // Switching to localhost with no saved device session or cloud token drops foreign mdk_ds_ completely
  assert.equal(
    resolveAuthTokenForServerSwitch({
      previousUrl: 'http://192.168.77.189:8420',
      nextUrl: '127.0.0.1:8420',
      inputToken: 'mdk_ds_macbook_token',
      currentToken: 'mdk_ds_macbook_token',
      targetDeviceAccessToken: null,
      fallbackCloudIdToken: null,
    }),
    ''
  );
});

test('resolveAuthTokenForServerSwitch respects explicit manual token edits and clears on same server', () => {
  // Manually pasting a new static token while switching servers
  assert.equal(
    resolveAuthTokenForServerSwitch({
      previousUrl: 'http://192.168.77.189:8420',
      nextUrl: 'http://192.168.77.95:8420',
      inputToken: 'custom-static-bearer',
      currentToken: 'mdk_ds_macbook_token',
      targetDeviceAccessToken: 'mdk_ds_homelab_token',
      fallbackCloudIdToken: 'eyJ.cloud.jwt',
    }),
    'custom-static-bearer'
  );

  // Staying on the same server and clearing the token field respects the clear
  assert.equal(
    resolveAuthTokenForServerSwitch({
      previousUrl: 'http://192.168.77.95:8420',
      nextUrl: '192.168.77.95:8420',
      inputToken: '',
      currentToken: 'old-static-token',
      targetDeviceAccessToken: 'mdk_ds_homelab_token',
      fallbackCloudIdToken: 'eyJ.cloud.jwt',
    }),
    ''
  );
});
