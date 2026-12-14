<script setup lang="ts">
import type { OsKind } from '../mock/fleet';

defineProps<{ os: OsKind; size?: number }>();
</script>

<template>
  <svg
    class="machine-icon"
    :width="size ?? 18"
    :height="size ?? 18"
    viewBox="0 0 24 24"
    fill="none"
    stroke="currentColor"
    stroke-width="1.6"
    stroke-linecap="round"
    stroke-linejoin="round"
    aria-hidden="true"
  >
    <template v-if="os === 'windows'">
      <rect x="3.5" y="3.5" width="7.5" height="7.5" rx="1.2" />
      <rect x="13" y="3.5" width="7.5" height="7.5" rx="1.2" />
      <rect x="3.5" y="13" width="7.5" height="7.5" rx="1.2" />
      <rect x="13" y="13" width="7.5" height="7.5" rx="1.2" />
    </template>
    <template v-else-if="os === 'wsl'">
      <rect x="2.5" y="4.5" width="19" height="15" rx="2.2" />
      <path d="M6.5 10l2.6 2.5-2.6 2.5" />
      <path d="M12 15h5" />
    </template>
    <template v-else-if="os === 'macos'">
      <rect x="2.5" y="4.5" width="19" height="12" rx="2.2" />
      <path d="M8 20h8M12 16.5V20" />
    </template>
    <template v-else-if="os === 'container'">
      <rect x="3" y="10" width="4.5" height="4.5" rx="0.8" />
      <rect x="8.5" y="10" width="4.5" height="4.5" rx="0.8" />
      <rect x="8.5" y="5" width="4.5" height="4" rx="0.8" />
      <rect x="14" y="10" width="4.5" height="4.5" rx="0.8" />
      <path d="M3 16.5c3.4 3.6 12.4 3.4 16-2.2" />
    </template>
    <template v-else-if="os === 'appliance'">
      <rect x="3" y="4" width="18" height="6" rx="1.6" />
      <rect x="3" y="14" width="18" height="6" rx="1.6" />
      <path d="M6.6 7h.01M6.6 17h.01" />
    </template>
    <template v-else>
      <rect x="3" y="4.5" width="18" height="11" rx="2" />
      <path d="M12 15.5V19M8 19h8" />
      <path d="M7.5 9.5h4M7.5 12h2.5" />
    </template>
  </svg>
</template>

<style scoped>
.machine-icon {
  flex: none;
  color: var(--ae-text-secondary);
}
</style>
