<script setup lang="ts">
import { computed } from 'vue';
import {
  THEME_PRESET_OPTIONS,
  useSettingsStore,
} from '@/stores/settings';
import AeThemePicker from '@/components/AeThemePicker.vue';
import AeBrandLogo from '@/components/AeBrandLogo.vue';

const settings = useSettingsStore();

const activePreset = computed(
  () =>
    THEME_PRESET_OPTIONS.find((p) => p.id === settings.themePreset) ??
    THEME_PRESET_OPTIONS[0]
);

const isDefaultTheme = computed(
  () => settings.themePreset === 'oled-ink' && settings.themePreference === 'system'
);

function resetToDefault() {
  settings.setThemePreset('oled-ink');
  settings.setThemePreference('system');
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

    <!-- Navigation & Layout Preferences -->
    <section class="ae-card picker-section">
      <div class="section-head">
        <h2>Navigation &amp; Project Switcher</h2>
        <span class="section-hint">Choose how projects appear on desktop</span>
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
</style>
