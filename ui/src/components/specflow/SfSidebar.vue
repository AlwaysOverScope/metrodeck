<script setup lang="ts">
import { computed, nextTick, onMounted, onUnmounted, ref, watch } from 'vue';
import { useAppStore } from '@/stores/app';
import { useSpecFlowStore } from '@/stores/specflow';
import { shouldTriggerHoverRenameKey } from '@/utils/hoverRenameShortcut';
import AeBrandLogo from '@/components/AeBrandLogo.vue';
import SfStatusIcon from './SfStatusIcon.vue';
import type { NoteTreeEntry, AgentSessionSpec } from '@/types/protocol';
import type { SpecFlowStatus } from '@/types/specflow';
import {
  copyTextWithToast,
  openContextMenu,
  type ContextMenuItem,
} from '@/composables/useContextMenu';
import {
  buildNestedFolderTree,
  computeTreeDropTarget,
  flattenVisibleFolderTree,
  normalizeVaultRelPath,
  parentFolderOf,
  type FolderOrderMap,
  type FolderTreeNode,
  type TreeDropTarget,
} from '@/utils/folderTree';
import {
  applyTreeDropOrder,
  clearNoteTreeOrder,
  loadNoteTreeOrder,
  NOTE_TREE_ORDER_CHANGED_EVENT,
} from '@/utils/noteTreeOrder';
import { METRODECK_ENTRY_MIME } from '@/utils/canvasDrop';

const props = defineProps<{
  mode: 'specs' | 'agents';
  selectedAgentId: string | null;
  activeDrawer: 'inbox' | 'contracts' | 'memory' | 'routing' | 'history' | null;
}>();

const emit = defineEmits<{
  (e: 'update:mode', val: 'specs' | 'agents'): void;
  (e: 'select-spec', relPath: string): void;
  (e: 'select-spec-context', relPath: string): void;
  (e: 'select-spec-activity', relPath: string): void;
  (e: 'select-agent', agentId: string): void;
  (e: 'open-quick-ask'): void;
  (e: 'open-new-note', folder: string | null): void;
  (e: 'open-new-board', folder: string | null): void;
  (e: 'open-new-deck', folder: string | null): void;
  (e: 'open-new-folder', parentFolder: string | null): void;
  (e: 'move-entry', entry: NoteTreeEntry): void;
  (e: 'delete-entry', entry: NoteTreeEntry): void;
  (e: 'duplicate-entry', entry: NoteTreeEntry): void;
  (e: 'explore-entry', relPath: string): void;
  (e: 'history-entry', relPath: string): void;
  (e: 'export-pdf-entry', entry: NoteTreeEntry): void;
  (e: 'export-png-entry', entry: NoteTreeEntry): void;
  (e: 'export-pptx-entry', entry: NoteTreeEntry): void;
  (e: 'export-html-entry', entry: NoteTreeEntry): void;
  (e: 'open-new-agent'): void;
  (e: 'toggle-drawer', drawer: 'inbox' | 'contracts' | 'memory' | 'routing'): void;
}>();

const app = useAppStore();
const sf = useSpecFlowStore();

const sidebarWidth = ref<number>(loadSidebarWidth());
const draggingSpecPath = ref<string | null>(null);
const draggingKind = ref<'file' | 'folder' | null>(null);
const dropTarget = ref<TreeDropTarget | null>(null);
const treeOrderMap = ref<FolderOrderMap>(loadNoteTreeOrder(sf.projectId));
let hoverExpandTimer: ReturnType<typeof setTimeout> | null = null;
let hoverExpandFolder: string | null = null;
const permDropdownOpen = ref(false);
const permWrapEl = ref<HTMLElement | null>(null);
const busyPermKey = ref<string | null>(null);

function syncTreeOrderFromStorage() {
  treeOrderMap.value = loadNoteTreeOrder(sf.projectId);
}

watch(
  () => sf.projectId,
  () => {
    syncTreeOrderFromStorage();
  }
);

function clearHoverExpand() {
  if (hoverExpandTimer) {
    clearTimeout(hoverExpandTimer);
    hoverExpandTimer = null;
  }
  hoverExpandFolder = null;
}

function scheduleHoverExpand(folderPath: string) {
  if (!sf.collapsedFolders[folderPath]) {
    clearHoverExpand();
    return;
  }
  if (hoverExpandFolder === folderPath && hoverExpandTimer) return;
  clearHoverExpand();
  hoverExpandFolder = folderPath;
  hoverExpandTimer = setTimeout(() => {
    hoverExpandTimer = null;
    if (dropTarget.value?.position === 'inside' && dropTarget.value.targetPath === folderPath) {
      sf.collapsedFolders[folderPath] = false;
    }
    hoverExpandFolder = null;
  }, 550);
}

function loadSidebarWidth(): number {
  try {
    const raw = localStorage.getItem('metrodeck.specflow.sidebarWidth');
    const n = raw ? Number(raw) : NaN;
    if (Number.isFinite(n) && n >= 260 && n <= 460) return n;
  } catch {
    // ignore
  }
  return 316;
}

let resizing = false;
function startResize(ev: MouseEvent) {
  ev.preventDefault();
  resizing = true;
  const onMove = (e: MouseEvent) => {
    if (!resizing) return;
    const next = Math.min(460, Math.max(260, e.clientX));
    sidebarWidth.value = next;
  };
  const onUp = () => {
    resizing = false;
    try {
      localStorage.setItem('metrodeck.specflow.sidebarWidth', String(sidebarWidth.value));
    } catch {
      // ignore
    }
    window.removeEventListener('mousemove', onMove);
    window.removeEventListener('mouseup', onUp);
  };
  window.addEventListener('mousemove', onMove);
  window.addEventListener('mouseup', onUp);
}

function onDocClick(ev: MouseEvent) {
  if (!permDropdownOpen.value) return;
  const target = ev.target as Node | null;
  if (permWrapEl.value && target && !permWrapEl.value.contains(target)) {
    permDropdownOpen.value = false;
  }
}

const hoveredAgentId = ref<string | null>(null);
const renamingAgentId = ref<string | null>(null);
const renameAgentDraft = ref('');
const renameAgentInputEl = ref<HTMLInputElement | HTMLInputElement[] | null>(null);
let renameAgentFinalized = false;

function startInlineAgentRename(agent: AgentSessionSpec) {
  renamingAgentId.value = agent.entity_id;
  renameAgentDraft.value = sf.agentDisplayName(agent);
  renameAgentFinalized = false;
  void nextTick(() => {
    const raw = renameAgentInputEl.value;
    const el = Array.isArray(raw) ? raw[0] ?? null : raw;
    if (el) {
      el.focus();
      el.select();
    }
  });
}

function cancelInlineAgentRename() {
  renameAgentFinalized = true;
  renamingAgentId.value = null;
  renameAgentDraft.value = '';
}

async function commitInlineAgentRename(agent: AgentSessionSpec) {
  if (renameAgentFinalized || renamingAgentId.value !== agent.entity_id) return;
  renameAgentFinalized = true;
  const nextName = renameAgentDraft.value.trim();
  renamingAgentId.value = null;
  renameAgentDraft.value = '';
  if (!nextName || nextName === sf.agentDisplayName(agent)) return;
  try {
    await app.renameAgent(agent.entity_id, nextName);
    app.addToast('success', 'Session renamed', nextName);
  } catch (err) {
    app.addToast('danger', 'Rename failed', err instanceof Error ? err.message : String(err));
  }
}

function onDocKeydown(ev: KeyboardEvent) {
  if (ev.key === 'Escape') {
    if (renamingAgentId.value) {
      cancelInlineAgentRename();
      return;
    }
    if (permDropdownOpen.value) {
      permDropdownOpen.value = false;
    }
    return;
  }

  if (
    shouldTriggerHoverRenameKey(ev, {
      hasHoveredTarget: Boolean(hoveredAgentId.value),
      overlayOpen: app.commandPaletteOpen,
      alreadyRenaming: Boolean(renamingAgentId.value),
    }) &&
    hoveredAgentId.value
  ) {
    const agent = sf.projectAgents.find((a) => a.entity_id === hoveredAgentId.value);
    if (!agent) return;
    ev.preventDefault();
    ev.stopPropagation();
    startInlineAgentRename(agent);
  }
}

function onSidebarWindowBlur() {
  hoveredAgentId.value = null;
}

function clearHoveredAgent(entityId: string) {
  if (hoveredAgentId.value === entityId) {
    hoveredAgentId.value = null;
  }
}

onMounted(() => {
  document.addEventListener('mousedown', onDocClick);
  window.addEventListener('keydown', onDocKeydown);
  window.addEventListener('blur', onSidebarWindowBlur);
  window.addEventListener(NOTE_TREE_ORDER_CHANGED_EVENT, syncTreeOrderFromStorage);
});

onUnmounted(() => {
  resizing = false;
  clearHoverExpand();
  hoveredAgentId.value = null;
  document.removeEventListener('mousedown', onDocClick);
  window.removeEventListener('keydown', onDocKeydown);
  window.removeEventListener('blur', onSidebarWindowBlur);
  window.removeEventListener(NOTE_TREE_ORDER_CHANGED_EVENT, syncTreeOrderFromStorage);
});

type TreeNode = FolderTreeNode<NoteTreeEntry>;

const treeNodes = computed<TreeNode[]>(() => {
  const archived = new Set(
    Object.entries(sf.state.specs)
      .filter(([, m]) => m.archived)
      .map(([p]) => p)
  );
  const visible = sf.notesTree.filter(
    (e) =>
      e.kind === 'folder' ||
      (!sf.isContextPath(e.rel_path) && !archived.has(e.rel_path))
  );
  return buildNestedFolderTree(visible, treeOrderMap.value);
});

const flattenedTree = computed<TreeNode[]>(() =>
  flattenVisibleFolderTree(treeNodes.value, (relPath) => Boolean(sf.collapsedFolders[relPath]))
);

const pendingInteractiveList = computed(() =>
  sf.projectAgents
    .map((ag) => ({
      agent: ag,
      prompt: sf.transcriptsByAgent[ag.entity_id]?.interactive_prompt ?? null,
      linkedSpec: findLinkedSpecForAgent(ag.entity_id),
    }))
    .filter(
      (
        item
      ): item is {
        agent: (typeof sf.projectAgents)[number];
        prompt: NonNullable<typeof item.prompt>;
        linkedSpec: string | null;
      } => Boolean(item.prompt)
    )
);

const pendingInboxCount = computed(
  () => app.activeProjectPendingApprovals.length + pendingInteractiveList.value.length
);

function findLinkedSpecForAgent(agentId: string): string | null {
  for (const [path, meta] of Object.entries(sf.state.specs)) {
    if (meta.archived) continue;
    if (meta.linked_agent_ids.includes(agentId)) return path;
  }
  return null;
}

function requesterAgentForApproval(requesterId?: string | null) {
  if (!requesterId) return null;
  return app.agents.find((a) => a.entity_id === requesterId) ?? null;
}

async function acceptInteractiveFromDropdown(
  agentId: string,
  decision: 'allow_once' | 'allow_always' | 'deny',
  optionIndex: number
) {
  busyPermKey.value = `ip-${agentId}`;
  try {
    await app.respondAgentApproval(agentId, {
      decision,
      always_allow: decision === 'allow_always',
      option_index: optionIndex,
    });
    await sf.refreshAgentTranscript(agentId);
  } finally {
    busyPermKey.value = null;
  }
}

async function decideApprovalFromDropdown(approvalId: string, approve: boolean) {
  busyPermKey.value = `ap-${approvalId}`;
  try {
    await app.decideApproval(approvalId, { approve });
  } finally {
    busyPermKey.value = null;
  }
}

function jumpToPermissionContext(opts: { agentId?: string | null; specPath?: string | null }) {
  permDropdownOpen.value = false;
  if (opts.specPath) {
    emit('select-spec-activity', opts.specPath);
  } else if (opts.agentId) {
    emit('select-agent', opts.agentId);
  } else {
    emit('toggle-drawer', 'inbox');
  }
}

const memoryItemCount = computed(() =>
  sf.state.domain_memory.reduce((acc, m) => acc + m.items.length, 0)
);

function toggleFolder(relPath: string) {
  sf.collapsedFolders[relPath] = !sf.collapsedFolders[relPath];
}

function handleProjectChange(ev: Event) {
  const val = (ev.target as HTMLSelectElement).value;
  app.setActiveProject(val || null);
}

function onDragStartEntry(entry: NoteTreeEntry, ev: DragEvent) {
  draggingSpecPath.value = entry.rel_path;
  draggingKind.value = entry.kind === 'folder' ? 'folder' : 'file';
  if (ev.dataTransfer) {
    ev.dataTransfer.effectAllowed = 'copyMove';
    ev.dataTransfer.setData('text/plain', entry.rel_path);
    ev.dataTransfer.setData(
      METRODECK_ENTRY_MIME,
      JSON.stringify({
        rel_path: entry.rel_path,
        name: entry.name,
        kind: entry.kind,
        isBoard: sf.isBoardPath(entry.rel_path),
        isDeck: sf.isDeckPath(entry.rel_path),
      })
    );
  }
}

function getSiblingNamesForFolder(folderPath: string): string[] {
  const norm = normalizeVaultRelPath(folderPath);
  if (!norm) return treeNodes.value.map((n) => n.entry.name);
  const findFolder = (nodes: TreeNode[]): TreeNode | null => {
    for (const n of nodes) {
      if (n.isFolder && normalizeVaultRelPath(n.entry.rel_path) === norm) return n;
      if (n.children.length > 0) {
        const hit = findFolder(n.children);
        if (hit) return hit;
      }
    }
    return null;
  };
  const found = findFolder(treeNodes.value);
  return found ? found.children.map((c) => c.entry.name) : [];
}

function resolveRowDropTarget(node: TreeNode, ev: DragEvent): TreeDropTarget | null {
  const src = draggingSpecPath.value || ev.dataTransfer?.getData('text/plain') || '';
  const kind = draggingKind.value ?? 'file';
  if (!src) return null;
  const el = ev.currentTarget as HTMLElement | null;
  let yRatio = 0.5;
  if (el && ev.clientY > 0) {
    const rect = el.getBoundingClientRect();
    if (rect.height > 0) {
      yRatio = (ev.clientY - rect.top) / rect.height;
    }
  } else if (
    dropTarget.value &&
    dropTarget.value.targetPath === normalizeVaultRelPath(node.entry.rel_path)
  ) {
    return dropTarget.value;
  }
  return computeTreeDropTarget({
    sourcePath: src,
    sourceKind: kind,
    targetPath: node.entry.rel_path,
    targetKind: node.isFolder ? 'folder' : 'file',
    targetParentFolder: node.parentFolder,
    yRatio,
  });
}

function autoScrollTreeContainer(container: HTMLElement | null, clientY: number) {
  if (!container || clientY <= 0) return;
  const rect = container.getBoundingClientRect();
  const edge = 36;
  if (clientY < rect.top + edge) {
    container.scrollTop -= Math.max(4, Math.round((rect.top + edge - clientY) * 0.45));
  } else if (clientY > rect.bottom - edge) {
    container.scrollTop += Math.max(4, Math.round((clientY - (rect.bottom - edge)) * 0.45));
  }
}

function onDragOverRow(node: TreeNode, ev: DragEvent) {
  if (!draggingSpecPath.value || !draggingKind.value) return;
  autoScrollTreeContainer(
    (ev.currentTarget as HTMLElement | null)?.closest('.sf-tree-scroll') as HTMLElement | null,
    ev.clientY
  );
  const target = resolveRowDropTarget(node, ev);
  if (!target) {
    dropTarget.value = null;
    clearHoverExpand();
    return;
  }
  ev.preventDefault();
  if (ev.dataTransfer) ev.dataTransfer.dropEffect = 'move';
  dropTarget.value = target;
  if (target.position === 'inside') {
    scheduleHoverExpand(target.targetPath);
  } else {
    clearHoverExpand();
  }
}

function onDragOverRoot(ev: DragEvent) {
  if (!draggingSpecPath.value || !draggingKind.value) return;
  autoScrollTreeContainer(
    (ev.currentTarget as HTMLElement | null)?.closest('.sf-tree-scroll') as HTMLElement | null,
    ev.clientY
  );
  ev.preventDefault();
  if (ev.dataTransfer) ev.dataTransfer.dropEffect = 'move';
  dropTarget.value = { position: 'root-end', targetPath: '', destFolder: '' };
  clearHoverExpand();
}

async function commitTreeDrop(src: string, kind: 'file' | 'folder', target: TreeDropTarget) {
  const normSrc = normalizeVaultRelPath(src);
  const srcParent = parentFolderOf(normSrc);
  const srcName = normSrc.split('/').pop() || normSrc;
  const destFolder = normalizeVaultRelPath(target.destFolder);
  const anchorName =
    target.position === 'before' || target.position === 'after'
      ? normalizeVaultRelPath(target.targetPath).split('/').pop() || null
      : null;

  const currentSiblings = getSiblingNamesForFolder(destFolder);

  if (srcParent === destFolder) {
    treeOrderMap.value = applyTreeDropOrder(sf.projectId, {
      currentSiblingNames: currentSiblings,
      destFolder,
      movedName: srcName,
      position: target.position,
      anchorName,
    });
    return;
  }

  const movedPath = await sf.moveSpecToFolder(normSrc, destFolder);
  if (!movedPath) return;
  const movedName = normalizeVaultRelPath(movedPath).split('/').pop() || srcName;
  treeOrderMap.value = applyTreeDropOrder(sf.projectId, {
    currentSiblingNames: currentSiblings,
    destFolder,
    movedName,
    position: target.position,
    anchorName,
    prevParentFolder: srcParent,
    prevName: srcName,
  });
}

async function onDropOnRow(node: TreeNode, ev: DragEvent) {
  ev.preventDefault();
  const src = draggingSpecPath.value || ev.dataTransfer?.getData('text/plain') || '';
  const kind = draggingKind.value ?? 'file';
  const target = resolveRowDropTarget(node, ev);
  onDragEnd();
  if (!src || !target) return;
  await commitTreeDrop(src, kind, target);
}

async function onDropOnRoot(ev: DragEvent) {
  ev.preventDefault();
  const src = draggingSpecPath.value || ev.dataTransfer?.getData('text/plain') || '';
  const kind = draggingKind.value ?? 'file';
  onDragEnd();
  if (!src) return;
  await commitTreeDrop(src, kind, { position: 'root-end', targetPath: '', destFolder: '' });
}

function onDragEnd() {
  draggingSpecPath.value = null;
  draggingKind.value = null;
  dropTarget.value = null;
  clearHoverExpand();
}

function onTreeDragLeave(ev: DragEvent) {
  const container = ev.currentTarget as HTMLElement | null;
  const related = ev.relatedTarget as Node | null;
  if (container && related && container.contains(related)) return;
  dropTarget.value = null;
  clearHoverExpand();
}

function openTreeEntryMenu(ev: MouseEvent, entry: NoteTreeEntry) {
  const isFolder = entry.kind === 'folder';
  const items: ContextMenuItem[] = [];
  if (isFolder) {
    const collapsed = Boolean(sf.collapsedFolders[entry.rel_path]);
    items.push(
      {
        id: 'sf-toggle-folder',
        label: collapsed ? 'Expand Folder' : 'Collapse Folder',
        icon: 'folder',
        action: () => toggleFolder(entry.rel_path),
      },
      {
        id: 'sf-new-note-here',
        label: 'New Note Here',
        icon: 'plus',
        separatorBefore: true,
        action: () => {
          sf.collapsedFolders[entry.rel_path] = false;
          emit('open-new-note', entry.rel_path);
        },
      },
      {
        id: 'sf-new-board-here',
        label: 'New Canvas Board Here',
        icon: 'plus',
        action: () => {
          sf.collapsedFolders[entry.rel_path] = false;
          emit('open-new-board', entry.rel_path);
        },
      },
      {
        id: 'sf-new-deck-here',
        label: 'New Presentation Here',
        icon: 'plus',
        action: () => {
          sf.collapsedFolders[entry.rel_path] = false;
          emit('open-new-deck', entry.rel_path);
        },
      },
      {
        id: 'sf-new-subfolder-here',
        label: 'New Subfolder Here',
        icon: 'folder',
        action: () => {
          sf.collapsedFolders[entry.rel_path] = false;
          emit('open-new-folder', entry.rel_path);
        },
      },
      {
        id: 'sf-move-folder',
        label: 'Move Folder…',
        icon: 'folder',
        separatorBefore: true,
        action: () => emit('move-entry', entry),
      },
      {
        id: 'sf-copy-folder-path',
        label: 'Copy Path',
        icon: 'copy',
        action: () => copyTextWithToast(entry.rel_path, 'folder path', app.addToast),
      },
      {
        id: 'sf-delete-folder',
        label: 'Delete Folder',
        icon: 'trash',
        danger: true,
        separatorBefore: true,
        action: () => emit('delete-entry', entry),
      }
    );
  } else {
    const isBoard = sf.isBoardPath(entry.rel_path);
    const isDeck = sf.isDeckPath(entry.rel_path);
    const currentStatus = sf.getSpecStatus(entry.rel_path);
    const statusChoices: Array<{ id: SpecFlowStatus; label: string }> = [
      { id: 'draft', label: 'Draft' },
      { id: 'ready_review', label: 'Ready for Review' },
      { id: 'completed', label: 'Completed' },
    ];
    const currentOwnerId = sf.getSpecOwnerId(entry.rel_path);
    const ownerItems: ContextMenuItem[] = [];
    if (sf.assignableOwnerAgents.length > 0 || currentOwnerId) {
      ownerItems.push({
        id: 'sf-owner-auto',
        label: 'Owner: Auto (Coordinator)',
        icon: !currentOwnerId ? 'check' : 'unpin',
        hint: !currentOwnerId ? 'Current' : undefined,
        separatorBefore: true,
        action: () => sf.setSpecOwner(entry.rel_path, null),
      });
      for (const ag of sf.assignableOwnerAgents.slice(0, 8)) {
        const isCurrent = currentOwnerId === ag.entity_id;
        ownerItems.push({
          id: `sf-owner-${ag.entity_id}`,
          label: `Owner: ${sf.agentDisplayName(ag)}`,
          icon: isCurrent ? 'check' : 'pin',
          hint: isCurrent ? 'Owner' : typeof ag.runtime === 'string' ? ag.runtime : undefined,
          action: () => sf.setSpecOwner(entry.rel_path, ag.entity_id),
        });
      }
    }
    items.push(
      {
        id: 'sf-open-entry',
        label: isBoard ? 'Open Canvas Board' : isDeck ? 'Open Presentation' : 'Open Spec',
        icon: 'open',
        action: () => emit('select-spec', entry.rel_path),
      },
      {
        id: 'sf-open-context',
        label: 'Open Twin .context',
        icon: 'code',
        action: () => emit('select-spec-context', entry.rel_path),
      },
      {
        id: 'sf-explore-entry',
        label: 'Explore with Agents',
        icon: 'play',
        action: () => emit('explore-entry', entry.rel_path),
      },
      {
        id: 'sf-history-entry',
        label: 'Version History',
        icon: 'info',
        action: () => emit('history-entry', entry.rel_path),
      },
      ...(isDeck
        ? [
            {
              id: 'sf-export-pptx',
              label: 'Export as PowerPoint (.pptx)',
              icon: 'external' as const,
              action: () => emit('export-pptx-entry', entry),
            },
          ]
        : []),
      {
        id: 'sf-export-pdf',
        label: 'Export as PDF',
        icon: 'external' as const,
        action: () => emit('export-pdf-entry', entry),
      },
      ...(isDeck
        ? [
            {
              id: 'sf-export-html',
              label: 'Export Standalone HTML',
              icon: 'external' as const,
              action: () => emit('export-html-entry', entry),
            },
          ]
        : []),
      ...(isBoard
        ? [
            {
              id: 'sf-export-png',
              label: 'Export as PNG',
              icon: 'external' as const,
              action: () => emit('export-png-entry', entry),
            },
          ]
        : []),
      ...ownerItems,
      {
        id: 'sf-duplicate-entry',
        label: isBoard ? 'Duplicate Board' : isDeck ? 'Duplicate Presentation' : 'Duplicate Spec',
        icon: 'copy',
        separatorBefore: true,
        action: () => emit('duplicate-entry', entry),
      },
      {
        id: 'sf-move-entry',
        label: 'Move to Folder…',
        icon: 'folder',
        action: () => emit('move-entry', entry),
      },
      {
        id: 'sf-copy-entry-path',
        label: 'Copy Path',
        icon: 'copy',
        action: () => copyTextWithToast(entry.rel_path, 'path', app.addToast),
      },
      ...statusChoices.map((st, idx) => ({
        id: `sf-status-${st.id}`,
        label: `Status: ${st.label}`,
        icon: (currentStatus === st.id ? 'check' : 'edit') as 'check' | 'edit',
        hint: currentStatus === st.id ? 'Current' : undefined,
        separatorBefore: idx === 0,
        action: () => sf.setSpecStatus(entry.rel_path, st.id),
      })),
      {
        id: 'sf-delete-entry',
        label: isBoard ? 'Delete Board' : isDeck ? 'Delete Presentation' : 'Delete Spec',
        icon: 'trash',
        danger: true,
        separatorBefore: true,
        action: () => emit('delete-entry', entry),
      }
    );
  }

  openContextMenu(ev, {
    title: isFolder ? entry.name : sf.displayNameForPath(entry.rel_path),
    subtitle: entry.rel_path,
    items,
  });
}

function openTreeBackgroundMenu(ev: MouseEvent) {
  const hasFolders = sf.notesTree.some((e) => e.kind === 'folder');
  const items: ContextMenuItem[] = [
    {
      id: 'sf-bg-new-note',
      label: 'New Spec Note',
      icon: 'plus',
      action: () => emit('open-new-note', null),
    },
    {
      id: 'sf-bg-new-board',
      label: 'New Spatial Canvas Board',
      icon: 'plus',
      action: () => emit('open-new-board', null),
    },
    {
      id: 'sf-bg-new-deck',
      label: 'New Presentation',
      icon: 'plus',
      action: () => emit('open-new-deck', null),
    },
    {
      id: 'sf-bg-new-folder',
      label: 'New Folder',
      icon: 'folder',
      action: () => emit('open-new-folder', null),
    },
  ];
  if (hasFolders) {
    items.push(
      {
        id: 'sf-bg-expand-all',
        label: 'Expand All Folders',
        icon: 'folder',
        separatorBefore: true,
        action: () => sf.expandAllFolders(),
      },
      {
        id: 'sf-bg-collapse-all',
        label: 'Collapse All Folders',
        icon: 'folder',
        action: () => sf.collapseAllFolders(),
      }
    );
  }
  if (Object.keys(treeOrderMap.value).length > 0) {
    items.push({
      id: 'sf-bg-reset-order',
      label: 'Reset to A–Z Order',
      icon: 'refresh',
      separatorBefore: !hasFolders,
      action: () => {
        clearNoteTreeOrder(sf.projectId);
        treeOrderMap.value = {};
      },
    });
  }
  items.push({
    id: 'sf-bg-refresh',
    label: 'Refresh Tree',
    icon: 'refresh',
    separatorBefore: true,
    action: () => sf.refreshNotesTree(),
  });
  openContextMenu(ev, {
    title: 'Specs & Boards',
    items,
  });
}

function openTreeEntryByPath(ev: MouseEvent, relPath: string) {
  const entry = sf.notesTree.find((e) => e.rel_path === relPath);
  if (entry) {
    openTreeEntryMenu(ev, entry);
  }
}

function openAgentContextMenu(ev: MouseEvent, agent: AgentSessionSpec) {
  openContextMenu(ev, {
    title: sf.agentDisplayName(agent),
    subtitle: `${sf.getAgentMeta(agent.entity_id).domain} · ${agent.model || agent.runtime}`,
    items: [
      {
        id: 'sf-agent-open-chat',
        label: 'Open Agent Chat',
        icon: 'chat',
        action: () => emit('select-agent', agent.entity_id),
      },
      {
        id: 'sf-agent-rename',
        label: 'Rename Session',
        hint: 'F2',
        icon: 'edit',
        action: () => startInlineAgentRename(agent),
      },
      {
        id: 'sf-agent-routing',
        label: 'Configure Routing',
        icon: 'settings',
        action: () => emit('toggle-drawer', 'routing'),
      },
      {
        id: 'sf-agent-copy-id',
        label: 'Copy Agent ID',
        icon: 'copy',
        separatorBefore: true,
        action: () => copyTextWithToast(agent.entity_id, 'agent ID', app.addToast),
      },
    ],
  });
}
</script>

<template>
  <aside
    class="sf-sidebar"
    :style="{ width: `${sidebarWidth}px` }"
  >
    <!-- Top Header: Brand Logo + Title-Style Project Selector -->
    <div class="sf-sb-brand">
      <AeBrandLogo :size="24" />
      <div class="sf-proj-wrap">
        <select
          class="sf-proj-select"
          :value="app.activeProject?.id ?? ''"
          aria-label="Select Project"
          @change="handleProjectChange"
        >
          <option v-if="app.projects.length === 0" value="">Default Workspace</option>
          <option v-for="p in app.projects" :key="p.id" :value="p.id">
            {{ p.name }}
          </option>
        </select>
        <svg class="sf-proj-caret" width="12" height="12" viewBox="0 0 16 16" fill="none">
          <path
            d="M4.5 6.5L8 10L11.5 6.5"
            stroke="currentColor"
            stroke-width="1.6"
            stroke-linecap="round"
            stroke-linejoin="round"
          />
        </svg>
      </div>
    </div>

    <!-- Internal Mode Toggle: Specs | Agents + Permissions Notification Icon -->
    <div class="sf-sb-controls">
      <div ref="permWrapEl" class="sf-mode-row">
        <div class="sf-seg" role="tablist" aria-label="SpecFlow Mode">
          <button
            type="button"
            role="tab"
            class="sf-seg__btn"
            :class="{ 'is-active': props.mode === 'specs' }"
            :aria-selected="props.mode === 'specs'"
            @click="emit('update:mode', 'specs')"
          >
            Specs
          </button>
          <button
            type="button"
            role="tab"
            class="sf-seg__btn"
            :class="{ 'is-active': props.mode === 'agents' }"
            :aria-selected="props.mode === 'agents'"
            @click="emit('update:mode', 'agents')"
          >
            Agents
            <span v-if="sf.projectAgents.length" class="sf-seg__count">
              {{ sf.projectAgents.length }}
            </span>
          </button>
        </div>

        <!-- Permissions Icon Tab with Live Notification Badge & Actionable Dropdown -->
        <button
          type="button"
          class="sf-perm-trigger"
          :class="{
            'is-open': permDropdownOpen,
            'has-alerts': pendingInboxCount > 0,
          }"
          :aria-expanded="permDropdownOpen"
          aria-haspopup="true"
          :title="
            pendingInboxCount > 0
              ? `${pendingInboxCount} permission request${pendingInboxCount === 1 ? '' : 's'} waiting`
              : 'Permissions (all clear)'
          "
          @click="permDropdownOpen = !permDropdownOpen"
        >
          <svg width="15" height="15" viewBox="0 0 18 18" fill="none" aria-hidden="true">
            <path
              d="M9 2.2L14.5 4.4V8.7C14.5 12.1 12.2 14.7 9 15.8C5.8 14.7 3.5 12.1 3.5 8.7V4.4L9 2.2Z"
              stroke="currentColor"
              stroke-width="1.5"
              stroke-linejoin="round"
            />
            <path
              v-if="pendingInboxCount > 0"
              d="M9 6.1V9.6M9 12H9.01"
              stroke="currentColor"
              stroke-width="1.7"
              stroke-linecap="round"
            />
            <path
              v-else
              d="M6.8 9.2L8.3 10.7L11.4 7.4"
              stroke="currentColor"
              stroke-width="1.5"
              stroke-linecap="round"
              stroke-linejoin="round"
            />
          </svg>
          <span v-if="pendingInboxCount > 0" class="sf-perm-notif">
            {{ pendingInboxCount }}
          </span>
        </button>

        <!-- Permissions Dropdown List -->
        <div
          v-if="permDropdownOpen"
          v-edge-guard
          class="sf-perm-dropdown"
          role="dialog"
          aria-label="Agent Permission Requests"
        >
          <div class="sf-perm-dd__head">
            <div class="sf-perm-dd__title">
              <span>Permissions</span>
              <span
                v-if="pendingInboxCount > 0"
                class="sf-perm-dd__count"
              >
                {{ pendingInboxCount }}
              </span>
            </div>
            <button
              type="button"
              class="sf-perm-dd__link"
              @click="
                permDropdownOpen = false;
                emit('toggle-drawer', 'inbox');
              "
            >
              Full Inbox
            </button>
          </div>

          <div class="sf-perm-dd__list">
            <div v-if="pendingInboxCount === 0" class="sf-perm-dd__empty">
              All clear — no agents requesting permissions right now.
            </div>

            <!-- Live ACP / Tmux Tool Permission Prompts -->
            <div
              v-for="item in pendingInteractiveList"
              :key="`dd-ip-${item.agent.entity_id}`"
              class="sf-perm-dd__item"
            >
              <div class="sf-perm-dd__item-head">
                <SfStatusIcon status="needs_input" :size="12" />
                <strong class="sf-perm-dd__who">
                  {{ sf.agentDisplayName(item.agent) }}
                </strong>
                <span
                  class="sf-mach-pill"
                  :class="`sf-mach-pill--${sf.getMachineLabelForAgent(item.agent).cls}`"
                >
                  {{ sf.getMachineLabelForAgent(item.agent).label }}
                </span>
                <span v-if="item.prompt.tool_name" class="sf-perm-dd__tool">
                  {{ item.prompt.tool_name }}
                </span>
              </div>

              <div v-if="item.linkedSpec" class="sf-perm-dd__spec">
                Spec: {{ sf.displayNameForPath(item.linkedSpec) }}
              </div>

              <p class="sf-perm-dd__msg">{{ item.prompt.prompt_text }}</p>

              <div class="sf-perm-dd__acts">
                <button
                  type="button"
                  class="sf-dd-btn sf-dd-btn--accept"
                  :disabled="busyPermKey === `ip-${item.agent.entity_id}`"
                  @click="acceptInteractiveFromDropdown(item.agent.entity_id, 'allow_once', 0)"
                >
                  Accept
                </button>
                <button
                  type="button"
                  class="sf-dd-btn"
                  :disabled="busyPermKey === `ip-${item.agent.entity_id}`"
                  @click="acceptInteractiveFromDropdown(item.agent.entity_id, 'allow_always', 1)"
                >
                  Always
                </button>
                <button
                  type="button"
                  class="sf-dd-btn sf-dd-btn--deny"
                  :disabled="busyPermKey === `ip-${item.agent.entity_id}`"
                  @click="acceptInteractiveFromDropdown(item.agent.entity_id, 'deny', 2)"
                >
                  Deny
                </button>
                <button
                  type="button"
                  class="sf-dd-btn sf-dd-btn--jump"
                  title="Jump to agent / spec for full context"
                  @click="
                    jumpToPermissionContext({
                      agentId: item.agent.entity_id,
                      specPath: item.linkedSpec,
                    })
                  "
                >
                  Jump to ↗
                </button>
              </div>
            </div>

            <!-- Control-Plane Pending Approvals -->
            <div
              v-for="ap in app.activeProjectPendingApprovals"
              :key="`dd-ap-${ap.id}`"
              class="sf-perm-dd__item"
            >
              <div class="sf-perm-dd__item-head">
                <SfStatusIcon status="needs_input" :size="12" />
                <strong class="sf-perm-dd__who">
                  {{
                    requesterAgentForApproval(ap.requester_entity_id)
                      ? sf.agentDisplayName(requesterAgentForApproval(ap.requester_entity_id)!)
                      : ap.title
                  }}
                </strong>
                <span v-if="ap.target" class="sf-perm-dd__tool">
                  {{ ap.target }}
                </span>
              </div>

              <div class="sf-perm-dd__title-line">{{ ap.title }}</div>
              <p v-if="ap.summary" class="sf-perm-dd__msg">{{ ap.summary }}</p>

              <div class="sf-perm-dd__acts">
                <button
                  type="button"
                  class="sf-dd-btn sf-dd-btn--accept"
                  :disabled="busyPermKey === `ap-${ap.id}`"
                  @click="decideApprovalFromDropdown(ap.id, true)"
                >
                  Accept
                </button>
                <button
                  type="button"
                  class="sf-dd-btn sf-dd-btn--deny"
                  :disabled="busyPermKey === `ap-${ap.id}`"
                  @click="decideApprovalFromDropdown(ap.id, false)"
                >
                  Deny
                </button>
                <button
                  type="button"
                  class="sf-dd-btn sf-dd-btn--jump"
                  title="Jump to requester context"
                  @click="
                    jumpToPermissionContext({
                      agentId: ap.requester_entity_id ?? null,
                      specPath: ap.requester_entity_id
                        ? findLinkedSpecForAgent(ap.requester_entity_id)
                        : null,
                    })
                  "
                >
                  Jump to ↗
                </button>
              </div>
            </div>
          </div>
        </div>
      </div>

      <button
        type="button"
        class="sf-quick-ask-btn"
        @click="emit('open-quick-ask')"
      >
        <svg width="13" height="13" viewBox="0 0 16 16" fill="none">
          <circle cx="7" cy="7" r="4.8" stroke="currentColor" stroke-width="1.5" />
          <path d="M10.7 10.7L14 14" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" />
        </svg>
        <span>Quick Ask</span>
        <kbd class="sf-kbd">Ctrl K</kbd>
      </button>
    </div>

    <!-- SPECS MODE: TWO HALVES (Top: Specs & Boards, Bottom: Working Team) -->
    <div v-if="props.mode === 'specs'" class="sf-sb-split">
      <!-- Top Half: Specs & Boards Tree -->
      <section
        class="sf-sb-half sf-sb-half--tree"
        :class="{ 'is-drop-root': dropTarget?.position === 'root-end' }"
        @dragover="onDragOverRoot($event)"
        @drop="onDropOnRoot($event)"
      >
        <div class="sf-sb-sec-head">
          <span>Specs &amp; Boards</span>
          <div class="sf-sb-sec-acts">
            <button
              type="button"
              class="sf-icon-btn"
              title="New Spec Note"
              @click="emit('open-new-note', null)"
            >
              <svg width="13" height="13" viewBox="0 0 16 16" fill="none">
                <path d="M8 3.2V12.8M3.2 8H12.8" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" />
              </svg>
            </button>
            <button
              type="button"
              class="sf-icon-btn"
              title="New Spatial Canvas Board"
              @click="emit('open-new-board', null)"
            >
              <svg width="13" height="13" viewBox="0 0 16 16" fill="none">
                <rect x="2.2" y="2.2" width="5" height="5" rx="1.2" stroke="currentColor" stroke-width="1.4" />
                <rect x="8.8" y="8.8" width="5" height="5" rx="1.2" stroke="currentColor" stroke-width="1.4" />
                <path d="M7.2 4.7H11.3V8.8" stroke="currentColor" stroke-width="1.3" stroke-linecap="round" />
              </svg>
            </button>
            <button
              type="button"
              class="sf-icon-btn"
              data-testid="sf-new-deck-btn"
              title="New Presentation (.deck.json)"
              aria-label="New Presentation"
              @click="emit('open-new-deck', null)"
            >
              <svg width="13" height="13" viewBox="0 0 16 16" fill="none" aria-hidden="true">
                <rect x="2" y="2.5" width="12" height="8.2" rx="1.4" stroke="currentColor" stroke-width="1.35" />
                <path d="M8 10.7v2.8M5.4 13.5h5.2" stroke="currentColor" stroke-width="1.35" stroke-linecap="round" />
                <path d="M6.7 5.2 9.9 6.7 6.7 8.2V5.2Z" stroke="currentColor" stroke-width="1.2" stroke-linejoin="round" />
              </svg>
            </button>
            <button
              type="button"
              class="sf-icon-btn"
              title="New Folder"
              @click="emit('open-new-folder', null)"
            >
              <svg width="13" height="13" viewBox="0 0 16 16" fill="none">
                <path
                  d="M2.2 4.5C2.2 3.7 2.8 3.1 3.6 3.1H6.5L7.9 4.6H12.4C13.2 4.6 13.8 5.2 13.8 6V11.8C13.8 12.6 13.2 13.2 12.4 13.2H3.6C2.8 13.2 2.2 12.6 2.2 11.8V4.5Z"
                  stroke="currentColor"
                  stroke-width="1.35"
                />
              </svg>
            </button>
          </div>
        </div>

        <div
          class="sf-tree-scroll"
          :class="{ 'is-drop-root': draggingSpecPath !== null && dropTarget?.position === 'root-end' }"
          @contextmenu="openTreeBackgroundMenu"
          @dragover="onDragOverRoot($event)"
          @dragleave="onTreeDragLeave($event)"
          @drop="onDropOnRoot($event)"
        >
          <div v-if="sf.loadingTree && flattenedTree.length === 0" class="sf-sb-empty">
            Loading specs…
          </div>
          <div v-else-if="flattenedTree.length === 0" class="sf-sb-empty">
            No specs yet. Click <strong>+</strong> above to create a Spec Note or Canvas Board.
          </div>

          <template v-for="node in flattenedTree" :key="node.entry.rel_path">
            <!-- Folder Row -->
            <div
              v-if="node.isFolder"
              class="sf-tree-row sf-tree-row--folder"
              :data-rel-path="node.entry.rel_path"
              :class="{
                'is-drop-target':
                  dropTarget?.position === 'inside' && dropTarget.targetPath === node.entry.rel_path,
                'is-drop-before':
                  dropTarget?.position === 'before' && dropTarget.targetPath === node.entry.rel_path,
                'is-drop-after':
                  dropTarget?.position === 'after' && dropTarget.targetPath === node.entry.rel_path,
                'is-dragging': draggingSpecPath === node.entry.rel_path,
                'is-nested': node.depth > 0,
              }"
              :style="{ paddingLeft: `${10 + node.depth * 14}px` }"
              draggable="true"
              @click="toggleFolder(node.entry.rel_path)"
              @contextmenu.prevent.stop="openTreeEntryMenu($event, node.entry)"
              @dragstart.stop="onDragStartEntry(node.entry, $event)"
              @dragend="onDragEnd"
              @dragover.stop="onDragOverRow(node, $event)"
              @drop.stop="onDropOnRow(node, $event)"
            >
              <svg class="sf-drag-grip" width="8" height="12" viewBox="0 0 8 12" fill="none" aria-hidden="true">
                <circle cx="2" cy="2.5" r="0.95" fill="currentColor" />
                <circle cx="6" cy="2.5" r="0.95" fill="currentColor" />
                <circle cx="2" cy="6" r="0.95" fill="currentColor" />
                <circle cx="6" cy="6" r="0.95" fill="currentColor" />
                <circle cx="2" cy="9.5" r="0.95" fill="currentColor" />
                <circle cx="6" cy="9.5" r="0.95" fill="currentColor" />
              </svg>
              <svg
                class="sf-tree-chev"
                :class="{ 'is-collapsed': sf.collapsedFolders[node.entry.rel_path] }"
                width="10"
                height="10"
                viewBox="0 0 16 16"
                fill="none"
              >
                <path
                  d="M4.5 6L8 9.5L11.5 6"
                  stroke="currentColor"
                  stroke-width="1.6"
                  stroke-linecap="round"
                  stroke-linejoin="round"
                />
              </svg>
              <SfStatusIcon
                v-if="sf.getFolderStatus(node.entry.rel_path) !== 'completed'"
                :status="sf.getFolderStatus(node.entry.rel_path)"
                :size="12"
              />
              <svg
                v-else
                class="sf-folder-glyph"
                width="13"
                height="13"
                viewBox="0 0 16 16"
                fill="none"
              >
                <path
                  d="M2.2 4.6C2.2 3.8 2.8 3.2 3.6 3.2H6.4L7.8 4.6H12.4C13.2 4.6 13.8 5.2 13.8 6V11.8C13.8 12.6 13.2 13.2 12.4 13.2H3.6C2.8 13.2 2.2 12.6 2.2 11.8V4.6Z"
                  stroke="currentColor"
                  stroke-width="1.3"
                />
              </svg>
              <span class="sf-tree-label">{{ node.entry.name }}</span>
              <button
                type="button"
                class="sf-tree-add"
                title="New Subfolder inside folder"
                aria-label="New Subfolder inside folder"
                @click.stop="emit('open-new-folder', node.entry.rel_path)"
              >
                <svg width="11" height="11" viewBox="0 0 16 16" fill="none" aria-hidden="true">
                  <path
                    d="M2.2 4.5C2.2 3.7 2.8 3.1 3.6 3.1H6.5L7.9 4.6H12.4C13.2 4.6 13.8 5.2 13.8 6V11.8C13.8 12.6 13.2 13.2 12.4 13.2H3.6C2.8 13.2 2.2 12.6 2.2 11.8V4.5Z"
                    stroke="currentColor"
                    stroke-width="1.35"
                  />
                  <path d="M8 7v3.6M6.2 8.8h3.6" stroke="currentColor" stroke-width="1.35" stroke-linecap="round" />
                </svg>
              </button>
              <button
                type="button"
                class="sf-tree-add"
                title="New Note inside folder"
                aria-label="New Note inside folder"
                @click.stop="emit('open-new-note', node.entry.rel_path)"
              >
                +
              </button>
              <button
                type="button"
                class="sf-tree-add"
                title="Folder actions"
                aria-label="Folder actions"
                @click.stop="openTreeEntryMenu($event, node.entry)"
              >
                ···
              </button>
            </div>

            <!-- File Row (Spec Note or Canvas Board) -->
            <div
              v-else
              role="button"
              tabindex="0"
              class="sf-tree-row sf-tree-row--file"
              :data-rel-path="node.entry.rel_path"
              :class="{
                'is-active': sf.activeSpecPath === node.entry.rel_path,
                'is-dragging': draggingSpecPath === node.entry.rel_path,
                'is-drop-before':
                  dropTarget?.position === 'before' && dropTarget.targetPath === node.entry.rel_path,
                'is-drop-after':
                  dropTarget?.position === 'after' && dropTarget.targetPath === node.entry.rel_path,
                'is-nested': node.depth > 0,
              }"
              :style="{ paddingLeft: `${16 + node.depth * 14}px` }"
              draggable="true"
              @click="emit('select-spec', node.entry.rel_path)"
              @keydown.enter.prevent="emit('select-spec', node.entry.rel_path)"
              @keydown.space.prevent="emit('select-spec', node.entry.rel_path)"
              @contextmenu.prevent.stop="openTreeEntryMenu($event, node.entry)"
              @dragstart.stop="onDragStartEntry(node.entry, $event)"
              @dragend="onDragEnd"
              @dragover.stop="onDragOverRow(node, $event)"
              @drop.stop="onDropOnRow(node, $event)"
            >
              <svg class="sf-drag-grip" width="8" height="12" viewBox="0 0 8 12" fill="none" aria-hidden="true">
                <circle cx="2" cy="2.5" r="0.95" fill="currentColor" />
                <circle cx="6" cy="2.5" r="0.95" fill="currentColor" />
                <circle cx="2" cy="6" r="0.95" fill="currentColor" />
                <circle cx="6" cy="6" r="0.95" fill="currentColor" />
                <circle cx="2" cy="9.5" r="0.95" fill="currentColor" />
                <circle cx="6" cy="9.5" r="0.95" fill="currentColor" />
              </svg>
              <SfStatusIcon :status="sf.getSpecStatus(node.entry.rel_path)" :size="13" />
              <span class="sf-tree-label">{{ sf.displayNameForPath(node.entry.rel_path) }}</span>
              <span
                v-if="sf.getOwnerAgentForSpec(node.entry.rel_path)"
                class="sf-doc-kind sf-doc-kind--owner"
                :title="`Document owner: ${sf.agentDisplayName(sf.getOwnerAgentForSpec(node.entry.rel_path)!)}`"
              >
                {{ sf.agentDisplayName(sf.getOwnerAgentForSpec(node.entry.rel_path)!) }}
              </span>
              <span
                v-if="sf.hasContextForSpec(node.entry.rel_path)"
                class="sf-doc-kind sf-doc-kind--ctx"
                :title="`Open twin .context layer (${sf.contextPathForSpec(node.entry.rel_path)})`"
                @click.stop="emit('select-spec-context', node.entry.rel_path)"
              >
                ctx
              </span>
              <span
                v-if="sf.isBoardPath(node.entry.rel_path)"
                class="sf-doc-kind"
                title="Spatial Canvas Board"
              >
                Canvas
              </span>
              <span
                v-else-if="sf.isDeckPath(node.entry.rel_path)"
                class="sf-doc-kind sf-doc-kind--deck"
                title="Presentation Deck (.deck.json)"
              >
                Deck
              </span>
            </div>
          </template>

          <div
            v-if="draggingSpecPath !== null"
            class="sf-root-drop-bar"
            :class="{ 'is-active': dropTarget?.position === 'root-end' }"
            @dragover.stop="onDragOverRoot($event)"
            @drop.stop="onDropOnRoot($event)"
          >
            Drop here to move to root
          </div>
        </div>
      </section>

      <!-- Bottom Half: Working Team (Active Agents + Linked Specs Underneath) -->
      <section class="sf-sb-half sf-sb-half--team">
        <div class="sf-sb-sec-head">
          <span>Working Team</span>
          <span class="sf-sb-count">{{ sf.workingTeamEntries.length }}</span>
        </div>

        <div class="sf-team-scroll">
          <div v-if="sf.workingTeamEntries.length === 0" class="sf-sb-empty">
            No active agents right now. Run <strong>Explore</strong> on any spec to dispatch.
          </div>

          <div
            v-for="entry in sf.workingTeamEntries"
            :key="entry.agent.entity_id"
            class="sf-team-item"
          >
            <button
              type="button"
              class="sf-team-agent-row"
              :title="`${sf.agentDisplayName(entry.agent)} — click to open, F2 to rename`"
              @click="renamingAgentId !== entry.agent.entity_id && emit('select-agent', entry.agent.entity_id)"
              @mouseenter="hoveredAgentId = entry.agent.entity_id"
              @mouseleave="clearHoveredAgent(entry.agent.entity_id)"
              @contextmenu.prevent.stop="openAgentContextMenu($event, entry.agent)"
            >
              <SfStatusIcon :status="entry.status" :size="13" />
              <input
                v-if="renamingAgentId === entry.agent.entity_id"
                ref="renameAgentInputEl"
                v-model="renameAgentDraft"
                type="text"
                class="sf-agent-rename-input"
                aria-label="Rename session"
                @click.stop
                @keydown.enter.prevent="commitInlineAgentRename(entry.agent)"
                @keydown.esc.prevent="cancelInlineAgentRename"
                @blur="commitInlineAgentRename(entry.agent)"
              />
              <span v-else class="sf-team-agent-name">{{ sf.agentDisplayName(entry.agent) }}</span>
              <span
                class="sf-mach-pill"
                :class="`sf-mach-pill--${sf.getMachineLabelForAgent(entry.agent).cls}`"
              >
                {{ sf.getMachineLabelForAgent(entry.agent).label }}
              </span>
            </button>

            <div v-if="entry.specPaths.length > 0" class="sf-team-specs">
              <button
                v-for="sp in entry.specPaths"
                :key="sp"
                type="button"
                class="sf-team-spec-link"
                :class="{ 'is-active': sf.activeSpecPath === sp }"
                @click="emit('select-spec', sp)"
                @contextmenu.prevent.stop="openTreeEntryByPath($event, sp)"
              >
                <span class="sf-team-branch" />
                <span class="sf-tree-label">{{ sf.displayNameForPath(sp) }}</span>
              </button>
            </div>
          </div>
        </div>
      </section>
    </div>

    <!-- AGENTS MODE: LIVE MULTI-MACHINE TEAM ROSTER -->
    <div v-else class="sf-sb-agents">
      <div class="sf-sb-sec-head">
        <span>Team Agents</span>
        <button
          type="button"
          class="sf-btn-mini"
          @click="emit('open-new-agent')"
        >
          + New Agent
        </button>
      </div>

      <div class="sf-agents-scroll">
        <div v-if="sf.projectAgents.length === 0" class="sf-sb-empty">
          No agents in this project yet. Click <strong>+ New Agent</strong> or run <strong>Explore</strong> to auto-spawn.
        </div>

        <button
          v-for="ag in sf.projectAgents"
          :key="ag.entity_id"
          type="button"
          class="sf-agent-card"
          :class="{ 'is-active': props.selectedAgentId === ag.entity_id }"
          :title="`${sf.agentDisplayName(ag)} — click to open, F2 to rename`"
          @click="renamingAgentId !== ag.entity_id && emit('select-agent', ag.entity_id)"
          @mouseenter="hoveredAgentId = ag.entity_id"
          @mouseleave="clearHoveredAgent(ag.entity_id)"
          @contextmenu.prevent.stop="openAgentContextMenu($event, ag)"
        >
          <div class="sf-agent-card__top">
            <SfStatusIcon :status="sf.getAgentStatus(ag)" :size="13" />
            <input
              v-if="renamingAgentId === ag.entity_id"
              ref="renameAgentInputEl"
              v-model="renameAgentDraft"
              type="text"
              class="sf-agent-rename-input"
              aria-label="Rename session"
              @click.stop
              @keydown.enter.prevent="commitInlineAgentRename(ag)"
              @keydown.esc.prevent="cancelInlineAgentRename"
              @blur="commitInlineAgentRename(ag)"
            />
            <span v-else class="sf-agent-card__name">{{ sf.agentDisplayName(ag) }}</span>
            <span
              class="sf-mach-pill"
              :class="`sf-mach-pill--${sf.getMachineLabelForAgent(ag).cls}`"
            >
              {{ sf.getMachineLabelForAgent(ag).label }}
            </span>
          </div>
          <div class="sf-agent-card__sub">
            <span>{{ sf.getAgentMeta(ag.entity_id).domain }}</span>
            <span>·</span>
            <span>{{ ag.model || ag.runtime }}</span>
            <span>·</span>
            <span>{{ ag.transport || 'tmux' }}</span>
          </div>
        </button>
      </div>
    </div>

    <!-- Footer Drawers: Inbox, Contracts, Memory, Routing -->
    <footer class="sf-sb-footer">
      <button
        type="button"
        class="sf-foot-btn"
        :class="{ 'is-active': props.activeDrawer === 'inbox', 'is-alert': pendingInboxCount > 0 }"
        @click="emit('toggle-drawer', 'inbox')"
      >
        <span>Inbox</span>
        <span v-if="pendingInboxCount > 0" class="sf-foot-badge sf-foot-badge--alert">
          {{ pendingInboxCount }}
        </span>
      </button>
      <button
        type="button"
        class="sf-foot-btn"
        :class="{ 'is-active': props.activeDrawer === 'contracts' }"
        @click="emit('toggle-drawer', 'contracts')"
      >
        <span>Contracts</span>
        <span v-if="sf.archivedContracts.length" class="sf-foot-badge">
          {{ sf.archivedContracts.length }}
        </span>
      </button>
      <button
        type="button"
        class="sf-foot-btn"
        :class="{ 'is-active': props.activeDrawer === 'memory' }"
        @click="emit('toggle-drawer', 'memory')"
      >
        <span>Memory</span>
        <span v-if="memoryItemCount" class="sf-foot-badge">{{ memoryItemCount }}</span>
      </button>
      <button
        type="button"
        class="sf-foot-btn"
        :class="{ 'is-active': props.activeDrawer === 'routing' }"
        @click="emit('toggle-drawer', 'routing')"
      >
        <span>Routing</span>
      </button>
    </footer>

    <!-- Drag resize handle -->
    <div class="sf-sb-resizer" @mousedown="startResize" />
  </aside>
</template>

<style scoped>
.sf-sidebar {
  position: relative;
  flex-shrink: 0;
  height: 100%;
  display: flex;
  flex-direction: column;
  background: var(--ae-bg-elevated, #10121a);
  border-right: 1px solid var(--ae-border-subtle, rgba(255, 255, 255, 0.08));
  user-select: none;
}

.sf-sb-brand {
  display: flex;
  align-items: center;
  gap: 10px;
  padding: 12px 14px 10px;
  border-bottom: 1px solid var(--ae-border-subtle, rgba(255, 255, 255, 0.06));
}

.sf-proj-wrap {
  position: relative;
  flex: 1 1 auto;
  min-width: 0;
  display: flex;
  align-items: center;
}

.sf-proj-select {
  appearance: none;
  width: 100%;
  padding: 4px 22px 4px 2px;
  border: none;
  background: transparent;
  color: var(--ae-text-primary, #f3f4fa);
  font-size: 14.5px;
  font-weight: 700;
  letter-spacing: -0.01em;
  cursor: pointer;
  outline: none;
  text-overflow: ellipsis;
}

.sf-proj-select option {
  background: var(--ae-bg-surface, #141722);
  color: var(--ae-text-primary, #f3f4fa);
}

.sf-proj-caret {
  position: absolute;
  right: 2px;
  pointer-events: none;
  color: var(--ae-text-muted, #8a92a6);
}

.sf-sb-controls {
  padding: 10px 12px;
  display: flex;
  flex-direction: column;
  gap: 8px;
  border-bottom: 1px solid var(--ae-border-subtle, rgba(255, 255, 255, 0.06));
}

.sf-mode-row {
  position: relative;
  display: flex;
  align-items: center;
  gap: 6px;
}

.sf-seg {
  flex: 1 1 auto;
  display: grid;
  grid-template-columns: 1fr 1fr;
  padding: 3px;
  border-radius: 8px;
  background: var(--ae-bg-base, #0b0d12);
  border: 1px solid var(--ae-border-subtle, rgba(255, 255, 255, 0.07));
}

.sf-perm-trigger {
  position: relative;
  width: 34px;
  height: 34px;
  flex-shrink: 0;
  border-radius: 8px;
  border: 1px solid var(--ae-border-subtle, rgba(255, 255, 255, 0.09));
  background: var(--ae-bg-base, #0b0d12);
  color: var(--ae-text-muted, #8a92a6);
  display: inline-flex;
  align-items: center;
  justify-content: center;
  cursor: pointer;
  transition: border-color 0.14s ease, color 0.14s ease, background 0.14s ease;
}

.sf-perm-trigger:hover,
.sf-perm-trigger.is-open {
  border-color: var(--ae-border-default, rgba(255, 255, 255, 0.2));
  color: var(--ae-text-primary, #f3f4fa);
  background: var(--ae-bg-surface, #161925);
}

.sf-perm-trigger.has-alerts {
  border-color: color-mix(in srgb, var(--ae-amber-fg, #f59e0b) 60%, transparent);
  background: color-mix(in srgb, var(--ae-amber-fg, #f59e0b) 14%, var(--ae-bg-base, #0b0d12));
  color: var(--ae-amber-fg, #fbbf24);
}

.sf-perm-notif {
  position: absolute;
  top: -5px;
  right: -5px;
  min-width: 17px;
  height: 17px;
  padding: 0 4px;
  border-radius: 999px;
  background: var(--ae-amber-fg, #f59e0b);
  color: #0b0d12;
  font-size: 10px;
  font-weight: 800;
  line-height: 17px;
  text-align: center;
  box-shadow: 0 0 0 2px var(--ae-bg-elevated, #10121a);
}

.sf-perm-dropdown {
  position: absolute;
  top: calc(100% + 6px);
  left: 0;
  width: 340px;
  max-width: min(360px, calc(100vw - 24px));
  max-height: 440px;
  border-radius: 11px;
  background: var(--ae-bg-surface, #151824);
  border: 1px solid color-mix(in srgb, var(--ae-amber-fg, #f59e0b) 32%, var(--ae-border-default, rgba(255, 255, 255, 0.16)));
  box-shadow: 0 18px 42px rgba(0, 0, 0, 0.6);
  z-index: 60;
  display: flex;
  flex-direction: column;
  overflow: hidden;
  user-select: text;
}

.sf-perm-dd__head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  padding: 10px 12px;
  border-bottom: 1px solid var(--ae-border-subtle, rgba(255, 255, 255, 0.08));
}

.sf-perm-dd__title {
  display: flex;
  align-items: center;
  gap: 7px;
  font-size: 12px;
  font-weight: 700;
  letter-spacing: 0.03em;
  text-transform: uppercase;
  color: var(--ae-text-primary, #f3f4fa);
}

.sf-perm-dd__count {
  font-size: 10.5px;
  padding: 1px 6px;
  border-radius: 999px;
  background: var(--ae-amber-fg, #f59e0b);
  color: #0b0d12;
  font-weight: 800;
}

.sf-perm-dd__link {
  border: none;
  background: transparent;
  color: var(--ae-text-muted, #8a92a6);
  font-size: 11.5px;
  cursor: pointer;
  padding: 2px 4px;
}

.sf-perm-dd__link:hover {
  color: var(--ae-text-primary, #f3f4fa);
}

.sf-perm-dd__list {
  overflow-y: auto;
  display: flex;
  flex-direction: column;
}

.sf-perm-dd__empty {
  padding: 20px 14px;
  font-size: 12.5px;
  color: var(--ae-text-muted, #8a92a6);
  text-align: center;
}

.sf-perm-dd__item {
  padding: 11px 12px;
  border-bottom: 1px solid var(--ae-border-subtle, rgba(255, 255, 255, 0.07));
  display: flex;
  flex-direction: column;
  gap: 6px;
}

.sf-perm-dd__item:last-child {
  border-bottom: none;
}

.sf-perm-dd__item-head {
  display: flex;
  align-items: center;
  gap: 6px;
  flex-wrap: wrap;
}

.sf-perm-dd__who {
  font-size: 12.5px;
  color: var(--ae-text-primary, #f3f4fa);
}

.sf-perm-dd__tool {
  font-family: var(--ae-font-mono, monospace);
  font-size: 10.5px;
  padding: 1px 5px;
  border-radius: 4px;
  background: rgba(255, 255, 255, 0.07);
  color: var(--ae-text-secondary, #b5bccb);
  max-width: 140px;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.sf-perm-dd__spec {
  font-size: 11px;
  color: var(--ae-accent-primary, #a59bff);
}

.sf-perm-dd__title-line {
  font-size: 12px;
  font-weight: 600;
  color: var(--ae-text-primary, #f3f4fa);
}

.sf-perm-dd__msg {
  margin: 0;
  font-size: 12px;
  line-height: 1.45;
  color: var(--ae-text-secondary, #b5bccb);
  display: -webkit-box;
  -webkit-line-clamp: 3;
  -webkit-box-orient: vertical;
  overflow: hidden;
  white-space: pre-wrap;
}

.sf-perm-dd__acts {
  display: flex;
  align-items: center;
  gap: 6px;
  margin-top: 2px;
  flex-wrap: wrap;
}

.sf-dd-btn {
  height: 25px;
  padding: 0 8px;
  border-radius: 6px;
  border: 1px solid var(--ae-border-default, rgba(255, 255, 255, 0.16));
  background: transparent;
  color: var(--ae-text-primary, #f3f4fa);
  font-size: 11px;
  font-weight: 600;
  cursor: pointer;
}

.sf-dd-btn:disabled {
  opacity: 0.45;
  cursor: wait;
}

.sf-dd-btn--accept {
  background: var(--ae-amber-fg, #f59e0b);
  border-color: var(--ae-amber-fg, #f59e0b);
  color: #0b0d12;
  font-weight: 700;
}

.sf-dd-btn--deny {
  border-color: color-mix(in srgb, var(--ae-danger-fg, #f87171) 45%, transparent);
  color: var(--ae-danger-fg, #f87171);
}

.sf-dd-btn--jump {
  margin-left: auto;
  border-color: transparent;
  color: var(--ae-accent-primary, #a59bff);
}

.sf-dd-btn--jump:hover {
  background: color-mix(in srgb, var(--ae-accent-primary, #8b7dff) 14%, transparent);
}

.sf-seg__btn {
  height: 27px;
  border: none;
  border-radius: 6px;
  background: transparent;
  color: var(--ae-text-muted, #8a92a6);
  font-size: 12.5px;
  font-weight: 600;
  cursor: pointer;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  gap: 6px;
}

.sf-seg__btn.is-active {
  background: var(--ae-bg-surface, #1a1e2c);
  color: var(--ae-text-primary, #f3f4fa);
}

.sf-seg__count {
  font-size: 10.5px;
  padding: 0 5px;
  border-radius: 999px;
  background: rgba(255, 255, 255, 0.08);
  color: var(--ae-text-secondary, #b5bccb);
}

.sf-quick-ask-btn {
  height: 31px;
  padding: 0 10px;
  border-radius: 7px;
  border: 1px solid var(--ae-border-subtle, rgba(255, 255, 255, 0.08));
  background: var(--ae-bg-base, #0b0d12);
  color: var(--ae-text-muted, #8a92a6);
  font-size: 12px;
  display: flex;
  align-items: center;
  gap: 8px;
  cursor: pointer;
}

.sf-quick-ask-btn:hover {
  border-color: var(--ae-border-default, rgba(255, 255, 255, 0.16));
  color: var(--ae-text-primary, #f3f4fa);
}

.sf-kbd {
  margin-left: auto;
  font-family: var(--ae-font-mono, monospace);
  font-size: 10px;
  padding: 1px 5px;
  border-radius: 4px;
  border: 1px solid var(--ae-border-subtle, rgba(255, 255, 255, 0.1));
  color: var(--ae-text-muted, #8a92a6);
}

/* Specs Split Layout */
.sf-sb-split {
  flex: 1 1 auto;
  min-height: 0;
  display: flex;
  flex-direction: column;
}

.sf-sb-half {
  display: flex;
  flex-direction: column;
  min-height: 0;
}

.sf-sb-half--tree {
  flex: 1 1 56%;
  border-bottom: 1px solid var(--ae-border-subtle, rgba(255, 255, 255, 0.07));
}

.sf-sb-half--tree.is-drop-root {
  background: color-mix(in srgb, var(--ae-accent-primary, #8b7dff) 5%, transparent);
}

.sf-sb-half--team {
  flex: 1 1 44%;
}

.sf-sb-sec-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  padding: 10px 12px 6px;
  font-size: 11px;
  font-weight: 700;
  letter-spacing: 0.05em;
  text-transform: uppercase;
  color: var(--ae-text-muted, #8a92a6);
}

.sf-sb-sec-acts {
  display: flex;
  align-items: center;
  gap: 3px;
}

.sf-icon-btn {
  width: 22px;
  height: 22px;
  border: none;
  border-radius: 5px;
  background: transparent;
  color: var(--ae-text-muted, #8a92a6);
  display: inline-flex;
  align-items: center;
  justify-content: center;
  cursor: pointer;
}

.sf-icon-btn:hover {
  background: rgba(255, 255, 255, 0.07);
  color: var(--ae-text-primary, #f3f4fa);
}

.sf-sb-count {
  font-size: 11px;
  color: var(--ae-text-muted, #8a92a6);
}

.sf-tree-scroll,
.sf-team-scroll,
.sf-agents-scroll {
  flex: 1 1 auto;
  overflow-y: auto;
  padding: 2px 6px 10px;
  display: flex;
  flex-direction: column;
  gap: 1px;
}

.sf-sb-empty {
  padding: 12px 10px;
  font-size: 12px;
  line-height: 1.45;
  color: var(--ae-text-muted, #8a92a6);
}

.sf-tree-row {
  position: relative;
  width: 100%;
  display: flex;
  align-items: center;
  gap: 6px;
  padding: 5px 8px;
  border: none;
  border-radius: 6px;
  background: transparent;
  color: var(--ae-text-secondary, #b5bccb);
  font-size: 12.5px;
  cursor: pointer;
  text-align: left;
  user-select: none;
}

.sf-drag-grip {
  flex-shrink: 0;
  opacity: 0;
  color: var(--ae-text-muted, #8a92a6);
  cursor: grab;
  transition: opacity 0.12s ease;
}

.sf-tree-row:hover .sf-drag-grip,
.sf-tree-row.is-dragging .sf-drag-grip {
  opacity: 0.65;
}

.sf-tree-row.is-dragging .sf-drag-grip {
  cursor: grabbing;
}

.sf-tree-row:hover {
  background: rgba(255, 255, 255, 0.05);
  color: var(--ae-text-primary, #f3f4fa);
}

.sf-tree-row--file.is-active {
  background: color-mix(in srgb, var(--ae-accent-primary, #8b7dff) 16%, transparent);
  color: var(--ae-text-primary, #f3f4fa);
  font-weight: 600;
}

.sf-tree-row--folder {
  font-weight: 500;
}

.sf-tree-row--folder.is-drop-target {
  outline: 1.5px solid var(--ae-accent-primary, #8b7dff);
  background: color-mix(in srgb, var(--ae-accent-primary, #8b7dff) 14%, transparent);
}

.sf-tree-row.is-drop-before::before,
.sf-tree-row.is-drop-after::after {
  content: '';
  position: absolute;
  left: 8px;
  right: 8px;
  height: 2px;
  border-radius: 2px;
  background: var(--ae-accent-primary, #8b7dff);
  pointer-events: none;
  z-index: 3;
}

.sf-tree-row.is-drop-before::before {
  top: -1px;
}

.sf-tree-row.is-drop-after::after {
  bottom: -1px;
}

.sf-tree-row.is-dragging {
  opacity: 0.45;
}

.sf-tree-scroll.is-drop-root {
  outline: 1.5px dashed color-mix(in srgb, var(--ae-accent-primary, #8b7dff) 60%, transparent);
  outline-offset: -3px;
  border-radius: 8px;
}

.sf-root-drop-bar {
  margin-top: 6px;
  padding: 6px 10px;
  border-radius: 6px;
  border: 1px dashed var(--ae-border-default, rgba(255, 255, 255, 0.16));
  color: var(--ae-text-muted, #8a92a6);
  font-size: 11px;
  text-align: center;
  transition: border-color 0.12s ease, background-color 0.12s ease, color 0.12s ease;
}

.sf-root-drop-bar.is-active {
  border-color: var(--ae-accent-primary, #8b7dff);
  background: color-mix(in srgb, var(--ae-accent-primary, #8b7dff) 12%, transparent);
  color: var(--ae-text-primary, #f3f4fa);
}

.sf-tree-chev {
  flex-shrink: 0;
  transition: transform 0.12s ease;
  opacity: 0.7;
}

.sf-tree-chev.is-collapsed {
  transform: rotate(-90deg);
}

.sf-folder-glyph {
  flex-shrink: 0;
  color: var(--ae-text-muted, #8a92a6);
}

.sf-tree-label {
  flex: 1 1 auto;
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.sf-tree-add {
  opacity: 0;
  width: 18px;
  height: 18px;
  border: none;
  border-radius: 4px;
  background: transparent;
  color: var(--ae-text-muted, #8a92a6);
  cursor: pointer;
  font-size: 13px;
  line-height: 1;
}

.sf-tree-row--folder:hover .sf-tree-add {
  opacity: 1;
}

.sf-tree-add:hover {
  background: rgba(255, 255, 255, 0.1);
  color: var(--ae-text-primary, #f3f4fa);
}

.sf-doc-kind {
  font-size: 10px;
  padding: 1px 5px;
  border-radius: 4px;
  background: rgba(255, 255, 255, 0.06);
  color: var(--ae-text-muted, #8a92a6);
}

.sf-doc-kind--ctx {
  font-family: var(--ae-font-mono, monospace);
  background: color-mix(in srgb, var(--ae-accent-primary, #8b7dff) 16%, transparent);
  color: var(--ae-accent-primary, #a59bff);
}

.sf-doc-kind--ctx:hover {
  background: color-mix(in srgb, var(--ae-accent-primary, #8b7dff) 28%, transparent);
}

.sf-doc-kind--deck {
  background: color-mix(in srgb, var(--ae-emerald-fg, #34d399) 16%, transparent);
  color: var(--ae-emerald-fg, #34d399);
}

.sf-doc-kind--owner {
  max-width: 78px;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  background: color-mix(in srgb, var(--ae-accent-primary, #8b7dff) 12%, transparent);
  color: var(--ae-text-secondary, #c7cee0);
  border: 1px solid color-mix(in srgb, var(--ae-accent-primary, #8b7dff) 28%, transparent);
}

/* Working Team */
.sf-team-item {
  display: flex;
  flex-direction: column;
  margin-bottom: 4px;
}

.sf-team-agent-row {
  display: flex;
  align-items: center;
  gap: 7px;
  padding: 5px 8px;
  border: none;
  border-radius: 6px;
  background: transparent;
  color: var(--ae-text-primary, #f3f4fa);
  font-size: 12.5px;
  font-weight: 600;
  cursor: pointer;
  text-align: left;
}

.sf-team-agent-row:hover {
  background: rgba(255, 255, 255, 0.05);
}

.sf-team-agent-name {
  flex: 1 1 auto;
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.sf-mach-pill {
  font-size: 10px;
  padding: 1px 6px;
  border-radius: 999px;
  background: rgba(255, 255, 255, 0.07);
  color: var(--ae-text-muted, #8a92a6);
  max-width: 84px;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.sf-mach-pill--gpu {
  background: color-mix(in srgb, var(--ae-emerald-fg, #34d399) 15%, transparent);
  color: var(--ae-emerald-fg, #34d399);
}

.sf-mach-pill--homelab {
  background: color-mix(in srgb, var(--ae-accent-primary, #8b7dff) 16%, transparent);
  color: var(--ae-accent-primary, #a59bff);
}

.sf-team-specs {
  display: flex;
  flex-direction: column;
  padding-left: 16px;
}

.sf-team-spec-link {
  display: flex;
  align-items: center;
  gap: 6px;
  padding: 3px 8px;
  border: none;
  border-radius: 5px;
  background: transparent;
  color: var(--ae-text-muted, #8a92a6);
  font-size: 12px;
  cursor: pointer;
  text-align: left;
}

.sf-team-spec-link:hover,
.sf-team-spec-link.is-active {
  color: var(--ae-text-primary, #f3f4fa);
  background: rgba(255, 255, 255, 0.04);
}

.sf-team-branch {
  width: 8px;
  height: 8px;
  border-left: 1px solid var(--ae-border-default, rgba(255, 255, 255, 0.18));
  border-bottom: 1px solid var(--ae-border-default, rgba(255, 255, 255, 0.18));
  border-bottom-left-radius: 2px;
  transform: translateY(-2px);
  flex-shrink: 0;
}

/* Agents mode list */
.sf-sb-agents {
  flex: 1 1 auto;
  min-height: 0;
  display: flex;
  flex-direction: column;
}

.sf-btn-mini {
  border: 1px solid var(--ae-border-default, rgba(255, 255, 255, 0.14));
  border-radius: 5px;
  background: transparent;
  color: var(--ae-text-secondary, #b5bccb);
  font-size: 11px;
  font-weight: 600;
  padding: 2px 7px;
  cursor: pointer;
  text-transform: none;
  letter-spacing: 0;
}

.sf-btn-mini:hover {
  border-color: var(--ae-accent-primary, #8b7dff);
  color: var(--ae-text-primary, #f3f4fa);
}

.sf-agent-card {
  width: 100%;
  display: flex;
  flex-direction: column;
  gap: 4px;
  padding: 8px 9px;
  border: 1px solid transparent;
  border-radius: 7px;
  background: transparent;
  cursor: pointer;
  text-align: left;
}

.sf-agent-card:hover {
  background: rgba(255, 255, 255, 0.04);
}

.sf-agent-card.is-active {
  background: color-mix(in srgb, var(--ae-accent-primary, #8b7dff) 14%, transparent);
  border-color: color-mix(in srgb, var(--ae-accent-primary, #8b7dff) 36%, transparent);
}

.sf-agent-card__top {
  display: flex;
  align-items: center;
  gap: 7px;
}

.sf-agent-card__name {
  flex: 1 1 auto;
  min-width: 0;
  font-size: 12.5px;
  font-weight: 600;
  color: var(--ae-text-primary, #f3f4fa);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.sf-agent-rename-input {
  flex: 1 1 auto;
  min-width: 0;
  height: 20px;
  padding: 0 5px;
  border-radius: 4px;
  border: 1px solid var(--ae-accent-primary, #8b7dff);
  background: var(--ae-bg-canvas, #0b0d12);
  color: var(--ae-text-primary, #f3f4fa);
  font-family: inherit;
  font-size: 12px;
  font-weight: 600;
  outline: none;
}

.sf-agent-card__sub {
  display: flex;
  align-items: center;
  gap: 5px;
  font-size: 11px;
  color: var(--ae-text-muted, #8a92a6);
  padding-left: 20px;
}

/* Footer drawers */
.sf-sb-footer {
  display: grid;
  grid-template-columns: repeat(2, 1fr);
  gap: 4px;
  padding: 8px 10px 10px;
  border-top: 1px solid var(--ae-border-subtle, rgba(255, 255, 255, 0.07));
}

.sf-foot-btn {
  height: 29px;
  padding: 0 9px;
  border-radius: 6px;
  border: 1px solid transparent;
  background: transparent;
  color: var(--ae-text-secondary, #b5bccb);
  font-size: 11.5px;
  font-weight: 600;
  display: flex;
  align-items: center;
  justify-content: space-between;
  cursor: pointer;
}

.sf-foot-btn:hover {
  background: rgba(255, 255, 255, 0.05);
  color: var(--ae-text-primary, #f3f4fa);
}

.sf-foot-btn.is-active {
  background: color-mix(in srgb, var(--ae-accent-primary, #8b7dff) 16%, transparent);
  color: var(--ae-text-primary, #f3f4fa);
}

.sf-foot-btn.is-alert {
  border-color: color-mix(in srgb, var(--ae-amber-fg, #f59e0b) 45%, transparent);
  color: var(--ae-amber-fg, #fbbf24);
}

.sf-foot-badge {
  font-size: 10px;
  padding: 0 5px;
  border-radius: 999px;
  background: rgba(255, 255, 255, 0.09);
  color: var(--ae-text-secondary, #b5bccb);
}

.sf-foot-badge--alert {
  background: var(--ae-amber-fg, #f59e0b);
  color: #0b0d12;
  font-weight: 700;
}

.sf-sb-resizer {
  position: absolute;
  top: 0;
  right: -3px;
  width: 6px;
  height: 100%;
  cursor: col-resize;
  z-index: 15;
}

.sf-sb-resizer:hover {
  background: color-mix(in srgb, var(--ae-accent-primary, #8b7dff) 35%, transparent);
}
</style>
