import type { AgentActivityInfo } from '@/types/protocol';

export interface WorkingStageDisplay {
  /** Primary action phrase, e.g. `"Running shell"` or `"claude is working…"`. */
  label: string;
  /** Optional target/command detail shown beside the label in monospace. */
  detail: string | null;
  /** Full unclipped tooltip combining label and detail. */
  title: string;
  /** True when showing a concrete tool/activity rather than the generic runtime fallback. */
  descriptive: boolean;
}

export interface ActivityToolCallLike {
  name?: string | null;
  summary?: string | null;
}

export interface ActivityMessageLike {
  role?: string | null;
  text?: string | null;
  thinking?: string | null;
  tool_calls?: ActivityToolCallLike[] | null;
}

function normalizeToolKey(name: string): string {
  const trimmed = name.trim();
  const tail = trimmed.includes(':') ? trimmed.slice(trimmed.lastIndexOf(':') + 1) : trimmed;
  return tail.toLowerCase();
}

function classifyToolCallFallback(name: string, summary?: string | null): AgentActivityInfo {
  const lower = normalizeToolKey(name);
  const cleanSummary = (summary ?? '').trim();
  const detail =
    cleanSummary && cleanSummary.toLowerCase() !== name.trim().toLowerCase()
      ? cleanSummary.slice(0, 72)
      : null;

  if (
    lower === 'bash' ||
    lower === 'shell' ||
    lower === 'run_command' ||
    lower === 'exec_command' ||
    lower === 'execute_command' ||
    lower === 'commandexecution' ||
    lower === 'terminal'
  ) {
    return { kind: 'shell', label: 'Running shell', detail };
  }
  if (lower === 'run_workflow') {
    return { kind: 'shell', label: 'Running workflow', detail };
  }
  if (
    lower === 'edit' ||
    lower === 'edit_file' ||
    lower === 'multiedit' ||
    lower === 'apply_patch' ||
    lower === 'filechange'
  ) {
    return { kind: 'edit', label: 'Editing file', detail };
  }
  if (lower === 'write' || lower === 'write_file' || lower === 'write_to_file') {
    return { kind: 'edit', label: 'Writing file', detail };
  }
  if (lower === 'read' || lower === 'read_file' || lower === 'view_file') {
    return { kind: 'read', label: 'Reading file', detail };
  }
  if (lower === 'grep' || lower === 'glob' || lower === 'grep_search' || lower === 'find_by_name') {
    return { kind: 'search', label: 'Searching codebase', detail };
  }
  if (lower === 'websearch' || lower === 'web_search' || lower === 'search_web') {
    return { kind: 'web', label: 'Searching web', detail };
  }
  if (lower === 'webfetch' || lower === 'web_fetch') {
    return { kind: 'web', label: 'Fetching page', detail };
  }
  if (lower === 'agent' || lower === 'task' || lower === 'invoke_subagent' || lower === 'swarm') {
    return { kind: 'subagent', label: 'Running subagent', detail };
  }
  if (lower === 'call_mcp_tool' || lower.startsWith('mcp__')) {
    return { kind: 'mcp', label: 'Calling MCP', detail };
  }
  return { kind: 'tool', label: name.trim() ? `Running ${name.trim()}` : 'Running tool', detail };
}

/**
 * Fallback inference from the tail of a live transcript when connected to an older peer daemon
 * that does not yet emit structured `activity` payloads.
 */
export function inferActivityFromTranscriptMessages(
  messages: ActivityMessageLike[] | null | undefined
): AgentActivityInfo | null {
  if (!messages || messages.length === 0) return null;
  const last = messages[messages.length - 1];
  if (!last || last.role !== 'assistant') return null;

  const calls = last.tool_calls ?? [];
  if (calls.length > 0) {
    const latestCall = calls[calls.length - 1];
    const summary = (latestCall.summary ?? '').trim();
    const looksFinished = /\((completed|done|failed|error|cancelled|canceled)\)$/i.test(summary);
    if (!looksFinished && latestCall.name) {
      return classifyToolCallFallback(latestCall.name, summary);
    }
  }
  if ((last.text ?? '').trim().length > 0) {
    return { kind: 'responding', label: 'Writing response', detail: null };
  }
  if ((last.thinking ?? '').trim().length > 0) {
    return { kind: 'thinking', label: 'Thinking', detail: null };
  }
  return null;
}

/**
 * Format the active working indicator shown in the chat stage footer (`.t3-working-row`).
 */
export function formatWorkingActivityStage(
  runtime: string,
  activity: AgentActivityInfo | null | undefined
): WorkingStageDisplay {
  const label = activity?.label?.trim() ?? '';
  const detail = activity?.detail?.trim() || null;

  if (!label) {
    const fallback = `${runtime || 'agent'} is working…`;
    return {
      label: fallback,
      detail: null,
      title: fallback,
      descriptive: false,
    };
  }

  if (detail) {
    return {
      label,
      detail,
      title: `${label}: ${detail}`,
      descriptive: true,
    };
  }

  const withEllipsis = label.endsWith('…') || label.endsWith('...') ? label : `${label}…`;
  return {
    label: withEllipsis,
    detail: null,
    title: withEllipsis,
    descriptive: true,
  };
}

/**
 * Format a compact single-line live activity snippet for the left session rail preview row.
 */
export function formatWorkingActivityRail(
  activity: AgentActivityInfo | null | undefined
): string | null {
  const label = activity?.label?.trim() ?? '';
  if (!label) return null;
  const detail = activity?.detail?.trim() || null;
  if (detail) {
    return `${label}: ${detail}`;
  }
  return label.endsWith('…') || label.endsWith('...') ? label : `${label}…`;
}
