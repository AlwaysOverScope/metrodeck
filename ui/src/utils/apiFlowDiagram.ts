/**
 * Pure TypeScript API Sequence / Call-Flow Diagram model, layout engine, and standalone vector SVG renderer.
 *
 * Vertical service lifelines + top-to-bottom horizontal call-stack arrows with method badges,
 * activation bars, latency pills, phase/group dividers, and self-call loops.
 *
 * Zero DOM/Vue dependencies so it is shared identically across:
 * - Live interactive canvas node (`AeCanvasApiFlowBody.vue`)
 * - Standalone PNG/SVG diagram export (`canvasPdfExport.ts`)
 * - Vector PDF-1.4 diagram export (`canvasPdfExport.ts`)
 * - Deterministic Node unit tests (`ui/tests/apiFlowDiagram.test.ts`)
 */

export type ApiFlowServiceKind =
  | 'client'
  | 'gateway'
  | 'service'
  | 'database'
  | 'queue'
  | 'external';

export type ApiFlowColor = 'sky' | 'violet' | 'emerald' | 'amber' | 'rose' | 'slate';

export type ApiFlowCallKind = 'request' | 'response' | 'async' | 'error';

export interface ApiFlowService {
  id: string;
  name: string;
  subtitle?: string;
  kind?: ApiFlowServiceKind;
  color?: ApiFlowColor;
}

export interface ApiFlowStep {
  id: string;
  from: string;
  to: string;
  label: string;
  method?: string;
  kind?: ApiFlowCallKind;
  latency?: string;
  note?: string;
  group?: string;
}

export interface ApiFlowDiagram {
  version: 1;
  title?: string;
  services: ApiFlowService[];
  steps: ApiFlowStep[];
}

export const API_FLOW_SERVICE_KINDS: ApiFlowServiceKind[] = [
  'client',
  'gateway',
  'service',
  'database',
  'queue',
  'external',
];

export const API_FLOW_COLORS: ApiFlowColor[] = [
  'sky',
  'violet',
  'emerald',
  'amber',
  'rose',
  'slate',
];

export const API_FLOW_CALL_KINDS: ApiFlowCallKind[] = [
  'request',
  'response',
  'async',
  'error',
];

export const DEFAULT_API_FLOW_DIAGRAM: ApiFlowDiagram = {
  version: 1,
  title: 'Checkout API Flow',
  services: [
    { id: 'client', name: 'Web Client', subtitle: 'SPA', kind: 'client', color: 'sky' },
    { id: 'gateway', name: 'API Gateway', subtitle: ':443', kind: 'gateway', color: 'violet' },
    { id: 'orders', name: 'Order Service', subtitle: 'gRPC', kind: 'service', color: 'emerald' },
    { id: 'db', name: 'Postgres', subtitle: 'Primary', kind: 'database', color: 'amber' },
  ],
  steps: [
    {
      id: 's1',
      from: 'client',
      to: 'gateway',
      method: 'POST',
      label: '/v1/orders',
      kind: 'request',
      latency: '12 ms',
      group: 'Request & Validation',
    },
    {
      id: 's2',
      from: 'gateway',
      to: 'orders',
      method: 'gRPC',
      label: 'CreateOrder(cart)',
      kind: 'request',
      latency: '4 ms',
    },
    {
      id: 's3',
      from: 'orders',
      to: 'db',
      method: 'SQL',
      label: 'INSERT INTO orders',
      kind: 'request',
      latency: '9 ms',
      group: 'Persistence',
    },
    {
      id: 's4',
      from: 'db',
      to: 'orders',
      method: 'OK',
      label: 'order_id = ord_94a',
      kind: 'response',
      latency: '2 ms',
    },
    {
      id: 's5',
      from: 'orders',
      to: 'gateway',
      method: '201',
      label: 'OrderCreated',
      kind: 'response',
      latency: '3 ms',
    },
    {
      id: 's6',
      from: 'gateway',
      to: 'client',
      method: '201 Created',
      label: '{ id, status: "paid" }',
      kind: 'response',
      latency: '11 ms',
    },
  ],
};

export const DEFAULT_API_FLOW_JSON = JSON.stringify(DEFAULT_API_FLOW_DIAGRAM, null, 2);

const VALID_SERVICE_KINDS = new Set<string>(API_FLOW_SERVICE_KINDS);
const VALID_COLORS = new Set<string>(API_FLOW_COLORS);
const VALID_CALL_KINDS = new Set<string>(API_FLOW_CALL_KINDS);

function cleanStr(raw: unknown, fallback = ''): string {
  return typeof raw === 'string' ? raw.trim() : fallback;
}

function slugifyId(raw: string, fallback: string): string {
  const s = raw
    .toLowerCase()
    .replace(/[^a-z0-9]+/g, '_')
    .replace(/^_+|_+$/g, '')
    .slice(0, 32);
  return s || fallback;
}

/**
 * Parse and normalize raw JSON (or a partial object) into a valid `ApiFlowDiagram`.
 * Always returns at least 1 service and safe step references so rendering never crashes.
 */
export function parseApiFlowDiagram(raw: string | Partial<ApiFlowDiagram> | null | undefined): ApiFlowDiagram {
  let obj: Partial<ApiFlowDiagram> | null = null;
  if (typeof raw === 'string') {
    const trimmed = raw.trim();
    if (!trimmed) return cloneDiagram(DEFAULT_API_FLOW_DIAGRAM);
    try {
      const parsed = JSON.parse(trimmed);
      if (parsed && typeof parsed === 'object') {
        obj = parsed as Partial<ApiFlowDiagram>;
      }
    } catch {
      return cloneDiagram(DEFAULT_API_FLOW_DIAGRAM);
    }
  } else if (raw && typeof raw === 'object') {
    obj = raw;
  }

  if (!obj) return cloneDiagram(DEFAULT_API_FLOW_DIAGRAM);

  const rawServices = Array.isArray(obj.services) ? obj.services : [];
  const usedIds = new Set<string>();
  const services: ApiFlowService[] = [];

  rawServices.forEach((s, idx) => {
    if (!s || typeof s !== 'object') return;
    const name = cleanStr(s.name) || `Service ${idx + 1}`;
    let id = cleanStr(s.id) || slugifyId(name, `svc_${idx + 1}`);
    if (usedIds.has(id)) {
      id = `${id}_${idx + 1}`;
    }
    usedIds.add(id);
    const kind = VALID_SERVICE_KINDS.has(String(s.kind))
      ? (s.kind as ApiFlowServiceKind)
      : 'service';
    const color = VALID_COLORS.has(String(s.color))
      ? (s.color as ApiFlowColor)
      : API_FLOW_COLORS[idx % API_FLOW_COLORS.length];
    const subtitle = cleanStr(s.subtitle) || undefined;
    services.push({ id, name, subtitle, kind, color });
  });

  if (services.length === 0) {
    return cloneDiagram(DEFAULT_API_FLOW_DIAGRAM);
  }

  const serviceIds = new Set(services.map((s) => s.id));
  const firstId = services[0].id;
  const secondId = services[Math.min(1, services.length - 1)].id;
  const rawSteps = Array.isArray(obj.steps) ? obj.steps : [];
  const steps: ApiFlowStep[] = [];

  rawSteps.forEach((st, idx) => {
    if (!st || typeof st !== 'object') return;
    const fromRaw = cleanStr(st.from);
    const toRaw = cleanStr(st.to);
    const from = serviceIds.has(fromRaw) ? fromRaw : firstId;
    const to = serviceIds.has(toRaw) ? toRaw : secondId;
    const kind = VALID_CALL_KINDS.has(String(st.kind))
      ? (st.kind as ApiFlowCallKind)
      : 'request';
    const method = cleanStr(st.method) || undefined;
    const label = cleanStr(st.label) || (method ? `${method} action` : `Step ${idx + 1}`);
    const latency = cleanStr(st.latency) || undefined;
    const note = cleanStr(st.note) || undefined;
    const group = cleanStr(st.group) || undefined;
    const id = cleanStr(st.id) || `s${idx + 1}`;
    steps.push({ id, from, to, label, method, kind, latency, note, group });
  });

  const title = cleanStr(obj.title) || 'API Flow';
  return {
    version: 1,
    title,
    services,
    steps,
  };
}

export function cloneDiagram(d: ApiFlowDiagram): ApiFlowDiagram {
  return {
    version: 1,
    title: d.title,
    services: d.services.map((s) => ({ ...s })),
    steps: d.steps.map((st) => ({ ...st })),
  };
}

export function serializeApiFlowDiagram(d: ApiFlowDiagram): string {
  return JSON.stringify(
    {
      version: 1,
      title: d.title?.trim() || 'API Flow',
      services: d.services.map((s) => {
        const out: ApiFlowService = {
          id: s.id,
          name: s.name,
          kind: s.kind ?? 'service',
          color: s.color ?? 'sky',
        };
        if (s.subtitle?.trim()) out.subtitle = s.subtitle.trim();
        return out;
      }),
      steps: d.steps.map((st) => {
        const out: ApiFlowStep = {
          id: st.id,
          from: st.from,
          to: st.to,
          label: st.label,
          kind: st.kind ?? 'request',
        };
        if (st.method?.trim()) out.method = st.method.trim();
        if (st.latency?.trim()) out.latency = st.latency.trim();
        if (st.note?.trim()) out.note = st.note.trim();
        if (st.group?.trim()) out.group = st.group.trim();
        return out;
      }),
    },
    null,
    2
  );
}

/**
 * Pure immutable mutations for the interactive API Flow builder.
 */
export function addApiFlowService(
  diagram: ApiFlowDiagram,
  partial?: Partial<ApiFlowService>
): ApiFlowDiagram {
  const next = cloneDiagram(diagram);
  const idx = next.services.length;
  const baseName = partial?.name?.trim() || `Service ${idx + 1}`;
  let id = partial?.id?.trim() || slugifyId(baseName, `svc_${idx + 1}`);
  const existing = new Set(next.services.map((s) => s.id));
  let suffix = 2;
  while (existing.has(id)) {
    id = `${slugifyId(baseName, 'svc')}_${suffix++}`;
  }
  next.services.push({
    id,
    name: baseName,
    subtitle: partial?.subtitle?.trim() || undefined,
    kind: partial?.kind ?? 'service',
    color: partial?.color ?? API_FLOW_COLORS[idx % API_FLOW_COLORS.length],
  });
  return next;
}

export function removeApiFlowService(diagram: ApiFlowDiagram, serviceId: string): ApiFlowDiagram {
  if (diagram.services.length <= 1) return diagram;
  const next = cloneDiagram(diagram);
  next.services = next.services.filter((s) => s.id !== serviceId);
  const remaining = new Set(next.services.map((s) => s.id));
  next.steps = next.steps.filter((st) => remaining.has(st.from) && remaining.has(st.to));
  return next;
}

export function moveApiFlowService(
  diagram: ApiFlowDiagram,
  fromIdx: number,
  toIdx: number
): ApiFlowDiagram {
  if (
    fromIdx < 0 ||
    fromIdx >= diagram.services.length ||
    toIdx < 0 ||
    toIdx >= diagram.services.length ||
    fromIdx === toIdx
  ) {
    return diagram;
  }
  const next = cloneDiagram(diagram);
  const [item] = next.services.splice(fromIdx, 1);
  next.services.splice(toIdx, 0, item);
  return next;
}

export function addApiFlowStep(
  diagram: ApiFlowDiagram,
  partial?: Partial<ApiFlowStep>
): ApiFlowDiagram {
  const next = cloneDiagram(diagram);
  if (next.services.length === 0) return next;
  const prev = next.steps[next.steps.length - 1];
  const prevToIdx = prev ? next.services.findIndex((s) => s.id === prev.to) : 0;
  const defaultFrom =
    partial?.from ??
    (prev ? prev.to : next.services[0].id);
  const nextServiceIdx =
    prevToIdx >= 0 && prevToIdx + 1 < next.services.length
      ? prevToIdx + 1
      : Math.max(0, prevToIdx - 1);
  const defaultTo =
    partial?.to ??
    (next.services[nextServiceIdx]?.id ?? next.services[0].id);

  const usedStepIds = new Set(next.steps.map((s) => s.id));
  let stepNum = next.steps.length + 1;
  while (usedStepIds.has(`s${stepNum}`)) stepNum += 1;

  next.steps.push({
    id: partial?.id?.trim() || `s${stepNum}`,
    from: defaultFrom,
    to: defaultTo,
    method: partial?.method ?? (partial?.kind === 'response' ? '200 OK' : 'POST'),
    label: partial?.label ?? (partial?.kind === 'response' ? 'Response' : '/api/action'),
    kind: partial?.kind ?? 'request',
    latency: partial?.latency,
    note: partial?.note,
    group: partial?.group,
  });
  return next;
}

/**
 * Convenience helper: append a matching dashed return/response arrow reversing the last step.
 */
export function addApiFlowReturnStep(diagram: ApiFlowDiagram): ApiFlowDiagram {
  const prev = diagram.steps[diagram.steps.length - 1];
  if (!prev) {
    return addApiFlowStep(diagram, { kind: 'response', method: '200 OK', label: 'Response' });
  }
  return addApiFlowStep(diagram, {
    from: prev.to,
    to: prev.from,
    kind: 'response',
    method: '200 OK',
    label: 'OK',
  });
}

export function duplicateApiFlowStep(diagram: ApiFlowDiagram, idx: number): ApiFlowDiagram {
  if (idx < 0 || idx >= diagram.steps.length) return diagram;
  const next = cloneDiagram(diagram);
  const used = new Set(next.steps.map((s) => s.id));
  let n = next.steps.length + 1;
  while (used.has(`s${n}`)) n += 1;
  const copy = { ...next.steps[idx], id: `s${n}` };
  next.steps.splice(idx + 1, 0, copy);
  return next;
}

export function removeApiFlowStep(diagram: ApiFlowDiagram, idx: number): ApiFlowDiagram {
  if (idx < 0 || idx >= diagram.steps.length) return diagram;
  const next = cloneDiagram(diagram);
  next.steps.splice(idx, 1);
  return next;
}

export function moveApiFlowStep(
  diagram: ApiFlowDiagram,
  fromIdx: number,
  toIdx: number
): ApiFlowDiagram {
  if (
    fromIdx < 0 ||
    fromIdx >= diagram.steps.length ||
    toIdx < 0 ||
    toIdx >= diagram.steps.length ||
    fromIdx === toIdx
  ) {
    return diagram;
  }
  const next = cloneDiagram(diagram);
  const [item] = next.steps.splice(fromIdx, 1);
  next.steps.splice(toIdx, 0, item);
  return next;
}

/**
 * Detect whether raw dropped/pasted text is a valid `ApiFlowDiagram` JSON document.
 */
export function isApiFlowJsonText(raw: string | null | undefined): boolean {
  if (!raw) return false;
  const trimmed = raw.trim();
  if (!trimmed.startsWith('{')) return false;
  try {
    const parsed = JSON.parse(trimmed) as Record<string, unknown>;
    return (
      Boolean(parsed) &&
      typeof parsed === 'object' &&
      Array.isArray(parsed.services) &&
      parsed.services.length > 0 &&
      Array.isArray(parsed.steps)
    );
  } catch {
    return false;
  }
}

export function computeRecommendedApiFlowSize(diagram: ApiFlowDiagram): { w: number; h: number } {
  const layout = computeApiFlowLayout(diagram);
  const w = Math.max(540, Math.min(1180, Math.round(layout.width + 24)));
  const h = Math.max(300, Math.min(820, Math.round(layout.height + 54)));
  return { w, h };
}

// ============================================================================
// Pure Layout Engine (shared between SVG renderer and Vector PDF-1.4 renderer)
// ============================================================================

export interface LayoutServiceLane {
  service: ApiFlowService;
  index: number;
  cx: number;
  cardX: number;
  cardY: number;
  cardW: number;
  cardH: number;
  lifelineTopY: number;
  lifelineBottomY: number;
}

export interface LayoutGroupBanner {
  label: string;
  y: number;
  x1: number;
  x2: number;
}

export interface LayoutStepRow {
  step: ApiFlowStep;
  stepNumber: number;
  fromIndex: number;
  toIndex: number;
  fromX: number;
  toX: number;
  y: number;
  isSelf: boolean;
  selfLoopW: number;
  selfLoopH: number;
}

export interface LayoutActivationBar {
  serviceId: string;
  serviceIndex: number;
  color: ApiFlowColor;
  x: number;
  y: number;
  w: number;
  h: number;
}

export interface ApiFlowLayout {
  width: number;
  height: number;
  padX: number;
  gutterW: number;
  lanes: LayoutServiceLane[];
  groups: LayoutGroupBanner[];
  steps: LayoutStepRow[];
  activations: LayoutActivationBar[];
}

export function computeApiFlowLayout(diagram: ApiFlowDiagram): ApiFlowLayout {
  const services = diagram.services.length > 0 ? diagram.services : DEFAULT_API_FLOW_DIAGRAM.services;
  const steps = diagram.steps;

  const padX = 24;
  const padTop = 18;
  const padBottom = 26;
  const gutterW = 30;
  const cardW = 148;
  const cardH = 54;
  const laneGap = 44;
  const laneStride = cardW + laneGap;

  const firstLaneCx = padX + gutterW + cardW / 2;
  const laneById = new Map<string, number>();

  const lanes: LayoutServiceLane[] = services.map((service, index) => {
    laneById.set(service.id, index);
    const cx = firstLaneCx + index * laneStride;
    return {
      service,
      index,
      cx,
      cardX: cx - cardW / 2,
      cardY: padTop,
      cardW,
      cardH,
      lifelineTopY: padTop + cardH,
      lifelineBottomY: padTop + cardH + 60,
    };
  });

  const leftEdge = padX + gutterW;
  const rightEdge =
    lanes.length > 0 ? lanes[lanes.length - 1].cardX + cardW : leftEdge + cardW;

  const groups: LayoutGroupBanner[] = [];
  const stepRows: LayoutStepRow[] = [];

  let cursorY = padTop + cardH + 34;
  let lastGroup: string | undefined;

  steps.forEach((step, idx) => {
    const grp = step.group?.trim();
    if (grp && grp !== lastGroup) {
      groups.push({
        label: grp,
        y: cursorY - 6,
        x1: leftEdge,
        x2: rightEdge,
      });
      cursorY += 30;
      lastGroup = grp;
    }

    const fromIndex = laneById.get(step.from) ?? 0;
    const toIndex = laneById.get(step.to) ?? fromIndex;
    const isSelf = fromIndex === toIndex;
    const fromX = lanes[fromIndex].cx;
    const toX = lanes[toIndex].cx;
    const selfLoopW = 54;
    const selfLoopH = 26;
    const hasNote = Boolean(step.note?.trim());

    stepRows.push({
      step,
      stepNumber: idx + 1,
      fromIndex,
      toIndex,
      fromX,
      toX,
      y: cursorY + 12,
      isSelf,
      selfLoopW,
      selfLoopH,
    });

    cursorY += (isSelf ? 64 : 52) + (hasNote ? 15 : 0);
  });

  if (steps.length === 0) {
    cursorY += 72;
  }

  const lifelineBottomY = cursorY + 6;
  lanes.forEach((lane) => {
    lane.lifelineBottomY = lifelineBottomY;
  });

  // Compute call-stack execution activation bars on each service's vertical lifeline
  const activations: LayoutActivationBar[] = [];
  const openStarts = new Map<number, number>();
  const barW = 10;

  stepRows.forEach((row) => {
    const kind = row.step.kind ?? 'request';
    if (row.isSelf) {
      activations.push({
        serviceId: lanes[row.fromIndex].service.id,
        serviceIndex: row.fromIndex,
        color: lanes[row.fromIndex].service.color ?? 'sky',
        x: lanes[row.fromIndex].cx - barW / 2,
        y: row.y - 6,
        w: barW,
        h: row.selfLoopH + 14,
      });
      return;
    }
    if (kind === 'request' || kind === 'async') {
      if (!openStarts.has(row.toIndex)) {
        openStarts.set(row.toIndex, row.y - 6);
      }
      if (!openStarts.has(row.fromIndex)) {
        openStarts.set(row.fromIndex, row.y - 6);
      }
    } else if (kind === 'response' || kind === 'error') {
      const startY = openStarts.get(row.fromIndex);
      if (startY !== undefined) {
        activations.push({
          serviceId: lanes[row.fromIndex].service.id,
          serviceIndex: row.fromIndex,
          color: lanes[row.fromIndex].service.color ?? 'sky',
          x: lanes[row.fromIndex].cx - barW / 2,
          y: startY,
          w: barW,
          h: Math.max(20, row.y + 8 - startY),
        });
        openStarts.delete(row.fromIndex);
      }
    }
  });

  // Close any remaining open activation spans cleanly at the last step touching that lane
  openStarts.forEach((startY, laneIdx) => {
    let endY = startY + 26;
    for (const row of stepRows) {
      if (row.fromIndex === laneIdx || row.toIndex === laneIdx) {
        endY = Math.max(endY, row.y + (row.isSelf ? row.selfLoopH : 10));
      }
    }
    activations.push({
      serviceId: lanes[laneIdx].service.id,
      serviceIndex: laneIdx,
      color: lanes[laneIdx].service.color ?? 'sky',
      x: lanes[laneIdx].cx - barW / 2,
      y: startY,
      w: barW,
      h: Math.max(22, endY - startY),
    });
  });

  // Extra right margin if the rightmost lane has a self-call loop
  const hasRightmostSelf = stepRows.some((r) => r.isSelf && r.fromIndex === lanes.length - 1);
  const totalWidth = rightEdge + padX + (hasRightmostSelf ? 64 : 0);
  const totalHeight = lifelineBottomY + padBottom;

  return {
    width: totalWidth,
    height: totalHeight,
    padX,
    gutterW,
    lanes,
    groups,
    steps: stepRows,
    activations,
  };
}

// ============================================================================
// Theme Palettes & Method Badge Styling (Dark Obsidian Glass & Porcelain Crisp)
// ============================================================================

export interface ApiFlowPalette {
  bg: string;
  surface: string;
  surfaceBorder: string;
  textPrimary: string;
  textMuted: string;
  lifeline: string;
  stepNumBg: string;
  stepNumText: string;
  groupLine: string;
  groupBg: string;
  groupText: string;
  latencyBg: string;
  latencyText: string;
  arrowRequest: string;
  arrowResponse: string;
  arrowAsync: string;
  arrowError: string;
  accents: Record<ApiFlowColor, { main: string; soft: string; border: string; text: string }>;
}

export function getApiFlowPalette(theme: 'dark' | 'light'): ApiFlowPalette {
  if (theme === 'light') {
    return {
      bg: '#FFFFFF',
      surface: '#F8FAFC',
      surfaceBorder: '#CBD5E1',
      textPrimary: '#0F172A',
      textMuted: '#475569',
      lifeline: '#94A3B8',
      stepNumBg: '#E2E8F0',
      stepNumText: '#334155',
      groupLine: '#CBD5E1',
      groupBg: '#F1F5F9',
      groupText: '#334155',
      latencyBg: '#F1F5F9',
      latencyText: '#475569',
      arrowRequest: '#0F172A',
      arrowResponse: '#475569',
      arrowAsync: '#7C3AED',
      arrowError: '#DC2626',
      accents: {
        sky: { main: '#0284C7', soft: '#E0F2FE', border: '#38BDF8', text: '#0369A1' },
        violet: { main: '#7C3AED', soft: '#EDE9FE', border: '#A78BFA', text: '#6D28D9' },
        emerald: { main: '#059669', soft: '#D1FAE5', border: '#34D399', text: '#047857' },
        amber: { main: '#D97706', soft: '#FEF3C7', border: '#FBBF24', text: '#B45309' },
        rose: { main: '#E11D48', soft: '#FFE4E6', border: '#FB7185', text: '#BE123C' },
        slate: { main: '#475569', soft: '#F1F5F9', border: '#94A3B8', text: '#334155' },
      },
    };
  }
  return {
    bg: '#0B1120',
    surface: '#111827',
    surfaceBorder: '#263246',
    textPrimary: '#F1F5F9',
    textMuted: '#94A3B8',
    lifeline: '#334155',
    stepNumBg: '#1E293B',
    stepNumText: '#94A3B8',
    groupLine: '#1E293B',
    groupBg: '#172033',
    groupText: '#94A3B8',
    latencyBg: '#172033',
    latencyText: '#94A3B8',
    arrowRequest: '#E2E8F0',
    arrowResponse: '#94A3B8',
    arrowAsync: '#A78BFA',
    arrowError: '#FB7185',
    accents: {
      sky: { main: '#38BDF8', soft: '#0C2A42', border: '#0284C7', text: '#7DD3FC' },
      violet: { main: '#A78BFA', soft: '#231942', border: '#7C3AED', text: '#C4B5FD' },
      emerald: { main: '#34D399', soft: '#0B2E26', border: '#059669', text: '#6EE7B7' },
      amber: { main: '#FBBF24', soft: '#33240B', border: '#D97706', text: '#FDE68A' },
      rose: { main: '#FB7185', soft: '#361321', border: '#E11D48', text: '#FDA4AF' },
      slate: { main: '#94A3B8', soft: '#1E293B', border: '#475569', text: '#CBD5E1' },
    },
  };
}

export function resolveMethodBadgeColor(
  method: string | undefined,
  kind: ApiFlowCallKind | undefined,
  palette: ApiFlowPalette
): { bg: string; border: string; text: string } {
  const m = (method || '').trim().toUpperCase();
  if (kind === 'error' || m.startsWith('4') || m.startsWith('5') || m === 'DELETE' || m === 'DEL' || m === 'ERR') {
    return { bg: palette.accents.rose.soft, border: palette.accents.rose.border, text: palette.accents.rose.text };
  }
  if (m === 'POST' || m.startsWith('2') || m === 'OK' || m === 'CREATED') {
    return { bg: palette.accents.emerald.soft, border: palette.accents.emerald.border, text: palette.accents.emerald.text };
  }
  if (m === 'PUT' || m === 'PATCH' || m === 'SQL' || m === 'DB' || m === 'QUERY') {
    return { bg: palette.accents.amber.soft, border: palette.accents.amber.border, text: palette.accents.amber.text };
  }
  if (kind === 'async' || m === 'GRPC' || m === 'EVENT' || m === 'ASYNC' || m === 'WS' || m === 'PUB' || m === 'QUEUE') {
    return { bg: palette.accents.violet.soft, border: palette.accents.violet.border, text: palette.accents.violet.text };
  }
  return { bg: palette.accents.sky.soft, border: palette.accents.sky.border, text: palette.accents.sky.text };
}

// ============================================================================
// Pure Standalone Vector SVG Renderer (Zero <foreignObject>, Zero XSS)
// ============================================================================

function escapeXml(raw: string): string {
  return (raw || '')
    .replace(/&/g, '&amp;')
    .replace(/</g, '&lt;')
    .replace(/>/g, '&gt;')
    .replace(/"/g, '&quot;')
    .replace(/'/g, '&apos;');
}

function fmt(n: number): string {
  return Number.isFinite(n) ? Number(n.toFixed(2)).toString() : '0';
}

function truncateText(text: string, maxChars: number): string {
  const clean = (text || '').trim();
  if (clean.length <= maxChars) return clean;
  return `${clean.slice(0, Math.max(1, maxChars - 1))}…`;
}

function renderServiceIconSvg(kind: ApiFlowServiceKind, x: number, y: number, color: string): string {
  const g = `<g transform="translate(${fmt(x)}, ${fmt(y)})" fill="none" stroke="${color}" stroke-width="1.35" stroke-linecap="round" stroke-linejoin="round">`;
  switch (kind) {
    case 'client':
      return `${g}<rect x="1.5" y="2.5" width="13" height="9" rx="1.6"/><path d="M5.5 14h5M8 11.5V14"/></g>`;
    case 'gateway':
      return `${g}<path d="M8 1.8l5.5 2.4v3.8c0 3.2-2.2 5.4-5.5 6.4-3.3-1-5.5-3.2-5.5-6.4V4.2L8 1.8z"/><path d="M6 8l1.4 1.4L10.3 6.5"/></g>`;
    case 'database':
      return `${g}<ellipse cx="8" cy="4.2" rx="5.2" ry="2"/><path d="M2.8 4.2v7.6c0 1.1 2.3 2 5.2 2s5.2-.9 5.2-2V4.2"/><path d="M2.8 8c0 1.1 2.3 2 5.2 2s5.2-.9 5.2-2"/></g>`;
    case 'queue':
      return `${g}<rect x="2" y="3.5" width="12" height="9" rx="2"/><path d="M5.5 3.5v9M10.5 3.5v9"/></g>`;
    case 'external':
      return `${g}<path d="M5 12.2h6.6a2.6 2.6 0 0 0 .3-5.2 3.8 3.8 0 0 0-7.2-1A2.7 2.7 0 0 0 5 12.2z"/></g>`;
    case 'service':
    default:
      return `${g}<rect x="2.2" y="2.5" width="11.6" height="4.4" rx="1.2"/><rect x="2.2" y="9.1" width="11.6" height="4.4" rx="1.2"/><circle cx="4.8" cy="4.7" r="0.6" fill="${color}" stroke="none"/><circle cx="4.8" cy="11.3" r="0.6" fill="${color}" stroke="none"/></g>`;
  }
}

export function buildApiFlowSvg(
  diagram: ApiFlowDiagram,
  options?: { theme?: 'dark' | 'light'; transparentBg?: boolean }
): { svg: string; width: number; height: number; layout: ApiFlowLayout } {
  const theme = options?.theme ?? 'dark';
  const palette = getApiFlowPalette(theme);
  const layout = computeApiFlowLayout(diagram);
  const fontSans = "Inter, -apple-system, BlinkMacSystemFont, 'Segoe UI', sans-serif";
  const fontMono = "'JetBrains Mono', ui-monospace, SFMono-Regular, Menlo, monospace";

  const els: string[] = [];

  if (!options?.transparentBg) {
    els.push(
      `<rect x="0" y="0" width="${fmt(layout.width)}" height="${fmt(layout.height)}" rx="10" fill="${palette.bg}" />`
    );
  }

  // 1. Vertical Service Lifelines & Footer Anchor Caps
  for (const lane of layout.lanes) {
    const accent = palette.accents[lane.service.color ?? 'sky'];
    els.push(
      `<line x1="${fmt(lane.cx)}" y1="${fmt(lane.lifelineTopY)}" x2="${fmt(lane.cx)}" y2="${fmt(lane.lifelineBottomY)}" stroke="${palette.lifeline}" stroke-width="1.5" stroke-dasharray="4 5" />`
    );
    els.push(
      `<rect x="${fmt(lane.cx - 22)}" y="${fmt(lane.lifelineBottomY)}" width="44" height="5" rx="2.5" fill="${accent.soft}" stroke="${accent.border}" stroke-width="1" />`
    );
  }

  // 2. Phase / Group Divider Bands
  for (const grp of layout.groups) {
    const pillText = grp.label.toUpperCase();
    const pillW = Math.min(260, Math.max(82, pillText.length * 6.5 + 22));
    const pillX = (grp.x1 + grp.x2) / 2 - pillW / 2;
    els.push(
      `<line x1="${fmt(grp.x1)}" y1="${fmt(grp.y)}" x2="${fmt(grp.x2)}" y2="${fmt(grp.y)}" stroke="${palette.groupLine}" stroke-width="1" />`
    );
    els.push(
      `<rect x="${fmt(pillX)}" y="${fmt(grp.y - 9)}" width="${fmt(pillW)}" height="18" rx="9" fill="${palette.groupBg}" stroke="${palette.groupLine}" stroke-width="1" />`
    );
    els.push(
      `<text x="${fmt((grp.x1 + grp.x2) / 2)}" y="${fmt(grp.y + 3.2)}" text-anchor="middle" font-family="${fontSans}" font-size="9.5" font-weight="700" letter-spacing="0.5" fill="${palette.groupText}">${escapeXml(truncateText(pillText, 36))}</text>`
    );
  }

  // 3. Call-Stack Activation Bars along vertical lifelines
  for (const act of layout.activations) {
    const accent = palette.accents[act.color];
    els.push(
      `<rect x="${fmt(act.x)}" y="${fmt(act.y)}" width="${fmt(act.w)}" height="${fmt(act.h)}" rx="4" fill="${accent.soft}" stroke="${accent.main}" stroke-width="1.25" />`
    );
  }

  // 4. Service Header Cards (top of each vertical lifeline)
  for (const lane of layout.lanes) {
    const accent = palette.accents[lane.service.color ?? 'sky'];
    const kind = lane.service.kind ?? 'service';
    els.push(
      `<rect x="${fmt(lane.cardX)}" y="${fmt(lane.cardY)}" width="${fmt(lane.cardW)}" height="${fmt(lane.cardH)}" rx="10" fill="${palette.surface}" stroke="${accent.border}" stroke-width="1.35" />`
    );
    // Top color accent strip inside card
    els.push(
      `<rect x="${fmt(lane.cardX + 10)}" y="${fmt(lane.cardY + 1)}" width="${fmt(lane.cardW - 20)}" height="3" rx="1.5" fill="${accent.main}" />`
    );
    // Icon badge
    els.push(
      `<rect x="${fmt(lane.cardX + 10)}" y="${fmt(lane.cardY + 14)}" width="26" height="26" rx="7" fill="${accent.soft}" />`
    );
    els.push(renderServiceIconSvg(kind, lane.cardX + 15, lane.cardY + 19, accent.main));

    const nameX = lane.cardX + 43;
    const hasSub = Boolean(lane.service.subtitle?.trim());
    const nameY = hasSub ? lane.cardY + 25 : lane.cardY + 31;
    els.push(
      `<text x="${fmt(nameX)}" y="${fmt(nameY)}" font-family="${fontSans}" font-size="12" font-weight="700" fill="${palette.textPrimary}">${escapeXml(truncateText(lane.service.name, 14))}</text>`
    );
    if (hasSub) {
      els.push(
        `<text x="${fmt(nameX)}" y="${fmt(lane.cardY + 39)}" font-family="${fontMono}" font-size="9.5" font-weight="500" fill="${palette.textMuted}">${escapeXml(truncateText(lane.service.subtitle!, 16))}</text>`
      );
    }
  }

  // 5. Horizontal Call-Stack Action Arrows (Top -> Bottom)
  for (const row of layout.steps) {
    const kind = row.step.kind ?? 'request';
    const stroke =
      kind === 'error'
        ? palette.arrowError
        : kind === 'async'
          ? palette.arrowAsync
          : kind === 'response'
            ? palette.arrowResponse
            : palette.arrowRequest;
    const dashed = kind === 'response' || kind === 'async';
    const dashAttr = dashed ? ' stroke-dasharray="5 3.5"' : '';

    // Left gutter step order badge
    const numCx = layout.padX + 10;
    els.push(
      `<circle cx="${fmt(numCx)}" cy="${fmt(row.y)}" r="9.5" fill="${palette.stepNumBg}" />`
    );
    els.push(
      `<text x="${fmt(numCx)}" y="${fmt(row.y + 3.4)}" text-anchor="middle" font-family="${fontMono}" font-size="9.5" font-weight="700" fill="${palette.stepNumText}">${row.stepNumber}</text>`
    );

    const method = row.step.method?.trim();
    const badgeCol = resolveMethodBadgeColor(method, kind, palette);
    const latency = row.step.latency?.trim();

    if (row.isSelf) {
      const startX = row.fromX + 5;
      const loopRight = startX + row.selfLoopW;
      const endY = row.y + row.selfLoopH;
      const r = 7;
      els.push(
        `<path d="M ${fmt(startX)} ${fmt(row.y)} H ${fmt(loopRight - r)} Q ${fmt(loopRight)} ${fmt(row.y)} ${fmt(loopRight)} ${fmt(row.y + r)} V ${fmt(endY - r)} Q ${fmt(loopRight)} ${fmt(endY)} ${fmt(loopRight - r)} ${fmt(endY)} H ${fmt(startX + 4)}" fill="none" stroke="${stroke}" stroke-width="1.65"${dashAttr} />`
      );
      // Left-pointing arrowhead into lifeline
      els.push(
        `<polygon points="${fmt(startX)},${fmt(endY)} ${fmt(startX + 8)},${fmt(endY - 4.5)} ${fmt(startX + 8)},${fmt(endY + 4.5)}" fill="${stroke}" />`
      );

      let labelX = startX + 8;
      const labelY = row.y - 7;
      if (method) {
        const mw = Math.max(28, method.length * 6.2 + 10);
        els.push(
          `<rect x="${fmt(labelX)}" y="${fmt(labelY - 11.5)}" width="${fmt(mw)}" height="15" rx="4" fill="${badgeCol.bg}" stroke="${badgeCol.border}" stroke-width="0.9" />`
        );
        els.push(
          `<text x="${fmt(labelX + mw / 2)}" y="${fmt(labelY - 1)}" text-anchor="middle" font-family="${fontMono}" font-size="9" font-weight="700" fill="${badgeCol.text}">${escapeXml(method)}</text>`
        );
        labelX += mw + 6;
      }
      els.push(
        `<text x="${fmt(labelX)}" y="${fmt(labelY - 1)}" font-family="${fontSans}" font-size="11" font-weight="600" fill="${palette.textPrimary}">${escapeXml(truncateText(row.step.label, 24))}</text>`
      );
      continue;
    }

    const dir = row.toX > row.fromX ? 1 : -1;
    const x1 = row.fromX + dir * 6;
    const x2 = row.toX - dir * 6;
    const lineEndX = x2 - dir * 6;

    // Horizontal call shaft
    els.push(
      `<line x1="${fmt(x1)}" y1="${fmt(row.y)}" x2="${fmt(lineEndX)}" y2="${fmt(row.y)}" stroke="${stroke}" stroke-width="1.75"${dashAttr} />`
    );
    // Start origin dot
    els.push(`<circle cx="${fmt(x1)}" cy="${fmt(row.y)}" r="2.6" fill="${stroke}" />`);

    // Arrowhead
    if (kind === 'async') {
      els.push(
        `<path d="M ${fmt(x2 - dir * 8.5)} ${fmt(row.y - 4.8)} L ${fmt(x2)} ${fmt(row.y)} L ${fmt(x2 - dir * 8.5)} ${fmt(row.y + 4.8)}" fill="none" stroke="${stroke}" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" />`
      );
    } else {
      els.push(
        `<polygon points="${fmt(x2)},${fmt(row.y)} ${fmt(x2 - dir * 8.5)},${fmt(row.y - 4.6)} ${fmt(x2 - dir * 8.5)},${fmt(row.y + 4.6)}" fill="${stroke}" />`
      );
    }

    // Label group centered over the span between fromX and toX
    const spanW = Math.abs(x2 - x1);
    const midX = (x1 + x2) / 2;
    const maxLabelChars = Math.max(12, Math.floor((spanW - 70) / 6.3));
    const displayLabel = truncateText(row.step.label, maxLabelChars);

    const methodW = method ? Math.max(30, method.length * 6.2 + 12) : 0;
    const labelW = displayLabel.length * 6.4;
    const latW = latency ? Math.max(32, latency.length * 5.8 + 10) : 0;
    const gap1 = method ? 6 : 0;
    const gap2 = latency ? 6 : 0;
    const totalGroupW = methodW + gap1 + labelW + gap2 + latW;
    let curX = midX - totalGroupW / 2;
    const baselineY = row.y - 8;

    // Subtle backing pill behind label so crossing lifelines never obscure text!
    const backingPadX = 6;
    els.push(
      `<rect x="${fmt(curX - backingPadX)}" y="${fmt(baselineY - 12.5)}" width="${fmt(totalGroupW + backingPadX * 2)}" height="17" rx="5" fill="${palette.bg}" fill-opacity="0.92" />`
    );

    if (method) {
      els.push(
        `<rect x="${fmt(curX)}" y="${fmt(baselineY - 11.5)}" width="${fmt(methodW)}" height="15" rx="4" fill="${badgeCol.bg}" stroke="${badgeCol.border}" stroke-width="0.9" />`
      );
      els.push(
        `<text x="${fmt(curX + methodW / 2)}" y="${fmt(baselineY - 1)}" text-anchor="middle" font-family="${fontMono}" font-size="9" font-weight="700" fill="${badgeCol.text}">${escapeXml(method)}</text>`
      );
      curX += methodW + gap1;
    }

    els.push(
      `<text x="${fmt(curX)}" y="${fmt(baselineY - 0.8)}" font-family="${fontSans}" font-size="11.2" font-weight="600" fill="${palette.textPrimary}">${escapeXml(displayLabel)}</text>`
    );
    curX += labelW + gap2;

    if (latency) {
      els.push(
        `<rect x="${fmt(curX)}" y="${fmt(baselineY - 11)}" width="${fmt(latW)}" height="14" rx="7" fill="${palette.latencyBg}" />`
      );
      els.push(
        `<text x="${fmt(curX + latW / 2)}" y="${fmt(baselineY - 1.2)}" text-anchor="middle" font-family="${fontMono}" font-size="8.6" font-weight="600" fill="${palette.latencyText}">${escapeXml(latency)}</text>`
      );
    }

    if (row.step.note?.trim()) {
      const noteText = truncateText(row.step.note.trim(), Math.max(18, Math.floor((spanW - 12) / 5.6)));
      els.push(
        `<text x="${fmt(midX)}" y="${fmt(row.y + 13.5)}" text-anchor="middle" font-family="${fontSans}" font-size="9.5" fill="${palette.textMuted}">${escapeXml(noteText)}</text>`
      );
    }
  }

  const svg = [
    `<svg xmlns="http://www.w3.org/2000/svg" width="${fmt(layout.width)}" height="${fmt(layout.height)}" viewBox="0 0 ${fmt(layout.width)} ${fmt(layout.height)}">`,
    ...els,
    '</svg>',
  ].join('\n');

  return { svg, width: layout.width, height: layout.height, layout };
}
