import assert from 'node:assert/strict';
import test from 'node:test';

import {
  FILE_OPEN_EDITOR_OPTIONS,
  buildEditorFileUri,
  fileChipActionTooltip,
  getFileOpenEditorMeta,
  isSafeRemoteSshHost,
  isValidFileOpenEditor,
  parseFileLinkTarget,
  resolveRemoteSshTargetForServer,
  safeEditorUri,
} from '../src/utils/editorLinks.ts';

test('FILE_OPEN_EDITOR_OPTIONS defaults to vscode and includes copy-path', () => {
  assert.equal(FILE_OPEN_EDITOR_OPTIONS[0].id, 'vscode');
  assert.ok(FILE_OPEN_EDITOR_OPTIONS.some((o) => o.id === 'copy-path'));
  assert.ok(isValidFileOpenEditor('vscode'));
  assert.ok(isValidFileOpenEditor('cursor'));
  assert.ok(isValidFileOpenEditor('antigravity'));
  assert.ok(isValidFileOpenEditor('copy-path'));
  assert.equal(isValidFileOpenEditor('unknown-editor'), false);
  assert.equal(isValidFileOpenEditor(null), false);
});

test('parseFileLinkTarget extracts POSIX, line range, and Windows drive paths', () => {
  assert.deepEqual(parseFileLinkTarget('file:///srv/app/src/main.rs#L10-L24'), {
    path: '/srv/app/src/main.rs',
    line: 10,
    endLine: 24,
    copyText: '/srv/app/src/main.rs:10',
  });

  assert.deepEqual(parseFileLinkTarget('/home/dev/file.ts:42:7'), {
    path: '/home/dev/file.ts',
    line: 42,
    endLine: null,
    copyText: '/home/dev/file.ts:42',
  });

  assert.deepEqual(parseFileLinkTarget('/C:/Users/dev/project/app.vue:18'), {
    path: 'C:/Users/dev/project/app.vue',
    line: 18,
    endLine: null,
    copyText: 'C:/Users/dev/project/app.vue:18',
  });

  assert.deepEqual(parseFileLinkTarget('C:\\Users\\dev\\file.ts'), {
    path: 'C:\\Users\\dev\\file.ts',
    line: null,
    endLine: null,
    copyText: 'C:\\Users\\dev\\file.ts',
  });
});

test('buildEditorFileUri generates local URIs with percent-encoded paths and line numbers', () => {
  assert.equal(
    buildEditorFileUri('vscode', '/Users/dev/My Repo/src/App.vue:42'),
    'vscode://file/Users/dev/My%20Repo/src/App.vue:42'
  );
  assert.equal(
    buildEditorFileUri('cursor', '/home/dev/index.ts#L12'),
    'cursor://file/home/dev/index.ts:12'
  );
  assert.equal(
    buildEditorFileUri('windsurf', '/home/dev/index.ts'),
    'windsurf://file/home/dev/index.ts'
  );
  assert.equal(
    buildEditorFileUri('antigravity', '/home/dev/index.ts:7'),
    'antigravity://file/home/dev/index.ts:7'
  );
  assert.equal(
    buildEditorFileUri('zed', '/home/dev/main.rs:99'),
    'zed://file/home/dev/main.rs:99'
  );
  assert.equal(
    buildEditorFileUri('vscode-insiders', 'C:\\Users\\dev\\My App\\main.ts:5'),
    'vscode-insiders://file/C:/Users/dev/My%20App/main.ts:5'
  );
  assert.equal(
    buildEditorFileUri('codium', '/home/dev/app.ts:3'),
    'vscodium://file/home/dev/app.ts:3'
  );
  assert.equal(
    buildEditorFileUri('sublime', '/home/dev/My File.rs:14'),
    'subl://open?url=file:///home/dev/My%20File.rs&line=14'
  );
  assert.equal(buildEditorFileUri('copy-path', '/home/dev/main.rs:10'), null);
});

test('buildEditorFileUri uses Remote-SSH URIs when connected to a remote daemon', () => {
  assert.equal(
    buildEditorFileUri('vscode', '/storage3/repo/src/lib.rs:88', {
      remoteSshHost: 'devuser@homelab',
    }),
    'vscode://vscode-remote/ssh-remote+devuser%40homelab/storage3/repo/src/lib.rs:88'
  );
  assert.equal(
    buildEditorFileUri('cursor', '/storage3/repo/src/lib.rs:88', {
      remoteSshHost: 'devuser@homelab',
    }),
    'cursor://vscode-remote/ssh-remote+devuser%40homelab/storage3/repo/src/lib.rs:88'
  );
  assert.equal(
    buildEditorFileUri('zed', '/storage3/repo/src/lib.rs:88', {
      remoteSshHost: 'devuser@homelab',
    }),
    'zed://ssh/devuser%40homelab/storage3/repo/src/lib.rs:88'
  );
  // Windows local paths must never be prefixed with remote SSH authority
  assert.equal(
    buildEditorFileUri('vscode', 'C:\\repo\\main.ts:4', {
      remoteSshHost: 'devuser@homelab',
    }),
    'vscode://file/C:/repo/main.ts:4'
  );
});

test('safeEditorUri allowlists only supported editor schemes and blocks unsafe characters', () => {
  assert.equal(
    safeEditorUri('vscode://file/home/dev/app.ts:10'),
    'vscode://file/home/dev/app.ts:10'
  );
  assert.equal(
    safeEditorUri('subl://open?url=file:///home/dev/app.ts&line=10'),
    'subl://open?url=file:///home/dev/app.ts&line=10'
  );

  for (const bad of [
    '',
    null,
    undefined,
    'javascript:alert(1)',
    'file:///etc/passwd',
    'https://example.com/file.rs',
    'cmd://calc',
    'vscode://file/path with space.rs',
    'vscode://file/"quoted"',
    "vscode://file/'quoted'",
    'vscode://file/`id`',
    'vscode://file/line\nbreak',
    // Arbitrary extension authorities / command smuggling (UI-R5-H1)
    'vscode://vscode.git/clone?url=https://evil.example.com/repo.git',
    'cursor://vscode.git/clone?url=https://evil.example.com/repo.git',
    'vscode://ms-vscode.remote-repositories/open?repo=evil',
    'vscode://vscode-remote/wsl+Ubuntu/etc/passwd',
    'zed://extension/install/evil',
    'subl://evil?url=file:///etc/passwd',
    // UNC / SMB paths
    'vscode://file//attacker.com/share/payload.ts',
    'cursor://file//10.0.0.1/share/a.ts',
    'zed://file//attacker.com/share/a.rs',
    'subl://open?url=file:////attacker.com/share/a.txt',
    'subl://open?url=file://///attacker.com/share/a.txt',
    'subl://open?url=https://evil.example.com/a.txt',
    'subl://open?url=file:///home/dev/a.txt&command=exec',
    // Path traversal (raw and percent-encoded)
    'vscode://file/home/dev/../../etc/passwd',
    'vscode://file/home/dev/%2e%2e/etc/passwd',
    'vscode://file/home/dev/./secret.txt',
    'vscode://vscode-remote/ssh-remote+user%40homelab/srv/../etc/passwd',
    'zed://ssh/user%40homelab/srv/%2e%2e/etc/passwd',
    'subl://open?url=file:///home/dev/../../etc/passwd',
    // SSH option injection / unsafe remote host
    'vscode://vscode-remote/ssh-remote+-oProxyCommand=id/srv/app/a.rs',
    'zed://ssh/-oProxyCommand=id/srv/app/a.rs',
    'vscode://vscode-remote/ssh-remote+user%2Fevil/srv/app/a.rs',
  ]) {
    assert.equal(safeEditorUri(bad), null, `expected rejection for ${String(bad)}`);
  }
});

test('buildEditorFileUri rejects UNC paths, traversal segments, and unsafe SSH hosts', () => {
  for (const badPath of [
    '//attacker.com/share/evil.ts',
    '\\\\attacker.com\\share\\evil.ts',
    'file:////attacker.com/share/evil.ts',
    'file://///attacker.com/share/evil.ts',
    'file://attacker.com/share/evil.ts',
    '/home/dev/../../etc/passwd',
    '/home/dev/./secret.ts',
    '/home/dev/%2e%2e/etc/passwd',
    'C:\\Users\\dev\\..\\secret.ts',
    'relative/path/file.ts',
  ]) {
    assert.equal(
      buildEditorFileUri('vscode', badPath),
      null,
      `expected vscode build rejection for ${badPath}`
    );
    assert.equal(
      buildEditorFileUri('sublime', badPath),
      null,
      `expected sublime build rejection for ${badPath}`
    );
  }

  for (const badHost of [
    '-oProxyCommand=id',
    '-leading-dash',
    'user@host/evil',
    'user host',
    'user@host?query',
    'a'.repeat(129),
  ]) {
    assert.equal(isSafeRemoteSshHost(badHost), false, `expected unsafe SSH host: ${badHost}`);
    assert.equal(
      buildEditorFileUri('vscode', '/srv/app/main.rs:10', { remoteSshHost: badHost }),
      null,
      `expected build rejection for unsafe SSH host ${badHost}`
    );
    assert.equal(
      buildEditorFileUri('zed', '/srv/app/main.rs:10', { remoteSshHost: badHost }),
      null,
      `expected zed build rejection for unsafe SSH host ${badHost}`
    );
  }

  assert.equal(isSafeRemoteSshHost('devuser@homelab'), true);
  assert.equal(isSafeRemoteSshHost('dev_1@100.64.0.10:2222'), true);
});

test('resolveRemoteSshTargetForServer returns ssh_target only for matching non-loopback servers', () => {
  const infras = [
    {
      endpoint: 'http://100.64.0.10:8420',
      endpoints: [{ url: 'http://192.168.1.50:8420' }],
      ssh_target: 'devuser@homelab',
    },
    {
      endpoint: 'http://100.64.0.20:8420',
      metadata: { ssh_target: 'admin@prod-box' },
    },
  ];

  assert.equal(resolveRemoteSshTargetForServer('http://127.0.0.1:8420', infras), null);
  assert.equal(resolveRemoteSshTargetForServer('http://localhost:8420', infras), null);
  assert.equal(resolveRemoteSshTargetForServer('http://192.168.1.50:8420', infras), 'devuser@homelab');
  assert.equal(resolveRemoteSshTargetForServer('http://100.64.0.20:8420', infras), 'admin@prod-box');
  assert.equal(resolveRemoteSshTargetForServer('http://10.0.0.99:8420', infras), null);
  assert.equal(
    resolveRemoteSshTargetForServer('http://100.64.0.30:8420', [
      { endpoint: 'http://100.64.0.30:8420', ssh_target: '-oProxyCommand=id' },
    ]),
    null
  );
});

test('fileChipActionTooltip reflects selected editor or copy-path mode', () => {
  assert.equal(
    fileChipActionTooltip('copy-path', '/src/main.rs:12'),
    'Click to copy path: /src/main.rs:12'
  );
  assert.equal(
    fileChipActionTooltip('cursor', '/src/main.rs:12'),
    `Click to open in ${getFileOpenEditorMeta('cursor').name}: /src/main.rs:12 (Alt+click to copy path)`
  );
});
