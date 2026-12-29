<script setup lang="ts">
import { isEndedSessionResponse, SessionEndedError } from '../utils/sessionEnded';
import { computed, nextTick, onActivated, onMounted, onUnmounted, ref, watch } from 'vue';
import { Terminal, type ILink } from '@xterm/xterm';
import { FitAddon } from '@xterm/addon-fit';
import '@xterm/xterm/css/xterm.css';
import { useAppStore } from '@/stores/app';
import { useSettingsStore } from '@/stores/settings';
import { isAndroidNativeApp, openAuthBrowser, triggerHaptic } from '@/services/androidBridge';
import { isLocalhostUrl, isSafeBearerEndpoint } from '@/services/endpointRace';
import { getFreshCloudSession } from '@/services/driveSync';
import {
  resolveActiveTerminalTheme,
  terminalContrastRatioForMode,
} from '@/utils/terminalTheme';
import { buildTmuxWsUrl, safeHttpUrl } from '@/utils/urlSafety';
import {
  copyTextToClipboard,
  detectIsMac,
  isCopyShortcut,
  isPasteShortcut,
  sanitizeTerminalPaste,
} from '@/utils/terminalPaste';
import {
  clearScheduledWrites,
  enqueueScheduledWrite,
  flushScheduledWritesNow,
  isPaneForeground,
} from '@/utils/tmuxWriteScheduler';

/** Fixed for the lifetime of the page, so it is read once rather than per keystroke. */
const isMacPlatform = detectIsMac(typeof navigator === 'undefined' ? undefined : navigator);

const props = withDefaults(
  defineProps<{
    agentId: string;
    sessionLabel?: string;
    visible?: boolean;
  }>(),
  {
    visible: true,
  }
);

const app = useAppStore();
const settings = useSettingsStore();

const isAndroid = isAndroidNativeApp();
const isTouchViewport = ref(false);
const showMobileKeybar = computed(() => isAndroid || isTouchViewport.value);
const showDirectInput = ref(false);
const directInputText = ref('');
const directInputEl = ref<HTMLInputElement | null>(null);

const poolEl = ref<HTMLElement | null>(null);
const connState = ref<'connecting' | 'connected' | 'disconnected' | 'ended'>('connecting');
const historyState = ref<'idle' | 'loading' | 'reloading' | 'ready'>('loading');
const hasReceivedOutput = ref(false);
const attachCmd = ref('');
const copied = ref(false);
const copiedSelection = ref(false);
const hasActiveSelection = ref(false);
const canvasCtxMenu = ref<{ x: number; y: number; selection: string } | null>(null);
let copiedSelectionTimer: ReturnType<typeof setTimeout> | null = null;
function flashCopiedSelection() {
  copiedSelection.value = true;
  if (copiedSelectionTimer) clearTimeout(copiedSelectionTimer);
  copiedSelectionTimer = setTimeout(() => {
    copiedSelection.value = false;
    copiedSelectionTimer = null;
  }, 1400);
}
const recoveryBanner = ref<string | null>(null);
/** Name of the remote machine this terminal is waiting on while its host is slow or unreachable. */
const waitingHost = ref<string | null>(null);
const rebuilding = ref(false);

const TERM_FONT_KEY = 'metrodeck_term_font_size';
function loadTermFontSize(): number {
  const fallback = isAndroidNativeApp() ? 13 : 15;
  try {
    const raw = localStorage.getItem(TERM_FONT_KEY);
    const parsed = raw ? Number.parseInt(raw, 10) : NaN;
    if (Number.isFinite(parsed) && parsed >= 11 && parsed <= 22) return parsed;
  } catch {
    // ignore storage errors
  }
  return fallback;
}
const termFontSize = ref<number>(loadTermFontSize());

function adjustTermFontSize(delta: number) {
  const next = Math.min(22, Math.max(11, termFontSize.value + delta));
  if (next === termFontSize.value) return;
  termFontSize.value = next;
  try {
    localStorage.setItem(TERM_FONT_KEY, String(next));
  } catch {
    // ignore storage errors
  }
  for (const p of panes.values()) {
    if (!p.disposed) {
      p.term.options.fontSize = next;
    }
  }
  if (isAndroid) triggerHaptic('tick');
  requestAnimationFrame(() => scheduleActiveResize());
}

const MAX_WARM_PANES = isAndroid ? 3 : 8;
const MOBILE_SCROLLBACK = 600;
const DESKTOP_SCROLLBACK = 2000;
// Generous: preparing a remote terminal can mean recreating its tmux pane and resuming the agent on a
// busy host, and the daemon's own forwarding to that host gives up at ~15s.
const ENSURE_TIMEOUT_MS = 20000;
const PEER_RETRY_BASE_MS = 2000;
const PEER_RETRY_MAX_MS = 15000;

/**
 * The session lives on another machine that didn't answer. Opening the terminal against the connected
 * daemon instead can never work (it only attaches its own tmux sessions), so wait and retry the host.
 */
class PeerUnavailableError extends Error {
  constructor(readonly hostName: string) {
    super(`${hostName} is not answering`);
  }
}
const WS_CONNECT_TIMEOUT_MS = 8000;
const TMUX_HISTORY_SETTLE_MS = 240;
const TMUX_HISTORY_MAX_STREAM_MS = 1400;
const TMUX_HISTORY_FALLBACK_MS = 2800;
const TMUX_RECOVER_FALLBACK_MS = 3600;
const WS_RESIZE_DEBOUNCE_MS = 120;
const TOUCH_SCROLL_STEP_PX = 22;
const TMUX_URL_RE = /https?:\/\/[^\s<>"')\]}>]+/g;

interface TerminalPane {
  agentId: string;
  el: HTMLDivElement;
  term: Terminal;
  fitAddon: FitAddon;
  ws: WebSocket | null;
  connState: 'connecting' | 'connected' | 'disconnected' | 'ended';
  historyState: 'idle' | 'loading' | 'reloading' | 'ready';
  hasReceivedOutput: boolean;
  pendingResetOnFirstFrame: boolean;
  firstByteAt: number;
  historySettleTimer: ReturnType<typeof setTimeout> | null;
  historyFallbackTimer: ReturnType<typeof setTimeout> | null;
  wsResizeTimer: ReturnType<typeof setTimeout> | null;
  connectSeq: number;
  connectingSince: number;
  connectTimer: ReturnType<typeof setTimeout> | null;
  attachCmd: string;
  recoveryNote: string | null;
  waitingOnHost: string | null;
  peerRetries: number;
  recoveryTimer: ReturnType<typeof setTimeout> | null;
  lastSentCols: number;
  lastSentRows: number;
  lastReclaimAt: number;
  lastUsedAt: number;
  reconnectTimer: ReturnType<typeof setTimeout> | null;
  pendingWrites: Array<Uint8Array | string>;
  pendingBytes: number;
  writeRafId: number | null;
  bgWriteTimer: ReturnType<typeof setTimeout> | null;
  termDataSeq: number;
  cleanupFns: Array<() => void>;
  disposed: boolean;
}

const panes = new Map<string, TerminalPane>();
let resizeObs: ResizeObserver | null = null;
let resizeRaf: number | null = null;
let disposed = false;

let keyRepeatDelayTimer: ReturnType<typeof setTimeout> | null = null;
let keyRepeatIntervalTimer: ReturnType<typeof setInterval> | null = null;

function stopKeyRepeat() {
  if (keyRepeatDelayTimer) {
    clearTimeout(keyRepeatDelayTimer);
    keyRepeatDelayTimer = null;
  }
  if (keyRepeatIntervalTimer) {
    clearInterval(keyRepeatIntervalTimer);
    keyRepeatIntervalTimer = null;
  }
}

function updateTouchViewport() {
  if (typeof window === 'undefined') return;
  const coarse = window.matchMedia?.('(pointer: coarse)').matches ?? false;
  const hasTouch = 'ontouchstart' in window || (navigator.maxTouchPoints ?? 0) > 0;
  isTouchViewport.value = coarse || (hasTouch && window.innerWidth <= 900);
}

function sendPaneInput(pane: TerminalPane | undefined | null, data: string): boolean {
  if (!pane || pane.disposed || !data) return false;
  if (pane.ws && pane.ws.readyState === WebSocket.OPEN) {
    pane.ws.send(JSON.stringify({ type: 'input', data }));
    return true;
  }
  return false;
}

function sendActiveKey(data: string, withHaptic = true) {
  const pane = panes.get(props.agentId);
  if (!pane) return;
  if (withHaptic && isAndroid) {
    triggerHaptic('tick');
  }
  sendPaneInput(pane, data);
}

function startKeyRepeat(data: string) {
  stopKeyRepeat();
  sendActiveKey(data, true);
  keyRepeatDelayTimer = setTimeout(() => {
    keyRepeatDelayTimer = null;
    keyRepeatIntervalTimer = setInterval(() => {
      sendActiveKey(data, false);
    }, 75);
  }, 350);
}

function toggleDirectInput() {
  showDirectInput.value = !showDirectInput.value;
  if (isAndroid) triggerHaptic('tick');
  void nextTick(() => {
    scheduleActiveResize();
    if (showDirectInput.value) {
      directInputEl.value?.focus();
    } else {
      focusActive();
    }
  });
}

function sendDirectInput(withEnter: boolean) {
  const pane = panes.get(props.agentId);
  if (!pane) return;
  const text = directInputText.value;
  const payload = withEnter ? `${text}\r` : text;
  if (!payload) return;
  if (sendPaneInput(pane, payload)) {
    directInputText.value = '';
    if (isAndroid) triggerHaptic('tick');
  }
}

function currentTerminalTheme() {
  return resolveActiveTerminalTheme(settings.theme, settings.themePreset);
}

function applyThemeToAllPanes() {
  const nextTheme = currentTerminalTheme();
  const nextContrast = terminalContrastRatioForMode(settings.theme);
  for (const pane of panes.values()) {
    if (pane.disposed) continue;
    pane.term.options.theme = nextTheme;
    pane.term.options.minimumContrastRatio = nextContrast;
    try {
      pane.term.refresh(0, Math.max(0, pane.term.rows - 1));
    } catch {
      // ignore refresh errors on hidden panes
    }
  }
}

const activeAgentId = computed(() => props.agentId);

function buildWsUrl(
  agentId: string,
  cols: number,
  rows: number,
  baseOverride?: string,
  tokenOverride?: string
): string {
  return buildTmuxWsUrl({
    agentId,
    cols,
    rows,
    defaultServerUrl: settings.serverUrl,
    defaultAuthToken: settings.authToken,
    baseOverride,
    tokenOverride,
    isSafeEndpoint: isSafeBearerEndpoint,
  });
}

function syncHeaderFromPane(pane: TerminalPane) {
  if (props.agentId === pane.agentId) {
    connState.value = pane.connState;
    historyState.value = pane.historyState;
    hasReceivedOutput.value = pane.hasReceivedOutput;
    attachCmd.value = pane.attachCmd;
    recoveryBanner.value = pane.recoveryNote;
    waitingHost.value = pane.connState === 'connecting' ? pane.waitingOnHost : null;
    hasActiveSelection.value = pane.term.hasSelection();
  }
}

const tmuxHeaderStatus = computed<{
  label: string;
  tone: 'ok' | 'sync' | 'warn' | 'off';
  spinning: boolean;
}>(() => {
  if (rebuilding.value) {
    return { label: 'rebuilding terminal history…', tone: 'sync', spinning: true };
  }
  if (connState.value === 'connecting' && waitingHost.value) {
    return { label: `waiting for ${waitingHost.value}…`, tone: 'warn', spinning: true };
  }
  if (connState.value === 'connecting') {
    return {
      label: hasReceivedOutput.value ? 'reconnecting terminal…' : 'connecting terminal…',
      tone: 'warn',
      spinning: true,
    };
  }
  if (connState.value === 'ended') {
    return { label: 'session ended', tone: 'off', spinning: false };
  }
  if (connState.value === 'disconnected') {
    return { label: 'reconnecting terminal…', tone: 'off', spinning: false };
  }
  if (historyState.value === 'loading') {
    return { label: 'loading terminal history…', tone: 'sync', spinning: true };
  }
  if (historyState.value === 'reloading') {
    return { label: 'reloading terminal history…', tone: 'sync', spinning: true };
  }
  return { label: 'terminal attached', tone: 'ok', spinning: false };
});

const tmuxCanvasBanner = computed<{
  label: string;
  centered: boolean;
} | null>(() => {
  if (!props.agentId) return null;
  if (rebuilding.value) {
    return { label: 'Rebuilding terminal history…', centered: !hasReceivedOutput.value };
  }
  if (connState.value === 'connecting' && waitingHost.value) {
    return {
      label: `Waiting for ${waitingHost.value} to answer… Retrying automatically.`,
      centered: !hasReceivedOutput.value,
    };
  }
  if (connState.value === 'connecting') {
    return {
      label: hasReceivedOutput.value ? 'Reconnecting to terminal…' : 'Connecting to terminal…',
      centered: !hasReceivedOutput.value,
    };
  }
  if (connState.value === 'ended') {
    return {
      label: 'This session has ended. It no longer exists on the machine that ran it.',
      centered: true,
    };
  }
  if (connState.value === 'disconnected') {
    return {
      label: 'Reconnecting to terminal…',
      centered: !hasReceivedOutput.value,
    };
  }
  if (historyState.value === 'loading') {
    return { label: 'Loading terminal history…', centered: !hasReceivedOutput.value };
  }
  if (historyState.value === 'reloading') {
    return { label: 'Reloading terminal history…', centered: !hasReceivedOutput.value };
  }
  return null;
});

function clearPaneHistoryTimers(pane: TerminalPane) {
  if (pane.historySettleTimer) {
    clearTimeout(pane.historySettleTimer);
    pane.historySettleTimer = null;
  }
  if (pane.historyFallbackTimer) {
    clearTimeout(pane.historyFallbackTimer);
    pane.historyFallbackTimer = null;
  }
}

function schedulePaneHistoryFallback(pane: TerminalPane, seq: number, timeoutMs: number) {
  if (pane.historyFallbackTimer) {
    clearTimeout(pane.historyFallbackTimer);
    pane.historyFallbackTimer = null;
  }
  pane.historyFallbackTimer = setTimeout(() => {
    pane.historyFallbackTimer = null;
    if (seq !== pane.connectSeq || pane.disposed) return;
    if (pane.historyState === 'loading' || pane.historyState === 'reloading') {
      pane.historyState = 'ready';
      syncHeaderFromPane(pane);
    }
  }, timeoutMs);
}

function notePaneHistoryFrame(pane: TerminalPane, seq: number) {
  const wasEmpty = !pane.hasReceivedOutput;
  pane.hasReceivedOutput = true;
  if (pane.historyState !== 'loading' && pane.historyState !== 'reloading') {
    if (wasEmpty) syncHeaderFromPane(pane);
    return;
  }
  if (pane.historyFallbackTimer) {
    clearTimeout(pane.historyFallbackTimer);
    pane.historyFallbackTimer = null;
  }
  const now = Date.now();
  if (!pane.firstByteAt) {
    pane.firstByteAt = now;
  }
  if (wasEmpty) {
    syncHeaderFromPane(pane);
  }
  if (now - pane.firstByteAt >= TMUX_HISTORY_MAX_STREAM_MS) {
    clearPaneHistoryTimers(pane);
    pane.historyState = 'ready';
    syncHeaderFromPane(pane);
    return;
  }
  if (pane.historySettleTimer) {
    clearTimeout(pane.historySettleTimer);
  }
  pane.historySettleTimer = setTimeout(() => {
    pane.historySettleTimer = null;
    if (seq !== pane.connectSeq || pane.disposed) return;
    if (pane.historyState === 'loading' || pane.historyState === 'reloading') {
      pane.historyState = 'ready';
      syncHeaderFromPane(pane);
    }
  }, TMUX_HISTORY_SETTLE_MS);
}

function hasUsableLayout(): boolean {
  const el = poolEl.value;
  if (!el) return false;
  return el.clientWidth > 40 && el.clientHeight > 40;
}

function fitPaneIfNeeded(pane: TerminalPane, sendOverWs = true, immediateWs = false) {
  if (pane.disposed || !hasUsableLayout()) return;
  try {
    const proposed = pane.fitAddon.proposeDimensions();
    if (
      proposed &&
      proposed.cols > 0 &&
      proposed.rows > 0 &&
      (proposed.cols !== pane.term.cols || proposed.rows !== pane.term.rows)
    ) {
      pane.term.resize(proposed.cols, proposed.rows);
    }
  } catch {
    return;
  }
  const cols = pane.term.cols;
  const rows = pane.term.rows;
  if (cols <= 0 || rows <= 0) return;

  if (
    sendOverWs &&
    pane.ws &&
    pane.ws.readyState === WebSocket.OPEN &&
    (cols !== pane.lastSentCols || rows !== pane.lastSentRows)
  ) {
    const flushResize = () => {
      pane.wsResizeTimer = null;
      if (pane.disposed || !pane.ws || pane.ws.readyState !== WebSocket.OPEN) return;
      const curCols = pane.term.cols;
      const curRows = pane.term.rows;
      if (curCols <= 0 || curRows <= 0) return;
      if (curCols === pane.lastSentCols && curRows === pane.lastSentRows) return;
      pane.lastSentCols = curCols;
      pane.lastSentRows = curRows;
      pane.ws.send(JSON.stringify({ type: 'resize', cols: curCols, rows: curRows }));
    };

    if (pane.wsResizeTimer) {
      clearTimeout(pane.wsResizeTimer);
      pane.wsResizeTimer = null;
    }
    if (immediateWs) {
      flushResize();
    } else {
      // Debounce WS resize frames so sidebar drags / mobile keyboard animations don't flood Ink with SIGWINCH
      pane.wsResizeTimer = setTimeout(flushResize, WS_RESIZE_DEBOUNCE_MS);
    }
  }
}

function flushPaneWrites(pane: TerminalPane) {
  pane.writeRafId = null;
  if (pane.bgWriteTimer !== null) {
    clearTimeout(pane.bgWriteTimer);
    pane.bgWriteTimer = null;
  }
  pane.pendingBytes = 0;
  if (pane.disposed || pane.pendingWrites.length === 0) {
    pane.pendingWrites.length = 0;
    return;
  }
  const batch = pane.pendingWrites.splice(0, pane.pendingWrites.length);
  // Coalesce contiguous binary frames into a single Uint8Array write so xterm.js parses once per frame
  let binAcc: Uint8Array[] = [];
  let binTotal = 0;
  const flushBin = () => {
    if (binAcc.length === 0) return;
    if (binAcc.length === 1) {
      pane.term.write(binAcc[0]);
    } else {
      const merged = new Uint8Array(binTotal);
      let offset = 0;
      for (const b of binAcc) {
        merged.set(b, offset);
        offset += b.byteLength;
      }
      pane.term.write(merged);
    }
    binAcc = [];
    binTotal = 0;
  };
  for (const chunk of batch) {
    if (chunk instanceof Uint8Array) {
      binAcc.push(chunk);
      binTotal += chunk.byteLength;
    } else {
      flushBin();
      pane.term.write(chunk);
    }
  }
  flushBin();
}

function enqueuePaneWrite(pane: TerminalPane, data: Uint8Array | string) {
  if (pane.disposed) return;
  const foreground = isPaneForeground({
    isActivePane: pane.agentId === props.agentId,
    componentVisible: props.visible,
    documentHidden: typeof document !== 'undefined' && document.hidden,
  });
  enqueueScheduledWrite(pane, data, foreground, () => flushPaneWrites(pane));
}

function flushPaneWritesImmediately(pane: TerminalPane) {
  if (pane.disposed) return;
  flushScheduledWritesNow(pane, () => flushPaneWrites(pane));
}

function clearPanePendingWrites(pane: TerminalPane) {
  clearScheduledWrites(pane);
}

function closePaneSocket(pane: TerminalPane) {
  clearPanePendingWrites(pane);
  clearPaneHistoryTimers(pane);
  if (pane.wsResizeTimer) {
    clearTimeout(pane.wsResizeTimer);
    pane.wsResizeTimer = null;
  }
  if (pane.reconnectTimer) {
    clearTimeout(pane.reconnectTimer);
    pane.reconnectTimer = null;
  }
  if (pane.connectTimer) {
    clearTimeout(pane.connectTimer);
    pane.connectTimer = null;
  }
  if (pane.ws) {
    pane.ws.onopen = null;
    pane.ws.onclose = null;
    pane.ws.onerror = null;
    pane.ws.onmessage = null;
    try {
      pane.ws.close();
    } catch {
      // ignore
    }
    pane.ws = null;
  }
}

function disposePane(pane: TerminalPane) {
  pane.disposed = true;
  pane.connectSeq += 1;
  if (pane.recoveryTimer) {
    clearTimeout(pane.recoveryTimer);
    pane.recoveryTimer = null;
  }
  closePaneSocket(pane);
  for (const fn of pane.cleanupFns) {
    try {
      fn();
    } catch {
      // ignore
    }
  }
  pane.cleanupFns = [];
  try {
    pane.term.dispose();
  } catch {
    // ignore
  }
  pane.el.remove();
  panes.delete(pane.agentId);
}

function evictLruIfNeeded(keepAgentId: string) {
  if (panes.size < MAX_WARM_PANES) return;
  let oldest: TerminalPane | null = null;
  for (const pane of panes.values()) {
    if (pane.agentId === keepAgentId) continue;
    if (!oldest || pane.lastUsedAt < oldest.lastUsedAt) {
      oldest = pane;
    }
  }
  if (oldest) {
    disposePane(oldest);
  }
}

async function resolveWsTargetForAgent(
  agentId: string
): Promise<{ baseUrl?: string; authToken?: string }> {
  // Ensure OIDC JWT is fresh before opening WS (prevents 401 after phone wakes from pocket Doze)
  const freshSession = await getFreshCloudSession(false).catch(() => null);
  const activeToken = freshSession?.idToken || settings.authToken || '';

  const agent = app.agents.find((a) => a.entity_id === agentId);
  if (!agent?.infra_id || agent.infra_id === 'local-pc') {
    return activeToken ? { authToken: activeToken } : {};
  }
  // Skip redundant POST /tmux/ensure round-trip when the agent is already hosted on the
  // currently connected daemon (e.g. mobile connected directly to homelab) — `/tmux/ws` ensures it!
  if (app.lastConnectedInfraId && agent.infra_id === app.lastConnectedInfraId) {
    return activeToken ? { authToken: activeToken } : {};
  }
  const hostName =
    app.managedInfras.find((i) => i.id === agent.infra_id)?.name?.trim() || 'the host machine';
  const controller = new AbortController();
  const ensureTimer = setTimeout(() => controller.abort(), ENSURE_TIMEOUT_MS);
  try {
    const base = settings.serverUrl.replace(/\/+$/, '');
    const headers: Record<string, string> = {};
    if (activeToken && isSafeBearerEndpoint(base)) headers.Authorization = `Bearer ${activeToken}`;
    const loopbackToken = app.loopbackTokenForUrl(base);
    if (loopbackToken) headers['X-MetroDeck-Loopback-Token'] = loopbackToken;
    const resp = await fetch(`${base}/api/v1/agents/${encodeURIComponent(agentId)}/tmux/ensure`, {
      method: 'POST',
      headers,
      signal: controller.signal,
    });
    if (!resp.ok) {
      const body = await resp.json().catch(() => null);
      if (isEndedSessionResponse(resp.status, body)) throw new SessionEndedError(agentId);
      throw new PeerUnavailableError(hostName);
    }
    // The session is ready on its host. Open the terminal through the daemon we're connected to,
    // which relays it to that host, rather than straight at `peer_base_url`: the desktop web view
    // can be blocked from plaintext LAN/Tailscale WebSockets (the attempt fails before any packet
    // leaves), while the daemon reaches the host fine.
  } catch (err) {
    if (err instanceof SessionEndedError || err instanceof PeerUnavailableError) throw err;
    // Timeout or network failure reaching the connected daemon's ensure for a remote session.
    throw new PeerUnavailableError(hostName);
  } finally {
    clearTimeout(ensureTimer);
  }
  return activeToken ? { authToken: activeToken } : {};
}

function connectPane(pane: TerminalPane, resetBeforeConnect = false) {
  const seq = ++pane.connectSeq;
  closePaneSocket(pane);
  if (disposed || pane.disposed) return;
  // Never open or reconnect streaming WebSockets while backgrounded/screen-off
  if (typeof document !== 'undefined' && document.hidden) {
    pane.connState = 'disconnected';
    pane.connectingSince = 0;
    syncHeaderFromPane(pane);
    return;
  }

  // On Tauri Android, the embedded client-only core runs on loopback (`127.0.0.1`) and resolves
  // remote compute sessions to their peer host (`peer_base_url`) via `/tmux/ensure` below.
  if (resetBeforeConnect) {
    pane.term.reset();
    pane.hasReceivedOutput = false;
    pane.pendingResetOnFirstFrame = false;
  } else if (pane.hasReceivedOutput) {
    // Defer reset until the first frame of the fresh attach arrives (zero black flash + zero ghost lines)
    pane.pendingResetOnFirstFrame = true;
  }

  pane.connState = 'connecting';
  pane.historyState = pane.hasReceivedOutput ? 'reloading' : 'loading';
  pane.firstByteAt = 0;
  pane.connectingSince = Date.now();
  syncHeaderFromPane(pane);

  fitPaneIfNeeded(pane, false);
  const cols = pane.term.cols || 120;
  const rows = pane.term.rows || 36;
  pane.lastSentCols = cols;
  pane.lastSentRows = rows;

  const openSocket = (target?: { baseUrl?: string; authToken?: string }) => {
    if (seq !== pane.connectSeq || disposed || pane.disposed) return;
    const effectiveBase = target?.baseUrl || settings.serverUrl;
    if (isAndroidNativeApp() && isLocalhostUrl(effectiveBase)) {
      pane.connState = 'disconnected';
      pane.connectingSince = 0;
      syncHeaderFromPane(pane);
      return;
    }
    const socket = new WebSocket(
      buildWsUrl(pane.agentId, cols, rows, target?.baseUrl, target?.authToken)
    );
    socket.binaryType = 'arraybuffer';
    pane.ws = socket;

    // Guard against half-open mobile sockets hanging forever in WebSocket.CONNECTING
    pane.connectTimer = setTimeout(() => {
      pane.connectTimer = null;
      if (seq !== pane.connectSeq || disposed || pane.disposed || pane.ws !== socket) return;
      if (socket.readyState === WebSocket.CONNECTING) {
        closePaneSocket(pane);
        pane.connState = 'disconnected';
        pane.connectingSince = 0;
        syncHeaderFromPane(pane);
        pane.reconnectTimer = setTimeout(() => {
          if (seq === pane.connectSeq && !disposed && !pane.disposed) {
            connectPane(pane, false);
          }
        }, 1200);
      }
    }, WS_CONNECT_TIMEOUT_MS);

    socket.onopen = () => {
      if (seq !== pane.connectSeq || pane.disposed || pane.ws !== socket) return;
      if (pane.connectTimer) {
        clearTimeout(pane.connectTimer);
        pane.connectTimer = null;
      }
      pane.connectingSince = 0;
      pane.connState = 'connected';
      pane.waitingOnHost = null;
      pane.peerRetries = 0;
      pane.historyState = pane.hasReceivedOutput ? 'reloading' : 'loading';
      pane.firstByteAt = 0;
      schedulePaneHistoryFallback(pane, seq, TMUX_HISTORY_FALLBACK_MS);
      syncHeaderFromPane(pane);
      // Only send a resize if container dimensions changed while the WS handshake was in flight.
      if (props.visible && props.agentId === pane.agentId) {
        fitPaneIfNeeded(pane, true, true);
        if (!showDirectInput.value) {
          pane.term.focus();
        }
      }
    };

    socket.onmessage = (ev) => {
      if (seq !== pane.connectSeq || pane.disposed || pane.ws !== socket) return;
      if (ev.data instanceof ArrayBuffer) {
        if (pane.pendingResetOnFirstFrame) {
          pane.pendingResetOnFirstFrame = false;
          clearPanePendingWrites(pane);
          pane.term.reset();
        }
        enqueuePaneWrite(pane, new Uint8Array(ev.data));
        notePaneHistoryFrame(pane, seq);
      } else if (typeof ev.data === 'string') {
        // Intercept server JSON metadata frame (`attached`) without writing it to xterm.
        if (ev.data.startsWith('{')) {
          try {
            const parsed = JSON.parse(ev.data) as {
              type?: string;
              attach_command?: string;
              recovered?: boolean;
              conversation_id?: string | null;
              mode?: string | null;
            };
            if (parsed.type === 'attached') {
              if (parsed.attach_command) {
                pane.attachCmd = parsed.attach_command;
              }
              if (parsed.recovered) {
                const shortId = parsed.conversation_id
                  ? parsed.conversation_id.slice(0, 8)
                  : 'transcript';
                const modeSuffix = parsed.mode ? ` · ${parsed.mode}` : '';
                pane.recoveryNote = `recovered ${shortId}${modeSuffix}`;
                pane.historyState = 'reloading';
                schedulePaneHistoryFallback(pane, seq, TMUX_RECOVER_FALLBACK_MS);
                if (pane.recoveryTimer) clearTimeout(pane.recoveryTimer);
                pane.recoveryTimer = setTimeout(() => {
                  pane.recoveryNote = null;
                  pane.recoveryTimer = null;
                  syncHeaderFromPane(pane);
                }, 8000);
              }
              syncHeaderFromPane(pane);
              return;
            }
          } catch {
            // Not JSON control frame — fall through and render as terminal text
          }
        }
        if (pane.pendingResetOnFirstFrame) {
          pane.pendingResetOnFirstFrame = false;
          clearPanePendingWrites(pane);
          pane.term.reset();
        }
        enqueuePaneWrite(pane, ev.data);
        notePaneHistoryFrame(pane, seq);
      }
    };

    socket.onerror = () => {
      if (seq !== pane.connectSeq || pane.disposed || pane.ws !== socket) return;
      clearPaneHistoryTimers(pane);
      if (pane.connectTimer) {
        clearTimeout(pane.connectTimer);
        pane.connectTimer = null;
      }
      pane.connState = 'disconnected';
      pane.connectingSince = 0;
      syncHeaderFromPane(pane);
    };

    socket.onclose = () => {
      if (seq !== pane.connectSeq || pane.disposed || pane.ws !== socket) return;
      clearPaneHistoryTimers(pane);
      if (pane.connectTimer) {
        clearTimeout(pane.connectTimer);
        pane.connectTimer = null;
      }
      pane.ws = null;
      pane.connState = 'disconnected';
      pane.connectingSince = 0;
      syncHeaderFromPane(pane);
      pane.reconnectTimer = setTimeout(() => {
        if (seq === pane.connectSeq && !disposed && !pane.disposed) {
          connectPane(pane, false);
        }
      }, 2200);
    };
  };

  void resolveWsTargetForAgent(pane.agentId)
    .then((target) => {
      if (seq !== pane.connectSeq || disposed || pane.disposed) return;
      openSocket(target);
    })
    .catch((err) => {
      if (seq !== pane.connectSeq || disposed || pane.disposed) return;
      if (err instanceof SessionEndedError) {
        // Gone on its host: stop retrying, say so, and refresh the list so it drops out.
        pane.connState = 'ended';
        pane.connectingSince = 0;
        syncHeaderFromPane(pane);
        void app.refreshAll(true);
        return;
      }
      if (err instanceof PeerUnavailableError) {
        // Keep showing "waiting for <host>" and retry the host with backoff, never the local daemon.
        pane.waitingOnHost = err.hostName;
        pane.connectingSince = Date.now();
        syncHeaderFromPane(pane);
        const delay = Math.min(PEER_RETRY_BASE_MS * 2 ** pane.peerRetries, PEER_RETRY_MAX_MS);
        pane.peerRetries += 1;
        if (pane.reconnectTimer) clearTimeout(pane.reconnectTimer);
        pane.reconnectTimer = setTimeout(() => {
          pane.reconnectTimer = null;
          if (seq === pane.connectSeq && !disposed && !pane.disposed) connectPane(pane, false);
        }, delay);
        return;
      }
      openSocket({});
    });
}

let lastTouchScrollEndedAt = 0;

function dispatchPaneScrollStep(pane: TerminalPane, direction: -1 | 1) {
  if (pane.disposed) return;
  const col = Math.max(1, Math.floor((pane.term.cols || 80) / 2));
  const row = Math.max(1, Math.floor((pane.term.rows || 24) / 2));

  if (pane.term.modes.mouseTrackingMode !== 'none') {
    // SGR mouse wheel: 64 = wheel up (older history), 65 = wheel down (newer output)
    const btn = direction < 0 ? 64 : 65;
    sendPaneInput(pane, `\x1b[<${btn};${col};${row}M`);
  } else if (pane.term.buffer.active.type === 'alternate') {
    // Fallback for alternate-screen apps without mouse tracking (e.g. less, man)
    sendPaneInput(pane, direction < 0 ? '\x1b[A' : '\x1b[B');
  } else {
    pane.term.scrollLines(direction);
  }
}

function attachMobileTouchScroll(pane: TerminalPane) {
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

  const drainAccum = () => {
    while (Math.abs(accumY) >= TOUCH_SCROLL_STEP_PX) {
      if (accumY > 0) {
        // Finger drags downward -> scroll UP into older history
        accumY -= TOUCH_SCROLL_STEP_PX;
        dispatchPaneScrollStep(pane, -1);
      } else {
        // Finger drags upward -> scroll DOWN toward newer output
        accumY += TOUCH_SCROLL_STEP_PX;
        dispatchPaneScrollStep(pane, 1);
      }
    }
  };

  const onTouchStart = (ev: TouchEvent) => {
    stopMomentum();
    if (ev.touches.length !== 1) {
      verticalDrag = false;
      return;
    }
    const touch = ev.touches[0];
    startX = touch.clientX;
    startY = touch.clientY;
    lastY = touch.clientY;
    lastTime = performance.now();
    accumY = 0;
    velocityY = 0;
    verticalDrag = false;
  };

  const onTouchMove = (ev: TouchEvent) => {
    if (ev.touches.length !== 1) return;
    const touch = ev.touches[0];
    const dx = touch.clientX - startX;
    const totalDy = touch.clientY - startY;

    if (!verticalDrag && (Math.abs(totalDy) > 6 || Math.abs(dx) > 6)) {
      if (Math.abs(totalDy) >= Math.abs(dx)) {
        verticalDrag = true;
      } else {
        return;
      }
    }

    if (!verticalDrag) return;
    if (ev.cancelable) {
      ev.preventDefault();
    }
    ev.stopPropagation();

    const now = performance.now();
    const dt = Math.max(4, now - lastTime);
    const stepDy = touch.clientY - lastY;
    lastY = touch.clientY;
    lastTime = now;
    // Exponential moving average velocity in px/ms for smooth momentum flicks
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
    lastTouchScrollEndedAt = Date.now();

    if (Math.abs(velocityY) < 0.22) {
      accumY = 0;
      velocityY = 0;
      return;
    }

    let prevFrame = performance.now();
    const tickMomentum = (now: number) => {
      if (pane.disposed) {
        momentumRafId = null;
        return;
      }
      const frameDt = Math.min(32, Math.max(4, now - prevFrame));
      prevFrame = now;
      accumY += velocityY * frameDt;
      drainAccum();
      velocityY *= Math.pow(0.92, frameDt / 16);
      if (Math.abs(velocityY) >= 0.05) {
        momentumRafId = requestAnimationFrame(tickMomentum);
      } else {
        momentumRafId = null;
        accumY = 0;
        velocityY = 0;
      }
    };
    momentumRafId = requestAnimationFrame(tickMomentum);
  };

  const onTouchCancel = () => {
    stopMomentum();
    if (verticalDrag) {
      lastTouchScrollEndedAt = Date.now();
    }
    verticalDrag = false;
    accumY = 0;
    velocityY = 0;
  };

  pane.el.addEventListener('touchstart', onTouchStart, { passive: true, capture: true });
  pane.el.addEventListener('touchmove', onTouchMove, { passive: false, capture: true });
  pane.el.addEventListener('touchend', onTouchEnd, { passive: true, capture: true });
  pane.el.addEventListener('touchcancel', onTouchCancel, { passive: true, capture: true });

  pane.cleanupFns.push(() => {
    stopMomentum();
    pane.el.removeEventListener('touchstart', onTouchStart, true);
    pane.el.removeEventListener('touchmove', onTouchMove, true);
    pane.el.removeEventListener('touchend', onTouchEnd, true);
    pane.el.removeEventListener('touchcancel', onTouchCancel, true);
  });
}

function attachAndroidTextareaFixes(pane: TerminalPane) {
  const ta = pane.term.textarea;
  if (!ta) return;

  ta.setAttribute('autocomplete', 'off');
  ta.setAttribute('autocorrect', 'off');
  ta.setAttribute('autocapitalize', 'none');
  ta.setAttribute('spellcheck', 'false');
  ta.setAttribute('enterkeyhint', 'send');
  ta.setAttribute('data-gramm', 'false');

  if (!isAndroid) return;

  let inComposition = false;
  const onCompStart = () => {
    inComposition = true;
  };
  const onCompEnd = () => {
    inComposition = false;
  };

  // Gboard often swallows `.` or single punctuation chars after space inside xterm's CompositionHelper.
  // Intercept in capture phase when not mid-composition so punctuation is delivered exactly once.
  const onBeforeInput = (ev: InputEvent) => {
    if (inComposition || ev.isComposing) return;
    if (ev.inputType !== 'insertText' || typeof ev.data !== 'string') return;
    const ch = ev.data;
    const isSinglePunct =
      ch.length === 1 && /^[.,;:!?/\\\-_@#$%^&*()+=[\]{}<>|~`'"]$/.test(ch);
    if (!isSinglePunct) return;

    if (ev.cancelable) {
      ev.preventDefault();
      ev.stopImmediatePropagation();
      sendPaneInput(pane, ch);
      return;
    }

    const seqBefore = pane.termDataSeq;
    setTimeout(() => {
      if (!pane.disposed && pane.termDataSeq === seqBefore) {
        sendPaneInput(pane, ch);
      }
    }, 24);
  };

  ta.addEventListener('compositionstart', onCompStart, true);
  ta.addEventListener('compositionend', onCompEnd, true);
  ta.addEventListener('beforeinput', onBeforeInput as EventListener, true);

  pane.cleanupFns.push(() => {
    ta.removeEventListener('compositionstart', onCompStart, true);
    ta.removeEventListener('compositionend', onCompEnd, true);
    ta.removeEventListener('beforeinput', onBeforeInput as EventListener, true);
  });
}

function registerTmuxLinkProvider(pane: TerminalPane) {
  const disposable = pane.term.registerLinkProvider({
    provideLinks(bufferLineNumber: number, callback: (links: ILink[] | undefined) => void) {
      const buf = pane.term.buffer.active;
      const lineIdx = bufferLineNumber - 1;
      if (lineIdx < 0 || lineIdx >= buf.length) {
        callback(undefined);
        return;
      }

      // Join soft-wrapped logical lines so long URLs wrapping across narrow screens remain clickable
      let firstIdx = lineIdx;
      while (firstIdx > 0 && buf.getLine(firstIdx)?.isWrapped) {
        firstIdx -= 1;
      }
      let lastIdx = lineIdx;
      while (lastIdx + 1 < buf.length && buf.getLine(lastIdx + 1)?.isWrapped) {
        lastIdx += 1;
      }

      let fullText = '';
      for (let r = firstIdx; r <= lastIdx; r++) {
        const l = buf.getLine(r);
        if (!l) continue;
        fullText += l.translateToString(r === lastIdx);
      }

      const cols = Math.max(1, pane.term.cols);
      const links: ILink[] = [];
      TMUX_URL_RE.lastIndex = 0;
      let match: RegExpExecArray | null;
      while ((match = TMUX_URL_RE.exec(fullText)) !== null) {
        const raw = match[0];
        const candidate = raw.replace(/[.,;:!?]+$/, '');
        const url = safeHttpUrl(candidate);
        if (!url) continue;

        const startOffset = match.index;
        const endOffset = startOffset + candidate.length - 1;
        const startY = firstIdx + 1 + Math.floor(startOffset / cols);
        const startX = (startOffset % cols) + 1;
        const endY = firstIdx + 1 + Math.floor(endOffset / cols);
        const endX = (endOffset % cols) + 1;

        if (bufferLineNumber < startY || bufferLineNumber > endY) continue;

        links.push({
          range: {
            start: { x: startX, y: startY },
            end: { x: endX, y: endY },
          },
          text: url,
          decorations: {
            pointerCursor: true,
            underline: true,
          },
          activate(_ev: MouseEvent, text: string) {
            const safe = safeHttpUrl(text);
            if (!safe) return;
            if (isAndroidNativeApp()) {
              openAuthBrowser(safe);
            } else {
              window.open(safe, '_blank', 'noopener,noreferrer');
            }
          },
        });
      }

      callback(links.length > 0 ? links : undefined);
    },
  });

  pane.cleanupFns.push(() => disposable.dispose());
}

function getOrCreatePane(agentId: string): TerminalPane | null {
  const existing = panes.get(agentId);
  if (existing && !existing.disposed) {
    existing.lastUsedAt = Date.now();
    return existing;
  }
  if (!poolEl.value || disposed) return null;

  evictLruIfNeeded(agentId);

  const el = document.createElement('div');
  el.className = 'tmux-pane';
  poolEl.value.appendChild(el);

  const term = new Terminal({
    cursorBlink: !isAndroid && props.visible && agentId === props.agentId,
    cursorStyle: 'bar',
    fontFamily: settings.resolvedMonoFontStack,
    fontSize: termFontSize.value,
    lineHeight: 1.3,
    fontWeight: '500',
    fontWeightBold: '700',
    minimumContrastRatio: terminalContrastRatioForMode(settings.theme),
    scrollback: isAndroid ? MOBILE_SCROLLBACK : DESKTOP_SCROLLBACK,
    macOptionClickForcesSelection: true,
    theme: currentTerminalTheme(),
  });

  const fitAddon = new FitAddon();
  term.loadAddon(fitAddon);
  term.open(el);

  const pane: TerminalPane = {
    agentId,
    el,
    term,
    fitAddon,
    ws: null,
    connState: 'disconnected',
    historyState: 'idle',
    hasReceivedOutput: false,
    pendingResetOnFirstFrame: false,
    firstByteAt: 0,
    historySettleTimer: null,
    historyFallbackTimer: null,
    wsResizeTimer: null,
    connectSeq: 0,
    connectingSince: 0,
    connectTimer: null,
    attachCmd: '',
    recoveryNote: null,
    waitingOnHost: null,
    peerRetries: 0,
    recoveryTimer: null,
    lastSentCols: 0,
    lastSentRows: 0,
    lastReclaimAt: 0,
    lastUsedAt: Date.now(),
    reconnectTimer: null,
    pendingWrites: [],
    pendingBytes: 0,
    writeRafId: null,
    bgWriteTimer: null,
    termDataSeq: 0,
    cleanupFns: [],
    disposed: false,
  };

  // Hand copy/paste shortcuts back cleanly:
  // - Ctrl+C (when text is selected), Ctrl+Shift+C, and Cmd+C copy the xterm selection directly
  //   with a non-HTTPS / WebView fallback instead of sending `^C` (SIGINT).
  // - Returning `false` for paste shortcuts makes xterm bail out before cancelling keydown so
  //   the native `paste` fires and our capture-phase sanitizer cleans it before `term.paste()`.
  let copyTimer: ReturnType<typeof setTimeout> | null = null;
  let lastCopiedText = '';
  const triggerInstantCopy = (force = false) => {
    if (!term.hasSelection()) return;
    const text = term.getSelection();
    if (!text || (!force && text === lastCopiedText)) return;
    lastCopiedText = text;
    void copyTextToClipboard(text).then((ok) => {
      if (ok) flashCopiedSelection();
    });
  };

  term.attachCustomKeyEventHandler((ev) => {
    if (isCopyShortcut(ev, isMacPlatform, term.hasSelection())) {
      ev.preventDefault();
      if (term.hasSelection()) {
        triggerInstantCopy(true);
      }
      return false;
    }
    if (isPasteShortcut(ev, isMacPlatform)) return false;
    return true;
  });

  if (term.textarea) {
    const ta = term.textarea;
    const onPasteCapture = (ev: ClipboardEvent) => {
      const raw = ev.clipboardData?.getData('text/plain');
      if (typeof raw !== 'string') return;
      ev.preventDefault();
      ev.stopImmediatePropagation();
      const cleaned = sanitizeTerminalPaste(raw);
      if (cleaned) {
        term.paste(cleaned);
      }
    };
    const onCopyCapture = (ev: ClipboardEvent) => {
      if (!term.hasSelection()) return;
      const sel = term.getSelection();
      if (!sel) return;
      if (ev.clipboardData) {
        ev.clipboardData.setData('text/plain', sel);
        ev.preventDefault();
        ev.stopImmediatePropagation();
        lastCopiedText = sel;
        flashCopiedSelection();
      }
    };
    ta.addEventListener('paste', onPasteCapture, true);
    ta.addEventListener('copy', onCopyCapture, true);
    pane.cleanupFns.push(() => {
      ta.removeEventListener('paste', onPasteCapture, true);
      ta.removeEventListener('copy', onCopyCapture, true);
    });
  }

  term.onData((data) => {
    pane.termDataSeq += 1;
    sendPaneInput(pane, data);
  });

  attachAndroidTextareaFixes(pane);
  attachMobileTouchScroll(pane);
  registerTmuxLinkProvider(pane);

  // Select -> instant copy to clipboard (mouse drag, Shift/Option+drag, double/triple-click)
  term.onSelectionChange(() => {
    if (copyTimer) clearTimeout(copyTimer);
    const selected = term.hasSelection();
    if (agentId === activeAgentId.value) {
      hasActiveSelection.value = selected;
    }
    if (!selected) {
      lastCopiedText = '';
      return;
    }
    copyTimer = setTimeout(() => triggerInstantCopy(false), 180);
  });
  const onMouseUp = (ev: MouseEvent) => {
    if (ev.button === 2) return;
    if (copyTimer) clearTimeout(copyTimer);
    if (term.hasSelection()) {
      triggerInstantCopy(false);
    }
  };
  el.addEventListener('mouseup', onMouseUp);
  pane.cleanupFns.push(() => {
    if (copyTimer) clearTimeout(copyTimer);
    el.removeEventListener('mouseup', onMouseUp);
  });

  panes.set(agentId, pane);
  // Only connect once the Tmux tab is visible and has real pixel dimensions; connecting while
  // hidden opens a phantom client at fallback cols/rows that fights active clients for geometry.
  if (props.visible && hasUsableLayout()) {
    connectPane(pane, false);
  }
  return pane;
}

function reclaimPaneGeometry(pane: TerminalPane) {
  if (pane.disposed || !props.visible || !hasUsableLayout()) return;
  if (!pane.ws || pane.ws.readyState !== WebSocket.OPEN) return;
  const now = Date.now();
  if (now - pane.lastReclaimAt < 400) return;
  pane.lastReclaimAt = now;
  fitPaneIfNeeded(pane, false);
  const cols = pane.term.cols;
  const rows = pane.term.rows;
  if (cols <= 0 || rows <= 0) return;
  pane.lastSentCols = cols;
  pane.lastSentRows = rows;
  pane.ws.send(JSON.stringify({ type: 'refresh', cols, rows }));
}

function syncPaneCursorBlink(activeAgentId: string | null) {
  const allowBlink = !isAndroid && props.visible;
  for (const p of panes.values()) {
    if (p.disposed) continue;
    const shouldBlink = allowBlink && p.agentId === activeAgentId;
    if (p.term.options.cursorBlink !== shouldBlink) {
      p.term.options.cursorBlink = shouldBlink;
    }
  }
}

function activateSession(agentId: string) {
  if (!agentId || disposed || !poolEl.value) return;
  if (!props.visible) return;

  const pane = getOrCreatePane(agentId);
  if (!pane) return;

  for (const p of panes.values()) {
    const isActive = p.agentId === agentId;
    p.el.classList.toggle('tmux-pane--active', isActive);
  }
  syncPaneCursorBlink(agentId);

  syncHeaderFromPane(pane);
  flushPaneWritesImmediately(pane);

  const stuckConnecting =
    pane.connState === 'connecting' &&
    pane.connectingSince > 0 &&
    Date.now() - pane.connectingSince > WS_CONNECT_TIMEOUT_MS;
  const needsConnect =
    pane.connState !== 'ended' &&
    (!pane.ws || pane.connState === 'disconnected' || stuckConnecting);
  if (needsConnect) {
    requestAnimationFrame(() => {
      if (props.agentId !== pane.agentId || !props.visible || pane.disposed) return;
      connectPane(pane, false);
    });
    return;
  }

  requestAnimationFrame(() => {
    if (props.agentId === pane.agentId && props.visible) {
      // Reclaim tmux window geometry even when local cols === lastSentCols (e.g. another client
      // like a phone resized the shared tmux window while this warm desktop pane stayed open).
      reclaimPaneGeometry(pane);
      if (!showDirectInput.value) {
        pane.term.focus();
      }
    }
  });
}

function scheduleActiveResize() {
  if (!props.visible) return;
  if (resizeRaf !== null) cancelAnimationFrame(resizeRaf);
  resizeRaf = requestAnimationFrame(() => {
    resizeRaf = null;
    const active = panes.get(props.agentId);
    if (active && props.visible) {
      fitPaneIfNeeded(active, true);
    }
  });
}

function handleWindowResize() {
  updateTouchViewport();
  scheduleActiveResize();
}

function kickActiveIfStuck() {
  if (disposed || !props.agentId || !props.visible) return;
  const active = panes.get(props.agentId);
  if (!active || active.disposed) return;
  if (active.connState === 'ended') return;
  const stuckConnecting =
    active.connState === 'connecting' &&
    active.connectingSince > 0 &&
    Date.now() - active.connectingSince > 5000;
  const deadSocket =
    !active.ws ||
    active.ws.readyState === WebSocket.CLOSED ||
    active.ws.readyState === WebSocket.CLOSING;
  if (active.connState === 'disconnected' || stuckConnecting || deadSocket) {
    connectPane(active, false);
  } else if (active.connState === 'connected') {
    reclaimPaneGeometry(active);
  }
}

let mobileHideSuspendTimer: ReturnType<typeof setTimeout> | null = null;

function clearMobileHideSuspendTimer() {
  if (mobileHideSuspendTimer !== null) {
    clearTimeout(mobileHideSuspendTimer);
    mobileHideSuspendTimer = null;
  }
}

function suspendAllPaneSockets() {
  for (const pane of panes.values()) {
    if (pane.disposed) continue;
    pane.connectSeq += 1;
    closePaneSocket(pane);
    pane.connState = 'disconnected';
    pane.connectingSince = 0;
    if (pane.agentId === props.agentId) {
      syncHeaderFromPane(pane);
    }
  }
}

function handleVisibilityChange() {
  if (typeof document === 'undefined') return;
  if (document.visibilityState === 'visible') {
    clearMobileHideSuspendTimer();
    if (props.visible) {
      const active = panes.get(props.agentId);
      if (active && !active.disposed) {
        flushPaneWritesImmediately(active);
      }
      kickActiveIfStuck();
    }
  } else {
    // Immediately suspend live tmux WebSockets when backgrounded/screen-off so mobile radios
    // and xterm ANSI parsers enter deep sleep with zero streaming battery drain.
    clearMobileHideSuspendTimer();
    suspendAllPaneSockets();
  }
}

function redrawActive() {
  const pane = panes.get(props.agentId);
  if (!pane || pane.disposed) {
    if (props.agentId) activateSession(props.agentId);
    return;
  }
  fitPaneIfNeeded(pane, false);
  if (pane.ws && pane.ws.readyState === WebSocket.OPEN) {
    pane.term.reset();
    const cols = pane.term.cols || 120;
    const rows = pane.term.rows || 36;
    pane.lastSentCols = cols;
    pane.lastSentRows = rows;
    pane.ws.send(JSON.stringify({ type: 'refresh', cols, rows }));
    if (!showDirectInput.value) {
      pane.term.focus();
    }
  } else {
    connectPane(pane, true);
  }
}

function reconnectActive() {
  const pane = panes.get(props.agentId);
  if (pane) {
    connectPane(pane, true);
  } else {
    activateSession(props.agentId);
  }
}

async function rebuildFromTranscript() {
  if (!props.agentId || rebuilding.value) return;
  rebuilding.value = true;
  try {
    if (app.cloudSession) {
      await getFreshCloudSession(false).catch(() => null);
    }
    const target = await resolveWsTargetForAgent(props.agentId);
    const base = (target.baseUrl || settings.serverUrl).replace(/\/+$/, '');
    const tok = target.authToken || settings.authToken;
    const headers: Record<string, string> = { 'Content-Type': 'application/json' };
    if (tok) headers.Authorization = `Bearer ${tok}`;
    const loopbackToken = app.loopbackTokenForUrl(base);
    if (loopbackToken) headers['X-MetroDeck-Loopback-Token'] = loopbackToken;
    await fetch(
      `${base}/api/v1/agents/${encodeURIComponent(props.agentId)}/tmux/recover`,
      {
        method: 'POST',
        headers,
        body: JSON.stringify({ force: true }),
      }
    );
    reconnectActive();
  } catch {
    reconnectActive();
  } finally {
    rebuilding.value = false;
  }
}

function focusActive() {
  if (Date.now() - lastTouchScrollEndedAt < 350) return;
  const pane = panes.get(props.agentId);
  pane?.term.focus();
}

async function copyAttachCommand() {
  if (!attachCmd.value) return;
  const ok = await copyTextToClipboard(attachCmd.value);
  if (ok) {
    copied.value = true;
    setTimeout(() => {
      copied.value = false;
    }, 1800);
  }
}

function getActivePane(): TerminalPane | undefined {
  return panes.get(props.agentId);
}

function copyActiveSelection() {
  const pane = getActivePane();
  if (!pane) return;
  const sel = pane.term.getSelection();
  if (!sel) return;
  void copyTextToClipboard(sel).then((ok) => {
    if (ok) flashCopiedSelection();
  });
}

function openTmuxContextMenu(ev: MouseEvent) {
  const pane = getActivePane();
  const menuW = 216;
  const menuH = 220;
  const x = Math.min(ev.clientX, Math.max(8, window.innerWidth - menuW - 8));
  const y = Math.min(ev.clientY, Math.max(8, window.innerHeight - menuH - 8));
  const selection = pane?.term.getSelection() ?? '';
  canvasCtxMenu.value = { x, y, selection };
}

function closeTmuxContextMenu() {
  canvasCtxMenu.value = null;
}

function ctxCopySelection() {
  const pane = getActivePane();
  const sel = canvasCtxMenu.value?.selection || pane?.term.getSelection() || '';
  closeTmuxContextMenu();
  if (!sel) return;
  void copyTextToClipboard(sel).then((ok) => {
    if (ok) flashCopiedSelection();
  });
  pane?.term.focus();
}

function ctxPasteClipboard() {
  closeTmuxContextMenu();
  const pane = getActivePane();
  if (!pane) return;
  void navigator.clipboard
    ?.readText()
    .then((txt) => {
      const cleaned = sanitizeTerminalPaste(txt ?? '');
      if (cleaned) pane.term.paste(cleaned);
    })
    .catch(() => {});
  pane.term.focus();
}

function ctxSelectAll() {
  closeTmuxContextMenu();
  const pane = getActivePane();
  pane?.term.selectAll();
  if (pane?.term.hasSelection()) {
    hasActiveSelection.value = true;
  }
  pane?.term.focus();
}

onMounted(() => {
  updateTouchViewport();
  if (!poolEl.value) return;

  resizeObs = new ResizeObserver(() => {
    scheduleActiveResize();
  });
  resizeObs.observe(poolEl.value);
  window.addEventListener('resize', handleWindowResize);
  window.addEventListener('online', kickActiveIfStuck);
  window.addEventListener('focus', kickActiveIfStuck);
  document.addEventListener('visibilitychange', handleVisibilityChange);

  if (document.fonts?.ready) {
    void document.fonts.ready.then(() => {
      scheduleActiveResize();
    });
  }

  if (props.agentId) {
    activateSession(props.agentId);
  }
});

// When <KeepAlive> reactivates WorkView, the browser resets .xterm-viewport.scrollTop to 0.
// Sync xterm's DOM viewport back to its actual buffer viewportY and reclaim tmux geometry.
onActivated(() => {
  if (disposed || !props.visible || !props.agentId) return;
  const pane = panes.get(props.agentId);
  if (!pane || pane.disposed) return;
  flushPaneWritesImmediately(pane);
  void nextTick(() => {
    requestAnimationFrame(() => {
      if (disposed || pane.disposed || !props.visible) return;
      try {
        const buf = pane.term.buffer.active;
        if (buf.viewportY >= buf.baseY) {
          pane.term.scrollToBottom();
        } else {
          pane.term.scrollToLine(buf.viewportY);
        }
      } catch {
        // ignore
      }
      scheduleActiveResize();
      reclaimPaneGeometry(pane);
    });
  });
});

watch(
  () => [props.agentId, props.visible] as const,
  ([nextId, isVisible], [prevId]) => {
    if (isVisible) {
      clearMobileHideSuspendTimer();
      if (nextId) {
        activateSession(nextId);
      }
      scheduleActiveResize();
      setTimeout(() => {
        if (!disposed && props.visible) scheduleActiveResize();
      }, 120);
    } else {
      if (prevId) panes.get(prevId)?.term.blur();
      if (nextId) panes.get(nextId)?.term.blur();
      syncPaneCursorBlink(null);
      // On mobile/touch viewports, suspend tmux WebSockets shortly after switching back to Chat
      // so background PTY streams don't keep cellular/Wi-Fi radios awake while reading Chat.
      if (isTouchViewport.value && mobileHideSuspendTimer === null) {
        mobileHideSuspendTimer = setTimeout(() => {
          mobileHideSuspendTimer = null;
          if (!disposed && !props.visible) {
            suspendAllPaneSockets();
          }
        }, 6000);
      }
    }
  }
);

watch(
  () => [settings.theme, settings.themePreset] as const,
  () => {
    void nextTick(() => {
      requestAnimationFrame(() => {
        if (!disposed) applyThemeToAllPanes();
      });
    });
  }
);

// Reconnect warm panes cleanly if serverUrl or authToken changes
watch(
  () => settings.resolvedMonoFontStack,
  (stack) => {
    for (const pane of panes.values()) {
      if (pane.disposed) continue;
      pane.term.options.fontFamily = stack;
      if (props.visible && pane.agentId === props.agentId) {
        fitPaneIfNeeded(pane, true, true);
      }
    }
  }
);

watch(
  () => [settings.serverUrl, settings.authToken] as const,
  () => {
    for (const pane of panes.values()) {
      if (props.visible && pane.agentId === props.agentId) {
        connectPane(pane, true);
      } else {
        // Close stale-auth hidden sockets without eagerly reopening them until viewed
        pane.connectSeq += 1;
        closePaneSocket(pane);
        pane.connState = 'disconnected';
        pane.connectingSince = 0;
      }
    }
  }
);

// Immediately revive disconnected active terminal pane the moment the daemon link comes back online
watch(
  () => app.syncState,
  (nextState, prevState) => {
    if (nextState === 'live_sse' && prevState !== 'live_sse' && props.visible && props.agentId) {
      const active = panes.get(props.agentId);
      if (active && !active.disposed && active.connState !== 'connected') {
        connectPane(active, false);
      }
    }
  }
);

onUnmounted(() => {
  disposed = true;
  clearMobileHideSuspendTimer();
  stopKeyRepeat();
  if (resizeRaf !== null) cancelAnimationFrame(resizeRaf);
  window.removeEventListener('resize', handleWindowResize);
  window.removeEventListener('online', kickActiveIfStuck);
  window.removeEventListener('focus', kickActiveIfStuck);
  document.removeEventListener('visibilitychange', handleVisibilityChange);
  if (resizeObs) resizeObs.disconnect();
  for (const pane of Array.from(panes.values())) {
    disposePane(pane);
  }
});
</script>

<template>
  <div class="tmux-wrap">
    <div class="tmux-strip">
      <div class="tmux-strip__left">
        <span
          v-if="tmuxHeaderStatus.spinning"
          class="tmux-spinner"
          :class="{ 'tmux-spinner--warn': tmuxHeaderStatus.tone === 'warn' }"
          aria-hidden="true"
        />
        <span
          v-else
          class="tmux-dot"
          :class="{
            'tmux-dot--ok': tmuxHeaderStatus.tone === 'ok',
            'tmux-dot--sync': tmuxHeaderStatus.tone === 'sync',
            'tmux-dot--warn': tmuxHeaderStatus.tone === 'warn',
            'tmux-dot--off': tmuxHeaderStatus.tone === 'off',
          }"
        />
        <span class="mono" style="font-size: 11px; color: var(--ae-text-secondary)">
          {{ tmuxHeaderStatus.label }}
        </span>
        <span v-if="recoveryBanner" class="tmux-recovered-pill mono">
          {{ recoveryBanner }}
        </span>
      </div>

      <div class="tmux-strip__right">
        <button
          type="button"
          class="ae-btn ae-btn--ghost ae-btn--sm"
          :class="{ 'tmux-copied-pill': copiedSelection }"
          :title="
            isMacPlatform
              ? 'Copy selected text (Cmd+C — hold Option while dragging if app mouse mode is active)'
              : 'Copy selected text (Ctrl+C / Ctrl+Shift+C — hold Shift while dragging if app mouse mode is active)'
          "
          :disabled="!hasActiveSelection && !copiedSelection"
          @mousedown.prevent
          @click="copyActiveSelection"
        >
          {{ copiedSelection ? 'Copied' : 'Copy' }}
        </button>
        <div class="tmux-font-controls" role="group" aria-label="Terminal font size">
          <button
            type="button"
            class="ae-btn ae-btn--ghost ae-btn--sm mono"
            title="Decrease terminal font size"
            :disabled="termFontSize <= 11"
            @click="adjustTermFontSize(-1)"
          >
            A−
          </button>
          <span class="mono" style="font-size: 11px; color: var(--ae-text-muted); min-width: 28px; text-align: center">
            {{ termFontSize }}px
          </span>
          <button
            type="button"
            class="ae-btn ae-btn--ghost ae-btn--sm mono"
            title="Increase terminal font size"
            :disabled="termFontSize >= 22"
            @click="adjustTermFontSize(1)"
          >
            A+
          </button>
        </div>
        <button
          v-if="attachCmd"
          type="button"
          class="tmux-cmd-btn mono"
          :title="`Copy: ${attachCmd}`"
          @click="copyAttachCommand"
        >
          <span>{{ copied ? 'Copied!' : attachCmd }}</span>
        </button>
        <button
          type="button"
          class="ae-btn ae-btn--ghost ae-btn--sm"
          title="Clear local terminal glitches and force a clean full-width terminal redraw"
          @click="redrawActive"
        >
          Redraw
        </button>
        <button
          type="button"
          class="ae-btn ae-btn--ghost ae-btn--sm"
          title="Rebuild terminal session cleanly from its saved conversation transcript"
          :disabled="rebuilding"
          @click="rebuildFromTranscript"
        >
          {{ rebuilding ? 'Rebuilding…' : 'Rebuild' }}
        </button>
        <button
          type="button"
          class="ae-btn ae-btn--ghost ae-btn--sm"
          :class="{ 'tmux-reconnect-btn--alert': connState !== 'connected' }"
          @click="reconnectActive"
        >
          Reconnect
        </button>
      </div>
    </div>

    <div class="tmux-canvas-frame">
      <div
        ref="poolEl"
        class="tmux-pool"
        :class="{ 'tmux-pool--touch': showMobileKeybar }"
        :data-active-agent="activeAgentId"
        @click="focusActive"
        @contextmenu.prevent.stop="openTmuxContextMenu"
      />
      <Teleport to="body">
        <div
          v-if="canvasCtxMenu"
          class="tmux-ctx-backdrop"
          @click="closeTmuxContextMenu"
          @contextmenu.prevent="closeTmuxContextMenu"
        >
          <div
            class="tmux-ctx-menu"
            role="menu"
            aria-label="Terminal actions"
            :style="{ left: `${canvasCtxMenu.x}px`, top: `${canvasCtxMenu.y}px` }"
            @click.stop
          >
            <button
              type="button"
              class="tmux-ctx-item"
              role="menuitem"
              :disabled="!canvasCtxMenu.selection"
              @click="ctxCopySelection"
            >
              <span>Copy Selection</span>
              <span class="tmux-ctx-kbd mono">{{ isMacPlatform ? '⌘C' : 'Ctrl+C' }}</span>
            </button>
            <button
              type="button"
              class="tmux-ctx-item"
              role="menuitem"
              @click="ctxPasteClipboard"
            >
              <span>Paste</span>
              <span class="tmux-ctx-kbd mono">{{ isMacPlatform ? '⌘V' : 'Ctrl+V' }}</span>
            </button>
            <button
              type="button"
              class="tmux-ctx-item"
              role="menuitem"
              @click="ctxSelectAll"
            >
              <span>Select All</span>
            </button>
            <div class="tmux-ctx-sep" />
            <button
              type="button"
              class="tmux-ctx-item"
              role="menuitem"
              @click="
                closeTmuxContextMenu();
                redrawActive();
              "
            >
              <span>Redraw</span>
            </button>
          </div>
        </div>
      </Teleport>
      <Transition name="tmux-status-fade">
        <div
          v-if="tmuxCanvasBanner"
          class="tmux-status-overlay"
          :class="{ 'tmux-status-overlay--centered': tmuxCanvasBanner.centered }"
          role="status"
          aria-live="polite"
          aria-busy="true"
        >
          <div class="tmux-status-pill">
            <span class="tmux-spinner" aria-hidden="true" />
            <span class="mono">{{ tmuxCanvasBanner.label }}</span>
          </div>
        </div>
      </Transition>
    </div>

    <div v-if="showMobileKeybar && showDirectInput" class="tmux-direct-bar">
      <input
        ref="directInputEl"
        v-model="directInputText"
        type="text"
        class="tmux-direct-input mono"
        placeholder="Type text or command..."
        autocomplete="off"
        autocorrect="off"
        autocapitalize="none"
        spellcheck="false"
        enterkeyhint="send"
        @keydown.enter.prevent="sendDirectInput(true)"
      />
      <button
        type="button"
        class="tmux-direct-btn"
        title="Send text without Enter"
        @click="sendDirectInput(false)"
      >
        Text
      </button>
      <button
        type="button"
        class="tmux-direct-btn tmux-direct-btn--send"
        title="Send text with Enter"
        @click="sendDirectInput(true)"
      >
        Send
      </button>
    </div>

    <div v-if="showMobileKeybar" class="tmux-keybar" role="toolbar" aria-label="Terminal keys">
      <button
        type="button"
        class="tmux-key"
        @pointerdown.prevent="sendActiveKey('\x1b')"
      >
        Esc
      </button>
      <button
        type="button"
        class="tmux-key"
        @pointerdown.prevent="sendActiveKey('\t')"
      >
        Tab
      </button>
      <button
        type="button"
        class="tmux-key tmux-key--ctrl"
        @pointerdown.prevent="sendActiveKey('\x03')"
      >
        Ctrl+C
      </button>
      <button
        type="button"
        class="tmux-key tmux-key--nav"
        aria-label="Up arrow"
        @pointerdown.prevent="startKeyRepeat('\x1b[A')"
        @pointerup="stopKeyRepeat"
        @pointercancel="stopKeyRepeat"
        @pointerleave="stopKeyRepeat"
        @lostpointercapture="stopKeyRepeat"
      >
        ↑
      </button>
      <button
        type="button"
        class="tmux-key tmux-key--nav"
        aria-label="Down arrow"
        @pointerdown.prevent="startKeyRepeat('\x1b[B')"
        @pointerup="stopKeyRepeat"
        @pointercancel="stopKeyRepeat"
        @pointerleave="stopKeyRepeat"
        @lostpointercapture="stopKeyRepeat"
      >
        ↓
      </button>
      <button
        type="button"
        class="tmux-key tmux-key--nav"
        aria-label="Left arrow"
        @pointerdown.prevent="startKeyRepeat('\x1b[D')"
        @pointerup="stopKeyRepeat"
        @pointercancel="stopKeyRepeat"
        @pointerleave="stopKeyRepeat"
        @lostpointercapture="stopKeyRepeat"
      >
        ←
      </button>
      <button
        type="button"
        class="tmux-key tmux-key--nav"
        aria-label="Right arrow"
        @pointerdown.prevent="startKeyRepeat('\x1b[C')"
        @pointerup="stopKeyRepeat"
        @pointercancel="stopKeyRepeat"
        @pointerleave="stopKeyRepeat"
        @lostpointercapture="stopKeyRepeat"
      >
        →
      </button>
      <button
        type="button"
        class="tmux-key"
        @pointerdown.prevent="startKeyRepeat('\x1b[5~')"
        @pointerup="stopKeyRepeat"
        @pointercancel="stopKeyRepeat"
        @pointerleave="stopKeyRepeat"
        @lostpointercapture="stopKeyRepeat"
      >
        PgUp
      </button>
      <button
        type="button"
        class="tmux-key"
        @pointerdown.prevent="startKeyRepeat('\x1b[6~')"
        @pointerup="stopKeyRepeat"
        @pointercancel="stopKeyRepeat"
        @pointerleave="stopKeyRepeat"
        @lostpointercapture="stopKeyRepeat"
      >
        PgDn
      </button>
      <button
        type="button"
        class="tmux-key"
        aria-label="Backspace"
        @pointerdown.prevent="startKeyRepeat('\x7f')"
        @pointerup="stopKeyRepeat"
        @pointercancel="stopKeyRepeat"
        @pointerleave="stopKeyRepeat"
        @lostpointercapture="stopKeyRepeat"
      >
        Bksp
      </button>
      <button
        type="button"
        class="tmux-key tmux-key--enter"
        @pointerdown.prevent="sendActiveKey('\r')"
      >
        Enter
      </button>
      <button
        type="button"
        class="tmux-key tmux-key--toggle"
        :class="{ 'tmux-key--active': showDirectInput }"
        :aria-pressed="showDirectInput"
        @click="toggleDirectInput"
      >
        Type
      </button>
    </div>
  </div>
</template>

<style scoped>
.tmux-wrap {
  flex: 1;
  min-height: 0;
  display: flex;
  flex-direction: column;
  background: var(--ae-term-bg);
  color: var(--ae-term-fg);
}

.tmux-strip {
  min-height: 30px;
  padding: 4px 12px;
  background: var(--ae-bg-rail);
  border-bottom: 1px solid var(--ae-border-subtle);
  display: flex;
  align-items: center;
  justify-content: space-between;
  flex-wrap: wrap;
  gap: 6px 10px;
  flex-shrink: 0;
}

.tmux-strip__left,
.tmux-strip__right {
  display: flex;
  align-items: center;
  gap: 6px;
  min-width: 0;
  flex-wrap: wrap;
}

.tmux-font-controls {
  display: inline-flex;
  align-items: center;
  gap: 2px;
}

.tmux-reconnect-btn--alert {
  border-color: var(--ae-accent-border) !important;
  background: var(--ae-accent-primary-soft) !important;
  color: var(--ae-accent-primary) !important;
  font-weight: 600;
}

@media (max-width: 760px) {
  .tmux-cmd-btn {
    display: none;
  }

  .tmux-strip .ae-btn--sm {
    min-height: 30px !important;
    padding: 3px 8px !important;
    font-size: 11px !important;
  }
}

.tmux-dot {
  width: 7px;
  height: 7px;
  border-radius: 99px;
}

.tmux-dot--ok { background: var(--ae-emerald-fg); }
.tmux-dot--sync { background: var(--ae-accent-primary); animation: ae-pulse 1.2s ease-in-out infinite; }
.tmux-dot--warn { background: var(--ae-amber-fg); animation: ae-pulse 1.2s ease-in-out infinite; }
.tmux-dot--off { background: var(--ae-rose-fg); }

.tmux-spinner {
  width: 11px;
  height: 11px;
  border-radius: 999px;
  border: 1.5px solid var(--ae-border-default);
  border-top-color: var(--ae-accent-primary);
  animation: ae-tmux-spin 0.8s linear infinite;
  flex-shrink: 0;
}

.tmux-spinner--warn {
  border-top-color: var(--ae-amber-fg);
}

@keyframes ae-tmux-spin {
  to {
    transform: rotate(360deg);
  }
}

.tmux-recovered-pill {
  font-size: 10.5px;
  padding: 1px 7px;
  border-radius: 99px;
  background: var(--ae-emerald-bg);
  color: var(--ae-emerald-fg);
  border: 1px solid var(--ae-emerald-border);
}

.tmux-cmd-btn {
  border: 1px solid var(--ae-border-subtle);
  background: var(--ae-bg-hover);
  color: var(--ae-text-muted);
  font-size: 10.5px;
  padding: 2px 8px;
  border-radius: 4px;
  cursor: pointer;
}

.tmux-cmd-btn:hover {
  color: var(--ae-text-primary);
  border-color: var(--ae-border-default);
}

.tmux-copied-pill {
  font-size: 10.5px;
  font-weight: 600;
  padding: 2px 7px;
  border-radius: 4px;
  background: var(--ae-emerald-bg);
  color: var(--ae-emerald-fg);
  border: 1px solid var(--ae-emerald-border);
}

.tmux-canvas-frame {
  position: relative;
  flex: 1;
  min-height: 0;
  width: 100%;
  padding: 6px 10px 6px;
  background: var(--ae-term-bg);
  display: flex;
  overflow: hidden;
  box-sizing: border-box;
}

.tmux-status-overlay {
  position: absolute;
  top: 12px;
  left: 0;
  right: 0;
  display: flex;
  justify-content: center;
  pointer-events: none;
  z-index: 12;
  padding: 0 12px;
}

.tmux-status-overlay--centered {
  inset: 0;
  align-items: center;
}

.tmux-status-pill {
  display: inline-flex;
  align-items: center;
  gap: 8px;
  padding: 6px 13px;
  border-radius: 999px;
  background: var(--ae-bg-glass);
  border: 1px solid var(--ae-border-default);
  box-shadow: var(--ae-shadow-popover);
  backdrop-filter: blur(10px);
  -webkit-backdrop-filter: blur(10px);
  color: var(--ae-text-primary);
  font-size: 11.5px;
  font-weight: 500;
}

.tmux-status-fade-enter-active,
.tmux-status-fade-leave-active {
  transition: opacity 160ms ease, transform 160ms ease;
}

.tmux-status-fade-enter-from,
.tmux-status-fade-leave-to {
  opacity: 0;
  transform: translateY(-5px);
}

.tmux-pool {
  position: relative;
  flex: 1;
  min-height: 0;
  height: 100%;
  width: 100%;
  background: var(--ae-term-bg);
  overflow: hidden;
}

.tmux-pool--touch,
.tmux-pool--touch :deep(.tmux-pane),
.tmux-pool--touch :deep(.xterm),
.tmux-pool--touch :deep(.xterm-screen),
.tmux-pool--touch :deep(.xterm-viewport) {
  touch-action: none !important;
  overscroll-behavior: contain;
}

/* Warm stacked terminal panes: inactive panes keep exact geometry so switching is 0ms & flicker-free */
.tmux-pool :deep(.tmux-pane) {
  position: absolute;
  inset: 0;
  background: var(--ae-term-bg);
  visibility: hidden;
  opacity: 0;
  pointer-events: none;
  z-index: 0;
  overflow: hidden;
  contain: strict;
}

.tmux-pool :deep(.tmux-pane.tmux-pane--active) {
  visibility: visible;
  opacity: 1;
  pointer-events: auto;
  z-index: 2;
}

.tmux-pool :deep(.xterm) {
  height: 100%;
  width: 100%;
  background-color: transparent !important;
}

/* Override xterm.css default #000 viewport fill so no mismatched black bar appears under fractional rows */
.tmux-pool :deep(.xterm-viewport),
.tmux-pool :deep(.xterm-screen) {
  background-color: transparent !important;
}

.tmux-pool :deep(.xterm-viewport) {
  overflow-y: auto !important;
}

.tmux-direct-bar {
  display: flex;
  align-items: center;
  gap: 6px;
  padding: 6px 8px;
  background: var(--ae-bg-rail);
  border-top: 1px solid var(--ae-border-subtle);
  flex-shrink: 0;
}

.tmux-direct-input {
  flex: 1;
  min-width: 0;
  height: 34px;
  padding: 0 10px;
  border-radius: 6px;
  border: 1px solid var(--ae-border-default);
  background: var(--ae-bg-surface);
  color: var(--ae-text-primary);
  font-size: 13px;
  outline: none;
}

.tmux-direct-input:focus {
  border-color: var(--ae-accent-primary);
}

.tmux-direct-btn {
  height: 34px;
  padding: 0 10px;
  border-radius: 6px;
  border: 1px solid var(--ae-border-default);
  background: var(--ae-bg-elevated);
  color: var(--ae-text-secondary);
  font-size: 12px;
  font-weight: 550;
  cursor: pointer;
  flex-shrink: 0;
  touch-action: manipulation;
}

.tmux-direct-btn--send {
  border-color: var(--ae-accent-border);
  background: var(--ae-accent-primary-soft);
  color: var(--ae-accent-primary);
  font-weight: 600;
}

.tmux-keybar {
  display: flex;
  align-items: center;
  gap: 5px;
  padding: 6px 8px;
  background: var(--ae-bg-rail);
  border-top: 1px solid var(--ae-border-subtle);
  overflow-x: auto;
  -webkit-overflow-scrolling: touch;
  overscroll-behavior-x: contain;
  scrollbar-width: none;
  flex-shrink: 0;
}

.tmux-keybar::-webkit-scrollbar {
  display: none;
}

.tmux-key {
  min-height: 34px;
  min-width: 36px;
  padding: 0 9px;
  border-radius: 6px;
  border: 1px solid var(--ae-border-subtle);
  background: var(--ae-bg-surface);
  color: var(--ae-text-primary);
  font-family: var(--ae-font-mono);
  font-size: 11.5px;
  font-weight: 550;
  line-height: 1;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  flex-shrink: 0;
  user-select: none;
  -webkit-user-select: none;
  touch-action: manipulation;
  cursor: pointer;
}

.tmux-key:active {
  background: var(--ae-bg-elevated);
  border-color: var(--ae-border-strong);
  color: var(--ae-text-primary);
}

.tmux-key--nav {
  min-width: 34px;
  padding: 0 7px;
  font-size: 13px;
}

.tmux-key--ctrl {
  color: var(--ae-rose-fg);
  border-color: var(--ae-rose-border);
}

.tmux-key--enter {
  color: var(--ae-text-primary);
  border-color: var(--ae-border-default);
  background: var(--ae-bg-elevated);
}

.tmux-key--active {
  border-color: var(--ae-accent-border);
  background: var(--ae-accent-primary-soft);
  color: var(--ae-accent-primary);
}

.tmux-ctx-backdrop {
  position: fixed;
  inset: 0;
  z-index: 4200;
}

.tmux-ctx-menu {
  position: fixed;
  width: 216px;
  padding: 5px;
  border-radius: 10px;
  border: 1px solid var(--ae-border-default);
  background: var(--ae-bg-elevated);
  box-shadow: var(--ae-shadow-lg, 0 12px 32px rgba(0, 0, 0, 0.36));
  display: flex;
  flex-direction: column;
  gap: 2px;
}

.tmux-ctx-item {
  width: 100%;
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  padding: 6px 9px;
  border-radius: 6px;
  border: none;
  background: transparent;
  color: var(--ae-text-primary);
  font-size: 12px;
  text-align: left;
  cursor: pointer;
}

.tmux-ctx-item:hover:not(:disabled) {
  background: var(--ae-bg-hover);
}

.tmux-ctx-item:disabled {
  opacity: 0.42;
  cursor: not-allowed;
}

.tmux-ctx-kbd {
  font-size: 10.5px;
  color: var(--ae-text-muted);
}

.tmux-ctx-sep {
  height: 1px;
  margin: 3px 4px;
  background: var(--ae-border-subtle);
}
</style>
