import assert from 'node:assert/strict';
import test from 'node:test';

import {
  AGENT_ID_CLASS,
  describeAgentIdRefs,
  findAgentIdRefs,
  markAgentIdCandidates,
} from '../src/utils/agentIdRefs.ts';

/**
 * Recognising an agent_id in prose. The risk here is not missing one — it is decorating something
 * that is not one, so most of these are about what must be left alone.
 */

test('finds a real agent_id', () => {
  const refs = findAgentIdRefs('please ask panascais-data-cente-1-70bd666b to confirm');
  assert.deepEqual(
    refs.map((r) => r.id),
    ['panascais-data-cente-1-70bd666b']
  );
});

test('finds several, in order, with positions that slice back out', () => {
  const text = 'aos-1-c6d91491 and cindermoor-2-885ed009';
  const refs = findAgentIdRefs(text);
  assert.equal(refs.length, 2);
  for (const r of refs) {
    assert.equal(text.slice(r.start, r.end), r.id, 'positions must round-trip');
  }
  assert.deepEqual(
    refs.map((r) => r.id),
    ['aos-1-c6d91491', 'cindermoor-2-885ed009']
  );
});

test('ignores prose that merely contains dashes', () => {
  for (const s of [
    'the waiting-on-subagents status',
    'a well-known problem',
    'fix/session-cwd-never-fleet-root',
    'kebab-case-words-only',
  ]) {
    assert.deepEqual(findAgentIdRefs(s), [], s);
  }
});

test('ignores a suffix that is not exactly eight hex characters', () => {
  // Seven, nine, and non-hex: all near misses that must not be dressed up as references.
  for (const s of ['aos-1-c6d9149', 'aos-1-c6d914910', 'aos-1-c6d9149z']) {
    assert.deepEqual(findAgentIdRefs(s), [], s);
  }
});

test('a bare eight-hex token is not an id', () => {
  // A short git SHA on its own has no slug, so it cannot be mistaken for a session.
  assert.deepEqual(findAgentIdRefs('see commit c6d91491 for details'), []);
});

test('repeated calls do not leak regex state', () => {
  // A module-scoped /g regex reused across calls would skip matches on every other call.
  const text = 'aos-1-c6d91491';
  for (let i = 0; i < 3; i += 1) {
    assert.equal(findAgentIdRefs(text).length, 1, `call ${i}`);
  }
});

test('empty and absent input are handled', () => {
  assert.deepEqual(findAgentIdRefs(''), []);
  assert.deepEqual(findAgentIdRefs(undefined as unknown as string), []);
});

test('marking records only the id, never a name', () => {
  // The renderer's output is cached by source text and shared across messages, so embedding a
  // session name would let a cached render outlive the name it quoted.
  const html = markAgentIdCandidates('ping aos-1-c6d91491 now');
  assert.match(html, new RegExp(`<span class="${AGENT_ID_CLASS}" data-agent-id="aos-1-c6d91491">`));
  assert.match(html, /aos-1-c6d91491<\/span>/);
  assert.equal(html.includes('name'), false);
});

test('marking leaves surrounding text untouched', () => {
  const html = markAgentIdCandidates('before aos-1-c6d91491 after');
  assert.match(html, /^before <span/);
  assert.match(html, /<\/span> after$/);
});

test('marking is a no-op when there is nothing to mark', () => {
  const src = 'no identifiers here at all';
  assert.equal(markAgentIdCandidates(src), src);
});

test('an id inside an HTML attribute is left alone', () => {
  // File chips carry worktree paths, and a path can contain an agent_id. Rewriting it inside the
  // attribute would corrupt the markup instead of decorating anything.
  const html = markAgentIdCandidates(
    '<button class="md-file-chip" data-path="/ws/panascais-data-cente-1-70bd666b/main">chip</button>'
  );
  assert.equal(html.includes(AGENT_ID_CLASS), false, html);
  assert.match(html, /data-path="\/ws\/panascais-data-cente-1-70bd666b\/main"/);
});

test('an id in text is still marked when tags are present around it', () => {
  const html = markAgentIdCandidates('<strong>ping</strong> aos-1-c6d91491 <em>now</em>');
  assert.match(html, new RegExp(`<span class="${AGENT_ID_CLASS}" data-agent-id="aos-1-c6d91491">`));
  assert.match(html, /<strong>ping<\/strong>/);
});

test('an id inside a code span is marked, since it still names a session', () => {
  const html = markAgentIdCandidates('<code class="md-inline-code">aos-1-c6d91491</code>');
  assert.match(html, new RegExp(AGENT_ID_CLASS));
});

const SESSIONS: Record<string, { name: string; runtime: string; status: string }> = {
  'aos-1-c6d91491': { name: 'AOS Worker', runtime: 'claude', status: 'idle' },
  'panascais-data-cente-1-70bd666b': { name: 'DC Worker', runtime: 'agy', status: 'working' },
};
const lookup = (id: string) => SESSIONS[id] ?? null;

test('a draft reports what each id points at', () => {
  const hints = describeAgentIdRefs('ask panascais-data-cente-1-70bd666b to confirm', lookup);
  assert.equal(hints.length, 1);
  assert.equal(hints[0].id, 'panascais-data-cente-1-70bd666b');
  assert.equal(hints[0].resolved?.name, 'DC Worker');
  assert.equal(hints[0].resolved?.runtime, 'agy');
});

test('an id that resolves to nothing is reported, not hidden', () => {
  // The composer inverts the transcript's rule on purpose: this is the case worth surfacing,
  // because the writer is about to send it.
  const hints = describeAgentIdRefs('ping isolated-pops-deadbeef now', lookup);
  assert.equal(hints.length, 1);
  assert.equal(hints[0].resolved, null);
});

test('a repeated id is reported once, in first-seen order', () => {
  const hints = describeAgentIdRefs(
    'aos-1-c6d91491 then panascais-data-cente-1-70bd666b then aos-1-c6d91491',
    lookup
  );
  assert.deepEqual(
    hints.map((h) => h.id),
    ['aos-1-c6d91491', 'panascais-data-cente-1-70bd666b']
  );
});

test('a draft with no ids reports nothing', () => {
  assert.deepEqual(describeAgentIdRefs('just a normal message', lookup), []);
  assert.deepEqual(describeAgentIdRefs('', lookup), []);
});
