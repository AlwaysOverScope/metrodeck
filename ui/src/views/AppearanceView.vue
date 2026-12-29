<script setup lang="ts">
import { computed, onMounted } from 'vue';
import {
  EXPORT_THEME_PRESET_OPTIONS,
  FILE_OPEN_EDITOR_OPTIONS,
  MONO_FONT_OPTIONS,
  NOTIFICATION_CHIME_OPTIONS,
  THEME_PRESET_OPTIONS,
  UI_FONT_OPTIONS,
  useSettingsStore,
  type ExportThemeMode,
  type ExportThemePresetId,
  type NotificationChimeId,
} from '@/stores/settings';
import { buildBoardSvgMarkup, type ExportBoardState } from '@/utils/canvasPdfExport';
import { resolveMarkdownExportPalette } from '@/utils/exportThemes';
import {
  deliverUserNotification,
  requestBrowserNotificationPermissionIfNeeded,
} from '@/services/desktopNotifications';
import { playNotificationChime } from '@/utils/notificationChime';
import AeThemePicker from '@/components/AeThemePicker.vue';
import AeBrandLogo from '@/components/AeBrandLogo.vue';

const settings = useSettingsStore();

onMounted(() => {
  settings.ensureAllPreviewFontsLoaded();
});

const activePreset = computed(
  () =>
    THEME_PRESET_OPTIONS.find((p) => p.id === settings.themePreset) ??
    THEME_PRESET_OPTIONS[0]
);

const activeUiFont = computed(
  () => UI_FONT_OPTIONS.find((f) => f.id === settings.uiFont) ?? UI_FONT_OPTIONS[0]
);

const activeMonoFont = computed(
  () => MONO_FONT_OPTIONS.find((f) => f.id === settings.monoFont) ?? MONO_FONT_OPTIONS[0]
);

const activeFileEditor = computed(
  () =>
    FILE_OPEN_EDITOR_OPTIONS.find((e) => e.id === settings.fileOpenEditor) ??
    FILE_OPEN_EDITOR_OPTIONS[0]
);

const activeNotificationChime = computed(
  () =>
    NOTIFICATION_CHIME_OPTIONS.find((c) => c.id === settings.notificationChimeSound) ??
    NOTIFICATION_CHIME_OPTIONS[0]
);

const notificationVolumePct = computed(() =>
  Math.round(settings.notificationChimeVolume * 100)
);

function selectNotificationChime(id: NotificationChimeId) {
  settings.setNotificationChimeSound(id);
  if (id !== 'none') {
    settings.notificationChimeEnabled = true;
    void playNotificationChime(id, settings.notificationChimeVolume, 'done');
  }
}

function onVolumeInput(ev: Event) {
  const val = Number((ev.target as HTMLInputElement).value);
  settings.setNotificationChimeVolume(val / 100);
}

function previewCurrentChime() {
  void playNotificationChime(
    settings.notificationChimeSound,
    settings.notificationChimeVolume,
    'attention'
  );
}

async function sendTestNotification() {
  await requestBrowserNotificationPermissionIfNeeded();
  await deliverUserNotification({
    title: 'MetroDeck Test Notification',
    body: 'Agents can alert you here when work finishes or attention is needed.',
    level: 'done',
    tag: 'metrodeck-test-notification',
    forceOs: true,
    preferences: {
      notificationsEnabled: settings.notificationsEnabled,
      notifyWhenFocused: settings.notifyWhenFocused,
      notificationChimeEnabled: settings.notificationChimeEnabled,
      notificationChimeSound: settings.notificationChimeSound,
      notificationChimeVolume: settings.notificationChimeVolume,
    },
  });
}

const activeExportPreset = computed(
  () =>
    EXPORT_THEME_PRESET_OPTIONS.find((p) => p.id === settings.exportThemePreset) ??
    EXPORT_THEME_PRESET_OPTIONS[0]
);

const exportModeOptions: Array<{ id: ExportThemeMode; label: string }> = [
  { id: 'light', label: 'Light' },
  { id: 'dark', label: 'Dark' },
  { id: 'match-app', label: 'Match App' },
];

const SAMPLE_PREVIEW_BOARD: ExportBoardState = {
  version: 1,
  nodes: [
    {
      id: 'pv-sec',
      type: 'section',
      x: 16,
      y: 16,
      w: 500,
      h: 225,
      text: 'Replication Pipeline',
      color: 'sky',
    },
    {
      id: 'pv-gw',
      type: 'shape',
      x: 40,
      y: 66,
      w: 138,
      h: 64,
      text: 'Spoke PoP',
      color: 'sky',
      shape: 'rect',
    },
    {
      id: 'pv-db',
      type: 'shape',
      x: 232,
      y: 62,
      w: 134,
      h: 72,
      text: 'Hub Primary',
      color: 'emerald',
      shape: 'database',
    },
    {
      id: 'pv-note',
      type: 'sticky',
      x: 386,
      y: 62,
      w: 112,
      h: 78,
      text: 'Target RTT\n< 50ms p95',
      color: 'amber',
    },
    {
      id: 'pv-alert',
      type: 'shape',
      x: 146,
      y: 164,
      w: 170,
      h: 52,
      text: 'Audit & Telemetry',
      color: 'violet',
      shape: 'pill',
    },
  ],
  connectors: [
    {
      id: 'pv-c1',
      fromId: 'pv-gw',
      toId: 'pv-db',
      label: 'gRPC',
      color: 'sky',
      direction: 'forward',
      fromAnchor: 'right',
      toAnchor: 'left',
    },
    {
      id: 'pv-c2',
      fromId: 'pv-db',
      toId: 'pv-alert',
      color: 'emerald',
      direction: 'both',
      fromAnchor: 'bottom',
      toAnchor: 'top',
    },
  ],
  strokes: [],
};

const exportDiagramPreviewSvg = computed(() => {
  const { svg } = buildBoardSvgMarkup(SAMPLE_PREVIEW_BOARD, {
    title: 'Architecture Diagram',
    theme: settings.resolvedExportThemeMode,
    preset: settings.exportThemePreset,
    exportedAt: 'Preview',
  });
  return svg;
});

const exportMarkdownPreview = computed(() =>
  resolveMarkdownExportPalette(settings.resolvedExportThemeMode, settings.exportThemePreset).hex
);

function selectExportPreset(id: ExportThemePresetId) {
  settings.setExportThemePreset(id);
}

const isDefaultTheme = computed(
  () =>
    settings.themePreset === 'oled-ink' &&
    settings.themePreference === 'system' &&
    settings.uiFont === 'inter' &&
    settings.monoFont === 'jetbrains-mono' &&
    settings.exportThemeMode === 'light' &&
    settings.exportThemePreset === 'porcelain'
);

function resetToDefault() {
  settings.setThemePreset('oled-ink');
  settings.setThemePreference('system');
  settings.setUiFont('inter');
  settings.setMonoFont('jetbrains-mono');
  settings.setExportThemeMode('light');
  settings.setExportThemePreset('porcelain');
}
</script>

<template>
  <div class="ae-page appearance-page">
    <header class="ae-page-header">
      <div>
        <h1 class="ae-page-title">Appearance</h1>
        <p class="ae-page-subtitle">
          Choose your color system and light/dark mode. <strong>OLED Ink</strong> is the default MetroDeck theme, tuned for low-glare readability.
        </p>
      </div>
      <div class="ae-row">
        <button
          v-if="!isDefaultTheme"
          type="button"
          class="ae-btn ae-btn--secondary ae-btn--sm"
          @click="resetToDefault"
        >
          Reset to Default (OLED Ink)
        </button>
      </div>
    </header>

    <!-- Active Color System Summary -->
    <section class="ae-card active-banner">
      <div class="active-banner__brand">
        <AeBrandLogo :size="40" />
        <div>
          <div class="active-banner__eyebrow">Active Color System</div>
          <div class="active-banner__title">
            <span>{{ activePreset.name }}</span>
            <span v-if="activePreset.id === 'oled-ink'" class="ae-pill ae-pill--accent">Default</span>
            <span class="ae-pill ae-pill--slate mono">
              {{ settings.theme === 'dark' ? 'Dark' : 'Light' }}
              <template v-if="settings.themePreference === 'system'"> · System</template>
            </span>
          </div>
          <p class="active-banner__desc">{{ activePreset.tagline }}</p>
        </div>
      </div>

      <div class="active-banner__swatches" aria-label="Active palette swatches">
        <div
          v-for="(swatch, idx) in activePreset.swatches"
          :key="idx"
          class="swatch-chip"
        >
          <span class="swatch-chip__dot" :style="{ background: swatch }" />
          <span class="mono swatch-chip__hex">{{ swatch }}</span>
        </div>
      </div>
    </section>

    <!-- Full Theme & Mode Selector -->
    <section class="ae-card picker-section">
      <div class="section-head">
        <h2>Theme &amp; Color Mode</h2>
        <span class="section-hint">Applied instantly across Desktop, Web, and Mobile</span>
      </div>
      <AeThemePicker />
    </section>

    <!-- PDF & PNG Export Appearance -->
    <section class="ae-card picker-section" data-testid="export-appearance-section">
      <div class="section-head">
        <h2>PDF &amp; PNG Export Colors</h2>
        <span class="section-hint mono">
          {{ activeExportPreset.name }} ·
          {{ settings.resolvedExportThemeMode === 'dark' ? 'Dark' : 'Light' }}
          <template v-if="settings.exportThemeMode === 'match-app'"> (Match App)</template>
        </span>
      </div>

      <div class="export-mode-row">
        <div class="export-mode-copy">
          <span class="font-group__title">Export Color Mode</span>
          <span class="font-group__hint">
            Applies to Spatial Canvas diagram PDFs/PNGs and exported Markdown note PDFs
          </span>
        </div>
        <div class="export-mode-pills" role="radiogroup" aria-label="Export color mode">
          <button
            v-for="opt in exportModeOptions"
            :key="opt.id"
            type="button"
            role="radio"
            class="export-mode-pill"
            :class="{ 'export-mode-pill--active': settings.exportThemeMode === opt.id }"
            :aria-checked="settings.exportThemeMode === opt.id"
            :data-testid="`export-mode-${opt.id}`"
            @click="settings.setExportThemeMode(opt.id)"
          >
            {{ opt.label }}
          </button>
        </div>
      </div>

      <div class="export-preset-grid" role="radiogroup" aria-label="Export color preset">
        <button
          v-for="preset in EXPORT_THEME_PRESET_OPTIONS"
          :key="preset.id"
          type="button"
          role="radio"
          class="export-preset-card"
          :class="{ 'export-preset-card--active': settings.exportThemePreset === preset.id }"
          :aria-checked="settings.exportThemePreset === preset.id"
          :data-testid="`export-preset-${preset.id}`"
          @click="selectExportPreset(preset.id)"
        >
          <div class="export-preset-card__top">
            <span class="export-preset-swatches" aria-hidden="true">
              <span
                v-for="(hex, idx) in settings.resolvedExportThemeMode === 'dark'
                  ? preset.darkSwatches
                  : preset.lightSwatches"
                :key="idx"
                class="export-preset-dot"
                :style="{ background: hex }"
              />
            </span>
            <span v-if="preset.badge" class="font-card__badge">{{ preset.badge }}</span>
            <span
              v-if="settings.exportThemePreset === preset.id"
              class="font-card__check"
              aria-hidden="true"
            >
              <svg viewBox="0 0 16 16" width="13" height="13" fill="none">
                <path
                  d="M3.5 8.5 6.5 11.5 12.5 4.5"
                  stroke="currentColor"
                  stroke-width="1.8"
                  stroke-linecap="round"
                  stroke-linejoin="round"
                />
              </svg>
            </span>
          </div>
          <div class="font-card__name">{{ preset.name }}</div>
          <div class="font-card__tagline">{{ preset.tagline }}</div>
        </button>
      </div>

      <!-- Live WYSIWYG Export Previews -->
      <div class="export-preview-grid" data-testid="export-appearance-preview">
        <div class="export-preview-tile">
          <div class="export-preview-tile__head">
            <span class="preview-tile__label">Diagram Export Preview</span>
            <span class="export-preview-badge mono">PDF · PNG 2x</span>
          </div>
          <div
            class="export-diagram-frame"
            data-testid="export-preview-diagram"
            :style="{
              background: exportMarkdownPreview.pageBg,
              borderColor: exportMarkdownPreview.borderLight,
            }"
            v-html="exportDiagramPreviewSvg"
          />
        </div>

        <div class="export-preview-tile">
          <div class="export-preview-tile__head">
            <span class="preview-tile__label">Markdown Note Preview</span>
            <span class="export-preview-badge mono">PDF</span>
          </div>
          <div
            class="export-md-sheet"
            data-testid="export-preview-markdown"
            :style="{
              background: exportMarkdownPreview.pageBg,
              color: exportMarkdownPreview.textBody,
              borderColor: exportMarkdownPreview.borderLight,
            }"
          >
            <div
              class="export-md-sheet__title"
              :style="{
                color: exportMarkdownPreview.textPrimary,
                borderBottomColor: exportMarkdownPreview.border,
              }"
            >
              <span>Replication Spec</span>
              <span class="export-md-sheet__meta" :style="{ color: exportMarkdownPreview.textMuted }">
                Exported · MetroDeck
              </span>
            </div>
            <p class="export-md-sheet__p" :style="{ color: exportMarkdownPreview.textBody }">
              Controls <strong :style="{ color: exportMarkdownPreview.textPrimary }">global HA</strong>
              via
              <code
                class="export-md-sheet__code mono"
                :style="{
                  background: exportMarkdownPreview.codePillBg,
                  color: exportMarkdownPreview.codeText,
                }"
              >
                global-registry
              </code>
              and links to
              <span class="export-md-sheet__link" :style="{ color: exportMarkdownPreview.link }">
                Runbook
              </span>.
            </p>
            <div
              class="export-md-sheet__quote"
              :style="{
                background: exportMarkdownPreview.quoteBg,
                borderLeftColor: exportMarkdownPreview.quoteBar,
                color: exportMarkdownPreview.textMuted,
              }"
            >
              Keep control plane authoritative across PoPs.
            </div>
            <div
              class="export-md-sheet__table"
              :style="{ borderColor: exportMarkdownPreview.border }"
            >
              <div
                class="export-md-sheet__tr export-md-sheet__tr--head"
                :style="{
                  background: exportMarkdownPreview.tableHeaderBg,
                  color: exportMarkdownPreview.textPrimary,
                  borderBottomColor: exportMarkdownPreview.border,
                }"
              >
                <span>Domain</span>
                <span>Writer</span>
                <span>Sync</span>
              </div>
              <div
                class="export-md-sheet__tr"
                :style="{ borderBottomColor: exportMarkdownPreview.borderLight }"
              >
                <span>Observed VMs</span>
                <span>Regional PoP</span>
                <strong :style="{ color: exportMarkdownPreview.textPrimary }">Yes</strong>
              </div>
              <div
                class="export-md-sheet__tr"
                :style="{ background: exportMarkdownPreview.tableZebraBg }"
              >
                <span>Entitlements</span>
                <span>Global HA</span>
                <strong :style="{ color: exportMarkdownPreview.textPrimary }">No</strong>
              </div>
            </div>
            <div class="export-md-sheet__tasks">
              <div class="export-md-sheet__task">
                <span
                  class="export-md-sheet__box"
                  :style="{
                    background: exportMarkdownPreview.checkFill,
                    borderColor: exportMarkdownPreview.checkFill,
                    color: exportMarkdownPreview.checkMark,
                  }"
                >
                  <svg viewBox="0 0 12 12" width="9" height="9" fill="none" aria-hidden="true">
                    <path
                      d="M2.5 6.3 5 8.8 9.6 3.5"
                      stroke="currentColor"
                      stroke-width="1.8"
                      stroke-linecap="round"
                      stroke-linejoin="round"
                    />
                  </svg>
                </span>
                <span :style="{ color: exportMarkdownPreview.textMuted }">Verify batching SLA</span>
              </div>
              <div class="export-md-sheet__task">
                <span
                  class="export-md-sheet__box"
                  :style="{
                    background: exportMarkdownPreview.pageBg,
                    borderColor: exportMarkdownPreview.checkStroke,
                  }"
                />
                <span>Audit failover drill</span>
              </div>
            </div>
            <div
              class="export-md-sheet__foot"
              :style="{
                color: exportMarkdownPreview.textSubtle,
                borderTopColor: exportMarkdownPreview.borderLight,
              }"
            >
              <span>Replication Spec</span>
              <span>Page 1 of 1</span>
            </div>
          </div>
        </div>
      </div>
    </section>

    <!-- Typography & Fonts -->
    <section class="ae-card picker-section">
      <div class="section-head">
        <h2>Typography &amp; Fonts</h2>
        <span class="section-hint mono">
          {{ activeUiFont.name }} · {{ activeMonoFont.name }}
        </span>
      </div>

      <div class="font-group">
        <div class="font-group__head">
          <span class="font-group__title">Interface &amp; Chat Font</span>
          <span class="font-group__hint">
            Choose a clean sans, editorial serif, or switch the whole workspace to Terminal Mono
          </span>
        </div>
        <div class="font-grid" role="radiogroup" aria-label="Interface and chat font">
          <button
            v-for="font in UI_FONT_OPTIONS"
            :key="font.id"
            type="button"
            role="radio"
            class="font-card"
            :class="{ 'font-card--active': settings.uiFont === font.id }"
            :aria-checked="settings.uiFont === font.id"
            @click="settings.setUiFont(font.id)"
          >
            <div class="font-card__top">
              <span
                class="font-card__glyph"
                :style="{
                  fontFamily:
                    font.id === 'terminal-mono' ? settings.resolvedMonoFontStack : font.stack,
                }"
              >
                {{ font.id === 'terminal-mono' ? '>_Aa' : 'Aa' }}
              </span>
              <span v-if="font.badge" class="font-card__badge">{{ font.badge }}</span>
              <span v-if="settings.uiFont === font.id" class="font-card__check" aria-hidden="true">
                <svg viewBox="0 0 16 16" width="13" height="13" fill="none">
                  <path
                    d="M3.5 8.5 6.5 11.5 12.5 4.5"
                    stroke="currentColor"
                    stroke-width="1.8"
                    stroke-linecap="round"
                    stroke-linejoin="round"
                  />
                </svg>
              </span>
            </div>
            <div class="font-card__name">{{ font.name }}</div>
            <div
              class="font-card__sample"
              :style="{
                fontFamily:
                  font.id === 'terminal-mono' ? settings.resolvedMonoFontStack : font.stack,
              }"
            >
              Inspecting 5 parallel audit sessions across homelab.
            </div>
            <div class="font-card__tagline">{{ font.tagline }}</div>
          </button>
        </div>
      </div>

      <div class="font-group">
        <div class="font-group__head">
          <span class="font-group__title">Code &amp; Terminal Font</span>
          <span class="font-group__hint">
            Used for inline code, code blocks, interactive/VM terminals, and Terminal Mono UI mode
          </span>
        </div>
        <div class="font-grid" role="radiogroup" aria-label="Code and terminal monospace font">
          <button
            v-for="font in MONO_FONT_OPTIONS"
            :key="font.id"
            type="button"
            role="radio"
            class="font-card"
            :class="{ 'font-card--active': settings.monoFont === font.id }"
            :aria-checked="settings.monoFont === font.id"
            @click="settings.setMonoFont(font.id)"
          >
            <div class="font-card__top">
              <span class="font-card__glyph font-card__glyph--mono" :style="{ fontFamily: font.stack }">
                0x2A
              </span>
              <span v-if="font.id === 'jetbrains-mono'" class="font-card__badge">Default</span>
              <span v-if="settings.monoFont === font.id" class="font-card__check" aria-hidden="true">
                <svg viewBox="0 0 16 16" width="13" height="13" fill="none">
                  <path
                    d="M3.5 8.5 6.5 11.5 12.5 4.5"
                    stroke="currentColor"
                    stroke-width="1.8"
                    stroke-linecap="round"
                    stroke-linejoin="round"
                  />
                </svg>
              </span>
            </div>
            <div class="font-card__name">{{ font.name }}</div>
            <div class="font-card__sample font-card__sample--mono" :style="{ fontFamily: font.stack }">
              fn sync(id: &amp;str) -&gt; Result&lt;()&gt;
            </div>
            <div class="font-card__tagline">{{ font.tagline }}</div>
          </button>
        </div>
      </div>
    </section>

    <!-- Navigation & Layout Preferences -->
    <section class="ae-card picker-section">
      <div class="section-head">
        <h2>Navigation &amp; Lists</h2>
        <span class="section-hint">How projects and sessions are arranged</span>
      </div>

      <div class="layout-pref-row">
        <div class="layout-pref-copy">
          <div class="layout-pref-title">Compact Project Dropdown</div>
          <p class="layout-pref-desc">
            Hide the horizontal project tab bar and place a single project dropdown next to the top-left Work / Settings switch.
          </p>
        </div>

        <div class="ae-segmented" role="group" aria-label="Project switcher layout">
          <button
            type="button"
            class="ae-segmented__btn"
            :class="{ 'ae-segmented__btn--active': settings.projectSwitcherMode === 'tabs' }"
            @click="settings.setProjectSwitcherMode('tabs')"
          >
            Tab Bar
          </button>
          <button
            type="button"
            class="ae-segmented__btn"
            :class="{ 'ae-segmented__btn--active': settings.projectSwitcherMode === 'dropdown' }"
            @click="settings.setProjectSwitcherMode('dropdown')"
          >
            Compact Dropdown
          </button>
        </div>
      </div>

      <div class="layout-pref-row">
        <div class="layout-pref-copy">
          <div class="layout-pref-title">Session List Order</div>
          <p class="layout-pref-desc">
            Keep each session in the slot it first appeared in, or let the list reorder itself so
            whatever needs attention floats to the top. Status stays visible either way — every
            row carries a coloured dot and a state label.
          </p>
        </div>

        <div class="ae-segmented" role="group" aria-label="Session list order">
          <button
            type="button"
            class="ae-segmented__btn"
            :class="{ 'ae-segmented__btn--active': !settings.sortSessionsByStatus }"
            @click="settings.setSortSessionsByStatus(false)"
          >
            Keep In Place
          </button>
          <button
            type="button"
            class="ae-segmented__btn"
            :class="{ 'ae-segmented__btn--active': settings.sortSessionsByStatus }"
            @click="settings.setSortSessionsByStatus(true)"
          >
            Sort By Status
          </button>
        </div>
      </div>
    </section>

    <!-- File Links & Text Editor -->
    <section class="ae-card picker-section">
      <div class="section-head">
        <h2>File Links &amp; Text Editor</h2>
        <span class="section-hint mono">{{ activeFileEditor.name }}</span>
      </div>

      <p class="editor-pref-desc">
        Choose which text editor opens when you click a file path chip in agent messages, or switch to
        <strong>Copy Path</strong> to copy paths to your clipboard. Hold <kbd class="editor-kbd">Alt</kbd>
        while clicking any file link to copy its path anytime.
      </p>

      <div class="editor-grid" role="radiogroup" aria-label="File link click action and text editor">
        <button
          v-for="editor in FILE_OPEN_EDITOR_OPTIONS"
          :key="editor.id"
          type="button"
          role="radio"
          class="font-card editor-card"
          :class="{ 'font-card--active': settings.fileOpenEditor === editor.id }"
          :aria-checked="settings.fileOpenEditor === editor.id"
          @click="settings.setFileOpenEditor(editor.id)"
        >
          <div class="font-card__top">
            <span class="editor-card__icon" aria-hidden="true">
              <svg v-if="editor.id === 'copy-path'" viewBox="0 0 18 18" width="16" height="16" fill="none">
                <rect x="6" y="6" width="9" height="9" rx="1.8" stroke="currentColor" stroke-width="1.4" />
                <path
                  d="M4.5 12H3.8A1.8 1.8 0 0 1 2 10.2V3.8A1.8 1.8 0 0 1 3.8 2h6.4A1.8 1.8 0 0 1 12 3.8v.7"
                  stroke="currentColor"
                  stroke-width="1.4"
                  stroke-linecap="round"
                />
              </svg>
              <svg v-else viewBox="0 0 18 18" width="16" height="16" fill="none">
                <rect x="2" y="3" width="14" height="12" rx="2" stroke="currentColor" stroke-width="1.4" />
                <path
                  d="M6.2 7.2 4.5 9l1.7 1.8M11.8 7.2 13.5 9l-1.7 1.8M9.8 6.5 8.2 11.5"
                  stroke="currentColor"
                  stroke-width="1.35"
                  stroke-linecap="round"
                  stroke-linejoin="round"
                />
              </svg>
            </span>
            <span v-if="editor.badge" class="font-card__badge">{{ editor.badge }}</span>
            <span v-else-if="editor.scheme" class="font-card__badge mono">{{ editor.scheme }}://</span>
            <span v-else class="font-card__badge">Clipboard</span>
            <span v-if="settings.fileOpenEditor === editor.id" class="font-card__check" aria-hidden="true">
              <svg viewBox="0 0 16 16" width="13" height="13" fill="none">
                <path
                  d="M3.5 8.5 6.5 11.5 12.5 4.5"
                  stroke="currentColor"
                  stroke-width="1.8"
                  stroke-linecap="round"
                  stroke-linejoin="round"
                />
              </svg>
            </span>
          </div>
          <div class="font-card__name">{{ editor.name }}</div>
          <div class="font-card__tagline">{{ editor.tagline }}</div>
        </button>
      </div>
    </section>

    <!-- Notifications & Chime -->
    <section class="ae-card picker-section">
      <div class="section-head">
        <h2>Notifications &amp; Chime</h2>
        <span class="section-hint mono">
          {{ settings.notificationsEnabled ? activeNotificationChime.name : 'Muted' }}
        </span>
      </div>

      <p class="editor-pref-desc">
        Receive native desktop and mobile alerts with a configurable chime whenever an agent calls
        <code class="mono">notify_user</code> to report finished work or request attention.
      </p>

      <div class="notif-toggles">
        <label class="notif-toggle-row">
          <input v-model="settings.notificationsEnabled" type="checkbox" />
          <span>Enable desktop &amp; mobile notifications</span>
        </label>
        <label class="notif-toggle-row">
          <input
            v-model="settings.notifyWhenFocused"
            type="checkbox"
            :disabled="!settings.notificationsEnabled"
          />
          <span>Also show OS banner while MetroDeck is focused</span>
        </label>
        <label class="notif-toggle-row">
          <input v-model="settings.notificationChimeEnabled" type="checkbox" />
          <span>Play notification chime</span>
        </label>
      </div>

      <div
        class="editor-grid"
        role="radiogroup"
        aria-label="Notification chime preset"
      >
        <button
          v-for="chime in NOTIFICATION_CHIME_OPTIONS"
          :key="chime.id"
          type="button"
          role="radio"
          class="font-card editor-card"
          :class="{ 'font-card--active': settings.notificationChimeSound === chime.id }"
          :aria-checked="settings.notificationChimeSound === chime.id"
          @click="selectNotificationChime(chime.id)"
        >
          <div class="font-card__top">
            <span class="editor-card__icon" aria-hidden="true">
              <svg v-if="chime.id === 'none'" viewBox="0 0 18 18" width="16" height="16" fill="none">
                <path
                  d="M3 7h3l4-3v10l-4-3H3V7ZM13 7l3 4m0-4-3 4"
                  stroke="currentColor"
                  stroke-width="1.4"
                  stroke-linecap="round"
                  stroke-linejoin="round"
                />
              </svg>
              <svg v-else viewBox="0 0 18 18" width="16" height="16" fill="none">
                <path
                  d="M9 2.5a4 4 0 0 0-4 4v2.6c0 .7-.3 1.4-.8 1.9L3.3 12h11.4l-.9-1a2.7 2.7 0 0 1-.8-1.9V6.5a4 4 0 0 0-4-4ZM7.3 14.2a1.9 1.9 0 0 0 3.4 0"
                  stroke="currentColor"
                  stroke-width="1.4"
                  stroke-linecap="round"
                  stroke-linejoin="round"
                />
              </svg>
            </span>
            <span v-if="chime.badge" class="font-card__badge">{{ chime.badge }}</span>
            <span
              v-if="settings.notificationChimeSound === chime.id"
              class="font-card__check"
              aria-hidden="true"
            >
              <svg viewBox="0 0 16 16" width="13" height="13" fill="none">
                <path
                  d="M3.5 8.5 6.5 11.5 12.5 4.5"
                  stroke="currentColor"
                  stroke-width="1.8"
                  stroke-linecap="round"
                  stroke-linejoin="round"
                />
              </svg>
            </span>
          </div>
          <div class="font-card__name">{{ chime.name }}</div>
          <div class="font-card__tagline">{{ chime.tagline }}</div>
        </button>
      </div>

      <div class="notif-controls-row">
        <label class="notif-volume-field">
          <span class="notif-volume-label">
            Chime Volume <strong class="mono">{{ notificationVolumePct }}%</strong>
          </span>
          <input
            type="range"
            min="0"
            max="100"
            step="5"
            class="notif-volume-slider"
            :value="notificationVolumePct"
            :disabled="!settings.notificationChimeEnabled || settings.notificationChimeSound === 'none'"
            @input="onVolumeInput"
          />
        </label>
        <div class="notif-test-actions">
          <button
            type="button"
            class="ae-btn ae-btn--ghost ae-btn--sm"
            :disabled="settings.notificationChimeSound === 'none'"
            @click="previewCurrentChime"
          >
            Preview Chime
          </button>
          <button
            type="button"
            class="ae-btn ae-btn--secondary ae-btn--sm"
            @click="sendTestNotification"
          >
            Send Test Notification
          </button>
        </div>
      </div>
    </section>

    <!-- Live Component & Brand Preview -->
    <section class="ae-card preview-section">
      <div class="section-head">
        <h2>Live Surface Preview</h2>
        <span class="section-hint mono">tokens.css · {{ settings.themePreset }} / {{ settings.theme }}</span>
      </div>

      <div class="preview-grid">
        <div class="preview-tile">
          <div class="preview-tile__label">Brand &amp; Actions</div>
          <div class="preview-brand-row">
            <AeBrandLogo :size="28" />
            <span class="preview-wordmark">METRODECK</span>
            <span class="ae-pill ae-pill--emerald">Online</span>
          </div>
          <div class="preview-actions">
            <button type="button" class="ae-btn ae-btn--primary ae-btn--sm">Primary Action</button>
            <button type="button" class="ae-btn ae-btn--secondary ae-btn--sm">Secondary</button>
            <button type="button" class="ae-btn ae-btn--ghost ae-btn--sm">Ghost</button>
          </div>
        </div>

        <div class="preview-tile">
          <div class="preview-tile__label">Telemetry &amp; Status Pills</div>
          <div class="preview-pills">
            <span class="ae-pill ae-pill--emerald">Healthy</span>
            <span class="ae-pill ae-pill--cyan">NetBird</span>
            <span class="ae-pill ae-pill--accent">Tailscale</span>
            <span class="ae-pill ae-pill--amber">Needs Input</span>
            <span class="ae-pill ae-pill--rose">Alert</span>
          </div>
          <div class="preview-terminal mono">
            <span class="term-prompt">$</span> metrodeck-daemon --bind 0.0.0.0:8420
            <span class="term-ok">READY</span>
          </div>
        </div>
      </div>
    </section>
  </div>
</template>

<style scoped>
.appearance-page {
  max-width: 960px;
  width: 100%;
  margin: 0 auto;
  display: flex;
  flex-direction: column;
  gap: 16px;
}

.active-banner {
  padding: 18px 20px;
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 16px;
  flex-wrap: wrap;
}

.active-banner__brand {
  display: flex;
  align-items: center;
  gap: 14px;
}

.active-banner__eyebrow {
  font-size: 11px;
  font-weight: 600;
  text-transform: uppercase;
  letter-spacing: 0.08em;
  color: var(--ae-text-muted);
}

.active-banner__title {
  display: flex;
  align-items: center;
  gap: 8px;
  flex-wrap: wrap;
  font-size: 16px;
  font-weight: 650;
  color: var(--ae-text-primary);
  margin-top: 2px;
}

.active-banner__desc {
  margin: 4px 0 0;
  font-size: 12.5px;
  color: var(--ae-text-secondary);
}

.active-banner__swatches {
  display: flex;
  align-items: center;
  gap: 8px;
  flex-wrap: wrap;
}

.swatch-chip {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  padding: 5px 9px;
  border-radius: var(--ae-radius-sm);
  background: var(--ae-bg-sunken);
  border: 1px solid var(--ae-border-subtle);
}

.swatch-chip__dot {
  width: 11px;
  height: 11px;
  border-radius: 50%;
  border: 1px solid rgba(255, 255, 255, 0.2);
}

.swatch-chip__hex {
  font-size: 11px;
  color: var(--ae-text-secondary);
}

.picker-section,
.preview-section {
  padding: 18px 20px;
  display: flex;
  flex-direction: column;
  gap: 14px;
}

.section-head {
  display: flex;
  align-items: baseline;
  justify-content: space-between;
  gap: 10px;
  flex-wrap: wrap;
}

.layout-pref-row {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 16px;
  flex-wrap: wrap;
  padding: 12px 14px;
  border-radius: var(--ae-radius-sm);
  background: var(--ae-bg-sunken);
  border: 1px solid var(--ae-border-subtle);
}

.layout-pref-copy {
  display: flex;
  flex-direction: column;
  gap: 3px;
  min-width: 0;
  flex: 1 1 260px;
}

.layout-pref-title {
  font-size: 13.5px;
  font-weight: 600;
  color: var(--ae-text-primary);
}

.layout-pref-desc {
  margin: 0;
  font-size: 12px;
  line-height: 1.45;
  color: var(--ae-text-secondary);
}

.section-head h2 {
  margin: 0;
  font-size: 14.5px;
  font-weight: 620;
  color: var(--ae-text-primary);
}

.section-hint {
  font-size: 12px;
  color: var(--ae-text-muted);
}

.preview-grid {
  display: grid;
  grid-template-columns: repeat(auto-fit, minmax(260px, 1fr));
  gap: 12px;
}

.preview-tile {
  padding: 14px 16px;
  border-radius: var(--ae-radius-md);
  background: var(--ae-bg-sunken);
  border: 1px solid var(--ae-border-subtle);
  display: flex;
  flex-direction: column;
  gap: 12px;
}

.preview-tile__label {
  font-size: 11px;
  font-weight: 600;
  text-transform: uppercase;
  letter-spacing: 0.06em;
  color: var(--ae-text-muted);
}

.preview-brand-row {
  display: flex;
  align-items: center;
  gap: 10px;
}

.preview-wordmark {
  font-size: 13px;
  font-weight: 700;
  letter-spacing: 0.14em;
  color: var(--ae-text-primary);
}

.preview-actions,
.preview-pills {
  display: flex;
  align-items: center;
  gap: 8px;
  flex-wrap: wrap;
}

.preview-terminal {
  padding: 9px 11px;
  border-radius: var(--ae-radius-sm);
  background: var(--ae-term-bg);
  color: var(--ae-term-fg);
  border: 1px solid var(--ae-border-subtle);
  font-size: 11.5px;
  display: flex;
  align-items: center;
  gap: 8px;
  flex-wrap: wrap;
}

.term-prompt {
  color: var(--ae-accent-primary);
  font-weight: 700;
}

.term-ok {
  margin-left: auto;
  color: var(--ae-term-green);
  font-weight: 600;
}

.font-group {
  display: flex;
  flex-direction: column;
  gap: 10px;
}

.font-group + .font-group {
  padding-top: 6px;
  border-top: 1px solid var(--ae-border-subtle);
}

.font-group__head {
  display: flex;
  align-items: baseline;
  justify-content: space-between;
  gap: 10px;
  flex-wrap: wrap;
}

.font-group__title {
  font-size: 13px;
  font-weight: 600;
  color: var(--ae-text-primary);
}

.font-group__hint {
  font-size: 11.5px;
  color: var(--ae-text-muted);
}

.font-grid {
  display: grid;
  grid-template-columns: repeat(auto-fill, minmax(220px, 1fr));
  gap: 10px;
}

.font-card {
  display: flex;
  flex-direction: column;
  gap: 5px;
  padding: 12px 13px;
  text-align: left;
  border-radius: var(--ae-radius-md);
  border: 1px solid var(--ae-border-subtle);
  background: var(--ae-bg-sunken);
  color: var(--ae-text-primary);
  cursor: pointer;
  transition: border-color 140ms ease, background-color 140ms ease;
}

.font-card:hover {
  border-color: var(--ae-border-default);
  background: var(--ae-bg-surface-hover);
}

.font-card--active {
  border-color: var(--ae-accent-primary);
  background: color-mix(in srgb, var(--ae-accent-primary) 10%, var(--ae-bg-surface));
}

.font-card__top {
  display: flex;
  align-items: center;
  gap: 8px;
}

.font-card__glyph {
  font-size: 20px;
  font-weight: 600;
  line-height: 1.15;
  color: var(--ae-text-primary);
}

.font-card__glyph--mono {
  font-size: 16px;
}

.font-card__badge {
  font-size: 10px;
  font-weight: 600;
  padding: 2px 6px;
  border-radius: 999px;
  background: var(--ae-slate-bg);
  border: 1px solid var(--ae-slate-border);
  color: var(--ae-text-secondary);
}

.font-card__check {
  margin-left: auto;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  width: 20px;
  height: 20px;
  border-radius: 50%;
  background: var(--ae-accent-primary);
  color: var(--ae-text-inverse);
}

.font-card__name {
  font-size: 13px;
  font-weight: 600;
  color: var(--ae-text-primary);
  margin-top: 2px;
}

.font-card__sample {
  font-size: 12px;
  line-height: 1.45;
  color: var(--ae-text-secondary);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.font-card__sample--mono {
  font-size: 11.5px;
}

.font-card__tagline {
  font-size: 11px;
  color: var(--ae-text-muted);
  line-height: 1.35;
}

.editor-pref-desc {
  margin: 0;
  font-size: 12px;
  line-height: 1.5;
  color: var(--ae-text-secondary);
}

.editor-kbd {
  display: inline-block;
  padding: 1px 5px;
  border-radius: 4px;
  border: 1px solid var(--ae-border-default);
  background: var(--ae-bg-sunken);
  font-family: var(--ae-font-mono);
  font-size: 11px;
  color: var(--ae-text-primary);
}

.editor-grid {
  display: grid;
  grid-template-columns: repeat(auto-fill, minmax(210px, 1fr));
  gap: 10px;
}

.editor-card {
  gap: 6px;
}

.editor-card__icon {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  width: 28px;
  height: 28px;
  border-radius: var(--ae-radius-sm);
  background: var(--ae-bg-surface);
  border: 1px solid var(--ae-border-subtle);
  color: var(--ae-text-secondary);
  flex-shrink: 0;
}

.font-card--active .editor-card__icon {
  border-color: var(--ae-accent-border);
  background: var(--ae-accent-primary-soft);
  color: var(--ae-accent-primary);
}

.notif-toggles {
  display: flex;
  flex-direction: column;
  gap: 8px;
  margin-bottom: 12px;
}

.notif-toggle-row {
  display: inline-flex;
  align-items: center;
  gap: 9px;
  font-size: 13px;
  color: var(--ae-text-primary);
  cursor: pointer;
}

.notif-toggle-row input[type='checkbox'] {
  width: 15px;
  height: 15px;
  accent-color: var(--ae-accent-primary);
}

.notif-controls-row {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 14px;
  flex-wrap: wrap;
  margin-top: 12px;
  padding-top: 12px;
  border-top: 1px solid var(--ae-border-subtle);
}

.notif-volume-field {
  display: flex;
  flex-direction: column;
  gap: 6px;
  min-width: 200px;
  flex: 1 1 220px;
}

.notif-volume-label {
  display: flex;
  align-items: center;
  justify-content: space-between;
  font-size: 12px;
  color: var(--ae-text-secondary);
}

.notif-volume-slider {
  width: 100%;
  accent-color: var(--ae-accent-primary);
}

.notif-test-actions {
  display: flex;
  align-items: center;
  gap: 8px;
  flex-wrap: wrap;
}

/* PDF & PNG Export Appearance */
.export-mode-row {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 14px;
  flex-wrap: wrap;
  margin-bottom: 14px;
}

.export-mode-copy {
  display: flex;
  flex-direction: column;
  gap: 2px;
}

.export-mode-pills {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  padding: 3px;
  border-radius: var(--ae-radius-md);
  background: var(--ae-bg-subtle);
  border: 1px solid var(--ae-border-subtle);
}

.export-mode-pill {
  padding: 5px 12px;
  border: none;
  border-radius: calc(var(--ae-radius-md) - 3px);
  background: transparent;
  color: var(--ae-text-secondary);
  font-size: 12px;
  font-weight: 600;
  cursor: pointer;
  transition: background 0.14s ease, color 0.14s ease;
}

.export-mode-pill:hover {
  color: var(--ae-text-primary);
}

.export-mode-pill--active {
  background: var(--ae-accent-primary);
  color: #ffffff;
}

.export-preset-grid {
  display: grid;
  grid-template-columns: repeat(auto-fill, minmax(170px, 1fr));
  gap: 10px;
  margin-bottom: 16px;
}

.export-preset-card {
  display: flex;
  flex-direction: column;
  align-items: flex-start;
  gap: 5px;
  padding: 11px 12px;
  border-radius: var(--ae-radius-md);
  background: var(--ae-bg-subtle);
  border: 1px solid var(--ae-border-subtle);
  text-align: left;
  cursor: pointer;
  transition: border-color 0.15s ease, background 0.15s ease;
}

.export-preset-card:hover {
  border-color: var(--ae-border-strong);
  background: var(--ae-bg-elevated);
}

.export-preset-card--active {
  border-color: var(--ae-accent-primary);
  background: var(--ae-bg-elevated);
  box-shadow: 0 0 0 1px var(--ae-accent-primary);
}

.export-preset-card__top {
  width: 100%;
  display: flex;
  align-items: center;
  gap: 6px;
}

.export-preset-swatches {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  margin-right: auto;
}

.export-preset-dot {
  width: 13px;
  height: 13px;
  border-radius: 999px;
  border: 1px solid rgba(128, 128, 128, 0.35);
}

.export-preview-grid {
  display: grid;
  grid-template-columns: repeat(auto-fit, minmax(300px, 1fr));
  gap: 14px;
  padding-top: 14px;
  border-top: 1px solid var(--ae-border-subtle);
}

.export-preview-tile {
  display: flex;
  flex-direction: column;
  gap: 8px;
}

.export-preview-tile__head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
}

.export-preview-badge {
  font-size: 10.5px;
  padding: 2px 7px;
  border-radius: 999px;
  background: var(--ae-bg-subtle);
  border: 1px solid var(--ae-border-subtle);
  color: var(--ae-text-muted);
}

.export-diagram-frame {
  border: 1px solid var(--ae-border-default);
  border-radius: var(--ae-radius-md);
  overflow: hidden;
  padding: 4px;
  min-height: 224px;
  display: flex;
  align-items: center;
  justify-content: center;
}

.export-diagram-frame :deep(svg) {
  width: 100%;
  height: auto;
  display: block;
  max-height: 250px;
}

.export-md-sheet {
  border: 1px solid var(--ae-border-default);
  border-radius: var(--ae-radius-md);
  padding: 13px 15px 10px;
  display: flex;
  flex-direction: column;
  gap: 8px;
  font-size: 11px;
  line-height: 1.4;
}

.export-md-sheet__title {
  display: flex;
  align-items: baseline;
  justify-content: space-between;
  gap: 8px;
  padding-bottom: 6px;
  border-bottom: 1px solid;
  font-size: 13.5px;
  font-weight: 700;
}

.export-md-sheet__meta {
  font-size: 9.5px;
  font-weight: 500;
  font-style: italic;
}

.export-md-sheet__p {
  margin: 0;
  font-size: 10.5px;
}

.export-md-sheet__code {
  padding: 1px 4px;
  border-radius: 3px;
  font-size: 9.5px;
}

.export-md-sheet__link {
  text-decoration: underline;
  font-weight: 500;
}

.export-md-sheet__quote {
  padding: 5px 8px;
  border-left: 3px solid;
  border-radius: 3px;
  font-size: 10px;
  font-style: italic;
}

.export-md-sheet__table {
  border: 1px solid;
  border-radius: 3px;
  overflow: hidden;
  font-size: 9.5px;
}

.export-md-sheet__tr {
  display: grid;
  grid-template-columns: 1.3fr 1.2fr 0.6fr;
  gap: 6px;
  padding: 4px 7px;
  border-bottom: 1px solid transparent;
}

.export-md-sheet__tr--head {
  font-weight: 700;
}

.export-md-sheet__tasks {
  display: flex;
  flex-direction: column;
  gap: 4px;
  font-size: 10px;
}

.export-md-sheet__task {
  display: flex;
  align-items: center;
  gap: 6px;
}

.export-md-sheet__box {
  width: 12px;
  height: 12px;
  border-radius: 2.5px;
  border: 1px solid;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  flex-shrink: 0;
}

.export-md-sheet__foot {
  margin-top: 2px;
  padding-top: 5px;
  border-top: 1px solid;
  display: flex;
  align-items: center;
  justify-content: space-between;
  font-size: 9px;
}
</style>
