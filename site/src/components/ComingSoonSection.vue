<script setup>
const LOCAL_HARNESSES = [
  { name: "OpenCode", accent: "#F5BF42" },
  { name: "Gemini CLI", accent: "#58B4FF" },
  { name: "Aider", accent: "#E07A57" },
  { name: "Ollama", accent: "#34D399" },
  { name: "vLLM · llama.cpp", accent: "#8B7DFF" },
  { name: "Any Agent CLI", accent: "#34D399" },
];

const UPCOMING_FEATURES = [
  {
    id: "workflows",
    kicker: "WORKFLOWS",
    title: "Automatic agentic workflows",
    desc: "Trigger agents automatically when an event happens — a PR opens, a test fails, or an alert fires — or kick off reusable code-review and release workflows on demand.",
    accent: "#8B7DFF",
    icon: "workflow",
  },
  {
    id: "extensions",
    kicker: "EXTENSIONS",
    title: "Shareable custom extensions",
    desc: "Drop in community-built host tools, APIs, and approval gates — or package your own scripts cleanly to reuse across projects and machines.",
    accent: "#F5BF42",
    icon: "plug",
  },
];
</script>

<template>
  <section id="coming-soon" class="section" aria-labelledby="coming-soon-heading">
    <div class="container">
      <div class="section-head">
        <h2 id="coming-soon-heading">What&rsquo;s coming next.</h2>
        <p>Support for any agentic CLI, local models on your GPUs, and sharper workflows &mdash; built in the open.</p>
      </div>

      <!-- Featured Card: Any Agent CLI & Local Models -->
      <article class="cs-featured">
        <div class="cs-featured-top">
          <div class="cs-featured-copy">
            <div class="cs-eyebrow">
              <span class="cs-icon cs-icon--local" aria-hidden="true">
                <svg width="17" height="17" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round">
                  <rect x="4" y="4" width="16" height="16" rx="2" />
                  <rect x="9" y="9" width="6" height="6" />
                  <line x1="9" y1="1" x2="9" y2="4" />
                  <line x1="15" y1="1" x2="15" y2="4" />
                  <line x1="9" y1="20" x2="9" y2="23" />
                  <line x1="15" y1="20" x2="15" y2="23" />
                  <line x1="20" y1="9" x2="23" y2="9" />
                  <line x1="20" y1="14" x2="23" y2="14" />
                  <line x1="1" y1="9" x2="4" y2="9" />
                  <line x1="1" y1="14" x2="4" y2="14" />
                </svg>
              </span>
              <span class="cs-kicker mono">ANY AGENT CLI · LOCAL OR CLOUD</span>
            </div>

            <h3>Future-proof by design &mdash; run any agentic CLI, including local models.</h3>
            <p>
              Because MetroDeck runs real CLI sessions instead of locking you into one vendor wrapper, it can drive
              virtually any agentic CLI. We&rsquo;re expanding first-class support for open coding CLIs and local-model
              setups on your own GPUs &mdash; all with the same isolated sandboxes, live <code class="tmux-code mono">tmux</code>
              takeover, and host approvals.
            </p>
          </div>
          <span class="pill pill--warn mono">Coming soon</span>
        </div>

        <div class="cs-harness-strip mono" aria-label="Planned agentic CLIs and local model backends">
          <span
            v-for="item in LOCAL_HARNESSES"
            :key="item.name"
            class="cs-harness-pill"
            :style="{ '--cs-dot': item.accent }"
          >
            <i></i>
            {{ item.name }}
          </span>
        </div>
      </article>

      <!-- 2-Column Upcoming Features Row -->
      <div class="cs-grid">
        <article
          v-for="feat in UPCOMING_FEATURES"
          :key="feat.id"
          class="cs-card"
          :style="{ '--cs-accent': feat.accent }"
        >
          <div class="cs-card-head">
            <span class="cs-icon" aria-hidden="true">
              <svg v-if="feat.icon === 'workflow'" width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round">
                <circle cx="5" cy="6" r="2.5" />
                <circle cx="19" cy="6" r="2.5" />
                <circle cx="19" cy="18" r="2.5" />
                <path d="M7.5 6h9M5 8.5V14a4 4 0 0 0 4 4h7.5" />
              </svg>
              <svg v-else width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round">
                <path d="M12 22v-5" />
                <path d="M9 8V2" />
                <path d="M15 8V2" />
                <path d="M18 8v5a6 6 0 0 1-12 0V8z" />
              </svg>
            </span>
            <span class="cs-kicker mono">{{ feat.kicker }}</span>
          </div>

          <h4>{{ feat.title }}</h4>
          <p>{{ feat.desc }}</p>
        </article>
      </div>

      <!-- Simplified Experience & Open-Source Pledge Box -->
      <article class="cs-pledge">
        <div class="cs-pledge-top">
          <div class="cs-pledge-copy">
            <div class="cs-eyebrow">
              <span class="cs-icon cs-icon--pledge" aria-hidden="true">
                <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round">
                  <path d="M12 22s8-4 8-10V5l-8-3-8 3v7c0 6 8 10 8 10z" />
                  <path d="M9 12l2 2 4-4" />
                </svg>
              </span>
              <span class="cs-kicker mono">SIMPLIFIED EXPERIENCE</span>
            </div>

            <h3>All-in-one when you want it. Modular when you don&rsquo;t.</h3>
            <p>
              We&rsquo;re building a full-scale, enterprise-ready setup so you don&rsquo;t have to pick, wire up, and
              maintain every component yourself. Prefer to bring your own VMs, vaults, and self-hosted stack? You will
              always have that choice &mdash; <strong>we will never degrade open source for enterprise.</strong>
            </p>
          </div>
          <span class="pill pill--ok mono">Open-source pledge</span>
        </div>
      </article>
    </div>
  </section>
</template>
