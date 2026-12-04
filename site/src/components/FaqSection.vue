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
    </div>
  </section>
</template>
