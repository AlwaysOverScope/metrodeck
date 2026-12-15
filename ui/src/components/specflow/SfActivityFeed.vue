<script setup lang="ts">
import { computed, ref } from 'vue';
import { useAppStore } from '@/stores/app';
import { useSpecFlowStore } from '@/stores/specflow';
import AeApprovalCard from '@/components/AeApprovalCard.vue';
import AeMarkdown from '@/components/AeMarkdown.vue';
import SfStatusIcon from './SfStatusIcon.vue';
import type { ApprovalItem, DecideApprovalRequest } from '@/types/protocol';

const props = defineProps<{
  specPath: string;
}>();

const emit = defineEmits<{
  (e: 'open-agent', agentId: string): void;
  (e: 'open-comment-fullscreen', commentId: string): void;
  (e: 'open-context'): void;
}>();

const app = useAppStore();
const sf = useSpecFlowStore();

const composerText = ref('');
const rerouteOpen = ref(false);
const showWorking = ref(false);
const showTests = ref(false);
const showUpdates = ref(false);
const showTranscript = ref(true);
const showTaskDiff = ref(false);
const showTaskHistory = ref(false);
const taskActionBusy = ref<string | null>(null);
const sendingPrompt = ref(false);

const activeProjectTask = computed(() => sf.activeProjectTask);
const queuedProjectTasks = computed(() => sf.queuedProjectTasks);
const recentCompletedTasks = computed(() =>
  sf.projectTasks
    .filter((t) => (t.status === 'completed' || t.status === 'cancelled') && t.spec_path === props.specPath)
    .slice(0, 6)
);

function taskStatusLabel(status: string): string {
  switch (status) {
    case 'running':
      return 'Running';
    case 'waiting_for_user':
      return 'Waiting on you';
    case 'stalled':
      return 'Stalled';
    case 'queued':
      return 'Queued';
    case 'completed':
      return 'Done';
    case 'cancelled':
      return 'Cancelled';
    default:
      return status;
  }
}

function formatTaskTime(iso?: string | null): string {
  if (!iso) return '';
  try {
    return new Date(iso).toLocaleTimeString([], { hour: '2-digit', minute: '2-digit' });
  } catch {
    return iso;
  }
}

async function runTaskAction(
  taskId: string,
  action: 'resume' | 'heartbeat' | 'complete' | 'cancel' | 'claim_delta'
) {
  if (taskActionBusy.value) return;
  taskActionBusy.value = `${taskId}:${action}`;
  try {
    await sf.performTaskAction(taskId, action);
  } finally {
    taskActionBusy.value = null;
  }
}

const meta = computed(() => sf.getSpecMeta(props.specPath));
const linkedAgents = computed(() => sf.getLinkedAgentsForSpec(props.specPath));
const lastRoute = computed(() => sf.lastRouteBySpec[props.specPath] ?? null);

const linkedAgentIdSet = computed(() => new Set(linkedAgents.value.map((a) => a.entity_id)));

const pendingControlApprovals = computed<ApprovalItem[]>(() =>
  app.pendingApprovals.filter(
    (a) =>
      (a.requester_entity_id && linkedAgentIdSet.value.has(a.requester_entity_id)) ||
      (a.target && a.target.includes(props.specPath))
  )
);

const pendingInteractivePrompts = computed(() =>
  linkedAgents.value
    .map((ag) => ({
      agent: ag,
      prompt: sf.transcriptsByAgent[ag.entity_id]?.interactive_prompt ?? null,
    }))
    .filter((item): item is { agent: typeof linkedAgents.value[number]; prompt: NonNullable<typeof item.prompt> } =>
      Boolean(item.prompt)
    )
);

const openCommentsNeedingUser = computed(() =>
  meta.value.comments.filter((c) => !c.resolved && c.needs_user)
);

const failingTests = computed(() =>
  meta.value.deterministic_tests.filter((t) => t.status === 'fail')
);

const workingAgents = computed(() =>
  linkedAgents.value.filter((a) => {
    const st = (a.status || '').toLowerCase();
    return st === 'working' || st === 'running' || st === 'starting';
  })
);

const checklistSummary = computed(() => {
  let total = 0;
  let done = 0;
  for (const g of sf.activeChecklistGroups) {
    for (const item of g.items) {
      total += 1;
      if (item.checked) done += 1;
    }
  }
  return { total, done };
});

const combinedTranscriptMessages = computed(() => {
  const rows: Array<{
    key: string;
    agentId: string;
    agentName: string;
    role: string;
    text: string;
    model?: string | null;
    created_at?: string | null;
  }> = [];

  for (const ag of linkedAgents.value) {
    const tr = sf.transcriptsByAgent[ag.entity_id];
    if (!tr?.messages?.length) continue;
    const recent = tr.messages.slice(-8);
    for (const msg of recent) {
      if (!msg.text?.trim()) continue;
      rows.push({
        key: `${ag.entity_id}-${msg.id}`,
        agentId: ag.entity_id,
        agentName: sf.agentDisplayName(ag),
        role: msg.role,
        text: msg.text,
        model: msg.model || ag.model,
        created_at: msg.created_at,
      });
    }
  }
  return rows.slice(-14);
});

async function handleApprovalDecide(payload: {
  approvalId: string;
  decision: DecideApprovalRequest;
}) {
  await app.decideApproval(payload.approvalId, payload.decision);
}

async function handleInteractiveChoice(
  agentId: string,
  decision: 'allow_once' | 'allow_always' | 'deny',
  optionIndex?: number
) {
  await app.respondAgentApproval(agentId, {
    decision,
    always_allow: decision === 'allow_always',
    option_index: optionIndex ?? null,
  });
  await sf.refreshAgentTranscript(agentId);
}

async function sendChecklistItem(text: string) {
  const ctxPath = sf.contextPathForSpec(props.specPath);
  await sf.dispatchPromptForSpec(
    props.specPath,
    `Work on this checklist item from "${props.specPath}":\n- [ ] ${text}\n\nImplement or verify with a deterministic test, toggle the checkbox in "${props.specPath}" via \`notes_check\` (keep the spec clean), and write implementation/exploration details and test results to "${ctxPath}" via \`specflow_context_write\`.`,
    { intent: 'build', label: text }
  );
}

async function sendComposer(overrideAgentId?: string | null) {
  const txt = composerText.value.trim();
  if (!txt || sendingPrompt.value) return;
  sendingPrompt.value = true;
  rerouteOpen.value = false;
  try {
    await sf.dispatchPromptForSpec(props.specPath, txt, {
      intent: 'build',
      overrideAgentId: overrideAgentId ?? null,
    });
    composerText.value = '';
  } finally {
    sendingPrompt.value = false;
  }
}

async function rerouteLastTo(agentId: string) {
  const prev = lastRoute.value;
  rerouteOpen.value = false;
  if (!prev) return;
  await sf.dispatchPromptForSpec(props.specPath, prev.promptPreview, {
    intent: 'build',
    overrideAgentId: agentId,
    label: prev.promptPreview,
  });
}

async function refreshLinkedTranscripts() {
  await Promise.all(linkedAgents.value.map((ag) => sf.refreshAgentTranscript(ag.entity_id)));
}
</script>

<template>
  <div class="sf-activity-root">
    <div class="sf-activity-scroll">
      <div class="sf-activity-inner">
        <!-- PRIORITY 1 (TOP & BRIGHTEST): NEEDS PERMISSIONS / INTERACTIVE PROMPTS / FAILING TESTS -->
        <section
          v-if="
            pendingControlApprovals.length > 0 ||
            pendingInteractivePrompts.length > 0 ||
            failingTests.length > 0 ||
            openCommentsNeedingUser.length > 0
          "
          class="sf-urgent-zone"
        >
          <div class="sf-urgent-head">
            <SfStatusIcon status="needs_input" :size="15" />
            <span>Needs Attention</span>
            <span class="sf-urgent-count">
              {{
                pendingControlApprovals.length +
                pendingInteractivePrompts.length +
                failingTests.length +
                openCommentsNeedingUser.length
              }}
            </span>
          </div>

          <!-- ACP / Tmux Interactive Tool Permission Prompts -->
          <div
            v-for="item in pendingInteractivePrompts"
            :key="`ip-${item.agent.entity_id}`"
            class="sf-perm-card"
          >
            <div class="sf-perm-card__head">
              <span class="sf-perm-badge">Permission Required</span>
              <button
                type="button"
                class="sf-link-agent"
                @click="emit('open-agent', item.agent.entity_id)"
              >
                {{ sf.agentDisplayName(item.agent) }}
              </button>
              <span v-if="item.prompt.tool_name" class="sf-mono-tag">
                {{ item.prompt.tool_name }}
              </span>
            </div>
            <p class="sf-perm-card__body">{{ item.prompt.prompt_text }}</p>
            <div class="sf-perm-card__actions">
              <button
                type="button"
                class="sf-btn sf-btn--bright"
                @click="handleInteractiveChoice(item.agent.entity_id, 'allow_once', 0)"
              >
                Allow Once
              </button>
              <button
                type="button"
                class="sf-btn sf-btn--ghost"
                @click="handleInteractiveChoice(item.agent.entity_id, 'allow_always', 1)"
              >
                Always Allow
              </button>
              <button
                type="button"
                class="sf-btn sf-btn--danger"
                @click="handleInteractiveChoice(item.agent.entity_id, 'deny', 2)"
              >
                Deny
              </button>
            </div>
          </div>

          <!-- Control-Plane Approval Cards -->
          <div
            v-for="ap in pendingControlApprovals"
            :key="ap.id"
            class="sf-approval-wrap"
          >
            <AeApprovalCard :item="ap" compact @decide="handleApprovalDecide" />
          </div>

          <!-- Failing Deterministic Tests -->
          <div
            v-for="ft in failingTests"
            :key="ft.id"
            class="sf-fail-card"
          >
            <div class="sf-fail-card__head">
              <span class="sf-fail-badge">Test Failed</span>
              <span class="sf-fail-name">{{ ft.name }}</span>
            </div>
            <div class="sf-fail-cmd">{{ ft.cmd }}</div>
            <div v-if="ft.last_output" class="sf-fail-out">{{ ft.last_output }}</div>
          </div>

          <!-- Open Comment Cards Waiting On User -->
          <div
            v-for="c in openCommentsNeedingUser"
            :key="c.id"
            class="sf-comment-alert"
          >
            <div class="sf-comment-alert__meta">
              <span class="sf-comment-alert__tag">Agent Question</span>
              <span class="sf-comment-alert__who">{{ c.agent_name }}</span>
              <span class="sf-comment-alert__anchor">on "{{ c.anchor_label }}"</span>
            </div>
            <p class="sf-comment-alert__text">
              {{ c.messages[c.messages.length - 1]?.text }}
            </p>
            <button
              type="button"
              class="sf-btn sf-btn--ghost sf-btn--sm"
              @click="emit('open-comment-fullscreen', c.id)"
            >
              Open Full Chat ⤢
            </button>
          </div>
        </section>

        <!-- PROJECT EXPLORATION QUEUE & DEDICATED COORDINATOR THREAD -->
        <section
          v-if="activeProjectTask || queuedProjectTasks.length > 0 || recentCompletedTasks.length > 0"
          class="sf-task-queue"
          data-testid="sf-exploration-queue"
        >
          <div class="sf-section-head">
            <span class="sf-section-title">Exploration Queue</span>
            <span class="sf-section-meta">
              Project-wide FIFO ·
              {{ activeProjectTask ? '1 active' : 'idle' }}
              <template v-if="queuedProjectTasks.length > 0">
                · {{ queuedProjectTasks.length }} queued
              </template>
            </span>
          </div>

          <!-- Active Project Task Card -->
          <div
            v-if="activeProjectTask"
            class="sf-task-card"
            :class="`sf-task-card--${activeProjectTask.status}`"
            :data-task-id="activeProjectTask.id"
            :data-task-status="activeProjectTask.status"
          >
            <div class="sf-task-card__head">
              <span class="sf-task-pill" :class="`sf-task-pill--${activeProjectTask.status}`">
                {{ taskStatusLabel(activeProjectTask.status) }}
              </span>
              <span class="sf-task-spec mono">{{ activeProjectTask.spec_path }}</span>
              <span class="sf-task-ver mono">
                v{{ activeProjectTask.from_version }} → v{{ activeProjectTask.claimed_version }}
              </span>
              <span class="sf-task-hb mono" title="Idle wrap-up heartbeats used before stalemate cutoff">
                HB {{ activeProjectTask.heartbeat_count }}/{{ activeProjectTask.max_heartbeats }}
              </span>
            </div>

            <!-- Coordinator / Document Owner & Assigned Workers Strip -->
            <div class="sf-task-meta-row">
              <span class="sf-task-coord">
                {{
                  activeProjectTask.coordinator_agent_id &&
                  sf.getSpecOwnerId(activeProjectTask.spec_path) === activeProjectTask.coordinator_agent_id
                    ? 'Owner:'
                    : 'Coordinator:'
                }}
                <button
                  v-if="activeProjectTask.coordinator_agent_id"
                  type="button"
                  class="sf-link-agent"
                  @click="emit('open-agent', activeProjectTask.coordinator_agent_id)"
                >
                  {{ activeProjectTask.coordinator_agent_name || 'SpecFlow Coordinator' }}
                </button>
                <span v-else class="sf-muted-sm">SpecFlow Coordinator</span>
              </span>
              <span class="sf-meta-dot">·</span>
              <span class="sf-muted-sm">
                {{ activeProjectTask.diff_items.filter((d) => d.goal_check_box).length }} checkbox goal(s)
              </span>
              <template v-if="activeProjectTask.assignments.length > 0">
                <span class="sf-meta-dot">·</span>
                <span class="sf-muted-sm">
                  {{ activeProjectTask.assignments.length }} delegation(s)
                </span>
              </template>
            </div>

            <!-- Unclaimed Mid-Run User Edits Banner -->
            <div
              v-if="activeProjectTask.unclaimed_user_delta"
              class="sf-task-delta-bar"
              data-testid="sf-unclaimed-delta"
            >
              <span class="sf-task-delta-bar__text">
                +{{ activeProjectTask.unclaimed_user_delta.unclaimed_changes_count }} unclaimed user
                edit{{ activeProjectTask.unclaimed_user_delta.unclaimed_changes_count === 1 ? '' : 's' }}
                (latest v{{ activeProjectTask.unclaimed_user_delta.latest_version }})
              </span>
              <button
                type="button"
                class="sf-btn sf-btn--ghost sf-btn--sm"
                :disabled="Boolean(taskActionBusy)"
                @click="runTaskAction(activeProjectTask.id, 'claim_delta')"
              >
                Claim Into Task
              </button>
            </div>

            <!-- Stalemate / Token-Leak Protection Banner -->
            <div
              v-if="activeProjectTask.status === 'stalled'"
              class="sf-task-stall-bar"
              data-testid="sf-task-stalled"
            >
              <strong>Stalemate protection triggered:</strong>
              <span>{{ activeProjectTask.stalled_reason || 'No progress detected across idle heartbeats.' }}</span>
            </div>

            <!-- Delegated Worker Chips -->
            <div v-if="activeProjectTask.assignments.length > 0" class="sf-task-workers">
              <button
                v-for="asgn in activeProjectTask.assignments"
                :key="asgn.id"
                type="button"
                class="sf-task-worker-chip"
                :title="asgn.summary"
                @click="emit('open-agent', asgn.agent_id)"
              >
                <span class="sf-task-worker-chip__name">{{ asgn.agent_name }}</span>
                <span class="sf-task-worker-chip__sum">{{ asgn.summary }}</span>
              </button>
            </div>

            <!-- Operator Controls -->
            <div class="sf-task-actions">
              <button
                v-if="activeProjectTask.status === 'stalled' || activeProjectTask.status === 'waiting_for_user'"
                type="button"
                class="sf-btn sf-btn--bright sf-btn--sm"
                :disabled="Boolean(taskActionBusy)"
                @click="runTaskAction(activeProjectTask.id, 'resume')"
              >
                Resume
              </button>
              <button
                v-if="activeProjectTask.status === 'running'"
                type="button"
                class="sf-btn sf-btn--ghost sf-btn--sm"
                :disabled="Boolean(taskActionBusy)"
                title="Send an immediate wrap-up heartbeat to the SpecFlow Coordinator"
                @click="runTaskAction(activeProjectTask.id, 'heartbeat')"
              >
                Heartbeat
              </button>
              <button
                type="button"
                class="sf-btn sf-btn--ghost sf-btn--sm"
                :disabled="Boolean(taskActionBusy)"
                title="Call ending action (done exploring), advance baseline, and start next queued task"
                @click="runTaskAction(activeProjectTask.id, 'complete')"
              >
                Done Exploring
              </button>
              <button
                type="button"
                class="sf-btn sf-btn--danger sf-btn--sm"
                :disabled="Boolean(taskActionBusy)"
                @click="runTaskAction(activeProjectTask.id, 'cancel')"
              >
                Cancel
              </button>
              <button
                type="button"
                class="sf-quiet-link"
                @click="showTaskDiff = !showTaskDiff"
              >
                {{ showTaskDiff ? 'Hide Diff' : 'Claimed Diff' }}
              </button>
            </div>

            <pre v-if="showTaskDiff" class="sf-task-diff-pre">{{ activeProjectTask.diff_summary }}</pre>

            <!-- Compact Thread Timeline -->
            <div v-if="activeProjectTask.events.length > 0" class="sf-task-events">
              <div
                v-for="ev in activeProjectTask.events.slice(-6)"
                :key="ev.id"
                class="sf-task-event"
              >
                <span class="sf-task-event__kind mono">{{ ev.kind }}</span>
                <span class="sf-task-event__actor">{{ ev.actor }}</span>
                <span class="sf-task-event__sum">{{ ev.summary }}</span>
                <span class="sf-task-event__time mono">{{ formatTaskTime(ev.at) }}</span>
              </div>
            </div>
          </div>

          <!-- Queued FIFO Tasks -->
          <div v-if="queuedProjectTasks.length > 0" class="sf-task-queued-list">
            <div
              v-for="(qt, qIdx) in queuedProjectTasks"
              :key="qt.id"
              class="sf-task-queued-row"
              :data-queued-task-id="qt.id"
            >
              <span class="sf-task-pill sf-task-pill--queued">#{{ qIdx + 1 }} Queued</span>
              <span class="sf-task-spec mono">{{ qt.spec_path }}</span>
              <span class="sf-muted-sm">
                v{{ qt.from_version }} → v{{ qt.claimed_version }} · {{ qt.diff_items.length }} item(s)
              </span>
              <button
                type="button"
                class="sf-quiet-link sf-task-queued-cancel"
                :disabled="Boolean(taskActionBusy)"
                @click="runTaskAction(qt.id, 'cancel')"
              >
                Remove
              </button>
            </div>
          </div>

          <!-- Collapsible Completed History for this spec -->
          <div v-if="recentCompletedTasks.length > 0" class="sf-task-history-wrap">
            <button
              type="button"
              class="sf-quiet-link"
              @click="showTaskHistory = !showTaskHistory"
            >
              {{ showTaskHistory ? 'Hide' : 'Show' }} {{ recentCompletedTasks.length }} completed exploration(s)
            </button>
            <div v-if="showTaskHistory" class="sf-task-history-list">
              <div
                v-for="ct in recentCompletedTasks"
                :key="ct.id"
                class="sf-task-history-row"
              >
                <span class="sf-task-pill" :class="`sf-task-pill--${ct.status}`">
                  {{ ct.outcome || ct.status }}
                </span>
                <span class="sf-task-history-sum">
                  {{ ct.completion_summary || ct.diff_summary }}
                </span>
                <span class="sf-task-event__time mono">{{ formatTaskTime(ct.completed_at || ct.updated_at) }}</span>
              </div>
            </div>
          </div>
        </section>

        <!-- WORKING AGENTS: SIMPLISTIC TEXT DROPDOWN (NO HEAVY PANEL) -->
        <section class="sf-quiet-row">
          <button
            type="button"
            class="sf-text-toggle"
            @click="showWorking = !showWorking"
          >
            <svg
              class="sf-chev"
              :class="{ 'is-open': showWorking }"
              width="12"
              height="12"
              viewBox="0 0 16 16"
              fill="none"
            >
              <path
                d="M6 3.5L10.5 8L6 12.5"
                stroke="currentColor"
                stroke-width="1.6"
                stroke-linecap="round"
                stroke-linejoin="round"
              />
            </svg>
            <SfStatusIcon
              :status="workingAgents.length ? 'chewing' : linkedAgents.length ? 'ready_review' : 'draft'"
              :size="13"
            />
            <span v-if="workingAgents.length">
              {{ workingAgents.length }} agent{{ workingAgents.length === 1 ? '' : 's' }} working on this spec…
            </span>
            <span v-else-if="linkedAgents.length">
              {{ linkedAgents.length }} linked team agent{{ linkedAgents.length === 1 ? '' : 's' }} (idle)
            </span>
            <span v-else>
              No agents linked yet — Explore or send a message below to auto-route
            </span>
          </button>

          <div v-if="showWorking && linkedAgents.length" class="sf-text-dropdown">
            <div
              v-for="ag in linkedAgents"
              :key="ag.entity_id"
              class="sf-working-line"
            >
              <SfStatusIcon :status="sf.getAgentStatus(ag)" :size="12" />
              <button
                type="button"
                class="sf-link-agent"
                @click="emit('open-agent', ag.entity_id)"
              >
                {{ sf.agentDisplayName(ag) }}
              </button>
              <span class="sf-meta-dot">·</span>
              <span class="sf-muted-sm">{{ ag.model || ag.runtime }}</span>
              <span class="sf-meta-dot">·</span>
              <span class="sf-muted-sm">{{ sf.getMachineLabelForAgent(ag).label }}</span>
              <span class="sf-working-line__st">{{ ag.status }}</span>
            </div>
          </div>
        </section>

        <!-- SINGLE-SOURCE-OF-TRUTH CHECKLIST (FLAT HAIRLINE LIST SYNCED WITH .md) -->
        <section v-if="sf.activeChecklistGroups.length > 0" class="sf-section">
          <div class="sf-section-head">
            <span class="sf-section-title">Checklist</span>
            <span class="sf-section-meta">
              {{ checklistSummary.done }} / {{ checklistSummary.total }} done · synced with Note
            </span>
          </div>

          <div
            v-for="group in sf.activeChecklistGroups"
            :key="group.heading"
            class="sf-check-group"
          >
            <div v-if="sf.activeChecklistGroups.length > 1" class="sf-check-group__h">
              {{ group.heading }}
            </div>
            <div
              v-for="item in group.items"
              :key="item.lineIndex"
              class="sf-check-row"
              :class="{ 'is-checked': item.checked }"
            >
              <button
                type="button"
                class="sf-check-box"
                :class="{ 'is-checked': item.checked }"
                :aria-checked="item.checked"
                role="checkbox"
                @click="sf.toggleCheckboxLine(item.lineIndex)"
              >
                <svg v-if="item.checked" width="10" height="10" viewBox="0 0 12 12" fill="none">
                  <path
                    d="M2.2 6.3L4.9 9L9.8 3.2"
                    stroke="currentColor"
                    stroke-width="1.8"
                    stroke-linecap="round"
                    stroke-linejoin="round"
                  />
                </svg>
              </button>
              <span class="sf-check-text">{{ item.text }}</span>
              <button
                type="button"
                class="sf-send-item-btn"
                title="Route this checklist item to the best team agent"
                @click="sendChecklistItem(item.text)"
              >
                Send
                <svg width="10" height="10" viewBox="0 0 12 12" fill="none">
                  <path d="M3 2.5L9.5 6L3 9.5V2.5Z" fill="currentColor" />
                </svg>
              </button>
            </div>
          </div>
        </section>

        <!-- DETERMINISTIC TESTS DROPDOWN -->
        <section v-if="meta.deterministic_tests.length > 0" class="sf-quiet-row">
          <button
            type="button"
            class="sf-text-toggle"
            @click="showTests = !showTests"
          >
            <svg
              class="sf-chev"
              :class="{ 'is-open': showTests }"
              width="12"
              height="12"
              viewBox="0 0 16 16"
              fill="none"
            >
              <path
                d="M6 3.5L10.5 8L6 12.5"
                stroke="currentColor"
                stroke-width="1.6"
                stroke-linecap="round"
                stroke-linejoin="round"
              />
            </svg>
            <span>
              Deterministic verification tests ({{
                meta.deterministic_tests.filter((t) => t.status === 'pass').length
              }}/{{ meta.deterministic_tests.length }} passing)
            </span>
          </button>

          <div v-if="showTests" class="sf-text-dropdown">
            <div
              v-for="t in meta.deterministic_tests"
              :key="t.id"
              class="sf-test-row"
            >
              <span class="sf-test-pill" :class="`sf-test-pill--${t.status}`">
                {{ t.status }}
              </span>
              <div class="sf-test-body">
                <div class="sf-test-name">{{ t.name }}</div>
                <div class="sf-test-cmd">{{ t.cmd }}</div>
                <div v-if="t.claim" class="sf-muted-sm">Verifies: {{ t.claim }}</div>
              </div>
            </div>
          </div>
        </section>

        <!-- AUTO-SYNCED UPDATES (DOC EDITS & CENTRAL ACP MEMORY — SILENT WITH UNDO) -->
        <section v-if="meta.auto_updates.length > 0" class="sf-quiet-row">
          <button
            type="button"
            class="sf-text-toggle"
            @click="showUpdates = !showUpdates"
          >
            <svg
              class="sf-chev"
              :class="{ 'is-open': showUpdates }"
              width="12"
              height="12"
              viewBox="0 0 16 16"
              fill="none"
            >
              <path
                d="M6 3.5L10.5 8L6 12.5"
                stroke="currentColor"
                stroke-width="1.6"
                stroke-linecap="round"
                stroke-linejoin="round"
              />
            </svg>
            <span>
              Auto-synced doc &amp; Central ACP Memory updates ({{ meta.auto_updates.length }})
            </span>
          </button>

          <div v-if="showUpdates" class="sf-text-dropdown">
            <div
              v-for="u in meta.auto_updates"
              :key="u.id"
              class="sf-update-row"
            >
              <span
                class="sf-update-kind"
                :class="
                  u.kind === 'memory'
                    ? 'sf-update-kind--mem'
                    : u.kind === 'context'
                      ? 'sf-update-kind--ctx'
                      : 'sf-update-kind--doc'
                "
              >
                {{
                  u.kind === 'memory'
                    ? 'ACP Memory'
                    : u.kind === 'context'
                      ? '.context'
                      : 'Doc Edit'
                }}
              </span>
              <div class="sf-update-body">
                <div class="sf-update-summary">{{ u.summary }}</div>
                <div class="sf-muted-sm">{{ u.detail }} · {{ u.at }}</div>
              </div>
              <button
                v-if="u.kind === 'context'"
                type="button"
                class="sf-undo-btn"
                @click="emit('open-context')"
              >
                View
              </button>
              <button
                type="button"
                class="sf-undo-btn"
                @click="sf.undoAutoUpdate(props.specPath, u.id)"
              >
                Undo
              </button>
            </div>
          </div>
        </section>

        <!-- LIVE AGENT TRANSCRIPT STREAM -->
        <section class="sf-section sf-section--transcript">
          <div class="sf-section-head">
            <button
              type="button"
              class="sf-text-toggle sf-text-toggle--inline"
              @click="showTranscript = !showTranscript"
            >
              <svg
                class="sf-chev"
                :class="{ 'is-open': showTranscript }"
                width="12"
                height="12"
                viewBox="0 0 16 16"
                fill="none"
              >
                <path
                  d="M6 3.5L10.5 8L6 12.5"
                  stroke="currentColor"
                  stroke-width="1.6"
                  stroke-linecap="round"
                  stroke-linejoin="round"
                />
              </svg>
              <span class="sf-section-title">Live Stream</span>
            </button>
            <button
              v-if="linkedAgents.length"
              type="button"
              class="sf-quiet-link"
              @click="refreshLinkedTranscripts"
            >
              Refresh
            </button>
          </div>

          <div v-if="showTranscript" class="sf-stream-list">
            <div
              v-if="combinedTranscriptMessages.length === 0"
              class="sf-empty-stream"
            >
              <p v-if="meta.last_explore_summary">
                Last Explore: {{ meta.last_explore_summary }}
                <span v-if="meta.last_explored_at">({{ meta.last_explored_at }})</span>
              </p>
              <p v-else>
                Run <strong>Explore</strong> or send an instruction below — the Smart Auto-Router will match the best warm agent or spin up a fresh worker.
              </p>
            </div>

            <article
              v-for="msg in combinedTranscriptMessages"
              :key="msg.key"
              class="sf-stream-msg"
              :class="`sf-stream-msg--${msg.role}`"
            >
              <div class="sf-stream-msg__head">
                <button
                  v-if="msg.role !== 'user'"
                  type="button"
                  class="sf-link-agent"
                  @click="emit('open-agent', msg.agentId)"
                >
                  {{ msg.agentName }}
                </button>
                <span v-else class="sf-stream-user">You</span>
                <span v-if="msg.model && msg.role !== 'user'" class="sf-muted-sm">
                  {{ msg.model }}
                </span>
              </div>
              <div class="sf-stream-msg__body">
                <AeMarkdown :text="msg.text" />
              </div>
            </article>
          </div>
        </section>
      </div>
    </div>

    <!-- QUIET BOTTOM COMPOSER + ROUTE RECEIPT -->
    <footer class="sf-composer-bar">
      <div class="sf-composer-inner">
        <div v-if="lastRoute" class="sf-route-receipt">
          <span class="sf-route-receipt__dot" />
          <span class="sf-route-receipt__text">
            Routed → <strong>{{ lastRoute.agentName }}</strong>
            ({{ lastRoute.machineLabel }}) · {{ lastRoute.reason }}
          </span>
          <div class="sf-reroute-wrap">
            <button
              type="button"
              class="sf-quiet-link"
              @click="rerouteOpen = !rerouteOpen"
            >
              Reroute
            </button>
            <div v-if="rerouteOpen" class="sf-reroute-pop">
              <div class="sf-reroute-pop__title">Send to another agent</div>
              <button
                v-for="ag in sf.projectAgents"
                :key="ag.entity_id"
                type="button"
                class="sf-reroute-opt"
                @click="rerouteLastTo(ag.entity_id)"
              >
                <SfStatusIcon :status="sf.getAgentStatus(ag)" :size="12" />
                <span>{{ sf.agentDisplayName(ag) }}</span>
                <span class="sf-muted-sm">{{ sf.getMachineLabelForAgent(ag).label }}</span>
              </button>
            </div>
          </div>
        </div>

        <form class="sf-composer-form" @submit.prevent="sendComposer()">
          <input
            v-model="composerText"
            type="text"
            class="sf-composer-input"
            placeholder="Message the team about this spec… (use @agent-name to override router)"
            :disabled="sendingPrompt"
          />
          <button
            type="submit"
            class="sf-btn sf-btn--primary"
            :disabled="!composerText.trim() || sendingPrompt"
          >
            {{ sendingPrompt ? 'Routing…' : 'Send' }}
          </button>
        </form>
      </div>
    </footer>
  </div>
</template>

<style scoped>
.sf-activity-root {
  display: flex;
  flex-direction: column;
  height: 100%;
  min-height: 0;
  background: var(--ae-bg-base, #0b0d12);
}

.sf-activity-scroll {
  flex: 1 1 auto;
  overflow-y: auto;
  padding: 24px 28px 36px;
}

.sf-activity-inner {
  max-width: 780px;
  margin: 0 auto;
  display: flex;
  flex-direction: column;
  gap: 20px;
}

/* Priority 1: Bright, unmistakable Needs Attention zone */
.sf-urgent-zone {
  display: flex;
  flex-direction: column;
  gap: 10px;
  padding-bottom: 16px;
  border-bottom: 1px solid color-mix(in srgb, var(--ae-amber-fg, #f59e0b) 35%, transparent);
}

.sf-urgent-head {
  display: flex;
  align-items: center;
  gap: 8px;
  font-size: 12px;
  font-weight: 700;
  letter-spacing: 0.04em;
  text-transform: uppercase;
  color: var(--ae-amber-fg, #fbbf24);
}

.sf-urgent-count {
  font-size: 11px;
  padding: 1px 7px;
  border-radius: 999px;
  background: color-mix(in srgb, var(--ae-amber-fg, #f59e0b) 22%, transparent);
  color: var(--ae-amber-fg, #fbbf24);
}

.sf-perm-card {
  padding: 14px 16px;
  border-radius: 10px;
  background: color-mix(in srgb, var(--ae-amber-fg, #f59e0b) 12%, var(--ae-bg-elevated, #12151e));
  border: 1px solid color-mix(in srgb, var(--ae-amber-fg, #f59e0b) 55%, transparent);
  box-shadow: 0 0 0 1px color-mix(in srgb, var(--ae-amber-fg, #f59e0b) 15%, transparent);
  display: flex;
  flex-direction: column;
  gap: 10px;
}

.sf-perm-card__head {
  display: flex;
  align-items: center;
  gap: 8px;
  flex-wrap: wrap;
}

.sf-perm-badge {
  font-size: 11px;
  font-weight: 700;
  padding: 2px 8px;
  border-radius: 999px;
  background: var(--ae-amber-fg, #f59e0b);
  color: #0b0d12;
}

.sf-perm-card__body {
  margin: 0;
  font-size: 13.5px;
  line-height: 1.5;
  color: var(--ae-text-primary, #f3f4fa);
  white-space: pre-wrap;
}

.sf-perm-card__actions {
  display: flex;
  align-items: center;
  gap: 8px;
  flex-wrap: wrap;
}

.sf-fail-card {
  padding: 12px 14px;
  border-radius: 10px;
  background: color-mix(in srgb, var(--ae-danger-fg, #f87171) 11%, var(--ae-bg-elevated, #12151e));
  border: 1px solid color-mix(in srgb, var(--ae-danger-fg, #f87171) 48%, transparent);
  display: flex;
  flex-direction: column;
  gap: 6px;
}

.sf-fail-card__head {
  display: flex;
  align-items: center;
  gap: 8px;
}

.sf-fail-badge {
  font-size: 10.5px;
  font-weight: 700;
  text-transform: uppercase;
  padding: 2px 7px;
  border-radius: 999px;
  background: var(--ae-danger-fg, #f87171);
  color: #0b0d12;
}

.sf-fail-name {
  font-size: 13px;
  font-weight: 600;
  color: var(--ae-text-primary, #f3f4fa);
}

.sf-fail-cmd {
  font-family: var(--ae-font-mono, monospace);
  font-size: 12px;
  color: var(--ae-text-secondary, #b5bccb);
}

.sf-fail-out {
  font-family: var(--ae-font-mono, monospace);
  font-size: 11.5px;
  color: var(--ae-danger-fg, #fca5a5);
  white-space: pre-wrap;
}

.sf-comment-alert {
  padding: 12px 14px;
  border-radius: 10px;
  background: color-mix(in srgb, var(--ae-accent-primary, #8b7dff) 10%, var(--ae-bg-elevated, #12151e));
  border: 1px solid color-mix(in srgb, var(--ae-accent-primary, #8b7dff) 42%, transparent);
  display: flex;
  flex-direction: column;
  align-items: flex-start;
  gap: 6px;
}

.sf-comment-alert__meta {
  display: flex;
  align-items: center;
  gap: 8px;
  flex-wrap: wrap;
  font-size: 12px;
}

.sf-comment-alert__tag {
  font-size: 10.5px;
  font-weight: 700;
  padding: 1px 7px;
  border-radius: 999px;
  background: color-mix(in srgb, var(--ae-accent-primary, #8b7dff) 25%, transparent);
  color: var(--ae-accent-primary, #a59bff);
}

.sf-comment-alert__who {
  font-weight: 600;
  color: var(--ae-text-primary, #f3f4fa);
}

.sf-comment-alert__anchor {
  color: var(--ae-text-muted, #8a92a6);
}

.sf-comment-alert__text {
  margin: 0;
  font-size: 13px;
  line-height: 1.45;
  color: var(--ae-text-primary, #f3f4fa);
}

/* Minimal borderless text dropdowns */
.sf-quiet-row {
  display: flex;
  flex-direction: column;
  gap: 8px;
}

.sf-text-toggle {
  display: inline-flex;
  align-items: center;
  gap: 7px;
  padding: 4px 0;
  border: none;
  background: transparent;
  color: var(--ae-text-secondary, #b5bccb);
  font-size: 12.5px;
  cursor: pointer;
  text-align: left;
  width: fit-content;
}

.sf-text-toggle:hover {
  color: var(--ae-text-primary, #f3f4fa);
}

.sf-text-toggle--inline {
  padding: 0;
}

.sf-chev {
  transition: transform 0.14s ease;
  opacity: 0.7;
}

.sf-chev.is-open {
  transform: rotate(90deg);
}

.sf-text-dropdown {
  padding-left: 20px;
  display: flex;
  flex-direction: column;
  gap: 8px;
  border-left: 1px solid var(--ae-border-subtle, rgba(255, 255, 255, 0.08));
}

.sf-working-line {
  display: flex;
  align-items: center;
  gap: 7px;
  font-size: 12.5px;
  color: var(--ae-text-secondary, #b5bccb);
}

.sf-working-line__st {
  margin-left: auto;
  font-size: 11px;
  text-transform: uppercase;
  letter-spacing: 0.04em;
  color: var(--ae-text-muted, #8a92a6);
}

.sf-link-agent {
  border: none;
  background: transparent;
  padding: 0;
  font-size: inherit;
  font-weight: 600;
  color: var(--ae-text-primary, #f3f4fa);
  cursor: pointer;
}

.sf-link-agent:hover {
  color: var(--ae-accent-primary, #8b7dff);
  text-decoration: underline;
}

.sf-meta-dot {
  opacity: 0.4;
}

.sf-muted-sm {
  font-size: 12px;
  color: var(--ae-text-muted, #8a92a6);
}

.sf-mono-tag {
  font-family: var(--ae-font-mono, monospace);
  font-size: 11px;
  padding: 1px 6px;
  border-radius: 4px;
  background: rgba(255, 255, 255, 0.06);
  color: var(--ae-text-secondary, #b5bccb);
}

/* Flat hairline sections */
.sf-section {
  display: flex;
  flex-direction: column;
  gap: 8px;
  padding-top: 12px;
  border-top: 1px solid var(--ae-border-subtle, rgba(255, 255, 255, 0.07));
}

.sf-section-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
}

.sf-section-title {
  font-size: 11.5px;
  font-weight: 700;
  letter-spacing: 0.05em;
  text-transform: uppercase;
  color: var(--ae-text-muted, #8a92a6);
}

.sf-section-meta {
  font-size: 11.5px;
  color: var(--ae-text-muted, #8a92a6);
}

.sf-check-group {
  display: flex;
  flex-direction: column;
}

.sf-check-group__h {
  font-size: 12px;
  font-weight: 600;
  color: var(--ae-text-secondary, #b5bccb);
  margin: 8px 0 4px;
}

.sf-check-row {
  display: flex;
  align-items: center;
  gap: 10px;
  padding: 7px 4px;
  border-bottom: 1px solid var(--ae-border-subtle, rgba(255, 255, 255, 0.05));
}

.sf-check-row:last-child {
  border-bottom: none;
}

.sf-check-box {
  width: 16px;
  height: 16px;
  border-radius: 4px;
  border: 1.5px solid var(--ae-border-default, rgba(255, 255, 255, 0.28));
  background: transparent;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  color: #0b0d12;
  cursor: pointer;
  flex-shrink: 0;
  padding: 0;
}

.sf-check-box.is-checked {
  background: var(--ae-emerald-fg, #34d399);
  border-color: var(--ae-emerald-fg, #34d399);
}

.sf-check-text {
  flex: 1 1 auto;
  font-size: 13.5px;
  line-height: 1.4;
  color: var(--ae-text-primary, #f3f4fa);
}

.sf-check-row.is-checked .sf-check-text {
  color: var(--ae-text-muted, #8a92a6);
  text-decoration: line-through;
}

.sf-send-item-btn {
  opacity: 0;
  display: inline-flex;
  align-items: center;
  gap: 4px;
  padding: 3px 8px;
  border-radius: 6px;
  border: 1px solid var(--ae-border-default, rgba(255, 255, 255, 0.14));
  background: var(--ae-bg-surface, #131620);
  color: var(--ae-text-secondary, #b5bccb);
  font-size: 11.5px;
  cursor: pointer;
  transition: opacity 0.12s ease;
}

.sf-check-row:hover .sf-send-item-btn,
.sf-send-item-btn:focus-visible {
  opacity: 1;
}

.sf-send-item-btn:hover {
  color: var(--ae-text-primary, #f3f4fa);
  border-color: var(--ae-accent-primary, #8b7dff);
}

/* Deterministic tests & Auto updates */
.sf-test-row,
.sf-update-row {
  display: flex;
  align-items: flex-start;
  gap: 10px;
  padding: 4px 0;
}

.sf-test-pill,
.sf-update-kind {
  font-size: 10.5px;
  font-weight: 600;
  text-transform: uppercase;
  padding: 2px 6px;
  border-radius: 4px;
  flex-shrink: 0;
}

.sf-test-pill--pass {
  background: color-mix(in srgb, var(--ae-emerald-fg, #34d399) 18%, transparent);
  color: var(--ae-emerald-fg, #34d399);
}

.sf-test-pill--fail {
  background: color-mix(in srgb, var(--ae-danger-fg, #f87171) 20%, transparent);
  color: var(--ae-danger-fg, #f87171);
}

.sf-test-pill--running,
.sf-test-pill--pending {
  background: color-mix(in srgb, var(--ae-accent-primary, #8b7dff) 18%, transparent);
  color: var(--ae-accent-primary, #a59bff);
}

.sf-update-kind--doc {
  background: rgba(255, 255, 255, 0.08);
  color: var(--ae-text-secondary, #b5bccb);
}

.sf-update-kind--mem {
  background: color-mix(in srgb, var(--ae-accent-primary, #8b7dff) 18%, transparent);
  color: var(--ae-accent-primary, #a59bff);
}

.sf-update-kind--ctx {
  background: color-mix(in srgb, var(--ae-accent-cyan, #38bdf8) 16%, transparent);
  color: var(--ae-accent-cyan, #7dd3fc);
}

.sf-test-body,
.sf-update-body {
  flex: 1 1 auto;
  min-width: 0;
}

.sf-test-name,
.sf-update-summary {
  font-size: 13px;
  color: var(--ae-text-primary, #f3f4fa);
}

.sf-test-cmd {
  font-family: var(--ae-font-mono, monospace);
  font-size: 11.5px;
  color: var(--ae-text-muted, #8a92a6);
}

.sf-undo-btn {
  border: none;
  background: transparent;
  color: var(--ae-text-muted, #8a92a6);
  font-size: 11.5px;
  cursor: pointer;
  padding: 2px 6px;
  border-radius: 4px;
}

.sf-undo-btn:hover {
  color: var(--ae-text-primary, #f3f4fa);
  background: rgba(255, 255, 255, 0.06);
}

/* Stream */
.sf-stream-list {
  display: flex;
  flex-direction: column;
  gap: 14px;
  padding-top: 6px;
}

.sf-empty-stream {
  font-size: 13px;
  color: var(--ae-text-muted, #8a92a6);
  line-height: 1.5;
}

.sf-stream-msg {
  display: flex;
  flex-direction: column;
  gap: 4px;
  padding-bottom: 12px;
  border-bottom: 1px solid var(--ae-border-subtle, rgba(255, 255, 255, 0.05));
}

.sf-stream-msg:last-child {
  border-bottom: none;
}

.sf-stream-msg__head {
  display: flex;
  align-items: center;
  gap: 8px;
  font-size: 12px;
}

.sf-stream-user {
  font-weight: 600;
  color: var(--ae-accent-primary, #a59bff);
}

.sf-stream-msg__body {
  font-size: 13.5px;
  line-height: 1.55;
  color: var(--ae-text-primary, #f3f4fa);
}

/* Bottom composer */
.sf-composer-bar {
  flex-shrink: 0;
  border-top: 1px solid var(--ae-border-subtle, rgba(255, 255, 255, 0.08));
  background: var(--ae-bg-elevated, #10121a);
  padding: 10px 24px 14px;
}

.sf-composer-inner {
  max-width: 780px;
  margin: 0 auto;
  display: flex;
  flex-direction: column;
  gap: 8px;
}

.sf-route-receipt {
  display: flex;
  align-items: center;
  gap: 8px;
  font-size: 11.5px;
  color: var(--ae-text-muted, #8a92a6);
}

.sf-route-receipt__dot {
  width: 6px;
  height: 6px;
  border-radius: 50%;
  background: var(--ae-emerald-fg, #34d399);
  flex-shrink: 0;
}

.sf-route-receipt__text {
  flex: 1 1 auto;
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
}

.sf-reroute-wrap {
  position: relative;
}

.sf-reroute-pop {
  position: absolute;
  right: 0;
  bottom: 24px;
  min-width: 220px;
  padding: 6px;
  border-radius: 10px;
  background: var(--ae-bg-surface, #161925);
  border: 1px solid var(--ae-border-default, rgba(255, 255, 255, 0.14));
  box-shadow: 0 10px 30px rgba(0, 0, 0, 0.45);
  z-index: 30;
  display: flex;
  flex-direction: column;
  gap: 2px;
}

.sf-reroute-pop__title {
  font-size: 11px;
  font-weight: 600;
  color: var(--ae-text-muted, #8a92a6);
  padding: 4px 8px;
}

.sf-reroute-opt {
  display: flex;
  align-items: center;
  gap: 8px;
  padding: 6px 8px;
  border: none;
  border-radius: 6px;
  background: transparent;
  color: var(--ae-text-primary, #f3f4fa);
  font-size: 12.5px;
  cursor: pointer;
  text-align: left;
}

.sf-reroute-opt:hover {
  background: rgba(255, 255, 255, 0.06);
}

.sf-reroute-opt .sf-muted-sm {
  margin-left: auto;
}

.sf-composer-form {
  display: flex;
  align-items: center;
  gap: 8px;
}

.sf-composer-input {
  flex: 1 1 auto;
  height: 36px;
  padding: 0 12px;
  border-radius: 8px;
  border: 1px solid var(--ae-border-default, rgba(255, 255, 255, 0.12));
  background: var(--ae-bg-base, #0b0d12);
  color: var(--ae-text-primary, #f3f4fa);
  font-size: 13px;
  outline: none;
}

.sf-composer-input:focus {
  border-color: var(--ae-accent-primary, #8b7dff);
}

.sf-quiet-link {
  border: none;
  background: transparent;
  color: var(--ae-text-muted, #8a92a6);
  font-size: 11.5px;
  cursor: pointer;
  padding: 2px 4px;
}

.sf-quiet-link:hover {
  color: var(--ae-text-primary, #f3f4fa);
}

/* Shared button tokens */
.sf-btn {
  height: 32px;
  padding: 0 12px;
  border-radius: 7px;
  border: 1px solid transparent;
  font-size: 12.5px;
  font-weight: 600;
  cursor: pointer;
  display: inline-flex;
  align-items: center;
  gap: 6px;
}

.sf-btn--sm {
  height: 26px;
  padding: 0 10px;
  font-size: 11.5px;
}

.sf-btn--primary {
  height: 36px;
  background: var(--ae-accent-primary, #8b7dff);
  color: #0b0d12;
}

.sf-btn--primary:disabled {
  opacity: 0.45;
  cursor: not-allowed;
}

.sf-btn--bright {
  background: var(--ae-amber-fg, #f59e0b);
  color: #0b0d12;
}

.sf-btn--ghost {
  background: transparent;
  border-color: var(--ae-border-default, rgba(255, 255, 255, 0.18));
  color: var(--ae-text-primary, #f3f4fa);
}

.sf-btn--danger {
  background: transparent;
  border-color: color-mix(in srgb, var(--ae-danger-fg, #f87171) 45%, transparent);
  color: var(--ae-danger-fg, #f87171);
}

/* Project Exploration Queue & Coordinator Thread */
.sf-task-queue {
  display: flex;
  flex-direction: column;
  gap: 10px;
  padding: 12px 14px;
  border-radius: 12px;
  border: 1px solid var(--ae-border-subtle, rgba(255, 255, 255, 0.08));
  background: var(--ae-bg-elevated, rgba(255, 255, 255, 0.02));
}

.sf-task-card {
  display: flex;
  flex-direction: column;
  gap: 8px;
  padding: 12px;
  border-radius: 10px;
  border: 1px solid var(--ae-border-default, rgba(255, 255, 255, 0.1));
  background: var(--ae-bg-surface, rgba(255, 255, 255, 0.03));
}

.sf-task-card--stalled {
  border-color: color-mix(in srgb, var(--ae-amber-fg, #f59e0b) 55%, transparent);
}

.sf-task-card--waiting_for_user {
  border-color: color-mix(in srgb, var(--ae-accent-primary, #8b7dff) 55%, transparent);
}

.sf-task-card__head {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 8px;
}

.sf-task-pill {
  display: inline-flex;
  align-items: center;
  padding: 2px 8px;
  border-radius: 999px;
  font-size: 11px;
  font-weight: 600;
  letter-spacing: 0.01em;
  background: rgba(255, 255, 255, 0.08);
  color: var(--ae-text-secondary);
}

.sf-task-pill--running {
  background: color-mix(in srgb, var(--ae-accent-primary, #8b7dff) 20%, transparent);
  color: var(--ae-accent-primary, #8b7dff);
}

.sf-task-pill--waiting_for_user,
.sf-task-pill--stalled {
  background: color-mix(in srgb, var(--ae-amber-fg, #f59e0b) 20%, transparent);
  color: var(--ae-amber-fg, #f59e0b);
}

.sf-task-pill--completed {
  background: color-mix(in srgb, var(--ae-emerald-fg, #10b981) 18%, transparent);
  color: var(--ae-emerald-fg, #10b981);
}

.sf-task-pill--queued {
  background: color-mix(in srgb, var(--ae-sky-fg, #38bdf8) 16%, transparent);
  color: var(--ae-sky-fg, #38bdf8);
}

.sf-task-spec {
  font-size: 12px;
  font-weight: 600;
  color: var(--ae-text-primary);
}

.sf-task-ver,
.sf-task-hb {
  font-size: 11px;
  color: var(--ae-text-muted);
}

.sf-task-hb {
  margin-left: auto;
}

.sf-task-meta-row {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 6px;
  font-size: 12px;
  color: var(--ae-text-secondary);
}

.sf-task-delta-bar {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  padding: 7px 10px;
  border-radius: 8px;
  background: color-mix(in srgb, var(--ae-sky-fg, #38bdf8) 10%, transparent);
  border: 1px solid color-mix(in srgb, var(--ae-sky-fg, #38bdf8) 32%, transparent);
  font-size: 12px;
  color: var(--ae-text-primary);
}

.sf-task-stall-bar {
  display: flex;
  flex-direction: column;
  gap: 3px;
  padding: 8px 10px;
  border-radius: 8px;
  background: color-mix(in srgb, var(--ae-amber-fg, #f59e0b) 12%, transparent);
  border: 1px solid color-mix(in srgb, var(--ae-amber-fg, #f59e0b) 38%, transparent);
  font-size: 12px;
  color: var(--ae-text-primary);
}

.sf-task-workers {
  display: flex;
  flex-wrap: wrap;
  gap: 6px;
}

.sf-task-worker-chip {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  max-width: 100%;
  padding: 4px 9px;
  border-radius: 7px;
  border: 1px solid var(--ae-border-subtle, rgba(255, 255, 255, 0.1));
  background: transparent;
  color: var(--ae-text-primary);
  font-size: 11.5px;
  cursor: pointer;
}

.sf-task-worker-chip__name {
  font-weight: 600;
  color: var(--ae-accent-primary, #8b7dff);
}

.sf-task-worker-chip__sum {
  color: var(--ae-text-muted);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  max-width: 240px;
}

.sf-task-actions {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 6px;
}

.sf-task-diff-pre {
  margin: 0;
  padding: 8px 10px;
  border-radius: 7px;
  background: var(--ae-bg-base, rgba(0, 0, 0, 0.22));
  border: 1px solid var(--ae-border-subtle, rgba(255, 255, 255, 0.08));
  font-family: var(--ae-font-mono);
  font-size: 11px;
  line-height: 1.5;
  color: var(--ae-text-secondary);
  white-space: pre-wrap;
  max-height: 180px;
  overflow-y: auto;
}

.sf-task-events {
  display: flex;
  flex-direction: column;
  gap: 4px;
  padding-top: 6px;
  border-top: 1px solid var(--ae-border-subtle, rgba(255, 255, 255, 0.06));
}

.sf-task-event {
  display: flex;
  align-items: baseline;
  gap: 7px;
  font-size: 11.5px;
  color: var(--ae-text-secondary);
}

.sf-task-event__kind {
  font-size: 10px;
  padding: 1px 5px;
  border-radius: 4px;
  background: rgba(255, 255, 255, 0.06);
  color: var(--ae-text-muted);
  flex-shrink: 0;
}

.sf-task-event__actor {
  font-weight: 600;
  color: var(--ae-text-primary);
  flex-shrink: 0;
}

.sf-task-event__sum {
  flex: 1 1 auto;
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.sf-task-event__time {
  font-size: 10.5px;
  color: var(--ae-text-muted);
  flex-shrink: 0;
}

.sf-task-queued-list,
.sf-task-history-list {
  display: flex;
  flex-direction: column;
  gap: 6px;
}

.sf-task-queued-row,
.sf-task-history-row {
  display: flex;
  align-items: center;
  gap: 8px;
  padding: 6px 10px;
  border-radius: 8px;
  background: var(--ae-bg-surface, rgba(255, 255, 255, 0.02));
  border: 1px solid var(--ae-border-subtle, rgba(255, 255, 255, 0.07));
  font-size: 12px;
}

.sf-task-queued-cancel {
  margin-left: auto;
}

.sf-task-history-sum {
  flex: 1 1 auto;
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  color: var(--ae-text-secondary);
}
</style>
