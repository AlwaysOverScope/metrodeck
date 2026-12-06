<script setup lang="ts">
import { computed, ref, watch } from 'vue';
import { useAppStore } from '@/stores/app';

const app = useAppStore();
const deleting = ref(false);
const errorMsg = ref('');

const project = computed(() => app.projectToDelete);

const projectAgents = computed(() => {
  const pid = project.value?.id;
  if (!pid) return [];
  return app.agents.filter((a) => a.project_id === pid);
});

const workingAgentsCount = computed(
  () => projectAgents.value.filter((a) => a.status === 'working' || a.status === 'provisioning').length
);

const projectQueuedCount = computed(() =>
  projectAgents.value.reduce((acc, a) => acc + app.queuedCountForAgent(a.entity_id), 0)
);

const projectBrowserTabsCount = computed(() => {
  const pid = project.value?.id;
  if (!pid) return 0;
  return app.browserTabs.filter((t) => t.project_id === pid).length;
});

const projectPendingApprovalsCount = computed(() => {
  const pid = project.value?.id;
  if (!pid) return 0;
  const agentSet = new Set(projectAgents.value.map((a) => a.entity_id));
  return app.approvals.filter(
    (a) =>
      a.status === 'pending' &&
      (a.project_id === pid || (a.requester_entity_id ? agentSet.has(a.requester_entity_id) : false))
  ).length;
});

const projectResourcesCount = computed(() => project.value?.resources?.length ?? 0);

watch(project, () => {
  errorMsg.value = '';
  deleting.value = false;
});

function close() {
  if (deleting.value) return;
  app.cancelDeleteProject();
}

async function confirmDelete() {
  const target = project.value;
  if (!target || deleting.value) return;
  deleting.value = true;
  errorMsg.value = '';
  try {
    await app.deleteProject(target.id);
    app.cancelDeleteProject();
  } catch (err) {
    errorMsg.value = err instanceof Error ? err.message : String(err);
  } finally {
    deleting.value = false;
  }
}
</script>

<template>
  <Teleport to="body">
    <div
      v-if="project"
      class="del-proj-backdrop"
      role="dialog"
      aria-modal="true"
      aria-labelledby="del-proj-title"
      @click.self="close"
      @keydown.esc="close"
    >
      <div class="del-proj-card">
        <div class="del-proj-head">
          <div class="del-proj-icon" aria-hidden="true">
            <svg viewBox="0 0 18 18" width="16" height="16" fill="none">
              <path
                d="M3.5 5h11M6.8 5V3.6c0-.4.3-.8.8-.8h2.8c.4 0 .8.3.8.8V5M5 5l.7 9.4c0 .5.4.8.9.8h4.8c.5 0 .9-.3.9-.8L13 5"
                stroke="currentColor"
                stroke-width="1.45"
                stroke-linecap="round"
                stroke-linejoin="round"
              />
            </svg>
          </div>
          <div class="del-proj-head-copy">
            <h3 id="del-proj-title" class="del-proj-title">
              Delete "{{ project.name }}"?
            </h3>
            <div class="del-proj-id mono">{{ project.id }}</div>
          </div>
        </div>

        <p class="del-proj-desc">
          MetroDeck will cleanly shut down and close every active resource for this project before
          removing it so no zombie processes, terminals, or background watchers remain.
        </p>

        <div class="del-proj-summary">
          <div class="del-proj-row">
            <span>Agent sessions &amp; tmux processes</span>
            <span class="mono">
              {{ projectAgents.length }}
              <template v-if="workingAgentsCount > 0">
                ({{ workingAgentsCount }} working)
              </template>
            </span>
          </div>
          <div class="del-proj-row">
            <span>Queued prompts &amp; watchers</span>
            <span class="mono">{{ projectQueuedCount }} queued</span>
          </div>
          <div class="del-proj-row">
            <span>VM / SSH terminals &amp; remote envs</span>
            <span class="mono">All project terminals closed</span>
          </div>
          <div class="del-proj-row">
            <span>Browser preview tabs</span>
            <span class="mono">{{ projectBrowserTabsCount }} open</span>
          </div>
          <div class="del-proj-row">
            <span>Pending approvals &amp; questions</span>
            <span class="mono">{{ projectPendingApprovalsCount }} pending</span>
          </div>
          <div v-if="projectResourcesCount > 0" class="del-proj-row">
            <span>Linked resource references</span>
            <span class="mono">{{ projectResourcesCount }} unlinked</span>
          </div>
        </div>

        <div class="del-proj-safe-note">
          Local workspace &amp; Git repository files on disk
          <template v-if="project.workspace_seed">
            (<code class="mono">{{ project.workspace_seed }}</code>)
          </template>
          are preserved and will not be deleted.
        </div>

        <div v-if="errorMsg" class="del-proj-error">
          {{ errorMsg }}
        </div>

        <div class="del-proj-actions">
          <button
            type="button"
            class="ae-btn ae-btn--ghost"
            :disabled="deleting"
            @click="close"
          >
            Cancel
          </button>
          <button
            type="button"
            class="ae-btn ae-btn--danger"
            :disabled="deleting"
            @click="confirmDelete"
          >
            {{ deleting ? 'Closing resources & deleting…' : 'Delete Project & Close All Resources' }}
          </button>
        </div>
      </div>
    </div>
  </Teleport>
</template>

<style scoped>
.del-proj-backdrop {
  position: fixed;
  inset: 0;
  z-index: 280;
  display: flex;
  align-items: center;
  justify-content: center;
  padding: 20px;
  background: rgba(6, 8, 12, 0.72);
  backdrop-filter: blur(8px);
}

.del-proj-card {
  width: min(468px, 100%);
  background: var(--ae-bg-elevated);
  border: 1px solid var(--ae-border-default);
  border-radius: var(--ae-radius-lg);
  padding: 20px;
  box-shadow: var(--ae-shadow-popover);
  display: flex;
  flex-direction: column;
  gap: 14px;
}

.del-proj-head {
  display: flex;
  align-items: flex-start;
  gap: 11px;
}

.del-proj-icon {
  width: 34px;
  height: 34px;
  border-radius: var(--ae-radius-md);
  background: var(--ae-rose-bg);
  color: var(--ae-rose-fg);
  border: 1px solid color-mix(in srgb, var(--ae-rose-fg) 25%, transparent);
  display: inline-flex;
  align-items: center;
  justify-content: center;
  flex-shrink: 0;
}

.del-proj-head-copy {
  min-width: 0;
  flex: 1;
}

.del-proj-title {
  margin: 0;
  font-size: 14.5px;
  font-weight: 600;
  color: var(--ae-text-primary);
  word-break: break-word;
}

.del-proj-id {
  margin-top: 2px;
  font-size: 11px;
  color: var(--ae-text-muted);
}

.del-proj-desc {
  margin: 0;
  font-size: 12.5px;
  line-height: 1.5;
  color: var(--ae-text-secondary);
}

.del-proj-summary {
  border: 1px solid var(--ae-border-subtle);
  border-radius: var(--ae-radius-md);
  background: var(--ae-bg-sunken);
  padding: 10px 12px;
  display: flex;
  flex-direction: column;
  gap: 7px;
}

.del-proj-row {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
  font-size: 12px;
  color: var(--ae-text-secondary);
}

.del-proj-row > .mono {
  color: var(--ae-text-primary);
  font-size: 11.5px;
}

.del-proj-safe-note {
  font-size: 11.5px;
  line-height: 1.45;
  color: var(--ae-text-muted);
}

.del-proj-error {
  padding: 8px 10px;
  border-radius: var(--ae-radius-sm);
  background: var(--ae-rose-bg);
  color: var(--ae-rose-fg);
  font-size: 12px;
}

.del-proj-actions {
  display: flex;
  align-items: center;
  justify-content: flex-end;
  gap: 8px;
  margin-top: 2px;
}
</style>
