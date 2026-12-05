<script setup>
import { FAQ_ITEMS } from "../data/faq.js";
</script>

<template>
  <section id="faq" class="section" aria-labelledby="faq-heading">
    <div class="container">
      <div class="section-head">
        <h2 id="faq-heading">Quick answers.</h2>
      </div>

      <div class="faq-list">
        <details v-for="item in FAQ_ITEMS" :key="item.q" class="faq-item">
          <summary class="faq-summary">
            <span>{{ item.q }}</span>
            <svg class="faq-chevron" width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
              <path d="M6 9l6 6 6-6" />
            </svg>
          </summary>
          <p class="faq-answer">{{ item.a }}</p>
        </details>
      </div>

      <!-- Developer Note -->
      <aside class="dev-story-card" aria-labelledby="dev-story-heading">
        <div class="dev-story-head">
          <span class="dev-story-kicker mono">FROM THE DEVELOPER</span>
          <h3 id="dev-story-heading">Why I built MetroDeck.</h3>
        </div>

        <blockquote class="dev-story-quote">
          <p>
            &ldquo;I kept running into the same frustrations with existing dev tools. I could never find the
            right flow without piling on more apps and management overhead just to keep everything working properly.
            MetroDeck is the culmination of years of agentic programming experience (back when agents were bad). It started with my
            original
            <a
              href="https://github.com/Sorrer/ClawTree"
              target="_blank"
              rel="noopener noreferrer"
              class="dev-story-link"
            >ClawTree</a>
            tool, which I built after spending way too much time suffering through juggling Claude Code tabs around.
            As my workflow outgrew it, I needed an ADE powerful enough to cover my day-to-day, yet as
            flexible and expandable as VS Code.&rdquo;
          </p>
        </blockquote>
      </aside>
    </div>
  </section>
</template>
