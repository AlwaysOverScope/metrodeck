import test from 'node:test';
import assert from 'node:assert/strict';
import {
  analyzeSlideGuardrails,
  buildHtmlSlideSrcdoc,
  createDefaultDeck,
  createSlideFromLayout,
  deckDisplayName,
  formatHtmlSnippet,
  isDeckPath,
  normalizeSlide,
  parsePresentationDeck,
  sanitizeSlideBackground,
  sanitizeSlideColor,
  serializePresentationDeck,
  summarizeDeckForAgent,
} from '../src/utils/presentationDeck.ts';
import {
  buildPresentationPdfBytes,
  buildPresentationPptxBytes,
  buildStandalonePresentationHtml,
} from '../src/utils/presentationExport.ts';
import { mergePresentationDeckJson } from '../src/utils/notesReconcile.ts';
import { analyzeNoteDeleteImpact } from '../src/utils/noteDeleteGuard.ts';
import { contextPathForSpec } from '../src/utils/specflow.ts';
import { classifyDroppedPayload } from '../src/utils/canvasDrop.ts';

test('deck path detection, display name, and twin .context derivation', () => {
  assert.equal(isDeckPath('Roadmap.deck.json'), true);
  assert.equal(isDeckPath('Reviews/Q3-Pitch.DECK.JSON'), true);
  assert.equal(isDeckPath('Spec.md'), false);
  assert.equal(isDeckPath('Arch.board.json'), false);

  assert.equal(deckDisplayName('Reviews/Q3-Pitch.deck.json'), 'Q3-Pitch');
  assert.equal(contextPathForSpec('Reviews/Q3-Pitch.deck.json'), 'Reviews/Q3-Pitch.context');

  const impact = analyzeNoteDeleteImpact(
    { rel_path: 'Reviews/Q3-Pitch.deck.json', name: 'Q3-Pitch.deck.json', kind: 'file' },
    [
      { rel_path: 'Reviews/Q3-Pitch.deck.json', name: 'Q3-Pitch.deck.json', kind: 'file' },
      { rel_path: 'Reviews/Q3-Pitch.context', name: 'Q3-Pitch.context', kind: 'file' },
    ]
  );
  assert.equal(impact.kind, 'deck');
  assert.equal(impact.kindLabel, 'Presentation');
  assert.equal(impact.displayName, 'Q3-Pitch');
  assert.equal(impact.hasTwinContext, true);

  const dropped = classifyDroppedPayload({
    entryJson: JSON.stringify({
      rel_path: 'Reviews/Q3-Pitch.deck.json',
      name: 'Q3-Pitch.deck.json',
      kind: 'file',
      isDeck: true,
    }),
  });
  assert.ok(dropped);
  assert.equal(dropped.type, 'shape');
  assert.match(dropped.text, /Q3-Pitch/);
  assert.match(dropped.text, /Presentation/);
});

test('createDefaultDeck supports both PowerPoint slides mode and HTML-driven mode', () => {
  const slidesDeck = createDefaultDeck({ title: 'Q3 Architecture', mode: 'slides' });
  assert.equal(slidesDeck.mode, 'slides');
  assert.equal(slidesDeck.slides.length, 2);
  assert.equal(slidesDeck.slides[0].kind, 'slide');
  assert.equal(slidesDeck.slides[0].layout, 'title');

  const htmlDeck = createDefaultDeck({ title: 'Interactive Demo', mode: 'html' });
  assert.equal(htmlDeck.mode, 'html');
  assert.equal(htmlDeck.slides.length, 1);
  assert.equal(htmlDeck.slides[0].kind, 'html');
  assert.equal(htmlDeck.slides[0].layout, 'html');
  assert.ok((htmlDeck.slides[0].html ?? '').includes('Interactive Demo'));

  const roundTripped = parsePresentationDeck(serializePresentationDeck(htmlDeck));
  assert.equal(roundTripped.title, 'Interactive Demo');
  assert.equal(roundTripped.mode, 'html');
  assert.equal(roundTripped.slides.length, 1);
  assert.equal(roundTripped.slides[0].kind, 'html');
});

test('buildHtmlSlideSrcdoc injects theme CSS tokens and escapes script closing tags', () => {
  const deck = createDefaultDeck({ title: 'Custom Deck', mode: 'html', theme: 'midnight' });
  deck.customCss = '.hero-pill { letter-spacing: 0.1em; }';
  deck.slides[0].html = '<section class="hero-pill">Hello HTML Slide</section>';
  deck.slides[0].css = 'section { color: var(--deck-accent); }';
  deck.slides[0].js = 'console.log("</script> safe");';

  const doc = buildHtmlSlideSrcdoc(deck.slides[0], deck);
  assert.ok(doc.startsWith('<!DOCTYPE html>'));
  assert.ok(doc.includes('--deck-bg:'));
  assert.ok(doc.includes('.hero-pill { letter-spacing: 0.1em; }'));
  assert.ok(doc.includes('Hello HTML Slide'));
  assert.ok(doc.includes('<\\/script>'));
  assert.equal(doc.includes('console.log("</script>'), false);
});

test('PPTX, PDF, and standalone HTML exporters produce valid multi-slide artifacts', () => {
  const deck = createDefaultDeck({ title: 'Launch & Review', mode: 'slides', theme: 'porcelain' });
  const htmlSlide = createSlideFromLayout('html', 3);
  htmlSlide.title = 'Interactive Benchmark';
  htmlSlide.html = '<div><h1>99.98% Uptime</h1><p>Sub-20ms global p99</p></div>';
  htmlSlide.notes = 'Call out p99 latency drop after rollout.';
  deck.slides.push(htmlSlide);

  // 1. PowerPoint .pptx (ZIP + OOXML PresentationML)
  const pptxBytes = buildPresentationPptxBytes(deck);
  assert.ok(pptxBytes.length > 1500, 'PPTX archive should be non-trivial');
  // PKZIP local header signature PK\x03\x04
  assert.equal(pptxBytes[0], 0x50);
  assert.equal(pptxBytes[1], 0x4b);
  assert.equal(pptxBytes[2], 0x03);
  assert.equal(pptxBytes[3], 0x04);
  const pptxAscii = new TextDecoder('latin1').decode(pptxBytes);
  assert.ok(pptxAscii.includes('[Content_Types].xml'));
  assert.ok(pptxAscii.includes('ppt/presentation.xml'));
  assert.ok(pptxAscii.includes('ppt/slides/slide1.xml'));
  assert.ok(pptxAscii.includes('ppt/slides/slide3.xml'));
  assert.ok(pptxAscii.includes('ppt/notesSlides/notesSlide3.xml'));
  assert.ok(pptxAscii.includes('Launch &amp; Review'));
  assert.ok(pptxAscii.includes('99.98% Uptime'));
  assert.ok(pptxAscii.includes('Call out p99 latency drop after rollout.'));

  // 2. Multi-page widescreen PDF
  const pdfBytes = buildPresentationPdfBytes(deck);
  const pdfText = new TextDecoder('latin1').decode(pdfBytes);
  assert.ok(pdfText.startsWith('%PDF-1.4\n'));
  assert.ok(pdfText.includes('/Count 3'));
  assert.ok(pdfText.includes('Launch & Review'));
  assert.ok(pdfText.includes('Interactive Benchmark'));
  assert.ok(pdfText.trimEnd().endsWith('%%EOF'));

  // 3. Standalone offline HTML presenter
  const standaloneHtml = buildStandalonePresentationHtml(deck);
  assert.ok(standaloneHtml.startsWith('<!DOCTYPE html>'));
  assert.ok(standaloneHtml.includes('Launch &amp; Review'));
  assert.ok(standaloneHtml.includes('sandbox="allow-scripts"'));
  assert.ok(standaloneHtml.includes('99.98% Uptime'));

  // 4. Agent summary helper
  const summary = summarizeDeckForAgent(deck, 2);
  assert.match(summary, /Presentation: "Launch & Review"/);
  assert.match(summary, /Active Slide 3\/3/);
  assert.match(summary, /Interactive Benchmark/);
});

test('mergePresentationDeckJson performs structural 3-way merge by slide ID', () => {
  const base = createDefaultDeck({ title: 'Sync Deck', mode: 'slides' });
  const baseJson = serializePresentationDeck(base);

  const local = parsePresentationDeck(baseJson);
  local.slides[0].title = 'Local Cover Title';
  local.slides.push({
    ...createSlideFromLayout('metrics', 3),
    id: 'slide-local-new',
    title: 'Local Metrics Slide',
  });

  const remote = parsePresentationDeck(baseJson);
  remote.slides[1].title = 'Remote Agenda Title';
  remote.slides.push({
    ...createSlideFromLayout('html', 3),
    id: 'slide-remote-html',
    title: 'Agent Custom HTML Slide',
  });

  const res = mergePresentationDeckJson(
    baseJson,
    serializePresentationDeck(local),
    serializePresentationDeck(remote)
  );
  assert.equal(res.ok, true);
  const merged = parsePresentationDeck(res.merged);
  assert.equal(merged.slides.length, 4);
  assert.equal(merged.slides.find((s) => s.id === base.slides[0].id)?.title, 'Local Cover Title');
  assert.equal(merged.slides.find((s) => s.id === base.slides[1].id)?.title, 'Remote Agenda Title');
  assert.ok(merged.slides.some((s) => s.id === 'slide-local-new'));
  assert.ok(merged.slides.some((s) => s.id === 'slide-remote-html'));
});

test('WEB-R8-H1 & WEB-R8-M1: srcdoc injects offline-only CSP, escapes whitespace tag breakouts, and sanitizes slide accent/background', () => {
  const deck = createDefaultDeck({ title: 'Hardened Deck', mode: 'html', theme: 'obsidian' });
  deck.customCss = 'body { color: red; }</style ><script>alert(1)</script>';
  deck.slides[0].css = 'h1 { color: blue; }</STYLE\n><img src=x onerror=1>';
  deck.slides[0].js = 'const x = "</script >"; const y = "</SCRIPT\n>";';
  deck.slides[0].accent = 'red; background: url(https://evil.example/leak)';
  deck.slides[0].background = 'url(https://evil.example/bg.png)';

  const doc = buildHtmlSlideSrcdoc(deck.slides[0], deck);
  assert.ok(
    doc.includes(
      `<meta http-equiv="Content-Security-Policy" content="default-src 'none'; style-src 'unsafe-inline'; script-src 'unsafe-inline'; img-src data:; font-src data:; frame-src 'none'; connect-src 'none'; form-action 'none'; base-uri 'none';" />`
    ),
    'HTML slide srcdoc must include strict offline-only CSP meta tag'
  );
  assert.equal(doc.includes('</style >'), false, 'must escape </style > breakout');
  assert.equal(doc.includes('</STYLE\n>'), false, 'must escape </STYLE\\n> breakout');
  assert.equal(doc.includes('</script >'), false, 'must escape </script > breakout');
  assert.equal(doc.includes('</SCRIPT\n>'), false, 'must escape </SCRIPT\\n> breakout');
  assert.equal(doc.includes('evil.example'), false, 'must not interpolate malicious accent/background URLs');

  // sanitizeSlideColor & sanitizeSlideBackground allow safe CSS values and reject injections
  assert.equal(sanitizeSlideColor('#8B7DFF'), '#8B7DFF');
  assert.equal(sanitizeSlideColor('rgba(139, 125, 255, 0.2)'), 'rgba(139, 125, 255, 0.2)');
  assert.equal(sanitizeSlideColor('hsl(210deg, 50%, 40%)'), 'hsl(210deg, 50%, 40%)');
  assert.equal(sanitizeSlideColor('rebeccapurple'), 'rebeccapurple');
  assert.equal(sanitizeSlideColor('url(https://evil.com/a.png)'), undefined);
  assert.equal(sanitizeSlideColor('#fff; background: url(x)'), undefined);
  assert.equal(sanitizeSlideColor('#fff } body { color: red }'), undefined);
  assert.equal(sanitizeSlideColor('image-set(url(x) 1x)'), undefined);

  const safeGrad = 'radial-gradient(circle at 85% 15%, rgba(139, 125, 255, 0.2), transparent 52%), #0C0E14';
  assert.equal(sanitizeSlideBackground(safeGrad), safeGrad);
  assert.equal(sanitizeSlideBackground('linear-gradient(135deg, #0f172a, #1e293b)'), 'linear-gradient(135deg, #0f172a, #1e293b)');
  assert.equal(sanitizeSlideBackground('url(https://evil.com/t.png)'), undefined);
  assert.equal(sanitizeSlideBackground('linear-gradient(red, blue), url(https://evil.com/t.png)'), undefined);
  assert.equal(sanitizeSlideBackground('-webkit-image-set(url(x) 1x)'), undefined);
  assert.equal(sanitizeSlideBackground('expression(alert(1))'), undefined);
  assert.equal(sanitizeSlideBackground('red; @import "https://evil.com/a.css"'), undefined);
  assert.equal(sanitizeSlideBackground('linear-gradient(red, \\75rl(https://evil.com))'), undefined);

  // normalizeSlide strips malicious accent/background while keeping valid ones
  const normalizedBad = normalizeSlide(
    { id: 's1', title: 'T', accent: 'red; url(x)', background: 'url(https://evil.com)' },
    0,
    'slides'
  );
  assert.equal(normalizedBad.accent, undefined);
  assert.equal(normalizedBad.background, undefined);

  // Standalone HTML export also sanitizes malicious slide accent/background
  const badExportDeck = createDefaultDeck({ title: 'Export', mode: 'slides', theme: 'porcelain' });
  badExportDeck.slides[0].accent = '#000; background: url(https://evil.example/a)';
  badExportDeck.slides[0].background = 'image-set(url(https://evil.example/b) 1x)';
  const exported = buildStandalonePresentationHtml(badExportDeck);
  assert.equal(exported.includes('evil.example'), false);
});

test('presentation guardrails lock 1280x720 auto-fit iframe, detect overcrowded slides, and format minified HTML', () => {
  const deck = createDefaultDeck({ title: 'Guardrails', mode: 'html', theme: 'obsidian' });
  const denseRows = Array.from(
    { length: 8 },
    (_, i) =>
      `<div class="n">${i + 1}</div><div class="who">Stage ${i + 1}</div><div class="b">Detailed explanation of step ${i + 1} with lots of prose describing what happens on the yard and how conflicts are settled across every node.</div>`
  ).join('');
  deck.slides[0].html = `<div class="s"><h1>One landing, step by step</h1><div class="seq">${denseRows}</div></div>`;
  deck.slides[0].css = '.s { min-width: 1440px; min-height: 960px; font-size: 10px; }';

  // 1. buildHtmlSlideSrcdoc locks #ae-slide-frame to exact 1280x720 and includes auto-fit + telemetry
  const srcdoc = buildHtmlSlideSrcdoc(deck.slides[0], deck);
  assert.ok(srcdoc.includes('min-width: 1280px;'));
  assert.ok(srcdoc.includes('min-height: 720px;'));
  assert.ok(srcdoc.includes('<div id="ae-slide-content">'));
  assert.ok(srcdoc.includes("type: 'metrodeck-slide-metrics'"));
  assert.ok(srcdoc.includes("content.classList.add('is-autofit')"));

  // 2. analyzeSlideGuardrails catches overcrowded HTML slides
  const htmlIssues = analyzeSlideGuardrails(deck.slides[0], deck);
  const codes = htmlIssues.map((i) => i.code);
  assert.ok(codes.includes('html_text_too_dense'), `missing html_text_too_dense in ${codes}`);
  assert.ok(codes.includes('html_too_many_rows'), `missing html_too_many_rows in ${codes}`);
  assert.ok(codes.includes('html_oversized_width'), `missing html_oversized_width in ${codes}`);
  assert.ok(codes.includes('html_oversized_height'), `missing html_oversized_height in ${codes}`);
  assert.ok(codes.includes('html_tiny_font'), `missing html_tiny_font in ${codes}`);
  assert.ok(codes.includes('html_minified_blob'), `missing html_minified_blob in ${codes}`);

  // 3. Clean concise HTML slide has zero warnings
  const cleanHtmlSlide = createSlideFromLayout('html', 2);
  assert.equal(analyzeSlideGuardrails(cleanHtmlSlide).length, 0);

  // 4. Structured slide guardrails flag too many bullets / metrics, clean passes
  const crowdedBullets = createSlideFromLayout('bullets', 1);
  crowdedBullets.bullets = Array.from({ length: 8 }, (_, i) => `Bullet ${i + 1}`);
  assert.ok(analyzeSlideGuardrails(crowdedBullets).some((i) => i.code === 'structured_too_many_bullets'));

  const crowdedMetrics = createSlideFromLayout('metrics', 2);
  crowdedMetrics.metrics = Array.from({ length: 5 }, (_, i) => ({ value: `${i}`, label: `M${i}` }));
  assert.ok(analyzeSlideGuardrails(crowdedMetrics).some((i) => i.code === 'structured_too_many_metrics'));

  // 5. formatHtmlSnippet pretty-prints minified single-line HTML
  const formatted = formatHtmlSnippet('<div class="s"><h1>Title</h1><p>Body</p></div>');
  assert.ok(formatted.includes('\n'));
  assert.ok(formatted.includes('  <h1>'));
});
