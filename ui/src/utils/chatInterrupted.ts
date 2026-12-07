/**
 * Parse Claude/AGY `[Request interrupted by user]` markers so the chat UI can render
 * them either as a compact tag inside the follow-up user message bubble (showing that
 * the message interrupted the prior turn/tool) or as a lightweight non-bubble divider
 * when standalone.
 */

export type InterruptKind = 'turn' | 'tool_use';

export interface ParsedUserInterrupt {
  kind: InterruptKind | null;
  cleanText: string;
  isStandalone: boolean;
}

const INTERRUPT_MARKER_RE =
  /\[Request interrupted by user(?:\s+for\s+tool\s+use)?\]/gi;

export function parseUserInterruptMarker(rawText: string): ParsedUserInterrupt {
  const input = rawText ?? '';
  if (!/\[Request interrupted by user/i.test(input)) {
    return { kind: null, cleanText: input, isStandalone: false };
  }

  const kind: InterruptKind = /\[Request interrupted by user\s+for\s+tool\s+use\]/i.test(input)
    ? 'tool_use'
    : 'turn';

  const stripped = input
    .replace(INTERRUPT_MARKER_RE, '')
    .replace(/^\s*\n+/, '')
    .trim();

  return {
    kind,
    cleanText: stripped,
    isStandalone: stripped.length === 0,
  };
}

export function interruptTagLabel(
  kind: InterruptKind,
  attachedToUserMessage: boolean
): string {
  if (attachedToUserMessage) {
    return kind === 'tool_use' ? 'Interrupted tool' : 'Interrupted turn';
  }
  return kind === 'tool_use'
    ? 'Tool run interrupted by user'
    : 'Request interrupted by user';
}
