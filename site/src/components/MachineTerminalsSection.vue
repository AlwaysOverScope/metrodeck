<script setup>
import { ref, computed, nextTick } from "vue";
import { createMachineShell } from "../lib/mockMachineShell.js";

const MACHINES = [
  {
    id: "homelab",
    name: "homelab",
    tag: "Proxmox",
    accent: "#E57000",
    quickCmds: ["qm list", "neofetch", "tree", "ls -la", "help"],
    initialLines: [
      { kind: "cmd", prompt: "dev@homelab:~$", text: "qm list" },
      { kind: "out", text: "VMID  NAME         STATUS    MEM" },
      { kind: "ok", text: " 101  agent-sb-41  running   8G" },
      { kind: "ok", text: " 102  agent-sb-42  running   8G" },
      { kind: "out", text: " 103  postgres     running   4G" },
      { kind: "cmd", prompt: "dev@homelab:~$", text: "uptime -p" },
      { kind: "out", text: "up 47 days, 6 hours · load 0.42" },
    ],
  },
  {
    id: "render-farm",
    name: "render-farm",
    tag: "Cloud VM",
    accent: "#58B4FF",
    quickCmds: ["docker ps", "nvidia-smi", "neofetch", "tree", "help"],
    initialLines: [
      { kind: "cmd", prompt: "deploy@render-farm:/srv/app$", text: "docker ps" },
      { kind: "out", text: "NAMES              STATUS" },
      { kind: "ok", text: "billing-api        Up 14 days (healthy)" },
      { kind: "ok", text: "worker-queue       Up 14 days (healthy)" },
      { kind: "cmd", prompt: "deploy@render-farm:/srv/app$", text: "nvidia-smi" },
      { kind: "sky", text: "NVIDIA L4 24GB  |  Temp: 41C  |  VRAM: 4.2GiB / 24GiB" },
    ],
  },
  {
    id: "workstation",
    name: "workstation",
    tag: "Local",
    accent: "#34D399",
    quickCmds: ["git status", "cargo test", "neofetch", "tree", "help"],
    initialLines: [
      { kind: "cmd", prompt: "dev@workstation:~/contract-a$", text: "git status -sb" },
      { kind: "ok", text: "## feat/invoice-sync...origin/feat/invoice-sync" },
      { kind: "out", text: " M crates/billing/src/invoice.rs" },
      { kind: "sky", text: " ?? drafts/invoice-1042.json" },
      { kind: "cmd", prompt: "dev@workstation:~/contract-a$", text: "cargo test -p billing --quiet" },
      { kind: "ok", text: "test result: ok. 42 passed; 0 failed; finished in 0.41s" },
    ],
  },
];

const shells = Object.fromEntries(MACHINES.map((m) => [m.id, createMachineShell(m.id)]));

const activeMachineId = ref("homelab");
const cmdInput = ref("");
const historyIdx = ref(-1);
const promptTick = ref(0);
const termBodyRef = ref(null);
const termInputRef = ref(null);

const historyByMachine = ref(
  Object.fromEntries(MACHINES.map((m) => [m.id, m.initialLines.map((l) => ({ ...l }))]))
);

const activeMachine = computed(
  () => MACHINES.find((m) => m.id === activeMachineId.value) || MACHINES[0]
);

const activeShell = computed(() => shells[activeMachine.value.id]);

const activeLines = computed(() => historyByMachine.value[activeMachine.value.id] || []);

const promptPrefix = computed(() => {
  void promptTick.value;
  return activeShell.value.getPrompt();
});

function selectMachine(id) {
  activeMachineId.value = id;
  cmdInput.value = "";
  historyIdx.value = -1;
  scrollTermBottom();
}

async function scrollTermBottom() {
  await nextTick();
  const el = termBodyRef.value;
  if (el) el.scrollTop = el.scrollHeight;
}

function runCommand(override) {
  const text = (typeof override === "string" ? override : cmdInput.value).trim();
  if (!text) return;

  const machine = activeMachine.value;
  const shell = activeShell.value;
  const promptBefore = shell.getPrompt();
  const list = historyByMachine.value[machine.id];
  const res = shell.exec(text);
  promptTick.value++;

  if (res.clear) {
    historyByMachine.value[machine.id] = [];
  } else {
    list.push({ kind: "cmd", prompt: promptBefore, text });
    if (res.lines?.length) list.push(...res.lines);
  }

  cmdInput.value = "";
  historyIdx.value = -1;
  scrollTermBottom();
}

function onTermKeydown(e) {
  const shell = activeShell.value;
  if (e.key === "ArrowUp") {
    e.preventDefault();
    const h = shell.getHistory();
    if (!h.length) return;
    if (historyIdx.value === -1) historyIdx.value = h.length - 1;
    else historyIdx.value = Math.max(0, historyIdx.value - 1);
    cmdInput.value = h[historyIdx.value] || "";
    return;
  }
  if (e.key === "ArrowDown") {
    e.preventDefault();
    const h = shell.getHistory();
    if (historyIdx.value === -1) return;
    if (historyIdx.value >= h.length - 1) {
      historyIdx.value = -1;
      cmdInput.value = "";
    } else {
      historyIdx.value++;
      cmdInput.value = h[historyIdx.value] || "";
    }
    return;
  }
  if (e.key === "Tab") {
    e.preventDefault();
    const res = shell.autocomplete(cmdInput.value);
    cmdInput.value = res.value;
    if (res.suggestions.length > 1) {
      historyByMachine.value[activeMachine.value.id].push({
        kind: "sky",
        text: res.suggestions.join("   "),
      });
      scrollTermBottom();
    }
    return;
  }
  if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === "l") {
    e.preventDefault();
    historyByMachine.value[activeMachine.value.id] = [];
  }
}

function focusTerm() {
  if (typeof window !== "undefined" && window.innerWidth <= 780) return;
  const sel = typeof window !== "undefined" ? window.getSelection()?.toString() : "";
  if (sel) return;
  termInputRef.value?.focus();
}
</script>

<template>
  <section id="terminals" class="section">
    <div class="container">
      <div class="section-head">
        <h2>Direct terminals to every machine.</h2>
      </div>

      <div class="mterm-grid">
        <!-- Left Column: Multi-Machine Interactive Terminal -->
        <div class="mterm-stage">
          <div class="mterm-card" @click="focusTerm">
            <!-- Machine Tab Bar -->
            <div class="mterm-head">
              <div class="mterm-tabs" role="tablist" aria-label="Select machine terminal">
                <button
                  v-for="m in MACHINES"
                  :key="m.id"
                  type="button"
                  role="tab"
                  :aria-selected="activeMachineId === m.id"
                  class="mterm-tab mono"
                  :class="{ 'is-active': activeMachineId === m.id }"
                  :style="{ '--mterm-accent': m.accent }"
                  @click.stop="selectMachine(m.id)"
                >
                  <span class="mterm-tab-dot" aria-hidden="true"></span>
                  <span>{{ m.name }}</span>
                  <span class="mterm-tab-tag">{{ m.tag }}</span>
                </button>
              </div>
            </div>

            <!-- Live Terminal Body -->
            <div ref="termBodyRef" class="mterm-body mono">
              <div
                v-for="(line, idx) in activeLines"
                :key="`${activeMachine.id}-${idx}`"
                class="mterm-line"
                :class="`mterm-line--${line.kind}`"
              >
                <template v-if="line.kind === 'cmd'">
                  <span class="mterm-prompt" :style="{ color: activeMachine.accent }">{{ line.prompt }}</span>
                  <span class="mterm-cmd">{{ line.text }}</span>
                </template>
                <template v-else>{{ line.text }}</template>
              </div>

              <form class="mterm-input-row" @submit.prevent="runCommand()">
                <span class="mterm-prompt" :style="{ color: activeMachine.accent }">{{ promptPrefix }}</span>
                <input
                  ref="termInputRef"
                  v-model="cmdInput"
                  type="text"
                  class="mterm-input mono"
                  autocomplete="off"
                  spellcheck="false"
                  :placeholder="`Try 'help', 'neofetch', 'tree', or 'cd /etc'...`"
                  :aria-label="`Terminal input for ${activeMachine.name}`"
                  @keydown="onTermKeydown"
                />
              </form>
            </div>

            <!-- Quick Command Chips (desktop only) -->
            <div class="mterm-foot">
              <div class="md-quick-chips mterm-chips">
                <button
                  v-for="c in activeMachine.quickCmds"
                  :key="c"
                  type="button"
                  class="md-quick-chip"
                  @click.stop="runCommand(c)"
                >
                  {{ c }}
                </button>
              </div>
              <span class="mterm-conn-pill mono">
                <span class="mterm-conn-dot" aria-hidden="true"></span>
                SSH · VPN
              </span>
            </div>
          </div>
        </div>

        <!-- Right Column: Why direct machine terminals matter -->
        <div class="tmux-copy-col">
          <p class="tmux-lead">
            Not everything needs an agent. Open a direct shell on your local workstation, homelab servers, or cloud VMs
            straight from MetroDeck &mdash; no juggling SSH configs, IP addresses, or jump hosts.
          </p>

          <div class="tmux-points">
            <div class="tmux-point">
              <span class="tmux-point-icon" aria-hidden="true">
                <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round">
                  <rect x="2" y="3" width="20" height="14" rx="2" />
                  <path d="M6 8l3 2.5L6 13M11 13h5" />
                  <line x1="8" y1="21" x2="16" y2="21" />
                  <line x1="12" y1="17" x2="12" y2="21" />
                </svg>
              </span>
              <div>
                <strong>One click per machine</strong>
                <p>Jump between your laptop, Proxmox nodes, and cloud VPS boxes in dedicated terminal tabs.</p>
              </div>
            </div>

            <div class="tmux-point">
              <span class="tmux-point-icon" aria-hidden="true">
                <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round">
                  <path d="M12 22s8-4 8-10V5l-8-3-8 3v7c0 6 8 10 8 10z" />
                  <path d="M9 12l2 2 4-4" />
                </svg>
              </span>
              <div>
                <strong>Persistent shells over your private VPN</strong>
                <p>Connect securely over Tailscale, NetBird, or WireGuard &mdash; remote VM shells stay alive even when your laptop sleeps.</p>
              </div>
            </div>

            <div class="tmux-point">
              <span class="tmux-point-icon" aria-hidden="true">
                <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round">
                  <rect x="3" y="4" width="18" height="16" rx="2" />
                  <line x1="9" y1="4" x2="9" y2="20" />
                  <path d="M13 10l2 2-2 2M16 14h2" />
                </svg>
              </span>
              <div>
                <strong>Right alongside your coding agents</strong>
                <p>Tail container logs, inspect disks, or restart services without ever leaving your workspace.</p>
              </div>
            </div>
          </div>
        </div>
      </div>
    </div>
  </section>
</template>
