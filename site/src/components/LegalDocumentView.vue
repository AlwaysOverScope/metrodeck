<script setup>
import { computed } from "vue";
import { PRIVACY_POLICY, TERMS_OF_SERVICE } from "../data/legal.js";

const props = defineProps({
  docType: {
    type: String,
    required: true,
    validator: (v) => v === "privacy" || v === "terms",
  },
});

const emit = defineEmits(["navigate"]);

const doc = computed(() =>
  props.docType === "terms" ? TERMS_OF_SERVICE : PRIVACY_POLICY
);

const otherPath = computed(() =>
  props.docType === "terms" ? "/privacy" : "/terms"
);
const otherLabel = computed(() =>
  props.docType === "terms" ? "Privacy Policy" : "Terms of Service"
);

// Tokenize inline https:// URLs and email addresses into safe clickable segments (no v-html!)
const TOKEN_RE = /(https?:\/\/[^\s)>,;]+|[a-zA-Z0-9._%+-]+@[a-zA-Z0-9.-]+\.[a-zA-Z]{2,})/g;

function tokenizeText(raw) {
  const parts = [];
  let lastIndex = 0;
  TOKEN_RE.lastIndex = 0;
  let match;
  while ((match = TOKEN_RE.exec(raw)) !== null) {
    if (match.index > lastIndex) {
      parts.push({ type: "text", value: raw.slice(lastIndex, match.index) });
    }
    let token = match[0];
    let trailing = "";
    while (token.endsWith(".") || token.endsWith(",") || token.endsWith(";")) {
      trailing = token.slice(-1) + trailing;
      token = token.slice(0, -1);
    }
    if (token.startsWith("http://") || token.startsWith("https://")) {
      const isInternal =
        token === "https://metrodeck.app/privacy" ||
        token === "https://metrodeck.app/terms";
      parts.push({
        type: "link",
        label: token,
        href: isInternal ? new URL(token).pathname : token,
        external: !isInternal,
      });
    } else {
      parts.push({
        type: "link",
        label: token,
        href: `mailto:${token}`,
        external: false,
      });
    }
    if (trailing) {
      parts.push({ type: "text", value: trailing });
    }
    lastIndex = TOKEN_RE.lastIndex;
  }
  if (lastIndex < raw.length) {
    parts.push({ type: "text", value: raw.slice(lastIndex) });
  }
  return parts;
}

function handleInternalLink(event, href) {
  if (href === "/" || href === "/privacy" || href === "/terms") {
    event.preventDefault();
    emit("navigate", href);
  }
}
</script>

<template>
  <article class="legal-page">
    <div class="container legal-container">
      <div class="legal-topbar">
        <a href="/" class="legal-back" @click="handleInternalLink($event, '/')">
          <svg
            width="14"
            height="14"
            viewBox="0 0 24 24"
            fill="none"
            stroke="currentColor"
            stroke-width="2"
            stroke-linecap="round"
            stroke-linejoin="round"
            aria-hidden="true"
          >
            <line x1="19" y1="12" x2="5" y2="12" />
            <polyline points="12 19 5 12 12 5" />
          </svg>
          <span>Back to MetroDeck</span>
        </a>

        <nav class="legal-tabs" aria-label="Legal documents">
          <a
            href="/privacy"
            class="legal-tab"
            :class="{ 'legal-tab--active': docType === 'privacy' }"
            @click="handleInternalLink($event, '/privacy')"
          >
            Privacy Policy
          </a>
          <a
            href="/terms"
            class="legal-tab"
            :class="{ 'legal-tab--active': docType === 'terms' }"
            @click="handleInternalLink($event, '/terms')"
          >
            Terms of Service
          </a>
        </nav>
      </div>

      <header class="legal-header">
        <div class="legal-kicker mono">LEGAL &middot; EFFECTIVE {{ doc.effectiveDate.toUpperCase() }}</div>
        <h1 class="display legal-title">{{ doc.title }}</h1>
        <p class="legal-subtitle">
          <template v-for="(seg, idx) in tokenizeText(doc.subtitle)" :key="idx">
            <a
              v-if="seg.type === 'link'"
              :href="seg.href"
              :target="seg.external ? '_blank' : undefined"
              :rel="seg.external ? 'noopener noreferrer' : undefined"
              class="legal-inline-link"
              @click="!seg.external ? handleInternalLink($event, seg.href) : undefined"
            >{{ seg.label }}</a>
            <template v-else>{{ seg.value }}</template>
          </template>
        </p>

        <div class="legal-summary-grid">
          <div v-for="card in doc.summaryCards" :key="card.label" class="legal-summary-card">
            <div class="legal-summary-label mono">{{ card.label }}</div>
            <div class="legal-summary-value">{{ card.value }}</div>
            <p class="legal-summary-detail">{{ card.detail }}</p>
          </div>
        </div>
      </header>

      <div class="legal-body">
        <section
          v-for="section in doc.sections"
          :id="section.id"
          :key="section.id"
          class="legal-section"
        >
          <h2 class="legal-h2">{{ section.heading }}</h2>

          <div v-if="section.callout" class="legal-callout" role="note">
            <div class="legal-callout-title mono">{{ section.callout.title }}</div>
            <p class="legal-callout-text">
              {{ section.callout.text.split(section.callout.linkLabel)[0] }}<a
                :href="section.callout.linkUrl"
                target="_blank"
                rel="noopener noreferrer"
                class="legal-inline-link"
              >{{ section.callout.linkLabel }}</a>{{ section.callout.text.split(section.callout.linkLabel)[1] || "" }}
            </p>
          </div>

          <p v-for="(para, pIdx) in section.paragraphs" :key="`p-${pIdx}`" class="legal-p">
            <template v-for="(seg, sIdx) in tokenizeText(para)" :key="sIdx">
              <a
                v-if="seg.type === 'link'"
                :href="seg.href"
                :target="seg.external ? '_blank' : undefined"
                :rel="seg.external ? 'noopener noreferrer' : undefined"
                class="legal-inline-link"
                @click="!seg.external ? handleInternalLink($event, seg.href) : undefined"
              >{{ seg.label }}</a>
              <template v-else>{{ seg.value }}</template>
            </template>
          </p>

          <ul v-if="section.bullets && section.bullets.length" class="legal-list">
            <li v-for="(item, bIdx) in section.bullets" :key="`b-${bIdx}`">
              <template v-for="(seg, sIdx) in tokenizeText(item)" :key="sIdx">
                <a
                  v-if="seg.type === 'link'"
                  :href="seg.href"
                  :target="seg.external ? '_blank' : undefined"
                  :rel="seg.external ? 'noopener noreferrer' : undefined"
                  class="legal-inline-link"
                  @click="!seg.external ? handleInternalLink($event, seg.href) : undefined"
                >{{ seg.label }}</a>
                <template v-else>{{ seg.value }}</template>
              </template>
            </li>
          </ul>

          <p
            v-for="(para, aIdx) in section.afterParagraphs || []"
            :key="`a-${aIdx}`"
            class="legal-p"
          >
            <template v-for="(seg, sIdx) in tokenizeText(para)" :key="sIdx">
              <a
                v-if="seg.type === 'link'"
                :href="seg.href"
                :target="seg.external ? '_blank' : undefined"
                :rel="seg.external ? 'noopener noreferrer' : undefined"
                class="legal-inline-link"
                @click="!seg.external ? handleInternalLink($event, seg.href) : undefined"
              >{{ seg.label }}</a>
              <template v-else>{{ seg.value }}</template>
            </template>
          </p>
        </section>
      </div>

      <div class="legal-bottom-nav">
        <a href="/" class="btn btn-secondary" @click="handleInternalLink($event, '/')">
          Return to MetroDeck
        </a>
        <a
          :href="otherPath"
          class="btn btn-primary"
          @click="handleInternalLink($event, otherPath)"
        >
          Read {{ otherLabel }}
        </a>
      </div>
    </div>
  </article>
</template>
