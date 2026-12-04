<script setup>
import MissionControlPreview from "./MissionControlPreview.vue";
</script>

<template>
  <section class="hero">
    <div class="container hero-inner">
      <div class="hero-editorial">
        <div class="hero-copy">
          <div class="section-index" data-rise>
            <span class="dot dot--pulse" style="color: var(--ae-ok-fg)"></span>
            <span>OPEN-SOURCE &middot; SELF-HOSTED &middot; RUST</span>
          </div>

          <h1 class="hero-title display" data-rise style="--d: 60ms">
            Control your AI agents and homelab from one place.
          </h1>

          <p class="hero-sub" data-rise style="--d: 120ms">
            Run coding agents in locked-down sandboxes, monitor your servers and UPS, and approve real-world actions from your phone &mdash; even offline.
          </p>

          <div class="hero-cta-row" data-rise style="--d: 180ms">
            <a href="#quickstart" class="btn btn-primary btn-lg">
              <svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
                <polyline points="4 17 10 11 4 5" />
                <line x1="12" y1="19" x2="20" y2="19" />
              </svg>
              Get Started
            </a>
            <a href="#trust-boundary" class="btn btn-secondary btn-lg">
              How it stays safe
              <svg width="13" height="13" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
                <path d="M7 17L17 7M8 7h9v9" />
              </svg>
            </a>
          </div>
        </div>

        <!-- Glanceable Plain-English Summary Card -->
        <aside class="hero-spec-panel" data-rise style="--d: 220ms" aria-label="At a glance">
          <div class="spec-head">
            <span class="mono">AT A GLANCE</span>
            <span class="mono spec-bind">LOCAL-FIRST</span>
          </div>
          <dl class="spec-rows">
            <div class="spec-row">
              <dt>PERMISSIONS</dt>
              <dd class="spec-val--deny">Locked by default</dd>
            </div>
            <div class="spec-row">
              <dt>OFFLINE</dt>
              <dd class="spec-val--ok">Subway-proof sync</dd>
            </div>
            <div class="spec-row">
              <dt>AGENTS</dt>
              <dd class="spec-val--sky">Claude &middot; Codex &middot; AGY</dd>
            </div>
            <div class="spec-row">
              <dt>APP</dt>
              <dd>Desktop &middot; Android &middot; Web</dd>
            </div>
          </dl>
        </aside>
      </div>

      <div data-rise style="--d: 290ms">
        <MissionControlPreview />
      </div>
    </div>
  </section>
</template>
