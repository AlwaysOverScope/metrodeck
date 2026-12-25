import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import test from 'node:test';
import { fileURLToPath } from 'node:url';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const uiRoot = path.resolve(__dirname, '..');

test('canvas zooms on WebKit trackpad pinch (gesture events), not only Ctrl+wheel', () => {
  const src = fs.readFileSync(path.join(uiRoot, 'src/components/AeCanvasBoard.vue'), 'utf8');
  for (const ev of ['gesturestart', 'gesturechange', 'gestureend']) {
    assert.match(
      src,
      new RegExp(`stageRef\\.value\\?\\.addEventListener\\('${ev}', \\w+, \\{ passive: false \\}\\)`),
      `${ev} must be bound non-passively on the stage so preventDefault stops WebKit page zoom`
    );
    assert.ok(src.includes(`removeEventListener('${ev}'`), `${ev} listener must be removed on unmount`);
  }
  assert.ok(src.includes('ge.scale / gestureLastScale'), 'pinch must zoom by the incremental gesture scale');
});
