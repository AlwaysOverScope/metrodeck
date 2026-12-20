import { defineStore } from 'pinia';
import { computed, ref, watch } from 'vue';
import { generateUuidV7 } from '@/services/uuid7';
import { syncAndroidStatusBar } from '@/services/androidBridge';
import { resolveCanvasGridVisible } from '@/utils/canvasGrid';
import { remapMovedEntryPath } from '@/utils/folderTree';
import { resolveSortSessionsByStatus } from '@/utils/sessionOrder';
import {
  FILE_OPEN_EDITOR_OPTIONS,
  isValidFileOpenEditor,
  type FileOpenEditorId,
} from '@/utils/editorLinks';
import { resolvePersistedCollabEndpointMode } from '@/utils/collabReconcile';
import { normalizeServerUrl } from '@/utils/serverUrl';
import {
  clampNotificationVolume,
  DEFAULT_NOTIFICATION_CHIME,
  DEFAULT_NOTIFICATION_VOLUME,
  NOTIFICATION_CHIME_OPTIONS,
  resolveNotificationChime,
  type NotificationChimeId,
} from '@/utils/notificationChime';
import {
  DEFAULT_EXPORT_THEME_MODE,
  DEFAULT_EXPORT_THEME_PRESET,
  EXPORT_THEME_PRESET_OPTIONS,
  normalizeExportThemeMode,
  normalizeExportThemePreset,
  resolveExportThemeMode,
  type ExportThemeMode,
  type ExportThemePresetId,
  type ResolvedExportThemeMode,
} from '@/utils/exportThemes';

export {
  EXPORT_THEME_PRESET_OPTIONS,
  FILE_OPEN_EDITOR_OPTIONS,
  NOTIFICATION_CHIME_OPTIONS,
  type ExportThemeMode,
  type ExportThemePresetId,
  type FileOpenEditorId,
  type NotificationChimeId,
  type ResolvedExportThemeMode,
};

export type ThemeMode = 'dark' | 'light';
export type ThemePreference = 'system' | 'dark' | 'light';
export type ThemePresetId =
  | 'oled-ink'
  | 'led-ink'
  | 'neutral-studio'
  | 'obsidian-glass'
  | 'metro-signal'
  | 'warm-carbon'
  | 'nordic-slate'
  | 'tactical-phosphor';
export type UiFontId =
  | 'inter'
  | 'system'
  | 'jakarta'
  | 'ibm-plex'
  | 'serif'
  | 'terminal-mono';
export type MonoFontId =
  | 'jetbrains-mono'
  | 'cascadia-mono'
  | 'ibm-plex-mono'
  | 'fira-code'
  | 'source-code-pro'
  | 'system-mono';
export type VoiceHotkeyMode = 'hold' | 'toggle';
export type ProjectSwitcherMode = 'tabs' | 'dropdown';
export type CollabEndpointMode = 'auto' | 'daemon' | 'relay';

export interface UiFontMeta {
  id: UiFontId;
  name: string;
  tagline: string;
  badge?: string;
  stack: string;
  googleFontUrl?: string;
}

export interface MonoFontMeta {
  id: MonoFontId;
  name: string;
  tagline: string;
  stack: string;
  googleFontUrl?: string;
}

export const UI_FONT_OPTIONS: UiFontMeta[] = [
  {
    id: 'inter',
    name: 'Inter',
    tagline: 'Clean geometric UI sans-serif',
    badge: 'Default',
    stack: "'Inter', -apple-system, BlinkMacSystemFont, 'Segoe UI', Roboto, sans-serif",
  },
  {
    id: 'system',
    name: 'System UI',
    tagline: 'Native OS sans-serif with crisp hinting',
    stack: "-apple-system, BlinkMacSystemFont, 'Segoe UI', Roboto, 'Helvetica Neue', Arial, sans-serif",
  },
  {
    id: 'jakarta',
    name: 'Plus Jakarta Sans',
    tagline: 'Airy modern humanist sans for long reading',
    stack: "'Plus Jakarta Sans', 'Inter', -apple-system, sans-serif",
    googleFontUrl:
      'https://fonts.googleapis.com/css2?family=Plus+Jakarta+Sans:wght@400;500;600;700&display=swap',
  },
  {
    id: 'ibm-plex',
    name: 'IBM Plex Sans',
    tagline: 'Precision technical engineering sans',
    stack: "'IBM Plex Sans', 'Inter', -apple-system, sans-serif",
    googleFontUrl:
      'https://fonts.googleapis.com/css2?family=IBM+Plex+Sans:wght@400;500;600;700&display=swap',
  },
  {
    id: 'serif',
    name: 'Source Serif 4',
    tagline: 'Calm editorial serif for prose-heavy chat',
    stack: "'Source Serif 4', Georgia, 'Times New Roman', serif",
    googleFontUrl:
      'https://fonts.googleapis.com/css2?family=Source+Serif+4:opsz,wght@8..60,400;8..60,500;8..60,600;8..60,700&display=swap',
  },
  {
    id: 'terminal-mono',
    name: 'Terminal Mono',
    tagline: 'Full monospaced terminal look across UI & chat',
    badge: 'Terminal',
    stack: 'var(--ae-font-mono)',
  },
];

export const MONO_FONT_OPTIONS: MonoFontMeta[] = [
  {
    id: 'jetbrains-mono',
    name: 'JetBrains Mono',
    tagline: 'Tall developer monospace with sharp punctuation',
    stack:
      "'JetBrains Mono', 'Cascadia Mono', ui-monospace, SFMono-Regular, Menlo, Consolas, monospace",
  },
  {
    id: 'cascadia-mono',
    name: 'Cascadia Mono',
    tagline: 'Windows Terminal native monospace',
    stack:
      "'Cascadia Mono', 'Cascadia Code', 'JetBrains Mono', Consolas, ui-monospace, Menlo, monospace",
  },
  {
    id: 'ibm-plex-mono',
    name: 'IBM Plex Mono',
    tagline: 'Crisp technical terminal typeface',
    stack: "'IBM Plex Mono', 'JetBrains Mono', ui-monospace, SFMono-Regular, Menlo, Consolas, monospace",
    googleFontUrl:
      'https://fonts.googleapis.com/css2?family=IBM+Plex+Mono:wght@400;500;600;700&display=swap',
  },
  {
    id: 'fira-code',
    name: 'Fira Code',
    tagline: 'Compact coding monospace',
    stack: "'Fira Code', 'JetBrains Mono', ui-monospace, SFMono-Regular, Menlo, Consolas, monospace",
    googleFontUrl:
      'https://fonts.googleapis.com/css2?family=Fira+Code:wght@400;500;600;700&display=swap',
  },
  {
    id: 'source-code-pro',
    name: 'Source Code Pro',
    tagline: 'Open, evenly spaced terminal console font',
    stack:
      "'Source Code Pro', 'JetBrains Mono', ui-monospace, SFMono-Regular, Menlo, Consolas, monospace",
    googleFontUrl:
      'https://fonts.googleapis.com/css2?family=Source+Code+Pro:wght@400;500;600;700&display=swap',
  },
  {
    id: 'system-mono',
    name: 'System Mono',
    tagline: 'Native OS console monospace (Consolas / Menlo)',
    stack: "ui-monospace, SFMono-Regular, Menlo, Monaco, Consolas, 'Liberation Mono', monospace",
  },
];

const VALID_UI_FONTS = new Set<UiFontId>(UI_FONT_OPTIONS.map((f) => f.id));
const VALID_MONO_FONTS = new Set<MonoFontId>(MONO_FONT_OPTIONS.map((f) => f.id));

function ensureWebFontLoaded(key: string, url?: string) {
  if (!url || typeof document === 'undefined') return;
  const linkId = `ae-gfont-${key}`;
  if (document.getElementById(linkId)) return;
  const link = document.createElement('link');
  link.id = linkId;
  link.rel = 'stylesheet';
  link.href = url;
  document.head.appendChild(link);
}

export interface ThemePresetMeta {
  id: ThemePresetId;
  name: string;
  tagline: string;
  darkBg: string;
  lightBg: string;
  swatches: [string, string, string];
}

export const THEME_PRESET_OPTIONS: ThemePresetMeta[] = [
  {
    id: 'oled-ink',
    name: 'OLED Ink',
    tagline: 'True pitch-black OLED canvas & soft stone daylight',
    darkBg: '#000000',
    lightBg: '#ECEEF3',
    swatches: ['#000000', '#0E1016', '#8B7DFF'],
  },
  {
    id: 'led-ink',
    name: 'LED Ink',
    tagline: 'Ergonomic deep charcoal ink & soft stone daylight',
    darkBg: '#090A0E',
    lightBg: '#ECEEF3',
    swatches: ['#090A0E', '#141720', '#8B7DFF'],
  },
  {
    id: 'neutral-studio',
    name: 'Neutral Studio',
    tagline: 'Calm neutral charcoal & crisp paper like Claude and ChatGPT',
    darkBg: '#212121',
    lightBg: '#FFFFFF',
    swatches: ['#212121', '#2F2F2F', '#ECECEC'],
  },
  {
    id: 'obsidian-glass',
    name: 'Obsidian Glass',
    tagline: 'Deep navy-charcoal with electric blue',
    darkBg: '#090B10',
    lightBg: '#F5F6F9',
    swatches: ['#090B10', '#171C28', '#2E8BFF'],
  },
  {
    id: 'metro-signal',
    name: 'Metro Signal',
    tagline: 'Matte transit graphite with signal orange',
    darkBg: '#0A0B0D',
    lightBg: '#ECECE8',
    swatches: ['#0A0B0D', '#1B1E24', '#FF6B2B'],
  },
  {
    id: 'warm-carbon',
    name: 'Warm Carbon',
    tagline: 'Warm editorial charcoal & archival paper',
    darkBg: '#131210',
    lightBg: '#F7F4EE',
    swatches: ['#131210', '#25221E', '#DF7B4B'],
  },
  {
    id: 'nordic-slate',
    name: 'Nordic Slate',
    tagline: 'Calm steel-slate with precision teal',
    darkBg: '#0D1217',
    lightBg: '#F3F7FA',
    swatches: ['#0D1217', '#1C2632', '#14B8A6'],
  },
  {
    id: 'tactical-phosphor',
    name: 'Tactical Phosphor',
    tagline: 'Sharp terminal frames with phosphor emerald',
    darkBg: '#070A09',
    lightBg: '#F2F6F4',
    swatches: ['#070A09', '#15201C', '#22E58A'],
  },
];

const VALID_PRESETS = new Set<ThemePresetId>(THEME_PRESET_OPTIONS.map((p) => p.id));

export const SETTINGS_SCHEMA_VERSION = 2;

interface PersistedSettings {
  schemaVersion?: number;
  serverUrl: string;
  authToken: string;
  theme: ThemeMode;
  themePreference?: ThemePreference;
  themePreset?: ThemePresetId;
  uiFont?: UiFontId;
  monoFont?: MonoFontId;
  setupComplete: boolean;
  simulatedOffline: boolean;
  clientId: string;
  operatorName: string;
  sidebarCollapsed: boolean;
  activeProjectId: string | null;
  lastProjectId?: string | null;
  lastSessionByProject?: Record<string, string>;
  /**
   * Tab each project was last left on, keyed by project id.
   *
   * Only project-scoped routes are ever stored — see `shouldRememberPathForProject`. Settings
   * must never become a project's remembered tab, or switching project would drop you back into
   * Settings later.
   */
  lastRouteByProject?: Record<string, string>;
  /**
   * Note each project was last editing, keyed by project id.
   *
   * Without it, switching project leaves `activeSpecPath` pointing at the previous project's
   * note, which is absent from the new tree — so the fallback fires and you land on Scratchpad.
   */
  lastNoteByProject?: Record<string, string>;
  /** Session key -> newest message timestamp the reader has seen. Drives the unread divider. */
  lastReadBySession?: Record<string, string>;
  lastWorkMode?: 'chat' | 'tmux';
  pinnedProjectTabs: boolean;
  projectSwitcherMode: ProjectSwitcherMode;
  projectTabOrder: string[];
  favoriteProjectIds: string[];
  spawnYoloMode: boolean;
  voiceEnabled: boolean;
  voiceHotkey: string;
  voiceMode: VoiceHotkeyMode;
  voiceAutoSend: boolean;
  uiZoom: number;
  developerMode: boolean;
  useAcpMode?: boolean;
  fileOpenEditor?: FileOpenEditorId;
  /**
   * Whether session lists reorder themselves by status.
   *
   * Off by default: a list that holds still is worth more than one sorted for triage, because a
   * row moving as you reach for it means clicking the wrong session.
   */
  sortSessionsByStatus?: boolean;
  /**
   * Whether the canvas draws its grid dots.
   *
   * A view preference rather than board content: kept here so toggling it cannot touch a board
   * document or its undo history, and so it persists on a board you never edit. The cost is that
   * it applies to every canvas rather than per board.
   */
  canvasGridVisible?: boolean;
  /** Version the "What's New" screen was last shown (or silently recorded) for. */
  lastSeenWhatsNewVersion?: string | null;
  /** The user ticked "don't show this again" on the "What's New" screen. */
  whatsNewOptOut?: boolean;
  /** Device-local only (never cloud-synced): active dev branch session & Alpha return URL */
  activeBranchName?: string | null;
  activeBranchMode?: string | null;
  branchReturnServerUrl?: string | null;
  /** Optional WebSocket Realtime Collaboration overlay (live drafts, notes presence, org rooms) */
  collabEnabled?: boolean;
  collabEndpointMode?: CollabEndpointMode;
  collabAutoModeMigrated?: boolean;
  collabRelayUrl?: string;
  collabDraftSync?: boolean;
  collabNoteLiveSync?: boolean;
  /** Desktop & mobile agent notifications (`notify_user` MCP tool) + configurable chime */
  notificationsEnabled?: boolean;
  notifyWhenFocused?: boolean;
  notificationChimeEnabled?: boolean;
  notificationChimeSound?: NotificationChimeId;
  notificationChimeVolume?: number;
  /** PDF & PNG export appearance (Light / Dark / Match App + color preset) */
  exportThemeMode?: ExportThemeMode;
  exportThemePreset?: ExportThemePresetId;
}

const STORAGE_KEY = 'metrodeck_settings_v1';
const UI_ZOOM_MIN = 0.5;
const UI_ZOOM_MAX = 2.0;
const UI_ZOOM_STEP = 0.1;

function clampUiZoom(v: unknown): number {
  const n = typeof v === 'number' ? v : Number(v);
  if (!Number.isFinite(n)) return 1;
  const clamped = Math.min(UI_ZOOM_MAX, Math.max(UI_ZOOM_MIN, n));
  return Math.round(clamped * 100) / 100;
}

function detectDefaultTheme(): ThemeMode {
  if (typeof window !== 'undefined' && typeof window.matchMedia === 'function') {
    return window.matchMedia('(prefers-color-scheme: light)').matches ? 'light' : 'dark';
  }
  return 'dark';
}

function loadInitialSettings(): PersistedSettings {
  const defaultClient = `ae-dash-${generateUuidV7().slice(0, 8)}`;
  const defaults: PersistedSettings = {
    schemaVersion: SETTINGS_SCHEMA_VERSION,
    serverUrl: 'http://127.0.0.1:8420',
    authToken: '',
    theme: detectDefaultTheme(),
    themePreference: 'system',
    themePreset: 'oled-ink',
    uiFont: 'inter',
    monoFont: 'jetbrains-mono',
    setupComplete: false,
    simulatedOffline: false,
    clientId: defaultClient,
    operatorName: 'operator',
    sidebarCollapsed: false,
    activeProjectId: null,
    lastProjectId: null,
    lastSessionByProject: {},
    lastRouteByProject: {},
    lastNoteByProject: {},
    lastReadBySession: {},
    lastWorkMode: 'chat',
    pinnedProjectTabs: true,
    projectSwitcherMode: 'tabs',
    projectTabOrder: [],
    favoriteProjectIds: [],
    spawnYoloMode: false,
    voiceEnabled: true,
    voiceHotkey: 'Alt+Space',
    voiceMode: 'hold',
    voiceAutoSend: false,
    uiZoom: 1,
    developerMode: false,
    useAcpMode: false,
    fileOpenEditor: 'vscode',
    sortSessionsByStatus: false,
    canvasGridVisible: true,
    lastSeenWhatsNewVersion: null,
    whatsNewOptOut: false,
    activeBranchName: null,
    activeBranchMode: null,
    branchReturnServerUrl: null,
    collabEnabled: true,
    collabEndpointMode: 'auto',
    collabAutoModeMigrated: true,
    collabRelayUrl: '',
    collabDraftSync: true,
    collabNoteLiveSync: true,
    notificationsEnabled: true,
    notifyWhenFocused: true,
    exportThemeMode: DEFAULT_EXPORT_THEME_MODE,
    exportThemePreset: DEFAULT_EXPORT_THEME_PRESET,
    notificationChimeEnabled: true,
    notificationChimeSound: DEFAULT_NOTIFICATION_CHIME,
    notificationChimeVolume: DEFAULT_NOTIFICATION_VOLUME,
  };
  try {
    const raw = localStorage.getItem(STORAGE_KEY);
    if (!raw) return defaults;
    const parsed = JSON.parse(raw) as Partial<PersistedSettings>;
    const rawVer = typeof parsed.schemaVersion === 'number' ? parsed.schemaVersion : 1;
    // Preserve a secret-free safety backup copy of legacy unversioned settings before upgrading in place.
    if (rawVer < SETTINGS_SCHEMA_VERSION) {
      try {
        const sanitizedBackup = { ...parsed, authToken: '' };
        localStorage.setItem(`${STORAGE_KEY}_backup_v${rawVer}`, JSON.stringify(sanitizedBackup));
      } catch {
        // ignore backup write errors
      }
    }
    const pref: ThemePreference =
      parsed.themePreference === 'dark' ||
      parsed.themePreference === 'light' ||
      parsed.themePreference === 'system'
        ? parsed.themePreference
        : 'system';
    const resolvedTheme: ThemeMode =
      pref === 'system' ? detectDefaultTheme() : pref;
    const preset: ThemePresetId =
      parsed.themePreset && VALID_PRESETS.has(parsed.themePreset)
        ? parsed.themePreset
        : 'oled-ink';
    const uiFont: UiFontId =
      parsed.uiFont && VALID_UI_FONTS.has(parsed.uiFont)
        ? parsed.uiFont
        : 'inter';
    const monoFont: MonoFontId =
      parsed.monoFont && VALID_MONO_FONTS.has(parsed.monoFont)
        ? parsed.monoFont
        : 'jetbrains-mono';
    const fileOpenEditor: FileOpenEditorId = isValidFileOpenEditor(parsed.fileOpenEditor)
      ? parsed.fileOpenEditor
      : 'vscode';
    return {
      ...defaults,
      ...parsed,
      schemaVersion: SETTINGS_SCHEMA_VERSION,
      serverUrl: normalizeServerUrl(parsed.serverUrl, defaults.serverUrl),
      clientId: parsed.clientId?.trim() || defaults.clientId,
      theme: resolvedTheme,
      themePreference: pref,
      themePreset: preset,
      uiFont,
      monoFont,
      fileOpenEditor,
      pinnedProjectTabs:
        parsed.pinnedProjectTabs === undefined ? true : Boolean(parsed.pinnedProjectTabs),
      projectSwitcherMode:
        parsed.projectSwitcherMode === 'dropdown' ? 'dropdown' : 'tabs',
      projectTabOrder: Array.isArray(parsed.projectTabOrder)
        ? parsed.projectTabOrder.filter((id): id is string => typeof id === 'string')
        : [],
      favoriteProjectIds: Array.isArray(parsed.favoriteProjectIds)
        ? parsed.favoriteProjectIds.filter((id): id is string => typeof id === 'string')
        : [],
      spawnYoloMode: Boolean(parsed.spawnYoloMode),
      voiceEnabled: parsed.voiceEnabled !== false,
      voiceHotkey: parsed.voiceHotkey?.trim() || defaults.voiceHotkey,
      voiceMode: parsed.voiceMode === 'toggle' ? 'toggle' : 'hold',
      voiceAutoSend: Boolean(parsed.voiceAutoSend),
      lastSessionByProject:
        parsed.lastSessionByProject && typeof parsed.lastSessionByProject === 'object'
          ? Object.fromEntries(
              Object.entries(parsed.lastSessionByProject).filter(
                ([k, v]) => typeof k === 'string' && typeof v === 'string' && v.trim().length > 0
              )
            )
          : {},
      lastRouteByProject:
        parsed.lastRouteByProject && typeof parsed.lastRouteByProject === 'object'
          ? Object.fromEntries(
              Object.entries(parsed.lastRouteByProject).filter(
                ([k, v]) => typeof k === 'string' && typeof v === 'string' && v.trim().length > 0
              )
            )
          : {},
      lastNoteByProject:
        parsed.lastNoteByProject && typeof parsed.lastNoteByProject === 'object'
          ? Object.fromEntries(
              Object.entries(parsed.lastNoteByProject).filter(
                ([k, v]) => typeof k === 'string' && typeof v === 'string' && v.trim().length > 0
              )
            )
          : {},
      lastReadBySession:
        parsed.lastReadBySession && typeof parsed.lastReadBySession === 'object'
          ? Object.fromEntries(
              Object.entries(parsed.lastReadBySession).filter(
                ([k, v]) => typeof k === 'string' && typeof v === 'string' && v.trim().length > 0
              )
            )
          : {},
      lastWorkMode: parsed.lastWorkMode === 'tmux' ? 'tmux' : 'chat',
      uiZoom: clampUiZoom(parsed.uiZoom ?? defaults.uiZoom),
      developerMode: Boolean(parsed.developerMode),
      useAcpMode: Boolean(parsed.useAcpMode),
      sortSessionsByStatus: resolveSortSessionsByStatus(parsed.sortSessionsByStatus),
      canvasGridVisible: resolveCanvasGridVisible(parsed.canvasGridVisible),
      lastSeenWhatsNewVersion:
        typeof parsed.lastSeenWhatsNewVersion === 'string' ? parsed.lastSeenWhatsNewVersion : null,
      whatsNewOptOut: Boolean(parsed.whatsNewOptOut),
      collabEnabled: parsed.collabEnabled !== false,
      collabEndpointMode: resolvePersistedCollabEndpointMode(
        parsed.collabEndpointMode,
        parsed.collabAutoModeMigrated
      ),
      collabAutoModeMigrated: parsed.collabAutoModeMigrated === true,
      collabRelayUrl: typeof parsed.collabRelayUrl === 'string' ? parsed.collabRelayUrl.trim() : '',
      collabDraftSync: parsed.collabDraftSync !== false,
      collabNoteLiveSync: parsed.collabNoteLiveSync !== false,
      notificationsEnabled: parsed.notificationsEnabled !== false,
      notifyWhenFocused: parsed.notifyWhenFocused !== false,
      notificationChimeEnabled: parsed.notificationChimeEnabled !== false,
      notificationChimeSound: resolveNotificationChime(parsed.notificationChimeSound),
      notificationChimeVolume: clampNotificationVolume(parsed.notificationChimeVolume),
      exportThemeMode: normalizeExportThemeMode(parsed.exportThemeMode),
      exportThemePreset: normalizeExportThemePreset(parsed.exportThemePreset),
    };
  } catch {
    return defaults;
  }
}

export const useSettingsStore = defineStore('settings', () => {
  const initial = loadInitialSettings();

  const serverUrl = ref<string>(initial.serverUrl);
  const authToken = ref<string>(initial.authToken);
  const themePreference = ref<ThemePreference>(initial.themePreference ?? 'system');
  const theme = ref<ThemeMode>(initial.theme);
  const themePreset = ref<ThemePresetId>(initial.themePreset ?? 'oled-ink');
  const uiFont = ref<UiFontId>(initial.uiFont ?? 'inter');
  const monoFont = ref<MonoFontId>(initial.monoFont ?? 'jetbrains-mono');
  const setupComplete = ref<boolean>(initial.setupComplete);
  const simulatedOffline = ref<boolean>(false);
  const clientId = ref<string>(initial.clientId);
  const operatorName = ref<string>(initial.operatorName);
  const sidebarCollapsed = ref<boolean>(initial.sidebarCollapsed);
  const activeProjectId = ref<string | null>(initial.activeProjectId ?? null);
  const lastProjectId = ref<string | null>(initial.lastProjectId ?? null);
  const lastSessionByProject = ref<Record<string, string>>(initial.lastSessionByProject ?? {});
  const lastRouteByProject = ref<Record<string, string>>(initial.lastRouteByProject ?? {});
  const lastNoteByProject = ref<Record<string, string>>(initial.lastNoteByProject ?? {});
  const lastReadBySession = ref<Record<string, string>>(initial.lastReadBySession ?? {});
  const lastWorkMode = ref<'chat' | 'tmux'>(initial.lastWorkMode ?? 'chat');
  const pinnedProjectTabs = ref<boolean>(initial.pinnedProjectTabs);
  const projectSwitcherMode = ref<ProjectSwitcherMode>(initial.projectSwitcherMode);
  const projectSwitcherPreview = ref<ProjectSwitcherMode | null>(null);
  const projectTabOrder = ref<string[]>(initial.projectTabOrder);
  const favoriteProjectIds = ref<string[]>(initial.favoriteProjectIds);
  const spawnYoloMode = ref<boolean>(initial.spawnYoloMode);
  const useAcpMode = ref<boolean>(Boolean(initial.useAcpMode));
  const voiceEnabled = ref<boolean>(initial.voiceEnabled);
  const voiceHotkey = ref<string>(initial.voiceHotkey);
  const voiceMode = ref<VoiceHotkeyMode>(initial.voiceMode);
  const voiceAutoSend = ref<boolean>(initial.voiceAutoSend);
  const uiZoom = ref<number>(initial.uiZoom);
  const developerMode = ref<boolean>(initial.developerMode);
  const fileOpenEditor = ref<FileOpenEditorId>(initial.fileOpenEditor ?? 'vscode');
  const sortSessionsByStatus = ref<boolean>(initial.sortSessionsByStatus === true);
  const canvasGridVisible = ref<boolean>(initial.canvasGridVisible ?? true);
  const lastSeenWhatsNewVersion = ref<string | null>(initial.lastSeenWhatsNewVersion ?? null);
  const whatsNewOptOut = ref<boolean>(Boolean(initial.whatsNewOptOut));
  const activeBranchName = ref<string | null>(initial.activeBranchName ?? null);
  const activeBranchMode = ref<string | null>(initial.activeBranchMode ?? null);
  const branchReturnServerUrl = ref<string | null>(initial.branchReturnServerUrl ?? null);
  const collabEnabled = ref<boolean>(initial.collabEnabled !== false);
  const collabEndpointMode = ref<CollabEndpointMode>(initial.collabEndpointMode ?? 'auto');
  const collabRelayUrl = ref<string>(initial.collabRelayUrl ?? '');
  const collabDraftSync = ref<boolean>(initial.collabDraftSync !== false);
  const collabNoteLiveSync = ref<boolean>(initial.collabNoteLiveSync !== false);
  const notificationsEnabled = ref<boolean>(initial.notificationsEnabled !== false);
  const notifyWhenFocused = ref<boolean>(initial.notifyWhenFocused !== false);
  const notificationChimeEnabled = ref<boolean>(initial.notificationChimeEnabled !== false);
  const notificationChimeSound = ref<NotificationChimeId>(
    resolveNotificationChime(initial.notificationChimeSound)
  );
  const notificationChimeVolume = ref<number>(
    clampNotificationVolume(initial.notificationChimeVolume)
  );
  const exportThemeMode = ref<ExportThemeMode>(
    normalizeExportThemeMode(initial.exportThemeMode)
  );
  const exportThemePreset = ref<ExportThemePresetId>(
    normalizeExportThemePreset(initial.exportThemePreset)
  );
  const resolvedExportThemeMode = computed<ResolvedExportThemeMode>(() =>
    resolveExportThemeMode(exportThemeMode.value, theme.value)
  );

  async function applyUiZoom(scale: number = uiZoom.value) {
    const safe = clampUiZoom(scale);
    if (typeof window === 'undefined' || typeof document === 'undefined') return;
    // Skip scaling on native mobile shells
    if ('__AE_ANDROID__' in window || /Android/i.test(navigator.userAgent)) return;

    const isTauri = '__TAURI_INTERNALS__' in window;
    if (isTauri) {
      try {
        const { getCurrentWebview } = await import('@tauri-apps/api/webview');
        await getCurrentWebview().setZoom(safe);
        document.documentElement.style.zoom = '';
        return;
      } catch {
        // Fallback to CSS zoom if native setZoom is unavailable
      }
    }
    document.documentElement.style.zoom = Math.abs(safe - 1) < 0.001 ? '' : String(safe);
  }

  function setUiZoom(scale: number): number {
    const next = clampUiZoom(scale);
    uiZoom.value = next;
    void applyUiZoom(next);
    return next;
  }

  function zoomIn(): number {
    return setUiZoom(Math.round((uiZoom.value + UI_ZOOM_STEP) * 10) / 10);
  }

  function zoomOut(): number {
    return setUiZoom(Math.round((uiZoom.value - UI_ZOOM_STEP) * 10) / 10);
  }

  function resetUiZoom(): number {
    return setUiZoom(1);
  }

  function applyTheme(mode: ThemeMode, preset: ThemePresetId = themePreset.value) {
    const presetMeta =
      THEME_PRESET_OPTIONS.find((p) => p.id === preset) ?? THEME_PRESET_OPTIONS[0];
    const bgHex = mode === 'dark' ? presetMeta.darkBg : presetMeta.lightBg;
    if (typeof document !== 'undefined') {
      document.documentElement.setAttribute('data-theme', mode);
      document.documentElement.setAttribute('data-theme-preset', preset);
      const meta = document.querySelector('meta[name="theme-color"]');
      if (meta) {
        meta.setAttribute('content', bgHex);
      }
    }
    syncAndroidStatusBar(mode, bgHex);
  }

  const resolvedMonoFontStack = computed(() => {
    const meta =
      MONO_FONT_OPTIONS.find((f) => f.id === monoFont.value) ?? MONO_FONT_OPTIONS[0];
    return meta.stack;
  });

  function applyTypography(
    ui: UiFontId = uiFont.value,
    mono: MonoFontId = monoFont.value
  ) {
    const uiMeta = UI_FONT_OPTIONS.find((f) => f.id === ui) ?? UI_FONT_OPTIONS[0];
    const monoMeta = MONO_FONT_OPTIONS.find((f) => f.id === mono) ?? MONO_FONT_OPTIONS[0];
    ensureWebFontLoaded(`ui-${uiMeta.id}`, uiMeta.googleFontUrl);
    ensureWebFontLoaded(`mono-${monoMeta.id}`, monoMeta.googleFontUrl);
    if (typeof document !== 'undefined') {
      const root = document.documentElement;
      root.style.setProperty('--ae-font-mono', monoMeta.stack);
      root.style.setProperty(
        '--ae-font-sans',
        uiMeta.id === 'terminal-mono' ? monoMeta.stack : uiMeta.stack
      );
      root.setAttribute('data-ui-font', uiMeta.id);
      root.setAttribute('data-mono-font', monoMeta.id);
    }
  }

  function ensureAllPreviewFontsLoaded() {
    for (const f of UI_FONT_OPTIONS) {
      ensureWebFontLoaded(`ui-${f.id}`, f.googleFontUrl);
    }
    for (const f of MONO_FONT_OPTIONS) {
      ensureWebFontLoaded(`mono-${f.id}`, f.googleFontUrl);
    }
  }

  function clearLegacySettingBackups() {
    try {
      localStorage.removeItem(`${STORAGE_KEY}_backup_v1`);
      for (let i = localStorage.length - 1; i >= 0; i--) {
        const key = localStorage.key(i);
        if (key && key.startsWith(`${STORAGE_KEY}_backup_v`)) {
          localStorage.removeItem(key);
        }
      }
    } catch {
      // ignore storage failure
    }
  }

  function clearAuthToken() {
    authToken.value = '';
    clearLegacySettingBackups();
    persist();
  }

  function persist() {
    try {
      if (!authToken.value) {
        clearLegacySettingBackups();
      }
      const data: PersistedSettings = {
        schemaVersion: SETTINGS_SCHEMA_VERSION,
        serverUrl: serverUrl.value,
        authToken: authToken.value,
        theme: theme.value,
        themePreference: themePreference.value,
        themePreset: themePreset.value,
        uiFont: uiFont.value,
        monoFont: monoFont.value,
        setupComplete: setupComplete.value,
        simulatedOffline: simulatedOffline.value,
        clientId: clientId.value,
        operatorName: operatorName.value,
        sidebarCollapsed: sidebarCollapsed.value,
        activeProjectId: activeProjectId.value,
        lastProjectId: lastProjectId.value,
        lastSessionByProject: lastSessionByProject.value,
        lastWorkMode: lastWorkMode.value,
        pinnedProjectTabs: pinnedProjectTabs.value,
        projectSwitcherMode: projectSwitcherMode.value,
        projectTabOrder: projectTabOrder.value,
        favoriteProjectIds: favoriteProjectIds.value,
        spawnYoloMode: spawnYoloMode.value,
        voiceEnabled: voiceEnabled.value,
        voiceHotkey: voiceHotkey.value,
        voiceMode: voiceMode.value,
        voiceAutoSend: voiceAutoSend.value,
        uiZoom: uiZoom.value,
        developerMode: developerMode.value,
        useAcpMode: useAcpMode.value,
        fileOpenEditor: fileOpenEditor.value,
        sortSessionsByStatus: sortSessionsByStatus.value,
        canvasGridVisible: canvasGridVisible.value,
        lastSeenWhatsNewVersion: lastSeenWhatsNewVersion.value,
        whatsNewOptOut: whatsNewOptOut.value,
        activeBranchName: activeBranchName.value,
        activeBranchMode: activeBranchMode.value,
        branchReturnServerUrl: branchReturnServerUrl.value,
        collabEnabled: collabEnabled.value,
        collabEndpointMode: collabEndpointMode.value,
        collabAutoModeMigrated: true,
        collabRelayUrl: collabRelayUrl.value,
        collabDraftSync: collabDraftSync.value,
        collabNoteLiveSync: collabNoteLiveSync.value,
        notificationsEnabled: notificationsEnabled.value,
        notifyWhenFocused: notifyWhenFocused.value,
        notificationChimeEnabled: notificationChimeEnabled.value,
        notificationChimeSound: notificationChimeSound.value,
        notificationChimeVolume: notificationChimeVolume.value,
        exportThemeMode: exportThemeMode.value,
        exportThemePreset: exportThemePreset.value,
      };
      localStorage.setItem(STORAGE_KEY, JSON.stringify(data));
    } catch {
      // ignore storage failure
    }
  }

  if (initial.collabAutoModeMigrated !== true) {
    persist();
  }

  applyTheme(theme.value, themePreset.value);
  applyTypography(uiFont.value, monoFont.value);
  if (Math.abs(uiZoom.value - 1) >= 0.001) {
    void applyUiZoom(uiZoom.value);
  }

  if (typeof window !== 'undefined' && typeof window.matchMedia === 'function') {
    const mq = window.matchMedia('(prefers-color-scheme: light)');
    const onSystemChange = () => {
      if (themePreference.value === 'system') {
        theme.value = mq.matches ? 'light' : 'dark';
      }
    };
    if (typeof mq.addEventListener === 'function') {
      mq.addEventListener('change', onSystemChange);
    }
  }

  watch([theme, themePreset], ([t, p]) => {
    applyTheme(t, p);
  });

  watch([uiFont, monoFont], ([u, m]) => {
    applyTypography(u, m);
  });

  watch(
    [
      serverUrl,
      authToken,
      theme,
      themePreference,
      themePreset,
      uiFont,
      monoFont,
      fileOpenEditor,
      setupComplete,
      simulatedOffline,
      clientId,
      operatorName,
      sidebarCollapsed,
      activeProjectId,
      lastProjectId,
      lastSessionByProject,
      lastRouteByProject,
      lastNoteByProject,
      lastWorkMode,
      pinnedProjectTabs,
      projectSwitcherMode,
      projectTabOrder,
      favoriteProjectIds,
      spawnYoloMode,
      voiceEnabled,
      voiceHotkey,
      voiceMode,
      voiceAutoSend,
      uiZoom,
      developerMode,
      useAcpMode,
      fileOpenEditor,
      sortSessionsByStatus,
      canvasGridVisible,
      lastSeenWhatsNewVersion,
      whatsNewOptOut,
      activeBranchName,
      activeBranchMode,
      branchReturnServerUrl,
      collabEnabled,
      collabEndpointMode,
      collabRelayUrl,
      collabDraftSync,
      collabNoteLiveSync,
      notificationsEnabled,
      notifyWhenFocused,
      notificationChimeEnabled,
      notificationChimeSound,
      notificationChimeVolume,
      exportThemeMode,
      exportThemePreset,
    ],
    () => {
      persist();
    },
    { deep: true }
  );

  function setNotificationChimeSound(chime: NotificationChimeId) {
    notificationChimeSound.value = resolveNotificationChime(chime);
  }

  function setNotificationChimeVolume(vol: number) {
    notificationChimeVolume.value = clampNotificationVolume(vol);
  }

  function setExportThemeMode(mode: ExportThemeMode) {
    exportThemeMode.value = normalizeExportThemeMode(mode);
  }

  function setExportThemePreset(preset: ExportThemePresetId) {
    exportThemePreset.value = normalizeExportThemePreset(preset);
  }

  function setThemePreference(pref: ThemePreference) {
    themePreference.value = pref;
    theme.value = pref === 'system' ? detectDefaultTheme() : pref;
  }

  function setThemePreset(preset: ThemePresetId) {
    if (!VALID_PRESETS.has(preset)) return;
    themePreset.value = preset;
  }

  function setUiFont(font: UiFontId) {
    if (!VALID_UI_FONTS.has(font)) return;
    uiFont.value = font;
  }

  function setMonoFont(font: MonoFontId) {
    if (!VALID_MONO_FONTS.has(font)) return;
    monoFont.value = font;
  }

  function toggleTheme() {
    const next: ThemeMode = theme.value === 'dark' ? 'light' : 'dark';
    themePreference.value = next;
    theme.value = next;
  }

  function setSimulatedOffline(val: boolean) {
    simulatedOffline.value = val;
  }

  function toggleSimulatedOffline() {
    simulatedOffline.value = !simulatedOffline.value;
  }

  function setSortSessionsByStatus(val: boolean) {
    sortSessionsByStatus.value = val === true;
  }

  function setCanvasGridVisible(val: boolean) {
    canvasGridVisible.value = Boolean(val);
  }

  function toggleCanvasGrid() {
    canvasGridVisible.value = !canvasGridVisible.value;
  }

  function markWhatsNewSeen(version: string) {
    lastSeenWhatsNewVersion.value = version;
  }

  function setWhatsNewOptOut(val: boolean) {
    whatsNewOptOut.value = Boolean(val);
  }

  function setDeveloperMode(val: boolean) {
    developerMode.value = Boolean(val);
  }

  function toggleDeveloperMode() {
    developerMode.value = !developerMode.value;
  }

  function setServerUrl(url: string) {
    serverUrl.value = normalizeServerUrl(url);
  }

  function arraysEqual(a: string[], b: string[]): boolean {
    if (a.length !== b.length) return false;
    for (let i = 0; i < a.length; i++) {
      if (a[i] !== b[i]) return false;
    }
    return true;
  }

  function setProjectTabOrder(ids: string[]) {
    const seen = new Set<string>();
    const deduped: string[] = [];
    for (const id of ids) {
      if (id && !seen.has(id)) {
        seen.add(id);
        deduped.push(id);
      }
    }
    if (arraysEqual(projectTabOrder.value, deduped)) return;
    projectTabOrder.value = deduped;
  }

  function setFavoriteProjectIds(ids: string[]) {
    const seen = new Set<string>();
    const deduped: string[] = [];
    for (const id of ids) {
      if (id && !seen.has(id)) {
        seen.add(id);
        deduped.push(id);
      }
    }
    if (arraysEqual(favoriteProjectIds.value, deduped)) return;
    favoriteProjectIds.value = deduped;
  }

  function isProjectFavorite(id: string): boolean {
    return favoriteProjectIds.value.includes(id);
  }

  function toggleFavoriteProject(id: string, allProjectIds?: string[]) {
    if (!id) return;
    // If no favorites have been chosen yet and the user explicitly toggles off a project
    // via "Remove from Tab Bar", caller can pass allProjectIds to seed all others;
    // normal star click adds this project as the first favorite.
    if (favoriteProjectIds.value.includes(id)) {
      favoriteProjectIds.value = favoriteProjectIds.value.filter((x) => x !== id);
    } else if (allProjectIds && favoriteProjectIds.value.length === 0) {
      favoriteProjectIds.value = allProjectIds.filter((x) => x && x !== id);
    } else {
      favoriteProjectIds.value = [...favoriteProjectIds.value, id];
    }
  }

  function setProjectSwitcherMode(mode: ProjectSwitcherMode) {
    projectSwitcherPreview.value = null;
    projectSwitcherMode.value = mode;
  }

  function toggleProjectSwitcherMode() {
    projectSwitcherPreview.value = null;
    projectSwitcherMode.value = projectSwitcherMode.value === 'dropdown' ? 'tabs' : 'dropdown';
  }

  function setProjectSwitcherPreview(mode: ProjectSwitcherMode | null) {
    projectSwitcherPreview.value = mode;
  }

  function sessionScopeKey(projectId: string | null | undefined): string {
    const trimmed = projectId?.trim();
    return trimmed ? trimmed : '__global__';
  }

  function getSelectedSessionForProject(projectId: string | null | undefined): string | null {
    return lastSessionByProject.value[sessionScopeKey(projectId)] ?? null;
  }

  function noteScopeKey(projectId: string | null | undefined): string {
    const trimmed = projectId?.trim();
    return trimmed ? trimmed : '__global__';
  }

  /** Retrieve the note/diagram a project (or default workspace) was last editing. */
  function getRememberedProjectNote(projectId: string | null | undefined): string | null {
    return lastNoteByProject.value[noteScopeKey(projectId)] ?? null;
  }

  /** Record the note/diagram a project (or default workspace) was last editing. */
  function rememberProjectNote(projectId: string | null | undefined, relPath: string) {
    const cleanPath = relPath.trim();
    if (!cleanPath) return;
    const scope = noteScopeKey(projectId);
    if (lastNoteByProject.value[scope] === cleanPath) return;
    lastNoteByProject.value = { ...lastNoteByProject.value, [scope]: cleanPath };
  }

  /** Keep remembered note/diagram accurate when a file or parent folder is moved/renamed. */
  function remapRememberedProjectNote(
    projectId: string | null | undefined,
    fromPath: string,
    toPath: string,
    isFolder: boolean
  ) {
    const scope = noteScopeKey(projectId);
    const current = lastNoteByProject.value[scope];
    if (!current) return;
    const next = remapMovedEntryPath(current, fromPath, toPath, isFolder);
    if (next !== current) {
      lastNoteByProject.value = { ...lastNoteByProject.value, [scope]: next };
    }
  }

  /**
   * Record how far a session has been read, for the unread divider.
   *
   * Only ever moves forward: a late-arriving older message, or a transcript page loaded from
   * history, must not drag the marker back and resurrect a divider the reader already cleared.
   */
  function markSessionRead(sessionKey: string | null | undefined, newestAt: string) {
    if (!sessionKey || !newestAt.trim()) return;
    const current = lastReadBySession.value[sessionKey];
    if (current) {
      const prev = Date.parse(current);
      const next = Date.parse(newestAt);
      if (Number.isFinite(prev) && Number.isFinite(next) && next <= prev) return;
    }
    lastReadBySession.value = { ...lastReadBySession.value, [sessionKey]: newestAt };
  }

  /** Record the tab a project was left on. Callers filter to project-scoped routes first. */
  function rememberProjectRoute(projectId: string | null | undefined, path: string) {
    if (!projectId || !path.trim()) return;
    if (lastRouteByProject.value[projectId] === path) return;
    lastRouteByProject.value = { ...lastRouteByProject.value, [projectId]: path };
  }

  function setSelectedSessionForProject(
    projectId: string | null | undefined,
    sessionKey: string | null
  ) {
    const scope = sessionScopeKey(projectId);
    const next = { ...lastSessionByProject.value };
    if (sessionKey && sessionKey.trim()) {
      if (next[scope] === sessionKey) return;
      next[scope] = sessionKey;
    } else {
      if (!(scope in next)) return;
      delete next[scope];
    }
    lastSessionByProject.value = next;
  }

  function setLastWorkMode(mode: 'chat' | 'tmux') {
    if (lastWorkMode.value === mode) return;
    lastWorkMode.value = mode;
  }

  function setUseAcpMode(enabled: boolean) {
    useAcpMode.value = Boolean(enabled);
  }

  function setFileOpenEditor(editor: FileOpenEditorId) {
    if (!isValidFileOpenEditor(editor)) return;
    fileOpenEditor.value = editor;
  }

  function toggleUseAcpMode() {
    useAcpMode.value = !useAcpMode.value;
  }

  return {
    serverUrl,
    authToken,
    theme,
    themePreference,
    themePreset,
    setThemePreference,
    setThemePreset,
    uiFont,
    monoFont,
    resolvedMonoFontStack,
    setUiFont,
    setMonoFont,
    applyTypography,
    ensureAllPreviewFontsLoaded,
    setupComplete,
    simulatedOffline,
    clientId,
    operatorName,
    sidebarCollapsed,
    activeProjectId,
    lastProjectId,
    lastSessionByProject,
    lastRouteByProject,
    rememberProjectRoute,
    lastNoteByProject,
    getRememberedProjectNote,
    rememberProjectNote,
    remapRememberedProjectNote,
    lastReadBySession,
    markSessionRead,
    lastWorkMode,
    pinnedProjectTabs,
    projectSwitcherMode,
    projectSwitcherPreview,
    setProjectSwitcherMode,
    toggleProjectSwitcherMode,
    setProjectSwitcherPreview,
    projectTabOrder,
    favoriteProjectIds,
    spawnYoloMode,
    voiceEnabled,
    voiceHotkey,
    voiceMode,
    voiceAutoSend,
    uiZoom,
    developerMode,
    useAcpMode,
    fileOpenEditor,
    setFileOpenEditor,
    sortSessionsByStatus,
    setSortSessionsByStatus,
    canvasGridVisible,
    setCanvasGridVisible,
    toggleCanvasGrid,
    lastSeenWhatsNewVersion,
    whatsNewOptOut,
    markWhatsNewSeen,
    setWhatsNewOptOut,
    activeBranchName,
    activeBranchMode,
    branchReturnServerUrl,
    collabEnabled,
    collabEndpointMode,
    collabRelayUrl,
    collabDraftSync,
    collabNoteLiveSync,
    notificationsEnabled,
    notifyWhenFocused,
    notificationChimeEnabled,
    notificationChimeSound,
    notificationChimeVolume,
    setNotificationChimeSound,
    setNotificationChimeVolume,
    exportThemeMode,
    exportThemePreset,
    resolvedExportThemeMode,
    setExportThemeMode,
    setExportThemePreset,
    setUseAcpMode,
    toggleUseAcpMode,
    setDeveloperMode,
    toggleDeveloperMode,
    applyUiZoom,
    setUiZoom,
    zoomIn,
    zoomOut,
    resetUiZoom,
    applyTheme,
    toggleTheme,
    setSimulatedOffline,
    toggleSimulatedOffline,
    setServerUrl,
    clearAuthToken,
    setProjectTabOrder,
    setFavoriteProjectIds,
    isProjectFavorite,
    toggleFavoriteProject,
    getSelectedSessionForProject,
    setSelectedSessionForProject,
    setLastWorkMode,
  };
});
