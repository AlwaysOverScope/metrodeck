/**
 * Whether a failed `POST /api/v1/agents/{id}/tmux/ensure` means the session no longer exists
 * (ended or removed on the machine that hosted it), as opposed to a transient failure.
 *
 * The terminal used to treat both the same: fall back to the local daemon and retry every few
 * seconds forever, showing "Reconnecting to tmux…" for a session that will never come back.
 * Pure so the classification can be tested directly.
 */
export function isEndedSessionResponse(status: number, body: unknown): boolean {
  if (status === 410) return true;
  const error =
    body && typeof body === 'object' && 'error' in body
      ? String((body as { error?: unknown }).error ?? '')
      : '';
  if (/not found:\s*agent session/i.test(error)) return true;
  return status === 404 && /agent session|session ended/i.test(error);
}

/** Thrown by the terminal's target resolution when the session no longer exists. */
export class SessionEndedError extends Error {
  constructor(agentId: string) {
    super(`Session ${agentId} has ended`);
    this.name = 'SessionEndedError';
  }
}
