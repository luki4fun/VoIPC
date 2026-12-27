package com.voipc.app

import android.annotation.SuppressLint
import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.Intent
import android.content.pm.PackageManager
import android.content.pm.ServiceInfo
import android.os.Build
import android.os.IBinder
import android.os.PowerManager
import androidx.core.app.NotificationCompat

class VoiceService : Service() {

    companion object {
        const val CHANNEL_ID = "voipc_voice"
        const val NOTIFICATION_ID = 1
        const val ACTION_MUTE = "com.voipc.app.ACTION_MUTE"
        const val ACTION_DEAFEN = "com.voipc.app.ACTION_DEAFEN"
        const val ACTION_DISCONNECT = "com.voipc.app.ACTION_DISCONNECT"
        const val ACTION_RECONNECTING = "com.voipc.app.ACTION_RECONNECTING"
        const val EXTRA_CHANNEL_NAME = "channel_name"

        /**
         * Android refused the service, or its microphone, because the app was in the
         * background. MainActivity starts it again once the app is in front.
         */
        @Volatile var refused = false
    }

    private var wakeLock: PowerManager.WakeLock? = null

    override fun onCreate() {
        super.onCreate()
        createNotificationChannel()
    }

    @SuppressLint("WakelockTimeout") // the call's own length; released in onDestroy
    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        when (intent?.action) {
            ACTION_MUTE, ACTION_DEAFEN, ACTION_DISCONNECT -> {
                // Forward action to the WebView via a broadcast or Tauri event
                val actionIntent = Intent(intent.action).apply {
                    setPackage(packageName)
                }
                sendBroadcast(actionIntent)
                // Not stopSelf() on ACTION_DISCONNECT: that action leaves the
                // voice channel (the server connections stay), and the web
                // side stops this service once the leave has happened. Stopping
                // here would drop the foreground service even when the leave
                // failed and the call is still running.
                return START_NOT_STICKY
            }
            ACTION_RECONNECTING -> {
                // No call holds it (its start was refused): there is nothing to keep up
                if (wakeLock == null) {
                    stopSelf()
                    return START_NOT_STICKY
                }
                // The service as it stands, with what is true now on its notification
                val name = intent.getStringExtra(EXTRA_CHANNEL_NAME) ?: "voice channel"
                getSystemService(NotificationManager::class.java)
                    .notify(NOTIFICATION_ID, buildNotification(name, reconnecting = true))
                return START_NOT_STICKY
            }
        }

        val channelName = intent?.getStringExtra(EXTRA_CHANNEL_NAME) ?: "voice channel"
        val notification = buildNotification(channelName)

        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            // The microphone type is what keeps the capture alive with the
            // screen locked or another app in front; without it Android 11+
            // hands the call silence (H4-02). Only with the permission:
            // Android 14 throws for a microphone-type start without it, and
            // MainActivity starts this again once it is granted.
            var types = ServiceInfo.FOREGROUND_SERVICE_TYPE_MEDIA_PLAYBACK
            if (checkSelfPermission(android.Manifest.permission.RECORD_AUDIO)
                == PackageManager.PERMISSION_GRANTED) {
                types = types or ServiceInfo.FOREGROUND_SERVICE_TYPE_MICROPHONE
            }
            // Android 14 also throws for a microphone type first asked for in the
            // background, which would end the app: the call is heard, and the
            // microphone comes back with the app in front
            runCatching { startForeground(NOTIFICATION_ID, notification, types) }.onFailure {
                android.util.Log.w("VoIPC", "the call's service got no microphone", it)
                refused = true
                startForeground(NOTIFICATION_ID, notification, ServiceInfo.FOREGROUND_SERVICE_TYPE_MEDIA_PLAYBACK)
            }
        } else if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
            startForeground(
                NOTIFICATION_ID,
                notification,
                ServiceInfo.FOREGROUND_SERVICE_TYPE_MEDIA_PLAYBACK
            )
        } else {
            startForeground(NOTIFICATION_ID, notification)
        }

        // Acquire partial wake lock to keep CPU running for voice processing.
        // Every start lands here (a channel switch, the permission upgrade),
        // so the previous one goes first rather than piling up.
        // Held for the whole call, with no timeout: a 30-minute one ran out in
        // the middle of long screen-off calls. Leaving voice stops this
        // service, and onDestroy releases it.
        wakeLock?.let { if (it.isHeld) it.release() }
        val pm = getSystemService(POWER_SERVICE) as PowerManager
        wakeLock = pm.newWakeLock(
            PowerManager.PARTIAL_WAKE_LOCK,
            "VoIPC::VoiceCall"
        ).apply {
            acquire()
        }

        // Not sticky: the call lives in the activity's process. A service
        // Android restarts on its own after that process died has no call to
        // hold, and would show "In voice" over nothing (H4-14).
        return START_NOT_STICKY
    }

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onDestroy() {
        wakeLock?.let {
            if (it.isHeld) it.release()
        }
        wakeLock = null
        super.onDestroy()
    }

    private fun createNotificationChannel() {
        val channel = NotificationChannel(
            CHANNEL_ID,
            "Voice Call",
            NotificationManager.IMPORTANCE_LOW
        ).apply {
            description = "Active voice call notification"
            setShowBadge(false)
        }
        val manager = getSystemService(NotificationManager::class.java)
        manager.createNotificationChannel(channel)
    }

    private fun buildNotification(channelName: String, reconnecting: Boolean = false): Notification {
        // Tap notification to return to app
        val openIntent = Intent(this, MainActivity::class.java).apply {
            flags = Intent.FLAG_ACTIVITY_SINGLE_TOP or Intent.FLAG_ACTIVITY_CLEAR_TOP
        }
        val openPending = PendingIntent.getActivity(
            this, 0, openIntent,
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE
        )

        // Disconnect action
        val disconnectIntent = Intent(this, VoiceService::class.java).apply {
            action = ACTION_DISCONNECT
        }
        val disconnectPending = PendingIntent.getService(
            this, 1, disconnectIntent,
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE
        )

        return NotificationCompat.Builder(this, CHANNEL_ID)
            .setContentTitle("VoIPC")
            .setContentText(if (reconnecting) "Reconnecting to #$channelName" else "In voice: #$channelName")
            .setSmallIcon(android.R.drawable.ic_lock_silent_mode_off)
            .setOngoing(true)
            .setContentIntent(openPending)
            .apply {
                // There is no call to leave until the server is back: a tap opens
                // the app, whose own Cancel gives up on it
                if (!reconnecting) {
                    addAction(
                        android.R.drawable.ic_menu_close_clear_cancel,
                        "Leave voice",
                        disconnectPending
                    )
                }
            }
            .setCategory(NotificationCompat.CATEGORY_CALL)
            .build()
    }
}
