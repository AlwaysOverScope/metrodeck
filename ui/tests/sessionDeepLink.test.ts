import test from 'node:test';
import assert from 'node:assert/strict';
import {
  isWorkRoutePath,
  normalizeSessionQueryParam,
  resolveSessionQueryDeepLink,
  stripQueryKey,
} from '../src/utils/sessionDeepLink.ts';
import {
  defaultSpecFlowState,
  defaultSpecMeta,
  isSpecFlowCoordinatorRole,
  resolveLiveDocumentOwner,
} from '../src/utils/specflow.ts';
import { mergeSpecFlowStateConflict } from '../src/utils/notesReconcile.ts';

test('resolveSessionQueryDeepLink selects matched session once and requests query strip', () => {
  const sessions = [
    { key: 'agent:a1', entityId: 'a1', clawtreeName: 'alpha' },
    { key: 'agent:b2', entityId: 'b2', clawtreeName: 'beta' },
  ];

  // 1. First navigation from SpecFlow "Open in Work" (?session=a1)
  const first = resolveSessionQueryDeepLink({
    routePath: '/',
    rawSessionParam: 'a1',
    lastConsumedParam: null,
    sessions,
  });
  assert.equal(first.matchKey, 'agent:a1');
  assert.equal(first.shouldStripQuery, true);
  assert.equal(first.nextConsumedParam, 'a1');

  // 2. If sessions list updates before router.replace finishes, it must NOT re-select a1
  const repeat = resolveSessionQueryDeepLink({
    routePath: '/',
    rawSessionParam: 'a1',
    lastConsumedParam: first.nextConsumedParam,
    sessions: [...sessions, { key: 'agent:c3', entityId: 'c3', clawtreeName: 'gamma' }],
  });
  assert.equal(repeat.matchKey, null);
  assert.equal(repeat.shouldStripQuery, true);
  assert.equal(repeat.nextConsumedParam, 'a1');

  // 3. Once query is stripped, lastConsumedParam resets so a later explicit jump works again
  const cleared = resolveSessionQueryDeepLink({
    routePath: '/',
    rawSessionParam: undefined,
    lastConsumedParam: repeat.nextConsumedParam,
    sessions,
  });
  assert.equal(cleared.matchKey, null);
  assert.equal(cleared.shouldStripQuery, false);
  assert.equal(cleared.nextConsumedParam, null);

  const secondJump = resolveSessionQueryDeepLink({
    routePath: '/',
    rawSessionParam: 'a1',
    lastConsumedParam: cleared.nextConsumedParam,
    sessions,
  });
  assert.equal(secondJump.matchKey, 'agent:a1');
  assert.equal(secondJump.shouldStripQuery, true);
});

test('resolveSessionQueryDeepLink ignores non-Work routes and preserves other query keys when stripping', () => {
  const sessions = [{ key: 'agent:a1', entityId: 'a1', clawtreeName: 'alpha' }];
  const onSpecFlow = resolveSessionQueryDeepLink({
    routePath: '/specflow',
    rawSessionParam: 'a1',
    lastConsumedParam: null,
    sessions,
  });
  assert.equal(onSpecFlow.matchKey, null);
  assert.equal(onSpecFlow.shouldStripQuery, false);

  assert.equal(isWorkRoutePath('/'), true);
  assert.equal(isWorkRoutePath('/work'), true);
  assert.equal(isWorkRoutePath('/specflow'), false);
  assert.equal(normalizeSessionQueryParam(['  a1  ']), 'a1');
  assert.deepEqual(stripQueryKey({ session: 'a1', project: 'p1' }, 'session'), {
    project: 'p1',
  });
});

test('resolveLiveDocumentOwner returns live assigned owner and ignores stopped/missing agents', () => {
  const agents = [
    { entity_id: 'ag-live', name: 'rust-owner', status: 'idle', role: 'worker' },
    { entity_id: 'ag-working', name: 'ui-owner', status: 'working', role: 'worker' },
    { entity_id: 'ag-stopped', name: 'old-owner', status: 'stopped', role: 'worker' },
    { entity_id: 'ag-coord', name: 'SpecFlow Coordinator', status: 'idle', role: 'specflow-coordinator' },
  ];

  assert.equal(resolveLiveDocumentOwner('ag-live', agents)?.name, 'rust-owner');
  assert.equal(resolveLiveDocumentOwner('ag-working', agents)?.name, 'ui-owner');
  assert.equal(resolveLiveDocumentOwner('ag-stopped', agents), null);
  assert.equal(resolveLiveDocumentOwner('ag-missing', agents), null);
  assert.equal(resolveLiveDocumentOwner(null, agents), null);
  assert.equal(isSpecFlowCoordinatorRole('specflow-coordinator'), true);
  assert.equal(isSpecFlowCoordinatorRole('worker'), false);
});

test('mergeSpecFlowStateConflict preserves local document owner assignment and explicit clears', () => {
  const server = defaultSpecFlowState();
  server.revision = 4;
  server.specs['Auth.md'] = {
    ...defaultSpecMeta(),
    owner_agent_id: 'ag-old',
    linked_agent_ids: ['ag-old'],
  };

  const localAssign = defaultSpecFlowState();
  localAssign.revision = 3;
  localAssign.specs['Auth.md'] = {
    ...defaultSpecMeta(),
    owner_agent_id: 'ag-new',
    linked_agent_ids: ['ag-new'],
  };
  const mergedAssign = mergeSpecFlowStateConflict(localAssign, server);
  assert.equal(mergedAssign.specs['Auth.md'].owner_agent_id, 'ag-new');
  assert.deepEqual(mergedAssign.specs['Auth.md'].linked_agent_ids, ['ag-old', 'ag-new']);

  const localClear = defaultSpecFlowState();
  localClear.revision = 3;
  localClear.specs['Auth.md'] = {
    ...defaultSpecMeta(),
    owner_agent_id: null,
    linked_agent_ids: [],
  };
  const mergedClear = mergeSpecFlowStateConflict(localClear, server);
  assert.equal(mergedClear.specs['Auth.md'].owner_agent_id, null);
});
