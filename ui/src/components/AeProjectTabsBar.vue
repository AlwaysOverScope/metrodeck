<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, onMounted, reactive, ref } from 'vue';
import { useRouter } from 'vue-router';
import { useAppStore } from '@/stores/app';
import { useSettingsStore } from '@/stores/settings';
import { isAndroidNativeApp, triggerHaptic } from '@/services/androidBridge';
import type { ClawtreeStatus, Project } from '@/types/protocol';
import { shouldTriggerHoverRenameKey } from '@/utils/hoverRenameShortcut';
import {
  buildProjectContextMenu,
  closeContextMenu,
  openContextMenu,
  type ContextMenuItem,
} from '@/composables/useContextMenu';
import AeProjectGitFields, {
  buildProjectGitSetup,
  createDefaultGitFormState,
  type ProjectGitFormState,
} from '@/components/AeProjectGitFields.vue';

const props = withDefaults(
  defineProps<{
    compact?: boolean;
  }>(),
  {
    compact: false,
  }
);

const app = useAppStore();
const settings = useSettingsStore();
const router = useRouter();

function toggleCompactModeFromPopover() {
  closeProjectList();
  settings.toggleProjectSwitcherMode();
}

const activeProject = computed(() => app.activeProject);
const isTouchMobile =
  isAndroidNativeApp() ||
  (typeof window !== 'undefined' && window.matchMedia?.('(pointer: coarse)').matches);

function selectProjectTab(projectId: string) {
  if (suppressNextTabClick) {
    suppressNextTabClick = false;
    return;
  }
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
const plistBodyEl = ref<HTMLElement | null>(null);
const tabBarScrollEl = ref<HTMLElement | null>(null);
const projectListCoords = ref<{ left: number; top: number }>({ left: 10, top: 76 });

const starredOrderedProjects = computed<Project[]>(() =>
  orderedProjects.value.filter((p) => favoriteSet.value.has(p.id))
);

const unstarredOrderedProjects = computed<Project[]>(() =>
  orderedProjects.value.filter((p) => !favoriteSet.value.has(p.id))
);

const canDragInPopover = computed(
  () => !isTouchMobile && projectSearch.value.trim() === ''
);

const showPopoverGroups = computed(
  () =>
    projectListFilter.value === 'all' &&
    hasFavoriteFilter.value &&
    projectSearch.value.trim() === ''
);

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
  cancelListDrag();
  if (hoveredProject.value?.surface === 'list') {
    hoveredProject.value = null;
  }
  if (renameSurface.value === 'list') {
    cancelInlineRename();
  }
  settings.setProjectSwitcherPreview(null);
  projectListOpen.value = false;
}

function selectProjectFromList(project: Project) {
  if (renamingProjectId.value === project.id && renameSurface.value === 'list') {
    return;
  }
  if (suppressNextListClick) {
    suppressNextListClick = false;
    return;
  }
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

function projectNotification(projectId: string) {
  return app.getProjectNotificationSummary(projectId);
}

const totalNotifiedCount = computed(() => app.sessionNotificationAlerts.length);

function projectTabTitle(p: Project): string {
  const notif = projectNotification(p.id);
  const base = isTemporaryTab(p.id)
    ? `${p.name} (not favorited — click star or drag into tabs to pin)`
    : `${p.name} — drag to reorder, double-click to rename, right-click for actions`;
  return notif ? `${notif.tooltip}\n${base}` : base;
}

function jumpToProjectNotification(projectId: string) {
  const notif = projectNotification(projectId);
  if (notif?.jumpAgentId) {
    app.requestJumpToSession(projectId, notif.jumpAgentId);
    if (router.currentRoute.value.path !== '/') {
      void router.push('/');
    }
    return;
  }
  selectProjectTab(projectId);
}

function dotClass(status: ClawtreeStatus): string {
  if (status === 'needs_input') return 'sdot--amber';
  if (status === 'working') return 'sdot--blue';
  if (status === 'waiting_on_subagents') return 'sdot--working-pale';
  return 'sdot--idle';
}

// --------------------------------------------------------------------------
// Inline Double-Click / Context-Menu / Hover-F2 Rename
// --------------------------------------------------------------------------
type ProjectRenameSurface = 'tab' | 'list' | 'trigger';
const renamingProjectId = ref<string | null>(null);
const renameSurface = ref<ProjectRenameSurface | null>(null);
const hoveredProject = ref<{ id: string; surface: ProjectRenameSurface } | null>(null);
const renameDraft = ref('');
const renameInputEl = ref<HTMLInputElement | HTMLInputElement[] | null>(null);
let renameFinalized = false;

function setHoveredProject(projectId: string, surface: ProjectRenameSurface) {
  hoveredProject.value = { id: projectId, surface };
}

function clearHoveredProject(projectId: string, surface: ProjectRenameSurface) {
  if (hoveredProject.value?.id === projectId && hoveredProject.value?.surface === surface) {
    hoveredProject.value = null;
  }
}

function getRenameInput(): HTMLInputElement | null {
  if (!renameInputEl.value) return null;
  return Array.isArray(renameInputEl.value) ? renameInputEl.value[0] ?? null : renameInputEl.value;
}

function startInlineRename(project: Project, surface: ProjectRenameSurface = 'tab') {
  closeTabContextMenu();
  renamingProjectId.value = project.id;
  renameSurface.value = surface;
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
  renameSurface.value = null;
  renameDraft.value = '';
}

async function commitInlineRename(project: Project) {
  if (renameFinalized || renamingProjectId.value !== project.id) return;
  renameFinalized = true;
  const nextName = renameDraft.value.trim();
  renamingProjectId.value = null;
  renameSurface.value = null;
  renameDraft.value = '';
  if (!nextName || nextName === project.name) return;
  try {
    await app.updateProject(project.id, { name: nextName });
  } catch (err) {
    app.addToast('danger', 'Failed to rename project', err instanceof Error ? err.message : String(err));
  }
}

// --------------------------------------------------------------------------
// Pointer-Based Drag-and-Drop Reordering (Tauri Desktop + Web compatible)
// --------------------------------------------------------------------------
const draggingProjectId = ref<string | null>(null);
const dragOverProjectId = ref<string | null>(null);
const dragOverSide = ref<'left' | 'right'>('left');

const listDraggingProjectId = ref<string | null>(null);
const listDragOverProjectId = ref<string | null>(null);
const listDragOverSide = ref<'top' | 'bottom'>('top');

const dragGhost = ref<{ label: string; x: number; y: number } | null>(null);

let suppressNextTabClick = false;
let suppressNextListClick = false;

interface PendingPointerDrag {
  mode: 'tab' | 'list';
  projectId: string;
  label: string;
  pointerId: number;
  startX: number;
  startY: number;
  threshold: number;
  active: boolean;
}

let pendingDrag: PendingPointerDrag | null = null;

function reorderProjectsRelative(
  sourceId: string,
  targetId: string,
  position: 'before' | 'after',
  pinSourceIfTemporary = false
) {
  if (!sourceId || !targetId || sourceId === targetId) return;

  const ids = orderedProjects.value.map((p) => p.id);
  const fromIdx = ids.indexOf(sourceId);
  const targetIdx = ids.indexOf(targetId);
  if (fromIdx === -1 || targetIdx === -1) return;

  ids.splice(fromIdx, 1);
  const nextTargetIdx = ids.indexOf(targetId);
  if (nextTargetIdx === -1) return;
  const insertIdx = position === 'after' ? nextTargetIdx + 1 : nextTargetIdx;
  ids.splice(insertIdx, 0, sourceId);
  settings.setProjectTabOrder(ids);

  // Keep favoriteProjectIds aligned with the new starred order (and optionally star a dragged temp tab).
  if (hasFavoriteFilter.value) {
    const nextFavSet = new Set(favoriteSet.value);
    if (pinSourceIfTemporary) {
      nextFavSet.add(sourceId);
    }
    const orderedFavs = ids.filter((id) => nextFavSet.has(id));
    settings.setFavoriteProjectIds(orderedFavs);
  }
}

function attachWindowDragListeners() {
  window.addEventListener('pointermove', onWindowDragPointerMove, { passive: false });
  window.addEventListener('pointerup', onWindowDragPointerUp);
  window.addEventListener('pointercancel', onWindowDragPointerCancel);
}

function detachWindowDragListeners() {
  window.removeEventListener('pointermove', onWindowDragPointerMove);
  window.removeEventListener('pointerup', onWindowDragPointerUp);
  window.removeEventListener('pointercancel', onWindowDragPointerCancel);
}

function cancelTabDrag() {
  if (pendingDrag?.mode === 'tab') {
    pendingDrag = null;
    detachWindowDragListeners();
  }
  draggingProjectId.value = null;
  dragOverProjectId.value = null;
  dragGhost.value = null;
}

function cancelListDrag() {
  if (pendingDrag?.mode === 'list') {
    pendingDrag = null;
    detachWindowDragListeners();
  }
  listDraggingProjectId.value = null;
  listDragOverProjectId.value = null;
  dragGhost.value = null;
}

function onTabPointerDown(ev: PointerEvent, project: Project) {
  if (isTouchMobile || ev.button !== 0 || renamingProjectId.value) return;
  const target = ev.target as HTMLElement | null;
  if (target?.closest('.chrome-tab__pin') || target?.closest('input')) return;
  if (tabBarProjects.value.length < 2) return;

  pendingDrag = {
    mode: 'tab',
    projectId: project.id,
    label: project.name,
    pointerId: ev.pointerId,
    startX: ev.clientX,
    startY: ev.clientY,
    threshold: 5,
    active: false,
  };
  attachWindowDragListeners();
}

function canRowDragInPopover(projectId: string): boolean {
  if (!canDragInPopover.value) return false;
  if (hasFavoriteFilter.value) {
    const group = favoriteSet.value.has(projectId)
      ? starredOrderedProjects.value
      : unstarredOrderedProjects.value;
    return group.length >= 2;
  }
  return orderedProjects.value.length >= 2;
}

function onListRowPointerDown(ev: PointerEvent, project: Project, fromHandle = false) {
  if (ev.button !== 0 || !canRowDragInPopover(project.id)) return;
  const target = ev.target as HTMLElement | null;
  if (!fromHandle && (target?.closest('.plist-star') || target?.closest('input'))) return;

  pendingDrag = {
    mode: 'list',
    projectId: project.id,
    label: project.name,
    pointerId: ev.pointerId,
    startX: ev.clientX,
    startY: ev.clientY,
    threshold: fromHandle ? 3 : 6,
    active: false,
  };
  if (fromHandle) {
    ev.preventDefault();
  }
  attachWindowDragListeners();
}

function updateTabDropTarget(clientX: number) {
  const container = tabBarScrollEl.value;
  const sourceId = draggingProjectId.value;
  if (!container || !sourceId) return;

  // Auto-scroll tab bar horizontally when dragging near container edges
  const cRect = container.getBoundingClientRect();
  if (clientX < cRect.left + 28) {
    container.scrollLeft -= 12;
  } else if (clientX > cRect.right - 28) {
    container.scrollLeft += 12;
  }

  const tabs = Array.from(container.querySelectorAll<HTMLElement>('[data-tab-project-id]'));
  const eligible = tabs.filter((el) => {
    const id = el.dataset.tabProjectId;
    if (!id) return false;
    // Don't use the temporary unstarred tab as a drop target when reordering starred tabs
    if (hasFavoriteFilter.value && isTemporaryTab(id)) return false;
    return true;
  });

  if (eligible.length === 0) {
    dragOverProjectId.value = null;
    return;
  }

  let matchedEl: HTMLElement | null = null;
  let side: 'left' | 'right' = 'left';

  for (const el of eligible) {
    const rect = el.getBoundingClientRect();
    if (clientX >= rect.left && clientX <= rect.right) {
      matchedEl = el;
      side = clientX < rect.left + rect.width / 2 ? 'left' : 'right';
      break;
    }
  }

  if (!matchedEl) {
    const firstRect = eligible[0].getBoundingClientRect();
    const lastRect = eligible[eligible.length - 1].getBoundingClientRect();
    if (clientX < firstRect.left) {
      matchedEl = eligible[0];
      side = 'left';
    } else if (clientX > lastRect.right) {
      matchedEl = eligible[eligible.length - 1];
      side = 'right';
    } else {
      // Cursor sits inside the small flex gap between two tabs: pick the nearest tab edge
      let bestDist = Infinity;
      for (const el of eligible) {
        const rect = el.getBoundingClientRect();
        const mid = rect.left + rect.width / 2;
        const dist = Math.abs(clientX - mid);
        if (dist < bestDist) {
          bestDist = dist;
          matchedEl = el;
          side = clientX < mid ? 'left' : 'right';
        }
      }
    }
  }

  const targetId = matchedEl?.dataset.tabProjectId ?? null;
  if (!targetId || targetId === sourceId) {
    dragOverProjectId.value = null;
    return;
  }
  dragOverProjectId.value = targetId;
  dragOverSide.value = side;
}

function updateListDropTarget(clientY: number) {
  const container = plistBodyEl.value;
  const sourceId = listDraggingProjectId.value;
  if (!container || !sourceId) return;

  // Auto-scroll popover body vertically near top/bottom edges
  const cRect = container.getBoundingClientRect();
  if (clientY < cRect.top + 24) {
    container.scrollTop -= 10;
  } else if (clientY > cRect.bottom - 24) {
    container.scrollTop += 10;
  }

  const sourceIsFav = favoriteSet.value.has(sourceId);
  const rows = Array.from(container.querySelectorAll<HTMLElement>('[data-plist-project-id]'));
  const eligible = rows.filter((el) => {
    const id = el.dataset.plistProjectId;
    if (!id) return false;
    if (hasFavoriteFilter.value && favoriteSet.value.has(id) !== sourceIsFav) {
      return false;
    }
    return true;
  });

  if (eligible.length === 0) {
    listDragOverProjectId.value = null;
    return;
  }

  let matchedEl: HTMLElement | null = null;
  let side: 'top' | 'bottom' = 'top';

  for (const el of eligible) {
    const rect = el.getBoundingClientRect();
    if (clientY >= rect.top && clientY <= rect.bottom) {
      matchedEl = el;
      side = clientY < rect.top + rect.height / 2 ? 'top' : 'bottom';
      break;
    }
  }

  if (!matchedEl) {
    const firstRect = eligible[0].getBoundingClientRect();
    const lastRect = eligible[eligible.length - 1].getBoundingClientRect();
    if (clientY < firstRect.top) {
      matchedEl = eligible[0];
      side = 'top';
    } else if (clientY > lastRect.bottom) {
      matchedEl = eligible[eligible.length - 1];
      side = 'bottom';
    } else {
      let bestDist = Infinity;
      for (const el of eligible) {
        const rect = el.getBoundingClientRect();
        const mid = rect.top + rect.height / 2;
        const dist = Math.abs(clientY - mid);
        if (dist < bestDist) {
          bestDist = dist;
          matchedEl = el;
          side = clientY < mid ? 'top' : 'bottom';
        }
      }
    }
  }

  const targetId = matchedEl?.dataset.plistProjectId ?? null;
  if (!targetId || targetId === sourceId) {
    listDragOverProjectId.value = null;
    return;
  }
  listDragOverProjectId.value = targetId;
  listDragOverSide.value = side;
}

function onWindowDragPointerMove(ev: PointerEvent) {
  const drag = pendingDrag;
  if (!drag || ev.pointerId !== drag.pointerId) return;

  if (!drag.active) {
    const dist = Math.hypot(ev.clientX - drag.startX, ev.clientY - drag.startY);
    if (dist < drag.threshold) return;
    drag.active = true;
    closeTabContextMenu();
    if (drag.mode === 'tab') {
      draggingProjectId.value = drag.projectId;
      suppressNextTabClick = true;
    } else {
      listDraggingProjectId.value = drag.projectId;
      suppressNextListClick = true;
    }
  }

  ev.preventDefault();
  dragGhost.value = { label: drag.label, x: ev.clientX, y: ev.clientY };

  if (drag.mode === 'tab') {
    updateTabDropTarget(ev.clientX);
  } else {
    updateListDropTarget(ev.clientY);
  }
}

function onWindowDragPointerUp(ev: PointerEvent) {
  const drag = pendingDrag;
  if (!drag || ev.pointerId !== drag.pointerId) return;

  const wasActive = drag.active;
  const mode = drag.mode;
  pendingDrag = null;
  detachWindowDragListeners();

  if (wasActive) {
    if (mode === 'tab') {
      const sourceId = draggingProjectId.value;
      const targetId = dragOverProjectId.value;
      const side = dragOverSide.value;
      draggingProjectId.value = null;
      dragOverProjectId.value = null;
      dragGhost.value = null;
      if (sourceId && targetId && sourceId !== targetId) {
        reorderProjectsRelative(
          sourceId,
          targetId,
          side === 'right' ? 'after' : 'before',
          isTemporaryTab(sourceId)
        );
      }
      window.setTimeout(() => {
        suppressNextTabClick = false;
      }, 40);
    } else {
      const sourceId = listDraggingProjectId.value;
      const targetId = listDragOverProjectId.value;
      const side = listDragOverSide.value;
      listDraggingProjectId.value = null;
      listDragOverProjectId.value = null;
      dragGhost.value = null;
      if (sourceId && targetId && sourceId !== targetId) {
        reorderProjectsRelative(
          sourceId,
          targetId,
          side === 'bottom' ? 'after' : 'before',
          false
        );
      }
      window.setTimeout(() => {
        suppressNextListClick = false;
      }, 40);
    }
  } else {
    dragGhost.value = null;
  }
}

function onWindowDragPointerCancel() {
  cancelTabDrag();
  cancelListDrag();
  suppressNextTabClick = false;
  suppressNextListClick = false;
}

function moveProjectTab(projectId: string, delta: -1 | 1) {
  const group =
    hasFavoriteFilter.value && favoriteSet.value.has(projectId)
      ? starredOrderedProjects.value
      : orderedProjects.value;
  const idx = group.findIndex((p) => p.id === projectId);
  if (idx === -1) return;
  const target = group[idx + delta];
  if (!target) return;
  reorderProjectsRelative(projectId, target.id, delta < 0 ? 'before' : 'after');
  closeTabContextMenu();
}

// --------------------------------------------------------------------------
// Unified Right-Click Context Menu (Project Tabs + Dropdown List + Trigger)
// --------------------------------------------------------------------------
function closeTabContextMenu() {
  closeContextMenu();
}

function openProjectContextMenu(
  ev: MouseEvent,
  project: Project,
  source: 'tab' | 'list' | 'trigger'
) {
  const menu = buildProjectContextMenu(project, {
    app,
    router,
    onRename: (p) => startInlineRename(p, source),
    afterAction: () => {
      if (source === 'list' && renamingProjectId.value !== project.id) closeProjectList();
    },
  });

  const extraItems: ContextMenuItem[] = [
    {
      id: 'toggle-pin-tabbar',
      label: isPinnedInTabBar(project.id) ? 'Remove from Tab Bar' : 'Pin to Tab Bar',
      icon: isPinnedInTabBar(project.id) ? 'unpin' : 'pin',
      separatorBefore: true,
      action: () => {
        toggleTabPinFromMenu(project);
      },
    },
  ];

  if (source === 'tab') {
    const movable = hasFavoriteFilter.value
      ? favoriteSet.value.has(project.id)
        ? starredOrderedProjects.value
        : []
      : orderedProjects.value;
    const idx = movable.findIndex((p) => p.id === project.id);
    if (movable.length > 1 && idx !== -1) {
      extraItems.push(
        {
          id: 'move-left',
          label: 'Move Tab Left',
          disabled: idx <= 0,
          action: () => moveProjectTab(project.id, -1),
        },
        {
          id: 'move-right',
          label: 'Move Tab Right',
          disabled: idx >= movable.length - 1,
          action: () => moveProjectTab(project.id, 1),
        }
      );
    }
  }

  // Insert pin / reorder items before the rename/copy section
  const insertAt = menu.items.findIndex((item) => item.id === 'rename' || item.id === 'copy-id');
  if (insertAt !== -1) {
    menu.items.splice(insertAt, 0, ...extraItems);
  } else {
    menu.items.push(...extraItems);
  }

  menu.items.push({
    id: 'new-project',
    label: 'New Project…',
    icon: 'plus',
    separatorBefore: true,
    action: () => openNewProjectModal(),
  });

  openContextMenu(ev, menu);
}

function openTabContextMenu(ev: MouseEvent, project: Project) {
  openProjectContextMenu(ev, project, 'tab');
}

function onGlobalPointerDown(ev: MouseEvent) {
  const target = ev.target as HTMLElement | null;
  if (
    projectListOpen.value &&
    !target?.closest('.plist-popover') &&
    !target?.closest('.plist-trigger') &&
    !target?.closest('.ae-ctx-menu')
  ) {
    closeProjectList();
  }
}

function onGlobalKeyDown(ev: KeyboardEvent) {
  if (ev.key === 'Escape') {
    if (draggingProjectId.value || listDraggingProjectId.value || pendingDrag) {
      onWindowDragPointerCancel();
      return;
    }
    if (renamingProjectId.value) {
      cancelInlineRename();
      return;
    }
    if (showProjectModal.value) showProjectModal.value = false;
    closeContextMenu();
    if (projectListOpen.value) closeProjectList();
    return;
  }

  const hovered = hoveredProject.value;
  if (
    shouldTriggerHoverRenameKey(ev, {
      hasHoveredTarget: Boolean(hovered),
      overlayOpen: showProjectModal.value || app.commandPaletteOpen,
      alreadyRenaming: Boolean(renamingProjectId.value),
      allowInsideProjectList: hovered?.surface === 'list',
    }) &&
    hovered
  ) {
    const targetProject = app.projects.find((p) => p.id === hovered.id);
    if (!targetProject) return;
    ev.preventDefault();
    ev.stopPropagation();
    startInlineRename(targetProject, hovered.surface);
  }
}

function onWindowBlur() {
  onWindowDragPointerCancel();
  hoveredProject.value = null;
  closeTabContextMenu();
  closeProjectList();
}

onMounted(() => {
  window.addEventListener('pointerdown', onGlobalPointerDown);
  window.addEventListener('keydown', onGlobalKeyDown);
  window.addEventListener('blur', onWindowBlur);
});

onBeforeUnmount(() => {
  onWindowDragPointerCancel();
  window.removeEventListener('pointerdown', onGlobalPointerDown);
  window.removeEventListener('keydown', onGlobalKeyDown);
  window.removeEventListener('blur', onWindowBlur);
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
    if (createdId) {
      if (hasFavoriteFilter.value && !favoriteSet.value.has(createdId)) {
        settings.setFavoriteProjectIds([...settings.favoriteProjectIds, createdId]);
      }
      app.setActiveProject(createdId);
    }
    showProjectModal.value = false;
    closeProjectList();
    if (router.currentRoute.value.path !== '/') {
      void router.push('/');
    }
    void nextTick(() => {
      const activeTab = tabBarScrollEl.value?.querySelector<HTMLElement>('.chrome-tab--active');
      activeTab?.scrollIntoView({ behavior: 'smooth', block: 'nearest', inline: 'nearest' });
    });
  } catch (err) {
    createProjectError.value = err instanceof Error ? err.message : String(err);
  } finally {
    creatingProject.value = false;
  }
}
</script>

<template>
  <div
    :class="props.compact ? 'project-compact-wrap' : 'project-tabbar'"
    :role="props.compact ? undefined : 'tablist'"
    aria-label="Projects"
  >
    <!-- Compact Titlebar Trigger (when tab bar is hidden in dropdown mode) -->
    <button
      v-if="props.compact"
      ref="projectListBtnEl"
      type="button"
      class="plist-trigger plist-trigger--titlebar"
      :class="{ 'plist-trigger--open': projectListOpen }"
      :aria-expanded="projectListOpen"
      :title="activeProject ? `Project: ${activeProject.name} — click to switch, F2 to rename, right-click for actions` : 'Switch project'"
      @click="!(activeProject && renamingProjectId === activeProject.id && renameSurface === 'trigger') && toggleProjectList()"
      @mouseenter="activeProject && setHoveredProject(activeProject.id, 'trigger')"
      @mouseleave="activeProject && clearHoveredProject(activeProject.id, 'trigger')"
      @contextmenu="activeProject && openProjectContextMenu($event, activeProject, 'trigger')"
    >
      <svg viewBox="0 0 16 16" width="13" height="13" fill="none" aria-hidden="true" class="plist-trigger__grid">
        <rect x="2" y="2.5" width="4.8" height="4.5" rx="1.1" stroke="currentColor" stroke-width="1.35" />
        <rect x="9.2" y="2.5" width="4.8" height="4.5" rx="1.1" stroke="currentColor" stroke-width="1.35" />
        <rect x="2" y="9" width="4.8" height="4.5" rx="1.1" stroke="currentColor" stroke-width="1.35" />
        <rect x="9.2" y="9" width="4.8" height="4.5" rx="1.1" stroke="currentColor" stroke-width="1.35" />
      </svg>
      <input
        v-if="activeProject && renamingProjectId === activeProject.id && renameSurface === 'trigger'"
        ref="renameInputEl"
        v-model="renameDraft"
        type="text"
        class="chrome-tab__rename-input"
        aria-label="Rename project"
        @click.stop
        @dblclick.stop
        @keydown.enter.prevent="commitInlineRename(activeProject)"
        @keydown.esc.prevent="cancelInlineRename"
        @blur="commitInlineRename(activeProject)"
      />
      <span v-else class="plist-trigger__label plist-trigger__label--titlebar">
        {{ activeProject?.name || 'Projects' }}
      </span>
      <span
        v-if="activeProject && projectTabStatus(activeProject.id)"
        class="sdot"
        :class="dotClass(projectTabStatus(activeProject.id)!)"
      />
      <span
        v-if="totalNotifiedCount > 0"
        class="plist-trigger__notified mono"
        :title="`${totalNotifiedCount} unacknowledged session notification(s)`"
        aria-hidden="true"
      >
        <svg viewBox="0 0 14 14" width="10" height="10" fill="none" aria-hidden="true">
          <path
            d="M7 1.8a3.2 3.2 0 0 0-3.2 3.2v1.7c0 .6-.2 1.2-.6 1.7l-.5.6h8.6l-.5-.6a2.6 2.6 0 0 1-.6-1.7V5A3.2 3.2 0 0 0 7 1.8Z"
            stroke="currentColor"
            stroke-width="1.35"
            stroke-linejoin="round"
          />
          <path d="M5.6 10.7a1.5 1.5 0 0 0 2.8 0" stroke="currentColor" stroke-width="1.35" stroke-linecap="round" />
        </svg>
        <span>{{ totalNotifiedCount }}</span>
      </span>
      <svg viewBox="0 0 12 12" width="10" height="10" fill="none" class="plist-trigger__chev" aria-hidden="true">
        <path d="M3 4.5 6 7.5 9 4.5" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round" />
      </svg>
    </button>

    <!-- Full Tab Bar Mode -->
    <template v-else>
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
      <span
        v-if="totalNotifiedCount > 0"
        class="plist-trigger__notified mono"
        :title="`${totalNotifiedCount} unacknowledged session notification(s)`"
        aria-hidden="true"
      >
        <svg viewBox="0 0 14 14" width="10" height="10" fill="none" aria-hidden="true">
          <path
            d="M7 1.8a3.2 3.2 0 0 0-3.2 3.2v1.7c0 .6-.2 1.2-.6 1.7l-.5.6h8.6l-.5-.6a2.6 2.6 0 0 1-.6-1.7V5A3.2 3.2 0 0 0 7 1.8Z"
            stroke="currentColor"
            stroke-width="1.35"
            stroke-linejoin="round"
          />
          <path d="M5.6 10.7a1.5 1.5 0 0 0 2.8 0" stroke="currentColor" stroke-width="1.35" stroke-linecap="round" />
        </svg>
        <span>{{ totalNotifiedCount }}</span>
      </span>
      <svg viewBox="0 0 12 12" width="10" height="10" fill="none" class="plist-trigger__chev" aria-hidden="true">
        <path d="M3 4.5 6 7.5 9 4.5" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round" />
      </svg>
    </button>

    <div
      ref="tabBarScrollEl"
      class="project-tabbar__tabs"
      :class="{ 'project-tabbar__tabs--dragging': Boolean(draggingProjectId) }"
    >
      <button
        v-for="p in tabBarProjects"
        :key="p.id"
        type="button"
        role="tab"
        class="chrome-tab"
        :class="[
          {
            'chrome-tab--active': activeProject?.id === p.id,
            'chrome-tab--temp': isTemporaryTab(p.id),
            'chrome-tab--dragging': draggingProjectId === p.id,
            'chrome-tab--drop-left': dragOverProjectId === p.id && dragOverSide === 'left',
            'chrome-tab--drop-right': dragOverProjectId === p.id && dragOverSide === 'right',
            'chrome-tab--notified': Boolean(projectNotification(p.id)),
          },
          projectNotification(p.id) ? `chrome-tab--notified-${projectNotification(p.id)!.tone}` : '',
        ]"
        :data-tab-project-id="p.id"
        :aria-selected="activeProject?.id === p.id"
        :title="projectTabTitle(p)"
        @click="selectProjectTab(p.id)"
        @dblclick.stop="startInlineRename(p, 'tab')"
        @mouseenter="setHoveredProject(p.id, 'tab')"
        @mouseleave="clearHoveredProject(p.id, 'tab')"
        @contextmenu.prevent.stop="openTabContextMenu($event, p)"
        @pointerdown="onTabPointerDown($event, p)"
      >
        <span
          v-if="projectTabStatus(p.id)"
          class="sdot"
          :class="dotClass(projectTabStatus(p.id)!)"
        />
        <input
          v-if="renamingProjectId === p.id && renameSurface === 'tab'"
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
          v-if="!(renamingProjectId === p.id && renameSurface === 'tab') && projectNotification(p.id)"
          class="chrome-tab__notified mono"
          :class="`chrome-tab__notified--${projectNotification(p.id)!.tone}`"
          role="button"
          tabindex="0"
          :title="`${projectNotification(p.id)!.tooltip} — click to open notifying session`"
          :aria-label="`Open notified session in ${p.name}`"
          @pointerdown.stop
          @click.stop="jumpToProjectNotification(p.id)"
          @keydown.enter.stop.prevent="jumpToProjectNotification(p.id)"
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
          v-if="!(renamingProjectId === p.id && renameSurface === 'tab') && isTemporaryTab(p.id)"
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
        <span v-if="!(renamingProjectId === p.id && renameSurface === 'tab') && projectSessionCount(p.id) > 0" class="chrome-tab__count mono">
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
    </template>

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

        <div
          ref="plistBodyEl"
          class="plist-body"
          :class="{ 'plist-body--dragging': Boolean(listDraggingProjectId) }"
        >
          <template v-if="showPopoverGroups">
            <div v-if="starredOrderedProjects.length > 0" class="plist-group-label">
              <span>Starred</span>
              <span v-if="starredOrderedProjects.length >= 2 && !isTouchMobile" class="plist-group-hint">
                drag to reorder
              </span>
            </div>
            <div
              v-for="p in starredOrderedProjects"
              :key="p.id"
              class="plist-row"
              :class="{
                'plist-row--active': activeProject?.id === p.id,
                'plist-row--draggable': canRowDragInPopover(p.id),
                'plist-row--dragging': listDraggingProjectId === p.id,
                'plist-row--drop-top': listDragOverProjectId === p.id && listDragOverSide === 'top',
                'plist-row--drop-bottom': listDragOverProjectId === p.id && listDragOverSide === 'bottom',
              }"
              :data-plist-project-id="p.id"
              :title="`${p.name} — click to switch, F2 to rename, right-click for actions`"
              @click="selectProjectFromList(p)"
              @mouseenter="setHoveredProject(p.id, 'list')"
              @mouseleave="clearHoveredProject(p.id, 'list')"
              @contextmenu="openProjectContextMenu($event, p, 'list')"
              @pointerdown="onListRowPointerDown($event, p, false)"
            >
              <span
                v-if="canRowDragInPopover(p.id)"
                class="plist-drag-handle"
                title="Drag to reorder starred project"
                aria-hidden="true"
                @pointerdown.stop="onListRowPointerDown($event, p, true)"
              >
                <svg viewBox="0 0 12 16" width="11" height="14" fill="currentColor">
                  <circle cx="3.5" cy="4" r="1.15" />
                  <circle cx="8.5" cy="4" r="1.15" />
                  <circle cx="3.5" cy="8" r="1.15" />
                  <circle cx="8.5" cy="8" r="1.15" />
                  <circle cx="3.5" cy="12" r="1.15" />
                  <circle cx="8.5" cy="12" r="1.15" />
                </svg>
              </span>
              <button
                type="button"
                class="plist-star plist-star--on"
                title="Unfavorite (remove from tab bar)"
                :aria-label="`Unfavorite ${p.name}`"
                aria-pressed="true"
                @click.stop="toggleStarFromList(p.id)"
              >
                ★
              </button>
              <span
                v-if="projectTabStatus(p.id)"
                class="sdot"
                :class="dotClass(projectTabStatus(p.id)!)"
              />
              <input
                v-if="renamingProjectId === p.id && renameSurface === 'list'"
                ref="renameInputEl"
                v-model="renameDraft"
                type="text"
                class="plist-row__rename-input"
                aria-label="Rename project"
                @click.stop
                @dblclick.stop
                @keydown.enter.prevent="commitInlineRename(p)"
                @keydown.esc.prevent="cancelInlineRename"
                @blur="commitInlineRename(p)"
              />
              <span v-else class="plist-row__name">{{ p.name }}</span>
              <span
                v-if="!(renamingProjectId === p.id && renameSurface === 'list') && projectNotification(p.id)"
                class="plist-row__notified mono"
                :class="`plist-row__notified--${projectNotification(p.id)!.tone}`"
                :title="projectNotification(p.id)!.tooltip"
              >
                <svg viewBox="0 0 14 14" width="10" height="10" fill="none" aria-hidden="true">
                  <path
                    d="M7 1.8a3.2 3.2 0 0 0-3.2 3.2v1.7c0 .6-.2 1.2-.6 1.7l-.5.6h8.6l-.5-.6a2.6 2.6 0 0 1-.6-1.7V5A3.2 3.2 0 0 0 7 1.8Z"
                    stroke="currentColor"
                    stroke-width="1.35"
                    stroke-linejoin="round"
                  />
                  <path d="M5.6 10.7a1.5 1.5 0 0 0 2.8 0" stroke="currentColor" stroke-width="1.35" stroke-linecap="round" />
                </svg>
                <span v-if="projectNotification(p.id)!.count > 1">{{ projectNotification(p.id)!.count }}</span>
              </span>
              <span v-if="!(renamingProjectId === p.id && renameSurface === 'list') && projectSessionCount(p.id) > 0" class="plist-row__count mono">
                {{ projectSessionCount(p.id) }}
              </span>
            </div>

            <div v-if="unstarredOrderedProjects.length > 0" class="plist-group-label plist-group-label--spaced">
              <span>Other projects</span>
            </div>
            <div
              v-for="p in unstarredOrderedProjects"
              :key="p.id"
              class="plist-row"
              :class="{
                'plist-row--active': activeProject?.id === p.id,
                'plist-row--draggable': canRowDragInPopover(p.id),
                'plist-row--dragging': listDraggingProjectId === p.id,
                'plist-row--drop-top': listDragOverProjectId === p.id && listDragOverSide === 'top',
                'plist-row--drop-bottom': listDragOverProjectId === p.id && listDragOverSide === 'bottom',
              }"
              :data-plist-project-id="p.id"
              :title="`${p.name} — click to switch, F2 to rename, right-click for actions`"
              @click="selectProjectFromList(p)"
              @mouseenter="setHoveredProject(p.id, 'list')"
              @mouseleave="clearHoveredProject(p.id, 'list')"
              @contextmenu="openProjectContextMenu($event, p, 'list')"
              @pointerdown="onListRowPointerDown($event, p, false)"
            >
              <span
                v-if="canRowDragInPopover(p.id)"
                class="plist-drag-handle"
                title="Drag to reorder"
                aria-hidden="true"
                @pointerdown.stop="onListRowPointerDown($event, p, true)"
              >
                <svg viewBox="0 0 12 16" width="11" height="14" fill="currentColor">
                  <circle cx="3.5" cy="4" r="1.15" />
                  <circle cx="8.5" cy="4" r="1.15" />
                  <circle cx="3.5" cy="8" r="1.15" />
                  <circle cx="8.5" cy="8" r="1.15" />
                  <circle cx="3.5" cy="12" r="1.15" />
                  <circle cx="8.5" cy="12" r="1.15" />
                </svg>
              </span>
              <button
                type="button"
                class="plist-star"
                title="Favorite (pin in tab bar)"
                :aria-label="`Favorite ${p.name}`"
                aria-pressed="false"
                @click.stop="toggleStarFromList(p.id)"
              >
                ☆
              </button>
              <span
                v-if="projectTabStatus(p.id)"
                class="sdot"
                :class="dotClass(projectTabStatus(p.id)!)"
              />
              <input
                v-if="renamingProjectId === p.id && renameSurface === 'list'"
                ref="renameInputEl"
                v-model="renameDraft"
                type="text"
                class="plist-row__rename-input"
                aria-label="Rename project"
                @click.stop
                @dblclick.stop
                @keydown.enter.prevent="commitInlineRename(p)"
                @keydown.esc.prevent="cancelInlineRename"
                @blur="commitInlineRename(p)"
              />
              <span v-else class="plist-row__name">{{ p.name }}</span>
              <span
                v-if="!(renamingProjectId === p.id && renameSurface === 'list') && projectNotification(p.id)"
                class="plist-row__notified mono"
                :class="`plist-row__notified--${projectNotification(p.id)!.tone}`"
                :title="projectNotification(p.id)!.tooltip"
              >
                <svg viewBox="0 0 14 14" width="10" height="10" fill="none" aria-hidden="true">
                  <path
                    d="M7 1.8a3.2 3.2 0 0 0-3.2 3.2v1.7c0 .6-.2 1.2-.6 1.7l-.5.6h8.6l-.5-.6a2.6 2.6 0 0 1-.6-1.7V5A3.2 3.2 0 0 0 7 1.8Z"
                    stroke="currentColor"
                    stroke-width="1.35"
                    stroke-linejoin="round"
                  />
                  <path d="M5.6 10.7a1.5 1.5 0 0 0 2.8 0" stroke="currentColor" stroke-width="1.35" stroke-linecap="round" />
                </svg>
                <span v-if="projectNotification(p.id)!.count > 1">{{ projectNotification(p.id)!.count }}</span>
              </span>
              <span v-if="!(renamingProjectId === p.id && renameSurface === 'list') && projectSessionCount(p.id) > 0" class="plist-row__count mono">
                {{ projectSessionCount(p.id) }}
              </span>
            </div>
          </template>

          <template v-else>
            <div
              v-for="p in filteredListProjects"
              :key="p.id"
              class="plist-row"
              :class="{
                'plist-row--active': activeProject?.id === p.id,
                'plist-row--draggable': canRowDragInPopover(p.id),
                'plist-row--dragging': listDraggingProjectId === p.id,
                'plist-row--drop-top': listDragOverProjectId === p.id && listDragOverSide === 'top',
                'plist-row--drop-bottom': listDragOverProjectId === p.id && listDragOverSide === 'bottom',
              }"
              :data-plist-project-id="p.id"
              :title="`${p.name} — click to switch, F2 to rename, right-click for actions`"
              @click="selectProjectFromList(p)"
              @mouseenter="setHoveredProject(p.id, 'list')"
              @mouseleave="clearHoveredProject(p.id, 'list')"
              @contextmenu="openProjectContextMenu($event, p, 'list')"
              @pointerdown="onListRowPointerDown($event, p, false)"
            >
              <span
                v-if="canRowDragInPopover(p.id)"
                class="plist-drag-handle"
                title="Drag to reorder"
                aria-hidden="true"
                @pointerdown.stop="onListRowPointerDown($event, p, true)"
              >
                <svg viewBox="0 0 12 16" width="11" height="14" fill="currentColor">
                  <circle cx="3.5" cy="4" r="1.15" />
                  <circle cx="8.5" cy="4" r="1.15" />
                  <circle cx="3.5" cy="8" r="1.15" />
                  <circle cx="8.5" cy="8" r="1.15" />
                  <circle cx="3.5" cy="12" r="1.15" />
                  <circle cx="8.5" cy="12" r="1.15" />
                </svg>
              </span>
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
              <input
                v-if="renamingProjectId === p.id && renameSurface === 'list'"
                ref="renameInputEl"
                v-model="renameDraft"
                type="text"
                class="plist-row__rename-input"
                aria-label="Rename project"
                @click.stop
                @dblclick.stop
                @keydown.enter.prevent="commitInlineRename(p)"
                @keydown.esc.prevent="cancelInlineRename"
                @blur="commitInlineRename(p)"
              />
              <span v-else class="plist-row__name">{{ p.name }}</span>
              <span
                v-if="!(renamingProjectId === p.id && renameSurface === 'list') && projectNotification(p.id)"
                class="plist-row__notified mono"
                :class="`plist-row__notified--${projectNotification(p.id)!.tone}`"
                :title="projectNotification(p.id)!.tooltip"
              >
                <svg viewBox="0 0 14 14" width="10" height="10" fill="none" aria-hidden="true">
                  <path
                    d="M7 1.8a3.2 3.2 0 0 0-3.2 3.2v1.7c0 .6-.2 1.2-.6 1.7l-.5.6h8.6l-.5-.6a2.6 2.6 0 0 1-.6-1.7V5A3.2 3.2 0 0 0 7 1.8Z"
                    stroke="currentColor"
                    stroke-width="1.35"
                    stroke-linejoin="round"
                  />
                  <path d="M5.6 10.7a1.5 1.5 0 0 0 2.8 0" stroke="currentColor" stroke-width="1.35" stroke-linecap="round" />
                </svg>
                <span v-if="projectNotification(p.id)!.count > 1">{{ projectNotification(p.id)!.count }}</span>
              </span>
              <span v-if="!(renamingProjectId === p.id && renameSurface === 'list') && projectSessionCount(p.id) > 0" class="plist-row__count mono">
                {{ projectSessionCount(p.id) }}
              </span>
            </div>
          </template>

          <div v-if="filteredListProjects.length === 0" class="plist-empty">
            {{
              projectListFilter === 'favorites'
                ? 'No favorites yet — click ☆ on any project to pin it to the tab bar.'
                : 'No matching projects.'
            }}
          </div>
        </div>

        <div class="plist-foot">
          <button
            type="button"
            class="plist-layout-btn"
            :title="
              settings.projectSwitcherMode === 'dropdown'
                ? 'Show horizontal project tab bar'
                : 'Hide tab bar and keep a single dropdown in the top bar'
            "
            @mouseenter="
              settings.setProjectSwitcherPreview(
                settings.projectSwitcherMode === 'dropdown' ? 'tabs' : 'dropdown'
              )
            "
            @mouseleave="settings.setProjectSwitcherPreview(null)"
            @focus="
              settings.setProjectSwitcherPreview(
                settings.projectSwitcherMode === 'dropdown' ? 'tabs' : 'dropdown'
              )
            "
            @blur="settings.setProjectSwitcherPreview(null)"
            @click="toggleCompactModeFromPopover"
          >
            <svg viewBox="0 0 16 16" width="12" height="12" fill="none" aria-hidden="true">
              <rect x="2" y="3" width="12" height="10" rx="1.6" stroke="currentColor" stroke-width="1.35" />
              <path
                v-if="settings.projectSwitcherMode === 'dropdown'"
                d="M2 6.5h12M6.5 3v3.5M10.5 3v3.5"
                stroke="currentColor"
                stroke-width="1.25"
              />
              <path
                v-else
                d="M5 6.5h6"
                stroke="currentColor"
                stroke-width="1.35"
                stroke-linecap="round"
              />
            </svg>
            <span>{{ settings.projectSwitcherMode === 'dropdown' ? 'Show tabs' : 'Hide tabs' }}</span>
          </button>
          <button type="button" class="plist-new-btn" @click="openNewProjectModal">
            + New
          </button>
        </div>
      </div>
    </Teleport>

    <!-- Floating Drag Ghost Pill (works cleanly in Tauri Desktop & Web) -->
    <Teleport to="body">
      <div
        v-if="dragGhost"
        class="ptab-drag-ghost"
        aria-hidden="true"
        :style="{
          transform: `translate3d(${Math.round(dragGhost.x + 12)}px, ${Math.round(dragGhost.y - 14)}px, 0)`,
        }"
      >
        <svg viewBox="0 0 12 16" width="10" height="13" fill="currentColor" style="opacity: 0.65">
          <circle cx="3.5" cy="4" r="1.15" />
          <circle cx="8.5" cy="4" r="1.15" />
          <circle cx="3.5" cy="8" r="1.15" />
          <circle cx="8.5" cy="8" r="1.15" />
          <circle cx="3.5" cy="12" r="1.15" />
          <circle cx="8.5" cy="12" r="1.15" />
        </svg>
        <span>{{ dragGhost.label }}</span>
      </div>
    </Teleport>

    <!-- Right-Click Project Context Menu is rendered globally by <AeContextMenu /> -->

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
.project-compact-wrap {
  display: inline-flex;
  align-items: center;
  min-width: 0;
}

.plist-trigger--titlebar {
  height: 28px;
  padding: 0 9px;
  border-radius: 7px;
  border: 1px solid var(--ae-border-subtle);
  background: var(--ae-bg-surface);
  color: var(--ae-text-primary);
  max-width: 210px;
}

.plist-trigger--titlebar:hover,
.plist-trigger--titlebar.plist-trigger--open {
  border-color: var(--ae-border-default);
  background: var(--ae-bg-elevated);
}

.plist-trigger__grid {
  color: var(--ae-accent-primary);
  flex-shrink: 0;
}

.plist-trigger__label--titlebar {
  font-size: 12px;
  font-weight: 600;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.plist-layout-btn {
  display: inline-flex;
  align-items: center;
  gap: 5px;
  padding: 3px 6px;
  border-radius: 5px;
  border: none;
  background: transparent;
  color: var(--ae-text-muted);
  font-size: 11px;
  font-weight: 500;
  cursor: pointer;
  transition: color 120ms ease, background 120ms ease;
}

.plist-layout-btn:hover {
  color: var(--ae-text-primary);
  background: var(--ae-bg-hover);
}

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
  user-select: none;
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
  user-select: none;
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

.project-tabbar__tabs--dragging,
.project-tabbar__tabs--dragging * {
  cursor: grabbing !important;
  user-select: none;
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

.chrome-tab--notified {
  color: var(--ae-text-primary);
}

.chrome-tab--notified-emerald {
  box-shadow: inset 0 2px 0 var(--ae-emerald-fg);
}

.chrome-tab--notified-amber {
  box-shadow: inset 0 2px 0 var(--ae-amber-fg);
}

.chrome-tab--notified-rose {
  box-shadow: inset 0 2px 0 var(--ae-rose-fg);
}

.chrome-tab--notified-cyan {
  box-shadow: inset 0 2px 0 var(--ae-cyan-fg);
}

.chrome-tab__notified,
.plist-trigger__notified,
.plist-row__notified {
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

.chrome-tab__notified {
  cursor: pointer;
  animation: ae-pulse 1.8s ease-in-out infinite;
}

.chrome-tab__notified--amber,
.plist-row__notified--amber {
  border-color: var(--ae-amber-border);
  background: var(--ae-amber-bg);
  color: var(--ae-amber-fg);
}

.chrome-tab__notified--rose,
.plist-row__notified--rose {
  border-color: var(--ae-rose-border);
  background: var(--ae-rose-bg);
  color: var(--ae-rose-fg);
}

.chrome-tab__notified--cyan,
.plist-row__notified--cyan {
  border-color: var(--ae-cyan-border);
  background: var(--ae-cyan-bg);
  color: var(--ae-cyan-fg);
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
  user-select: none;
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

/* Colours and motion are global (styles/global.css); the tab strip only runs smaller. */
.sdot {
  width: 7px;
  height: 7px;
}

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

.plist-body--dragging,
.plist-body--dragging * {
  cursor: grabbing !important;
  user-select: none;
}

.plist-group-label {
  display: flex;
  align-items: center;
  justify-content: space-between;
  padding: 4px 8px 3px;
  font-size: 10.5px;
  font-weight: 650;
  letter-spacing: 0.04em;
  text-transform: uppercase;
  color: var(--ae-text-muted);
}

.plist-group-label--spaced {
  margin-top: 6px;
  padding-top: 8px;
  border-top: 1px solid var(--ae-border-subtle);
}

.plist-group-hint {
  font-weight: 500;
  text-transform: none;
  letter-spacing: 0;
  opacity: 0.8;
}

.plist-row {
  position: relative;
  display: flex;
  align-items: center;
  gap: 7px;
  padding: 6px 8px;
  border-radius: 7px;
  cursor: pointer;
  color: var(--ae-text-secondary);
  font-size: 12.5px;
  user-select: none;
  transition: background 110ms ease, color 110ms ease, opacity 110ms ease;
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

.plist-row--dragging {
  opacity: 0.38;
}

.plist-row--drop-top::before,
.plist-row--drop-bottom::after {
  content: '';
  position: absolute;
  left: 8px;
  right: 8px;
  height: 2px;
  border-radius: 2px;
  background: var(--ae-accent-primary);
  pointer-events: none;
  z-index: 4;
}

.plist-row--drop-top::before {
  top: -1px;
}

.plist-row--drop-bottom::after {
  bottom: -1px;
}

.plist-drag-handle {
  width: 14px;
  height: 20px;
  margin-left: -2px;
  margin-right: -2px;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  color: var(--ae-text-muted);
  opacity: 0.42;
  cursor: grab;
  flex-shrink: 0;
  transition: opacity 110ms ease, color 110ms ease;
}

.plist-row:hover .plist-drag-handle {
  opacity: 0.85;
}

.plist-drag-handle:hover {
  color: var(--ae-text-primary);
  opacity: 1;
}

.plist-drag-handle:active {
  cursor: grabbing;
}

.ptab-drag-ghost {
  position: fixed;
  left: 0;
  top: 0;
  z-index: 2000;
  pointer-events: none;
  display: inline-flex;
  align-items: center;
  gap: 6px;
  max-width: 220px;
  padding: 5px 10px;
  border-radius: 7px;
  background: var(--ae-bg-elevated, var(--ae-bg-surface));
  border: 1px solid var(--ae-accent-primary);
  color: var(--ae-text-primary);
  font-size: 12px;
  font-weight: 600;
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
  box-shadow: var(--ae-shadow-popover, 0 10px 26px rgba(0, 0, 0, 0.4));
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
  user-select: none;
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

.plist-row__rename-input {
  flex: 1;
  min-width: 0;
  height: 22px;
  padding: 0 6px;
  border-radius: 5px;
  border: 1px solid var(--ae-accent-primary);
  background: var(--ae-bg-canvas);
  color: var(--ae-text-primary);
  font-family: inherit;
  font-size: 12.5px;
  font-weight: 500;
  outline: none;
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
