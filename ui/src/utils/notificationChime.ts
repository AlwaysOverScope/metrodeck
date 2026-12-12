/**
 * Configurable Web Audio chime synthesizer & notification preference helpers.
 * Zero external audio assets — crisp, lightweight harmonics that work across
 * Tauri Desktop (Windows/macOS/Linux), Android WebView, and Web browsers.
 */

export type NotificationChimeId = 'glass' | 'marimba' | 'ping' | 'radar' | 'none';
export type NotificationLevel = 'done' | 'attention' | 'info' | 'warning' | 'error';

export interface NotificationChimeOption {
  id: NotificationChimeId;
  name: string;
  tagline: string;
  badge?: string;
}

export const NOTIFICATION_CHIME_OPTIONS: ReadonlyArray<NotificationChimeOption> = [
  {
    id: 'glass',
    name: 'Obsidian Glass',
    tagline: 'Soft two-note harmonic chime',
    badge: 'Default',
  },
  {
    id: 'marimba',
    name: 'Warm Marimba',
    tagline: 'Gentle ascending wooden triad',
  },
  {
    id: 'ping',
    name: 'Subtle Ping',
    tagline: 'Single clean bell tone',
  },
  {
    id: 'radar',
    name: 'Attention Pulse',
    tagline: 'Crisp double-pulse alert',
  },
  {
    id: 'none',
    name: 'Silent',
    tagline: 'Visual notification only',
  },
];

export const DEFAULT_NOTIFICATION_CHIME: NotificationChimeId = 'glass';
export const DEFAULT_NOTIFICATION_VOLUME = 0.55;

export function isValidNotificationChime(value: unknown): value is NotificationChimeId {
  return (
    value === 'glass' ||
    value === 'marimba' ||
    value === 'ping' ||
    value === 'radar' ||
    value === 'none'
  );
}

export function resolveNotificationChime(value: unknown): NotificationChimeId {
  return isValidNotificationChime(value) ? value : DEFAULT_NOTIFICATION_CHIME;
}

export function clampNotificationVolume(value: unknown): number {
  const num = typeof value === 'number' ? value : Number(value);
  if (!Number.isFinite(num)) return DEFAULT_NOTIFICATION_VOLUME;
  return Math.round(Math.min(1, Math.max(0, num)) * 100) / 100;
}

export function normalizeNotificationLevel(raw: unknown): NotificationLevel {
  const s = typeof raw === 'string' ? raw.trim().toLowerCase() : '';
  if (s === 'done' || s === 'success' || s === 'complete' || s === 'completed') return 'done';
  if (s === 'attention' || s === 'action' || s === 'urgent') return 'attention';
  if (s === 'warning' || s === 'warn') return 'warning';
  if (s === 'error' || s === 'failed' || s === 'failure') return 'error';
  return 'info';
}

export function shouldDispatchOsNotification(opts: {
  enabled: boolean;
  notifyWhenFocused: boolean;
  documentHasFocus: boolean;
  forceOs?: boolean;
}): boolean {
  if (!opts.enabled) return false;
  if (opts.forceOs) return true;
  if (!opts.notifyWhenFocused && opts.documentHasFocus) return false;
  return true;
}

interface ChimeNote {
  freq: number;
  offsetSec: number;
  durationSec: number;
  type: OscillatorType;
  gainScale?: number;
}

export function buildChimePattern(
  chime: NotificationChimeId,
  level: NotificationLevel = 'info'
): ChimeNote[] {
  if (chime === 'none') return [];
  const isUrgent = level === 'attention' || level === 'warning' || level === 'error';

  switch (chime) {
    case 'glass':
      return isUrgent
        ? [
            { freq: 659.25, offsetSec: 0, durationSec: 0.22, type: 'sine', gainScale: 0.85 },
            { freq: 987.77, offsetSec: 0.09, durationSec: 0.26, type: 'sine', gainScale: 0.9 },
            { freq: 1318.5, offsetSec: 0.19, durationSec: 0.34, type: 'sine', gainScale: 0.7 },
          ]
        : [
            { freq: 783.99, offsetSec: 0, durationSec: 0.24, type: 'sine', gainScale: 0.85 },
            { freq: 1174.66, offsetSec: 0.1, durationSec: 0.34, type: 'sine', gainScale: 0.75 },
          ];
    case 'marimba':
      return isUrgent
        ? [
            { freq: 587.33, offsetSec: 0, durationSec: 0.16, type: 'triangle', gainScale: 0.95 },
            { freq: 783.99, offsetSec: 0.08, durationSec: 0.18, type: 'triangle', gainScale: 0.9 },
            { freq: 1046.5, offsetSec: 0.16, durationSec: 0.26, type: 'triangle', gainScale: 0.85 },
          ]
        : [
            { freq: 523.25, offsetSec: 0, durationSec: 0.16, type: 'triangle', gainScale: 0.9 },
            { freq: 659.25, offsetSec: 0.08, durationSec: 0.18, type: 'triangle', gainScale: 0.85 },
            { freq: 783.99, offsetSec: 0.16, durationSec: 0.26, type: 'triangle', gainScale: 0.8 },
          ];
    case 'ping':
      return isUrgent
        ? [
            { freq: 987.77, offsetSec: 0, durationSec: 0.28, type: 'sine', gainScale: 0.9 },
            { freq: 1975.53, offsetSec: 0, durationSec: 0.16, type: 'sine', gainScale: 0.22 },
          ]
        : [
            { freq: 880, offsetSec: 0, durationSec: 0.26, type: 'sine', gainScale: 0.85 },
            { freq: 1760, offsetSec: 0, durationSec: 0.15, type: 'sine', gainScale: 0.18 },
          ];
    case 'radar':
      return [
        { freq: 698.46, offsetSec: 0, durationSec: 0.14, type: 'sine', gainScale: 0.85 },
        { freq: 1046.5, offsetSec: 0.07, durationSec: 0.18, type: 'sine', gainScale: 0.85 },
        { freq: 698.46, offsetSec: 0.26, durationSec: 0.14, type: 'sine', gainScale: 0.72 },
        { freq: 1046.5, offsetSec: 0.33, durationSec: 0.24, type: 'sine', gainScale: 0.78 },
      ];
    default:
      return [];
  }
}

let sharedAudioCtx: AudioContext | null = null;

function getAudioContext(): AudioContext | null {
  if (typeof window === 'undefined') return null;
  if (sharedAudioCtx && sharedAudioCtx.state !== 'closed') {
    return sharedAudioCtx;
  }
  const Ctor =
    window.AudioContext ||
    (window as unknown as { webkitAudioContext?: typeof AudioContext }).webkitAudioContext;
  if (typeof Ctor !== 'function') return null;
  try {
    sharedAudioCtx = new Ctor();
    return sharedAudioCtx;
  } catch {
    return null;
  }
}

export async function playNotificationChime(
  chime: NotificationChimeId,
  volume: number = DEFAULT_NOTIFICATION_VOLUME,
  level: NotificationLevel = 'info'
): Promise<boolean> {
  const safeVol = clampNotificationVolume(volume);
  if (chime === 'none' || safeVol <= 0.001) return false;

  const notes = buildChimePattern(chime, level);
  if (notes.length === 0) return false;

  const ctx = getAudioContext();
  if (!ctx) return false;

  try {
    if (ctx.state === 'suspended') {
      await ctx.resume();
    }
    const baseTime = ctx.currentTime + 0.01;
    // Keep peak gain gentle (max 0.24 at 100% slider) so chimes feel refined, never piercing.
    const masterGain = safeVol * 0.24;

    for (const note of notes) {
      const osc = ctx.createOscillator();
      const gain = ctx.createGain();
      osc.type = note.type;
      osc.frequency.setValueAtTime(note.freq, baseTime + note.offsetSec);

      const peak = Math.max(0.0005, masterGain * (note.gainScale ?? 1));
      const start = baseTime + note.offsetSec;
      const end = start + note.durationSec;

      gain.gain.setValueAtTime(0.0001, start);
      gain.gain.linearRampToValueAtTime(peak, start + 0.012);
      gain.gain.exponentialRampToValueAtTime(0.0001, end);

      osc.connect(gain);
      gain.connect(ctx.destination);
      osc.start(start);
      osc.stop(end + 0.02);
    }
    return true;
  } catch {
    return false;
  }
}
