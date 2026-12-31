/**
 * Classify and parse non-user / automated prompt messages in an agent transcript
 * (Code Reviews, inter-agent messages, Inbox Q&A answers, Access/Compute/Extension approvals,
 * Autonomous /goal prompts, Project Orchestrator bootstraps, and MetroDeck system notices)
 * so WorkView can render them as structured, visually distinct cards instead of user bubbles.
 */

export type SpecialMessageKind =
  | 'code_review'
  | 'agent_message'
  | 'approval_answer'
  | 'access_granted'
  | 'goal'
  | 'orchestrator'
  | 'context_compaction'
  | 'system';

export type SpecialMessageTone =
  | 'emerald'
  | 'amber'
  | 'rose'
  | 'violet'
  | 'cyan'
  | 'indigo'
  | 'slate';

export interface SpecialChatMessage {
  kind: SpecialMessageKind;
  tone: SpecialMessageTone;
  badge: string;
  subBadge?: string;
  title?: string;
  meta?: string;
  body: string;
  /** Compact prefix used in sidebar session previews instead of "You:". */
  previewPrefix: string;
  /** True for long automated bootstrap/system blocks that benefit from a compact collapsed default. */
  collapsible?: boolean;
}

export interface ParsedPromptMessage {
  /** Non-null when a leading `[MetroDeck System Notice: ...]` was prepended to a real user prompt. */
  systemNotice: string | null;
  /** Non-null when the entire message is a special non-user message (review, agent, system, etc.). */
  special: SpecialChatMessage | null;
  /** Clean text (with any leading prepended system notice stripped for user messages). */
  cleanText: string;
}

const LEADING_SYSTEM_NOTICE_RE =
  /^\[MetroDeck System Notice:\s*([^\]]+)\]\s*(?:\r?\n\s*\r?\n)?([\s\S]*)$/i;

function stripTrailingInstruction(text: string): string {
  return text
    .replace(
      /\n\nPlease (?:address this feedback|act on the operator's note|resolve this issue)[\s\S]*$/i,
      ''
    )
    .replace(/\s+Review is complete — continue with any remaining tasks[\s\S]*$/i, '')
    .trim();
}

function parseSpecialOnly(trimmed: string): SpecialChatMessage | null {
  if (!trimmed) return null;

  // 1. Code Review — APPROVED (current & legacy formats)
  const crApproved = trimmed.match(
    /^\[MetroDeck Code Review APPROVED\]\s+"([\s\S]+?)"\s+on branch '([^']+)'\s+\(([^)]+)\)\.?\s*([\s\S]*)$/i
  );
  if (crApproved) {
    const [, title, branch, outcome, rest] = crApproved;
    const noteMatch = rest.match(/Operator note:\s*\n([\s\S]*?)(?:\n\nPlease act on|$)/i);
    const note = noteMatch ? noteMatch[1].trim() : '';
    const body = note ? `${outcome}\n\n${note}` : outcome;
    return {
      kind: 'code_review',
      tone: 'emerald',
      badge: 'Code Review',
      subBadge: 'Approved',
      title,
      meta: branch,
      body,
      previewPrefix: 'Review',
    };
  }
  const crApprovedLegacy = trimmed.match(
    /^\[MetroDeck Code Review APPROVED\]\s+Branch '([^']+)'\s+\(([^)]+)\)\s*([\s\S]*)$/i
  );
  if (crApprovedLegacy) {
    const [, branch, title, rest] = crApprovedLegacy;
    return {
      kind: 'code_review',
      tone: 'emerald',
      badge: 'Code Review',
      subBadge: 'Approved',
      title,
      meta: branch,
      body: rest.trim() || 'Approved and completed.',
      previewPrefix: 'Review',
    };
  }

  // 2. Code Review — Approval Execution Failed
  const crFailed = trimmed.match(
    /^\[MetroDeck Code Review\s*[—–-]\s*Approval Execution Failed\]\s+"([\s\S]+?)"\s+on branch '([^']+)'\s*(?:->|→)\s*'([^']+)'[^:]*:\s*([\s\S]*)$/i
  );
  if (crFailed) {
    const [, title, branch, baseBranch, rest] = crFailed;
    return {
      kind: 'code_review',
      tone: 'rose',
      badge: 'Code Review',
      subBadge: 'Execution Failed',
      title,
      meta: `${branch} → ${baseBranch}`,
      body: stripTrailingInstruction(rest.trim()) || rest.trim(),
      previewPrefix: 'Review',
    };
  }

  // 3. Code Review — Changes Requested (current & legacy formats)
  const crChanges = trimmed.match(
    /^\[MetroDeck Code Review\s*[—–-]\s*Changes Requested\]\s+"([\s\S]+?)"\s+on branch '([^']+)'\s*(?:->|→)\s*'([^']+)'(?:\s+needs changes:\s*|\s+)([\s\S]*)$/i
  );
  if (crChanges) {
    const [, title, branch, baseBranch, rest] = crChanges;
    const cleaned = stripTrailingInstruction(rest.trim());
    return {
      kind: 'code_review',
      tone: 'amber',
      badge: 'Code Review',
      subBadge: 'Changes Requested',
      title,
      meta: `${branch} → ${baseBranch}`,
      body: cleaned || rest.trim(),
      previewPrefix: 'Review',
    };
  }
  const crChangesLegacy = trimmed.match(
    /^\[MetroDeck Code Review\s*[—–-]\s*Changes Requested on branch '([^']+)'\]:\s*([\s\S]*)$/i
  );
  if (crChangesLegacy) {
    const [, branch, rest] = crChangesLegacy;
    return {
      kind: 'code_review',
      tone: 'amber',
      badge: 'Code Review',
      subBadge: 'Changes Requested',
      meta: branch,
      body: rest.replace(/\.\s*Please update branch[\s\S]*$/i, '').trim() || rest.trim(),
      previewPrefix: 'Review',
    };
  }

  // 4. Inter-Agent Message (`[From <name> (<role>, id=<id>)]: <msg>` or `[From <name> (<role>)]: <msg>`)
  const fromAgent = trimmed.match(/^\[From ([^\]()]+?)(?:\s+\(([^)]+)\))?\]:\s*([\s\S]+)$/);
  if (fromAgent) {
    const [, senderName, senderParen, rawBody] = fromAgent;
    let senderRole: string | undefined;
    let senderId: string | undefined;
    if (senderParen) {
      for (const rawPart of senderParen.split(',')) {
        const part = rawPart.trim();
        if (!part) continue;
        if (/^id=/i.test(part)) {
          senderId = part.slice(3).trim() || undefined;
        } else if (/^project=/i.test(part)) {
          // Routing hint for cross-project replies; omit from compact human badge
        } else if (!senderRole) {
          senderRole = part;
        }
      }
    }
    const cleanBody = rawBody
      .replace(/\n*\s*\[Reply via MetroDeck MCP `send_message`[^\]]*\]\s*$/i, '')
      .trim();
    return {
      kind: 'agent_message',
      tone: 'violet',
      badge: 'From Agent',
      title: senderName.trim(),
      subBadge: senderRole,
      meta: senderId,
      body: cleanBody || rawBody.trim(),
      previewPrefix: senderName.trim(),
    };
  }

  // 5. Inbox Q&A Answer (`[User answered your question "<q>"]: <ans>`)
  // Use a non-greedy match up to `"]:` so question titles containing embedded quotes still parse.
  const qaAnswer = trimmed.match(/^\[User answered your question "([\s\S]+?)"\]:\s*([\s\S]+)$/);
  if (qaAnswer) {
    const [, question, rawAns] = qaAnswer;
    const declined = /^\[User declined to answer\]/i.test(rawAns.trim());
    const cleanedAns = declined
      ? rawAns.replace(/^\[User declined to answer\]\s*/i, '').replace(/^\((.*)\)$/, '$1').trim() ||
        'Declined to answer'
      : rawAns.trim();
    return {
      kind: 'approval_answer',
      tone: declined ? 'slate' : 'cyan',
      badge: 'Inbox Answer',
      subBadge: declined ? 'Declined' : 'Answered',
      title: question,
      body: cleanedAns,
      previewPrefix: 'Answer',
    };
  }

  // 6. Access / Operator Fleet / Compute / Suggestion / Extension Approvals
  const accessGranted = trimmed.match(
    /^\[MetroDeck (Access Granted|Operator Fleet Access Granted|Compute Access Granted|Suggestion Approved|Extension Installed)\]\s*([\s\S]+)$/
  );
  if (accessGranted) {
    const [, label, body] = accessGranted;
    return {
      kind: 'access_granted',
      tone: 'emerald',
      badge: label,
      body: body.trim(),
      previewPrefix:
        label === 'Operator Fleet Access Granted'
          ? 'Fleet'
          : label === 'Compute Access Granted'
            ? 'Compute'
            : 'Approved',
    };
  }

  // 7. Autonomous /goal activation & continuation
  const goalActivated = trimmed.match(/^\[Autonomous \/goal mode activated\]\s*\n([\s\S]+)$/);
  if (goalActivated) {
    const rest = goalActivated[1].trim();
    const objMatch = rest.match(/^Objective:\s*(.+)$/m);
    const critMatch = rest.match(/^Completion criteria:\s*(.+)$/m);
    return {
      kind: 'goal',
      tone: 'indigo',
      badge: 'Autonomous Goal',
      subBadge: 'Started',
      title: objMatch ? objMatch[1].trim() : undefined,
      body: critMatch ? `Completion criteria: ${critMatch[1].trim()}` : objMatch ? '' : rest,
      previewPrefix: 'Goal',
    };
  }
  const goalCont = trimmed.match(
    /^Continue working toward your active \/goal \(iteration (\d+\/\d+)\):\s*([\s\S]+)$/
  );
  if (goalCont) {
    const [, iter, rest] = goalCont;
    const cleaned = rest
      .replace(/\s*Verify every deliverable with real evidence;[\s\S]*$/i, '')
      .trim();
    return {
      kind: 'goal',
      tone: 'indigo',
      badge: 'Autonomous Goal',
      subBadge: `Iteration ${iter}`,
      body: cleaned || rest.trim(),
      previewPrefix: 'Goal',
    };
  }

  // 8. Project Orchestrator bootstrap prompt
  const orch = trimmed.match(
    /^\[MetroDeck Project Orchestrator(?:\s*[—–-]\s*([^\]]+))?\]\s*([\s\S]*)$/
  );
  if (orch) {
    const [, projName, rest] = orch;
    const body = rest.trim();
    return {
      kind: 'orchestrator',
      tone: 'violet',
      badge: 'Orchestrator',
      title: projName?.trim() || 'Project Orchestrator',
      body: body || 'Orchestrator session initialized.',
      previewPrefix: 'Orchestrator',
      collapsible: body.length > 260,
    };
  }

  // 9. Context compaction / session continuation summaries (Claude Code & Antigravity)
  const claudeContinuation = trimmed.match(
    /^This session is being continued from a previous conversation that ran out of context\.\s*(?:The (?:summary below covers the earlier portion of the conversation|conversation is summarized below)[.:]?\s*)?([\s\S]*)$/i
  );
  if (claudeContinuation) {
    const rawRest = claudeContinuation[1] ?? '';
    const toolsMatch = rawRest.match(
      /<tools-used-before-summary>([\s\S]*?)<\/tools-used-before-summary>/i
    );
    const toolCount = toolsMatch
      ? toolsMatch[1]
          .split(',')
          .map((t) => t.trim())
          .filter(Boolean).length
      : 0;
    const cleanedBody = rawRest
      .replace(/<system-reminder>[\s\S]*?<\/system-reminder>/gi, '')
      .replace(/<tools-used-before-summary>[\s\S]*?<\/tools-used-before-summary>/gi, '')
      .replace(/^\s*Summary:\s*\r?\n?/i, '')
      .trim();
    return {
      kind: 'context_compaction',
      tone: 'slate',
      badge: 'Context Compacted',
      subBadge: 'Continued',
      title: 'Continued from previous conversation summary',
      meta: toolCount > 0 ? `${toolCount} ${toolCount === 1 ? 'tool' : 'tools'}` : undefined,
      body: cleanedBody || 'Conversation continued from earlier context summary.',
      previewPrefix: 'Compacted',
      collapsible: true,
    };
  }

  const contextSummaryBlock =
    trimmed.match(/^<CONTEXT_SUMMARY>\s*([\s\S]*?)(?:<\/CONTEXT_SUMMARY>\s*)?$/i) ??
    trimmed.match(
      /^The following is a summary of the conversation history that has been truncated to fit within the context window:\s*([\s\S]*)$/i
    );
  if (contextSummaryBlock) {
    const cleanedBody = (contextSummaryBlock[1] ?? '')
      .replace(
        /^The following is a summary of the conversation history that has been truncated to fit within the context window:\s*/i,
        ''
      )
      .replace(/<\/?summary>\s*/gi, '')
      .trim();
    return {
      kind: 'context_compaction',
      tone: 'slate',
      badge: 'Context Compacted',
      subBadge: 'Summary',
      title: 'Continued from previous conversation summary',
      body: cleanedBody || 'Conversation summary from earlier turns.',
      previewPrefix: 'Compacted',
      collapsible: true,
    };
  }

  // 10. Daemon restart auto-resume / System notices
  const sysRestart = trimmed.match(/^\[System:\s*([\s\S]+?)\]\s*([\s\S]*)$/);
  if (sysRestart) {
    const [, headerNote, rest] = sysRestart;
    const isRestart = /daemon restarted/i.test(headerNote);
    return {
      kind: 'system',
      tone: 'slate',
      badge: isRestart ? 'Auto-Resumed' : 'System',
      body: rest.trim() ? `${headerNote.trim()}\n\n${rest.trim()}` : headerNote.trim(),
      previewPrefix: isRestart ? 'Resumed' : 'System',
      collapsible: (headerNote.length + rest.length) > 320,
    };
  }

  // 10. Generic `[MetroDeck ...]` system/automation event fallback
  const genericMd = trimmed.match(/^\[MetroDeck\s+([^\]]+)\]\s*([\s\S]*)$/);
  if (genericMd) {
    const [, badge, rest] = genericMd;
    return {
      kind: 'system',
      tone: 'slate',
      badge: badge.trim(),
      body: rest.trim() || badge.trim(),
      previewPrefix: 'System',
      collapsible: rest.trim().length > 320,
    };
  }

  return null;
}

/**
 * Parse a transcript message with `role === 'user'` to separate:
 * - Prepended `[MetroDeck System Notice: ...]` banners attached to a real user prompt, and
 * - Standalone non-user messages (code reviews, inter-agent messages, approvals, goals, system notices).
 */
export function parsePromptMessage(rawText: string): ParsedPromptMessage {
  const input = rawText ?? '';
  const trimmed = input.trim();
  if (!trimmed) {
    return { systemNotice: null, special: null, cleanText: input };
  }

  // Check if a `[MetroDeck System Notice: ...]` was prepended onto a real prompt
  const noticeMatch = trimmed.match(LEADING_SYSTEM_NOTICE_RE);
  if (noticeMatch) {
    const noticeText = noticeMatch[1].trim();
    const remainder = noticeMatch[2].trim();
    if (!remainder) {
      return {
        systemNotice: null,
        special: {
          kind: 'system',
          tone: 'slate',
          badge: 'System Notice',
          body: noticeText,
          previewPrefix: 'System',
        },
        cleanText: noticeText,
      };
    }
    const innerSpecial = parseSpecialOnly(remainder);
    return {
      systemNotice: noticeText,
      special: innerSpecial,
      cleanText: remainder,
    };
  }

  const special = parseSpecialOnly(trimmed);
  if (special) {
    return {
      systemNotice: null,
      special,
      cleanText: trimmed,
    };
  }

  return {
    systemNotice: null,
    special: null,
    cleanText: input,
  };
}

const SPECIAL_SEGMENT_START_RE =
  /^(?:\[User answered your question "|\[MetroDeck (?:Code Review|Access Granted|Compute Access Granted|Suggestion Approved|Extension Installed|Project Orchestrator)|\[From [^\[\]()]+(?:\s+\([^)]+\))?\]:\s|\[Autonomous \/goal mode activated\]|This session is being continued from a previous conversation that ran out of context\.|<CONTEXT_SUMMARY>)/i;

function splitConsecutiveSpecialChunks(text: string): string[] {
  const lines = text.split(/\r?\n/);
  if (lines.length <= 1) return [text];

  const chunks: string[] = [];
  let current: string[] = [];

  for (let i = 0; i < lines.length; i++) {
    const line = lines[i];
    const trimmedLine = line.trimStart();
    if (
      i > 0 &&
      current.some((l) => l.trim().length > 0) &&
      SPECIAL_SEGMENT_START_RE.test(trimmedLine)
    ) {
      const joined = current.join('\n').trim();
      if (joined) chunks.push(joined);
      current = [line];
    } else {
      current.push(line);
    }
  }

  const tail = current.join('\n').trim();
  if (tail) chunks.push(tail);
  return chunks.length > 0 ? chunks : [text];
}

/**
 * Parse a user-role transcript message into one or more segments so back-to-back
 * automated/special prompts (such as answering two questions in a row before the
 * agent replies) each render with their own structured overlay card.
 */
export function parsePromptMessageSegments(rawText: string): ParsedPromptMessage[] {
  const input = rawText ?? '';
  const trimmed = input.trim();
  if (!trimmed) {
    return [{ systemNotice: null, special: null, cleanText: input }];
  }

  const noticeMatch = trimmed.match(LEADING_SYSTEM_NOTICE_RE);
  if (noticeMatch) {
    const noticeText = noticeMatch[1].trim();
    const remainder = noticeMatch[2].trim();
    if (!remainder) {
      return [parsePromptMessage(trimmed)];
    }
    const chunks = splitConsecutiveSpecialChunks(remainder);
    return chunks.map((chunk, idx) => {
      const parsed = parsePromptMessage(chunk);
      if (idx === 0) {
        return {
          systemNotice: parsed.systemNotice ?? noticeText,
          special: parsed.special,
          cleanText: parsed.cleanText,
        };
      }
      return parsed;
    });
  }

  const chunks = splitConsecutiveSpecialChunks(trimmed);
  if (chunks.length === 1) {
    return [parsePromptMessage(input)];
  }
  return chunks.map((chunk) => parsePromptMessage(chunk));
}

/**
 * Format a compact sidebar preview for a message whose raw role is `'user'`.
 */
export function formatPromptPreview(rawText: string): { prefix: string; text: string; isSpecial: boolean } {
  const parsed = parsePromptMessage(rawText);
  if (parsed.special) {
    const headline = parsed.special.title
      ? parsed.special.body
        ? `${parsed.special.title} — ${parsed.special.body}`
        : parsed.special.title
      : parsed.special.body;
    return {
      prefix: parsed.special.previewPrefix,
      text: headline.replace(/\s+/g, ' ').trim(),
      isSpecial: true,
    };
  }
  return {
    prefix: 'You',
    text: parsed.cleanText.replace(/\s+/g, ' ').trim(),
    isSpecial: false,
  };
}
