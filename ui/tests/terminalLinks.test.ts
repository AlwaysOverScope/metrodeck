import test from 'node:test';
import assert from 'node:assert/strict';
import {
  createTerminalLinkHandler,
  extractTerminalLinksForLine,
  type TerminalBufferLike,
} from '../src/utils/terminalLinks.ts';

function makeBuffer(rows: Array<{ text: string; isWrapped?: boolean }>): TerminalBufferLike {
  return {
    length: rows.length,
    getLine(y: number) {
      const row = rows[y];
      if (!row) return undefined;
      return {
        isWrapped: Boolean(row.isWrapped),
        translateToString(trimRight?: boolean) {
          return trimRight ? row.text.trimEnd() : row.text;
        },
      };
    },
  };
}

test('joins hard-wrapped multi-line Claude OAuth sign-in URLs from any hovered row', () => {
  const buf = makeBuffer([
    { text: "  Browser didn't open? Use the url below to sign in:" },
    { text: '' },
    {
      text: '  https://claude.ai/oauth/authorize?code=true&client_id=9d1c250a-e61b-44d9-88ed-5944d1962f5e&resp',
    },
    {
      text: '  onse_type=code&redirect_uri=https%3A%2F%2Fconsole.anthropic.com%2Foauth%2Fcode%2Fcallback&scope',
    },
    {
      text: '  =org%3Acreate_api_key+user%3Aprofile+user%3Ainference&code_challenge=abc123&code_challenge_meth',
    },
    { text: '  od=S256&state=xyz789' },
    { text: '' },
    { text: '  Paste code here if prompted >' },
  ]);

  const expected =
    'https://claude.ai/oauth/authorize?code=true&client_id=9d1c250a-e61b-44d9-88ed-5944d1962f5e&response_type=code&redirect_uri=https%3A%2F%2Fconsole.anthropic.com%2Foauth%2Fcode%2Fcallback&scope=org%3Acreate_api_key+user%3Aprofile+user%3Ainference&code_challenge=abc123&code_challenge_method=S256&state=xyz789';

  // Hovering ANY of rows 3..6 (1-based) returns the full untruncated URL spanning rows 3..6.
  for (const row of [3, 4, 5, 6]) {
    const links = extractTerminalLinksForLine(buf, row, 100);
    assert.equal(links.length, 1, `expected 1 link on row ${row}`);
    assert.equal(links[0].url, expected);
    assert.equal(links[0].startY, 3);
    assert.equal(links[0].startX, 3);
    assert.equal(links[0].endY, 6);
    assert.equal(links[0].endX, 22);
  }

  // Prose rows before/after do not match
  assert.equal(extractTerminalLinksForLine(buf, 1, 100).length, 0);
  assert.equal(extractTerminalLinksForLine(buf, 8, 100).length, 0);
});

test('joins hard-wrapped Google OAuth sign-in URLs inside TUI box borders', () => {
  const buf = makeBuffer([
    { text: '╭──────────────────────────────────────────────────────────────────────────────────────╮' },
    { text: '│  Sign in with Google:                                                                │' },
    { text: '│  https://accounts.google.com/o/oauth2/v2/auth?client_id=12345.apps.googleusercontent │' },
    { text: '│  .com&redirect_uri=http%3A%2F%2Flocalhost%3A8085%2F&response_type=code&scope=openid  │' },
    { text: '╰──────────────────────────────────────────────────────────────────────────────────────╯' },
  ]);

  const expected =
    'https://accounts.google.com/o/oauth2/v2/auth?client_id=12345.apps.googleusercontent.com&redirect_uri=http%3A%2F%2Flocalhost%3A8085%2F&response_type=code&scope=openid';

  const row3Links = extractTerminalLinksForLine(buf, 3, 88);
  const row4Links = extractTerminalLinksForLine(buf, 4, 88);
  assert.equal(row3Links.length, 1);
  assert.equal(row4Links.length, 1);
  assert.equal(row3Links[0].url, expected);
  assert.equal(row4Links[0].url, expected);
  assert.equal(row3Links[0].startY, 3);
  assert.equal(row3Links[0].endY, 4);
});

test('joins soft-wrapped URLs and stops cleanly at whitespace or separate URLs', () => {
  const buf = makeBuffer([
    { text: 'Open https://accounts.google.com/o/oauth2/v2/auth?client_id=abc&redirect_uri=http' },
    { text: '%3A%2F%2Flocalhost%3A8420%2Fcb then press enter', isWrapped: true },
    { text: 'https://claude.ai/login' },
    { text: 'https://accounts.google.com/signin' },
    { text: 'Visit https://metrodeck.app' },
    { text: 'Done.' },
  ]);

  const soft = extractTerminalLinksForLine(buf, 1, 81);
  assert.equal(soft.length, 1);
  assert.equal(
    soft[0].url,
    'https://accounts.google.com/o/oauth2/v2/auth?client_id=abc&redirect_uri=http%3A%2F%2Flocalhost%3A8420%2Fcb'
  );
  assert.equal(soft[0].startY, 1);
  assert.equal(soft[0].endY, 2);

  // Two distinct URLs on consecutive lines stay separate
  assert.equal(extractTerminalLinksForLine(buf, 3, 81)[0].url, 'https://claude.ai/login');
  assert.equal(extractTerminalLinksForLine(buf, 4, 81)[0].url, 'https://accounts.google.com/signin');

  // Short URL followed by "Done." must not glue "Done." onto the URL
  assert.equal(extractTerminalLinksForLine(buf, 5, 81)[0].url, 'https://metrodeck.app/');
});

test('OSC 8 linkHandler validates URLs and blocks unsafe schemes', () => {
  const opened: string[] = [];
  const handler = createTerminalLinkHandler((u) => opened.push(u));
  handler.activate({} as MouseEvent, 'https://accounts.google.com/o/oauth2/v2/auth?state=1');
  handler.activate({} as MouseEvent, 'javascript:alert(1)');
  handler.activate({} as MouseEvent, 'file:///etc/passwd');
  assert.deepEqual(opened, ['https://accounts.google.com/o/oauth2/v2/auth?state=1']);
});
