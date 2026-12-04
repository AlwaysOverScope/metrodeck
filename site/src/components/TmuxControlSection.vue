<script setup>
import { ref, nextTick, onBeforeUnmount } from "vue";

const viewMode = ref("tmux"); // "tmux" | "chat"
const draft = ref("");
const isThinking = ref(false);
const scrollBodyRef = ref(null);
const cliInputRef = ref(null);
const chatInputRef = ref(null);

let turnSeq = 2;
const timers = new Set();

const turns = ref([
  {
    id: 1,
    prompt: "Prevent duplicate invoices if a request retries.",
    worklogSummary: "Worked · 2 tool calls",
    worklogMeta: "invoice.rs · tests",
    tools: [
      { fn: "Update", arg: "invoice.rs", out: "Added retry guard (+14 -2)", ok: false },
      { fn: "Bash", arg: "cargo test", out: "4 passed (0.42s)", ok: true },
    ],
    reply: "Added a retry guard in invoice.rs so dropped connections never send the same invoice twice. All 4 billing tests pass.",
    shortReply: "Added a retry guard in invoice.rs — all 4 billing tests pass.",
  },
]);

function scrollToBottom() {
  nextTick(() => {
    const el = scrollBodyRef.value;
    if (el) el.scrollTop = el.scrollHeight;
  });
}

function switchMode(mode) {
  viewMode.value = mode;
  nextTick(() => {
    scrollToBottom();
    if (mode === "tmux") cliInputRef.value?.focus({ preventScroll: true });
    else chatInputRef.value?.focus({ preventScroll: true });
  });
}

function buildAgentTurn(promptText) {
  const low = promptText.toLowerCase();

  if (low.includes("test") || low.includes("cargo") || low.includes("vitest")) {
    return {
      worklogSummary: "Worked · 1 tool call",
      worklogMeta: "cargo test",
      tools: [{ fn: "Bash", arg: "cargo test --workspace", out: "42 passed; 0 failed (0.61s)", ok: true }],
      reply: "Ran the workspace test suite inside the sandbox — all 42 tests passed with zero warnings.",
      shortReply: "All 42 workspace tests passed (0.61s).",
    };
  }
  if (low.includes("diff") || low.includes("status") || low.includes("git")) {
    return {
      worklogSummary: "Worked · 1 tool call",
      worklogMeta: "git status",
      tools: [{ fn: "Bash", arg: "git diff --stat", out: "invoice.rs | 16 ++++++++++++++--", ok: true }],
      reply: "Branch feat/invoice-sync has 1 modified file (invoice.rs, +14 -2) and is ready for review.",
      shortReply: "feat/invoice-sync: 1 file modified (invoice.rs, +14 -2).",
    };
  }
  if (low.includes("pdf") || low.includes("export")) {
    return {
      worklogSummary: "Worked · 2 tool calls",
      worklogMeta: "BillingView.vue · tests",
      tools: [
        { fn: "Update", arg: "BillingView.vue", out: "Added Export PDF button (+19 -1)", ok: false },
        { fn: "Bash", arg: "npm run build", out: "built cleanly in 1.12s", ok: true },
      ],
      reply: "Added an Export PDF button to BillingView.vue and verified the production bundle builds cleanly.",
      shortReply: "Added Export PDF button to BillingView.vue — build green.",
    };
  }
  if (low.includes("tmux") || low.includes("attach") || low.includes("hello") || low.includes("hi")) {
    return {
      worklogSummary: "Worked · 1 tool call",
      worklogMeta: "tmux 0:claude",
      tools: [{ fn: "Bash", arg: "tmux display-message -p '#S:#W'", out: "metrodeck:claude (synced)", ok: true }],
      reply: "Live inside tmux session metrodeck (window 0:claude). Toggle between Chat and tmux — both views share this exact session.",
      shortReply: "Live in tmux metrodeck:claude — both views stay synced.",
    };
  }
  return {
    worklogSummary: "Worked · 2 tool calls",
    worklogMeta: "invoice.rs · cargo test",
    tools: [
      { fn: "Read", arg: "crates/billing/src/invoice.rs", out: "84 lines loaded", ok: false },
      { fn: "Bash", arg: "cargo test -p billing", out: "4 passed (0.39s)", ok: true },
    ],
    reply: `Handled "${promptText.slice(0, 64)}" in the sandbox and re-ran billing tests — everything stays synced between Chat and tmux.`,
    shortReply: `Done — "${promptText.slice(0, 52)}" verified in sandbox (4 tests pass).`,
  };
}

function submitPrompt() {
  const text = draft.value.trim();
  if (!text || isThinking.value) return;

  if (text.toLowerCase() === "clear") {
    turns.value = [];
    draft.value = "";
    return;
  }

  const id = turnSeq++;
  const entry = {
    id,
    prompt: text,
    pending: true,
    worklogSummary: "",
    worklogMeta: "",
    tools: [],
    reply: "",
    shortReply: "",
  };

  turns.value.push(entry);
  draft.value = "";
  isThinking.value = true;
  scrollToBottom();

  const timer = setTimeout(() => {
    timers.delete(timer);
    const target = turns.value.find((t) => t.id === id);
    if (target) {
      const built = buildAgentTurn(text);
      target.pending = false;
      target.worklogSummary = built.worklogSummary;
      target.worklogMeta = built.worklogMeta;
      target.tools = built.tools;
      target.reply = built.reply;
      target.shortReply = built.shortReply;
    }
    isThinking.value = false;
    scrollToBottom();
  }, 620);
  timers.add(timer);
}

onBeforeUnmount(() => {
  for (const t of timers) clearTimeout(t);
  timers.clear();
});
</script>

<template>
  <section id="tmux" class="section">
    <div class="container">
      <div class="section-head">
        <h2>Built on tmux. Drop into the CLI any time.</h2>
      </div>

      <div class="tmux-grid">
        <!-- Left Column: Why tmux matters -->
        <div class="tmux-copy-col">
          <p class="tmux-lead">
            Every agent runs in a real <code class="tmux-code mono">tmux</code> session &mdash; so you get clean chat
            day-to-day, while still being able to jump straight into the CLI whenever an agent needs a hand.
          </p>

          <div class="tmux-points">
            <div class="tmux-point">
              <span class="tmux-point-icon" aria-hidden="true">
                <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round">
                  <polyline points="4 17 10 11 4 5" />
                  <line x1="12" y1="19" x2="20" y2="19" />
                </svg>
              </span>
              <div>
                <strong>Instant direct CLI takeover</strong>
                <p>Flip from Chat to the live <code class="tmux-code mono">tmux</code> pane inside the app, or run <code class="tmux-code mono">tmux attach</code> over SSH.</p>
              </div>
            </div>

            <div class="tmux-point">
              <span class="tmux-point-icon" aria-hidden="true">
                <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round">
                  <path d="M21 12a9 9 0 0 0-9-9 9.75 9.75 0 0 0-6.74 2.74L3 8" />
                  <path d="M3 3v5h5" />
                  <path d="M3 12a9 9 0 0 0 9 9 9.75 9.75 0 0 0 6.74-2.74L21 16" />
                  <path d="M16 16h5v5" />
                </svg>
              </span>
              <div>
                <strong>Sessions outlive the UI</strong>
                <p>Close the desktop window, restart the daemon, or reconnect from your phone &mdash; detached tmux sessions keep running on your host (and 24/7 when hosted on a remote VM).</p>
              </div>
            </div>

            <div class="tmux-point">
              <span class="tmux-point-icon" aria-hidden="true">
                <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round">
                  <rect x="3" y="4" width="18" height="16" rx="2" />
                  <line x1="3" y1="12" x2="21" y2="12" />
                  <line x1="12" y1="12" x2="12" y2="20" />
                </svg>
              </span>
              <div>
                <strong>Same session, both views</strong>
                <p>Type in Chat or straight in tmux &mdash; both stay live and synced to the exact same agent session.</p>
              </div>
            </div>
          </div>
        </div>

        <!-- Right Column: Interactive Chat <-> tmux Toggle (Shared Live Session) -->
        <div
          class="tmux-term"
          :class="{ 'is-chat-mode': viewMode === 'chat' }"
          role="region"
          aria-label="Interactive toggle between Chat UI and tmux session"
        >
          <div class="tmux-term-head">
            <div class="tmux-term-title mono">
              <span class="tmux-claude-dot" aria-hidden="true"></span>
              <span>Claude Code</span>
              <span class="tmux-term-sub">~/contract-a</span>
            </div>

            <div class="tmux-mode-toggle mono" role="tablist" aria-label="Switch session view">
              <button
                type="button"
                role="tab"
                id="tmux-mode-chat"
                class="tmux-mode-btn"
                :class="{ 'is-active': viewMode === 'chat' }"
                :aria-selected="viewMode === 'chat'"
                @click="switchMode('chat')"
              >
                Chat
              </button>
              <button
                type="button"
                role="tab"
                id="tmux-mode-cli"
                class="tmux-mode-btn"
                :class="{ 'is-active': viewMode === 'tmux' }"
                :aria-selected="viewMode === 'tmux'"
                @click="switchMode('tmux')"
              >
                tmux
              </button>
            </div>
          </div>

          <Transition name="tmux-view" mode="out-in">
            <!-- View A: Interactive MetroDeck Chat UI -->
            <div v-if="viewMode === 'chat'" key="chat" class="tmux-chat-view">
              <div ref="scrollBodyRef" class="tmux-scroll-body tmux-chat-messages">
                <div v-if="turns.length === 0" class="tmux-empty-hint mono">
                  Session cleared — send a message below to resume.
                </div>

                <template v-for="t in turns" :key="t.id">
                  <div class="tmux-chat-user">{{ t.prompt }}</div>

                  <div class="tmux-chat-agent">
                    <div v-if="t.pending" class="tmux-chat-worklog mono">
                      <span class="tmux-worklog-dot is-thinking" aria-hidden="true"></span>
                      <span>Working in sandbox…</span>
                    </div>
                    <template v-else>
                      <div class="tmux-chat-worklog mono">
                        <span class="tmux-worklog-dot" aria-hidden="true"></span>
                        <span>{{ t.worklogSummary }}</span>
                        <span class="tmux-worklog-meta">{{ t.worklogMeta }}</span>
                      </div>
                      <p>{{ t.reply }}</p>
                    </template>
                  </div>
                </template>
              </div>

              <form class="tmux-chat-composer" @submit.prevent="submitPrompt">
                <input
                  ref="chatInputRef"
                  v-model="draft"
                  type="text"
                  id="tmux-chat-input"
                  class="tmux-chat-input"
                  placeholder="Message Claude Code… (synced with tmux)"
                  :disabled="isThinking"
                  autocomplete="off"
                />
                <button type="submit" class="tmux-send-btn mono" :disabled="isThinking || !draft.trim()">
                  Send
                </button>
              </form>
            </div>

            <!-- View B: Interactive Claude Code Terminal in tmux -->
            <div v-else key="tmux" class="tmux-ascii-view mono" @click="cliInputRef?.focus()">
              <div ref="scrollBodyRef" class="tmux-scroll-body tmux-cli-stream">
                <div v-if="turns.length === 0" class="tmux-empty-hint">
                  Session cleared — type a prompt below.
                </div>

                <div v-for="t in turns" :key="t.id" class="cc-turn">
                  <div class="cc-user-line">
                    <span class="cc-gt">&gt;</span> {{ t.prompt }}
                  </div>

                  <div v-if="t.pending" class="cc-thinking">
                    <span class="cc-bullet">●</span> Thinking…
                  </div>

                  <template v-else>
                    <div class="cc-tool-block">
                      <template v-for="(tool, idx) in t.tools" :key="idx">
                        <div class="cc-tool-row">
                          <span class="cc-bullet">●</span>
                          <strong>{{ tool.fn }}</strong>({{ tool.arg }})
                        </div>
                        <div class="cc-tree" :class="{ 'cc-tree--ok': tool.ok }">
                          ⎿  {{ tool.out }}
                        </div>
                      </template>
                    </div>

                    <div class="cc-reply">
                      <span class="cc-bullet cc-bullet--reply">●</span>
                      <span>{{ t.shortReply }}</span>
                    </div>
                  </template>
                </div>
              </div>

              <form class="cc-prompt-box" @submit.prevent="submitPrompt">
                <span class="cc-prompt-chevron">❯</span>
                <input
                  ref="cliInputRef"
                  v-model="draft"
                  type="text"
                  id="tmux-cli-input"
                  class="cc-prompt-input mono"
                  placeholder="Type a prompt and press Enter…"
                  :disabled="isThinking"
                  autocomplete="off"
                  spellcheck="false"
                />
                <span class="cc-prompt-hint">↵ send</span>
              </form>
            </div>
          </Transition>

          <!-- Iconic tmux green status bar (switches to clean rail footer in Chat mode) -->
          <div class="tmux-statusbar mono" :class="{ 'is-chat-foot': viewMode === 'chat' }">
            <div class="tmux-sb-left">
              <template v-if="viewMode === 'tmux'">
                <span class="tmux-sb-session">[metrodeck]</span>
                <span class="tmux-sb-win is-active">0:claude*</span>
                <span class="tmux-sb-win">1:shell-</span>
              </template>
              <template v-else>
                <span>Backing session: tmux attach -t claude</span>
              </template>
            </div>
            <div class="tmux-sb-right">
              <span>homelab</span>
            </div>
          </div>
        </div>
      </div>
    </div>
  </section>
</template>
