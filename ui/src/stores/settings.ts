import { defineStore } from 'pinia';
import { ref, watch } from 'vue';
import { generateUuidV7 } from '@/services/uuid7';
import { syncAndroidStatusBar } from '@/services/androidBridge';

export type ThemeMode = 'dark' | 'light';
export type ThemePreference = 'system' | 'dark' | 'light';
export type VoiceHotkeyMode = 'hold' | 'toggle';

interface PersistedSettings {
  serverUrl: string;
  authToken: string;
  theme: ThemeMode;
  themePreference?: ThemePreference;
  setupComplete: boolean;
  simulatedOffline: boolean;
  clientId: string;
  operatorName: string;
  sidebarCollapsed: boolean;
  activeProjectId: string | null;
  lastProjectId?: string | null;
  pinnedProjectTabs: boolean;
  projectTabOrder: string[];
  favoriteProjectIds: string[];
  spawnYoloMode: boolean;
  voiceHotkey: string;
  voiceMode: VoiceHotkeyMode;
  voiceAutoSend: boolean;
}

const STORAGE_KEY = 'auto_entity_settings_v1';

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
    setupComplete: false,
    simulatedOffline: false,
    clientId: defaultClient,
    operatorName: 'operator',
    sidebarCollapsed: false,
    activeProjectId: null,
    lastProjectId: null,
    pinnedProjectTabs: true,
    projectTabOrder: [],
    favoriteProjectIds: [],
    spawnYoloMode: false,
    voiceHotkey: 'Alt+Space',
    voiceMode: 'hold',
    voiceAutoSend: false,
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
    return {
      ...defaults,
      ...parsed,
      serverUrl: parsed.serverUrl?.trim() || defaults.serverUrl,
      clientId: parsed.clientId?.trim() || defaults.clientId,
      theme: resolvedTheme,
      themePreference: pref,
      pinnedProjectTabs:
        parsed.pinnedProjectTabs === undefined ? true : Boolean(parsed.pinnedProjectTabs),
      projectTabOrder: Array.isArray(parsed.projectTabOrder)
        ? parsed.projectTabOrder.filter((id): id is string => typeof id === 'string')
        : [],
      favoriteProjectIds: Array.isArray(parsed.favoriteProjectIds)
        ? parsed.favoriteProjectIds.filter((id): id is string => typeof id === 'string')
        : [],
      spawnYoloMode: Boolean(parsed.spawnYoloMode),
      voiceHotkey: parsed.voiceHotkey?.trim() || defaults.voiceHotkey,
      voiceMode: parsed.voiceMode === 'toggle' ? 'toggle' : 'hold',
      voiceAutoSend: Boolean(parsed.voiceAutoSend),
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
  const setupComplete = ref<boolean>(initial.setupComplete);
  const simulatedOffline = ref<boolean>(false);
  const clientId = ref<string>(initial.clientId);
  const operatorName = ref<string>(initial.operatorName);
  const sidebarCollapsed = ref<boolean>(initial.sidebarCollapsed);
  const activeProjectId = ref<string | null>(initial.activeProjectId ?? null);
  const lastProjectId = ref<string | null>(initial.lastProjectId ?? null);
  const pinnedProjectTabs = ref<boolean>(initial.pinnedProjectTabs);
  const projectTabOrder = ref<string[]>(initial.projectTabOrder);
  const favoriteProjectIds = ref<string[]>(initial.favoriteProjectIds);
  const spawnYoloMode = ref<boolean>(initial.spawnYoloMode);
  const voiceHotkey = ref<string>(initial.voiceHotkey);
  const voiceMode = ref<VoiceHotkeyMode>(initial.voiceMode);
  const voiceAutoSend = ref<boolean>(initial.voiceAutoSend);

  function applyTheme(mode: ThemeMode) {
    if (typeof document !== 'undefined') {
      document.documentElement.setAttribute('data-theme', mode);
      const meta = document.querySelector('meta[name="theme-color"]');
      if (meta) {
        meta.setAttribute('content', mode === 'dark' ? '#090B10' : '#F5F6F9');
      }
    }
    syncAndroidStatusBar(mode);
  }

  function persist() {
    try {
      const data: PersistedSettings = {
        serverUrl: serverUrl.value,
        authToken: authToken.value,
        theme: theme.value,
        themePreference: themePreference.value,
        setupComplete: setupComplete.value,
        simulatedOffline: simulatedOffline.value,
        clientId: clientId.value,
        operatorName: operatorName.value,
        sidebarCollapsed: sidebarCollapsed.value,
        activeProjectId: activeProjectId.value,
        lastProjectId: lastProjectId.value,
        pinnedProjectTabs: pinnedProjectTabs.value,
        projectTabOrder: projectTabOrder.value,
        favoriteProjectIds: favoriteProjectIds.value,
        spawnYoloMode: spawnYoloMode.value,
        voiceHotkey: voiceHotkey.value,
        voiceMode: voiceMode.value,
        voiceAutoSend: voiceAutoSend.value,
      };
      localStorage.setItem(STORAGE_KEY, JSON.stringify(data));
    } catch {
      // ignore storage failure
    }
  }

  applyTheme(theme.value);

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

  watch(theme, (t) => {
    applyTheme(t);
  });

  watch(
    [
      serverUrl,
      authToken,
      theme,
      themePreference,
      setupComplete,
      simulatedOffline,
      clientId,
      operatorName,
      sidebarCollapsed,
      activeProjectId,
      lastProjectId,
      pinnedProjectTabs,
      projectTabOrder,
      favoriteProjectIds,
      spawnYoloMode,
      voiceHotkey,
      voiceMode,
      voiceAutoSend,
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

  return {
    serverUrl,
    authToken,
    theme,
    themePreference,
    setThemePreference,
    setupComplete,
    simulatedOffline,
    clientId,
    operatorName,
    sidebarCollapsed,
    activeProjectId,
    lastProjectId,
    pinnedProjectTabs,
    projectTabOrder,
    favoriteProjectIds,
    spawnYoloMode,
    voiceHotkey,
    voiceMode,
    voiceAutoSend,
    applyTheme,
    toggleTheme,
    setSimulatedOffline,
    toggleSimulatedOffline,
    setServerUrl,
    setProjectTabOrder,
    setFavoriteProjectIds,
    isProjectFavorite,
    toggleFavoriteProject,
  };
});
