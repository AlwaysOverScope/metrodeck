<script>
let nextSiteLogoId = 0;
</script>

<script setup>
defineProps({
  size: {
    type: [Number, String],
    default: 24,
  },
});

const gradId = `md-site-monolith-${++nextSiteLogoId}`;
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
      <linearGradient :id="gradId" x1="22" y1="14" x2="52" y2="52" gradientUnits="userSpaceOnUse">
        <stop offset="0%" stop-color="#8B7DFF" />
        <stop offset="100%" stop-color="#C0B0FF" />
      </linearGradient>
    </defs>
    <rect x="2.5" y="2.5" width="59" height="59" rx="15" fill="#101116" stroke="#282A36" stroke-width="2.5" />
    <path
      d="M13 17C13 15.3 14.3 14 16 14H17.5L22.5 19V47C22.5 48.7 21.2 50 19.5 50H16C14.3 50 13 48.7 13 47V17Z"
      fill="#F3F4FA"
    />
    <rect x="27.25" y="24" width="9.5" height="26" rx="3.2" :fill="`url(#${gradId})`" />
    <path
      d="M41.5 19L46.5 14H48C49.7 14 51 15.3 51 17V47C51 48.7 49.7 50 48 50H44.5C42.8 50 41.5 48.7 41.5 47V19Z"
      :fill="`url(#${gradId})`"
    />
    <circle cx="32" cy="16.5" r="4.6" fill="#34D399" />
  </svg>
</template>
