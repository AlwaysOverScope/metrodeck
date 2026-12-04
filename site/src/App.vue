<script setup>
import { ref, watchEffect } from "vue";
import TelemetryGridCanvas from "./components/TelemetryGridCanvas.vue";
import NavBar from "./components/NavBar.vue";
import HeroSection from "./components/HeroSection.vue";
import TrustBoundarySection from "./components/TrustBoundarySection.vue";
import SubwayMobileSection from "./components/SubwayMobileSection.vue";
import ProvidersGrid from "./components/ProvidersGrid.vue";
import QuickstartSection from "./components/QuickstartSection.vue";
import CtaFooter from "./components/CtaFooter.vue";

const theme = ref("dark");

watchEffect(() => {
  document.documentElement.dataset.theme = theme.value;
});

function toggleTheme() {
  theme.value = theme.value === "dark" ? "light" : "dark";
}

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
      <HeroSection />
      <TrustBoundarySection />
      <SubwayMobileSection />
      <ProvidersGrid />
      <QuickstartSection :quickstart-snippet="QUICKSTART_SNIPPET" />
      <CtaFooter :quickstart-snippet="QUICKSTART_SNIPPET" />
    </main>
  </div>
</template>
