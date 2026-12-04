<script setup>
import { computed, onMounted, onUnmounted, ref, watchEffect } from "vue";
import TelemetryGridCanvas from "./components/TelemetryGridCanvas.vue";
import NavBar from "./components/NavBar.vue";
import HeroSection from "./components/HeroSection.vue";
import TrustBoundarySection from "./components/TrustBoundarySection.vue";
import SubwayMobileSection from "./components/SubwayMobileSection.vue";
import ProvidersGrid from "./components/ProvidersGrid.vue";
import QuickstartSection from "./components/QuickstartSection.vue";
import CtaFooter from "./components/CtaFooter.vue";
import LegalDocumentView from "./components/LegalDocumentView.vue";
import { PRIVACY_POLICY, TERMS_OF_SERVICE } from "./data/legal.js";

const theme = ref("dark");

watchEffect(() => {
  if (typeof document !== "undefined") {
    document.documentElement.dataset.theme = theme.value;
  }
});

function toggleTheme() {
  theme.value = theme.value === "dark" ? "light" : "dark";
}

function normalizePath(raw) {
  const clean = (raw || "/").split("?")[0].split("#")[0].replace(/\/+$/, "") || "/";
  if (clean === "/privacy" || clean === "/privacy-policy") return "/privacy";
  if (clean === "/terms" || clean === "/terms-of-service" || clean === "/tos") return "/terms";
  return "/";
}

const currentPath = ref(
  normalizePath(typeof window !== "undefined" ? window.location.pathname : "/")
);

const legalDocType = computed(() => {
  if (currentPath.value === "/privacy") return "privacy";
  if (currentPath.value === "/terms") return "terms";
  return null;
});

function syncDocumentTitle() {
  if (typeof document === "undefined") return;
  if (legalDocType.value === "privacy") {
    document.title = PRIVACY_POLICY.metaTitle;
  } else if (legalDocType.value === "terms") {
    document.title = TERMS_OF_SERVICE.metaTitle;
  } else {
    document.title = "MetroDeck | Self-Hosted Control Plane for AI Agents & Homelabs";
  }
}

function navigateTo(targetPath) {
  const next = normalizePath(targetPath);
  if (typeof window !== "undefined" && window.location.pathname !== next) {
    window.history.pushState({}, "", next);
  }
  currentPath.value = next;
  syncDocumentTitle();
  if (typeof window !== "undefined") {
    window.scrollTo({ top: 0, behavior: "auto" });
  }
}

function handlePopState() {
  if (typeof window === "undefined") return;
  currentPath.value = normalizePath(window.location.pathname);
  syncDocumentTitle();
}

onMounted(() => {
  syncDocumentTitle();
  window.addEventListener("popstate", handlePopState);
});

onUnmounted(() => {
  window.removeEventListener("popstate", handlePopState);
});

const QUICKSTART_SNIPPET = `cargo test
cargo run --bin metrodeck-daemon -- --config configs/metrodeck.example.toml
cargo run --bin metrodeck -- --offline project-create "Contract A" --category contract
cargo run --bin metrodeck -- sync`;
</script>

<template>
  <div class="page">
    <TelemetryGridCanvas :theme="theme" />
    <NavBar :theme="theme" @toggle-theme="toggleTheme" />
    <main id="top" class="main">
      <template v-if="legalDocType">
        <LegalDocumentView :doc-type="legalDocType" @navigate="navigateTo" />
        <CtaFooter :quickstart-snippet="QUICKSTART_SNIPPET" :hide-cta="true" @navigate="navigateTo" />
      </template>
      <template v-else>
        <HeroSection />
        <TrustBoundarySection />
        <SubwayMobileSection />
        <ProvidersGrid />
        <QuickstartSection :quickstart-snippet="QUICKSTART_SNIPPET" />
        <CtaFooter :quickstart-snippet="QUICKSTART_SNIPPET" @navigate="navigateTo" />
      </template>
    </main>
  </div>
</template>
