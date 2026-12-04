<script setup>
import { ref, computed, nextTick, onBeforeUnmount } from "vue";
import MetroDeckLogo from "./MetroDeckLogo.vue";

const SETUPS = [
  { id: 0, name: "Local", sub: "Your Computer" },
  { id: 1, name: "Machines", sub: "VMs & servers" },
  { id: 2, name: "Remote", sub: "Other workstations and Mobile" },
  { id: 3, name: "Teams", sub: "Shared notes, agents & VMs", soon: true },
];

const activeTier = ref(1); // 0 = Local only, 1 = VMs attached, 2 = VMs + Mobile, 3 = Teams (Coming soon)
const sectionRef = ref(null);
const stageRef = ref(null);
let stageHeightTimer = null;

const mobileAdded = computed(() => activeTier.value === 2);
const isEnterprise = computed(() => activeTier.value === 3);

function prefersReducedMotion() {
  return (
    typeof window !== "undefined" &&
    window.matchMedia?.("(prefers-reduced-motion: reduce)")?.matches
  );
}

const remoteVms = ref([
  {
    id: "render-farm",
    name: "Render Farm",
    connType: "Cloud VM",
    role: "Cloud agents",
    brand: "cloud",
    color: "#58B4FF",
    connected: true,
    baseY: 44,
  },
  {
    id: "homelab",
    name: "Homelab",
    connType: "Proxmox VM",
    role: "Sandboxed agents",
    brand: "proxmox",
    color: "#E57000",
    connected: true,
    baseY: 144,
  },
  {
    id: "second-machine",
    name: "Second Machine",
    connType: "Bare Metal",
    role: "Remote agents",
    brand: "machine",
    color: "#34D399",
    connected: false,
    baseY: 244,
  },
]);

const connectedCount = computed(() => remoteVms.value.filter((vm) => vm.connected).length);

async function selectTier(tierId) {
  if (activeTier.value === tierId) return;
  const prevTier = activeTier.value;
  const stage = stageRef.value;
  const reduceMotion = prefersReducedMotion();

  // Capture pre-transition geometry for FLIP & smooth container height interpolation
  const fromHeight = stage ? stage.getBoundingClientRect().height : 0;
  const captureRect = (sel) => stage?.querySelector(sel)?.getBoundingClientRect() || null;
  const stayedInDiagram = prevTier !== 3 && tierId !== 3;
  const beforeHost = stayedInDiagram ? captureRect(".infra-host-box") : null;
  const beforeRemote = stayedInDiagram ? captureRect(".infra-remote-wrap") : null;

  activeTier.value = tierId;

  if (tierId === 0) {
    for (const vm of remoteVms.value) vm.connected = false;
  } else if (tierId === 1 || tierId === 2) {
    if (connectedCount.value === 0) {
      remoteVms.value[0].connected = true;
      remoteVms.value[1].connected = true;
    }
  }

  await nextTick();
  if (reduceMotion || !stage || !stayedInDiagram) return;

  // 1. Smoothly animate stage height when toggling between Tier 0/1 and Tier 2
  if (stageHeightTimer) {
    clearTimeout(stageHeightTimer);
    stageHeightTimer = null;
  }
  stage.style.transition = "none";
  stage.style.height = "auto";
  const toHeight = stage.getBoundingClientRect().height;

  if (Math.abs(toHeight - fromHeight) > 2) {
    stage.style.height = `${fromHeight}px`;
    void stage.offsetHeight;
    stage.style.transition = "height 0.36s cubic-bezier(0.22, 1, 0.36, 1)";
    stage.style.height = `${toHeight}px`;
    stageHeightTimer = setTimeout(() => {
      stage.style.height = "";
      stage.style.transition = "";
      stageHeightTimer = null;
    }, 380);
  } else {
    stage.style.height = "";
    stage.style.transition = "";
  }

  // 2. FLIP persistent topology columns when toggling between Tiers 0/1 and Tier 2
  const flipEl = (sel, beforeRect) => {
    if (!beforeRect) return;
    const el = stage.querySelector(sel);
    if (!el || typeof el.animate !== "function") return;
    const afterRect = el.getBoundingClientRect();
    const dx = beforeRect.left - afterRect.left;
    const dy = beforeRect.top - afterRect.top;
    const sx = afterRect.width > 0 ? beforeRect.width / afterRect.width : 1;
    if (Math.abs(dx) < 1 && Math.abs(dy) < 1 && Math.abs(sx - 1) < 0.01) return;
    el.animate(
      [
        { transformOrigin: "top left", transform: `translate3d(${dx}px, ${dy}px, 0) scaleX(${sx})` },
        { transformOrigin: "top left", transform: "translate3d(0, 0, 0) scaleX(1)" },
      ],
      { duration: 340, easing: "cubic-bezier(0.22, 1, 0.36, 1)" }
    );
  };

  if (prevTier === 2 || tierId === 2) {
    flipEl(".infra-host-box", beforeHost);
    flipEl(".infra-remote-wrap", beforeRemote);

    // Gently fade bridges in after FLIP settles so curves never look detached mid-flight
    for (const bridge of stage.querySelectorAll(".infra-bridge-svg")) {
      if (typeof bridge.animate === "function") {
        bridge.animate(
          [
            { opacity: 0 },
            { opacity: 0, offset: 0.32 },
            { opacity: 1 },
          ],
          { duration: 360, easing: "ease-out" }
        );
      }
    }
  }
}

function onPanelBeforeLeave(el) {
  const stage = stageRef.value;
  if (!stage || prefersReducedMotion()) return;
  if (stageHeightTimer) {
    clearTimeout(stageHeightTimer);
    stageHeightTimer = null;
  }
  stage.style.transition = "none";
  stage.style.height = `${el.offsetHeight}px`;
}

function onPanelEnter(el) {
  const stage = stageRef.value;
  if (!stage || prefersReducedMotion()) return;
  const targetH = el.offsetHeight;
  void stage.offsetHeight;
  stage.style.transition = "height 0.3s cubic-bezier(0.22, 1, 0.36, 1)";
  stage.style.height = `${targetH}px`;
  if (stageHeightTimer) clearTimeout(stageHeightTimer);
  stageHeightTimer = setTimeout(() => {
    stage.style.height = "";
    stage.style.transition = "";
    stageHeightTimer = null;
  }, 340);
}

function onPanelAfterEnter() {
  const stage = stageRef.value;
  if (stageHeightTimer) {
    clearTimeout(stageHeightTimer);
    stageHeightTimer = null;
  }
  if (!stage) return;
  stage.style.height = "";
  stage.style.transition = "";
}

function toggleVm(id) {
  const vm = remoteVms.value.find((item) => item.id === id);
  if (!vm) return;
  vm.connected = !vm.connected;
  if (activeTier.value === 0 && vm.connected) {
    activeTier.value = 1;
  } else if (activeTier.value === 1 && connectedCount.value === 0) {
    activeTier.value = 0;
  }
}

function toggleAllVms() {
  const shouldConnect = connectedCount.value < remoteVms.value.length;
  for (const vm of remoteVms.value) {
    vm.connected = shouldConnect;
  }
  if (shouldConnect && activeTier.value === 0) {
    activeTier.value = 1;
  } else if (!shouldConnect && activeTier.value === 1) {
    activeTier.value = 0;
  }
}

// Exact 48px-grid-locked geometry:
// - Normal mode (11 | 3 | 11 = 25 cells, height 288px)
// - Mobile mode (4 | 2 | 8 | 3 | 8 = 25 cells, height 432px)
const bridgeHeight = computed(() => (mobileAdded.value ? 432 : 288));
const remoteShiftY = computed(() => (mobileAdded.value ? 72 : 0));

function computerCurve(baseY) {
  const ty = baseY + remoteShiftY.value;
  if (ty === 144) return "M 0 144 L 144 144";
  return `M 0 144 C 66 144, 78 ${ty}, 144 ${ty}`;
}

function mobileCurve(baseY) {
  const ty = baseY + remoteShiftY.value;
  return `M 0 384 C 68 384, 76 ${ty}, 144 ${ty}`;
}

onBeforeUnmount(() => {
  if (stageHeightTimer) {
    clearTimeout(stageHeightTimer);
    stageHeightTimer = null;
  }
});
</script>

<template>
  <section id="quickstart" ref="sectionRef" class="section">
    <div class="container">
      <div class="section-head">
        <h2>Self-hosted. Running in a minute.</h2>
      </div>

      <!-- Interactive Setup Switcher -->
      <div class="infra-tier-bar" role="tablist" aria-label="Choose self-hosted setup">
        <button
          v-for="t in SETUPS"
          :key="t.id"
          type="button"
          role="tab"
          :id="`infra-tier-btn-${t.id}`"
          class="infra-tier-btn"
          :class="{
            'is-active': activeTier === t.id,
            'is-enterprise': t.soon,
          }"
          :aria-selected="activeTier === t.id"
          @click="selectTier(t.id)"
        >
          <span class="infra-tier-top">
            <strong>{{ t.name }}</strong>
            <span v-if="t.soon" class="infra-tier-soon mono">Coming soon</span>
          </span>
          <span class="infra-tier-sub mono">{{ t.sub }}</span>
        </button>
      </div>

      <!-- Animated Stage for Setup Views -->
      <div ref="stageRef" class="infra-stage">
        <Transition
          name="infra-panel"
          mode="out-in"
          @before-leave="onPanelBeforeLeave"
          @enter="onPanelEnter"
          @after-enter="onPanelAfterEnter"
          @enter-cancelled="onPanelAfterEnter"
        >
          <!-- Teams Collaboration (Coming Soon) -->
          <div v-if="isEnterprise" key="enterprise" class="infra-ent-card" role="tabpanel" aria-label="Teams Collaboration">
            <div class="infra-ent-head">
              <div>
                <span class="infra-ent-kicker mono">TEAMS</span>
                <h3>Built for teams shipping together.</h3>
                <p>
                  Bring your whole team into one shared workspace &mdash; co-write notes, hand off running agents, and
                  share VM access cleanly without passing around passwords or raw SSH keys.
                </p>
              </div>
              <span class="pill pill--warn mono">Coming soon</span>
            </div>

            <div class="infra-ent-grid">
              <div class="infra-ent-item">
                <strong>Collaborate on Notes Together</strong>
                <span>Work in shared Spec Notepads in real time, then highlight any task to send it straight to a team agent.</span>
              </div>
              <div class="infra-ent-item">
                <strong>Share VM Access Cleanly</strong>
                <span>Give teammates access to the right cloud VMs and dev boxes in one click &mdash; no shared logins or messy key rotation.</span>
              </div>
              <div class="infra-ent-item">
                <strong>Hand Off Live Agent Sessions</strong>
                <span>Jump into a teammate&rsquo;s running session to review progress, steer an agent, or pick up right where they left off.</span>
              </div>
              <div class="infra-ent-item">
                <strong>Effortless Team Onboarding</strong>
                <span>Sign in with your company SSO and keep projects, approvals, and secrets cleanly organized for every squad.</span>
              </div>
            </div>
          </div>

          <!-- Tiers 0, 1, 2: Grid-Aligned Self-Hosted Topology (25 × 48px = 1200px) -->
          <div
            v-else
            key="topology"
            class="infra-diagram"
            :class="{
              'is-mobile-mode': mobileAdded,
              'is-tier0': activeTier === 0,
            }"
            role="tabpanel"
            aria-label="MetroDeck self-hosted local, Data Sync, mobile, and remote machine infrastructure diagram"
          >
        <!-- Optional Left Area Headers (appear in Tier 2) -->
        <div v-if="mobileAdded" class="infra-col-head infra-col-head--sync">
          <span class="infra-col-label">
            <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" aria-hidden="true">
              <path d="M21 12a9 9 0 0 0-15.5-6.3L3 8" />
              <path d="M3 3v5h5" />
              <path d="M3 12a9 9 0 0 0 15.5 6.3L21 16" />
              <path d="M16 16h5v5" />
            </svg>
            Data Sync
          </span>
        </div>
        <div v-if="mobileAdded" class="infra-col-head infra-col-head--bridge" aria-hidden="true">
          <span class="infra-col-sub mono">PAIR</span>
        </div>

        <!-- Core Headers -->
        <div class="infra-col-head infra-col-head--computer" :class="{ 'is-dimmed': mobileAdded }">
          <span class="infra-col-label">
            <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" aria-hidden="true">
              <rect x="3" y="4" width="18" height="12" rx="2" />
              <path d="M2 20h20" />
            </svg>
            Your Computer
          </span>
          <span v-if="mobileAdded" class="pill pill--muted">Sleeping</span>
        </div>

        <div class="infra-col-head infra-col-head--bridge" aria-hidden="true">
          <span class="infra-col-sub mono">NETWORK / VPN</span>
        </div>

        <div class="infra-col-head infra-col-head--remote" :class="{ 'is-dimmed': activeTier === 0 }">
          <span class="infra-col-label">
            <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" aria-hidden="true">
              <rect x="3" y="4" width="18" height="6" rx="1.5" />
              <rect x="3" y="14" width="18" height="6" rx="1.5" />
              <circle cx="7" cy="7" r="1" fill="currentColor" stroke="none" />
              <circle cx="7" cy="17" r="1" fill="currentColor" stroke="none" />
            </svg>
            Other Machines
          </span>
        </div>

        <!-- Extra Left Area: Data Sync + Left Pairing Bridge (Tier 2) -->
        <div v-if="mobileAdded" class="infra-datasync-wrap">
          <div class="infra-datasync-card">
            <div class="infra-datasync-head">
              <span class="infra-icon infra-icon--sync" aria-hidden="true">
                <svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round">
                  <path d="M21 12a9 9 0 0 0-15.5-6.3L3 8" />
                  <path d="M3 3v5h5" />
                  <path d="M3 12a9 9 0 0 0 15.5 6.3L21 16" />
                  <path d="M16 16h5v5" />
                </svg>
              </span>
              <strong>Data Sync</strong>
            </div>

            <div class="infra-conn-pills mono">
              <span class="infra-conn-pill"><i style="background:#8B7DFF"></i>Projects</span>
              <span class="infra-conn-pill"><i style="background:#58B4FF"></i>Machines</span>
              <span class="infra-conn-pill"><i style="background:#34D399"></i>Secrets</span>
            </div>

            <span class="infra-datasync-port" aria-hidden="true"></span>
          </div>
        </div>

        <div v-if="mobileAdded" class="infra-bridge infra-bridge--left" aria-hidden="true">
          <svg class="infra-bridge-svg" viewBox="0 0 96 432" preserveAspectRatio="none">
            <path
              d="M 0 216 C 48 216, 48 144, 96 144"
              class="infra-curve is-dimmed"
              fill="none"
              vector-effect="non-scaling-stroke"
            />
            <path
              d="M 0 216 C 48 216, 48 384, 96 384"
              class="infra-curve is-connected"
              style="--curve-color: #34D399"
              fill="none"
              vector-effect="non-scaling-stroke"
            />
          </svg>
          <span class="infra-mobile-connector infra-mobile-connector--sync mono">E2EE Sync</span>
        </div>

        <!-- Center-Left Stack: Your Computer (top) + Your Phone (bottom in Tier 2) -->
        <div class="infra-left-stack">
          <div class="infra-host-box" :class="{ 'is-dimmed': mobileAdded }">
            <span v-if="mobileAdded" class="infra-host-left-port" aria-hidden="true"></span>
            <span
              class="infra-port-dot"
              :class="{ 'is-active': connectedCount > 0 && !mobileAdded }"
              aria-hidden="true"
            ></span>

            <div class="infra-node infra-node--app">
              <div class="infra-node-main">
                <MetroDeckLogo :size="20" />
                <div>
                  <strong>MetroDeck App</strong>
                  <span class="mono">Desktop App</span>
                </div>
              </div>
              <span class="infra-tag mono">App</span>
            </div>

            <div class="infra-internal-link" aria-hidden="true">
              <span class="infra-vline"></span>
            </div>

            <div class="infra-node infra-node--agents">
              <div class="infra-node-main">
                <span class="infra-icon infra-icon--local" aria-hidden="true">
                  <svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9">
                    <polyline points="4 17 10 11 4 5" />
                    <line x1="12" y1="19" x2="20" y2="19" />
                  </svg>
                </span>
                <div>
                  <strong>Local Agents</strong>
                  <div class="infra-agent-chips">
                    <span class="infra-chip"><i style="background:#E07A57"></i>Claude</span>
                    <span class="infra-chip"><i style="background:#10A37F"></i>Codex</span>
                    <span class="infra-chip"><i style="background:#58B4FF"></i>Antigravity</span>
                  </div>
                </div>
              </div>
              <span class="infra-tag mono">LOCAL</span>
            </div>
          </div>

          <template v-if="mobileAdded">
            <div class="infra-col-head infra-phone-head">
              <span class="infra-col-label">
                <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
                  <rect x="6" y="2" width="12" height="20" rx="2.5" />
                  <line x1="11" y1="18" x2="13" y2="18" />
                </svg>
                Your Phone
              </span>
              <span class="pill pill--ok">Paired</span>
            </div>

            <div class="infra-mobile-card">
              <span class="infra-mobile-left-port" aria-hidden="true"></span>
              <span class="infra-mobile-right-port" aria-hidden="true"></span>

              <div class="infra-node infra-node--app">
                <div class="infra-node-main">
                  <MetroDeckLogo :size="20" />
                  <div>
                    <strong>MetroDeck App</strong>
                    <span class="mono">Mobile App</span>
                  </div>
                </div>
                <span class="infra-tag mono">App</span>
              </div>
            </div>
          </template>
        </div>

        <!-- Right Bridge: Network / VPN lines into Other Machines -->
        <div class="infra-bridge infra-bridge--right" aria-hidden="true">
          <svg
            class="infra-bridge-svg"
            :viewBox="`0 0 144 ${bridgeHeight}`"
            preserveAspectRatio="none"
          >
            <g v-for="vm in remoteVms" :key="`pc-${vm.id}`">
              <path
                :d="computerCurve(vm.baseY)"
                class="infra-curve"
                :class="{
                  'is-connected': vm.connected && !mobileAdded,
                  'is-dimmed': mobileAdded,
                }"
                :style="{ '--curve-color': vm.color }"
                fill="none"
                vector-effect="non-scaling-stroke"
              />
            </g>

            <template v-if="mobileAdded">
              <g v-for="vm in remoteVms" :key="`mob-${vm.id}`">
                <path
                  :d="mobileCurve(vm.baseY)"
                  class="infra-curve"
                  :class="{ 'is-connected': vm.connected }"
                  :style="{ '--curve-color': vm.color }"
                  fill="none"
                  vector-effect="non-scaling-stroke"
                />
              </g>
            </template>
          </svg>

          <!-- Only render link counter when >= 1 machine is connected -->
          <Transition name="infra-pill">
            <span
              v-if="connectedCount > 0"
              class="infra-bridge-pill mono"
              :class="{ 'infra-bridge-pill--sync': mobileAdded }"
            >
              <span class="infra-pill-prefix">VPN · </span>{{ connectedCount }} linked
            </span>
          </Transition>
        </div>

        <!-- Right Column: Other Machines -->
        <div class="infra-remote-wrap" :class="{ 'is-centered-between': mobileAdded }">
          <div class="infra-remote-col">
            <button
              v-for="vm in remoteVms"
              :key="vm.id"
              type="button"
              class="infra-vm-card"
              :class="{ 'is-connected': vm.connected }"
              :style="{ '--vm-accent': vm.color }"
              :aria-pressed="vm.connected"
              @click="toggleVm(vm.id)"
            >
              <span class="infra-vm-port" aria-hidden="true"></span>

              <span class="infra-vm-icon" :class="`infra-vm-icon--${vm.brand}`" aria-hidden="true">
                <svg v-if="vm.brand === 'cloud'" width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round">
                  <path d="M17.5 19H9a5 5 0 1 1 .9-9.9A6 6 0 0 1 21 11.5a4.5 4.5 0 0 1-3.5 7.5Z" />
                </svg>
                <svg v-else-if="vm.brand === 'proxmox'" width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.1" stroke-linecap="round" stroke-linejoin="round">
                  <path d="M5 7l5 5-5 5" />
                  <path d="M19 7l-5 5 5 5" />
                </svg>
                <svg v-else width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round">
                  <rect x="4" y="3" width="16" height="18" rx="2" />
                  <line x1="8" y1="7" x2="16" y2="7" />
                  <line x1="8" y1="11" x2="16" y2="11" />
                  <circle cx="12" cy="16.5" r="1" fill="currentColor" stroke="none" />
                </svg>
              </span>

              <div class="infra-vm-body">
                <div class="infra-vm-top">
                  <strong>{{ vm.name }}</strong>
                  <span class="infra-vm-state mono" :class="{ 'is-on': vm.connected }">
                    {{ vm.connected ? "Connected" : "Add +" }}
                  </span>
                </div>
                <div class="infra-vm-badges mono">
                  <span class="infra-type-badge" :style="{ '--badge-dot': vm.color }">
                    <i></i>{{ vm.connType }}
                  </span>
                  <span class="infra-vm-agents-pill">
                    <span class="infra-agent-dots" aria-hidden="true">
                      <i style="background:#E07A57"></i>
                      <i style="background:#10A37F"></i>
                      <i style="background:#58B4FF"></i>
                    </span>
                    {{ vm.role }}
                  </span>
                </div>
              </div>
            </button>
          </div>
        </div>
      </div>
        </Transition>
      </div>
    </div>
  </section>
</template>
