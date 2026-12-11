import assert from 'node:assert/strict';
import test from 'node:test';

import {
  isProjectScopedArea,
  nextPathForProjectSwitch,
  shouldRememberPathForProject,
} from '../src/utils/projectTabMemory.ts';

/**
 * Per-project tab memory.
 *
 * Two rules, and the interesting cases are all about restraint: a tab that should not be
 * remembered, or a switch that should not move you.
 */

// ── which tabs belong to a project ──────────────────────────────────────────

test('work and specflow areas belong to a project', () => {
  // These are the tabs you pick per project — Sessions, Notes, Code, Git, Terminals.
  assert.equal(isProjectScopedArea('work'), true);
  assert.equal(isProjectScopedArea('specflow'), true);
});

test('settings and the fleet view do not', () => {
  // Being thrown out of Settings by switching project trades one jarring behaviour for another,
  // and the dashboard is the view across every project rather than about any one of them.
  assert.equal(isProjectScopedArea('config'), false);
  assert.equal(isProjectScopedArea('dashboard'), false);
});

test('an unknown or missing area is not project-scoped', () => {
  // A route added without `meta.area` must not become a project's remembered tab by default.
  for (const area of [undefined, null, '', 'something-new', 42, {}]) {
    assert.equal(isProjectScopedArea(area), false, JSON.stringify(area) ?? 'undefined');
  }
});

// ── what gets recorded ──────────────────────────────────────────────────────

test('a project tab is recorded against the active project', () => {
  assert.equal(
    shouldRememberPathForProject({ area: 'specflow', path: '/specflow', projectId: 'p1' }),
    true
  );
});

test('settings is never recorded, so it can never be restored later', () => {
  assert.equal(
    shouldRememberPathForProject({ area: 'config', path: '/integrations', projectId: 'p1' }),
    false
  );
});

test('nothing is recorded without a project', () => {
  for (const projectId of [null, undefined, '']) {
    assert.equal(
      shouldRememberPathForProject({ area: 'work', path: '/', projectId }),
      false,
      String(projectId)
    );
  }
});

test('an empty path is not recorded', () => {
  assert.equal(shouldRememberPathForProject({ area: 'work', path: '   ', projectId: 'p1' }), false);
});

// ── where a switch goes ─────────────────────────────────────────────────────

test('switching to a project with a remembered tab goes there', () => {
  assert.equal(
    nextPathForProjectSwitch({
      currentIsProjectScoped: true,
      currentPath: '/specflow',
      rememberedPath: '/',
    }),
    '/'
  );
});

test('switching from Settings leaves you in Settings', () => {
  // You went there on purpose, and it is not about the project you just switched to.
  assert.equal(
    nextPathForProjectSwitch({
      currentIsProjectScoped: false,
      currentPath: '/integrations',
      rememberedPath: '/specflow',
    }),
    null
  );
});

test('a project with no memory yet leaves you where you are', () => {
  // The behaviour the app had before, which is the right fallback: no memory is not a reason to
  // move someone.
  for (const rememberedPath of [null, undefined, '', '   ']) {
    assert.equal(
      nextPathForProjectSwitch({
        currentIsProjectScoped: true,
        currentPath: '/code',
        rememberedPath,
      }),
      null,
      JSON.stringify(rememberedPath) ?? 'undefined'
    );
  }
});

test('a project remembered on the tab you are already viewing does not navigate', () => {
  // Returning the path would push the router to where it already is.
  assert.equal(
    nextPathForProjectSwitch({
      currentIsProjectScoped: true,
      currentPath: '/specflow',
      rememberedPath: '/specflow',
    }),
    null
  );
});
