package com.cryochamber.console

import android.app.KeyguardManager
import android.content.Context
import android.content.Intent
import android.graphics.Color
import android.graphics.Typeface
import android.graphics.drawable.GradientDrawable
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.view.Gravity
import android.view.WindowManager
import android.widget.Button
import android.widget.LinearLayout
import android.widget.TextView
import androidx.appcompat.app.AppCompatActivity
import java.lang.ref.WeakReference

/**
 * Non-exported, call-only lock-screen activity displayed by incoming-call
 * full-screen intents.
 *
 * Intentionally contains NO WebView, credentials, or console navigation:
 * - While the keyguard is locked, only a redacted title ("Incoming Cryo call")
 *   is shown so private chamber names and briefs stay hidden above the lock screen.
 * - Tapping Decline silences the ring, dispatches the decline action, and finishes
 *   immediately without ever unlocking or exposing MainActivity.
 * - Tapping Answer requests keyguard unlock (on API 26+) before launching
 *   MainActivity with the in-process provenance token.
 * - Auto-closes immediately when the call is answered/declined/expired remotely
 *   or when the call's timeout elapses.
 */
class IncomingCallActivity : AppCompatActivity() {
    private val mainHandler = Handler(Looper.getMainLooper())
    private var autoFinishRunnable: Runnable? = null

    private var hubId: String = ""
    private var chamberId: String = ""
    private var requestId: String = ""

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)

        // Reject any launch lacking the in-process provenance token.
        val token = intent.getStringExtra(CallNotifier.EXTRA_INTERNAL_TOKEN)
        if (token != CallNotifier.INTERNAL_INTENT_TOKEN) {
            finish()
            return
        }

        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O_MR1) {
            setShowWhenLocked(true)
            setTurnScreenOn(true)
        } else {
            @Suppress("DEPRECATION")
            window.addFlags(
                WindowManager.LayoutParams.FLAG_SHOW_WHEN_LOCKED or
                    WindowManager.LayoutParams.FLAG_TURN_SCREEN_ON
            )
        }

        hubId = intent.getStringExtra(CallNotifier.EXTRA_HUB_ID).orEmpty()
        chamberId = intent.getStringExtra(CallNotifier.EXTRA_CHAMBER_ID).orEmpty()
        requestId = intent.getStringExtra(CallNotifier.EXTRA_REQUEST_ID).orEmpty()
        val chamberName = intent.getStringExtra(CallNotifier.EXTRA_CHAMBER_NAME).orEmpty()
            .ifBlank { "Cryochamber" }
        val subject = intent.getStringExtra(CallNotifier.EXTRA_SUBJECT).orEmpty()
            .ifBlank { "Incoming agent call" }
        val urgency = intent.getStringExtra(CallNotifier.EXTRA_URGENCY).orEmpty()
        val timeoutMs = intent.getLongExtra(CallNotifier.EXTRA_TIMEOUT_MS, 90_000L)
            .coerceIn(5_000L, 600_000L)

        CallNotifier.registerIncomingCallActivity(this, hubId, requestId)

        val km = getSystemService(Context.KEYGUARD_SERVICE) as? KeyguardManager
        val isLocked = km?.isKeyguardLocked == true

        val headingText = when {
            isLocked && urgency == "urgent" -> "Urgent Cryo call"
            isLocked -> "Incoming Cryo call"
            urgency == "urgent" -> "Urgent call · $chamberName"
            else -> "Incoming call · $chamberName"
        }
        val subtitleText = if (isLocked) {
            "Unlock to view details and join the voice room"
        } else {
            subject
        }

        setContentView(buildLayout(headingText, subtitleText, urgency == "urgent"))

        val runnable = Runnable {
            if (!isFinishing) {
                finishAndRemoveTask()
            }
        }
        autoFinishRunnable = runnable
        mainHandler.postDelayed(runnable, timeoutMs)
    }

    override fun onDestroy() {
        autoFinishRunnable?.let { mainHandler.removeCallbacks(it) }
        autoFinishRunnable = null
        CallNotifier.unregisterIncomingCallActivity(this)
        super.onDestroy()
    }

    private fun buildLayout(heading: String, subtitle: String, urgent: Boolean): LinearLayout {
        val density = resources.displayMetrics.density
        fun dp(v: Int): Int = (v * density).toInt()

        val root = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            gravity = Gravity.CENTER
            setBackgroundColor(Color.parseColor("#0B0F17"))
            setPadding(dp(28), dp(48), dp(28), dp(48))
        }

        val badge = TextView(this).apply {
            text = if (urgent) "URGENT AGENT CALL" else "AGENT CALL"
            setTextColor(Color.parseColor(if (urgent) "#F87171" else "#60A5FA"))
            textSize = 12f
            typeface = Typeface.DEFAULT_BOLD
            gravity = Gravity.CENTER
        }
        root.addView(badge)

        val titleView = TextView(this).apply {
            text = heading
            setTextColor(Color.WHITE)
            textSize = 24f
            typeface = Typeface.DEFAULT_BOLD
            gravity = Gravity.CENTER
            setPadding(0, dp(14), 0, dp(10))
        }
        root.addView(titleView)

        val subView = TextView(this).apply {
            text = subtitle
            setTextColor(Color.parseColor("#94A3B8"))
            textSize = 15f
            gravity = Gravity.CENTER
            setPadding(0, 0, 0, dp(44))
        }
        root.addView(subView)

        val btnRow = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER
        }

        fun styledButton(label: String, bgHex: String): Button = Button(this).apply {
            text = label
            setTextColor(Color.WHITE)
            textSize = 16f
            typeface = Typeface.DEFAULT_BOLD
            isAllCaps = false
            background = GradientDrawable().apply {
                shape = GradientDrawable.RECTANGLE
                cornerRadius = dp(28).toFloat()
                setColor(Color.parseColor(bgHex))
            }
            setPadding(dp(28), dp(14), dp(28), dp(14))
        }

        val declineBtn = styledButton("Decline", "#DC2626").apply {
            setOnClickListener { handleDecline() }
        }
        val answerBtn = styledButton("Answer", "#16A34A").apply {
            setOnClickListener { handleAnswer() }
        }

        val lp = LinearLayout.LayoutParams(
            LinearLayout.LayoutParams.WRAP_CONTENT,
            LinearLayout.LayoutParams.WRAP_CONTENT
        ).apply {
            marginStart = dp(12)
            marginEnd = dp(12)
        }
        btnRow.addView(declineBtn, lp)
        btnRow.addView(answerBtn, lp)
        root.addView(btnRow)
        return root
    }

    private fun handleDecline() {
        CallNotifier.cancelIncomingCall(applicationContext, hubId, requestId)
        if (requestId.isNotEmpty() && requestId != "test-ring") {
            CallNotifier.enqueueNativeDecline(applicationContext, hubId, chamberId, requestId)
        }
        finishAndRemoveTask()
    }

    private fun handleAnswer() {
        CallNotifier.cancelIncomingCall(applicationContext, hubId, requestId)
        val launchMain = {
            if (requestId.isNotEmpty() && requestId != "test-ring") {
                val mainIntent = Intent(this, MainActivity::class.java).apply {
                    addFlags(
                        Intent.FLAG_ACTIVITY_NEW_TASK or
                            Intent.FLAG_ACTIVITY_SINGLE_TOP or
                            Intent.FLAG_ACTIVITY_CLEAR_TOP
                    )
                    putExtra(CallNotifier.EXTRA_INTERNAL_TOKEN, CallNotifier.INTERNAL_INTENT_TOKEN)
                    putExtra(CallNotifier.EXTRA_ACTION, "answer")
                    putExtra(CallNotifier.EXTRA_HUB_ID, hubId)
                    putExtra(CallNotifier.EXTRA_CHAMBER_ID, chamberId)
                    putExtra(CallNotifier.EXTRA_REQUEST_ID, requestId)
                }
                startActivity(mainIntent)
            }
            finishAndRemoveTask()
        }

        val km = getSystemService(Context.KEYGUARD_SERVICE) as? KeyguardManager
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O && km != null && km.isKeyguardLocked) {
            km.requestDismissKeyguard(
                this,
                object : KeyguardManager.KeyguardDismissCallback() {
                    override fun onDismissSucceeded() {
                        launchMain()
                    }

                    override fun onDismissCancelled() {
                        finishAndRemoveTask()
                    }

                    override fun onDismissError() {
                        finishAndRemoveTask()
                    }
                }
            )
        } else {
            launchMain()
        }
    }

    companion object {
        internal data class ActiveCallScreen(
            val ref: WeakReference<IncomingCallActivity>,
            val hubId: String,
            val requestId: String
        )
    }
}
