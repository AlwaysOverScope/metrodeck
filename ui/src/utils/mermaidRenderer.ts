/**
 * Lazy-loaded, XSS-hardened, theme-aware Mermaid diagram renderer.
 *
 * Pure parsing/sanitization helpers live here with zero browser globals so they can be
 * unit-tested directly under Node `--experimental-strip-types`. The `mermaid` library itself
 * is dynamically imported only on the first actual diagram render (0 KB overhead otherwise).
 */

export const DEFAULT_MERMAID_TEMPLATE = `flowchart LR
  A[Start] --> B{Decision}
  B -->|Yes| C[Done]
  B -->|No| D[Retry]`;

export function isMermaidFenceHeader(line: string): boolean {
  return /^\s*`{3,}mermaid(?:\s|$)/i.test(line);
}

const DIAGRAM_KIND_PATTERNS: Array<[RegExp, string]> = [
  [/^\s*(?:flowchart|graph)\b/i, 'Flowchart'],
  [/^\s*sequenceDiagram\b/i, 'Sequence'],
  [/^\s*stateDiagram(?:-v2)?\b/i, 'State'],
  [/^\s*classDiagram\b/i, 'Class'],
  [/^\s*erDiagram\b/i, 'ER Diagram'],
  [/^\s*gantt\b/i, 'Gantt'],
  [/^\s*pie\b/i, 'Pie Chart'],
  [/^\s*mindmap\b/i, 'Mindmap'],
  [/^\s*timeline\b/i, 'Timeline'],
  [/^\s*gitGraph\b/i, 'Git Graph'],
  [/^\s*xychart(?:-beta)?\b/i, 'XY Chart'],
  [/^\s*quadrantChart\b/i, 'Quadrant'],
  [/^\s*journey\b/i, 'User Journey'],
  [/^\s*sankey-beta\b/i, 'Sankey'],
  [/^\s*C4(?:Context|Container|Component|Dynamic|Deployment)\b/i, 'C4 Diagram'],
  [/^\s*architecture-beta\b/i, 'Architecture'],
  [/^\s*block-beta\b/i, 'Block Diagram'],
  [/^\s*packet-beta\b/i, 'Packet'],
  [/^\s*kanban\b/i, 'Kanban'],
];

/** Detect a human-friendly diagram label from Mermaid source text (ignoring %% comments / frontmatter). */
export function detectMermaidDiagramKind(source: string): string {
  const lines = (source || '').replace(/\r\n/g, '\n').split('\n');
  let inFrontmatter = false;
  let seenFrontmatter = false;
  for (let i = 0; i < lines.length; i++) {
    const t = lines[i].trim();
    if (!inFrontmatter && !seenFrontmatter && t === '---') {
      inFrontmatter = true;
      seenFrontmatter = true;
      continue;
    }
    if (inFrontmatter) {
      if (t === '---') inFrontmatter = false;
      continue;
    }
    if (!t || t.startsWith('%%')) continue;
    for (const [re, label] of DIAGRAM_KIND_PATTERNS) {
      if (re.test(t)) return label;
    }
    break;
  }
  return 'Diagram';
}

export type MarkdownMermaidSegment =
  | { kind: 'markdown'; text: string }
  | { kind: 'mermaid'; code: string };

/**
 * Split Markdown text into ordered Markdown vs. closed ` ```mermaid ... ``` ` segments.
 * Correctly skips non-mermaid fenced code blocks so nested examples are never split.
 */
export function splitMarkdownWithMermaidSegments(source: string): MarkdownMermaidSegment[] {
  const normalized = (source || '').replace(/\r\n/g, '\n');
  if (!/```mermaid(?:\s|$)/i.test(normalized)) {
    return normalized ? [{ kind: 'markdown', text: normalized }] : [];
  }

  const lines = normalized.split('\n');
  const segments: MarkdownMermaidSegment[] = [];
  let mdBuf: string[] = [];
  let otherFenceLen = 0;
  let mermaidFenceLen = 0;
  let mermaidOpenLine = '```mermaid';
  let mermaidBuf: string[] = [];

  const pushMd = (text: string) => {
    const prev = segments[segments.length - 1];
    if (prev && prev.kind === 'markdown') {
      prev.text = `${prev.text}\n${text}`;
    } else {
      segments.push({ kind: 'markdown', text });
    }
  };

  const flushMd = () => {
    if (mdBuf.length > 0) {
      pushMd(mdBuf.join('\n'));
      mdBuf = [];
    }
  };

  for (let i = 0; i < lines.length; i++) {
    const line = lines[i];

    if (mermaidFenceLen > 0) {
      const closeMatch = line.match(/^\s*(`{3,})\s*$/);
      if (closeMatch && closeMatch[1].length >= mermaidFenceLen) {
        segments.push({ kind: 'mermaid', code: mermaidBuf.join('\n').trim() });
        mermaidBuf = [];
        mermaidFenceLen = 0;
      } else {
        mermaidBuf.push(line);
      }
      continue;
    }

    if (otherFenceLen > 0) {
      mdBuf.push(line);
      const closeMatch = line.match(/^\s*(`{3,})\s*$/);
      if (closeMatch && closeMatch[1].length >= otherFenceLen) {
        otherFenceLen = 0;
      }
      continue;
    }

    const openMatch = line.match(/^\s*(`{3,})/);
    if (openMatch) {
      if (isMermaidFenceHeader(line)) {
        flushMd();
        mermaidFenceLen = openMatch[1].length;
        mermaidOpenLine = line;
        mermaidBuf = [];
      } else {
        otherFenceLen = openMatch[1].length;
        mdBuf.push(line);
      }
      continue;
    }

    mdBuf.push(line);
  }

  // Unclosed mermaid fence (e.g. still streaming from an agent) -> keep as plain code block until closed
  if (mermaidFenceLen > 0) {
    mdBuf.push(mermaidOpenLine, ...mermaidBuf);
  }
  flushMd();

  return segments;
}

/**
 * Defense-in-depth sanitizer for rendered Mermaid SVG markup (layered on top of Mermaid's
 * built-in `securityLevel: 'strict'` DOMPurify sanitization).
 */
export function sanitizeMermaidSvg(rawSvg: string): string {
  if (!rawSvg) return '';
  return rawSvg
    .replace(/<script\b[\s\S]*?<\/script>/gi, '')
    .replace(/\son[a-z]+\s*=\s*(?:"[^"]*"|'[^']*'|[^\s>]+)/gi, '')
    .replace(/(href|xlink:href)\s*=\s*(["'])\s*javascript:[\s\S]*?\2/gi, '$1=$2#$2');
}

export interface MermaidSvgDimensions {
  width: number;
  height: number;
}

/**
 * Extract intrinsic pixel dimensions of a Mermaid-rendered SVG from its `viewBox`
 * (or numeric `width`/`height` attributes when `viewBox` is absent).
 */
export function extractMermaidSvgDimensions(svg: string): MermaidSvgDimensions | null {
  if (!svg) return null;
  const openTagMatch = svg.match(/<svg\b[^>]*>/i);
  if (!openTagMatch) return null;
  const tag = openTagMatch[0];

  const vbMatch = tag.match(/\bviewBox\s*=\s*["']([^"']+)["']/i);
  if (vbMatch) {
    const parts = vbMatch[1]
      .trim()
      .split(/[\s,]+/)
      .map((p) => Number(p));
    if (parts.length === 4 && Number.isFinite(parts[2]) && Number.isFinite(parts[3]) && parts[2] > 0 && parts[3] > 0) {
      return {
        width: Math.round(parts[2] * 100) / 100,
        height: Math.round(parts[3] * 100) / 100,
      };
    }
  }

  const wMatch = tag.match(/\bwidth\s*=\s*["']\s*([0-9.]+)(?:px)?\s*["']/i);
  const hMatch = tag.match(/\bheight\s*=\s*["']\s*([0-9.]+)(?:px)?\s*["']/i);
  if (wMatch && hMatch) {
    const w = Number(wMatch[1]);
    const h = Number(hMatch[1]);
    if (Number.isFinite(w) && Number.isFinite(h) && w > 0 && h > 0) {
      return { width: Math.round(w * 100) / 100, height: Math.round(h * 100) / 100 };
    }
  }
  return null;
}

/**
 * Normalize Mermaid's root `<svg>` tag so zooming & resizing work smoothly everywhere:
 * - Removes Mermaid's inline `max-width: Npx` cap (which otherwise blocks scaling up in modals/canvas).
 * - Replaces `width="100%"` with concrete pixel `width`/`height` from `viewBox` so flex/pan containers
 *   never collapse and zooming changes real rendered dimensions predictably.
 */
export function normalizeMermaidSvgForScaling(svg: string): string {
  if (!svg) return '';
  const dims = extractMermaidSvgDimensions(svg);
  return svg.replace(/<svg\b[^>]*>/i, (openTag) => {
    let next = openTag.replace(/\bstyle\s*=\s*(["'])([\s\S]*?)\1/i, (_m, quote: string, body: string) => {
      const cleaned = body
        .replace(/(?:^|;)\s*max-width\s*:[^;]*(?=;|$)/gi, '')
        .replace(/^\s*;\s*|\s*;\s*$/g, '')
        .trim();
      return cleaned ? `style=${quote}${cleaned}${quote}` : '';
    });

    if (dims) {
      if (/\bwidth\s*=\s*["'][^"']*["']/i.test(next)) {
        next = next.replace(/\bwidth\s*=\s*["'][^"']*["']/i, `width="${dims.width}"`);
      } else {
        next = next.replace(/<svg\b/i, `<svg width="${dims.width}"`);
      }
      if (/\bheight\s*=\s*["'][^"']*["']/i.test(next)) {
        next = next.replace(/\bheight\s*=\s*["'][^"']*["']/i, `height="${dims.height}"`);
      } else {
        next = next.replace(/<svg\b/i, `<svg height="${dims.height}"`);
      }
    }

    if (!/\bpreserveAspectRatio\s*=/i.test(next)) {
      next = next.replace(/>$/, ' preserveAspectRatio="xMidYMid meet">');
    }
    return next;
  });
}

export type MermaidRenderResult =
  | { ok: true; svg: string }
  | { ok: false; error: string };

const SVG_CACHE_MAX = 64;
const svgCache = new Map<string, string>();
let mermaidModPromise: Promise<typeof import('mermaid')['default']> | null = null;
let renderQueue: Promise<void> = Promise.resolve();
let renderSeq = 0;
let lastInitTheme: 'dark' | 'light' | null = null;

async function loadMermaid() {
  if (!mermaidModPromise) {
    mermaidModPromise = import('mermaid').then((m) => m.default);
  }
  return mermaidModPromise;
}

function initMermaidForTheme(
  mermaid: typeof import('mermaid')['default'],
  themeMode: 'dark' | 'light'
) {
  if (lastInitTheme === themeMode) return;
  lastInitTheme = themeMode;
  const isDark = themeMode === 'dark';
  mermaid.initialize({
    startOnLoad: false,
    securityLevel: 'strict',
    suppressErrorRendering: true,
    theme: 'base',
    fontFamily: 'var(--ae-font-sans, Inter, system-ui, sans-serif)',
    themeVariables: isDark
      ? {
          darkMode: true,
          background: 'transparent',
          primaryColor: '#1b2234',
          primaryTextColor: '#eef2ff',
          primaryBorderColor: '#4c5f8f',
          secondaryColor: '#151b2b',
          secondaryTextColor: '#dbe4ff',
          secondaryBorderColor: '#364569',
          tertiaryColor: '#111622',
          tertiaryTextColor: '#cbd5f5',
          lineColor: '#7f93c4',
          textColor: '#eef2ff',
          mainBkg: '#1b2234',
          nodeBorder: '#4c5f8f',
          clusterBkg: 'rgba(139, 125, 255, 0.08)',
          clusterBorder: 'rgba(139, 125, 255, 0.36)',
          edgeLabelBackground: '#121723',
          actorBkg: '#1b2234',
          actorBorder: '#4c5f8f',
          actorTextColor: '#eef2ff',
          signalColor: '#9fb0db',
          signalTextColor: '#eef2ff',
          noteBkgColor: '#242038',
          noteBorderColor: '#7b6ef6',
          noteTextColor: '#eef2ff',
        }
      : {
          darkMode: false,
          background: 'transparent',
          primaryColor: '#f4f6fb',
          primaryTextColor: '#111827',
          primaryBorderColor: '#8d9bb8',
          secondaryColor: '#eef2fa',
          secondaryTextColor: '#1f2937',
          secondaryBorderColor: '#a6b3cc',
          tertiaryColor: '#ffffff',
          tertiaryTextColor: '#374151',
          lineColor: '#4b5563',
          textColor: '#111827',
          mainBkg: '#f4f6fb',
          nodeBorder: '#8d9bb8',
          clusterBkg: 'rgba(99, 102, 241, 0.06)',
          clusterBorder: 'rgba(99, 102, 241, 0.32)',
          edgeLabelBackground: '#ffffff',
          actorBkg: '#f4f6fb',
          actorBorder: '#8d9bb8',
          actorTextColor: '#111827',
          signalColor: '#4b5563',
          signalTextColor: '#111827',
          noteBkgColor: '#f5f3ff',
          noteBorderColor: '#6366f1',
          noteTextColor: '#1f2937',
        },
  });
}

function cleanupOrphanMermaidNode(id: string) {
  if (typeof document === 'undefined') return;
  document.getElementById(id)?.remove();
  document.getElementById(`d${id}`)?.remove();
}

export async function renderMermaidToSvg(
  rawCode: string,
  themeMode: 'dark' | 'light' = 'dark'
): Promise<MermaidRenderResult> {
  const code = (rawCode || '').trim();
  if (!code) {
    return { ok: false, error: 'Empty Mermaid diagram' };
  }

  const cacheKey = `${themeMode}\u0000${code}`;
  const cached = svgCache.get(cacheKey);
  if (cached) {
    return { ok: true, svg: cached };
  }

  let resolveResult!: (res: MermaidRenderResult) => void;
  const outPromise = new Promise<MermaidRenderResult>((resolve) => {
    resolveResult = resolve;
  });

  renderQueue = renderQueue
    .then(async () => {
      const hitAfterWait = svgCache.get(cacheKey);
      if (hitAfterWait) {
        resolveResult({ ok: true, svg: hitAfterWait });
        return;
      }
      const id = `ae-mmd-${++renderSeq}-${Math.random().toString(36).slice(2, 7)}`;
      try {
        const mermaid = await loadMermaid();
        initMermaidForTheme(mermaid, themeMode);
        const { svg } = await mermaid.render(id, code);
        const cleanSvg = normalizeMermaidSvgForScaling(sanitizeMermaidSvg(svg));
        if (svgCache.size >= SVG_CACHE_MAX) {
          const oldestKey = svgCache.keys().next().value;
          if (oldestKey !== undefined) svgCache.delete(oldestKey);
        }
        svgCache.set(cacheKey, cleanSvg);
        resolveResult({ ok: true, svg: cleanSvg });
      } catch (err) {
        cleanupOrphanMermaidNode(id);
        const message = err instanceof Error ? err.message : String(err);
        resolveResult({ ok: false, error: message || 'Invalid Mermaid syntax' });
      }
    })
    .catch(() => {
      // Keep queue chain alive
    });

  return outPromise;
}
