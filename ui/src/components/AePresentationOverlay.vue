<script setup lang="ts">
import { computed, nextTick, onMounted, onUnmounted, ref, watch } from 'vue';
import {
  clampDockPosition,
  commitOverlayStrokes,
  computeArrowheadTriangle,
  createOverlayHistory,
  doesPointHitStroke,
  LASER_TRAIL_TTL_MS,
  laserPointAlpha,
  PRESENTATION_COLOR_SWATCHES,
  pruneLaserTrail,
  redoOverlayHistory,
  resolvePresentationShortcut,
  shouldAppendStrokePoint,
  strokeAlphaForTool,
  strokeWidthForTool,
  undoOverlayHistory,
  type LaserTrailPoint,
  type OverlayHistoryState,
  type OverlayPoint,
  type PresentationStroke,
  type PresentationTool,
  type StrokeSizePreset,
} from '@/utils/presentationOverlay';

const emit = defineEmits<{
  (e: 'close'): void;
}>();

const canvasRef = ref<HTMLCanvasElement | null>(null);
const dockRef = ref<HTMLElement | null>(null);

const activeTool = ref<PresentationTool>('laser');
const activeColor = ref<string>(PRESENTATION_COLOR_SWATCHES[0].hex);
const activeSize = ref<StrokeSizePreset>('md');
const history = ref<OverlayHistoryState>(createOverlayHistory());

const strokes = computed(() => history.value.present);
const canUndo = computed(() => history.value.past.length > 0);
const canRedo = computed(() => history.value.future.length > 0);
const hasStrokes = computed(() => strokes.value.length > 0);

// Live transient drawing / laser / eraser state (kept outside reactive arrays for 120fps)
let activeStroke: PresentationStroke | null = null;
let activePointerId: number | null = null;
let laserTrail: LaserTrailPoint[] = [];
let hoverPoint: OverlayPoint | null = null;
let eraserDirty = false;
let eraserWorkingStrokes: PresentationStroke[] | null = null;
let rafId: number | null = null;
let strokeSeq = 0;

// Draggable floating dock position (null = default bottom-center)
const dockPos = ref<OverlayPoint | null>(null);
let dockDrag: {
  pointerId: number;
  offsetX: number;
  offsetY: number;
  width: number;
  height: number;
} | null = null;

const dockStyle = computed(() => {
  if (!dockPos.value) return {};
  return {
    left: `${dockPos.value.x}px`,
    top: `${dockPos.value.y}px`,
    bottom: 'auto',
    transform: 'none',
  };
});

const canvasCursorClass = computed(() => {
  if (activeTool.value === 'passthrough') return 'pres-canvas--passthrough';
  if (activeTool.value === 'laser') return 'pres-canvas--laser';
  if (activeTool.value === 'eraser') return 'pres-canvas--eraser';
  return 'pres-canvas--draw';
});

function resizeCanvas() {
  const canvas = canvasRef.value;
  if (!canvas || typeof window === 'undefined') return;
  const dpr = Math.min(2.5, Math.max(1, window.devicePixelRatio || 1));
  const w = window.innerWidth;
  const h = window.innerHeight;
  const targetW = Math.max(1, Math.round(w * dpr));
  const targetH = Math.max(1, Math.round(h * dpr));
  if (canvas.width !== targetW || canvas.height !== targetH) {
    canvas.width = targetW;
    canvas.height = targetH;
  }
  if (dockPos.value && dockRef.value) {
    const rect = dockRef.value.getBoundingClientRect();
    dockPos.value = clampDockPosition(dockPos.value, rect.width, rect.height, w, h);
  }
  renderFrame();
}

function drawSmoothStroke(ctx: CanvasRenderingContext2D, stroke: PresentationStroke) {
  const pts = stroke.points;
  if (pts.length === 0) return;

  ctx.save();
  ctx.globalAlpha = stroke.alpha;
  ctx.strokeStyle = stroke.color;
  ctx.fillStyle = stroke.color;
  ctx.lineWidth = stroke.width;
  ctx.lineCap = 'round';
  ctx.lineJoin = 'round';

  if (stroke.tool === 'arrow') {
    const start = pts[0];
    const end = pts[pts.length - 1];
    const head = computeArrowheadTriangle(start, end, stroke.width);
    // Stop shaft slightly inside the arrowhead base so thick strokes never poke past the tip
    if (head) {
      const shaftEndX = (head[1].x + head[2].x) * 0.5;
      const shaftEndY = (head[1].y + head[2].y) * 0.5;
      ctx.beginPath();
      ctx.moveTo(start.x, start.y);
      ctx.lineTo(shaftEndX, shaftEndY);
      ctx.stroke();

      ctx.beginPath();
      ctx.moveTo(head[0].x, head[0].y);
      ctx.lineTo(head[1].x, head[1].y);
      ctx.lineTo(head[2].x, head[2].y);
      ctx.closePath();
      ctx.fill();
    } else {
      ctx.beginPath();
      ctx.arc(start.x, start.y, stroke.width * 0.5, 0, Math.PI * 2);
      ctx.fill();
    }
    ctx.restore();
    return;
  }

  if (pts.length === 1) {
    ctx.beginPath();
    ctx.arc(pts[0].x, pts[0].y, stroke.width * 0.5, 0, Math.PI * 2);
    ctx.fill();
    ctx.restore();
    return;
  }

  ctx.beginPath();
  ctx.moveTo(pts[0].x, pts[0].y);
  if (pts.length === 2) {
    ctx.lineTo(pts[1].x, pts[1].y);
  } else {
    for (let i = 1; i < pts.length - 1; i += 1) {
      const midX = (pts[i].x + pts[i + 1].x) * 0.5;
      const midY = (pts[i].y + pts[i + 1].y) * 0.5;
      ctx.quadraticCurveTo(pts[i].x, pts[i].y, midX, midY);
    }
    const last = pts[pts.length - 1];
    ctx.lineTo(last.x, last.y);
  }
  ctx.stroke();
  ctx.restore();
}

function drawLaserTrail(ctx: CanvasRenderingContext2D, nowMs: number) {
  laserTrail = pruneLaserTrail(laserTrail, nowMs, LASER_TRAIL_TTL_MS);
  if (laserTrail.length >= 2) {
    ctx.save();
    ctx.lineCap = 'round';
    ctx.lineJoin = 'round';
    const baseColor = activeColor.value;
    const baseWidth = activeSize.value === 'sm' ? 4 : activeSize.value === 'lg' ? 8 : 5.5;

    for (let i = 1; i < laserTrail.length; i += 1) {
      const p0 = laserTrail[i - 1];
      const p1 = laserTrail[i];
      // Skip large jumps between separate laser strokes
      if (Math.hypot(p1.x - p0.x, p1.y - p0.y) > 180) continue;
      const age = nowMs - p1.t;
      const alpha = laserPointAlpha(age, LASER_TRAIL_TTL_MS);
      if (alpha <= 0.01) continue;

      // Soft neon outer bloom
      ctx.strokeStyle = baseColor;
      ctx.globalAlpha = alpha * 0.32;
      ctx.lineWidth = baseWidth * (1.8 + alpha * 1.4);
      ctx.beginPath();
      ctx.moveTo(p0.x, p0.y);
      ctx.lineTo(p1.x, p1.y);
      ctx.stroke();

      // Saturated mid beam
      ctx.globalAlpha = alpha * 0.85;
      ctx.lineWidth = baseWidth * (0.65 + alpha * 0.65);
      ctx.beginPath();
      ctx.moveTo(p0.x, p0.y);
      ctx.lineTo(p1.x, p1.y);
      ctx.stroke();

      // Bright incandescent core
      ctx.strokeStyle = '#FFFFFF';
      ctx.globalAlpha = alpha * 0.92;
      ctx.lineWidth = Math.max(1.2, baseWidth * 0.34 * alpha);
      ctx.beginPath();
      ctx.moveTo(p0.x, p0.y);
      ctx.lineTo(p1.x, p1.y);
      ctx.stroke();
    }
    ctx.restore();
  }

  // Live glowing laser pointer dot at current cursor
  if (activeTool.value === 'laser' && hoverPoint) {
    ctx.save();
    const { x, y } = hoverPoint;
    const glowR = activeSize.value === 'sm' ? 14 : activeSize.value === 'lg' ? 24 : 18;
    const grad = ctx.createRadialGradient(x, y, 1, x, y, glowR);
    grad.addColorStop(0, '#FFFFFF');
    grad.addColorStop(0.28, activeColor.value);
    grad.addColorStop(1, 'rgba(0,0,0,0)');
    ctx.fillStyle = grad;
    ctx.beginPath();
    ctx.arc(x, y, glowR, 0, Math.PI * 2);
    ctx.fill();

    ctx.fillStyle = '#FFFFFF';
    ctx.beginPath();
    ctx.arc(x, y, 3.2, 0, Math.PI * 2);
    ctx.fill();
    ctx.restore();
  }
}

function drawEraserReticle(ctx: CanvasRenderingContext2D) {
  if (activeTool.value !== 'eraser' || !hoverPoint) return;
  const r = strokeWidthForTool('eraser', activeSize.value);
  ctx.save();
  ctx.beginPath();
  ctx.arc(hoverPoint.x, hoverPoint.y, r, 0, Math.PI * 2);
  ctx.fillStyle = 'rgba(244, 63, 94, 0.12)';
  ctx.fill();
  ctx.strokeStyle = 'rgba(244, 63, 94, 0.85)';
  ctx.lineWidth = 1.5;
  ctx.setLineDash([4, 3]);
  ctx.stroke();
  ctx.restore();
}

function renderFrame() {
  const canvas = canvasRef.value;
  if (!canvas) return;
  const ctx = canvas.getContext('2d');
  if (!ctx) return;

  const dpr = Math.min(2.5, Math.max(1, window.devicePixelRatio || 1));
  ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
  ctx.clearRect(0, 0, window.innerWidth, window.innerHeight);

  const list = eraserWorkingStrokes ?? history.value.present;
  for (const s of list) {
    drawSmoothStroke(ctx, s);
  }
  if (activeStroke) {
    drawSmoothStroke(ctx, activeStroke);
  }

  const now = performance.now();
  drawLaserTrail(ctx, now);
  drawEraserReticle(ctx);

  // Only keep RAF spinning while laser trail has active fading points
  if (laserTrail.length > 0) {
    scheduleAnimationFrame();
  }
}

function scheduleAnimationFrame() {
  if (rafId !== null) return;
  rafId = requestAnimationFrame(() => {
    rafId = null;
    renderFrame();
  });
}

function pointFromEvent(ev: PointerEvent): OverlayPoint {
  return { x: ev.clientX, y: ev.clientY };
}

function sweepEraseAt(pt: OverlayPoint) {
  const radius = strokeWidthForTool('eraser', activeSize.value);
  const current = eraserWorkingStrokes ?? history.value.present;
  const remaining = current.filter((s) => !doesPointHitStroke(pt, s, radius));
  if (remaining.length !== current.length) {
    eraserWorkingStrokes = remaining;
    eraserDirty = true;
  }
}

function onCanvasPointerDown(ev: PointerEvent) {
  if (activeTool.value === 'passthrough') return;
  if (ev.button !== 0 && ev.pointerType === 'mouse') return;

  const canvas = canvasRef.value;
  if (canvas) {
    try {
      canvas.setPointerCapture(ev.pointerId);
    } catch {
      // ignore if capture unavailable
    }
  }
  activePointerId = ev.pointerId;
  const pt = pointFromEvent(ev);
  hoverPoint = pt;

  if (activeTool.value === 'laser') {
    laserTrail.push({ x: pt.x, y: pt.y, t: performance.now() });
    renderFrame();
    return;
  }

  if (activeTool.value === 'eraser') {
    eraserWorkingStrokes = [...history.value.present];
    eraserDirty = false;
    sweepEraseAt(pt);
    renderFrame();
    return;
  }

  const drawTool = activeTool.value;
  activeStroke = {
    id: `ps-${++strokeSeq}-${Date.now()}`,
    tool: drawTool,
    color: activeColor.value,
    width: strokeWidthForTool(drawTool, activeSize.value),
    alpha: strokeAlphaForTool(drawTool),
    points: [pt],
  };
  renderFrame();
}

function onCanvasPointerMove(ev: PointerEvent) {
  if (activeTool.value === 'passthrough') return;
  const pt = pointFromEvent(ev);
  hoverPoint = pt;

  if (activePointerId !== ev.pointerId) {
    if (activeTool.value === 'laser' || activeTool.value === 'eraser') {
      renderFrame();
    }
    return;
  }

  if (activeTool.value === 'laser') {
    const now = performance.now();
    const last = laserTrail[laserTrail.length - 1];
    if (!last || Math.hypot(pt.x - last.x, pt.y - last.y) >= 2.2) {
      laserTrail.push({ x: pt.x, y: pt.y, t: now });
    }
    renderFrame();
    return;
  }

  if (activeTool.value === 'eraser') {
    sweepEraseAt(pt);
    renderFrame();
    return;
  }

  if (activeStroke) {
    if (activeStroke.tool === 'arrow') {
      if (activeStroke.points.length === 1) {
        activeStroke.points.push(pt);
      } else {
        activeStroke.points[1] = pt;
      }
      renderFrame();
    } else if (shouldAppendStrokePoint(activeStroke.points, pt)) {
      activeStroke.points.push(pt);
      renderFrame();
    }
  }
}

function finalizePointer(ev?: PointerEvent) {
  if (ev && activePointerId !== null && ev.pointerId !== activePointerId) return;
  const canvas = canvasRef.value;
  if (canvas && activePointerId !== null) {
    try {
      if (canvas.hasPointerCapture(activePointerId)) {
        canvas.releasePointerCapture(activePointerId);
      }
    } catch {
      // ignore
    }
  }
  activePointerId = null;

  if (activeStroke) {
    const committed = activeStroke;
    activeStroke = null;
    const isValidArrow =
      committed.tool !== 'arrow' ||
      (committed.points.length >= 2 &&
        Math.hypot(
          committed.points[1].x - committed.points[0].x,
          committed.points[1].y - committed.points[0].y
        ) >= 4);
    if (isValidArrow) {
      history.value = commitOverlayStrokes(history.value, [...history.value.present, committed]);
    }
    renderFrame();
    return;
  }

  if (eraserWorkingStrokes !== null) {
    const next = eraserWorkingStrokes;
    const changed = eraserDirty;
    eraserWorkingStrokes = null;
    eraserDirty = false;
    if (changed) {
      history.value = commitOverlayStrokes(history.value, next);
    }
    renderFrame();
  }
}

function onCanvasPointerLeave() {
  if (activePointerId === null) {
    hoverPoint = null;
    renderFrame();
  }
}

function handleUndo() {
  if (!canUndo.value) return;
  history.value = undoOverlayHistory(history.value);
  renderFrame();
}

function handleRedo() {
  if (!canRedo.value) return;
  history.value = redoOverlayHistory(history.value);
  renderFrame();
}

function handleClearAll() {
  activeStroke = null;
  laserTrail = [];
  if (history.value.present.length > 0) {
    history.value = commitOverlayStrokes(history.value, []);
  }
  renderFrame();
}

function selectTool(tool: PresentationTool) {
  activeTool.value = tool;
  if (tool === 'passthrough') {
    hoverPoint = null;
  }
  renderFrame();
}

// Dock dragging
function onDockGripPointerDown(ev: PointerEvent) {
  if (ev.button !== 0 && ev.pointerType === 'mouse') return;
  const el = dockRef.value;
  if (!el) return;
  const rect = el.getBoundingClientRect();
  dockDrag = {
    pointerId: ev.pointerId,
    offsetX: ev.clientX - rect.left,
    offsetY: ev.clientY - rect.top,
    width: rect.width,
    height: rect.height,
  };
  try {
    (ev.currentTarget as HTMLElement)?.setPointerCapture(ev.pointerId);
  } catch {
    // ignore
  }
  ev.preventDefault();
}

function onDockGripPointerMove(ev: PointerEvent) {
  if (!dockDrag || ev.pointerId !== dockDrag.pointerId) return;
  dockPos.value = clampDockPosition(
    { x: ev.clientX - dockDrag.offsetX, y: ev.clientY - dockDrag.offsetY },
    dockDrag.width,
    dockDrag.height,
    window.innerWidth,
    window.innerHeight
  );
}

function onDockGripPointerUp(ev: PointerEvent) {
  if (!dockDrag || ev.pointerId !== dockDrag.pointerId) return;
  dockDrag = null;
}

function isEditableElement(target: EventTarget | null): boolean {
  if (!(target instanceof HTMLElement)) return false;
  if (target.isContentEditable) return true;
  if (target.closest('.cm-editor')) return true;
  const tag = target.tagName;
  return tag === 'INPUT' || tag === 'TEXTAREA' || tag === 'SELECT';
}

function onGlobalKeyDown(ev: KeyboardEvent) {
  const isMac = /mac/i.test(navigator.platform || navigator.userAgent || '');
  const primary = isMac ? ev.metaKey && !ev.ctrlKey : ev.ctrlKey && !ev.metaKey;

  if (primary && !ev.altKey) {
    const key = ev.key.toLowerCase();
    // Only intercept Undo/Redo when drawing tools are active (or focus isn't in an editable field)
    if (activeTool.value !== 'passthrough' || !isEditableElement(ev.target)) {
      if (key === 'z' && !ev.shiftKey) {
        if (canUndo.value) {
          ev.preventDefault();
          ev.stopPropagation();
          handleUndo();
        }
        return;
      }
      if ((key === 'z' && ev.shiftKey) || key === 'y') {
        if (canRedo.value) {
          ev.preventDefault();
          ev.stopPropagation();
          handleRedo();
        }
        return;
      }
    }
    return;
  }

  if (ev.metaKey || ev.ctrlKey || ev.altKey) return;

  // Never hijack plain typing when user is in click-through mode inside an editor/input
  if (activeTool.value === 'passthrough' && isEditableElement(ev.target) && ev.key !== 'Escape') {
    return;
  }

  const action = resolvePresentationShortcut(ev.key);
  if (!action) return;

  if (action.kind === 'exit') {
    ev.preventDefault();
    ev.stopPropagation();
    if (activeStroke) {
      activeStroke = null;
      activePointerId = null;
      renderFrame();
      return;
    }
    emit('close');
    return;
  }

  ev.preventDefault();
  ev.stopPropagation();
  if (action.kind === 'tool') {
    selectTool(action.tool);
  } else if (action.kind === 'clear') {
    handleClearAll();
  }
}

watch([activeTool, activeColor, activeSize], () => {
  renderFrame();
});

onMounted(() => {
  void nextTick(() => {
    resizeCanvas();
  });
  window.addEventListener('resize', resizeCanvas);
  window.addEventListener('keydown', onGlobalKeyDown, true);
});

onUnmounted(() => {
  window.removeEventListener('resize', resizeCanvas);
  window.removeEventListener('keydown', onGlobalKeyDown, true);
  if (rafId !== null) {
    cancelAnimationFrame(rafId);
    rafId = null;
  }
});
</script>

<template>
  <Teleport to="body">
    <div class="pres-root" data-testid="presentation-overlay" role="region" aria-label="Presentation annotation overlay">
      <canvas
        ref="canvasRef"
        class="pres-canvas"
        :class="canvasCursorClass"
        data-testid="presentation-canvas"
        :data-tool="activeTool"
        :data-stroke-count="strokes.length"
        @pointerdown="onCanvasPointerDown"
        @pointermove="onCanvasPointerMove"
        @pointerup="finalizePointer"
        @pointercancel="finalizePointer"
        @pointerleave="onCanvasPointerLeave"
      />

      <!-- Draggable Obsidian Glass / Porcelain Crisp Floating Presentation Dock -->
      <div
        ref="dockRef"
        class="pres-dock"
        :style="dockStyle"
        data-testid="presentation-dock"
        role="toolbar"
        aria-label="Presentation tools"
        @pointerdown.stop
      >
        <!-- Drag Handle -->
        <button
          type="button"
          class="pres-grip"
          title="Drag presentation toolbar"
          aria-label="Drag presentation toolbar"
          @pointerdown="onDockGripPointerDown"
          @pointermove="onDockGripPointerMove"
          @pointerup="onDockGripPointerUp"
          @pointercancel="onDockGripPointerUp"
        >
          <svg viewBox="0 0 10 16" width="9" height="14" fill="currentColor" aria-hidden="true">
            <circle cx="2.5" cy="3" r="1.2" />
            <circle cx="7.5" cy="3" r="1.2" />
            <circle cx="2.5" cy="8" r="1.2" />
            <circle cx="7.5" cy="8" r="1.2" />
            <circle cx="2.5" cy="13" r="1.2" />
            <circle cx="7.5" cy="13" r="1.2" />
          </svg>
        </button>

        <!-- Tool Buttons -->
        <div class="pres-group" role="radiogroup" aria-label="Annotation tool">
          <button
            type="button"
            role="radio"
            class="pres-btn"
            :class="{ 'pres-btn--active': activeTool === 'passthrough' }"
            :aria-checked="activeTool === 'passthrough'"
            data-testid="pres-tool-passthrough"
            title="Interact with app (click-through) [1 / V]"
            aria-label="Interact with app"
            @click="selectTool('passthrough')"
          >
            <svg viewBox="0 0 16 16" width="15" height="15" fill="none" aria-hidden="true">
              <path
                d="M3.2 2.2 12.6 8l-4.2.9L6.7 13 3.2 2.2Z"
                stroke="currentColor"
                stroke-width="1.35"
                stroke-linejoin="round"
              />
            </svg>
          </button>

          <button
            type="button"
            role="radio"
            class="pres-btn"
            :class="{ 'pres-btn--active pres-btn--laser': activeTool === 'laser' }"
            :aria-checked="activeTool === 'laser'"
            data-testid="pres-tool-laser"
            title="Laser Beam [2 / L]"
            aria-label="Laser Beam"
            @click="selectTool('laser')"
          >
            <svg viewBox="0 0 16 16" width="15" height="15" fill="none" aria-hidden="true">
              <circle cx="11.2" cy="4.8" r="2.1" fill="currentColor" />
              <path
                d="M2.2 13.8 9.2 6.8M11.2 1.2v1.3M14.8 4.8h-1.3M13.6 2.4l-.9.9M13.6 7.2l-.9-.9"
                stroke="currentColor"
                stroke-width="1.35"
                stroke-linecap="round"
              />
            </svg>
          </button>

          <button
            type="button"
            role="radio"
            class="pres-btn"
            :class="{ 'pres-btn--active': activeTool === 'pen' }"
            :aria-checked="activeTool === 'pen'"
            data-testid="pres-tool-pen"
            title="Draw Pen [3 / P]"
            aria-label="Draw Pen"
            @click="selectTool('pen')"
          >
            <svg viewBox="0 0 16 16" width="15" height="15" fill="none" aria-hidden="true">
              <path
                d="M11.6 2.4a1.6 1.6 0 0 1 2.2 2.2L5.6 12.8l-3 .8.8-3 8.2-8.2Z"
                stroke="currentColor"
                stroke-width="1.35"
                stroke-linejoin="round"
              />
            </svg>
          </button>

          <button
            type="button"
            role="radio"
            class="pres-btn"
            :class="{ 'pres-btn--active': activeTool === 'highlighter' }"
            :aria-checked="activeTool === 'highlighter'"
            data-testid="pres-tool-highlighter"
            title="Highlighter [4 / H]"
            aria-label="Highlighter"
            @click="selectTool('highlighter')"
          >
            <svg viewBox="0 0 16 16" width="15" height="15" fill="none" aria-hidden="true">
              <path
                d="m9.5 2.5 4 4-6.3 6.3-3.5.7.7-3.5L9.5 2.5ZM2.5 14h11"
                stroke="currentColor"
                stroke-width="1.35"
                stroke-linecap="round"
                stroke-linejoin="round"
              />
            </svg>
          </button>

          <button
            type="button"
            role="radio"
            class="pres-btn"
            :class="{ 'pres-btn--active': activeTool === 'arrow' }"
            :aria-checked="activeTool === 'arrow'"
            data-testid="pres-tool-arrow"
            title="Pointer Arrow [5 / A]"
            aria-label="Pointer Arrow"
            @click="selectTool('arrow')"
          >
            <svg viewBox="0 0 16 16" width="15" height="15" fill="none" aria-hidden="true">
              <path
                d="M3 13 13 3M7.5 3H13v5.5"
                stroke="currentColor"
                stroke-width="1.45"
                stroke-linecap="round"
                stroke-linejoin="round"
              />
            </svg>
          </button>

          <button
            type="button"
            role="radio"
            class="pres-btn"
            :class="{ 'pres-btn--active': activeTool === 'eraser' }"
            :aria-checked="activeTool === 'eraser'"
            data-testid="pres-tool-eraser"
            title="Eraser (sweep across strokes) [6 / E]"
            aria-label="Eraser"
            @click="selectTool('eraser')"
          >
            <svg viewBox="0 0 16 16" width="15" height="15" fill="none" aria-hidden="true">
              <path
                d="m6.4 13.2-3.7-3.7a1.3 1.3 0 0 1 0-1.8l5-5a1.3 1.3 0 0 1 1.8 0l3.8 3.8a1.3 1.3 0 0 1 0 1.8l-4.9 4.9H6.4ZM4.8 7.5l3.7 3.7M8 13.2h5.5"
                stroke="currentColor"
                stroke-width="1.3"
                stroke-linecap="round"
                stroke-linejoin="round"
              />
            </svg>
          </button>
        </div>

        <span class="pres-sep" aria-hidden="true" />

        <!-- Color Swatches -->
        <div class="pres-swatches" role="radiogroup" aria-label="Stroke color">
          <button
            v-for="swatch in PRESENTATION_COLOR_SWATCHES"
            :key="swatch.id"
            type="button"
            role="radio"
            class="pres-swatch"
            :class="{ 'pres-swatch--active': activeColor === swatch.hex }"
            :aria-checked="activeColor === swatch.hex"
            :data-testid="`pres-color-${swatch.id}`"
            :title="swatch.label"
            :aria-label="swatch.label"
            @click="activeColor = swatch.hex"
          >
            <span class="pres-swatch__dot" :style="{ background: swatch.hex }" />
          </button>
        </div>

        <span class="pres-sep" aria-hidden="true" />

        <!-- Stroke Size Presets -->
        <div class="pres-sizes" role="radiogroup" aria-label="Stroke thickness">
          <button
            v-for="sz in (['sm', 'md', 'lg'] as const)"
            :key="sz"
            type="button"
            role="radio"
            class="pres-size-btn"
            :class="{ 'pres-size-btn--active': activeSize === sz }"
            :aria-checked="activeSize === sz"
            :data-testid="`pres-size-${sz}`"
            :title="sz === 'sm' ? 'Thin stroke' : sz === 'lg' ? 'Bold stroke' : 'Medium stroke'"
            :aria-label="sz === 'sm' ? 'Thin stroke' : sz === 'lg' ? 'Bold stroke' : 'Medium stroke'"
            @click="activeSize = sz"
          >
            <span
              class="pres-size-dot"
              :style="{
                width: sz === 'sm' ? '4px' : sz === 'lg' ? '9px' : '6.5px',
                height: sz === 'sm' ? '4px' : sz === 'lg' ? '9px' : '6.5px',
              }"
            />
          </button>
        </div>

        <span class="pres-sep" aria-hidden="true" />

        <!-- Undo / Redo / Clear / Exit -->
        <div class="pres-group">
          <button
            type="button"
            class="pres-btn"
            data-testid="pres-undo-btn"
            :disabled="!canUndo"
            title="Undo annotation (Ctrl+Z)"
            aria-label="Undo annotation"
            @click="handleUndo"
          >
            <svg viewBox="0 0 16 16" width="14" height="14" fill="none" aria-hidden="true">
              <path
                d="M5.5 4.2 2.4 7.3l3.1 3.1M2.7 7.3h6.4a3.6 3.6 0 1 1 0 7.2H7.5"
                stroke="currentColor"
                stroke-width="1.35"
                stroke-linecap="round"
                stroke-linejoin="round"
              />
            </svg>
          </button>

          <button
            type="button"
            class="pres-btn"
            data-testid="pres-redo-btn"
            :disabled="!canRedo"
            title="Redo annotation (Ctrl+Shift+Z)"
            aria-label="Redo annotation"
            @click="handleRedo"
          >
            <svg viewBox="0 0 16 16" width="14" height="14" fill="none" aria-hidden="true">
              <path
                d="M10.5 4.2 13.6 7.3l-3.1 3.1M13.3 7.3H6.9a3.6 3.6 0 1 0 0 7.2h1.6"
                stroke="currentColor"
                stroke-width="1.35"
                stroke-linecap="round"
                stroke-linejoin="round"
              />
            </svg>
          </button>

          <button
            type="button"
            class="pres-btn"
            data-testid="pres-clear-btn"
            :disabled="!hasStrokes"
            title="Clear all drawings [C]"
            aria-label="Clear all drawings"
            @click="handleClearAll"
          >
            <svg viewBox="0 0 16 16" width="14" height="14" fill="none" aria-hidden="true">
              <path
                d="M2.8 4.2h10.4M6 4.2V2.8a.8.8 0 0 1 .8-.8h2.4a.8.8 0 0 1 .8.8v1.4m-5.8 0 .7 8.4a1.2 1.2 0 0 0 1.2 1.1h3.8a1.2 1.2 0 0 0 1.2-1.1l.7-8.4"
                stroke="currentColor"
                stroke-width="1.3"
                stroke-linecap="round"
                stroke-linejoin="round"
              />
            </svg>
          </button>

          <button
            type="button"
            class="pres-btn pres-btn--close"
            data-testid="pres-close-btn"
            title="Exit Presentation Mode [Esc]"
            aria-label="Exit Presentation Mode"
            @click="emit('close')"
          >
            <svg viewBox="0 0 16 16" width="14" height="14" fill="none" aria-hidden="true">
              <path
                d="M4 4l8 8M12 4l-8 8"
                stroke="currentColor"
                stroke-width="1.5"
                stroke-linecap="round"
              />
            </svg>
          </button>
        </div>
      </div>
    </div>
  </Teleport>
</template>

<style scoped>
.pres-root {
  position: fixed;
  inset: 0;
  z-index: 95;
  pointer-events: none;
}

.pres-canvas {
  position: fixed;
  inset: 0;
  width: 100vw;
  height: 100vh;
  display: block;
  touch-action: none;
}

.pres-canvas--passthrough {
  pointer-events: none;
}

.pres-canvas--draw {
  pointer-events: auto;
  cursor: crosshair;
}

.pres-canvas--laser,
.pres-canvas--eraser {
  pointer-events: auto;
  cursor: none;
}

.pres-dock {
  position: fixed;
  left: 50%;
  bottom: 22px;
  transform: translateX(-50%);
  z-index: 96;
  pointer-events: auto;
  display: flex;
  align-items: center;
  gap: 6px;
  padding: 6px 8px;
  border-radius: 14px;
  background: color-mix(in srgb, var(--ae-bg-elevated, #141824) 88%, transparent);
  backdrop-filter: blur(18px) saturate(140%);
  -webkit-backdrop-filter: blur(18px) saturate(140%);
  border: 1px solid var(--ae-border-strong, rgba(148, 163, 184, 0.28));
  box-shadow:
    0 12px 32px rgba(0, 0, 0, 0.36),
    0 1px 0 rgba(255, 255, 255, 0.06) inset;
  user-select: none;
  max-width: calc(100vw - 24px);
}

.pres-grip {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  width: 18px;
  height: 28px;
  padding: 0;
  border: none;
  border-radius: 6px;
  background: transparent;
  color: var(--ae-text-muted);
  cursor: grab;
  flex-shrink: 0;
}

.pres-grip:hover {
  color: var(--ae-text-primary);
  background: var(--ae-bg-subtle);
}

.pres-grip:active {
  cursor: grabbing;
}

.pres-group {
  display: inline-flex;
  align-items: center;
  gap: 2px;
}

.pres-btn {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  width: 30px;
  height: 30px;
  padding: 0;
  border: 1px solid transparent;
  border-radius: 8px;
  background: transparent;
  color: var(--ae-text-secondary);
  cursor: pointer;
  transition: background 0.12s ease, color 0.12s ease, border-color 0.12s ease;
}

.pres-btn:hover:not(:disabled) {
  background: var(--ae-bg-subtle);
  color: var(--ae-text-primary);
}

.pres-btn:disabled {
  opacity: 0.34;
  cursor: not-allowed;
}

.pres-btn--active {
  background: color-mix(in srgb, var(--ae-accent-primary, #6366f1) 18%, transparent);
  border-color: color-mix(in srgb, var(--ae-accent-primary, #6366f1) 55%, transparent);
  color: var(--ae-text-primary);
}

.pres-btn--laser {
  background: rgba(244, 63, 94, 0.18);
  border-color: rgba(244, 63, 94, 0.55);
  color: #fb7185;
}

.pres-btn--close:hover:not(:disabled) {
  background: rgba(244, 63, 94, 0.16);
  color: #fb7185;
}

.pres-sep {
  width: 1px;
  height: 18px;
  background: var(--ae-border-subtle);
  margin: 0 2px;
  flex-shrink: 0;
}

.pres-swatches {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  padding: 0 2px;
}

.pres-swatch {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  width: 22px;
  height: 22px;
  padding: 0;
  border: 1.5px solid transparent;
  border-radius: 999px;
  background: transparent;
  cursor: pointer;
  transition: transform 0.12s ease, border-color 0.12s ease;
}

.pres-swatch:hover {
  transform: scale(1.1);
}

.pres-swatch--active {
  border-color: var(--ae-text-primary);
}

.pres-swatch__dot {
  width: 13px;
  height: 13px;
  border-radius: 999px;
  border: 1px solid rgba(0, 0, 0, 0.22);
}

.pres-sizes {
  display: inline-flex;
  align-items: center;
  gap: 2px;
}

.pres-size-btn {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  width: 24px;
  height: 26px;
  padding: 0;
  border: 1px solid transparent;
  border-radius: 7px;
  background: transparent;
  color: var(--ae-text-muted);
  cursor: pointer;
}

.pres-size-btn:hover {
  color: var(--ae-text-primary);
  background: var(--ae-bg-subtle);
}

.pres-size-btn--active {
  color: var(--ae-text-primary);
  background: var(--ae-bg-subtle);
  border-color: var(--ae-border-strong);
}

.pres-size-dot {
  border-radius: 999px;
  background: currentColor;
  display: block;
}
</style>
