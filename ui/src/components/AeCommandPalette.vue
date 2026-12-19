<script setup lang="ts">
import { computed, nextTick, onMounted, onUnmounted, ref, watch } from 'vue';
import { useRouter } from 'vue-router';
import { useAppStore } from '@/stores/app';
import { THEME_PRESET_OPTIONS, useSettingsStore } from '@/stores/settings';
import { formatKind } from '@/types/protocol';

const props = defineProps<{
  open: boolean;
}>();

const emit = defineEmits<{
  (e: 'close'): void;
}>();

const router = useRouter();
const app = useAppStore();
const settings = useSettingsStore();

const query = ref('');
const selectedIndex = ref(0);
const inputRef = ref<HTMLInputElement | null>(null);

/**
 * Start a session from anywhere in the app via an in-memory Pinia store intent
 * (never via URL query parameters so external links cannot trigger unconfirmed spawns).
 */
function startSessionFromPalette(runtime: 'claude' | 'agy' | 'codex') {
  app.requestQuickSpawn(runtime, false);
  return router.push({ path: '/' });
}

interface PaletteCommand {
  id: string;
  group: string;
  label: string;
  subtitle?: string;
  shortcut?: string;
  tone?: 'blue' | 'emerald' | 'amber' | 'rose' | 'neutral';
  run: () => unknown;
}

const allCommands = computed<PaletteCommand[]>(() => {
  const cmds: PaletteCommand[] = [
    // Navigation
    // Start a session. Mirrors the C / A / X hotkeys and reaches the same defaults, for when
    // you cannot remember the letter or are not on the Workspace to press it.
    {
      id: 'act-spawn-claude',
      group: 'Start a session',
      label: 'Start Claude Code',
      subtitle: 'Your last machine and security profile',
      shortcut: 'C',
      tone: 'amber',
      run: () => startSessionFromPalette('claude'),
    },
    {
      id: 'act-spawn-agy',
      group: 'Start a session',
      label: 'Start Gemini AGY',
      subtitle: 'Your last machine and security profile',
      shortcut: 'A',
      tone: 'blue',
      run: () => startSessionFromPalette('agy'),
    },
    {
      id: 'act-spawn-codex',
      group: 'Start a session',
      label: 'Start Codex',
      subtitle: 'Your last machine and security profile',
      shortcut: 'X',
      tone: 'emerald',
      run: () => startSessionFromPalette('codex'),
    },

    {
      id: 'nav-work',
      group: 'Navigate',
      label: 'Workspace',
      subtitle: `${app.agents.length} running sessions`,
      tone: 'blue',
      run: () => router.push('/'),
    },
    {
      id: 'nav-overview',
      group: 'Navigate',
      label: 'Overview',
      subtitle: 'Mission Control summary & active work',
      tone: 'blue',
      run: () => router.push('/overview'),
    },
    {
      id: 'nav-dashboard',
      group: 'Navigate',
      label: 'Dashboard',
      subtitle: 'Full-width wall-panel view',
      tone: 'blue',
      run: () => router.push('/dashboard'),
    },
    {
      id: 'nav-approvals',
      group: 'Navigate',
      label: 'Approvals Inbox',
      subtitle: `${app.pendingApprovals.length} pending review`,
      tone: app.pendingApprovals.length > 0 ? 'amber' : 'neutral',
      run: () => router.push('/approvals'),
    },
    {
      id: 'nav-code',
      group: 'Navigate',
      label: 'Code & Reviews',
      subtitle: 'Diffs, PR reviews & integrated editor',
      tone: 'blue',
      run: () => router.push('/code'),
    },
    {
      id: 'nav-git',
      group: 'Navigate',
      label: 'Git & Resources',
      subtitle: 'Repos, branches & linked resources',
      tone: 'blue',
      run: () => router.push('/git'),
    },
    {
      id: 'nav-config-agents',
      group: 'Navigate',
      label: 'Agents Configuration',
      subtitle: 'Runtimes, models & per-agent defaults',
      tone: 'neutral',
      run: () => router.push('/config/agents'),
    },
    {
      id: 'nav-integrations',
      group: 'Navigate',
      label: 'Integrations & Accounts',
      subtitle: 'Provider sign-ins & credentials',
      tone: 'neutral',
      run: () => router.push('/integrations'),
    },
    {
      id: 'nav-usage',
      group: 'Navigate',
      label: 'Limits & Spend',
      subtitle: 'Session limits and API cost',
      tone: 'neutral',
      run: () => router.push('/usage'),
    },
    {
      id: 'nav-appearance',
      group: 'Navigate',
      label: 'Appearance',
      subtitle: 'Theme presets, fonts & density',
      tone: 'neutral',
      run: () => router.push('/appearance'),
    },
    {
      id: 'nav-updates',
      group: 'Navigate',
      label: 'Versioning & Updates',
      subtitle: 'Release channel & extension compatibility',
      tone: 'neutral',
      run: () => router.push('/updates'),
    },
    {
      id: 'act-presentation-overlay',
      group: 'Presentation',
      label: app.presentationOverlayOpen
        ? 'Exit Presentation Mode'
        : 'Toggle Presentation Mode (Laser, Draw & Highlight)',
      subtitle: 'App-wide laser beam, drawing pen, highlighter, pointer arrow & eraser overlay',
      shortcut: '⇧⌘L',
      tone: 'rose',
      run: () => {
        app.presentationOverlayOpen = !app.presentationOverlayOpen;
      },
    },
    {
      id: 'nav-settings',
      group: 'Navigate',
      label: 'Settings',
      subtitle: 'Daemon connection & sync',
      tone: 'neutral',
      run: () => router.push('/settings'),
    },
    {
      id: 'nav-projects',
      group: 'Navigate',
      label: 'Spec Notepad',
      subtitle: 'Obsidian-style Markdown vault · select text to dispatch agents',
      shortcut: 'G P',
      tone: 'blue',
      run: () => router.push('/projects'),
    },
    {
      id: 'nav-project-info',
      group: 'Navigate',
      label: 'Project Info & Repos',
      subtitle: 'Inspect local folder, sub-repos & navigable subfolder tree',
      tone: 'blue',
      run: () => router.push('/project-info'),
    },
    {
      id: 'nav-vm-terminals',
      group: 'Navigate',
      label: 'Project VMs',
      subtitle: 'Manage VMs, SSH access, and default hosts attached to this project',
      shortcut: 'G V',
      tone: 'blue',
      run: () => router.push('/terminals'),
    },
    {
      id: 'nav-infra',
      group: 'Navigate',
      label: 'Machines & UPS',
      subtitle: `${app.infraNodes.length} machines`,
      shortcut: 'G I',
      tone: app.criticalUpsNodes.length > 0 ? 'rose' : 'emerald',
      run: () => router.push('/infra'),
    },
    {
      id: 'nav-tools',
      group: 'Navigate',
      label: 'Tools & Policy Matrix',
      subtitle: `${app.tools.length} tools · ${app.permissions.length} rules`,
      shortcut: 'G T',
      tone: 'neutral',
      run: () => router.push('/tools'),
    },
    {
      id: 'nav-setup',
      group: 'Navigate',
      label: 'Setup & Provisioning Wizard',
      subtitle: 'Configure daemon, lock-ai hosts & mobile sync',
      tone: 'neutral',
      run: () => router.push('/setup'),
    },
    ...(settings.developerMode
      ? [
          {
            id: 'nav-developer',
            group: 'Navigate',
            label: 'Developer Tools',
            subtitle: 'Compatibility Test Lab, Policy Prover, Sync & Release CLI',
            tone: 'amber' as const,
            run: () => router.push('/developer'),
          },
        ]
      : []),

    // Quick Actions
    {
      id: 'act-toggle-dev-mode',
      group: 'Actions',
      label: settings.developerMode ? 'Disable Developer Mode' : 'Enable Developer Mode',
      subtitle: settings.developerMode
        ? 'Hide internal Developer Tools panel from navigation'
        : 'Unlock unified Developer Tools panel (Compatibility Lab, Policy Prover, CLI)',
      tone: 'amber',
      run: () => {
        const next = !settings.developerMode;
        settings.setDeveloperMode(next);
        if (next) void router.push('/developer');
      },
    },
    {
      id: 'act-sync',
      group: 'Actions',
      label: 'Sync Now with Core Daemon',
      subtitle: `Flush outbox & catch up from seq #${app.lastSeenSeq}`,
      tone: 'emerald',
      run: () => {
        void app.syncNow();
      },
    },
    {
      id: 'act-outbox',
      group: 'Actions',
      label: 'Open Sync & Offline Outbox Drawer',
      subtitle: `${app.outbox.length} queued commands`,
      shortcut: '⌘ .',
      tone: app.outbox.length > 0 ? 'amber' : 'neutral',
      run: () => {
        app.outboxDrawerOpen = true;
      },
    },
    {
      id: 'act-theme',
      group: 'Actions',
      label: settings.theme === 'dark' ? 'Switch to Light Mode' : 'Switch to Dark Mode',
      subtitle: 'Toggle dark / light color mode',
      tone: 'neutral',
      run: () => settings.toggleTheme(),
    },
    ...THEME_PRESET_OPTIONS.map((preset) => ({
      id: `act-theme-preset-${preset.id}`,
      group: 'Actions' as const,
      label: `Theme: ${preset.name}${settings.themePreset === preset.id ? ' (Active)' : ''}`,
      subtitle: preset.tagline,
      tone: (settings.themePreset === preset.id ? 'emerald' : 'neutral') as 'emerald' | 'neutral',
      run: () => settings.setThemePreset(preset.id),
    })),
    ...(settings.developerMode || settings.simulatedOffline
      ? [
          {
            id: 'act-offline',
            group: 'Actions' as const,
            label: settings.simulatedOffline
              ? 'Exit Offline Simulation'
              : 'Simulate Offline Mode (Dev)',
            subtitle: 'Test durable offline queueing & idempotent replay',
            tone: 'amber' as const,
            run: () => settings.toggleSimulatedOffline(),
          },
        ]
      : []),
  ];

  // Dynamic live approvals
  for (const a of app.pendingApprovals.slice(0, 5)) {
    cmds.push({
      id: `appr-${a.id}`,
      group: 'Pending Approvals',
      label: a.title,
      subtitle: a.summary,
      tone: 'amber',
      run: () => router.push('/approvals'),
    });
  }

  // Dynamic live agents. `/agents` is a redirect to the Workspace and loses which session you
  // picked, so these deep-link to the session itself.
  for (const ag of app.agents.slice(0, 8)) {
    cmds.push({
      id: `agent-${ag.entity_id}`,
      group: 'Jump to session',
      label: ag.name?.trim() || ag.clawtree_session || ag.entity_id,
      subtitle: `${formatKind(ag.runtime)} · ${ag.status}`,
      tone: ag.status === 'needs_input' ? 'amber' : 'blue',
      run: () => router.push({ path: '/', query: { session: ag.entity_id } }),
    });
  }

  // Dynamic infra nodes
  for (const node of app.infraNodes.slice(0, 6)) {
    cmds.push({
      id: `node-${node.node_id}`,
      group: 'Homelab Nodes',
      label: node.name,
      subtitle: `${formatKind(node.kind)} · ${node.health}`,
      tone: node.health === 'critical' ? 'rose' : node.health === 'warning' ? 'amber' : 'emerald',
      run: () => router.push('/infra'),
    });
  }

  return cmds;
});

const filteredCommands = computed(() => {
  const q = query.value.trim().toLowerCase();
  if (!q) return allCommands.value;
  return allCommands.value.filter(
    (c) =>
      c.label.toLowerCase().includes(q) ||
      (c.subtitle && c.subtitle.toLowerCase().includes(q)) ||
      c.group.toLowerCase().includes(q)
  );
});

const groupedCommands = computed(() => {
  const map = new Map<string, Array<{ cmd: PaletteCommand; flatIdx: number }>>();
  filteredCommands.value.forEach((cmd, idx) => {
    const arr = map.get(cmd.group) ?? [];
    arr.push({ cmd, flatIdx: idx });
    map.set(cmd.group, arr);
  });
  return Array.from(map.entries());
});

watch(
  () => props.open,
  (isOpen) => {
    if (isOpen) {
      query.value = '';
      selectedIndex.value = 0;
      void nextTick(() => inputRef.value?.focus());
    }
  }
);

watch(filteredCommands, () => {
  selectedIndex.value = 0;
});

function execute(cmd: PaletteCommand) {
  emit('close');
  void cmd.run();
}

function handleKeydown(e: KeyboardEvent) {
  if (!props.open) return;
  if (e.key === 'Escape') {
    e.preventDefault();
    emit('close');
    return;
  }
  if (e.key === 'ArrowDown') {
    e.preventDefault();
    if (filteredCommands.value.length > 0) {
      selectedIndex.value = (selectedIndex.value + 1) % filteredCommands.value.length;
    }
    return;
  }
  if (e.key === 'ArrowUp') {
    e.preventDefault();
    if (filteredCommands.value.length > 0) {
      selectedIndex.value =
        (selectedIndex.value - 1 + filteredCommands.value.length) %
        filteredCommands.value.length;
    }
    return;
  }
  if (e.key === 'Enter') {
    e.preventDefault();
    const target = filteredCommands.value[selectedIndex.value];
    if (target) execute(target);
  }
}

onMounted(() => window.addEventListener('keydown', handleKeydown));
onUnmounted(() => window.removeEventListener('keydown', handleKeydown));
</script>

<template>
  <Teleport to="body">
    <Transition name="ae-modal">
      <div v-if="open" class="ae-scrim cmd-scrim" @click.self="emit('close')">
        <div class="ae-modal cmd-palette" role="dialog" aria-label="Command Palette">
          <div class="cmd-input-row">
            <svg viewBox="0 0 18 18" width="16" height="16" fill="none" class="cmd-search-icon">
              <circle cx="8" cy="8" r="5.5" stroke="currentColor" stroke-width="1.5" />
              <path
                d="M12.2 12.2L15.8 15.8"
                stroke="currentColor"
                stroke-width="1.5"
                stroke-linecap="round"
              />
            </svg>
            <input
              ref="inputRef"
              v-model="query"
              type="text"
              class="cmd-input"
              placeholder="Jump to view, agent, node, or run a command..."
            />
            <span class="kbd">ESC</span>
          </div>

          <div class="cmd-results">
            <div v-if="filteredCommands.length === 0" class="cmd-empty">
              No matching commands for "{{ query }}"
            </div>

            <div v-for="[group, items] in groupedCommands" :key="group" class="cmd-group">
              <div class="cmd-group__label">{{ group }}</div>
              <button
                v-for="{ cmd, flatIdx } in items"
                :key="cmd.id"
                type="button"
                class="cmd-item"
                :class="{ 'cmd-item--active': selectedIndex === flatIdx }"
                @mouseenter="selectedIndex = flatIdx"
                @click="execute(cmd)"
              >
                <span class="cmd-dot" :class="`cmd-dot--${cmd.tone ?? 'neutral'}`" />
                <div class="cmd-item__text">
                  <span class="cmd-item__label">{{ cmd.label }}</span>
                  <span v-if="cmd.subtitle" class="cmd-item__sub">{{ cmd.subtitle }}</span>
                </div>
                <span v-if="cmd.shortcut" class="kbd">{{ cmd.shortcut }}</span>
              </button>
            </div>
          </div>

          <footer class="cmd-foot">
            <span><span class="kbd">↑</span> <span class="kbd">↓</span> Navigate</span>
            <span><span class="kbd">↵</span> Execute</span>
            <span class="mono" style="margin-left: auto">seq #{{ app.lastSeenSeq }}</span>
          </footer>
        </div>
      </div>
    </Transition>
  </Teleport>
</template>

<style scoped>
.cmd-scrim {
  align-items: flex-start;
  padding-top: min(12vh, 96px);
  z-index: 85;
}

.cmd-palette {
  max-width: 580px;
  padding: 0;
  overflow: hidden;
  display: flex;
  flex-direction: column;
}

.cmd-input-row {
  display: flex;
  align-items: center;
  gap: 10px;
  padding: 13px 16px;
  border-bottom: 1px solid var(--ae-border-subtle);
}

.cmd-search-icon {
  color: var(--ae-text-muted);
  flex-shrink: 0;
}

.cmd-input {
  flex: 1;
  border: none;
  background: transparent;
  color: var(--ae-text-primary);
  font-size: 14px;
  outline: none;
}

.cmd-input::placeholder {
  color: var(--ae-text-muted);
}

.cmd-results {
  max-height: 360px;
  overflow-y: auto;
  padding: 8px;
  display: flex;
  flex-direction: column;
  gap: 10px;
}

.cmd-empty {
  text-align: center;
  padding: 28px 16px;
  color: var(--ae-text-muted);
  font-size: 13px;
}

.cmd-group {
  display: flex;
  flex-direction: column;
  gap: 2px;
}

.cmd-group__label {
  font-size: 10px;
  font-weight: 600;
  text-transform: uppercase;
  letter-spacing: 0.08em;
  color: var(--ae-text-muted);
  padding: 4px 10px 4px;
}

.cmd-item {
  width: 100%;
  border: none;
  background: transparent;
  border-radius: 8px;
  padding: 9px 10px;
  display: flex;
  align-items: center;
  gap: 10px;
  text-align: left;
  cursor: pointer;
  transition: background-color 110ms var(--ae-ease-standard);
}

.cmd-item--active {
  background: var(--ae-accent-primary-soft);
}

.cmd-dot {
  width: 7px;
  height: 7px;
  border-radius: 99px;
  flex-shrink: 0;
}

.cmd-dot--blue { background: var(--ae-accent-primary); }
.cmd-dot--emerald { background: var(--ae-emerald-fg); }
.cmd-dot--amber { background: var(--ae-amber-fg); }
.cmd-dot--rose { background: var(--ae-rose-fg); }
.cmd-dot--neutral { background: var(--ae-text-muted); }

.cmd-item__text {
  flex: 1;
  min-width: 0;
  display: flex;
  flex-direction: column;
}

.cmd-item__label {
  font-size: 13px;
  font-weight: 550;
  color: var(--ae-text-primary);
}

.cmd-item__sub {
  font-size: 11.5px;
  color: var(--ae-text-secondary);
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
}

.cmd-foot {
  display: flex;
  align-items: center;
  gap: 14px;
  padding: 9px 16px;
  border-top: 1px solid var(--ae-border-subtle);
  background: var(--ae-bg-sunken);
  font-size: 11px;
  color: var(--ae-text-muted);
}
</style>
