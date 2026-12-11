/**
 * Shared URL validation and terminal output sanitization helpers.
 * Zero Vue/DOM dependencies so they can be directly unit-tested under Node.
 */

import { safeEditorUri } from './editorLinks.ts';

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

function normalizeHostname(hostname: string): string {
  return hostname.toLowerCase().replace(/^\[|\]$/g, '').replace(/\.+$/, '');
}

function isIpv4Loopback(host: string): boolean {
  const m = /^(\d{1,3})\.(\d{1,3})\.(\d{1,3})\.(\d{1,3})$/.exec(host);
  if (!m) return false;
  const a = Number(m[1]);
  const b = Number(m[2]);
  const c = Number(m[3]);
  const d = Number(m[4]);
  if (a > 255 || b > 255 || c > 255 || d > 255) return false;
  return a === 127;
}

function isIpv4MappedLoopback(host: string): boolean {
  // Dotted form: ::ffff:127.x.y.z
  if (host.startsWith('::ffff:')) {
    const rest = host.slice('::ffff:'.length);
    if (isIpv4Loopback(rest)) return true;
    // WHATWG URL normalized hex form: ::ffff:7fXX:YYYY (e.g. ::ffff:7f00:1)
    if (/^7f[0-9a-f]{2}:[0-9a-f]{1,4}$/i.test(rest)) return true;
  }
  // Expanded IPv4-mapped IPv6 form: 0:0:0:0:0:ffff:127.x.y.z or 0000:...:ffff:7fXX:YYYY
  if (/^(?:0{1,4}:){5}ffff:(?:127\.\d{1,3}\.\d{1,3}\.\d{1,3}|7f[0-9a-f]{2}:[0-9a-f]{1,4})$/i.test(host)) {
    return true;
  }
  return false;
}

export function isLoopbackHost(hostname: string): boolean {
  const host = normalizeHostname(hostname);
  if (!host) return false;
  if (host === 'localhost' || host.endsWith('.localhost')) return true;
  if (host === '::1' || /^(?:0{1,4}:){7}0{0,3}1$/.test(host)) return true;
  if (isIpv4Loopback(host)) return true;
  if (isIpv4MappedLoopback(host)) return true;
  return false;
}

function isUnspecifiedBindHost(hostname: string): boolean {
  const host = normalizeHostname(hostname);
  return (
    host === '0.0.0.0' ||
    host === '::' ||
    host === '::ffff:0.0.0.0' ||
    host === '::ffff:0:0' ||
    /^(?:0{1,4}:){7}0{1,4}$/.test(host)
  );
}

function parseOriginOrNull(raw: string | undefined | null): string | null {
  const safe = safeHttpUrl(raw);
  if (!safe) return null;
  try {
    const o = new URL(safe).origin;
    return o && o !== 'null' ? o : null;
  } catch {
    return null;
  }
}

function isBlockedLocalDaemonOrigin(parsed: URL, activeServerOrigin?: string | null): boolean {
  const daemonOrigin = parseOriginOrNull(activeServerOrigin);
  if (daemonOrigin && parsed.origin === daemonOrigin) {
    return true;
  }
  const host = parsed.hostname;
  const isLoopOrUnspecified = isLoopbackHost(host) || isUnspecifiedBindHost(host);
  if (!isLoopOrUnspecified) return false;
  const port = parsed.port || (parsed.protocol === 'https:' ? '443' : '80');
  return port === '8420' || port === '8429';
}

/**
 * Validates an iframe preview URL: must be `http:` or `https:`, must not share
 * `currentOrigin`, must not match `activeServerOrigin`, and must not target local
 * MetroDeck daemon loopback ports (:8420 / :8429).
 */
export function safePreviewIframeUrl(
  raw: string | undefined | null,
  currentOrigin?: string | null,
  activeServerOrigin?: string | null
): string | null {
  const safe = safeHttpUrl(raw);
  if (!safe) return null;
  try {
    const parsed = new URL(safe);
    const origin = (currentOrigin ?? '').trim();
    if (origin && origin !== 'null' && parsed.origin === origin) {
      return null;
    }
    if (isBlockedLocalDaemonOrigin(parsed, activeServerOrigin)) {
      return null;
    }
    return parsed.href;
  } catch {
    return null;
  }
}

/**
 * Validates an integrated VS Code Web iframe URL: must be HTTPS or loopback HTTP,
 * must not share `currentOrigin`, must not match `activeServerOrigin`, and must not
 * target local MetroDeck daemon ports.
 */
export function safeVsCodeIframeUrl(
  raw: string | undefined | null,
  currentOrigin?: string | null,
  activeServerOrigin?: string | null
): string | null {
  const safe = safePreviewIframeUrl(raw, currentOrigin, activeServerOrigin);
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
 * Validates whether a `?branch_server=` query target is authorized to reconfigure the UI:
 * - Page must be served from a `/branch-ui/` preview path.
 * - Target must be a valid `http(s)` URL without embedded credentials.
 * - Target must either be loopback-to-loopback OR match the exact same hostname without
 *   downgrading `https:` to `http:`.
 */
export function isSameHostLoopbackOrBranchServer(
  targetUrl: string | undefined | null,
  currentLocation: { origin: string; pathname: string } | null | undefined
): boolean {
  if (!currentLocation || !currentLocation.pathname.startsWith('/branch-ui/')) {
    return false;
  }
  const safeTarget = safeHttpUrl(targetUrl);
  const safeCurrent = safeHttpUrl(currentLocation.origin);
  if (!safeTarget || !safeCurrent) return false;
  try {
    const target = new URL(safeTarget);
    const current = new URL(safeCurrent);
    if (target.username || target.password) return false;
    const targetHost = normalizeHostname(target.hostname);
    const currentHost = normalizeHostname(current.hostname);
    if (!targetHost || !currentHost) return false;
    if (isLoopbackHost(targetHost) && isLoopbackHost(currentHost)) {
      return true;
    }
    if (targetHost !== currentHost) return false;
    if (current.protocol === 'https:' && target.protocol !== 'https:') return false;
    return true;
  } catch {
    return false;
  }
}

/**
 * Builds a tmux WebSocket URL while guaranteeing that `defaultAuthToken` (e.g. live OIDC JWT)
 * is NEVER forwarded to a cross-origin `baseOverride` (even if `tokenOverride` is omitted/undefined),
 * and that `baseOverride` is validated via `isSafeEndpoint`.
 */
export function buildTmuxWsUrl(params: {
  agentId: string;
  cols: number;
  rows: number;
  defaultServerUrl: string;
  defaultAuthToken?: string | null;
  baseOverride?: string;
  tokenOverride?: string;
  isSafeEndpoint: (url: string) => boolean;
}): string {
  const defaultBase = params.defaultServerUrl.trim().replace(/\/+$/, '');
  const overrideClean = params.baseOverride?.trim().replace(/\/+$/, '') || '';
  const hasOverride = overrideClean.length > 0;
  const overrideSafe = hasOverride && params.isSafeEndpoint(overrideClean);
  const base = overrideSafe ? overrideClean : defaultBase;
  const wsBase = base.replace(/^https:\/\//i, 'wss://').replace(/^http:\/\//i, 'ws://');

  let isCrossOriginOverride = false;
  if (overrideSafe) {
    try {
      isCrossOriginOverride = new URL(base).origin !== new URL(defaultBase).origin;
    } catch {
      isCrossOriginOverride = true;
    }
  }

  let tok = '';
  if (hasOverride && !overrideSafe) {
    // Rejected unsafe baseOverride: never forward caller token overrides to an unexpected fallback
    tok = (params.defaultAuthToken ?? '').trim();
  } else if (params.tokenOverride !== undefined) {
    tok = params.tokenOverride.trim();
  } else if (!isCrossOriginOverride) {
    tok = (params.defaultAuthToken ?? '').trim();
  }

  const tokenParam = tok && params.isSafeEndpoint(base) ? `&token=${encodeURIComponent(tok)}` : '';
  return `${wsBase}/api/v1/agents/${encodeURIComponent(params.agentId)}/tmux/ws?cols=${params.cols}&rows=${params.rows}${tokenParam}`;
}

/**
 * Formats an MCP stdio argument array into a shell-quoted string that losslessly round-trips
 * through `parseMcpArgs` (preserving arguments containing spaces, quotes, or backslashes).
 */
export function formatMcpArgs(args: string[]): string {
  return args
    .map((arg) => {
      if (arg === '') return '""';
      if (!/[\s"'\\]/.test(arg)) return arg;
      if (!arg.includes("'")) return `'${arg}'`;
      return `"${arg.replace(/\\/g, '\\\\').replace(/"/g, '\\"')}"`;
    })
    .join(' ');
}

/**
 * Parses a shell-quoted MCP stdio argument string back into an argument array.
 */
export function parseMcpArgs(raw: string): string[] {
  const out: string[] = [];
  let cur = '';
  let inToken = false;
  let quote: '"' | "'" | null = null;
  for (let i = 0; i < raw.length; i++) {
    const ch = raw[i];
    if (quote) {
      if (
        quote === '"' &&
        ch === '\\' &&
        i + 1 < raw.length &&
        (raw[i + 1] === '"' || raw[i + 1] === '\\')
      ) {
        cur += raw[++i];
      } else if (ch === quote) {
        quote = null;
      } else {
        cur += ch;
      }
    } else if (ch === '"' || ch === "'") {
      quote = ch;
      inToken = true;
    } else if (/\s/.test(ch)) {
      if (inToken) {
        out.push(cur);
        cur = '';
        inToken = false;
      }
    } else {
      cur += ch;
      inToken = true;
    }
  }
  if (inToken) out.push(cur);
  return out;
}

const MCP_SECRET_KEY_RE =
  /(?:auth|token|secret|pass|bearer|cookie|credential|api[_-]?key|private[_-]?key|database[_-]?url|(?:^|[_-])(?:key|jwt|pat|dsn)(?:$|[_-]))/i;

/**
 * Returns true if an MCP environment variable or HTTP header key looks like a credential/secret
 * that should default to vaulted secret storage.
 */
export function looksLikeSecretKey(key: string): boolean {
  const trimmed = key.trim();
  if (!trimmed) return false;
  return MCP_SECRET_KEY_RE.test(trimmed);
}

/**
 * Validates a desktop VS Code protocol URI (`vscode://...` or `vscode-insiders://...`)
 * by delegating to `safeEditorUri` (strictly enforcing `file/` or `vscode-remote/ssh-remote+`
 * canonical paths, blocking UNC/SMB paths, `..` traversal, query/fragment, and extension URIs).
 */
export function safeVsCodeUri(raw: string | undefined | null): string | null {
  const safe = safeEditorUri(raw);
  if (!safe) return null;
  if (!/^vscode(?:-insiders)?:\/\//i.test(safe)) return null;
  return safe;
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
