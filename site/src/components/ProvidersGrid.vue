<script setup>
import { ref, onMounted } from "vue";
import { detectPlatform, usePlatformDownloads } from "../composables/useReleaseDownload.js";

const detectedOs = ref("unknown");
const { downloads } = usePlatformDownloads();

onMounted(() => {
  const detected = detectPlatform(
    navigator.userAgent || "",
    navigator.userAgentData?.platform || navigator.platform || ""
  );
  detectedOs.value = detected.os;
});

const PLATFORMS = [
  { id: "win", name: "Windows", available: true },
  { id: "mac", name: "macOS", available: true },
  { id: "linux", name: "Linux", available: true },
  { id: "android", name: "Android", available: true },
  { id: "ios", name: "iPhone", available: false },
];

const AGENTS = [
  {
    id: "claude",
    name: "Claude Code",
    accent: "#E07A57",
    bg: "rgba(217, 119, 87, 0.13)",
    border: "rgba(217, 119, 87, 0.34)",
  },
  {
    id: "codex",
    name: "Codex CLI",
    accent: "#10A37F",
    bg: "rgba(16, 163, 127, 0.13)",
    border: "rgba(16, 163, 127, 0.34)",
  },
  {
    id: "antigravity",
    name: "Antigravity",
    accent: "#6E8EFF",
    bg: "linear-gradient(135deg, rgba(56, 189, 248, 0.16), rgba(168, 85, 247, 0.15))",
    border: "rgba(110, 142, 255, 0.36)",
  },
];

const HOSTS = [
  {
    id: "proxmox",
    name: "Proxmox VE",
    desc: "KVM & Firecracker",
    accent: "#E57000",
    bg: "rgba(229, 112, 0, 0.13)",
    border: "rgba(229, 112, 0, 0.34)",
  },
  {
    id: "cloud",
    name: "Cloud VMs",
    desc: "AWS · Hetzner · DigitalOcean · Any VPS",
    accent: "#58B4FF",
    bg: "rgba(88, 180, 255, 0.13)",
    border: "rgba(88, 180, 255, 0.34)",
  },
  {
    id: "docker",
    name: "Local & Docker",
    desc: "Single box or container",
    accent: "#2496ED",
    bg: "rgba(36, 150, 237, 0.13)",
    border: "rgba(36, 150, 237, 0.34)",
  },
  {
    id: "ssh",
    name: "VPN & Remote SSH",
    desc: "NetBird · Tailscale · WireGuard",
    accent: "#94A3B8",
    bg: "rgba(148, 163, 184, 0.12)",
    border: "rgba(148, 163, 184, 0.30)",
  },
];
</script>

<template>
  <section id="providers" class="section">
    <div class="container">
      <div class="section-head">
        <h2>Bring your agents. Run them anywhere.</h2>
      </div>

      <!-- Full-Width Platforms Strip Above Agents & Infrastructure -->
      <div class="platforms-block">
        <div class="stack-tower-label mono">PLATFORMS</div>
        <div class="platforms-strip">
          <component
            :is="plat.available ? 'a' : 'article'"
            v-for="plat in PLATFORMS"
            :key="plat.id"
            class="platform-card"
            :class="{
              'is-yours': detectedOs === plat.id,
              'is-available': plat.available,
              'platform-card--download': plat.available,
              'is-soon': !plat.available,
            }"
            :href="plat.available ? downloads[plat.id]?.href : undefined"
            :download="plat.available && downloads[plat.id]?.isDirect ? downloads[plat.id].assetName : undefined"
            :title="
              plat.available
                ? downloads[plat.id]?.assetName
                  ? `Download ${downloads[plat.id].assetName} (Alpha build)`
                  : `Download MetroDeck for ${plat.name} (Alpha build)`
                : undefined
            "
          >
            <div class="platform-card-top">
              <span class="platform-icon" aria-hidden="true">
                <!-- Windows -->
                <svg v-if="plat.id === 'win'" width="17" height="17" viewBox="0 0 88 88" fill="currentColor">
                  <path d="M0 12.402l35.687-4.86.016 34.423-35.67.203zm35.67 33.529l.028 34.453L.028 75.48.026 45.7zm4.326-39.025L87.314 0v41.527l-47.318.376zm47.329 39.349l-.011 41.34-47.318-6.678-.066-34.739z" />
                </svg>
                <!-- macOS -->
                <svg v-else-if="plat.id === 'mac'" width="17" height="17" viewBox="0 0 814 1000" fill="currentColor">
                  <path d="M788.1 340.9c-5.8 4.5-108.2 62.2-108.2 190.5 0 148.4 130.3 200.9 134.2 202.2-.6 3.2-20.7 71.9-68.7 141.9-42.8 61.6-87.5 123.1-155.5 123.1s-85.5-39.5-164-39.5c-76.5 0-103.7 40.8-165.9 40.8s-105.6-57-155.5-127C46.7 790.7 0 663 0 541.8c0-194.4 126.4-297.5 250.8-297.5 66.1 0 121.2 43.4 162.7 43.4 39.5 0 101.1-46 176.3-46 28.5 0 130.9 2.6 198.3 99.2zm-234-181.5c31.1-36.9 53.1-88.1 53.1-139.3 0-7.1-.6-14.3-1.9-20.1-50.6 1.9-110.8 33.7-147.1 75.8-28.5 32.4-55.1 83.6-55.1 135.5 0 7.8 1.3 15.6 1.9 18.1 3.2.6 8.4 1.3 13.6 1.3 45.4 0 102.5-30.4 135.5-71.3z" />
                </svg>
                <!-- Linux -->
                <svg v-else-if="plat.id === 'linux'" width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round">
                  <rect x="3" y="4" width="18" height="16" rx="2.5" />
                  <polyline points="7 9 11 12 7 15" />
                  <line x1="13" y1="15" x2="17" y2="15" />
                </svg>
                <!-- Android -->
                <svg v-else-if="plat.id === 'android'" width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round">
                  <path d="M5 16v-2a7 7 0 0 1 14 0v2H5Z" />
                  <line x1="8.5" y1="5.5" x2="10" y2="7.5" />
                  <line x1="15.5" y1="5.5" x2="14" y2="7.5" />
                  <circle cx="9.5" cy="12" r="0.8" fill="currentColor" stroke="none" />
                  <circle cx="14.5" cy="12" r="0.8" fill="currentColor" stroke="none" />
                </svg>
                <!-- iPhone -->
                <svg v-else width="17" height="17" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round">
                  <rect x="6.5" y="2.5" width="11" height="19" rx="2.5" />
                  <line x1="10.5" y1="5.5" x2="13.5" y2="5.5" />
                  <circle cx="12" cy="18.25" r="0.8" fill="currentColor" stroke="none" />
                </svg>
              </span>

              <span v-if="detectedOs === plat.id" class="platform-yours-pill mono">Your OS</span>
              <span v-else-if="plat.available" class="platform-dl-glyph" aria-hidden="true">
                <svg width="13" height="13" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.1" stroke-linecap="round" stroke-linejoin="round">
                  <path d="M21 15v4a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2v-4" />
                  <polyline points="7 10 12 15 17 10" />
                  <line x1="12" y1="15" x2="12" y2="3" />
                </svg>
              </span>
            </div>

            <div class="platform-card-bottom">
              <strong>{{ plat.name }}</strong>
              <span v-if="plat.available" class="platform-status-swap mono">
                <span class="platform-status platform-status--rest is-live">Alpha build</span>
                <span class="platform-status platform-status--hover" aria-hidden="true">
                  <svg width="11" height="11" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.3" stroke-linecap="round" stroke-linejoin="round">
                    <path d="M12 3v12" />
                    <polyline points="7 10 12 15 17 10" />
                    <path d="M5 20h14" />
                  </svg>
                  Click to download
                </span>
              </span>
              <span v-else class="platform-status mono is-soon">Coming soon</span>
            </div>
          </component>
        </div>
      </div>

      <div class="stack-towers">
        <!-- Left Tower: Supported Agents -->
        <div class="stack-tower">
          <div class="stack-tower-label mono">AGENTS</div>
          <div class="stack-tower-list">
            <article
              v-for="item in AGENTS"
              :key="item.id"
              class="stack-card stack-card--row"
              :style="{ '--brand-border': item.border }"
            >
              <span
                class="stack-icon"
                :style="{ background: item.bg, borderColor: item.border, color: item.accent }"
                aria-hidden="true"
              >
                <!-- Claude / Anthropic Starburst -->
                <svg v-if="item.id === 'claude'" width="19" height="19" viewBox="0 0 24 24" fill="none">
                  <path
                    fill="currentColor"
                    d="M12.92 2.15a.92.92 0 0 0-1.84 0l-.42 6.84-4.27-5.38a.92.92 0 0 0-1.44 1.15l4.38 5.29-6.64-1.7a.92.92 0 0 0-.46 1.78l6.67 1.6-6.29 2.74a.92.92 0 1 0 .74 1.69l6.24-2.85-3.32 5.99a.92.92 0 0 0 1.61.9l3.21-6.05.42 6.84a.92.92 0 0 0 1.84 0l.42-6.84 3.21 6.05a.92.92 0 0 0 1.61-.9l-3.32-5.99 6.24 2.85a.92.92 0 1 0 .74-1.69l-6.29-2.74 6.67-1.6a.92.92 0 0 0-.46-1.78l-6.64 1.7 4.38-5.29a.92.92 0 1 0-1.44-1.15l-4.27 5.38-.42-6.84Z"
                  />
                </svg>

                <!-- Codex / OpenAI Blossom -->
                <svg v-else-if="item.id === 'codex'" width="19" height="19" viewBox="0 0 24 24" fill="currentColor">
                  <path
                    d="M22.282 9.821a5.985 5.985 0 0 0-.516-4.91 6.046 6.046 0 0 0-6.51-2.9A6.065 6.065 0 0 0 4.981 4.18a5.985 5.985 0 0 0-3.998 2.9 6.046 6.046 0 0 0 .743 7.097 5.98 5.98 0 0 0 .51 4.911 6.051 6.051 0 0 0 6.515 2.9A5.985 5.985 0 0 0 13.26 24a6.056 6.056 0 0 0 5.772-4.206 5.99 5.99 0 0 0 3.997-2.9 6.056 6.056 0 0 0-.747-7.073ZM13.26 22.43a4.476 4.476 0 0 1-2.876-1.04l.141-.081 4.779-2.758a.795.795 0 0 0 .392-.681v-6.737l2.02 1.168a.071.071 0 0 1 .038.052v5.583a4.504 4.504 0 0 1-4.494 4.494ZM3.6 18.304a4.47 4.47 0 0 1-.535-3.014l.142.085 4.783 2.759a.771.771 0 0 0 .78 0l5.843-3.369v2.332a.08.08 0 0 1-.033.062L9.74 19.95a4.5 4.5 0 0 1-6.14-1.646ZM2.34 7.896a4.485 4.485 0 0 1 2.366-1.973V11.6a.766.766 0 0 0 .388.676l5.815 3.355-2.02 1.168a.076.076 0 0 1-.071 0l-4.83-2.786A4.504 4.504 0 0 1 2.34 7.896Zm16.597 3.855-5.833-3.387L15.119 7.2a.076.076 0 0 1 .071 0l4.83 2.791a4.494 4.494 0 0 1-.676 8.105v-5.678a.79.79 0 0 0-.407-.667Zm2.01-3.023-.141-.085-4.774-2.782a.776.776 0 0 0-.785 0L9.409 9.23V6.897a.066.066 0 0 1 .028-.061l4.83-2.787a4.5 4.5 0 0 1 6.68 4.66Zm-12.64 4.135-2.02-1.164a.08.08 0 0 1-.038-.057V6.075a4.5 4.5 0 0 1 7.375-3.453l-.142.08L8.704 5.46a.795.795 0 0 0-.393.681Zm1.097-2.365 2.602-1.5 2.607 1.5v2.999l-2.597 1.5-2.607-1.5Z"
                  />
                </svg>

                <!-- Antigravity / Gemini Sparkle -->
                <svg v-else width="19" height="19" viewBox="0 0 24 24" fill="none">
                  <defs>
                    <linearGradient id="providers-agy-grad" x1="2" y1="2" x2="22" y2="22" gradientUnits="userSpaceOnUse">
                      <stop offset="0%" stop-color="#38BDF8" />
                      <stop offset="48%" stop-color="#4F8BFF" />
                      <stop offset="100%" stop-color="#C084FC" />
                    </linearGradient>
                  </defs>
                  <path
                    fill="url(#providers-agy-grad)"
                    d="M12 1.75c.72 5.56 4.69 9.53 10.25 10.25-5.56.72-9.53 4.69-10.25 10.25-.72-5.56-4.69-9.53-10.25-10.25C7.31 11.28 11.28 7.31 12 1.75Z"
                  />
                </svg>
              </span>

              <div class="stack-card-copy">
                <h3>{{ item.name }}</h3>
              </div>
            </article>
          </div>
        </div>

        <!-- Right Tower: Supported Infrastructure -->
        <div class="stack-tower">
          <div class="stack-tower-label mono">INFRASTRUCTURE</div>
          <div class="stack-tower-list">
            <article
              v-for="item in HOSTS"
              :key="item.id"
              class="stack-card stack-card--row"
              :style="{ '--brand-border': item.border }"
            >
              <span
                class="stack-icon"
                :style="{ background: item.bg, borderColor: item.border, color: item.accent }"
                aria-hidden="true"
              >
                <!-- Proxmox VE Interlocking Chevrons -->
                <svg v-if="item.id === 'proxmox'" width="19" height="19" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round">
                  <path d="M4.5 5.5 11 12l-6.5 6.5" />
                  <path d="M19.5 5.5 13 12l6.5 6.5" />
                  <path d="M8.5 5.5 12 9l3.5-3.5" opacity="0.55" />
                  <path d="M8.5 18.5 12 15l3.5 3.5" opacity="0.55" />
                </svg>

                <!-- Cloud VMs Mark -->
                <svg v-else-if="item.id === 'cloud'" width="19" height="19" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round">
                  <path d="M17.5 18H7a4.5 4.5 0 0 1-.4-9A5.5 5.5 0 0 1 17.3 7.7 4 4 0 0 1 17.5 18Z" />
                </svg>

                <!-- Docker Containers Mark -->
                <svg v-else-if="item.id === 'docker'" width="19" height="19" viewBox="0 0 24 24" fill="currentColor">
                  <rect x="4" y="9" width="3" height="2.7" rx="0.4" />
                  <rect x="7.8" y="9" width="3" height="2.7" rx="0.4" />
                  <rect x="11.6" y="9" width="3" height="2.7" rx="0.4" />
                  <rect x="7.8" y="5.5" width="3" height="2.7" rx="0.4" />
                  <rect x="11.6" y="5.5" width="3" height="2.7" rx="0.4" />
                  <path d="M21.4 11.8c-.7-.5-1.9-.6-2.8-.4-.2-1-.9-1.9-1.8-2.5l-.4-.3-.3.4c-.5.8-.7 2-.5 3-.4.2-1 .5-1.9.5H2.5c-.2 1.7.1 3.7 1.3 5.2 1.3 1.6 3.3 2.3 6 2.3 5.7 0 9.9-2.6 11.9-7.4.8 0 2.4 0 3.2-1.6l.1-.2-.6-.4c-.5-.3-1.4-.3-2-.2Z" opacity="0.92" />
                </svg>

                <!-- VPN & Mesh SSH 3x3 Nodes -->
                <svg v-else width="18" height="18" viewBox="0 0 24 24" fill="currentColor">
                  <circle cx="5.5" cy="5.5" r="2.1" opacity="0.35" />
                  <circle cx="12" cy="5.5" r="2.1" opacity="0.35" />
                  <circle cx="18.5" cy="5.5" r="2.1" opacity="0.35" />
                  <circle cx="5.5" cy="12" r="2.1" fill="#E2E8F0" />
                  <circle cx="12" cy="12" r="2.1" fill="#8B7DFF" />
                  <circle cx="18.5" cy="12" r="2.1" fill="#E2E8F0" />
                  <circle cx="5.5" cy="18.5" r="2.1" opacity="0.35" />
                  <circle cx="12" cy="18.5" r="2.1" fill="#E2E8F0" />
                  <circle cx="18.5" cy="18.5" r="2.1" opacity="0.35" />
                </svg>
              </span>

              <div class="stack-card-copy">
                <h3>{{ item.name }}</h3>
                <p>{{ item.desc }}</p>
              </div>
            </article>
          </div>
        </div>
      </div>
    </div>
  </section>
</template>
