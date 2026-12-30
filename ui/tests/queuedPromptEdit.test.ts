import assert from 'node:assert/strict';
import test from 'node:test';
import { effectScope, nextTick, ref } from 'vue';

import { useQueuedPromptEdit } from '../src/composables/useQueuedPromptEdit.ts';

interface Item {
  id: string;
  prompt: string;
  command_id?: string;
}

const settle = async () => {
  for (let i = 0; i < 5; i += 1) await new Promise((r) => setImmediate(r));
  await nextTick();
};

function setup(items: Item[], over: { failSave?: boolean; failHold?: boolean } = {}) {
  const queue = ref<Item[]>(items);
  const text = ref('my draft');
  const session = ref('a');
  const editingId = ref<string | null>(null);
  const log: string[] = [];
  const gone: boolean[] = [];
  const focus: string[] = [];
  const scope = effectScope();
  const edit = scope.run(() =>
    useQueuedPromptEdit<Item>({
      editingId,
      stashedDraft: ref(''),
      text,
      queue: () => queue.value,
      scope: () => session.value,
      canHold: () => true,
      setHold: async (item, hold) => {
        log.push(`${hold ? 'hold' : 'release'} ${item.id}`);
        if (over.failHold) throw new Error('404');
      },
      save: async (item, next) => {
        log.push(`save ${item.id} ${next}`);
        if (over.failSave) return false;
        queue.value = queue.value.map((q) => (q.id === item.id ? { ...q, prompt: next } : q));
        return true;
      },
      remove: async (item) => {
        log.push(`remove ${item.id}`);
        queue.value = queue.value.filter((q) => q.id !== item.id);
      },
      focus: (where) => focus.push(where),
      onGone: (kept) => gone.push(kept),
    })
  )!;
  return { queue, text, session, editingId, log, gone, focus, edit, stop: () => scope.stop() };
}

const three = () => [
  { id: 'q1', prompt: 'one' },
  { id: 'q2', prompt: 'two' },
  { id: 'q3', prompt: 'three' },
];

test('editing takes over the prompt box, pauses the message, and hands the draft back on save', async () => {
  const t = setup(three());
  await t.edit.begin(t.queue.value[0]);
  await settle();
  assert.equal(t.text.value, 'one');
  assert.equal(t.edit.holdState.value, 'paused');
  t.text.value = 'one, better';
  assert.equal(await t.edit.save(), true);
  await settle();
  // Saving is what releases it, so there is no separate release to race with.
  assert.deepEqual(t.log, ['hold q1', 'save q1 one, better']);
  assert.equal(t.text.value, 'my draft');
  assert.equal(t.editingId.value, null);
  assert.equal(t.focus.at(-1), 'closed');
  t.stop();
});

test('cancelling releases the message unchanged', async () => {
  const t = setup(three());
  await t.edit.begin(t.queue.value[1]);
  t.text.value = 'changed my mind';
  t.edit.cancel();
  await settle();
  assert.equal(t.log.at(-1), 'release q2');
  assert.equal(t.queue.value[1].prompt, 'two');
  assert.equal(t.text.value, 'my draft');
  t.stop();
});

test('the edit stays on its own message while the queue moves around it', async () => {
  const t = setup(three());
  await t.edit.begin(t.queue.value[1]);
  t.queue.value = [t.queue.value[1], t.queue.value[2], { id: 'q4', prompt: 'four' }];
  await settle();
  assert.equal(t.edit.label.value, '1 of 3');
  t.text.value = 'two, better';
  await t.edit.save();
  assert.ok(t.log.includes('save q2 two, better'));
  t.stop();
});

test('if the message is sent mid-edit, the edit is kept as a draft along with the old one', async () => {
  const t = setup(three(), { failHold: true });
  await t.edit.begin(t.queue.value[0]);
  await settle();
  assert.equal(t.edit.holdState.value, 'off');
  t.text.value = 'one, better';
  t.queue.value = t.queue.value.slice(1);
  await settle();
  assert.equal(t.text.value, 'one, better\n\nmy draft');
  assert.deepEqual(t.gone, [true]);
  assert.equal(t.focus.at(-1), 'closed');
  t.stop();
});

test('a failed save keeps the editor open, with the text intact and the message paused again', async () => {
  const t = setup(three(), { failSave: true });
  await t.edit.begin(t.queue.value[0]);
  t.text.value = 'one, better';
  assert.equal(await t.edit.save(), false);
  await settle();
  assert.equal(t.editingId.value, 'q1');
  assert.equal(t.text.value, 'one, better');
  assert.equal(t.edit.holdState.value, 'paused');
  t.stop();
});

test('switching session releases the message and leaves the new session composer alone', async () => {
  const t = setup(three());
  await t.edit.begin(t.queue.value[0]);
  await settle();
  t.text.value = 'half an edit';
  t.session.value = 'b';
  t.queue.value = [];
  t.text.value = 'draft of b';
  await settle();
  assert.equal(t.text.value, 'draft of b');
  assert.deepEqual(t.gone, []);
  assert.equal(t.log.at(-1), 'release q1');
  t.stop();
});

test('arrows browse the queue until something is changed, then only move the caret', async () => {
  const t = setup(three());
  assert.equal(t.edit.step('older'), true);
  assert.equal(t.text.value, 'three');
  assert.equal(t.edit.step('older'), true);
  assert.equal(t.text.value, 'two');
  t.text.value = 'two, better';
  assert.equal(t.edit.step('older'), false);
  assert.equal(t.text.value, 'two, better');
  t.stop();
});

test('an optimistic entry that gets its real id keeps the edit open and becomes pausable', async () => {
  const t = setup([{ id: 'opt-q-1', prompt: 'hi', command_id: 'c1' }]);
  await t.edit.begin(t.queue.value[0]);
  t.text.value = 'hi there';
  t.queue.value = [{ id: 'q9', prompt: 'hi', command_id: 'c1' }];
  await settle();
  assert.equal(t.editingId.value, 'q9');
  assert.equal(t.text.value, 'hi there');
  assert.equal(t.log.at(-1), 'hold q9');
  t.stop();
});

test('emptying the box removes the message', async () => {
  const t = setup(three());
  await t.edit.begin(t.queue.value[2]);
  t.text.value = '  ';
  assert.equal(await t.edit.save(), true);
  assert.equal(t.log.at(-1), 'remove q3');
  assert.deepEqual(t.gone, []);
  assert.equal(t.text.value, 'my draft');
  t.stop();
});
