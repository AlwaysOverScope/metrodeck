<script lang="ts">
import type { SessionAllocationMode } from '@/types/protocol';

export interface AllocationModeMeta {
  value: SessionAllocationMode | null;
  label: string;
  shortLabel: string;
  headline: string;
  description: string;
  badge?: string;
}

export const ALLOCATION_MODE_MAP: Record<SessionAllocationMode, AllocationModeMeta> = {
  shared_host: {
    value: 'shared_host',
    label: 'Shared Host',
    shortLabel: 'Shared Host',
    headline: 'Shared Host — Direct OS Execution',
    description:
      'Runs all agent sessions directly on this host OS with isolated per-session directories and credential vaults. Fastest startup and lowest memory overhead.',
    badge: 'Fastest',
  },
  vm_per_tenant: {
    value: 'vm_per_tenant',
    label: 'VM / Tenant',
    shortLabel: 'VM / Tenant',
    headline: 'VM per Tenant — Isolated Per User / OIDC Account',
    description:
      'Provisions one dedicated VM or container per signed-in user (OIDC tenant). Isolates teammates from each other while reusing compute across your own sessions.',
    badge: 'Balanced',
  },
  vm_per_session: {
    value: 'vm_per_session',
    label: 'VM / Session',
    shortLabel: 'VM / Session',
    headline: 'VM per Session — Ephemeral Sandbox per Agent',
    description:
      'Spins up a fresh, dedicated VM or container for every individual agent session and tears it down on shutdown. Strongest sandboxing and blast-radius isolation.',
    badge: 'Max Isolation',
  },
};

export const INFRA_DEFAULT_META: AllocationModeMeta = {
  value: null,
  label: 'Machine Default',
  shortLabel: 'Default',
  headline: 'Inherit Machine Default Policy',
  description:
    'Uses whichever allocation policy is configured on the target machine without overriding it per project.',
};

export function describeAllocationMode(mode?: SessionAllocationMode | null): string {
  if (!mode) return `${INFRA_DEFAULT_META.headline}: ${INFRA_DEFAULT_META.description}`;
  const m = ALLOCATION_MODE_MAP[mode];
  return m ? `${m.headline}: ${m.description}` : String(mode);
}
</script>

<script setup lang="ts">
import { computed, ref } from 'vue';

const props = withDefaults(
  defineProps<{
    modelValue?: SessionAllocationMode | null;
    allowDefault?: boolean;
    compact?: boolean;
    order?: SessionAllocationMode[];
  }>(),
  {
    modelValue: null,
    allowDefault: false,
    compact: false,
    order: () => ['shared_host', 'vm_per_tenant', 'vm_per_session'],
  }
);

const emit = defineEmits<{
  (e: 'update:modelValue', value: SessionAllocationMode | null): void;
}>();

const options = computed<AllocationModeMeta[]>(() => {
  const list = props.order.map((k) => ALLOCATION_MODE_MAP[k]);
  return props.allowDefault ? [INFRA_DEFAULT_META, ...list] : list;
});

const hoveredOpt = ref<AllocationModeMeta | null>(null);
const tipStyle = ref<Record<string, string>>({});

function showTip(opt: AllocationModeMeta, ev: MouseEvent | FocusEvent) {
  const el = ev.currentTarget as HTMLElement | null;
  if (!el) return;
  const rect = el.getBoundingClientRect();
  const tipWidth = 276;
  const centerX = rect.left + rect.width / 2;
  const clampedLeft = Math.max(12, Math.min(window.innerWidth - tipWidth - 12, centerX - tipWidth / 2));
  const showBelow = rect.top < 115;
  tipStyle.value = {
    left: `${Math.round(clampedLeft)}px`,
    top: showBelow ? `${Math.round(rect.bottom + 8)}px` : `${Math.round(rect.top - 8)}px`,
    transform: showBelow ? 'translateY(0)' : 'translateY(-100%)',
    width: `${tipWidth}px`,
  };
  hoveredOpt.value = opt;
}

function hideTip() {
  hoveredOpt.value = null;
}
</script>

<template>
  <div
    class="alloc-picker"
    :class="{ 'alloc-picker--compact': compact }"
    role="radiogroup"
    aria-label="Session Allocation Mode"
  >
    <button
      v-for="opt in options"
      :key="opt.value ?? '__default'"
      type="button"
      role="radio"
      class="alloc-pill"
      :class="{ 'alloc-pill--active': (modelValue ?? null) === opt.value }"
      :aria-checked="(modelValue ?? null) === opt.value"
      @click="emit('update:modelValue', opt.value)"
      @mouseenter="showTip(opt, $event)"
      @mouseleave="hideTip"
      @focus="showTip(opt, $event)"
      @blur="hideTip"
    >
      {{ compact ? opt.shortLabel : opt.label }}
    </button>

    <Teleport to="body">
      <div
        v-if="hoveredOpt"
        class="alloc-tooltip"
        role="tooltip"
        :style="tipStyle"
      >
        <div class="alloc-tooltip__head">
          <strong>{{ hoveredOpt.headline }}</strong>
          <span v-if="hoveredOpt.badge" class="alloc-tooltip__badge mono">
            {{ hoveredOpt.badge }}
          </span>
        </div>
        <p class="alloc-tooltip__desc">{{ hoveredOpt.description }}</p>
      </div>
    </Teleport>
  </div>
</template>

<style scoped>
.alloc-picker {
  display: inline-flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 2px;
  padding: 2px;
  border-radius: var(--ae-radius-sm, 7px);
  background: var(--ae-bg-sunken, rgba(255, 255, 255, 0.04));
  border: 1px solid var(--ae-border-subtle, rgba(255, 255, 255, 0.1));
  width: 100%;
  max-width: 100%;
}

.alloc-picker--compact {
  width: auto;
}

.alloc-pill {
  flex: 1;
  border: none;
  background: transparent;
  color: var(--ae-text-muted);
  font-size: 11.5px;
  font-weight: 500;
  padding: 5px 8px;
  border-radius: 5px;
  cursor: pointer;
  white-space: nowrap;
  transition: background-color 110ms ease, color 110ms ease;
}

.alloc-picker--compact .alloc-pill {
  flex: 0 0 auto;
  font-size: 11px;
  padding: 4px 7px;
}

.alloc-pill:hover {
  color: var(--ae-text-primary);
  background: rgba(255, 255, 255, 0.05);
}

.alloc-pill--active {
  background: var(--ae-accent-primary, #2563eb);
  color: #ffffff;
  font-weight: 600;
}

.alloc-pill--active:hover {
  background: var(--ae-accent-primary, #2563eb);
  color: #ffffff;
}
</style>

<style>
.alloc-tooltip {
  position: fixed;
  z-index: 9999;
  pointer-events: none;
  padding: 9px 11px;
  border-radius: 8px;
  background: #0f172a;
  color: #f8fafc;
  border: 1px solid rgba(148, 163, 184, 0.28);
  box-shadow: 0 12px 28px rgba(0, 0, 0, 0.45);
  font-size: 12px;
  line-height: 1.42;
}

.alloc-tooltip__head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  margin-bottom: 4px;
  font-size: 12px;
}

.alloc-tooltip__badge {
  font-size: 10px;
  padding: 1px 6px;
  border-radius: 999px;
  background: rgba(59, 130, 246, 0.22);
  color: #93c5fd;
  white-space: nowrap;
}

.alloc-tooltip__desc {
  margin: 0;
  color: #cbd5e1;
  font-size: 11.5px;
}
</style>
