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

function isLoopbackHost(hostname: string): boolean {
  const host = hostname.toLowerCase().replace(/^\[|\]$/g, '');
  return host === 'localhost' || host === '127.0.0.1' || host === '::1';
}

function isBlockedLocalDaemonOrigin(parsed: URL): boolean {
  const host = parsed.hostname.toLowerCase().replace(/^\[|\]$/g, '');
  const isLoop = isLoopbackHost(host) || host === '0.0.0.0';
  if (!isLoop) return false;
  const port = parsed.port || (parsed.protocol === 'https:' ? '443' : '80');
  return port === '8420' || port === '8429';
}

/**
 * Validates an iframe preview URL: must be `http:` or `https:`, must not share
 * `currentOrigin`, and must not target local MetroDeck daemon loopback ports (:8420 / :8429).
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
    if (isBlockedLocalDaemonOrigin(parsed)) {
      return null;
    }
    return parsed.href;
  } catch {
    return null;
  }
}

/**
 * Validates an integrated VS Code Web iframe URL: must be HTTPS or loopback HTTP,
 * must not share `currentOrigin`, and must not target local MetroDeck daemon ports.
 */
export function safeVsCodeIframeUrl(
  raw: string | undefined | null,
  currentOrigin?: string | null
): string | null {
  const safe = safePreviewIframeUrl(raw, currentOrigin);
  if (!safe) return null;
  try {
    const parsed = new URL(safe);
    if (parsed.protocol === 'https:') {
      return parsed.href;
    }
    if (parsed.protocol === 'http:' && isLoopbackHost(parsed.hostname)) {
      return parsed.href;
    }
    return null;
  } catch {
    return null;
  }
}

/**
 * Validates a desktop VS Code protocol URI (`vscode://...` or `vscode-insiders://...`).
 */
export function safeVsCodeUri(raw: string | undefined | null): string | null {
  const trimmed = (raw ?? '').trim();
  if (!trimmed) return null;
  if (/[\u0000-\u001f\u007f]/.test(trimmed)) return null;
  if (!/^vscode(?:-insiders)?:\/\//i.test(trimmed)) return null;
  return trimmed;
}

/**
 * Verifies a daemon-mediated OAuth callback URL origin strictly matches the expected target server origin.
 */
export function isExpectedOAuthCallbackOrigin(
  callbackUrl: string | undefined | null,
  expectedTargetUrl: string | undefined | null
): boolean {
  const safeCb = safeHttpUrl(callbackUrl);
  const safeExpected = safeHttpUrl(expectedTargetUrl);
  if (!safeCb || !safeExpected) return false;
  try {
    return new URL(safeCb).origin.toLowerCase() === new URL(safeExpected).origin.toLowerCase();
  } catch {
    return false;
  }
}

/**
 * Sanitizes a user-supplied machine name to shell-safe `[A-Za-z0-9._-]` characters
 * (never starting with `-` so it cannot inject CLI flags).
 */
export function sanitizeShellHostName(raw: string | undefined | null): string {
  const cleaned = (raw ?? '')
    .trim()
    .replace(/[^A-Za-z0-9._-]+/g, '-')
    .replace(/-+/g, '-')
    .replace(/^-+|-+$/g, '')
    .slice(0, 64);
  return cleaned || 'my-machine';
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
