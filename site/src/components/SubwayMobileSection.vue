<script setup>
import { ref, computed } from "vue";

// 'ready' | 'offline_queued' | 'ambiguous_retry' | 'verified_once'
const syncPhase = ref("ready");
const memoText = ref("November sprint — Net 15");

const statusBadge = computed(() => {
  if (syncPhase.value === "offline_queued") {
    return { cls: "pill--muted", label: "Offline · 1 queued" };
  }
  if (syncPhase.value === "ambiguous_retry") {
    return { cls: "pill--voice", label: "Verifying safely..." };
  }
  if (syncPhase.value === "verified_once") {
    return { cls: "pill--ok", label: "Sent once ✓" };
  }
  return { cls: "pill--ok", label: "Live" };
});

const buttonLabel = computed(() => {
  if (syncPhase.value === "offline_queued") return "Queued Offline — Tap to Reconnect";
  if (syncPhase.value === "ambiguous_retry") return "Confirming Delivery (No Duplicate)...";
  if (syncPhase.value === "verified_once") return "Sent Once Safely — Reset";
  return "Approve & Send ($4,250) →";
});

function handlePrimaryAction() {
  if (syncPhase.value === "ready") {
    syncPhase.value = "ambiguous_retry";
  } else if (syncPhase.value === "offline_queued" || syncPhase.value === "ambiguous_retry") {
    syncPhase.value = "verified_once";
  } else {
    syncPhase.value = "ready";
  }
}
</script>

<template>
  <section id="subway-mode" class="section">
    <div class="container">
      <div class="subway-grid">
        <div class="phone-bezel" role="region" aria-label="Interactive Android offline approval preview">
          <div class="phone-screen">
            <div class="phone-status">
              <span>&larr; Approval 1 of 3</span>
              <span id="phone-sync-pill" class="pill" :class="statusBadge.cls">
                {{ statusBadge.label }}
              </span>
            </div>

            <div class="phone-body">
              <div class="invoice-sheet" :class="{ 'is-verified': syncPhase === 'verified_once' }">
                <div class="mc-box-head">
                  <span class="pill pill--warn">INVOICE REVIEW</span>
                  <span class="mono" style="font-size: 10.5px; color: var(--ae-text-muted)">#1042</span>
                </div>

                <div>
                  <strong style="font-size: 14.5px; display: block">XYZ Corp &mdash; $4,250</strong>
                  <span style="font-size: 12px; color: var(--ae-text-secondary)">
                    Drafted by agy &middot; Contract A
                  </span>
                </div>

                <div class="invoice-table">
                  <div class="invoice-row"><span>Backend API (20h)</span><span>$3,500</span></div>
                  <div class="invoice-row"><span>Sync Hardening (5h)</span><span>$750</span></div>
                  <div class="invoice-row invoice-row--total"><span>Total</span><span>$4,250</span></div>
                </div>

                <div>
                  <label for="phone-memo" class="mc-kpi-label" style="display: block; margin-bottom: 4px">
                    Note
                  </label>
                  <input id="phone-memo" v-model="memoText" type="text" class="memo-input" />
                </div>

                <button
                  type="button"
                  id="phone-approve-btn"
                  class="slide-approve-btn"
                  :class="{
                    'is-ambiguous': syncPhase === 'ambiguous_retry',
                    'is-verified': syncPhase === 'verified_once',
                  }"
                  @click="handlePrimaryAction"
                >
                  {{ buttonLabel }}
                </button>
              </div>

              <div class="phone-sim-bar">
                <button type="button" class="mc-mini-btn mc-mini-btn--ghost" @click="syncPhase = 'offline_queued'">
                  Simulate Offline
                </button>
                <button type="button" class="mc-mini-btn mc-mini-btn--ghost" @click="syncPhase = 'ambiguous_retry'">
                  Simulate Drop
                </button>
              </div>
            </div>

            <div class="phone-bottom-nav" aria-hidden="true">
              <span>Home</span>
              <span class="is-active">Approvals</span>
              <span>Agents</span>
              <span>Projects</span>
              <span>Infra</span>
            </div>
          </div>
        </div>

        <div>
          <div class="section-head" style="margin-bottom: 0">
            <span class="overline">02 // SUBWAY-PROOF MOBILE</span>
            <h2>Approve from your phone. Even underground.</h2>
            <p>
              Lose signal on your commute? Your decisions save locally and sync cleanly the moment you reconnect.
            </p>
          </div>

          <div class="subway-steps">
            <div class="subway-step">
              <span class="subway-step-num">01</span>
              <div>
                <strong>Works with zero signal</strong>
                <p>Send prompts, create tasks, or approve invoices offline without losing a tap.</p>
              </div>
            </div>

            <div class="subway-step">
              <span class="subway-step-num">02</span>
              <div>
                <strong>Never double-sends</strong>
                <p>If signal drops mid-tap, retries are automatically deduplicated.</p>
              </div>
            </div>

            <div class="subway-step">
              <span class="subway-step-num">03</span>
              <div>
                <strong>Instant catch-up</strong>
                <p>Flushes queued actions and pulls missed updates in one fast roundtrip.</p>
              </div>
            </div>
          </div>
        </div>
      </div>
    </div>
  </section>
</template>
