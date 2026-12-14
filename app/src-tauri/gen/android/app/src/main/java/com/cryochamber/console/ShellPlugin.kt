package com.cryochamber.console

import android.app.Activity
import android.content.ActivityNotFoundException
import android.content.ClipData
import android.content.Intent
import android.net.Uri
import android.os.Build
import android.provider.Settings
import android.util.Base64
import androidx.core.app.NotificationManagerCompat
import androidx.core.content.FileProvider
import app.tauri.annotation.Command
import app.tauri.annotation.InvokeArg
import app.tauri.annotation.TauriPlugin
import app.tauri.plugin.Invoke
import app.tauri.plugin.JSArray
import app.tauri.plugin.JSObject
import app.tauri.plugin.Plugin
import java.io.File
import java.util.UUID

@InvokeArg
class OpenUrlArgs {
    lateinit var url: String
}

@InvokeArg
class ShareFileArgs {
    lateinit var filename: String
    var mime: String? = null
    lateinit var data_b64: String
}

@InvokeArg
class BgMonitorArgs {
    var enabled: Boolean = false
    var request_permission: Boolean = false
}

@InvokeArg
class ShowCallNotifArgs {
    var hub_id: String = ""
    var chamber_id: String = ""
    var chamber_name: String = ""
    var request_id: String = ""
    var subject: String = ""
    var brief: String = ""
    var urgency: String = "normal"
    var timeout_ms: Long = 90_000L
}

@InvokeArg
class CancelCallNotifArgs {
    var hub_id: String = ""
    var request_id: String = ""
}

@InvokeArg
class AckCallActionArgs {
    var id: String = ""
    var hub_id: String = ""
    var request_id: String = ""
    var action: String = ""
}

/** Native Android bridge for external browser links, FileProvider downloads,
 *  root-screen minimize on hardware/gesture Back, and incoming-call ringing. */
@TauriPlugin
class ShellPlugin(private val activity: Activity) : Plugin(activity) {
    @Command
    fun openExternalUrl(invoke: Invoke) {
        try {
            val raw = invoke.parseArgs(OpenUrlArgs::class.java).url
            val uri = Uri.parse(raw)
            val scheme = uri.scheme?.lowercase()
            if (scheme != "http" && scheme != "https") {
                invoke.reject("Only http and https links can be opened externally.")
                return
            }
            val intent = Intent(Intent.ACTION_VIEW, uri).apply {
                addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
            }
            activity.runOnUiThread {
                try {
                    activity.startActivity(intent)
                    invoke.resolve()
                } catch (_: ActivityNotFoundException) {
                    invoke.reject("No browser app found to open this link.")
                } catch (err: Exception) {
                    invoke.reject(err.message ?: "Could not open link.")
                }
            }
        } catch (err: Exception) {
            invoke.reject(err.message ?: "Could not open external link.")
        }
    }

    @Command
    fun saveOrShareFile(invoke: Invoke) {
        try {
            val args = invoke.parseArgs(ShareFileArgs::class.java)
            val bytes = Base64.decode(args.data_b64, Base64.DEFAULT)
            val rawName = args.filename.substringAfterLast('/').substringAfterLast('\\').trim().trim('.')
            val safeName = rawName.filter { !it.isISOControl() && it != '/' && it != '\\' }
                .take(180)
                .ifEmpty { "download" }
            val rootDir = File(activity.cacheDir, "downloads").apply { mkdirs() }
            // Prune transfer subdirectories older than 24h so active FileProvider
            // URI grants for recent shares can never be overwritten or deleted.
            val cutoff = System.currentTimeMillis() - 24L * 60L * 60L * 1000L
            rootDir.listFiles()?.forEach { entry ->
                if (entry.lastModified() < cutoff) {
                    entry.deleteRecursively()
                }
            }
            // Isolate every share into its own unique directory while keeping the
            // user-visible filename intact.
            val transferDir = File(rootDir, UUID.randomUUID().toString()).apply { mkdirs() }
            val outFile = File(transferDir, safeName)
            outFile.writeBytes(bytes)

            val uri = FileProvider.getUriForFile(
                activity,
                "${activity.packageName}.fileprovider",
                outFile
            )
            val mimeType = args.mime?.takeIf { it.isNotBlank() } ?: "application/octet-stream"
            val shareIntent = Intent(Intent.ACTION_SEND).apply {
                type = mimeType
                putExtra(Intent.EXTRA_STREAM, uri)
                putExtra(Intent.EXTRA_TITLE, safeName)
                clipData = ClipData.newRawUri(safeName, uri)
                addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
            }
            val chooser = Intent.createChooser(shareIntent, safeName).apply {
                addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
            }
            activity.runOnUiThread {
                try {
                    activity.startActivity(chooser)
                    invoke.resolve()
                } catch (err: Exception) {
                    invoke.reject(err.message ?: "Could not share file.")
                }
            }
        } catch (err: Exception) {
            invoke.reject(err.message ?: "Could not save file.")
        }
    }

    @Command
    fun minimizeApp(invoke: Invoke) {
        activity.runOnUiThread {
            activity.moveTaskToBack(true)
            invoke.resolve()
        }
    }

    private fun buildMonitorStatus(fgsStarted: Boolean): JSObject {
        val notificationsEnabled = NotificationManagerCompat.from(activity).areNotificationsEnabled()
        val callChannelEnabled = CallNotifier.isCallChannelEnabled(activity)
        val fullScreenAllowed = CallNotifier.canUseFullScreenIntent(activity)
        return JSObject().apply {
            put("fgs_running", fgsStarted || CallMonitorService.isRunning)
            put("notifications_enabled", notificationsEnabled)
            put("call_channel_enabled", callChannelEnabled)
            put("full_screen_allowed", fullScreenAllowed)
        }
    }

    @Command
    fun getBackgroundMonitorStatus(invoke: Invoke) {
        activity.runOnUiThread {
            invoke.resolve(buildMonitorStatus(CallMonitorService.isRunning))
        }
    }

    @Command
    fun setBackgroundMonitor(invoke: Invoke) {
        try {
            val args = invoke.parseArgs(BgMonitorArgs::class.java)
            activity.runOnUiThread {
                if (!args.enabled) {
                    CallMonitorService.stop(activity)
                    invoke.resolve(buildMonitorStatus(false))
                    return@runOnUiThread
                }

                val finishStart = {
                    val notificationsEnabled =
                        NotificationManagerCompat.from(activity).areNotificationsEnabled()
                    val callChannelEnabled = CallNotifier.isCallChannelEnabled(activity)
                    val fgsStarted = if (notificationsEnabled && callChannelEnabled) {
                        CallMonitorService.start(activity)
                    } else {
                        CallMonitorService.stop(activity)
                        false
                    }
                    invoke.resolve(buildMonitorStatus(fgsStarted))
                }

                val mainAct = activity as? MainActivity
                if (args.request_permission && mainAct != null) {
                    mainAct.requestNotificationPermission { _ ->
                        finishStart()
                    }
                } else {
                    finishStart()
                }
            }
        } catch (err: Exception) {
            invoke.reject(err.message ?: "Invalid background monitor arguments.")
        }
    }

    @Command
    fun openNotificationSettings(invoke: Invoke) {
        activity.runOnUiThread {
            val appNotifIntent = Intent(Settings.ACTION_APP_NOTIFICATION_SETTINGS).apply {
                putExtra(Settings.EXTRA_APP_PACKAGE, activity.packageName)
                addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
            }
            val notificationsEnabled =
                NotificationManagerCompat.from(activity).areNotificationsEnabled()
            val callChannelEnabled = CallNotifier.isCallChannelEnabled(activity)
            val needsFullScreenOnly = notificationsEnabled &&
                callChannelEnabled &&
                Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE &&
                !CallNotifier.canUseFullScreenIntent(activity)
            try {
                if (needsFullScreenOnly) {
                    val fsiIntent = Intent(Settings.ACTION_MANAGE_APP_USE_FULL_SCREEN_INTENT).apply {
                        data = Uri.parse("package:${activity.packageName}")
                        addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
                    }
                    try {
                        activity.startActivity(fsiIntent)
                    } catch (_: ActivityNotFoundException) {
                        activity.startActivity(appNotifIntent)
                    }
                } else {
                    activity.startActivity(appNotifIntent)
                }
                invoke.resolve()
            } catch (err: Exception) {
                invoke.reject(err.message ?: "Could not open notification settings.")
            }
        }
    }

    @Command
    fun showCallNotification(invoke: Invoke) {
        try {
            val args = invoke.parseArgs(ShowCallNotifArgs::class.java)
            CallNotifier.showIncomingCall(
                context = activity.applicationContext,
                hubId = args.hub_id,
                chamberId = args.chamber_id,
                chamberName = args.chamber_name.ifBlank { "Cryochamber" },
                requestId = args.request_id,
                subject = args.subject.ifBlank { "Incoming agent call" },
                brief = args.brief,
                urgency = args.urgency,
                timeoutMs = args.timeout_ms
            )
            invoke.resolve()
        } catch (err: Exception) {
            invoke.reject(err.message ?: "Could not show call notification.")
        }
    }

    @Command
    fun cancelCallNotification(invoke: Invoke) {
        try {
            val args = invoke.parseArgs(CancelCallNotifArgs::class.java)
            CallNotifier.cancelIncomingCall(activity.applicationContext, args.hub_id, args.request_id)
            invoke.resolve()
        } catch (err: Exception) {
            invoke.reject(err.message ?: "Could not cancel call notification.")
        }
    }

    @Command
    fun drainPendingCallActions(invoke: Invoke) {
        try {
            val items = CallActionQueue.peekAll(activity.applicationContext)
            val arr = JSArray()
            for (item in items) {
                arr.put(item.toJson())
            }
            val res = JSObject().apply {
                put("actions", arr)
            }
            invoke.resolve(res)
        } catch (err: Exception) {
            invoke.reject(err.message ?: "Could not read pending call actions.")
        }
    }

    @Command
    fun ackCallAction(invoke: Invoke) {
        try {
            val args = invoke.parseArgs(AckCallActionArgs::class.java)
            if (args.id.isNotBlank()) {
                CallActionQueue.ack(activity.applicationContext, args.id)
            } else if (args.request_id.isNotBlank() && args.action.isNotBlank()) {
                CallActionQueue.ackByRequest(
                    activity.applicationContext,
                    args.hub_id,
                    args.request_id,
                    args.action
                )
            }
            invoke.resolve()
        } catch (err: Exception) {
            invoke.reject(err.message ?: "Could not acknowledge call action.")
        }
    }

    @Command
    fun takePendingNativeDeclines(invoke: Invoke) {
        try {
            val items = CallNotifier.takePendingNativeDeclines()
            val arr = JSArray()
            for (item in items) {
                arr.put(item.toJson())
            }
            val res = JSObject().apply {
                put("declines", arr)
            }
            invoke.resolve(res)
        } catch (err: Exception) {
            invoke.reject(err.message ?: "Could not read pending native declines.")
        }
    }
}
