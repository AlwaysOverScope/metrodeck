import test from 'node:test';
import assert from 'node:assert/strict';
import {
  bytesToBase64,
  formatExportLandingNotification,
  shouldUseWebSaveFilePicker,
} from '../src/services/fileExport.ts';

test('bytesToBase64 encodes small, binary, and large chunked payloads accurately', () => {
  assert.equal(bytesToBase64(new Uint8Array([])), '');

  const pngHeader = new Uint8Array([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]);
  assert.equal(bytesToBase64(pngHeader), Buffer.from(pngHeader).toString('base64'));

  // Exercise chunked encoding across multiple 32 KiB slices
  const large = new Uint8Array(96 * 1024 + 17);
  for (let i = 0; i < large.length; i += 1) {
    large[i] = (i * 31 + 7) & 0xff;
  }
  assert.equal(bytesToBase64(large), Buffer.from(large).toString('base64'));
});

test('shouldUseWebSaveFilePicker enables Save As in normal browsers and defers in Tauri or WebDriver', () => {
  const pickerFn = async () => ({
    name: 'out.pdf',
    createWritable: async () => ({ write: async () => {}, close: async () => {} }),
  });

  assert.equal(shouldUseWebSaveFilePicker({ showSaveFilePicker: pickerFn }, { webdriver: false }), true);
  assert.equal(shouldUseWebSaveFilePicker({ showSaveFilePicker: pickerFn }, { webdriver: true }), false);
  assert.equal(
    shouldUseWebSaveFilePicker({ showSaveFilePicker: pickerFn, __TAURI_INTERNALS__: {} }, { webdriver: false }),
    false
  );
  assert.equal(shouldUseWebSaveFilePicker({}, { webdriver: false }), false);
});

test('formatExportLandingNotification reports exact path, chosen filename, or Downloads folder', () => {
  assert.deepEqual(
    formatExportLandingNotification('PDF', {
      filename: 'ArchitectureDiagram.pdf',
      path: '/Users/alice/Documents/ArchitectureDiagram.pdf',
      method: 'tauri-save-as',
    }),
    {
      title: 'Diagram PDF saved',
      detail: 'Saved to /Users/alice/Documents/ArchitectureDiagram.pdf',
    }
  );

  assert.deepEqual(
    formatExportLandingNotification('PNG', {
      filename: 'ArchitectureDiagram.png',
      path: null,
      method: 'web-save-picker',
    }),
    {
      title: 'Diagram PNG saved',
      detail: 'Saved as ArchitectureDiagram.png',
    }
  );

  assert.deepEqual(
    formatExportLandingNotification('PNG', {
      filename: 'ArchitectureDiagram.png',
      path: null,
      method: 'browser-download',
    }),
    {
      title: 'Diagram PNG saved',
      detail: 'ArchitectureDiagram.png saved to your Downloads folder',
    }
  );
});
