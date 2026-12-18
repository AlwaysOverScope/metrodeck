import type { ClawtreeStatus } from '@/types/protocol';

export interface SessionStatusVisualInput {
  status: ClawtreeStatus;
  completed?: boolean;
  /** Live structured activity kind from SSE or transcript fallback (e.g. `'awaiting'`, `'subagent'`). */
  activityKind?: string | null;
  /** Outstanding background shells/tasks or subagents currently running for this session. */
  activeBackgroundCount?: number;
}

/**
 * Whether a session's thinking/working indicator should render in the paler, greyed-down
 * tone (mirroring clawtree's `AgentStatus::AwaitingAgents`) because work is running in
 * subagents or background tasks.
 */
export function isPalerThinkingStatus(input: SessionStatusVisualInput): boolean {
  if (input.status === 'waiting_on_subagents') return true;
  if (input.status !== 'working') return false;
  if (input.activityKind === 'awaiting' || input.activityKind === 'subagent') return true;
  return typeof input.activeBackgroundCount === 'number' && input.activeBackgroundCount > 0;
}

/**
 * Global `.sdot--*` class string for a session status dot in the session list and stage header.
 */
export function resolveSessionStatusDotClass(input: SessionStatusVisualInput): string {
  if (input.status === 'needs_input') return 'sdot--amber sdot--pulse';
  if (isPalerThinkingStatus(input)) return 'sdot--working-pale';
  if (input.status === 'working') return 'sdot--blue sdot--working';
  if (input.completed) return 'sdot--emerald sdot--completed';
  return 'sdot--idle';
}

/**
 * State text class for the session list row & stage header.
 */
export function resolveSessionStateClass(input: SessionStatusVisualInput): string {
  if (input.completed) return 'state-text--completed';
  if (isPalerThinkingStatus(input)) return 'state-text--working-pale';
  return `state-text--${input.status}`;
}

/**
 * Short right-hand state label for a session list row.
 */
export function resolveSessionRowStateLabel(
  input: SessionStatusVisualInput & { pending?: boolean; runtime: string }
): string {
  if (input.pending) return 'starting';
  if (input.status === 'needs_input') return 'input';
  if (input.status === 'waiting_on_subagents') return 'waiting';
  if (input.status === 'working') {
    return input.activityKind === 'awaiting' ? 'waiting' : 'working';
  }
  return input.completed ? 'done' : input.runtime;
}
