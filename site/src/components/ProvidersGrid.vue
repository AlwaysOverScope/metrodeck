<script setup>
import { ref } from "vue";

const topology = ref("shared");

const STACK = [
  {
    name: "Claude Code",
    tag: "agent",
    desc: "Isolated login — never reads your personal machine config.",
    icon: "star",
  },
  {
    name: "Codex CLI",
    tag: "agent",
    desc: "Scoped credentials mounted read-only inside sandboxes.",
    icon: "term",
  },
  {
    name: "Antigravity",
    tag: "agent",
    desc: "Multi-agent sessions with a built-in Clawtree board.",
    icon: "spark",
  },
  {
    name: "Proxmox VE",
    tag: "host",
    desc: "Clone VM templates and run nested Firecracker microVMs.",
    icon: "cube",
  },
  {
    name: "Local & Docker",
    tag: "host",
    desc: "Run lightweight sandboxes on a single Linux box or container.",
    icon: "box",
  },
  {
    name: "Remote SSH",
    tag: "host",
    desc: "Connect worker boxes over Tailscale or WireGuard.",
    icon: "globe",
  },
];
</script>

<template>
  <section id="providers" class="section">
    <div class="container">
      <div class="section-head">
        <span class="overline">03 // AGENTS &amp; HOSTING</span>
        <h2>Bring your agents. Run them anywhere.</h2>
        <p>
          Use the coding agents you already pay for on bare metal, Docker, Proxmox, or remote SSH machines.
        </p>
      </div>

      <div class="stack-grid">
        <article v-for="item in STACK" :key="item.name" class="stack-card">
          <div class="stack-card-head">
            <span class="stack-icon" aria-hidden="true">
              <svg v-if="item.icon === 'star'" width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round"><path d="M12 3v18M3 12h18M5.6 5.6l12.8 12.8M18.4 5.6L5.6 18.4" /></svg>
              <svg v-else-if="item.icon === 'term'" width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><polyline points="4 17 10 11 4 5" /><line x1="12" y1="19" x2="20" y2="19" /></svg>
              <svg v-else-if="item.icon === 'spark'" width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><path d="M12 3l3.2 7.2L22 12l-6.8 1.8L12 21l-3.2-7.2L2 12l6.8-1.8L12 3z" /></svg>
              <svg v-else-if="item.icon === 'cube'" width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><path d="M12 3L4 7.5v9L12 21l8-4.5v-9L12 3z" /><path d="M4 7.5L12 12l8-4.5M12 12v9" /></svg>
              <svg v-else-if="item.icon === 'box'" width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><rect x="3" y="5" width="18" height="14" rx="2" /><path d="M7 9h4M7 13h10" /></svg>
              <svg v-else width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><circle cx="12" cy="12" r="9" /><path d="M3 12h18M12 3a14 14 0 010 18M12 3a14 14 0 000 18" /></svg>
            </span>
            <span class="pill pill--muted">{{ item.tag }}</span>
          </div>
          <h3>{{ item.name }}</h3>
          <p>{{ item.desc }}</p>
        </article>
      </div>

      <div class="topology-bar">
        <div>
          <strong style="font-size: 14.5px; display: block">
            {{ topology === "shared" ? "One shared VM" : "One VM per project" }}
          </strong>
          <span style="font-size: 13px; color: var(--ae-text-secondary)">
            {{
              topology === "shared"
                ? "Run multiple agents together on a single lean homelab host."
                : "Give each client or side project its own dedicated VM you can shut down overnight."
            }}
          </span>
        </div>

        <div class="mc-seg">
          <button
            type="button"
            class="mc-seg-btn"
            :class="{ 'is-active': topology === 'shared' }"
            @click="topology = 'shared'"
          >
            Shared VM
          </button>
          <button
            type="button"
            class="mc-seg-btn"
            :class="{ 'is-active': topology === 'dedicated' }"
            @click="topology = 'dedicated'"
          >
            VM per Project
          </button>
        </div>
      </div>
    </div>
  </section>
</template>
