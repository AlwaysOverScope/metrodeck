<script setup>
import { ref, onMounted, onUnmounted } from "vue";

const canvasRef = ref(null);
let rafId = 0;
let stopFn = null;

const PALETTE = {
  grid: "rgba(161, 164, 179, 0.052)",
  tick: "rgba(161, 164, 179, 0.13)",
  colors: [
    [139, 125, 255], // OLED Ink indigo-violet primary
    [88, 180, 255],  // telemetry cyan
    [52, 211, 153],  // semantic emerald
  ],
  headStrings: [
    "rgba(139, 125, 255, 0.62)",
    "rgba(88, 180, 255, 0.62)",
    "rgba(52, 211, 153, 0.62)",
  ],
  trailAlpha: 0.30,
  pingAlpha: 0.22,
};

onMounted(() => {
  const canvas = canvasRef.value;
  if (!canvas) return;
  const ctx = canvas.getContext("2d", { alpha: true });
  if (!ctx) return;

  const CELL = 48;
  const TILE = CELL * 2; // 96x96 repeating unit (2x2 cells + micro-cross)
  const TRAIL_LEN = 120;
  const FRAME_MS = 1000 / 30; // ~30 FPS cap: identical smoothness for ambient telemetry, 50% lower CPU/GPU load
  const reducedMotion = window.matchMedia("(prefers-reduced-motion: reduce)");

  let viewW = 0;
  let viewH = 0;
  let docH = 0;
  let originX = 0;
  let dpr = 1;
  let scrollY = window.scrollY || 0;
  let lastDrawnScrollY = -1;
  let particles = [];
  let pings = [];
  let lastTs = 0;
  let lastRenderTs = 0;
  let resizeTimer = 0;

  const DIRS = [
    { dx: 1, dy: 0 },
    { dx: -1, dy: 0 },
    { dx: 0, dy: 1 },
    { dx: 0, dy: -1 },
  ];

  function syncCssGridOrigin() {
    const pageEl = document.querySelector(".page");
    if (pageEl) {
      pageEl.style.setProperty("--grid-origin-x", `${originX % TILE}px`);
    }
  }

  function measureOriginX() {
    const el = document.querySelector(".main .container");
    if (!el) return 0;
    const rect = el.getBoundingClientRect();
    const cs = window.getComputedStyle(el);
    const padLeft = parseFloat(cs.paddingLeft) || 0;
    const contentLeft = Math.round(rect.left + padLeft);
    return ((contentLeft % CELL) + CELL) % CELL;
  }

  function measureDocHeight() {
    return Math.max(
      window.innerHeight,
      document.documentElement.scrollHeight,
      document.body ? document.body.scrollHeight : 0
    );
  }

  function spawnParticle(randomProgress = false) {
    const cols = Math.max(4, Math.floor(viewW / CELL));
    const rows = Math.max(4, Math.floor(docH / CELL));
    const dir = DIRS[Math.floor(Math.random() * DIRS.length)];
    const gx = originX + Math.floor(Math.random() * (cols + 1)) * CELL;
    const gy = Math.floor(Math.random() * (rows + 1)) * CELL;
    const x = randomProgress ? gx + dir.dx * Math.random() * CELL : gx;
    const y = randomProgress ? gy + dir.dy * Math.random() * CELL : gy;

    return {
      x,
      y,
      dx: dir.dx,
      dy: dir.dy,
      speed: 28 + Math.random() * 24,
      colorIdx: Math.floor(Math.random() * 3),
      history: [{ x, y }],
      distSinceTurn: Math.random() * CELL,
      nextTurnDist: CELL * (2 + Math.floor(Math.random() * 4)),
    };
  }

  function initParticles() {
    const perScreen = Math.min(10, Math.max(5, Math.floor((viewW * viewH) / 175000)));
    const screens = Math.max(1, docH / Math.max(1, viewH));
    const targetCount = Math.min(36, Math.round(perScreen * screens));
    particles = Array.from({ length: targetCount }, () => spawnParticle(true));
    pings = [];
  }

  function resize() {
    viewW = window.innerWidth;
    viewH = window.innerHeight;
    if (viewW <= 0 || viewH <= 0) return;

    // Cap DPR at 1.5 to keep canvas GPU VRAM modest on 4K/HiDPI monitors (Opera / Chromium safety)
    dpr = Math.min(window.devicePixelRatio || 1, 1.5);
    docH = measureDocHeight();
    originX = measureOriginX();
    scrollY = window.scrollY || 0;

    canvas.width = Math.floor(viewW * dpr);
    canvas.height = Math.floor(viewH * dpr);
    canvas.style.width = `${viewW}px`;
    canvas.style.height = `${viewH}px`;
    ctx.setTransform(dpr, 0, 0, dpr, 0, 0);

    syncCssGridOrigin();
    initParticles();
    render();
  }

  function onResizeDebounced() {
    if (resizeTimer) window.clearTimeout(resizeTimer);
    resizeTimer = window.setTimeout(() => {
      resizeTimer = 0;
      resize();
    }, 120);
  }

  function drawWorldGrid() {
    ctx.clearRect(0, 0, viewW, viewH);
  }

  function step(dt) {
    for (let i = 0; i < particles.length; i++) {
      const p = particles[i];
      const move = p.speed * dt;
      p.x += p.dx * move;
      p.y += p.dy * move;
      p.distSinceTurn += move;

      if (p.distSinceTurn >= p.nextTurnDist) {
        const snappedX = originX + Math.round((p.x - originX) / CELL) * CELL;
        const snappedY = Math.round(p.y / CELL) * CELL;
        if (Math.abs(p.x - snappedX) < 3 && Math.abs(p.y - snappedY) < 3) {
          p.x = snappedX;
          p.y = snappedY;
          p.history.push({ x: p.x, y: p.y });

          const perp =
            p.dx !== 0
              ? [
                  { dx: 0, dy: 1 },
                  { dx: 0, dy: -1 },
                ]
              : [
                  { dx: 1, dy: 0 },
                  { dx: -1, dy: 0 },
                ];
          const chosen = perp[Math.floor(Math.random() * perp.length)];
          p.dx = chosen.dx;
          p.dy = chosen.dy;
          p.distSinceTurn = 0;
          p.nextTurnDist = CELL * (2 + Math.floor(Math.random() * 5));

          if (pings.length < 24) {
            pings.push({
              x: p.x,
              y: p.y,
              r: 1.5,
              alpha: PALETTE.pingAlpha,
              colorIdx: p.colorIdx,
            });
          }
        }
      }

      if (p.x < -CELL || p.x > viewW + CELL || p.y < -CELL || p.y > docH + CELL) {
        particles[i] = spawnParticle(false);
        continue;
      }

      // Trim history smoothly to exact TRAIL_LEN measured back from live (p.x, p.y)
      // so the tail glides continuously and the trail head stays locked to the dot.
      let acc = 0;
      let prevX = p.x;
      let prevY = p.y;
      for (let j = p.history.length - 1; j >= 0; j--) {
        const pt = p.history[j];
        const segLen = Math.abs(prevX - pt.x) + Math.abs(prevY - pt.y);
        if (acc + segLen >= TRAIL_LEN && segLen > 0) {
          const rem = TRAIL_LEN - acc;
          const t = rem / segLen;
          p.history[j] = {
            x: prevX + (pt.x - prevX) * t,
            y: prevY + (pt.y - prevY) * t,
          };
          if (j > 0) p.history.splice(0, j);
          break;
        }
        acc += segLen;
        prevX = pt.x;
        prevY = pt.y;
      }
    }

    for (let i = pings.length - 1; i >= 0; i--) {
      pings[i].r += dt * 10;
      pings[i].alpha -= dt * 0.24;
      if (pings[i].alpha <= 0.005) pings.splice(i, 1);
    }
  }

  function render() {
    if (viewW <= 0 || viewH <= 0) return;
    scrollY = window.scrollY || 0;
    lastDrawnScrollY = scrollY;
    drawWorldGrid();

    if (reducedMotion.matches) return;

    const minVisY = scrollY - TRAIL_LEN - CELL;
    const maxVisY = scrollY + viewH + TRAIL_LEN + CELL;

    // Dampen dot/trail alpha slightly behind the center column directly in canvas
    // instead of using a full-viewport translucent CSS gradient (which causes 8-bit
    // premultiplied color banding across near-black #060608 columns).
    function edgeFade(x) {
      const centerDist = Math.abs(x / viewW - 0.5) * 2;
      return 0.56 + 0.44 * Math.min(1, centerDist * 1.35);
    }

    for (let i = 0; i < pings.length; i++) {
      const ping = pings[i];
      if (ping.y < minVisY || ping.y > maxVisY) continue;
      const [r, g, b] = PALETTE.colors[ping.colorIdx];
      const a = ping.alpha * edgeFade(ping.x);
      ctx.beginPath();
      ctx.arc(ping.x + 0.5, ping.y - scrollY + 0.5, ping.r, 0, Math.PI * 2);
      ctx.strokeStyle = `rgba(${r}, ${g}, ${b}, ${a.toFixed(3)})`;
      ctx.lineWidth = 1;
      ctx.stroke();
    }

    ctx.lineCap = "round";
    ctx.lineJoin = "round";
    ctx.lineWidth = 1.4;

    // Draw 1-2 straight segments from interpolated tail through corners directly to live (p.x, p.y)
    for (let k = 0; k < particles.length; k++) {
      const p = particles[k];
      if (p.y < minVisY || p.y > maxVisY) continue;
      const [r, g, b] = PALETTE.colors[p.colorIdx];
      const fade = edgeFade(p.x);
      const maxAlpha = PALETTE.trailAlpha * fade;

      const hist = p.history;
      const count = hist.length + 1;
      // Compute total trail length for accurate alpha ramp around 90-degree corners
      let totalLen = 0;
      for (let i = 0; i < count - 1; i++) {
        const a = hist[i];
        const bPt = i + 1 < hist.length ? hist[i + 1] : p;
        totalLen += Math.abs(bPt.x - a.x) + Math.abs(bPt.y - a.y);
      }

      if (totalLen > 0.5) {
        let distSoFar = 0;
        for (let i = 0; i < count - 1; i++) {
          const a = hist[i];
          const bPt = i + 1 < hist.length ? hist[i + 1] : p;
          const segLen = Math.abs(bPt.x - a.x) + Math.abs(bPt.y - a.y);
          if (segLen < 0.25) continue;
          const a0 = maxAlpha * (distSoFar / totalLen);
          distSoFar += segLen;
          const a1 = maxAlpha * (distSoFar / totalLen);

          const x0 = a.x + 0.5;
          const y0 = a.y - scrollY + 0.5;
          const x1 = bPt.x + 0.5;
          const y1 = bPt.y - scrollY + 0.5;

          const grad = ctx.createLinearGradient(x0, y0, x1, y1);
          grad.addColorStop(0, `rgba(${r}, ${g}, ${b}, ${a0.toFixed(3)})`);
          grad.addColorStop(1, `rgba(${r}, ${g}, ${b}, ${a1.toFixed(3)})`);

          ctx.beginPath();
          ctx.strokeStyle = grad;
          ctx.moveTo(x0, y0);
          ctx.lineTo(x1, y1);
          ctx.stroke();
        }
      }

      ctx.beginPath();
      ctx.fillStyle = `rgba(${r}, ${g}, ${b}, ${(0.62 * fade).toFixed(3)})`;
      ctx.arc(p.x + 0.5, p.y - scrollY + 0.5, 2.1, 0, Math.PI * 2);
      ctx.fill();
    }
  }

  function loop(ts) {
    if (document.visibilityState !== "visible" || reducedMotion.matches) {
      lastTs = 0;
      lastRenderTs = 0;
      rafId = 0;
      return;
    }
    const curScrollY = window.scrollY || 0;
    const scrolled = curScrollY !== lastDrawnScrollY;
    const dueForStep = !lastRenderTs || ts - lastRenderTs >= FRAME_MS;
    if (dueForStep || scrolled) {
      const dt = lastTs ? Math.min(0.06, (ts - lastTs) / 1000) : 0.033;
      lastTs = ts;
      lastRenderTs = ts;
      step(dt);
      render();
    }
    rafId = requestAnimationFrame(loop);
  }

  function start() {
    if (reducedMotion.matches) {
      render();
      return;
    }
    if (!rafId && document.visibilityState === "visible") {
      lastTs = 0;
      lastRenderTs = 0;
      rafId = requestAnimationFrame(loop);
    }
  }

  function onVisibility() {
    if (document.visibilityState === "visible") start();
    else if (rafId) {
      cancelAnimationFrame(rafId);
      rafId = 0;
    }
  }

  function onReducedMotionChange() {
    if (reducedMotion.matches) {
      if (rafId) cancelAnimationFrame(rafId);
      rafId = 0;
      render();
    } else {
      start();
    }
  }

  const bodyObserver =
    typeof ResizeObserver !== "undefined"
      ? new ResizeObserver(() => {
          const nextDocH = measureDocHeight();
          if (Math.abs(nextDocH - docH) > CELL) {
            docH = nextDocH;
          }
        })
      : null;

  resize();
  start();

  if (bodyObserver && document.body) {
    bodyObserver.observe(document.body);
  }

  window.addEventListener("resize", onResizeDebounced, { passive: true });
  document.addEventListener("visibilitychange", onVisibility);
  reducedMotion.addEventListener("change", onReducedMotionChange);

  stopFn = () => {
    if (rafId) cancelAnimationFrame(rafId);
    if (resizeTimer) window.clearTimeout(resizeTimer);
    window.removeEventListener("resize", onResizeDebounced);
    document.removeEventListener("visibilitychange", onVisibility);
    reducedMotion.removeEventListener("change", onReducedMotionChange);
    bodyObserver?.disconnect();
  };
});

onUnmounted(() => {
  stopFn?.();
});
</script>

<template>
  <div class="telemetry-bg" aria-hidden="true">
    <canvas ref="canvasRef" class="telemetry-canvas"></canvas>
  </div>
</template>
