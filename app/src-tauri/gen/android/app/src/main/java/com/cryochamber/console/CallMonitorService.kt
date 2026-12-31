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
import android.net.Uri
import android.os.Build
import android.os.Handler
import android.os.IBinder
import android.os.Looper
import androidx.core.app.NotificationCompat
import androidx.core.app.NotificationManagerCompat
import androidx.core.app.Person
import androidx.core.app.ServiceCompat
import androidx.core.content.ContextCompat
import org.json.JSONArray
import org.json.JSONObject
import java.lang.ref.WeakReference
import java.security.SecureRandom
import java.util.UUID
import java.util.concurrent.ConcurrentHashMap

/**
 * Foreground service keeping Cryochamber's Rust SSE call monitor alive while
 * the app is minimized or the screen is locked (no Google FCM required).
 *
 * Uses START_NOT_STICKY so Android never resurrects an empty service shell
 * advertising "Ready" after process reclamation when no Rust SSE monitor tasks
 * are running.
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
            .setContentText("Listening for incoming agent calls")
            .setOngoing(true)
            .setSilent(true)
            .setPriority(NotificationCompat.PRIORITY_MIN)
            .setForegroundServiceBehavior(NotificationCompat.FOREGROUND_SERVICE_DEFERRED)
            .setVisibility(NotificationCompat.VISIBILITY_PUBLIC)
            .setContentIntent(openPi)
            .build()

        val fgType = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE) {
            ServiceInfo.FOREGROUND_SERVICE_TYPE_REMOTE_MESSAGING
        } else {
            0
        }
        try {
            ServiceCompat.startForeground(this, MONITOR_NOTIFICATION_ID, notification, fgType)
            isRunning = true
        } catch (_: Exception) {
            isRunning = false
            stopSelf()
            return START_NOT_STICKY
        }
        return START_NOT_STICKY
    }

    override fun onDestroy() {
        isRunning = false
        super.onDestroy()
    }

    companion object {
        private const val MONITOR_NOTIFICATION_ID = 41001

        @Volatile
        var isRunning: Boolean = false
            private set

        @Volatile
        var isWanted: Boolean = false
            private set

        fun canRunMonitor(context: Context): Boolean {
            return NotificationManagerCompat.from(context).areNotificationsEnabled() &&
                CallNotifier.isCallChannelEnabled(context)
        }

        private fun stopServiceOnly(context: Context) {
            isRunning = false
            context.stopService(Intent(context, CallMonitorService::class.java))
        }

        fun start(context: Context): Boolean {
            return try {
                val intent = Intent(context, CallMonitorService::class.java)
                ContextCompat.startForegroundService(context, intent)
                true
            } catch (_: Exception) {
                isRunning = false
                false
            }
        }

        fun stop(context: Context) {
            isWanted = false
            stopServiceOnly(context)
        }

        /** Arm or disarm background call monitoring. When Cryochamber is
         *  currently foregrounded, keep [isWanted] armed without showing the
         *  foreground-service notification until [onAppBackgrounded] runs. */
        fun setWanted(context: Context, wanted: Boolean): Boolean {
            val appCtx = context.applicationContext
            if (!wanted || !canRunMonitor(appCtx)) {
                isWanted = false
                stopServiceOnly(appCtx)
                return false
            }
            isWanted = true
            if (MainActivity.isForeground) {
                stopServiceOnly(appCtx)
                return true
            }
            return start(appCtx)
        }

        /** Hide the background listener notification while the app is open. */
        fun onAppForegrounded(context: Context) {
            stopServiceOnly(context.applicationContext)
        }

        /** Promote the background listener synchronously inside `onPause()`
         *  (within Android 12+'s foreground-transition exemption window). */
        fun onAppBackgrounded(context: Context) {
            val appCtx = context.applicationContext
            if (!isWanted) return
            if (canRunMonitor(appCtx)) {
                start(appCtx)
            } else {
                isWanted = false
                stopServiceOnly(appCtx)
            }
        }
    }
}

/**
 * Bounded, durable queue of pending notification actions (`answer` / `decline` /
 * `open`) drained by React ONLY after store + credentials finish initializing.
 */
object CallActionQueue {
    private const val PREFS_NAME = "cryo_pending_call_actions"
    private const val PREFS_KEY = "queue_json"
    private const val MAX_ACTIONS = 16
    private const val ACTION_TTL_MS = 5 * 60 * 1000L

    private val lock = Any()

    data class PendingAction(
        val id: String,
        val action: String,
        val hubId: String,
        val chamberId: String,
        val requestId: String,
        val createdAtMs: Long
    ) {
        fun toJson(): JSONObject = JSONObject().apply {
            put("id", id)
            put("action", action)
            put("hubId", hubId)
            put("chamberId", chamberId)
            put("requestId", requestId)
            put("createdAtMs", createdAtMs)
        }
    }

    fun enqueue(
        context: Context,
        action: String,
        hubId: String,
        chamberId: String,
        requestId: String
    ): PendingAction {
        synchronized(lock) {
            val now = System.currentTimeMillis()
            val list = loadLocked(context, now)
            // Deduplicate identical (hubId, requestId, action) entries.
            list.removeAll {
                it.hubId == hubId && it.requestId == requestId && it.action == action
            }
            val item = PendingAction(
                id = UUID.randomUUID().toString(),
                action = action,
                hubId = hubId,
                chamberId = chamberId,
                requestId = requestId,
                createdAtMs = now
            )
            list.add(item)
            while (list.size > MAX_ACTIONS) {
                list.removeAt(0)
            }
            saveLocked(context, list)
            return item
        }
    }

    fun peekAll(context: Context): List<PendingAction> {
        synchronized(lock) {
            val now = System.currentTimeMillis()
            val list = loadLocked(context, now)
            saveLocked(context, list)
            return list.toList()
        }
    }

    fun ack(context: Context, actionId: String) {
        synchronized(lock) {
            val now = System.currentTimeMillis()
            val list = loadLocked(context, now)
            if (list.removeAll { it.id == actionId }) {
                saveLocked(context, list)
            }
        }
    }

    fun ackByRequest(context: Context, hubId: String, requestId: String, action: String) {
        synchronized(lock) {
            val now = System.currentTimeMillis()
            val list = loadLocked(context, now)
            if (list.removeAll {
                    (hubId.isEmpty() || it.hubId == hubId) &&
                        it.requestId == requestId &&
                        it.action == action
                }
            ) {
                saveLocked(context, list)
            }
        }
    }

    private fun loadLocked(context: Context, now: Long): MutableList<PendingAction> {
        val prefs = context.applicationContext.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)
        val raw = prefs.getString(PREFS_KEY, null) ?: return mutableListOf()
        val out = mutableListOf<PendingAction>()
        try {
            val arr = JSONArray(raw)
            for (i in 0 until arr.length()) {
                val obj = arr.optJSONObject(i) ?: continue
                val createdAt = obj.optLong("createdAtMs", 0L)
                if (now - createdAt > ACTION_TTL_MS) continue
                val id = obj.optString("id", "")
                val action = obj.optString("action", "")
                if (id.isEmpty() || action.isEmpty()) continue
                out.add(
                    PendingAction(
                        id = id,
                        action = action,
                        hubId = obj.optString("hubId", ""),
                        chamberId = obj.optString("chamberId", ""),
                        requestId = obj.optString("requestId", ""),
                        createdAtMs = createdAt
                    )
                )
            }
        } catch (_: Exception) {
            // Corrupt prefs: start fresh.
        }
        return out
    }

    private fun saveLocked(context: Context, list: List<PendingAction>) {
        val arr = JSONArray()
        for (item in list) {
            arr.put(item.toJson())
        }
        val prefs = context.applicationContext.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)
        prefs.edit().putString(PREFS_KEY, arr.toString()).apply()
    }
}

/**
 * Builds and cancels high-priority Android incoming-call notifications with
 * real ringtone audio, vibration, privacy-preserving lock-screen presentation
 * (via non-exported [IncomingCallActivity]), collision-free notification tags,
 * unique PendingIntent URIs, bounded ring timeout, and native Decline handoff.
 */
object CallNotifier {
    const val MONITOR_CHANNEL_ID = "cryo_bg_monitor_v3"
    private const val LEGACY_MONITOR_CHANNEL_ID = "cryo_bg_monitor_v2"
    const val CALL_CHANNEL_ID = "cryo_incoming_calls_v2"
    private const val CALL_NOTIFICATION_ID = 42001

    /** Process-scoped cryptographic provenance token verifying call intents. */
    val INTERNAL_INTENT_TOKEN: String = run {
        val bytes = ByteArray(24)
        SecureRandom().nextBytes(bytes)
        bytes.joinToString("") { "%02x".format(it) }
    }

    private val mainHandler = Handler(Looper.getMainLooper())
    private val activeTags = ConcurrentHashMap<String, String>()
    private val autoCancelTimers = ConcurrentHashMap<String, Runnable>()
    private val pendingNativeDeclines = ConcurrentHashMap<String, NativeDecline>()

    @Volatile
    private var activeCallScreen: IncomingCallActivity.Companion.ActiveCallScreen? = null

    data class NativeDecline(
        val hubId: String,
        val chamberId: String,
        val requestId: String
    ) {
        fun toJson(): JSONObject = JSONObject().apply {
            put("hub_id", hubId)
            put("chamber_id", chamberId)
            put("request_id", requestId)
        }
    }

    internal fun registerIncomingCallActivity(
        activity: IncomingCallActivity,
        hubId: String,
        requestId: String
    ) {
        activeCallScreen = IncomingCallActivity.Companion.ActiveCallScreen(
            WeakReference(activity),
            hubId,
            requestId
        )
    }

    internal fun unregisterIncomingCallActivity(activity: IncomingCallActivity) {
        val cur = activeCallScreen
        if (cur?.ref?.get() === activity) {
            activeCallScreen = null
        }
    }

    private fun closeCallScreenIfMatching(hubId: String, requestId: String) {
        val cur = activeCallScreen ?: return
        val match = requestId.isEmpty() ||
            (cur.requestId == requestId && (hubId.isEmpty() || cur.hubId == hubId))
        if (!match) return
        activeCallScreen = null
        mainHandler.post {
            val act = cur.ref.get()
            if (act != null && !act.isFinishing) {
                act.finishAndRemoveTask()
            }
        }
    }

    fun enqueueNativeDecline(
        context: Context,
        hubId: String,
        chamberId: String,
        requestId: String
    ) {
        if (requestId.isEmpty() || requestId == "test-ring") return
        val key = scopedKey(hubId, requestId)
        pendingNativeDeclines[key] = NativeDecline(hubId, chamberId, requestId)
        // Also persist to CallActionQueue as durable fallback if the process dies
        // before Rust executes the decline.
        CallActionQueue.enqueue(context, "decline", hubId, chamberId, requestId)
        MainActivity.notifyPendingCallActions()
    }

    fun takePendingNativeDeclines(): List<NativeDecline> {
        val out = mutableListOf<NativeDecline>()
        val keys = pendingNativeDeclines.keys.toList()
        for (k in keys) {
            pendingNativeDeclines.remove(k)?.let { out.add(it) }
        }
        return out
    }

    fun ensureChannels(context: Context) {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.O) return
        val nm = context.getSystemService(Context.NOTIFICATION_SERVICE) as NotificationManager

        nm.deleteNotificationChannel(LEGACY_MONITOR_CHANNEL_ID)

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
                description = "Rings with high-priority alert when a chamber agent calls you."
                lockscreenVisibility = Notification.VISIBILITY_PRIVATE
                setSound(ringtoneUri, audioAttrs)
                enableVibration(true)
                vibrationPattern = longArrayOf(0, 400, 300, 400, 300, 400)
                setBypassDnd(true)
            }
            nm.createNotificationChannel(callChannel)
        }
    }

    fun isCallChannelEnabled(context: Context): Boolean {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.O) return true
        ensureChannels(context)
        val nm = context.getSystemService(Context.NOTIFICATION_SERVICE) as NotificationManager
        val ch = nm.getNotificationChannel(CALL_CHANNEL_ID) ?: return false
        return ch.importance != NotificationManager.IMPORTANCE_NONE
    }

    fun canUseFullScreenIntent(context: Context): Boolean {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.UPSIDE_DOWN_CAKE) return true
        val nm = context.getSystemService(Context.NOTIFICATION_SERVICE) as NotificationManager
        return nm.canUseFullScreenIntent()
    }

    private fun scopedKey(hubId: String, requestId: String): String =
        "${hubId.trim()}::${requestId.trim()}"

    private fun notificationTag(hubId: String, requestId: String): String =
        "cryo_call:${hubId.trim()}:${requestId.trim()}"

    private fun actionUri(action: String, hubId: String, requestId: String): Uri =
        Uri.parse("cryo-call://$action/${Uri.encode(hubId)}/${Uri.encode(requestId)}")

    fun showIncomingCall(
        context: Context,
        hubId: String,
        chamberId: String,
        chamberName: String,
        requestId: String,
        subject: String,
        brief: String,
        urgency: String,
        timeoutMs: Long = 90_000L
    ) {
        val isTest = requestId == "test-ring"
        // Avoid double-ringing when the Console is already visible in the foreground
        // (unless the user explicitly triggered a test ring from Settings).
        if (!isTest && MainActivity.isForeground) {
            return
        }

        ensureChannels(context)
        val nm = context.getSystemService(Context.NOTIFICATION_SERVICE) as NotificationManager
        val boundedTimeoutMs = if (isTest) {
            15_000L
        } else {
            timeoutMs.coerceIn(5_000L, 600_000L)
        }
        val key = scopedKey(hubId, requestId.ifBlank { "default" })
        val tag = notificationTag(hubId, requestId.ifBlank { "default" })
        activeTags[key] = tag

        // Full-screen intent ALWAYS targets the dedicated non-exported
        // lock-screen-only IncomingCallActivity — NEVER MainActivity.
        val fullScreenIntent = Intent(context, IncomingCallActivity::class.java).apply {
            data = actionUri("ring", hubId, requestId)
            addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_NO_USER_ACTION)
            putExtra(EXTRA_INTERNAL_TOKEN, INTERNAL_INTENT_TOKEN)
            putExtra(EXTRA_HUB_ID, hubId)
            putExtra(EXTRA_CHAMBER_ID, chamberId)
            putExtra(EXTRA_CHAMBER_NAME, chamberName)
            putExtra(EXTRA_REQUEST_ID, requestId)
            putExtra(EXTRA_SUBJECT, subject)
            putExtra(EXTRA_URGENCY, urgency)
            putExtra(EXTRA_TIMEOUT_MS, boundedTimeoutMs)
        }
        val fullScreenPi = PendingIntent.getActivity(
            context,
            0,
            fullScreenIntent,
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE
        )

        val mainFlags = Intent.FLAG_ACTIVITY_NEW_TASK or
            Intent.FLAG_ACTIVITY_SINGLE_TOP or
            Intent.FLAG_ACTIVITY_CLEAR_TOP

        // Content tap & Answer open MainActivity (which does NOT bypass the
        // keyguard, so Android automatically requires unlock when locked).
        val openIntent = Intent(context, MainActivity::class.java).apply {
            data = actionUri("open", hubId, requestId)
            addFlags(mainFlags)
            putExtra(EXTRA_INTERNAL_TOKEN, INTERNAL_INTENT_TOKEN)
            putExtra(EXTRA_ACTION, "open")
            putExtra(EXTRA_HUB_ID, hubId)
            putExtra(EXTRA_CHAMBER_ID, chamberId)
            putExtra(EXTRA_REQUEST_ID, requestId)
        }
        val openPi = PendingIntent.getActivity(
            context,
            0,
            openIntent,
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE
        )

        val answerIntent = Intent(context, MainActivity::class.java).apply {
            data = actionUri("answer", hubId, requestId)
            addFlags(mainFlags)
            putExtra(EXTRA_INTERNAL_TOKEN, INTERNAL_INTENT_TOKEN)
            putExtra(EXTRA_ACTION, "answer")
            putExtra(EXTRA_HUB_ID, hubId)
            putExtra(EXTRA_CHAMBER_ID, chamberId)
            putExtra(EXTRA_REQUEST_ID, requestId)
        }
        val answerPi = PendingIntent.getActivity(
            context,
            0,
            answerIntent,
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE
        )

        val declineIntent = Intent(context, CallActionReceiver::class.java).apply {
            data = actionUri("decline", hubId, requestId)
            putExtra(EXTRA_INTERNAL_TOKEN, INTERNAL_INTENT_TOKEN)
            putExtra(EXTRA_ACTION, "decline")
            putExtra(EXTRA_HUB_ID, hubId)
            putExtra(EXTRA_CHAMBER_ID, chamberId)
            putExtra(EXTRA_REQUEST_ID, requestId)
        }
        val declinePi = PendingIntent.getBroadcast(
            context,
            0,
            declineIntent,
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE
        )

        val title = if (urgency == "urgent") {
            "Urgent call · $chamberName"
        } else {
            "Incoming call · $chamberName"
        }
        val text = if (brief.isNotBlank()) "$subject — $brief" else subject

        val publicRedacted = NotificationCompat.Builder(context, CALL_CHANNEL_ID)
            .setSmallIcon(R.mipmap.ic_launcher)
            .setContentTitle(if (urgency == "urgent") "Urgent Cryo call" else "Incoming Cryo call")
            .setContentText("Unlock to view details")
            .setCategory(NotificationCompat.CATEGORY_CALL)
            .build()

        val builder = NotificationCompat.Builder(context, CALL_CHANNEL_ID)
            .setSmallIcon(R.mipmap.ic_launcher)
            .setContentTitle(title)
            .setContentText(text)
            .setCategory(NotificationCompat.CATEGORY_CALL)
            .setPriority(NotificationCompat.PRIORITY_MAX)
            .setVisibility(NotificationCompat.VISIBILITY_PRIVATE)
            .setPublicVersion(publicRedacted)
            .setOngoing(true)
            .setAutoCancel(true)
            .setTimeoutAfter(boundedTimeoutMs)
            .setSound(RingtoneManager.getDefaultUri(RingtoneManager.TYPE_RINGTONE))
            .setVibrate(longArrayOf(0, 400, 300, 400, 300, 400))
            .setContentIntent(openPi)

        // Android 12-13 rejects CallStyle notifications that are neither FGS
        // notifications nor equipped with a fullScreenIntent, so keep synthetic
        // test rings (which intentionally skip fullScreenIntent) on BigTextStyle.
        if (!isTest && Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
            val callerLabel = if (urgency == "urgent") "$chamberName · Urgent" else chamberName
            val caller = Person.Builder()
                .setName(callerLabel.ifBlank { "Cryochamber" })
                .setImportant(true)
                .build()
            builder.setStyle(
                NotificationCompat.CallStyle.forIncomingCall(caller, declinePi, answerPi)
                    .setIsVideo(false)
            )
        } else {
            builder
                .setStyle(NotificationCompat.BigTextStyle().bigText(text))
                .addAction(0, "Decline", declinePi)
                .addAction(0, "Answer", answerPi)
        }

        // Never launch a full-screen activity for a synthetic test ring.
        if (!isTest) {
            builder.setFullScreenIntent(fullScreenPi, true)
        }

        val notification = builder.build()
        notification.flags = notification.flags or Notification.FLAG_INSISTENT
        nm.notify(tag, CALL_NOTIFICATION_ID, notification)

        // Fallback auto-cancel timer for API 24-25 and to guarantee FLAG_INSISTENT
        // never rings beyond the call deadline.
        autoCancelTimers.remove(key)?.let { mainHandler.removeCallbacks(it) }
        val appCtx = context.applicationContext
        val cancelTask = Runnable {
            cancelIncomingCall(appCtx, hubId, requestId)
        }
        autoCancelTimers[key] = cancelTask
        mainHandler.postDelayed(cancelTask, boundedTimeoutMs)
    }

    fun cancelIncomingCall(context: Context, hubId: String, requestId: String?) {
        val nm = context.getSystemService(Context.NOTIFICATION_SERVICE) as NotificationManager
        val cleanReq = requestId?.trim().orEmpty()
        val cleanHub = hubId.trim()

        if (cleanReq.isEmpty() && cleanHub.isEmpty()) {
            for (tag in activeTags.values) {
                nm.cancel(tag, CALL_NOTIFICATION_ID)
            }
            activeTags.clear()
            for (r in autoCancelTimers.values) {
                mainHandler.removeCallbacks(r)
            }
            autoCancelTimers.clear()
            closeCallScreenIfMatching("", "")
            return
        }

        val keysToRemove = activeTags.keys.filter { k ->
            val parts = k.split("::", limit = 2)
            val kHub = parts.getOrElse(0) { "" }
            val kReq = parts.getOrElse(1) { "" }
            val hubMatches = cleanHub.isEmpty() || kHub == cleanHub
            val reqMatches = cleanReq.isEmpty() || kReq == cleanReq
            hubMatches && reqMatches
        }
        for (k in keysToRemove) {
            activeTags.remove(k)?.let { tag ->
                nm.cancel(tag, CALL_NOTIFICATION_ID)
            }
            autoCancelTimers.remove(k)?.let { mainHandler.removeCallbacks(it) }
        }
        if (cleanReq.isNotEmpty() && cleanHub.isNotEmpty()) {
            nm.cancel(notificationTag(cleanHub, cleanReq), CALL_NOTIFICATION_ID)
        }
        closeCallScreenIfMatching(cleanHub, cleanReq)
    }

    const val EXTRA_INTERNAL_TOKEN = "cryo_internal_token"
    const val EXTRA_ACTION = "cryo_call_action"
    const val EXTRA_HUB_ID = "cryo_hub_id"
    const val EXTRA_CHAMBER_ID = "cryo_chamber_id"
    const val EXTRA_CHAMBER_NAME = "cryo_chamber_name"
    const val EXTRA_REQUEST_ID = "cryo_request_id"
    const val EXTRA_SUBJECT = "cryo_subject"
    const val EXTRA_URGENCY = "cryo_urgency"
    const val EXTRA_TIMEOUT_MS = "cryo_timeout_ms"
}

/** Handles notification Decline taps without waking or unlocking MainActivity. */
class CallActionReceiver : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
        val action = intent.getStringExtra(CallNotifier.EXTRA_ACTION) ?: return
        val hubId = intent.getStringExtra(CallNotifier.EXTRA_HUB_ID).orEmpty()
        val chamberId = intent.getStringExtra(CallNotifier.EXTRA_CHAMBER_ID).orEmpty()
        val requestId = intent.getStringExtra(CallNotifier.EXTRA_REQUEST_ID).orEmpty()
        CallNotifier.cancelIncomingCall(context, hubId, requestId)
        if (action == "decline" && requestId.isNotEmpty() && requestId != "test-ring") {
            CallNotifier.enqueueNativeDecline(context, hubId, chamberId, requestId)
        }
    }
}
