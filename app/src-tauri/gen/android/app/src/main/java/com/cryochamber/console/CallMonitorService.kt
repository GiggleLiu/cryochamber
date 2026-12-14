package com.cryochamber.console

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.pm.ServiceInfo
import android.media.AudioAttributes
import android.media.RingtoneManager
import android.os.Build
import android.os.IBinder
import androidx.core.app.NotificationCompat
import androidx.core.app.ServiceCompat
import androidx.core.content.ContextCompat
import java.util.concurrent.ConcurrentHashMap

/**
 * Sticky foreground service keeping Cryochamber's Rust SSE call monitor alive
 * while the app is minimized or the screen is locked (no Google FCM required).
 */
class CallMonitorService : Service() {
    override fun onBind(intent: Intent?): IBinder? = null

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        CallNotifier.ensureChannels(this)
        val openIntent = Intent(this, MainActivity::class.java).apply {
            addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_SINGLE_TOP)
        }
        val openPi = PendingIntent.getActivity(
            this,
            0,
            openIntent,
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE
        )
        val notification = NotificationCompat.Builder(this, CallNotifier.MONITOR_CHANNEL_ID)
            .setSmallIcon(R.mipmap.ic_launcher)
            .setContentTitle("Cryochamber")
            .setContentText("Ready for incoming agent calls")
            .setOngoing(true)
            .setSilent(true)
            .setPriority(NotificationCompat.PRIORITY_MIN)
            .setContentIntent(openPi)
            .build()

        val fgType = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE) {
            ServiceInfo.FOREGROUND_SERVICE_TYPE_REMOTE_MESSAGING
        } else {
            0
        }
        try {
            ServiceCompat.startForeground(this, MONITOR_NOTIFICATION_ID, notification, fgType)
        } catch (_: Exception) {
            stopSelf()
            return START_NOT_STICKY
        }
        return START_STICKY
    }

    companion object {
        private const val MONITOR_NOTIFICATION_ID = 41001

        fun start(context: Context) {
            val intent = Intent(context, CallMonitorService::class.java)
            ContextCompat.startForegroundService(context, intent)
        }

        fun stop(context: Context) {
            context.stopService(Intent(context, CallMonitorService::class.java))
        }
    }
}

/**
 * Builds and cancels high-priority Android incoming-call notifications with
 * real ringtone audio, vibration, full-screen lock-screen wake, and
 * Answer / Decline buttons.
 */
object CallNotifier {
    const val MONITOR_CHANNEL_ID = "cryo_bg_monitor"
    const val CALL_CHANNEL_ID = "cryo_incoming_calls_v1"
    private const val CALL_NOTIFICATION_BASE = 42000

    private val activeNotifications = ConcurrentHashMap<String, Int>()

    fun ensureChannels(context: Context) {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.O) return
        val nm = context.getSystemService(Context.NOTIFICATION_SERVICE) as NotificationManager

        if (nm.getNotificationChannel(MONITOR_CHANNEL_ID) == null) {
            val monitorChannel = NotificationChannel(
                MONITOR_CHANNEL_ID,
                "Background call listener",
                NotificationManager.IMPORTANCE_MIN
            ).apply {
                description = "Keeps Cryochamber connected to receive incoming agent calls."
                setShowBadge(false)
                setSound(null, null)
                enableVibration(false)
            }
            nm.createNotificationChannel(monitorChannel)
        }

        if (nm.getNotificationChannel(CALL_CHANNEL_ID) == null) {
            val ringtoneUri = RingtoneManager.getDefaultUri(RingtoneManager.TYPE_RINGTONE)
            val audioAttrs = AudioAttributes.Builder()
                .setContentType(AudioAttributes.CONTENT_TYPE_SONIFICATION)
                .setUsage(AudioAttributes.USAGE_NOTIFICATION_RINGTONE)
                .build()
            val callChannel = NotificationChannel(
                CALL_CHANNEL_ID,
                "Incoming agent calls",
                NotificationManager.IMPORTANCE_HIGH
            ).apply {
                description = "Rings with full-screen alert when a chamber agent calls you."
                lockscreenVisibility = Notification.VISIBILITY_PUBLIC
                setSound(ringtoneUri, audioAttrs)
                enableVibration(true)
                vibrationPattern = longArrayOf(0, 400, 300, 400, 300, 400)
                setBypassDnd(true)
            }
            nm.createNotificationChannel(callChannel)
        }
    }

    fun showIncomingCall(
        context: Context,
        hubId: String,
        chamberId: String,
        chamberName: String,
        requestId: String,
        subject: String,
        brief: String,
        urgency: String
    ) {
        ensureChannels(context)
        val nm = context.getSystemService(Context.NOTIFICATION_SERVICE) as NotificationManager
        val key = requestId.ifBlank { "default" }
        val notifId = CALL_NOTIFICATION_BASE + (key.hashCode() and 0x0fff)
        activeNotifications[key] = notifId

        val baseFlags = Intent.FLAG_ACTIVITY_NEW_TASK or
            Intent.FLAG_ACTIVITY_SINGLE_TOP or
            Intent.FLAG_ACTIVITY_CLEAR_TOP

        val openIntent = Intent(context, MainActivity::class.java).apply {
            addFlags(baseFlags)
            putExtra(EXTRA_RING, true)
            putExtra(EXTRA_ACTION, "open")
            putExtra(EXTRA_HUB_ID, hubId)
            putExtra(EXTRA_CHAMBER_ID, chamberId)
            putExtra(EXTRA_REQUEST_ID, requestId)
        }
        val fullScreenPi = PendingIntent.getActivity(
            context,
            notifId,
            openIntent,
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE
        )

        val answerIntent = Intent(context, MainActivity::class.java).apply {
            addFlags(baseFlags)
            putExtra(EXTRA_RING, true)
            putExtra(EXTRA_ACTION, "answer")
            putExtra(EXTRA_HUB_ID, hubId)
            putExtra(EXTRA_CHAMBER_ID, chamberId)
            putExtra(EXTRA_REQUEST_ID, requestId)
        }
        val answerPi = PendingIntent.getActivity(
            context,
            notifId + 10000,
            answerIntent,
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE
        )

        val declineIntent = Intent(context, CallActionReceiver::class.java).apply {
            putExtra(EXTRA_ACTION, "decline")
            putExtra(EXTRA_HUB_ID, hubId)
            putExtra(EXTRA_CHAMBER_ID, chamberId)
            putExtra(EXTRA_REQUEST_ID, requestId)
        }
        val declinePi = PendingIntent.getBroadcast(
            context,
            notifId + 20000,
            declineIntent,
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE
        )

        val title = if (urgency == "urgent") {
            "Urgent call · $chamberName"
        } else {
            "Incoming call · $chamberName"
        }
        val text = if (brief.isNotBlank()) "$subject — $brief" else subject

        val builder = NotificationCompat.Builder(context, CALL_CHANNEL_ID)
            .setSmallIcon(R.mipmap.ic_launcher)
            .setContentTitle(title)
            .setContentText(text)
            .setStyle(NotificationCompat.BigTextStyle().bigText(text))
            .setCategory(NotificationCompat.CATEGORY_CALL)
            .setPriority(NotificationCompat.PRIORITY_MAX)
            .setVisibility(NotificationCompat.VISIBILITY_PUBLIC)
            .setOngoing(true)
            .setAutoCancel(true)
            .setSound(RingtoneManager.getDefaultUri(RingtoneManager.TYPE_RINGTONE))
            .setVibrate(longArrayOf(0, 400, 300, 400, 300, 400))
            .setContentIntent(fullScreenPi)
            .setFullScreenIntent(fullScreenPi, true)
            .addAction(0, "Decline", declinePi)
            .addAction(0, "Answer", answerPi)

        val notification = builder.build()
        notification.flags = notification.flags or Notification.FLAG_INSISTENT
        nm.notify(notifId, notification)
    }

    fun cancelIncomingCall(context: Context, requestId: String?) {
        val nm = context.getSystemService(Context.NOTIFICATION_SERVICE) as NotificationManager
        val key = requestId?.trim().orEmpty()
        if (key.isEmpty()) {
            for (id in activeNotifications.values) {
                nm.cancel(id)
            }
            activeNotifications.clear()
            return
        }
        val removed = activeNotifications.remove(key)
        val notifId = removed ?: (CALL_NOTIFICATION_BASE + (key.hashCode() and 0x0fff))
        nm.cancel(notifId)
    }

    const val EXTRA_RING = "cryo_ring"
    const val EXTRA_ACTION = "cryo_call_action"
    const val EXTRA_HUB_ID = "cryo_hub_id"
    const val EXTRA_CHAMBER_ID = "cryo_chamber_id"
    const val EXTRA_REQUEST_ID = "cryo_request_id"
}

/** Handles notification Decline taps without pulling the app to foreground. */
class CallActionReceiver : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
        val action = intent.getStringExtra(CallNotifier.EXTRA_ACTION) ?: return
        val hubId = intent.getStringExtra(CallNotifier.EXTRA_HUB_ID).orEmpty()
        val chamberId = intent.getStringExtra(CallNotifier.EXTRA_CHAMBER_ID).orEmpty()
        val requestId = intent.getStringExtra(CallNotifier.EXTRA_REQUEST_ID).orEmpty()
        CallNotifier.cancelIncomingCall(context, requestId)
        MainActivity.dispatchCallAction(action, hubId, chamberId, requestId)
    }
}
