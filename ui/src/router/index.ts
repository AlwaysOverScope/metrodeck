import { createRouter, createWebHashHistory } from 'vue-router';
import DashboardView from '@/views/DashboardView.vue';
import WorkView from '@/views/WorkView.vue';
import MissionControlView from '@/views/MissionControlView.vue';
import SetupWizardView from '@/views/SetupWizardView.vue';
import InfraMonitorView from '@/views/InfraMonitorView.vue';
import ProjectsView from '@/views/ProjectsView.vue';
import ProjectInfoView from '@/views/ProjectInfoView.vue';
import ApprovalsView from '@/views/ApprovalsView.vue';
import ToolsPolicyView from '@/views/ToolsPolicyView.vue';
import IntegrationsView from '@/views/IntegrationsView.vue';
import AgentsConfigView from '@/views/AgentsConfigView.vue';
import GitResourcesView from '@/views/GitResourcesView.vue';
import UsageLimitsView from '@/views/UsageLimitsView.vue';
import CodeView from '@/views/CodeView.vue';
import UpdatesView from '@/views/UpdatesView.vue';
import TerminalsView from '@/views/TerminalsView.vue';
import MobileConnectView from '@/views/MobileConnectView.vue';
import MobileSettingsView from '@/views/MobileSettingsView.vue';
import AppearanceView from '@/views/AppearanceView.vue';
import DeveloperView from '@/views/DeveloperView.vue';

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
