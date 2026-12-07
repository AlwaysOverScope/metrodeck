/**
 * Status reconciliation for Chat transcript polls so intermediate assistant progress
 * messages (e.g. AGY `update_steps` summaries or tool-call turns) never falsely flip
 * an actively working session to `idle`.
 */

export interface TranscriptTailMessage {
  role: string;
  text?: string | null;
  tool_calls?: unknown[] | null;
}

export interface ReconcileChatStatusInput {
  serverStatus?: string | null;
  currentStatus?: string | null;
  lastMessage?: TranscriptTailMessage | null;
  hasQueued: boolean;
  hasInteractivePrompt: boolean;
  stablePolls: number;
  settledFingerprintMatches: boolean;
}

export interface ReconcileChatStatusResult {
  nextStatus: string | null;
  markSettledIdle: boolean;
  clearSettledIdle: boolean;
}

const ACTIVE_SERVER_STATUSES = new Set([
  'working',
  'waiting_on_subagents',
  'provisioning',
]);

export function reconcileChatAgentStatus(
  input: ReconcileChatStatusInput
): ReconcileChatStatusResult {
  const serverStatus = input.serverStatus ?? null;
  const serverIsActive = Boolean(serverStatus && ACTIVE_SERVER_STATUSES.has(serverStatus));

  const lastMsg = input.lastMessage;
  const lastHasToolCalls = Boolean(lastMsg?.tool_calls && lastMsg.tool_calls.length > 0);

  // Never override an authoritative active server status (`working` / `waiting_on_subagents` /
  // `provisioning`) or an assistant message that ended with tool calls (e.g. AGY `update_steps`
  // + `run_command` progress updates).
  const transcriptLooksFinished = Boolean(
    !serverIsActive &&
      lastMsg &&
      lastMsg.role === 'assistant' &&
      lastMsg.text?.trim() &&
      !lastHasToolCalls &&
      !input.hasQueued &&
      !input.hasInteractivePrompt &&
      input.stablePolls >= 2
  );

  if (serverIsActive && serverStatus) {
    return {
      nextStatus: serverStatus,
      markSettledIdle: false,
      clearSettledIdle: true,
    };
  }

  if (serverStatus && serverStatus !== 'working') {
    return {
      nextStatus: serverStatus,
      markSettledIdle: transcriptLooksFinished,
      clearSettledIdle: false,
    };
  }

  if (transcriptLooksFinished && input.currentStatus === 'working') {
    return {
      nextStatus: 'idle',
      markSettledIdle: true,
      clearSettledIdle: false,
    };
  }

  if (
    serverStatus &&
    !transcriptLooksFinished &&
    !(serverStatus === 'working' && input.settledFingerprintMatches && !input.hasQueued)
  ) {
    return {
      nextStatus: serverStatus,
      markSettledIdle: false,
      clearSettledIdle: false,
    };
  }

  return {
    nextStatus: null,
    markSettledIdle: false,
    clearSettledIdle: false,
  };
}
