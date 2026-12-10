import { safeHttpUrl } from '../utils/urlSafety.ts';

export type HapticKind = 'click' | 'tick' | 'success' | 'approve' | 'deny' | 'warning' | 'heavy';
export type AndroidNotifChannel = 'approvals' | 'ups_alerts' | 'agents';

export interface AndroidDeviceInfo {
  manufacturer: string;
  model: string;
  sdkInt: number;
  release: string;
  isAndroid: boolean;
}

interface NativeAndroidBridge {
  isAndroidNative(): boolean;
  haptic(kind: string, token: string): void;
  consumePendingDeepLink(token: string): string;
  setStatusBarTheme(isDark: boolean, token: string): void;
  setStatusBarThemeColor?(isDark: boolean, bgHex: string, token: string): void;
  showNotification(title: string, body: string, channel: string, tag: string, token: string): void;
  openAuthBrowser(url: string, token: string): boolean;
  updateLiveStatus?(running: number, unread: number, goalText: string, active: boolean, token: string): void;
  getDeviceInfo(token: string): string;
}

function getBridgeToken(): string {
  if (typeof window === 'undefined') return '';
  const tok = (window as unknown as { __aeBridgeToken?: unknown }).__aeBridgeToken;
  return typeof tok === 'string' ? tok : '';
}

function getNativeBridge(): NativeAndroidBridge | null {
  if (typeof window === 'undefined') return null;
  const bridge = (window as unknown as { MetroDeckAndroid?: NativeAndroidBridge })
    .MetroDeckAndroid;
  return bridge && typeof bridge.isAndroidNative === 'function' ? bridge : null;
}

export function isAndroidNativeApp(): boolean {
  const bridge = getNativeBridge();
  if (bridge) {
    try {
      return Boolean(bridge.isAndroidNative());
    } catch {
      return true;
    }
  }
  // Belt-and-suspenders fallback inside the Tauri Android WebView so mobile login & shell
  // gates never degrade to desktop even if JS bridge injection is delayed.
  if (typeof window !== 'undefined' && typeof navigator !== 'undefined') {
    if (/Android/i.test(navigator.userAgent)) {
      const w = window as unknown as { __TAURI_INTERNALS__?: unknown; __TAURI__?: unknown };
      const isTauriOrigin = /^https?:\/\/tauri\.localhost$/i.test(window.location.origin);
      if (Boolean(w.__TAURI_INTERNALS__ || w.__TAURI__ || isTauriOrigin)) {
        return true;
      }
    }
  }
  return false;
}

export function isMobileViewportOrNative(): boolean {
  if (isAndroidNativeApp()) return true;
  if (typeof navigator !== 'undefined' && /Android|iPhone|iPad|Mobile/i.test(navigator.userAgent)) {
    return true;
  }
  if (typeof window !== 'undefined' && window.innerWidth <= 959) {
    return true;
  }
  return false;
}

export function triggerHaptic(kind: HapticKind = 'click'): void {
  const bridge = getNativeBridge();
  if (bridge) {
    try {
      bridge.haptic(kind, getBridgeToken());
      return;
    } catch {
      // fall through
    }
  }
  if (typeof navigator !== 'undefined' && typeof navigator.vibrate === 'function') {
    const pattern: Record<HapticKind, number | number[]> = {
      tick: 8,
      click: 14,
      success: [14, 36, 18],
      approve: [14, 36, 18],
      deny: 32,
      warning: [24, 40, 24],
      heavy: 40,
    };
    try {
      navigator.vibrate(pattern[kind] ?? 14);
    } catch {
      // ignore unsupported vibration
    }
  }
}

export function syncAndroidStatusBar(theme: 'dark' | 'light', bgHex?: string): void {
  const bridge = getNativeBridge();
  if (!bridge) return;
  const tok = getBridgeToken();
  try {
    if (bgHex && typeof bridge.setStatusBarThemeColor === 'function') {
      bridge.setStatusBarThemeColor(theme === 'dark', bgHex, tok);
    } else {
      bridge.setStatusBarTheme(theme === 'dark', tok);
    }
  } catch {
    // ignore
  }
}

export function sendMobileNotification(
  title: string,
  body: string,
  channel: AndroidNotifChannel = 'approvals',
  tag = ''
): void {
  const bridge = getNativeBridge();
  if (bridge) {
    try {
      bridge.showNotification(title, body, channel, tag, getBridgeToken());
      return;
    } catch {
      // fall through
    }
  }
  if (typeof Notification !== 'undefined' && Notification.permission === 'granted') {
    try {
      new Notification(title, { body, tag: tag || undefined });
    } catch {
      // ignore
    }
  }
}

export function openAuthBrowser(url: string): boolean {
  const safe = safeHttpUrl(url);
  if (!safe) return false;
  const bridge = getNativeBridge();
  if (bridge && typeof bridge.openAuthBrowser === 'function') {
    try {
      return Boolean(bridge.openAuthBrowser(safe, getBridgeToken()));
    } catch {
      // fall through
    }
  }
  if (typeof window !== 'undefined') {
    window.open(safe, '_blank', 'noopener,noreferrer');
    return true;
  }
  return false;
}

export function updateAndroidLiveStatus(payload: {
  running: number;
  unread: number;
  goalText: string;
  active: boolean;
}): void {
  const bridge = getNativeBridge();
  if (!bridge || typeof bridge.updateLiveStatus !== 'function') return;
  try {
    bridge.updateLiveStatus(
      Math.max(0, Math.floor(payload.running)),
      Math.max(0, Math.floor(payload.unread)),
      payload.goalText ?? '',
      Boolean(payload.active),
      getBridgeToken()
    );
  } catch {
    // ignore native bridge failures
  }
}

export function getAndroidDeviceInfo(): AndroidDeviceInfo | null {
  const bridge = getNativeBridge();
  if (!bridge) return null;
  try {
    const parsed = JSON.parse(bridge.getDeviceInfo(getBridgeToken())) as Partial<AndroidDeviceInfo>;
    return parsed && typeof parsed.isAndroid === 'boolean' ? (parsed as AndroidDeviceInfo) : null;
  } catch {
    return null;
  }
}

export function consumePendingDeepLink(): string | null {
  const bridge = getNativeBridge();
  if (!bridge) return null;
  try {
    const raw = bridge.consumePendingDeepLink(getBridgeToken());
    return raw && raw.trim().length > 0 ? raw.trim() : null;
  } catch {
    return null;
  }
}

export function subscribeDeepLinks(handler: (deepLink: string) => void): () => void {
  let lastLink = '';
  let lastHandledAt = 0;
  const deliver = (raw: string) => {
    const clean = raw.trim();
    if (!clean) return;
    const now = Date.now();
    if (clean === lastLink && now - lastHandledAt < 4000) return;
    lastLink = clean;
    lastHandledAt = now;
    handler(clean);
  };

  if (typeof window !== 'undefined') {
    (window as unknown as { __aeDeepLinkReady?: boolean }).__aeDeepLinkReady = true;
  }

  const existing = consumePendingDeepLink();
  if (existing) {
    deliver(existing);
  }
  if (typeof window === 'undefined') return () => {};
  const listener = (ev: Event) => {
    const detail = (ev as CustomEvent<string>).detail;
    // Clear any native-queued copy so reloads never replay this deep link
    consumePendingDeepLink();
    if (typeof detail === 'string' && detail.trim()) {
      deliver(detail);
    }
  };
  window.addEventListener('ae-deep-link', listener);
  return () => {
    window.removeEventListener('ae-deep-link', listener);
    (window as unknown as { __aeDeepLinkReady?: boolean }).__aeDeepLinkReady = false;
  };
}

export function registerAndroidBackHandler(handler: () => boolean): () => void {
  if (typeof window === 'undefined') return () => {};
  const w = window as unknown as { __aeHandleAndroidBack?: () => boolean };
  w.__aeHandleAndroidBack = handler;
  return () => {
    if (w.__aeHandleAndroidBack === handler) {
      delete w.__aeHandleAndroidBack;
    }
  };
}
