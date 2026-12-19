/**
 * Shared, zero-dependency color themes & presets for MetroDeck PDF and PNG exports
 * (both Spatial Canvas diagram boards and Markdown notes).
 *
 * Pure module with zero browser globals so it can be imported directly by Node unit tests,
 * Pinia settings store, PDF/PNG exporters, and live preview components.
 */

export type ExportThemeMode = 'light' | 'dark' | 'match-app';
export type ResolvedExportThemeMode = 'light' | 'dark';
export type ExportThemePresetId =
  | 'porcelain'
  | 'editorial'
  | 'blueprint'
  | 'nordic'
  | 'monochrome';

export type ExportAccentKey = 'amber' | 'sky' | 'emerald' | 'rose' | 'violet' | 'slate';

export interface ExportRgb {
  r: number;
  g: number;
  b: number;
}

export interface ExportColorEntry {
  stickyBg: ExportRgb;
  stickyBorder: ExportRgb;
  stickyText: ExportRgb;
  shapeBg: ExportRgb;
  shapeBorder: ExportRgb;
  shapeText: ExportRgb;
  sectionBg: ExportRgb;
  sectionBorder: ExportRgb;
  sectionText: ExportRgb;
  stroke: ExportRgb;
}

export interface DiagramExportPalette {
  pageBg: ExportRgb;
  pageBgHex: string;
  headerBg: ExportRgb;
  headerBorder: ExportRgb;
  textPrimary: ExportRgb;
  textMuted: ExportRgb;
  shadow: ExportRgb;
  pillBg: ExportRgb;
  pillBorder: ExportRgb;
  mermaidBg: ExportRgb;
  mermaidBgHex: string;
  mermaidBorder: ExportRgb;
  colors: Record<ExportAccentKey, ExportColorEntry>;
}

export interface MarkdownExportPalette {
  pageBg: ExportRgb;
  pageBgHex: string;
  textPrimary: ExportRgb;
  textBody: ExportRgb;
  textMuted: ExportRgb;
  textSubtle: ExportRgb;
  accent: ExportRgb;
  link: ExportRgb;
  border: ExportRgb;
  borderLight: ExportRgb;
  codeBg: ExportRgb;
  codePillBg: ExportRgb;
  codeText: ExportRgb;
  quoteBg: ExportRgb;
  quoteBar: ExportRgb;
  tableHeaderBg: ExportRgb;
  tableZebraBg: ExportRgb;
  checkFill: ExportRgb;
  checkStroke: ExportRgb;
  checkMark: ExportRgb;
  cardBg: ExportRgb;
  /** CSS hex strings mirrored for live UI preview rendering */
  hex: {
    pageBg: string;
    textPrimary: string;
    textBody: string;
    textMuted: string;
    textSubtle: string;
    accent: string;
    link: string;
    border: string;
    borderLight: string;
    codeBg: string;
    codePillBg: string;
    codeText: string;
    quoteBg: string;
    quoteBar: string;
    tableHeaderBg: string;
    tableZebraBg: string;
    checkFill: string;
    checkStroke: string;
    checkMark: string;
    cardBg: string;
  };
}

export interface ExportThemePresetMeta {
  id: ExportThemePresetId;
  name: string;
  tagline: string;
  badge?: string;
  lightSwatches: [string, string, string, string];
  darkSwatches: [string, string, string, string];
}

export const DEFAULT_EXPORT_THEME_MODE: ExportThemeMode = 'light';
export const DEFAULT_EXPORT_THEME_PRESET: ExportThemePresetId = 'porcelain';

export const EXPORT_THEME_PRESET_OPTIONS: ExportThemePresetMeta[] = [
  {
    id: 'porcelain',
    name: 'Crisp Studio',
    tagline: 'Print-ready pure white or obsidian canvas with vivid saturated accents',
    badge: 'Default',
    lightSwatches: ['#FFFFFF', '#090D16', '#0369A1', '#B45309'],
    darkSwatches: ['#0F121B', '#F3F4FA', '#38BDF8', '#F59E0B'],
  },
  {
    id: 'editorial',
    name: 'Warm Editorial',
    tagline: 'Warm ivory paper or espresso carbon with rich terracotta and forest inks',
    lightSwatches: ['#FBF8F1', '#1F1812', '#B45309', '#166534'],
    darkSwatches: ['#171412', '#F7F1E8', '#EA8C55', '#4ADE80'],
  },
  {
    id: 'blueprint',
    name: 'Technical Blueprint',
    tagline: 'Drafting-sheet cobalt and deep navy slate tuned for architecture specs',
    lightSwatches: ['#F2F6FC', '#0A192F', '#1D4ED8', '#0F766E'],
    darkSwatches: ['#0B1628', '#E6F1FF', '#60A5FA', '#2DD4BF'],
  },
  {
    id: 'nordic',
    name: 'Nordic Frost',
    tagline: 'Glacial paper or polar night with crisp fjord teal and muted berry tones',
    lightSwatches: ['#F5F7FA', '#182230', '#0E7490', '#5B21B6'],
    darkSwatches: ['#161B26', '#ECEFF4', '#56B6C2', '#A78BFA'],
  },
  {
    id: 'monochrome',
    name: 'High-Contrast Ink',
    tagline: 'Stark monochrome grayscale optimized for laser printing and executive decks',
    lightSwatches: ['#FFFFFF', '#09090B', '#27272A', '#71717A'],
    darkSwatches: ['#08090C', '#FAFAFA', '#A1A1AA', '#52525B'],
  },
];

const VALID_EXPORT_MODES = new Set<ExportThemeMode>(['light', 'dark', 'match-app']);
const VALID_EXPORT_PRESETS = new Set<ExportThemePresetId>(
  EXPORT_THEME_PRESET_OPTIONS.map((p) => p.id)
);

export function normalizeExportThemeMode(raw: unknown): ExportThemeMode {
  if (typeof raw === 'string' && VALID_EXPORT_MODES.has(raw as ExportThemeMode)) {
    return raw as ExportThemeMode;
  }
  return DEFAULT_EXPORT_THEME_MODE;
}

export function normalizeExportThemePreset(raw: unknown): ExportThemePresetId {
  if (typeof raw === 'string' && VALID_EXPORT_PRESETS.has(raw as ExportThemePresetId)) {
    return raw as ExportThemePresetId;
  }
  return DEFAULT_EXPORT_THEME_PRESET;
}

export function resolveExportThemeMode(
  mode: ExportThemeMode | undefined,
  appTheme: 'light' | 'dark' = 'dark'
): ResolvedExportThemeMode {
  const safe = normalizeExportThemeMode(mode);
  if (safe === 'match-app') return appTheme;
  return safe;
}

export function hexToExportRgb(hex: string): ExportRgb {
  const clean = (hex || '').replace('#', '').trim();
  const num = Number.parseInt(clean, 16);
  if (!Number.isFinite(num)) return { r: 0.2, g: 0.2, b: 0.25 };
  return {
    r: ((num >> 16) & 255) / 255,
    g: ((num >> 8) & 255) / 255,
    b: (num & 255) / 255,
  };
}

function blendRgb(fg: ExportRgb, bg: ExportRgb, alpha: number): ExportRgb {
  const a = Math.max(0, Math.min(1, alpha));
  return {
    r: fg.r * a + bg.r * (1 - a),
    g: fg.g * a + bg.g * (1 - a),
    b: fg.b * a + bg.b * (1 - a),
  };
}

interface PresetRawAccent {
  stickyBg: string;
  stickyBorder: string;
  stickyText: string;
  accentLight: string;
  accentDark: string;
  lightText: string;
}

interface PresetSpec {
  light: {
    pageBg: string;
    headerBg: string;
    headerBorder: string;
    textPrimary: string;
    textBody: string;
    textMuted: string;
    textSubtle: string;
    shadow: string;
    pillBg: string;
    pillBorder: string;
    mermaidBg: string;
    mermaidBorder: string;
    accent: string;
    link: string;
    border: string;
    borderLight: string;
    codeBg: string;
    codePillBg: string;
    codeText: string;
    quoteBg: string;
    quoteBar: string;
    tableHeaderBg: string;
    tableZebraBg: string;
    checkFill: string;
    checkStroke: string;
    checkMark: string;
    cardBg: string;
  };
  dark: {
    pageBg: string;
    headerBg: string;
    headerBorder: string;
    textPrimary: string;
    textBody: string;
    textMuted: string;
    textSubtle: string;
    shadow: string;
    pillBg: string;
    pillBorder: string;
    mermaidBg: string;
    mermaidBorder: string;
    accent: string;
    link: string;
    border: string;
    borderLight: string;
    codeBg: string;
    codePillBg: string;
    codeText: string;
    quoteBg: string;
    quoteBar: string;
    tableHeaderBg: string;
    tableZebraBg: string;
    checkFill: string;
    checkStroke: string;
    checkMark: string;
    cardBg: string;
  };
  accents: Record<ExportAccentKey, PresetRawAccent>;
}

const PRESET_SPECS: Record<ExportThemePresetId, PresetSpec> = {
  porcelain: {
    light: {
      pageBg: '#FFFFFF',
      headerBg: '#E8EEF5',
      headerBorder: '#94A3B8',
      textPrimary: '#090D16',
      textBody: '#111827',
      textMuted: '#334155',
      textSubtle: '#475569',
      shadow: '#CBD5E1',
      pillBg: '#FFFFFF',
      pillBorder: '#64748B',
      mermaidBg: '#F1F5F9',
      mermaidBorder: '#64748B',
      accent: '#3730A3',
      link: '#1D4ED8',
      border: '#64748B',
      borderLight: '#94A3B8',
      codeBg: '#EBF0F6',
      codePillBg: '#DCE4EE',
      codeText: '#090D16',
      quoteBg: '#E8EEFF',
      quoteBar: '#4338CA',
      tableHeaderBg: '#D8E2EF',
      tableZebraBg: '#EFF4F9',
      checkFill: '#047857',
      checkStroke: '#475569',
      checkMark: '#FFFFFF',
      cardBg: '#FFFFFF',
    },
    dark: {
      pageBg: '#0F121B',
      headerBg: '#171C2B',
      headerBorder: '#334155',
      textPrimary: '#F8FAFC',
      textBody: '#E2E8F0',
      textMuted: '#94A3B8',
      textSubtle: '#94A3B8',
      shadow: '#05070C',
      pillBg: '#1B2234',
      pillBorder: '#475569',
      mermaidBg: '#141927',
      mermaidBorder: '#475569',
      accent: '#818CF8',
      link: '#60A5FA',
      border: '#475569',
      borderLight: '#334155',
      codeBg: '#171D2C',
      codePillBg: '#232C42',
      codeText: '#F1F5F9',
      quoteBg: '#1B2038',
      quoteBar: '#818CF8',
      tableHeaderBg: '#1F293D',
      tableZebraBg: '#151B2A',
      checkFill: '#10B981',
      checkStroke: '#64748B',
      checkMark: '#052E16',
      cardBg: '#141927',
    },
    accents: {
      amber: {
        stickyBg: '#FDE047',
        stickyBorder: '#B45309',
        stickyText: '#422006',
        accentLight: '#B45309',
        accentDark: '#F59E0B',
        lightText: '#451A03',
      },
      sky: {
        stickyBg: '#7DD3FC',
        stickyBorder: '#0369A1',
        stickyText: '#082F49',
        accentLight: '#0369A1',
        accentDark: '#38BDF8',
        lightText: '#082F49',
      },
      emerald: {
        stickyBg: '#6EE7B7',
        stickyBorder: '#047857',
        stickyText: '#022C22',
        accentLight: '#047857',
        accentDark: '#34D399',
        lightText: '#022C22',
      },
      rose: {
        stickyBg: '#FDA4AF',
        stickyBorder: '#BE123C',
        stickyText: '#4C0519',
        accentLight: '#BE123C',
        accentDark: '#FB7185',
        lightText: '#4C0519',
      },
      violet: {
        stickyBg: '#C4B5FD',
        stickyBorder: '#6D28D9',
        stickyText: '#2E1065',
        accentLight: '#6D28D9',
        accentDark: '#A78BFA',
        lightText: '#2E1065',
      },
      slate: {
        stickyBg: '#CBD5E1',
        stickyBorder: '#334155',
        stickyText: '#0F172A',
        accentLight: '#334155',
        accentDark: '#94A3B8',
        lightText: '#0F172A',
      },
    },
  },
  editorial: {
    light: {
      pageBg: '#FBF8F1',
      headerBg: '#EFE7D6',
      headerBorder: '#B8AA92',
      textPrimary: '#1F1812',
      textBody: '#2B221A',
      textMuted: '#574B3E',
      textSubtle: '#6E6050',
      shadow: '#D9CEB8',
      pillBg: '#FFFDF8',
      pillBorder: '#8A7B66',
      mermaidBg: '#F4EFE3',
      mermaidBorder: '#8A7B66',
      accent: '#9A3412',
      link: '#1E40AF',
      border: '#8A7B66',
      borderLight: '#C5B8A0',
      codeBg: '#F0E9DA',
      codePillBg: '#E6DCC8',
      codeText: '#1F1812',
      quoteBg: '#F4E9D8',
      quoteBar: '#B45309',
      tableHeaderBg: '#E6DCC8',
      tableZebraBg: '#F4EFE4',
      checkFill: '#166534',
      checkStroke: '#6E6050',
      checkMark: '#FFFFFF',
      cardBg: '#FFFDF8',
    },
    dark: {
      pageBg: '#171412',
      headerBg: '#231E1A',
      headerBorder: '#4A3F36',
      textPrimary: '#F7F1E8',
      textBody: '#E7DDD0',
      textMuted: '#B8A894',
      textSubtle: '#A89885',
      shadow: '#090807',
      pillBg: '#25201B',
      pillBorder: '#5C4F43',
      mermaidBg: '#1E1A16',
      mermaidBorder: '#5C4F43',
      accent: '#F59E0B',
      link: '#93C5FD',
      border: '#5C4F43',
      borderLight: '#3E352D',
      codeBg: '#221D19',
      codePillBg: '#302923',
      codeText: '#F7F1E8',
      quoteBg: '#292118',
      quoteBar: '#EA8C55',
      tableHeaderBg: '#2E2620',
      tableZebraBg: '#1F1A16',
      checkFill: '#4ADE80',
      checkStroke: '#8A7B66',
      checkMark: '#052E16',
      cardBg: '#1E1A16',
    },
    accents: {
      amber: {
        stickyBg: '#FCD34D',
        stickyBorder: '#9A3412',
        stickyText: '#431407',
        accentLight: '#9A3412',
        accentDark: '#F59E0B',
        lightText: '#431407',
      },
      sky: {
        stickyBg: '#93C5FD',
        stickyBorder: '#1D4ED8',
        stickyText: '#172554',
        accentLight: '#1D4ED8',
        accentDark: '#60A5FA',
        lightText: '#172554',
      },
      emerald: {
        stickyBg: '#86EFAC',
        stickyBorder: '#166534',
        stickyText: '#052E16',
        accentLight: '#166534',
        accentDark: '#4ADE80',
        lightText: '#052E16',
      },
      rose: {
        stickyBg: '#FCA5A5',
        stickyBorder: '#9F1239',
        stickyText: '#4C0519',
        accentLight: '#9F1239',
        accentDark: '#FB7185',
        lightText: '#4C0519',
      },
      violet: {
        stickyBg: '#D8B4FE',
        stickyBorder: '#6B21A8',
        stickyText: '#3B0764',
        accentLight: '#6B21A8',
        accentDark: '#C084FC',
        lightText: '#3B0764',
      },
      slate: {
        stickyBg: '#D6CCC2',
        stickyBorder: '#574B3E',
        stickyText: '#1F1812',
        accentLight: '#574B3E',
        accentDark: '#B8A894',
        lightText: '#1F1812',
      },
    },
  },
  blueprint: {
    light: {
      pageBg: '#F2F6FC',
      headerBg: '#DCE7F8',
      headerBorder: '#6482B5',
      textPrimary: '#0A192F',
      textBody: '#10243E',
      textMuted: '#2E4A70',
      textSubtle: '#405D85',
      shadow: '#B9CCE8',
      pillBg: '#FFFFFF',
      pillBorder: '#47689A',
      mermaidBg: '#E6EFFB',
      mermaidBorder: '#47689A',
      accent: '#1D4ED8',
      link: '#0369A1',
      border: '#47689A',
      borderLight: '#8BA4CC',
      codeBg: '#E2ECFA',
      codePillBg: '#D2E1F7',
      codeText: '#0A192F',
      quoteBg: '#DDEAFD',
      quoteBar: '#1D4ED8',
      tableHeaderBg: '#CBDDF7',
      tableZebraBg: '#E8F0FB',
      checkFill: '#0F766E',
      checkStroke: '#47689A',
      checkMark: '#FFFFFF',
      cardBg: '#FFFFFF',
    },
    dark: {
      pageBg: '#0B1628',
      headerBg: '#12223D',
      headerBorder: '#2D4B7A',
      textPrimary: '#E6F1FF',
      textBody: '#CCDDF5',
      textMuted: '#88A6D0',
      textSubtle: '#7A99C4',
      shadow: '#040A14',
      pillBg: '#142644',
      pillBorder: '#3B5E94',
      mermaidBg: '#101F38',
      mermaidBorder: '#3B5E94',
      accent: '#60A5FA',
      link: '#38BDF8',
      border: '#3B5E94',
      borderLight: '#243C63',
      codeBg: '#11213B',
      codePillBg: '#1B3257',
      codeText: '#E6F1FF',
      quoteBg: '#14294A',
      quoteBar: '#38BDF8',
      tableHeaderBg: '#193055',
      tableZebraBg: '#0F1D35',
      checkFill: '#2DD4BF',
      checkStroke: '#5B7DB3',
      checkMark: '#042F2E',
      cardBg: '#101F38',
    },
    accents: {
      amber: {
        stickyBg: '#FDE047',
        stickyBorder: '#B45309',
        stickyText: '#451A03',
        accentLight: '#B45309',
        accentDark: '#FBBF24',
        lightText: '#451A03',
      },
      sky: {
        stickyBg: '#7DD3FC',
        stickyBorder: '#1D4ED8',
        stickyText: '#0A192F',
        accentLight: '#1D4ED8',
        accentDark: '#60A5FA',
        lightText: '#0A192F',
      },
      emerald: {
        stickyBg: '#5EEAD4',
        stickyBorder: '#0F766E',
        stickyText: '#042F2E',
        accentLight: '#0F766E',
        accentDark: '#2DD4BF',
        lightText: '#042F2E',
      },
      rose: {
        stickyBg: '#FDA4AF',
        stickyBorder: '#BE123C',
        stickyText: '#4C0519',
        accentLight: '#BE123C',
        accentDark: '#FB7185',
        lightText: '#4C0519',
      },
      violet: {
        stickyBg: '#C4B5FD',
        stickyBorder: '#4338CA',
        stickyText: '#1E1B4B',
        accentLight: '#4338CA',
        accentDark: '#818CF8',
        lightText: '#1E1B4B',
      },
      slate: {
        stickyBg: '#BFDBFE',
        stickyBorder: '#1E3A5F',
        stickyText: '#0A192F',
        accentLight: '#1E3A5F',
        accentDark: '#93C5FD',
        lightText: '#0A192F',
      },
    },
  },
  nordic: {
    light: {
      pageBg: '#F5F7FA',
      headerBg: '#E2E8F0',
      headerBorder: '#7B8CA3',
      textPrimary: '#182230',
      textBody: '#223042',
      textMuted: '#43556B',
      textSubtle: '#52657D',
      shadow: '#C8D3E0',
      pillBg: '#FFFFFF',
      pillBorder: '#5C6F87',
      mermaidBg: '#EAF0F6',
      mermaidBorder: '#5C6F87',
      accent: '#0E7490',
      link: '#1D4ED8',
      border: '#5C6F87',
      borderLight: '#94A6BC',
      codeBg: '#E6ECF3',
      codePillBg: '#D8E2EC',
      codeText: '#182230',
      quoteBg: '#E2F1F5',
      quoteBar: '#0E7490',
      tableHeaderBg: '#D4DFEB',
      tableZebraBg: '#EDF2F7',
      checkFill: '#0F766E',
      checkStroke: '#52657D',
      checkMark: '#FFFFFF',
      cardBg: '#FFFFFF',
    },
    dark: {
      pageBg: '#161B26',
      headerBg: '#202736',
      headerBorder: '#43506B',
      textPrimary: '#ECEFF4',
      textBody: '#D8DEE9',
      textMuted: '#9AA9C2',
      textSubtle: '#8D9DB8',
      shadow: '#0A0D14',
      pillBg: '#232B3B',
      pillBorder: '#4C5B78',
      mermaidBg: '#1C2230',
      mermaidBorder: '#4C5B78',
      accent: '#56B6C2',
      link: '#88C0D0',
      border: '#4C5B78',
      borderLight: '#343F54',
      codeBg: '#1E2534',
      codePillBg: '#2B3447',
      codeText: '#ECEFF4',
      quoteBg: '#1E2C38',
      quoteBar: '#56B6C2',
      tableHeaderBg: '#273042',
      tableZebraBg: '#1B212E',
      checkFill: '#8FBCBB',
      checkStroke: '#6B7C99',
      checkMark: '#0F172A',
      cardBg: '#1C2230',
    },
    accents: {
      amber: {
        stickyBg: '#FDE68A',
        stickyBorder: '#B45309',
        stickyText: '#451A03',
        accentLight: '#B45309',
        accentDark: '#EBCB8B',
        lightText: '#451A03',
      },
      sky: {
        stickyBg: '#A5F3FC',
        stickyBorder: '#0E7490',
        stickyText: '#083344',
        accentLight: '#0E7490',
        accentDark: '#88C0D0',
        lightText: '#083344',
      },
      emerald: {
        stickyBg: '#99F6E4',
        stickyBorder: '#0F766E',
        stickyText: '#042F2E',
        accentLight: '#0F766E',
        accentDark: '#A3BE8C',
        lightText: '#042F2E',
      },
      rose: {
        stickyBg: '#FBCFE8',
        stickyBorder: '#9D174D',
        stickyText: '#500724',
        accentLight: '#9D174D',
        accentDark: '#BF616A',
        lightText: '#500724',
      },
      violet: {
        stickyBg: '#DDD6FE',
        stickyBorder: '#5B21B6',
        stickyText: '#2E1065',
        accentLight: '#5B21B6',
        accentDark: '#B48EAD',
        lightText: '#2E1065',
      },
      slate: {
        stickyBg: '#CBD5E1',
        stickyBorder: '#3B4A5E',
        stickyText: '#182230',
        accentLight: '#3B4A5E',
        accentDark: '#9AA9C2',
        lightText: '#182230',
      },
    },
  },
  monochrome: {
    light: {
      pageBg: '#FFFFFF',
      headerBg: '#ECECEF',
      headerBorder: '#52525B',
      textPrimary: '#09090B',
      textBody: '#18181B',
      textMuted: '#3F3F46',
      textSubtle: '#52525B',
      shadow: '#D4D4D8',
      pillBg: '#FFFFFF',
      pillBorder: '#3F3F46',
      mermaidBg: '#F4F4F5',
      mermaidBorder: '#52525B',
      accent: '#18181B',
      link: '#18181B',
      border: '#3F3F46',
      borderLight: '#A1A1AA',
      codeBg: '#F1F1F3',
      codePillBg: '#E4E4E7',
      codeText: '#09090B',
      quoteBg: '#F4F4F5',
      quoteBar: '#18181B',
      tableHeaderBg: '#E4E4E7',
      tableZebraBg: '#F4F4F5',
      checkFill: '#18181B',
      checkStroke: '#52525B',
      checkMark: '#FFFFFF',
      cardBg: '#FFFFFF',
    },
    dark: {
      pageBg: '#08090C',
      headerBg: '#14151A',
      headerBorder: '#52525B',
      textPrimary: '#FAFAFA',
      textBody: '#E4E4E7',
      textMuted: '#A1A1AA',
      textSubtle: '#A1A1AA',
      shadow: '#000000',
      pillBg: '#18181B',
      pillBorder: '#52525B',
      mermaidBg: '#111216',
      mermaidBorder: '#52525B',
      accent: '#F4F4F5',
      link: '#E4E4E7',
      border: '#52525B',
      borderLight: '#3F3F46',
      codeBg: '#14151A',
      codePillBg: '#27272A',
      codeText: '#FAFAFA',
      quoteBg: '#18181B',
      quoteBar: '#E4E4E7',
      tableHeaderBg: '#27272A',
      tableZebraBg: '#14151A',
      checkFill: '#E4E4E7',
      checkStroke: '#71717A',
      checkMark: '#09090B',
      cardBg: '#111216',
    },
    accents: {
      amber: {
        stickyBg: '#E4E4E7',
        stickyBorder: '#27272A',
        stickyText: '#09090B',
        accentLight: '#27272A',
        accentDark: '#E4E4E7',
        lightText: '#09090B',
      },
      sky: {
        stickyBg: '#D4D4D8',
        stickyBorder: '#18181B',
        stickyText: '#09090B',
        accentLight: '#18181B',
        accentDark: '#D4D4D8',
        lightText: '#09090B',
      },
      emerald: {
        stickyBg: '#E4E4E7',
        stickyBorder: '#3F3F46',
        stickyText: '#09090B',
        accentLight: '#3F3F46',
        accentDark: '#A1A1AA',
        lightText: '#09090B',
      },
      rose: {
        stickyBg: '#D4D4D8',
        stickyBorder: '#27272A',
        stickyText: '#09090B',
        accentLight: '#27272A',
        accentDark: '#D4D4D8',
        lightText: '#09090B',
      },
      violet: {
        stickyBg: '#E4E4E7',
        stickyBorder: '#3F3F46',
        stickyText: '#09090B',
        accentLight: '#3F3F46',
        accentDark: '#C4C4CC',
        lightText: '#09090B',
      },
      slate: {
        stickyBg: '#D4D4D8',
        stickyBorder: '#18181B',
        stickyText: '#09090B',
        accentLight: '#18181B',
        accentDark: '#A1A1AA',
        lightText: '#09090B',
      },
    },
  },
};

export function resolveDiagramExportPalette(
  theme: ResolvedExportThemeMode = 'light',
  presetId: ExportThemePresetId = DEFAULT_EXPORT_THEME_PRESET
): DiagramExportPalette {
  const isDark = theme === 'dark';
  const preset = PRESET_SPECS[normalizeExportThemePreset(presetId)];
  const surface = isDark ? preset.dark : preset.light;
  const pageBg = hexToExportRgb(surface.pageBg);
  const textPrimary = hexToExportRgb(surface.textPrimary);

  const colors = {} as Record<ExportAccentKey, ExportColorEntry>;
  for (const key of Object.keys(preset.accents) as ExportAccentKey[]) {
    const a = preset.accents[key];
    const accentRgb = hexToExportRgb(isDark ? a.accentDark : a.accentLight);
    colors[key] = {
      stickyBg: hexToExportRgb(a.stickyBg),
      stickyBorder: hexToExportRgb(a.stickyBorder),
      stickyText: hexToExportRgb(a.stickyText),
      shapeBg: blendRgb(accentRgb, pageBg, isDark ? 0.24 : 0.28),
      shapeBorder: accentRgb,
      shapeText: isDark ? textPrimary : hexToExportRgb(a.lightText),
      sectionBg: blendRgb(accentRgb, pageBg, isDark ? 0.12 : 0.14),
      sectionBorder: blendRgb(accentRgb, pageBg, isDark ? 0.65 : 0.85),
      sectionText: isDark ? textPrimary : hexToExportRgb(a.lightText),
      stroke: accentRgb,
    };
  }

  return {
    pageBg,
    pageBgHex: surface.pageBg,
    headerBg: hexToExportRgb(surface.headerBg),
    headerBorder: hexToExportRgb(surface.headerBorder),
    textPrimary,
    textMuted: hexToExportRgb(surface.textMuted),
    shadow: hexToExportRgb(surface.shadow),
    pillBg: hexToExportRgb(surface.pillBg),
    pillBorder: hexToExportRgb(surface.pillBorder),
    mermaidBg: hexToExportRgb(surface.mermaidBg),
    mermaidBgHex: surface.mermaidBg,
    mermaidBorder: hexToExportRgb(surface.mermaidBorder),
    colors,
  };
}

export function resolveMarkdownExportPalette(
  theme: ResolvedExportThemeMode = 'light',
  presetId: ExportThemePresetId = DEFAULT_EXPORT_THEME_PRESET
): MarkdownExportPalette {
  const isDark = theme === 'dark';
  const preset = PRESET_SPECS[normalizeExportThemePreset(presetId)];
  const s = isDark ? preset.dark : preset.light;
  return {
    pageBg: hexToExportRgb(s.pageBg),
    pageBgHex: s.pageBg,
    textPrimary: hexToExportRgb(s.textPrimary),
    textBody: hexToExportRgb(s.textBody),
    textMuted: hexToExportRgb(s.textMuted),
    textSubtle: hexToExportRgb(s.textSubtle),
    accent: hexToExportRgb(s.accent),
    link: hexToExportRgb(s.link),
    border: hexToExportRgb(s.border),
    borderLight: hexToExportRgb(s.borderLight),
    codeBg: hexToExportRgb(s.codeBg),
    codePillBg: hexToExportRgb(s.codePillBg),
    codeText: hexToExportRgb(s.codeText),
    quoteBg: hexToExportRgb(s.quoteBg),
    quoteBar: hexToExportRgb(s.quoteBar),
    tableHeaderBg: hexToExportRgb(s.tableHeaderBg),
    tableZebraBg: hexToExportRgb(s.tableZebraBg),
    checkFill: hexToExportRgb(s.checkFill),
    checkStroke: hexToExportRgb(s.checkStroke),
    checkMark: hexToExportRgb(s.checkMark),
    cardBg: hexToExportRgb(s.cardBg),
    hex: {
      pageBg: s.pageBg,
      textPrimary: s.textPrimary,
      textBody: s.textBody,
      textMuted: s.textMuted,
      textSubtle: s.textSubtle,
      accent: s.accent,
      link: s.link,
      border: s.border,
      borderLight: s.borderLight,
      codeBg: s.codeBg,
      codePillBg: s.codePillBg,
      codeText: s.codeText,
      quoteBg: s.quoteBg,
      quoteBar: s.quoteBar,
      tableHeaderBg: s.tableHeaderBg,
      tableZebraBg: s.tableZebraBg,
      checkFill: s.checkFill,
      checkStroke: s.checkStroke,
      checkMark: s.checkMark,
      cardBg: s.cardBg,
    },
  };
}
