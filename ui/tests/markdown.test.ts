import test from 'node:test';
import assert from 'node:assert/strict';
import { renderMarkdown } from '../src/utils/markdown.ts';

test('renderMarkdown escapes raw HTML and blocks javascript: URLs (XSS hardening)', () => {
  const html = renderMarkdown(
    'Hello <script>alert(1)</script> [click](javascript:alert(2)) and [safe](https://metrodeck.app)'
  );
  assert.ok(!html.includes('<script>'), `raw script tag leaked: ${html}`);
  assert.ok(html.includes('&lt;script&gt;alert(1)&lt;/script&gt;'));
  assert.ok(!html.includes('href="javascript:'), `javascript: href leaked: ${html}`);
  assert.ok(html.includes('href="https://metrodeck.app"'));
  assert.ok(html.includes('rel="noopener noreferrer"'));
});

test('renderMarkdown renders inline code, blockquotes, and fenced code blocks safely', () => {
  const md = [
    'Inspect `crates/metrodeck-server/src/recovery.rs` and `<img onerror=alert(1)>`.',
    '',
    '> Quoted note with **bold** text',
    '',
    '```rust',
    'fn main() { println!("ok"); }',
    '```',
  ].join('\n');

  const html = renderMarkdown(md);
  assert.ok(html.includes('<code class="md-inline-code">crates/metrodeck-server/src/recovery.rs</code>'));
  assert.ok(html.includes('&lt;img onerror=alert(1)&gt;'));
  assert.ok(html.includes('<blockquote class="md-quote">'));
  assert.ok(html.includes('<strong>bold</strong>'));
  assert.ok(html.includes('<div class="md-code-lang mono">rust</div>'));
  assert.ok(html.includes('fn main()'));
  assert.ok(html.includes('class="md-code-copy-btn"'));
  assert.ok(html.includes('aria-label="Copy code"'));
});

test('renderMarkdown injects copy button into untagged and unclosed fenced code blocks but not inline canvas badges', () => {
  const html = renderMarkdown('```\necho hello\n```\n\n```canvas\n{"nodes":[]}\n```');
  const copyMatches = html.match(/class="md-code-copy-btn"/g) ?? [];
  assert.equal(copyMatches.length, 1);

  const unclosed = renderMarkdown('```ts\nconst x = 1;');
  assert.ok(unclosed.includes('class="md-code-copy-btn"'));
  assert.ok(unclosed.includes('const x = 1;'));
});
