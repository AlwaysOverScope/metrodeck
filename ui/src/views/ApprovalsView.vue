<script setup lang="ts">
import { computed, ref, watch } from 'vue';
import { useRoute } from 'vue-router';
import { useAppStore } from '@/stores/app';
import type { DecideApprovalRequest } from '@/types/protocol';
import {
  countOtherProjectsPendingApprovals,
  matchesApprovalProjectScope,
  matchesInboxKindFilter,
  type InboxKindFilter,
} from '@/utils/approvalScope';
import AeApprovalCard from '@/components/AeApprovalCard.vue';

const app = useAppStore();
const route = useRoute();

type KindFilter = InboxKindFilter;

const tab = ref<'pending' | 'history'>('pending');
const kindFilter = ref<KindFilter>('all');
const scopeAll = ref(false);
const triggeringDemo = ref(false);

const focusedId = computed(() =>
  typeof route.query.id === 'string' && route.query.id.trim() ? route.query.id.trim() : null
);

watch(
  () => route.query.kind,
  (k) => {
    if (k === 'user_question' || k === 'questions') kindFilter.value = 'user_question';
    else if (k === 'suggestion' || k === 'suggestions') kindFilter.value = 'suggestion';
    else if (
      k === 'access_ext' ||
      k === 'access_request' ||
      k === 'compute_access' ||
      k === 'extension_install'
    )
      kindFilter.value = 'access_ext';
    else if (k === 'code_review') kindFilter.value = 'code_review';
  },
  { immediate: true }
);

watch(
  () => [focusedId.value, app.approvals.length] as const,
  ([id]) => {
    if (!id) return;
    const match = app.approvals.find((a) => a.id === id);
    if (!match) return;
    tab.value = match.status === 'pending' ? 'pending' : 'history';
    kindFilter.value = 'all';
    if (match.project_id && app.activeProject?.id && match.project_id !== app.activeProject.id) {
      scopeAll.value = true;
    }
  },
  { immediate: true }
);

/**
 * Pending count for the tab, using the shared `matchesApprovalProjectScope` helper so the Inbox
 * tab count, Inbox list, and sidebar badge always agree.
 */
const scopedPendingCount = computed(() => {
  const pid = app.activeProject?.id;
  return app.approvals.filter(
    (a) => a.status === 'pending' && matchesApprovalProjectScope(a, pid, scopeAll.value)
  ).length;
});

const otherProjectsPendingCount = computed(() =>
  countOtherProjectsPendingApprovals(app.approvals, app.activeProject?.id, scopeAll.value)
);

const scopedTabItems = computed(() => {
  const pid = app.activeProject?.id;
  return app.approvals.filter((a) => {
    const statusOk =
      tab.value === 'pending' ? a.status === 'pending' : a.status !== 'pending';
    if (!statusOk) return false;
    return matchesApprovalProjectScope(a, pid, scopeAll.value);
  });
});

const kindCounts = computed(() => {
  const list = scopedTabItems.value;
  return {
    all: list.length,
    user_question: list.filter((a) => matchesInboxKindFilter(a, 'user_question')).length,
    suggestion: list.filter((a) => matchesInboxKindFilter(a, 'suggestion')).length,
    access_ext: list.filter((a) => matchesInboxKindFilter(a, 'access_ext')).length,
    code_review: list.filter((a) => matchesInboxKindFilter(a, 'code_review')).length,
  };
});

const items = computed(() =>
  scopedTabItems.value.filter((a) => matchesInboxKindFilter(a, kindFilter.value))
);

const historyCount = computed(() => app.approvals.filter((a) => a.status !== 'pending').length);

function queuedCommandForApproval(approvalId: string): string | undefined {
  const entry = app.outbox.find(
    (e) =>
      e.command.action.type === 'decide_approval' &&
      e.command.action.approval_id === approvalId
  );
  return entry?.command.command_id;
}

async function handleDecide(payload: {
  approvalId: string;
  decision: DecideApprovalRequest;
}) {
  await app.decideApproval(payload.approvalId, payload.decision);
}

async function triggerDemoInvoice() {
  triggeringDemo.value = true;
  try {
    await app.triggerDemoInvoiceDraft();
    tab.value = 'pending';
    kindFilter.value = 'all';
  } catch (err) {
    app.addToast('danger', 'Could not create demo invoice draft', String(err));
  } finally {
    triggeringDemo.value = false;
  }
}
</script>

<template>
  <div class="approvals-view">
    <header class="ae-page-header">
      <div style="display: flex; align-items: baseline; gap: 10px">
        <h1 class="ae-page-title">Inbox</h1>
        <span v-if="app.activeProject && !scopeAll" class="muted inbox-proj-suffix" style="font-size: 13px">
          · {{ app.activeProject.name }}
        </span>
      </div>
      <div class="header-actions">
        <button
          v-if="app.activeProject"
          type="button"
          class="ae-btn ae-btn--ghost ae-btn--sm"
          @click="scopeAll = !scopeAll"
        >
          {{ scopeAll ? app.activeProject.name : 'All Projects' }}
        </button>
        <div class="ae-segmented">
          <button
            type="button"
            class="ae-segmented__btn"
            :class="{ 'ae-segmented__btn--active': tab === 'pending' }"
            @click="tab = 'pending'"
          >
            Pending
            <span v-if="scopedPendingCount > 0" class="tab-count mono">
              {{ scopedPendingCount }}
            </span>
          </button>
          <button
            type="button"
            class="ae-segmented__btn"
            :class="{ 'ae-segmented__btn--active': tab === 'history' }"
            @click="tab = 'history'"
          >
            History
            <span v-if="historyCount > 0" class="tab-count mono">{{ historyCount }}</span>
          </button>
        </div>

        <button
          type="button"
          class="ae-btn ae-btn--ghost demo-invoice-btn"
          :disabled="triggeringDemo"
          @click="triggerDemoInvoice"
        >
          {{ triggeringDemo ? 'Drafting…' : '+ Demo Invoice' }}
        </button>
      </div>
    </header>

    <!-- Category Filter Pills (Questions, Suggestions, Access & Extensions, Code Reviews) -->
    <div class="kind-filter-bar" role="tablist" aria-label="Filter inbox by category">
      <button
        type="button"
        class="kind-pill"
        :class="{ 'kind-pill--active': kindFilter === 'all' }"
        @click="kindFilter = 'all'"
      >
        All
        <span v-if="kindCounts.all > 0" class="tab-count mono">{{ kindCounts.all }}</span>
      </button>
      <button
        type="button"
        class="kind-pill"
        :class="{ 'kind-pill--active': kindFilter === 'user_question' }"
        @click="kindFilter = 'user_question'"
      >
        Questions
        <span v-if="kindCounts.user_question > 0" class="tab-count mono">
          {{ kindCounts.user_question }}
        </span>
      </button>
      <button
        type="button"
        class="kind-pill"
        :class="{ 'kind-pill--active': kindFilter === 'suggestion' }"
        @click="kindFilter = 'suggestion'"
      >
        Suggestions
        <span v-if="kindCounts.suggestion > 0" class="tab-count mono">
          {{ kindCounts.suggestion }}
        </span>
      </button>
      <button
        type="button"
        class="kind-pill"
        :class="{ 'kind-pill--active': kindFilter === 'access_ext' }"
        @click="kindFilter = 'access_ext'"
      >
        Access &amp; Extensions
        <span v-if="kindCounts.access_ext > 0" class="tab-count mono">
          {{ kindCounts.access_ext }}
        </span>
      </button>
      <button
        type="button"
        class="kind-pill"
        :class="{ 'kind-pill--active': kindFilter === 'code_review' }"
        @click="kindFilter = 'code_review'"
      >
        Code Reviews
        <span v-if="kindCounts.code_review > 0" class="tab-count mono">
          {{ kindCounts.code_review }}
        </span>
      </button>
    </div>

    <div
      v-if="tab === 'pending' && !scopeAll && otherProjectsPendingCount > 0"
      class="other-projects-banner"
      role="status"
    >
      <span>
        {{ otherProjectsPendingCount }}
        {{ otherProjectsPendingCount === 1 ? 'pending approval' : 'pending approvals' }}
        waiting in other projects.
      </span>
      <button
        type="button"
        class="ae-btn ae-btn--ghost ae-btn--sm"
        @click="scopeAll = true"
      >
        Show All Projects
      </button>
    </div>

    <div v-if="items.length === 0" class="ae-empty">
      <template v-if="kindFilter !== 'all'">
        No {{ tab === 'pending' ? 'pending' : 'past' }}
        {{
          kindFilter === 'user_question'
            ? 'questions'
            : kindFilter === 'suggestion'
              ? 'suggestions'
              : kindFilter === 'code_review'
                ? 'code reviews'
                : 'access or extension requests'
        }}
        right now.
      </template>
      <template v-else-if="tab === 'pending' && otherProjectsPendingCount > 0">
        Nothing pending in {{ app.activeProject?.name ?? 'this project' }} —
        {{ otherProjectsPendingCount }}
        {{ otherProjectsPendingCount === 1 ? 'item is' : 'items are' }} waiting in other projects.
      </template>
      <template v-else-if="tab === 'pending'">
        All caught up — nothing waiting for your approval.
      </template>
      <template v-else>No past approval decisions recorded yet.</template>
    </div>

    <TransitionGroup v-else name="ae-list" tag="div" class="approvals-list">
      <AeApprovalCard
        v-for="item in items"
        :key="item.id"
        :item="item"
        :default-expanded="item.id === focusedId"
        :class="{ 'approval-card--focused': item.id === focusedId }"
        :queued-command-id="queuedCommandForApproval(item.id)"
        @decide="handleDecide"
      />
    </TransitionGroup>
  </div>
</template>

<style scoped>
.approvals-view {
  display: flex;
  flex-direction: column;
  gap: 16px;
  max-width: 960px;
  width: 100%;
  margin: 0 auto;
}

.header-actions {
  display: flex;
  gap: 10px;
  flex-wrap: wrap;
  align-items: center;
}

.kind-filter-bar {
  display: flex;
  align-items: center;
  gap: 6px;
  flex-wrap: wrap;
}

@media (max-width: 760px) {
  .approvals-view {
    gap: 10px;
  }

  .inbox-proj-suffix,
  .demo-invoice-btn {
    display: none;
  }

  .header-actions {
    gap: 6px;
    flex-wrap: nowrap;
    width: 100%;
    justify-content: space-between;
  }

  .kind-filter-bar {
    flex-wrap: nowrap;
    overflow-x: auto;
    -webkit-overflow-scrolling: touch;
    scrollbar-width: none;
    padding-bottom: 2px;
  }

  .kind-filter-bar::-webkit-scrollbar {
    display: none;
  }

  .kind-pill {
    flex-shrink: 0;
    white-space: nowrap;
  }
}

.kind-pill {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  padding: 5px 12px;
  border-radius: var(--ae-radius-full);
  border: 1px solid var(--ae-border-subtle);
  background: var(--ae-bg-surface);
  color: var(--ae-text-secondary);
  font-size: 12.5px;
  font-weight: 550;
  cursor: pointer;
  transition: all var(--ae-duration-fast) ease;
}

.kind-pill:hover {
  border-color: var(--ae-border-default);
  color: var(--ae-text-primary);
  background: var(--ae-bg-surface-hover);
}

.kind-pill--active {
  background: var(--ae-accent-primary-soft);
  border-color: var(--ae-accent-border);
  color: var(--ae-accent-primary);
  font-weight: 600;
}

.tab-count {
  font-size: 10.5px;
  padding: 0 5px;
  border-radius: var(--ae-radius-full);
  background: var(--ae-bg-sunken);
  color: var(--ae-text-secondary);
}

.approvals-list {
  display: flex;
  flex-direction: column;
  gap: 14px;
  max-width: 100%;
}

.approval-card--focused {
  box-shadow: 0 0 0 2px var(--ae-accent-primary, #3b82f6);
}

.other-projects-banner {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
  flex-wrap: wrap;
  padding: 10px 14px;
  border-radius: var(--ae-radius-md);
  border: 1px solid var(--ae-border-default);
  background: var(--ae-bg-surface);
  color: var(--ae-text-primary);
  font-size: 13px;
}
</style>
