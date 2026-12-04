<script setup>
defineProps({
  size: {
    type: [Number, String],
    default: 24,
  },
});
</script>

<template>
  <svg
    :width="size"
    :height="size"
    viewBox="0 0 64 64"
    fill="none"
    xmlns="http://www.w3.org/2000/svg"
    aria-hidden="true"
  >
    <defs>
      <linearGradient id="md-ring-grad" x1="10" y1="12" x2="54" y2="52" gradientUnits="userSpaceOnUse">
        <stop offset="0%" stop-color="#8B7DFF" />
        <stop offset="100%" stop-color="#B39DFF" />
      </linearGradient>
    </defs>
    <rect x="2.5" y="2.5" width="59" height="59" rx="14" fill="#101116" stroke="#282A36" stroke-width="3" />
    <circle cx="32" cy="32" r="19" stroke="url(#md-ring-grad)" stroke-width="7.5" />
    <rect x="29.75" y="4" width="4.5" height="12.5" rx="1.2" fill="#8B7DFF" />
    <rect x="29.75" y="47.5" width="4.5" height="12.5" rx="1.2" fill="#8B7DFF" />
    <rect x="4" y="29.75" width="12.5" height="4.5" rx="1.2" fill="#8B7DFF" />
    <rect x="47.5" y="29.75" width="12.5" height="4.5" rx="1.2" fill="#8B7DFF" />
    <circle cx="32" cy="32" r="8.5" fill="#34D399" />
  </svg>
</template>
