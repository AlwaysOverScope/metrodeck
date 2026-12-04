<script setup>
import { ref, computed } from "vue";

const props = defineProps({
  quickstartSnippet: {
    type: String,
    required: true,
  },
});

const activeTab = ref("daemon");
const copied = ref(false);

const STEPS = [
  {
    num: "01",
    title: "Start the local daemon",
    desc: "One Rust binary. Locked down by default on 127.0.0.1:8420.",
  },
  {
    num: "02",
    title: "Attach your host",
    desc: "Use local Linux, Docker, Proxmox, or SSH — no cloud account needed.",
  },
  {
    num: "03",
    title: "Control from anywhere",
    desc: "Pair Desktop, Android, or LAN web to watch agents and approve actions.",
  },
];

const SNIPPETS = {
  daemon: `# Start MetroDeck locally (locked down by default)
$ cargo run --bin metrodeck-daemon -- --config configs/metrodeck.example.toml
▲ Listening on http://127.0.0.1:8420`,
  cli: `# Queue work offline, then sync once back online
$ cargo run --bin metrodeck -- --offline project-create "Contract A"
$ cargo run --bin ae -- sync
✓ Synced 1 command cleanly`,
};

const currentCode = computed(() => SNIPPETS[activeTab.value]);

async function copyCurrent() {
  const payload = activeTab.value === "daemon" ? props.quickstartSnippet : currentCode.value;
  try {
    await navigator.clipboard.writeText(payload);
    copied.value = true;
    setTimeout(() => {
      copied.value = false;
    }, 1800);
  } catch {
    copied.value = false;
  }
}
</script>

<template>
  <section id="quickstart" class="section">
    <div class="container">
      <div class="section-head">
        <span class="overline">04 // QUICKSTART</span>
        <h2>Self-hosted. Running in a minute.</h2>
        <p>
          No cloud relays or subscriptions. Build from source and own the entire control plane.
        </p>
      </div>

      <div class="core-grid">
        <div class="subway-steps" style="margin-top: 0">
          <div v-for="step in STEPS" :key="step.num" class="subway-step">
            <span class="subway-step-num">{{ step.num }}</span>
            <div>
              <strong>{{ step.title }}</strong>
              <p>{{ step.desc }}</p>
            </div>
          </div>
        </div>

        <div class="term-shell">
          <div class="term-header">
            <div class="term-tabs">
              <button
                type="button"
                class="term-tab"
                :class="{ 'is-active': activeTab === 'daemon' }"
                @click="activeTab = 'daemon'"
              >
                Start Daemon
              </button>
              <button
                type="button"
                class="term-tab"
                :class="{ 'is-active': activeTab === 'cli' }"
                @click="activeTab = 'cli'"
              >
                Offline CLI
              </button>
            </div>
            <button type="button" id="copy-quickstart-btn" class="term-copy" @click="copyCurrent">
              {{ copied ? "Copied ✓" : "Copy" }}
            </button>
          </div>

          <div class="term-body">
            <pre>{{ currentCode }}</pre>
          </div>

          <div class="term-footer">
            <span>MIT OR Apache-2.0</span>
            <span>Open-source Rust</span>
          </div>
        </div>
      </div>
    </div>
  </section>
</template>
