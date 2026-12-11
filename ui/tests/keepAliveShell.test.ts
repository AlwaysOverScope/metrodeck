import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { dirname, resolve } from 'node:path';
import test from 'node:test';
import { fileURLToPath } from 'node:url';

const uiRoot = resolve(dirname(fileURLToPath(import.meta.url)), '..');

test('App.vue uses a single shared RouterView + KeepAlive across Work, Settings, SpecFlow, and Dashboard', () => {
  const appVue = readFileSync(resolve(uiRoot, 'src/App.vue'), 'utf8');
  const templateMatch = appVue.match(/<template>([\s\S]*?)<\/template>/);
  assert.ok(templateMatch, 'App.vue must have a <template> block');
  const tpl = templateMatch[1].replace(/<!--[\s\S]*?-->/g, '');

  const routerViews = tpl.match(/<RouterView\b/g) ?? [];
  assert.equal(
    routerViews.length,
    1,
    `Expected exactly 1 shared <RouterView> across all focus areas (found ${routerViews.length}); splitting Work and Settings into separate v-if RouterViews destroys WorkView state on every navigation.`
  );

  const keepAlives = tpl.match(/<KeepAlive\b[^>]*>/g) ?? [];
  assert.equal(
    keepAlives.length,
    1,
    `Expected exactly 1 shared <KeepAlive> (found ${keepAlives.length}) so switching between Work, Settings, SpecFlow, Dashboard, or resizing viewports never unmounts cached views.`
  );

  const maxMatch = keepAlives[0].match(/:max="(\d+)"/);
  assert.ok(maxMatch, '<KeepAlive> should specify :max');
  assert.ok(
    Number(maxMatch[1]) >= 20,
    `<KeepAlive :max> (${maxMatch[1]}) should be >= 20 so visiting Settings subpages never evicts WorkView`
  );
});

test('SpecFlowView and DashboardView gate global keydown listeners when deactivated in KeepAlive', () => {
  for (const rel of ['src/views/SpecFlowView.vue', 'src/views/DashboardView.vue']) {
    const src = readFileSync(resolve(uiRoot, rel), 'utf8');
    assert.ok(src.includes('onActivated('), `${rel} must register onActivated`);
    assert.ok(src.includes('onDeactivated('), `${rel} must register onDeactivated`);
  }
});
