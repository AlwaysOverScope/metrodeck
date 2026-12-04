<script setup>
import { ref, computed } from "vue";

const activeScreen = ref("overview"); // overview | approvals | agents | projects | infra | tools
const agentViewMode = ref("shells"); // shells | clawtree
const upsOnBattery = ref(true);
const syncOffline = ref(false);
const seq = ref(4812);
const outboxCount = ref(0);
const selectedTtl = ref("15m");
const invoiceState = ref("pending"); // pending | queued | fulfilled
const lockaiPermApproved = ref(false);
const clawMessageSent = ref("");
const clawDraft = ref("");

const pendingApprovalsCount = computed(() => {
  let n = 1; // base 3rd item
  if (invoiceState.value !== "fulfilled") n += 1;
  if (!lockaiPermApproved.value) n += 1;
  return n;
});

const breadcrumbLabel = computed(() => {
  const map = {
    overview: "Overview",
    approvals: "Approvals",
    agents: "Entities & Agents",
    projects: "Projects · Contract A",
    infra: "Infra Monitor",
    tools: "Tools & Policy",
  };
  return map[activeScreen.value];
});

function toggleSubwayMode() {
  syncOffline.value = !syncOffline.value;
  if (!syncOffline.value && outboxCount.value > 0) {
    seq.value += outboxCount.value;
    outboxCount.value = 0;
    if (invoiceState.value === "queued") invoiceState.value = "fulfilled";
  }
}

function approveInvoice() {
  if (invoiceState.value === "fulfilled") return;
  if (syncOffline.value) {
    invoiceState.value = "queued";
    outboxCount.value += 1;
    return;
  }
  seq.value += 1;
  invoiceState.value = "fulfilled";
}

function approveLockAi() {
  if (lockaiPermApproved.value) return;
  if (syncOffline.value) {
    outboxCount.value += 1;
    return;
  }
  seq.value += 1;
  lockaiPermApproved.value = true;
}

function sendClawMessage() {
  if (!clawDraft.value.trim()) return;
  clawMessageSent.value = syncOffline.value
    ? `Queued offline → claude-game-b (UUIDv7)`
    : `Delivered to claude-game-b · seq #${seq.value + 1}`;
  if (syncOffline.value) outboxCount.value += 1;
  else seq.value += 1;
  clawDraft.value = "";
}
</script>

<template>
  <div id="mission-control">
    <div class="mc-frame" role="region" aria-label="Interactive MetroDeck preview">
      <div class="mc-shell">
        <!-- Left Sidebar (matches UI_DESIGN_BOOK.md §3.1 & §6.1) -->
        <aside class="mc-sidebar" aria-label="Mission Control navigation">
          <div class="mc-sidebar-brand">
            <div class="mc-brand-left">
              <span class="mc-window-dots" aria-hidden="true">
                <span></span><span></span><span></span>
              </span>
              <span>MetroDeck</span>
            </div>
            <span class="pill pill--deny" style="padding: 2px 6px; font-size: 9.5px">DENY</span>
          </div>

          <nav class="mc-nav">
            <button
              type="button"
              class="mc-nav-btn"
              :class="{ 'is-active': activeScreen === 'overview' }"
              data-mc-tab="overview"
              @click="activeScreen = 'overview'"
            >
              <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9"><rect x="3" y="3" width="7" height="7" rx="1.5" /><rect x="14" y="3" width="7" height="7" rx="1.5" /><rect x="3" y="14" width="7" height="7" rx="1.5" /><rect x="14" y="14" width="7" height="7" rx="1.5" /></svg>
              <span>Overview</span>
            </button>

            <button
              type="button"
              class="mc-nav-btn"
              :class="{ 'is-active': activeScreen === 'approvals' }"
              data-mc-tab="approvals"
              @click="activeScreen = 'approvals'"
            >
              <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9"><path d="M12 2L4 6v6c0 5.2 3.4 9.7 8 11 4.6-1.3 8-5.8 8-11V6l-8-4z" /><path d="M9 12l2 2 4-4" /></svg>
              <span>Approvals</span>
              <span id="mc-approval-count" class="mc-nav-count mc-nav-count--warn">{{ pendingApprovalsCount }}</span>
            </button>

            <button
              type="button"
              class="mc-nav-btn"
              :class="{ 'is-active': activeScreen === 'agents' }"
              data-mc-tab="agents"
              @click="activeScreen = 'agents'"
            >
              <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9"><polyline points="4 17 10 11 4 5" /><line x1="12" y1="19" x2="20" y2="19" /></svg>
              <span>Agents</span>
              <span class="mc-nav-count mc-nav-count--agent">4</span>
            </button>

            <button
              type="button"
              class="mc-nav-btn"
              :class="{ 'is-active': activeScreen === 'projects' }"
              data-mc-tab="projects"
              @click="activeScreen = 'projects'"
            >
              <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9"><path d="M9 11l3 3L22 4" /><path d="M21 12v7a2 2 0 01-2 2H5a2 2 0 01-2-2V5a2 2 0 012-2h11" /></svg>
              <span>Projects</span>
              <span class="mc-nav-count">3</span>
            </button>

            <button
              type="button"
              class="mc-nav-btn"
              :class="{ 'is-active': activeScreen === 'infra' }"
              data-mc-tab="infra"
              @click="activeScreen = 'infra'"
            >
              <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9"><rect x="3" y="4" width="18" height="6" rx="1.5" /><rect x="3" y="14" width="18" height="6" rx="1.5" /></svg>
              <span>Infra</span>
              <span class="mc-nav-count" :class="upsOnBattery ? 'mc-nav-count--warn' : ''">6</span>
            </button>

            <button
              type="button"
              class="mc-nav-btn"
              :class="{ 'is-active': activeScreen === 'tools' }"
              data-mc-tab="tools"
              @click="activeScreen = 'tools'"
            >
              <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9"><rect x="5" y="11" width="14" height="10" rx="2" /><path d="M8 11V7a4 4 0 018 0v4" /></svg>
              <span>Tools &amp; Policy</span>
              <span class="mc-nav-count">9</span>
            </button>
          </nav>

          <div class="mc-sidebar-footer">
            <div class="mc-outbox-box">
              <div class="mc-outbox-top">
                <span>Outbox Queue</span>
                <span
                  id="mc-outbox-badge"
                  class="mono"
                  :style="{ color: outboxCount > 0 ? 'var(--ae-warn-fg)' : 'var(--ae-ok-fg)', fontWeight: 600 }"
                >
                  {{ outboxCount }} queued
                </span>
              </div>
              <div class="mc-outbox-sub">SQLite WAL &middot; UUIDv7</div>
            </div>
          </div>
        </aside>

        <!-- Main App Area -->
        <div class="mc-main">
          <!-- Top Telemetry Bar (52px — matches UI_DESIGN_BOOK.md §3.1) -->
          <header class="mc-topbar">
            <div class="mc-breadcrumb">
              <span>{{ breadcrumbLabel }}</span>
            </div>

            <div class="mc-cmdk" aria-hidden="true">
              <span>Search entities, projects, or run tool...</span>
              <span class="mc-kbd">⌘K</span>
            </div>

            <div class="mc-topbar-controls">
              <button
                type="button"
                id="mc-subway-toggle"
                class="pill"
                :class="syncOffline ? 'pill--warn' : 'pill--ok'"
                title="Toggle NYC Subway Offline Mode"
                @click="toggleSubwayMode"
              >
                <span class="dot" :class="{ 'dot--pulse': !syncOffline }"></span>
                <span id="mc-sync-text">
                  {{ syncOffline ? `Offline · ${outboxCount} queued` : `Live #${seq}` }}
                </span>
              </button>

              <button
                type="button"
                class="mc-icon-btn"
                :class="{ 'is-warn': upsOnBattery }"
                title="Toggle UPS AC Online / On Battery simulation"
                @click="upsOnBattery = !upsOnBattery"
              >
                <span>{{ upsOnBattery ? "UPS OB 84%" : "UPS OL 100%" }}</span>
              </button>
            </div>
          </header>

          <!-- Screen Body -->
          <div class="mc-content">
            <!-- SCREEN 1: OVERVIEW (Default — matches UI_DESIGN_BOOK.md §6.1) -->
            <template v-if="activeScreen === 'overview'">
              <div v-if="upsOnBattery" class="mc-ups-banner" role="status">
                <span>
                  <strong>&#9650; UPS WARNING:</strong> rack-ups-01 ON BATTERY (OB) &mdash; 84% &middot; 38m remaining
                </span>
                <button type="button" class="mc-ups-banner-btn" @click="activeScreen = 'infra'">
                  Inspect UPS &rarr;
                </button>
              </div>

              <!-- 4 Mission Control KPI Cards -->
              <div class="mc-kpi-grid">
                <div class="mc-kpi-card mc-kpi-card--warn">
                  <span class="mc-kpi-label">Pending Approvals</span>
                  <span class="mc-kpi-val">{{ pendingApprovalsCount }}</span>
                  <span class="mc-kpi-sub">{{ invoiceState === "fulfilled" ? "Invoice sent on host" : "1 invoice urgent" }}</span>
                </div>
                <div class="mc-kpi-card mc-kpi-card--agent">
                  <span class="mc-kpi-label">Active Agents</span>
                  <span class="mc-kpi-val">4</span>
                  <span class="mc-kpi-sub">1 needs_input &middot; 2 working</span>
                </div>
                <div class="mc-kpi-card mc-kpi-card--sky">
                  <span class="mc-kpi-label">Open Tasks</span>
                  <span class="mc-kpi-val">18</span>
                  <span class="mc-kpi-sub">3 projects &middot; 1 waiting review</span>
                </div>
                <div class="mc-kpi-card" :class="upsOnBattery ? 'mc-kpi-card--warn' : 'mc-kpi-card--ok'">
                  <span class="mc-kpi-label">Infra Health</span>
                  <span class="mc-kpi-val">{{ upsOnBattery ? "5/6" : "6/6" }}</span>
                  <span class="mc-kpi-sub">{{ upsOnBattery ? "rack-ups-01 on battery" : "All homelab nodes nominal" }}</span>
                </div>
              </div>

              <!-- Pending Approvals + Active Agents Split -->
              <div class="mc-two-col">
                <div class="mc-box">
                  <div class="mc-box-head">
                    <span class="mc-box-title">Pending Approvals</span>
                    <button type="button" class="mc-link-btn" @click="activeScreen = 'approvals'">Open Inbox &rarr;</button>
                  </div>

                  <div class="mc-item" :class="invoiceState === 'fulfilled' ? 'mc-item--rail-ok' : 'mc-item--rail-warn'">
                    <div class="mc-item-top">
                      <span>Review &amp; Send Invoice: XYZ Corp</span>
                      <span
                        id="mc-review-status"
                        class="pill"
                        :class="
                          invoiceState === 'fulfilled'
                            ? 'pill--ok'
                            : invoiceState === 'queued'
                              ? 'pill--voice'
                              : 'pill--warn'
                        "
                      >
                        {{
                          invoiceState === "fulfilled"
                            ? "fulfilled"
                            : invoiceState === "queued"
                              ? "queued offline"
                              : "$4,250.00"
                        }}
                      </span>
                    </div>
                    <div class="mc-item-meta">Contract A &middot; host continuation: <code>invoice.send</code></div>
                    <div class="mc-item-actions">
                      <button type="button" id="mc-approve-btn" class="mc-mini-btn mc-mini-btn--primary" @click="approveInvoice">
                        {{ invoiceState === "fulfilled" ? "Verified Once ✓" : "Approve & Send" }}
                      </button>
                      <button type="button" class="mc-mini-btn mc-mini-btn--ghost" @click="activeScreen = 'approvals'">
                        Inspect
                      </button>
                    </div>
                  </div>

                  <div class="mc-item" :class="lockaiPermApproved ? 'mc-item--rail-ok' : 'mc-item--rail-warn'">
                    <div class="mc-item-top">
                      <span>lock-ai perm: docs.rs</span>
                      <span class="pill" :class="lockaiPermApproved ? 'pill--ok' : 'pill--sky'">
                        {{ lockaiPermApproved ? "granted 15m" : "TTL 15m" }}
                      </span>
                    </div>
                    <div class="mc-item-meta">agy-contract-a &middot; scoped outbound HTTPS only</div>
                    <div class="mc-item-actions">
                      <button type="button" class="mc-mini-btn mc-mini-btn--primary" @click="approveLockAi">
                        {{ lockaiPermApproved ? "Active (auto-revokes)" : "Approve 15m" }}
                      </button>
                    </div>
                  </div>
                </div>

                <div class="mc-box">
                  <div class="mc-box-head">
                    <span class="mc-box-title">Active Agents</span>
                    <button
                      type="button"
                      class="mc-link-btn"
                      @click="activeScreen = 'agents'; agentViewMode = 'clawtree'"
                    >
                      Clawtree View &rarr;
                    </button>
                  </div>

                  <div class="mc-item">
                    <div class="mc-item-top">
                      <span>agy-contract-a</span>
                      <span class="pill pill--agent">&#9673; working</span>
                    </div>
                    <div class="mc-item-meta">pve-01 / sb-41 &middot; Running Q4 invoice verification tests</div>
                  </div>

                  <div class="mc-item mc-item--rail-warn">
                    <div class="mc-item-top">
                      <span>claude-game-b</span>
                      <span class="pill pill--warn">&#9650; needs_input</span>
                    </div>
                    <div class="mc-item-meta">pve-01 / sb-42 &middot; "Approve WGSL shader pipeline refactor?"</div>
                  </div>

                  <div class="mc-item">
                    <div class="mc-item-top">
                      <span>codex-homelab</span>
                      <span class="pill pill--sky">&#9675; idle</span>
                    </div>
                    <div class="mc-item-meta">local / sb-12 &middot; Zero direct internet &middot; ready for prompt</div>
                  </div>
                </div>
              </div>

              <!-- Infrastructure & UPS Snapshot Strip -->
              <div class="mc-infra-strip">
                <div class="mc-infra-mini">
                  <div class="mc-infra-mini-top">
                    <span>pve-node-1</span>
                    <span style="color: var(--ae-ok-fg)">&#9679;</span>
                  </div>
                  <div class="mc-infra-mini-meta">CPU 42% &middot; RAM 68% &middot; 58&deg;C</div>
                </div>
                <div class="mc-infra-mini">
                  <div class="mc-infra-mini-top">
                    <span>rack-ups-01</span>
                    <span :style="{ color: upsOnBattery ? 'var(--ae-warn-fg)' : 'var(--ae-ok-fg)' }">
                      {{ upsOnBattery ? "▲ OB" : "● OL" }}
                    </span>
                  </div>
                  <div class="mc-infra-mini-meta">{{ upsOnBattery ? "84% · 38m · 412W" : "100% · AC Online" }}</div>
                </div>
                <div class="mc-infra-mini">
                  <div class="mc-infra-mini-top">
                    <span>nas-truenas</span>
                    <span style="color: var(--ae-ok-fg)">&#9679;</span>
                  </div>
                  <div class="mc-infra-mini-meta">CPU 11% &middot; DISK 71%</div>
                </div>
                <div class="mc-infra-mini">
                  <div class="mc-infra-mini-top">
                    <span>vm-lockai-01</span>
                    <span style="color: var(--ae-accent-agent)">&#9673;</span>
                  </div>
                  <div class="mc-infra-mini-meta">3 Firecracker pods &middot; 0 egress</div>
                </div>
              </div>
            </template>

            <!-- SCREEN 2: APPROVALS SPLIT INBOX (§6.5) -->
            <template v-else-if="activeScreen === 'approvals'">
              <div class="mc-two-col">
                <div class="mc-box">
                  <div class="mc-box-head">
                    <span class="mc-box-title">TOOL ACTION REVIEW &middot; Invoice #1042</span>
                    <span class="pill" :class="invoiceState === 'fulfilled' ? 'pill--ok' : 'pill--warn'">
                      {{ invoiceState === "fulfilled" ? "Fulfilled" : "Expires 4h" }}
                    </span>
                  </div>
                  <div class="invoice-table">
                    <div class="invoice-row"><span>Backend API Architecture (20h)</span><span>$3,500.00</span></div>
                    <div class="invoice-row"><span>Sync Hardening &amp; WAL Tests (5h)</span><span>$750.00</span></div>
                    <div class="invoice-row invoice-row--total"><span>TOTAL (XYZ Corp · Net 15)</span><span>$4,250.00</span></div>
                  </div>
                  <div class="mc-item-meta">Host Continuation: <code>invoice.send</code> (<code>STRIPE_API_KEY</code> stays on host)</div>
                  <div class="mc-item-actions">
                    <button type="button" class="mc-mini-btn mc-mini-btn--primary" @click="approveInvoice">
                      {{ invoiceState === "fulfilled" ? "Executed on Host ✓" : "Approve & Execute invoice.send" }}
                    </button>
                  </div>
                </div>

                <div class="mc-box">
                  <div class="mc-box-head">
                    <span class="mc-box-title">LOCK-AI PERMISSION &middot; docs.rs</span>
                    <span class="pill pill--sky">Temporary TTL</span>
                  </div>
                  <div class="mc-item-meta">
                    Requester: <code>agy-contract-a</code> (sandbox <code>sb-41</code>)<br />
                    Justification: "Fetch rustdoc reference for tower-http compression layer."
                  </div>
                  <div class="mc-item-actions">
                    <button
                      v-for="ttl in ['5m', '15m', '1h', '24h']"
                      :key="ttl"
                      type="button"
                      class="mc-mini-btn"
                      :class="selectedTtl === ttl ? 'mc-mini-btn--primary' : 'mc-mini-btn--ghost'"
                      @click="selectedTtl = ttl"
                    >
                      {{ ttl }}
                    </button>
                  </div>
                  <div class="mc-item-meta">Temporary grant only. Auto-revokes after <strong>{{ selectedTtl }}</strong>.</div>
                </div>
              </div>
            </template>

            <!-- SCREEN 3: AGENTS & CLAWTREE ALTERNATIVE VIEW (§6.3) -->
            <template v-else-if="activeScreen === 'agents'">
              <div class="mc-box-head">
                <span class="mc-box-title">Entities &amp; Agent Shells</span>
                <div class="mc-seg">
                  <button
                    type="button"
                    class="mc-seg-btn"
                    :class="{ 'is-active': agentViewMode === 'shells' }"
                    @click="agentViewMode = 'shells'"
                  >
                    Agent Shells
                  </button>
                  <button
                    type="button"
                    class="mc-seg-btn"
                    :class="{ 'is-active': agentViewMode === 'clawtree' }"
                    @click="agentViewMode = 'clawtree'"
                  >
                    Clawtree View
                  </button>
                </div>
              </div>

              <div v-if="agentViewMode === 'shells'" class="mc-pty-well">
                <div><span class="t-dim">[14:02:11]</span> <span class="t-sky">$ agy</span> --role worker --workspace /work/contract-a</div>
                <div><span class="t-dim">[14:02:12]</span> <span class="t-ok">lockai</span>  sandbox sb-41 active (firecracker &middot; zero direct internet)</div>
                <div><span class="t-dim">[14:02:14]</span> <span class="t-sky">lockctl</span> invoke invoice.create_draft --client "XYZ Corp" --total 4250</div>
                <div><span class="t-dim">[14:02:14]</span> <span class="t-ok">policy</span>  entity:agy &rarr; invoice.create_draft ALLOW (scoped)</div>
                <div><span class="t-dim">[14:02:15]</span> <span class="t-deny">policy</span>  entity:agy &rarr; invoice.send DENY (expose_to_lockai=false)</div>
                <div><span class="t-dim">[14:02:15]</span> <span class="t-warn">review</span>  Paused pending operator phone approval (appr_0193a8f2).</div>
              </div>

              <div v-else class="mc-claw-grid">
                <div class="mc-claw-bucket">
                  <span class="pill pill--warn">&#9650; NEEDS INPUT (1)</span>
                  <strong>Shader Architect (claude-game-b)</strong>
                  <span class="mc-item-meta mono">~/proj/game-b &middot; claude</span>
                  <form class="mc-claw-input" @submit.prevent="sendClawMessage">
                    <input v-model="clawDraft" type="text" placeholder="Quick send_message..." />
                    <button type="submit" class="mc-mini-btn mc-mini-btn--primary">Send</button>
                  </form>
                  <span v-if="clawMessageSent" class="mono" style="font-size: 10.5px; color: var(--ae-ok-fg)">
                    {{ clawMessageSent }}
                  </span>
                </div>
                <div class="mc-claw-bucket">
                  <span class="pill pill--agent">&#9673; WORKING (2)</span>
                  <strong>Invoice Runner (agy-contract-a)</strong>
                  <span class="mc-item-meta mono">~/proj/contract-a &middot; agy &middot; ent_04</span>
                </div>
                <div class="mc-claw-bucket">
                  <span class="pill pill--voice">&#9675; WAITING ON SUBAGENTS (1)</span>
                  <strong>Homelab Orchestrator</strong>
                  <span class="mc-item-meta mono">~/homelab/ansible &middot; agy</span>
                </div>
                <div class="mc-claw-bucket">
                  <span class="pill pill--sky">&#9675; IDLE (1)</span>
                  <strong>Infra Docs Helper (codex-homelab)</strong>
                  <span class="mc-item-meta mono">~/homelab/docs &middot; codex</span>
                </div>
              </div>
            </template>

            <!-- SCREEN 4: PROJECTS KANBAN (§6.4) -->
            <template v-else-if="activeScreen === 'projects'">
              <div class="mc-box-head">
                <span class="mc-box-title">Contract A &middot; Host: pve-01</span>
                <span class="pill pill--sky">Caps: invoice.create_draft</span>
              </div>
              <div class="mc-kanban">
                <div class="mc-col">
                  <div class="mc-col-head"><span>TODO</span><span>2</span></div>
                  <div class="mc-task">
                    <span class="pill pill--warn" style="width: fit-content">HIGH</span>
                    <strong>Sync Q4 receipt ledger</strong>
                    <span class="mc-item-meta">#billing</span>
                  </div>
                </div>
                <div class="mc-col">
                  <div class="mc-col-head"><span>IN PROGRESS</span><span>1</span></div>
                  <div class="mc-task">
                    <span class="pill pill--sky" style="width: fit-content">NORM</span>
                    <strong>Draft Nov timesheet</strong>
                    <span class="mc-item-meta">@agy-contract</span>
                  </div>
                </div>
                <div class="mc-col">
                  <div class="mc-col-head"><span>WAITING APPROVAL</span><span>1</span></div>
                  <div class="mc-task">
                    <span class="pill pill--deny" style="width: fit-content">URGENT</span>
                    <strong>Send XYZ Invoice #1042</strong>
                    <span class="mc-item-meta">&rarr; Phone Inbox</span>
                  </div>
                </div>
                <div class="mc-col">
                  <div class="mc-col-head"><span>DONE</span><span>6</span></div>
                  <div class="mc-task">
                    <span class="pill pill--ok" style="width: fit-content">DONE</span>
                    <strong>Harden WAL replay CI</strong>
                    <span class="mc-item-meta">@agy-contract</span>
                  </div>
                </div>
              </div>
            </template>

            <!-- SCREEN 5: INFRA & UPS MONITOR (§6.2) -->
            <template v-else-if="activeScreen === 'infra'" data-mc-panel="infra">
              <div class="mc-ups-card" :class="{ 'is-online': !upsOnBattery }" data-mc-panel="infra">
                <div class="mc-box-head">
                  <strong>UPS: rack-ups-01 (APC Smart-UPS 1500)</strong>
                  <span class="pill" :class="upsOnBattery ? 'pill--warn' : 'pill--ok'">
                    {{ upsOnBattery ? "▲ OB · ON BATTERY" : "● OL · AC ONLINE" }}
                  </span>
                </div>
                <div class="mc-ups-metrics">
                  <div>
                    <div class="mc-kpi-label">Battery</div>
                    <div class="mc-kpi-val">{{ upsOnBattery ? "84.0%" : "100%" }}</div>
                  </div>
                  <div>
                    <div class="mc-kpi-label">Est. Runtime</div>
                    <div class="mc-kpi-val">{{ upsOnBattery ? "38m 12s" : "46m 00s" }}</div>
                  </div>
                  <div>
                    <div class="mc-kpi-label">Load</div>
                    <div class="mc-kpi-val">41.2%</div>
                  </div>
                  <div>
                    <div class="mc-kpi-label">Output</div>
                    <div class="mc-kpi-val">412 W</div>
                  </div>
                </div>
                <div class="mc-ups-bar">
                  <div class="mc-ups-fill" :style="{ width: upsOnBattery ? '84%' : '100%' }"></div>
                </div>
              </div>

              <div class="mc-nodes-grid">
                <div class="mc-box">
                  <div class="mc-box-head">
                    <strong>pve-node-1 (proxmox_node)</strong>
                    <span class="pill pill--ok">&#9679; healthy</span>
                  </div>
                  <div class="mc-item-meta mono">CPU 42.3% &middot; RAM 43.5 / 64 GB &middot; TEMP 58&deg;C &middot; 7 VMs</div>
                </div>
                <div class="mc-box">
                  <div class="mc-box-head">
                    <strong>vm-lockai-9101 (proxmox_vm)</strong>
                    <span class="pill pill--agent">&#9673; firecracker</span>
                  </div>
                  <div class="mc-item-meta mono">CPU 18.5% &middot; RAM 6.2 / 16 GB &middot; 3 Active Sandboxes</div>
                </div>
              </div>
            </template>

            <!-- SCREEN 6: TOOLS & POLICY MATRIX -->
            <template v-else>
              <div class="mc-box">
                <div class="mc-box-head">
                  <span class="mc-box-title">Least-Privilege Policy Prover Matrix</span>
                  <span class="pill pill--deny">Baseline: PolicyEffect::Deny</span>
                </div>
                <div class="invoice-table">
                  <div class="invoice-row"><span>entity:agy &rarr; invoice.create_draft</span><span class="pill pill--ok">ALLOW</span></div>
                  <div class="invoice-row"><span>entity:agy &rarr; invoice.send</span><span class="pill pill--deny">DENY (host-only)</span></div>
                  <div class="invoice-row"><span>entity:claude &rarr; git.push_branch</span><span class="pill pill--warn">REQUIRE_APPROVAL</span></div>
                  <div class="invoice-row"><span>host-tools &rarr; stt.transcribe (Whisper)</span><span class="pill pill--ok">ALLOW (local unix)</span></div>
                  <div class="invoice-row"><span>sandbox:* &rarr; host.env.SECRETS</span><span class="pill pill--deny">EXPLICIT DENY</span></div>
                </div>
              </div>
            </template>
          </div>
        </div>
      </div>
    </div>

    <p class="mc-preview-caption">
      Interactive preview &mdash; click tabs, toggle <strong>Live / Offline</strong>, or approve a pending action.
    </p>
  </div>
</template>
