<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, onMounted, reactive, ref } from 'vue';
import { useRouter } from 'vue-router';
import { useAppStore } from '@/stores/app';
import { useSettingsStore } from '@/stores/settings';
import { isAndroidNativeApp, triggerHaptic } from '@/services/androidBridge';
import type { ClawtreeStatus, Project } from '@/types/protocol';
import AeProjectGitFields, {
  buildProjectGitSetup,
  createDefaultGitFormState,
  type ProjectGitFormState,
} from '@/components/AeProjectGitFields.vue';

const app = useAppStore();
const settings = useSettingsStore();
const router = useRouter();

const activeProject = computed(() => app.activeProject);
const isTouchMobile =
  isAndroidNativeApp() ||
  (typeof window !== 'undefined' && window.matchMedia?.('(pointer: coarse)').matches);

function selectProjectTab(projectId: string) {
  if (renamingProjectId.value === projectId) return;
  if (activeProject.value?.id !== projectId) {
    app.setActiveProject(projectId);
    if (isTouchMobile) triggerHaptic('tick');
  }
}

// Projects sorted by persisted tab order (unknown/new projects appear at the end)
const orderedProjects = computed<Project[]>(() => {
  const order = settings.projectTabOrder;
  if (!order.length) return app.projects;
  const rank = new Map<string, number>();
  order.forEach((id, i) => rank.set(id, i));
  return [...app.projects].sort((a, b) => {
    const ra = rank.has(a.id) ? rank.get(a.id)! : Number.MAX_SAFE_INTEGER;
    const rb = rank.has(b.id) ? rank.get(b.id)! : Number.MAX_SAFE_INTEGER;
    if (ra !== rb) return ra - rb;
    return 0;
  });
});

// Active favorites intersected with existing projects
const favoriteSet = computed(() => {
  const validIds = new Set(app.projects.map((p) => p.id));
  const set = new Set<string>();
  for (const id of settings.favoriteProjectIds) {
    if (validIds.has(id)) set.add(id);
  }
  return set;
});

const hasFavoriteFilter = computed(() => favoriteSet.value.size > 0);

// Tabs shown in the bar: all projects if no favorites chosen yet; otherwise only favorites +
// the currently active project (shown temporarily if not favorited so you never lose context).
const tabBarProjects = computed<Project[]>(() => {
  if (!hasFavoriteFilter.value) return orderedProjects.value;
  const favs = orderedProjects.value.filter((p) => favoriteSet.value.has(p.id));
  const cur = activeProject.value;
  if (cur && !favoriteSet.value.has(cur.id)) {
    return [...favs, cur];
  }
  return favs;
});

function isTemporaryTab(projectId: string): boolean {
  return hasFavoriteFilter.value && !favoriteSet.value.has(projectId);
}

function isPinnedInTabBar(projectId: string): boolean {
  return !hasFavoriteFilter.value || favoriteSet.value.has(projectId);
}

function toggleStarFromList(projectId: string) {
  settings.toggleFavoriteProject(projectId);
}

function toggleTabPinFromMenu(project: Project) {
  closeTabContextMenu();
  if (favoriteSet.value.has(project.id)) {
    settings.toggleFavoriteProject(project.id);
  } else if (!hasFavoriteFilter.value) {
    // Currently showing all projects: seed all OTHER projects as favorites so just this one is hidden
    const allIds = orderedProjects.value.map((p) => p.id);
    settings.toggleFavoriteProject(project.id, allIds);
  } else {
    settings.toggleFavoriteProject(project.id);
  }
}

function showAllProjectsInTabBar() {
  settings.setFavoriteProjectIds([]);
}

// --------------------------------------------------------------------------
// Project List + Favoriting Popover
// --------------------------------------------------------------------------
const projectListOpen = ref(false);
const projectSearch = ref('');
const projectListFilter = ref<'all' | 'favorites'>('all');
const projectListBtnEl = ref<HTMLButtonElement | null>(null);
const projectSearchInputEl = ref<HTMLInputElement | null>(null);
const projectListCoords = ref<{ left: number; top: number }>({ left: 10, top: 76 });

const filteredListProjects = computed<Project[]>(() => {
  const q = projectSearch.value.trim().toLowerCase();
  const base = orderedProjects.value.filter((p) => {
    if (projectListFilter.value === 'favorites' && !favoriteSet.value.has(p.id)) {
      return false;
    }
    if (!q) return true;
    return (
      p.name.toLowerCase().includes(q) ||
      p.id.toLowerCase().includes(q) ||
      (p.description || '').toLowerCase().includes(q)
    );
  });
  // Sort favorited projects first when viewing All
  if (projectListFilter.value === 'all' && favoriteSet.value.size > 0) {
    return [...base].sort((a, b) => {
      const fa = favoriteSet.value.has(a.id) ? 0 : 1;
      const fb = favoriteSet.value.has(b.id) ? 0 : 1;
      return fa - fb;
    });
  }
  return base;
});

function toggleProjectList() {
  closeTabContextMenu();
  if (projectListOpen.value) {
    projectListOpen.value = false;
    return;
  }
  const rect = projectListBtnEl.value?.getBoundingClientRect();
  if (rect) {
    const vw = typeof window !== 'undefined' ? window.innerWidth : 1280;
    const width = 312;
    projectListCoords.value = {
      left: Math.max(8, Math.min(rect.left, vw - width - 8)),
      top: Math.round(rect.bottom + 6),
    };
  }
  projectSearch.value = '';
  projectListOpen.value = true;
  void nextTick(() => {
    projectSearchInputEl.value?.focus();
  });
}

function closeProjectList() {
  projectListOpen.value = false;
}

function selectProjectFromList(project: Project) {
  app.setActiveProject(project.id);
  closeProjectList();
}

function projectTabStatus(projectId: string): ClawtreeStatus | null {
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

function dotClass(status: ClawtreeStatus): string {
  if (status === 'needs_input') return 'sdot--amber';
  if (status === 'working') return 'sdot--blue';
  if (status === 'waiting_on_subagents') return 'sdot--violet';
  return 'sdot--idle';
}

// --------------------------------------------------------------------------
// Inline Double-Click / Context-Menu Rename
// --------------------------------------------------------------------------
const renamingProjectId = ref<string | null>(null);
const renameDraft = ref('');
const renameInputEl = ref<HTMLInputElement | HTMLInputElement[] | null>(null);
let renameFinalized = false;

function getRenameInput(): HTMLInputElement | null {
  if (!renameInputEl.value) return null;
  return Array.isArray(renameInputEl.value) ? renameInputEl.value[0] ?? null : renameInputEl.value;
}

function startInlineRename(project: Project) {
  closeTabContextMenu();
  renamingProjectId.value = project.id;
  renameDraft.value = project.name;
  renameFinalized = false;
  void nextTick(() => {
    const el = getRenameInput();
    if (el) {
      el.focus();
      el.select();
    }
  });
}

function cancelInlineRename() {
  renameFinalized = true;
  renamingProjectId.value = null;
  renameDraft.value = '';
}

async function commitInlineRename(project: Project) {
  if (renameFinalized || renamingProjectId.value !== project.id) return;
  renameFinalized = true;
  const nextName = renameDraft.value.trim();
  renamingProjectId.value = null;
  renameDraft.value = '';
  if (!nextName || nextName === project.name) return;
  try {
    await app.updateProject(project.id, { name: nextName });
  } catch (err) {
    app.addToast('danger', 'Failed to rename project', err instanceof Error ? err.message : String(err));
  }
}

// --------------------------------------------------------------------------
// Drag-and-Drop Tab Reordering
// --------------------------------------------------------------------------
const draggingProjectId = ref<string | null>(null);
const dragOverProjectId = ref<string | null>(null);
const dragOverSide = ref<'left' | 'right'>('left');

function onTabDragStart(ev: DragEvent, projectId: string) {
  if (renamingProjectId.value) {
    ev.preventDefault();
    return;
  }
  closeTabContextMenu();
  draggingProjectId.value = projectId;
  if (ev.dataTransfer) {
    ev.dataTransfer.effectAllowed = 'move';
    ev.dataTransfer.setData('text/plain', projectId);
  }
}

function onTabDragOver(ev: DragEvent, targetId: string) {
  if (!draggingProjectId.value || draggingProjectId.value === targetId) {
    dragOverProjectId.value = null;
    return;
  }
  ev.preventDefault();
  if (ev.dataTransfer) {
    ev.dataTransfer.dropEffect = 'move';
  }
  const el = ev.currentTarget as HTMLElement | null;
  if (el) {
    const rect = el.getBoundingClientRect();
    dragOverSide.value = ev.clientX < rect.left + rect.width / 2 ? 'left' : 'right';
  }
  dragOverProjectId.value = targetId;
}

function onTabDragLeave(ev: DragEvent, targetId: string) {
  const el = ev.currentTarget as HTMLElement | null;
  if (el && ev.relatedTarget instanceof Node && el.contains(ev.relatedTarget)) {
    return;
  }
  if (dragOverProjectId.value === targetId) {
    dragOverProjectId.value = null;
  }
}

function onTabDrop(ev: DragEvent, targetId: string) {
  ev.preventDefault();
  const sourceId = draggingProjectId.value || ev.dataTransfer?.getData('text/plain') || null;
  const side = dragOverSide.value;
  onTabDragEnd();
  if (!sourceId || sourceId === targetId) return;

  const ids = orderedProjects.value.map((p) => p.id);
  const fromIdx = ids.indexOf(sourceId);
  const targetIdx = ids.indexOf(targetId);
  if (fromIdx === -1 || targetIdx === -1) return;

  ids.splice(fromIdx, 1);
  const nextTargetIdx = ids.indexOf(targetId);
  const insertIdx = side === 'right' ? nextTargetIdx + 1 : nextTargetIdx;
  ids.splice(insertIdx, 0, sourceId);
  settings.setProjectTabOrder(ids);
}

function onTabDragEnd() {
  draggingProjectId.value = null;
  dragOverProjectId.value = null;
}

function moveProjectTab(projectId: string, delta: -1 | 1) {
  const ids = orderedProjects.value.map((p) => p.id);
  const idx = ids.indexOf(projectId);
  if (idx === -1) return;
  const targetIdx = idx + delta;
  if (targetIdx < 0 || targetIdx >= ids.length) return;
  const [moved] = ids.splice(idx, 1);
  ids.splice(targetIdx, 0, moved);
  settings.setProjectTabOrder(ids);
  closeTabContextMenu();
}

// --------------------------------------------------------------------------
// Right-Click Project Tab Context Menu
// --------------------------------------------------------------------------
const tabCtxMenu = ref<{
  open: boolean;
  x: number;
  y: number;
  project: Project | null;
}>({
  open: false,
  x: 0,
  y: 0,
  project: null,
});

const tabCtxIndex = computed(() => {
  if (!tabCtxMenu.value.project) return -1;
  return tabBarProjects.value.findIndex((p) => p.id === tabCtxMenu.value.project?.id);
});

function openTabContextMenu(ev: MouseEvent, project: Project) {
  const menuWidth = 216;
  const menuHeight = 256;
  const vw = typeof window !== 'undefined' ? window.innerWidth : 1280;
  const vh = typeof window !== 'undefined' ? window.innerHeight : 720;
  const x = Math.max(8, Math.min(ev.clientX, vw - menuWidth - 8));
  const y = Math.max(8, Math.min(ev.clientY, vh - menuHeight - 8));
  tabCtxMenu.value = { open: true, x, y, project };
}

function closeTabContextMenu() {
  if (tabCtxMenu.value.open) {
    tabCtxMenu.value = { open: false, x: 0, y: 0, project: null };
  }
}

function openProjectInfoFromMenu(project: Project) {
  app.setActiveProject(project.id);
  closeTabContextMenu();
  void router.push('/project-info');
}

function openProjectWorkspaceFromMenu(project: Project) {
  app.setActiveProject(project.id);
  closeTabContextMenu();
  void router.push('/');
}

async function copyProjectIdFromMenu(project: Project) {
  closeTabContextMenu();
  try {
    await navigator.clipboard.writeText(project.id);
    app.addToast('success', 'Copied Project ID', project.id);
  } catch {
    app.addToast('info', 'Project ID', project.id);
  }
}

function onGlobalPointerDown(ev: MouseEvent) {
  const target = ev.target as HTMLElement | null;
  if (tabCtxMenu.value.open && !target?.closest('.ptab-ctx-menu')) {
    closeTabContextMenu();
  }
  if (
    projectListOpen.value &&
    !target?.closest('.plist-popover') &&
    !target?.closest('.plist-trigger')
  ) {
    closeProjectList();
  }
}

function onGlobalKeyDown(ev: KeyboardEvent) {
  if (ev.key === 'Escape') {
    if (showProjectModal.value) showProjectModal.value = false;
    if (tabCtxMenu.value.open) closeTabContextMenu();
    if (projectListOpen.value) closeProjectList();
  }
}

onMounted(() => {
  window.addEventListener('pointerdown', onGlobalPointerDown);
  window.addEventListener('keydown', onGlobalKeyDown);
  window.addEventListener('blur', closeTabContextMenu);
  window.addEventListener('blur', closeProjectList);
});

onBeforeUnmount(() => {
  window.removeEventListener('pointerdown', onGlobalPointerDown);
  window.removeEventListener('keydown', onGlobalKeyDown);
  window.removeEventListener('blur', closeTabContextMenu);
  window.removeEventListener('blur', closeProjectList);
});

// New Project Modal (accessible from any screen under Work)
const showProjectModal = ref(false);
const creatingProject = ref(false);
const createProjectError = ref<string | null>(null);
const projectForm = reactive({
  name: '',
  description: '',
});
const projectGitForm = ref<ProjectGitFormState>(createDefaultGitFormState('none'));

function openNewProjectModal() {
  closeTabContextMenu();
  closeProjectList();
  projectForm.name = '';
  projectForm.description = '';
  projectGitForm.value = createDefaultGitFormState('none');
  createProjectError.value = null;
  showProjectModal.value = true;
}

async function submitProject() {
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
    if (createdId && hasFavoriteFilter.value) {
      settings.setFavoriteProjectIds([...settings.favoriteProjectIds, createdId]);
    }
    showProjectModal.value = false;
  } catch (err) {
    createProjectError.value = err instanceof Error ? err.message : String(err);
  } finally {
    creatingProject.value = false;
  }
}
</script>

<template>
  <div class="project-tabbar" role="tablist" aria-label="Projects">
    <!-- Left: Project List & Favoriting Switcher -->
    <button
      ref="projectListBtnEl"
      type="button"
      class="plist-trigger"
      :class="{ 'plist-trigger--open': projectListOpen }"
      :aria-expanded="projectListOpen"
      title="All projects & tab bar favorites"
      @click="toggleProjectList"
    >
      <svg viewBox="0 0 16 16" width="13" height="13" fill="none" aria-hidden="true">
        <rect x="2" y="2.5" width="4.8" height="4.5" rx="1.1" stroke="currentColor" stroke-width="1.35" />
        <rect x="9.2" y="2.5" width="4.8" height="4.5" rx="1.1" stroke="currentColor" stroke-width="1.35" />
        <rect x="2" y="9" width="4.8" height="4.5" rx="1.1" stroke="currentColor" stroke-width="1.35" />
        <rect x="9.2" y="9" width="4.8" height="4.5" rx="1.1" stroke="currentColor" stroke-width="1.35" />
      </svg>
      <span class="plist-trigger__label">Projects</span>
      <span v-if="app.projects.length > 0" class="plist-trigger__count mono">
        <template v-if="hasFavoriteFilter">{{ favoriteSet.size }}/{{ app.projects.length }}</template>
        <template v-else>{{ app.projects.length }}</template>
      </span>
      <svg viewBox="0 0 12 12" width="10" height="10" fill="none" class="plist-trigger__chev" aria-hidden="true">
        <path d="M3 4.5 6 7.5 9 4.5" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round" />
      </svg>
    </button>

    <div class="project-tabbar__tabs">
      <button
        v-for="p in tabBarProjects"
        :key="p.id"
        type="button"
        role="tab"
        class="chrome-tab"
        :class="{
          'chrome-tab--active': activeProject?.id === p.id,
          'chrome-tab--temp': isTemporaryTab(p.id),
          'chrome-tab--dragging': draggingProjectId === p.id,
          'chrome-tab--drop-left': dragOverProjectId === p.id && dragOverSide === 'left',
          'chrome-tab--drop-right': dragOverProjectId === p.id && dragOverSide === 'right',
        }"
        :aria-selected="activeProject?.id === p.id"
        :draggable="!isTouchMobile && renamingProjectId !== p.id"
        :title="
          isTemporaryTab(p.id)
            ? `${p.name} (not favorited — click star to pin in tab bar)`
            : `${p.name} — double-click to rename, drag to reorder, right-click for actions`
        "
        @click="selectProjectTab(p.id)"
        @dblclick.stop="startInlineRename(p)"
        @contextmenu.prevent.stop="openTabContextMenu($event, p)"
        @dragstart="onTabDragStart($event, p.id)"
        @dragover="onTabDragOver($event, p.id)"
        @dragleave="onTabDragLeave($event, p.id)"
        @drop="onTabDrop($event, p.id)"
        @dragend="onTabDragEnd"
      >
        <span
          v-if="projectTabStatus(p.id)"
          class="sdot"
          :class="dotClass(projectTabStatus(p.id)!)"
        />
        <input
          v-if="renamingProjectId === p.id"
          ref="renameInputEl"
          v-model="renameDraft"
          type="text"
          class="chrome-tab__rename-input"
          aria-label="Rename project"
          @click.stop
          @dblclick.stop
          @keydown.enter.prevent="commitInlineRename(p)"
          @keydown.esc.prevent="cancelInlineRename"
          @blur="commitInlineRename(p)"
        />
        <span v-else class="chrome-tab__name">{{ p.name }}</span>
        <span
          v-if="renamingProjectId !== p.id && isTemporaryTab(p.id)"
          class="chrome-tab__pin"
          role="button"
          tabindex="0"
          title="Favorite to keep in tab bar"
          aria-label="Favorite to keep in tab bar"
          @click.stop="toggleStarFromList(p.id)"
          @keydown.enter.stop.prevent="toggleStarFromList(p.id)"
        >
          ☆
        </span>
        <span v-if="renamingProjectId !== p.id && projectSessionCount(p.id) > 0" class="chrome-tab__count mono">
          {{ projectSessionCount(p.id) }}
        </span>
      </button>

      <button
        type="button"
        class="chrome-tab-add"
        title="New Project"
        aria-label="New Project"
        @click="openNewProjectModal"
      >
        +
      </button>

      <span v-if="app.projects.length === 0" class="tabbar-empty muted">
        No projects yet — click + to create one
      </span>
    </div>

    <!-- Project List + Favoriting Popover -->
    <Teleport to="body">
      <div
        v-if="projectListOpen"
        class="plist-popover"
        role="dialog"
        aria-label="Projects list"
        :style="{ left: `${projectListCoords.left}px`, top: `${projectListCoords.top}px` }"
      >
        <div class="plist-top">
          <input
            ref="projectSearchInputEl"
            v-model="projectSearch"
            type="text"
            class="plist-search"
            placeholder="Filter projects…"
            aria-label="Filter projects"
          />
          <div class="plist-filters">
            <button
              type="button"
              class="plist-filter-btn"
              :class="{ 'plist-filter-btn--active': projectListFilter === 'all' }"
              @click="projectListFilter = 'all'"
            >
              All ({{ app.projects.length }})
            </button>
            <button
              type="button"
              class="plist-filter-btn"
              :class="{ 'plist-filter-btn--active': projectListFilter === 'favorites' }"
              @click="projectListFilter = 'favorites'"
            >
              ★ Favorites ({{ favoriteSet.size }})
            </button>
            <button
              v-if="hasFavoriteFilter"
              type="button"
              class="plist-reset-btn"
              title="Show all projects in the tab bar"
              @click="showAllProjectsInTabBar"
            >
              Show all
            </button>
          </div>
        </div>

        <div class="plist-body">
          <div
            v-for="p in filteredListProjects"
            :key="p.id"
            class="plist-row"
            :class="{ 'plist-row--active': activeProject?.id === p.id }"
            @click="selectProjectFromList(p)"
          >
            <button
              type="button"
              class="plist-star"
              :class="{ 'plist-star--on': favoriteSet.has(p.id) }"
              :title="favoriteSet.has(p.id) ? 'Unfavorite (remove from tab bar)' : 'Favorite (pin in tab bar)'"
              :aria-label="favoriteSet.has(p.id) ? `Unfavorite ${p.name}` : `Favorite ${p.name}`"
              :aria-pressed="favoriteSet.has(p.id)"
              @click.stop="toggleStarFromList(p.id)"
            >
              {{ favoriteSet.has(p.id) ? '★' : '☆' }}
            </button>
            <span
              v-if="projectTabStatus(p.id)"
              class="sdot"
              :class="dotClass(projectTabStatus(p.id)!)"
            />
            <span class="plist-row__name">{{ p.name }}</span>
            <span v-if="projectSessionCount(p.id) > 0" class="plist-row__count mono">
              {{ projectSessionCount(p.id) }}
            </span>
          </div>

          <div v-if="filteredListProjects.length === 0" class="plist-empty">
            {{
              projectListFilter === 'favorites'
                ? 'No favorites yet — click ☆ on any project to pin it to the tab bar.'
                : 'No matching projects.'
            }}
          </div>
        </div>

        <div class="plist-foot">
          <span class="plist-hint">
            {{ hasFavoriteFilter ? '★ pinned to tab bar' : 'Star projects to curate tab bar' }}
          </span>
          <button type="button" class="plist-new-btn" @click="openNewProjectModal">
            + New
          </button>
        </div>
      </div>
    </Teleport>

    <!-- Right-Click Project Tab Context Menu -->
    <Teleport to="body">
      <div
        v-if="tabCtxMenu.open && tabCtxMenu.project"
        class="ptab-ctx-menu"
        role="menu"
        :style="{ left: `${tabCtxMenu.x}px`, top: `${tabCtxMenu.y}px` }"
        @contextmenu.prevent
      >
        <div class="ptab-ctx-head">
          <div class="ptab-ctx-title">{{ tabCtxMenu.project.name }}</div>
          <div class="ptab-ctx-sub mono">{{ tabCtxMenu.project.id }}</div>
        </div>
        <div class="ptab-ctx-sep" />
        <button
          type="button"
          class="ptab-ctx-item"
          role="menuitem"
          @click="toggleTabPinFromMenu(tabCtxMenu.project)"
        >
          <span style="width: 13px; text-align: center; font-size: 13px; color: var(--ae-amber-fg, #fbbf24)">
            {{ isPinnedInTabBar(tabCtxMenu.project.id) ? '★' : '☆' }}
          </span>
          <span>
            {{ isPinnedInTabBar(tabCtxMenu.project.id) ? 'Remove from Tab Bar' : 'Pin to Tab Bar' }}
          </span>
        </button>
        <button
          type="button"
          class="ptab-ctx-item"
          role="menuitem"
          @click="startInlineRename(tabCtxMenu.project)"
        >
          <svg viewBox="0 0 16 16" width="13" height="13" fill="none" aria-hidden="true">
            <path d="M11.3 2.5a1.5 1.5 0 0 1 2.2 2.1l-7.2 7.3-3 .8.8-3 7.2-7.2Z" stroke="currentColor" stroke-width="1.35" stroke-linejoin="round" />
          </svg>
          <span>Rename Project</span>
        </button>
        <button
          type="button"
          class="ptab-ctx-item"
          role="menuitem"
          @click="openProjectInfoFromMenu(tabCtxMenu.project)"
        >
          <svg viewBox="0 0 16 16" width="13" height="13" fill="none" aria-hidden="true">
            <circle cx="8" cy="8" r="6" stroke="currentColor" stroke-width="1.35" />
            <path d="M8 7.2v3.6M8 5.2h.01" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" />
          </svg>
          <span>Project Info</span>
        </button>
        <button
          type="button"
          class="ptab-ctx-item"
          role="menuitem"
          @click="openProjectWorkspaceFromMenu(tabCtxMenu.project)"
        >
          <svg viewBox="0 0 16 16" width="13" height="13" fill="none" aria-hidden="true">
            <rect x="2.2" y="2.5" width="11.6" height="11" rx="2" stroke="currentColor" stroke-width="1.35" />
            <path d="M6 2.5v11" stroke="currentColor" stroke-width="1.35" />
          </svg>
          <span>Open Workspace</span>
        </button>
        <button
          type="button"
          class="ptab-ctx-item"
          role="menuitem"
          @click="copyProjectIdFromMenu(tabCtxMenu.project)"
        >
          <svg viewBox="0 0 16 16" width="13" height="13" fill="none" aria-hidden="true">
            <rect x="5.5" y="5.5" width="8" height="8" rx="1.4" stroke="currentColor" stroke-width="1.3" />
            <path d="M10.5 5.5V3.9A1.4 1.4 0 0 0 9.1 2.5H3.9A1.4 1.4 0 0 0 2.5 3.9v5.2a1.4 1.4 0 0 0 1.4 1.4h1.6" stroke="currentColor" stroke-width="1.3" />
          </svg>
          <span>Copy Project ID</span>
        </button>
        <div class="ptab-ctx-sep" />
        <button
          type="button"
          class="ptab-ctx-item"
          role="menuitem"
          :disabled="tabCtxIndex <= 0"
          @click="moveProjectTab(tabCtxMenu.project.id, -1)"
        >
          <svg viewBox="0 0 16 16" width="13" height="13" fill="none" aria-hidden="true">
            <path d="M10 3.5L5.5 8 10 12.5" stroke="currentColor" stroke-width="1.45" stroke-linecap="round" stroke-linejoin="round" />
          </svg>
          <span>Move Left</span>
        </button>
        <button
          type="button"
          class="ptab-ctx-item"
          role="menuitem"
          :disabled="tabCtxIndex === -1 || tabCtxIndex >= tabBarProjects.length - 1"
          @click="moveProjectTab(tabCtxMenu.project.id, 1)"
        >
          <svg viewBox="0 0 16 16" width="13" height="13" fill="none" aria-hidden="true">
            <path d="M6 3.5L10.5 8 6 12.5" stroke="currentColor" stroke-width="1.45" stroke-linecap="round" stroke-linejoin="round" />
          </svg>
          <span>Move Right</span>
        </button>
        <div class="ptab-ctx-sep" />
        <button
          type="button"
          class="ptab-ctx-item"
          role="menuitem"
          @click="openNewProjectModal"
        >
          <svg viewBox="0 0 16 16" width="13" height="13" fill="none" aria-hidden="true">
            <path d="M8 3.2v9.6M3.2 8h9.6" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" />
          </svg>
          <span>New Project…</span>
        </button>
      </div>
    </Teleport>

    <!-- New Project Modal (with GitHub / GitLab / Local Git Hookup) -->
    <Teleport to="body">
      <Transition name="ae-modal">
        <div v-if="showProjectModal" class="ae-scrim" @click.self="showProjectModal = false">
          <form class="ae-modal project-modal-wide" @submit.prevent="submitProject">
            <div class="ae-section-header">
              <h2 style="margin: 0; font-size: 16px; font-weight: 650">New Project</h2>
              <button
                type="button"
                class="ae-icon-btn"
                aria-label="Close"
                @click="showProjectModal = false"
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

              <div v-if="createProjectError" class="git-err-box">{{ createProjectError }}</div>

              <div style="display: flex; justify-content: flex-end; gap: 8px">
                <button type="button" class="ae-btn" @click="showProjectModal = false">Cancel</button>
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
  </div>
</template>

<style scoped>
.project-tabbar {
  height: 36px;
  min-height: 36px;
  background: var(--ae-bg-chrome);
  border-bottom: 1px solid var(--ae-border-subtle);
  display: flex;
  align-items: flex-end;
  justify-content: flex-start;
  padding: 4px 10px 0 8px;
  gap: 6px;
  flex-shrink: 0;
}

.plist-trigger {
  height: 26px;
  margin-bottom: 4px;
  padding: 0 8px;
  border-radius: 6px;
  border: 1px solid var(--ae-border-subtle);
  background: var(--ae-bg-surface);
  color: var(--ae-text-secondary);
  font-size: 11.5px;
  font-weight: 550;
  display: inline-flex;
  align-items: center;
  gap: 6px;
  cursor: pointer;
  flex-shrink: 0;
  transition: all var(--ae-duration-fast) ease;
}

.plist-trigger:hover,
.plist-trigger--open {
  background: var(--ae-bg-hover);
  border-color: var(--ae-border-default);
  color: var(--ae-text-primary);
}

.plist-trigger__count {
  font-size: 10.5px;
  color: var(--ae-text-muted);
}

.plist-trigger__chev {
  opacity: 0.7;
  transition: transform 140ms ease;
}

.plist-trigger--open .plist-trigger__chev {
  transform: rotate(180deg);
}

.chrome-tab--temp {
  border-style: dashed;
  border-color: var(--ae-border-subtle);
}

.chrome-tab--temp .chrome-tab__name {
  font-style: italic;
}

.chrome-tab__pin {
  font-size: 12px;
  line-height: 1;
  color: var(--ae-text-muted);
  padding: 0 2px;
  border-radius: 4px;
  transition: color 120ms ease, transform 120ms ease;
}

.chrome-tab__pin:hover {
  color: var(--ae-amber-fg, #fbbf24);
  transform: scale(1.15);
}

.project-tabbar__tabs {
  display: flex;
  align-items: flex-end;
  gap: 2px;
  min-width: 0;
  flex: 1;
  overflow-x: auto;
  -webkit-overflow-scrolling: touch;
  scrollbar-width: none;
}

@media (max-width: 768px) {
  .project-tabbar {
    height: 40px;
    min-height: 40px;
    padding: 4px 8px 0 8px;
  }

  .plist-trigger {
    height: 30px;
    padding: 0 7px;
  }

  .plist-trigger__label {
    display: none;
  }

  .chrome-tab {
    height: 35px;
    padding: 0 13px;
    font-size: 13px;
  }

  .chrome-tab-add {
    width: 32px;
    height: 32px;
  }
}

.project-tabbar__tabs::-webkit-scrollbar {
  display: none;
}

.chrome-tab {
  position: relative;
  height: 31px;
  max-width: 215px;
  min-width: 96px;
  padding: 0 12px;
  border: 1px solid transparent;
  border-bottom: none;
  border-radius: 8px 8px 0 0;
  background: transparent;
  color: var(--ae-text-secondary);
  font-size: 12px;
  font-weight: 500;
  display: inline-flex;
  align-items: center;
  gap: 7px;
  cursor: pointer;
  flex-shrink: 0;
  transition:
    background-color var(--ae-duration-fast) var(--ae-ease-standard),
    color var(--ae-duration-fast) var(--ae-ease-standard);
}

.chrome-tab:hover:not(.chrome-tab--active) {
  background: var(--ae-bg-hover);
  color: var(--ae-text-primary);
}

.chrome-tab--active {
  background: var(--ae-bg-canvas);
  border-color: var(--ae-border-subtle);
  color: var(--ae-text-primary);
  font-weight: 600;
  margin-bottom: -1px;
  padding-bottom: 1px;
}

.chrome-tab--dragging {
  opacity: 0.42;
}

.chrome-tab--drop-left::before,
.chrome-tab--drop-right::after {
  content: '';
  position: absolute;
  top: 5px;
  bottom: 5px;
  width: 2.5px;
  border-radius: 2px;
  background: var(--ae-accent-primary);
  pointer-events: none;
  z-index: 4;
}

.chrome-tab--drop-left::before {
  left: -2px;
}

.chrome-tab--drop-right::after {
  right: -2px;
}

.chrome-tab__rename-input {
  width: 132px;
  max-width: 170px;
  height: 21px;
  padding: 0 6px;
  border-radius: 4px;
  border: 1px solid var(--ae-accent-primary);
  background: var(--ae-bg-canvas);
  color: var(--ae-text-primary);
  font-size: 12px;
  font-weight: 550;
  font-family: inherit;
  outline: none;
}

.chrome-tab__name {
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.chrome-tab__count {
  font-size: 10px;
  padding: 0 5px;
  border-radius: 99px;
  background: var(--ae-bg-sunken);
  color: var(--ae-text-muted);
}

.chrome-tab-add {
  width: 26px;
  height: 26px;
  margin: 0 0 3px 4px;
  border-radius: 6px;
  border: 1px solid transparent;
  background: transparent;
  color: var(--ae-text-muted);
  font-size: 16px;
  line-height: 1;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  cursor: pointer;
  flex-shrink: 0;
  transition: all var(--ae-duration-fast) ease;
}

.chrome-tab-add:hover {
  background: var(--ae-bg-hover);
  color: var(--ae-text-primary);
}

.tabbar-empty {
  font-size: 11.5px;
  margin: 0 0 7px 6px;
  white-space: nowrap;
}

.sdot {
  width: 7px;
  height: 7px;
  border-radius: 99px;
  flex-shrink: 0;
}

.sdot--blue { background: var(--ae-accent-primary); }
.sdot--amber { background: var(--ae-amber-fg); }
.sdot--violet { background: var(--ae-violet-fg); }
.sdot--idle { background: var(--ae-text-muted); }

.project-modal-wide {
  max-width: 600px;
}

.git-err-box {
  padding: 9px 12px;
  border-radius: var(--ae-radius-sm);
  background: var(--ae-rose-bg);
  border: 1px solid var(--ae-rose-border);
  color: var(--ae-rose-fg);
  font-size: 12px;
}
</style>

<style>
.ptab-ctx-menu {
  position: fixed;
  z-index: 1200;
  min-width: 204px;
  max-width: 250px;
  padding: 5px;
  border-radius: 9px;
  background: var(--ae-bg-elevated, var(--ae-bg-surface));
  border: 1px solid var(--ae-border-default);
  box-shadow: var(--ae-shadow-popover, 0 12px 32px rgba(0, 0, 0, 0.42));
  display: flex;
  flex-direction: column;
  gap: 2px;
  user-select: none;
}

.ptab-ctx-head {
  padding: 6px 9px 5px;
  display: flex;
  flex-direction: column;
  gap: 2px;
}

.ptab-ctx-title {
  font-size: 12px;
  font-weight: 650;
  color: var(--ae-text-primary);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.ptab-ctx-sub {
  font-size: 10.5px;
  color: var(--ae-text-muted);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.ptab-ctx-sep {
  height: 1px;
  margin: 3px 4px;
  background: var(--ae-border-subtle);
}

.ptab-ctx-item {
  width: 100%;
  border: none;
  background: transparent;
  color: var(--ae-text-primary);
  font-size: 12.5px;
  font-weight: 500;
  font-family: inherit;
  padding: 6px 9px;
  border-radius: 6px;
  display: flex;
  align-items: center;
  gap: 8px;
  text-align: left;
  cursor: pointer;
  transition: background-color 110ms ease, color 110ms ease;
}

.ptab-ctx-item:hover:not(:disabled) {
  background: var(--ae-bg-hover);
}

.ptab-ctx-item:disabled {
  opacity: 0.4;
  cursor: not-allowed;
}

/* Project List + Favoriting Popover (teleported to body) */
.plist-popover {
  position: fixed;
  z-index: 1180;
  width: min(312px, calc(100vw - 16px));
  max-height: min(440px, calc(100vh - 100px));
  border-radius: 11px;
  background: var(--ae-bg-elevated, var(--ae-bg-surface));
  border: 1px solid var(--ae-border-default);
  box-shadow: var(--ae-shadow-popover, 0 16px 40px rgba(0, 0, 0, 0.45));
  display: flex;
  flex-direction: column;
  overflow: hidden;
}

.plist-top {
  padding: 9px 9px 7px;
  display: flex;
  flex-direction: column;
  gap: 7px;
  border-bottom: 1px solid var(--ae-border-subtle);
}

.plist-search {
  width: 100%;
  height: 30px;
  padding: 0 9px;
  border-radius: 7px;
  border: 1px solid var(--ae-border-subtle);
  background: var(--ae-bg-base, var(--ae-bg-canvas));
  color: var(--ae-text-primary);
  font-size: 12.5px;
  font-family: inherit;
  outline: none;
}

.plist-search:focus {
  border-color: var(--ae-accent-primary);
}

.plist-filters {
  display: flex;
  align-items: center;
  gap: 4px;
}

.plist-filter-btn {
  padding: 3px 8px;
  border-radius: 6px;
  border: 1px solid transparent;
  background: transparent;
  color: var(--ae-text-muted);
  font-size: 11.5px;
  font-weight: 550;
  cursor: pointer;
}

.plist-filter-btn:hover {
  color: var(--ae-text-primary);
  background: var(--ae-bg-hover);
}

.plist-filter-btn--active {
  color: var(--ae-text-primary);
  background: var(--ae-bg-hover);
  border-color: var(--ae-border-subtle);
}

.plist-reset-btn {
  margin-left: auto;
  padding: 3px 7px;
  border: none;
  border-radius: 6px;
  background: transparent;
  color: var(--ae-accent-primary);
  font-size: 11px;
  font-weight: 550;
  cursor: pointer;
}

.plist-reset-btn:hover {
  text-decoration: underline;
}

.plist-body {
  flex: 1;
  overflow-y: auto;
  padding: 5px;
  display: flex;
  flex-direction: column;
  gap: 2px;
}

.plist-row {
  display: flex;
  align-items: center;
  gap: 7px;
  padding: 6px 8px;
  border-radius: 7px;
  cursor: pointer;
  color: var(--ae-text-secondary);
  font-size: 12.5px;
  transition: background 110ms ease, color 110ms ease;
}

.plist-row:hover {
  background: var(--ae-bg-hover);
  color: var(--ae-text-primary);
}

.plist-row--active {
  background: var(--ae-accent-soft, rgba(59, 130, 246, 0.14));
  color: var(--ae-text-primary);
  font-weight: 600;
}

.plist-star {
  width: 22px;
  height: 22px;
  padding: 0;
  border: none;
  border-radius: 5px;
  background: transparent;
  color: var(--ae-text-muted);
  font-size: 14px;
  line-height: 1;
  display: grid;
  place-items: center;
  cursor: pointer;
  flex-shrink: 0;
  transition: color 120ms ease, transform 120ms ease, background 120ms ease;
}

.plist-star:hover {
  background: rgba(251, 191, 36, 0.12);
  color: var(--ae-amber-fg, #fbbf24);
  transform: scale(1.1);
}

.plist-star--on {
  color: var(--ae-amber-fg, #fbbf24);
}

.plist-row__name {
  flex: 1;
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.plist-row__count {
  font-size: 10.5px;
  padding: 1px 6px;
  border-radius: 99px;
  background: var(--ae-bg-sunken);
  color: var(--ae-text-muted);
}

.plist-empty {
  padding: 16px 12px;
  text-align: center;
  font-size: 12px;
  color: var(--ae-text-muted);
  line-height: 1.45;
}

.plist-foot {
  padding: 7px 10px;
  border-top: 1px solid var(--ae-border-subtle);
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
}

.plist-hint {
  font-size: 11px;
  color: var(--ae-text-muted);
}

.plist-new-btn {
  padding: 4px 9px;
  border-radius: 6px;
  border: 1px solid var(--ae-border-subtle);
  background: var(--ae-bg-surface);
  color: var(--ae-text-primary);
  font-size: 11.5px;
  font-weight: 600;
  cursor: pointer;
}

.plist-new-btn:hover {
  background: var(--ae-bg-hover);
}
</style>
