/**
 * Recognising an `agent_id` inside prose, so chat can show who a reference points at.
 *
 * Operators copy an agent_id out of the UI and paste it into a prompt; agents quote each other's
 * ids back in messages. Either way the reader sees `panascais-data-cente-1-70bd666b` — correct,
 * canonical, and unreadable. Worse, a *wrong* id is indistinguishable from a right one, which is
 * how a message intended for one session nearly reached another.
 *
 * Ids are generated as `<slug>-<8 hex>` (`unique_id` in `metrodeck-protocol`), where the slug is
 * lowercase alphanumeric segments joined by dashes and capped at 28 characters.
 */

/**
 * Matches the id shape. Deliberately anchored on the 8-hex suffix, which is what makes it
 * distinctive; a bare slug would match ordinary hyphenated words.
 *
 * Not sufficient on its own — see `AGENT_ID_NOTE` below.
 */
export const AGENT_ID_RE = /\b[a-z0-9]+(?:-[a-z0-9]+)*-[0-9a-f]{8}\b/g;

/**
 * A shape match is a *candidate*, never a conclusion.
 *
 * `fix-abcd1234` and a short git SHA with a prefix both satisfy the pattern. So rendering only
 * ever decorates a candidate that resolves to a session the client actually knows about;
 * everything else is left as literal text. That asymmetry is the point: in a transcript an
 * unrecognised token is almost certainly not an agent_id, and dressing it up as a broken
 * reference would invent a problem.
 *
 * The composer is the exception and inverts this — there, an id-shaped token that does *not*
 * resolve is exactly what the writer needs to see, before they send it.
 */
export const AGENT_ID_NOTE = true;

export interface AgentIdRef {
  id: string;
  start: number;
  end: number;
}

/** Every id-shaped candidate in `text`, in order, with positions. */
export function findAgentIdRefs(text: string): AgentIdRef[] {
  if (!text) return [];
  const out: AgentIdRef[] = [];
  // `exec` in a loop rather than `matchAll` so one regex object cannot leak `lastIndex` between
  // calls; the literal above is module-scoped and `/g`.
  const re = new RegExp(AGENT_ID_RE.source, 'g');
  let m: RegExpExecArray | null;
  while ((m = re.exec(text)) !== null) {
    out.push({ id: m[0], start: m.index, end: m.index + m[0].length });
  }
  return out;
}

/** The id a decorated element refers to, or `null` if the element is not one. */
export function agentIdFromElement(el: Element | null | undefined): string | null {
  const id = el?.getAttribute?.('data-agent-id');
  return id && id.length > 0 ? id : null;
}

/** Class applied to a marked candidate before any name is known. */
export const AGENT_ID_CLASS = 'md-agent-id';
/** Added once a candidate has been resolved to a real session. */
export const AGENT_ID_RESOLVED_CLASS = 'md-agent-id--resolved';

/**
 * Wrap id-shaped candidates in a marker span, skipping anything inside an HTML tag.
 *
 * Runs inside the markdown renderer, which is a pure function of its source text and whose output
 * is cached across every message in a session. So this records only what the text itself says —
 * the id — and never a session name, which can change while a cached render cannot.
 *
 * Tag-aware because ids turn up inside attributes: a worktree path in a file chip's `data-path`
 * holds one, and rewriting it there would corrupt the markup rather than decorate it. Splitting on
 * tags and transforming only the text between them mirrors how the renderer restores its other
 * placeholders.
 *
 * An id inside a code span *is* decorated. It is still a reference to a session, and the reader
 * benefits from knowing which one — unlike an attribute, where the text is machinery.
 */
export function markAgentIdCandidates(escapedHtml: string): string {
  const re = new RegExp(AGENT_ID_RE.source, 'g');
  return escapedHtml
    .split(/(<[^>]*>)/g)
    .map((part, i) =>
      i % 2 === 1
        ? part
        : part.replace(
            re,
            (id) => `<span class="${AGENT_ID_CLASS}" data-agent-id="${id}">${id}</span>`
          )
    )
    .join('');
}

export interface AgentIdLookupResult {
  name: string;
  runtime: string;
  status: string;
}

export interface AgentIdHint {
  id: string;
  /** `null` when no session with this id is known to the client. */
  resolved: AgentIdLookupResult | null;
}

/**
 * What the ids in a draft refer to, for showing under the composer before it is sent.
 *
 * This is the inverse of how the transcript treats an unresolved candidate. There, a token that
 * matches nothing is almost certainly prose and is left alone. Here the writer is about to send
 * it, so an id-shaped token that resolves to nothing is the single most useful thing to surface —
 * it is how `isolated-pops` reached an agent that could do nothing with it.
 *
 * The cost of that choice is that an id-shaped non-id (`fix-abcd1234`) is listed as unknown. A
 * quiet line saying so is a smaller harm than silence about a wrong address.
 *
 * Each id appears once, in first-seen order, however many times the draft repeats it.
 */
export function describeAgentIdRefs(
  text: string,
  lookup: (id: string) => AgentIdLookupResult | null
): AgentIdHint[] {
  const seen = new Set<string>();
  const out: AgentIdHint[] = [];
  for (const ref of findAgentIdRefs(text)) {
    if (seen.has(ref.id)) continue;
    seen.add(ref.id);
    out.push({ id: ref.id, resolved: lookup(ref.id) });
  }
  return out;
}
