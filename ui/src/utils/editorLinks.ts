export type FileOpenEditorId =
  | 'vscode'
  | 'cursor'
  | 'windsurf'
  | 'antigravity'
  | 'zed'
  | 'vscode-insiders'
  | 'codium'
  | 'sublime'
  | 'copy-path';

export interface FileOpenEditorMeta {
  id: FileOpenEditorId;
  name: string;
  tagline: string;
  scheme: string | null;
  badge?: string;
}

export const FILE_OPEN_EDITOR_OPTIONS: FileOpenEditorMeta[] = [
  {
    id: 'vscode',
    name: 'VS Code',
    tagline: 'Open files directly in Visual Studio Code at the exact line',
    scheme: 'vscode',
    badge: 'Default',
  },
  {
    id: 'cursor',
    name: 'Cursor',
    tagline: 'Open files in Cursor with full line-number & Remote-SSH support',
    scheme: 'cursor',
  },
  {
    id: 'windsurf',
    name: 'Windsurf',
    tagline: 'Open files directly in Windsurf editor',
    scheme: 'windsurf',
  },
  {
    id: 'antigravity',
    name: 'Antigravity',
    tagline: 'Open files in Google Antigravity IDE',
    scheme: 'antigravity',
  },
  {
    id: 'zed',
    name: 'Zed',
    tagline: 'Open files in Zed (supports local files and zed://ssh remotes)',
    scheme: 'zed',
  },
  {
    id: 'vscode-insiders',
    name: 'VS Code Insiders',
    tagline: 'Open files in Visual Studio Code Insiders',
    scheme: 'vscode-insiders',
  },
  {
    id: 'codium',
    name: 'VSCodium',
    tagline: 'Open files in VSCodium',
    scheme: 'vscodium',
  },
  {
    id: 'sublime',
    name: 'Sublime Text',
    tagline: 'Open files via Sublime Text URL handler (subl://)',
    scheme: 'subl',
  },
  {
    id: 'copy-path',
    name: 'Copy Path',
    tagline: 'Copy the file path (and line number) to your clipboard on click',
    scheme: null,
  },
];

const VALID_EDITOR_IDS = new Set<FileOpenEditorId>(FILE_OPEN_EDITOR_OPTIONS.map((o) => o.id));

const ALLOWED_EDITOR_URI_SCHEMES = new Set<string>(
  FILE_OPEN_EDITOR_OPTIONS.map((o) => o.scheme).filter((s): s is string => Boolean(s))
);

export function isValidFileOpenEditor(raw: unknown): raw is FileOpenEditorId {
  return typeof raw === 'string' && VALID_EDITOR_IDS.has(raw as FileOpenEditorId);
}

export function getFileOpenEditorMeta(id: FileOpenEditorId): FileOpenEditorMeta {
  return (
    FILE_OPEN_EDITOR_OPTIONS.find((o) => o.id === id) ?? FILE_OPEN_EDITOR_OPTIONS[0]
  );
}

export interface ParsedFileLinkTarget {
  path: string;
  line: number | null;
  endLine: number | null;
  copyText: string;
}

/**
 * Parse a file link target like `/path/to/file.ts`, `/path/to/file.ts:42`,
 * `/path/to/file.ts#L42-L50`, or `C:\src\app.ts:12` without breaking Windows drive letters.
 */
export function parseFileLinkTarget(raw: string): ParsedFileLinkTarget {
  let clean = (raw ?? '').trim().replace(/^file:\/\//i, '');
  let line: number | null = null;
  let endLine: number | null = null;

  const hashIdx = clean.indexOf('#');
  if (hashIdx >= 0) {
    const hash = clean.slice(hashIdx + 1);
    clean = clean.slice(0, hashIdx);
    const m = hash.match(/^L?(\d+)(?:-L?(\d+))?$/i);
    if (m) {
      line = Number(m[1]);
      endLine = m[2] ? Number(m[2]) : null;
    }
  }

  if (line === null) {
    // Match trailing `:line:col` first, then `:line`, avoiding Windows drive prefix like `C:`
    const colonMatch =
      clean.match(/^(.*[^:]):(\d+):(\d+)$/) ?? clean.match(/^(.*[^:]):(\d+)$/);
    if (colonMatch && colonMatch[1] && !/^[A-Za-z]$/.test(colonMatch[1])) {
      clean = colonMatch[1];
      line = Number(colonMatch[2]);
    }
  }

  // Strip stray leading slash before a Windows drive letter (`/C:/...` -> `C:/...`)
  if (/^\/[A-Za-z]:[\\/]/.test(clean)) {
    clean = clean.slice(1);
  }

  const normalizedLine = line && Number.isFinite(line) && line > 0 ? Math.floor(line) : null;
  const normalizedEnd =
    endLine && Number.isFinite(endLine) && endLine > 0 ? Math.floor(endLine) : null;
  const copyText = normalizedLine ? `${clean}:${normalizedLine}` : clean;

  return {
    path: clean,
    line: normalizedLine,
    endLine: normalizedEnd,
    copyText,
  };
}

function encodeEditorPathSegments(path: string): string {
  const forward = path.replace(/\\/g, '/');
  const withLeadingSlash = forward.startsWith('/') ? forward : `/${forward}`;
  return withLeadingSlash
    .split('/')
    .map((seg, idx) => {
      // Preserve Windows drive segment like `C:` at index 1 after leading `/`
      if (idx === 1 && /^[A-Za-z]:$/.test(seg)) {
        return seg;
      }
      return encodeURIComponent(seg);
    })
    .join('/');
}

/**
 * Validates that a URI uses one of the allowlisted desktop text editor protocol schemes
 * and contains no control characters, whitespace, or shell quote characters.
 */
export function safeEditorUri(raw: string | undefined | null): string | null {
  const trimmed = (raw ?? '').trim();
  if (!trimmed) return null;
  if (/[\u0000-\u001f\u007f\s"'`]/.test(trimmed)) return null;
  const match = trimmed.match(/^([a-z][a-z0-9+.-]*):\/\//i);
  if (!match) return null;
  const scheme = match[1].toLowerCase();
  if (!ALLOWED_EDITOR_URI_SCHEMES.has(scheme)) return null;
  return trimmed;
}

/**
 * Build a protocol URI for opening a local or remote SSH file in the chosen text editor.
 * Returns `null` for `copy-path` or invalid/empty paths.
 */
export function buildEditorFileUri(
  editorId: FileOpenEditorId,
  filePath: string,
  opts?: { line?: number | null; remoteSshHost?: string | null }
): string | null {
  if (editorId === 'copy-path') return null;
  const meta = getFileOpenEditorMeta(editorId);
  if (!meta.scheme) return null;

  const parsed = parseFileLinkTarget(filePath);
  if (!parsed.path) return null;

  const line =
    typeof opts?.line === 'number' && Number.isFinite(opts.line) && opts.line > 0
      ? Math.floor(opts.line)
      : parsed.line;

  const encodedPath = encodeEditorPathSegments(parsed.path);
  const sshHost = (opts?.remoteSshHost ?? '').trim();
  const isWindowsPath = /^[A-Za-z]:[\\/]/.test(parsed.path);

  if (meta.id === 'sublime' || meta.scheme === 'subl') {
    const lineParam = line ? `&line=${line}` : '';
    return safeEditorUri(`subl://open?url=file://${encodedPath}${lineParam}`);
  }

  const lineSuffix = line ? `:${line}` : '';

  if (sshHost && !isWindowsPath) {
    if (meta.scheme === 'zed') {
      return safeEditorUri(`zed://ssh/${encodeURIComponent(sshHost)}${encodedPath}${lineSuffix}`);
    }
    return safeEditorUri(
      `${meta.scheme}://vscode-remote/ssh-remote+${encodeURIComponent(sshHost)}${encodedPath}${lineSuffix}`
    );
  }

  return safeEditorUri(`${meta.scheme}://file${encodedPath}${lineSuffix}`);
}

export interface InfraSshCandidate {
  endpoint?: string | null;
  endpoints?: Array<{ url?: string | null }> | null;
  ssh_target?: string | null;
  metadata?: Record<string, string> | null;
}

function extractHostnameLower(rawUrl: string | null | undefined): string | null {
  const trimmed = (rawUrl ?? '').trim();
  if (!trimmed) return null;
  try {
    return new URL(trimmed).hostname.toLowerCase();
  } catch {
    return null;
  }
}

function isLoopbackHost(host: string): boolean {
  return host === 'localhost' || host === '127.0.0.1' || host === '::1' || host === '[::1]';
}

/**
 * When connected to a remote MetroDeck daemon (e.g., homelab), find the matching Infra's
 * configured SSH target (`user@host`) so VS Code / Cursor / Windsurf / Zed can open remote
 * paths via Remote-SSH rather than looking on the local PC filesystem.
 */
export function resolveRemoteSshTargetForServer(
  serverUrl: string | null | undefined,
  infras: InfraSshCandidate[] | null | undefined
): string | null {
  const serverHost = extractHostnameLower(serverUrl);
  if (!serverHost || isLoopbackHost(serverHost)) return null;
  if (!infras || infras.length === 0) return null;

  for (const inf of infras) {
    const sshTarget = (inf.ssh_target || inf.metadata?.ssh_target || '').trim();
    if (!sshTarget) continue;

    const candidateUrls: string[] = [];
    if (inf.endpoint) candidateUrls.push(inf.endpoint);
    if (Array.isArray(inf.endpoints)) {
      for (const ep of inf.endpoints) {
        if (ep?.url) candidateUrls.push(ep.url);
      }
    }
    if (inf.metadata?.daemon_endpoint) {
      candidateUrls.push(inf.metadata.daemon_endpoint);
    }
    if (inf.metadata?.daemon_endpoints) {
      for (const part of inf.metadata.daemon_endpoints.split(',')) {
        if (part.trim()) candidateUrls.push(part.trim());
      }
    }

    for (const url of candidateUrls) {
      const h = extractHostnameLower(url);
      if (h && h === serverHost) {
        return sshTarget;
      }
    }
  }
  return null;
}

export function fileChipActionTooltip(editorId: FileOpenEditorId, displayPath: string): string {
  if (editorId === 'copy-path') {
    return `Click to copy path: ${displayPath}`;
  }
  const meta = getFileOpenEditorMeta(editorId);
  return `Click to open in ${meta.name}: ${displayPath} (Alt+click to copy path)`;
}
