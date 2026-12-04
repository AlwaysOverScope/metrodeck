<script setup>
import { ref, computed, nextTick, onMounted, onBeforeUnmount } from "vue";
import { detectPlatform } from "../composables/useReleaseDownload.js";

const isMac = ref(false);
const sendShortcutLabel = computed(() => (isMac.value ? "⌘↵" : "Ctrl+↵"));
const sectionRef = ref(null);
const notepadRef = ref(null);

const AGENTS = [
  { id: "claude", name: "Claude Code", short: "Claude", color: "#E07A57" },
  { id: "codex", name: "Codex CLI", short: "Codex", color: "#10A37F" },
  { id: "agy", name: "Antigravity", short: "Antigravity", color: "#58B4FF" },
];

const PROJECTS = ref([
  {
    id: "contract-a",
    name: "Contract A",
    branch: "feat/invoice-sync",
    color: "#8B7DFF",
    file: "Scratchpad.md",
    note: `# Contract A — Billing Tasks\n\n- [ ] Prevent duplicate invoices if a request retries\n- [ ] Add PDF export button to the billing page\n- [ ] Ask for approval before sending the $4,250 invoice`,
  },
  {
    id: "homelab-ops",
    name: "Homelab Ops",
    branch: "main",
    color: "#E57000",
    file: "Runbook.md",
    note: `# Homelab Setup Checklist\n\n- [ ] Spin up a fresh Ubuntu sandbox VM on Proxmox\n- [ ] Auto-shut down servers if UPS battery drops below 20%\n- [ ] Upgrade SSH and VPN tunnels to post-quantum encryption`,
  },
  {
    id: "side-saas",
    name: "Side SaaS",
    branch: "feat/mobile-offline",
    color: "#34D399",
    file: "Scratchpad.md",
    note: `# Weekend Launch Checklist\n\n- [ ] Retry failed mobile actions once signal comes back\n- [ ] Run the full test suite before cutting v0.2.0\n- [ ] Publish the Windows installer to GitHub Releases`,
  },
]);

const activeProjectId = ref("contract-a");
const notepadMode = ref("preview"); // preview | edit
const activeAgentId = ref("claude");

// Highlight / Selection state
const selectedBlockIdx = ref(1); // Pre-highlight first bullet so the flow is immediately visible
const selectedText = ref("Prevent duplicate invoices if a request retries");
const isCustomSelection = ref(false);
const quickNoteOpen = ref(false);
const quickNoteText = ref("");
const quickNoteInputRef = ref(null);
const previewWrapRef = ref(null);
const editorRef = ref(null);

// Live dispatched bubbles per project
const dispatchesByProject = ref({});
let dispatchSeq = 1;
const activeTimers = new Set();

const activeProject = computed(
  () => PROJECTS.value.find((p) => p.id === activeProjectId.value) || PROJECTS.value[0]
);

const activeAgent = computed(
  () => AGENTS.find((a) => a.id === activeAgentId.value) || AGENTS[0]
);

const previewBlocks = computed(() => {
  const lines = (activeProject.value.note || "").split("\n");
  const blocks = [];
  lines.forEach((line, lineIdx) => {
    if (!line.trim().length) return;
    if (line.startsWith("# ")) {
      blocks.push({ kind: "h", text: line.slice(2), checked: false, lineIdx });
    } else if (/^- \[[xX]\] /.test(line)) {
      blocks.push({ kind: "li", text: line.slice(6), checked: true, lineIdx });
    } else if (line.startsWith("- [ ] ")) {
      blocks.push({ kind: "li", text: line.slice(6), checked: false, lineIdx });
    } else if (line.startsWith("- ")) {
      blocks.push({ kind: "li", text: line.slice(2), checked: false, lineIdx });
    } else {
      blocks.push({ kind: "p", text: line, checked: false, lineIdx });
    }
  });
  return blocks;
});

function checkChecklistItem(projId, blockIdx, excerpt) {
  const proj = PROJECTS.value.find((p) => p.id === projId);
  if (!proj) return;
  const lines = (proj.note || "").split("\n");
  const nonEmptyLineIndices = [];
  lines.forEach((l, i) => {
    if (l.trim().length > 0) nonEmptyLineIndices.push(i);
  });

  let targetLineIdx =
    blockIdx !== null && blockIdx !== undefined && nonEmptyLineIndices[blockIdx] !== undefined
      ? nonEmptyLineIndices[blockIdx]
      : -1;

  if (targetLineIdx === -1 && excerpt) {
    const lowExcerpt = excerpt.toLowerCase();
    targetLineIdx = lines.findIndex(
      (l) => l.startsWith("- ") && l.toLowerCase().includes(lowExcerpt)
    );
  }

  if (targetLineIdx === -1) return;
  const line = lines[targetLineIdx];
  if (/^- \[[xX]\] /.test(line)) return;
  if (line.startsWith("- [ ] ")) {
    lines[targetLineIdx] = `- [x] ${line.slice(6)}`;
  } else if (line.startsWith("- ")) {
    lines[targetLineIdx] = `- [x] ${line.slice(2)}`;
  } else {
    return;
  }
  proj.note = lines.join("\n");
}

function toggleCheck(lineIdx) {
  const proj = activeProject.value;
  const lines = (proj.note || "").split("\n");
  const line = lines[lineIdx];
  if (!line) return;
  if (/^- \[[xX]\] /.test(line)) {
    lines[lineIdx] = `- [ ] ${line.slice(6)}`;
  } else if (line.startsWith("- [ ] ")) {
    lines[lineIdx] = `- [x] ${line.slice(6)}`;
  } else if (line.startsWith("- ")) {
    lines[lineIdx] = `- [x] ${line.slice(2)}`;
  }
  proj.note = lines.join("\n");
}

const activeDispatches = computed(
  () => dispatchesByProject.value[activeProjectId.value] || []
);

function blockDispatchStatus(idx) {
  const list = activeDispatches.value;
  for (let i = list.length - 1; i >= 0; i--) {
    if (list[i].blockIdx === idx) return list[i].status;
  }
  return null;
}

function selectProject(projId) {
  activeProjectId.value = projId;
  quickNoteOpen.value = false;
  quickNoteText.value = "";
  isCustomSelection.value = false;
  const blocks = previewBlocks.value;
  const firstBulletIdx = blocks.findIndex((b) => b.kind === "li");
  if (firstBulletIdx !== -1) {
    selectedBlockIdx.value = firstBulletIdx;
    selectedText.value = blocks[firstBulletIdx].text;
  } else {
    selectedBlockIdx.value = null;
    selectedText.value = "";
  }
}

function selectBlock(idx, block) {
  // If the user just completed a native drag-selection inside preview, let handlePreviewMouseUp win
  const sel = typeof window !== "undefined" ? window.getSelection() : null;
  if (sel && sel.toString().trim().length >= 3) return;

  if (selectedBlockIdx.value === idx && !isCustomSelection.value && selectedText.value) {
    // Clicking the already-highlighted line keeps it ready unless they click dismiss
    return;
  }
  selectedBlockIdx.value = idx;
  selectedText.value = block.text;
  isCustomSelection.value = false;
  quickNoteOpen.value = false;
}

function handlePreviewMouseUp() {
  if (typeof window === "undefined") return;
  const sel = window.getSelection();
  if (!sel || sel.isCollapsed) return;
  const raw = sel.toString().trim().replace(/\s+/g, " ");
  if (raw.length < 3) return;
  if (previewWrapRef.value && !previewWrapRef.value.contains(sel.anchorNode)) return;

  // Locate closest block index if inside one
  let node = sel.anchorNode;
  if (node && node.nodeType === 3) node = node.parentElement;
  const blockEl = node?.closest?.("[data-block-idx]");
  const idx = blockEl ? Number(blockEl.getAttribute("data-block-idx")) : null;

  selectedBlockIdx.value = Number.isFinite(idx) ? idx : null;
  selectedText.value = raw.slice(0, 140);
  isCustomSelection.value = true;
  quickNoteOpen.value = false;
}

function handleEditorSelect() {
  const el = editorRef.value;
  if (!el) return;
  const start = el.selectionStart ?? 0;
  const end = el.selectionEnd ?? 0;
  if (end <= start) return;
  const raw = el.value.slice(start, end).trim().replace(/\s+/g, " ");
  if (raw.length < 2) return;
  selectedBlockIdx.value = null;
  selectedText.value = raw.slice(0, 140);
  isCustomSelection.value = true;
}

function clearSelection() {
  selectedBlockIdx.value = null;
  selectedText.value = "";
  isCustomSelection.value = false;
  quickNoteOpen.value = false;
  quickNoteText.value = "";
  if (typeof window !== "undefined") {
    window.getSelection()?.removeAllRanges();
  }
}

async function openQuickNote() {
  quickNoteOpen.value = true;
  await nextTick();
  quickNoteInputRef.value?.focus();
}

function buildSimulatedReply(excerpt, agent, proj, extraNote) {
  const low = excerpt.toLowerCase();
  if (low.includes("duplicate") || low.includes("retries")) {
    return `Added a retry guard to invoice.rs on ${proj.branch} — 4 billing tests passing in sandbox.`;
  }
  if (low.includes("pdf") || low.includes("export")) {
    return `Added the PDF export action to BillingView.vue and verified invoice rendering.`;
  }
  if (low.includes("approval") || low.includes("4,250")) {
    return `Gated the $4,250 invoice send behind 1-tap approval in your Inbox.`;
  }
  if (low.includes("ubuntu") || low.includes("proxmox") || low.includes("sandbox vm")) {
    return `Cloned a fresh isolated Ubuntu sandbox VM from template on Proxmox.`;
  }
  if (low.includes("ups") || low.includes("battery") || low.includes("20%")) {
    return `Configured automatic graceful shutdown when UPS battery drops below 20%.`;
  }
  if (low.includes("post-quantum") || low.includes("quantum") || low.includes("ssh") || low.includes("vpn")) {
    return `Enabled hybrid post-quantum key exchange across SSH and VPN tunnels — all peers verified.`;
  }
  if (low.includes("mobile") || low.includes("signal")) {
    return `Verified offline queue replays cleanly once signal returns — zero duplicate runs.`;
  }
  if (low.includes("test suite") || low.includes("v0.2.0")) {
    return `Running the full test suite inside ${proj.name} sandbox on ${proj.branch}.`;
  }
  if (low.includes("windows") || low.includes("installer") || low.includes("release")) {
    return `Built the Windows setup installer and drafted the GitHub Release upload.`;
  }
  if (extraNote) {
    return `Picked up on ${proj.branch} with note ("${extraNote.slice(0, 48)}") — streaming changes to Work view.`;
  }
  return `Picked up on ${proj.branch} — ${agent.short} is working on this selection inside the sandbox.`;
}

function dispatchSelection(agentId = activeAgentId.value) {
  const excerpt = selectedText.value.trim();
  if (!excerpt) return;

  activeAgentId.value = agentId;
  const agent = AGENTS.find((a) => a.id === agentId) || AGENTS[0];
  const proj = activeProject.value;
  const projId = proj.id;
  const extraNote = quickNoteText.value.trim();
  const blockIdx = selectedBlockIdx.value;

  const entry = {
    id: `disp-${dispatchSeq++}`,
    agent,
    branch: proj.branch,
    excerpt,
    extraNote,
    blockIdx,
    status: "chewing",
    reply: "",
  };

  const current = dispatchesByProject.value[projId] || [];
  // Keep latest 2 bubbles so the card stays crisp and compact
  dispatchesByProject.value = {
    ...dispatchesByProject.value,
    [projId]: [entry, ...current].slice(0, 2),
  };

  quickNoteOpen.value = false;
  quickNoteText.value = "";
  if (typeof window !== "undefined") {
    window.getSelection()?.removeAllRanges();
  }

  // Collapse the selection pill after sending so the dispatch bubble shines
  selectedText.value = "";
  selectedBlockIdx.value = null;
  isCustomSelection.value = false;

  const timer = setTimeout(() => {
    activeTimers.delete(timer);
    const list = dispatchesByProject.value[projId] || [];
    const target = list.find((d) => d.id === entry.id);
    if (target) {
      target.status = "replied";
      target.reply = buildSimulatedReply(excerpt, agent, proj, extraNote);
    }
    checkChecklistItem(projId, blockIdx, excerpt);
  }, 1150);
  activeTimers.add(timer);
}

function resolveDispatch(dispatchId) {
  const projId = activeProjectId.value;
  const list = dispatchesByProject.value[projId] || [];
  dispatchesByProject.value = {
    ...dispatchesByProject.value,
    [projId]: list.filter((d) => d.id !== dispatchId),
  };
}

function isSectionInViewport() {
  const el = sectionRef.value;
  if (!el || typeof window === "undefined") return false;
  const r = el.getBoundingClientRect();
  return r.bottom > 40 && r.top < window.innerHeight - 40;
}

function handleGlobalKeydown(e) {
  if (!selectedText.value) return;

  const isSendCombo =
    ((e.metaKey || e.ctrlKey) && e.key === "Enter") ||
    (e.ctrlKey && e.code === "Space");
  const isEsc = e.key === "Escape";
  if (!isSendCombo && !isEsc) return;

  // Never hijack hotkeys when the user is typing in an input/textarea outside the Spec Notepad
  const target = e.target;
  const insideNotepad = Boolean(notepadRef.value && target && notepadRef.value.contains(target));
  const isEditable =
    target &&
    (target.tagName === "INPUT" ||
      target.tagName === "TEXTAREA" ||
      target.isContentEditable);
  if (isEditable && !insideNotepad) return;
  if (!insideNotepad && !isSectionInViewport()) return;

  if (isSendCombo) {
    e.preventDefault();
    dispatchSelection(activeAgentId.value);
    return;
  }
  if (isEsc) {
    clearSelection();
  }
}

onMounted(() => {
  const detected = detectPlatform(
    navigator.userAgent || "",
    navigator.userAgentData?.platform || navigator.platform || ""
  );
  isMac.value = detected.os === "mac";
  window.addEventListener("keydown", handleGlobalKeydown);
});

onBeforeUnmount(() => {
  if (typeof window !== "undefined") {
    window.removeEventListener("keydown", handleGlobalKeydown);
  }
  for (const t of activeTimers) clearTimeout(t);
  activeTimers.clear();
});
</script>

<template>
  <section id="workspace-tools" ref="sectionRef" class="section">
    <div class="container">
      <div class="section-head">
        <h2>Organize every project. Keep your tools close.</h2>
      </div>

      <div class="wt-grid">
        <!-- Left Column: Workspace Capabilities -->
        <div class="wt-left">
          <div class="wt-features">
            <div class="wt-feature-row">
              <span class="wt-feature-icon wt-feature-icon--tabs" aria-hidden="true">
                <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round">
                  <rect x="3" y="4" width="18" height="16" rx="2" />
                  <path d="M3 10h18M9 4v6" />
                </svg>
              </span>
              <div>
                <strong>Pinned project workspaces</strong>
                <p>Keep every client repo, homelab stack, and side project in its own isolated tab, branch, and agent pool.</p>
              </div>
            </div>

            <div class="wt-feature-row">
              <span class="wt-feature-icon wt-feature-icon--note" aria-hidden="true">
                <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round">
                  <path d="M14 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V8Z" />
                  <polyline points="14 2 14 8 20 8" />
                  <line x1="8" y1="13" x2="16" y2="13" />
                  <line x1="8" y1="17" x2="13" y2="17" />
                </svg>
              </span>
              <div>
                <strong>Highlight-to-agent Spec Notepad</strong>
                <p>Highlight any line in your markdown scratchpad and press <kbd class="wt-inline-kbd mono">{{ sendShortcutLabel }}</kbd> to send it straight to an agent &mdash; with live status bubbles inline.</p>
              </div>
            </div>

            <div class="wt-feature-row">
              <span class="wt-feature-icon wt-feature-icon--sdk" aria-hidden="true">
                <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round">
                  <path d="M14.7 6.3a1 1 0 0 0 0 1.4l1.6 1.6a1 1 0 0 0 1.4 0l3.77-3.77a6 6 0 0 1-7.94 7.94l-6.91 6.91a2.12 2.12 0 0 1-3-3l6.91-6.91a6 6 0 0 1 7.94-7.94l-3.76 3.76Z" />
                </svg>
              </span>
              <div>
                <strong>Drop-in custom extensions</strong>
                <p>Register your own host scripts, APIs, or CLIs as Custom Extensions &mdash; gated by the same approval engine.</p>
              </div>
            </div>
          </div>
        </div>

        <!-- Right Column: Project Tabs + Live Interactive Spec Notepad -->
        <div
          ref="notepadRef"
          class="wt-notepad"
          role="region"
          aria-label="Interactive Spec Notepad preview"
        >
          <!-- Attached Project Tabs Strip -->
          <div class="wt-notepad-tabbar" role="tablist" aria-label="Switch demo project">
            <button
              v-for="proj in PROJECTS"
              :key="proj.id"
              type="button"
              role="tab"
              class="wt-notepad-tab"
              :class="{ 'is-active': activeProjectId === proj.id }"
              :style="{ '--tab-color': proj.color }"
              :aria-selected="activeProjectId === proj.id"
              @click="selectProject(proj.id)"
            >
              <span class="wt-tab-dot" :style="{ background: proj.color }" aria-hidden="true"></span>
              <span>{{ proj.name }}</span>
            </button>
          </div>

          <div class="wt-notepad-head">
            <div class="wt-notepad-meta">
              <span class="wt-notepad-eyebrow mono">SPEC NOTEPAD</span>
              <span class="wt-notepad-file mono">
                {{ activeProject.file }}
              </span>
            </div>

            <div class="wt-mode-toggle mono">
              <button
                type="button"
                class="wt-mode-btn"
                :class="{ 'is-active': notepadMode === 'preview' }"
                @click="notepadMode = 'preview'"
              >
                Preview
              </button>
              <button
                type="button"
                class="wt-mode-btn"
                :class="{ 'is-active': notepadMode === 'edit' }"
                @click="notepadMode = 'edit'"
              >
                Edit
              </button>
            </div>
          </div>

          <div class="wt-notepad-body">
            <!-- Edit Mode -->
            <textarea
              v-if="notepadMode === 'edit'"
              ref="editorRef"
              v-model="activeProject.note"
              class="wt-notepad-editor mono"
              aria-label="Project Spec Notepad editor"
              spellcheck="false"
              @select="handleEditorSelect"
              @mouseup="handleEditorSelect"
              @keyup="handleEditorSelect"
            ></textarea>

            <!-- Preview Mode (Click or Drag-Highlight any line to send to an agent) -->
            <div
              v-else
              ref="previewWrapRef"
              class="wt-notepad-preview"
              @mouseup="handlePreviewMouseUp"
            >
              <template v-for="(block, idx) in previewBlocks" :key="idx">
                <h4
                  v-if="block.kind === 'h'"
                  :data-block-idx="idx"
                  class="wt-preview-h"
                >
                  {{ block.text }}
                </h4>
                <div
                  v-else-if="block.kind === 'li'"
                  :data-block-idx="idx"
                  class="wt-preview-li"
                  :class="{
                    'is-selected': selectedBlockIdx === idx && !isCustomSelection,
                    'is-chewing': blockDispatchStatus(idx) === 'chewing',
                    'is-replied': blockDispatchStatus(idx) === 'replied',
                    'is-checked': block.checked,
                  }"
                  @click="selectBlock(idx, block)"
                >
                  <button
                    type="button"
                    class="wt-check"
                    :class="{ 'is-checked': block.checked }"
                    :aria-pressed="block.checked"
                    :aria-label="block.checked ? 'Uncheck item' : 'Check item'"
                    @click.stop="toggleCheck(block.lineIdx)"
                  >
                    <svg v-if="block.checked" viewBox="0 0 12 12" width="10" height="10" fill="none" aria-hidden="true">
                      <path
                        d="M2.2 6.3 4.8 8.9 9.8 3.2"
                        stroke="currentColor"
                        stroke-width="2"
                        stroke-linecap="round"
                        stroke-linejoin="round"
                      />
                    </svg>
                  </button>
                  <span class="wt-li-text">
                    <mark v-if="selectedBlockIdx === idx && !isCustomSelection" class="wt-mark">{{ block.text }}</mark>
                    <template v-else>{{ block.text }}</template>
                  </span>
                </div>
                <p
                  v-else
                  :data-block-idx="idx"
                  class="wt-preview-p"
                  :class="{ 'is-selected': selectedBlockIdx === idx && !isCustomSelection }"
                  @click="selectBlock(idx, block)"
                >
                  <mark v-if="selectedBlockIdx === idx && !isCustomSelection" class="wt-mark">{{ block.text }}</mark>
                  <template v-else>{{ block.text }}</template>
                </p>
              </template>
            </div>

            <!-- Floating Glassmorphic Highlight-to-Agent Action Pill -->
            <div
              v-if="selectedText"
              class="wt-selection-dock"
              aria-label="Send highlighted text to an agent"
            >
              <div
                class="wt-selection-bar"
                :class="{ 'wt-selection-bar--note': quickNoteOpen }"
                @mousedown.stop
              >
                <!-- Expanded Inline Extra-Note Mode -->
                <form
                  v-if="quickNoteOpen"
                  class="wt-quick-note-form"
                  @submit.prevent="dispatchSelection(activeAgentId)"
                >
                  <span class="wt-quick-note-target mono">→ {{ activeAgent.short }}</span>
                  <input
                    ref="quickNoteInputRef"
                    v-model="quickNoteText"
                    type="text"
                    class="wt-quick-note-input"
                    :placeholder="`Add note for ${activeAgent.short}…`"
                    @keydown.esc.stop="quickNoteOpen = false; quickNoteText = ''"
                  />
                  <button type="submit" class="wt-sel-primary">
                    <span>Send</span>
                    <span class="wt-sel-kbd mono">↵</span>
                  </button>
                  <button
                    type="button"
                    class="wt-sel-close"
                    aria-label="Cancel extra note"
                    @click="quickNoteOpen = false; quickNoteText = ''"
                  >
                    ×
                  </button>
                </form>

                <!-- Default Compact Send-to-Agent Pill -->
                <template v-else>
                  <button
                    type="button"
                    class="wt-sel-primary"
                    :title="`Send highlight to ${activeAgent.name} (${sendShortcutLabel})`"
                    @mousedown.prevent
                    @click="dispatchSelection(activeAgentId)"
                  >
                    <svg viewBox="0 0 16 16" width="12" height="12" fill="none" aria-hidden="true">
                      <path
                        d="M2.2 8.2 13.5 2.5 9.8 13.8 7.7 9.2 2.2 8.2Z"
                        stroke="currentColor"
                        stroke-width="1.5"
                        stroke-linejoin="round"
                      />
                    </svg>
                    <span>Send to {{ activeAgent.short }}</span>
                    <span class="wt-sel-kbd mono">{{ sendShortcutLabel }}</span>
                  </button>

                  <button
                    type="button"
                    class="wt-sel-secondary"
                    title="Add an extra instruction before sending"
                    @mousedown.prevent
                    @click="openQuickNote"
                  >
                    <span>+ Note</span>
                  </button>

                  <span class="wt-sel-divider" aria-hidden="true"></span>

                  <div class="wt-sel-agents" role="group" aria-label="Send directly to agent">
                    <button
                      v-for="ag in AGENTS"
                      :key="ag.id"
                      type="button"
                      class="wt-sel-agent-btn"
                      :class="{ 'is-active': activeAgentId === ag.id }"
                      :style="{ '--ag-color': ag.color }"
                      :title="`Send to ${ag.name}`"
                      @mousedown.prevent
                      @click="dispatchSelection(ag.id)"
                    >
                      <!-- Claude Starburst -->
                      <svg v-if="ag.id === 'claude'" width="13" height="13" viewBox="0 0 24 24" fill="none" aria-hidden="true">
                        <path
                          fill="currentColor"
                          d="M12.92 2.15a.92.92 0 0 0-1.84 0l-.42 6.84-4.27-5.38a.92.92 0 0 0-1.44 1.15l4.38 5.29-6.64-1.7a.92.92 0 0 0-.46 1.78l6.67 1.6-6.29 2.74a.92.92 0 1 0 .74 1.69l6.24-2.85-3.32 5.99a.92.92 0 0 0 1.61.9l3.21-6.05.42 6.84a.92.92 0 0 0 1.84 0l.42-6.84 3.21 6.05a.92.92 0 0 0 1.61-.9l-3.32-5.99 6.24 2.85a.92.92 0 1 0 .74-1.69l-6.29-2.74 6.67-1.6a.92.92 0 0 0-.46-1.78l-6.64 1.7 4.38-5.29a.92.92 0 1 0-1.44-1.15l-4.27 5.38-.42-6.84Z"
                        />
                      </svg>
                      <!-- Codex Blossom -->
                      <svg v-else-if="ag.id === 'codex'" width="13" height="13" viewBox="0 0 24 24" fill="currentColor" aria-hidden="true">
                        <path
                          d="M22.282 9.821a5.985 5.985 0 0 0-.516-4.91 6.046 6.046 0 0 0-6.51-2.9A6.065 6.065 0 0 0 4.981 4.18a5.985 5.985 0 0 0-3.998 2.9 6.046 6.046 0 0 0 .743 7.097 5.98 5.98 0 0 0 .51 4.911 6.051 6.051 0 0 0 6.515 2.9A5.985 5.985 0 0 0 13.26 24a6.056 6.056 0 0 0 5.772-4.206 5.99 5.99 0 0 0 3.997-2.9 6.056 6.056 0 0 0-.747-7.073ZM13.26 22.43a4.476 4.476 0 0 1-2.876-1.04l.141-.081 4.779-2.758a.795.795 0 0 0 .392-.681v-6.737l2.02 1.168a.071.071 0 0 1 .038.052v5.583a4.504 4.504 0 0 1-4.494 4.494ZM3.6 18.304a4.47 4.47 0 0 1-.535-3.014l.142.085 4.783 2.759a.771.771 0 0 0 .78 0l5.843-3.369v2.332a.08.08 0 0 1-.033.062L9.74 19.95a4.5 4.5 0 0 1-6.14-1.646ZM2.34 7.896a4.485 4.485 0 0 1 2.366-1.973V11.6a.766.766 0 0 0 .388.676l5.815 3.355-2.02 1.168a.076.076 0 0 1-.071 0l-4.83-2.786A4.504 4.504 0 0 1 2.34 7.896Zm16.597 3.855-5.833-3.387L15.119 7.2a.076.076 0 0 1 .071 0l4.83 2.791a4.494 4.494 0 0 1-.676 8.105v-5.678a.79.79 0 0 0-.407-.667Zm2.01-3.023-.141-.085-4.774-2.782a.776.776 0 0 0-.785 0L9.409 9.23V6.897a.066.066 0 0 1 .028-.061l4.83-2.787a4.5 4.5 0 0 1 6.68 4.66Zm-12.64 4.135-2.02-1.164a.08.08 0 0 1-.038-.057V6.075a4.5 4.5 0 0 1 7.375-3.453l-.142.08L8.704 5.46a.795.795 0 0 0-.393.681Zm1.097-2.365 2.602-1.5 2.607 1.5v2.999l-2.597 1.5-2.607-1.5Z"
                        />
                      </svg>
                      <!-- Antigravity Sparkle -->
                      <svg v-else width="13" height="13" viewBox="0 0 24 24" fill="currentColor" aria-hidden="true">
                        <path
                          d="M12 1.75c.72 5.56 4.69 9.53 10.25 10.25-5.56.72-9.53 4.69-10.25 10.25-.72-5.56-4.69-9.53-10.25-10.25C7.31 11.28 11.28 7.31 12 1.75Z"
                        />
                      </svg>
                    </button>
                  </div>
                </template>
              </div>
            </div>

            <!-- Inline Agent Dispatch Bubbles (Chewing -> Replied) -->
            <div v-if="activeDispatches.length > 0" class="wt-dispatch-stack" aria-live="polite">
              <article
                v-for="item in activeDispatches"
                :key="item.id"
                class="wt-dispatch-bubble"
                :class="`wt-dispatch-bubble--${item.status}`"
              >
                <div class="wt-db-head">
                  <div class="wt-db-agent">
                    <span class="wt-db-dot" :style="{ background: item.agent.color }" aria-hidden="true"></span>
                    <strong>{{ item.agent.name }}</strong>
                    <span class="wt-db-branch mono">{{ item.branch }}</span>
                  </div>
                  <div class="wt-db-status-wrap">
                    <span v-if="item.status === 'chewing'" class="wt-db-chewing mono">
                      <span class="wt-chew-bars" aria-hidden="true"><i></i><i></i><i></i></span>
                      Chewing…
                    </span>
                    <span v-else class="wt-db-done mono">Dispatched</span>
                    <button
                      type="button"
                      class="wt-db-resolve"
                      title="Resolve bubble"
                      aria-label="Resolve dispatch bubble"
                      @click="resolveDispatch(item.id)"
                    >
                      <svg viewBox="0 0 14 14" width="11" height="11" fill="none" aria-hidden="true">
                        <path d="M3 7.2l2.6 2.6L11 4.2" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round" />
                      </svg>
                    </button>
                  </div>
                </div>
                <div class="wt-db-excerpt">“{{ item.excerpt }}”</div>
                <div v-if="item.extraNote" class="wt-db-note mono">Note: {{ item.extraNote }}</div>
                <div v-if="item.status === 'chewing'" class="wt-db-activity">
                  Sending highlighted excerpt to {{ item.agent.short }} in sandbox…
                </div>
                <div v-else class="wt-db-reply">{{ item.reply }}</div>
              </article>
            </div>
          </div>

          <div class="wt-notepad-foot mono">
            <span>{{ activeProject.branch }}</span>
            <span>Click or highlight any text to send to an agent</span>
          </div>
        </div>
      </div>
    </div>
  </section>
</template>
