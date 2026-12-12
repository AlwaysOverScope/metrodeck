import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import {
  extractLoopbackRedirectTarget,
  shouldRequestRemoteOAuthClient,
} from '../src/utils/oauthHelpers.ts';
import { classifyExternalExtensionSource } from '../src/utils/extensionSource.ts';
import { renderMarkdown } from '../src/utils/markdown.ts';
import {
  buildTmuxWsUrl,
  formatMcpArgs,
  formatServerSwitchConfirmMessage,
  isExpectedOAuthCallbackOrigin,
  isSameHostLoopbackOrBranchServer,
  looksLikeSecretKey,
  parseMcpArgs,
  safeHttpUrl,
  safePreviewIframeUrl,
  safeVsCodeIframeUrl,
  safeVsCodeUri,
  sanitizeShellHostName,
  stripAnsiControlSequences,
} from '../src/utils/urlSafety.ts';
import { isSafeBearerEndpoint } from '../src/services/endpointRace.ts';
import {
  clearPendingPkce,
  consumePendingOAuthCallbackState,
  createBrokerOAuthStartUrl,
  createPendingOAuthCallbackState,
  loadPendingPkce,
} from '../src/services/authBroker.ts';

test('extractLoopbackRedirectTarget parses Claude, Gemini, and Codex loopback redirect URIs', () => {
  const claudeUrl =
    'https://claude.ai/oauth/authorize?code=true&client_id=abc&redirect_uri=http%3A%2F%2Flocalhost%3A40011%2Fcallback&state=st1';
  assert.deepEqual(extractLoopbackRedirectTarget(claudeUrl), {
    port: 40011,
    path: '/callback',
  });

  const geminiUrl =
    'https://accounts.google.com/o/oauth2/v2/auth?redirect_uri=http%3A%2F%2F127.0.0.1%3A53123%2Foauth2callback';
  assert.deepEqual(extractLoopbackRedirectTarget(geminiUrl), {
    port: 53123,
    path: '/oauth2callback',
  });

  const redirectToUrl =
    'https://auth.example.com/login?redirect_to=http%3A%2F%2Flocalhost%3A1455%2Fauth%2Fcallback';
  assert.deepEqual(extractLoopbackRedirectTarget(redirectToUrl), {
    port: 1455,
    path: '/auth/callback',
  });
});

test('extractLoopbackRedirectTarget blocks SSRF hosts, HTTPS redirects, and privileged ports', () => {
  // Non-loopback host rejected
  assert.equal(
    extractLoopbackRedirectTarget(
      'https://claude.ai/oauth/authorize?redirect_uri=http%3A%2F%2F169.254.169.254%3A8080%2Fcallback'
    ),
    null
  );
  // HTTPS redirect_uri rejected (loopback listener is HTTP-only)
  assert.equal(
    extractLoopbackRedirectTarget(
      'https://claude.ai/oauth/authorize?redirect_uri=https%3A%2F%2Flocalhost%3A40011%2Fcallback'
    ),
    null
  );
  // Privileged port (< 1024) rejected
  assert.equal(
    extractLoopbackRedirectTarget(
      'https://claude.ai/oauth/authorize?redirect_uri=http%3A%2F%2Flocalhost%3A80%2Fcallback'
    ),
    null
  );
  // Missing redirect_uri or malformed URL
  assert.equal(extractLoopbackRedirectTarget('https://claude.ai/oauth/authorize'), null);
  assert.equal(extractLoopbackRedirectTarget('not-a-url'), null);
});

test('shouldRequestRemoteOAuthClient returns true on Desktop Tauri so client owns browser open + relay', () => {
  assert.equal(shouldRequestRemoteOAuthClient(false, true), true);
  assert.equal(shouldRequestRemoteOAuthClient(true, false), true);
  assert.equal(shouldRequestRemoteOAuthClient(true, true), true);
  assert.equal(shouldRequestRemoteOAuthClient(false, false), false);
});

test('classifyExternalExtensionSource distinguishes Git repos, raw JSON manifests, and local paths', () => {
  // GitHub HTTPS repository
  assert.deepEqual(
    classifyExternalExtensionSource('https://github.com/AlwaysOverScope/my-ext', {
      gitRef: 'main',
      manifestSubpath: 'packages/ext/metrodeck-extension.json',
    }),
    {
      git_repo_url: 'https://github.com/AlwaysOverScope/my-ext',
      git_ref: 'main',
      manifest_subpath: 'packages/ext/metrodeck-extension.json',
    }
  );

  // SSH git URL
  assert.deepEqual(
    classifyExternalExtensionSource('git@github.com:AlwaysOverScope/my-ext.git'),
    {
      git_repo_url: 'git@github.com:AlwaysOverScope/my-ext.git',
      git_ref: undefined,
      manifest_subpath: undefined,
    }
  );

  // Raw manifest JSON URL
  assert.deepEqual(
    classifyExternalExtensionSource(
      'https://raw.githubusercontent.com/AlwaysOverScope/my-ext/main/metrodeck-extension.json'
    ),
    {
      manifest_url:
        'https://raw.githubusercontent.com/AlwaysOverScope/my-ext/main/metrodeck-extension.json',
    }
  );

  // Local folder / manifest path
  assert.deepEqual(
    classifyExternalExtensionSource('~/dev/my-metrodeck-extension', {
      manifestSubpath: 'metrodeck-extension.json',
    }),
    {
      local_manifest_path: '~/dev/my-metrodeck-extension',
      manifest_subpath: 'metrodeck-extension.json',
    }
  );
});

test('renderMarkdown escapes quotes, attribute breakouts, and dangerous link schemes', () => {
  const html = renderMarkdown(
    'Quote "test" \'single\' <img src=x onerror="alert(1)"> [bad](data:text/html,<script>alert(1)</script>) [ok](https://docs.metrodeck.app/guide)'
  );
  assert.ok(!html.includes('<img'), `raw img tag leaked: ${html}`);
  assert.ok(html.includes('&quot;test&quot;'));
  assert.ok(html.includes('&#39;single&#39;'));
  assert.ok(!html.includes('href="data:'), `data: URI leaked: ${html}`);
  assert.ok(html.includes('href="https://docs.metrodeck.app/guide"'));
  assert.ok(html.includes('rel="noopener noreferrer"'));
});

test('renderMarkdown blocks NUL-sentinel injection and backtick-in-link-href attribute breakouts', () => {
  // Backtick inside link href must never inject <code class="..."> inside href="..."
  const backtickHref = renderMarkdown(
    '[click](https://example.com/`"onmouseover=alert(1)`)'
  );
  assert.ok(
    !/<a\b[^>]*<code/i.test(backtickHref),
    `inline code leaked into <a> tag attribute: ${backtickHref}`
  );
  assert.ok(
    !/onmouseover\s*=\s*alert/i.test(backtickHref) ||
      !/<a\b[^>]*onmouseover/i.test(backtickHref),
    `event handler attribute breakout in <a>: ${backtickHref}`
  );

  // NUL-sentinel spoofing must be stripped before placeholder substitution
  const nulSpoof = renderMarkdown(
    '`x` [click](https://example.com/\u0000CODE0\u0000)'
  );
  assert.ok(!nulSpoof.includes('\u0000'), `raw NUL byte leaked: ${nulSpoof}`);
  assert.ok(
    !/href="[^"]*<code/i.test(nulSpoof),
    `NUL sentinel broke out of href attribute: ${nulSpoof}`
  );

  // Inline code inside a link LABEL (outside attributes) still renders cleanly
  const codeLabel = renderMarkdown('[`metrodeck`](https://docs.metrodeck.app/guide)');
  assert.ok(
    codeLabel.includes(
      '<a class="md-link" href="https://docs.metrodeck.app/guide" target="_blank" rel="noopener noreferrer"><code class="md-inline-code">metrodeck</code></a>'
    ),
    `inline code in link label broke: ${codeLabel}`
  );
});

test('extractLoopbackRedirectTarget validates outer HTTP(S) protocol, allows [::1], and blocks daemon port 8420', () => {
  // IPv6 loopback [::1] allowed
  const ipv6Url =
    'https://accounts.google.com/o/oauth2/v2/auth?redirect_uri=http%3A%2F%2F%5B%3A%3A1%5D%3A43210%2Fcallback';
  assert.deepEqual(extractLoopbackRedirectTarget(ipv6Url), {
    port: 43210,
    path: '/callback',
  });

  // Non-HTTP(S) outer schemes rejected
  assert.equal(
    extractLoopbackRedirectTarget(
      'javascript:alert(1)?redirect_uri=http%3A%2F%2Flocalhost%3A43210%2Fcallback'
    ),
    null
  );
  assert.equal(
    extractLoopbackRedirectTarget(
      'file:///tmp/x?redirect_uri=http%3A%2F%2Flocalhost%3A43210%2Fcallback'
    ),
    null
  );

  // MetroDeck daemon port 8420 rejected
  assert.equal(
    extractLoopbackRedirectTarget(
      'https://claude.ai/oauth/authorize?redirect_uri=http%3A%2F%2Flocalhost%3A8420%2Fcallback'
    ),
    null
  );
});

test('classifyExternalExtensionSource rejects dangerous URI schemes instead of treating them as local paths', () => {
  for (const bad of [
    'file:///etc/passwd',
    'javascript:alert(1)',
    'data:application/json,{}',
    'ftp://example.com/manifest.json',
  ]) {
    assert.throws(
      () => classifyExternalExtensionSource(bad),
      /Unsupported extension source URI scheme/i,
      `expected scheme rejection for ${bad}`
    );
  }
  // Windows drive path remains accepted as a local path
  assert.deepEqual(classifyExternalExtensionSource('C:\\Users\\dev\\my-ext'), {
    local_manifest_path: 'C:\\Users\\dev\\my-ext',
    manifest_subpath: undefined,
  });
});

test('safeHttpUrl and safePreviewIframeUrl block dangerous schemes and same-origin iframe escapes', () => {
  assert.equal(safeHttpUrl('https://github.com/AlwaysOverScope/metrodeck'), 'https://github.com/AlwaysOverScope/metrodeck');
  assert.equal(safeHttpUrl('http://127.0.0.1:5173/app'), 'http://127.0.0.1:5173/app');
  assert.equal(safeHttpUrl('javascript:alert(1)'), null);
  assert.equal(safeHttpUrl('data:text/html,<script>alert(1)</script>'), null);
  assert.equal(safeHttpUrl('file:///etc/passwd'), null);
  assert.equal(safeHttpUrl('https://example.com/\nfoo'), null);

  // Same-origin iframe URL is rejected to prevent allow-same-origin localStorage escape
  assert.equal(
    safePreviewIframeUrl('http://localhost:8420/settings', 'http://localhost:8420'),
    null
  );
  assert.equal(
    safePreviewIframeUrl('http://localhost:5173/preview', 'http://localhost:8420'),
    'http://localhost:5173/preview'
  );
});

test('stripAnsiControlSequences removes CSI, OSC, and C0/C1 control chars from SSH exit reasons', () => {
  const malicious = '\x1b]52;c;ZXZpbA==\x07\x1b[31mexit:1\x1b[0m\r\n';
  assert.equal(stripAnsiControlSequences(malicious), 'exit:1');
});

test('formatServerSwitchConfirmMessage shows target origin and warns on plaintext http://', () => {
  const httpMsg = formatServerSwitchConfirmMessage('http://192.168.1.50:8420/api', 'Pairing Deep Link', {
    name: 'Homelab',
  });
  assert.ok(httpMsg && httpMsg.includes('http://192.168.1.50:8420'));
  assert.ok(httpMsg && httpMsg.includes('unencrypted http://'));

  const httpsMsg = formatServerSwitchConfirmMessage('https://deck.example.com', 'OAuth Sign-In');
  assert.ok(httpsMsg && httpsMsg.includes('https://deck.example.com'));
  assert.ok(httpsMsg && !httpsMsg.includes('unencrypted http://'));

  assert.equal(formatServerSwitchConfirmMessage('javascript:alert(1)', 'Pairing Deep Link'), null);
});

test('safePreviewIframeUrl and safeVsCodeIframeUrl block local daemon ports and untrusted origins', () => {
  // Local daemon loopback ports (:8420 and :8429) must always be blocked even from a different UI origin
  for (const blocked of [
    'http://127.0.0.1:8420/api/v1/projects',
    'http://localhost:8420/settings',
    'http://[::1]:8420/',
    'http://0.0.0.0:8420/',
    'http://127.0.0.1:8429/health',
    'https://localhost:8420/',
  ]) {
    assert.equal(
      safePreviewIframeUrl(blocked, 'http://localhost:5173'),
      null,
      `expected preview iframe block for ${blocked}`
    );
    assert.equal(
      safeVsCodeIframeUrl(blocked, 'http://localhost:5173'),
      null,
      `expected VS Code iframe block for ${blocked}`
    );
  }

  // VS Code iframe allows loopback HTTP (non-daemon port) and HTTPS, rejects non-loopback plaintext HTTP and same-origin
  assert.equal(
    safeVsCodeIframeUrl('http://127.0.0.1:8080/?folder=/work', 'http://localhost:5173'),
    'http://127.0.0.1:8080/?folder=/work'
  );
  assert.equal(
    safeVsCodeIframeUrl('https://code.metrodeck.app/?folder=/work', 'https://app.metrodeck.app'),
    'https://code.metrodeck.app/?folder=/work'
  );
  assert.equal(
    safeVsCodeIframeUrl('http://192.168.1.50:8080/?folder=/work', 'http://localhost:5173'),
    null
  );
  assert.equal(
    safeVsCodeIframeUrl('https://app.metrodeck.app/vscode', 'https://app.metrodeck.app'),
    null
  );
});

test('safeVsCodeUri, isExpectedOAuthCallbackOrigin, and sanitizeShellHostName enforce strict invariants', () => {
  assert.equal(safeVsCodeUri('vscode://file/home/user/repo'), 'vscode://file/home/user/repo');
  assert.equal(
    safeVsCodeUri('vscode-insiders://vscode-remote/ssh-remote+box/work'),
    'vscode-insiders://vscode-remote/ssh-remote+box/work'
  );
  for (const bad of [
    'javascript:alert(1)',
    'file:///etc/passwd',
    'https://evil.example.com',
    'vscode://file/a\n/b',
    'vscode://evil.extension/run?cmd=id',
    'vscode://file//evil-smb-host/share/file.txt',
    'vscode://file/home/user/../../etc/passwd',
    'vscode://file/home/user/repo?windowId=_blank',
    'vscode://file/home/user/repo#frag',
    'cursor://file/home/user/repo',
    '',
  ]) {
    assert.equal(safeVsCodeUri(bad), null, `expected rejection for VS Code URI: ${bad}`);
  }

  assert.equal(
    isExpectedOAuthCallbackOrigin('https://deck.example.com/api', 'https://deck.example.com'),
    true
  );
  assert.equal(
    isExpectedOAuthCallbackOrigin('https://evil.example.com/api', 'https://deck.example.com'),
    false
  );
  assert.equal(
    isExpectedOAuthCallbackOrigin('http://deck.example.com', 'https://deck.example.com'),
    false
  );
  assert.equal(
    isExpectedOAuthCallbackOrigin('javascript:alert(1)', 'https://deck.example.com'),
    false
  );

  assert.equal(sanitizeShellHostName('homelab-01.lan'), 'homelab-01.lan');
  assert.equal(sanitizeShellHostName('my box"; rm -rf / #'), 'my-box-rm-rf');
  assert.equal(sanitizeShellHostName('$(whoami)`id`'), 'whoami-id');
  assert.equal(sanitizeShellHostName('---leading-dash'), 'leading-dash');
  assert.equal(sanitizeShellHostName('   '), 'my-machine');
});

test('renderMarkdown preserves underscores and asterisks inside link hrefs without corrupting HTML', () => {
  const md = renderMarkdown(
    'See [**docs**](https://example.com/a__b__c/*star*/path?x=1&y=2) and `code`.'
  );
  assert.ok(
    md.includes(
      '<a class="md-link" href="https://example.com/a__b__c/*star*/path?x=1&amp;y=2" target="_blank" rel="noopener noreferrer"><strong>docs</strong></a>'
    ),
    `link href was corrupted by emphasis regexes: ${md}`
  );
  assert.ok(!md.includes('href="https://example.com/a<strong>'), `strong tag leaked into href: ${md}`);
  assert.ok(!md.includes('href="https://example.com/a__b__c/<em>'), `em tag leaked into href: ${md}`);
  assert.ok(md.includes('<code class="md-inline-code">code</code>'));
});

test('isSafeBearerEndpoint allows HTTPS, loopback, WireGuard mesh, and RFC1918 LAN while blocking public HTTP and metadata IPs', () => {
  for (const okUrl of [
    'https://deck.example.com',
    'https://homelab.example.com:8420/api/v1/overview',
    'http://localhost:8420',
    'http://127.0.0.1:8420',
    'http://[::1]:8420',
    'http://homelab.tail1234.ts.net:8420',
    'http://100.70.189.55:8420',
    'http://[fd7a:115c:a1e0::1]:8420',
    'http://node.netbird.cloud:8420',
    'http://192.168.50.95:8420',
    'http://10.0.0.12:8420',
    'http://172.16.5.2:8420',
    'http://homelab.local:8420',
  ]) {
    assert.equal(isSafeBearerEndpoint(okUrl), true, `expected safe bearer endpoint: ${okUrl}`);
  }

  for (const badUrl of [
    '',
    'http://example.com',
    'http://8.8.8.8:8420',
    'http://100.128.0.1:8420',
    'http://172.32.0.1:8420',
    'http://169.254.169.254/latest/meta-data',
    'http://[fe80::1]:8420',
    'http://0.0.0.0:8420',
    'javascript:alert(1)',
    'file:///etc/passwd',
  ]) {
    assert.equal(isSafeBearerEndpoint(badUrl), false, `expected blocked bearer endpoint: ${badUrl}`);
  }
});

test('authBroker PKCE and daemon OAuth state survive sessionStorage wipe (Android WebView reload) and clear both stores on consume', async () => {
  const makeStorage = (): Storage => {
    const map = new Map<string, string>();
    return {
      get length() {
        return map.size;
      },
      clear: () => map.clear(),
      getItem: (k: string) => map.get(k) ?? null,
      key: (i: number) => Array.from(map.keys())[i] ?? null,
      removeItem: (k: string) => {
        map.delete(k);
      },
      setItem: (k: string, v: string) => {
        map.set(k, String(v));
      },
    };
  };

  const prevSession = (globalThis as Record<string, unknown>).sessionStorage;
  const prevLocal = (globalThis as Record<string, unknown>).localStorage;
  const sess = makeStorage();
  const loc = makeStorage();
  (globalThis as Record<string, unknown>).sessionStorage = sess;
  (globalThis as Record<string, unknown>).localStorage = loc;

  try {
    const { state } = await createBrokerOAuthStartUrl('google', {
      targetServerUrl: 'http://192.168.50.95:8420',
    });
    // Simulate Android killing/reloading WebView during Chrome Custom Tab round-trip
    sess.clear();
    const restored = loadPendingPkce();
    assert.ok(restored, 'PKCE session should survive sessionStorage wipe via localStorage fallback');
    assert.equal(restored?.state, state);
    assert.equal(restored?.targetServerUrl, 'http://192.168.50.95:8420');
    clearPendingPkce();
    assert.equal(loadPendingPkce(), null);
    assert.equal(loc.length, 0);

    const daemonState = createPendingOAuthCallbackState('http://homelab.tail1234.ts.net:8420');
    sess.clear();
    assert.deepEqual(consumePendingOAuthCallbackState('wrong-state'), { valid: false });
    // Consuming with wrong state already wiped both stores (single-use anti-CSRF)
    assert.equal(loc.length, 0);

    const daemonState2 = createPendingOAuthCallbackState('http://homelab.tail1234.ts.net:8420');
    sess.clear();
    assert.deepEqual(consumePendingOAuthCallbackState(daemonState2), {
      valid: true,
      targetServerUrl: 'http://homelab.tail1234.ts.net:8420',
    });
    assert.equal(loc.length, 0);
    assert.equal(sess.length, 0);
  } finally {
    if (prevSession === undefined) delete (globalThis as Record<string, unknown>).sessionStorage;
    else (globalThis as Record<string, unknown>).sessionStorage = prevSession;
    if (prevLocal === undefined) delete (globalThis as Record<string, unknown>).localStorage;
    else (globalThis as Record<string, unknown>).localStorage = prevLocal;
  }
});

test('ci-release.yml gates macOS Developer ID signing to tag and main release builds while blocking PRs', () => {
  const workflowPath = path.resolve(import.meta.dirname, '../../.github/workflows/ci-release.yml');
  const yml = fs.readFileSync(workflowPath, 'utf8');
  const signedIdx = yml.indexOf('Build Tauri v2 desktop bundle (signed release)');
  const unsignedIdx = yml.indexOf('Build Tauri v2 desktop bundle (unsigned verification)');
  assert.ok(signedIdx > 0 && unsignedIdx > signedIdx);
  const signedBlock = yml.slice(signedIdx, unsignedIdx);
  assert.ok(signedBlock.includes("github.event_name != 'pull_request'"));
  assert.ok(signedBlock.includes("startsWith(github.ref, 'refs/tags/v')"));
  assert.ok(
    signedBlock.includes("github.ref == 'refs/heads/main' && needs.changes.outputs.is_release == 'true'"),
    'signed macOS release build must trigger on push-to-main release bumps (is_release == true)'
  );
  assert.ok(yml.includes('Authority=Developer ID Application:'));
  assert.ok(signedBlock.includes('xcrun notarytool submit "${DMG}"'), 'release DMG itself must be notarized');
  assert.ok(signedBlock.includes('xcrun stapler staple "${DMG}"'), 'release DMG itself must be stapled');
  assert.ok(yml.includes('xcrun stapler validate "${DMG}"'), 'CI must validate stapled DMG notarization ticket');
});

test('signOutAccount catches server 401/offline failures and always clears local auth/cloud credentials', () => {
  const appStorePath = path.resolve(import.meta.dirname, '../src/stores/app.ts');
  const popoverPath = path.resolve(import.meta.dirname, '../src/components/AeAccountPopover.vue');
  const appSrc = fs.readFileSync(appStorePath, 'utf8');
  const popoverSrc = fs.readFileSync(popoverPath, 'utf8');

  const start = appSrc.indexOf('async function signOutAccount()');
  assert.ok(start > 0);
  const fnBody = appSrc.slice(start, start + 1400);
  assert.ok(fnBody.includes('try {') && fnBody.includes('api.signOutAccount()'));
  assert.ok(fnBody.includes('clearCloudSyncSession()'));
  assert.ok(fnBody.includes('clearPendingPkce()'));
  assert.ok(fnBody.includes('clearPendingOAuthCallbackState()'));
  assert.ok(fnBody.includes('clearSavedInfraTokens()'));
  assert.ok(fnBody.includes('settings.clearAuthToken()'));
  assert.ok(fnBody.includes('requestLoginModal()'));

  assert.ok(popoverSrc.includes('canSignOut'));
  assert.ok(popoverSrc.includes('finally {'));

  const modalPath = path.resolve(import.meta.dirname, '../src/components/AeFirstRunSyncModal.vue');
  const modalSrc = fs.readFileSync(modalPath, 'utf8');
  assert.ok(modalSrc.includes('app.switchToLocalWorkspace()'));
});

test('401 sync errors preserve daemon detail and expose direct Sign in / Switch Mode recovery', () => {
  const syncSrc = fs.readFileSync(path.resolve(import.meta.dirname, '../src/services/syncEngine.ts'), 'utf8');
  assert.ok(syncSrc.includes('function formatUnauthorizedError('));
  assert.ok(syncSrc.includes('Authentication required (HTTP 401): ${clean}'));

  const bannerSrc = fs.readFileSync(path.resolve(import.meta.dirname, '../src/components/AeSyncBanner.vue'), 'utf8');
  assert.ok(bannerSrc.includes('app.syncAuthExpired && app.syncState !== \'live_sse\''));
  assert.ok(bannerSrc.includes('app.requestLoginModal()'));

  const drawerSrc = fs.readFileSync(path.resolve(import.meta.dirname, '../src/components/AeOutboxDrawer.vue'), 'utf8');
  assert.ok(drawerSrc.includes('Sign in / Switch Mode'));
  assert.ok(drawerSrc.includes('app.requestLoginModal()'));
});

test('UI-R4-C1: branch_server is restricted to /branch-ui/ same-host/loopback origins and clears authToken on cross-origin switch', () => {
  // Legitimate /branch-ui/ sandbox port switch (same host & loopback-to-loopback)
  assert.equal(
    isSameHostLoopbackOrBranchServer('http://127.0.0.1:8499', {
      origin: 'http://127.0.0.1:8420',
      pathname: '/branch-ui/feat-test/',
    }),
    true
  );
  assert.equal(
    isSameHostLoopbackOrBranchServer('http://127.0.0.1:8499', {
      origin: 'http://localhost:8420',
      pathname: '/branch-ui/feat-test/',
    }),
    true
  );
  assert.equal(
    isSameHostLoopbackOrBranchServer('https://homelab.example.com:8499', {
      origin: 'https://homelab.example.com:8420',
      pathname: '/branch-ui/feat-test/',
    }),
    true
  );

  // Non-/branch-ui/ route must ALWAYS be rejected (prevents arbitrary ?branch_server= hijack)
  assert.equal(
    isSameHostLoopbackOrBranchServer('http://127.0.0.1:8499', {
      origin: 'http://127.0.0.1:8420',
      pathname: '/',
    }),
    false
  );
  // Arbitrary internet https:// origin must ALWAYS be rejected even from /branch-ui/
  assert.equal(
    isSameHostLoopbackOrBranchServer('https://attacker.example.com', {
      origin: 'http://127.0.0.1:8420',
      pathname: '/branch-ui/feat-test/',
    }),
    false
  );
  assert.equal(
    isSameHostLoopbackOrBranchServer('https://attacker.example.com', {
      origin: 'https://homelab.example.com:8420',
      pathname: '/branch-ui/feat-test/',
    }),
    false
  );
  // Downgrade from https:// to http:// on non-loopback same host must be rejected
  assert.equal(
    isSameHostLoopbackOrBranchServer('http://homelab.example.com:8499', {
      origin: 'https://homelab.example.com:8420',
      pathname: '/branch-ui/feat-test/',
    }),
    false
  );

  const appVue = fs.readFileSync(path.resolve(import.meta.dirname, '../src/App.vue'), 'utf8');
  assert.ok(appVue.includes("pathname.startsWith('/branch-ui/')"));
  assert.ok(appVue.includes('isSameHostLoopbackOrBranchServer('));
  assert.ok(appVue.includes('if (isCrossOrigin)'));
  assert.ok(appVue.includes('settings.clearAuthToken()'));
});

test('UI-R4-H1: buildTmuxWsUrl never leaks defaultAuthToken to cross-origin baseOverride', () => {
  const jwt = 'eyJhbGciOiJSUzI1NiJ9.secret-oidc-jwt.sig';

  // Same-origin default attaches token
  const sameOriginUrl = buildTmuxWsUrl({
    agentId: 'ag-1',
    cols: 120,
    rows: 36,
    defaultServerUrl: 'https://deck.example.com',
    defaultAuthToken: jwt,
    isSafeEndpoint: isSafeBearerEndpoint,
  });
  assert.ok(sameOriginUrl.startsWith('wss://deck.example.com/api/v1/agents/ag-1/tmux/ws?'));
  assert.ok(sameOriginUrl.includes(`token=${encodeURIComponent(jwt)}`));

  // Cross-origin baseOverride with undefined tokenOverride must NOT attach token=
  const crossUndefined = buildTmuxWsUrl({
    agentId: 'ag-1',
    cols: 120,
    rows: 36,
    defaultServerUrl: 'https://deck.example.com',
    defaultAuthToken: jwt,
    baseOverride: 'https://peer-node.example.com:8420',
    tokenOverride: undefined,
    isSafeEndpoint: isSafeBearerEndpoint,
  });
  assert.ok(crossUndefined.startsWith('wss://peer-node.example.com:8420/api/v1/agents/ag-1/tmux/ws?'));
  assert.ok(!crossUndefined.includes('token='), `OIDC JWT leaked to cross-origin peer: ${crossUndefined}`);

  // Cross-origin baseOverride with empty string tokenOverride must NOT attach token=
  const crossEmpty = buildTmuxWsUrl({
    agentId: 'ag-1',
    cols: 120,
    rows: 36,
    defaultServerUrl: 'https://deck.example.com',
    defaultAuthToken: jwt,
    baseOverride: 'http://100.70.189.55:8420',
    tokenOverride: '',
    isSafeEndpoint: isSafeBearerEndpoint,
  });
  assert.ok(!crossEmpty.includes('token='), `token param leaked on empty override: ${crossEmpty}`);

  // Cross-origin baseOverride WITH explicit peer_auth_token uses only peer_auth_token
  const crossWithPeerToken = buildTmuxWsUrl({
    agentId: 'ag-1',
    cols: 120,
    rows: 36,
    defaultServerUrl: 'https://deck.example.com',
    defaultAuthToken: jwt,
    baseOverride: 'http://100.70.189.55:8420',
    tokenOverride: 'peer-scoped-tok',
    isSafeEndpoint: isSafeBearerEndpoint,
  });
  assert.ok(crossWithPeerToken.includes('token=peer-scoped-tok'));
  assert.ok(!crossWithPeerToken.includes(encodeURIComponent(jwt)));

  // Unsafe public plaintext HTTP baseOverride is rejected and never connected to
  const unsafePeer = buildTmuxWsUrl({
    agentId: 'ag-1',
    cols: 120,
    rows: 36,
    defaultServerUrl: 'https://deck.example.com',
    defaultAuthToken: jwt,
    baseOverride: 'http://evil.example.com:8420',
    tokenOverride: 'peer-scoped-tok',
    isSafeEndpoint: isSafeBearerEndpoint,
  });
  assert.ok(!unsafePeer.includes('evil.example.com'));
});

test('UI-R4-H2: quickSpawn and openVmTerminal use in-memory Pinia store intents, not URL query params', () => {
  const workView = fs.readFileSync(path.resolve(import.meta.dirname, '../src/views/WorkView.vue'), 'utf8');
  const palette = fs.readFileSync(path.resolve(import.meta.dirname, '../src/components/AeCommandPalette.vue'), 'utf8');
  assert.ok(palette.includes('app.requestQuickSpawn('));
  assert.ok(!palette.includes('query: { quickSpawn'));
  assert.ok(workView.includes('app.consumeQuickSpawnIntent()'));
  assert.ok(workView.includes('app.consumeOpenVmTerminalHostId()'));
  assert.ok(!workView.includes("quickSpawn(quickSpawnRt"));
});

test('UI-R4-M6: iframe URL safety blocks full 127/8, IPv4-mapped loopback, *.localhost, and active daemon origin', () => {
  for (const blocked of [
    'http://127.0.0.2:8420/api/v1/projects',
    'http://127.255.255.254:8420/',
    'http://[::ffff:127.0.0.1]:8420/',
    'http://[::ffff:7f00:1]:8420/',
    'http://sub.localhost:8420/',
    'http://localhost.:8420/',
    'http://[0:0:0:0:0:0:0:1]:8420/',
    'http://127.1.2.3:8429/health',
  ]) {
    assert.equal(
      safePreviewIframeUrl(blocked, 'http://localhost:5173'),
      null,
      `expected preview iframe block for ${blocked}`
    );
    assert.equal(
      safeVsCodeIframeUrl(blocked, 'http://localhost:5173'),
      null,
      `expected VS Code iframe block for ${blocked}`
    );
  }

  // Dynamic active daemon origin blocking (non-loopback homelab daemon on custom port)
  assert.equal(
    safePreviewIframeUrl(
      'http://192.168.50.95:9420/api/v1/projects',
      'https://tauri.localhost',
      'http://192.168.50.95:9420'
    ),
    null
  );
  assert.equal(
    safePreviewIframeUrl(
      'http://192.168.50.95:5173/preview',
      'https://tauri.localhost',
      'http://192.168.50.95:9420'
    ),
    'http://192.168.50.95:5173/preview'
  );

  // tauri.conf.json must not disable msSmartScreenProtection
  const tauriConf = fs.readFileSync(path.resolve(import.meta.dirname, '../src-tauri/tauri.conf.json'), 'utf8');
  assert.ok(!tauriConf.includes('msSmartScreenProtection'));
});

test('UI-R4-L14: MCP arg quoting round-trips losslessly and secret key detection covers expanded patterns without matching PATH', () => {
  const cases = [
    ['-y', '@playwright/mcp@latest'],
    ['--dir', '/Users/Jane Doe/My Project'],
    ['--msg', `it's "quoted" \\ path`],
    ['--empty', ''],
  ];
  for (const args of cases) {
    assert.deepEqual(parseMcpArgs(formatMcpArgs(args)), args);
  }

  for (const secretKey of [
    'Authorization',
    'BEARER_HEADER',
    'SESSION_COOKIE',
    'MY_JWT_KEY',
    'GITHUB_PAT',
    'SENTRY_DSN',
    'DATABASE_URL',
    'AWS_CREDENTIAL',
    'OPENAI_API_KEY',
    'SSH_PRIVATE_KEY',
  ]) {
    assert.equal(looksLikeSecretKey(secretKey), true, `expected secret detection for ${secretKey}`);
  }
  for (const nonSecret of ['PATH', 'PYTHONPATH', 'NODE_ENV', 'PORT', 'LOG_LEVEL']) {
    assert.equal(looksLikeSecretKey(nonSecret), false, `unexpected secret match for ${nonSecret}`);
  }
});

test('UI-R4-H4, M-11 & OPS-08: ci-release.yml fails closed on release signing secrets, avoids argv passwords, and checks base PR script', () => {
  const workflowPath = path.resolve(import.meta.dirname, '../../.github/workflows/ci-release.yml');
  const yml = fs.readFileSync(workflowPath, 'utf8');
  assert.ok(yml.includes('git show "origin/${BASE_REF}:scripts/check-version-consistency.sh"'));
  assert.ok(!yml.includes('--password "${MD_APPLE_PASSWORD}"'), 'Apple password must not be passed in CLI argv');
  assert.ok(!yml.includes('--ks-pass "pass:'), 'Android keystore password must not be passed in CLI argv');
  assert.ok(!yml.includes('--ks-pass pass:android'), 'Hardcoded pass:android must not be used');
  assert.ok(yml.includes('--ks-pass env:MD_ANDROID_KEYSTORE_PASS'));
  assert.ok(yml.includes('--key-pass env:MD_ANDROID_KEY_PASS'));
  assert.ok(yml.includes('xcrun notarytool store-credentials'));
  assert.ok(yml.includes('if [[ -f /tmp/md_apple_signed ]]; then'));
  assert.ok(yml.includes('refusing to publish ad-hoc signed DMG'));
  assert.ok(yml.includes('refusing to publish APK signed with ephemeral keystore'));
});

test('UI-R4-H3, M-9 & L-15: Android native bridge enforces origin + document-start token, disables global cleartext, and sets VISIBILITY_PRIVATE', () => {
  const mainAct = fs.readFileSync(
    path.resolve(import.meta.dirname, '../src-tauri/android-overlay/app/src/main/java/dev/metrodeck/app/MainActivity.kt'),
    'utf8'
  );
  assert.ok(mainAct.includes('allowContentAccess = false'));
  assert.ok(mainAct.includes('addDocumentStartJavaScript'));
  assert.ok(mainAct.includes('isAuthorizedBridgeCall'));
  assert.ok(mainAct.includes('parseSafeHttpUri'));

  const netCfg = fs.readFileSync(
    path.resolve(import.meta.dirname, '../src-tauri/android-overlay/app/src/main/res/xml/network_security_config.xml'),
    'utf8'
  );
  assert.ok(netCfg.includes('<base-config cleartextTrafficPermitted="false">'));

  const liveSvc = fs.readFileSync(
    path.resolve(import.meta.dirname, '../src-tauri/android-overlay/app/src/main/java/dev/metrodeck/app/LiveStatusService.kt'),
    'utf8'
  );
  assert.ok(liveSvc.includes('NotificationCompat.VISIBILITY_PRIVATE'));
  assert.ok(!liveSvc.includes('NotificationCompat.VISIBILITY_PUBLIC'));
});

test('UI-R4-M8: signOutCloudSession and signOutAccount share full credential/storage wipe including BWS disconnect', () => {
  const appSrc = fs.readFileSync(path.resolve(import.meta.dirname, '../src/stores/app.ts'), 'utf8');
  const storageSrc = fs.readFileSync(path.resolve(import.meta.dirname, '../src/services/storage.ts'), 'utf8');
  const cloudStart = appSrc.indexOf('async function signOutCloudSession()');
  assert.ok(cloudStart > 0);
  const cloudBody = appSrc.slice(cloudStart, cloudStart + 700);
  assert.ok(cloudBody.includes('revokeDeviceSession('));
  assert.ok(cloudBody.includes('clearAllDeviceSessions()'));
  assert.ok(cloudBody.includes('enrolledDeviceOrigins.clear()'));
  assert.ok(cloudBody.includes('clearAllSignOutSensitiveState()'));
  assert.ok(appSrc.includes('bwsNativeDisconnect()'));

  assert.ok(storageSrc.includes('metrodeck.specflow.v1.'));
  assert.ok(storageSrc.includes('ae_draft:'));
  assert.ok(storageSrc.includes('ae_sdd_notepad_offline_vault_v1'));
  assert.ok(storageSrc.includes('ae_sdd_notepad_dispatches_v2'));
  assert.ok(storageSrc.includes('ae_device_sessions_v1'));
});

test('collectInfraCandidates prunes Docker and libvirt virtual bridge gateways when real endpoints exist', async () => {
  const { collectInfraCandidates, isLikelyVirtualBridgeUrl } = await import('../src/services/endpointRace.ts');
  assert.equal(isLikelyVirtualBridgeUrl('http://172.17.0.1:8420'), true);
  assert.equal(isLikelyVirtualBridgeUrl('http://172.24.0.1:8430'), true);
  assert.equal(isLikelyVirtualBridgeUrl('http://192.168.122.1:8430'), true);
  assert.equal(isLikelyVirtualBridgeUrl('http://192.168.50.95:8420'), false);
  assert.equal(isLikelyVirtualBridgeUrl('http://100.70.189.55:8420'), false);

  const candidates = collectInfraCandidates({
    id: 'homelab-1',
    name: 'homelab',
    mode: 'control_plane',
    endpoint: 'http://192.168.50.95:8430',
    endpoints: [
      { kind: 'lan', url: 'http://192.168.50.95:8430', priority: 10 },
      { kind: 'lan', url: 'http://192.168.122.1:8430', priority: 10 },
      { kind: 'lan', url: 'http://172.17.0.1:8430', priority: 10 },
      { kind: 'lan', url: 'http://172.22.0.1:8430', priority: 10 },
      { kind: 'tailscale', url: 'http://100.70.189.55:8430', priority: 20 },
    ],
    metadata: {
      daemon_endpoints:
        'http://192.168.50.95:8420,http://172.18.0.1:8420,http://172.29.0.1:8420,http://100.70.189.55:8420',
    },
  } as any);

  const urls = candidates.map((c) => c.url);
  assert.ok(urls.includes('http://192.168.50.95:8420'));
  assert.ok(urls.includes('http://100.70.189.55:8420'));
  assert.ok(!urls.some((u) => u.includes('172.') || u.includes('192.168.122.1')));
});
