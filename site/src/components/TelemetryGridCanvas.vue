<script setup>
import { ref, onMounted, onUnmounted, watch } from "vue";

const props = defineProps({
  theme: {
    type: String,
    default: "dark",
  },
});

const canvasRef = ref(null);
let rafId = 0;
let stopFn = null;

function createThemePalette(theme) {
  if (theme === "light") {
    return {
      grid: "rgba(15, 23, 42, 0.055)",
      tick: "rgba(15, 23, 42, 0.13)",
      colors: [
        [2, 132, 199],   // cerulean primary
        [79, 70, 229],   // indigo agent
        [4, 120, 87],    // emerald ok
      ],
      headAlpha: 0.42,
      trailAlpha: 0.19,
      pingAlpha: 0.16,
    };
  }
  return {
    grid: "rgba(148, 163, 184, 0.058)",
    tick: "rgba(148, 163, 184, 0.14)",
    colors: [
      [56, 189, 248],  // cerulean primary
      [129, 140, 248], // indigo agent
      [52, 211, 153],  // emerald ok
    ],
    headAlpha: 0.62,
    trailAlpha: 0.32,
    pingAlpha: 0.22,
  };
}

onMounted(() => {
  const canvas = canvasRef.value;
  if (!canvas) return;
  const ctx = canvas.getContext("2d", { alpha: true });
  if (!ctx) return;

  const CELL = 48;
  const TRAIL_LEN = 128;
  const reducedMotion = window.matchMedia("(prefers-reduced-motion: reduce)");

  let viewW = 0;
  let viewH = 0;
  let docH = 0;
  let dpr = 1;
  let scrollY = window.scrollY || 0;
  let palette = createThemePalette(props.theme);
  let particles = [];
  let pings = [];
  let lastTs = 0;

  const DIRS = [
    { dx: 1, dy: 0 },
    { dx: -1, dy: 0 },
    { dx: 0, dy: 1 },
    { dx: 0, dy: -1 },
  ];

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
    const gx = Math.floor(Math.random() * (cols + 1)) * CELL;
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
    // Keep visual density calm & consistent across the full scrollable page height
    const perScreen = Math.min(12, Math.max(6, Math.floor((viewW * viewH) / 155000)));
    const screens = Math.max(1, docH / Math.max(1, viewH));
    const targetCount = Math.min(48, Math.round(perScreen * screens));
    particles = Array.from({ length: targetCount }, () => spawnParticle(true));
    pings = [];
  }

  function resize() {
    dpr = Math.min(window.devicePixelRatio || 1, 2);
    viewW = window.innerWidth;
    viewH = window.innerHeight;
    docH = measureDocHeight();
    scrollY = window.scrollY || 0;

    canvas.width = Math.floor(viewW * dpr);
    canvas.height = Math.floor(viewH * dpr);
    canvas.style.width = `${viewW}px`;
    canvas.style.height = `${viewH}px`;
    ctx.setTransform(dpr, 0, 0, dpr, 0, 0);

    initParticles();
    render();
  }

  function drawWorldGrid() {
    ctx.clearRect(0, 0, viewW, viewH);

    const startY = Math.floor(scrollY / CELL) * CELL;
    const endY = scrollY + viewH + CELL;

    // Orthogonal grid lines locked to document coordinates (scrolls 1:1 with page)
    ctx.beginPath();
    ctx.strokeStyle = palette.grid;
    ctx.lineWidth = 1;
    for (let x = 0; x <= viewW; x += CELL) {
      ctx.moveTo(x + 0.5, 0);
      ctx.lineTo(x + 0.5, viewH);
    }
    for (let wy = startY; wy <= endY; wy += CELL) {
      const sy = wy - scrollY;
      ctx.moveTo(0, sy + 0.5);
      ctx.lineTo(viewW, sy + 0.5);
    }
    ctx.stroke();

    // Precision micro-crosses locked to document grid intersections (every 2 cells)
    const crossStep = CELL * 2;
    const firstCrossY = Math.floor(scrollY / crossStep) * crossStep + CELL;
    ctx.beginPath();
    ctx.strokeStyle = palette.tick;
    ctx.lineWidth = 1;
    for (let x = CELL; x < viewW; x += crossStep) {
      for (let wy = firstCrossY; wy <= endY; wy += crossStep) {
        const sy = wy - scrollY;
        ctx.moveTo(x - 2.5, sy + 0.5);
        ctx.lineTo(x + 3.5, sy + 0.5);
        ctx.moveTo(x + 0.5, sy - 2.5);
        ctx.lineTo(x + 0.5, sy + 3.5);
      }
    }
    ctx.stroke();
  }

  function step(dt) {
    for (let i = 0; i < particles.length; i++) {
      const p = particles[i];
      const move = p.speed * dt;
      p.x += p.dx * move;
      p.y += p.dy * move;
      p.distSinceTurn += move;

      if (p.distSinceTurn >= p.nextTurnDist) {
        const snappedX = Math.round(p.x / CELL) * CELL;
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

          pings.push({
            x: p.x,
            y: p.y,
            r: 1.5,
            alpha: palette.pingAlpha,
            colorIdx: p.colorIdx,
          });
        }
      }

      // Respawn when exiting full document bounds
      if (p.x < -CELL || p.x > viewW + CELL || p.y < -CELL || p.y > docH + CELL) {
        particles[i] = spawnParticle(false);
        continue;
      }

      const last = p.history[p.history.length - 1];
      if (!last || Math.hypot(p.x - last.x, p.y - last.y) >= 2) {
        p.history.push({ x: p.x, y: p.y });
      }

      let acc = 0;
      let cutIdx = 0;
      for (let j = p.history.length - 1; j > 0; j--) {
        acc += Math.hypot(
          p.history[j].x - p.history[j - 1].x,
          p.history[j].y - p.history[j - 1].y
        );
        if (acc > TRAIL_LEN) {
          cutIdx = j - 1;
          break;
        }
      }
      if (cutIdx > 0) {
        p.history.splice(0, cutIdx);
      }
    }

    for (let i = pings.length - 1; i >= 0; i--) {
      pings[i].r += dt * 10;
      pings[i].alpha -= dt * 0.24;
      if (pings[i].alpha <= 0.005) pings.splice(i, 1);
    }
  }

  function render() {
    scrollY = window.scrollY || 0;
    drawWorldGrid();

    if (reducedMotion.matches) return;

    const minVisY = scrollY - TRAIL_LEN - CELL;
    const maxVisY = scrollY + viewH + TRAIL_LEN + CELL;

    // Draw corner pings in scrolled document space
    for (const ping of pings) {
      if (ping.y < minVisY || ping.y > maxVisY) continue;
      const [r, g, b] = palette.colors[ping.colorIdx];
      ctx.beginPath();
      ctx.arc(ping.x + 0.5, ping.y - scrollY + 0.5, ping.r, 0, Math.PI * 2);
      ctx.strokeStyle = `rgba(${r}, ${g}, ${b}, ${ping.alpha.toFixed(3)})`;
      ctx.lineWidth = 1;
      ctx.stroke();
    }

    // Draw moving dots & fading trails in scrolled document space
    for (const p of particles) {
      if (p.y < minVisY || p.y > maxVisY) continue;
      const [r, g, b] = palette.colors[p.colorIdx];
      const pts = p.history;
      if (pts.length >= 2) {
        ctx.lineCap = "round";
        ctx.lineJoin = "round";
        ctx.lineWidth = 1.4;

        for (let i = 1; i < pts.length; i++) {
          const frac = i / (pts.length - 1);
          const alpha = (frac * frac * palette.trailAlpha).toFixed(3);
          ctx.beginPath();
          ctx.strokeStyle = `rgba(${r}, ${g}, ${b}, ${alpha})`;
          ctx.moveTo(pts[i - 1].x + 0.5, pts[i - 1].y - scrollY + 0.5);
          ctx.lineTo(pts[i].x + 0.5, pts[i].y - scrollY + 0.5);
          ctx.stroke();
        }
      }

      ctx.beginPath();
      ctx.fillStyle = `rgba(${r}, ${g}, ${b}, ${palette.headAlpha})`;
      ctx.arc(p.x + 0.5, p.y - scrollY + 0.5, 2.1, 0, Math.PI * 2);
      ctx.fill();
    }
  }

  function loop(ts) {
    if (document.visibilityState !== "visible" || reducedMotion.matches) {
      lastTs = 0;
      rafId = 0;
      return;
    }
    const dt = lastTs ? Math.min(0.05, (ts - lastTs) / 1000) : 0.016;
    lastTs = ts;
    step(dt);
    render();
    rafId = requestAnimationFrame(loop);
  }

  function start() {
    if (reducedMotion.matches) {
      render();
      return;
    }
    if (!rafId && document.visibilityState === "visible") {
      lastTs = 0;
      rafId = requestAnimationFrame(loop);
    }
  }

  function onScroll() {
    scrollY = window.scrollY || 0;
    if (!rafId) render();
  }

  function onVisibility() {
    if (document.visibilityState === "visible") start();
    else if (rafId) {
      cancelAnimationFrame(rafId);
      rafId = 0;
    }
  }

  // Keep docH in sync when dynamic content/tabs change page height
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

  window.addEventListener("resize", resize, { passive: true });
  window.addEventListener("scroll", onScroll, { passive: true });
  document.addEventListener("visibilitychange", onVisibility);
  reducedMotion.addEventListener("change", () => {
    if (reducedMotion.matches) {
      if (rafId) cancelAnimationFrame(rafId);
      rafId = 0;
      render();
    } else {
      start();
    }
  });

  const stopThemeWatch = watch(
    () => props.theme,
    (next) => {
      palette = createThemePalette(next);
      if (!rafId) render();
    }
  );

  stopFn = () => {
    stopThemeWatch();
    if (rafId) cancelAnimationFrame(rafId);
    window.removeEventListener("resize", resize);
    window.removeEventListener("scroll", onScroll);
    document.removeEventListener("visibilitychange", onVisibility);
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
    <div class="telemetry-vignette"></div>
  </div>
</template>
