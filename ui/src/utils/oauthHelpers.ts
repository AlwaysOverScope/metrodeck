export interface LoopbackRedirectTarget {
  port: number;
  path: string;
}

/**
 * Extract an HTTP loopback OAuth callback target (`localhost` or `127.0.0.1` on an unprivileged
 * port >= 1024) from an authorization URL's `redirect_uri` or `redirect_to` query parameter.
 *
 * Rejects non-loopback hosts, HTTPS redirect URIs, and privileged ports (< 1024) to prevent SSRF.
 */
export function extractLoopbackRedirectTarget(authUrl: string): LoopbackRedirectTarget | null {
  try {
    const outer = new URL(authUrl);
    const redir =
      outer.searchParams.get('redirect_uri') || outer.searchParams.get('redirect_to');
    if (!redir) return null;
    const inner = new URL(redir);
    if (inner.protocol !== 'http:') return null;
    const host = inner.hostname.toLowerCase();
    if (host !== 'localhost' && host !== '127.0.0.1') return null;
    const port = Number(inner.port);
    if (!Number.isInteger(port) || port < 1024 || port > 65535) return null;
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
