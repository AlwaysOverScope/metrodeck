import { invoke } from '@tauri-apps/api/core';
import { listen, type UnlistenFn } from '@tauri-apps/api/event';
import { APP_VERSION } from '@/services/version';
import { safeHttpUrl } from '@/utils/urlSafety';
import { safeEditorUri } from '@/utils/editorLinks';

export interface PlatformInfo {
  os: string;
  arch: string;
  family: string;
  app_version: string;
  runtime: string;
  is_mobile: boolean;
}

export interface DaemonProbeResult {
  reachable: boolean;
  address: string;
  latency_ms: number;
  detail: string;
}

export function isTauriRuntime(): boolean {
  return (
    typeof window !== 'undefined' &&
    Boolean((window as unknown as Record<string, unknown>).__TAURI_INTERNALS__)
  );
}

export async function getPlatformInfo(): Promise<PlatformInfo> {
  if (!isTauriRuntime()) {
    const ua = typeof navigator !== 'undefined' ? navigator.userAgent : '';
    const isMobile = /Android|iPhone|iPad/i.test(ua);
    return {
      os: isMobile ? 'mobile-web' : 'web',
      arch: 'browser',
      family: 'web',
      app_version: APP_VERSION,
      runtime: 'web-spa',
      is_mobile: isMobile,
    };
  }
  try {
    return await invoke<PlatformInfo>('get_platform_info');
  } catch {
    return {
      os: 'unknown',
      arch: 'unknown',
      family: 'tauri',
      app_version: APP_VERSION,
      runtime: 'tauri-desktop',
      is_mobile: false,
    };
  }
}

export async function checkLocalDaemonTcp(
  host = '127.0.0.1',
  port = 8420
): Promise<DaemonProbeResult | null> {
  if (!isTauriRuntime()) return null;
  try {
    return await invoke<DaemonProbeResult>('check_local_daemon', { host, port });
  } catch {
    return null;
  }
}

export interface DaemonSupervisorConfig {
  backend: 'wsl2' | 'native' | 'remote' | string;
  wsl_distro?: string | null;
  bind_addr: string;
  auto_start: boolean;
  auto_update: boolean;
  custom_binary_path?: string | null;
  db_path?: string | null;
  /** Keep Core running after the app quits and start it at login. */
  host_mode?: boolean;
}

export interface DaemonSupervisorStatus {
  supported: boolean;
  os: string;
  config: DaemonSupervisorConfig;
  running: boolean;
  running_version?: string | null;
  available_wsl_distros: string[];
  detected_binary_path?: string | null;
  update_available: boolean;
  available_version?: string | null;
  last_action?: string | null;
  detail: string;
  host_mode_supported?: boolean;
  installed_binary_path?: string | null;
  bundled_binary_path?: string | null;
  log_path?: string | null;
}

export interface DaemonInstallResult {
  /** `installed` | `upgraded` | `up_to_date` | `custom` | `no_bundle` */
  action: string;
  binary_path?: string | null;
  version?: string | null;
  detail: string;
}

/** Fired by the menu bar / tray after it starts, stops or reconfigures Core. */
export const CORE_STATUS_EVENT = 'metrodeck://core-status-changed';

export interface SetDaemonBackendArgs {
  backend?: string;
  wsl_distro?: string;
  bind_addr?: string;
  auto_start?: boolean;
  auto_update?: boolean;
  custom_binary_path?: string;
  db_path?: string;
  /** Pass `""` to clear any legacy remote server URL so Desktop supervises its own local core. */
  remote_server_url?: string;
}

export async function getDaemonSupervisorStatus(): Promise<DaemonSupervisorStatus | null> {
  if (!isTauriRuntime()) return null;
  try {
    return await invoke<DaemonSupervisorStatus>('get_daemon_supervisor_status');
  } catch {
    return null;
  }
}

export async function setDaemonBackend(
  args: SetDaemonBackendArgs
): Promise<DaemonSupervisorStatus | null> {
  if (!isTauriRuntime()) return null;
  return await invoke<DaemonSupervisorStatus>('set_daemon_backend', { args });
}

export async function ensureLocalDaemon(): Promise<DaemonSupervisorStatus | null> {
  if (!isTauriRuntime()) return null;
  return await invoke<DaemonSupervisorStatus>('ensure_local_daemon');
}

export async function restartLocalDaemon(): Promise<DaemonSupervisorStatus | null> {
  if (!isTauriRuntime()) return null;
  return await invoke<DaemonSupervisorStatus>('restart_local_daemon');
}

export async function installLocalDaemon(): Promise<DaemonInstallResult | null> {
  if (!isTauriRuntime()) return null;
  return await invoke<DaemonInstallResult>('install_local_daemon');
}

export async function setDaemonHostMode(enabled: boolean): Promise<DaemonSupervisorStatus | null> {
  if (!isTauriRuntime()) return null;
  return await invoke<DaemonSupervisorStatus>('set_daemon_host_mode', { enabled });
}

export async function stopLocalDaemon(): Promise<DaemonSupervisorStatus | null> {
  if (!isTauriRuntime()) return null;
  return await invoke<DaemonSupervisorStatus>('stop_local_daemon');
}

export async function openDaemonLogs(): Promise<void> {
  if (!isTauriRuntime()) return;
  await invoke('open_daemon_logs');
}

export async function onCoreStatusChanged(cb: (error: string | null) => void): Promise<UnlistenFn | null> {
  if (!isTauriRuntime()) return null;
  return await listen<string | null>(CORE_STATUS_EVENT, (e) => cb(e.payload ?? null));
}

export async function checkDaemonUpdate(
  apply = false
): Promise<DaemonSupervisorStatus | null> {
  if (!isTauriRuntime()) return null;
  return await invoke<DaemonSupervisorStatus>('check_daemon_update', { apply });
}

export interface EmbeddedCoreStatus {
  supported: boolean;
  running: boolean;
  client_only: boolean;
  can_host_local_sessions: boolean;
  url?: string | null;
  loopback_token?: string | null;
  detail: string;
}

export async function getEmbeddedCoreStatus(): Promise<EmbeddedCoreStatus | null> {
  if (!isTauriRuntime()) return null;
  try {
    return await invoke<EmbeddedCoreStatus>('get_embedded_core_status');
  } catch {
    return null;
  }
}

export async function ensureEmbeddedCore(): Promise<EmbeddedCoreStatus | null> {
  if (!isTauriRuntime()) return null;
  try {
    return await invoke<EmbeddedCoreStatus>('ensure_embedded_core');
  } catch {
    return null;
  }
}

export async function setEmbeddedCoreAuthToken(token: string | null): Promise<boolean> {
  if (!isTauriRuntime()) return false;
  try {
    await invoke('set_embedded_core_auth_token', { token });
    return true;
  } catch {
    return false;
  }
}

export interface DesktopOAuthCallbackResult {
  callback_url: string;
  redirect_uri: string;
}

export async function openExternalUrl(url: string): Promise<boolean> {
  const safe = safeHttpUrl(url);
  if (!safe) {
    return false;
  }
  if (!isTauriRuntime()) {
    if (typeof window !== 'undefined') {
      window.open(safe, '_blank', 'noopener,noreferrer');
      return true;
    }
    return false;
  }
  await invoke<void>('open_external_url', { url: safe });
  return true;
}

export async function openEditorUri(uri: string): Promise<boolean> {
  const safe = safeEditorUri(uri);
  if (!safe) {
    return false;
  }
  if (!isTauriRuntime()) {
    if (typeof document !== 'undefined') {
      // Hidden anchor click hands off custom protocol URIs to the OS handler without opening an empty tab.
      const anchor = document.createElement('a');
      anchor.href = safe;
      anchor.rel = 'noopener noreferrer';
      anchor.style.display = 'none';
      document.body.appendChild(anchor);
      anchor.click();
      document.body.removeChild(anchor);
      return true;
    }
    return false;
  }
  await invoke<void>('open_editor_uri', { url: safe });
  return true;
}

export async function desktopOAuthLoopback(
  authUrlTemplate: string
): Promise<DesktopOAuthCallbackResult> {
  return await invoke<DesktopOAuthCallbackResult>('desktop_oauth_loopback_start', {
    authUrlTemplate,
  });
}

export async function listenCliOAuthLoopbackRelay(
  port: number,
  expectedPath: string
): Promise<string> {
  return await invoke<string>('cli_oauth_loopback_relay_listen', {
    port,
    expectedPath,
  });
}

export async function cancelCliOAuthLoopbackRelay(): Promise<void> {
  if (!isTauriRuntime()) return;
  try {
    await invoke<void>('cli_oauth_loopback_relay_cancel');
  } catch {
    // ignore
  }
}

export async function prepareRelaunchSkipDaemonShutdown(): Promise<void> {
  if (!isTauriRuntime()) return;
  try {
    await invoke<void>('prepare_relaunch_skip_daemon_shutdown');
  } catch {
    // ignore if unavailable on older desktop shell
  }
}

export async function restartDesktopApp(): Promise<void> {
  if (isTauriRuntime()) {
    try {
      await invoke<void>('restart_desktop_app');
      return;
    } catch {
      // Fall back to clean WebView reload if native restart is unavailable
    }
  }
  if (typeof window !== 'undefined') {
    window.location.reload();
  }
}

export interface DesktopAppUpdateStatus {
  supported: boolean;
  current_version: string;
  available_version?: string | null;
  update_available: boolean;
  asset_name?: string | null;
  asset_url?: string | null;
  sha256?: string | null;
  release_url?: string | null;
  release_notes?: string | null;
  auto_install_supported: boolean;
  status_message: string;
}

export interface DesktopAppApplyResult {
  ok: boolean;
  action: 'installer_launched' | 'appimage_replaced' | 'installer_opened' | 'up_to_date' | string;
  target_version?: string | null;
  installer_path?: string | null;
  will_exit: boolean;
  message: string;
}

export async function checkDesktopAppUpdate(): Promise<DesktopAppUpdateStatus | null> {
  if (!isTauriRuntime()) return null;
  return await invoke<DesktopAppUpdateStatus>('check_desktop_app_update', {
    releaseRepo: null,
  });
}

export async function applyDesktopAppUpdate(opts?: {
  targetVersion?: string | null;
}): Promise<DesktopAppApplyResult> {
  if (!isTauriRuntime()) {
    throw new Error('Desktop app self-updater is only available in the native Desktop app.');
  }
  return await invoke<DesktopAppApplyResult>('apply_desktop_app_update', {
    releaseRepo: null,
    targetVersion: opts?.targetVersion || null,
  });
}

// Native Zero-Knowledge Bitwarden Secrets Manager (`bws://`) Client (works on Android & Desktop with zero CLI)
export async function bwsNativeStatus(): Promise<
  import('@/types/protocol').BitwardenStatusResponse | null
> {
  if (!isTauriRuntime()) return null;
  try {
    return await invoke<import('@/types/protocol').BitwardenStatusResponse>('bws_native_status');
  } catch {
    return null;
  }
}

export async function bwsNativeConfigure(
  accessToken?: string | null,
  serverUrl?: string | null
): Promise<import('@/types/protocol').BitwardenStatusResponse> {
  return await invoke<import('@/types/protocol').BitwardenStatusResponse>('bws_native_configure', {
    accessToken: accessToken || null,
    serverUrl: serverUrl || null,
  });
}

export async function bwsNativeListSecrets(): Promise<
  Array<{
    id: string;
    key: string;
    project_id?: string | null;
    ref_by_key: string;
    ref_by_id: string;
  }>
> {
  return await invoke('bws_native_list_secrets');
}

export async function bwsNativeListProjects(): Promise<
  Array<{ id: string; name: string; read: boolean; write: boolean }>
> {
  return await invoke('bws_native_list_projects');
}

export async function bwsNativeCreateSecret(req: {
  key: string;
  value: string;
  projectId?: string | null;
  note?: string | null;
}): Promise<{
  id: string;
  key: string;
  project_id?: string | null;
  ref_by_key: string;
  ref_by_id: string;
}> {
  return await invoke('bws_native_create_secret', {
    key: req.key,
    value: req.value,
    projectId: req.projectId || null,
    note: req.note || null,
  });
}

export async function bwsNativeDeleteSecret(secretId: string): Promise<boolean> {
  return await invoke<boolean>('bws_native_delete_secret', { secretId });
}

export async function bwsNativeTestRef(secretRef: string): Promise<{
  ok: boolean;
  resolved_bytes?: number | null;
  message?: string | null;
  error?: string | null;
}> {
  return await invoke('bws_native_test_ref', { secretRef });
}

export async function bwsNativeDisconnect(): Promise<
  import('@/types/protocol').BitwardenStatusResponse
> {
  return await invoke<import('@/types/protocol').BitwardenStatusResponse>('bws_native_disconnect');
}

// ============================================================================
// Native Pure-Rust SSH PTY Client (Direct Android/Desktop SSH with zero daemon)
// ============================================================================
export interface NativeSshOpenArgs {
  ssh_target: string;
  bws_secret_ref?: string | null;
  private_key_pem?: string | null;
  key_passphrase?: string | null;
  password?: string | null;
  cols?: number;
  rows?: number;
  label?: string | null;
  host_id?: string | null;
  project_id?: string | null;
}

export interface NativeSshSessionInfo {
  id: string;
  project_id?: string | null;
  host_id?: string | null;
  label: string;
  transport: 'ssh';
  target_summary: string;
  status: 'running' | 'exited';
  created_at: string;
}

export async function sshNativeOpen(args: NativeSshOpenArgs): Promise<NativeSshSessionInfo> {
  return await invoke<NativeSshSessionInfo>('ssh_native_open', { args });
}

export async function sshNativeWrite(id: string, data: string): Promise<void> {
  await invoke<void>('ssh_native_write', { id, data });
}

export async function sshNativeResize(id: string, cols: number, rows: number): Promise<void> {
  await invoke<void>('ssh_native_resize', { id, cols, rows });
}

export async function sshNativeClose(id: string): Promise<void> {
  await invoke<void>('ssh_native_close', { id });
}

export async function sshNativeList(): Promise<NativeSshSessionInfo[]> {
  if (!isTauriRuntime()) return [];
  try {
    return await invoke<NativeSshSessionInfo[]>('ssh_native_list');
  } catch {
    return [];
  }
}

export async function sshNativeScrollback(id: string): Promise<string> {
  if (!isTauriRuntime()) return '';
  try {
    return await invoke<string>('ssh_native_scrollback', { id });
  } catch {
    return '';
  }
}

export async function listenNativeSshData(
  handler: (payload: { id: string; data_b64: string }) => void
): Promise<UnlistenFn> {
  return await listen<{ id: string; data_b64: string }>('native-ssh-data', (ev) => {
    handler(ev.payload);
  });
}

export async function listenNativeSshExit(
  handler: (payload: { id: string; reason: string }) => void
): Promise<UnlistenFn> {
  return await listen<{ id: string; reason: string }>('native-ssh-exit', (ev) => {
    handler(ev.payload);
  });
}

export interface MobilePrivateHttpFetchResult {
  status: number;
  ok: boolean;
  body: string;
  content_type?: string | null;
}

/**
 * Invokes MetroDeck's CIDR-validated native Rust HTTP bridge (`mobile_private_http_fetch`).
 * Used on Android when talking to raw private LAN / Tailscale IP literals (`192.168.x.x`,
 * `10.x.x.x`, `172.16-31.x.x`, `100.64-127.x.x`, `fd7a:...`) while keeping global WebView
 * cleartext HTTP disabled in `network_security_config.xml`.
 */
export async function mobilePrivateHttpFetch(req: {
  url: string;
  method?: string;
  headers?: Record<string, string>;
  body?: string | null;
  timeout_ms?: number;
}): Promise<MobilePrivateHttpFetchResult> {
  return await invoke<MobilePrivateHttpFetchResult>('mobile_private_http_fetch', {
    req: {
      url: req.url,
      method: req.method ?? 'GET',
      headers: req.headers ?? {},
      body: req.body ?? null,
      timeout_ms: req.timeout_ms,
    },
  });
}
