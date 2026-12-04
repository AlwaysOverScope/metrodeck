<script setup lang="ts">
import { computed } from 'vue';

const props = withDefaults(
  defineProps<{
    provider: string;
    name?: string;
    size?: 'sm' | 'md' | 'lg';
    framed?: boolean;
  }>(),
  {
    size: 'md',
    framed: true,
  }
);

export type BrandId =
  | 'anthropic'
  | 'gemini'
  | 'openai'
  | 'openrouter'
  | 'ollama'
  | 'mistral'
  | 'deepseek'
  | 'github'
  | 'gitlab'
  | 'xai'
  | 'groq'
  | 'custom';

export interface BrandTheme {
  id: BrandId;
  accent: string;
  bg: string;
  border: string;
  glow: string;
}

const brandId = computed<BrandId>(() => {
  const hay = `${props.provider} ${props.name ?? ''}`.toLowerCase();
  if (hay.includes('anthropic') || hay.includes('claude')) return 'anthropic';
  if (hay.includes('gemini') || hay.includes('antigravity') || hay.includes('google') || hay === 'agy')
    return 'gemini';
  if (hay.includes('openai') || hay.includes('codex') || hay.includes('chatgpt') || hay.includes('gpt'))
    return 'openai';
  if (hay.includes('openrouter')) return 'openrouter';
  if (hay.includes('ollama')) return 'ollama';
  if (hay.includes('mistral')) return 'mistral';
  if (hay.includes('deepseek')) return 'deepseek';
  if (hay.includes('github') || hay.includes('copilot')) return 'github';
  if (hay.includes('gitlab')) return 'gitlab';
  if (hay.includes('xai') || hay.includes('grok')) return 'xai';
  if (hay.includes('groq')) return 'groq';
  return 'custom';
});

const CUSTOM_PALETTE = [
  { accent: '#38BDF8', bg: 'rgba(56, 189, 248, 0.13)', border: 'rgba(56, 189, 248, 0.34)', glow: 'rgba(56, 189, 248, 0.14)' },
  { accent: '#A78BFA', bg: 'rgba(167, 139, 250, 0.13)', border: 'rgba(167, 139, 250, 0.34)', glow: 'rgba(167, 139, 250, 0.14)' },
  { accent: '#34D399', bg: 'rgba(52, 211, 153, 0.13)', border: 'rgba(52, 211, 153, 0.34)', glow: 'rgba(52, 211, 153, 0.14)' },
  { accent: '#F472B6', bg: 'rgba(244, 114, 182, 0.13)', border: 'rgba(244, 114, 182, 0.34)', glow: 'rgba(244, 114, 182, 0.14)' },
  { accent: '#FB923C', bg: 'rgba(251, 146, 60, 0.13)', border: 'rgba(251, 146, 60, 0.34)', glow: 'rgba(251, 146, 60, 0.14)' },
];

const theme = computed<BrandTheme>(() => {
  switch (brandId.value) {
    case 'anthropic':
      return {
        id: 'anthropic',
        accent: '#E07A57',
        bg: 'rgba(217, 119, 87, 0.14)',
        border: 'rgba(217, 119, 87, 0.36)',
        glow: 'rgba(217, 119, 87, 0.16)',
      };
    case 'gemini':
      return {
        id: 'gemini',
        accent: '#6E8EFF',
        bg: 'linear-gradient(135deg, rgba(66, 133, 244, 0.18), rgba(168, 85, 247, 0.16))',
        border: 'rgba(110, 142, 255, 0.38)',
        glow: 'rgba(99, 128, 255, 0.17)',
      };
    case 'openai':
      return {
        id: 'openai',
        accent: '#10A37F',
        bg: 'rgba(16, 163, 127, 0.14)',
        border: 'rgba(16, 163, 127, 0.35)',
        glow: 'rgba(16, 163, 127, 0.15)',
      };
    case 'openrouter':
      return {
        id: 'openrouter',
        accent: '#7C7FFF',
        bg: 'rgba(100, 103, 242, 0.15)',
        border: 'rgba(100, 103, 242, 0.38)',
        glow: 'rgba(100, 103, 242, 0.16)',
      };
    case 'mistral':
      return {
        id: 'mistral',
        accent: '#FF7A1A',
        bg: 'rgba(255, 112, 0, 0.14)',
        border: 'rgba(255, 112, 0, 0.36)',
        glow: 'rgba(255, 112, 0, 0.15)',
      };
    case 'deepseek':
      return {
        id: 'deepseek',
        accent: '#5C7CFA',
        bg: 'rgba(77, 107, 254, 0.15)',
        border: 'rgba(77, 107, 254, 0.38)',
        glow: 'rgba(77, 107, 254, 0.16)',
      };
    case 'github':
      return {
        id: 'github',
        accent: '#E6EDF3',
        bg: 'rgba(139, 148, 158, 0.16)',
        border: 'rgba(139, 148, 158, 0.36)',
        glow: 'rgba(139, 148, 158, 0.15)',
      };
    case 'gitlab':
      return {
        id: 'gitlab',
        accent: '#FC6D26',
        bg: 'rgba(252, 109, 38, 0.14)',
        border: 'rgba(252, 109, 38, 0.36)',
        glow: 'rgba(252, 109, 38, 0.15)',
      };
    case 'groq':
      return {
        id: 'groq',
        accent: '#F55036',
        bg: 'rgba(245, 80, 54, 0.14)',
        border: 'rgba(245, 80, 54, 0.36)',
        glow: 'rgba(245, 80, 54, 0.15)',
      };
    case 'ollama':
    case 'xai':
      return {
        id: brandId.value,
        accent: 'var(--ae-text-primary)',
        bg: 'var(--ae-slate-bg)',
        border: 'var(--ae-border-strong)',
        glow: 'rgba(148, 163, 184, 0.12)',
      };
    default: {
      const seed = (props.name || props.provider || 'ai').trim();
      let hash = 0;
      for (let i = 0; i < seed.length; i++) {
        hash = (hash * 31 + seed.charCodeAt(i)) >>> 0;
      }
      const pick = CUSTOM_PALETTE[hash % CUSTOM_PALETTE.length];
      return { id: 'custom', ...pick };
    }
  }
});

const monogram = computed(() => {
  const raw = (props.name || props.provider || 'AI').trim();
  const words = raw.split(/[\s\-_]+/).filter(Boolean);
  if (words.length >= 2) return (words[0][0] + words[1][0]).toUpperCase();
  return raw.slice(0, 2).toUpperCase();
});

const iconPx = computed(() => {
  if (props.size === 'sm') return 16;
  if (props.size === 'lg') return 26;
  return 22;
});

// Unique gradient ID suffix per instance so SVG gradients never collide
const uid = Math.random().toString(36).slice(2, 8);
</script>

<template>
  <span
    class="provider-logo"
    :class="[
      `provider-logo--${size}`,
      { 'provider-logo--framed': framed },
      `provider-logo--${brandId}`,
    ]"
    :style="
      framed
        ? {
            background: theme.bg,
            borderColor: theme.border,
            color: theme.accent,
          }
        : { color: theme.accent }
    "
    aria-hidden="true"
  >
    <!-- Anthropic / Claude Code Starburst -->
    <svg
      v-if="brandId === 'anthropic'"
      viewBox="0 0 24 24"
      :width="iconPx"
      :height="iconPx"
      fill="none"
    >
      <path
        fill="currentColor"
        d="M12.92 2.15a.92.92 0 0 0-1.84 0l-.42 6.84-4.27-5.38a.92.92 0 0 0-1.44 1.15l4.38 5.29-6.64-1.7a.92.92 0 0 0-.46 1.78l6.67 1.6-6.29 2.74a.92.92 0 1 0 .74 1.69l6.24-2.85-3.32 5.99a.92.92 0 0 0 1.61.9l3.21-6.05.42 6.84a.92.92 0 0 0 1.84 0l.42-6.84 3.21 6.05a.92.92 0 0 0 1.61-.9l-3.32-5.99 6.24 2.85a.92.92 0 1 0 .74-1.69l-6.29-2.74 6.67-1.6a.92.92 0 0 0-.46-1.78l-6.64 1.7 4.38-5.29a.92.92 0 1 0-1.44-1.15l-4.27 5.38-.42-6.84Z"
      />
    </svg>

    <!-- Google Gemini / Antigravity Sparkle -->
    <svg
      v-else-if="brandId === 'gemini'"
      viewBox="0 0 24 24"
      :width="iconPx"
      :height="iconPx"
      fill="none"
    >
      <defs>
        <linearGradient :id="`gem-grad-${uid}`" x1="2" y1="2" x2="22" y2="22" gradientUnits="userSpaceOnUse">
          <stop offset="0%" stop-color="#38BDF8" />
          <stop offset="48%" stop-color="#4F8BFF" />
          <stop offset="100%" stop-color="#C084FC" />
        </linearGradient>
      </defs>
      <path
        :fill="`url(#gem-grad-${uid})`"
        d="M12 1.75c.72 5.56 4.69 9.53 10.25 10.25-5.56.72-9.53 4.69-10.25 10.25-.72-5.56-4.69-9.53-10.25-10.25C7.31 11.28 11.28 7.31 12 1.75Z"
      />
    </svg>

    <!-- OpenAI / Codex Blossom -->
    <svg
      v-else-if="brandId === 'openai'"
      viewBox="0 0 24 24"
      :width="iconPx"
      :height="iconPx"
      fill="currentColor"
    >
      <path
        d="M22.282 9.821a5.985 5.985 0 0 0-.516-4.91 6.046 6.046 0 0 0-6.51-2.9A6.065 6.065 0 0 0 4.981 4.18a5.985 5.985 0 0 0-3.998 2.9 6.046 6.046 0 0 0 .743 7.097 5.98 5.98 0 0 0 .51 4.911 6.051 6.051 0 0 0 6.515 2.9A5.985 5.985 0 0 0 13.26 24a6.056 6.056 0 0 0 5.772-4.206 5.99 5.99 0 0 0 3.997-2.9 6.056 6.056 0 0 0-.747-7.073ZM13.26 22.43a4.476 4.476 0 0 1-2.876-1.04l.141-.081 4.779-2.758a.795.795 0 0 0 .392-.681v-6.737l2.02 1.168a.071.071 0 0 1 .038.052v5.583a4.504 4.504 0 0 1-4.494 4.494ZM3.6 18.304a4.47 4.47 0 0 1-.535-3.014l.142.085 4.783 2.759a.771.771 0 0 0 .78 0l5.843-3.369v2.332a.08.08 0 0 1-.033.062L9.74 19.95a4.5 4.5 0 0 1-6.14-1.646ZM2.34 7.896a4.485 4.485 0 0 1 2.366-1.973V11.6a.766.766 0 0 0 .388.676l5.815 3.355-2.02 1.168a.076.076 0 0 1-.071 0l-4.83-2.786A4.504 4.504 0 0 1 2.34 7.896Zm16.597 3.855-5.833-3.387L15.119 7.2a.076.076 0 0 1 .071 0l4.83 2.791a4.494 4.494 0 0 1-.676 8.105v-5.678a.79.79 0 0 0-.407-.667Zm2.01-3.023-.141-.085-4.774-2.782a.776.776 0 0 0-.785 0L9.409 9.23V6.897a.066.066 0 0 1 .028-.061l4.83-2.787a4.5 4.5 0 0 1 6.68 4.66Zm-12.64 4.135-2.02-1.164a.08.08 0 0 1-.038-.057V6.075a4.5 4.5 0 0 1 7.375-3.453l-.142.08L8.704 5.46a.795.795 0 0 0-.393.681Zm1.097-2.365 2.602-1.5 2.607 1.5v2.999l-2.597 1.5-2.607-1.5Z"
      />
    </svg>

    <!-- OpenRouter Split Routing -->
    <svg
      v-else-if="brandId === 'openrouter'"
      viewBox="0 0 24 24"
      :width="iconPx"
      :height="iconPx"
      fill="none"
    >
      <path
        d="M4 12h4.5c2 0 3.2-5 5.8-5H19m0 0-2.5-2.5M19 7l-2.5 2.5M8.5 12c2 0 3.2 5 5.8 5H19m0 0-2.5-2.5M19 17l-2.5 2.5"
        stroke="currentColor"
        stroke-width="2"
        stroke-linecap="round"
        stroke-linejoin="round"
      />
      <circle cx="4" cy="12" r="2" fill="currentColor" />
    </svg>

    <!-- Mistral Stepped Pixel M -->
    <svg
      v-else-if="brandId === 'mistral'"
      viewBox="0 0 24 24"
      :width="iconPx"
      :height="iconPx"
      fill="none"
    >
      <rect x="3" y="4" width="3.6" height="3.6" rx="0.5" fill="#FFD800" />
      <rect x="17.4" y="4" width="3.6" height="3.6" rx="0.5" fill="#FFD800" />
      <rect x="3" y="7.6" width="7.2" height="3.6" rx="0.5" fill="#FFAF00" />
      <rect x="13.8" y="7.6" width="7.2" height="3.6" rx="0.5" fill="#FFAF00" />
      <rect x="3" y="11.2" width="18" height="3.6" rx="0.5" fill="#FF8205" />
      <rect x="3" y="14.8" width="3.6" height="4.8" rx="0.5" fill="#FA500F" />
      <rect x="10.2" y="14.8" width="3.6" height="4.8" rx="0.5" fill="#FA500F" />
      <rect x="17.4" y="14.8" width="3.6" height="4.8" rx="0.5" fill="#FA500F" />
    </svg>

    <!-- Ollama Minimalist Llama Mark -->
    <svg
      v-else-if="brandId === 'ollama'"
      viewBox="0 0 24 24"
      :width="iconPx"
      :height="iconPx"
      fill="none"
    >
      <path
        d="M8 4.5c0-1.2 1.6-1.5 2.1-.3L11 7h2l.9-2.8c.5-1.2 2.1-.9 2.1.3V9c1.4.9 2.2 2.4 2.2 4.2 0 3.3-2.6 5.8-6.2 5.8S5.8 16.5 5.8 13.2c0-1.8.8-3.3 2.2-4.2V4.5Z"
        stroke="currentColor"
        stroke-width="1.75"
        stroke-linejoin="round"
      />
      <circle cx="9.6" cy="12.5" r="1.1" fill="currentColor" />
      <circle cx="14.4" cy="12.5" r="1.1" fill="currentColor" />
      <path d="M10.8 15.2c.6.6 1.8.6 2.4 0" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" />
    </svg>

    <!-- DeepSeek Wave Fin -->
    <svg
      v-else-if="brandId === 'deepseek'"
      viewBox="0 0 24 24"
      :width="iconPx"
      :height="iconPx"
      fill="none"
    >
      <path
        d="M4 14.5c1.8-4.5 5.4-7.5 10.5-7.5 2.2 0 4 .7 5.5 1.8-1.4 1.6-1.8 3.6-1 5.4-1.8 2.4-4.8 3.8-8.3 3.8-3.2 0-5.4-1.3-6.7-3.5Z"
        stroke="currentColor"
        stroke-width="1.8"
        stroke-linejoin="round"
      />
      <circle cx="14.5" cy="11.2" r="1.2" fill="currentColor" />
    </svg>

    <!-- GitHub Octocat -->
    <svg
      v-else-if="brandId === 'github'"
      viewBox="0 0 24 24"
      :width="iconPx"
      :height="iconPx"
      fill="currentColor"
    >
      <path
        fill-rule="evenodd"
        clip-rule="evenodd"
        d="M12 2C6.477 2 2 6.484 2 12.017c0 4.425 2.865 8.18 6.839 9.504.5.092.682-.217.682-.483 0-.237-.008-.868-.013-1.703-2.782.605-3.369-1.343-3.369-1.343-.454-1.158-1.11-1.466-1.11-1.466-.908-.62.069-.608.069-.608 1.003.07 1.53 1.032 1.53 1.032.892 1.53 2.341 1.088 2.91.832.092-.647.35-1.088.636-1.338-2.22-.253-4.555-1.113-4.555-4.951 0-1.093.39-1.988 1.029-2.688-.103-.253-.446-1.272.098-2.65 0 0 .84-.27 2.75 1.026A9.564 9.564 0 0 1 12 6.844a9.59 9.59 0 0 1 2.504.337c1.909-1.296 2.747-1.027 2.747-1.027.546 1.379.202 2.398.1 2.651.64.7 1.028 1.595 1.028 2.688 0 3.848-2.339 4.695-4.566 4.943.359.309.678.92.678 1.855 0 1.338-.012 2.419-.012 2.747 0 .268.18.58.688.482A10.02 10.02 0 0 0 22 12.017C22 6.484 17.522 2 12 2Z"
      />
    </svg>

    <!-- GitLab Tanuki -->
    <svg
      v-else-if="brandId === 'gitlab'"
      viewBox="0 0 24 24"
      :width="iconPx"
      :height="iconPx"
      fill="none"
    >
      <path d="M12 21.5L15.6 10.4H8.4L12 21.5Z" fill="#E24329" />
      <path d="M12 21.5L8.4 10.4H3.1L12 21.5Z" fill="#FC6D26" />
      <path d="M3.1 10.4L1.9 14.1c-.1.4 0 .8.4 1.1L12 21.5 3.1 10.4Z" fill="#FCA326" />
      <path d="M3.1 10.4h5.3L6.1 3.3c-.1-.4-.7-.4-.8 0L3.1 10.4Z" fill="#E24329" />
      <path d="M12 21.5l3.6-11.1h5.3L12 21.5Z" fill="#FC6D26" />
      <path d="M20.9 10.4l1.2 3.7c.1.4 0 .8-.4 1.1L12 21.5l8.9-11.1Z" fill="#FCA326" />
      <path d="M20.9 10.4h-5.3l2.3-7.1c.1-.4.7-.4.8 0l2.2 7.1Z" fill="#E24329" />
    </svg>

    <!-- xAI / Grok Slash -->
    <svg
      v-else-if="brandId === 'xai'"
      viewBox="0 0 24 24"
      :width="iconPx"
      :height="iconPx"
      fill="none"
    >
      <path
        d="M5 19L19 5M6 6l5 6m2 2 5 5"
        stroke="currentColor"
        stroke-width="2.2"
        stroke-linecap="round"
        stroke-linejoin="round"
      />
    </svg>

    <!-- Groq Geometric Ring -->
    <svg
      v-else-if="brandId === 'groq'"
      viewBox="0 0 24 24"
      :width="iconPx"
      :height="iconPx"
      fill="none"
    >
      <path
        d="M18.5 12a6.5 6.5 0 1 1-1.9-4.6M18.5 12h-5.5"
        stroke="currentColor"
        stroke-width="2.2"
        stroke-linecap="round"
        stroke-linejoin="round"
      />
    </svg>

    <!-- Custom Monogram Fallback -->
    <span v-else class="provider-monogram mono">{{ monogram }}</span>
  </span>
</template>

<style scoped>
.provider-logo {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  flex-shrink: 0;
  user-select: none;
}

.provider-logo--framed {
  border: 1px solid var(--ae-border-default);
  box-shadow:
    inset 0 1px 0 rgba(255, 255, 255, 0.12),
    0 2px 8px -2px rgba(0, 0, 0, 0.25);
  transition:
    transform var(--ae-duration-fast) var(--ae-ease-out-expo),
    box-shadow var(--ae-duration-fast) var(--ae-ease-standard);
}

.provider-logo--sm.provider-logo--framed {
  width: 28px;
  height: 28px;
  border-radius: 7px;
}

.provider-logo--md.provider-logo--framed {
  width: 40px;
  height: 40px;
  border-radius: 10px;
}

.provider-logo--lg.provider-logo--framed {
  width: 46px;
  height: 46px;
  border-radius: 12px;
}

.provider-monogram {
  font-size: 13px;
  font-weight: 700;
  letter-spacing: -0.02em;
}

.provider-logo--sm .provider-monogram {
  font-size: 10.5px;
}
</style>
