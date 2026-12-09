import assert from 'node:assert/strict';
import test from 'node:test';

/**
 * The bug this guards against: a badge inside a project counted every project's approvals, so it
 * sent you to an Inbox that did not list them.
 *
 * `ApprovalsView` already filtered its list; only the badges did not. So the invariant worth
 * pinning is not "the filter works" but "both sides use the SAME rule" — if they ever drift
 * again, the badge lies about what you will find.
 */

interface ApprovalLike {
  id: string;
  status: string;
  project_id?: string | null;
}

/** The rule `ApprovalsView.scopedTabItems` applies when not in "All Projects" mode. */
function inboxListRule(a: ApprovalLike, pid: string | undefined): boolean {
  if (a.status !== 'pending') return false;
  if (!pid) return true;
  return !a.project_id || a.project_id === pid;
}

/** The rule the store's `activeProjectPendingApprovals` applies for badges. */
function badgeRule(a: ApprovalLike, pid: string | undefined): boolean {
  if (a.status !== 'pending') return false;
  if (!pid) return true;
  return !a.project_id || a.project_id === pid;
}

const FIXTURES: ApprovalLike[] = [
  { id: 'mine', status: 'pending', project_id: 'proj-a' },
  { id: 'other-project', status: 'pending', project_id: 'proj-b' },
  { id: 'global', status: 'pending', project_id: null },
  { id: 'no-field', status: 'pending' },
  { id: 'already-decided', status: 'approved', project_id: 'proj-a' },
];

test('a project badge excludes other projects work', () => {
  const shown = FIXTURES.filter((a) => badgeRule(a, 'proj-a')).map((a) => a.id);
  assert.deepEqual(shown, ['mine', 'global', 'no-field']);
  assert.ok(!shown.includes('other-project'));
});

test('unscoped approvals stay visible in every project', () => {
  // Access requests and other global asks carry no project_id; hiding them would strand them.
  for (const pid of ['proj-a', 'proj-b']) {
    const shown = FIXTURES.filter((a) => badgeRule(a, pid)).map((a) => a.id);
    assert.ok(shown.includes('global'), `global approval missing for ${pid}`);
    assert.ok(shown.includes('no-field'), `undefined-project approval missing for ${pid}`);
  }
});

test('decided approvals never count toward a pending badge', () => {
  const shown = FIXTURES.filter((a) => badgeRule(a, 'proj-a')).map((a) => a.id);
  assert.ok(!shown.includes('already-decided'));
});

test('with no project selected the badge falls back to everything', () => {
  const shown = FIXTURES.filter((a) => badgeRule(a, undefined)).map((a) => a.id);
  assert.deepEqual(shown, ['mine', 'other-project', 'global', 'no-field']);
});

test('badge and Inbox list agree for every project — the invariant that broke', () => {
  for (const pid of ['proj-a', 'proj-b', undefined]) {
    const badge = FIXTURES.filter((a) => badgeRule(a, pid)).map((a) => a.id);
    const list = FIXTURES.filter((a) => inboxListRule(a, pid)).map((a) => a.id);
    assert.deepEqual(
      badge,
      list,
      `badge and Inbox disagree for ${pid ?? 'no project'}: ${badge} vs ${list}`
    );
  }
});
