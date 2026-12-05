import { defineStore } from 'pinia';
import { ref, watch } from 'vue';
import { generateUuidV7 } from '@/services/uuid7';
import { syncAndroidStatusBar } from '@/services/androidBridge';

export type ThemeMode = 'dark' | 'light';
export type ThemePreference = 'system' | 'dark' | 'light';
export type ThemePresetId =
  | 'oled-ink'
  | 'led-ink'
  | 'obsidian-glass'
  | 'metro-signal'
  | 'warm-carbon'
  | 'nordic-slate'
  | 'tactical-phosphor';
export type VoiceHotkeyMode = 'hold' | 'toggle';
export type ProjectSwitcherMode = 'tabs' | 'dropdown';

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

interface PersistedSettings {
  serverUrl: string;
  authToken: string;
  theme: ThemeMode;
  themePreference?: ThemePreference;
  themePreset?: ThemePresetId;
  setupComplete: boolean;
  simulatedOffline: boolean;
  clientId: string;
  operatorName: string;
  sidebarCollapsed: boolean;
  activeProjectId: string | null;
  lastProjectId?: string | null;
  lastSessionByProject?: Record<string, string>;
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
    serverUrl: 'http://127.0.0.1:8420',
    authToken: '',
    theme: detectDefaultTheme(),
    themePreference: 'system',
    themePreset: 'oled-ink',
    setupComplete: false,
    simulatedOffline: false,
    clientId: defaultClient,
    operatorName: 'operator',
    sidebarCollapsed: false,
    activeProjectId: null,
    lastProjectId: null,
    lastSessionByProject: {},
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
  };
  try {
    const raw = localStorage.getItem(STORAGE_KEY);
    if (!raw) return defaults;
    const parsed = JSON.parse(raw) as Partial<PersistedSettings>;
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
    return {
      ...defaults,
      ...parsed,
      serverUrl: parsed.serverUrl?.trim() || defaults.serverUrl,
      clientId: parsed.clientId?.trim() || defaults.clientId,
      theme: resolvedTheme,
      themePreference: pref,
      themePreset: preset,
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
      lastWorkMode: parsed.lastWorkMode === 'tmux' ? 'tmux' : 'chat',
      uiZoom: clampUiZoom(parsed.uiZoom ?? defaults.uiZoom),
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
  const setupComplete = ref<boolean>(initial.setupComplete);
  const simulatedOffline = ref<boolean>(false);
  const clientId = ref<string>(initial.clientId);
  const operatorName = ref<string>(initial.operatorName);
  const sidebarCollapsed = ref<boolean>(initial.sidebarCollapsed);
  const activeProjectId = ref<string | null>(initial.activeProjectId ?? null);
  const lastProjectId = ref<string | null>(initial.lastProjectId ?? null);
  const lastSessionByProject = ref<Record<string, string>>(initial.lastSessionByProject ?? {});
  const lastWorkMode = ref<'chat' | 'tmux'>(initial.lastWorkMode ?? 'chat');
  const pinnedProjectTabs = ref<boolean>(initial.pinnedProjectTabs);
  const projectSwitcherMode = ref<ProjectSwitcherMode>(initial.projectSwitcherMode);
  const projectSwitcherPreview = ref<ProjectSwitcherMode | null>(null);
  const projectTabOrder = ref<string[]>(initial.projectTabOrder);
  const favoriteProjectIds = ref<string[]>(initial.favoriteProjectIds);
  const spawnYoloMode = ref<boolean>(initial.spawnYoloMode);
  const voiceEnabled = ref<boolean>(initial.voiceEnabled);
  const voiceHotkey = ref<string>(initial.voiceHotkey);
  const voiceMode = ref<VoiceHotkeyMode>(initial.voiceMode);
  const voiceAutoSend = ref<boolean>(initial.voiceAutoSend);
  const uiZoom = ref<number>(initial.uiZoom);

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

  function persist() {
    try {
      const data: PersistedSettings = {
        serverUrl: serverUrl.value,
        authToken: authToken.value,
        theme: theme.value,
        themePreference: themePreference.value,
        themePreset: themePreset.value,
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
      };
      localStorage.setItem(STORAGE_KEY, JSON.stringify(data));
    } catch {
      // ignore storage failure
    }
  }

  applyTheme(theme.value, themePreset.value);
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

  watch(
    [
      serverUrl,
      authToken,
      theme,
      themePreference,
      themePreset,
      setupComplete,
      simulatedOffline,
      clientId,
      operatorName,
      sidebarCollapsed,
      activeProjectId,
      lastProjectId,
      lastSessionByProject,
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
    ],
    () => {
      persist();
    },
    { deep: true }
  );

  function setThemePreference(pref: ThemePreference) {
    themePreference.value = pref;
    theme.value = pref === 'system' ? detectDefaultTheme() : pref;
  }

  function setThemePreset(preset: ThemePresetId) {
    if (!VALID_PRESETS.has(preset)) return;
    themePreset.value = preset;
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

  function setServerUrl(url: string) {
    serverUrl.value = url.trim().replace(/\/+$/, '') || 'http://127.0.0.1:8420';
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

  return {
    serverUrl,
    authToken,
    theme,
    themePreference,
    themePreset,
    setThemePreference,
    setThemePreset,
    setupComplete,
    simulatedOffline,
    clientId,
    operatorName,
    sidebarCollapsed,
    activeProjectId,
    lastProjectId,
    lastSessionByProject,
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
    setProjectTabOrder,
    setFavoriteProjectIds,
    isProjectFavorite,
    toggleFavoriteProject,
    getSelectedSessionForProject,
    setSelectedSessionForProject,
    setLastWorkMode,
  };
});
