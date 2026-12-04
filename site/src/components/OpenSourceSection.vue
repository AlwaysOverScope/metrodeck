<script setup>
const REPOS = [
  {
    name: "AlwaysOverScope/metrodeck",
    desc: "Control plane daemon, CLI, tools SDK & Desktop / Mobile UI",
    href: "https://github.com/AlwaysOverScope/metrodeck",
    lang: "Rust · Vue",
  },
  {
    name: "AlwaysOverScope/lock-ai",
    desc: "Zero-trust Firecracker, Bubblewrap & QEMU agent sandboxes",
    href: "https://github.com/AlwaysOverScope/lock-ai",
    lang: "Rust",
  },
  {
    name: "AlwaysOverScope/metrodeck-infra",
    desc: "Remote Linux & Proxmox fleet node daemon",
    href: "https://github.com/AlwaysOverScope/metrodeck-infra",
    lang: "Rust",
  },
];
</script>

<template>
  <section id="open-source" class="section">
    <div class="container">
      <div class="section-head">
        <h2>Open source. Inspect every line.</h2>
      </div>

      <div class="oss-grid">
        <article class="ss-card ss-card--oss">
          <div class="ss-eyebrow">
            <span class="ss-icon ss-icon--oss" aria-hidden="true">
              <svg width="17" height="17" viewBox="0 0 24 24" fill="currentColor">
                <path
                  d="M12 2C6.477 2 2 6.484 2 12.017c0 4.425 2.865 8.18 6.839 9.504.5.092.682-.217.682-.483 0-.237-.008-.868-.013-1.703-2.782.605-3.369-1.343-3.369-1.343-.454-1.158-1.11-1.466-1.11-1.466-.908-.62.069-.608.069-.608 1.003.07 1.53 1.032 1.53 1.032.892 1.53 2.341 1.088 2.91.832.092-.647.35-1.088.636-1.338-2.22-.253-4.555-1.113-4.555-4.951 0-1.093.39-1.988 1.029-2.688-.103-.253-.446-1.272.098-2.65 0 0 .84-.27 2.75 1.026A9.564 9.564 0 0112 6.844c.85.004 1.705.115 2.504.337 1.909-1.296 2.747-1.027 2.747-1.027.546 1.379.202 2.398.1 2.651.64.7 1.028 1.595 1.028 2.688 0 3.848-2.339 4.695-4.566 4.943.359.309.678.92.678 1.855 0 1.338-.012 2.419-.012 2.747 0 .268.18.58.688.482A10.019 10.019 0 0022 12.017C22 6.484 17.522 2 12 2z"
                />
              </svg>
            </span>
            <span class="ss-kicker mono">MIT OR APACHE-2.0</span>
          </div>

          <h3 class="ss-headline">Built to be extensible. No black boxes.</h3>
          <p class="ss-copy">
            MetroDeck is dual-licensed open source built in Rust and Vue &mdash; designed to be
            extended with your own host tools, custom extensions, and workflows. Bring your own
            agent subscriptions, self-host every binary, and audit the exact policy and sync code
            running on your hardware.
          </p>

          <div class="oss-actions">
            <a
              href="https://github.com/AlwaysOverScope/metrodeck"
              target="_blank"
              rel="noopener noreferrer"
              class="btn btn-secondary"
            >
              View on GitHub
              <svg width="13" height="13" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
                <path d="M7 17L17 7M8 7h9v9" />
              </svg>
            </a>
          </div>
        </article>

        <div class="oss-repo-list">
          <a
            v-for="repo in REPOS"
            :key="repo.name"
            :href="repo.href"
            target="_blank"
            rel="noopener noreferrer"
            class="oss-repo-row"
          >
            <div class="oss-repo-top">
              <strong class="mono">{{ repo.name }}</strong>
              <span class="oss-lang mono">{{ repo.lang }}</span>
            </div>
            <p>{{ repo.desc }}</p>
          </a>
        </div>
      </div>
    </div>
  </section>
</template>
