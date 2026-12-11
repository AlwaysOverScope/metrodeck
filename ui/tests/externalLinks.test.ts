import assert from 'node:assert/strict';
import test from 'node:test';

import { externalLinkToOpen } from '../src/utils/externalLinks.ts';

/**
 * Deciding which clicks the app opens itself.
 *
 * `target="_blank"` does nothing in the desktop webview, so those links were dead. The fix is
 * delegated from the document, which means this predicate guards every click in the app — being
 * too eager here would hijack internal navigation, and too shy leaves the links broken.
 */

const blank = (href: string) => ({ href, target: '_blank' });

// ── what gets taken over ────────────────────────────────────────────────────

test('a new-window link to an http url is opened by the app', () => {
  assert.equal(
    externalLinkToOpen(blank('https://github.com/AlwaysOverScope/metrodeck/pull/81')),
    'https://github.com/AlwaysOverScope/metrodeck/pull/81'
  );
});

test('the url handed on is the normalised one, not the raw attribute', () => {
  // `safeHttpUrl` round-trips through `new URL`, so a bare origin comes back with its path. That
  // is the value the OS opener receives, and pinning it here stops someone "fixing" the guard
  // into returning the raw string — which would also drop its scheme check.
  assert.equal(externalLinkToOpen(blank('http://example.com')), 'http://example.com/');
});

test('keyboard activation is handled, since it reports no button', () => {
  assert.ok(externalLinkToOpen({ ...blank('https://example.com'), button: undefined }));
});

test('target matching tolerates case and padding', () => {
  // Hand-written markup and generated markup do not agree on either.
  assert.ok(externalLinkToOpen({ href: 'https://example.com', target: ' _BLANK ' }));
});

// ── what is left alone ──────────────────────────────────────────────────────

test('a link targeting the current document is internal navigation', () => {
  // The app is a SPA: hijacking these would break router links and in-page anchors.
  for (const target of [null, undefined, '', '_self', '_parent', '_top', 'someframe']) {
    assert.equal(externalLinkToOpen({ href: 'https://example.com', target }), null, String(target));
  }
});

test('a click another handler already claimed is not double-handled', () => {
  // `AeMarkdown` hands off to the in-app browser on Android, and a file chip opens an editor.
  // Both call `preventDefault`, and both would otherwise ALSO open a second window here.
  assert.equal(
    externalLinkToOpen({ ...blank('https://example.com'), defaultPrevented: true }),
    null
  );
});

test('non-primary buttons are left to the platform', () => {
  for (const button of [1, 2, 3]) {
    assert.equal(externalLinkToOpen({ ...blank('https://example.com'), button }), null, `button ${button}`);
  }
});

test('only http and https are ever handed to the OS opener', () => {
  // This is the one that matters: the URL goes to a shell-level open, so a `javascript:` or
  // `file:` href reaching it would be handing arbitrary local execution to a chat message.
  for (const href of [
    'javascript:alert(1)',
    'file:///etc/passwd',
    'data:text/html,<script>alert(1)</script>',
    'vbscript:msgbox(1)',
    'about:blank',
    'mailto:someone@example.com',
  ]) {
    assert.equal(externalLinkToOpen(blank(href)), null, href);
  }
});

test('a missing or empty href is not an external link', () => {
  for (const href of [null, undefined, '', '   ']) {
    assert.equal(externalLinkToOpen({ href, target: '_blank' }), null, JSON.stringify(href));
  }
});

test('a relative href is left alone rather than guessed at', () => {
  for (const href of ['/work', './thing', '../up', '#section']) {
    assert.equal(externalLinkToOpen(blank(href)), null, href);
  }
});
