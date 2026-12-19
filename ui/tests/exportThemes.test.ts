import test from 'node:test';
import assert from 'node:assert/strict';
import {
  DEFAULT_EXPORT_THEME_MODE,
  DEFAULT_EXPORT_THEME_PRESET,
  EXPORT_THEME_PRESET_OPTIONS,
  normalizeExportThemeMode,
  normalizeExportThemePreset,
  resolveDiagramExportPalette,
  resolveExportThemeMode,
  resolveMarkdownExportPalette,
} from '../src/utils/exportThemes.ts';
import { buildBoardPdfBytes, buildBoardSvgMarkup, type ExportBoardState } from '../src/utils/canvasPdfExport.ts';
import { buildMarkdownPdfBytes } from '../src/utils/markdownPdfExport.ts';

test('export theme mode and preset normalizers handle valid, invalid, and match-app inputs', () => {
  assert.equal(normalizeExportThemeMode('light'), 'light');
  assert.equal(normalizeExportThemeMode('dark'), 'dark');
  assert.equal(normalizeExportThemeMode('match-app'), 'match-app');
  assert.equal(normalizeExportThemeMode('bogus'), DEFAULT_EXPORT_THEME_MODE);
  assert.equal(normalizeExportThemeMode(undefined), DEFAULT_EXPORT_THEME_MODE);

  assert.equal(resolveExportThemeMode('light', 'dark'), 'light');
  assert.equal(resolveExportThemeMode('dark', 'light'), 'dark');
  assert.equal(resolveExportThemeMode('match-app', 'dark'), 'dark');
  assert.equal(resolveExportThemeMode('match-app', 'light'), 'light');

  for (const preset of EXPORT_THEME_PRESET_OPTIONS) {
    assert.equal(normalizeExportThemePreset(preset.id), preset.id);
  }
  assert.equal(normalizeExportThemePreset('unknown-theme'), DEFAULT_EXPORT_THEME_PRESET);
});

test('all export presets produce valid themed diagram SVGs, diagram PDFs, and Markdown PDFs in both light and dark modes', () => {
  const sampleBoard: ExportBoardState = {
    version: 1,
    nodes: [
      { id: 'sec-1', type: 'section', x: 0, y: 0, w: 320, h: 180, text: 'Plane', color: 'sky' },
      { id: 'sh-1', type: 'shape', x: 24, y: 50, w: 120, h: 60, text: 'API', color: 'emerald', shape: 'rect' },
      { id: 'st-1', type: 'sticky', x: 170, y: 50, w: 120, h: 80, text: 'SLA', color: 'amber' },
    ],
    connectors: [{ id: 'c1', fromId: 'sh-1', toId: 'st-1', color: 'sky', direction: 'forward' }],
    strokes: [],
  };

  const sampleMd = '# Export Theme Test\n\nBody with `code`.\n\n| A | B |\n| --- | --- |\n| 1 | 2 |\n\n- [x] Done\n- [ ] Todo';

  for (const preset of EXPORT_THEME_PRESET_OPTIONS) {
    for (const mode of ['light', 'dark'] as const) {
      const diagPal = resolveDiagramExportPalette(mode, preset.id);
      const mdPal = resolveMarkdownExportPalette(mode, preset.id);
      assert.ok(diagPal.pageBgHex.startsWith('#'));
      assert.ok(mdPal.pageBgHex.startsWith('#'));

      const { svg } = buildBoardSvgMarkup(sampleBoard, {
        title: `Board ${preset.id} ${mode}`,
        theme: mode,
        preset: preset.id,
      });
      assert.ok(svg.startsWith('<svg '));
      assert.ok(svg.includes(`Board ${preset.id} ${mode}`));

      const boardPdf = new TextDecoder('latin1').decode(
        buildBoardPdfBytes(sampleBoard, {
          title: `Board ${preset.id} ${mode}`,
          theme: mode,
          preset: preset.id,
        })
      );
      assert.ok(boardPdf.startsWith('%PDF-1.4\n'));
      assert.ok(boardPdf.trimEnd().endsWith('%%EOF'));

      const mdPdf = new TextDecoder('latin1').decode(
        buildMarkdownPdfBytes(sampleMd, {
          title: `Note ${preset.id} ${mode}`,
          theme: mode,
          preset: preset.id,
        })
      );
      assert.ok(mdPdf.startsWith('%PDF-1.4\n'));
      assert.ok(mdPdf.trimEnd().endsWith('%%EOF'));
    }
  }

  // Distinct presets produce genuinely different surface colors
  const editorialLight = resolveMarkdownExportPalette('light', 'editorial');
  const blueprintDark = resolveMarkdownExportPalette('dark', 'blueprint');
  assert.equal(editorialLight.pageBgHex, '#FBF8F1');
  assert.equal(blueprintDark.pageBgHex, '#0B1628');
});
