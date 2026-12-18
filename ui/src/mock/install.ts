/**
 * Runs the real UI against canned data, with no daemon anywhere.
 *
 * Intercepts at `fetch` / `WebSocket` / `EventSource` rather than inside the API client, because
 * the client is not the only thing that talks to the daemon — the sync engine streams events, the
 * collab client and both terminal panes open sockets. Patching the client would leave those
 * hanging and the preview would sit in a permanent reconnect loop, which is exactly the thing
 * that makes a mock useless for judging how the UI looks.
 *
 * Only loaded when the bundle is built with `MDT_MOCK=1`. A normal build does not contain any of
 * this.
 */

import { routeMockRequest } from './router.ts';

const MOCK_BANNER_ID = 'mdt-mock-banner';

function jsonResponse(status: number, body: unknown): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { 'content-type': 'application/json' },
  });
}

/**
 * A socket that connects and then says nothing.
 *
 * Terminals and the collab hub expect a socket to exist. Failing the connection outright would
 * put the UI into a retry loop and cover the screen in reconnect chrome; staying open and silent
 * renders the calm state, which is the one worth looking at.
 */
class SilentSocket extends EventTarget {
  static readonly CONNECTING = 0;
  static readonly OPEN = 1;
  static readonly CLOSING = 2;
  static readonly CLOSED = 3;

  readonly url: string;
  readyState = SilentSocket.CONNECTING;
  binaryType = 'blob';
  onopen: ((ev: Event) => void) | null = null;
  onmessage: ((ev: MessageEvent) => void) | null = null;
  onerror: ((ev: Event) => void) | null = null;
  onclose: ((ev: CloseEvent) => void) | null = null;

  constructor(url: string | URL) {
    super();
    this.url = String(url);
    setTimeout(() => {
      this.readyState = SilentSocket.OPEN;
      const ev = new Event('open');
      this.onopen?.(ev);
      this.dispatchEvent(ev);
    }, 0);
  }

  send(): void {
    // Swallowed: there is nothing on the other end, and throwing would surface as an error toast.
  }

  close(): void {
    this.readyState = SilentSocket.CLOSED;
    const ev = new CloseEvent('close', { wasClean: true, code: 1000 });
    this.onclose?.(ev);
    this.dispatchEvent(ev);
  }
}

function showMockBanner(): void {
  if (document.getElementById(MOCK_BANNER_ID)) return;
  const el = document.createElement('div');
  el.id = MOCK_BANNER_ID;
  el.textContent = 'MOCK PREVIEW — no daemon, data is fixed, nothing you do is saved';
  el.style.cssText = [
    'position:fixed',
    'left:0',
    'right:0',
    'bottom:0',
    'z-index:2147483647',
    'padding:4px 10px',
    'font:600 10.5px/1.4 ui-monospace,SFMono-Regular,Menlo,monospace',
    'letter-spacing:0.04em',
    'text-align:center',
    'color:#0b0d12',
    'background:#d8a657',
    'pointer-events:none',
  ].join(';');
  document.body.appendChild(el);
}

export function installMockBackend(): void {
  const realFetch = window.fetch.bind(window);

  window.fetch = async (input: RequestInfo | URL, init?: RequestInit): Promise<Response> => {
    const url = typeof input === 'string' ? input : input instanceof URL ? input.href : input.url;
    const method = init?.method ?? (input instanceof Request ? input.method : 'GET');

    // Anything that is not the daemon API — the app's own assets, fonts, source maps — still has
    // to load, or the page cannot render itself.
    if (!/\/(api|infra)\/v\d|\/healthz$|\/health$/.test(url)) {
      return realFetch(input as RequestInfo, init);
    }

    const { status, body } = routeMockRequest(method, url);
    if (status === 404) {
      // Loud on purpose: a missing fixture should be findable without reading the diff.
      console.warn('[mock] unmatched route', method, url);
    }
    return jsonResponse(status, body);
  };

  window.WebSocket = SilentSocket as unknown as typeof WebSocket;
  if ('EventSource' in window) {
    window.EventSource = SilentSocket as unknown as typeof EventSource;
  }

  if (document.readyState === 'loading') {
    document.addEventListener('DOMContentLoaded', showMockBanner, { once: true });
  } else {
    showMockBanner();
  }

  console.info('[mock] MetroDeck UI running against fixtures — no daemon connected');
}
