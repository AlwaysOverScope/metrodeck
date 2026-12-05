<script setup>
const SHIPPED_ITEMS = [
  "Sandboxed Claude Code, Codex CLI & Antigravity running on live tmux",
  "Windows, macOS, Linux & Android Alpha builds with E2EE sync",
];

const LOCAL_HARNESSES = [
  { name: "OpenCode", accent: "#F5BF42" },
  { name: "Gemini CLI", accent: "#58B4FF" },
  { name: "Aider", accent: "#E07A57" },
  { name: "Ollama", accent: "#34D399" },
  { name: "vLLM · llama.cpp", accent: "#8B7DFF" },
  { name: "Any Agent CLI", accent: "#34D399" },
];

const TODO_BLOCKS = [
  {
    id: "any-cli",
    status: "IN PROGRESS",
    statusTone: "ok",
    kicker: "ANY AGENT CLI · LOCAL OR CLOUD",
    title: "Run any agentic CLI, including local models on your GPUs",
    desc: "Because MetroDeck runs real CLI sessions instead of locking you into one vendor wrapper, it can drive virtually any agentic CLI. We're expanding first-class support for open coding CLIs and local-model setups on your own GPUs, all with the same isolated sandboxes, live tmux takeover, and host approvals.",
    accent: "#34D399",
    icon: "chip",
    pills: LOCAL_HARNESSES,
  },
  {
    id: "acp",
    status: "INVESTIGATING",
    statusTone: "sky",
    kicker: "PROTOCOL RESEARCH · ACP",
    title: "Evaluating Agent Client Protocol (ACP) support",
    desc: "We want to investigate ACP (Agent Client Protocol) to see if we want to support it as an optional mode alongside native CLIs. It could bring structured streaming and broader agent compatibility, though we are weighing an important trade-off:",
    boldTail: "supporting ACP could mean losing direct tmux attachment for those sessions.",
    accent: "#58B4FF",
    icon: "protocol",
  },
  {
    id: "workflows",
    status: "NEXT UP",
    statusTone: "accent",
    kicker: "WORKFLOWS",
    title: "Automatic agentic workflows",
    desc: "Trigger agents automatically when an event happens (a PR opens, a test fails, or an alert fires), or kick off reusable code-review and release workflows on demand.",
    accent: "#8B7DFF",
    icon: "workflow",
  },
  {
    id: "extensions",
    status: "PLANNED",
    statusTone: "warn",
    kicker: "EXTENSIONS",
    title: "Shareable custom extensions",
    desc: "Drop in community-built host tools, APIs, and approval gates, or package your own scripts cleanly to reuse across projects and machines.",
    accent: "#F5BF42",
    icon: "plug",
  },
  {
    id: "simplified",
    status: "OPEN-SOURCE PLEDGE",
    statusTone: "pledge",
    kicker: "SIMPLIFIED EXPERIENCE",
    title: "All-in-one when you want it. Modular when you don't.",
    desc: "We're building a full-scale, enterprise-ready setup so you don't have to pick, wire up, and maintain every component yourself. Prefer to bring your own VMs, vaults, and self-hosted stack? You will always have that choice.",
    boldTail: "We will never degrade open source for enterprise.",
    accent: "#34D399",
    icon: "shield",
  },
];
</script>

<template>
  <section id="coming-soon" class="section" aria-labelledby="coming-soon-heading">
    <div class="container">
      <div class="section-head">
        <h2 id="coming-soon-heading">What&rsquo;s coming next.</h2>
        <p>Support for any agentic CLI, local models on your GPUs, and sharper workflows, built in the open.</p>
      </div>

      <!-- Stylized Roadmap Todo Board -->
      <div class="rm-board">
        <header class="rm-board-head">
          <div class="rm-board-file mono">
            <span class="rm-file-icon" aria-hidden="true">
              <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round">
                <rect x="3" y="5" width="6" height="6" rx="1.2" />
                <path d="m4.8 8 1.1 1.1 2.1-2.2" />
                <line x1="13" y1="8" x2="21" y2="8" />
                <rect x="3" y="13" width="6" height="6" rx="1.2" />
                <line x1="13" y1="16" x2="21" y2="16" />
              </svg>
            </span>
            <strong>ROADMAP.md</strong>
            <span class="rm-branch-pill">main</span>
          </div>

          <div class="rm-progress mono" aria-label="Roadmap progress: 2 shipped, 5 upcoming">
            <span class="rm-progress-count">2 shipped · 5 upcoming</span>
            <span class="rm-progress-track" aria-hidden="true">
              <span class="rm-progress-fill" style="width: 29%"></span>
            </span>
          </div>
        </header>

        <div class="rm-board-body">
          <!-- Completed / Shipped Strip -->
          <div class="rm-shipped-list" aria-label="Recently shipped">
            <div v-for="item in SHIPPED_ITEMS" :key="item" class="rm-shipped-row">
              <span class="rm-check rm-check--done" aria-hidden="true">
                <svg width="11" height="11" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="3" stroke-linecap="round" stroke-linejoin="round">
                  <polyline points="20 6 9 17 4 12" />
                </svg>
              </span>
              <span class="rm-shipped-text">{{ item }}</span>
              <span class="rm-shipped-tag mono">Shipped</span>
            </div>
          </div>

          <div class="rm-divider" aria-hidden="true">
            <span class="mono">NEXT UP</span>
          </div>

          <!-- Stylized Todo Blocks -->
          <div class="rm-todo-stack">
            <article
              v-for="item in TODO_BLOCKS"
              :key="item.id"
              class="rm-todo-block"
              :class="{ 'rm-todo-block--pledge': item.id === 'simplified' }"
              :style="{ '--rm-accent': item.accent }"
            >
              <span class="rm-check rm-check--open" aria-hidden="true">
                <span class="rm-check-dot"></span>
              </span>

              <div class="rm-todo-main">
                <div class="rm-todo-top">
                  <div class="rm-todo-meta">
                    <span class="rm-icon" aria-hidden="true">
                      <svg v-if="item.icon === 'chip'" width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round">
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
                      <svg v-else-if="item.icon === 'protocol'" width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round">
                        <path d="M7 16l-4-4 4-4" />
                        <path d="M17 8l4 4-4 4" />
                        <line x1="3" y1="12" x2="21" y2="12" />
                      </svg>
                      <svg v-else-if="item.icon === 'workflow'" width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round">
                        <circle cx="5" cy="6" r="2.5" />
                        <circle cx="19" cy="6" r="2.5" />
                        <circle cx="19" cy="18" r="2.5" />
                        <path d="M7.5 6h9M5 8.5V14a4 4 0 0 0 4 4h7.5" />
                      </svg>
                      <svg v-else-if="item.icon === 'plug'" width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round">
                        <path d="M12 22v-5" />
                        <path d="M9 8V2" />
                        <path d="M15 8V2" />
                        <path d="M18 8v5a6 6 0 0 1-12 0V8z" />
                      </svg>
                      <svg v-else width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round">
                        <path d="M12 22s8-4 8-10V5l-8-3-8 3v7c0 6 8 10 8 10z" />
                        <path d="M9 12l2 2 4-4" />
                      </svg>
                    </span>
                    <span class="rm-kicker mono">{{ item.kicker }}</span>
                  </div>

                  <span class="rm-status-pill mono" :class="`rm-status-pill--${item.statusTone}`">
                    {{ item.status }}
                  </span>
                </div>

                <h3>{{ item.title }}</h3>
                <p>
                  {{ item.desc }}
                  <strong v-if="item.boldTail"> {{ item.boldTail }}</strong>
                </p>

                <div v-if="item.pills" class="cs-harness-strip mono" aria-label="Planned agentic CLIs and local model backends">
                  <span
                    v-for="pill in item.pills"
                    :key="pill.name"
                    class="cs-harness-pill"
                    :style="{ '--cs-dot': pill.accent }"
                  >
                    <i></i>
                    {{ pill.name }}
                  </span>
                </div>
              </div>
            </article>
          </div>
        </div>
      </div>
    </div>
  </section>
</template>
