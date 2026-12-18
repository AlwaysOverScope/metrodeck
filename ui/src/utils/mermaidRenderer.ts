/**
 * Lazy-loaded, XSS-hardened, theme-aware Mermaid diagram renderer.
 *
 * Pure parsing/sanitization helpers live here with zero browser globals so they can be
 * unit-tested directly under Node `--experimental-strip-types`. The `mermaid` library itself
 * is dynamically imported only on the first actual diagram render (0 KB overhead otherwise).
 */

import { safeHttpUrl } from './urlSafety.ts';

export const MAX_MERMAID_SOURCE_CHARS = 24_000;
export const MERMAID_RENDER_TIMEOUT_MS = 8_000;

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

const ALLOWED_SVG_TAGS = new Set<string>([
  'svg',
  'g',
  'defs',
  'symbol',
  'marker',
  'clippath',
  'mask',
  'pattern',
  'switch',
  'title',
  'desc',
  'style',
  'path',
  'rect',
  'circle',
  'ellipse',
  'line',
  'polyline',
  'polygon',
  'text',
  'tspan',
  'textpath',
  'lineargradient',
  'radialgradient',
  'stop',
  'filter',
  'fegaussianblur',
  'feoffset',
  'feblend',
  'fecolormatrix',
  'feflood',
  'fecomposite',
  'femerge',
  'femergenode',
  'fedropshadow',
  'a',
  'use',
]);

const LOCAL_FRAGMENT_REF_RE = /^#[A-Za-z_][A-Za-z0-9_.:-]*$/;
const DANGEROUS_TAG_NAMES =
  'script|foreignObject|iframe|object|embed|animate|animateTransform|animateMotion|set|mpath|image|feImage|handler|listener|audio|video|form|input|meta|link|base';

const GLOBAL_HOST_SELECTOR_RE =
  /(?:^|[\s>+~,(])(?:html|body|:root|:host)(?=$|[\s>+~.#[:),])|^\s*\*(?=$|[\s>+~.#[:),])/i;

function stripGlobalDocumentSelectors(css: string): string {
  if (!css.includes('{')) return css;
  return css.replace(/([^{}@][^{}]*)\{([^{}]*)\}/g, (full, selectorList: string, body: string) => {
    const trimmedSel = selectorList.trim();
    if (!trimmedSel) return full;
    const kept = selectorList
      .split(',')
      .map((s) => s.trim())
      .filter((s) => s.length > 0 && !GLOBAL_HOST_SELECTOR_RE.test(s));
    if (kept.length === 0) return '';
    return `${kept.join(', ')}{${body}}`;
  });
}

function decodeCssBackslashEscapes(css: string): string {
  // Decode CSS Syntax Level 3 hex escapes (`\72 `, `\000072`) and single-char escapes (`\r`, `\u`)
  // so obfuscated keywords like `u\72 l(...)`, `@\69mport`, `b\6f dy`, or `u\rl(...)` normalize
  // into their canonical forms before keyword/URL/selector sanitization runs.
  return css
    .replace(/\\([0-9a-fA-F]{1,6})[\t\r\n\f ]?/g, (_m, hex: string) => {
      const cp = Number.parseInt(hex, 16);
      if (!Number.isFinite(cp) || cp <= 0x1f || cp === 0x7f || cp > 0x10ffff) {
        return '';
      }
      try {
        return String.fromCodePoint(cp);
      } catch {
        return '';
      }
    })
    .replace(/\\([\s\S])/g, (_m, ch: string) => (ch === '\r' || ch === '\n' ? '' : ch))
    .replace(/\\/g, '');
}

export function sanitizeSvgCss(css: string): string {
  if (!css) return '';
  // 1. Strip CSS comments first so obfuscated `@im/**/port` or `u/**/rl(...)` cannot slip through.
  let out = css.replace(/\/\*[\s\S]*?\*\//g, '');
  // 2. Decode CSS backslash escapes (`\75rl`, `u\72 l`, `@\69mport`) and strip any remaining `\`.
  out = decodeCssBackslashEscapes(out);
  // 3. Re-strip comments in case a comment delimiter was formed via backslash escapes.
  out = out.replace(/\/\*[\s\S]*?\*\//g, '');
  // 4. Strip @import and @font-face rules completely.
  out = out.replace(/@font-face\s*\{[^}]*\}/gi, '');
  out = out.replace(/@(?:import|font-face)\b[^;{}]*(?:;|$)/gi, '');
  // 5. Neutralize image-set() / -webkit-image-set(), expression(), -moz-binding, and behavior.
  out = out.replace(/(?:-webkit-)?image-set\s*\((?:[^()]|\([^()]*\))*\)/gi, 'none');
  out = out.replace(/(?:-webkit-)?image-set\s*\([^);{}]*/gi, 'none');
  out = out.replace(/expression\s*\((?:[^()]|\([^()]*\))*\)/gi, 'none');
  out = out.replace(/expression\s*\([^);{}]*/gi, 'none');
  out = out.replace(/(?:-moz-binding|behavior)\s*:[^;{}]*(?:;|$)/gi, '');
  // 6. Neutralize url(...) unless it is strictly a local `#fragment` ref.
  out = out.replace(/url\s*\(([^)]*)\)/gi, (_m, innerRaw: string) => {
    const inner = innerRaw.trim().replace(/^["']|["']$/g, '').trim();
    if (LOCAL_FRAGMENT_REF_RE.test(inner)) {
      return `url(${inner})`;
    }
    return 'none';
  });
  // Catch unclosed `url(` without a closing `)` before `;`, `{`, `}`, or EOF
  out = out.replace(/url\s*\([^);{}]*(?=[;{}]|$)/gi, 'none');
  // 7. Reject bare global document selectors (`html`, `body`, `:root`, `:host`, bare `*`)
  //    that could deface or poison CSS variables on the host MetroDeck document.
  out = stripGlobalDocumentSelectors(out);
  return out;
}

function hasUnsafeAttrUrl(val: string): boolean {
  let unsafe = false;
  val.replace(/url\s*\(([^)]*)\)/gi, (_m, innerRaw: string) => {
    const inner = innerRaw.trim().replace(/^["']|["']$/g, '').trim();
    if (!LOCAL_FRAGMENT_REF_RE.test(inner)) {
      unsafe = true;
    }
    return '';
  });
  return unsafe;
}

function sanitizeSvgHref(tagName: string, rawVal: string): string | null {
  const trimmed = (rawVal || '').trim();
  if (!trimmed || /[\u0000-\u001f\u007f]/.test(trimmed)) return null;
  if (tagName === 'a') {
    if (LOCAL_FRAGMENT_REF_RE.test(trimmed)) return trimmed;
    return safeHttpUrl(trimmed);
  }
  return LOCAL_FRAGMENT_REF_RE.test(trimmed) ? trimmed : null;
}

function sanitizeSvgElementAttributes(el: Element, tagName: string): boolean {
  const attrs = Array.from(el.attributes);
  let hasExternalAnchorHref = false;
  for (const attr of attrs) {
    const nameLower = attr.name.toLowerCase();
    if (
      nameLower.startsWith('on') ||
      nameLower === 'srcdoc' ||
      nameLower === 'formaction' ||
      nameLower === 'action' ||
      nameLower === 'xlink:actuate' ||
      nameLower === 'xlink:show'
    ) {
      el.removeAttribute(attr.name);
      continue;
    }
    if (nameLower === 'href' || nameLower === 'xlink:href') {
      const safeHref = sanitizeSvgHref(tagName, attr.value);
      if (!safeHref) {
        if (tagName === 'use') {
          return false;
        }
        el.removeAttribute(attr.name);
      } else {
        el.setAttribute(attr.name, safeHref);
        if (tagName === 'a' && /^https?:\/\//i.test(safeHref)) {
          hasExternalAnchorHref = true;
        }
      }
      continue;
    }
    if (nameLower === 'style') {
      el.setAttribute(attr.name, sanitizeSvgCss(attr.value));
      continue;
    }
    if (/url\s*\(/i.test(attr.value) && hasUnsafeAttrUrl(attr.value)) {
      el.removeAttribute(attr.name);
    }
  }
  if (tagName === 'a' && hasExternalAnchorHref) {
    el.setAttribute('target', '_blank');
    el.setAttribute('rel', 'noopener noreferrer');
  }
  return true;
}

const SVG_NS = 'http://www.w3.org/2000/svg';

function sanitizeSvgDomTree(root: Element): void {
  sanitizeSvgElementAttributes(root, root.localName.toLowerCase());
  const stack: Element[] = Array.from(root.children);
  while (stack.length > 0) {
    const el = stack.pop()!;
    const tag = el.localName.toLowerCase();
    if (el.namespaceURI !== SVG_NS || !ALLOWED_SVG_TAGS.has(tag)) {
      el.remove();
      continue;
    }
    if (!sanitizeSvgElementAttributes(el, tag)) {
      el.remove();
      continue;
    }
    if (tag === 'style') {
      el.textContent = sanitizeSvgCss(el.textContent || '');
      continue;
    }
    for (const child of Array.from(el.children)) {
      stack.push(child);
    }
  }
}

function sanitizeMermaidSvgFallback(rawSvg: string): string {
  const pairedRe = new RegExp(
    `<(${DANGEROUS_TAG_NAMES})\\b[\\s\\S]*?<\\/\\1\\s*>`,
    'gi'
  );
  const selfClosingOrOpenRe = new RegExp(
    `<\\/?(?:${DANGEROUS_TAG_NAMES})\\b[^>]*>`,
    'gi'
  );

  let out = rawSvg.replace(pairedRe, '').replace(selfClosingOrOpenRe, '');

  // Sanitize <style> blocks
  out = out.replace(
    /(<style\b[^>]*>)([\s\S]*?)(<\/style\s*>)/gi,
    (_m, open: string, body: string, close: string) => `${open}${sanitizeSvgCss(body)}${close}`
  );

  // Strip <use> elements whose href/xlink:href is not a local #fragment
  out = out.replace(/<use\b[^>]*?(?:\/>|>[\s\S]*?<\/use\s*>)/gi, (tag) => {
    const hrefMatch = tag.match(/\b(?:xlink:)?href\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s>]+))/i);
    if (!hrefMatch) return tag;
    const val = (hrefMatch[1] ?? hrefMatch[2] ?? hrefMatch[3] ?? '').trim();
    return LOCAL_FRAGMENT_REF_RE.test(val) ? tag : '';
  });

  // Strip all inline event handlers (`on*=...`)
  out = out.replace(/\s+on[a-z0-9_-]*\s*=\s*(?:"[^"]*"|'[^']*'|[^\s>]+)/gi, '');

  // Sanitize inline style attributes
  out = out.replace(
    /\sstyle\s*=\s*(?:"([^"]*)"|'([^']*)')/gi,
    (_m, dq: string | undefined, sq: string | undefined) => {
      const val = sanitizeSvgCss(dq ?? sq ?? '');
      const quote = dq !== undefined ? '"' : "'";
      return ` style=${quote}${val}${quote}`;
    }
  );

  // Sanitize href / xlink:href attributes globally (block javascript:, vbscript:, data:, file:, etc.)
  out = out.replace(
    /\s((?:xlink:)?href)\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s>]+))/gi,
    (_m, attrName: string, dq: string | undefined, sq: string | undefined, uq: string | undefined) => {
      const rawVal = (dq ?? sq ?? uq ?? '').trim();
      const safe = sanitizeSvgHref('a', rawVal);
      if (!safe) return '';
      return ` ${attrName}="${safe.replace(/"/g, '&quot;')}"`;
    }
  );

  // Strip presentation attributes carrying external/data/javascript url(...)
  out = out.replace(
    /\s(fill|stroke|filter|clip-path|mask|marker-start|marker-mid|marker-end)\s*=\s*(?:"([^"]*)"|'([^']*)')/gi,
    (full, _attr: string, dq: string | undefined, sq: string | undefined) => {
      const val = dq ?? sq ?? '';
      return /url\s*\(/i.test(val) && hasUnsafeAttrUrl(val) ? '' : full;
    }
  );

  return out;
}

/**
 * Strict allowlist SVG sanitizer for rendered Mermaid markup (layered on top of Mermaid's
 * built-in `securityLevel: 'strict'` + `htmlLabels: false`). Uses `DOMParser` DOM-tree
 * allowlist sanitization in browser/WebView runtimes and a hardened fallback in Node.
 */
export function sanitizeMermaidSvg(rawSvg: string): string {
  if (!rawSvg) return '';
  if (typeof DOMParser !== 'undefined' && typeof XMLSerializer !== 'undefined') {
    try {
      const doc = new DOMParser().parseFromString(rawSvg, 'image/svg+xml');
      const root = doc.documentElement;
      if (
        !root ||
        root.namespaceURI !== SVG_NS ||
        root.localName.toLowerCase() !== 'svg' ||
        doc.getElementsByTagName('parsererror').length > 0
      ) {
        return '';
      }
      sanitizeSvgDomTree(root);
      return new XMLSerializer().serializeToString(root);
    } catch {
      return '';
    }
  }
  return sanitizeMermaidSvgFallback(rawSvg);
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
    secure: [
      'secure',
      'securityLevel',
      'startOnLoad',
      'maxTextSize',
      'maxEdges',
      'themeCSS',
      'htmlLabels',
    ],
    htmlLabels: false,
    maxTextSize: MAX_MERMAID_SOURCE_CHARS,
    maxEdges: 500,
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

/**
 * Escape bare `;` inside Mermaid `sequenceDiagram` text payloads as `#59;` (Mermaid's native
 * entity escape) while preserving existing Mermaid `#<entity>;` sequences.
 *
 * Mermaid's sequenceDiagram lexer treats unescaped `;` as a statement separator even inside
 * `Note ...: ...`, message labels, participant aliases, and block labels, causing cryptic
 * `Expecting 'SOLID_ARROW'..., got 'NEWLINE'` parse errors whenever prose includes a semicolon.
 */
function escapeSequenceSemicolons(text: string): string {
  return text.replace(/(#(?:\d+|x[0-9a-fA-F]+|[a-zA-Z]+);)|;/g, (_match, entity?: string) =>
    entity ? entity : '#59;'
  );
}

const SEQ_COLON_TEXT_RE =
  /^(?:Note\s+(?:left\s+of|right\s+of|over)\b|title\b|[^\s;]+?\s*(?:<<-->>|<<->>|-->>|--x|--\)|--<<|->>|-x|-\)|-<<|-->|->))/i;
const SEQ_ALIAS_RE =
  /^(\s*(?:(?:create\s+)?(?:participant|actor))\s+\S+\s+as\s+)(.*)$/i;
const SEQ_BLOCK_LABEL_RE =
  /^(\s*(?:loop|alt|else|opt|par|and|critical|option|break)\s+)(.*)$/i;

export function repairMermaidSequenceSemicolons(source: string): string {
  if (!source || !source.includes(';')) return source;
  if (detectMermaidDiagramKind(source) !== 'Sequence') return source;

  const normalized = source.replace(/\r\n/g, '\n');
  let changed = false;
  const out = normalized.split('\n').map((line) => {
    if (!line.includes(';')) return line;
    const trimmed = line.trim();
    if (!trimmed || trimmed.startsWith('%%')) return line;

    const colonIdx = line.indexOf(':');
    if (colonIdx !== -1 && SEQ_COLON_TEXT_RE.test(trimmed)) {
      const head = line.slice(0, colonIdx + 1);
      const tail = line.slice(colonIdx + 1);
      const fixedTail = escapeSequenceSemicolons(tail);
      if (fixedTail !== tail) {
        changed = true;
        return head + fixedTail;
      }
      return line;
    }

    const aliasMatch = line.match(SEQ_ALIAS_RE);
    if (aliasMatch) {
      const fixedAlias = escapeSequenceSemicolons(aliasMatch[2]);
      if (fixedAlias !== aliasMatch[2]) {
        changed = true;
        return aliasMatch[1] + fixedAlias;
      }
      return line;
    }

    const blockMatch = line.match(SEQ_BLOCK_LABEL_RE);
    if (blockMatch) {
      const fixedLabel = escapeSequenceSemicolons(blockMatch[2]);
      if (fixedLabel !== blockMatch[2]) {
        changed = true;
        return blockMatch[1] + fixedLabel;
      }
      return line;
    }

    return line;
  });

  return changed ? out.join('\n') : source;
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
  if (code.length > MAX_MERMAID_SOURCE_CHARS) {
    return {
      ok: false,
      error: `Mermaid diagram exceeds maximum supported length (${MAX_MERMAID_SOURCE_CHARS.toLocaleString()} characters)`,
    };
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
      let retryId: string | null = null;
      let timeoutHandle: ReturnType<typeof setTimeout> | null = null;
      try {
        const mermaid = await loadMermaid();
        initMermaidForTheme(mermaid, themeMode);
        const timeoutPromise = new Promise<never>((_resolve, reject) => {
          timeoutHandle = setTimeout(() => {
            reject(new Error('Mermaid diagram render timed out'));
          }, MERMAID_RENDER_TIMEOUT_MS);
        });
        let svg: string;
        try {
          ({ svg } = await Promise.race([mermaid.render(id, code), timeoutPromise]));
        } catch (firstErr) {
          cleanupOrphanMermaidNode(id);
          const repaired = repairMermaidSequenceSemicolons(code);
          if (repaired === code) throw firstErr;
          retryId = `ae-mmd-${++renderSeq}-${Math.random().toString(36).slice(2, 7)}`;
          try {
            ({ svg } = await Promise.race([mermaid.render(retryId, repaired), timeoutPromise]));
          } catch {
            cleanupOrphanMermaidNode(retryId);
            throw firstErr;
          }
        }
        const sanitizedSvg = sanitizeMermaidSvg(svg);
        if (!sanitizedSvg) {
          resolveResult({ ok: false, error: 'Mermaid diagram produced empty or invalid SVG output' });
          return;
        }
        const cleanSvg = normalizeMermaidSvgForScaling(sanitizedSvg);
        if (svgCache.size >= SVG_CACHE_MAX) {
          const oldestKey = svgCache.keys().next().value;
          if (oldestKey !== undefined) svgCache.delete(oldestKey);
        }
        svgCache.set(cacheKey, cleanSvg);
        resolveResult({ ok: true, svg: cleanSvg });
      } catch (err) {
        cleanupOrphanMermaidNode(id);
        if (retryId) cleanupOrphanMermaidNode(retryId);
        const message = err instanceof Error ? err.message : String(err);
        resolveResult({ ok: false, error: message || 'Invalid Mermaid syntax' });
      } finally {
        if (timeoutHandle !== null) clearTimeout(timeoutHandle);
      }
    })
    .catch(() => {
      // Keep queue chain alive
    });

  return outPromise;
}
