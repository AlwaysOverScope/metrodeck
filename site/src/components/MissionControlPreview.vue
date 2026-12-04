<script setup>
import { ref, computed, nextTick, watch } from "vue";
import MetroDeckLogo from "./MetroDeckLogo.vue";
import { createMockVmShell } from "../lib/mockVmShell.js";

// Single-project MetroDeck Work Mode interactive preview ("Contract A")
const activeTab = ref("work"); // work | code | terminals | approvals
const syncOffline = ref(false);
const outboxQueue = ref([]);
const toasts = ref([]);
let toastSeq = 0;

function pushToast(title, tone = "ok") {
  const id = ++toastSeq;
  toasts.value = [...toasts.value.slice(-1), { id, title, tone }];
  setTimeout(() => {
    toasts.value = toasts.value.filter((t) => t.id !== id);
  }, 2600);
}

const selectedSessionId = ref("agy");
const promptInput = ref("");
const thinkingId = ref(null);
const transcriptRef = ref(null);
const spawnCount = ref(0);
const expandedLogs = ref({});

function toggleWorklog(key) {
  expandedLogs.value = { ...expandedLogs.value, [key]: !expandedLogs.value[key] };
}

const SESSIONS = ref([
  {
    id: "agy",
    label: "invoice-sync",
    name: "Antigravity",
    role: "worker",
    env: "homelab",
    runtime: "agy",
    model: "gemini-2.5-pro",
    provider: "agy",
    status: "waiting",
    summary: "Created drafts/invoice-1042.json for $4,250…",
    messages: [
      { id: "m1", role: "user", text: "Draft the Q4 invoice for XYZ Corp ($4,250) and verify idempotency." },
      {
        id: "m2",
        role: "agent",
        worklogSummary: "Worked · 3 tool calls",
        worklogLatest: "cargo test",
        calls: [
          { name: "write_file", summary: "drafts/invoice-1042.json ($4,250.00)" },
          { name: "run_command", summary: "cargo test → 42 passed (0.38s)" },
          { name: "policy_gate", summary: "invoice.send (Custom Extension) → paused for host approval" },
        ],
        text: "Created drafts/invoice-1042.json for $4,250.00 and verified all 42 billing tests pass. Sending requires host approval.",
        policyNote: "Custom Extension · invoice.send is host-only — waiting in Inbox",
        actionTab: "approvals",
        actionLabel: "Review in Inbox",
      },
    ],
  },
  {
    id: "claude",
    label: "billing-guard",
    name: "Claude Code",
    role: "worker",
    env: "homelab",
    runtime: "claude",
    model: "claude-sonnet-4",
    provider: "claude",
    status: "idle",
    summary: "Added a UUIDv7 SQLite ledger check in invoice.rs…",
    messages: [
      { id: "c1", role: "user", text: "Guard send_invoice against duplicate retries on dropped connections." },
      {
        id: "c2",
        role: "agent",
        worklogSummary: "Worked · 2 tool calls",
        worklogLatest: "edit_file invoice.rs",
        calls: [
          { name: "read_file", summary: "crates/billing/src/invoice.rs" },
          { name: "edit_file", summary: "UUIDv7 ledger guard (+48 -12)" },
        ],
        text: "Added a UUIDv7 SQLite ledger check in crates/billing/src/invoice.rs so retried approvals never double-execute.",
        actionTab: "code",
        actionLabel: "Inspect Diff",
      },
    ],
  },
  {
    id: "codex",
    label: "pdf-export",
    name: "Codex CLI",
    role: "worker",
    env: "homelab",
    runtime: "codex",
    model: "gpt-5-codex",
    provider: "codex",
    status: "idle",
    summary: "Ready — PDF invoice layout verified in sandbox…",
    messages: [
      { id: "x1", role: "user", text: "Verify PDF export layout for Q4 invoices." },
      {
        id: "x2",
        role: "agent",
        worklogSummary: "Worked · 1 tool call",
        worklogLatest: "cargo test pdf",
        calls: [{ name: "run_command", summary: "cargo test pdf → 8 passed (0.29s)" }],
        text: "PDF invoice layout checks pass cleanly with zero regressions.",
      },
    ],
  },
]);

const activeSession = computed(
  () => SESSIONS.value.find((s) => s.id === selectedSessionId.value) || SESSIONS.value[0]
);

// Code & PRs interactive file diff state
const CODE_FILES = [
  {
    path: "crates/billing/src/invoice.rs",
    short: "invoice.rs",
    stats: "+34 -12",
    lines: [
      { num: "14", cls: "diff-ctx", text: "  use uuid::Uuid;" },
      { num: "15", cls: "diff-del", text: "- pub fn send_invoice(id: &str) -> Result<(), Error> {" },
      { num: "15", cls: "diff-add", text: "+ pub fn send_invoice(id: &str, cmd_id: Uuid) -> Result<Ack, Error> {" },
      { num: "16", cls: "diff-add", text: "+     if let Some(hit) = self.ledger.get(cmd_id)? {" },
      { num: "17", cls: "diff-add", text: "+         return Ok(hit); // idempotent replay" },
      { num: "18", cls: "diff-add", text: "+     }" },
      { num: "19", cls: "diff-ctx", text: '      self.host_gate.request_approval("invoice.send", id, cmd_id)' },
      { num: "20", cls: "diff-ctx", text: "  }" },
    ],
  },
  {
    path: "crates/billing/src/ledger.rs",
    short: "ledger.rs",
    stats: "+14 -0",
    lines: [
      { num: "01", cls: "diff-add", text: "+ pub struct IdempotencyLedger { db: SqlitePool }" },
      { num: "02", cls: "diff-add", text: "+ impl IdempotencyLedger {" },
      { num: "03", cls: "diff-add", text: "+     pub fn get(&self, cmd_id: Uuid) -> Result<Option<Ack>> {" },
      { num: "04", cls: "diff-add", text: '+         sqlx::query_as("SELECT ack FROM outbox WHERE id = ?")' },
      { num: "05", cls: "diff-add", text: "+     }" },
      { num: "06", cls: "diff-add", text: "+ }" },
    ],
  },
  {
    path: "drafts/invoice-1042.json",
    short: "invoice-1042.json",
    stats: "new",
    lines: [
      { num: "01", cls: "diff-add", text: "+ {" },
      { num: "02", cls: "diff-add", text: '+   "invoice_id": "INV-1042",' },
      { num: "03", cls: "diff-add", text: '+   "client": "XYZ Corp",' },
      { num: "04", cls: "diff-add", text: '+   "amount_usd": 4250,' },
      { num: "05", cls: "diff-add", text: '+   "status": "draft_awaiting_host_approval"' },
      { num: "06", cls: "diff-add", text: "+ }" },
    ],
  },
];
const selectedFileIdx = ref(0);
const activeCodeFile = computed(() => CODE_FILES[selectedFileIdx.value] || CODE_FILES[0]);
const prApproved = ref(false);

// Inbox 2-phase approval state
const invoiceState = ref("pending"); // pending | queued | fulfilled | denied

// Inline Interactive Mocked VM Shell
const vmShell = createMockVmShell();
const vmCmdInput = ref("");
const vmPromptPath = ref(vmShell.formatPromptPath());
const vmTerminalRef = ref(null);
const vmInputRef = ref(null);
const vmHistoryIdx = ref(-1);
const vmLines = ref([
  { cls: "t-prompt", promptPath: "~/contract-a", cmd: "ls" },
  { cls: "t-ok", text: "Cargo.toml  README.md  crates/  drafts/" },
  { cls: "t-dim", text: "type 'help' or any Linux / git / cargo command inline" },
]);

const pendingApprovalsCount = computed(() =>
  invoiceState.value === "fulfilled" || invoiceState.value === "denied" ? 0 : 1
);
const pendingPrCount = computed(() => (prApproved.value ? 0 : 1));
const outboxCount = computed(() => outboxQueue.value.length);

const NAV_ITEMS = computed(() => [
  { key: "work", label: "Workspace", badge: 0 },
  { key: "code", label: "Code & PRs", badge: pendingPrCount.value },
  { key: "terminals", label: "VM Terminal", badge: 0 },
  { key: "approvals", label: "Inbox", badge: pendingApprovalsCount.value },
]);

function scrollTranscript() {
  nextTick(() => {
    if (transcriptRef.value) {
      transcriptRef.value.scrollTop = transcriptRef.value.scrollHeight;
    }
  });
}

function spawnSession() {
  const presets = [
    { label: "worker-codex", name: "Codex CLI", runtime: "codex", model: "gpt-5-codex", provider: "codex", env: "homelab" },
    { label: "worker-claude", name: "Claude Code", runtime: "claude", model: "claude-sonnet-4", provider: "claude", env: "homelab" },
    { label: "worker-agy", name: "Antigravity", runtime: "agy", model: "gemini-2.5-pro", provider: "agy", env: "homelab" },
  ];
  const chosen = presets[spawnCount.value % presets.length];
  spawnCount.value += 1;
  const id = `s-${spawnCount.value}`;
  SESSIONS.value.unshift({
    id,
    label: `${chosen.label}-${spawnCount.value}`,
    name: chosen.name,
    role: "worker",
    env: chosen.env,
    runtime: chosen.runtime,
    model: chosen.model,
    provider: chosen.provider,
    status: "waiting",
    summary: "Firecracker sandbox attached — ready…",
    messages: [
      {
        id: `${id}-init`,
        role: "agent",
        text: "Firecracker sandbox attached with zero direct internet. Ready for your prompt.",
      },
    ],
  });
  selectedSessionId.value = id;
  pushToast(`Spawned ${chosen.name}`, "sky");
}

function replyFor(text) {
  const lower = text.toLowerCase();
  if (lower.includes("curl") || lower.includes("http")) {
    return {
      role: "agent",
      worklogSummary: "Blocked · 1 policy check",
      worklogLatest: "net.egress → deny",
      calls: [{ name: "lock_ai.egress", summary: "network unreachable (default deny)" }],
      text: "Blocked by lock-ai: zero direct internet inside sandbox sb-41.",
      policyNote: "Direct egress denied in sandbox",
      summary: "Egress blocked by policy",
      toast: ["Egress blocked", "warn"],
    };
  }
  if (lower.includes("test") || lower.includes("cargo")) {
    return {
      role: "agent",
      worklogSummary: "Worked · 1 tool call",
      worklogLatest: "cargo test",
      calls: [{ name: "run_command", summary: "cargo test → 42 passed, 0 failed (0.38s)" }],
      text: "All 42 tests passed across contract-a-billing in 0.38s.",
      summary: "42 tests passed",
      toast: ["42 tests passed", "ok"],
    };
  }
  if (lower.includes("diff") || lower.includes("pr")) {
    return {
      role: "agent",
      worklogSummary: "Worked · 1 tool call",
      worklogLatest: "git diff --stat",
      calls: [{ name: "git_diff", summary: "3 files changed (+48 -12)" }],
      text: "Prepared a clean diff across 3 files (+48 -12). Ready to open PR #48.",
      summary: "Diff ready (+48 -12)",
      actionTab: "code",
      actionLabel: "Open Code & PRs",
      toast: ["Diff ready", "ok"],
    };
  }
  return {
    role: "agent",
    worklogSummary: "Worked · 1 tool call",
    worklogLatest: "workspace_check",
    calls: [{ name: "workspace_check", summary: "sb-41 clean · 0 errors" }],
    text: "Completed inside sb-41. All workspace checks are green.",
    summary: "Completed in sb-41",
    toast: ["Turn completed", "ok"],
  };
}

let msgSeq = 10;

function onDemoComposerKeydown(e) {
  if (e.key === "Enter" && !e.shiftKey) {
    e.preventDefault();
    sendPrompt();
  }
}

function sendPrompt(customText) {
  const text = (typeof customText === "string" ? customText : promptInput.value).trim();
  if (!text) return;
  const target = activeSession.value;
  promptInput.value = "";
  const userMsg = { id: `u-${++msgSeq}`, role: "user", text, queued: syncOffline.value };
  target.messages.push(userMsg);
  scrollTranscript();

  if (syncOffline.value) {
    outboxQueue.value.push({ type: "prompt", sessionId: target.id, text, msgId: userMsg.id });
    pushToast("Queued offline", "warn");
    return;
  }

  target.status = "working";
  thinkingId.value = target.id;
  setTimeout(() => {
    thinkingId.value = null;
    const reply = replyFor(text);
    target.messages.push({
      id: `a-${++msgSeq}`,
      role: reply.role,
      text: reply.text,
      worklogSummary: reply.worklogSummary,
      worklogLatest: reply.worklogLatest,
      calls: reply.calls,
      policyNote: reply.policyNote,
      actionTab: reply.actionTab,
      actionLabel: reply.actionLabel,
    });
    target.summary = reply.summary;
    target.status = "ready";
    scrollTranscript();
    pushToast(reply.toast[0], reply.toast[1]);
  }, 380);
}

const DEMO_PR_URL = "https://github.com/AlwaysOverScope/metrodeck-landing-page-demo/pull/1";

function approvePr() {
  if (!prApproved.value) {
    prApproved.value = true;
    const claude = SESSIONS.value.find((s) => s.id === "claude");
    if (claude) {
      claude.status = "ready";
      claude.summary = "PR #1 opened";
    }
    pushToast("PR #1 opened on GitHub", "ok");
  }
  if (typeof window !== "undefined") {
    window.open(DEMO_PR_URL, "_blank", "noopener,noreferrer");
  }
}

function approveInvoice() {
  if (invoiceState.value === "fulfilled") return;
  if (syncOffline.value) {
    invoiceState.value = "queued";
    outboxQueue.value.push({ type: "invoice" });
    pushToast("Approval queued offline", "warn");
    return;
  }
  invoiceState.value = "fulfilled";
  const agy = SESSIONS.value.find((s) => s.id === "agy");
  if (agy) {
    agy.status = "ready";
    agy.summary = "Invoice #1042 sent";
  }
  pushToast("Invoice #1042 sent on host", "ok");
}

function denyInvoice() {
  if (invoiceState.value === "fulfilled" || invoiceState.value === "denied") return;
  invoiceState.value = "denied";
  pushToast("Invoice #1042 held as draft", "warn");
}

function toggleSubwayMode() {
  syncOffline.value = !syncOffline.value;
  if (syncOffline.value) {
    pushToast("Demo offline mode", "warn");
    return;
  }
  const n = outboxQueue.value.length;
  if (n > 0) {
    for (const item of outboxQueue.value) {
      if (item.type === "invoice") invoiceState.value = "fulfilled";
      if (item.type === "prompt") {
        const s = SESSIONS.value.find((x) => x.id === item.sessionId);
        if (s) {
          const orig = s.messages.find((m) => m.id === item.msgId);
          if (orig) orig.queued = false;
          const r = replyFor(item.text);
          s.messages.push({
            id: `a-${++msgSeq}`,
            role: r.role,
            text: r.text,
            worklogSummary: r.worklogSummary,
            worklogLatest: r.worklogLatest,
            calls: r.calls,
            policyNote: r.policyNote,
            actionTab: r.actionTab,
            actionLabel: r.actionLabel,
          });
        }
      }
    }
    outboxQueue.value = [];
    pushToast(`Synced ${n} queued action${n > 1 ? "s" : ""}`, "ok");
  } else {
    pushToast("Demo reconnected", "sky");
  }
}

function scrollVmTerminal() {
  nextTick(() => {
    if (vmTerminalRef.value) {
      vmTerminalRef.value.scrollTop = vmTerminalRef.value.scrollHeight;
    }
  });
}

function focusVmInput() {
  if (typeof window !== "undefined" && window.getSelection?.().toString()) return;
  vmInputRef.value?.focus();
}

watch(activeTab, (tab) => {
  if (tab === "terminals") {
    nextTick(() => {
      scrollVmTerminal();
      vmInputRef.value?.focus();
    });
  }
});

function clearVmTerminal() {
  vmLines.value = [];
  nextTick(() => vmInputRef.value?.focus());
}

function runVmCommand(cmdText) {
  const cmd = (typeof cmdText === "string" ? cmdText : vmCmdInput.value).trim();
  const promptAtRun = vmPromptPath.value;
  vmCmdInput.value = "";
  vmHistoryIdx.value = -1;

  if (!cmd) {
    vmLines.value.push({ cls: "t-prompt", promptPath: promptAtRun, cmd: "" });
    scrollVmTerminal();
    return;
  }

  vmLines.value.push({ cls: "t-prompt", promptPath: promptAtRun, cmd });
  const result = vmShell.exec(cmd, { prApproved: prApproved.value });
  vmPromptPath.value = vmShell.formatPromptPath();

  if (result.clear) {
    vmLines.value = [];
  } else if (result.lines.length) {
    vmLines.value.push(...result.lines);
  }

  if (vmLines.value.length > 140) {
    vmLines.value.splice(0, vmLines.value.length - 140);
  }

  if (result.toast) {
    pushToast(result.toast[0], result.toast[1]);
  }
  scrollVmTerminal();
  nextTick(() => vmInputRef.value?.focus());
}

function onVmKeydown(e) {
  if (e.key === "ArrowUp") {
    e.preventDefault();
    const hist = vmShell.getHistory();
    if (!hist.length) return;
    if (vmHistoryIdx.value === -1) vmHistoryIdx.value = hist.length - 1;
    else if (vmHistoryIdx.value > 0) vmHistoryIdx.value -= 1;
    vmCmdInput.value = hist[vmHistoryIdx.value] || "";
  } else if (e.key === "ArrowDown") {
    e.preventDefault();
    const hist = vmShell.getHistory();
    if (vmHistoryIdx.value === -1) return;
    if (vmHistoryIdx.value < hist.length - 1) {
      vmHistoryIdx.value += 1;
      vmCmdInput.value = hist[vmHistoryIdx.value] || "";
    } else {
      vmHistoryIdx.value = -1;
      vmCmdInput.value = "";
    }
  } else if (e.key === "Tab") {
    e.preventDefault();
    const res = vmShell.autocomplete(vmCmdInput.value);
    vmCmdInput.value = res.value;
    if (res.suggestions.length > 1) {
      vmLines.value.push({ cls: "t-prompt", promptPath: vmPromptPath.value, cmd: vmCmdInput.value });
      vmLines.value.push({ cls: "t-dim", text: res.suggestions.join("   ") });
      scrollVmTerminal();
    }
  } else if (e.ctrlKey && e.key.toLowerCase() === "l") {
    e.preventDefault();
    vmLines.value = [];
  } else if (e.ctrlKey && e.key.toLowerCase() === "c") {
    e.preventDefault();
    vmLines.value.push({ cls: "t-prompt", promptPath: vmPromptPath.value, cmd: `${vmCmdInput.value}^C` });
    vmCmdInput.value = "";
    vmHistoryIdx.value = -1;
    scrollVmTerminal();
  }
}
</script>

<template>
  <div id="mission-control">
    <div class="mc-frame mc-frame--rich" role="region" aria-label="Interactive MetroDeck workspace preview">
      <!-- Real MetroDeck Frameless Desktop Titlebar -->
      <header class="md-titlebar">
        <div class="md-titlebar-left">
          <span class="md-brand-pill">
            <MetroDeckLogo :size="18" />
            <span class="md-brand-name">METRODECK</span>
            <span class="md-brand-sep">/</span>
            <span class="md-brand-mode">Work</span>
          </span>
        </div>

        <div class="md-titlebar-right">
          <button
            type="button"
            id="mc-subway-toggle"
            class="pill md-interactive-pill"
            :class="syncOffline ? 'pill--warn' : 'pill--sky'"
            title="Click to simulate offline sync mode"
            @click="toggleSubwayMode"
          >
            <span class="dot" :class="{ 'dot--pulse': !syncOffline }"></span>
            <span id="mc-sync-text">
              {{ syncOffline ? `Offline · ${outboxCount} queued` : "Demo" }}
            </span>
          </button>

          <div class="md-win-controls" aria-hidden="true">
            <span class="md-win-ctrl">
              <svg width="10" height="10" viewBox="0 0 10 10"><line x1="1.5" y1="5" x2="8.5" y2="5" stroke="currentColor" stroke-width="1.2" /></svg>
            </span>
            <span class="md-win-ctrl">
              <svg width="10" height="10" viewBox="0 0 10 10"><rect x="1.8" y="1.8" width="6.4" height="6.4" rx="1" fill="none" stroke="currentColor" stroke-width="1.1" /></svg>
            </span>
            <span class="md-win-ctrl">
              <svg width="10" height="10" viewBox="0 0 10 10"><path d="M2 2l6 6M8 2L2 8" stroke="currentColor" stroke-width="1.2" stroke-linecap="round" /></svg>
            </span>
          </div>
        </div>
      </header>

      <!-- Single Project Tab Bar -->
      <div class="md-project-bar">
        <div class="md-project-tab is-active">
          <span class="dot" style="color: var(--ae-accent-primary)"></span>
          <span>Contract A</span>
          <span class="md-tab-branch mono">feat/invoice-sync</span>
        </div>

        <div class="md-project-meta mono">
          <span class="md-meta-chip">{{ SESSIONS.length }} sessions</span>
        </div>
      </div>

      <!-- Slim Icon Rail + Rich Single-Project Views -->
      <div class="md-work-shell md-work-shell--rich">
        <aside class="md-icon-rail" aria-label="Project navigation">
          <button
            v-for="item in NAV_ITEMS"
            :key="item.key"
            type="button"
            class="md-rail-btn"
            :class="{
              'is-active': activeTab === item.key,
              'md-rail-btn--desktop-only': item.key === 'terminals',
            }"
            :data-mc-tab="item.key"
            :title="item.label"
            :aria-label="item.label"
            @click="activeTab = item.key"
          >
            <svg v-if="item.key === 'work'" viewBox="0 0 20 20" width="18" height="18" fill="none">
              <rect x="3" y="4" width="14" height="12" rx="2" stroke="currentColor" stroke-width="1.5" />
              <path d="M6.5 8.5l2.2 1.8-2.2 1.8M10.5 12h3" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round" />
            </svg>
            <svg v-else-if="item.key === 'code'" viewBox="0 0 20 20" width="18" height="18" fill="none">
              <path d="M7.2 6.2 3.4 10l3.8 3.8M12.8 6.2 16.6 10l-3.8 3.8M11.2 4.5 8.8 15.5" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round" />
            </svg>
            <svg v-else-if="item.key === 'terminals'" viewBox="0 0 20 20" width="18" height="18" fill="none">
              <rect x="2.5" y="3.5" width="15" height="10.5" rx="2" stroke="currentColor" stroke-width="1.5" />
              <path d="M6 7.5l2.2 1.75L6 11M10 11h3.5M7 16.5h6M10 14v2.5" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round" />
            </svg>
            <svg v-else viewBox="0 0 20 20" width="18" height="18" fill="none">
              <path d="M4.5 10.5l3.5 3.5 7.5-8" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round" />
              <rect x="2.5" y="2.5" width="15" height="15" rx="3" stroke="currentColor" stroke-width="1.4" opacity="0.5" />
            </svg>

            <span class="md-rail-label">{{ item.label }}</span>
            <span v-if="item.badge > 0" class="md-rail-badge mono">{{ item.badge }}</span>
          </button>
        </aside>

        <div class="md-view">
          <Transition name="md-fade" mode="out-in">
            <!-- 1. Workspace (Rich Sessions Rail + Agent Chat) -->
            <div v-if="activeTab === 'work'" key="work" class="md-work-split md-work-split--rich">
              <div class="md-sessions-col">
                <div class="md-col-head">
                  <span>SESSIONS</span>
                  <button
                    type="button"
                    id="md-spawn-btn"
                    class="md-spawn-btn"
                    title="New session"
                    aria-label="New session"
                    @click="spawnSession"
                  >
                    +
                  </button>
                </div>

                <div class="md-sessions-scroll">
                  <button
                    v-for="s in SESSIONS"
                    :key="s.id"
                    type="button"
                    class="md-session-card"
                    :class="{ 'is-selected': selectedSessionId === s.id }"
                    @click="selectedSessionId = s.id"
                  >
                    <div class="md-session-top">
                      <span
                        class="md-sdot"
                        :class="
                          s.status === 'working' || s.status === 'waiting'
                            ? 'md-sdot--active'
                            : 'md-sdot--idle'
                        "
                        aria-hidden="true"
                      ></span>
                      <span class="md-sess-name">{{ s.label }}</span>
                      <span
                        class="md-sess-state mono"
                        :class="
                          s.status === 'working' || s.status === 'waiting'
                            ? 'is-active-state'
                            : ''
                        "
                      >
                        {{ s.status === "working" ? "working" : s.status === "waiting" ? "waiting" : s.runtime }}
                      </span>
                    </div>
                    <span class="md-session-sub">{{ s.summary }}</span>
                  </button>
                </div>
              </div>

              <div class="md-chat-col">
                <div class="md-chat-head">
                  <div class="md-chat-head-left">
                    <span class="md-prov-dot" :class="`md-prov-dot--${activeSession.provider}`" aria-hidden="true">
                      <svg v-if="activeSession.provider === 'claude'" width="12" height="12" viewBox="0 0 24 24" fill="currentColor">
                        <path d="M12.92 2.15a.92.92 0 0 0-1.84 0l-.42 6.84-4.27-5.38a.92.92 0 0 0-1.44 1.15l4.38 5.29-6.64-1.7a.92.92 0 0 0-.46 1.78l6.67 1.6-6.29 2.74a.92.92 0 1 0 .74 1.69l6.24-2.85-3.32 5.99a.92.92 0 0 0 1.61.9l3.21-6.05.42 6.84a.92.92 0 0 0 1.84 0l.42-6.84 3.21 6.05a.92.92 0 0 0 1.61-.9l-3.32-5.99 6.24 2.85a.92.92 0 1 0 .74-1.69l-6.29-2.74 6.67-1.6a.92.92 0 0 0-.46-1.78l-6.64 1.7 4.38-5.29a.92.92 0 1 0-1.44-1.15l-4.27 5.38-.42-6.84Z" />
                      </svg>
                      <svg v-else-if="activeSession.provider === 'codex'" width="12" height="12" viewBox="0 0 24 24" fill="currentColor">
                        <circle cx="12" cy="12" r="7" fill="none" stroke="currentColor" stroke-width="2.4" />
                        <circle cx="12" cy="12" r="2.2" />
                      </svg>
                      <svg v-else width="12" height="12" viewBox="0 0 24 24" fill="currentColor">
                        <path d="M12 1.75c.72 5.56 4.69 9.53 10.25 10.25-5.56.72-9.53 4.69-10.25 10.25-.72-5.56-4.69-9.53-10.25-10.25C7.31 11.28 11.28 7.31 12 1.75Z" />
                      </svg>
                    </span>
                    <strong>{{ activeSession.name }}</strong>
                  </div>
                </div>

                <div ref="transcriptRef" class="md-transcript md-transcript--t3">
                  <div
                    v-for="m in activeSession.messages"
                    :key="m.id"
                    class="t3-turn"
                    :class="m.role === 'user' ? 't3-turn--user' : 't3-turn--agent'"
                  >
                    <!-- User Message: Clean right-aligned rounded pill -->
                    <template v-if="m.role === 'user'">
                      <div class="t3-user-bubble" :class="{ 't3-user-bubble--queued': m.queued }">
                        {{ m.text }}
                      </div>
                      <span v-if="m.queued" class="t3-turn-meta t3-turn-meta--queued mono">queued offline</span>
                    </template>

                    <!-- Agent Message: Clean borderless editorial stream + collapsible work log -->
                    <template v-else>
                      <div class="t3-agent-head">
                        <span class="t3-agent-dot" :class="`t3-agent-dot--${activeSession.provider}`" />
                        <span class="t3-agent-name">{{ activeSession.runtime }}</span>
                        <span class="t3-agent-model mono">{{ activeSession.model }}</span>
                      </div>

                      <div v-if="m.calls && m.calls.length" class="t3-worklog">
                        <button
                          type="button"
                          class="t3-worklog-trigger"
                          @click="toggleWorklog(m.id)"
                        >
                          <svg
                            viewBox="0 0 12 12"
                            width="10"
                            height="10"
                            fill="none"
                            class="t3-chevron"
                            :class="{ 'is-open': expandedLogs[m.id] }"
                            aria-hidden="true"
                          >
                            <path d="M4.2 2.5L7.8 6L4.2 9.5" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round" />
                          </svg>
                          <span class="t3-worklog-summary">{{ m.worklogSummary }}</span>
                          <span v-if="!expandedLogs[m.id] && m.worklogLatest" class="t3-worklog-latest mono">
                            {{ m.worklogLatest }}
                          </span>
                        </button>

                        <div v-if="expandedLogs[m.id]" class="t3-worklog-rail">
                          <div v-for="(tc, tIdx) in m.calls" :key="tIdx" class="t3-tool-row mono">
                            <span class="t3-tool-name">{{ tc.name }}</span>
                            <span class="t3-tool-sum">{{ tc.summary }}</span>
                          </div>
                        </div>
                      </div>

                      <div class="t3-agent-body">
                        <p>{{ m.text }}</p>
                        <div v-if="m.policyNote || m.actionTab" class="t3-gate-row">
                          <span v-if="m.policyNote" class="t3-policy-tag mono">{{ m.policyNote }}</span>
                          <button
                            v-if="m.actionTab"
                            type="button"
                            class="md-inline-action mono"
                            @click="activeTab = m.actionTab"
                          >
                            {{ m.actionLabel }} →
                          </button>
                        </div>
                      </div>
                    </template>
                  </div>

                  <div v-if="thinkingId === activeSession.id" class="t3-turn t3-turn--agent">
                    <div class="t3-agent-head">
                      <span class="dot dot--pulse" style="color: var(--ae-accent-primary)"></span>
                      <span class="t3-agent-name mono">Working...</span>
                    </div>
                  </div>
                </div>

                <div class="t3-composer-shell">
                  <div class="md-quick-chips">
                    <button type="button" class="md-quick-chip" @click="sendPrompt('Run cargo test')">Run tests</button>
                    <button type="button" class="md-quick-chip" @click="sendPrompt('Try curl https://example.com')">Try curl</button>
                    <button type="button" class="md-quick-chip" @click="sendPrompt('Inspect diff')">Inspect diff</button>
                  </div>

                  <form class="t3-composer-box" @submit.prevent="sendPrompt()">
                    <textarea
                      v-model="promptInput"
                      rows="1"
                      class="t3-composer-textarea"
                      :placeholder="`Message ${activeSession.name}…`"
                      aria-label="Message"
                      @keydown="onDemoComposerKeydown"
                    ></textarea>

                    <div class="t3-composer-bar">
                      <div class="t3-composer-bar__left">
                        <button
                          type="button"
                          class="t3-dock-btn"
                          title="Attach image (Ctrl+V or drag & drop in desktop app)"
                          aria-label="Attach image"
                          @click="pushToast('Image paste & drag-drop supported in MetroDeck app', 'sky')"
                        >
                          <svg viewBox="0 0 16 16" width="14" height="14" fill="none" aria-hidden="true">
                            <rect x="2" y="2.6" width="12" height="10.8" rx="2" stroke="currentColor" stroke-width="1.35" />
                            <circle cx="5.6" cy="6.1" r="1.1" fill="currentColor" />
                            <path d="M2.6 11.4l3.1-3 2.3 2.2 1.9-1.8 3.5 3.2" stroke="currentColor" stroke-width="1.3" stroke-linecap="round" stroke-linejoin="round" />
                          </svg>
                        </button>

                        <button
                          type="button"
                          class="t3-dock-btn"
                          title="Local Whisper push-to-talk voice input"
                          aria-label="Voice input"
                          @click="pushToast('Local Whisper push-to-talk built into desktop & mobile app', 'sky')"
                        >
                          <svg viewBox="0 0 16 16" width="14" height="14" fill="none" aria-hidden="true">
                            <rect x="5.75" y="2" width="4.5" height="7.5" rx="2.25" stroke="currentColor" stroke-width="1.4" />
                            <path
                              d="M3.5 7.5a4.5 4.5 0 0 0 9 0M8 12v2.2"
                              stroke="currentColor"
                              stroke-width="1.4"
                              stroke-linecap="round"
                            />
                          </svg>
                        </button>

                        <span class="t3-hotkey-pill mono">
                          <span>Hold</span>
                          <span class="t3-hotkey-kbd">Alt+V</span>
                        </span>
                      </div>

                      <div class="t3-composer-bar__right">
                        <button
                          type="submit"
                          class="t3-send-btn"
                          :class="{ 't3-send-btn--queue': syncOffline }"
                          :disabled="!promptInput.trim()"
                          :title="syncOffline ? 'Queue offline (Enter)' : 'Send message (Enter)'"
                          aria-label="Send message"
                        >
                          <svg viewBox="0 0 16 16" width="14" height="14" fill="none" aria-hidden="true">
                            <path
                              d="M8 12.5V3.5M8 3.5L4.2 7.3M8 3.5L11.8 7.3"
                              stroke="currentColor"
                              stroke-width="1.75"
                              stroke-linecap="round"
                              stroke-linejoin="round"
                            />
                          </svg>
                        </button>
                      </div>
                    </div>
                  </form>
                </div>
              </div>
            </div>

            <!-- 2. Code & PRs (Split File Tree + Unified Diff) -->
            <div v-else-if="activeTab === 'code'" key="code" class="md-panel md-panel--rich">
              <div class="md-pane-toolbar">
                <div class="md-pane-title">
                  <strong class="mono">feat/invoice-sync</strong>
                  <span class="md-diff-stat mono">
                    <i class="t-ok">+48</i> <i class="t-deny">-12</i>
                  </span>
                </div>
                <div class="md-pane-actions">
                  <a
                    v-if="prApproved"
                    :href="DEMO_PR_URL"
                    target="_blank"
                    rel="noopener noreferrer"
                    class="mc-mini-btn mc-mini-btn--primary"
                  >
                    View PR #1 ↗
                  </a>
                  <button
                    v-else
                    type="button"
                    class="mc-mini-btn mc-mini-btn--primary"
                    @click="approvePr"
                  >
                    Approve &amp; Open PR
                  </button>
                </div>
              </div>

              <div class="md-code-split">
                <div class="md-file-list">
                  <button
                    v-for="(f, idx) in CODE_FILES"
                    :key="f.path"
                    type="button"
                    class="md-file-row mono"
                    :class="{ 'is-selected': selectedFileIdx === idx }"
                    @click="selectedFileIdx = idx"
                  >
                    <span>{{ f.short }}</span>
                    <span class="md-file-stat">{{ f.stats }}</span>
                  </button>
                </div>

                <div class="md-diff-pane mono">
                  <div class="md-diff-header">{{ activeCodeFile.path }}</div>
                  <div class="md-diff-lines">
                    <div
                      v-for="(row, rIdx) in activeCodeFile.lines"
                      :key="rIdx"
                      class="md-diff-row"
                      :class="row.cls"
                    >
                      <span class="md-diff-num">{{ row.num }}</span>
                      <span class="md-diff-code">{{ row.text }}</span>
                    </div>
                  </div>
                </div>
              </div>
            </div>

            <!-- 3. Inline Interactive VM Terminal -->
            <div v-else-if="activeTab === 'terminals'" key="terminals" class="md-panel md-panel--term md-panel--rich">
              <div class="md-pane-toolbar">
                <div class="md-pane-title">
                  <span class="dot" style="color: var(--ae-ok-fg)"></span>
                  <strong>Terminal</strong>
                </div>
                <button type="button" class="md-quick-chip" @click="clearVmTerminal">Clear</button>
              </div>

              <div
                ref="vmTerminalRef"
                class="mc-pty-well md-inline-term"
                role="region"
                aria-label="Interactive sandbox VM terminal"
                @click="focusVmInput"
              >
                <div v-for="(line, i) in vmLines" :key="i" class="md-term-line" :class="line.cls">
                  <template v-if="line.cls === 't-prompt'">
                    <span class="t-ok">agent@sb-41</span><span class="t-dim">:</span><span class="t-sky">{{ line.promptPath }}</span><span class="t-dim">$ </span><span class="t-cmd">{{ line.cmd }}</span>
                  </template>
                  <template v-else>{{ line.text }}</template>
                </div>

                <form class="md-term-prompt-row" @submit.prevent="runVmCommand()">
                  <label for="md-vm-inline-input" class="md-term-prompt-label">
                    <span class="t-ok">agent@sb-41</span><span class="t-dim">:</span><span class="t-sky">{{ vmPromptPath }}</span><span class="t-dim">$</span>
                  </label>
                  <input
                    id="md-vm-inline-input"
                    ref="vmInputRef"
                    v-model="vmCmdInput"
                    type="text"
                    class="md-term-inline-input"
                    autocomplete="off"
                    autocorrect="off"
                    autocapitalize="off"
                    spellcheck="false"
                    aria-label="Sandbox VM shell input"
                    placeholder="ls -la"
                    @keydown="onVmKeydown"
                  />
                </form>
              </div>

              <div class="md-quick-chips" style="padding: 0">
                <button type="button" class="md-quick-chip" @click="runVmCommand('help')">help</button>
                <button type="button" class="md-quick-chip" @click="runVmCommand('ls -la')">ls -la</button>
                <button type="button" class="md-quick-chip" @click="runVmCommand('tree')">tree</button>
                <button type="button" class="md-quick-chip" @click="runVmCommand('curl https://google.com')">curl google.com</button>
                <button type="button" class="md-quick-chip" @click="runVmCommand('cargo test')">cargo test</button>
                <button type="button" class="md-quick-chip" @click="runVmCommand('neofetch')">neofetch</button>
              </div>
            </div>

            <!-- 4. Inbox (Rich 2-Phase Host Approval Card) -->
            <div v-else key="approvals" class="md-panel md-panel--rich">
              <div class="md-pane-toolbar">
                <div class="md-pane-title">
                  <strong>Host Approvals</strong>
                  <span class="md-egress-tag mono">Custom extensions · host-only execution</span>
                </div>
              </div>

              <div class="md-approval-card" :class="{ 'is-done': invoiceState === 'fulfilled' }">
                <div class="md-approval-head">
                  <div>
                    <div class="md-approval-kicker-row">
                      <span class="md-ext-badge mono">Custom Extension</span>
                      <span class="md-approval-kicker mono">invoice.send · requested by Antigravity (sb-41)</span>
                    </div>
                    <strong>Send Invoice #1042 to XYZ Corp</strong>
                  </div>
                  <span
                    id="mc-review-status"
                    class="pill"
                    :class="
                      invoiceState === 'fulfilled'
                        ? 'pill--ok'
                        : invoiceState === 'queued'
                          ? 'pill--voice'
                          : invoiceState === 'denied'
                            ? 'pill--deny'
                            : 'pill--warn'
                    "
                  >
                    {{
                      invoiceState === "fulfilled"
                        ? "Sent on Host"
                        : invoiceState === "queued"
                          ? "Queued offline"
                          : invoiceState === "denied"
                            ? "Held as Draft"
                            : "Awaiting Approval"
                    }}
                  </span>
                </div>

                <div class="md-approval-table mono">
                  <div class="md-approval-row">
                    <span>Backend API implementation (20h)</span>
                    <span>$3,500.00</span>
                  </div>
                  <div class="md-approval-row">
                    <span>Offline sync hardening (5h)</span>
                    <span>$750.00</span>
                  </div>
                  <div class="md-approval-row md-approval-row--total">
                    <span>Total · XYZ Corp</span>
                    <span>$4,250.00</span>
                  </div>
                </div>

                <div class="mc-item-actions">
                  <button
                    type="button"
                    id="mc-approve-btn"
                    class="mc-mini-btn mc-mini-btn--primary"
                    :disabled="invoiceState === 'fulfilled'"
                    @click="approveInvoice"
                  >
                    {{ invoiceState === "fulfilled" ? "Sent on Host ✓" : "Approve & Send ($4,250)" }}
                  </button>
                  <button
                    v-if="invoiceState === 'pending'"
                    type="button"
                    class="mc-mini-btn mc-mini-btn--ghost"
                    @click="denyInvoice"
                  >
                    Keep as Draft
                  </button>
                </div>
              </div>
            </div>
          </Transition>

          <div class="md-toast-stack" aria-live="polite">
            <TransitionGroup name="md-toast">
              <div v-for="t in toasts" :key="t.id" class="md-toast" :class="`md-toast--${t.tone}`">
                <strong>{{ t.title }}</strong>
              </div>
            </TransitionGroup>
          </div>
        </div>
      </div>
    </div>
  </div>
</template>
