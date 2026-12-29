import { createRouter, createWebHashHistory } from 'vue-router';
// Keep the primary Workspace view eager for instant first paint; lazy-load secondary views
// so cold boot on WebView2 and Android only parses what is needed immediately.
import WorkView from '@/views/WorkView.vue';
import MobileConnectView from '@/views/MobileConnectView.vue';

const DashboardView = () => import('@/views/DashboardView.vue');
const SpecFlowView = () => import('@/views/SpecFlowView.vue');
const MissionControlView = () => import('@/views/MissionControlView.vue');
const SetupWizardView = () => import('@/views/SetupWizardView.vue');
const InfraMonitorView = () => import('@/views/InfraMonitorView.vue');
const ComputeJobsView = () => import('@/views/ComputeJobsView.vue');
const ProjectsView = () => import('@/views/ProjectsView.vue');
const ProjectInfoView = () => import('@/views/ProjectInfoView.vue');
const ApprovalsView = () => import('@/views/ApprovalsView.vue');
const ToolsPolicyView = () => import('@/views/ToolsPolicyView.vue');
const IntegrationsView = () => import('@/views/IntegrationsView.vue');
const AgentsConfigView = () => import('@/views/AgentsConfigView.vue');
const GitResourcesView = () => import('@/views/GitResourcesView.vue');
const UsageLimitsView = () => import('@/views/UsageLimitsView.vue');
const CodeView = () => import('@/views/CodeView.vue');
const UpdatesView = () => import('@/views/UpdatesView.vue');
const TerminalsView = () => import('@/views/TerminalsView.vue');
const MobileSettingsView = () => import('@/views/MobileSettingsView.vue');
const AppearanceView = () => import('@/views/AppearanceView.vue');
const DeveloperView = () => import('@/views/DeveloperView.vue');

export const router = createRouter({
  // Hash history guarantees clean routing on Tauri custom protocols & static web servers
  history: createWebHashHistory(),
  routes: [
    // ---- DASHBOARD FOCUS AREA ----
    {
      path: '/dashboard',
      name: 'dashboard',
      component: DashboardView,
      meta: { title: 'Dashboard', area: 'dashboard' },
    },

    // ---- SPECFLOW FOCUS AREA ----
    {
      path: '/specflow',
      name: 'specflow',
      component: SpecFlowView,
      meta: { title: 'SpecFlow', area: 'specflow' },
    },

    // ---- WORK FOCUS AREA ----
    {
      path: '/',
      alias: '/work',
      name: 'work',
      component: WorkView,
      meta: { title: 'Workspace', area: 'work' },
    },
    {
      path: '/agents',
      redirect: '/',
    },
    {
      path: '/git',
      alias: '/resources',
      name: 'git',
      component: GitResourcesView,
      meta: { title: 'Git & Resources', area: 'work' },
    },
    {
      path: '/code',
      name: 'code',
      component: CodeView,
      meta: { title: 'Code & Reviews', area: 'work' },
    },
    {
      path: '/terminals',
      alias: '/vms',
      name: 'terminals',
      component: TerminalsView,
      meta: { title: 'Project VMs', area: 'work' },
    },
    {
      path: '/projects',
      alias: ['/notepad', '/notes'],
      name: 'projects',
      component: ProjectsView,
      meta: { title: 'Notepad', area: 'work' },
    },
    {
      path: '/project-info',
      name: 'project-info',
      component: ProjectInfoView,
      meta: { title: 'Project Info', area: 'work' },
    },
    {
      path: '/approvals',
      name: 'approvals',
      component: ApprovalsView,
      meta: { title: 'Inbox', area: 'work' },
    },

    // ---- CONFIGURATION FOCUS AREA ----
    {
      path: '/overview',
      name: 'overview',
      component: MissionControlView,
      meta: { title: 'Overview', area: 'config' },
    },
    {
      path: '/usage',
      name: 'usage',
      component: UsageLimitsView,
      meta: { title: 'Limits & Spend', area: 'config' },
    },
    {
      path: '/infra',
      alias: ['/machines', '/stations'],
      name: 'infra',
      component: InfraMonitorView,
      meta: { title: 'Machines', area: 'config' },
    },
    {
      path: '/infra/jobs',
      alias: ['/machines/jobs', '/stations/jobs'],
      name: 'infra-jobs',
      component: ComputeJobsView,
      meta: { title: 'Jobs Queue', area: 'config' },
    },
    {
      path: '/config/agents',
      name: 'config-agents',
      component: AgentsConfigView,
      meta: { title: 'Agents', area: 'config' },
    },
    {
      path: '/integrations',
      name: 'integrations',
      component: IntegrationsView,
      meta: { title: 'Integrations', area: 'config' },
    },
    {
      path: '/tools',
      name: 'tools',
      component: ToolsPolicyView,
      meta: { title: 'Tools & Policy', area: 'config' },
    },
    {
      path: '/appearance',
      name: 'appearance',
      component: AppearanceView,
      meta: { title: 'Appearance', area: 'config' },
    },
    {
      path: '/setup',
      name: 'setup',
      component: SetupWizardView,
      meta: { title: 'Setup', area: 'config' },
    },
    {
      path: '/updates',
      name: 'updates',
      component: UpdatesView,
      meta: { title: 'Updates', area: 'config' },
    },
    {
      path: '/developer',
      name: 'developer',
      component: DeveloperView,
      meta: { title: 'Developer Tools', area: 'config' },
    },
    {
      path: '/connect',
      name: 'connect',
      component: MobileConnectView,
      meta: { title: 'Connect to Machine', area: 'config' },
    },
    {
      path: '/settings',
      name: 'settings',
      component: MobileSettingsView,
      meta: { title: 'Settings & Configuration', area: 'config' },
    },
    {
      path: '/:pathMatch(.*)*',
      redirect: '/',
    },
  ],
});

// ---------------------------------------------------------------------------
// Route chunk prefetching
//
// Secondary views are lazy-loaded, so the first click on a nav item otherwise waits on a chunk
// fetch + parse before the route (and therefore the active highlight) changes at all. Warming
// the chunks while the app is idle makes every subsequent tab switch a synchronous swap.
// ---------------------------------------------------------------------------

const prefetchedPaths = new Set<string>();

/** Kick off the dynamic import backing `path` (no-op once its chunk is in the module registry). */
export function prefetchRoutePath(path: string): void {
  if (prefetchedPaths.has(path)) return;
  prefetchedPaths.add(path);
  try {
    for (const record of router.resolve(path).matched) {
      for (const component of Object.values(record.components ?? {})) {
        if (typeof component === 'function') {
          void (component as () => Promise<unknown>)().catch(() => {});
        }
      }
    }
  } catch {
    // An unresolvable path just means nothing to warm.
  }
}

/**
 * Warm every lazy route chunk, one per idle slice so a cold boot on WebView2/Android never
 * competes with the first paint.
 */
export function prefetchAllRouteChunks(): void {
  const paths = router
    .getRoutes()
    .map((r) => r.path)
    .filter((p) => !p.includes(':') && !prefetchedPaths.has(p));

  const schedule = (fn: () => void) => {
    const idle = (window as unknown as { requestIdleCallback?: (cb: () => void) => void })
      .requestIdleCallback;
    if (idle) idle(fn);
    else setTimeout(fn, 60);
  };

  let i = 0;
  const step = () => {
    if (i >= paths.length) return;
    prefetchRoutePath(paths[i++]);
    schedule(step);
  };
  schedule(step);
}
