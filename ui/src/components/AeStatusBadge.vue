<script setup lang="ts">
import { computed } from 'vue';

const props = defineProps<{
  value: string;
  variant?:
    | 'entity'
    | 'health'
    | 'approval'
    | 'policy'
    | 'task'
    | 'priority'
    | 'clawtree';
}>();

interface BadgeSpec {
  tone: string;
  dotColor: string;
  label: string;
  live?: boolean;
  icon?: 'check' | 'x' | 'shield' | 'arrow-up' | 'dot';
}

const spec = computed<BadgeSpec>(() => {
  const v = props.value.toLowerCase();
  const kind = props.variant ?? 'entity';

  if (kind === 'policy') {
    if (v === 'allow')
      return { tone: 'ae-pill--emerald', dotColor: 'var(--ae-emerald-fg)', label: 'Allow', icon: 'check' };
    if (v === 'require_approval')
      return {
        tone: 'ae-pill--amber',
        dotColor: 'var(--ae-amber-fg)',
        label: 'Approval',
        icon: 'shield',
      };
    return { tone: 'ae-pill--rose', dotColor: 'var(--ae-rose-fg)', label: 'Deny', icon: 'x' };
  }

  if (kind === 'health') {
    if (v === 'healthy')
      return { tone: 'ae-pill--emerald', dotColor: 'var(--ae-emerald-fg)', label: 'Healthy', icon: 'dot' };
    if (v === 'warning')
      return { tone: 'ae-pill--amber', dotColor: 'var(--ae-amber-fg)', label: 'Warning', live: true, icon: 'dot' };
    if (v === 'critical')
      return { tone: 'ae-pill--rose', dotColor: 'var(--ae-rose-fg)', label: 'Critical', live: true, icon: 'dot' };
    if (v === 'offline')
      return { tone: '', dotColor: 'var(--ae-text-muted)', label: 'Offline', icon: 'dot' };
    return { tone: '', dotColor: 'var(--ae-text-muted)', label: 'Unknown', icon: 'dot' };
  }

  if (kind === 'approval') {
    if (v === 'pending')
      return { tone: 'ae-pill--amber', dotColor: 'var(--ae-amber-fg)', label: 'Pending', live: true, icon: 'dot' };
    if (v === 'approved')
      return { tone: 'ae-pill--cyan', dotColor: 'var(--ae-cyan-fg)', label: 'Approved', icon: 'check' };
    if (v === 'fulfilled')
      return { tone: 'ae-pill--emerald', dotColor: 'var(--ae-emerald-fg)', label: 'Fulfilled', icon: 'check' };
    if (v === 'denied')
      return { tone: 'ae-pill--rose', dotColor: 'var(--ae-rose-fg)', label: 'Denied', icon: 'x' };
    return { tone: '', dotColor: 'var(--ae-text-muted)', label: 'Expired', icon: 'dot' };
  }

  if (kind === 'priority') {
    if (v === 'urgent')
      return { tone: 'ae-pill--rose', dotColor: 'var(--ae-rose-fg)', label: 'Urgent', icon: 'arrow-up' };
    if (v === 'high')
      return { tone: 'ae-pill--amber', dotColor: 'var(--ae-amber-fg)', label: 'High', icon: 'arrow-up' };
    if (v === 'normal')
      return { tone: 'ae-pill--cyan', dotColor: 'var(--ae-cyan-fg)', label: 'Normal', icon: 'dot' };
    return { tone: '', dotColor: 'var(--ae-text-muted)', label: 'Low', icon: 'dot' };
  }

  if (kind === 'task') {
    if (v === 'done')
      return { tone: 'ae-pill--emerald', dotColor: 'var(--ae-emerald-fg)', label: 'Done', icon: 'check' };
    if (v === 'in_progress')
      return { tone: 'ae-pill--indigo', dotColor: 'var(--ae-indigo-fg)', label: 'In Progress', live: true, icon: 'dot' };
    if (v === 'queued')
      return { tone: 'ae-pill--cyan', dotColor: 'var(--ae-cyan-fg)', label: 'Queued', icon: 'dot' };
    if (v === 'waiting_approval')
      return { tone: 'ae-pill--amber', dotColor: 'var(--ae-amber-fg)', label: 'Review', live: true, icon: 'dot' };
    if (v === 'blocked')
      return { tone: 'ae-pill--rose', dotColor: 'var(--ae-rose-fg)', label: 'Blocked', icon: 'x' };
    if (v === 'cancelled')
      return { tone: '', dotColor: 'var(--ae-text-muted)', label: 'Cancelled', icon: 'dot' };
    return { tone: '', dotColor: 'var(--ae-text-muted)', label: 'Todo', icon: 'dot' };
  }

  if (kind === 'clawtree') {
    if (v === 'needs_input')
      return { tone: 'ae-pill--amber', dotColor: 'var(--ae-amber-fg)', label: 'Needs Input', live: true, icon: 'dot' };
    if (v === 'working')
      return { tone: 'ae-pill--indigo', dotColor: 'var(--ae-indigo-fg)', label: 'Working', live: true, icon: 'dot' };
    if (v === 'waiting_on_subagents')
      return { tone: 'ae-pill--working-pale', dotColor: 'var(--ae-working-pale)', label: 'Subagents', live: true, icon: 'dot' };
    return { tone: 'ae-pill--cyan', dotColor: 'var(--ae-cyan-fg)', label: 'Idle', icon: 'dot' };
  }

  // Default: EntityStatus
  if (v === 'active')
    return { tone: 'ae-pill--emerald', dotColor: 'var(--ae-emerald-fg)', label: 'Active', icon: 'dot' };
  if (v === 'working')
    return { tone: 'ae-pill--indigo', dotColor: 'var(--ae-indigo-fg)', label: 'Working', live: true, icon: 'dot' };
  if (v === 'waiting_on_subagents')
    return { tone: 'ae-pill--working-pale', dotColor: 'var(--ae-working-pale)', label: 'Waiting (BG)', live: true, icon: 'dot' };
  if (v === 'idle')
    return { tone: 'ae-pill--cyan', dotColor: 'var(--ae-cyan-fg)', label: 'Idle', icon: 'dot' };
  if (v === 'needs_input')
    return { tone: 'ae-pill--amber', dotColor: 'var(--ae-amber-fg)', label: 'Needs Input', live: true, icon: 'dot' };
  if (v === 'provisioning')
    return { tone: 'ae-pill--violet', dotColor: 'var(--ae-violet-fg)', label: 'Provisioning', live: true, icon: 'dot' };
  if (v === 'degraded')
    return { tone: 'ae-pill--amber', dotColor: 'var(--ae-amber-fg)', label: 'Degraded', icon: 'dot' };
  if (v === 'error')
    return { tone: 'ae-pill--rose', dotColor: 'var(--ae-rose-fg)', label: 'Error', icon: 'x' };
  if (v === 'stopped')
    return { tone: '', dotColor: 'var(--ae-text-muted)', label: 'Stopped', icon: 'dot' };
  return { tone: '', dotColor: 'var(--ae-text-muted)', label: props.value || 'Unknown', icon: 'dot' };
});
</script>

<template>
  <span class="ae-pill" :class="spec.tone">
    <svg v-if="spec.icon === 'check'" viewBox="0 0 12 12" width="10" height="10" fill="none" aria-hidden="true">
      <path d="M2.2 6.3l2.4 2.4 5.2-5.4" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round" />
    </svg>
    <svg v-else-if="spec.icon === 'x'" viewBox="0 0 12 12" width="10" height="10" fill="none" aria-hidden="true">
      <path d="M3 3l6 6M9 3l-6 6" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" />
    </svg>
    <svg v-else-if="spec.icon === 'shield'" viewBox="0 0 12 12" width="10" height="10" fill="none" aria-hidden="true">
      <path d="M6 1.5l4 1.6v2.8c0 2.3-1.6 3.9-4 4.6-2.4-.7-4-2.3-4-4.6V3.1l4-1.6z" stroke="currentColor" stroke-width="1.3" stroke-linejoin="round" />
    </svg>
    <svg v-else-if="spec.icon === 'arrow-up'" viewBox="0 0 12 12" width="10" height="10" fill="none" aria-hidden="true">
      <path d="M6 9.5v-7M3 5l3-3 3 3" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round" />
    </svg>
    <span
      v-else
      class="ae-beacon"
      :class="{ 'ae-beacon--live': spec.live }"
      :style="{ background: spec.dotColor, width: '6px', height: '6px' }"
      aria-hidden="true"
    />
    <span>{{ spec.label }}</span>
  </span>
</template>
