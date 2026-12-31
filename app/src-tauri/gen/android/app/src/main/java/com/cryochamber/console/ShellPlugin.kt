package com.cryochamber.console

import android.app.Activity
import android.content.ActivityNotFoundException
import android.content.ClipData
import android.content.ComponentName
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
class OpenPdfArgs {
    lateinit var transfer_id: String
    lateinit var filename: String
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

@InvokeArg
class ListAudioOutputsArgs {
    var request_bluetooth_permission: Boolean = false
}

@InvokeArg
class SetAudioOutputArgs {
    var device_id: String = ""
}

@InvokeArg
class TakeSharedFileArgs {
    var batch_id: String = ""
    var file_id: String = ""
}

@InvokeArg
class DiscardSharedBatchArgs {
    var batch_id: String = ""
}

/** Native Android bridge for external browser links, FileProvider downloads,
 *  root-screen minimize on hardware/gesture Back, and incoming-call ringing. */
@TauriPlugin
class ShellPlugin(private val activity: Activity) : Plugin(activity) {
    companion object {
        private const val MAX_DOWNLOAD_BYTES = 50 * 1024 * 1024
        private const val MAX_DOWNLOAD_B64_LEN = ((MAX_DOWNLOAD_BYTES.toLong() + 2L) / 3L) * 4L + 4L
        private val PDF_MAGIC = byteArrayOf(0x25, 0x50, 0x44, 0x46, 0x2D)
        private val TRANSFER_ID_REGEX = Regex("^[0-9-]+$")
    }

    private fun writeCachedDownload(safeName: String, bytes: ByteArray): Uri {
        val rootDir = File(activity.cacheDir, "downloads").apply { mkdirs() }
        // Prune transfer subdirectories older than 24h so active FileProvider
        // URI grants for recent shares/previews can never be overwritten or deleted.
        val cutoff = System.currentTimeMillis() - 24L * 60L * 60L * 1000L
        rootDir.listFiles()?.forEach { entry ->
            if (entry.lastModified() < cutoff) {
                entry.deleteRecursively()
            }
        }
        // Isolate every transfer into its own unique directory while keeping the
        // user-visible filename intact.
        val transferDir = File(rootDir, UUID.randomUUID().toString()).apply { mkdirs() }
        val outFile = File(transferDir, safeName)
        outFile.writeBytes(bytes)
        return FileProvider.getUriForFile(
            activity,
            "${activity.packageName}.fileprovider",
            outFile
        )
    }

    private fun sanitizeName(raw: String, fallback: String): String {
        val base = raw.substringAfterLast('/').substringAfterLast('\\').trim().trim('.')
        return base.filter { !it.isISOControl() && it != '/' && it != '\\' }
            .take(180)
            .ifEmpty { fallback }
    }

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
            if (args.data_b64.length.toLong() > MAX_DOWNLOAD_B64_LEN) {
                invoke.reject("File exceeds the 50 MiB download limit.")
                return
            }
            val bytes = Base64.decode(args.data_b64, Base64.DEFAULT)
            if (bytes.size > MAX_DOWNLOAD_BYTES) {
                invoke.reject("File exceeds the 50 MiB download limit.")
                return
            }
            val safeName = sanitizeName(args.filename, "download")
            val uri = writeCachedDownload(safeName, bytes)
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
    fun openPdfFile(invoke: Invoke) {
        try {
            val args = invoke.parseArgs(OpenPdfArgs::class.java)
            if (!TRANSFER_ID_REGEX.matches(args.transfer_id)) {
                invoke.reject("Invalid PDF transfer identifier.")
                return
            }
            val baseName = sanitizeName(args.filename, "document")
            val safeName = if (baseName.length > 4 && baseName.lowercase().endsWith(".pdf")) {
                baseName
            } else {
                "${baseName.take(176).trimEnd('.').ifEmpty { "document" }}.pdf"
            }
            val rootDir = File(activity.cacheDir, "pdf-previews")
            val rootCanonical = rootDir.canonicalFile.path + File.separator
            val pdfFile = File(File(rootDir, args.transfer_id), safeName)
            if (!pdfFile.canonicalFile.path.startsWith(rootCanonical) || !pdfFile.isFile) {
                invoke.reject("PDF preview file not found.")
                return
            }
            val size = pdfFile.length()
            if (size < PDF_MAGIC.size.toLong() || size > MAX_DOWNLOAD_BYTES.toLong()) {
                invoke.reject("File is not a valid PDF document.")
                return
            }
            val header = ByteArray(PDF_MAGIC.size)
            val read = pdfFile.inputStream().use { it.read(header) }
            if (read != PDF_MAGIC.size || !PDF_MAGIC.indices.all { i -> header[i] == PDF_MAGIC[i] }) {
                invoke.reject("File is not a valid PDF document.")
                return
            }
            val uri = FileProvider.getUriForFile(
                activity,
                "${activity.packageName}.fileprovider",
                pdfFile
            )
            val viewIntent = Intent(Intent.ACTION_VIEW).apply {
                setDataAndType(uri, "application/pdf")
                clipData = ClipData.newRawUri(safeName, uri)
                addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
            }
            val shareIntent = Intent(Intent.ACTION_SEND).apply {
                type = "application/pdf"
                putExtra(Intent.EXTRA_STREAM, uri)
                putExtra(Intent.EXTRA_TITLE, safeName)
                clipData = ClipData.newRawUri(safeName, uri)
                addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
            }
            val selfComponent = ComponentName(activity, MainActivity::class.java)
            val fallbackChooser = Intent.createChooser(shareIntent, safeName).apply {
                putExtra(Intent.EXTRA_EXCLUDE_COMPONENTS, arrayOf(selfComponent))
                addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
            }
            // Exclude our own package (which declares a wildcard content:// VIEW
            // filter for Share-in) so PDF preview never loops back into MainActivity.
            val externalViewers = activity.packageManager
                .queryIntentActivities(viewIntent, 0)
                .filter { it.activityInfo.packageName != activity.packageName }
            val dispatchIntent = when (externalViewers.size) {
                0 -> fallbackChooser
                1 -> viewIntent.apply {
                    component = ComponentName(
                        externalViewers[0].activityInfo.packageName,
                        externalViewers[0].activityInfo.name
                    )
                }
                else -> Intent.createChooser(viewIntent, safeName).apply {
                    putExtra(Intent.EXTRA_EXCLUDE_COMPONENTS, arrayOf(selfComponent))
                    addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
                }
            }
            activity.runOnUiThread {
                try {
                    activity.startActivity(dispatchIntent)
                    invoke.resolve()
                } catch (_: ActivityNotFoundException) {
                    try {
                        activity.startActivity(fallbackChooser)
                        invoke.resolve()
                    } catch (err: Exception) {
                        invoke.reject(err.message ?: "Could not open PDF file.")
                    }
                } catch (err: Exception) {
                    invoke.reject(err.message ?: "Could not open PDF file.")
                }
            }
        } catch (err: Exception) {
            invoke.reject(err.message ?: "Could not open PDF file.")
        }
    }

    @Command
    fun minimizeApp(invoke: Invoke) {
        activity.runOnUiThread {
            activity.moveTaskToBack(true)
            invoke.resolve()
        }
    }

    private fun buildMonitorStatus(fgsStartedOrArmed: Boolean): JSObject {
        val notificationsEnabled = NotificationManagerCompat.from(activity).areNotificationsEnabled()
        val callChannelEnabled = CallNotifier.isCallChannelEnabled(activity)
        val fullScreenAllowed = CallNotifier.canUseFullScreenIntent(activity)
        val armedInForeground = CallMonitorService.isWanted &&
            MainActivity.isForeground &&
            notificationsEnabled &&
            callChannelEnabled
        return JSObject().apply {
            put(
                "fgs_running",
                fgsStartedOrArmed || CallMonitorService.isRunning || armedInForeground
            )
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
                    CallMonitorService.setWanted(activity.applicationContext, false)
                    invoke.resolve(buildMonitorStatus(false))
                    return@runOnUiThread
                }

                val finishStart = {
                    val armed = CallMonitorService.setWanted(activity.applicationContext, true)
                    invoke.resolve(buildMonitorStatus(armed))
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

    @Command
    fun prepareCallAudio(invoke: Invoke) {
        try {
            val snapshot = CallAudioRouter.prepare(activity.applicationContext)
            invoke.resolve(snapshot)
        } catch (err: Exception) {
            invoke.reject(err.message ?: "Could not prepare call audio routing.")
        }
    }

    @Command
    fun listAudioOutputs(invoke: Invoke) {
        try {
            val args = invoke.parseArgs(ListAudioOutputsArgs::class.java)
            if (args.request_bluetooth_permission) {
                activity.runOnUiThread {
                    val mainAct = activity as? MainActivity
                    if (mainAct != null) {
                        mainAct.requestBluetoothConnectPermission { _ ->
                            try {
                                invoke.resolve(CallAudioRouter.list(activity.applicationContext))
                            } catch (err: Exception) {
                                invoke.reject(err.message ?: "Could not list audio outputs.")
                            }
                        }
                    } else {
                        try {
                            invoke.resolve(CallAudioRouter.list(activity.applicationContext))
                        } catch (err: Exception) {
                            invoke.reject(err.message ?: "Could not list audio outputs.")
                        }
                    }
                }
            } else {
                invoke.resolve(CallAudioRouter.list(activity.applicationContext))
            }
        } catch (err: Exception) {
            invoke.reject(err.message ?: "Could not list audio outputs.")
        }
    }

    @Command
    fun setAudioOutput(invoke: Invoke) {
        try {
            val args = invoke.parseArgs(SetAudioOutputArgs::class.java)
            if (args.device_id.isBlank()) {
                invoke.reject("Audio device id cannot be empty.")
                return
            }
            val snapshot = CallAudioRouter.setOutput(activity.applicationContext, args.device_id)
            invoke.resolve(snapshot)
        } catch (err: Exception) {
            invoke.reject(err.message ?: "Could not switch audio output.")
        }
    }

    @Command
    fun resetAudioOutput(invoke: Invoke) {
        try {
            CallAudioRouter.reset(activity.applicationContext)
            invoke.resolve()
        } catch (err: Exception) {
            invoke.reject(err.message ?: "Could not reset audio output routing.")
        }
    }

    @Command
    fun drainPendingSharedItems(invoke: Invoke) {
        try {
            val res = JSObject().apply {
                put("batches", SharedInboundQueue.peekAll())
            }
            invoke.resolve(res)
        } catch (err: Exception) {
            invoke.reject(err.message ?: "Could not read pending shared items.")
        }
    }

    @Command
    fun takeSharedFile(invoke: Invoke) {
        try {
            val args = invoke.parseArgs(TakeSharedFileArgs::class.java)
            val payload = SharedInboundQueue.takeFile(
                activity.applicationContext,
                args.batch_id,
                args.file_id
            )
            invoke.resolve(payload)
        } catch (err: Exception) {
            invoke.reject(err.message ?: "Could not read shared file.")
        }
    }

    @Command
    fun discardSharedBatch(invoke: Invoke) {
        try {
            val args = invoke.parseArgs(DiscardSharedBatchArgs::class.java)
            SharedInboundQueue.discardBatch(activity.applicationContext, args.batch_id)
            invoke.resolve()
        } catch (err: Exception) {
            invoke.reject(err.message ?: "Could not discard shared batch.")
        }
    }
}
