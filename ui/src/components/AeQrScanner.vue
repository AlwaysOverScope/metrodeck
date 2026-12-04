<script setup lang="ts">
import { onBeforeUnmount, onMounted, ref } from 'vue';
import { triggerHaptic } from '@/services/androidBridge';

const emit = defineEmits<{
  (e: 'detected', rawValue: string): void;
  (e: 'close'): void;
}>();

const videoEl = ref<HTMLVideoElement | null>(null);
const status = ref<'starting' | 'scanning' | 'unsupported' | 'error'>('starting');
const errorText = ref('');
const manualPaste = ref('');

let stream: MediaStream | null = null;
let rafId: number | null = null;
let stopped = false;

interface BarcodeDetectorLike {
  detect(source: HTMLVideoElement): Promise<Array<{ rawValue?: string }>>;
}

function getBarcodeDetector(): BarcodeDetectorLike | null {
  const Ctor = (
    window as unknown as {
      BarcodeDetector?: new (opts: { formats: string[] }) => BarcodeDetectorLike;
    }
  ).BarcodeDetector;
  if (!Ctor) return null;
  try {
    return new Ctor({ formats: ['qr_code'] });
  } catch {
    return null;
  }
}

function cleanupCamera() {
  stopped = true;
  if (rafId !== null) {
    cancelAnimationFrame(rafId);
    rafId = null;
  }
  if (stream) {
    stream.getTracks().forEach((t) => t.stop());
    stream = null;
  }
}

async function startCamera() {
  stopped = false;
  errorText.value = '';
  status.value = 'starting';

  if (!navigator.mediaDevices || !navigator.mediaDevices.getUserMedia) {
    status.value = 'unsupported';
    errorText.value = 'Camera API unavailable on this device. Paste the pairing link below.';
    return;
  }

  try {
    stream = await navigator.mediaDevices.getUserMedia({
      video: {
        facingMode: { ideal: 'environment' },
        width: { ideal: 1280 },
        height: { ideal: 720 },
      },
      audio: false,
    });

    if (stopped) {
      cleanupCamera();
      return;
    }

    if (videoEl.value) {
      videoEl.value.srcObject = stream;
      await videoEl.value.play();
    }

    const detector = getBarcodeDetector();
    if (!detector) {
      status.value = 'unsupported';
      errorText.value =
        'Live camera started, but native QR decoding is not available in this WebView. Paste the pairing link below.';
      return;
    }

    status.value = 'scanning';
    let lastTick = 0;

    const scanLoop = async (now: number) => {
      if (stopped) return;
      if (now - lastTick >= 220 && videoEl.value && videoEl.value.readyState >= 2) {
        lastTick = now;
        try {
          const codes = await detector.detect(videoEl.value);
          const first = codes.find((c) => c.rawValue && c.rawValue.trim().length > 0);
          if (first?.rawValue) {
            triggerHaptic('success');
            cleanupCamera();
            emit('detected', first.rawValue.trim());
            return;
          }
        } catch {
          // ignore transient frame errors
        }
      }
      rafId = requestAnimationFrame((ts) => {
        void scanLoop(ts);
      });
    };

    rafId = requestAnimationFrame((ts) => {
      void scanLoop(ts);
    });
  } catch (err) {
    status.value = 'error';
    errorText.value =
      err instanceof Error
        ? `Camera permission denied or unavailable: ${err.message}`
        : 'Camera unavailable. Paste the pairing link or QR payload below.';
  }
}

function submitManualPaste() {
  const val = manualPaste.value.trim();
  if (!val) return;
  triggerHaptic('click');
  cleanupCamera();
  emit('detected', val);
}

onMounted(() => {
  void startCamera();
});

onBeforeUnmount(() => {
  cleanupCamera();
});
</script>

<template>
  <div class="qr-scanner">
    <div class="qr-viewport">
      <video ref="videoEl" class="qr-video" autoplay playsinline muted />
      <div class="qr-reticle" aria-hidden="true">
        <span class="corner corner--tl" />
        <span class="corner corner--tr" />
        <span class="corner corner--bl" />
        <span class="corner corner--br" />
        <span v-if="status === 'scanning'" class="scan-line" />
      </div>
      <div class="qr-status-pill">
        <span v-if="status === 'starting'">Opening camera…</span>
        <span v-else-if="status === 'scanning'">Point at your PC's "Host This Machine" QR code</span>
        <span v-else>Manual Pairing Fallback</span>
      </div>
    </div>

    <p v-if="errorText" class="qr-error">{{ errorText }}</p>

    <div class="qr-manual">
      <label class="qr-manual__label" for="ae-qr-manual">
        Or paste `metrodeck://pair?...` / JSON / URL
      </label>
      <div class="qr-manual__row">
        <input
          id="ae-qr-manual"
          v-model="manualPaste"
          type="text"
          class="ae-input"
          placeholder="metrodeck://pair?url=http://192.168.1.50:8420&token=..."
          @keydown.enter="submitManualPaste"
        />
        <button type="button" class="ae-btn ae-btn--primary" @click="submitManualPaste">
          Apply
        </button>
      </div>
    </div>

    <div class="qr-actions">
      <button v-if="status === 'error'" type="button" class="ae-btn" @click="startCamera">
        Retry Camera
      </button>
      <button type="button" class="ae-btn" @click="emit('close')">
        Cancel
      </button>
    </div>
  </div>
</template>

<style scoped>
.qr-scanner {
  display: flex;
  flex-direction: column;
  gap: 12px;
}

.qr-viewport {
  position: relative;
  width: 100%;
  aspect-ratio: 4 / 3;
  max-height: 290px;
  border-radius: var(--ae-radius-lg);
  overflow: hidden;
  background: #05070b;
  border: 1px solid var(--ae-border-default);
}

.qr-video {
  width: 100%;
  height: 100%;
  object-fit: cover;
}

.qr-reticle {
  position: absolute;
  inset: 16% 20%;
  pointer-events: none;
}

.corner {
  position: absolute;
  width: 22px;
  height: 22px;
  border-color: var(--ae-accent-primary);
  border-style: solid;
  border-width: 0;
}

.corner--tl { top: 0; left: 0; border-top-width: 3px; border-left-width: 3px; border-top-left-radius: 6px; }
.corner--tr { top: 0; right: 0; border-top-width: 3px; border-right-width: 3px; border-top-right-radius: 6px; }
.corner--bl { bottom: 0; left: 0; border-bottom-width: 3px; border-left-width: 3px; border-bottom-left-radius: 6px; }
.corner--br { bottom: 0; right: 0; border-bottom-width: 3px; border-right-width: 3px; border-bottom-right-radius: 6px; }

.scan-line {
  position: absolute;
  top: 8%;
  left: 6px;
  right: 6px;
  height: 2px;
  background: linear-gradient(90deg, transparent, var(--ae-accent-primary), transparent);
  box-shadow: 0 0 10px var(--ae-accent-primary);
  will-change: transform, opacity;
  animation: qr-sweep 2.1s ease-in-out infinite;
}

@keyframes qr-sweep {
  0%, 100% { transform: translate3d(0, 0, 0); opacity: 0.7; }
  50% { transform: translate3d(0, 170px, 0); opacity: 1; }
}

.qr-status-pill {
  position: absolute;
  left: 50%;
  bottom: 10px;
  transform: translateX(-50%);
  background: rgba(9, 11, 16, 0.82);
  color: #f4f6fa;
  border: 1px solid rgba(255, 255, 255, 0.14);
  border-radius: 999px;
  padding: 4px 12px;
  font-size: 11.5px;
  white-space: nowrap;
  max-width: 92%;
  overflow: hidden;
  text-overflow: ellipsis;
}

.qr-error {
  margin: 0;
  padding: 8px 11px;
  border-radius: var(--ae-radius-sm);
  background: var(--ae-amber-bg);
  border: 1px solid var(--ae-amber-border);
  color: var(--ae-amber-fg);
  font-size: 12px;
}

.qr-manual {
  display: flex;
  flex-direction: column;
  gap: 6px;
}

.qr-manual__label {
  font-size: 11.5px;
  color: var(--ae-text-secondary);
}

.qr-manual__row {
  display: flex;
  gap: 8px;
}

.qr-manual__row .ae-input {
  flex: 1;
  min-width: 0;
}

.qr-actions {
  display: flex;
  justify-content: flex-end;
  gap: 8px;
}
</style>
