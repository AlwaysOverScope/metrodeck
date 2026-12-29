/**
 * Unified MetroDeck Presentation (`.deck.json`) data model, theme system,
 * slide layout factories, and sandboxed HTML slide srcdoc builder.
 *
 * Supports both PowerPoint-style structured slides (`kind: 'slide'`) AND
 * custom HTML/CSS/JS slides (`kind: 'html'`) inside a single `.deck.json` file.
 */

export type PresentationMode = 'slides' | 'html';

export type PresentationThemeId =
  | 'obsidian'
  | 'porcelain'
  | 'midnight'
  | 'warm_paper'
  | 'terminal';

export type SlideLayout =
  | 'title'
  | 'bullets'
  | 'two_column'
  | 'metrics'
  | 'code'
  | 'quote'
  | 'section'
  | 'blank'
  | 'html';

export interface SlideMetric {
  value: string;
  label: string;
  detail?: string;
}

export interface PresentationSlide {
  id: string;
  kind: 'slide' | 'html';
  layout: SlideLayout;
  title: string;
  subtitle?: string;
  kicker?: string;
  body?: string;
  bullets?: string[];
  leftTitle?: string;
  leftBullets?: string[];
  rightTitle?: string;
  rightBullets?: string[];
  metrics?: SlideMetric[];
  code?: string;
  codeLanguage?: string;
  quote?: string;
  quoteAuthor?: string;
  html?: string;
  css?: string;
  js?: string;
  notes?: string;
  accent?: string;
  background?: string;
}

export interface PresentationDeck {
  version: 1;
  title: string;
  mode: PresentationMode;
  theme: PresentationThemeId;
  aspectRatio: '16:9';
  customCss?: string;
  slides: PresentationSlide[];
}

export interface PresentationThemeTokens {
  id: PresentationThemeId;
  label: string;
  bg: string;
  bgGradient: string;
  surface: string;
  border: string;
  text: string;
  muted: string;
  accent: string;
  accentSoft: string;
  codeBg: string;
  isDark: boolean;
}

export const PRESENTATION_THEMES: Record<PresentationThemeId, PresentationThemeTokens> = {
  obsidian: {
    id: 'obsidian',
    label: 'Obsidian Glass',
    bg: '#0C0E14',
    bgGradient: 'radial-gradient(circle at 85% 15%, rgba(139, 125, 255, 0.2), transparent 52%), #0C0E14',
    surface: '#151924',
    border: '#272E42',
    text: '#F3F4FA',
    muted: '#9CA6BE',
    accent: '#8B7DFF',
    accentSoft: 'rgba(139, 125, 255, 0.16)',
    codeBg: '#090B10',
    isDark: true,
  },
  porcelain: {
    id: 'porcelain',
    label: 'Porcelain Crisp',
    bg: '#F8FAFC',
    bgGradient: 'radial-gradient(circle at 88% 12%, rgba(37, 99, 235, 0.08), transparent 50%), #F8FAFC',
    surface: '#FFFFFF',
    border: '#CBD5E1',
    text: '#0F172A',
    muted: '#475569',
    accent: '#2563EB',
    accentSoft: 'rgba(37, 99, 235, 0.1)',
    codeBg: '#0F172A',
    isDark: false,
  },
  midnight: {
    id: 'midnight',
    label: 'Midnight Slate',
    bg: '#081226',
    bgGradient: 'radial-gradient(circle at 80% 18%, rgba(56, 189, 248, 0.2), transparent 54%), #081226',
    surface: '#10203D',
    border: '#1E3A5F',
    text: '#F0F9FF',
    muted: '#94B8D8',
    accent: '#38BDF8',
    accentSoft: 'rgba(56, 189, 248, 0.16)',
    codeBg: '#050C1B',
    isDark: true,
  },
  warm_paper: {
    id: 'warm_paper',
    label: 'Warm Editorial',
    bg: '#FAF7F2',
    bgGradient: 'radial-gradient(circle at 90% 10%, rgba(217, 119, 6, 0.1), transparent 50%), #FAF7F2',
    surface: '#FFFFFF',
    border: '#E5DDD0',
    text: '#1C1917',
    muted: '#57534E',
    accent: '#C2410C',
    accentSoft: 'rgba(194, 65, 12, 0.1)',
    codeBg: '#1C1917',
    isDark: false,
  },
  terminal: {
    id: 'terminal',
    label: 'Terminal Signal',
    bg: '#070D0B',
    bgGradient: 'radial-gradient(circle at 84% 16%, rgba(16, 185, 129, 0.18), transparent 52%), #070D0B',
    surface: '#0F1B17',
    border: '#1E3A30',
    text: '#ECFDF5',
    muted: '#86B8A3',
    accent: '#10B981',
    accentSoft: 'rgba(16, 185, 129, 0.16)',
    codeBg: '#040806',
    isDark: true,
  },
};

export const PRESENTATION_THEME_LIST: PresentationThemeTokens[] = Object.values(PRESENTATION_THEMES);

export interface SlideLayoutOption {
  id: SlideLayout;
  label: string;
  description: string;
  kind: 'slide' | 'html';
}

export const SLIDE_LAYOUT_OPTIONS: SlideLayoutOption[] = [
  { id: 'title', label: 'Title Cover', description: 'Hero title, kicker, and subtitle', kind: 'slide' },
  { id: 'bullets', label: 'Key Points', description: 'Heading with structured bullet list', kind: 'slide' },
  { id: 'two_column', label: 'Two Columns', description: 'Side-by-side comparison or split', kind: 'slide' },
  { id: 'metrics', label: 'Metrics / KPIs', description: 'Highlight 2–4 key numbers', kind: 'slide' },
  { id: 'code', label: 'Code & Notes', description: 'Syntax block with commentary', kind: 'slide' },
  { id: 'quote', label: 'Pull Quote', description: 'Centered statement & attribution', kind: 'slide' },
  { id: 'section', label: 'Section Divider', description: 'Chapter break title card', kind: 'slide' },
  { id: 'blank', label: 'Freeform Text', description: 'Open canvas with headline & body', kind: 'slide' },
  { id: 'html', label: 'Custom HTML', description: 'Full HTML/CSS/JS sandboxed slide', kind: 'html' },
];

const VALID_THEMES = new Set<string>(Object.keys(PRESENTATION_THEMES));
const VALID_LAYOUTS = new Set<string>(SLIDE_LAYOUT_OPTIONS.map((o) => o.id));

export function isDeckPath(path: string | null | undefined): boolean {
  return Boolean(path && path.toLowerCase().endsWith('.deck.json'));
}

export function deckDisplayName(path: string): string {
  const base = path.split('/').pop() || path;
  return base.replace(/\.deck\.json$/i, '');
}

export function makeSlideId(prefix = 'slide'): string {
  return `${prefix}_${Date.now().toString(36)}_${Math.random().toString(36).slice(2, 6)}`;
}

export function getThemeTokens(themeId: string | null | undefined): PresentationThemeTokens {
  if (themeId && VALID_THEMES.has(themeId)) {
    return PRESENTATION_THEMES[themeId as PresentationThemeId];
  }
  return PRESENTATION_THEMES.obsidian;
}

export function createStarterHtmlSlide(title = 'Interactive Architecture', index = 1): PresentationSlide {
  return {
    id: makeSlideId(`html_${index}`),
    kind: 'html',
    layout: 'html',
    title,
    html: `<div class="slide-root">
  <div class="eyebrow">CUSTOM HTML SLIDE</div>
  <h1>${escapeHtml(title)}</h1>
  <p class="lead">Edit HTML, CSS, or JS directly — or ask an agent via <code>presentation_define</code> to craft bespoke visuals, animated diagrams, or interactive demos.</p>
  <div class="card-grid">
    <div class="metric-card">
      <div class="metric-val">16:9</div>
      <div class="metric-lbl">1280×720 Canvas</div>
    </div>
    <div class="metric-card">
      <div class="metric-val">Sandboxed</div>
      <div class="metric-lbl">Safe Isolated Runtime</div>
    </div>
    <div class="metric-card">
      <div class="metric-val">Theme Vars</div>
      <div class="metric-lbl">CSS Token Synced</div>
    </div>
  </div>
</div>`,
    css: `.slide-root {
  height: 100%;
  padding: 64px 76px;
  display: flex;
  flex-direction: column;
  justify-content: center;
  gap: 24px;
}
.eyebrow {
  font-size: 13px;
  font-weight: 700;
  letter-spacing: 0.16em;
  color: var(--deck-accent);
}
h1 {
  margin: 0;
  font-size: 58px;
  line-height: 1.08;
  letter-spacing: -0.025em;
}
.lead {
  margin: 0;
  max-width: 820px;
  font-size: 22px;
  line-height: 1.5;
  color: var(--deck-muted);
}
.lead code {
  padding: 2px 8px;
  border-radius: 6px;
  background: var(--deck-accent-soft);
  color: var(--deck-accent);
  font-size: 0.9em;
}
.card-grid {
  display: grid;
  grid-template-columns: repeat(3, 1fr);
  gap: 20px;
  margin-top: 12px;
}
.metric-card {
  padding: 24px 26px;
  border-radius: 16px;
  background: var(--deck-surface);
  border: 1px solid var(--deck-border);
}
.metric-val {
  font-size: 32px;
  font-weight: 700;
  color: var(--deck-accent);
}
.metric-lbl {
  margin-top: 6px;
  font-size: 15px;
  color: var(--deck-muted);
}`,
    js: '',
    notes: 'Customize this HTML slide directly or delegate custom layouts to an agent.',
  };
}

export function createSlideFromLayout(layout: SlideLayout, index = 1): PresentationSlide {
  if (layout === 'html') {
    return createStarterHtmlSlide(`Custom Slide ${index}`, index);
  }
  const id = makeSlideId(`s${index}`);
  switch (layout) {
    case 'title':
      return {
        id,
        kind: 'slide',
        layout: 'title',
        kicker: 'PRESENTATION',
        title: 'Untitled Presentation',
        subtitle: 'Click any text on the slide to edit directly, or ask an agent to populate slides.',
        notes: 'Opening title slide.',
      };
    case 'two_column':
      return {
        id,
        kind: 'slide',
        layout: 'two_column',
        kicker: 'COMPARISON',
        title: 'Two-Column Overview',
        leftTitle: 'Current State',
        leftBullets: ['First observation', 'Second constraint', 'Key bottleneck'],
        rightTitle: 'Proposed Architecture',
        rightBullets: ['Targeted improvement', 'Simpler operational model', 'Expected outcome'],
        notes: '',
      };
    case 'metrics':
      return {
        id,
        kind: 'slide',
        layout: 'metrics',
        kicker: 'IMPACT',
        title: 'Key Metrics',
        subtitle: 'Headline numbers driving the decision',
        metrics: [
          { value: '99.95%', label: 'Availability', detail: 'Last 90 days' },
          { value: '3.4x', label: 'Throughput', detail: 'Post-optimization' },
          { value: '18 ms', label: 'P95 Latency', detail: '-42% vs baseline' },
        ],
        notes: '',
      };
    case 'code':
      return {
        id,
        kind: 'slide',
        layout: 'code',
        kicker: 'IMPLEMENTATION',
        title: 'Technical Walkthrough',
        codeLanguage: 'ts',
        code: `export async function executePipeline(input: Request) {\n  const plan = await buildPlan(input);\n  return dispatch(plan);\n}`,
        bullets: ['Clear single entry point', 'Deterministic retry boundary'],
        notes: '',
      };
    case 'quote':
      return {
        id,
        kind: 'slide',
        layout: 'quote',
        title: 'Key Principle',
        quote: 'Simplicity is prerequisite for reliability.',
        quoteAuthor: 'Edsger W. Dijkstra',
        notes: '',
      };
    case 'section':
      return {
        id,
        kind: 'slide',
        layout: 'section',
        kicker: `SECTION 0${Math.min(index, 9)}`,
        title: 'Next Chapter',
        subtitle: 'Transition cleanly into the next topic',
        notes: '',
      };
    case 'blank':
      return {
        id,
        kind: 'slide',
        layout: 'blank',
        title: 'Open Slide',
        body: 'Write freeform notes, narrative context, or key takeaways here.',
        notes: '',
      };
    case 'bullets':
    default:
      return {
        id,
        kind: 'slide',
        layout: 'bullets',
        kicker: 'AGENDA',
        title: 'Key Talking Points',
        subtitle: 'Focus on the three things that matter most',
        bullets: [
          'Core problem and why it matters now',
          'Proposed design and key trade-offs',
          'Rollout milestones and verification criteria',
        ],
        notes: '',
      };
  }
}

export function createDefaultDeck(opts?: {
  title?: string;
  mode?: PresentationMode;
  theme?: PresentationThemeId;
}): PresentationDeck {
  const title = (opts?.title ?? 'Untitled Presentation').trim() || 'Untitled Presentation';
  const mode: PresentationMode = opts?.mode === 'html' ? 'html' : 'slides';
  const theme: PresentationThemeId =
    opts?.theme && VALID_THEMES.has(opts.theme) ? opts.theme : 'obsidian';

  if (mode === 'html') {
    return {
      version: 1,
      title,
      mode: 'html',
      theme,
      aspectRatio: '16:9',
      customCss: '',
      slides: [createStarterHtmlSlide(title, 1)],
    };
  }

  const cover = createSlideFromLayout('title', 1);
  cover.title = title;
  const agenda = createSlideFromLayout('bullets', 2);
  return {
    version: 1,
    title,
    mode: 'slides',
    theme,
    aspectRatio: '16:9',
    customCss: '',
    slides: [cover, agenda],
  };
}

const FORBIDDEN_CSS_TOKENS_RE =
  /[;{}\\\r\n\0<>`"']|\/\*|\*\/|@import|\b(?:url|image-set|-webkit-image-set|expression|attr|env|cross-fade|element|paint|var)\s*\(/i;

const HEX_COLOR_RE = /^#(?:[0-9a-f]{3}|[0-9a-f]{4}|[0-9a-f]{6}|[0-9a-f]{8})$/i;
const FUNC_COLOR_RE =
  /^(?:rgba?|hsla?)\(\s*(?:[0-9]+(?:\.[0-9]+)?(?:%|deg|rad|grad|turn)?|\.[0-9]+(?:%|deg|rad|grad|turn)?)(?:\s*(?:,|\s|\/)\s*(?:[0-9]+(?:\.[0-9]+)?(?:%|deg|rad|grad|turn)?|\.[0-9]+(?:%|deg|rad|grad|turn)?)){2,3}\s*\)$/i;
const NAMED_COLOR_RE = /^[a-z]{3,20}$/i;
const GRADIENT_FN_RE = /^(?:repeating-)?(?:linear|radial|conic)-gradient\((.+)\)$/i;

/**
 * Validates a CSS color token for `slide.accent` (strict hex, rgb/rgba/hsl/hsla, or simple
 * named CSS color keyword — rejecting `url(...)`, `image-set(...)`, `;`, `{`, `}`, `\`, etc.).
 */
export function sanitizeSlideColor(raw: string | null | undefined): string | undefined {
  if (typeof raw !== 'string') return undefined;
  const trimmed = raw.trim();
  if (!trimmed || trimmed.length > 100) return undefined;
  if (FORBIDDEN_CSS_TOKENS_RE.test(trimmed)) return undefined;
  if (HEX_COLOR_RE.test(trimmed) || FUNC_COLOR_RE.test(trimmed) || NAMED_COLOR_RE.test(trimmed)) {
    return trimmed;
  }
  return undefined;
}

function splitTopLevelCssList(input: string): string[] | null {
  const parts: string[] = [];
  let depth = 0;
  let start = 0;
  for (let i = 0; i < input.length; i += 1) {
    const ch = input[i];
    if (ch === '(') {
      depth += 1;
      if (depth > 4) return null;
    } else if (ch === ')') {
      depth -= 1;
      if (depth < 0) return null;
    } else if (ch === ',' && depth === 0) {
      parts.push(input.slice(start, i).trim());
      start = i + 1;
    }
  }
  if (depth !== 0) return null;
  parts.push(input.slice(start).trim());
  return parts;
}

function isSafeGradientLayer(layer: string): boolean {
  const match = GRADIENT_FN_RE.exec(layer);
  if (!match) return false;
  const inner = match[1].trim();
  if (!inner) return false;

  // Verify every nested function call inside the gradient is strictly a valid rgb/rgba/hsl/hsla color.
  let scrubbed = '';
  let i = 0;
  while (i < inner.length) {
    const ch = inner[i];
    if (/[a-zA-Z_-]/.test(ch)) {
      let j = i;
      while (j < inner.length && /[a-zA-Z0-9_-]/.test(inner[j])) j += 1;
      if (inner[j] === '(') {
        const closeIdx = inner.indexOf(')', j + 1);
        if (closeIdx === -1) return false;
        const callExpr = inner.slice(i, closeIdx + 1);
        if (!FUNC_COLOR_RE.test(callExpr)) return false;
        scrubbed += ' ';
        i = closeIdx + 1;
        continue;
      }
      scrubbed += inner.slice(i, j);
      i = j;
      continue;
    }
    if (ch === '(' || ch === ')') return false;
    scrubbed += ch;
    i += 1;
  }

  return /^[a-z0-9#.% ,/+-]+$/i.test(scrubbed);
}

/**
 * Validates `slide.background` to either a safe CSS color or a comma-separated stack of safe
 * `linear-gradient` / `radial-gradient` / `conic-gradient` layers and colors — rejecting all
 * `url(...)`, `image-set(...)`, `-webkit-image-set(...)`, `@import`, `expression(...)`, `;`,
 * `{`, `}`, `\`, and control characters.
 */
export function sanitizeSlideBackground(raw: string | null | undefined): string | undefined {
  if (typeof raw !== 'string') return undefined;
  const trimmed = raw.trim();
  if (!trimmed || trimmed.length > 512) return undefined;
  if (FORBIDDEN_CSS_TOKENS_RE.test(trimmed)) return undefined;
  if (sanitizeSlideColor(trimmed)) return trimmed;

  const layers = splitTopLevelCssList(trimmed);
  if (!layers || layers.length === 0 || layers.length > 6) return undefined;
  for (const layer of layers) {
    if (!layer) return undefined;
    if (!sanitizeSlideColor(layer) && !isSafeGradientLayer(layer)) {
      return undefined;
    }
  }
  return trimmed;
}

export function normalizeSlide(raw: unknown, idx: number, fallbackMode: PresentationMode): PresentationSlide {
  if (!raw || typeof raw !== 'object') {
    return createSlideFromLayout(fallbackMode === 'html' ? 'html' : 'bullets', idx + 1);
  }
  const o = raw as Record<string, unknown>;
  const id = typeof o.id === 'string' && o.id.trim() ? o.id.trim() : makeSlideId(`s${idx + 1}`);
  const html = typeof o.html === 'string' ? o.html : undefined;
  const rawKind = typeof o.kind === 'string' ? o.kind.toLowerCase() : '';
  const rawLayout = typeof o.layout === 'string' ? o.layout.toLowerCase() : '';
  const isHtml =
    rawKind === 'html' ||
    rawLayout === 'html' ||
    Boolean(html && html.trim().length > 0 && rawKind !== 'slide');

  const kind: 'slide' | 'html' = isHtml ? 'html' : 'slide';
  const layout: SlideLayout = isHtml
    ? 'html'
    : VALID_LAYOUTS.has(rawLayout)
      ? (rawLayout as SlideLayout)
      : idx === 0
        ? 'title'
        : 'bullets';

  const strOpt = (k: string): string | undefined =>
    typeof o[k] === 'string' ? (o[k] as string) : undefined;
  const strArrOpt = (k: string): string[] | undefined =>
    Array.isArray(o[k])
      ? (o[k] as unknown[]).filter((x): x is string => typeof x === 'string')
      : undefined;

  let metrics: SlideMetric[] | undefined;
  if (Array.isArray(o.metrics)) {
    const parsed = (o.metrics as unknown[])
      .filter((m): m is Record<string, unknown> => Boolean(m && typeof m === 'object'))
      .map((m) => ({
        value: typeof m.value === 'string' ? m.value : String(m.value ?? ''),
        label: typeof m.label === 'string' ? m.label : '',
        detail: typeof m.detail === 'string' ? m.detail : undefined,
      }))
      .filter((m) => m.value || m.label);
    if (parsed.length > 0) metrics = parsed;
  }

  return {
    id,
    kind,
    layout,
    title: typeof o.title === 'string' ? o.title : `Slide ${idx + 1}`,
    subtitle: strOpt('subtitle'),
    kicker: strOpt('kicker'),
    body: strOpt('body'),
    bullets: strArrOpt('bullets'),
    leftTitle: strOpt('leftTitle'),
    leftBullets: strArrOpt('leftBullets'),
    rightTitle: strOpt('rightTitle'),
    rightBullets: strArrOpt('rightBullets'),
    metrics,
    code: strOpt('code'),
    codeLanguage: strOpt('codeLanguage'),
    quote: strOpt('quote'),
    quoteAuthor: strOpt('quoteAuthor'),
    html,
    css: strOpt('css'),
    js: strOpt('js'),
    notes: strOpt('notes'),
    accent: sanitizeSlideColor(strOpt('accent')),
    background: sanitizeSlideBackground(strOpt('background')),
  };
}

export function parsePresentationDeck(raw: string, fallbackTitle = 'Presentation'): PresentationDeck {
  if (!raw || !raw.trim()) {
    return createDefaultDeck({ title: fallbackTitle, mode: 'slides' });
  }
  try {
    const parsed = JSON.parse(raw) as Partial<PresentationDeck>;
    if (!parsed || typeof parsed !== 'object') {
      return createDefaultDeck({ title: fallbackTitle, mode: 'slides' });
    }
    const mode: PresentationMode = parsed.mode === 'html' ? 'html' : 'slides';
    const theme: PresentationThemeId =
      typeof parsed.theme === 'string' && VALID_THEMES.has(parsed.theme)
        ? (parsed.theme as PresentationThemeId)
        : 'obsidian';
    const title =
      typeof parsed.title === 'string' && parsed.title.trim()
        ? parsed.title.trim()
        : fallbackTitle;
    const rawSlides = Array.isArray(parsed.slides) ? parsed.slides : [];
    const slides =
      rawSlides.length > 0
        ? rawSlides.map((s, idx) => normalizeSlide(s, idx, mode))
        : createDefaultDeck({ title, mode, theme }).slides;

    return {
      version: 1,
      title,
      mode,
      theme,
      aspectRatio: '16:9',
      customCss: typeof parsed.customCss === 'string' ? parsed.customCss : '',
      slides,
    };
  } catch {
    return createDefaultDeck({ title: fallbackTitle, mode: 'slides' });
  }
}

export function serializePresentationDeck(deck: PresentationDeck): string {
  return JSON.stringify(
    {
      version: 1,
      title: deck.title,
      mode: deck.mode,
      theme: deck.theme,
      aspectRatio: '16:9',
      ...(deck.customCss && deck.customCss.trim() ? { customCss: deck.customCss } : {}),
      slides: deck.slides,
    },
    null,
    2
  );
}

export function escapeHtml(raw: string): string {
  return raw
    .replace(/&/g, '&amp;')
    .replace(/</g, '&lt;')
    .replace(/>/g, '&gt;')
    .replace(/"/g, '&quot;')
    .replace(/'/g, '&#39;');
}

/**
 * Build a self-contained, sandbox-safe HTML document for rendering a custom HTML slide
 * inside `<iframe sandbox="allow-scripts" :srcdoc="..." />` at exact 1280x720 scaling.
 */
export function buildHtmlSlideSrcdoc(slide: PresentationSlide, deck: PresentationDeck): string {
  const theme = getThemeTokens(deck.theme);
  const accent = sanitizeSlideColor(slide.accent) ?? theme.accent;
  const bg = sanitizeSlideBackground(slide.background) ?? theme.bgGradient;
  const safeCustomCss = (deck.customCss ?? '').replace(/<\/(style)\b/gi, '<\\/$1');
  const safeSlideCss = (slide.css ?? '').replace(/<\/(style)\b/gi, '<\\/$1');
  const safeJs = (slide.js ?? '').replace(/<\/(script)\b/gi, '<\\/$1');
  const htmlBody = slide.html ?? '';

  return `<!DOCTYPE html>
<html lang="en">
<head>
<meta charset="utf-8" />
<meta name="viewport" content="width=device-width, initial-scale=1" />
<meta http-equiv="Content-Security-Policy" content="default-src 'none'; style-src 'unsafe-inline'; script-src 'unsafe-inline'; img-src data:; font-src data:; frame-src 'none'; connect-src 'none'; form-action 'none'; base-uri 'none';" />
<style>
  :root {
    --deck-bg: ${theme.bg};
    --deck-bg-gradient: ${bg};
    --deck-surface: ${theme.surface};
    --deck-border: ${theme.border};
    --deck-text: ${theme.text};
    --deck-muted: ${theme.muted};
    --deck-accent: ${accent};
    --deck-accent-soft: ${theme.accentSoft};
    --deck-code-bg: ${theme.codeBg};
    --deck-font: Inter, -apple-system, BlinkMacSystemFont, "Segoe UI", Roboto, sans-serif;
    --deck-mono: "JetBrains Mono", ui-monospace, SFMono-Regular, Menlo, monospace;
  }
  *, *::before, *::after { box-sizing: border-box; }
  html, body {
    margin: 0;
    padding: 0;
    width: 100%;
    height: 100%;
    overflow: hidden;
    background: var(--deck-bg);
    color: var(--deck-text);
    font-family: var(--deck-font);
    -webkit-font-smoothing: antialiased;
  }
  #ae-slide-viewport {
    position: fixed;
    inset: 0;
    display: flex;
    align-items: center;
    justify-content: center;
    overflow: hidden;
    background: var(--deck-bg);
  }
  #ae-slide-frame {
    width: 1280px;
    height: 720px;
    transform-origin: center center;
    background: var(--deck-bg-gradient);
    color: var(--deck-text);
    position: relative;
    overflow: hidden;
  }
  ${safeCustomCss}
  ${safeSlideCss}
</style>
</head>
<body>
  <div id="ae-slide-viewport">
    <div id="ae-slide-frame">${htmlBody}</div>
  </div>
  <script>
    (function () {
      var frame = document.getElementById('ae-slide-frame');
      function fit() {
        if (!frame) return;
        var sx = window.innerWidth / 1280;
        var sy = window.innerHeight / 720;
        var scale = Math.min(sx, sy);
        frame.style.transform = 'scale(' + scale + ')';
      }
      fit();
      window.addEventListener('resize', fit);
    })();
  </script>${
    safeJs.trim()
      ? `\n  <script>\n    try {\n${safeJs}\n    } catch (e) { console.error('[MetroDeck HTML Slide]', e); }\n  </script>`
      : ''
  }
</body>
</html>`;
}

/** Extract concise plain-text lines from an HTML slide for thumbnails and `.pptx`/PDF text fallback. */
export function stripHtmlToPlainText(html: string | null | undefined): string[] {
  if (!html || !html.trim()) return [];
  const cleaned = html
    .replace(/<style[\s\S]*?<\/style>/gi, ' ')
    .replace(/<script[\s\S]*?<\/script>/gi, ' ')
    .replace(/<(h[1-6]|p|li|div|section|br|tr)[^>]*>/gi, '\n')
    .replace(/<[^>]+>/g, ' ')
    .replace(/&nbsp;/gi, ' ')
    .replace(/&amp;/gi, '&')
    .replace(/&lt;/gi, '<')
    .replace(/&gt;/gi, '>')
    .replace(/&quot;/gi, '"')
    .replace(/&#39;/gi, "'");
  return cleaned
    .split('\n')
    .map((line) => line.replace(/\s+/g, ' ').trim())
    .filter(Boolean);
}

/** Build a clean Markdown excerpt of the active slide (or whole deck) for sending to an agent. */
export function summarizeDeckForAgent(deck: PresentationDeck, activeSlideIndex: number): string {
  const slide = deck.slides[activeSlideIndex];
  const lines: string[] = [
    `Presentation: "${deck.title}" (${deck.mode === 'html' ? 'HTML-driven' : 'Slides'} · ${deck.theme} · ${deck.slides.length} slides)`,
  ];
  if (slide) {
    lines.push(
      `Active Slide ${activeSlideIndex + 1}/${deck.slides.length} [${slide.id}] (${slide.kind === 'html' ? 'HTML' : slide.layout}): ${slide.title}`
    );
    if (slide.subtitle) lines.push(`Subtitle: ${slide.subtitle}`);
    if (slide.bullets?.length) {
      for (const b of slide.bullets) lines.push(`- ${b}`);
    }
    if (slide.notes?.trim()) {
      lines.push(`Speaker notes: ${slide.notes.trim()}`);
    }
  }
  return lines.join('\n');
}
