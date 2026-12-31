import assert from 'node:assert/strict';
import test from 'node:test';
import {
  countOtherProjectsPendingApprovals,
  isAlwaysVisibleApproval,
  matchesApprovalProjectScope,
  matchesInboxKindFilter,
  type ApprovalScopeLike,
} from '../src/utils/approvalScope.ts';

/**
 * Guards the Inbox & badge visibility invariants:
 * 1. Badges and Inbox list share `matchesApprovalProjectScope` so they never disagree.
 * 2. Machine/fleet-wide `compute_access` approvals stay visible across EVERY project even when
 *    they carry the requesting session's `project_id`, and appear under `Access & Extensions`.
 * 3. Project-local items in other projects are excluded from the current project view but counted
 *    by `countOtherProjectsPendingApprovals` so Inbox never claims "All caught up".
 */

const FIXTURES: ApprovalScopeLike[] = [
  { id: 'mine', status: 'pending', kind: 'user_question', project_id: 'proj-a' },
  { id: 'other-project', status: 'pending', kind: 'user_question', project_id: 'proj-b' },
  { id: 'compute-other-proj', status: 'pending', kind: 'compute_access', project_id: 'proj-b' },
  { id: 'global', status: 'pending', kind: 'access_request', project_id: null },
  { id: 'no-field', status: 'pending', kind: 'access_request' },
  { id: 'already-decided', status: 'approved', kind: 'user_question', project_id: 'proj-a' },
];

function visiblePendingIds(pid: string | undefined, scopeAll = false): string[] {
  return FIXTURES.filter(
    (a) => a.status === 'pending' && matchesApprovalProjectScope(a, pid, scopeAll)
  ).map((a) => a.id);
}

test('a project badge excludes other projects project-local work but keeps compute_access', () => {
  const shown = visiblePendingIds('proj-a');
  assert.deepEqual(shown, ['mine', 'compute-other-proj', 'global', 'no-field']);
  assert.ok(!shown.includes('other-project'));
});

test('unscoped approvals and compute_access requests stay visible in every project', () => {
  for (const pid of ['proj-a', 'proj-b']) {
    const shown = visiblePendingIds(pid);
    assert.ok(shown.includes('compute-other-proj'), `compute_access missing for ${pid}`);
    assert.ok(shown.includes('global'), `global approval missing for ${pid}`);
    assert.ok(shown.includes('no-field'), `undefined-project approval missing for ${pid}`);
  }
  assert.equal(
    isAlwaysVisibleApproval({ id: 'x', status: 'pending', kind: 'compute_access', project_id: 'proj-b' }),
    true
  );
  assert.equal(
    isAlwaysVisibleApproval({ id: 'y', status: 'pending', kind: 'user_question', project_id: 'proj-b' }),
    false
  );
});

test('decided approvals never count toward pending visibility', () => {
  const shown = visiblePendingIds('proj-a');
  assert.ok(!shown.includes('already-decided'));
});

test('with no project selected or scopeAll=true every pending approval is visible', () => {
  assert.deepEqual(visiblePendingIds(undefined), [
    'mine',
    'other-project',
    'compute-other-proj',
    'global',
    'no-field',
  ]);
  assert.deepEqual(visiblePendingIds('proj-a', true), [
    'mine',
    'other-project',
    'compute-other-proj',
    'global',
    'no-field',
  ]);
});

test('countOtherProjectsPendingApprovals counts hidden other-project asks accurately', () => {
  assert.equal(countOtherProjectsPendingApprovals(FIXTURES, 'proj-a', false), 1);
  assert.equal(countOtherProjectsPendingApprovals(FIXTURES, 'proj-b', false), 1);
  assert.equal(countOtherProjectsPendingApprovals(FIXTURES, 'proj-a', true), 0);
  assert.equal(countOtherProjectsPendingApprovals(FIXTURES, undefined, false), 0);
});

test('Access & Extensions kind filter includes compute_access approvals', () => {
  assert.equal(matchesInboxKindFilter({ kind: 'compute_access' }, 'access_ext'), true);
  assert.equal(matchesInboxKindFilter({ kind: 'compute_access' }, 'all'), true);
  assert.equal(matchesInboxKindFilter({ kind: 'compute_access' }, 'user_question'), false);
  assert.equal(matchesInboxKindFilter({ kind: 'access_request' }, 'access_ext'), true);
  assert.equal(matchesInboxKindFilter({ kind: 'extension_install' }, 'access_ext'), true);
});
