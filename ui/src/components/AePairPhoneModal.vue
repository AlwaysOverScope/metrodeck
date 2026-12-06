<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref, watch } from 'vue';
import QRCode from 'qrcode';
import { useAppStore } from '@/stores/app';
import { useSettingsStore } from '@/stores/settings';
import { collectInfraCandidates, isLocalhostUrl, isSafeBearerEndpoint } from '@/services/endpointRace';

const props = defineProps<{
  open: boolean;
}>();

const emit = defineEmits<{
  (e: 'close'): void;
}>();

const app = useAppStore();
const settings = useSettingsStore();

interface EndpointOption {
  label: string;
  url: string;
  kind: string;
}

const selectedUrl = ref('');
const customUrl = ref('');
const qrSvg = ref('');
const copied = ref(false);

const endpointOptions = computed<EndpointOption[]>(() => {
  const seen = new Set<string>();
  const out: EndpointOption[] = [];
  const push = (label: string, raw: string | null | undefined, kind: string) => {
    const clean = (raw ?? '').trim().replace(/\/+$/, '');
    if (!clean || !/^https?:\/\//i.test(clean) || seen.has(clean)) return;
    seen.add(clean);
    out.push({ label, url: clean, kind });
  };

  // 1. Daemon-generated android_sync_uri target
  const syncUri = app.accountProfileRes?.android_sync_uri;
  if (syncUri) {
    try {
      const parsed = new URL(syncUri);
      const u = parsed.searchParams.get('url');
      if (u && !isLocalhostUrl(u)) {
        push('Recommended', u, 'sync');
      }
    } catch {
      // ignore
    }
  }

  // 2. Current connected serverUrl (if non-localhost)
  if (settings.serverUrl && !isLocalhostUrl(settings.serverUrl)) {
    push('Current Machine', settings.serverUrl, 'current');
  }

  // 3. Managed infras (Tailscale / NetBird / LAN / Public)
  for (const infra of app.managedInfras) {
    const cands = collectInfraCandidates(infra).filter((c) => c.kind !== 'localhost');
    for (const c of cands) {
      push(`${infra.name} · ${c.kind.toUpperCase()}`, c.url, c.kind);
    }
  }

  // 4. Local infra LAN/Tailscale hints if present
  const local = app.localInfra;
  if (local) {
    const anyLocal = local as unknown as Record<string, unknown>;
    if (typeof anyLocal.tailscale_url === 'string') {
      push('Tailscale', anyLocal.tailscale_url, 'tailscale');
    }
    if (typeof anyLocal.lan_url === 'string') {
      push('LAN', anyLocal.lan_url, 'lan');
    }
    if (typeof anyLocal.endpoint === 'string' && !isLocalhostUrl(anyLocal.endpoint)) {
      push('Host', anyLocal.endpoint, 'lan');
    }
  }

  return out;
});

const effectiveUrl = computed(() => {
  const custom = customUrl.value.trim().replace(/\/+$/, '');
  if (custom) return custom;
  if (selectedUrl.value) return selectedUrl.value;
  return endpointOptions.value[0]?.url || settings.serverUrl || '';
});

const isLocalOnly = computed(() => !effectiveUrl.value || isLocalhostUrl(effectiveUrl.value));
const isTokenOmittedForPlaintextHttp = computed(
  () =>
    Boolean(effectiveUrl.value) &&
    !isLocalOnly.value &&
    Boolean(settings.authToken?.trim()) &&
    !isSafeBearerEndpoint(effectiveUrl.value)
);

const pairingUri = computed(() => {
  const target = effectiveUrl.value;
  if (!target) return '';

  const allowBearerInQr = isSafeBearerEndpoint(target);
  const params = new URLSearchParams();
  params.set('url', target);

  // Preserve metadata from daemon's android_sync_uri when available
  const rawSync = app.accountProfileRes?.android_sync_uri;
  if (rawSync) {
    try {
      const parsed = new URL(rawSync);
      for (const key of ['profile_id', 'name', 'auth_mode', 'email', 'oidc_issuer', 'token']) {
        if (key === 'token' && !allowBearerInQr) continue;
        const v = parsed.searchParams.get(key);
        if (v && !params.has(key)) {
          params.set(key, v);
        }
      }
    } catch {
      // ignore
    }
  }

  if (!params.has('name')) {
    try {
      params.set('name', new URL(target).hostname);
    } catch {
      params.set('name', 'MetroDeck');
    }
  }
  if (!params.has('token') && allowBearerInQr && settings.authToken?.trim()) {
    params.set('token', settings.authToken.trim());
  }
  if (!params.has('email') && app.accountProfile?.primary_email) {
    params.set('email', app.accountProfile.primary_email);
  }

  return `metrodeck://pair?${params.toString()}`;
});

async function renderQr() {
  const uri = pairingUri.value;
  if (!uri) {
    qrSvg.value = '';
    return;
  }
  try {
    qrSvg.value = await QRCode.toString(uri, {
      type: 'svg',
      margin: 2,
      errorCorrectionLevel: 'M',
      color: {
        dark: '#090b10',
        light: '#ffffff',
      },
    });
  } catch {
    qrSvg.value = '';
  }
}

watch(
  () => [props.open, pairingUri.value] as const,
  ([isOpen]) => {
    if (!isOpen) return;
    if (!selectedUrl.value && endpointOptions.value.length > 0) {
      selectedUrl.value = endpointOptions.value[0].url;
    }
    void renderQr();
  },
  { immediate: true }
);

watch(
  () => props.open,
  (isOpen) => {
    if (isOpen) {
      void app.refreshAccountProfile().catch(() => {});
    }
  }
);

async function copyPairingLink() {
  if (!pairingUri.value) return;
  try {
    await navigator.clipboard.writeText(pairingUri.value);
    copied.value = true;
    setTimeout(() => {
      copied.value = false;
    }, 1800);
  } catch {
    app.addToast('info', 'Copy link manually', pairingUri.value);
  }
}

function onKeydown(e: KeyboardEvent) {
  if (e.key === 'Escape' && props.open) {
    e.preventDefault();
    emit('close');
  }
}

onMounted(() => window.addEventListener('keydown', onKeydown));
onBeforeUnmount(() => window.removeEventListener('keydown', onKeydown));
</script>

<template>
  <Teleport to="body">
    <div v-if="props.open" class="qr-modal-backdrop" @click.self="emit('close')">
      <section class="qr-modal" role="dialog" aria-modal="true" aria-label="Pair Phone">
        <div class="qr-modal__head">
          <h3 class="qr-modal__title">Pair Phone</h3>
          <button type="button" class="ae-btn ae-btn--ghost ae-btn--sm" @click="emit('close')">
            ×
          </button>
        </div>

        <p class="qr-modal__sub">
          Open MetroDeck on Android and tap <strong>Scan QR</strong>.
        </p>

        <div class="qr-frame" :class="{ 'qr-frame--warn': isLocalOnly }">
          <!-- eslint-disable-next-line vue/no-v-html -->
          <div v-if="qrSvg" class="qr-svg" v-html="qrSvg" />
          <div v-else class="qr-empty muted">No URL available</div>
        </div>

        <div v-if="isLocalOnly" class="qr-warn">
          This URL points to <code>localhost</code>, which your phone cannot reach. Enter your LAN or Tailscale URL below.
        </div>
        <div v-else-if="isTokenOmittedForPlaintextHttp" class="qr-warn">
          Auth token omitted from QR code because this URL uses unencrypted <code>http://</code>. Use <code>https://</code> or sign in on your phone after scanning.
        </div>

        <div v-if="endpointOptions.length > 1" class="qr-chips">
          <button
            v-for="opt in endpointOptions"
            :key="opt.url"
            type="button"
            class="qr-chip"
            :class="{ 'qr-chip--active': !customUrl.trim() && effectiveUrl === opt.url }"
            @click="selectedUrl = opt.url; customUrl = ''"
          >
            {{ opt.label }}
          </button>
        </div>

        <div class="qr-url-field">
          <input
            v-model="customUrl"
            type="url"
            class="ae-input mono"
            :placeholder="effectiveUrl || 'http://192.168.1.50:8420 or https://mybox.ts.net'"
          />
        </div>

        <div class="qr-modal__foot">
          <button type="button" class="ae-btn ae-btn--sm" @click="copyPairingLink">
            {{ copied ? 'Copied' : 'Copy Link' }}
          </button>
          <button type="button" class="ae-btn ae-btn--primary ae-btn--sm" @click="emit('close')">
            Done
          </button>
        </div>
      </section>
    </div>
  </Teleport>
</template>

<style scoped>
.qr-modal-backdrop {
  position: fixed;
  inset: 0;
  z-index: 1050;
  background: rgba(5, 8, 16, 0.62);
  backdrop-filter: blur(5px);
  display: flex;
  align-items: center;
  justify-content: center;
  padding: 16px;
}

.qr-modal {
  width: min(380px, 100%);
  background: var(--ae-bg-surface);
  border: 1px solid var(--ae-border-strong);
  border-radius: 16px;
  padding: 18px 20px;
  display: flex;
  flex-direction: column;
  gap: 12px;
  box-shadow: 0 24px 64px rgba(0, 0, 0, 0.45);
}

.qr-modal__head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
}

.qr-modal__title {
  margin: 0;
  font-size: 16px;
  font-weight: 650;
}

.qr-modal__sub {
  margin: 0;
  font-size: 12.5px;
  color: var(--ae-text-secondary);
}

.qr-frame {
  align-self: center;
  width: 220px;
  height: 220px;
  padding: 10px;
  border-radius: 14px;
  background: #ffffff;
  border: 1px solid var(--ae-border-default);
  display: flex;
  align-items: center;
  justify-content: center;
}

.qr-frame--warn {
  opacity: 0.55;
}

.qr-svg {
  width: 100%;
  height: 100%;
}

.qr-svg :deep(svg) {
  width: 100%;
  height: 100%;
  display: block;
}

.qr-empty {
  font-size: 12px;
  color: #333;
}

.qr-warn {
  padding: 8px 10px;
  border-radius: 8px;
  background: var(--ae-amber-bg, rgba(245, 158, 11, 0.12));
  border: 1px solid var(--ae-amber-border, rgba(245, 158, 11, 0.35));
  color: var(--ae-amber-fg, #fbbf24);
  font-size: 11.5px;
  line-height: 1.4;
}

.qr-chips {
  display: flex;
  flex-wrap: wrap;
  gap: 6px;
}

.qr-chip {
  padding: 4px 9px;
  border-radius: 999px;
  border: 1px solid var(--ae-border-default);
  background: var(--ae-bg-elevated);
  color: var(--ae-text-secondary);
  font-size: 11px;
  font-weight: 600;
  cursor: pointer;
}

.qr-chip--active {
  border-color: var(--ae-accent-primary);
  background: var(--ae-accent-primary-soft);
  color: var(--ae-text-primary);
}

.qr-url-field .ae-input {
  width: 100%;
  font-size: 11.5px;
}

.qr-modal__foot {
  display: flex;
  justify-content: flex-end;
  gap: 8px;
  padding-top: 4px;
}
</style>
