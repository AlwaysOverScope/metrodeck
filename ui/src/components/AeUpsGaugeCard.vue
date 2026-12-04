<script setup lang="ts">
import { computed } from 'vue';
import type { InfraSnapshot } from '@/types/protocol';

const props = defineProps<{
  snapshot: InfraSnapshot;
  compact?: boolean;
}>();

const ups = computed(() => props.snapshot.ups);

const statusUpper = computed(() => (ups.value?.status ?? 'UNKNOWN').toUpperCase());

const isLowBattery = computed(() => statusUpper.value.includes('LB'));
const isOnBattery = computed(() => statusUpper.value.includes('OB'));
const isCharging = computed(() => statusUpper.value.includes('CHRG'));

const statusBadge = computed(() => {
  if (isLowBattery.value) return { cls: 'ae-pill--critical-solid', text: 'OB LB · Critical' };
  if (isOnBattery.value) return { cls: 'ae-pill--amber', text: 'OB · On Battery' };
  if (isCharging.value) return { cls: 'ae-pill--cyan', text: 'CHRG · Charging' };
  if (statusUpper.value.includes('OL')) return { cls: 'ae-pill--emerald', text: 'OL · AC Online' };
  return { cls: '', text: statusUpper.value };
});

const batteryPct = computed(() => Math.min(100, Math.max(0, ups.value?.battery_charge_pct ?? 0)));
const loadPct = computed(() => Math.min(100, Math.max(0, ups.value?.load_pct ?? 0)));

const batteryBarClass = computed(() => {
  if (isLowBattery.value || batteryPct.value <= 25) return 'ae-meter__fill--rose';
  if (isOnBattery.value || batteryPct.value <= 55) return 'ae-meter__fill--amber';
  return 'ae-meter__fill--emerald';
});

const loadBarClass = computed(() => {
  if (loadPct.value >= 80) return 'ae-meter__fill--rose';
  if (loadPct.value >= 60) return 'ae-meter__fill--amber';
  return 'ae-meter__fill--indigo';
});

const runtimeFormatted = computed(() => {
  const sec = ups.value?.battery_runtime_sec;
  if (sec == null) return '—';
  const h = Math.floor(sec / 3600);
  const m = Math.floor((sec % 3600) / 60);
  const s = sec % 60;
  if (h > 0) return `${h}h ${String(m).padStart(2, '0')}m`;
  return `${m}m ${String(s).padStart(2, '0')}s`;
});

const observedAgo = computed(() => {
  const diffSec = Math.max(
    0,
    Math.round((Date.now() - new Date(props.snapshot.observed_at).getTime()) / 1000)
  );
  if (diffSec < 60) return `${diffSec}s ago`;
  const min = Math.floor(diffSec / 60);
  return `${min}m ago`;
});

const isStale = computed(() => {
  const diffSec = (Date.now() - new Date(props.snapshot.observed_at).getTime()) / 1000;
  return diffSec > 90;
});
</script>

<template>
  <article
    class="ups-panel"
    :class="{
      'ups-panel--critical': isLowBattery || snapshot.health === 'critical',
      'ups-panel--warning': !isLowBattery && isOnBattery,
    }"
  >
    <div class="ups-head">
      <span class="ae-pill" :class="statusBadge.cls">{{ statusBadge.text }}</span>
      <span v-if="isStale" class="ae-pill">Stale · {{ observedAgo }}</span>
      <span v-else class="muted mono" style="font-size: 11px; margin-left: auto">
        {{ observedAgo }}
      </span>
    </div>

    <div v-if="isLowBattery" class="ups-alert ups-alert--critical">
      <strong>Low Battery (OB LB)</strong> — Graceful shutdown imminent ({{ runtimeFormatted }} left).
    </div>
    <div v-else-if="isOnBattery" class="ups-alert ups-alert--warning">
      <strong>On Battery</strong> — AC input lost ({{ ups?.input_voltage?.toFixed(1) ?? '0.0' }}V).
      Est. {{ runtimeFormatted }} left.
    </div>

    <div class="ups-metrics" :class="{ 'ups-metrics--compact': compact }">
      <div class="ups-metric">
        <span class="overline">Battery</span>
        <div class="ups-value mono">{{ batteryPct.toFixed(1) }}%</div>
        <div class="ae-meter">
          <div
            class="ae-meter__fill"
            :class="batteryBarClass"
            :style="{ width: `${batteryPct}%` }"
          />
        </div>
      </div>

      <div class="ups-metric">
        <span class="overline">Runtime</span>
        <div class="ups-value mono">{{ runtimeFormatted }}</div>
        <div class="muted" style="font-size: 11px">
          Input <span class="mono">{{ ups?.input_voltage?.toFixed(1) ?? '—' }}V</span>
        </div>
      </div>

      <div class="ups-metric">
        <span class="overline">Load</span>
        <div class="ups-value mono">{{ loadPct.toFixed(1) }}%</div>
        <div class="ae-meter">
          <div class="ae-meter__fill" :class="loadBarClass" :style="{ width: `${loadPct}%` }" />
        </div>
      </div>

      <div class="ups-metric">
        <span class="overline">Output</span>
        <div class="ups-value mono">
          {{ ups?.output_watts != null ? `${Math.round(ups.output_watts)} W` : '—' }}
        </div>
        <div class="muted" style="font-size: 11px">Active draw</div>
      </div>
    </div>
  </article>
</template>

<style scoped>
.ups-panel {
  display: flex;
  flex-direction: column;
  gap: 12px;
}

.ups-head {
  display: flex;
  align-items: center;
  gap: 8px;
  flex-wrap: wrap;
}

.ups-alert {
  padding: 10px 12px;
  border-radius: var(--ae-radius-sm);
  font-size: 12px;
}

.ups-alert--warning {
  background: var(--ae-amber-bg);
  border: 1px solid var(--ae-amber-border);
  color: var(--ae-amber-fg);
}

.ups-alert--critical {
  background: var(--ae-rose-solid);
  color: #ffffff;
}

.ups-metrics {
  display: grid;
  grid-template-columns: repeat(4, minmax(0, 1fr));
  gap: 10px;
}

.ups-metrics--compact {
  grid-template-columns: repeat(2, minmax(0, 1fr));
}

@media (max-width: 720px) {
  .ups-metrics {
    grid-template-columns: repeat(2, minmax(0, 1fr));
  }
}

.ups-metric {
  display: flex;
  flex-direction: column;
  gap: 6px;
  padding: 12px;
  border-radius: var(--ae-radius-sm);
  background: var(--ae-bg-sunken);
  border: 1px solid var(--ae-border-subtle);
}

.ups-value {
  font-size: 19px;
  font-weight: 650;
  letter-spacing: -0.02em;
  line-height: 1.15;
}
</style>
