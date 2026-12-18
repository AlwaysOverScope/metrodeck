import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import test from 'node:test';
import { fileURLToPath } from 'node:url';

import {
  MAX_MERMAID_SOURCE_CHARS,
  MERMAID_RENDER_TIMEOUT_MS,
  renderMermaidToSvg,
  repairMermaidSequenceSemicolons,
  sanitizeMermaidSvg,
  sanitizeSvgCss,
} from '../src/utils/mermaidRenderer.ts';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const uiRoot = path.resolve(__dirname, '..');

test('sanitizeMermaidSvg strips dangerous SVG/HTML tags, event handlers, and unsafe href/CSS URLs', () => {
  const malicious = [
    '<svg xmlns="http://www.w3.org/2000/svg" onload="alert(1)" viewBox="0 0 200 100">',
    '<style>@import url("https://evil.example.com/steal.css"); .node { fill: url("https://evil.example.com/x"); marker-end: url(#flowchart-v2-pointEnd); background: url(data:image/svg+xml,abc); }</style>',
    '<script>alert("xss")</script>',
    '<foreignObject width="100" height="100"><body xmlns="http://www.w3.org/1999/xhtml"><img src="x" onerror="alert(2)"/></body></foreignObject>',
    '<iframe src="https://evil.example.com"></iframe>',
    '<object data="https://evil.example.com"></object>',
    '<embed src="https://evil.example.com"/>',
    '<animate attributeName="href" to="javascript:alert(3)"/>',
    '<set attributeName="onmouseover" to="alert(4)"/>',
    '<use href="https://evil.example.com/sprite.svg#icon"/>',
    '<use xlink:href="data:image/svg+xml,<svg/>"/>',
    '<use href="#safe-symbol-1"/>',
    '<a href="javascript:alert(5)"><text onclick="alert(6)">BadJS</text></a>',
    '<a xlink:href="vbscript:msgbox(1)"><text>BadVB</text></a>',
    '<a href="data:text/html,<script>alert(7)</script>"><text>BadData</text></a>',
    '<a href="file:///etc/passwd"><text>BadFile</text></a>',
    '<a href="https://metrodeck.app/docs"><text>GoodLink</text></a>',
    '<g style="background:url(http://evil.example.com/track);marker-end:url(#arrow-1)"><path d="M0 0 L10 10" marker-end="url(#arrow-1)" filter="url(https://evil.example.com/f.svg#x)"/></g>',
    '</svg>',
  ].join('');

  const cleaned = sanitizeMermaidSvg(malicious);

  for (const forbidden of [
    '<script',
    '<foreignObject',
    '<iframe',
    '<object',
    '<embed',
    '<animate',
    '<set',
    'onload=',
    'onclick=',
    'onerror=',
    'javascript:',
    'vbscript:',
    'data:text/html',
    'data:image/svg',
    'file:///etc/passwd',
    '@import',
    'evil.example.com',
  ]) {
    assert.ok(
      !cleaned.toLowerCase().includes(forbidden.toLowerCase()),
      `sanitized SVG leaked forbidden payload ${forbidden}: ${cleaned}`
    );
  }

  // Legitimate Mermaid SVG primitives & local fragment refs must survive intact
  assert.ok(cleaned.includes('<use href="#safe-symbol-1"/>'));
  assert.ok(cleaned.includes('marker-end: url(#flowchart-v2-pointEnd)'));
  assert.ok(cleaned.includes('marker-end="url(#arrow-1)"'));
  assert.ok(cleaned.includes('href="https://metrodeck.app/docs"'));
  assert.ok(cleaned.includes('<path d="M0 0 L10 10"'));
  assert.ok(cleaned.includes('GoodLink'));
});

test('sanitizeSvgCss blocks obfuscated @import, expression(), and external url() while keeping local #id refs', () => {
  const css = [
    '@im/*obf*/port "https://evil.example.com/a.css";',
    '.a { width: expression(alert(1)); marker-end: url("#arrow_1"); background: url(javascript:alert(1)); }',
    '.b { fill: url(https://evil.example.com/p.png); clip-path: url(#clip-box); }',
  ].join('\n');
  const out = sanitizeSvgCss(css);
  assert.ok(!out.toLowerCase().includes('@import'));
  assert.ok(!out.toLowerCase().includes('expression('));
  assert.ok(!out.toLowerCase().includes('evil.example.com'));
  assert.ok(!out.toLowerCase().includes('javascript:'));
  assert.ok(out.includes('url(#arrow_1)'));
  assert.ok(out.includes('url(#clip-box)'));
});

test('renderMermaidToSvg enforces MAX_MERMAID_SOURCE_CHARS cap before rendering', async () => {
  assert.equal(MAX_MERMAID_SOURCE_CHARS, 24_000);
  assert.ok(MERMAID_RENDER_TIMEOUT_MS >= 1_000 && MERMAID_RENDER_TIMEOUT_MS <= 15_000);

  const oversized = `flowchart LR\n${'A --> B\n'.repeat(4000)}`;
  assert.ok(oversized.length > MAX_MERMAID_SOURCE_CHARS);
  const res = await renderMermaidToSvg(oversized, 'dark');
  assert.equal(res.ok, false);
  if (!res.ok) {
    assert.match(res.error, /maximum supported length/i);
  }
});

test('Round-5 UI security hardening invariants across Vue components, stores, and Tauri backend', () => {
  // UI-R5-H2: AeMermaidBlock intercepts all <a> clicks in both inline and fullscreen modal views
  const mmdBlock = fs.readFileSync(path.join(uiRoot, 'src/components/AeMermaidBlock.vue'), 'utf8');
  assert.ok(mmdBlock.includes('function handleSvgLinkClick('));
  assert.ok(mmdBlock.includes('ev.preventDefault()'));
  assert.ok(mmdBlock.includes('safeHttpUrl('));
  const clickBindings = mmdBlock.match(/@click="handleSvgLinkClick"/g) ?? [];
  assert.equal(
    clickBindings.length,
    2,
    'AeMermaidBlock must intercept <a> clicks in both inline stage and fullscreen modal'
  );

  // UI-R5-H2: AeCanvasMermaidBody debounces re-renders
  const canvasMmd = fs.readFileSync(
    path.join(uiRoot, 'src/components/AeCanvasMermaidBody.vue'),
    'utf8'
  );
  assert.ok(canvasMmd.includes('RENDER_DEBOUNCE_MS'));
  assert.ok(canvasMmd.includes('setTimeout'));
  assert.ok(canvasMmd.includes('onUnmounted'));

  // UI-R5-L1: AeCanvasBoard validColor uses own-property check instead of prototype-chain `in`
  const canvasBoard = fs.readFileSync(
    path.join(uiRoot, 'src/components/AeCanvasBoard.vue'),
    'utf8'
  );
  assert.ok(
    canvasBoard.includes('Object.prototype.hasOwnProperty.call(COLOR_MAP, c)'),
    'AeCanvasBoard validColor must use Object.prototype.hasOwnProperty.call'
  );
  assert.ok(
    !canvasBoard.includes('c in COLOR_MAP'),
    'AeCanvasBoard validColor must not use prototype-inheriting `in` operator'
  );

  // UI-R5-C1: app.ts never forwards remote daemon config.release_repo to Desktop App self-updater
  const appStore = fs.readFileSync(path.join(uiRoot, 'src/stores/app.ts'), 'utf8');
  assert.ok(
    !appStore.includes('systemUpdateStatus.value?.config?.release_repo'),
    'app.ts must not forward untrusted daemon config.release_repo into desktop updater IPC'
  );

  // UI-R5-H2: Tauri main WebView registers an on_navigation guard restricting origins
  const libRs = fs.readFileSync(path.join(uiRoot, 'src-tauri/src/lib.rs'), 'utf8');
  assert.ok(libRs.includes('.on_navigation('));
  assert.ok(libRs.includes('is_allowed_webview_navigation'));
  // UI-R6-M3: loopback origins gated behind #[cfg(debug_assertions)]
  assert.ok(libRs.includes('#[cfg(debug_assertions)]'));

  // UI-R6-M2: AeCanvasMermaidBody intercepts SVG <a> clicks
  assert.ok(canvasMmd.includes('function handleSvgLinkClick('));
  assert.ok(canvasMmd.includes('@click="handleSvgLinkClick"'));

  // UI-R6-M2: mermaidRenderer locks themeCSS & htmlLabels in `secure` and enforces SVG namespace
  const mmdRenderer = fs.readFileSync(path.join(uiRoot, 'src/utils/mermaidRenderer.ts'), 'utf8');
  assert.ok(mmdRenderer.includes("'themeCSS'"));
  assert.ok(mmdRenderer.includes("'htmlLabels'"));
  assert.ok(mmdRenderer.includes("const SVG_NS = 'http://www.w3.org/2000/svg'"));

  // UI-R6-L1: private_http.rs streams chunks with cap, uses custom DNS resolver, and has no reqwest::Client::new fallback
  const privateHttpRs = fs.readFileSync(
    path.join(uiRoot, 'src-tauri/src/private_http.rs'),
    'utf8'
  );
  assert.ok(privateHttpRs.includes('.chunk()'));
  assert.ok(!privateHttpRs.includes('reqwest::Client::new()'));
  assert.ok(privateHttpRs.includes('impl Resolve for PrivateHttpSafeDnsResolver'));
});

test('UI-R6-M2: sanitizeSvgCss blocks backslash escapes, image-set, @font-face, and global document selectors', () => {
  const maliciousCss = [
    '@\\69mport "https://evil.example.com/a.css";',
    '@font-face { font-family: exfil; src: url("https://evil.example.com/font.woff2"); }',
    'body { display: none !important; }',
    'html, :root { --ae-bg-canvas: red; }',
    '* { visibility: hidden; }',
    '.a { background: u\\72 l("https://evil.example.com/pixel.png"); }',
    '.b { background-image: image-set("https://evil.example.com/i.png" 1x); }',
    '.c { background-image: -webkit-image-set(url("https://evil.example.com/w.png") 1x); }',
    '#ae-mmd-1 .node rect { fill: #1b2234; marker-end: url(#arrow-safe); }',
  ].join('\n');

  const out = sanitizeSvgCss(maliciousCss);
  for (const forbidden of [
    'evil.example.com',
    '@import',
    '@font-face',
    'image-set',
    'body',
    'html',
    ':root',
    'visibility: hidden',
    '\\',
  ]) {
    assert.ok(
      !out.toLowerCase().includes(forbidden.toLowerCase()),
      `sanitizeSvgCss leaked forbidden pattern ${forbidden}: ${out}`
    );
  }
  assert.ok(out.includes('#ae-mmd-1 .node rect'));
  assert.ok(out.includes('url(#arrow-safe)'));
});

test('repairMermaidSequenceSemicolons fixes sequenceDiagram semicolon parse errors without touching non-sequence diagrams or existing #entities', async () => {
  const { default: mermaid } = await import('mermaid');

  const broken = `sequenceDiagram
    participant S as Spoke PoP (Farvegur Leader)
    participant H as Hub MongoDB Shard Primary (140 ms RTT away)

    Note over S,H: Batch 1 (t = 0 ms)
    S->>H: TCP flush: [bulkWrite(B1) + commitTransaction(B1)] (70 ms ->)
    activate H
    Note right of H: WiredTiger tx OPEN (~2 ms commit + ocean flight)
    H-->>S: [bulkWrite OK + commit OK] (<- 70 ms)
    deactivate H
    Note over S: t = 142 ms (1 full WAN RTT elapsed; Hub primary idle during 140 ms flight)

    Note over S,H: Batch 2 (cannot pipeline commitTransaction while B1 open)
    S->>H: TCP flush: [bulkWrite(B2) + commitTransaction(B2)] (70 ms ->)
    activate H
    Note right of H: WiredTiger tx OPEN
    H-->>S: [bulkWrite OK + commit OK] (<- 70 ms)
    deactivate H
    Note over S: t = 284 ms (2 batches = 284 ms -> 142 ms/batch)

    Note over S,H: Batch 3 & 4 repeat serially -> 4 batches = ~568 ms`;

  // Confirm raw source reproduces the exact Mermaid sequenceDiagram parse failure first
  await assert.rejects(() => mermaid.parse(broken), /Parse error on line 11/);

  const repaired = repairMermaidSequenceSemicolons(broken);
  assert.ok(repaired.includes('elapsed#59; Hub primary idle'));
  await mermaid.parse(repaired);

  // Preserves existing #59; entities and escapes bare semicolons across notes, messages, aliases, and block headers
  const multi = [
    'sequenceDiagram',
    '  %% comment; stays untouched',
    '  participant S as Spoke; Leader',
    '  S->>H: step 1; step 2; #59; done',
    '  loop Every 5s; retry on timeout',
    '    Note over S: wait; check',
    '  end',
  ].join('\n');
  const multiRepaired = repairMermaidSequenceSemicolons(multi);
  assert.ok(multiRepaired.includes('%% comment; stays untouched'));
  assert.ok(multiRepaired.includes('participant S as Spoke#59; Leader'));
  assert.ok(multiRepaired.includes('S->>H: step 1#59; step 2#59; #59; done'));
  assert.ok(multiRepaired.includes('loop Every 5s#59; retry on timeout'));
  assert.ok(multiRepaired.includes('Note over S: wait#59; check'));
  await mermaid.parse(multiRepaired);

  // Non-sequence diagrams are left untouched
  const flowchart = 'flowchart LR\n  A[Start; step] --> B[End];';
  assert.equal(repairMermaidSequenceSemicolons(flowchart), flowchart);
});
