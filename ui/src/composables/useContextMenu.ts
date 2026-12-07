import { reactive } from 'vue';
import type { Router } from 'vue-router';
import type { Project } from '@/types/protocol';

export type ContextMenuIcon =
  | 'open'
  | 'chat'
  | 'terminal'
  | 'code'
  | 'folder'
  | 'info'
  | 'edit'
  | 'copy'
  | 'pin'
  | 'unpin'
  | 'refresh'
  | 'play'
  | 'stop'
  | 'close'
  | 'trash'
  | 'check'
  | 'deny'
  | 'external'
  | 'split'
  | 'power'
  | 'quote'
  | 'plus'
  | 'settings';

export interface ContextMenuItem {
  id: string;
  label: string;
  hint?: string;
  icon?: ContextMenuIcon;
  danger?: boolean;
  disabled?: boolean;
  separatorBefore?: boolean;
  action: () => void | Promise<void>;
}

export interface ContextMenuRequest {
  title?: string;
  subtitle?: string;
  items: ContextMenuItem[];
  onClose?: () => void;
}

export interface ContextMenuState {
  open: boolean;
  x: number;
  y: number;
  title: string;
  subtitle: string;
  items: ContextMenuItem[];
  onClose?: () => void;
}

export const contextMenuState = reactive<ContextMenuState>({
  open: false,
  x: 0,
  y: 0,
  title: '',
  subtitle: '',
  items: [],
  onClose: undefined,
});

export function openContextMenu(ev: MouseEvent, req: ContextMenuRequest) {
  ev.preventDefault();
  ev.stopPropagation();

  const estimatedWidth = 248;
  const visibleItems = req.items.filter(Boolean);
  const sepCount = visibleItems.filter((i) => i.separatorBefore).length;
  const headerHeight = req.title ? 46 : 8;
  const estimatedHeight = Math.min(440, headerHeight + visibleItems.length * 32 + sepCount * 9 + 14);

  const vw = typeof window !== 'undefined' ? window.innerWidth : 1280;
  const vh = typeof window !== 'undefined' ? window.innerHeight : 720;
  const x = Math.max(8, Math.min(ev.clientX, vw - estimatedWidth - 8));
  const y = Math.max(8, Math.min(ev.clientY, vh - estimatedHeight - 8));

  contextMenuState.open = true;
  contextMenuState.x = x;
  contextMenuState.y = y;
  contextMenuState.title = req.title ?? '';
  contextMenuState.subtitle = req.subtitle ?? '';
  contextMenuState.items = visibleItems;
  contextMenuState.onClose = req.onClose;
}

export function closeContextMenu() {
  if (!contextMenuState.open) return;
  const cb = contextMenuState.onClose;
  contextMenuState.open = false;
  contextMenuState.items = [];
  contextMenuState.title = '';
  contextMenuState.subtitle = '';
  contextMenuState.onClose = undefined;
  cb?.();
}

export async function copyTextWithToast(
  text: string,
  label: string,
  addToast: (tone: 'info' | 'success' | 'warning' | 'danger', title: string, detail?: string) => void
) {
  try {
    await navigator.clipboard.writeText(text);
    addToast('success', `Copied ${label}`, text.length > 80 ? `${text.slice(0, 77)}…` : text);
  } catch {
    addToast('info', label, text);
  }
}

export interface ProjectMenuDeps {
  app: {
    setActiveProject: (id: string | null) => void;
    closeProjectResources: (id: string, opts?: { remove_sessions?: boolean }) => Promise<unknown>;
    requestDeleteProject: (project: Project) => void;
    openInVsCode: (req: { project_id?: string; path?: string; mode?: 'desktop' | 'web' }) => Promise<unknown>;
    addToast: (tone: 'info' | 'success' | 'warning' | 'danger', title: string, detail?: string) => void;
    agents: Array<{ project_id?: string | null; status?: string }>;
    browserTabs: Array<{ project_id?: string | null }>;
    platform?: { is_mobile?: boolean } | null;
  };
  settings?: {
    favoriteProjectIds: string[];
    toggleFavoriteProject: (id: string) => void;
  };
  router: Router;
  onRename?: (project: Project) => void;
  afterAction?: () => void;
}

/**
 * Unified right-click context menu items for any Project across the Project Dropdown,
 * Project Tabs Bar, Projects View, Dashboard, and WorkView.
 */
export function buildProjectContextMenu(
  project: Project,
  deps: ProjectMenuDeps
): ContextMenuRequest {
  const { app, settings, router, onRename, afterAction } = deps;
  const isPinned = settings ? settings.favoriteProjectIds.includes(project.id) : false;
  const sessionCount = app.agents.filter((a) => a.project_id === project.id).length;
  const tabCount = app.browserTabs.filter((t) => t.project_id === project.id).length;
  const activeCount = sessionCount + tabCount;
  const isMobile = Boolean(app.platform?.is_mobile);

  const items: ContextMenuItem[] = [
    {
      id: 'open-work',
      label: 'Open Workspace',
      icon: 'open',
      action: () => {
        app.setActiveProject(project.id);
        afterAction?.();
        void router.push('/');
      },
    },
    {
      id: 'open-code',
      label: 'Open Code & Diffs',
      icon: 'code',
      action: () => {
        app.setActiveProject(project.id);
        afterAction?.();
        void router.push('/code');
      },
    },
    {
      id: 'open-info',
      label: 'Project Info & Git',
      icon: 'info',
      action: () => {
        app.setActiveProject(project.id);
        afterAction?.();
        void router.push('/project-info');
      },
    },
  ];

  if (!isMobile) {
    items.push({
      id: 'open-vscode',
      label: 'Open in VS Code',
      icon: 'external',
      action: () => {
        afterAction?.();
        void app.openInVsCode({
          project_id: project.id,
          path: project.workspace_seed ?? undefined,
          mode: 'desktop',
        });
      },
    });
  }

  if (settings) {
    items.push({
      id: 'toggle-pin',
      label: isPinned ? 'Remove from Tab Bar' : 'Pin to Tab Bar',
      icon: isPinned ? 'unpin' : 'pin',
      separatorBefore: true,
      action: () => {
        settings.toggleFavoriteProject(project.id);
        afterAction?.();
      },
    });
  }

  if (onRename) {
    items.push({
      id: 'rename',
      label: 'Rename Project',
      icon: 'edit',
      separatorBefore: !settings,
      action: () => {
        afterAction?.();
        onRename(project);
      },
    });
  }

  items.push({
    id: 'copy-id',
    label: 'Copy Project ID',
    hint: project.id.slice(0, 14),
    icon: 'copy',
    action: () => {
      afterAction?.();
      void copyTextWithToast(project.id, 'Project ID', app.addToast);
    },
  });

  if (project.workspace_seed) {
    items.push({
      id: 'copy-path',
      label: 'Copy Workspace Path',
      icon: 'folder',
      action: () => {
        afterAction?.();
        void copyTextWithToast(project.workspace_seed!, 'Workspace Path', app.addToast);
      },
    });
  }

  items.push(
    {
      id: 'close-resources',
      label: 'Close All Active Resources',
      hint: activeCount > 0 ? `${activeCount} open` : undefined,
      icon: 'stop',
      separatorBefore: true,
      action: () => {
        afterAction?.();
        void app.closeProjectResources(project.id);
      },
    },
    {
      id: 'delete-project',
      label: 'Delete Project & Close Resources…',
      icon: 'trash',
      danger: true,
      action: () => {
        afterAction?.();
        app.requestDeleteProject(project);
      },
    }
  );

  return {
    title: project.name,
    subtitle: project.id,
    items,
  };
}
