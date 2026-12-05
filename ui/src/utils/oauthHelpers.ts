export interface LoopbackRedirectTarget {
  port: number;
  path: string;
}

/**
 * Extract an HTTP loopback OAuth callback target (`localhost`, `127.0.0.1`, or `[::1]` on an
 * unprivileged port >= 1024, excluding MetroDeck's daemon port 8420) from an HTTP(S) authorization
 * URL's `redirect_uri` or `redirect_to` query parameter.
 *
 * Rejects non-HTTP(S) authorization URLs, non-loopback hosts, HTTPS redirect URIs, and privileged
 * ports (< 1024) to prevent SSRF and scheme abuse.
 */
export function extractLoopbackRedirectTarget(authUrl: string): LoopbackRedirectTarget | null {
  try {
    const outer = new URL(authUrl);
    if (outer.protocol !== 'http:' && outer.protocol !== 'https:') return null;
    const redir =
      outer.searchParams.get('redirect_uri') || outer.searchParams.get('redirect_to');
    if (!redir) return null;
    const inner = new URL(redir);
    if (inner.protocol !== 'http:') return null;
    const host = inner.hostname.toLowerCase();
    if (host !== 'localhost' && host !== '127.0.0.1' && host !== '[::1]' && host !== '::1') {
      return null;
    }
    const port = Number(inner.port);
    if (!Number.isInteger(port) || port < 1024 || port > 65535 || port === 8420) return null;
    return { port, path: inner.pathname || '/' };
  } catch {
    return null;
  }
}

/**
 * Determine whether `startIntegrationLogin` should pass `remote_client: true` so the daemon
 * yields browser opening to the MetroDeck client (Desktop Tauri / Android / remote browser)
 * instead of attempting to spawn a browser inside the daemon host (e.g., headless WSL2/Linux).
 */
export function shouldRequestRemoteOAuthClient(
  isRemoteClient: boolean,
  isTauri: boolean
): boolean {
  return isRemoteClient || isTauri;
}
