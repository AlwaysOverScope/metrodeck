<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, reactive, ref } from 'vue';
import { useRouter } from 'vue-router';
import { useAppStore } from '@/stores/app';
import { useSettingsStore } from '@/stores/settings';
import { triggerHaptic } from '@/services/androidBridge';
import type { ClawtreeStatus, Project } from '@/types/protocol';
import AeBrandLogo from '@/components/AeBrandLogo.vue';
import AeProjectGitFields, {
  buildProjectGitSetup,
  createDefaultGitFormState,
  type ProjectGitFormState,
} from '@/components/AeProjectGitFields.vue';

const props = defineProps<{
  area: 'dashboard' | 'work' | 'specflow' | 'config';
}>();

const emit = defineEmits<{
  (e: 'toggle-brand-mode'): void;
}>();

const app = useAppStore();
const settings = useSettingsStore();
const router = useRouter();

// Calm by default when live & synced; surface status pill whenever offline/reconnecting or holding queued items
const showStatusPill = computed(() => app.outbox.length > 0 || app.syncState !== 'live_sse');

const syncTone = computed(() => {
  if (
    settings.simulatedOffline ||
    (typeof navigator !== 'undefined' && navigator.onLine === false) ||
    app.syncState === 'offline'
  ) {
    return { color: 'var(--ae-text-muted)', label: 'Offline', cls: 'sync-chip--offline' };
  }
  if (app.isCloudSyncMode) {
    return { color: 'var(--ae-accent-primary)', label: 'Cloud', cls: 'sync-chip--cloud' };
  }
  switch (app.syncState) {
    case 'live_sse':
      return { color: 'var(--ae-emerald-fg)', label: 'Live', cls: 'sync-chip--live' };
    case 'syncing':
      return { color: 'var(--ae-accent-primary)', label: 'Syncing', cls: 'sync-chip--sync' };
    case 'reconnecting':
    case 'ambiguous_retry':
      return { color: 'var(--ae-amber-fg)', label: 'Retry', cls: 'sync-chip--warn' };
    default:
      return { color: 'var(--ae-text-muted)', label: 'Offline', cls: 'sync-chip--offline' };
  }
});

const activeProject = computed(() => app.activeProject);

// Projects sorted by persisted order
const orderedProjects = computed<Project[]>(() => {
  const order = settings.projectTabOrder;
  if (!order.length) return app.projects;
  const rank = new Map<string, number>();
  order.forEach((id, i) => rank.set(id, i));
  return [...app.projects].sort((a, b) => {
    const ra = rank.has(a.id) ? rank.get(a.id)! : Number.MAX_SAFE_INTEGER;
    const rb = rank.has(b.id) ? rank.get(b.id)! : Number.MAX_SAFE_INTEGER;
    return ra - rb;
  });
});

const favoriteSet = computed(() => {
  const validIds = new Set(app.projects.map((p) => p.id));
  const set = new Set<string>();
  for (const id of settings.favoriteProjectIds) {
    if (validIds.has(id)) set.add(id);
  }
  return set;
});

const favoriteProjects = computed<Project[]>(() =>
  orderedProjects.value.filter((p) => favoriteSet.value.has(p.id))
);

const otherProjects = computed<Project[]>(() =>
  orderedProjects.value.filter((p) => !favoriteSet.value.has(p.id))
);

// Favorites pinned on top, then remaining projects
const modalProjects = computed<Project[]>(() => [
  ...favoriteProjects.value,
  ...otherProjects.value,
]);

function projectStatus(projectId: string): ClawtreeStatus | null {
  const projAgents = app.agents.filter((a) => a.project_id === projectId);
  if (projAgents.length === 0) return null;
  if (projAgents.some((a) => a.status === 'needs_input' || a.status === 'error')) {
    return 'needs_input';
  }
  if (projAgents.some((a) => a.status === 'working' || a.status === 'provisioning')) {
    return 'working';
  }
  if (projAgents.some((a) => a.status === 'waiting_on_subagents')) {
    return 'waiting_on_subagents';
  }
  return 'idle';
}

function projectSessionCount(projectId: string): number {
  return app.agents.filter((a) => a.project_id === projectId).length;
}

function projectNotification(projectId: string) {
  return app.getProjectNotificationSummary(projectId);
}

const totalNotifiedCount = computed(() => app.sessionNotificationAlerts.length);

function dotClass(status: ClawtreeStatus): string {
  if (status === 'needs_input') return 'mproj-dot--amber';
  if (status === 'working') return 'mproj-dot--blue';
  if (status === 'waiting_on_subagents') return 'mproj-dot--working-pale';
  return 'mproj-dot--idle';
}

// ---------------------------------------------------------------------------
// Top-right Project Button: Swipe left/right -> switchToLastProject(), Tap -> Modal
// ---------------------------------------------------------------------------
const projectModalOpen = ref(false);
const projectBtnEl = ref<HTMLButtonElement | null>(null);
let swipeStartX = 0;
let swipeStartY = 0;
let suppressNextBtnClick = false;
let projectSwipeRafId: number | null = null;
let pendingProjectSwipeX = 0;

function setProjectBtnTransform(x: number, animate: boolean) {
  const el = projectBtnEl.value;
  if (!el) return;
  if (!animate && x === 0) {
    el.style.transition = '';
    el.style.transform = '';
    el.style.willChange = '';
    return;
  }
  el.style.willChange = 'transform';
  el.style.transition = animate ? 'transform 180ms cubic-bezier(0.22, 1, 0.36, 1)' : 'none';
  el.style.transform = `translate3d(${x}px, 0, 0)`;
}

function onProjectBtnTouchStart(ev: TouchEvent) {
  const t = ev.touches[0];
  if (!t) return;
  swipeStartX = t.clientX;
  swipeStartY = t.clientY;
  suppressNextBtnClick = false;
  if (projectSwipeRafId !== null) {
    cancelAnimationFrame(projectSwipeRafId);
    projectSwipeRafId = null;
  }
  setProjectBtnTransform(0, false);
}

function onProjectBtnTouchMove(ev: TouchEvent) {
  const t = ev.touches[0];
  if (!t) return;
  const dx = t.clientX - swipeStartX;
  const dy = t.clientY - swipeStartY;
  if (Math.abs(dx) > 8 && Math.abs(dx) > Math.abs(dy)) {
    pendingProjectSwipeX = Math.max(-22, Math.min(22, dx * 0.45));
    if (projectSwipeRafId === null) {
      projectSwipeRafId = requestAnimationFrame(() => {
        projectSwipeRafId = null;
        setProjectBtnTransform(pendingProjectSwipeX, false);
      });
    }
  }
}

function onProjectBtnTouchCancel() {
  if (projectSwipeRafId !== null) {
    cancelAnimationFrame(projectSwipeRafId);
    projectSwipeRafId = null;
  }
  setProjectBtnTransform(0, true);
}

function onProjectBtnTouchEnd(ev: TouchEvent) {
  const t = ev.changedTouches[0];
  if (projectSwipeRafId !== null) {
    cancelAnimationFrame(projectSwipeRafId);
    projectSwipeRafId = null;
  }
  setProjectBtnTransform(0, true);
  if (!t) return;
  const dx = t.clientX - swipeStartX;
  const dy = t.clientY - swipeStartY;
  if (Math.abs(dx) > 36 && Math.abs(dx) > Math.abs(dy)) {
    suppressNextBtnClick = true;
    if (app.switchToLastProject()) {
      triggerHaptic('tick');
    }
  }
}

function onProjectBtnClick() {
  if (suppressNextBtnClick) {
    suppressNextBtnClick = false;
    return;
  }
  triggerHaptic('tick');
  reorderingProjectId.value = null;
  isDraggingReorder.value = false;
  projectModalOpen.value = true;
}

function closeProjectModal() {
  clearLongPressTimer();
  reorderingProjectId.value = null;
  isDraggingReorder.value = false;
  projectModalOpen.value = false;
}

function selectProject(projectId: string) {
  if (suppressRowClick) {
    suppressRowClick = false;
    return;
  }
  if (reorderingProjectId.value) {
    reorderingProjectId.value = null;
    isDraggingReorder.value = false;
    return;
  }
  if (activeProject.value?.id !== projectId) {
    app.setActiveProject(projectId);
    triggerHaptic('tick');
  }
  closeProjectModal();
}

function toggleFavorite(projectId: string) {
  triggerHaptic('tick');
  settings.toggleFavoriteProject(projectId);
}

// ---------------------------------------------------------------------------
// Long-Press (~350ms) to Reorder Projects (Touch Drag + Up/Down Controls)
// ---------------------------------------------------------------------------
const reorderingProjectId = ref<string | null>(null);
const isDraggingReorder = ref(false);
const modalListEl = ref<HTMLElement | null>(null);
let longPressTimer: ReturnType<typeof setTimeout> | null = null;
let pressStartX = 0;
let pressStartY = 0;
let suppressRowClick = false;

function clearLongPressTimer() {
  if (longPressTimer) {
    clearTimeout(longPressTimer);
    longPressTimer = null;
  }
}

function onRowTouchStart(ev: TouchEvent, projectId: string) {
  const t = ev.touches[0];
  if (!t) return;
  clearLongPressTimer();
  pressStartX = t.clientX;
  pressStartY = t.clientY;
  suppressRowClick = false;

  if (reorderingProjectId.value === projectId) {
    isDraggingReorder.value = true;
    return;
  }

  longPressTimer = setTimeout(() => {
    longPressTimer = null;
    reorderingProjectId.value = projectId;
    isDraggingReorder.value = true;
    suppressRowClick = true;
    triggerHaptic('heavy');
  }, 350);
}

function onRowTouchMove(ev: TouchEvent) {
  const t = ev.touches[0];
  if (!t) return;

  if (!isDraggingReorder.value) {
    if (Math.hypot(t.clientX - pressStartX, t.clientY - pressStartY) > 10) {
      clearLongPressTimer();
    }
    return;
  }

  const draggedId = reorderingProjectId.value;
  if (!draggedId || !modalListEl.value) return;
  ev.preventDefault();

  const rows = Array.from(modalListEl.value.querySelectorAll<HTMLElement>('[data-project-id]'));
  const draggedFav = favoriteSet.value.has(draggedId);
  for (const rowEl of rows) {
    const targetId = rowEl.dataset.projectId;
    if (!targetId || targetId === draggedId) continue;
    // Keep favorites pinned in favorites group and non-favorites in non-favorites group
    if (favoriteSet.value.has(targetId) !== draggedFav) continue;
    const rect = rowEl.getBoundingClientRect();
    if (t.clientY >= rect.top && t.clientY <= rect.bottom) {
      reorderProjectBeforeOrAfter(draggedId, targetId);
      break;
    }
  }
}

function onRowTouchEnd() {
  clearLongPressTimer();
  isDraggingReorder.value = false;
}

function reorderProjectBeforeOrAfter(sourceId: string, targetId: string) {
  const ids = modalProjects.value.map((p) => p.id);
  const fromIdx = ids.indexOf(sourceId);
  const toIdx = ids.indexOf(targetId);
  if (fromIdx === -1 || toIdx === -1 || fromIdx === toIdx) return;
  ids.splice(fromIdx, 1);
  ids.splice(toIdx, 0, sourceId);
  settings.setProjectTabOrder(ids);
  triggerHaptic('tick');
}

function moveProjectInGroup(projectId: string, delta: -1 | 1) {
  const isFav = favoriteSet.value.has(projectId);
  const group = isFav ? favoriteProjects.value : otherProjects.value;
  const groupIds = group.map((p) => p.id);
  const idx = groupIds.indexOf(projectId);
  const nextIdx = idx + delta;
  if (idx === -1 || nextIdx < 0 || nextIdx >= groupIds.length) return;
  const [moved] = groupIds.splice(idx, 1);
  groupIds.splice(nextIdx, 0, moved);
  const fullOrder = isFav
    ? [...groupIds, ...otherProjects.value.map((p) => p.id)]
    : [...favoriteProjects.value.map((p) => p.id), ...groupIds];
  settings.setProjectTabOrder(fullOrder);
  triggerHaptic('tick');
}

function canMoveProject(projectId: string, delta: -1 | 1): boolean {
  const isFav = favoriteSet.value.has(projectId);
  const group = isFav ? favoriteProjects.value : otherProjects.value;
  const idx = group.findIndex((p) => p.id === projectId);
  const nextIdx = idx + delta;
  return idx !== -1 && nextIdx >= 0 && nextIdx < group.length;
}

// ---------------------------------------------------------------------------
// New Project Modal
// ---------------------------------------------------------------------------
const showNewProjectModal = ref(false);
const creatingProject = ref(false);
const createProjectError = ref<string | null>(null);
const projectForm = reactive({
  name: '',
  description: '',
});
const projectGitForm = ref<ProjectGitFormState>(createDefaultGitFormState('none'));

function openNewProjectModal() {
  triggerHaptic('click');
  closeProjectModal();
  projectForm.name = '';
  projectForm.description = '';
  projectGitForm.value = createDefaultGitFormState('none');
  createProjectError.value = null;
  showNewProjectModal.value = true;
}

async function submitNewProject() {
  if (!projectForm.name.trim() || creatingProject.value) return;
  creatingProject.value = true;
  createProjectError.value = null;
  try {
    const gitSetup = buildProjectGitSetup(projectGitForm.value);
    const created = await app.createProject({
      name: projectForm.name.trim(),
      description: projectForm.description.trim(),
      git: gitSetup,
    });
    const createdId = created && 'project' in created ? created.project?.id : null;
    if (createdId) {
      if (favoriteSet.value.size > 0 && !favoriteSet.value.has(createdId)) {
        settings.setFavoriteProjectIds([...settings.favoriteProjectIds, createdId]);
      }
      app.setActiveProject(createdId);
    }
    triggerHaptic('success');
    showNewProjectModal.value = false;
    closeProjectModal();
    if (router.currentRoute.value.path !== '/') {
      void router.push('/');
    }
  } catch (err) {
    triggerHaptic('deny');
    createProjectError.value = err instanceof Error ? err.message : String(err);
  } finally {
    creatingProject.value = false;
  }
}

function openOutbox() {
  triggerHaptic('tick');
  app.outboxDrawerOpen = true;
}

function flipMode() {
  triggerHaptic('tick');
  emit('toggle-brand-mode');
}

function onGlobalKeyDown(ev: KeyboardEvent) {
  if (ev.key !== 'Escape') return;
  if (showNewProjectModal.value) {
    showNewProjectModal.value = false;
    return;
  }
  if (projectModalOpen.value) {
    closeProjectModal();
  }
}

onMounted(() => {
  window.addEventListener('keydown', onGlobalKeyDown);
});

onBeforeUnmount(() => {
  clearLongPressTimer();
  window.removeEventListener('keydown', onGlobalKeyDown);
});
</script>

<template>
  <header class="mobile-topbar">
    <div class="mobile-topbar__inner">
      <button
        type="button"
        class="mobile-brand"
        title="Cycle Work / SpecFlow / Dashboard"
        @click="flipMode"
      >
        <span class="mobile-brand__icon" aria-hidden="true">
          <AeBrandLogo :size="19" />
        </span>
        <span class="mobile-brand__text">
          <span class="mobile-brand__title">METRODECK</span>
          <span class="mobile-brand__sep">/</span>
          <span class="mobile-brand__mode">
            {{
              props.area === 'dashboard'
                ? 'Dashboard'
                : props.area === 'specflow'
                  ? 'SpecFlow'
                  : props.area === 'config'
                    ? 'Config'
                    : 'Work'
            }}
          </span>
        </span>
        <svg class="mobile-brand__swap" viewBox="0 0 14 14" width="12" height="12" fill="none" aria-hidden="true">
          <path d="M2.5 4.5h9M9 2.2 11.5 4.5 9 6.8M11.5 9.5h-9M5 7.2 2.5 9.5 5 11.8" stroke="currentColor" stroke-width="1.3" stroke-linecap="round" stroke-linejoin="round" />
        </svg>
      </button>

      <div class="mobile-topbar__spacer" />

      <!-- Outbox Chip (only shown when queued offline items exist) -->
      <button
        v-if="showStatusPill"
        type="button"
        class="sync-chip"
        :class="syncTone.cls"
        @click="openOutbox"
      >
        <span class="sync-dot" :style="{ background: syncTone.color }" aria-hidden="true" />
        <span v-if="app.outbox.length > 0" class="sync-count mono">{{ app.outbox.length }}</span>
      </button>

      <!-- Top-Right Project Selector Button (Swipe to switch to last project, Tap for modal) -->
      <button
        ref="projectBtnEl"
        type="button"
        class="mobile-project-btn"
        :title="activeProject ? `${activeProject.name} — tap to switch, swipe to return to last project` : 'Select Project'"
        aria-haspopup="dialog"
        :aria-expanded="projectModalOpen"
        @touchstart.passive="onProjectBtnTouchStart"
        @touchmove.passive="onProjectBtnTouchMove"
        @touchend="onProjectBtnTouchEnd"
        @touchcancel="onProjectBtnTouchCancel"
        @click="onProjectBtnClick"
      >
        <span
          v-if="activeProject && projectStatus(activeProject.id)"
          class="mproj-dot"
          :class="dotClass(projectStatus(activeProject.id)!)"
          aria-hidden="true"
        />
        <span class="mobile-project-btn__name">
          {{ activeProject?.name || 'Projects' }}
        </span>
        <span
          v-if="totalNotifiedCount > 0"
          class="mproj-notified mono"
          aria-hidden="true"
        >
          <svg viewBox="0 0 14 14" width="10" height="10" fill="none" aria-hidden="true">
            <path
              d="M7 1.8a3.2 3.2 0 0 0-3.2 3.2v1.7c0 .6-.2 1.2-.6 1.7l-.5.6h8.6l-.5-.6a2.6 2.6 0 0 1-.6-1.7V5A3.2 3.2 0 0 0 7 1.8Z"
              stroke="currentColor"
              stroke-width="1.4"
              stroke-linejoin="round"
            />
            <path d="M5.6 10.7a1.5 1.5 0 0 0 2.8 0" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" />
          </svg>
          <span>{{ totalNotifiedCount }}</span>
        </span>
        <svg class="mobile-project-btn__chev" viewBox="0 0 12 12" width="11" height="11" fill="none" aria-hidden="true">
          <path d="M3 4.5 6 7.5 9 4.5" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round" />
        </svg>
      </button>
    </div>
  </header>

  <!-- Centered Project Switcher Modal -->
  <Teleport to="body">
    <div
      v-if="projectModalOpen"
      class="ae-modal-backdrop mobile-project-modal-backdrop"
      @click.self="closeProjectModal"
    >
      <div class="mobile-project-modal" role="dialog" aria-label="Switch Project">
        <div class="mpm-header">
          <div class="mpm-header__text">
            <h2 class="mpm-title">Projects</h2>
            <p class="mpm-sub">
              {{
                reorderingProjectId
                  ? 'Drag or tap arrows to reorder'
                  : 'Hold a project to reorder · Swipe button for last project'
              }}
            </p>
          </div>
          <button
            v-if="reorderingProjectId"
            type="button"
            class="ae-btn ae-btn--sm ae-btn--primary"
            @click="reorderingProjectId = null"
          >
            Done
          </button>
          <button
            v-else
            type="button"
            class="ae-icon-btn"
            aria-label="Close"
            @click="closeProjectModal"
          >
            <svg viewBox="0 0 16 16" width="14" height="14" fill="none">
              <path d="M4 4l8 8M12 4l-8 8" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" />
            </svg>
          </button>
        </div>

        <div ref="modalListEl" class="mpm-list">
          <div v-if="favoriteProjects.length > 0" class="mpm-group-label">Favorites</div>
          <div
            v-for="p in favoriteProjects"
            :key="p.id"
            :data-project-id="p.id"
            class="mpm-row"
            :class="{
              'mpm-row--active': activeProject?.id === p.id,
              'mpm-row--reordering': reorderingProjectId === p.id,
            }"
            @touchstart="onRowTouchStart($event, p.id)"
            @touchmove="onRowTouchMove"
            @touchend="onRowTouchEnd"
            @touchcancel="onRowTouchEnd"
            @contextmenu.prevent="reorderingProjectId = p.id"
            @click="selectProject(p.id)"
          >
            <button
              type="button"
              class="mpm-star mpm-star--on"
              :aria-label="`Unfavorite ${p.name}`"
              :aria-pressed="true"
              @touchstart.stop
              @click.stop="toggleFavorite(p.id)"
            >
              <svg viewBox="0 0 16 16" width="15" height="15" fill="currentColor" aria-hidden="true">
                <path d="M8 1.6l1.9 3.9 4.3.6-3.1 3 .7 4.3L8 11.4 4.2 13.4l.7-4.3-3.1-3 4.3-.6L8 1.6Z" />
              </svg>
            </button>

            <span
              v-if="projectStatus(p.id)"
              class="mproj-dot"
              :class="dotClass(projectStatus(p.id)!)"
              aria-hidden="true"
            />
            <span class="mpm-row__name">{{ p.name }}</span>

            <span
              v-if="reorderingProjectId !== p.id && projectNotification(p.id)"
              class="mproj-notified mono"
              :class="`mproj-notified--${projectNotification(p.id)!.tone}`"
              :title="projectNotification(p.id)!.tooltip"
            >
              <svg viewBox="0 0 14 14" width="10" height="10" fill="none" aria-hidden="true">
                <path
                  d="M7 1.8a3.2 3.2 0 0 0-3.2 3.2v1.7c0 .6-.2 1.2-.6 1.7l-.5.6h8.6l-.5-.6a2.6 2.6 0 0 1-.6-1.7V5A3.2 3.2 0 0 0 7 1.8Z"
                  stroke="currentColor"
                  stroke-width="1.4"
                  stroke-linejoin="round"
                />
                <path d="M5.6 10.7a1.5 1.5 0 0 0 2.8 0" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" />
              </svg>
              <span v-if="projectNotification(p.id)!.count > 1">{{ projectNotification(p.id)!.count }}</span>
            </span>

            <span
              v-if="reorderingProjectId !== p.id && projectSessionCount(p.id) > 0"
              class="mpm-row__count mono"
            >
              {{ projectSessionCount(p.id) }}
            </span>

            <div v-if="reorderingProjectId === p.id" class="mpm-reorder-ctrls" @click.stop @touchstart.stop>
              <button
                type="button"
                class="mpm-move-btn"
                aria-label="Move up"
                :disabled="!canMoveProject(p.id, -1)"
                @click="moveProjectInGroup(p.id, -1)"
              >
                <svg viewBox="0 0 16 16" width="13" height="13" fill="none">
                  <path d="M4 10l4-4 4 4" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round" />
                </svg>
              </button>
              <button
                type="button"
                class="mpm-move-btn"
                aria-label="Move down"
                :disabled="!canMoveProject(p.id, 1)"
                @click="moveProjectInGroup(p.id, 1)"
              >
                <svg viewBox="0 0 16 16" width="13" height="13" fill="none">
                  <path d="M4 6l4 4 4-4" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round" />
                </svg>
              </button>
            </div>
          </div>

          <div
            v-if="favoriteProjects.length > 0 && otherProjects.length > 0"
            class="mpm-group-label"
          >
            All Projects
          </div>

          <div
            v-for="p in otherProjects"
            :key="p.id"
            :data-project-id="p.id"
            class="mpm-row"
            :class="{
              'mpm-row--active': activeProject?.id === p.id,
              'mpm-row--reordering': reorderingProjectId === p.id,
            }"
            @touchstart="onRowTouchStart($event, p.id)"
            @touchmove="onRowTouchMove"
            @touchend="onRowTouchEnd"
            @touchcancel="onRowTouchEnd"
            @contextmenu.prevent="reorderingProjectId = p.id"
            @click="selectProject(p.id)"
          >
            <button
              type="button"
              class="mpm-star"
              :aria-label="`Favorite ${p.name}`"
              :aria-pressed="false"
              @touchstart.stop
              @click.stop="toggleFavorite(p.id)"
            >
              <svg viewBox="0 0 16 16" width="15" height="15" fill="none" aria-hidden="true">
                <path
                  d="M8 1.8l1.8 3.7 4.1.6-3 2.9.7 4.1L8 11.2 4.4 13.1l.7-4.1-3-2.9 4.1-.6L8 1.8Z"
                  stroke="currentColor"
                  stroke-width="1.35"
                  stroke-linejoin="round"
                />
              </svg>
            </button>

            <span
              v-if="projectStatus(p.id)"
              class="mproj-dot"
              :class="dotClass(projectStatus(p.id)!)"
              aria-hidden="true"
            />
            <span class="mpm-row__name">{{ p.name }}</span>

            <span
              v-if="reorderingProjectId !== p.id && projectNotification(p.id)"
              class="mproj-notified mono"
              :class="`mproj-notified--${projectNotification(p.id)!.tone}`"
              :title="projectNotification(p.id)!.tooltip"
            >
              <svg viewBox="0 0 14 14" width="10" height="10" fill="none" aria-hidden="true">
                <path
                  d="M7 1.8a3.2 3.2 0 0 0-3.2 3.2v1.7c0 .6-.2 1.2-.6 1.7l-.5.6h8.6l-.5-.6a2.6 2.6 0 0 1-.6-1.7V5A3.2 3.2 0 0 0 7 1.8Z"
                  stroke="currentColor"
                  stroke-width="1.4"
                  stroke-linejoin="round"
                />
                <path d="M5.6 10.7a1.5 1.5 0 0 0 2.8 0" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" />
              </svg>
              <span v-if="projectNotification(p.id)!.count > 1">{{ projectNotification(p.id)!.count }}</span>
            </span>

            <span
              v-if="reorderingProjectId !== p.id && projectSessionCount(p.id) > 0"
              class="mpm-row__count mono"
            >
              {{ projectSessionCount(p.id) }}
            </span>

            <div v-if="reorderingProjectId === p.id" class="mpm-reorder-ctrls" @click.stop @touchstart.stop>
              <button
                type="button"
                class="mpm-move-btn"
                aria-label="Move up"
                :disabled="!canMoveProject(p.id, -1)"
                @click="moveProjectInGroup(p.id, -1)"
              >
                <svg viewBox="0 0 16 16" width="13" height="13" fill="none">
                  <path d="M4 10l4-4 4 4" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round" />
                </svg>
              </button>
              <button
                type="button"
                class="mpm-move-btn"
                aria-label="Move down"
                :disabled="!canMoveProject(p.id, 1)"
                @click="moveProjectInGroup(p.id, 1)"
              >
                <svg viewBox="0 0 16 16" width="13" height="13" fill="none">
                  <path d="M4 6l4 4 4-4" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round" />
                </svg>
              </button>
            </div>
          </div>

          <div v-if="modalProjects.length === 0" class="mpm-empty">
            No projects yet. Create your first project below.
          </div>
        </div>

        <div class="mpm-footer">
          <button
            type="button"
            class="ae-btn ae-btn--primary mpm-new-btn"
            @click="openNewProjectModal"
          >
            + New Project
          </button>
        </div>
      </div>
    </div>
  </Teleport>

  <!-- New Project Modal -->
  <Teleport to="body">
    <Transition name="ae-modal">
      <div v-if="showNewProjectModal" class="ae-scrim" @click.self="showNewProjectModal = false">
        <form class="ae-modal mpm-create-modal" @submit.prevent="submitNewProject">
          <div class="ae-section-header">
            <h2 style="margin: 0; font-size: 16px; font-weight: 650">New Project</h2>
            <button
              type="button"
              class="ae-icon-btn"
              aria-label="Close"
              @click="showNewProjectModal = false"
            >
              <svg viewBox="0 0 16 16" width="14" height="14" fill="none">
                <path d="M4 4l8 8M12 4l-8 8" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" />
              </svg>
            </button>
          </div>
          <div style="display: flex; flex-direction: column; gap: 12px">
            <div class="ae-field">
              <label class="ae-label">Project Name</label>
              <input
                v-model="projectForm.name"
                type="text"
                class="ae-input"
                placeholder="e.g. MetroDeck"
                required
              />
            </div>
            <div class="ae-field">
              <label class="ae-label">Description (optional)</label>
              <textarea v-model="projectForm.description" class="ae-textarea" rows="2" />
            </div>

            <AeProjectGitFields
              v-model="projectGitForm"
              :project-name-hint="projectForm.name"
            />

            <div v-if="createProjectError" class="mpm-err-box">{{ createProjectError }}</div>

            <div style="display: flex; justify-content: flex-end; gap: 8px">
              <button type="button" class="ae-btn" @click="showNewProjectModal = false">Cancel</button>
              <button
                type="submit"
                class="ae-btn ae-btn--primary"
                :disabled="creatingProject"
              >
                {{
                  creatingProject
                    ? projectGitForm.mode === 'none'
                      ? 'Creating…'
                      : 'Setting up Git…'
                    : projectGitForm.mode === 'none'
                      ? 'Create'
                      : 'Create & Hook up Git'
                }}
              </button>
            </div>
          </div>
        </form>
      </div>
    </Transition>
  </Teleport>
</template>

<style scoped>
.mobile-topbar {
  background: var(--ae-bg-chrome);
  border-bottom: 1px solid var(--ae-border-subtle);
  padding-top: var(--ae-safe-top, env(safe-area-inset-top, 0px));
  flex-shrink: 0;
  z-index: 40;
  contain: layout style;
}

.mobile-topbar__inner {
  height: 50px;
  padding: 0 12px;
  display: flex;
  align-items: center;
  gap: 8px;
}

.mobile-topbar__spacer {
  flex: 1;
  min-width: 4px;
}

.mobile-brand {
  display: inline-flex;
  align-items: center;
  gap: 7px;
  height: 36px;
  padding: 0 10px;
  border-radius: 999px;
  border: 1px solid var(--ae-border-subtle);
  background: var(--ae-bg-surface);
  color: var(--ae-text-primary);
  cursor: pointer;
  flex-shrink: 0;
  min-width: 0;
}

.mobile-brand__swap {
  color: var(--ae-text-muted);
  flex-shrink: 0;
  opacity: 0.75;
}

.mobile-brand__icon {
  color: var(--ae-accent-primary);
  display: inline-flex;
}

.mobile-brand__text {
  display: inline-flex;
  align-items: center;
  gap: 4px;
}

.mobile-brand__title {
  font-weight: 700;
  font-size: 11.5px;
  letter-spacing: 0.04em;
}

.mobile-brand__sep {
  color: var(--ae-text-muted);
  font-size: 11px;
}

.mobile-brand__mode {
  font-size: 11px;
  color: var(--ae-accent-primary);
  font-weight: 600;
}

.sync-chip {
  height: 34px;
  padding: 0 9px;
  border-radius: 999px;
  border: 1px solid var(--ae-border-subtle);
  background: var(--ae-bg-surface);
  color: var(--ae-text-secondary);
  font-size: 11.5px;
  font-weight: 600;
  display: inline-flex;
  align-items: center;
  gap: 5px;
  cursor: pointer;
  flex-shrink: 0;
}

.sync-chip--cloud {
  background: var(--ae-cyan-bg);
  border-color: var(--ae-cyan-border);
  color: var(--ae-cyan-fg);
}

.sync-chip--warn {
  background: var(--ae-amber-bg);
  border-color: var(--ae-amber-border);
  color: var(--ae-amber-fg);
}

.sync-chip--offline {
  background: var(--ae-offline-bg);
  border-color: var(--ae-offline-border);
  color: var(--ae-offline-fg);
}

.sync-dot {
  width: 7px;
  height: 7px;
  border-radius: 999px;
}

.sync-count {
  min-width: 17px;
  height: 17px;
  padding: 0 4px;
  border-radius: 999px;
  background: var(--ae-amber-fg);
  color: #0b0d11;
  font-size: 10px;
  font-weight: 700;
  display: inline-flex;
  align-items: center;
  justify-content: center;
}

/* Top-Right Project Selector Button */
.mobile-project-btn {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  height: 36px;
  max-width: min(175px, 44vw);
  padding: 0 10px 0 11px;
  border-radius: 999px;
  border: 1px solid var(--ae-border-default);
  background: var(--ae-bg-surface);
  color: var(--ae-text-primary);
  font-size: 12px;
  font-weight: 600;
  cursor: pointer;
  flex-shrink: 1;
  min-width: 0;
  touch-action: pan-y;
  -webkit-tap-highlight-color: transparent;
  transition: border-color var(--ae-duration-fast) ease, background var(--ae-duration-fast) ease;
}

.mobile-project-btn:active {
  background: var(--ae-bg-hover);
  border-color: var(--ae-accent-border);
}

.mobile-project-btn__name {
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  min-width: 0;
}

.mobile-project-btn__chev {
  color: var(--ae-text-muted);
  flex-shrink: 0;
}

.mproj-dot {
  width: 7px;
  height: 7px;
  border-radius: 999px;
  flex-shrink: 0;
}

.mproj-dot--amber {
  background: var(--ae-amber-fg);
}

.mproj-dot--blue {
  background: var(--ae-accent-primary);
}

.mproj-dot--working-pale {
  background: var(--ae-working-pale);
  opacity: 0.78;
}

.mproj-dot--violet {
  background: var(--ae-violet-fg, #a78bfa);
}

.mproj-dot--idle {
  background: var(--ae-emerald-fg);
  opacity: 0.7;
}

/* Centered Project Modal */
.mobile-project-modal-backdrop {
  position: fixed;
  inset: 0;
  background: var(--ae-bg-overlay);
  backdrop-filter: blur(8px);
  -webkit-backdrop-filter: blur(8px);
  z-index: 95;
  display: flex;
  align-items: center;
  justify-content: center;
  padding: 20px 16px;
}

.mobile-project-modal {
  width: 100%;
  max-width: 396px;
  max-height: min(76vh, 580px);
  background: var(--ae-bg-elevated);
  border: 1px solid var(--ae-border-default);
  border-radius: var(--ae-radius-lg, 14px);
  box-shadow: var(--ae-shadow-popover);
  display: flex;
  flex-direction: column;
  overflow: hidden;
}

.mpm-header {
  display: flex;
  align-items: flex-start;
  justify-content: space-between;
  gap: 10px;
  padding: 14px 16px 12px;
  border-bottom: 1px solid var(--ae-border-subtle);
}

.mpm-header__text {
  min-width: 0;
}

.mpm-title {
  margin: 0;
  font-size: 15px;
  font-weight: 700;
  color: var(--ae-text-primary);
}

.mpm-sub {
  margin: 3px 0 0;
  font-size: 11px;
  color: var(--ae-text-muted);
  line-height: 1.35;
}

.mpm-list {
  flex: 1;
  min-height: 0;
  overflow-y: auto;
  -webkit-overflow-scrolling: touch;
  padding: 8px 10px;
  display: flex;
  flex-direction: column;
  gap: 4px;
}

.mpm-group-label {
  padding: 6px 8px 3px;
  font-size: 10.5px;
  font-weight: 700;
  text-transform: uppercase;
  letter-spacing: 0.07em;
  color: var(--ae-text-muted);
}

.mpm-row {
  display: flex;
  align-items: center;
  gap: 9px;
  min-height: 44px;
  padding: 8px 10px;
  border-radius: var(--ae-radius-md, 10px);
  border: 1px solid transparent;
  background: var(--ae-bg-surface);
  color: var(--ae-text-secondary);
  font-size: 13.5px;
  font-weight: 550;
  cursor: pointer;
  user-select: none;
  -webkit-user-select: none;
  transition: background 120ms ease, border-color 120ms ease, transform 120ms ease;
}

.mpm-row--active {
  background: var(--ae-accent-primary-soft);
  border-color: var(--ae-accent-border);
  color: var(--ae-text-primary);
  font-weight: 650;
}

.mpm-row--reordering {
  background: var(--ae-bg-hover);
  border-color: var(--ae-accent-primary);
  color: var(--ae-text-primary);
  transform: scale(1.01);
  box-shadow: 0 6px 18px rgba(0, 0, 0, 0.25);
}

.mpm-star {
  width: 34px;
  height: 34px;
  padding: 0;
  border: 0;
  border-radius: 7px;
  background: transparent;
  color: var(--ae-text-muted);
  display: inline-flex;
  align-items: center;
  justify-content: center;
  cursor: pointer;
  flex-shrink: 0;
}

.mpm-star--on {
  color: var(--ae-amber-fg);
}

.mpm-row__name {
  flex: 1;
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.mpm-row__count {
  font-size: 11px;
  padding: 2px 7px;
  border-radius: 999px;
  background: var(--ae-bg-sunken);
  color: var(--ae-text-muted);
  flex-shrink: 0;
}

.mpm-reorder-ctrls {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  flex-shrink: 0;
}

.mpm-move-btn {
  width: 34px;
  height: 34px;
  border-radius: 7px;
  border: 1px solid var(--ae-border-default);
  background: var(--ae-bg-elevated);
  color: var(--ae-text-primary);
  display: inline-flex;
  align-items: center;
  justify-content: center;
  cursor: pointer;
}

.mpm-move-btn:disabled {
  opacity: 0.35;
  cursor: not-allowed;
}

.mpm-empty {
  padding: 22px 12px;
  text-align: center;
  font-size: 12.5px;
  color: var(--ae-text-muted);
}

.mpm-footer {
  padding: 12px 14px;
  border-top: 1px solid var(--ae-border-subtle);
  background: var(--ae-bg-chrome);
}

.mpm-new-btn {
  width: 100%;
  min-height: 42px;
  justify-content: center;
  font-weight: 650;
}

.mpm-create-modal {
  max-width: min(560px, calc(100vw - 24px));
  max-height: 88vh;
  overflow-y: auto;
}

.mpm-err-box {
  padding: 8px 10px;
  border-radius: 8px;
  background: var(--ae-rose-bg);
  border: 1px solid var(--ae-rose-border);
  color: var(--ae-rose-fg);
  font-size: 12px;
}

.mproj-notified {
  display: inline-flex;
  align-items: center;
  gap: 3px;
  padding: 1px 5px;
  border-radius: 99px;
  font-size: 9.5px;
  font-weight: 700;
  line-height: 1.25;
  flex-shrink: 0;
  border: 1px solid var(--ae-emerald-border);
  background: var(--ae-emerald-bg);
  color: var(--ae-emerald-fg);
}

.mproj-notified--amber {
  border-color: var(--ae-amber-border);
  background: var(--ae-amber-bg);
  color: var(--ae-amber-fg);
}

.mproj-notified--rose {
  border-color: var(--ae-rose-border);
  background: var(--ae-rose-bg);
  color: var(--ae-rose-fg);
}

.mproj-notified--cyan {
  border-color: var(--ae-cyan-border);
  background: var(--ae-cyan-bg);
  color: var(--ae-cyan-fg);
}

@media (max-width: 400px) {
  .mobile-topbar__inner {
    padding: 0 8px;
    gap: 6px;
  }

  .mobile-brand {
    padding: 0 8px;
    gap: 5px;
  }

  .mobile-brand__title,
  .mobile-brand__sep {
    display: none;
  }

  .mobile-project-btn {
    max-width: min(195px, 54vw);
  }
}
</style>
