import assert from 'node:assert/strict';
import test from 'node:test';

import {
  correlateTranscript,
  formatChatTime,
  parseUserMessageParts,
  summarizeActivityCalls,
  unwrapClaudePastedContentTags,
} from '../src/utils/chatMessage.ts';

const BASE = 'http://homelab:8420';

test('parseUserMessageParts lifts [Attached image:] lines out of the visible text', () => {
  const parsed = parseUserMessageParts(
    'look at this\n[Attached image: /srv/uploads/abc123/shot.png]\nand tell me why',
    undefined,
    BASE
  );
  assert.equal(parsed.text, 'look at this\nand tell me why');
  assert.equal(parsed.images.length, 1);
  assert.equal(parsed.images[0].name, 'shot.png');
  // `uploads/<id>/<file>` becomes an attachments URL rather than a raw disk path.
  assert.equal(
    parsed.images[0].url,
    `${BASE}/api/v1/attachments/abc123/shot.png`
  );
});

test('parseUserMessageParts leaves a path it cannot map as-is', () => {
  const parsed = parseUserMessageParts('[Attached image: /tmp/loose.png]', undefined, BASE);
  assert.equal(parsed.text, '');
  assert.equal(parsed.images[0].url, '/tmp/loose.png');
});

test('parseUserMessageParts passes data: and absolute URLs straight through', () => {
  const parsed = parseUserMessageParts('hi', ['data:image/png;base64,AAA', 'https://x/y.png'], BASE);
  assert.equal(parsed.images[0].url, 'data:image/png;base64,AAA');
  assert.equal(parsed.images[0].name, 'image-1.png');
  assert.equal(parsed.images[1].url, 'https://x/y.png');
});

test('parseUserMessageParts prefixes the base URL onto relative attachment paths', () => {
  const parsed = parseUserMessageParts('hi', ['/files/a.png'], BASE);
  assert.equal(parsed.images[0].url, `${BASE}/files/a.png`);
});

test('parseUserMessageParts deduplicates the same attachment', () => {
  const parsed = parseUserMessageParts(
    '[Attached image: /srv/uploads/id/a.png]\n[Attached image: /srv/uploads/id/a.png]',
    undefined,
    BASE
  );
  assert.equal(parsed.images.length, 1);
});

test('parseUserMessageParts tolerates an empty base URL (Android on a local daemon)', () => {
  const parsed = parseUserMessageParts('hi', ['/files/a.png'], '');
  assert.equal(parsed.images[0].url, '/files/a.png');
});

test('summarizeActivityCalls counts tools and names the most frequent', () => {
  assert.equal(
    summarizeActivityCalls([
      { name: 'Bash', summary: '' },
      { name: 'Read', summary: '' },
      { name: 'Bash', summary: '' },
    ]),
    '3 tools · 2 Bash, Read'
  );
});

test('summarizeActivityCalls singularises a lone tool', () => {
  assert.equal(summarizeActivityCalls([{ name: 'Read', summary: '' }]), '1 tool · Read');
});

test('summarizeActivityCalls reports thinking when there are no tool calls', () => {
  assert.equal(summarizeActivityCalls([], true), 'Thought process');
  // Without thoughts either, it must not claim a thought process.
  assert.equal(summarizeActivityCalls([], false), '0 tools');
});

test('formatChatTime returns empty string rather than throwing on junk', () => {
  assert.equal(formatChatTime('not-a-date'), '');
});

test('correlateTranscript renders consecutive Inbox Q&A answers as separate overlay cards', () => {
  const { items } = correlateTranscript([
    {
      id: 'u1',
      role: 'user',
      text: '[User answered your question "First question?"]: First answer',
    },
    {
      id: 'u2',
      role: 'user',
      text: '[User answered your question "You said "anecdotes" — clarify?"]: Second answer',
    },
    {
      id: 'u3',
      role: 'user',
      text: '[User answered your question "Q3"]: A3\n\n[User answered your question "Q4"]: A4',
    },
  ]);

  assert.equal(items.length, 4);
  assert.equal(items[0].specialMessage?.kind, 'approval_answer');
  assert.equal(items[0].specialMessage?.title, 'First question?');
  assert.equal(items[1].specialMessage?.kind, 'approval_answer');
  assert.equal(items[1].specialMessage?.title, 'You said "anecdotes" — clarify?');
  assert.equal(items[2].id, 'u3');
  assert.equal(items[2].specialMessage?.title, 'Q3');
  assert.equal(items[3].id, 'u3#seg-1');
  assert.equal(items[3].specialMessage?.title, 'Q4');
});

test('unwrapClaudePastedContentTags and parseUserMessageParts strip Claude pasted_content wrappers', () => {
  assert.equal(
    unwrapClaudePastedContentTags('<pasted_content id="c103">fix the bug</pasted_content id="c103">'),
    'fix the bug'
  );
  assert.equal(
    unwrapClaudePastedContentTags(
      'Before <pasted_content id="a1b2">part 1</pasted_content id="a1b2"> middle <pasted_content id="c3d4">part 2</pasted_content>'
    ),
    'Before part 1 middle part 2'
  );
  const parsed = parseUserMessageParts(
    '<pasted_content id="c103">check this screenshot\n[Attached image: /srv/uploads/abc123/shot.png]</pasted_content id="c103">',
    undefined,
    BASE
  );
  assert.equal(parsed.text, 'check this screenshot');
  assert.equal(parsed.images.length, 1);
  assert.equal(parsed.images[0].name, 'shot.png');
});
