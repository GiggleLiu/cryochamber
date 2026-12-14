package com.cryochamber.console

import android.content.Intent
import android.os.Build
import android.os.Bundle
import android.view.View
import android.webkit.WebView
import androidx.activity.OnBackPressedCallback
import androidx.activity.enableEdgeToEdge
import androidx.core.view.ViewCompat
import androidx.core.view.WindowInsetsCompat
import org.json.JSONObject
import java.lang.ref.WeakReference

class MainActivity : TauriActivity() {
  private var activeWebView: WebView? = null

  override fun onWebViewCreate(webView: WebView) {
    super.onWebViewCreate(webView)
    activeWebView = webView
    sharedWebView = WeakReference(webView)
    flushPendingCallAction(webView)
  }

  override fun onCreate(savedInstanceState: Bundle?) {
    enableEdgeToEdge()
    super.onCreate(savedInstanceState)

    val contentView: View = findViewById(android.R.id.content)
    ViewCompat.setOnApplyWindowInsetsListener(contentView) { view, windowInsets ->
      val insets = windowInsets.getInsets(
        WindowInsetsCompat.Type.systemBars()
          or WindowInsetsCompat.Type.displayCutout()
          or WindowInsetsCompat.Type.ime()
      )
      view.setPadding(insets.left, insets.top, insets.right, insets.bottom)
      WindowInsetsCompat.CONSUMED
    }

    onBackPressedDispatcher.addCallback(this, object : OnBackPressedCallback(true) {
      override fun handleOnBackPressed() {
        val wv = activeWebView
        if (wv == null) {
          moveTaskToBack(true)
          return
        }
        wv.evaluateJavascript(
          "window.dispatchEvent(new CustomEvent('cryo:android-back'));",
          null
        )
      }
    })

    handleCallIntent(intent)
  }

  override fun onNewIntent(intent: Intent) {
    super.onNewIntent(intent)
    setIntent(intent)
    handleCallIntent(intent)
  }

  override fun onPause() {
    super.onPause()
    // Reset lock-screen bypass once the activity moves to the background.
    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O_MR1) {
      setShowWhenLocked(false)
      setTurnScreenOn(false)
    }
  }

  override fun onDestroy() {
    if (sharedWebView?.get() === activeWebView) {
      sharedWebView = null
    }
    activeWebView = null
    super.onDestroy()
  }

  private fun handleCallIntent(intent: Intent?) {
    if (intent == null) return
    val isRing = intent.getBooleanExtra(CallNotifier.EXTRA_RING, false)
    val action = intent.getStringExtra(CallNotifier.EXTRA_ACTION) ?: return
    val hubId = intent.getStringExtra(CallNotifier.EXTRA_HUB_ID).orEmpty()
    val chamberId = intent.getStringExtra(CallNotifier.EXTRA_CHAMBER_ID).orEmpty()
    val requestId = intent.getStringExtra(CallNotifier.EXTRA_REQUEST_ID).orEmpty()
    intent.removeExtra(CallNotifier.EXTRA_ACTION)
    intent.removeExtra(CallNotifier.EXTRA_RING)

    if (isRing && Build.VERSION.SDK_INT >= Build.VERSION_CODES.O_MR1) {
      setShowWhenLocked(true)
      setTurnScreenOn(true)
    }
    if (requestId.isNotEmpty() && action != "open") {
      CallNotifier.cancelIncomingCall(this, requestId)
    }
    dispatchCallAction(action, hubId, chamberId, requestId)
  }

  companion object {
    @Volatile
    private var sharedWebView: WeakReference<WebView>? = null

    @Volatile
    private var pendingCallActionJson: String? = null

    fun dispatchCallAction(action: String, hubId: String, chamberId: String, requestId: String) {
      val json = JSONObject().apply {
        put("action", action)
        put("hubId", hubId)
        put("chamberId", chamberId)
        put("requestId", requestId)
      }.toString()
      val wv = sharedWebView?.get()
      if (wv == null) {
        pendingCallActionJson = json
        return
      }
      val script = "window.dispatchEvent(new CustomEvent('cryo:call-action', { detail: $json }));"
      wv.post { wv.evaluateJavascript(script, null) }
    }

    private fun flushPendingCallAction(wv: WebView) {
      val json = pendingCallActionJson ?: return
      pendingCallActionJson = null
      val script = "window.dispatchEvent(new CustomEvent('cryo:call-action', { detail: $json }));"
      // Brief delay gives React's root listener time to mount after cold launch.
      wv.postDelayed({ wv.evaluateJavascript(script, null) }, 800)
    }
  }
}
