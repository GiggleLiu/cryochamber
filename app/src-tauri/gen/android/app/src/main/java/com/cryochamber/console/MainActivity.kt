package com.cryochamber.console

import android.Manifest
import android.content.Intent
import android.content.pm.PackageManager
import android.os.Build
import android.os.Bundle
import android.view.View
import android.webkit.WebView
import androidx.activity.OnBackPressedCallback
import androidx.activity.enableEdgeToEdge
import androidx.core.app.ActivityCompat
import androidx.core.content.ContextCompat
import androidx.core.view.ViewCompat
import androidx.core.view.WindowInsetsCompat
import java.lang.ref.WeakReference

class MainActivity : TauriActivity() {
  private var activeWebView: WebView? = null
  private var pendingNotifPermissionCallback: ((Boolean) -> Unit)? = null
  private var pendingBluetoothPermissionCallback: ((Boolean) -> Unit)? = null

  override fun onWebViewCreate(webView: WebView) {
    super.onWebViewCreate(webView)
    activeWebView = webView
    sharedWebView = WeakReference(webView)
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
    SharedInboundQueue.maybeCaptureIntent(this, intent)
  }

  override fun onNewIntent(intent: Intent) {
    super.onNewIntent(intent)
    setIntent(intent)
    handleCallIntent(intent)
    SharedInboundQueue.maybeCaptureIntent(this, intent)
  }

  override fun onResume() {
    super.onResume()
    isForeground = true
    CallMonitorService.onAppForegrounded(applicationContext)
    notifyPendingCallActions()
    notifyPendingSharedItems()
  }

  override fun onPause() {
    isForeground = false
    CallMonitorService.onAppBackgrounded(applicationContext)
    super.onPause()
  }

  override fun onDestroy() {
    isForeground = false
    if (sharedWebView?.get() === activeWebView) {
      sharedWebView = null
    }
    activeWebView = null
    pendingNotifPermissionCallback?.invoke(false)
    pendingNotifPermissionCallback = null
    pendingBluetoothPermissionCallback?.invoke(false)
    pendingBluetoothPermissionCallback = null
    CallAudioRouter.reset(applicationContext)
    super.onDestroy()
  }

  fun requestNotificationPermission(callback: (Boolean) -> Unit) {
    if (Build.VERSION.SDK_INT < Build.VERSION_CODES.TIRAMISU) {
      callback(true)
      return
    }
    val granted = ContextCompat.checkSelfPermission(
      this,
      Manifest.permission.POST_NOTIFICATIONS
    ) == PackageManager.PERMISSION_GRANTED
    if (granted) {
      callback(true)
      return
    }
    pendingNotifPermissionCallback?.invoke(false)
    pendingNotifPermissionCallback = callback
    ActivityCompat.requestPermissions(
      this,
      arrayOf(Manifest.permission.POST_NOTIFICATIONS),
      REQ_POST_NOTIFICATIONS
    )
  }

  fun requestBluetoothConnectPermission(callback: (Boolean) -> Unit) {
    if (Build.VERSION.SDK_INT < Build.VERSION_CODES.S) {
      callback(true)
      return
    }
    val granted = ContextCompat.checkSelfPermission(
      this,
      Manifest.permission.BLUETOOTH_CONNECT
    ) == PackageManager.PERMISSION_GRANTED
    if (granted) {
      callback(true)
      return
    }
    pendingBluetoothPermissionCallback?.invoke(false)
    pendingBluetoothPermissionCallback = callback
    ActivityCompat.requestPermissions(
      this,
      arrayOf(Manifest.permission.BLUETOOTH_CONNECT),
      REQ_BLUETOOTH_CONNECT
    )
  }

  override fun onRequestPermissionsResult(
    requestCode: Int,
    permissions: Array<out String>,
    grantResults: IntArray
  ) {
    super.onRequestPermissionsResult(requestCode, permissions, grantResults)
    if (requestCode == REQ_POST_NOTIFICATIONS) {
      val granted = grantResults.isNotEmpty() &&
        grantResults[0] == PackageManager.PERMISSION_GRANTED
      val cb = pendingNotifPermissionCallback
      pendingNotifPermissionCallback = null
      cb?.invoke(granted)
    } else if (requestCode == REQ_BLUETOOTH_CONNECT) {
      val granted = grantResults.isNotEmpty() &&
        grantResults[0] == PackageManager.PERMISSION_GRANTED
      val cb = pendingBluetoothPermissionCallback
      pendingBluetoothPermissionCallback = null
      cb?.invoke(granted)
    }
  }

  private fun handleCallIntent(intent: Intent?) {
    if (intent == null) return
    val action = intent.getStringExtra(CallNotifier.EXTRA_ACTION) ?: return
    val token = intent.getStringExtra(CallNotifier.EXTRA_INTERNAL_TOKEN)
    intent.removeExtra(CallNotifier.EXTRA_ACTION)
    intent.removeExtra(CallNotifier.EXTRA_INTERNAL_TOKEN)

    // MainActivity is exported for launcher/deep-links; strictly reject any
    // call action extra that does not carry our in-process provenance token.
    if (token != CallNotifier.INTERNAL_INTENT_TOKEN) {
      return
    }

    val hubId = intent.getStringExtra(CallNotifier.EXTRA_HUB_ID).orEmpty()
    val chamberId = intent.getStringExtra(CallNotifier.EXTRA_CHAMBER_ID).orEmpty()
    val requestId = intent.getStringExtra(CallNotifier.EXTRA_REQUEST_ID).orEmpty()

    if (requestId.isNotEmpty() && requestId != "test-ring") {
      CallNotifier.cancelIncomingCall(applicationContext, hubId, requestId)
      CallActionQueue.enqueue(applicationContext, action, hubId, chamberId, requestId)
      notifyPendingCallActions()
    } else if (requestId == "test-ring") {
      CallNotifier.cancelIncomingCall(applicationContext, "", requestId)
    }
  }

  companion object {
    private const val REQ_POST_NOTIFICATIONS = 1001
    private const val REQ_BLUETOOTH_CONNECT = 1002

    @Volatile
    var isForeground: Boolean = false
      private set

    @Volatile
    private var sharedWebView: WeakReference<WebView>? = null

    private fun dispatchWebViewEvent(eventName: String) {
      val wv = sharedWebView?.get() ?: return
      wv.post {
        wv.evaluateJavascript(
          "window.dispatchEvent(new CustomEvent('$eventName'));",
          null
        )
      }
    }

    /**
     * Wake a mounted WebView to pull queued actions via `drain_pending_call_actions`.
     * Safe if WebView is not yet ready: actions remain durably queued until React
     * drains and explicitly acknowledges them after authenticated boot.
     */
    fun notifyPendingCallActions() = dispatchWebViewEvent("cryo:call-action-pending")

    /** Wake a mounted WebView to inspect queued Android share-in batches. */
    fun notifyPendingSharedItems() = dispatchWebViewEvent("cryo:shared-items-pending")

    /**
     * Notify the mounted WebView that available Android audio output routes or
     * the active communication device changed.
     */
    fun notifyAudioOutputsChanged() = dispatchWebViewEvent("cryo:audio-outputs-changed")
  }
}
