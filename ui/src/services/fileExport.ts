/**
 * Cross-platform file export helper ("Save As" + "Show in Folder"):
 * - Desktop Native (Tauri PC / Mac / Linux): invokes Rust `save_exported_file` (native OS Save As
 *   dialog) and returns the exact destination path, plus `reveal_exported_file` to open Finder /
 *   Explorer / file manager.
 * - Web Browser (Chrome / Edge): uses File System Access API (`window.showSaveFilePicker`) for a
 *   native Save As dialog when available outside automated WebDriver sessions, with transparent
 *   fallback to `<a download>` (default browser Downloads folder).
 * - Other Web Browsers & Android: `<a download>` blob download fallback.
 */

export type ExportSaveMethod = 'tauri-save-as' | 'web-save-picker' | 'browser-download';

export interface SaveExportedBytesOptions {
  filename: string;
  mimeType: string;
  description?: string;
  extension?: string;
}

export interface SaveExportResult {
  saved: boolean;
  cancelled: boolean;
  filename: string;
  path: string | null;
  byteLength: number;
  method: ExportSaveMethod;
}

interface TauriSaveExportResult {
  saved: boolean;
  cancelled: boolean;
  path?: string | null;
  filename: string;
  byte_length: number;
}

interface WebFileSystemWritable {
  write(data: Blob | Uint8Array): Promise<void>;
  close(): Promise<void>;
}

interface WebFileSystemFileHandle {
  name?: string;
  createWritable(): Promise<WebFileSystemWritable>;
}

interface WebSaveFilePickerOptions {
  suggestedName?: string;
  types?: Array<{
    description?: string;
    accept: Record<string, string[]>;
  }>;
}

type WindowWithSavePicker = Window & {
  __TAURI_INTERNALS__?: unknown;
  MetroDeckAndroid?: unknown;
  showSaveFilePicker?: (opts?: WebSaveFilePickerOptions) => Promise<WebFileSystemFileHandle>;
};

function isDesktopTauriEnv(): boolean {
  if (typeof window === 'undefined') return false;
  const win = window as WindowWithSavePicker;
  if (!win.__TAURI_INTERNALS__) return false;
  if (win.MetroDeckAndroid) return false;
  if (typeof navigator !== 'undefined' && /Android/i.test(navigator.userAgent)) return false;
  return true;
}

export function shouldUseWebSaveFilePicker(
  win: Partial<WindowWithSavePicker> | undefined = typeof window !== 'undefined'
    ? (window as WindowWithSavePicker)
    : undefined,
  nav: Partial<Navigator> | undefined = typeof navigator !== 'undefined' ? navigator : undefined
): boolean {
  if (!win || typeof win.showSaveFilePicker !== 'function') return false;
  if (win.__TAURI_INTERNALS__) return false;
  if (nav?.webdriver) return false;
  return true;
}

/**
 * Chunked Uint8Array -> base64 encoder safe for multi-megabyte exports without call-stack overflow.
 */
export function bytesToBase64(bytes: Uint8Array): string {
  const chunkSize = 0x8000;
  const parts: string[] = [];
  for (let i = 0; i < bytes.length; i += chunkSize) {
    const slice = bytes.subarray(i, Math.min(bytes.length, i + chunkSize));
    let chunk = '';
    for (let j = 0; j < slice.length; j += 1) {
      chunk += String.fromCharCode(slice[j]);
    }
    parts.push(chunk);
  }
  return btoa(parts.join(''));
}

function triggerBrowserBlobDownload(blob: Blob, filename: string): void {
  const url = URL.createObjectURL(blob);
  const anchor = document.createElement('a');
  anchor.href = url;
  anchor.download = filename;
  anchor.style.display = 'none';
  document.body.appendChild(anchor);
  anchor.click();
  setTimeout(() => {
    anchor.remove();
    URL.revokeObjectURL(url);
  }, 1500);
}

function normalizeExtension(ext?: string, filename?: string): string {
  const raw = (ext || '').trim().replace(/^\.+/, '');
  if (raw) return `.${raw.toLowerCase()}`;
  const match = (filename || '').match(/\.([a-z0-9]+)$/i);
  return match ? `.${match[1].toLowerCase()}` : '';
}

export async function saveExportedBytes(
  bytes: Uint8Array,
  opts: SaveExportedBytesOptions
): Promise<SaveExportResult> {
  const filename = opts.filename || 'diagram-note';
  const mimeType = opts.mimeType || 'application/octet-stream';

  // 1. Desktop Tauri: native OS Save As dialog via Rust command
  if (isDesktopTauriEnv()) {
    const { invoke } = await import('@tauri-apps/api/core');
    // If the Save As dialog is minimized or buried behind another app, clicking anywhere in
    // MetroDeck or refocusing the window immediately restores & surfaces it.
    let lastFocusPokeAt = 0;
    const pokeActiveDialog = () => {
      const now = Date.now();
      if (now - lastFocusPokeAt < 350) return;
      lastFocusPokeAt = now;
      void invoke<boolean>('focus_active_export_dialog').catch(() => {});
    };
    window.addEventListener('focus', pokeActiveDialog);
    window.addEventListener('pointerdown', pokeActiveDialog, true);
    try {
      const res = await invoke<TauriSaveExportResult>('save_exported_file', {
        defaultFilename: filename,
        mimeType,
        contentBase64: bytesToBase64(bytes),
      });
      return {
        saved: Boolean(res.saved),
        cancelled: Boolean(res.cancelled),
        filename: res.filename || filename,
        path: res.path ?? null,
        byteLength: res.byte_length ?? (res.saved ? bytes.byteLength : 0),
        method: 'tauri-save-as',
      };
    } finally {
      window.removeEventListener('focus', pokeActiveDialog);
      window.removeEventListener('pointerdown', pokeActiveDialog, true);
    }
  }

  // 2. Web Browser with File System Access API: native Save As picker
  if (shouldUseWebSaveFilePicker()) {
    const win = window as WindowWithSavePicker;
    const dotExt = normalizeExtension(opts.extension, filename);
    const pickerOpts: WebSaveFilePickerOptions = {
      suggestedName: filename,
    };
    if (dotExt) {
      pickerOpts.types = [
        {
          description: opts.description || 'Exported File',
          accept: { [mimeType]: [dotExt] },
        },
      ];
    }
    try {
      const handle = await win.showSaveFilePicker!(pickerOpts);
      const writable = await handle.createWritable();
      const copy = new Uint8Array(bytes.byteLength);
      copy.set(bytes);
      await writable.write(new Blob([copy], { type: mimeType }));
      await writable.close();
      return {
        saved: true,
        cancelled: false,
        filename: handle.name || filename,
        path: null,
        byteLength: bytes.byteLength,
        method: 'web-save-picker',
      };
    } catch (err) {
      if (err instanceof DOMException && err.name === 'AbortError') {
        return {
          saved: false,
          cancelled: true,
          filename,
          path: null,
          byteLength: 0,
          method: 'web-save-picker',
        };
      }
      // Fall through to standard browser download if picker is blocked (e.g. iframe/expired gesture)
    }
  }

  // 3. Standard browser download fallback -> browser's Downloads folder
  const copy = new Uint8Array(bytes.byteLength);
  copy.set(bytes);
  const blob = new Blob([copy], { type: mimeType });
  triggerBrowserBlobDownload(blob, filename);
  return {
    saved: true,
    cancelled: false,
    filename,
    path: null,
    byteLength: bytes.byteLength,
    method: 'browser-download',
  };
}

export async function revealSavedExportFile(path: string): Promise<boolean> {
  if (!path || !isDesktopTauriEnv()) return false;
  try {
    const { invoke } = await import('@tauri-apps/api/core');
    return Boolean(await invoke<boolean>('reveal_exported_file', { path }));
  } catch {
    return false;
  }
}

export function formatExportLandingNotification(
  kind: 'PDF' | 'PNG' | 'PPTX' | 'HTML',
  result: Pick<SaveExportResult, 'filename' | 'path' | 'method'>,
  subject: 'Diagram' | 'Note' | 'Presentation' = 'Diagram'
): { title: string; detail: string } {
  const title = `${subject} ${kind} saved`;
  if (result.path) {
    return { title, detail: `Saved to ${result.path}` };
  }
  if (result.method === 'web-save-picker') {
    return { title, detail: `Saved as ${result.filename}` };
  }
  return { title, detail: `${result.filename} saved to your Downloads folder` };
}
