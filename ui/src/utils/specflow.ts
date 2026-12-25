import type {
  SpecChecklistGroup,
  SpecDiffEntry,
  SpecFlowCommentCard,
  SpecFlowSpecMeta,
  SpecFlowState,
  SpecFlowStatus,
} from '../types/specflow.ts';

export const STATUS_META: Record<
  SpecFlowStatus,
  { label: string; priority: number }
> = {
  needs_input: { label: 'Needs Input', priority: 4 },
  ready_review: { label: 'Ready for Review', priority: 3 },
  chewing: { label: 'Chewing', priority: 2 },
  draft: { label: 'Draft', priority: 1 },
  completed: { label: 'Completed', priority: 0 },
};

export function defaultSpecMeta(): SpecFlowSpecMeta {
  return {
    status: 'draft',
    archived: false,
    shipped_at: null,
    owned_globs: null,
    verify_cmd: null,
    last_verify: null,
    last_explored_content: '',
    last_explored_at: null,
    last_explore_summary: null,
    linked_agent_ids: [],
    owner_agent_id: null,
    deterministic_tests: [],
    comments: [],
    auto_updates: [],
  };
}

export function defaultSpecFlowState(): SpecFlowState {
  return {
    version: 1,
    schema_version: 1,
    min_reader_version: 1,
    revision: 0,
    updated_at: new Date().toISOString(),
    routing_prefs: {
      router_model: 'Gemini 2.5 Flash (fast team-matcher)',
      policy: 'auto_warm',
      pinned_agent_id: null,
      explore_model: 'Gemini 2.5 Flash',
      build_model: 'Auto (Match Agent Specialty)',
    },
    agent_meta: {},
    domain_memory: [
      {
        id: 'mem-core',
        domain: 'Core & Backend',
        files: 'crates/**, src/**, server/**',
        items: [],
      },
      {
        id: 'mem-ui',
        domain: 'UI & Client',
        files: 'ui/**, web/**, app/**',
        items: [],
      },
      {
        id: 'mem-ops',
        domain: 'Infra & CI',
        files: '.github/**, scripts/**, deploy/**',
        items: [],
      },
    ],
    specs: {},
  };
}

/** Real unified line diff: detects checked claims, reopened tasks, added lines, and deleted lines. */
export function computeSpecDiff(prevContent: string, curContent: string): SpecDiffEntry[] {
  const curLines = (curContent || '')
    .split('\n')
    .map((l) => l.trim())
    .filter(Boolean);
  const prevLines = (prevContent || '')
    .split('\n')
    .map((l) => l.trim())
    .filter(Boolean);

  const prevSet = new Set(prevLines);
  const curSet = new Set(curLines);
  const normTaskBody = (l: string) => l.replace(/^[-*]\s+\[[ xX]\]\s*/, '').trim();

  const prevUnchecked = new Set(
    prevLines.filter((l) => /^[-*]\s+\[ \]\s*/.test(l)).map(normTaskBody)
  );
  const prevChecked = new Set(
    prevLines.filter((l) => /^[-*]\s+\[[xX]\]\s*/.test(l)).map(normTaskBody)
  );
  const curTaskBodies = new Set(
    curLines.filter((l) => /^[-*]\s+\[[ xX]\]\s*/.test(l)).map(normTaskBody)
  );

  const entries: SpecDiffEntry[] = [];
  for (const line of curLines) {
    if (prevSet.has(line)) continue;
    if (/^[-*]\s+\[[xX]\]\s*/.test(line)) {
      const text = normTaskBody(line);
      entries.push({
        kind: prevUnchecked.has(text) ? 'checked' : 'checked_new',
        raw: line,
        text,
      });
    } else if (/^[-*]\s+\[ \]\s*/.test(line)) {
      const text = normTaskBody(line);
      entries.push({
        kind: prevChecked.has(text) ? 'unchecked' : 'added',
        raw: line,
        text,
      });
    } else {
      entries.push({ kind: 'added', raw: line, text: line });
    }
  }

  // Also surface deleted lines (excluding task lines that simply flipped checked state)
  for (const line of prevLines) {
    if (curSet.has(line)) continue;
    if (/^[-*]\s+\[[ xX]\]\s*/.test(line) && curTaskBodies.has(normTaskBody(line))) {
      continue;
    }
    entries.push({ kind: 'removed', raw: line, text: line });
  }

  return entries;
}

/** Single-source-of-truth checklist extraction directly from Markdown `- [ ]` / `- [x]` lines. */
export function extractChecklistGroups(markdown: string): SpecChecklistGroup[] {
  const lines = (markdown || '').split('\n');
  const groups: SpecChecklistGroup[] = [];
  let currentHeading = 'Checklist';
  let currentItems: SpecChecklistGroup['items'] = [];

  const flush = () => {
    if (currentItems.length > 0) {
      groups.push({ heading: currentHeading, items: currentItems });
      currentItems = [];
    }
  };

  for (let i = 0; i < lines.length; i++) {
    const line = lines[i];
    const hMatch = line.match(/^#{1,3}\s+(.+)$/);
    if (hMatch) {
      flush();
      currentHeading = hMatch[1].trim();
      continue;
    }
    const tMatch = line.match(/^\s*[-*]\s+\[([ xX])\]\s?(.*)$/);
    if (tMatch) {
      currentItems.push({
        lineIndex: i,
        checked: tMatch[1] !== ' ',
        text: tMatch[2].trim(),
        raw: line,
      });
    }
  }
  flush();
  return groups;
}

/** W3C-style fuzzy anchor match against a markdown block line. */
export function doesCommentMatchBlock(
  comment: SpecFlowCommentCard,
  blockText: string,
  startLine: number
): boolean {
  const q = comment.anchor?.quote_exact?.trim();
  if (!q) return false;
  const hay = (blockText || '').toLowerCase();
  const needle = q.toLowerCase();
  if (hay.includes(needle)) return true;
  if (
    typeof comment.anchor.line_hint === 'number' &&
    Math.abs(startLine - comment.anchor.line_hint) <= 2
  ) {
    const words = needle.split(/\s+/).filter((w) => w.length >= 4);
    if (words.length >= 2) {
      const hits = words.filter((w) => hay.includes(w)).length;
      if (hits / words.length >= 0.6) return true;
    }
  }
  return false;
}

export interface OwnerAgentCandidate {
  entity_id: string;
  name?: string | null;
  status?: string | null;
  role?: string | null;
}

/**
 * Resolve a spec document's assigned owner agent from a candidate agent list.
 * Returns the owning agent when `owner_agent_id` is set and the agent is alive
 * (not stopped/terminated/error); otherwise returns null so routing falls back cleanly.
 */
export function resolveLiveDocumentOwner<T extends OwnerAgentCandidate>(
  ownerAgentId: string | null | undefined,
  candidates: readonly T[]
): T | null {
  const id = (ownerAgentId ?? '').trim();
  if (!id) return null;
  const found = candidates.find((a) => a.entity_id === id);
  if (!found) return null;
  const st = (found.status || '').toLowerCase();
  if (st === 'stopped' || st === 'terminated' || st === 'error') return null;
  return found;
}

export function isSpecFlowCoordinatorRole(role: string | null | undefined): boolean {
  return (role || '').trim().toLowerCase() === 'specflow-coordinator';
}

export function isContextPath(path: string | null | undefined): boolean {
  return Boolean(path && path.trim().toLowerCase().endsWith('.context'));
}

/**
 * Derive the canonical twin `.context` relative path paired with a SpecFlow spec, board, or presentation.
 * Examples:
 * - `Auth.md` -> `Auth.context`
 * - `Backend/Auth.md` -> `Backend/Auth.context`
 * - `Arch/Flow.board.json` -> `Arch/Flow.context`
 * - `Review/Demo.deck.json` -> `Review/Demo.context`
 */
export function contextPathForSpec(specPath: string): string {
  const clean = (specPath || '').trim().replace(/^\/+/, '');
  if (!clean) return '';
  if (clean.toLowerCase().endsWith('.context')) return clean;
  if (clean.toLowerCase().endsWith('.board.json')) {
    return `${clean.slice(0, -'.board.json'.length)}.context`;
  }
  if (clean.toLowerCase().endsWith('.deck.json')) {
    return `${clean.slice(0, -'.deck.json'.length)}.context`;
  }
  if (clean.toLowerCase().endsWith('.md')) {
    return `${clean.slice(0, -'.md'.length)}.context`;
  }
  if (clean.toLowerCase().endsWith('.txt')) {
    return `${clean.slice(0, -'.txt'.length)}.context`;
  }
  return `${clean}.context`;
}

/**
 * Find the parent spec path (`.md`, `.board.json`, or `.txt`) that owns a given `.context` file,
 * if such a twin exists in `allFilePaths`.
 */
export function findTwinSpecForContext(
  contextPath: string,
  allFilePaths: Iterable<string>
): string | null {
  if (!isContextPath(contextPath)) return null;
  const stem = contextPath.slice(0, -'.context'.length).toLowerCase();
  for (const p of allFilePaths) {
    if (isContextPath(p)) continue;
    if (contextPathForSpec(p).toLowerCase() === `${stem}.context`) {
      return p;
    }
  }
  return null;
}

export function isCommentAttachedToDoc(
  comment: SpecFlowCommentCard,
  content: string
): boolean {
  if (!comment.anchor?.quote_exact?.trim()) return true;
  const lines = (content || '').split('\n');
  return lines.some((line, idx) => doesCommentMatchBlock(comment, line, idx));
}
