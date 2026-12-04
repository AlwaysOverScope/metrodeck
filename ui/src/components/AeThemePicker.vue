<script setup lang="ts">
import {
  THEME_PRESET_OPTIONS,
  useSettingsStore,
  type ThemePreference,
  type ThemePresetId,
} from '@/stores/settings';
import { triggerHaptic } from '@/services/androidBridge';

const props = withDefaults(
  defineProps<{
    compact?: boolean;
    showModeRow?: boolean;
  }>(),
  {
    compact: false,
    showModeRow: true,
  }
);

const emit = defineEmits<{
  (e: 'select'): void;
}>();

const settings = useSettingsStore();

const modeOptions: Array<{ id: ThemePreference; label: string }> = [
  { id: 'system', label: 'System' },
  { id: 'dark', label: 'Dark' },
  { id: 'light', label: 'Light' },
];

function pickMode(pref: ThemePreference) {
  triggerHaptic('tick');
  settings.setThemePreference(pref);
}

function pickPreset(presetId: ThemePresetId) {
  triggerHaptic('tick');
  settings.setThemePreset(presetId);
  emit('select');
}
</script>

<template>
  <div class="tp-wrap" :class="{ 'tp-wrap--compact': props.compact }">
    <div v-if="props.showModeRow" class="tp-mode-row">
      <span class="tp-label">Mode</span>
      <div class="tp-mode-pills" role="radiogroup" aria-label="Color mode">
        <button
          v-for="opt in modeOptions"
          :key="opt.id"
          type="button"
          class="tp-mode-pill"
          :class="{ 'tp-mode-pill--active': settings.themePreference === opt.id }"
          @click="pickMode(opt.id)"
        >
          {{ opt.label }}
        </button>
      </div>
    </div>

    <div class="tp-preset-head">
      <span class="tp-label">Theme</span>
      <span class="tp-active-name mono">
        {{ THEME_PRESET_OPTIONS.find((p) => p.id === settings.themePreset)?.name ?? 'OLED Ink' }}
      </span>
    </div>

    <div class="tp-grid" role="radiogroup" aria-label="Theme preset">
      <button
        v-for="preset in THEME_PRESET_OPTIONS"
        :key="preset.id"
        type="button"
        class="tp-card"
        :class="{ 'tp-card--active': settings.themePreset === preset.id }"
        :aria-checked="settings.themePreset === preset.id"
        role="radio"
        @click="pickPreset(preset.id)"
      >
        <span class="tp-swatches" aria-hidden="true">
          <span
            v-for="(c, idx) in preset.swatches"
            :key="idx"
            class="tp-dot"
            :style="{ background: c }"
          />
        </span>
        <span class="tp-card__body">
          <span class="tp-card__name">
            {{ preset.name }}
            <span v-if="preset.id === 'oled-ink'" class="tp-default-tag">Default</span>
          </span>
          <span v-if="!props.compact" class="tp-card__tag">{{ preset.tagline }}</span>
        </span>
        <svg
          v-if="settings.themePreset === preset.id"
          class="tp-check"
          viewBox="0 0 16 16"
          width="13"
          height="13"
          fill="none"
          aria-hidden="true"
        >
          <path
            d="M3.2 8.4 6.5 11.6 12.8 4.8"
            stroke="currentColor"
            stroke-width="1.8"
            stroke-linecap="round"
            stroke-linejoin="round"
          />
        </svg>
      </button>
    </div>
  </div>
</template>

<style scoped>
.tp-wrap {
  display: flex;
  flex-direction: column;
  gap: 10px;
}

.tp-mode-row,
.tp-preset-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
}

.tp-label {
  font-size: 12px;
  font-weight: 600;
  color: var(--ae-text-secondary);
}

.tp-active-name {
  font-size: 11px;
  color: var(--ae-text-muted);
}

.tp-mode-pills {
  display: inline-flex;
  padding: 2px;
  border-radius: var(--ae-radius-sm);
  background: var(--ae-bg-sunken);
  border: 1px solid var(--ae-border-subtle);
  gap: 2px;
}

.tp-mode-pill {
  border: none;
  background: transparent;
  color: var(--ae-text-secondary);
  font-size: 11.5px;
  font-weight: 560;
  padding: 4px 10px;
  border-radius: calc(var(--ae-radius-sm) - 2px);
  cursor: pointer;
  transition: background-color 110ms ease, color 110ms ease;
}

.tp-mode-pill--active {
  background: var(--ae-bg-elevated);
  color: var(--ae-text-primary);
  box-shadow: 0 1px 2px rgba(0, 0, 0, 0.2);
}

.tp-grid {
  display: grid;
  grid-template-columns: repeat(2, minmax(0, 1fr));
  gap: 7px;
}

.tp-wrap--compact .tp-grid {
  grid-template-columns: 1fr;
  gap: 5px;
}

.tp-card {
  display: flex;
  align-items: center;
  gap: 9px;
  padding: 8px 10px;
  border-radius: var(--ae-radius-sm);
  border: 1px solid var(--ae-border-subtle);
  background: var(--ae-bg-sunken);
  color: var(--ae-text-primary);
  text-align: left;
  cursor: pointer;
  transition: border-color 120ms ease, background-color 120ms ease;
}

.tp-card:hover {
  border-color: var(--ae-border-default);
  background: var(--ae-bg-hover);
}

.tp-card--active {
  border-color: var(--ae-accent-border);
  background: var(--ae-accent-primary-soft);
}

.tp-swatches {
  display: inline-flex;
  align-items: center;
  gap: 3px;
  flex-shrink: 0;
}

.tp-dot {
  width: 11px;
  height: 11px;
  border-radius: 3px;
  border: 1px solid rgba(128, 128, 128, 0.32);
}

.tp-card__body {
  display: flex;
  flex-direction: column;
  gap: 1px;
  min-width: 0;
  flex: 1;
}

.tp-card__name {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  font-size: 12.5px;
  font-weight: 600;
  color: var(--ae-text-primary);
  line-height: 1.25;
}

.tp-default-tag {
  font-size: 10px;
  font-weight: 600;
  padding: 1px 5px;
  border-radius: 4px;
  background: var(--ae-accent-primary-soft);
  color: var(--ae-accent-primary);
  border: 1px solid var(--ae-accent-border);
  letter-spacing: 0.02em;
}

.tp-card__tag {
  font-size: 11px;
  color: var(--ae-text-muted);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.tp-check {
  color: var(--ae-accent-primary);
  flex-shrink: 0;
}

@media (max-width: 520px) {
  .tp-grid {
    grid-template-columns: 1fr;
  }
}
</style>
