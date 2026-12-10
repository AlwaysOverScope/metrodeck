import assert from 'node:assert/strict';
import test from 'node:test';
import { readdirSync, readFileSync } from 'node:fs';
import { join } from 'node:path';

/**
 * Guards the shimmer on the chat's live "working" text.
 *
 * Clipping a gradient to glyphs requires `color: transparent`, which makes this the rare
 * decorative effect that can render text *invisible* if its rule goes missing, gets frozen, or
 * is applied to an element with other contents. None of that is visible to a typecheck, so it
 * is checked against the source.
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

const users = vueFiles.filter((f) => readFileSync(f, 'utf8').includes('ae-shimmer-text'));

test('the shimmer is applied somewhere and defined globally', () => {
  assert.ok(users.length > 0, 'sanity: something should be shimmering');
  assert.match(globalCss, /\.ae-shimmer-text\s*\{/, 'a missing rule leaves plain text, not a bug');
});

test('the sweep it animates actually exists', () => {
  // A rule naming a keyframe that was never defined is silently inert — here that means the
  // gradient never moves and the text sits at one frozen colour.
  const rule = globalCss.slice(globalCss.indexOf('.ae-shimmer-text {'));
  const referenced = rule.match(/animation:\s*([A-Za-z0-9_-]+)/)?.[1];
  assert.ok(referenced, 'the shimmer must animate');

  const keyframes = new Set<string>();
  for (const file of cssFiles) {
    for (const m of readFileSync(file, 'utf8').matchAll(/@keyframes\s+([A-Za-z0-9_-]+)/g)) {
      keyframes.add(m[1]);
    }
  }
  assert.ok(keyframes.has(referenced), `@keyframes ${referenced} is referenced but never defined`);
});

test('reduced motion restores a readable colour rather than freezing transparent text', () => {
  // The global reduced-motion rule collapses every animation to one 0.01ms run. Without an
  // explicit opt-out this would strand the gradient mid-sweep with `color: transparent` — the
  // text would be whatever colour happened to fall under those glyphs, possibly nothing.
  const reducedBlocks = [...globalCss.matchAll(/@media\s*\(prefers-reduced-motion:\s*reduce\)\s*\{/g)];
  assert.ok(reducedBlocks.length > 0, 'there must be a reduced-motion block');

  const opt = globalCss.slice(globalCss.indexOf('.ae-shimmer-text', globalCss.indexOf('prefers-reduced-motion')));
  assert.match(opt, /color:\s*var\(--ae-text/, 'reduced motion must give the text a real colour');
  assert.match(opt, /background-clip:\s*border-box/, 'and stop clipping the gradient to glyphs');
});

test('the shimmer only ever wraps text, never an element with its own contents', () => {
  // `color: transparent` is inherited, so an icon or dot drawn with `currentColor` inside a
  // shimmering element disappears. This caught exactly that during the change.
  for (const file of users) {
    const body = readFileSync(file, 'utf8');
    for (const match of body.matchAll(/<span[^>]*ae-shimmer-text[^>]*>([\s\S]*?)<\/span>/g)) {
      const inner = match[1];
      assert.ok(
        !inner.includes('<'),
        `${file.split('/').pop()}: a shimmering element must contain only text, found: ${inner.trim().slice(0, 60)}`
      );
    }
  }
});

test('the working dots do not paint with currentColor', () => {
  // They sit beside the shimmering label. Using `currentColor` there made them vanish, because
  // the only reason this effect works is that the text colour is transparent.
  const workView = readFileSync(join(SRC, 'views/WorkView.vue'), 'utf8');
  const block = workView.slice(
    workView.indexOf('.t3-working-dots i {'),
    workView.indexOf('.t3-working-dots i:nth-child(2)')
  );
  assert.ok(block.length > 0, 'sanity: the dots rule should exist');
  assert.ok(!/background:\s*currentColor/.test(block), 'dots beside shimmering text need a real colour');
});
