/**
 * Cross-platform user notification dispatcher for MetroDeck:
 * - Android Native (Tauri Mobile): `MetroDeckAndroid.showNotification` + haptic feedback
 * - Desktop Native (Tauri PC / Mac / Linux): native Rust `send_desktop_notification` command
 *   with automatic Web Notification API fallback
 * - Web Browser: Web Notification API (when permitted)
 * - Audible Chime: user-configurable Web Audio synthesizer (`playNotificationChime`)
 */

import {
  isAndroidNativeApp,
  sendMobileNotification,
  triggerHaptic,
  type AndroidNotifChannel,
} from '@/services/androidBridge';
import { isTauriRuntime } from '@/services/tauriBridge';
import {
  normalizeNotificationLevel,
  playNotificationChime,
  shouldDispatchOsNotification,
  type NotificationChimeId,
  type NotificationLevel,
} from '@/utils/notificationChime';

export interface NotificationDeliveryPreferences {
  notificationsEnabled: boolean;
  notifyWhenFocused: boolean;
  notificationChimeEnabled: boolean;
  notificationChimeSound: NotificationChimeId;
  notificationChimeVolume: number;
}

export interface UserNotificationInput {
  title: string;
  body: string;
  level?: NotificationLevel | string;
  tag?: string;
  playSound?: boolean;
  forceOs?: boolean;
  preferences: NotificationDeliveryPreferences;
}

export async function requestBrowserNotificationPermissionIfNeeded(): Promise<
  NotificationPermission | 'unsupported'
> {
  if (typeof Notification === 'undefined') return 'unsupported';
  if (Notification.permission === 'granted' || Notification.permission === 'denied') {
    return Notification.permission;
  }
  try {
    return await Notification.requestPermission();
  } catch {
    return Notification.permission;
  }
}

async function sendNativeDesktopNotification(
  title: string,
  body: string,
  urgent: boolean
): Promise<boolean> {
  if (!isTauriRuntime() || isAndroidNativeApp()) return false;
  try {
    const { invoke } = await import('@tauri-apps/api/core');
    const ok = await invoke<boolean>('send_desktop_notification', {
      title,
      body,
      urgent,
    });
    return Boolean(ok);
  } catch {
    return false;
  }
}

function sendWebNotification(title: string, body: string, tag?: string): boolean {
  if (typeof Notification === 'undefined' || Notification.permission !== 'granted') {
    return false;
  }
  try {
    new Notification(title, {
      body,
      tag: tag || undefined,
      silent: true,
    });
    return true;
  } catch {
    return false;
  }
}

export async function deliverUserNotification(
  input: UserNotificationInput
): Promise<{ osSent: boolean; soundPlayed: boolean }> {
  const title = (input.title || 'MetroDeck').trim();
  const body = (input.body || '').trim();
  const level = normalizeNotificationLevel(input.level);
  const isUrgent = level === 'attention' || level === 'warning' || level === 'error';
  const docHasFocus =
    typeof document !== 'undefined' &&
    document.visibilityState === 'visible' &&
    (typeof document.hasFocus === 'function' ? document.hasFocus() : true);

  let osSent = false;
  const shouldSendOs = shouldDispatchOsNotification({
    enabled: input.preferences.notificationsEnabled,
    notifyWhenFocused: input.preferences.notifyWhenFocused,
    documentHasFocus: docHasFocus,
    forceOs: input.forceOs,
  });

  if (shouldSendOs) {
    if (isAndroidNativeApp()) {
      const channel: AndroidNotifChannel = isUrgent ? 'approvals' : 'agents';
      sendMobileNotification(title, body, channel, input.tag || '');
      triggerHaptic(isUrgent ? 'warning' : 'success');
      osSent = true;
    } else if (isTauriRuntime()) {
      osSent = await sendNativeDesktopNotification(title, body, isUrgent);
      if (!osSent) {
        osSent = sendWebNotification(title, body, input.tag);
      }
    } else {
      if (input.forceOs && typeof Notification !== 'undefined' && Notification.permission === 'default') {
        await requestBrowserNotificationPermissionIfNeeded();
      }
      osSent = sendWebNotification(title, body, input.tag);
    }
  }

  let soundPlayed = false;
  if (
    input.preferences.notificationChimeEnabled &&
    input.playSound !== false &&
    input.preferences.notificationChimeSound !== 'none'
  ) {
    soundPlayed = await playNotificationChime(
      input.preferences.notificationChimeSound,
      input.preferences.notificationChimeVolume,
      level
    );
  }

  return { osSent, soundPlayed };
}
