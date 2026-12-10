package dev.metrodeck.app

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.Context
import android.content.Intent
import android.content.pm.ServiceInfo
import android.os.Build
import android.os.IBinder
import androidx.core.app.NotificationCompat
import androidx.core.app.NotificationManagerCompat
import androidx.core.app.ServiceCompat

class LiveStatusService : Service() {

    companion object {
        const val CHANNEL_ID = "ae_live_status"
        const val CHANNEL_NAME = "MetroDeck Live Status"
        const val NOTIFICATION_ID = 9001

        const val ACTION_UPDATE = "dev.metrodeck.app.action.LIVE_STATUS_UPDATE"
        const val ACTION_STOP = "dev.metrodeck.app.action.LIVE_STATUS_STOP"

        const val EXTRA_RUNNING = "running"
        const val EXTRA_UNREAD = "unread"
        const val EXTRA_GOAL_TEXT = "goal_text"
        const val EXTRA_ACTIVE = "active"
    }

    override fun onCreate() {
        super.onCreate()
        ensureChannel()
    }

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        val action = intent?.action
        val active = intent?.getBooleanExtra(EXTRA_ACTIVE, false) ?: false

        if (action == ACTION_STOP || !active) {
            stopLiveForeground()
            return START_NOT_STICKY
        }

        val running = (intent?.getIntExtra(EXTRA_RUNNING, 0) ?: 0).coerceAtLeast(0)
        val unread = (intent?.getIntExtra(EXTRA_UNREAD, 0) ?: 0).coerceAtLeast(0)
        val goalText = intent?.getStringExtra(EXTRA_GOAL_TEXT)?.trim().orEmpty()

        ensureChannel()
        val notification = buildNotification(running, unread, goalText)

        try {
            val serviceType = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                ServiceInfo.FOREGROUND_SERVICE_TYPE_DATA_SYNC
            } else {
                0
            }
            ServiceCompat.startForeground(this, NOTIFICATION_ID, notification, serviceType)
        } catch (_: Throwable) {
            stopLiveForeground()
            return START_NOT_STICKY
        }

        return START_NOT_STICKY
    }

    override fun onDestroy() {
        try {
            ServiceCompat.stopForeground(this, ServiceCompat.STOP_FOREGROUND_REMOVE)
            NotificationManagerCompat.from(this).cancel(NOTIFICATION_ID)
        } catch (_: Throwable) {
            // ignore cleanup errors
        }
        super.onDestroy()
    }

    private fun stopLiveForeground() {
        try {
            ServiceCompat.stopForeground(this, ServiceCompat.STOP_FOREGROUND_REMOVE)
        } catch (_: Throwable) {
            // ignore
        }
        try {
            NotificationManagerCompat.from(this).cancel(NOTIFICATION_ID)
        } catch (_: Throwable) {
            // ignore
        }
        stopSelf()
    }

    private fun ensureChannel() {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.O) return
        val manager = getSystemService(Context.NOTIFICATION_SERVICE) as? NotificationManager ?: return
        val channel = NotificationChannel(
            CHANNEL_ID,
            CHANNEL_NAME,
            NotificationManager.IMPORTANCE_LOW
        ).apply {
            description = "Persistent live summary of running sessions, unread items, and active goals"
            setShowBadge(false)
            enableVibration(false)
            setSound(null, null)
        }
        manager.createNotificationChannel(channel)
    }

    private fun buildNotification(running: Int, unread: Int, goalText: String): Notification {
        val openIntent = Intent(this, MainActivity::class.java).apply {
            flags = Intent.FLAG_ACTIVITY_SINGLE_TOP or Intent.FLAG_ACTIVITY_CLEAR_TOP
        }
        val pendingIntent = PendingIntent.getActivity(
            this,
            NOTIFICATION_ID,
            openIntent,
            PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT
        )

        val parts = ArrayList<String>(2)
        if (running > 0) parts.add("$running running")
        if (unread > 0) parts.add("$unread unread")
        val summaryLine = when {
            parts.isNotEmpty() -> parts.joinToString(" · ")
            goalText.isNotEmpty() -> "Goal active"
            else -> "MetroDeck Live"
        }

        val title = if (goalText.isNotEmpty() && parts.isNotEmpty()) {
            "MetroDeck · $summaryLine"
        } else if (parts.isNotEmpty()) {
            summaryLine
        } else {
            "MetroDeck Live"
        }

        val body = if (goalText.isNotEmpty()) {
            goalText
        } else {
            "Tap to open workspace"
        }

        val builder = NotificationCompat.Builder(this, CHANNEL_ID)
            .setSmallIcon(R.drawable.ic_launcher_foreground)
            .setContentTitle(title)
            .setContentText(body)
            .setOngoing(true)
            .setOnlyAlertOnce(true)
            .setSilent(true)
            .setPriority(NotificationCompat.PRIORITY_LOW)
            .setCategory(NotificationCompat.CATEGORY_STATUS)
            .setVisibility(NotificationCompat.VISIBILITY_PRIVATE)
            .setContentIntent(pendingIntent)

        if (body.length > 42) {
            builder.setStyle(NotificationCompat.BigTextStyle().bigText(body))
        }

        return builder.build()
    }
}
