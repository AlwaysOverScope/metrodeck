import assert from 'node:assert/strict';
import test from 'node:test';
import { readdirSync, readFileSync } from 'node:fs';
import { join } from 'node:path';

/**
 * Guards the status dots against the failure that produced them.
 *
 * `.sdot` and its variants used to live in three components' scoped blocks, each with a
 * different subset. Scoped CSS does not reach another component's elements, so WorkView
 * rendered `sdot--blue sdot--working` while defining neither: the dot for a working session
 * was a transparent 8px box, and the one state you most need to see was the one with no dot.
 *
 * Nothing about that is visible in a diff or a typecheck — the class name is just a string —
 * so it is checked here instead, against the source.
 */

const SRC = new URL('../src/', import.meta.url).pathname;

function collectFiles(dir: string, ext: string, out: string[] = []): string[] {
  for (const entry of readdirSync(dir, { withFileTypes: true })) {
    const path = join(dir, entry.name);
    if (entry.isDirectory()) collectFiles(path, ext, out);
    else if (entry.name.endsWith(ext)) out.push(path);
  }
  return out;
}

const vueFiles = collectFiles(SRC, '.vue');
const cssFiles = collectFiles(SRC, '.css');
const globalCss = readFileSync(join(SRC, 'styles/global.css'), 'utf8');

/** Every `sdot--x` referenced anywhere in a template or class binding. */
function usedVariants(): Map<string, string[]> {
  const used = new Map<string, string[]>();
  for (const file of vueFiles) {
    const body = readFileSync(file, 'utf8');
    for (const match of body.matchAll(/sdot--([a-z-]+)/g)) {
      const name = match[1];
      const where = used.get(name) ?? [];
      if (!where.includes(file)) where.push(file);
      used.set(name, where);
    }
  }
  return used;
}

/** Every `.sdot--x` given a rule in the global stylesheet. */
function definedVariants(): Set<string> {
  const defined = new Set<string>();
  for (const match of globalCss.matchAll(/\.sdot--([a-z-]+)/g)) defined.add(match[1]);
  return defined;
}

test('every status dot used in a template is defined globally', () => {
  const used = usedVariants();
  const defined = definedVariants();
  assert.ok(used.size > 0, 'sanity: the scan should find some dots');

  const missing = [...used.entries()].filter(([name]) => !defined.has(name));
  assert.deepEqual(
    missing.map(([name, files]) => `${name} (used in ${files.map((f) => f.split('/').pop()).join(', ')})`),
    [],
    'a dot with no rule renders as an invisible empty box'
  );
});

test('the states a session can actually be in all have a dot', () => {
  // Pinned explicitly, so deleting the rule for the state you look at least often still fails.
  const defined = definedVariants();
  for (const variant of ['blue', 'working', 'working-pale', 'amber', 'violet', 'emerald', 'rose', 'idle']) {
    assert.ok(defined.has(variant), `sdot--${variant} must have a rule`);
  }
});

test('no component re-declares a dot variant in its own scoped block', () => {
  // This is the drift that caused the bug: three partial copies, none of them complete. An
  // override may well be justified one day — this exists to make that a decision rather than
  // an accident.
  const offenders: string[] = [];
  for (const file of vueFiles) {
    const body = readFileSync(file, 'utf8');
    if (/^\s*\.sdot--[a-z-]+\s*(,|\{)/m.test(body)) offenders.push(file.split('/').pop()!);
  }
  assert.deepEqual(offenders, []);
});

test('every animation the dots reference actually exists', () => {
  // The other half of "renders nothing": a rule naming a keyframe that was never defined is
  // silently inert.
  const keyframes = new Set<string>();
  for (const file of cssFiles) {
    for (const m of readFileSync(file, 'utf8').matchAll(/@keyframes\s+([A-Za-z0-9_-]+)/g)) {
      keyframes.add(m[1]);
    }
  }

  // Bounded to the dots section. Slicing to the end of the file meant anything appended after
  // it was read as a dot rule, which is how adding the shimmer broke this test rather than the
  // code it guards.
  const start = globalCss.indexOf('.sdot {');
  const sectionEnd = globalCss.indexOf('/* ====', start);
  const dotBlocks = globalCss.slice(start, sectionEnd === -1 ? undefined : sectionEnd);
  assert.ok(dotBlocks.includes('.sdot--working'), 'sanity: the slice should cover the dots');

  const CSS_WIDE_KEYWORDS = new Set(['none', 'inherit', 'initial', 'unset', 'revert']);
  const referenced = [...dotBlocks.matchAll(/animation:\s*([A-Za-z0-9_-]+)/g)]
    .map((m) => m[1])
    .filter((name) => !CSS_WIDE_KEYWORDS.has(name));
  assert.ok(referenced.length > 0, 'sanity: the dots should animate');

  for (const name of referenced) {
    assert.ok(keyframes.has(name), `@keyframes ${name} is referenced but never defined`);
  }
});

test('the working dot both fills and moves', () => {
  // Colour without motion is indistinguishable from idle at a glance; motion without colour is
  // the invisible box all over again.
  const block = globalCss.slice(
    globalCss.indexOf('.sdot--working {'),
    globalCss.indexOf('.sdot--working::after')
  );
  assert.match(block, /background:/, 'the working dot needs a fill');
  assert.match(block, /animation:/, 'the working dot needs motion');
});

test('the paler working dot for subagents and background tasks both fills and moves', () => {
  const block = globalCss.slice(
    globalCss.indexOf('.sdot--working-pale {'),
    globalCss.indexOf('.sdot--working-pale::after')
  );
  assert.match(block, /background:/, 'the paler working dot needs a fill');
  assert.match(block, /animation:/, 'the paler working dot needs motion');
});
