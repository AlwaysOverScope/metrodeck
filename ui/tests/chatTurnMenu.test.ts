import assert from 'node:assert/strict';
import test from 'node:test';

import { buildChatTurnMenu, quoteExcerpt } from '../src/utils/chatTurnMenu.ts';

/**
 * Contract for the turn right-click menu now shared by the Work and SpecFlow chat panes.
 *
 * These pin WHICH entries appear for a given turn and what their actions do to the composer,
 * because that is what differs between a pane that has a queue/composer and one that does not —
 * and getting it wrong means either a dead menu entry or a silently missing capability.
 */

const turn = (over: Partial<Parameters<typeof buildChatTurnMenu>[0]> = {}) => ({
  id: 't1',
  role: 'assistant',
  text: 'the parser is wrong',
  ...over,
});

function composerSpy(initial = '') {
  let value = initial;
  return {
    composer: { get: () => value, set: (next: string) => { value = next; } },
    read: () => value,
  };
}

const copyNoop = () => {};

// ── which entries appear ────────────────────────────────────────────────────

test('an assistant reply offers copy and quote, titled with the runtime', () => {
  const menu = buildChatTurnMenu(turn(), {
    agentLabel: 'claude-opus',
    copy: copyNoop,
    composer: composerSpy().composer,
  });
  assert.ok(menu);
  assert.deepEqual(menu!.items.map((i) => i.id), ['copy-msg', 'quote-reply']);
  assert.equal(menu!.items[0].label, 'Copy Response');
  assert.equal(menu!.title, 'claude-opus');
});

test('your own prompt is reused verbatim rather than quoted back at the agent', () => {
  const menu = buildChatTurnMenu(turn({ role: 'user', text: 'run the tests' }), {
    copy: copyNoop,
    composer: composerSpy().composer,
  });
  assert.deepEqual(menu!.items.map((i) => i.id), ['copy-msg', 'reuse-prompt']);
  assert.equal(menu!.items[0].label, 'Copy Message');
  assert.equal(menu!.title, 'Message');
});

test('a view with no composer still gets copy, and no entry that would do nothing', () => {
  const menu = buildChatTurnMenu(turn(), { copy: copyNoop });
  assert.deepEqual(menu!.items.map((i) => i.id), ['copy-msg']);
});

test('the work log entry only appears when there is activity to expand', () => {
  const ctx = { copy: copyNoop, toggleActivity: () => {} };
  assert.deepEqual(
    buildChatTurnMenu(turn(), ctx)!.items.map((i) => i.id),
    ['copy-msg'],
    'a plain reply has no work log'
  );
  assert.ok(
    buildChatTurnMenu(turn({ calls: [{ name: 'Read' }] }), ctx)!.items.some(
      (i) => i.id === 'toggle-worklog'
    )
  );
  assert.ok(
    buildChatTurnMenu(turn({ thoughts: ['hmm'] }), ctx)!.items.some(
      (i) => i.id === 'toggle-worklog'
    ),
    'reasoning alone is still a work log'
  );
});

test('the work log entry names the direction it will move', () => {
  const base = { copy: copyNoop, toggleActivity: () => {} };
  const item = turn({ calls: [{ name: 'Read' }] });
  const collapsed = buildChatTurnMenu(item, { ...base, isActivityExpanded: () => false });
  const expanded = buildChatTurnMenu(item, { ...base, isActivityExpanded: () => true });
  assert.equal(collapsed!.items.at(-1)!.label, 'Expand Work Log');
  assert.equal(expanded!.items.at(-1)!.label, 'Collapse Work Log');
});

test('a user turn never offers a work log even when the data carries one', () => {
  // Tool calls attached to a user message would be a data bug; offering to expand them would
  // open an empty group.
  const menu = buildChatTurnMenu(turn({ role: 'user', text: 'hi', calls: [{ name: 'Read' }] }), {
    copy: copyNoop,
    toggleActivity: () => {},
  });
  assert.ok(!menu!.items.some((i) => i.id === 'toggle-worklog'));
});

// ── queued prompts ──────────────────────────────────────────────────────────

test('a queued prompt that is still in the tray offers edit and revoke', () => {
  const queued = { id: 'q1', prompt: 'run the tests' };
  const menu = buildChatTurnMenu(turn({ role: 'user', text: 'run the tests', queued: true }), {
    copy: copyNoop,
    findQueued: () => queued,
    editQueued: () => {},
    revokeQueued: () => {},
  });
  assert.deepEqual(menu!.items.map((i) => i.id), ['copy-msg', 'edit-queued', 'revoke-queued']);
  assert.equal(menu!.items.at(-1)!.danger, true, 'revoke is destructive and must read as such');
});

test('a sent prompt offers nothing queue-related, even if the text still matches a queue entry', () => {
  // Without the `queued` flag this bubble is already delivered; revoking would hit an unrelated
  // queue entry that happens to share its text.
  const menu = buildChatTurnMenu(turn({ role: 'user', text: 'run the tests' }), {
    copy: copyNoop,
    findQueued: () => ({ id: 'q1', prompt: 'run the tests' }),
    editQueued: () => {},
    revokeQueued: () => {},
  });
  assert.ok(!menu!.items.some((i) => i.id.endsWith('-queued')));
});

test('a queued bubble with no matching tray entry offers no stale actions', () => {
  const menu = buildChatTurnMenu(turn({ role: 'user', text: 'already ran', queued: true }), {
    copy: copyNoop,
    findQueued: () => null,
    editQueued: () => {},
    revokeQueued: () => {},
  });
  assert.deepEqual(menu!.items.map((i) => i.id), ['copy-msg']);
});

test('edit and revoke act on the matched queue entry, not on the bubble text', () => {
  const queued = { id: 'q7', prompt: 'run the tests' };
  const edited: unknown[] = [];
  const revoked: unknown[] = [];
  const menu = buildChatTurnMenu(turn({ role: 'user', text: 'run the tests', queued: true }), {
    copy: copyNoop,
    findQueued: () => queued,
    editQueued: (q) => edited.push(q),
    revokeQueued: (q) => revoked.push(q),
  });
  menu!.items.find((i) => i.id === 'edit-queued')!.action();
  menu!.items.find((i) => i.id === 'revoke-queued')!.action();
  assert.deepEqual(edited, [queued]);
  assert.deepEqual(revoked, [queued]);
});

// ── structured cards ────────────────────────────────────────────────────────

test('a structured card copies its body and is titled with its badge', () => {
  const copied: Array<[string, string]> = [];
  const menu = buildChatTurnMenu(
    turn({
      role: 'user',
      text: '[MetroDeck Code Review APPROVED] raw wire text',
      specialMessage: { badge: 'Code Review', body: 'Approved on branch feat/x' },
    }),
    { copy: (t, l) => copied.push([t, l]) }
  );
  assert.equal(menu!.title, 'Code Review');
  assert.equal(menu!.items[0].label, 'Copy Code Review');
  menu!.items[0].action();
  assert.deepEqual(copied, [['Approved on branch feat/x', 'Code Review']]);
});

test('an injected card is quoted, not reused — it was never the user typing', () => {
  const menu = buildChatTurnMenu(
    turn({
      role: 'user',
      text: 'raw',
      specialMessage: { badge: 'Code Review', body: 'Approved' },
    }),
    { copy: copyNoop, composer: composerSpy().composer }
  );
  assert.deepEqual(menu!.items.map((i) => i.id), ['copy-msg', 'quote-reply']);
});

test('a card with an empty body falls back to the raw text so copy is never blank', () => {
  const copied: string[] = [];
  const menu = buildChatTurnMenu(
    turn({ role: 'user', text: 'raw wire text', specialMessage: { badge: 'Goal', body: '' } }),
    { copy: (t) => copied.push(t) }
  );
  menu!.items[0].action();
  assert.deepEqual(copied, ['raw wire text']);
});

// ── composer actions ────────────────────────────────────────────────────────

test('quoting appends below whatever is already typed instead of replacing it', () => {
  const spy = composerSpy('my half-written follow-up');
  const menu = buildChatTurnMenu(turn({ text: 'line one\nline two' }), {
    copy: copyNoop,
    composer: spy.composer,
  });
  menu!.items.find((i) => i.id === 'quote-reply')!.action();
  assert.equal(spy.read(), 'my half-written follow-up\n\n> line one\n> line two\n\n');
});

test('quoting into an empty composer leaves no leading blank lines', () => {
  const spy = composerSpy();
  const menu = buildChatTurnMenu(turn({ text: 'hello' }), {
    copy: copyNoop,
    composer: spy.composer,
  });
  menu!.items.find((i) => i.id === 'quote-reply')!.action();
  assert.equal(spy.read(), '> hello\n\n');
});

test('reuse appends the prompt on its own line', () => {
  const spy = composerSpy('and also');
  const menu = buildChatTurnMenu(turn({ role: 'user', text: 'run the tests' }), {
    copy: copyNoop,
    composer: spy.composer,
  });
  menu!.items.find((i) => i.id === 'reuse-prompt')!.action();
  assert.equal(spy.read(), 'and also\nrun the tests');
});

test('quoteExcerpt caps the quote so one long reply cannot bury the composer', () => {
  const quoted = quoteExcerpt(Array.from({ length: 30 }, (_, i) => `line ${i}`).join('\n'));
  assert.equal(quoted.split('\n').length, 6);
  assert.ok(quoted.split('\n').every((l) => l.startsWith('> ')));
});

// ── attachments, extras and edges ───────────────────────────────────────────

test('a user bubble copies its resolved text, not the attachment markers', () => {
  const copied: string[] = [];
  const menu = buildChatTurnMenu(
    turn({ role: 'user', text: 'look at this\n[Attached image: a.png]', images: ['a.png'] }),
    { copy: (t) => copied.push(t), userText: (t) => t.text.split('\n')[0] }
  );
  menu!.items[0].action();
  assert.deepEqual(copied, ['look at this']);
});

test('view-specific extras come last and are separated from the shared entries', () => {
  const menu = buildChatTurnMenu(turn(), {
    copy: copyNoop,
    extraItems: [{ id: 'open-in-work', label: 'Open Session in Work', action: () => {} }],
  });
  assert.deepEqual(menu!.items.map((i) => i.id), ['copy-msg', 'open-in-work']);
  assert.equal(menu!.items.at(-1)!.separatorBefore, true);
});

test('an extra is still offered when the turn itself has nothing to copy', () => {
  const menu = buildChatTurnMenu(turn({ text: '' }), {
    copy: copyNoop,
    extraItems: [{ id: 'open-in-work', label: 'Open Session in Work', action: () => {} }],
  });
  assert.deepEqual(menu!.items.map((i) => i.id), ['open-in-work']);
  assert.equal(menu!.items[0].separatorBefore, false, 'nothing precedes it to separate from');
});

test('a turn with nothing to offer yields no menu at all', () => {
  // An empty popover would appear over the message and swallow the next click.
  assert.equal(buildChatTurnMenu(turn({ text: '' }), { copy: copyNoop }), null);
});

test('an empty assistant turn that has a work log still gets a menu', () => {
  const menu = buildChatTurnMenu(turn({ text: '', calls: [{ name: 'Bash' }] }), {
    copy: copyNoop,
    toggleActivity: () => {},
  });
  assert.deepEqual(menu!.items.map((i) => i.id), ['toggle-worklog']);
  assert.equal(menu!.items[0].separatorBefore, false);
});

test('the title falls back to a generic label when the runtime is unknown', () => {
  for (const agentLabel of [undefined, null, '']) {
    assert.equal(buildChatTurnMenu(turn(), { agentLabel, copy: copyNoop })!.title, 'Assistant');
  }
});
