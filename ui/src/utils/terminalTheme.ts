import type { ITheme } from '@xterm/xterm';
import type { ThemeMode, ThemePresetId } from '@/stores/settings';

export interface TerminalCssTokens {
  bg: string;
  fg: string;
  accent: string;
  accentSoft: string;
  muted: string;
  green: string;
  yellow: string;
  red: string;
  cyan: string;
  violet: string;
}

interface PresetFallbackPalette {
  dark: TerminalCssTokens;
  light: TerminalCssTokens;
}

const DEFAULT_DARK_TOKENS: TerminalCssTokens = {
  bg: '#050608',
  fg: '#ECEFF6',
  accent: '#8B7DFF',
  accentSoft: 'rgba(139, 125, 255, 0.28)',
  muted: '#7D8397',
  green: '#34D399',
  yellow: '#F5BF42',
  red: '#FA7082',
  cyan: '#58B4FF',
  violet: '#B39DFF',
};

const DEFAULT_LIGHT_TOKENS: TerminalCssTokens = {
  bg: '#F4F5F9',
  fg: '#161820',
  accent: '#5B4BEB',
  accentSoft: 'rgba(91, 75, 235, 0.20)',
  muted: '#5F6477',
  green: '#057A55',
  yellow: '#B45309',
  red: '#C81E1E',
  cyan: '#0055D4',
  violet: '#6D28D9',
};

const PRESET_FALLBACKS: Record<ThemePresetId, PresetFallbackPalette> = {
  'oled-ink': {
    dark: { ...DEFAULT_DARK_TOKENS, bg: '#000000' },
    light: { ...DEFAULT_LIGHT_TOKENS, bg: '#F4F5F9' },
  },
  'led-ink': {
    dark: { ...DEFAULT_DARK_TOKENS, bg: '#0D0F15', fg: '#F0F2F7' },
    light: { ...DEFAULT_LIGHT_TOKENS, bg: '#F4F5F9' },
  },
  'neutral-studio': {
    dark: {
      ...DEFAULT_DARK_TOKENS,
      bg: '#171717',
      fg: '#ECECEC',
      accent: '#EAEAEA',
      accentSoft: 'rgba(255, 255, 255, 0.20)',
      muted: '#8E8E8E',
      green: '#4ADE80',
      yellow: '#F0C451',
      red: '#F87171',
      cyan: '#7DD3FC',
      violet: '#C4B5FD',
    },
    light: {
      ...DEFAULT_LIGHT_TOKENS,
      bg: '#F7F7F5',
      fg: '#171717',
      accent: '#171717',
      accentSoft: 'rgba(0, 0, 0, 0.14)',
      muted: '#737373',
      cyan: '#0369A1',
    },
  },
  'obsidian-glass': {
    dark: {
      ...DEFAULT_DARK_TOKENS,
      bg: '#07090E',
      fg: '#F2F5FA',
      accent: '#2E8BFF',
      accentSoft: 'rgba(46, 139, 255, 0.28)',
    },
    light: {
      ...DEFAULT_LIGHT_TOKENS,
      bg: '#F7F9FC',
      fg: '#0F172A',
      accent: '#0066FF',
      accentSoft: 'rgba(0, 102, 255, 0.18)',
    },
  },
  'metro-signal': {
    dark: {
      ...DEFAULT_DARK_TOKENS,
      bg: '#08090B',
      fg: '#F0F2F4',
      accent: '#FF6B2B',
      accentSoft: 'rgba(255, 107, 43, 0.28)',
    },
    light: {
      ...DEFAULT_LIGHT_TOKENS,
      bg: '#F3F3EF',
      fg: '#16171A',
      accent: '#D9480F',
      accentSoft: 'rgba(217, 72, 15, 0.18)',
    },
  },
  'warm-carbon': {
    dark: {
      ...DEFAULT_DARK_TOKENS,
      bg: '#100F0D',
      fg: '#EDE7DC',
      accent: '#DF7B4B',
      accentSoft: 'rgba(223, 123, 75, 0.28)',
    },
    light: {
      ...DEFAULT_LIGHT_TOKENS,
      bg: '#F9F6F0',
      fg: '#241F1A',
      accent: '#C45D2F',
      accentSoft: 'rgba(196, 93, 47, 0.18)',
    },
  },
  'nordic-slate': {
    dark: {
      ...DEFAULT_DARK_TOKENS,
      bg: '#0A0F14',
      fg: '#E2ECF5',
      accent: '#14B8A6',
      accentSoft: 'rgba(20, 184, 166, 0.28)',
    },
    light: {
      ...DEFAULT_LIGHT_TOKENS,
      bg: '#F4F8FB',
      fg: '#0F1C2A',
      accent: '#0D9488',
      accentSoft: 'rgba(13, 148, 136, 0.18)',
    },
  },
  'tactical-phosphor': {
    dark: {
      ...DEFAULT_DARK_TOKENS,
      bg: '#050807',
      fg: '#DDF2E8',
      accent: '#22E58A',
      accentSoft: 'rgba(34, 229, 138, 0.28)',
    },
    light: {
      ...DEFAULT_LIGHT_TOKENS,
      bg: '#F3F8F5',
      fg: '#0B1F16',
      accent: '#059669',
      accentSoft: 'rgba(5, 150, 105, 0.18)',
    },
  },
};

function cleanToken(value: string | undefined, fallback: string): string {
  const trimmed = value?.trim();
  return trimmed ? trimmed : fallback;
}

/**
 * Converts a CSS `#RRGGBB` hex color into an `rgba(...)` tint suitable for xterm
 * selection backgrounds so selection remains crisp in both dark and light themes.
 */
function hexToSelectionRgba(color: string, alpha: number, fallback: string): string {
  const m = /^#([0-9a-f]{6})$/i.exec(color.trim());
  if (!m) return fallback;
  const n = Number.parseInt(m[1], 16);
  const r = (n >> 16) & 255;
  const g = (n >> 8) & 255;
  const b = n & 255;
  return `rgba(${r}, ${g}, ${b}, ${alpha})`;
}

/**
 * Pure helper that builds an xterm.js `ITheme` synchronized to the active MetroDeck
 * light/dark mode, preset palette, and optional live computed CSS token overrides.
 */
export function buildTerminalTheme(
  mode: ThemeMode,
  preset: ThemePresetId = 'oled-ink',
  overrides?: Partial<TerminalCssTokens>
): ITheme {
  const presetPalette = PRESET_FALLBACKS[preset] ?? PRESET_FALLBACKS['oled-ink'];
  const base = mode === 'light' ? presetPalette.light : presetPalette.dark;

  const bg = cleanToken(overrides?.bg, base.bg);
  const fg = cleanToken(overrides?.fg, base.fg);
  const accent = cleanToken(overrides?.accent, base.accent);
  const muted = cleanToken(overrides?.muted, base.muted);
  const green = cleanToken(overrides?.green, base.green);
  const yellow = cleanToken(overrides?.yellow, base.yellow);
  const red = cleanToken(overrides?.red, base.red);
  const cyan = cleanToken(overrides?.cyan, base.cyan);
  const violet = cleanToken(overrides?.violet, base.violet);

  const selectionBg = hexToSelectionRgba(
    accent,
    mode === 'light' ? 0.22 : 0.32,
    cleanToken(overrides?.accentSoft, base.accentSoft)
  );

  if (mode === 'light') {
    return {
      background: bg,
      foreground: fg,
      cursor: accent,
      cursorAccent: bg,
      selectionBackground: selectionBg,
      selectionForeground: fg,
      black: fg,
      red,
      green,
      yellow,
      blue: cyan,
      magenta: violet,
      cyan: '#0E7490',
      white: '#525866',
      brightBlack: muted,
      brightRed: '#B91C1C',
      brightGreen: '#047857',
      brightYellow: '#92400E',
      brightBlue: '#1D4ED8',
      brightMagenta: '#5B21B6',
      brightCyan: '#0369A1',
      brightWhite: fg,
    };
  }

  return {
    background: bg,
    foreground: fg,
    cursor: accent,
    cursorAccent: bg,
    selectionBackground: selectionBg,
    black: '#3A4152',
    red,
    green,
    yellow,
    blue: cyan,
    magenta: violet,
    cyan: '#4CC9F0',
    white: '#E6EAF2',
    brightBlack: muted,
    brightRed: '#FFA8B0',
    brightGreen: '#6EE7B7',
    brightYellow: '#FDE047',
    brightBlue: '#8CC4FF',
    brightMagenta: '#CFC3FF',
    brightCyan: '#8CE0FF',
    brightWhite: '#FFFFFF',
  };
}

/**
 * Reads live computed CSS tokens from `document.documentElement` (reflecting the active
 * `data-theme` and `data-theme-preset` selectors in `tokens.css`) and returns a matched
 * xterm `ITheme`. Safe to call in SSR/headless environments.
 */
export function resolveActiveTerminalTheme(
  mode: ThemeMode,
  preset: ThemePresetId = 'oled-ink'
): ITheme {
  if (typeof document === 'undefined' || typeof getComputedStyle !== 'function') {
    return buildTerminalTheme(mode, preset);
  }
  const style = getComputedStyle(document.documentElement);
  const read = (name: string) => style.getPropertyValue(name).trim() || undefined;
  return buildTerminalTheme(mode, preset, {
    bg: read('--ae-term-bg'),
    fg: read('--ae-term-fg'),
    accent: read('--ae-accent-primary'),
    accentSoft: read('--ae-accent-primary-soft'),
    muted: read('--ae-text-muted'),
    green: read('--ae-term-green'),
    yellow: read('--ae-term-yellow'),
    red: read('--ae-term-red'),
    cyan: read('--ae-term-cyan'),
    violet: read('--ae-violet-fg'),
  });
}

export function terminalContrastRatioForMode(mode: ThemeMode): number {
  return mode === 'light' ? 4.5 : 7;
}
