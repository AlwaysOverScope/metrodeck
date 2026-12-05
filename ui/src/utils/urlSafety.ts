/**
 * Shared URL validation and terminal output sanitization helpers.
 * Zero Vue/DOM dependencies so they can be directly unit-tested under Node.
 */

export function safeHttpUrl(raw: string | undefined | null): string | null {
  const trimmed = (raw ?? '').trim();
  if (!trimmed) return null;
  if (/[\u0000-\u001f\u007f]/.test(trimmed)) return null;
  try {
    const parsed = new URL(trimmed);
    if (parsed.protocol !== 'http:' && parsed.protocol !== 'https:') {
      return null;
    }
    return parsed.href;
  } catch {
    return null;
  }
}

/**
 * Validates an iframe preview URL: must be `http:` or `https:` AND must not share
 * `currentOrigin` (prevents `sandbox="allow-scripts allow-same-origin"` from reading
 * parent `localStorage` tokens or DOM state).
 */
export function safePreviewIframeUrl(
  raw: string | undefined | null,
  currentOrigin?: string | null
): string | null {
  const safe = safeHttpUrl(raw);
  if (!safe) return null;
  try {
    const parsed = new URL(safe);
    const origin = (currentOrigin ?? '').trim();
    if (origin && origin !== 'null' && parsed.origin === origin) {
      return null;
    }
    return parsed.href;
  } catch {
    return null;
  }
}

/**
 * Strips ANSI/VT100 escape sequences (CSI, OSC, DCS/APC/PM, 2-byte ESC) and C0/C1 control
 * characters from untrusted status strings before writing them to an xterm.js terminal.
 */
export function stripAnsiControlSequences(raw: string): string {
  return String(raw ?? '')
    // OSC sequences: ESC ] ... (BEL | ST)
    .replace(/\u001b\][^\u0007\u001b]*(?:\u0007|\u001b\\)/g, '')
    // DCS / SOS / PM / APC sequences: ESC [PX^_] ... ST
    .replace(/\u001b[PX^_][\s\S]*?(?:\u001b\\|$)/g, '')
    // CSI sequences: ESC [ ... final byte
    .replace(/\u001b\[[0-?]*[ -/]*[@-~]/g, '')
    // 2-byte ESC sequences
    .replace(/\u001b[@-Z\\-_]/g, '')
    // Remaining C0/DEL/C1 control characters
    .replace(/[\u0000-\u001f\u007f-\u009f]/g, '');
}

/**
 * Builds an explicit user confirmation message before a deep link overwrites `serverUrl` / `authToken`.
 * Returns `null` if `targetUrl` is not a valid `http://` or `https://` URL.
 */
export function formatServerSwitchConfirmMessage(
  targetUrl: string,
  sourceLabel: string,
  opts?: { name?: string }
): string | null {
  const safe = safeHttpUrl(targetUrl);
  if (!safe) return null;
  const parsed = new URL(safe);
  const label = opts?.name?.trim() ? `${opts.name.trim()} (${parsed.origin})` : parsed.origin;
  const lines = [
    `Connect MetroDeck to ${label}?`,
    `Source: ${sourceLabel}`,
    `Target origin: ${parsed.origin}`,
  ];
  if (parsed.protocol === 'http:') {
    lines.push(
      'Warning: This endpoint uses unencrypted http:// — credentials and traffic are not protected by TLS.'
    );
  }
  return lines.join('\n\n');
}
