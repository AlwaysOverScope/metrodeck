import test from 'node:test';
import assert from 'node:assert/strict';
import {
  buildHtmlSlideSrcdoc,
  createDefaultDeck,
  createSlideFromLayout,
  deckDisplayName,
  isDeckPath,
  parsePresentationDeck,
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
