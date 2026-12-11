import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { execFileSync } from 'node:child_process';
import { fileURLToPath } from 'node:url';
import {
  isAndroidNativeApp,
  openAuthBrowser,
  subscribeDeepLinks,
} from '../src/services/androidBridge.ts';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const uiRoot = path.resolve(__dirname, '..');
const repoRoot = path.resolve(uiRoot, '..');
const overlayRoot = path.join(uiRoot, 'src-tauri', 'android-overlay');

test('tracked android-overlay contains all required native Android files', () => {
  const requiredFiles = [
    'app/proguard-rules.pro',
    'app/src/main/AndroidManifest.xml',
    'app/src/main/java/dev/metrodeck/app/MainActivity.kt',
    'app/src/main/java/dev/metrodeck/app/LiveStatusService.kt',
    'app/src/main/res/drawable/ic_launcher_background.xml',
    'app/src/main/res/drawable/ic_launcher_foreground.xml',
    'app/src/main/res/mipmap-anydpi-v26/ic_launcher.xml',
    'app/src/main/res/mipmap-anydpi-v26/ic_launcher_round.xml',
    'app/src/main/res/values/colors.xml',
    'app/src/main/res/values/strings.xml',
    'app/src/main/res/values/themes.xml',
    'app/src/main/res/xml/data_extraction_rules.xml',
    'app/src/main/res/xml/file_paths.xml',
    'app/src/main/res/xml/network_security_config.xml',
  ];
  for (const rel of requiredFiles) {
    const full = path.join(overlayRoot, rel);
    assert.ok(fs.existsSync(full), `Missing tracked Android overlay file: ${rel}`);
  }
});

test('MainActivity.kt exposes MetroDeckAndroid bridge, Chrome Custom Tabs, and deep-link dispatch', () => {
  const kt = fs.readFileSync(
    path.join(overlayRoot, 'app/src/main/java/dev/metrodeck/app/MainActivity.kt'),
    'utf8'
  );
  assert.ok(kt.includes('addJavascriptInterface(AndroidBridge(), "MetroDeckAndroid")'));
  assert.ok(kt.includes('fun isAndroidNative(): Boolean = isTrustedTopLevelOrigin()'));
  assert.ok(kt.includes('fun openAuthBrowser(url: String, token: String): Boolean'));
  assert.ok(kt.includes('CustomTabsIntent.Builder()'), 'Must use Chrome Custom Tabs for prefilled Google accounts');
  assert.ok(kt.includes('override fun onNewIntent(intent: Intent)'));
  assert.ok(kt.includes('fun consumePendingDeepLink(token: String): String'));
  assert.ok(kt.includes('metrodeck://'), 'Must capture metrodeck:// OAuth & pairing deep links');
  assert.ok(kt.includes('ae-deep-link'));

  // Regression guard: Chromium's OriginMatcher throws IllegalArgumentException on launch if
  // ALLOWED_BRIDGE_ORIGINS contains a custom scheme with a hostname (e.g. `tauri://localhost`).
  const originsMatch = kt.match(/ALLOWED_BRIDGE_ORIGINS\s*=\s*setOf\(([\s\S]*?)\)/);
  assert.ok(originsMatch, 'MainActivity.kt must define ALLOWED_BRIDGE_ORIGINS');
  const origins = Array.from(originsMatch[1].matchAll(/"([^"]+)"/g), (m) => m[1]);
  assert.ok(origins.includes('https://tauri.localhost'));
  assert.ok(origins.includes('http://tauri.localhost'));
  for (const origin of origins) {
    assert.match(
      origin,
      /^https?:\/\/[a-z0-9.-]+(?::\d+)?$/,
      `Invalid WebViewCompat origin rule "${origin}" would throw IllegalArgumentException on Android launch`
    );
  }
  assert.ok(
    /try\s*\{[\s\S]*?WebViewCompat\.addDocumentStartJavaScript/.test(kt),
    'WebViewCompat.addDocumentStartJavaScript must be guarded by try/catch so OEM WebViews cannot crash launch'
  );
  // UI-R5-M2: Reject non-default ports on tauri.localhost and fail closed if bridge token was not enforced
  assert.ok(
    kt.includes('if (uri.port != -1) return false'),
    'isTrustedUrl must assert uri.port == -1 so https://tauri.localhost:8443 is rejected'
  );
  assert.ok(
    kt.includes('if (!bridgeTokenEnforced) return false'),
    'isAuthorizedBridgeCall must fail closed when bridgeTokenEnforced is false'
  );
  assert.ok(
    !kt.includes('if (!bridgeTokenEnforced) return true'),
    'isAuthorizedBridgeCall must never fail open when bridgeTokenEnforced is false'
  );
});

test('AndroidManifest.xml registers metrodeck:// deep link, singleTask, and LiveStatusService', () => {
  const manifest = fs.readFileSync(
    path.join(overlayRoot, 'app/src/main/AndroidManifest.xml'),
    'utf8'
  );
  assert.ok(manifest.includes('android:launchMode="singleTask"'));
  assert.ok(manifest.includes('android:scheme="metrodeck"'));
  assert.ok(manifest.includes('android.intent.category.BROWSABLE'));
  assert.ok(manifest.includes('android:name=".LiveStatusService"'));
  assert.ok(manifest.includes('android:foregroundServiceType="dataSync"'));
  assert.ok(manifest.includes('android:networkSecurityConfig="@xml/network_security_config"'));
  assert.ok(manifest.includes('android:dataExtractionRules="@xml/data_extraction_rules"'));
  assert.ok(manifest.includes('android:theme="@style/Theme.MetroDeck"'));

  const rules = fs.readFileSync(
    path.join(overlayRoot, 'app/src/main/res/xml/data_extraction_rules.xml'),
    'utf8'
  );
  assert.ok(rules.includes('<cloud-backup'));
  assert.ok(rules.includes('<device-transfer>'));
  assert.ok(rules.includes('<exclude domain="database"'));
  assert.ok(rules.includes('<exclude domain="sharedpref"'));

  const netSec = fs.readFileSync(
    path.join(overlayRoot, 'app/src/main/res/xml/network_security_config.xml'),
    'utf8'
  );
  assert.ok(netSec.includes('cleartextTrafficPermitted="false"'));
  assert.ok(netSec.includes('ts.net'));
  assert.ok(netSec.includes('netbird.cloud'));
});

test('proguard-rules.pro preserves @JavascriptInterface annotations and AndroidBridge under R8', () => {
  const pro = fs.readFileSync(path.join(overlayRoot, 'app/proguard-rules.pro'), 'utf8');
  assert.ok(pro.includes('*Annotation*'), 'R8 must keep runtime annotations for WebView @JavascriptInterface');
  assert.ok(pro.includes('JavascriptInterface'));
  assert.ok(pro.includes('-keep class dev.metrodeck.app.**'));
  assert.ok(pro.includes('@android.webkit.JavascriptInterface <methods>;'));
});

test('android-apply-overlay.mjs transforms a bare tauri android init stub into a complete release project', () => {
  const tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'mdt-android-overlay-test-'));
  try {
    const appDir = path.join(tmpDir, 'app');
    const javaDir = path.join(appDir, 'src/main/java/dev/metrodeck/app');
    const valDir = path.join(appDir, 'src/main/res/values');
    const drawableV24Dir = path.join(appDir, 'src/main/res/drawable-v24');
    fs.mkdirSync(javaDir, { recursive: true });
    fs.mkdirSync(valDir, { recursive: true });
    fs.mkdirSync(drawableV24Dir, { recursive: true });

    // Simulate bare `npx tauri android init --ci` outputs (including stock Android robot drawable-v24)
    fs.writeFileSync(
      path.join(drawableV24Dir, 'ic_launcher_foreground.xml'),
      '<vector><path android:pathData="M65.3,45.828"/></vector>\n'
    );
    fs.writeFileSync(
      path.join(javaDir, 'MainActivity.kt'),
      'package dev.metrodeck.app\nclass MainActivity : TauriActivity()\n'
    );
    fs.writeFileSync(
      path.join(appDir, 'src/main/AndroidManifest.xml'),
      '<manifest><application><activity android:name=".MainActivity"/></application></manifest>\n'
    );
    fs.writeFileSync(
      path.join(valDir, 'ic_launcher_background.xml'),
      '<resources><color name="ic_launcher_background">#FFFFFF</color></resources>\n'
    );
    fs.writeFileSync(
      path.join(appDir, 'build.gradle.kts'),
      [
        'android {',
        '    defaultConfig {',
        '        manifestPlaceholders["usesCleartextTraffic"] = "false"',
        '        targetSdk = 36',
        '    }',
        '    buildTypes {',
        '        getByName("release") {',
        '            isMinifyEnabled = true',
        '            proguardFiles(',
        '                *fileTree(".") { include("**/*.pro") }',
        '                    .plus(getDefaultProguardFile("proguard-android-optimize.txt"))',
        '                    .toList().toTypedArray()',
        '            )',
        '        }',
        '    }',
        '    buildFeatures {',
        '        buildConfig = true',
        '    }',
        '}',
        'dependencies {',
        '    implementation("androidx.webkit:webkit:1.12.1")',
        '}',
      ].join('\n')
    );

    execFileSync(
      process.execPath,
      [path.join(uiRoot, 'scripts/android-apply-overlay.mjs'), '--android-dir', tmpDir],
      { stdio: 'pipe' }
    );

    const gradle = fs.readFileSync(path.join(appDir, 'build.gradle.kts'), 'utf8');
    assert.ok(gradle.includes('manifestPlaceholders["usesCleartextTraffic"] = "false"'));
    assert.ok(gradle.includes('targetSdk = 35'));
    assert.ok(gradle.includes('implementation("androidx.browser:browser:1.8.0")'));
    assert.ok(gradle.includes('implementation("androidx.webkit:webkit:1.12.1")'));
    assert.ok(gradle.includes('checkReleaseBuilds = false'));

    const mainKt = fs.readFileSync(path.join(javaDir, 'MainActivity.kt'), 'utf8');
    assert.ok(mainKt.includes('MetroDeckAndroid'));
    assert.ok(mainKt.includes('CustomTabsIntent'));

    const manifest = fs.readFileSync(path.join(appDir, 'src/main/AndroidManifest.xml'), 'utf8');
    assert.ok(manifest.includes('android:scheme="metrodeck"'));
    assert.ok(manifest.includes('android:launchMode="singleTask"'));

    const bg = fs.readFileSync(path.join(valDir, 'ic_launcher_background.xml'), 'utf8');
    assert.ok(bg.includes('#101116'));

    // Stock Android robot drawable-v24 must be deleted so MetroDeck's adaptive icon foreground is never shadowed
    assert.equal(
      fs.existsSync(path.join(drawableV24Dir, 'ic_launcher_foreground.xml')),
      false,
      'drawable-v24/ic_launcher_foreground.xml must be removed so MetroDeck icon is not shadowed'
    );
    const fg = fs.readFileSync(
      path.join(appDir, 'src/main/res/drawable/ic_launcher_foreground.xml'),
      'utf8'
    );
    assert.ok(fg.includes('#F3F4FA') && fg.includes('#34D399'));
  } finally {
    fs.rmSync(tmpDir, { recursive: true, force: true });
  }
});

test('CI workflow applies android-apply-overlay.mjs and verifies native APK symbols', () => {
  const wf = fs.readFileSync(path.join(repoRoot, '.github/workflows/ci-release.yml'), 'utf8');
  const initIdx = wf.indexOf('tauri android init');
  const overlayIdx = wf.indexOf('node scripts/android-apply-overlay.mjs');
  const buildIdx = wf.indexOf('tauri android build');
  assert.ok(initIdx >= 0, 'CI must initialize Android project');
  assert.ok(overlayIdx > initIdx, 'CI must run android-apply-overlay.mjs after tauri android init');
  assert.ok(buildIdx > overlayIdx, 'CI must run android-apply-overlay.mjs before tauri android build');
  assert.ok(wf.includes('Landroid/webkit/JavascriptInterface;'), 'CI must verify R8 kept @JavascriptInterface');
  assert.ok(wf.includes('scheme.*="metrodeck"'), 'CI must verify metrodeck:// scheme in release APK');
  assert.ok(
    wf.includes('android.support.customtabs.extra.SESSION'),
    'CI must verify Chrome Custom Tabs survived R8'
  );
});

test('isAndroidNativeApp, openAuthBrowser, and subscribeDeepLinks behave properly on Android vs Desktop', () => {
  const origWindow = globalThis.window;
  const origNavigator = globalThis.navigator;

  const restore = () => {
    if (origWindow === undefined) {
      delete (globalThis as Record<string, unknown>).window;
    } else {
      Object.defineProperty(globalThis, 'window', { value: origWindow, configurable: true, writable: true });
    }
    if (origNavigator === undefined) {
      delete (globalThis as Record<string, unknown>).navigator;
    } else {
      Object.defineProperty(globalThis, 'navigator', {
        value: origNavigator,
        configurable: true,
        writable: true,
      });
    }
  };

  try {
    // 1. Native Android with MetroDeckAndroid JS bridge injected
    const openedUrls: string[] = [];
    const seenTokens: string[] = [];
    let pendingLink = 'metrodeck://auth/callback?code=abc123&state=st_1';
    const listeners = new Map<string, Set<(ev: Event) => void>>();

    Object.defineProperty(globalThis, 'navigator', {
      value: { userAgent: 'Mozilla/5.0 (Linux; Android 15; Pixel 10 Pro XL) AppleWebKit/537.36' },
      configurable: true,
      writable: true,
    });
    Object.defineProperty(globalThis, 'window', {
      value: {
        location: { origin: 'http://tauri.localhost' },
        __aeBridgeToken: 'test-bridge-token-hex',
        MetroDeckAndroid: {
          isAndroidNative: () => true,
          openAuthBrowser: (u: string, tok: string) => {
            openedUrls.push(u);
            seenTokens.push(tok);
            return true;
          },
          consumePendingDeepLink: (tok: string) => {
            seenTokens.push(tok);
            const cur = pendingLink;
            pendingLink = '';
            return cur;
          },
        },
        open: () => {
          throw new Error('Should not fall back to window.open when native bridge exists');
        },
        addEventListener: (type: string, fn: (ev: Event) => void) => {
          if (!listeners.has(type)) listeners.set(type, new Set());
          listeners.get(type)!.add(fn);
        },
        removeEventListener: (type: string, fn: (ev: Event) => void) => {
          listeners.get(type)?.delete(fn);
        },
      },
      configurable: true,
      writable: true,
    });

    assert.equal(isAndroidNativeApp(), true);
    assert.equal(openAuthBrowser('https://auth.metrodeck.app/v1/oauth/google/start'), true);
    assert.deepEqual(openedUrls, ['https://auth.metrodeck.app/v1/oauth/google/start']);

    const received: string[] = [];
    const unsub = subscribeDeepLinks((link) => received.push(link));
    assert.deepEqual(received, ['metrodeck://auth/callback?code=abc123&state=st_1']);
    assert.deepEqual(seenTokens, ['test-bridge-token-hex', 'test-bridge-token-hex']);
    unsub();

    // 2. Fallback inside Tauri Android WebView even if JS bridge isn't attached yet
    Object.defineProperty(globalThis, 'window', {
      value: {
        location: { origin: 'http://tauri.localhost' },
        __TAURI_INTERNALS__: {},
      },
      configurable: true,
      writable: true,
    });
    assert.equal(isAndroidNativeApp(), true);

    // 3. Desktop Tauri (Windows/Linux/macOS) must NEVER be detected as Android
    Object.defineProperty(globalThis, 'navigator', {
      value: { userAgent: 'Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36' },
      configurable: true,
      writable: true,
    });
    assert.equal(isAndroidNativeApp(), false);

    // 4. Plain mobile Chrome browser (non-Tauri origin, no bridge) must NOT be detected as Android native app
    Object.defineProperty(globalThis, 'navigator', {
      value: { userAgent: 'Mozilla/5.0 (Linux; Android 15; Pixel 10 Pro XL) Chrome/134.0' },
      configurable: true,
      writable: true,
    });
    Object.defineProperty(globalThis, 'window', {
      value: {
        location: { origin: 'https://metrodeck.example.com' },
      },
      configurable: true,
      writable: true,
    });
    assert.equal(isAndroidNativeApp(), false);
  } finally {
    restore();
  }
});
