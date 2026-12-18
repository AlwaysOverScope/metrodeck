import assert from 'node:assert/strict';
import test from 'node:test';

import { normalizeMockPath, routeMockRequest } from '../src/mock/router.ts';

/**
 * The mock preview serves the real UI against canned data.
 *
 * The property that matters most is the one that is easy to get wrong in the comfortable
 * direction: an unmatched route must **fail loudly**, not return a plausible empty success. A
 * mock that answers everything with `{}` produces a UI that looks like it works and is wrong in
 * ways nobody can see.
 */

test('an unmatched route 404s and names itself', () => {
  const res = routeMockRequest('GET', '/api/v1/something-nobody-mocked');
  assert.equal(res.status, 404);
  assert.match(JSON.stringify(res.body), /No mock fixture for GET/);
});

test('core collections come back in the shape the UI expects', () => {
  for (const [path, key] of [
    ['/api/v1/projects', 'projects'],
    ['/api/v1/agents', 'agents'],
  ] as const) {
    const res = routeMockRequest('GET', path);
    assert.equal(res.status, 200, path);
    const body = res.body as Record<string, unknown[]>;
    assert.ok(Array.isArray(body[key]), `${path} → ${key}`);
    assert.ok(body[key].length > 0, `${path} should not be empty`);
  }
});

test('a transcript returns paginated fields, not a bare array', () => {
  // The UI merges windows; a response missing `total_count` silently breaks that merge.
  const res = routeMockRequest('GET', '/api/v1/agents/agent-ui-ux/transcript?limit=75');
  const body = res.body as Record<string, unknown>;
  assert.ok(Array.isArray(body.messages));
  assert.equal(typeof body.total_count, 'number');
  assert.equal(body.has_more, false);
});

test('the queue has items so the tray is visible to judge', () => {
  const body = routeMockRequest('GET', '/api/v1/agents/agent-ui-ux/queue').body as {
    items: unknown[];
  };
  assert.ok(body.items.length >= 2);
});

test('writes are accepted and discarded', () => {
  // The preview is for looking at the UI. A write that appeared to persist and then vanished on
  // reload would be more confusing than one that plainly does nothing.
  for (const verb of ['POST', 'PATCH', 'DELETE', 'PUT']) {
    const res = routeMockRequest(verb, '/api/v1/agents/agent-ui-ux/prompt');
    assert.equal(res.status, 200, verb);
    assert.equal((res.body as { mocked: boolean }).mocked, true, verb);
  }
});

test('health answers so the app does not open in a disconnected state', () => {
  assert.equal(routeMockRequest('GET', '/healthz').status, 200);
});

test('query strings and trailing slashes do not change the route', () => {
  assert.equal(normalizeMockPath('http://x/api/v1/agents?limit=10'), '/api/v1/agents');
  assert.equal(normalizeMockPath('/api/v1/agents/'), '/api/v1/agents');
  assert.equal(routeMockRequest('GET', '/api/v1/agents/?x=1').status, 200);
});

test('every fixture session carries the fields the rail sorts and groups by', () => {
  // A missing `host_id` collapses the rail to one folder; a missing `created_at` changes the
  // seed order. Both would make the preview misrepresent the real layout.
  const agents = (routeMockRequest('GET', '/api/v1/agents').body as { agents: Record<string, unknown>[] })
    .agents;
  for (const a of agents) {
    for (const field of ['entity_id', 'name', 'host_id', 'status', 'runtime', 'created_at']) {
      assert.ok(a[field] !== undefined, `${String(a.entity_id)} missing ${field}`);
    }
  }
});

test('the fixture covers more than one status and more than one host', () => {
  // The whole reason to have fixtures rather than an empty daemon: the states that are hard to
  // reproduce on demand are the ones a layout change most often breaks.
  const agents = (routeMockRequest('GET', '/api/v1/agents').body as { agents: Record<string, string>[] })
    .agents;
  assert.ok(new Set(agents.map((a) => a.status)).size >= 4, 'too few distinct statuses');
  assert.ok(new Set(agents.map((a) => a.host_id)).size >= 2, 'rail needs more than one folder');
  assert.ok(new Set(agents.map((a) => a.runtime)).size >= 3, 'runtimes render differently');
});
