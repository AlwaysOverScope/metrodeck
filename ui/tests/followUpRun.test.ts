import assert from 'node:assert/strict';
import test from 'node:test';
import { createFollowUpRun } from '../src/utils/followUpRun.ts';

type Options = { silent: boolean };

function setup() {
  const runs: Options[] = [];
  const followUp = createFollowUpRun<Options, number>(
    async (options) => runs.push(options),
    (a, b) => ({ silent: a.silent && b.silent })
  );
  return { runs, followUp };
}

function deferred() {
  let resolve!: () => void;
  let reject!: (err: Error) => void;
  const promise = new Promise<void>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

test('a request made during a run waits for a fresh run', async () => {
  const { runs, followUp } = setup();
  const current = deferred();
  const result = followUp(current.promise, { silent: true });
  await Promise.resolve();
  assert.equal(runs.length, 0);
  current.resolve();
  assert.equal(await result, 1);
});

test('several requests during one run share one follow-up with merged options', async () => {
  const { runs, followUp } = setup();
  const current = deferred();
  const results = [true, false, true].map((silent) => followUp(current.promise, { silent }));
  current.resolve();
  assert.deepEqual(await Promise.all(results), [1, 1, 1]);
  assert.deepEqual(runs, [{ silent: false }]);
});

test('the follow-up still runs when the current run fails, and a later request queues again', async () => {
  const { runs, followUp } = setup();
  const first = deferred();
  const a = followUp(first.promise, { silent: true });
  first.reject(new Error('offline'));
  await a;
  await followUp(Promise.resolve(), { silent: true });
  assert.equal(runs.length, 2);
});
