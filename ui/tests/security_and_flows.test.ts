import test from 'node:test';
import assert from 'node:assert/strict';
import {
  extractLoopbackRedirectTarget,
  shouldRequestRemoteOAuthClient,
} from '../src/utils/oauthHelpers.ts';
import { classifyExternalExtensionSource } from '../src/utils/extensionSource.ts';
import { renderMarkdown } from '../src/utils/markdown.ts';
import {
  formatServerSwitchConfirmMessage,
  isExpectedOAuthCallbackOrigin,
  safeHttpUrl,
  safePreviewIframeUrl,
  safeVsCodeIframeUrl,
  safeVsCodeUri,
  sanitizeShellHostName,
  stripAnsiControlSequences,
} from '../src/utils/urlSafety.ts';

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
