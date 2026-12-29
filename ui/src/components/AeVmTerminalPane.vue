<script setup lang="ts">
import { computed, nextTick, onMounted, onUnmounted, ref, watch } from 'vue';
import { Terminal } from '@xterm/xterm';
import { FitAddon } from '@xterm/addon-fit';
import '@xterm/xterm/css/xterm.css';
import { useSettingsStore } from '@/stores/settings';
import { isAndroidNativeApp, openAuthBrowser, triggerHaptic } from '@/services/androidBridge';
import { isLocalhostUrl, isSafeBearerEndpoint } from '@/services/endpointRace';
import { getFreshCloudSession } from '@/services/driveSync';
import {
  resolveActiveTerminalTheme,
  terminalContrastRatioForMode,
} from '@/utils/terminalTheme';
import { stripAnsiControlSequences } from '@/utils/urlSafety';
import {
  clearPendingTerminalInput,
  createPendingTerminalInputBuffer,
  drainPendingTerminalInput,
  enqueuePendingTerminalInput,
} from '@/utils/terminalInputBuffer';
import {
  copyTextToClipboard,
  detectIsMac,
  isCopyShortcut,
  isPasteShortcut,
  sanitizeTerminalPaste,
} from '@/utils/terminalPaste';
import {
  listenNativeSshData,
  listenNativeSshExit,
  openExternalUrl,
  sshNativeResize,
  sshNativeScrollback,
  sshNativeWrite,
} from '@/services/tauriBridge';
import {
  createTerminalLinkHandler,
  registerTerminalLinkProvider,
} from '@/utils/terminalLinks';
import type { VmTerminalSession } from '@/types/protocol';

const props = withDefaults(
  defineProps<{
    terminal: VmTerminalSession;
    active?: boolean;
    showHeader?: boolean;
  }>(),
  {
    active: true,
    showHeader: true,
  }
);

const emit = defineEmits<{
  (e: 'focus', id: string): void;
  (e: 'close', id: string): void;
  (e: 'status', id: string, status: 'running' | 'exited'): void;
}>();

const settings = useSettingsStore();

/** Fixed for the lifetime of the page, so it is read once rather than per keystroke. */
const isMacPlatform = detectIsMac(typeof navigator === 'undefined' ? undefined : navigator);

const viewportWidth = ref<number>(typeof window !== 'undefined' ? window.innerWidth : 1280);
const isMobile = computed(() => isAndroidNativeApp() || viewportWidth.value <= 959);

const hostEl = ref<HTMLElement | null>(null);
const connState = ref<'connecting' | 'connected' | 'disconnected' | 'exited'>('connecting');
const copiedSelection = ref(false);
const ctrlArmed = ref(false);
const defaultFontSize = computed(() => (isMobile.value ? 13 : 15));
const fontSize = ref<number>(isMobile.value ? 13 : 15);
const canvasCtxMenu = ref<{
  x: number;
  y: number;
  selection: string;
} | null>(null);

let term: Terminal | null = null;
let fitAddon: FitAddon | null = null;
let ws: WebSocket | null = null;
let unlistenSshData: (() => void) | null = null;
let unlistenSshExit: (() => void) | null = null;
let resizeObs: ResizeObserver | null = null;
let resizeRaf: number | null = null;
let reconnectTimer: ReturnType<typeof setTimeout> | null = null;
let lastSentCols = 0;
let lastSentRows = 0;
let disposed = false;

const isNativeSsh = computed(() => props.terminal.id.startsWith('native-ssh-'));

function decodeBase64ToBytes(b64: string): Uint8Array {
  const bin = atob(b64);
  const out = new Uint8Array(bin.length);
  for (let i = 0; i < bin.length; i++) {
    out[i] = bin.charCodeAt(i);
  }
  return out;
}

function currentVmTerminalTheme() {
  return resolveActiveTerminalTheme(settings.theme, settings.themePreset);
}

function applyVmTerminalTheme() {
  if (disposed || !term) return;
  term.options.theme = currentVmTerminalTheme();
  term.options.minimumContrastRatio = terminalContrastRatioForMode(settings.theme);
  try {
    term.refresh(0, Math.max(0, term.rows - 1));
  } catch {
    // ignore refresh errors when hidden
  }
}

const transportBadge = computed(() => {
  if (props.terminal.id.startsWith('peer__')) {
    return 'Peer';
  }
  switch (props.terminal.transport) {
    case 'ssh':
      return 'SSH';
    case 'docker_exec':
      return 'Docker';
    case 'proxmox_console':
      return 'PVE';
    case 'windows_host':
      return 'Windows';
    case 'wsl_distro':
      return 'WSL';
    default:
      return 'Local';
  }
});

function buildWsUrl(id: string, cols: number, rows: number): string {
  const base = settings.serverUrl.replace(/\/+$/, '');
  const wsBase = base.replace(/^https:\/\//i, 'wss://').replace(/^http:\/\//i, 'ws://');
  const tok = settings.authToken?.trim() ?? '';
  const tokenParam = tok && isSafeBearerEndpoint(base) ? `&token=${encodeURIComponent(tok)}` : '';
  return `${wsBase}/api/v1/terminals/${encodeURIComponent(id)}/ws?cols=${cols}&rows=${rows}${tokenParam}`;
}

const pendingWsInput = createPendingTerminalInputBuffer();

function sendRawInput(data: string) {
  if (isNativeSsh.value) {
    if (connState.value === 'connected') {
      void sshNativeWrite(props.terminal.id, data).catch(() => {});
    }
    return;
  }
  if (ws && ws.readyState === WebSocket.OPEN) {
    ws.send(JSON.stringify({ type: 'input', data }));
  } else if (connState.value === 'connecting' || (ws && ws.readyState === WebSocket.CONNECTING)) {
    enqueuePendingTerminalInput(pendingWsInput, data);
  }
}

function applyCtrlModifier(data: string): string {
  if (!ctrlArmed.value || data.length !== 1) return data;
  const code = data.toUpperCase().charCodeAt(0);
  if (code >= 64 && code <= 95) {
    ctrlArmed.value = false;
    return String.fromCharCode(code - 64);
  }
  ctrlArmed.value = false;
  return data;
}

function toggleCtrlArmed() {
  ctrlArmed.value = !ctrlArmed.value;
  triggerHaptic('tick');
  term?.focus();
}

function sendExtraKey(seq: string) {
  triggerHaptic('tick');
  sendRawInput(applyCtrlModifier(seq));
  term?.focus();
}

function pasteClipboard() {
  triggerHaptic('tick');
  void navigator.clipboard
    .readText()
    .then((txt) => {
      const cleaned = sanitizeTerminalPaste(txt ?? '');
      if (cleaned && term) term.paste(cleaned);
    })
    .catch(() => {});
  term?.focus();
}

function adjustFontSize(delta: number) {
  const next = Math.min(20, Math.max(9, fontSize.value + delta));
  if (next === fontSize.value) return;
  fontSize.value = next;
  triggerHaptic('tick');
  if (term) {
    term.options.fontSize = next;
    requestAnimationFrame(() => fitIfNeeded(true));
  }
}

function resetFontSize() {
  const target = defaultFontSize.value;
  if (fontSize.value === target) return;
  fontSize.value = target;
  triggerHaptic('tick');
  if (term) {
    term.options.fontSize = target;
    requestAnimationFrame(() => fitIfNeeded(true));
  }
}

function openCanvasContextMenu(ev: MouseEvent) {
  const menuW = 216;
  const menuH = 296;
  const x = Math.min(ev.clientX, Math.max(8, window.innerWidth - menuW - 8));
  const y = Math.min(ev.clientY, Math.max(8, window.innerHeight - menuH - 8));
  const selection = term?.getSelection() ?? '';
  canvasCtxMenu.value = { x, y, selection };
}

function closeCanvasContextMenu() {
  canvasCtxMenu.value = null;
}

function ctxCopySelection() {
  const sel = canvasCtxMenu.value?.selection || term?.getSelection() || '';
  closeCanvasContextMenu();
  if (!sel) return;
  void copyTextToClipboard(sel).then((ok) => {
    if (ok) {
      copiedSelection.value = true;
      setTimeout(() => {
        copiedSelection.value = false;
      }, 1200);
    }
  });
  term?.focus();
}

function ctxPasteClipboard() {
  closeCanvasContextMenu();
  pasteClipboard();
}

function ctxSelectAll() {
  closeCanvasContextMenu();
  term?.selectAll();
  term?.focus();
}

function ctxClearTerminal() {
  closeCanvasContextMenu();
  term?.clear();
  term?.focus();
}

function ctxReconnectTerminal() {
  closeCanvasContextMenu();
  connect(true);
}

function ctxCloseTerminal() {
  closeCanvasContextMenu();
  emit('close', props.terminal.id);
}

function handlePaneKeydown(ev: KeyboardEvent) {
  if (ev.key === 'Escape' && canvasCtxMenu.value) {
    ev.preventDefault();
    closeCanvasContextMenu();
  }
}

function handleViewportResize() {
  viewportWidth.value = window.innerWidth;
  if (resizeRaf != null) cancelAnimationFrame(resizeRaf);
  resizeRaf = requestAnimationFrame(() => {
    resizeRaf = null;
    fitIfNeeded(true);
    if (isMobile.value) {
      term?.scrollToBottom();
    }
  });
}

function hasUsableLayout(): boolean {
  const el = hostEl.value;
  return Boolean(el && el.clientWidth > 40 && el.clientHeight > 40);
}

function fitIfNeeded(sendOverWs = true) {
  if (disposed || !term || !fitAddon || !hasUsableLayout()) return;
  try {
    const proposed = fitAddon.proposeDimensions();
    if (
      proposed &&
      proposed.cols > 0 &&
      proposed.rows > 0 &&
      (proposed.cols !== term.cols || proposed.rows !== term.rows)
    ) {
      term.resize(proposed.cols, proposed.rows);
    }
  } catch {
    return;
  }
  const cols = term.cols;
  const rows = term.rows;
  if (cols <= 0 || rows <= 0) return;
  if (sendOverWs && (cols !== lastSentCols || rows !== lastSentRows)) {
    if (isNativeSsh.value) {
      if (connState.value === 'connected') {
        lastSentCols = cols;
        lastSentRows = rows;
        void sshNativeResize(props.terminal.id, cols, rows).catch(() => {});
      }
    } else if (ws && ws.readyState === WebSocket.OPEN) {
      lastSentCols = cols;
      lastSentRows = rows;
      ws.send(JSON.stringify({ type: 'resize', cols, rows }));
    }
  }
}

function closeSocket() {
  if (reconnectTimer) {
    clearTimeout(reconnectTimer);
    reconnectTimer = null;
  }
  if (unlistenSshData) {
    unlistenSshData();
    unlistenSshData = null;
  }
  if (unlistenSshExit) {
    unlistenSshExit();
    unlistenSshExit = null;
  }
  if (ws) {
    ws.onopen = null;
    ws.onclose = null;
    ws.onerror = null;
    ws.onmessage = null;
    try {
      ws.close();
    } catch {
      // ignore
    }
    ws = null;
  }
  clearPendingTerminalInput(pendingWsInput);
}

async function connectNativeSsh(resetTerm: boolean) {
  if (disposed || !term) return;
  if (resetTerm) {
    term.reset();
  }
  connState.value = 'connecting';
  fitIfNeeded(false);
  const cols = term.cols || 80;
  const rows = term.rows || 24;
  lastSentCols = cols;
  lastSentRows = rows;

  try {
    const id = props.terminal.id;
    unlistenSshData = await listenNativeSshData((payload) => {
      if (disposed || payload.id !== id || !term) return;
      term.write(decodeBase64ToBytes(payload.data_b64));
    });
    unlistenSshExit = await listenNativeSshExit((payload) => {
      if (disposed || payload.id !== id) return;
      connState.value = 'exited';
      emit('status', id, 'exited');
      const safeReason = stripAnsiControlSequences(String(payload.reason ?? 'closed'));
      term?.write(`\r\n\x1b[90m[SSH session closed: ${safeReason}]\x1b[0m\r\n`);
    });

    const scrollB64 = await sshNativeScrollback(id);
    if (!disposed && scrollB64 && term) {
      term.write(decodeBase64ToBytes(scrollB64));
    }

    if (disposed) return;
    connState.value = props.terminal.status === 'exited' ? 'exited' : 'connected';
    await sshNativeResize(id, cols, rows).catch(() => {});
    fitIfNeeded(true);
    if (props.active) {
      term?.focus();
    }
  } catch {
    if (!disposed) {
      connState.value = 'disconnected';
    }
  }
}

function connect(resetTerm = false) {
  closeSocket();
  if (disposed || !term) return;

  if (isNativeSsh.value) {
    void connectNativeSsh(resetTerm);
    return;
  }

  if (isAndroidNativeApp() && isLocalhostUrl(settings.serverUrl)) {
    connState.value = 'disconnected';
    return;
  }

  connState.value = 'connecting';
  if (resetTerm) {
    term.reset();
  }

  fitIfNeeded(false);
  const cols = term.cols || 120;
  const rows = term.rows || 36;
  lastSentCols = cols;
  lastSentRows = rows;

  const openDaemonWs = () => {
    if (disposed || !term) return;
    const socket = new WebSocket(buildWsUrl(props.terminal.id, cols, rows));
    socket.binaryType = 'arraybuffer';
    ws = socket;

    socket.onopen = () => {
      if (disposed || ws !== socket) return;
      connState.value = props.terminal.status === 'exited' ? 'exited' : 'connected';
      for (const chunk of drainPendingTerminalInput(pendingWsInput)) {
        socket.send(JSON.stringify({ type: 'input', data: chunk }));
      }
      fitIfNeeded(true);
      if (props.active) {
        term?.focus();
      }
    };

    socket.onmessage = (ev) => {
      if (disposed || ws !== socket || !term) return;
      if (ev.data instanceof ArrayBuffer) {
        term.write(new Uint8Array(ev.data));
        return;
      }
      if (typeof ev.data === 'string') {
        if (ev.data.startsWith('{')) {
          try {
            const parsed = JSON.parse(ev.data) as {
              type?: string;
              terminal?: VmTerminalSession;
            };
            if (parsed.type === 'attached') {
              if (parsed.terminal?.status === 'exited') {
                connState.value = 'exited';
                emit('status', props.terminal.id, 'exited');
              }
              return;
            }
          } catch {
            // fall through
          }
        }
        term.write(ev.data);
      }
    };

    socket.onerror = () => {
      if (disposed || ws !== socket) return;
      connState.value = 'disconnected';
    };

    socket.onclose = () => {
      if (disposed || ws !== socket) return;
      ws = null;
      if (connState.value !== 'exited') {
        connState.value = 'disconnected';
      }
    };
  };

  if (isAndroidNativeApp()) {
    void getFreshCloudSession(false)
      .catch(() => null)
      .finally(() => openDaemonWs());
  } else {
    openDaemonWs();
  }
}

function copySelection() {
  if (!term) return;
  const sel = term.getSelection();
  if (!sel) return;
  void copyTextToClipboard(sel).then((ok) => {
    if (ok) {
      copiedSelection.value = true;
      setTimeout(() => {
        copiedSelection.value = false;
      }, 1200);
    }
  });
}

let lastVmTouchScrollEndedAt = 0;
let cleanupVmTouchScroll: (() => void) | null = null;
let cleanupVmPasteCapture: (() => void) | null = null;

function focusTerminal() {
  if (Date.now() - lastVmTouchScrollEndedAt < 350) return;
  emit('focus', props.terminal.id);
  term?.focus();
}

function onPaneMouseDown(ev: MouseEvent) {
  // Preserve xterm text selection on right-click so Copy Selection works cleanly
  if (ev.button === 2) return;
  focusTerminal();
}

function onCanvasMouseUp(ev: MouseEvent) {
  if (ev.button === 2) return;
  if (term?.hasSelection()) {
    copySelection();
  }
}

function attachVmTouchScroll(container: HTMLElement) {
  const STEP_PX = 20;
  let startX = 0;
  let startY = 0;
  let lastY = 0;
  let lastTime = 0;
  let accumY = 0;
  let velocityY = 0;
  let verticalDrag = false;
  let momentumRafId: number | null = null;

  const stopMomentum = () => {
    if (momentumRafId !== null && typeof cancelAnimationFrame === 'function') {
      cancelAnimationFrame(momentumRafId);
      momentumRafId = null;
    }
  };

  const scrollOneLine = (dir: -1 | 1) => {
    if (!term || disposed) return;
    if (term.modes.mouseTrackingMode !== 'none') {
      const col = Math.max(1, Math.floor((term.cols || 80) / 2));
      const row = Math.max(1, Math.floor((term.rows || 24) / 2));
      const btn = dir < 0 ? 64 : 65;
      sendRawInput(`\x1b[<${btn};${col};${row}M`);
    } else if (term.buffer.active.type === 'alternate') {
      sendRawInput(dir < 0 ? '\x1b[A' : '\x1b[B');
    } else {
      term.scrollLines(dir);
    }
  };

  const drainAccum = () => {
    while (Math.abs(accumY) >= STEP_PX) {
      if (accumY > 0) {
        accumY -= STEP_PX;
        scrollOneLine(-1);
      } else {
        accumY += STEP_PX;
        scrollOneLine(1);
      }
    }
  };

  const onTouchStart = (ev: TouchEvent) => {
    stopMomentum();
    if (ev.touches.length !== 1) {
      verticalDrag = false;
      return;
    }
    const t = ev.touches[0];
    startX = t.clientX;
    startY = t.clientY;
    lastY = t.clientY;
    lastTime = performance.now();
    accumY = 0;
    velocityY = 0;
    verticalDrag = false;
  };

  const onTouchMove = (ev: TouchEvent) => {
    if (ev.touches.length !== 1) return;
    const t = ev.touches[0];
    const dx = t.clientX - startX;
    const totalDy = t.clientY - startY;
    if (!verticalDrag && (Math.abs(totalDy) > 6 || Math.abs(dx) > 6)) {
      if (Math.abs(totalDy) >= Math.abs(dx)) {
        verticalDrag = true;
      } else {
        return;
      }
    }
    if (!verticalDrag) return;
    if (ev.cancelable) ev.preventDefault();
    ev.stopPropagation();

    const now = performance.now();
    const dt = Math.max(4, now - lastTime);
    const stepDy = t.clientY - lastY;
    lastY = t.clientY;
    lastTime = now;
    velocityY = velocityY * 0.45 + (stepDy / dt) * 0.55;
    accumY += stepDy;
    drainAccum();
  };

  const onTouchEnd = () => {
    const wasDragging = verticalDrag;
    verticalDrag = false;
    if (!wasDragging) {
      accumY = 0;
      velocityY = 0;
      return;
    }
    lastVmTouchScrollEndedAt = Date.now();
    if (Math.abs(velocityY) < 0.22) {
      accumY = 0;
      velocityY = 0;
      return;
    }
    let prevFrame = performance.now();
    const tick = (now: number) => {
      if (disposed) {
        momentumRafId = null;
        return;
      }
      const frameDt = Math.min(32, Math.max(4, now - prevFrame));
      prevFrame = now;
      accumY += velocityY * frameDt;
      drainAccum();
      velocityY *= Math.pow(0.92, frameDt / 16);
      if (Math.abs(velocityY) >= 0.05) {
        momentumRafId = requestAnimationFrame(tick);
      } else {
        momentumRafId = null;
        accumY = 0;
        velocityY = 0;
      }
    };
    momentumRafId = requestAnimationFrame(tick);
  };

  const onTouchCancel = () => {
    stopMomentum();
    if (verticalDrag) lastVmTouchScrollEndedAt = Date.now();
    verticalDrag = false;
    accumY = 0;
    velocityY = 0;
  };

  container.addEventListener('touchstart', onTouchStart, { passive: true, capture: true });
  container.addEventListener('touchmove', onTouchMove, { passive: false, capture: true });
  container.addEventListener('touchend', onTouchEnd, { passive: true, capture: true });
  container.addEventListener('touchcancel', onTouchCancel, { passive: true, capture: true });

  return () => {
    stopMomentum();
    container.removeEventListener('touchstart', onTouchStart, true);
    container.removeEventListener('touchmove', onTouchMove, true);
    container.removeEventListener('touchend', onTouchEnd, true);
    container.removeEventListener('touchcancel', onTouchCancel, true);
  };
}

defineExpose({
  adjustFontSize,
  reconnect: () => connect(true),
  focusTerminal,
});

function openVmTerminalLink(url: string) {
  if (isAndroidNativeApp()) {
    openAuthBrowser(url);
    triggerHaptic('tick');
  } else {
    void openExternalUrl(url);
  }
}

let disposeVmLinkProvider: (() => void) | null = null;

onMounted(() => {
  if (!hostEl.value) return;

  term = new Terminal({
    theme: currentVmTerminalTheme(),
    fontFamily: settings.resolvedMonoFontStack,
    fontSize: fontSize.value,
    lineHeight: isMobile.value ? 1.26 : 1.3,
    fontWeight: '500',
    fontWeightBold: '700',
    minimumContrastRatio: terminalContrastRatioForMode(settings.theme),
    cursorBlink: true,
    cursorStyle: 'block',
    scrollback: 5000,
    macOptionClickForcesSelection: true,
    allowProposedApi: true,
    linkHandler: createTerminalLinkHandler(openVmTerminalLink),
  });

  fitAddon = new FitAddon();
  term.loadAddon(fitAddon);
  term.open(hostEl.value);
  const linkDisp = registerTerminalLinkProvider(term, openVmTerminalLink);
  disposeVmLinkProvider = () => linkDisp.dispose();
  cleanupVmTouchScroll = attachVmTouchScroll(hostEl.value);

  if (term.textarea) {
    const ta = term.textarea;
    const onPasteCapture = (ev: ClipboardEvent) => {
      const raw = ev.clipboardData?.getData('text/plain');
      if (typeof raw !== 'string') return;
      ev.preventDefault();
      ev.stopImmediatePropagation();
      const cleaned = sanitizeTerminalPaste(raw);
      if (cleaned && term) {
        term.paste(cleaned);
      }
    };
    const onCopyCapture = (ev: ClipboardEvent) => {
      if (!term || !term.hasSelection()) return;
      const sel = term.getSelection();
      if (!sel) return;
      if (ev.clipboardData) {
        ev.clipboardData.setData('text/plain', sel);
        ev.preventDefault();
        ev.stopImmediatePropagation();
        copiedSelection.value = true;
        setTimeout(() => {
          copiedSelection.value = false;
        }, 1200);
      }
    };
    ta.addEventListener('paste', onPasteCapture, true);
    ta.addEventListener('copy', onCopyCapture, true);
    cleanupVmPasteCapture = () => {
      ta.removeEventListener('paste', onPasteCapture, true);
      ta.removeEventListener('copy', onCopyCapture, true);
    };
  }

  term.attachCustomKeyEventHandler((ev) => {
    if (ev.type !== 'keydown') return true;
    const mod = ev.ctrlKey || ev.metaKey;
    if (isCopyShortcut(ev, isMacPlatform, Boolean(term?.hasSelection()))) {
      ev.preventDefault();
      copySelection();
      return false;
    }
    if (mod && ev.shiftKey && ev.code === 'KeyV') {
      ev.preventDefault();
      void navigator.clipboard
        .readText()
        .then((txt) => {
          const cleaned = sanitizeTerminalPaste(txt ?? '');
          if (cleaned && term) {
            term.paste(cleaned);
          }
        })
        .catch(() => {});
      return false;
    }
    // The plain shortcut had the same `^V` problem as the tmux terminal: xterm turned it into
    // `0x16` and cancelled the event, so the browser never pasted. Returning `false` without
    // reading the clipboard ourselves lets the native paste through to our capture-phase sanitizer.
    if (isPasteShortcut(ev, isMacPlatform)) return false;
    return true;
  });

  term.onData((data) => {
    sendRawInput(applyCtrlModifier(data));
  });

  resizeObs = new ResizeObserver(() => {
    if (resizeRaf != null) cancelAnimationFrame(resizeRaf);
    resizeRaf = requestAnimationFrame(() => {
      resizeRaf = null;
      fitIfNeeded(true);
    });
  });
  resizeObs.observe(hostEl.value);
  window.addEventListener('resize', handleViewportResize);
  window.addEventListener('keydown', handlePaneKeydown);
  window.visualViewport?.addEventListener('resize', handleViewportResize);

  connect(false);
});

watch(
  () => props.active,
  (isActive) => {
    if (isActive) {
      requestAnimationFrame(() => {
        fitIfNeeded(true);
        term?.focus();
      });
    }
  }
);

watch(
  () => [settings.theme, settings.themePreset] as const,
  () => {
    void nextTick(() => {
      requestAnimationFrame(() => {
        applyVmTerminalTheme();
      });
    });
  }
);

watch(
  () => settings.resolvedMonoFontStack,
  (stack) => {
    if (!term) return;
    term.options.fontFamily = stack;
    try {
      fitAddon?.fit();
    } catch {
      // ignore fit errors when hidden
    }
  }
);

watch(
  () => settings.serverUrl,
  () => {
    connect(true);
  }
);

onUnmounted(() => {
  disposed = true;
  if (disposeVmLinkProvider) {
    disposeVmLinkProvider();
    disposeVmLinkProvider = null;
  }
  if (cleanupVmTouchScroll) {
    cleanupVmTouchScroll();
    cleanupVmTouchScroll = null;
  }
  if (cleanupVmPasteCapture) {
    cleanupVmPasteCapture();
    cleanupVmPasteCapture = null;
  }
  if (resizeRaf != null) cancelAnimationFrame(resizeRaf);
  resizeObs?.disconnect();
  window.removeEventListener('resize', handleViewportResize);
  window.removeEventListener('keydown', handlePaneKeydown);
  window.visualViewport?.removeEventListener('resize', handleViewportResize);
  closeSocket();
  try {
    term?.dispose();
  } catch {
    // ignore
  }
  term = null;
  fitAddon = null;
});
</script>

<template>
  <div
    class="vm-term-pane"
    :class="{
      'vm-term-pane--active': active,
      'vm-term-pane--mobile': isMobile,
    }"
    @mousedown="onPaneMouseDown"
  >
    <div v-if="showHeader" class="vm-term-bar">
      <div class="vm-term-bar__left">
        <span
          class="vm-term-dot"
          :class="{
            'vm-term-dot--live': connState === 'connected',
            'vm-term-dot--warn': connState === 'connecting',
            'vm-term-dot--dead': connState === 'disconnected' || connState === 'exited',
          }"
        />
        <span class="vm-term-label">{{ terminal.label }}</span>
        <span class="ae-pill ae-pill--neutral vm-term-pill">{{ transportBadge }}</span>
        <span v-if="!isMobile" class="vm-term-target mono" :title="terminal.target_summary">
          {{ terminal.target_summary }}
        </span>
      </div>
      <div class="vm-term-bar__right" @mousedown.stop>
        <template v-if="isMobile">
          <button
            type="button"
            class="vm-term-mini-btn mono"
            aria-label="Decrease terminal font size"
            @pointerdown.prevent
            @click="adjustFontSize(-1)"
          >
            A-
          </button>
          <button
            type="button"
            class="vm-term-mini-btn mono"
            aria-label="Increase terminal font size"
            @pointerdown.prevent
            @click="adjustFontSize(1)"
          >
            A+
          </button>
          <button
            type="button"
            class="vm-term-mini-btn"
            aria-label="Reconnect terminal stream"
            @pointerdown.prevent
            @click="connect(true)"
          >
            ↻
          </button>
          <button
            type="button"
            class="vm-term-mini-btn vm-term-mini-btn--close"
            aria-label="Close & terminate session"
            @click="emit('close', terminal.id)"
          >
            ×
          </button>
        </template>
        <template v-else>
          <button
            type="button"
            class="ae-btn ae-btn--ghost ae-btn--xs"
            :title="
              isMacPlatform
                ? 'Copy selected text (Cmd+C — hold Option while dragging if app mouse mode is active)'
                : 'Copy selected text (Ctrl+C / Ctrl+Shift+C — hold Shift while dragging if app mouse mode is active)'
            "
            @mousedown.prevent
            @click="copySelection"
          >
            {{ copiedSelection ? 'Copied' : 'Copy' }}
          </button>
          <button
            type="button"
            class="ae-btn ae-btn--ghost ae-btn--xs"
            title="Reconnect terminal stream"
            @click="connect(true)"
          >
            Reconnect
          </button>
          <button
            type="button"
            class="ae-btn ae-btn--ghost ae-btn--xs vm-term-close"
            title="Close & terminate session"
            @click="emit('close', terminal.id)"
          >
            ×
          </button>
        </template>
      </div>
    </div>
    <div
      ref="hostEl"
      class="vm-term-canvas"
      @click="focusTerminal"
      @mouseup="onCanvasMouseUp"
      @contextmenu.prevent.stop="openCanvasContextMenu"
    />

    <!-- Right-Click Terminal Context Menu -->
    <Teleport to="body">
      <div
        v-if="canvasCtxMenu"
        class="vm-ctx-backdrop"
        @click="closeCanvasContextMenu"
        @contextmenu.prevent="closeCanvasContextMenu"
      >
        <div
          class="vm-ctx-menu"
          role="menu"
          aria-label="VM terminal actions"
          :style="{ left: `${canvasCtxMenu.x}px`, top: `${canvasCtxMenu.y}px` }"
          @click.stop
        >
          <div class="vm-ctx-menu__header">
            <span class="vm-ctx-menu__title">{{ terminal.label }}</span>
            <span class="vm-ctx-menu__sub mono">{{ terminal.target_summary }}</span>
          </div>

          <button
            type="button"
            class="vm-ctx-item"
            role="menuitem"
            :disabled="!canvasCtxMenu.selection"
            @click="ctxCopySelection"
          >
            <span>Copy Selection</span>
            <span class="vm-ctx-kbd mono">{{ isMacPlatform ? '⌘C' : 'Ctrl+C' }}</span>
          </button>
          <button
            type="button"
            class="vm-ctx-item"
            role="menuitem"
            @click="ctxPasteClipboard"
          >
            <span>Paste</span>
            <span class="vm-ctx-kbd mono">Ctrl+Shift+V</span>
          </button>
          <button
            type="button"
            class="vm-ctx-item"
            role="menuitem"
            @click="ctxSelectAll"
          >
            <span>Select All</span>
          </button>

          <div class="vm-ctx-sep" />

          <button
            type="button"
            class="vm-ctx-item"
            role="menuitem"
            @click="ctxClearTerminal"
          >
            <span>Clear Scrollback</span>
          </button>
          <div class="vm-ctx-zoom-row">
            <span class="vm-ctx-zoom-label">Font Size</span>
            <div class="vm-ctx-zoom-controls">
              <button
                type="button"
                class="vm-ctx-zoom-btn mono"
                title="Decrease font size"
                @click="adjustFontSize(-1)"
              >
                A-
              </button>
              <button
                type="button"
                class="vm-ctx-zoom-btn mono"
                title="Reset font size"
                @click="resetFontSize"
              >
                {{ fontSize }}px
              </button>
              <button
                type="button"
                class="vm-ctx-zoom-btn mono"
                title="Increase font size"
                @click="adjustFontSize(1)"
              >
                A+
              </button>
            </div>
          </div>
          <button
            type="button"
            class="vm-ctx-item"
            role="menuitem"
            @click="ctxReconnectTerminal"
          >
            <span>Reconnect Stream</span>
          </button>

          <div class="vm-ctx-sep" />

          <button
            type="button"
            class="vm-ctx-item vm-ctx-item--danger"
            role="menuitem"
            @click="ctxCloseTerminal"
          >
            <span>Close Terminal</span>
          </button>
        </div>
      </div>
    </Teleport>

    <!-- Touch / Mobile SSH Extra-Keys Bar -->
    <div v-if="isMobile" class="vm-term-keys" role="toolbar" aria-label="Terminal extra keys">
      <button
        type="button"
        class="vm-key vm-key--mod"
        :class="{ 'vm-key--armed': ctrlArmed }"
        @pointerdown.prevent
        @click="toggleCtrlArmed"
      >
        CTRL
      </button>
      <button type="button" class="vm-key" @pointerdown.prevent @click="sendExtraKey('\x1b')">ESC</button>
      <button type="button" class="vm-key" @pointerdown.prevent @click="sendExtraKey('\t')">TAB</button>
      <button type="button" class="vm-key vm-key--arrow" aria-label="Up arrow" @pointerdown.prevent @click="sendExtraKey('\x1b[A')">↑</button>
      <button type="button" class="vm-key vm-key--arrow" aria-label="Down arrow" @pointerdown.prevent @click="sendExtraKey('\x1b[B')">↓</button>
      <button type="button" class="vm-key vm-key--arrow" aria-label="Left arrow" @pointerdown.prevent @click="sendExtraKey('\x1b[D')">←</button>
      <button type="button" class="vm-key vm-key--arrow" aria-label="Right arrow" @pointerdown.prevent @click="sendExtraKey('\x1b[C')">→</button>
      <button type="button" class="vm-key" @pointerdown.prevent @click="sendExtraKey('\x03')">^C</button>
      <button type="button" class="vm-key" @pointerdown.prevent @click="sendExtraKey('\x04')">^D</button>
      <button type="button" class="vm-key" @pointerdown.prevent @click="sendExtraKey('\x0c')">^L</button>
      <button type="button" class="vm-key" @pointerdown.prevent @click="sendExtraKey('|')">|</button>
      <button type="button" class="vm-key" @pointerdown.prevent @click="sendExtraKey('/')">/</button>
      <button type="button" class="vm-key" @pointerdown.prevent @click="sendExtraKey('~')">~</button>
      <button type="button" class="vm-key" @pointerdown.prevent @click="sendExtraKey('-')">-</button>
      <button type="button" class="vm-key" @pointerdown.prevent @click="pasteClipboard">Paste</button>
    </div>
  </div>
</template>

<style scoped>
.vm-term-pane {
  display: flex;
  flex-direction: column;
  min-width: 0;
  min-height: 0;
  width: 100%;
  height: 100%;
  background: var(--ae-term-bg);
  color: var(--ae-term-fg);
  border: 1px solid var(--ae-border-subtle);
  border-radius: 6px;
  overflow: hidden;
}

.vm-term-pane--active {
  border-color: var(--ae-accent-border);
}

.vm-term-bar {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  padding: 5px 10px;
  background: var(--ae-bg-rail);
  border-bottom: 1px solid var(--ae-border-subtle);
  flex-shrink: 0;
}

.vm-term-bar__left {
  display: flex;
  align-items: center;
  gap: 7px;
  min-width: 0;
}

.vm-term-bar__right {
  display: flex;
  align-items: center;
  gap: 4px;
  flex-shrink: 0;
}

.vm-term-dot {
  width: 7px;
  height: 7px;
  border-radius: 999px;
  flex-shrink: 0;
  background: var(--ae-text-muted);
}

.vm-term-dot--live {
  background: var(--ae-emerald-fg, #1cc88a);
  box-shadow: 0 0 6px rgba(28, 200, 138, 0.55);
}

.vm-term-dot--warn {
  background: var(--ae-amber-fg, #f5b025);
}

.vm-term-dot--dead {
  background: var(--ae-rose-fg, #f9685d);
}

.vm-term-label {
  font-size: 12px;
  font-weight: 600;
  color: var(--ae-text-primary);
  white-space: nowrap;
}

.vm-term-pill {
  font-size: 10px;
  padding: 1px 6px;
}

.vm-term-target {
  font-size: 11px;
  color: var(--ae-text-muted);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.vm-term-close {
  font-size: 14px;
  line-height: 1;
  padding: 2px 6px;
}

.vm-term-canvas {
  flex: 1 1 auto;
  min-height: 0;
  padding: 6px 8px;
  background: var(--ae-term-bg);
  overflow: hidden;
}

.vm-term-canvas :deep(.xterm) {
  height: 100%;
  background-color: transparent !important;
}

.vm-term-canvas :deep(.xterm-viewport),
.vm-term-canvas :deep(.xterm-screen) {
  background-color: transparent !important;
}

.vm-term-canvas :deep(.xterm-viewport) {
  overflow-y: auto !important;
  -webkit-overflow-scrolling: touch;
}

/* Mobile edge-to-edge terminal + compact header + SSH extra-keys bar */
.vm-term-pane--mobile {
  border: 0;
  border-radius: 0;
}

.vm-term-pane--mobile .vm-term-bar {
  padding: 5px 8px;
  gap: 6px;
}

.vm-term-pane--mobile .vm-term-canvas,
.vm-term-pane--mobile .vm-term-canvas :deep(.xterm),
.vm-term-pane--mobile .vm-term-canvas :deep(.xterm-screen),
.vm-term-pane--mobile .vm-term-canvas :deep(.xterm-viewport) {
  touch-action: none !important;
  overscroll-behavior: contain;
}

.vm-term-pane--mobile .vm-term-label {
  max-width: 44vw;
  overflow: hidden;
  text-overflow: ellipsis;
}

.vm-term-pane--mobile .vm-term-canvas {
  padding: 4px 6px;
}

.vm-term-mini-btn {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  min-width: 30px;
  height: 28px;
  padding: 0 7px;
  border-radius: 6px;
  border: 1px solid var(--ae-border-subtle);
  background: var(--ae-bg-hover);
  color: var(--ae-text-secondary);
  font-size: 11.5px;
  font-weight: 600;
  cursor: pointer;
}

.vm-term-mini-btn:active {
  background: var(--ae-bg-active);
}

.vm-term-mini-btn--close {
  font-size: 16px;
  color: var(--ae-rose-fg);
}

.vm-term-keys {
  display: flex;
  align-items: center;
  gap: 5px;
  padding: 6px 8px;
  background: var(--ae-bg-rail);
  border-top: 1px solid var(--ae-border-subtle);
  overflow-x: auto;
  flex-shrink: 0;
  -webkit-overflow-scrolling: touch;
  scrollbar-width: none;
}

.vm-term-keys::-webkit-scrollbar {
  display: none;
}

.vm-key {
  flex: 0 0 auto;
  min-width: 38px;
  height: 34px;
  padding: 0 10px;
  border-radius: 6px;
  border: 1px solid var(--ae-border-subtle);
  background: var(--ae-bg-surface);
  color: var(--ae-text-primary);
  font-family: var(--ae-font-mono);
  font-size: 12px;
  font-weight: 600;
  cursor: pointer;
  user-select: none;
  display: inline-flex;
  align-items: center;
  justify-content: center;
}

.vm-key:active {
  background: var(--ae-bg-elevated);
  transform: scale(0.96);
}

.vm-key--arrow {
  min-width: 36px;
  padding: 0 8px;
  font-size: 14px;
}

.vm-key--armed {
  background: var(--ae-accent-primary, #006fff);
  border-color: var(--ae-accent-primary, #006fff);
  color: #fff;
}

.vm-ctx-backdrop {
  position: fixed;
  inset: 0;
  z-index: 95;
}

.vm-ctx-menu {
  position: fixed;
  width: 216px;
  padding: 6px;
  border-radius: 8px;
  background: var(--ae-bg-elevated);
  border: 1px solid var(--ae-border-default);
  box-shadow: var(--ae-shadow-popover);
  display: flex;
  flex-direction: column;
  gap: 2px;
}

.vm-ctx-menu__header {
  padding: 5px 8px 7px;
  border-bottom: 1px solid var(--ae-border-subtle);
  margin-bottom: 3px;
  display: flex;
  flex-direction: column;
  gap: 2px;
}

.vm-ctx-menu__title {
  font-size: 12.5px;
  font-weight: 600;
  color: var(--ae-text-primary);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.vm-ctx-menu__sub {
  font-size: 10px;
  color: var(--ae-text-muted);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.vm-ctx-item {
  width: 100%;
  padding: 7px 9px;
  border: none;
  border-radius: 5px;
  background: transparent;
  color: var(--ae-text-secondary);
  font-size: 12.5px;
  text-align: left;
  cursor: pointer;
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  transition: background var(--ae-duration-fast) var(--ae-ease-standard);
}

.vm-ctx-item:hover:not(:disabled) {
  background: var(--ae-bg-hover);
  color: var(--ae-text-primary);
}

.vm-ctx-item:disabled {
  opacity: 0.42;
  cursor: default;
}

.vm-ctx-item--danger {
  color: var(--ae-rose-fg);
}

.vm-ctx-item--danger:hover:not(:disabled) {
  background: var(--ae-rose-bg);
  color: var(--ae-rose-fg);
}

.vm-ctx-kbd {
  font-size: 10px;
  color: var(--ae-text-muted);
  flex-shrink: 0;
}

.vm-ctx-sep {
  height: 1px;
  background: var(--ae-border-subtle);
  margin: 4px 2px;
}

.vm-ctx-zoom-row {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 6px;
  padding: 4px 9px;
}

.vm-ctx-zoom-label {
  font-size: 12px;
  color: var(--ae-text-secondary);
}

.vm-ctx-zoom-controls {
  display: inline-flex;
  align-items: center;
  gap: 3px;
}

.vm-ctx-zoom-btn {
  padding: 2px 6px;
  border-radius: 4px;
  border: 1px solid var(--ae-border-subtle);
  background: var(--ae-bg-surface);
  color: var(--ae-text-secondary);
  font-size: 10.5px;
  cursor: pointer;
}

.vm-ctx-zoom-btn:hover {
  background: var(--ae-bg-hover);
  color: var(--ae-text-primary);
  border-color: var(--ae-border-default);
}
</style>
