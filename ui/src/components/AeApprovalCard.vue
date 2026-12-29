<script setup lang="ts">
import { computed, ref, watch } from 'vue';
import { useRouter } from 'vue-router';
import { useAppStore } from '@/stores/app';
import type {
  ApprovalItem,
  CodeReviewAction,
  CodeReviewPreview,
  DecideApprovalRequest,
} from '@/types/protocol';
import { formatKind } from '@/types/protocol';
import AeStatusBadge from './AeStatusBadge.vue';
import AeReviewSummary from './AeReviewSummary.vue';
import AeDiffViewer from './AeDiffViewer.vue';
import { isAndroidNativeApp, openAuthBrowser, triggerHaptic } from '@/services/androidBridge';
import { safeHttpUrl } from '@/utils/urlSafety';
import {
  buildUserQuestionPayload,
  isMultiSelectQuestion,
  toggleQuestionSelection,
} from '@/utils/userQuestion';
import { copyTextWithToast, openContextMenu, type ContextMenuItem } from '@/composables/useContextMenu';

const router = useRouter();
const app = useAppStore();
const isAndroid = isAndroidNativeApp();

function openExternalLink(url: string, ev?: Event) {
  const safe = safeHttpUrl(url);
  if (!safe) {
    ev?.preventDefault();
    return;
  }
  if (isAndroid) {
    ev?.preventDefault();
    openAuthBrowser(safe);
  }
}

const props = defineProps<{
  item: ApprovalItem;
  queuedCommandId?: string;
  compact?: boolean;
  defaultExpanded?: boolean;
}>();

const expanded = ref(Boolean(props.defaultExpanded));
watch(
  () => props.defaultExpanded,
  (val) => {
    if (val) expanded.value = true;
  }
);

const emit = defineEmits<{
  (e: 'decide', payload: { approvalId: string; decision: DecideApprovalRequest }): void;
}>();

const previewObj = computed<Record<string, unknown>>(() => {
  if (props.item.preview && typeof props.item.preview === 'object' && !Array.isArray(props.item.preview)) {
    return props.item.preview as Record<string, unknown>;
  }
  return {};
});

const kindStr = computed(() => formatKind(props.item.kind));

const isInvoice = computed(() => {
  const p = previewObj.value;
  return (
    kindStr.value === 'tool_action_review' &&
    ('draft_id' in p || 'amount' in p || (props.item.target ?? '').includes('invoice'))
  );
});

const isLockAi = computed(
  () => kindStr.value === 'lock_ai_permission' || kindStr.value === 'lock_ai_feature_or_tool'
);

const isToolGrant = computed(() => kindStr.value === 'tool_permission_grant');
const isCodeReview = computed(() => kindStr.value === 'code_review');
const isUserQuestion = computed(() => kindStr.value === 'user_question');
const isSuggestion = computed(() => kindStr.value === 'suggestion');
const isAccessRequest = computed(() => kindStr.value === 'access_request');
const isExtensionInstall = computed(() => kindStr.value === 'extension_install');
const isComputeAccess = computed(() => kindStr.value === 'compute_access');

const onApproveRec = computed<Record<string, unknown>>(() => {
  const raw = props.item.on_approve_action as unknown;
  if (raw && typeof raw === 'object' && !Array.isArray(raw)) {
    return raw as Record<string, unknown>;
  }
  return {};
});

function pickString(...vals: unknown[]): string {
  for (const v of vals) {
    if (typeof v === 'string' && v.trim()) return v.trim();
  }
  return '';
}

function pickNumber(...vals: unknown[]): number | null {
  for (const v of vals) {
    if (typeof v === 'number' && Number.isFinite(v)) return v;
  }
  return null;
}

const kindBadge = computed<{ label: string; cls: string } | null>(() => {
  if (isUserQuestion.value) return { label: 'Question', cls: 'ae-pill--cyan' };
  if (isSuggestion.value) return { label: 'Suggestion Box', cls: 'ae-pill--violet' };
  if (isAccessRequest.value) return { label: 'Access Request', cls: 'ae-pill--amber' };
  if (isComputeAccess.value) {
    if (computeAccessTier.value === 'direct_ssh') {
      return { label: 'Elevated · Direct Machine SSH', cls: 'ae-pill--rose' };
    }
    if (computeAccessTier.value === 'isolated_build') {
      return { label: 'Machine Build (Isolated)', cls: 'ae-pill--amber' };
    }
    return { label: 'Machine Catalog', cls: 'ae-pill--cyan' };
  }
  if (isExtensionInstall.value) return { label: 'Extension Request', cls: 'ae-pill--indigo' };
  if (isCodeReview.value) return { label: 'Code Review', cls: 'ae-pill--cyan' };
  if (isLockAi.value) return { label: 'Sandbox Access', cls: 'ae-pill--amber' };
  if (isToolGrant.value) return { label: 'Tool Permission', cls: 'ae-pill--indigo' };
  return null;
});

// Unified Q&A (`user_question`)
interface QuestionOption {
  label: string;
  value: string;
  description?: string;
}

const questionText = computed(() =>
  pickString(previewObj.value.question, props.item.summary, props.item.title)
);
const questionContext = computed(() =>
  pickString(previewObj.value.context, previewObj.value.details, previewObj.value.background)
);
const allowFreeText = computed(() => previewObj.value.allow_free_text !== false);
const isMultiSelect = computed(() => isMultiSelectQuestion(previewObj.value));

function questionOptionSortKey(opt: string): [number, number] | null {
  const trimmed = opt.trim().replace(/^option\s+/i, '');
  const letterMatch = /^([A-Z])\s*[—–\-:.)]\s*/i.exec(trimmed);
  if (letterMatch) {
    return [0, letterMatch[1].toUpperCase().charCodeAt(0) - 65];
  }
  const numMatch = /^(\d{1,3})\s*[—–\-:.)]\s*/.exec(trimmed);
  if (numMatch) {
    return [1, parseInt(numMatch[1], 10)];
  }
  return null;
}

function isRecommendedOption(opt: string): boolean {
  return /\(recommended\)/i.test(opt);
}

function displayOptionLabel(opt: string): string {
  return opt.trim().replace(/^\d{1,2}\s*[—–\-:.)]\s+/, '');
}

const questionOptions = computed<QuestionOption[]>(() => {
  const raw = previewObj.value.options ?? previewObj.value.choices;
  if (!Array.isArray(raw)) return [];
  const parsed = raw
    .map((entry): QuestionOption | null => {
      if (typeof entry === 'string' && entry.trim()) {
        return { label: entry.trim(), value: entry.trim() };
      }
      if (entry && typeof entry === 'object') {
        const rec = entry as Record<string, unknown>;
        const label = pickString(rec.label, rec.title, rec.value);
        const value = pickString(rec.value, rec.label, rec.title);
        const description = pickString(rec.description, rec.detail) || undefined;
        if (label && value) return { label, value, description };
      }
      return null;
    })
    .filter((o): o is QuestionOption => Boolean(o));

  const indexed = parsed.map((opt, idx) => ({
    opt,
    idx,
    key: questionOptionSortKey(opt.label),
  }));
  const keyed = indexed.filter((x) => x.key !== null);
  if (keyed.length < 2) return parsed;
  const unkeyed = indexed.filter((x) => x.key === null);
  keyed.sort((a, b) => {
    const ka = a.key!;
    const kb = b.key!;
    if (ka[0] !== kb[0]) return ka[0] - kb[0];
    if (ka[1] !== kb[1]) return ka[1] - kb[1];
    return a.idx - b.idx;
  });
  return [...keyed, ...unkeyed].map((x) => x.opt);
});
const questionAnswer = ref('');
const selectedQuestionOptions = ref<string[]>([]);

function isQuestionOptionSelected(opt: QuestionOption): boolean {
  if (isMultiSelect.value) {
    return selectedQuestionOptions.value.includes(opt.value);
  }
  return questionAnswer.value === opt.value;
}

function selectQuestionOption(opt: QuestionOption) {
  if (isMultiSelect.value) {
    selectedQuestionOptions.value = toggleQuestionSelection(
      selectedQuestionOptions.value,
      opt.value
    );
    return;
  }
  questionAnswer.value = opt.value;
}

const questionSubmitPayload = computed(() =>
  buildUserQuestionPayload({
    multiSelect: isMultiSelect.value,
    selectedOptions: selectedQuestionOptions.value,
    freeText: questionAnswer.value,
  })
);

// Suggestion Box (`suggestion`)
const suggestionProposal = computed(() =>
  pickString(previewObj.value.proposal, previewObj.value.body, onApproveRec.value.body, props.item.summary)
);
const suggestionRepo = computed(() =>
  pickString(previewObj.value.repo_url, previewObj.value.repo, onApproveRec.value.repo_url, props.item.target)
);
const suggestionBranch = computed(() =>
  pickString(previewObj.value.branch_name, previewObj.value.branch, onApproveRec.value.branch_name)
);
const suggestionFile = computed(() =>
  pickString(previewObj.value.file_path, previewObj.value.file, onApproveRec.value.file_path)
);
const suggestionCodePreview = computed(() =>
  pickString(
    previewObj.value.patch_or_script,
    previewObj.value.script,
    previewObj.value.diff,
    previewObj.value.patch,
    onApproveRec.value.patch_or_script
  )
);

// Access Request (`access_request`)
const accessResourceKind = computed(() =>
  pickString(previewObj.value.resource_kind, onApproveRec.value.resource_kind, 'resource')
);
const accessTarget = computed(() =>
  pickString(previewObj.value.target, onApproveRec.value.target, props.item.target)
);
const accessReason = computed(() =>
  pickString(previewObj.value.reason, previewObj.value.justification, props.item.summary)
);
const accessScope = computed(() =>
  pickString(previewObj.value.scope, onApproveRec.value.scope)
);
const accessRuntime = computed(() =>
  pickString(previewObj.value.runtime, onApproveRec.value.runtime)
);
const accessInitialTtl = computed<number | null>(() =>
  pickNumber(previewObj.value.ttl_seconds, onApproveRec.value.ttl_seconds)
);
const selectedAccessTtl = ref<number | null>(accessInitialTtl.value ?? 900);
const accessTtlOptions: Array<{ label: string; sec: number | null }> = [
  { label: '5m', sec: 300 },
  { label: '15m', sec: 900 },
  { label: '1h', sec: 3600 },
  { label: '4h', sec: 14400 },
  { label: 'Always', sec: null },
];

function formatTtlLabel(sec: number | null): string {
  if (!sec || sec <= 0) return 'Permanent / Session';
  if (sec < 60) return `${sec}s`;
  if (sec < 3600) return `${Math.round(sec / 60)}m`;
  return `${(sec / 3600).toFixed(sec % 3600 === 0 ? 0 : 1)}h`;
}

// Compute Access Request (`compute_access`)
const computeAccessTier = computed(() =>
  pickString(previewObj.value.access_tier, onApproveRec.value.access_tier, 'isolated_build')
);
const computeInfraName = computed(() =>
  pickString(previewObj.value.infra_name, previewObj.value.infra_id, props.item.target, 'Operator Fleet Catalog')
);
const computeIsolation = computed(() =>
  pickString(previewObj.value.isolation, onApproveRec.value.isolation, 'auto')
);
const computeTierLabel = computed(() => {
  if (computeAccessTier.value === 'direct_ssh') return 'Direct Machine SSH (Elevated)';
  if (computeAccessTier.value === 'isolated_build') return 'Isolated Build (Resources Only)';
  return 'Browse Available Machines';
});
const computeIsolationLabel = computed(() => {
  switch (computeIsolation.value) {
    case 'vm':
      return 'Isolated VM';
    case 'container':
      return 'Hardened Container';
    case 'sandbox_dir':
      return 'Isolated Sandbox';
    case 'direct_ssh':
      return 'Direct Machine SSH';
    default:
      return 'Best Available Isolation';
  }
});
const computeReason = computed(() =>
  pickString(previewObj.value.reason, props.item.summary)
);
const computeSecurityNote = computed(() =>
  pickString(previewObj.value.security_note)
);
const computeHostAllowsDirectSsh = computed(() => previewObj.value.host_allow_direct_ssh !== false);
const computeEnableDirectSshOverride = ref(false);
const computeInitialTtl = computed<number | null>(() =>
  pickNumber(previewObj.value.ttl_seconds, onApproveRec.value.ttl_seconds)
);
const selectedComputeTtl = ref<number>(
  computeInitialTtl.value ?? (computeAccessTier.value === 'direct_ssh' ? 900 : 3600)
);
const computeTtlOptions = computed<Array<{ label: string; sec: number }>>(() =>
  computeAccessTier.value === 'direct_ssh'
    ? [
        { label: '5m', sec: 300 },
        { label: '15m', sec: 900 },
        { label: '30m', sec: 1800 },
        { label: '1h', sec: 3600 },
        { label: '4h', sec: 14400 },
      ]
    : [
        { label: '15m', sec: 900 },
        { label: '1h', sec: 3600 },
        { label: '4h', sec: 14400 },
        { label: '8h', sec: 28800 },
        { label: '24h', sec: 86400 },
      ]
);

// Extension Install (`extension_install`)
const extName = computed(() =>
  pickString(previewObj.value.name, previewObj.value.extension_name, onApproveRec.value.name, props.item.title)
);
const extCatalogId = computed(() =>
  pickString(previewObj.value.catalog_id, onApproveRec.value.catalog_id)
);
const extManifestUrl = computed(() =>
  pickString(previewObj.value.manifest_url, onApproveRec.value.manifest_url, props.item.target)
);
const extReason = computed(() =>
  pickString(previewObj.value.reason, previewObj.value.justification, props.item.summary)
);
const extDescription = computed(() => pickString(previewObj.value.description));
const extRuntime = computed(() => pickString(previewObj.value.runtime));

const codeReviewPreview = computed<CodeReviewPreview | null>(() => {
  if (!isCodeReview.value) return null;
  return previewObj.value as unknown as CodeReviewPreview;
});

const selectedReviewAction = ref<CodeReviewAction>(
  (codeReviewPreview.value?.action as CodeReviewAction) ||
    (codeReviewPreview.value?.has_remote ? 'create_pr' : 'merge_local')
);

const codeDiffRaw = computed(() => codeReviewPreview.value?.diff_patch ?? '');

const deliveryStatusBadge = computed<{ label: string; cls: string } | null>(() => {
  const exec = execResultObj.value;
  if (!exec) return null;
  const mode = typeof exec.delivery_mode === 'string' ? exec.delivery_mode : '';
  const agent =
    (typeof exec.notified_agent_name === 'string' && exec.notified_agent_name) ||
    (typeof exec.notified_agent_id === 'string' && exec.notified_agent_id) ||
    'agent';
  if (mode === 'sent') {
    return { label: `Sent to ${agent}`, cls: 'ae-pill--success' };
  }
  if (mode === 'queued') {
    return { label: `Queued for ${agent}`, cls: 'ae-pill--violet' };
  }
  return null;
});

function openReviewFileInVsCode(filePath: string) {
  const repoPath = codeReviewPreview.value?.repo_path;
  void app.openInVsCode({
    project_id: props.item.project_id ?? undefined,
    path: repoPath ?? undefined,
    file: filePath,
    mode: 'desktop',
  });
}

const execResultObj = computed<Record<string, unknown> | null>(() => {
  const r = props.item.execution_result;
  if (r && typeof r === 'object' && !Array.isArray(r)) return r as Record<string, unknown>;
  return null;
});

const lineItems = computed<Array<{ description: string; amount: number }>>(() => {
  const raw = previewObj.value.line_items;
  if (Array.isArray(raw)) {
    return raw.map((r) => {
      const rec = (r ?? {}) as Record<string, unknown>;
      return {
        description: String(rec.description ?? 'Line item'),
        amount: Number(rec.amount ?? 0),
      };
    });
  }
  return [];
});

const invoiceAmount = computed(() => {
  const val = Number(previewObj.value.amount ?? 0);
  const currency = String(previewObj.value.currency ?? 'USD');
  return new Intl.NumberFormat('en-US', {
    style: 'currency',
    currency: currency.length === 3 ? currency : 'USD',
  }).format(val);
});

const memoOverride = ref(String(previewObj.value.memo ?? ''));
const decisionNote = ref('');
const selectedTtl = ref<number>(
  props.item.on_approve_action?.type === 'approve_lock_ai_request' &&
    props.item.on_approve_action.ttl_seconds
    ? props.item.on_approve_action.ttl_seconds
    : 900
);

watch(
  () => props.item.id,
  () => {
    memoOverride.value = String(previewObj.value.memo ?? '');
    decisionNote.value = '';
    questionAnswer.value = '';
    selectedQuestionOptions.value = [];
    selectedAccessTtl.value = accessInitialTtl.value ?? 900;
    selectedReviewAction.value =
      (codeReviewPreview.value?.action as CodeReviewAction) ||
      (codeReviewPreview.value?.has_remote ? 'create_pr' : 'merge_local');
  }
);

const ttlOptions = [
  { label: '5m', sec: 300 },
  { label: '15m', sec: 900 },
  { label: '1h', sec: 3600 },
  { label: '4h', sec: 14400 },
];

const isPending = computed(() => props.item.status === 'pending');

const approveButtonLabel = computed(() => {
  if (isUserQuestion.value) {
    if (isMultiSelect.value && selectedQuestionOptions.value.length > 0) {
      return `Send Answers (${selectedQuestionOptions.value.length})`;
    }
    return 'Send Answer';
  }
  if (isSuggestion.value) return 'Approve & Create PR';
  if (isAccessRequest.value) return 'Grant Access';
  if (isComputeAccess.value) {
    if (computeAccessTier.value === 'direct_ssh') return 'Approve Direct SSH';
    if (computeAccessTier.value === 'isolated_build') return 'Allow Isolated Builds';
    return 'Allow Machine Catalog';
  }
  if (isExtensionInstall.value) return 'Install & Approve Extension';
  if (isInvoice.value) return 'Approve & Send';
  if (isCodeReview.value) return 'Approve & Execute';
  return 'Approve';
});

const denyButtonLabel = computed(() => {
  if (isCodeReview.value) return 'Request Changes';
  if (isUserQuestion.value) return 'Dismiss';
  if (isSuggestion.value || isAccessRequest.value || isComputeAccess.value || isExtensionInstall.value) return 'Deny';
  return 'Reject';
});

const approveDisabled = computed(() => {
  if (Boolean(props.queuedCommandId)) return true;
  if (isUserQuestion.value && !questionSubmitPayload.value) return true;
  return false;
});

function submitDecision(approve: boolean) {
  if (approve && isUserQuestion.value && !questionSubmitPayload.value) return;
  triggerHaptic(approve ? 'approve' : 'deny');
  const decision: DecideApprovalRequest = {
    approve,
    note: decisionNote.value.trim() || null,
  };
  if (approve && isUserQuestion.value) {
    const payload = questionSubmitPayload.value!;
    decision.note = payload.answer;
    decision.override_args =
      payload.selectedOptions.length > 0
        ? { answer: payload.answer, selected_options: payload.selectedOptions }
        : { answer: payload.answer };
  }
  if (approve && isAccessRequest.value) {
    decision.override_args =
      selectedAccessTtl.value != null
        ? { ttl_seconds: selectedAccessTtl.value }
        : { ttl_seconds: null, permanent: true };
  }
  if (approve && isComputeAccess.value) {
    decision.override_args = {
      ttl_seconds: selectedComputeTtl.value,
      ...(computeAccessTier.value === 'direct_ssh' && !computeHostAllowsDirectSsh.value
        ? { enable_direct_ssh: computeEnableDirectSshOverride.value }
        : {}),
    };
  }
  if (approve && isInvoice.value && memoOverride.value.trim()) {
    decision.override_args = { memo: memoOverride.value.trim() };
  }
  if (approve && isLockAi.value) {
    decision.override_args = { ttl_seconds: selectedTtl.value };
  }
  if (approve && isCodeReview.value) {
    decision.override_args = { action: selectedReviewAction.value };
  }
  emit('decide', { approvalId: props.item.id, decision });
}

function openCodeReviewWorkbench() {
  void router.push({ path: '/code', query: { review: props.item.id } });
}

function openReviewInVsCode() {
  const repoPath = codeReviewPreview.value?.repo_path;
  void app.openInVsCode({
    project_id: props.item.project_id ?? undefined,
    path: repoPath ?? undefined,
    mode: 'desktop',
  });
}

function formatDate(iso: string) {
  try {
    return new Date(iso).toLocaleString([], {
      month: 'short',
      day: 'numeric',
      hour: '2-digit',
      minute: '2-digit',
    });
  } catch {
    return iso;
  }
}

function openApprovalContextMenu(ev: MouseEvent) {
  const sel = typeof window !== 'undefined' ? window.getSelection()?.toString().trim() : '';
  if (sel) return;
  const items: ContextMenuItem[] = [
    {
      id: 'toggle-details',
      label: expanded.value ? 'Hide Details' : 'Expand Details',
      icon: 'info',
      action: () => {
        expanded.value = !expanded.value;
      },
    },
  ];
  if (isPending.value) {
    items.push(
      {
        id: 'approve',
        label: approveButtonLabel.value,
        icon: 'check',
        disabled: approveDisabled.value,
        separatorBefore: true,
        action: () => submitDecision(true),
      },
      {
        id: 'deny',
        label: denyButtonLabel.value,
        icon: 'deny',
        danger: true,
        disabled: Boolean(props.queuedCommandId),
        action: () => submitDecision(false),
      }
    );
  }
  if (isCodeReview.value) {
    items.push({
      id: 'open-review',
      label: 'Open in Code Review Workbench',
      icon: 'code',
      separatorBefore: true,
      action: () => openCodeReviewWorkbench(),
    });
    if (!isAndroid) {
      items.push({
        id: 'open-vscode',
        label: 'Open Repo in VS Code',
        icon: 'external',
        action: () => openReviewInVsCode(),
      });
    }
  }
  if (props.item.project_id) {
    items.push({
      id: 'open-project',
      label: 'Open Project Workspace',
      icon: 'open',
      separatorBefore: !isCodeReview.value,
      action: () => {
        app.setActiveProject(props.item.project_id!);
        void router.push('/');
      },
    });
  }
  items.push(
    {
      id: 'copy-summary',
      label: 'Copy Summary',
      icon: 'copy',
      separatorBefore: true,
      action: () =>
        void copyTextWithToast(
          `${props.item.title}\n${props.item.summary || ''}`.trim(),
          'Approval Summary',
          app.addToast
        ),
    },
    {
      id: 'copy-id',
      label: 'Copy Approval ID',
      hint: props.item.id.slice(0, 12),
      icon: 'copy',
      action: () => void copyTextWithToast(props.item.id, 'Approval ID', app.addToast),
    }
  );
  openContextMenu(ev, {
    title: props.item.title,
    subtitle: kindBadge.value?.label || kindStr.value,
    items,
  });
}
</script>

<template>
  <article
    class="ae-card approval-card"
    :class="{
      'ae-card--rail-warning': isPending,
      'ae-card--optimistic': Boolean(queuedCommandId),
    }"
    @contextmenu="openApprovalContextMenu"
  >
    <div class="approval-head">
      <div class="approval-badges">
        <AeStatusBadge :value="item.status" variant="approval" />
        <span v-if="kindBadge" class="ae-pill" :class="kindBadge.cls">{{ kindBadge.label }}</span>
        <span v-if="queuedCommandId" class="ae-pill ae-pill--violet mono">Queued</span>
      </div>
      <div class="approval-head-right">
        <span class="muted mono" style="font-size: 11px">{{ formatDate(item.created_at) }}</span>
        <button
          type="button"
          class="ae-btn ae-btn--ghost ae-btn--sm details-toggle"
          @click="expanded = !expanded"
        >
          <span>{{ expanded ? 'Hide' : 'Details' }}</span>
          <svg
            viewBox="0 0 12 12"
            width="11"
            height="11"
            fill="none"
            class="chevron"
            :class="{ 'chevron--open': expanded }"
            aria-hidden="true"
          >
            <path
              d="M2.5 4.5L6 8l3.5-3.5"
              stroke="currentColor"
              stroke-width="1.4"
              stroke-linecap="round"
              stroke-linejoin="round"
            />
          </svg>
        </button>
      </div>
    </div>

    <div class="approval-summary-row">
      <div class="approval-summary-text">
        <h3 class="approval-title">{{ item.title }}</h3>
        <div v-if="isCodeReview && item.summary" class="approval-review-summary">
          <AeReviewSummary :text="item.summary" :collapsed-height="compact ? 96 : 132" />
        </div>
        <p v-else-if="!isUserQuestion && !isCodeReview" class="approval-summary">{{ item.summary }}</p>
      </div>
      <div v-if="isInvoice" class="invoice-hero-amt mono">{{ invoiceAmount }}</div>
      <div v-else-if="isCodeReview && codeReviewPreview" class="code-hero-stats mono">
        <span class="branch-chip">
          {{ codeReviewPreview.base_branch }} ← {{ codeReviewPreview.branch }}
        </span>
        <span class="diff-counts">
          <span class="cr-ins">+{{ codeReviewPreview.total_insertions }}</span>
          <span class="cr-del">-{{ codeReviewPreview.total_deletions }}</span>
          <span class="muted">({{ codeReviewPreview.files_changed?.length ?? 0 }}f)</span>
        </span>
      </div>
    </div>

    <!-- Direct Action & Feedback Strip for Pending Code Reviews (always visible without expanding Details) -->
    <div v-if="isCodeReview && isPending && codeReviewPreview && !compact" class="cr-inline-controls">
      <div class="cr-inline-row">
        <select
          v-model="selectedReviewAction"
          class="ae-input ae-input--sm cr-inline-select"
          aria-label="Action on Approve"
        >
          <option value="create_pr" :disabled="!codeReviewPreview.has_remote">
            Approve → Push &amp; Create PR
          </option>
          <option value="merge_and_push" :disabled="!codeReviewPreview.has_remote">
            Approve → Merge into {{ codeReviewPreview.base_branch }} &amp; Push
          </option>
          <option value="push_branch" :disabled="!codeReviewPreview.has_remote">
            Approve → Push Branch Only
          </option>
          <option value="merge_local">
            Approve → Merge Locally into {{ codeReviewPreview.base_branch }}
          </option>
        </select>
        <input
          v-model="decisionNote"
          type="text"
          class="ae-input ae-input--sm cr-inline-note"
          placeholder="Feedback or follow-up note (immediately sent or queued to agent)…"
          @keydown.meta.enter.prevent="submitDecision(true)"
          @keydown.ctrl.enter.prevent="submitDecision(true)"
        />
      </div>
    </div>

    <!-- Inline Actionable Surface for Q&A, Suggestion, Access & Extension Cards -->
    <div v-if="isUserQuestion" class="detail-box qa-box">
      <div class="qa-head-row">
        <div class="overline">Agent Question</div>
        <span v-if="isMultiSelect && questionOptions.length > 0" class="qa-multi-hint mono">
          Select all that apply
        </span>
      </div>
      <p class="qa-question">{{ questionText }}</p>
      <p v-if="questionContext && questionContext !== questionText" class="qa-context">
        {{ questionContext }}
      </p>

      <div v-if="questionOptions.length > 0 && isPending" class="qa-options">
        <button
          v-for="(opt, optIdx) in questionOptions"
          :key="opt.value"
          type="button"
          class="qa-opt-pill"
          :role="isMultiSelect ? 'checkbox' : undefined"
          :aria-checked="isMultiSelect ? isQuestionOptionSelected(opt) : undefined"
          :class="{
            'qa-opt-pill--selected': isQuestionOptionSelected(opt),
            'qa-opt-pill--recommended': isRecommendedOption(opt.label),
          }"
          :title="opt.description"
          @click="selectQuestionOption(opt)"
        >
          <span class="qa-opt-row">
            <span
              v-if="isMultiSelect"
              class="qa-opt-check"
              :class="{ 'qa-opt-check--on': isQuestionOptionSelected(opt) }"
              aria-hidden="true"
            >
              <svg
                v-if="isQuestionOptionSelected(opt)"
                viewBox="0 0 12 12"
                width="10"
                height="10"
                fill="none"
              >
                <path
                  d="M2.4 6.2L5 8.8L9.6 3.5"
                  stroke="currentColor"
                  stroke-width="1.75"
                  stroke-linecap="round"
                  stroke-linejoin="round"
                />
              </svg>
            </span>
            <span class="qa-opt-num mono">{{ optIdx + 1 }}</span>
            <span>{{ displayOptionLabel(opt.label) }}</span>
          </span>
          <span v-if="opt.description" class="qa-opt-desc">{{ opt.description }}</span>
        </button>
      </div>

      <div v-if="isPending && (allowFreeText || questionOptions.length === 0)" class="ae-field" style="margin-top: 8px">
        <label class="ae-label">
          {{ isMultiSelect && questionOptions.length > 0 ? 'Additional Note (optional)' : 'Your Answer' }}
        </label>
        <textarea
          v-model="questionAnswer"
          rows="2"
          class="ae-textarea"
          :placeholder="
            isMultiSelect && questionOptions.length > 0
              ? 'Add optional custom note or details…'
              : 'Select an option above or type your answer…'
          "
          @keydown.meta.enter.prevent="submitDecision(true)"
          @keydown.ctrl.enter.prevent="submitDecision(true)"
        />
      </div>
    </div>

    <div v-else-if="isSuggestion" class="detail-box suggestion-box">
      <div class="overline">Proposal Summary</div>
      <p class="suggestion-proposal">{{ suggestionProposal }}</p>
      <div v-if="suggestionRepo || suggestionBranch || suggestionFile" class="rich-meta-chips mono">
        <span v-if="suggestionRepo" class="ae-pill ae-pill--cyan">Repo: {{ suggestionRepo }}</span>
        <span v-if="suggestionBranch" class="ae-pill ae-pill--indigo">Branch: {{ suggestionBranch }}</span>
        <span v-if="suggestionFile" class="ae-pill">File: {{ suggestionFile }}</span>
      </div>
      <pre v-if="suggestionCodePreview && !compact" class="cr-diff suggestion-pre mono">{{
        suggestionCodePreview.slice(0, 2400)
      }}</pre>
    </div>

    <div v-else-if="isAccessRequest" class="detail-box access-box">
      <div class="rich-kv-grid mono">
        <div class="rich-kv">
          <span class="overline">Resource Kind</span>
          <span class="ae-pill ae-pill--amber">{{ accessResourceKind }}</span>
        </div>
        <div v-if="accessTarget" class="rich-kv">
          <span class="overline">Target</span>
          <span class="rich-kv__val">{{ accessTarget }}</span>
        </div>
        <div v-if="accessScope" class="rich-kv">
          <span class="overline">Scope</span>
          <span class="rich-kv__val">{{ accessScope }}</span>
        </div>
        <div v-if="accessRuntime" class="rich-kv">
          <span class="overline">Runtime</span>
          <span class="rich-kv__val">{{ accessRuntime }}</span>
        </div>
        <div class="rich-kv">
          <span class="overline">TTL</span>
          <span class="rich-kv__val">{{ formatTtlLabel(selectedAccessTtl) }}</span>
        </div>
      </div>

      <div v-if="accessReason" class="lockai-just" style="margin-top: 10px; margin-bottom: 0">
        <div class="overline">Reason</div>
        <p style="margin: 4px 0 0; font-size: 13px; color: var(--ae-text-primary)">{{ accessReason }}</p>
      </div>

      <div v-if="isPending && !compact" class="ttl-row">
        <span class="ae-label">Grant Duration</span>
        <div class="ae-segmented">
          <button
            v-for="opt in accessTtlOptions"
            :key="opt.label"
            type="button"
            class="ae-segmented__btn"
            :class="{ 'ae-segmented__btn--active': selectedAccessTtl === opt.sec }"
            @click="selectedAccessTtl = opt.sec"
          >
            {{ opt.label }}
          </button>
        </div>
      </div>
    </div>

    <div v-else-if="isComputeAccess" class="detail-box compute-access-box">
      <div
        v-if="computeAccessTier === 'direct_ssh'"
        class="compute-ssh-warn"
        style="
          border: 1px solid rgba(244, 63, 94, 0.45);
          background: rgba(244, 63, 94, 0.08);
          border-radius: 8px;
          padding: 8px 10px;
          margin-bottom: 10px;
          font-size: 12px;
          color: var(--ae-text-primary);
        "
      >
        <strong style="color: var(--ae-rose, #f43f5e); display: block; margin-bottom: 2px">
          Elevated Access: Direct Machine SSH
        </strong>
        <span>
          Lets this agent run shell commands directly on this machine for the duration below. Your SSH keys stay
          strictly in MetroDeck's Vault (never shown to the agent), and you can cut off access anytime from Machines.
        </span>
        <label
          v-if="!computeHostAllowsDirectSsh && isPending"
          style="display: flex; align-items: center; gap: 6px; margin-top: 8px; cursor: pointer; font-weight: 500"
        >
          <input v-model="computeEnableDirectSshOverride" type="checkbox" />
          <span>Also turn on Direct SSH requests for {{ computeInfraName }} (currently off)</span>
        </label>
      </div>

      <div class="rich-kv-grid mono">
        <div class="rich-kv">
          <span class="overline">Access Level</span>
          <span
            class="ae-pill"
            :class="
              computeAccessTier === 'direct_ssh'
                ? 'ae-pill--rose'
                : computeAccessTier === 'isolated_build'
                  ? 'ae-pill--amber'
                  : 'ae-pill--cyan'
            "
          >
            {{ computeTierLabel }}
          </span>
        </div>
        <div class="rich-kv">
          <span class="overline">Machine</span>
          <span class="rich-kv__val">{{ computeInfraName }}</span>
        </div>
        <div class="rich-kv">
          <span class="overline">Environment</span>
          <span class="rich-kv__val">{{ computeIsolationLabel }}</span>
        </div>
        <div class="rich-kv">
          <span class="overline">Duration</span>
          <span class="rich-kv__val">{{ formatTtlLabel(selectedComputeTtl) }}</span>
        </div>
      </div>

      <div v-if="computeReason" class="lockai-just" style="margin-top: 10px; margin-bottom: 0">
        <div class="overline">Justification</div>
        <p style="margin: 4px 0 0; font-size: 13px; color: var(--ae-text-primary)">{{ computeReason }}</p>
      </div>

      <p
        v-if="computeSecurityNote && computeAccessTier !== 'direct_ssh'"
        class="muted"
        style="margin: 8px 0 0; font-size: 11.5px; line-height: 1.45"
      >
        {{ computeSecurityNote }}
      </p>

      <div v-if="isPending && !compact" class="ttl-row">
        <span class="ae-label">Grant Duration</span>
        <div class="ae-segmented">
          <button
            v-for="opt in computeTtlOptions"
            :key="opt.label"
            type="button"
            class="ae-segmented__btn"
            :class="{ 'ae-segmented__btn--active': selectedComputeTtl === opt.sec }"
            @click="selectedComputeTtl = opt.sec"
          >
            {{ opt.label }}
          </button>
        </div>
      </div>
    </div>

    <div v-else-if="isExtensionInstall" class="detail-box ext-req-box">
      <div class="rich-kv-grid">
        <div class="rich-kv">
          <span class="overline">Extension</span>
          <strong style="font-size: 13.5px">{{ extName }}</strong>
        </div>
        <div v-if="extCatalogId" class="rich-kv mono">
          <span class="overline">Catalog ID</span>
          <span class="ae-pill ae-pill--indigo">{{ extCatalogId }}</span>
        </div>
        <div v-if="extRuntime" class="rich-kv mono">
          <span class="overline">Runtime</span>
          <span class="ae-pill">{{ extRuntime }}</span>
        </div>
      </div>
      <div v-if="extManifestUrl" class="info-line mono">
        <span class="muted">Manifest:</span> {{ extManifestUrl }}
      </div>
      <p v-if="extDescription" class="muted" style="margin: 6px 0 0; font-size: 12.5px">
        {{ extDescription }}
      </p>
      <div v-if="extReason" class="lockai-just" style="margin-top: 8px; margin-bottom: 0">
        <div class="overline">Reason</div>
        <p style="margin: 4px 0 0; font-size: 13px">{{ extReason }}</p>
      </div>
    </div>

    <!-- Smooth CSS-Grid Expandable Details -->
    <div class="expand-shell" :class="{ 'expand-shell--open': expanded }">
      <div class="expand-inner">
        <div class="expand-content">
          <div class="approval-meta mono">
            <span v-if="item.requester_entity_id">By {{ item.requester_entity_id }}</span>
            <span v-if="item.project_id">Project {{ item.project_id }}</span>
            <span v-if="item.target">Target {{ item.target }}</span>
          </div>

          <!-- Variant A: Structured Invoice Review -->
          <div v-if="isInvoice" class="detail-box">
            <div class="invoice-top">
              <div>
                <div class="overline">Recipient</div>
                <div class="invoice-client">{{ previewObj.client ?? 'Client' }}</div>
                <div v-if="previewObj.recipient" class="muted" style="font-size: 12px">
                  {{ previewObj.recipient }}
                </div>
              </div>
              <div class="invoice-right">
                <div class="overline">Draft ID</div>
                <div class="mono" style="font-weight: 600; font-size: 12.5px">
                  {{ previewObj.draft_id ?? 'DRAFT' }}
                </div>
              </div>
            </div>

            <div v-if="lineItems.length > 0 && !compact" class="invoice-lines">
              <div v-for="(li, i) in lineItems" :key="i" class="invoice-line">
                <span>{{ li.description }}</span>
                <span class="mono">${{ li.amount.toFixed(2) }}</span>
              </div>
            </div>

            <div v-if="isPending && !compact" class="ae-field" style="margin-top: 10px">
              <label class="ae-label">Memo override (sent via trusted host)</label>
              <input
                v-model="memoOverride"
                type="text"
                class="ae-input"
                placeholder="Optional invoice memo…"
              />
            </div>

            <div v-if="item.on_approve_action?.type === 'invoke_tool'" class="continuation-strip mono">
              Host Continuation → {{ item.on_approve_action.tool_name }}
            </div>
          </div>

          <!-- Variant B: lock-ai Sandbox Permission -->
          <div v-else-if="isLockAi" class="detail-box">
            <div v-if="previewObj.justification" class="lockai-just">
              <div class="overline">Justification</div>
              <p style="margin: 4px 0 0; font-size: 13px">{{ previewObj.justification }}</p>
            </div>
            <div class="lockai-grid mono">
              <span><span class="muted">Sandbox:</span> {{ previewObj.sandbox_id ?? 'lock-ai' }}</span>
              <span><span class="muted">Scope:</span> {{ previewObj.scope ?? 'scoped' }}</span>
            </div>
            <div v-if="isPending && !compact" class="ttl-row">
              <span class="ae-label">Grant Duration</span>
              <div class="ae-segmented">
                <button
                  v-for="opt in ttlOptions"
                  :key="opt.sec"
                  type="button"
                  class="ae-segmented__btn"
                  :class="{ 'ae-segmented__btn--active': selectedTtl === opt.sec }"
                  @click="selectedTtl = opt.sec"
                >
                  {{ opt.label }}
                </button>
              </div>
            </div>
          </div>

          <!-- Variant C: Tool Opt-In Permission Grant -->
          <div v-else-if="isToolGrant" class="detail-box">
            <div class="overline">Declared Requirements</div>
            <div class="mono" style="font-size: 12px; margin-top: 8px; display: flex; flex-direction: column; gap: 4px">
              <div>
                <span class="muted">Capabilities:</span>
                {{
                  Array.isArray(previewObj.lockai_capabilities) && previewObj.lockai_capabilities.length
                    ? previewObj.lockai_capabilities.join(', ')
                    : 'None'
                }}
              </div>
              <div>
                <span class="muted">Domains:</span>
                {{
                  Array.isArray(previewObj.required_domains) && previewObj.required_domains.length
                    ? previewObj.required_domains.join(', ')
                    : 'None'
                }}
              </div>
              <div>
                <span class="muted">Host Secrets:</span>
                {{
                  Array.isArray(previewObj.required_secrets) && previewObj.required_secrets.length
                    ? previewObj.required_secrets.join(', ')
                    : 'None'
                }}
              </div>
            </div>
          </div>

          <!-- Variant D: Branch-Approval Code Review -->
          <div v-else-if="isCodeReview && codeReviewPreview" class="detail-box code-review-box">
            <div class="cr-head">
              <div class="cr-branch-line mono">
                <span class="branch-chip">
                  {{ codeReviewPreview.base_branch }} ← {{ codeReviewPreview.branch }}
                </span>
                <span v-if="codeReviewPreview.session_name" class="muted">
                  Session: {{ codeReviewPreview.session_name }}
                </span>
              </div>
              <div class="cr-head-btns">
                <button
                  type="button"
                  class="ae-btn ae-btn--ghost ae-btn--sm"
                  @click="openCodeReviewWorkbench"
                >
                  Full Diff Review →
                </button>
                <button
                  v-if="!isAndroid"
                  type="button"
                  class="ae-btn ae-btn--ghost ae-btn--sm"
                  @click="openReviewInVsCode"
                >
                  Open in VS Code
                </button>
              </div>
            </div>

            <div v-if="codeReviewPreview.files_changed?.length" class="cr-files mono">
              <div
                v-for="f in codeReviewPreview.files_changed.slice(0, 10)"
                :key="f.path"
                class="cr-file-row"
              >
                <span class="cr-fstatus">{{ f.status }}</span>
                <span class="cr-fpath">{{ f.path }}</span>
                <span class="cr-ins">+{{ f.insertions }}</span>
                <span class="cr-del">-{{ f.deletions }}</span>
              </div>
              <div
                v-if="codeReviewPreview.files_changed.length > 10"
                class="muted"
                style="font-size: 11px; margin-top: 4px"
              >
                +{{ codeReviewPreview.files_changed.length - 10 }} more file(s) — open Full Diff Review
              </div>
            </div>

            <AeDiffViewer
              v-if="codeDiffRaw && !compact"
              :diff="codeDiffRaw"
              :compact="true"
              :max-lines="60"
              :truncated="Boolean(codeReviewPreview.diff_truncated)"
              :show-vs-code-button="!isAndroid"
              @open-vscode="openReviewFileInVsCode"
            />

            <div v-if="isPending && compact" class="cr-action-row">
              <label class="ae-label">Action on Approve</label>
              <select v-model="selectedReviewAction" class="ae-input ae-input--sm" style="max-width: 280px">
                <option value="create_pr" :disabled="!codeReviewPreview.has_remote">
                  Push Branch &amp; Create PR
                </option>
                <option value="merge_and_push" :disabled="!codeReviewPreview.has_remote">
                  Merge into {{ codeReviewPreview.base_branch }} &amp; Push
                </option>
                <option value="push_branch" :disabled="!codeReviewPreview.has_remote">
                  Push Branch Only
                </option>
                <option value="merge_local">
                  Merge Locally into {{ codeReviewPreview.base_branch }}
                </option>
              </select>
            </div>
          </div>

          <!-- Generic JSON preview fallback -->
          <pre
            v-else-if="
              !compact &&
              !isUserQuestion &&
              !isSuggestion &&
              !isAccessRequest &&
              !isComputeAccess &&
              !isExtensionInstall &&
              Object.keys(previewObj).length > 0
            "
            class="preview-json mono"
          >{{ JSON.stringify(previewObj, null, 2) }}</pre>

          <input
            v-if="isPending && !isUserQuestion && !(isCodeReview && !compact)"
            v-model="decisionNote"
            type="text"
            class="ae-input"
            :placeholder="
              isCodeReview
                ? 'Feedback or follow-up note (immediately sent or queued to agent)…'
                : 'Optional decision note…'
            "
          />
        </div>
      </div>
    </div>

    <!-- Execution Result / Decision Audit -->
    <div v-if="!isPending" class="decided-footer">
      <div class="decided-row">
        <div class="decided-meta">
          <span class="muted" style="font-size: 12px">
            Decided by <strong>{{ item.decided_by ?? 'operator' }}</strong>
            <span v-if="item.decision_note"> — "{{ item.decision_note }}"</span>
          </span>
          <span v-if="deliveryStatusBadge" class="ae-pill mono" :class="deliveryStatusBadge.cls">
            {{ deliveryStatusBadge.label }}
          </span>
        </div>
        <div v-if="isCodeReview || isSuggestion" class="cr-head-btns">
          <a
            v-if="typeof execResultObj?.pr_url === 'string' && safeHttpUrl(execResultObj.pr_url)"
            :href="safeHttpUrl(String(execResultObj.pr_url)) ?? undefined"
            target="_blank"
            rel="noopener noreferrer"
            class="ae-btn ae-btn--primary ae-btn--sm"
            @click="openExternalLink(String(execResultObj.pr_url), $event)"
          >
            Open PR ↗
          </a>
          <a
            v-else-if="typeof execResultObj?.compare_url === 'string' && safeHttpUrl(execResultObj.compare_url)"
            :href="safeHttpUrl(String(execResultObj.compare_url)) ?? undefined"
            target="_blank"
            rel="noopener noreferrer"
            class="ae-btn ae-btn--sm"
            @click="openExternalLink(String(execResultObj.compare_url), $event)"
          >
            Compare ↗
          </a>
          <button
            v-if="isCodeReview"
            type="button"
            class="ae-btn ae-btn--ghost ae-btn--sm"
            @click="openCodeReviewWorkbench"
          >
            View Diff
          </button>
        </div>
      </div>
      <pre v-if="item.execution_result && expanded && !compact" class="preview-json mono">{{
        JSON.stringify(item.execution_result, null, 2)
      }}</pre>
    </div>

    <!-- Action Bar -->
    <div v-if="isPending" class="approval-actions">
      <template v-if="isCodeReview">
        <button
          type="button"
          class="ae-btn ae-btn--ghost ae-btn--sm inspect-diff-btn"
          @click="openCodeReviewWorkbench"
        >
          Inspect Diff
        </button>
        <button
          v-if="!isAndroid"
          type="button"
          class="ae-btn ae-btn--ghost ae-btn--sm"
          @click="openReviewInVsCode"
        >
          VS Code
        </button>
      </template>
      <button
        type="button"
        class="ae-btn ae-btn--danger"
        :disabled="Boolean(queuedCommandId)"
        @click="submitDecision(false)"
      >
        {{ denyButtonLabel }}
      </button>
      <button
        type="button"
        class="ae-btn ae-btn--success"
        :disabled="approveDisabled"
        @click="submitDecision(true)"
      >
        {{ approveButtonLabel }}
      </button>
    </div>
  </article>
</template>

<style scoped>
.approval-card {
  display: flex;
  flex-direction: column;
  gap: 12px;
}

.approval-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  flex-wrap: wrap;
}

.approval-badges,
.approval-head-right {
  display: flex;
  align-items: center;
  gap: 8px;
  flex-wrap: wrap;
}

.chevron {
  transition: transform 200ms var(--ae-ease-out-expo);
}

.chevron--open {
  transform: rotate(180deg);
}

.approval-summary-row {
  display: flex;
  align-items: flex-start;
  justify-content: space-between;
  gap: 16px;
}

.approval-summary-text {
  min-width: 0;
  flex: 1;
}

.approval-title {
  margin: 0;
  font-size: 15px;
  font-weight: 600;
  letter-spacing: -0.015em;
}

.approval-summary {
  margin: 3px 0 0;
  color: var(--ae-text-secondary);
  font-size: 13px;
}

.approval-review-summary {
  margin-top: 6px;
}

.cr-inline-controls {
  padding: 8px 10px;
  border-radius: var(--ae-radius-sm);
  background: var(--ae-bg-sunken);
  border: 1px solid var(--ae-border-subtle);
}

.cr-inline-row {
  display: flex;
  align-items: center;
  gap: 8px;
  flex-wrap: wrap;
}

.cr-inline-select {
  flex: 0 1 250px;
  min-width: 190px;
}

.cr-inline-note {
  flex: 1 1 220px;
  min-width: 180px;
}

.decided-meta {
  display: flex;
  align-items: center;
  gap: 8px;
  flex-wrap: wrap;
}

.invoice-hero-amt {
  font-size: 22px;
  font-weight: 650;
  letter-spacing: -0.02em;
  color: var(--ae-emerald-fg);
  white-space: nowrap;
}

/* Smooth CSS Grid Accordion */
.expand-shell {
  display: grid;
  grid-template-rows: 0fr;
  opacity: 0;
  transition:
    grid-template-rows 260ms var(--ae-ease-out-expo),
    opacity 200ms var(--ae-ease-standard);
}

.expand-shell--open {
  grid-template-rows: 1fr;
  opacity: 1;
}

.expand-inner {
  overflow: hidden;
}

.expand-content {
  display: flex;
  flex-direction: column;
  gap: 10px;
  padding-top: 2px;
}

.approval-meta {
  display: flex;
  flex-wrap: wrap;
  gap: 12px;
  font-size: 11.5px;
  color: var(--ae-text-muted);
}

.detail-box {
  background: var(--ae-bg-sunken);
  border: 1px solid var(--ae-border-subtle);
  border-radius: var(--ae-radius-sm);
  padding: 14px;
}

.invoice-top {
  display: flex;
  justify-content: space-between;
  gap: 12px;
  flex-wrap: wrap;
}

.invoice-client {
  font-weight: 650;
  font-size: 14.5px;
  margin-top: 2px;
}

.invoice-right {
  text-align: right;
}

.invoice-lines {
  margin-top: 12px;
  padding-top: 10px;
  border-top: 1px solid var(--ae-border-subtle);
  display: flex;
  flex-direction: column;
  gap: 7px;
  font-size: 12.5px;
}

.invoice-line {
  display: flex;
  justify-content: space-between;
  gap: 12px;
}

.continuation-strip {
  margin-top: 10px;
  padding: 7px 10px;
  border-radius: 6px;
  background: var(--ae-accent-primary-soft);
  color: var(--ae-accent-primary);
  font-size: 11.5px;
}

.lockai-just {
  margin-bottom: 10px;
}

.lockai-grid {
  display: flex;
  gap: 16px;
  flex-wrap: wrap;
  font-size: 12px;
}

.ttl-row {
  margin-top: 12px;
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
  flex-wrap: wrap;
}

.preview-json {
  margin: 0;
  padding: 10px;
  border-radius: var(--ae-radius-sm);
  background: var(--ae-bg-sunken);
  border: 1px solid var(--ae-border-subtle);
  font-size: 11.5px;
  overflow-x: auto;
  max-height: 180px;
}

.approval-actions {
  display: flex;
  justify-content: flex-end;
  flex-wrap: wrap;
  gap: 8px;
  padding-top: 10px;
  border-top: 1px solid var(--ae-border-subtle);
}

.inspect-diff-btn {
  margin-right: auto;
}

@media (max-width: 760px) {
  .approval-actions {
    display: grid;
    grid-template-columns: repeat(2, minmax(0, 1fr));
    gap: 8px;
  }

  .inspect-diff-btn {
    margin-right: 0;
    grid-column: 1 / -1;
  }
}

.decided-footer {
  display: flex;
  flex-direction: column;
  gap: 8px;
  padding-top: 8px;
  border-top: 1px solid var(--ae-border-subtle);
}

.decided-row {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  flex-wrap: wrap;
}

.code-hero-stats {
  display: flex;
  flex-direction: column;
  align-items: flex-end;
  gap: 4px;
  flex-shrink: 0;
}

.branch-chip {
  font-size: 11px;
  padding: 2px 7px;
  border-radius: 6px;
  background: rgba(59, 130, 246, 0.14);
  color: #60a5fa;
  white-space: nowrap;
}

.diff-counts {
  display: inline-flex;
  gap: 6px;
  font-size: 11.5px;
}

.cr-ins {
  color: #34d399;
}

.cr-del {
  color: #fb7185;
}

.code-review-box {
  display: flex;
  flex-direction: column;
  gap: 10px;
}

.cr-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  flex-wrap: wrap;
}

.cr-branch-line {
  display: flex;
  align-items: center;
  gap: 8px;
  font-size: 11.5px;
  flex-wrap: wrap;
}

.cr-head-btns {
  display: flex;
  align-items: center;
  gap: 6px;
}

.cr-files {
  display: flex;
  flex-direction: column;
  gap: 3px;
  font-size: 11.5px;
}

.cr-file-row {
  display: flex;
  align-items: center;
  gap: 8px;
}

.cr-fstatus {
  width: 14px;
  font-weight: 700;
  color: #fbbf24;
}

.cr-fpath {
  flex: 1;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.cr-diff {
  margin: 0;
  padding: 8px 0;
  border-radius: 6px;
  background: #0b0f17;
  color: #cbd5e1;
  font-size: 11px;
  line-height: 1.45;
  overflow: auto;
  max-height: 220px;
}

.cr-dline {
  padding: 0 10px;
  white-space: pre;
}

.cr-dline--add {
  background: rgba(16, 185, 129, 0.14);
  color: #a7f3d0;
}

.cr-dline--del {
  background: rgba(244, 63, 94, 0.14);
  color: #fecdd3;
}

.cr-dline--hunk {
  background: rgba(56, 189, 248, 0.12);
  color: #7dd3fc;
}

.cr-dline--meta {
  color: #94a3b8;
  font-weight: 600;
}

.cr-action-row {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
  flex-wrap: wrap;
}

.qa-box,
.suggestion-box,
.access-box,
.ext-req-box {
  display: flex;
  flex-direction: column;
  gap: 8px;
}

.qa-question,
.suggestion-proposal {
  margin: 0;
  font-size: 13.5px;
  line-height: 1.5;
  color: var(--ae-text-primary);
  white-space: pre-wrap;
}

.qa-context {
  margin: 0;
  font-size: 12.5px;
  line-height: 1.45;
  color: var(--ae-text-secondary);
  white-space: pre-wrap;
}

.qa-options {
  display: flex;
  flex-wrap: wrap;
  gap: 7px;
  margin-top: 2px;
}

.qa-opt-pill {
  display: inline-flex;
  flex-direction: column;
  align-items: flex-start;
  gap: 2px;
  padding: 6px 11px;
  border-radius: var(--ae-radius-sm);
  border: 1px solid var(--ae-border-default);
  background: var(--ae-bg-surface);
  color: var(--ae-text-primary);
  font-size: 12.5px;
  font-weight: 550;
  cursor: pointer;
  text-align: left;
  transition: all var(--ae-duration-fast) ease;
}

.qa-opt-pill:hover {
  border-color: var(--ae-accent-border);
  background: var(--ae-bg-surface-hover);
}

.qa-opt-pill--recommended {
  border-color: var(--ae-accent-border);
}

.qa-opt-row {
  display: inline-flex;
  align-items: center;
  gap: 7px;
}

.qa-opt-num {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  min-width: 18px;
  height: 18px;
  padding: 0 4px;
  border-radius: 4px;
  background: var(--ae-bg-elevated);
  border: 1px solid var(--ae-border-subtle);
  color: var(--ae-text-muted);
  font-size: 10.5px;
  font-weight: 600;
  flex-shrink: 0;
}

.qa-opt-pill--selected {
  border-color: var(--ae-accent-primary);
  background: var(--ae-accent-primary-soft);
  color: var(--ae-accent-primary);
}

.qa-head-row {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  flex-wrap: wrap;
}

.qa-multi-hint {
  font-size: 10.5px;
  font-weight: 600;
  color: var(--ae-text-muted);
  padding: 1px 6px;
  border-radius: 4px;
  background: var(--ae-bg-elevated);
  border: 1px solid var(--ae-border-subtle);
}

.qa-opt-check {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  width: 15px;
  height: 15px;
  border-radius: 4px;
  border: 1.5px solid var(--ae-border-strong);
  background: var(--ae-bg-canvas);
  color: var(--ae-text-inverse);
  flex-shrink: 0;
  transition: background-color 110ms ease, border-color 110ms ease;
}

.qa-opt-check--on {
  border-color: var(--ae-accent-primary);
  background: var(--ae-accent-primary);
}

.qa-opt-desc {
  font-size: 11px;
  font-weight: 400;
  color: var(--ae-text-muted);
}

.rich-meta-chips {
  display: flex;
  flex-wrap: wrap;
  gap: 6px;
}

.suggestion-pre {
  padding: 10px 12px;
  white-space: pre-wrap;
  word-break: break-word;
  max-height: 200px;
}

.rich-kv-grid {
  display: flex;
  flex-wrap: wrap;
  gap: 14px 20px;
  align-items: flex-start;
}

.rich-kv {
  display: flex;
  flex-direction: column;
  gap: 4px;
  min-width: 0;
}

.rich-kv__val {
  font-size: 12.5px;
  font-weight: 600;
  color: var(--ae-text-primary);
  word-break: break-all;
}

.info-line {
  font-size: 11.5px;
  color: var(--ae-text-secondary);
  word-break: break-all;
}
</style>
