<script setup>
const SECRET_BACKENDS = [
  {
    id: "bitwarden",
    name: "Bitwarden",
    accent: "#4A8BFF",
    bg: "rgba(23, 93, 220, 0.14)",
    border: "rgba(74, 139, 255, 0.36)",
  },
  {
    id: "onepassword",
    name: "1Password",
    accent: "#289EFF",
    bg: "rgba(0, 148, 245, 0.13)",
    border: "rgba(40, 158, 255, 0.34)",
  },
  {
    id: "vault",
    name: "HashiCorp Vault",
    accent: "#F5C43D",
    bg: "rgba(245, 196, 61, 0.12)",
    border: "rgba(245, 196, 61, 0.32)",
  },
  {
    id: "local-e2ee",
    name: "Local/Self-Host E2EE Vault",
    accent: "#34D399",
    bg: "rgba(52, 211, 153, 0.12)",
    border: "rgba(52, 211, 153, 0.32)",
  },
];

const SYNC_BACKENDS = [
  {
    id: "gdrive",
    name: "Google Drive",
    accent: "#4285F4",
    bg: "linear-gradient(135deg, rgba(66, 133, 244, 0.15), rgba(15, 157, 88, 0.12))",
    border: "rgba(66, 133, 244, 0.34)",
  },
  {
    id: "git",
    name: "Private Git",
    accent: "#F05032",
    bg: "rgba(240, 80, 50, 0.13)",
    border: "rgba(240, 80, 50, 0.34)",
  },
  {
    id: "icloud",
    name: "iCloud & Folder Sync",
    accent: "#58B4FF",
    bg: "rgba(88, 180, 255, 0.13)",
    border: "rgba(88, 180, 255, 0.34)",
  },
  {
    id: "nas",
    name: "NAS / External DB",
    accent: "#8B7DFF",
    bg: "rgba(139, 125, 255, 0.14)",
    border: "rgba(139, 125, 255, 0.36)",
  },
];

const VPN_BACKENDS = [
  {
    id: "netbird",
    name: "NetBird",
    accent: "#F68330",
    bg: "rgba(246, 131, 48, 0.14)",
    border: "rgba(246, 131, 48, 0.36)",
  },
  {
    id: "tailscale",
    name: "Tailscale",
    accent: "#58B4FF",
    bg: "rgba(148, 163, 184, 0.12)",
    border: "rgba(148, 163, 184, 0.32)",
  },
  {
    id: "wireguard",
    name: "WireGuard",
    accent: "#FA7082",
    bg: "rgba(200, 30, 58, 0.14)",
    border: "rgba(250, 112, 130, 0.34)",
  },
];
</script>

<template>
  <section id="secrets-sync" class="section">
    <div class="container">
      <div class="section-head">
        <h2>How we handle secrets and data sync.</h2>
      </div>

      <div class="security-sync-grid">
        <!-- Left Column: Secrets -->
        <div class="ss-column">
          <article class="ss-card ss-card--secrets">
            <div class="ss-eyebrow">
              <span class="ss-icon ss-icon--secrets" aria-hidden="true">
                <svg width="17" height="17" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round">
                  <rect x="4" y="11" width="16" height="10" rx="2" />
                  <path d="M8 11V7a4 4 0 0 1 8 0v4" />
                  <circle cx="12" cy="16" r="1.2" fill="currentColor" stroke="none" />
                </svg>
              </span>
              <span class="ss-kicker mono">SECRETS</span>
            </div>

            <h3 class="ss-headline">Keep secrets in your own vault.</h3>
            <p class="ss-copy">
              Connect Bitwarden, Vaultwarden, 1Password, OpenBao, or a local vault with E2EE sync
              once on your control plane. Every other machine runs on per-infra rotating
              short-lived leases with automatic reuse-detection revocation and RAM-backed secret
              brokering &mdash; only granted to what you approve.
            </p>
          </article>

          <div class="ss-brand-rows">
            <div
              v-for="item in SECRET_BACKENDS"
              :key="item.id"
              class="ss-brand-row"
              :style="{ '--brand-border': item.border }"
            >
              <span
                class="ss-brand-icon"
                :style="{ background: item.bg, borderColor: item.border, color: item.accent }"
                aria-hidden="true"
              >
                <svg v-if="item.id === 'bitwarden'" width="17" height="17" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round">
                  <path d="M12 3 5 6v6c0 4.6 3 7.8 7 9 4-1.2 7-4.4 7-9V6l-7-3Z" />
                  <path d="M12 3v18" opacity="0.55" />
                  <path d="M12 3l7 3v6c0 4.6-3 7.8-7 9V3Z" fill="currentColor" opacity="0.28" stroke="none" />
                </svg>
                <svg v-else-if="item.id === 'onepassword'" width="17" height="17" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2">
                  <circle cx="12" cy="12" r="8.5" />
                  <circle cx="12" cy="12" r="4.2" opacity="0.55" />
                  <rect x="10.8" y="8.5" width="2.4" height="7" rx="1" fill="currentColor" stroke="none" />
                </svg>
                <svg v-else-if="item.id === 'vault'" width="17" height="17" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.1" stroke-linecap="round" stroke-linejoin="round">
                  <path d="M4.5 5.5 12 20l7.5-14.5H4.5Z" />
                  <circle cx="12" cy="11" r="1.4" fill="currentColor" stroke="none" />
                </svg>
                <svg v-else width="17" height="17" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round">
                  <rect x="5" y="11" width="14" height="9" rx="2" />
                  <path d="M8.5 11V7.5a3.5 3.5 0 0 1 7 0V11" />
                </svg>
              </span>
              <strong>{{ item.name }}</strong>
            </div>
          </div>
        </div>

        <!-- Right Column: Data Sync -->
        <div class="ss-column">
          <article class="ss-card ss-card--sync">
            <div class="ss-eyebrow">
              <span class="ss-icon ss-icon--sync" aria-hidden="true">
                <svg width="17" height="17" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round">
                  <path d="M21 12a9 9 0 0 0-15.5-6.3L3 8" />
                  <path d="M3 3v5h5" />
                  <path d="M3 12a9 9 0 0 0 15.5 6.3L21 16" />
                  <path d="M16 16h5v5" />
                </svg>
              </span>
              <span class="ss-kicker mono">DATA SYNC</span>
            </div>

            <h3 class="ss-headline">Sync your fleet, not your laptop.</h3>
            <p class="ss-copy">
              Your phone pairs to Data Sync for projects and machine endpoints, then connects
              straight to remote machines over VPN &mdash; backed by a UUIDv7 outbox so choppy
              retries never double-send.
            </p>
          </article>

          <div class="ss-brand-rows">
            <div
              v-for="item in SYNC_BACKENDS"
              :key="item.id"
              class="ss-brand-row"
              :style="{ '--brand-border': item.border }"
            >
              <span
                class="ss-brand-icon"
                :style="{ background: item.bg, borderColor: item.border, color: item.accent }"
                aria-hidden="true"
              >
                <svg v-if="item.id === 'gdrive'" width="17" height="17" viewBox="0 0 24 24" fill="none">
                  <path d="M8.6 4.5h6.8l5.8 10h-6.8l-5.8-10Z" fill="#F4B400" />
                  <path d="M2.8 14.5 8.6 4.5l3.4 5.9-5.8 10-3.4-5.9Z" fill="#0F9D58" />
                  <path d="M6.2 20.4h11.6l3.4-5.9H9.6l-3.4 5.9Z" fill="#4285F4" />
                </svg>
                <svg v-else-if="item.id === 'git'" width="17" height="17" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round">
                  <circle cx="6" cy="6" r="2.2" />
                  <circle cx="18" cy="8" r="2.2" />
                  <circle cx="6" cy="18" r="2.2" />
                  <path d="M6 8.2v7.6M18 10.2c0 3.2-2.8 4.8-12 5.6" />
                </svg>
                <svg v-else-if="item.id === 'icloud'" width="17" height="17" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round">
                  <path d="M17.5 18.5H8.5a4.5 4.5 0 1 1 .9-8.9A5.5 5.5 0 0 1 20 12a3.8 3.8 0 0 1-2.5 6.5Z" />
                </svg>
                <svg v-else width="17" height="17" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round">
                  <ellipse cx="12" cy="6.5" rx="7.5" ry="3" />
                  <path d="M4.5 6.5v11c0 1.66 3.36 3 7.5 3s7.5-1.34 7.5-3v-11" />
                  <path d="M4.5 12c0 1.66 3.36 3 7.5 3s7.5-1.34 7.5-3" />
                </svg>
              </span>
              <strong>{{ item.name }}</strong>
            </div>
          </div>
        </div>
      </div>

      <!-- Underneath: Protect Your Network, With VPN Support -->
      <div class="ss-vpn-block">
        <article class="ss-card ss-card--vpn">
          <div class="ss-eyebrow">
            <span class="ss-icon ss-icon--vpn" aria-hidden="true">
              <svg width="17" height="17" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round">
                <path d="M12 3 5 6v6c0 4.6 3 7.8 7 9 4-1.2 7-4.4 7-9V6l-7-3Z" />
                <circle cx="12" cy="11.5" r="2.2" />
                <path d="M12 13.7v2.8" />
              </svg>
            </span>
            <span class="ss-kicker mono">NETWORK PROTECTION</span>
          </div>

          <h3 class="ss-headline">Protect your network, with VPN support.</h3>
          <p class="ss-copy">
            Never expose your daemon or homelab ports to the public internet. Connect your phone,
            desktop, and remote machines strictly over private encrypted mesh tunnels.
          </p>
        </article>

        <div class="ss-vpn-rows">
          <div
            v-for="vpn in VPN_BACKENDS"
            :key="vpn.id"
            class="ss-brand-row"
            :style="{ '--brand-border': vpn.border }"
          >
            <span
              class="ss-brand-icon"
              :style="{ background: vpn.bg, borderColor: vpn.border, color: vpn.accent }"
              aria-hidden="true"
            >
              <!-- NetBird Geometric Wing Mark -->
              <svg v-if="vpn.id === 'netbird'" width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round">
                <path d="M3.5 16.5 10 6l5 4.5 5.5-3.5-4.5 9.5H3.5Z" />
                <circle cx="14.5" cy="11.5" r="1" fill="currentColor" stroke="none" />
              </svg>
              <!-- Tailscale 3x3 Mesh -->
              <svg v-else-if="vpn.id === 'tailscale'" width="17" height="17" viewBox="0 0 24 24" fill="currentColor">
                <circle cx="6" cy="6" r="2" opacity="0.35" />
                <circle cx="12" cy="6" r="2" opacity="0.35" />
                <circle cx="18" cy="6" r="2" opacity="0.35" />
                <circle cx="6" cy="12" r="2" fill="#E2E8F0" />
                <circle cx="12" cy="12" r="2" fill="#58B4FF" />
                <circle cx="18" cy="12" r="2" fill="#E2E8F0" />
                <circle cx="6" cy="18" r="2" opacity="0.35" />
                <circle cx="12" cy="18" r="2" fill="#E2E8F0" />
                <circle cx="18" cy="18" r="2" opacity="0.35" />
              </svg>
              <!-- WireGuard Tunnel Shield -->
              <svg v-else width="17" height="17" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round">
                <circle cx="12" cy="12" r="8.5" />
                <path d="M8.5 14.5c1-3.5 2.5-6 5.5-6 1.2 0 2 .8 2 1.8 0 1.4-1.2 2.2-2.8 2.2h-1.4" />
                <circle cx="14.2" cy="10.2" r="0.8" fill="currentColor" stroke="none" />
              </svg>
            </span>
            <strong>{{ vpn.name }}</strong>
          </div>
        </div>
      </div>
    </div>
  </section>
</template>
