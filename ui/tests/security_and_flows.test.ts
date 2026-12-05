import test from 'node:test';
import assert from 'node:assert/strict';
import {
  extractLoopbackRedirectTarget,
  shouldRequestRemoteOAuthClient,
} from '../src/utils/oauthHelpers.ts';
import { classifyExternalExtensionSource } from '../src/utils/extensionSource.ts';
import { renderMarkdown } from '../src/utils/markdown.ts';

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
