package dev.metrodeck.app

import android.Manifest
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.graphics.Color
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.os.Looper
import android.os.VibrationEffect
import android.os.Vibrator
import android.os.VibratorManager
import android.view.View
import android.webkit.JavascriptInterface
import android.webkit.WebView
import androidx.activity.OnBackPressedCallback
import androidx.activity.SystemBarStyle
import androidx.activity.enableEdgeToEdge
import androidx.browser.customtabs.CustomTabColorSchemeParams
import androidx.browser.customtabs.CustomTabsIntent
import androidx.core.app.ActivityCompat
import androidx.core.app.NotificationCompat
import androidx.core.app.NotificationManagerCompat
import androidx.core.content.ContextCompat
import androidx.core.view.ViewCompat
import androidx.core.view.WindowCompat
import androidx.core.view.WindowInsetsCompat
import androidx.webkit.WebViewCompat
import androidx.webkit.WebViewFeature
import org.json.JSONObject
import java.security.MessageDigest
import java.security.SecureRandom
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit

class MainActivity : TauriActivity() {

    companion object {
        private const val CHANNEL_APPROVALS = "ae_approvals"
        private const val CHANNEL_UPS_ALERTS = "ae_ups_alerts"
        private const val CHANNEL_AGENTS = "ae_agents"
        private const val REQ_POST_NOTIFICATIONS = 4201
        // Only standard http/https origin rules are valid in Chromium's OriginMatcher
        // (`WebViewCompat.addDocumentStartJavaScript`). Passing custom schemes with a
        // hostname (like `tauri://localhost`) throws IllegalArgumentException on launch,
        // and Tauri v2 Android WebView only serves bundled assets over http(s)://tauri.localhost.
        private val ALLOWED_BRIDGE_ORIGINS = setOf(
            "https://tauri.localhost",
            "http://tauri.localhost"
        )
    }

    @Volatile
    private var pendingDeepLink: String? = null
    @Volatile
    private var lastImeVisible: Boolean = false
    @Volatile
    private var bridgeTokenEnforced: Boolean = false
    private val bridgeToken: String = run {
        val bytes = ByteArray(32)
        SecureRandom().nextBytes(bytes)
        bytes.joinToString("") { "%02x".format(it) }
    }
    private var attachedWebView: WebView? = null

    override fun onCreate(savedInstanceState: Bundle?) {
        enableEdgeToEdge(
            statusBarStyle = SystemBarStyle.dark(Color.TRANSPARENT),
            navigationBarStyle = SystemBarStyle.dark(Color.TRANSPARENT)
        )
        super.onCreate(savedInstanceState)

        applySystemBarPadding()
        createNotificationChannels()
        captureDeepLink(intent)
        requestNotificationPermissionIfNeeded()
        registerBackNavigationHandler()
    }

    private fun registerBackNavigationHandler() {
        onBackPressedDispatcher.addCallback(this, object : OnBackPressedCallback(true) {
            override fun handleOnBackPressed() {
                val wv = attachedWebView
                if (wv == null) {
                    moveTaskToBack(true)
                    return
                }
                wv.evaluateJavascript(
                    "(function(){try{return window.__aeHandleAndroidBack?!!window.__aeHandleAndroidBack():false;}catch(e){return false;}})()"
                ) { result ->
                    if (result == "true") return@evaluateJavascript
                    runOnUiThread {
                        if (wv.canGoBack()) {
                            wv.goBack()
                        } else {
                            moveTaskToBack(true)
                        }
                    }
                }
            }
        })
    }

    override fun onDestroy() {
        attachedWebView = null
        super.onDestroy()
    }

    private fun applySystemBarPadding() {
        val contentRoot: View = findViewById(android.R.id.content)
        contentRoot.setBackgroundColor(Color.parseColor("#060608"))
        ViewCompat.setOnApplyWindowInsetsListener(contentRoot) { v, windowInsets ->
            val mask =
                WindowInsetsCompat.Type.systemBars() or
                    WindowInsetsCompat.Type.displayCutout() or
                    WindowInsetsCompat.Type.ime()
            val insets = windowInsets.getInsets(mask)
            v.setPadding(insets.left, insets.top, insets.right, insets.bottom)

            val imeVisible = windowInsets.isVisible(WindowInsetsCompat.Type.ime())
            if (imeVisible != lastImeVisible) {
                lastImeVisible = imeVisible
                dispatchImeVisibilityToWebView(imeVisible)
            }

            WindowInsetsCompat.CONSUMED
        }
        ViewCompat.requestApplyInsets(contentRoot)
    }

    private fun dispatchImeVisibilityToWebView(visible: Boolean) {
        val wv = attachedWebView ?: return
        val flag = if (visible) "true" else "false"
        wv.post {
            if (!isTrustedUrl(wv.url)) return@post
            wv.evaluateJavascript(
                "window.__aeImeVisible=$flag;window.dispatchEvent(new CustomEvent('ae-ime-visibility',{detail:$flag}));",
                null
            )
        }
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        setIntent(intent)
        captureDeepLink(intent)
        dispatchPendingDeepLinkToWebView()
    }

    override fun onWebViewCreate(webView: WebView) {
        super.onWebViewCreate(webView)
        attachedWebView = webView

        webView.settings.apply {
            mediaPlaybackRequiresUserGesture = false
            domStorageEnabled = true
            databaseEnabled = true
            javaScriptEnabled = true
            allowFileAccess = false
            allowContentAccess = false
        }

        if (WebViewFeature.isFeatureSupported(WebViewFeature.DOCUMENT_START_SCRIPT)) {
            try {
                WebViewCompat.addDocumentStartJavaScript(
                    webView,
                    "Object.defineProperty(window,'__aeBridgeToken',{value:'$bridgeToken',writable:false,configurable:false,enumerable:false});",
                    ALLOWED_BRIDGE_ORIGINS
                )
                bridgeTokenEnforced = true
            } catch (_: Throwable) {
                // Never crash Activity startup if an OEM WebView rejects document-start scripts;
                // sensitive bridge operations fail closed when the per-launch token is not enforced.
                bridgeTokenEnforced = false
            }
        }

        webView.setBackgroundColor(Color.parseColor("#060608"))
        webView.addJavascriptInterface(AndroidBridge(), "MetroDeckAndroid")
        ViewCompat.requestApplyInsets(findViewById(android.R.id.content))
    }

    private fun isTrustedUrl(url: String?): Boolean {
        if (url.isNullOrBlank()) return false
        val uri = try {
            Uri.parse(url)
        } catch (_: Exception) {
            return false
        }
        val scheme = uri.scheme?.lowercase() ?: return false
        val host = uri.host?.lowercase() ?: return false
        if (host != "tauri.localhost") return false
        if (uri.port != -1) return false
        if (!uri.userInfo.isNullOrEmpty()) return false
        return scheme == "https" || scheme == "http" || scheme == "tauri"
    }

    private fun isTrustedTopLevelOrigin(): Boolean {
        val wv = attachedWebView ?: return false
        if (Looper.myLooper() == Looper.getMainLooper()) {
            return isTrustedUrl(wv.url)
        }
        var trusted = false
        val latch = CountDownLatch(1)
        runOnUiThread {
            try {
                trusted = isTrustedUrl(attachedWebView?.url)
            } finally {
                latch.countDown()
            }
        }
        return try {
            latch.await(500, TimeUnit.MILLISECONDS) && trusted
        } catch (_: InterruptedException) {
            false
        }
    }

    private fun isAuthorizedBridgeCall(token: String?): Boolean {
        if (!isTrustedTopLevelOrigin()) return false
        // Fail closed if DOCUMENT_START_SCRIPT could not inject the per-launch bridge token.
        if (!bridgeTokenEnforced) return false
        val provided = token ?: return false
        return MessageDigest.isEqual(
            provided.toByteArray(Charsets.UTF_8),
            bridgeToken.toByteArray(Charsets.UTF_8)
        )
    }

    private fun parseSafeHttpUri(raw: String): Uri? {
        val trimmed = raw.trim()
        if (trimmed.isEmpty() || trimmed.length > 8192) return null
        if (trimmed.any { it.code < 0x20 || it.code == 0x7f || it.isWhitespace() }) return null
        val uri = try {
            Uri.parse(trimmed)
        } catch (_: Exception) {
            return null
        }
        val scheme = uri.scheme?.lowercase() ?: return null
        if (scheme != "http" && scheme != "https") return null
        if (uri.host.isNullOrBlank()) return null
        return uri
    }

    private fun captureDeepLink(intent: Intent?) {
        val data = intent?.dataString ?: return
        if (data.startsWith("metrodeck://", ignoreCase = true)) {
            pendingDeepLink = data
        }
    }

    private fun dispatchPendingDeepLinkToWebView() {
        val url = pendingDeepLink ?: return
        val wv = attachedWebView ?: return
        val escaped = JSONObject.quote(url)
        wv.post {
            if (!isTrustedUrl(wv.url)) return@post
            wv.evaluateJavascript(
                "(function(){if(window.__aeDeepLinkReady){window.dispatchEvent(new CustomEvent('ae-deep-link',{detail:$escaped}));return 'dispatched';}return 'deferred';})()"
            ) { result ->
                if (result != null && result.contains("dispatched") && pendingDeepLink == url) {
                    pendingDeepLink = null
                }
            }
        }
    }

    private fun requestNotificationPermissionIfNeeded() {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            if (ContextCompat.checkSelfPermission(
                    this,
                    Manifest.permission.POST_NOTIFICATIONS
                ) != PackageManager.PERMISSION_GRANTED
            ) {
                ActivityCompat.requestPermissions(
                    this,
                    arrayOf(Manifest.permission.POST_NOTIFICATIONS),
                    REQ_POST_NOTIFICATIONS
                )
            }
        }
    }

    private fun createNotificationChannels() {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.O) return
        val manager = getSystemService(Context.NOTIFICATION_SERVICE) as NotificationManager

        val approvals = NotificationChannel(
            CHANNEL_APPROVALS,
            "Approvals & Human Reviews",
            NotificationManager.IMPORTANCE_HIGH
        ).apply {
            description = "2-phase review prompts, invoices, code reviews, and lock-ai permission grants"
            enableVibration(true)
        }

        val upsAlerts = NotificationChannel(
            CHANNEL_UPS_ALERTS,
            "Critical Infra & UPS Alerts",
            NotificationManager.IMPORTANCE_HIGH
        ).apply {
            description = "UPS on-battery (OB), low-battery (OB LB), and critical host failures"
            enableVibration(true)
        }

        val agents = NotificationChannel(
            CHANNEL_AGENTS,
            "AI Agent Sessions",
            NotificationManager.IMPORTANCE_DEFAULT
        ).apply {
            description = "Notifications when agy, claude, or codex sessions need input"
        }

        manager.createNotificationChannel(approvals)
        manager.createNotificationChannel(upsAlerts)
        manager.createNotificationChannel(agents)
    }

    private fun performHaptic(kind: String) {
        val vibrator: Vibrator? = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
            val vm = getSystemService(Context.VIBRATOR_MANAGER_SERVICE) as? VibratorManager
            vm?.defaultVibrator
        } else {
            @Suppress("DEPRECATION")
            getSystemService(Context.VIBRATOR_SERVICE) as? Vibrator
        }

        if (vibrator == null || !vibrator.hasVibrator()) return

        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
            val effect = when (kind) {
                "heavy", "warning", "deny" ->
                    VibrationEffect.createPredefined(VibrationEffect.EFFECT_HEAVY_CLICK)
                "success", "approve" ->
                    VibrationEffect.createPredefined(VibrationEffect.EFFECT_DOUBLE_CLICK)
                "tick" ->
                    VibrationEffect.createPredefined(VibrationEffect.EFFECT_TICK)
                else ->
                    VibrationEffect.createPredefined(VibrationEffect.EFFECT_CLICK)
            }
            vibrator.vibrate(effect)
        } else if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            val ms = when (kind) {
                "heavy", "warning", "deny" -> 42L
                "success", "approve" -> 28L
                "tick" -> 10L
                else -> 18L
            }
            vibrator.vibrate(VibrationEffect.createOneShot(ms, VibrationEffect.DEFAULT_AMPLITUDE))
        } else {
            @Suppress("DEPRECATION")
            vibrator.vibrate(20L)
        }
    }

    inner class AndroidBridge {

        @JavascriptInterface
        fun isAndroidNative(): Boolean = isTrustedTopLevelOrigin()

        @JavascriptInterface
        fun haptic(kind: String, token: String) {
            if (!isAuthorizedBridgeCall(token)) return
            runOnUiThread {
                performHaptic(kind)
            }
        }

        @JavascriptInterface
        fun consumePendingDeepLink(token: String): String {
            if (!isAuthorizedBridgeCall(token)) return ""
            val link = pendingDeepLink ?: ""
            pendingDeepLink = null
            return link
        }

        @JavascriptInterface
        fun setStatusBarTheme(isDark: Boolean, token: String) {
            if (!isAuthorizedBridgeCall(token)) return
            setStatusBarThemeColor(isDark, if (isDark) "#060608" else "#F4F4F7", token)
        }

        @JavascriptInterface
        fun setStatusBarThemeColor(isDark: Boolean, bgHex: String, token: String) {
            if (!isAuthorizedBridgeCall(token)) return
            runOnUiThread {
                val controller = WindowCompat.getInsetsController(window, window.decorView)
                controller.isAppearanceLightStatusBars = !isDark
                controller.isAppearanceLightNavigationBars = !isDark
                val fallback = if (isDark) "#060608" else "#F4F4F7"
                val bg = try {
                    Color.parseColor(bgHex.ifBlank { fallback })
                } catch (_: IllegalArgumentException) {
                    Color.parseColor(fallback)
                }
                findViewById<View>(android.R.id.content).setBackgroundColor(bg)
                attachedWebView?.setBackgroundColor(bg)
            }
        }

        @JavascriptInterface
        fun showNotification(title: String, body: String, channel: String, tag: String, token: String) {
            if (!isAuthorizedBridgeCall(token)) return
            val channelId = when (channel) {
                "ups_alerts", "ups" -> CHANNEL_UPS_ALERTS
                "agents" -> CHANNEL_AGENTS
                else -> CHANNEL_APPROVALS
            }

            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU &&
                ContextCompat.checkSelfPermission(
                    this@MainActivity,
                    Manifest.permission.POST_NOTIFICATIONS
                ) != PackageManager.PERMISSION_GRANTED
            ) {
                return
            }

            val openIntent = Intent(this@MainActivity, MainActivity::class.java).apply {
                flags = Intent.FLAG_ACTIVITY_SINGLE_TOP or Intent.FLAG_ACTIVITY_CLEAR_TOP
            }
            val pendingIntent = PendingIntent.getActivity(
                this@MainActivity,
                0,
                openIntent,
                PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE
            )

            val notification = NotificationCompat.Builder(this@MainActivity, channelId)
                .setSmallIcon(R.drawable.ic_launcher_foreground)
                .setContentTitle(title)
                .setContentText(body)
                .setStyle(NotificationCompat.BigTextStyle().bigText(body))
                .setPriority(
                    if (channelId == CHANNEL_AGENTS) NotificationCompat.PRIORITY_DEFAULT
                    else NotificationCompat.PRIORITY_HIGH
                )
                .setVisibility(NotificationCompat.VISIBILITY_PRIVATE)
                .setAutoCancel(true)
                .setContentIntent(pendingIntent)
                .build()

            val notifId = if (tag.isNotBlank()) tag.hashCode() else (System.currentTimeMillis() % Int.MAX_VALUE).toInt()
            NotificationManagerCompat.from(this@MainActivity).notify(notifId, notification)
        }

        @JavascriptInterface
        fun openAuthBrowser(url: String, token: String): Boolean {
            if (!isAuthorizedBridgeCall(token)) return false
            val uri = parseSafeHttpUri(url) ?: return false
            runOnUiThread {
                try {
                    val colorParams = CustomTabColorSchemeParams.Builder()
                        .setToolbarColor(Color.parseColor("#090B10"))
                        .build()
                    val customTabs = CustomTabsIntent.Builder()
                        .setDefaultColorSchemeParams(colorParams)
                        .setShowTitle(true)
                        .build()
                    customTabs.launchUrl(this@MainActivity, uri)
                } catch (_: Exception) {
                    try {
                        val fallback = Intent(Intent.ACTION_VIEW, uri).apply {
                            addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
                        }
                        startActivity(fallback)
                    } catch (_: Exception) {
                        // No browser activity installed on device
                    }
                }
            }
            return true
        }

        @JavascriptInterface
        fun updateLiveStatus(running: Int, unread: Int, goalText: String, active: Boolean, token: String) {
            if (!isAuthorizedBridgeCall(token)) return
            runOnUiThread {
                try {
                    if (!active) {
                        val stopIntent = Intent(this@MainActivity, LiveStatusService::class.java).apply {
                            action = LiveStatusService.ACTION_STOP
                        }
                        stopService(stopIntent)
                        return@runOnUiThread
                    }

                    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU &&
                        ContextCompat.checkSelfPermission(
                            this@MainActivity,
                            Manifest.permission.POST_NOTIFICATIONS
                        ) != PackageManager.PERMISSION_GRANTED
                    ) {
                        return@runOnUiThread
                    }

                    val intent = Intent(this@MainActivity, LiveStatusService::class.java).apply {
                        action = LiveStatusService.ACTION_UPDATE
                        putExtra(LiveStatusService.EXTRA_RUNNING, running.coerceAtLeast(0))
                        putExtra(LiveStatusService.EXTRA_UNREAD, unread.coerceAtLeast(0))
                        putExtra(LiveStatusService.EXTRA_GOAL_TEXT, goalText)
                        putExtra(LiveStatusService.EXTRA_ACTIVE, true)
                    }

                    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
                        ContextCompat.startForegroundService(this@MainActivity, intent)
                    } else {
                        startService(intent)
                    }
                } catch (_: Throwable) {
                    // Guard ForegroundServiceStartNotAllowedException / SecurityException / IllegalStateException
                }
            }
        }

        @JavascriptInterface
        fun getDeviceInfo(token: String): String {
            if (!isAuthorizedBridgeCall(token)) return "{}"
            val obj = JSONObject().apply {
                put("manufacturer", Build.MANUFACTURER ?: "Android")
                put("model", Build.MODEL ?: "Device")
                put("sdkInt", Build.VERSION.SDK_INT)
                put("release", Build.VERSION.RELEASE ?: "")
                put("isAndroid", true)
            }
            return obj.toString()
        }
    }
}
