<script setup>
import { ref, computed, onMounted, onUnmounted } from "vue";

const syncPhase = ref("station"); // station | choppy | tunnel

const sectionRef = ref(null);
const BAR_COUNT = 54;
const WHEEL_FRAMES = ["|", "\\", "-", "/"]; // Counter-clockwise spin matching leftward train motion
const wheelStep = ref(0);
const wheelSpoke = computed(() => WHEEL_FRAMES[wheelStep.value % WHEEL_FRAMES.length]);
let tickCounter = 0;
let intervalId = 0;
let io = null;
let isInView = false;

function sampleForPhase(phase, step) {
  if (phase === "tunnel") {
    // Dead-zone tunnel: mostly flat 1s with rare faint blip
    const level = step % 11 === 0 ? 2 : 1;
    return { level, tone: "tunnel" };
  }
  if (phase === "choppy") {
    // Choppy subway signal: erratic drops to 1 mixed with brief spikes
    const pattern = [1, 5, 1, 1, 3, 1, 6, 1, 1, 2, 1, 4, 1, 1];
    return { level: pattern[step % pattern.length], tone: "choppy" };
  }
  // Station: strong steady live signal
  const pattern = [6, 7, 8, 7, 7, 8, 6, 8];
  return { level: pattern[step % pattern.length], tone: "station" };
}

// Deterministic SSR-safe initial time-series buffer
const trackBars = ref(
  Array.from({ length: BAR_COUNT }, (_, idx) => sampleForPhase("station", idx))
);

function setPhase(nextPhase) {
  syncPhase.value = nextPhase;
  tickCounter += 1;
  const next = sampleForPhase(syncPhase.value, tickCounter);
  trackBars.value = [next, ...trackBars.value.slice(0, BAR_COUNT - 1)];
}

let wakeTimer = 0;

function stopLoop() {
  if (wakeTimer) {
    window.clearTimeout(wakeTimer);
    wakeTimer = 0;
  }
  if (intervalId) {
    window.clearInterval(intervalId);
    intervalId = 0;
  }
}

function startInterval() {
  if (intervalId) return;
  intervalId = window.setInterval(() => {
    tickCounter += 1;
    wheelStep.value = tickCounter;
    const next = sampleForPhase(syncPhase.value, tickCounter);
    // New samples enter from the LEFT (ahead of the left-facing train) and flow RIGHT underneath the wheels
    trackBars.value = [next, ...trackBars.value.slice(0, BAR_COUNT - 1)];
  }, 105);
}

function syncLoop() {
  if (typeof window === "undefined") return;
  if (window.matchMedia?.("(prefers-reduced-motion: reduce)").matches) {
    stopLoop();
    return;
  }
  const shouldRun = isInView && document.visibilityState === "visible";
  if (shouldRun && !intervalId && !wakeTimer) {
    wakeTimer = window.setTimeout(() => {
      wakeTimer = 0;
      if (isInView && document.visibilityState === "visible") {
        startInterval();
      }
    }, 180);
  } else if (!shouldRun) {
    stopLoop();
  }
}

onMounted(() => {
  document.addEventListener("visibilitychange", syncLoop);
  if (typeof IntersectionObserver !== "undefined" && sectionRef.value) {
    io = new IntersectionObserver(
      (entries) => {
        isInView = Boolean(entries[0]?.isIntersecting);
        syncLoop();
      },
      { rootMargin: "120px 0px" }
    );
    io.observe(sectionRef.value);
  } else {
    isInView = true;
    syncLoop();
  }
});

onUnmounted(() => {
  stopLoop();
  io?.disconnect();
  io = null;
  document.removeEventListener("visibilitychange", syncLoop);
});

const signalLabel = computed(() => {
  if (syncPhase.value === "tunnel") return "TUNNEL";
  if (syncPhase.value === "choppy") return "CHOPPY";
  return "STATION";
});

const phoneStatus = computed(() => {
  if (syncPhase.value === "tunnel") {
    return {
      title: "Offline",
      sub: "Queued locally",
      dotCls: "is-warn",
    };
  }
  if (syncPhase.value === "choppy") {
    return {
      title: "Retrying",
      sub: "Safe retry",
      dotCls: "is-voice",
    };
  }
  return {
    title: "Connected",
    sub: "Live sync",
    dotCls: "is-ok",
  };
});
</script>

<template>
  <section id="subway-mode" ref="sectionRef" class="section">
    <div class="container">
      <div class="subway-grid">
        <!-- Interactive ASCII NYC Subway Train with Minimal Status Phone + Live Time-Series Signal Track -->
        <div
          class="ascii-train-stage"
          :class="{
            'is-tunnel': syncPhase === 'tunnel',
            'is-choppy': syncPhase === 'choppy',
            'is-synced': syncPhase === 'station',
          }"
          role="region"
          aria-label="Interactive ASCII NYC subway train with live signal-bar time-series track"
        >
          <!-- Tunnel Ceiling Telemetry -->
          <div class="ascii-tunnel-bar mono" aria-hidden="true">
            <span class="ascii-tunnel-tag">M LINE</span>
            <span class="ascii-signal">{{ signalLabel }}</span>
          </div>

          <!-- Precision 88ch ASCII Subway Train (Car 1 + Coupler + Trailing Car 2 going offscreen) -->
          <div class="ascii-train-rig">
            <div class="ascii-headlight-beam" aria-hidden="true"></div>

            <pre class="ascii-art ascii-art--roof" aria-hidden="true">                  .-------------.         .-------------.                 .-------------.
             .____|  <span class="ascii-dim">=========</span>  |_________|  <span class="ascii-dim">=========</span>  |_____.     .____|  <span class="ascii-dim">=========</span>  |
           ./  <span class="ascii-badge">(M)</span>  METRODECK                                 |<span class="ascii-coupler">###</span>|  <span class="ascii-badge">(M)</span>  METRODECK     
         ./   .------.========================================|<span class="ascii-coupler">###</span>|======================</pre>

            <!-- Cabin Row: Angled Front Cab (22ch) + Clean Status Phone Window (32ch) + Rear Door + Coupler + Car 2 -->
            <div class="ascii-train-body">
              <pre class="ascii-cab" aria-hidden="true">        /   /|      ||
       /   / |      ||
      |<span class="ascii-headlight">(O)</span>|  |      ||
      |<span class="ascii-stripe">===</span>|  |______||
      |   |  |      ||
      |   |  |  <span class="ascii-dim">[]</span>  ||
      |   |  |      ||
      |___|__|______||</pre>

              <!-- Minimal Status Phone Shape Riding Inside the Window -->
              <div class="train-window">
                <div class="train-phone train-phone--minimal">
                  <div class="train-phone-notch" aria-hidden="true"></div>

                  <div class="train-phone-screen-body">
                    <span class="train-phone-orb" :class="phoneStatus.dotCls" aria-hidden="true"></span>
                    <strong class="train-phone-title">{{ phoneStatus.title }}</strong>
                    <span class="train-phone-sub mono">{{ phoneStatus.sub }}</span>
                  </div>

                  <div class="train-phone-homebar" aria-hidden="true"></div>
                </div>
              </div>

              <pre class="ascii-rear" aria-hidden="true">|.----.||<span class="ascii-coupler">###</span>||  .-------.  .-------
||    |||<span class="ascii-coupler">###</span>||  |       |  |       
|| <span class="ascii-dim">[]</span> |||<span class="ascii-coupler">###</span>||  |  <span class="ascii-dim">[ ]</span>  |  |  <span class="ascii-dim">[ ]</span>  
||    |||<span class="ascii-coupler">###</span>||  |       |  |       
||    |||<span class="ascii-coupler">###</span>||  '-------'  '-------
||    |||<span class="ascii-coupler">###</span>||_____________________
||    |||<span class="ascii-coupler">###</span>||                     
|'----'||<span class="ascii-coupler">###</span>||_____________________</pre>
            </div>

            <!-- Undercarriage, Rotating Steel Bogie Wheels & Trailing Car -->
            <pre class="ascii-art ascii-art--chassis" aria-hidden="true">      |==+-----------+=========================+-----------+==|<span class="ascii-coupler">###</span>|==+-----------+=====
      `-/| <span class="ascii-wheel-rim">.-.</span>   <span class="ascii-wheel-rim">.-.</span> |\_______________________/| <span class="ascii-wheel-rim">.-.</span>   <span class="ascii-wheel-rim">.-.</span> |\_<span class="ascii-coupler">===</span>_/| <span class="ascii-wheel-rim">.-.</span>   <span class="ascii-wheel-rim">.-.</span> |\____
        <span class="ascii-wheel">( <span class="ascii-spoke">{{ wheelSpoke }}</span> )=( <span class="ascii-spoke">{{ wheelSpoke }}</span> )</span>                             <span class="ascii-wheel">( <span class="ascii-spoke">{{ wheelSpoke }}</span> )=( <span class="ascii-spoke">{{ wheelSpoke }}</span> )</span>       <span class="ascii-wheel">( <span class="ascii-spoke">{{ wheelSpoke }}</span> )=( <span class="ascii-spoke">{{ wheelSpoke }}</span> )</span>      
         <span class="ascii-wheel-rim">`-'</span>   <span class="ascii-wheel-rim">`-'</span>                               <span class="ascii-wheel-rim">`-'</span>   <span class="ascii-wheel-rim">`-'</span>         <span class="ascii-wheel-rim">`-'</span>   <span class="ascii-wheel-rim">`-'</span>       </pre>
          </div>

          <!-- Live Flowing Time-Series Signal-Bar Train Track (new bars enter left, flow right under wheels) -->
          <div class="ts-track" aria-hidden="true">
            <span
              v-for="(bar, idx) in trackBars"
              :key="idx"
              class="ts-bar"
              :class="`ts-bar--${bar.tone}`"
              :style="{ height: `${bar.level * 2}px` }"
            ></span>
          </div>

          <!-- Interactive Train Signal Controls (3 distinct subway states) -->
          <div class="train-controls train-controls--3" role="tablist" aria-label="Simulate subway signal">
            <button
              type="button"
              role="tab"
              :aria-selected="syncPhase === 'station'"
              class="train-ctrl-btn train-ctrl-btn--station"
              :class="{ 'is-selected': syncPhase === 'station' }"
              @click="setPhase('station')"
            >
              <span class="train-ctrl-dot" aria-hidden="true"></span>
              Station
            </button>
            <button
              type="button"
              role="tab"
              :aria-selected="syncPhase === 'choppy'"
              class="train-ctrl-btn train-ctrl-btn--choppy"
              :class="{ 'is-selected': syncPhase === 'choppy' }"
              @click="setPhase('choppy')"
            >
              <span class="train-ctrl-dot" aria-hidden="true"></span>
              Choppy
            </button>
            <button
              type="button"
              role="tab"
              :aria-selected="syncPhase === 'tunnel'"
              class="train-ctrl-btn train-ctrl-btn--tunnel"
              :class="{ 'is-selected': syncPhase === 'tunnel' }"
              @click="setPhase('tunnel')"
            >
              <span class="train-ctrl-dot" aria-hidden="true"></span>
              Tunnel
            </button>
          </div>
        </div>

        <div class="subway-copy-col">
          <div class="section-head" style="margin-bottom: 20px">
            <h2>Develop on the go, with your phone.</h2>
          </div>

          <blockquote class="founder-note">
            <p>
              &ldquo;Commuting around NYC taught me that choppy subway signal breaks almost every dev tool.
              MetroDeck handles the tunnels cleanly, and lets you keep shipping half-asleep from bed
              (you might have an addiction).&rdquo;
            </p>
          </blockquote>

          <div class="subway-steps">
            <div class="subway-step">
              <strong>Built for choppy subway signal</strong>
            </div>
            <div class="subway-step">
              <strong>Keeps app state intact with no duplicate sends on retry</strong>
            </div>
            <div class="subway-step">
              <strong>Catches up cleanly the instant signal returns</strong>
            </div>
          </div>
        </div>
      </div>
    </div>
  </section>
</template>
