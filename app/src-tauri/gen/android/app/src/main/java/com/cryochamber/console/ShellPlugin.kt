package com.cryochamber.console

import android.Manifest
import android.app.Activity
import android.content.ActivityNotFoundException
import android.content.ClipData
import android.content.Intent
import android.content.pm.PackageManager
import android.net.Uri
import android.os.Build
import android.util.Base64
import androidx.core.app.ActivityCompat
import androidx.core.content.ContextCompat
import androidx.core.content.FileProvider
import app.tauri.annotation.Command
import app.tauri.annotation.InvokeArg
import app.tauri.annotation.TauriPlugin
import app.tauri.plugin.Invoke
import app.tauri.plugin.Plugin
import java.io.File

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
}

@InvokeArg
class CancelCallNotifArgs {
    var request_id: String = ""
}

/** Native Android bridge for external browser links, FileProvider downloads,
 *  and root-screen minimize on hardware/gesture Back. */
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
            val dir = File(activity.cacheDir, "downloads").apply { mkdirs() }
            // Keep cache tidy: prune older temporary downloads beyond a handful.
            dir.listFiles()?.sortedByDescending { it.lastModified() }?.drop(20)?.forEach { it.delete() }
            val outFile = File(dir, safeName)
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

    @Command
    fun setBackgroundMonitor(invoke: Invoke) {
        try {
            val enabled = invoke.parseArgs(BgMonitorArgs::class.java).enabled
            activity.runOnUiThread {
                try {
                    if (enabled) {
                        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
                            val granted = ContextCompat.checkSelfPermission(
                                activity,
                                Manifest.permission.POST_NOTIFICATIONS
                            ) == PackageManager.PERMISSION_GRANTED
                            if (!granted) {
                                ActivityCompat.requestPermissions(
                                    activity,
                                    arrayOf(Manifest.permission.POST_NOTIFICATIONS),
                                    1001
                                )
                            }
                        }
                        CallMonitorService.start(activity)
                    } else {
                        CallMonitorService.stop(activity)
                    }
                    invoke.resolve()
                } catch (err: Exception) {
                    invoke.reject(err.message ?: "Could not update background monitor.")
                }
            }
        } catch (err: Exception) {
            invoke.reject(err.message ?: "Invalid background monitor arguments.")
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
                urgency = args.urgency
            )
            invoke.resolve()
        } catch (err: Exception) {
            invoke.reject(err.message ?: "Could not show call notification.")
        }
    }

    @Command
    fun cancelCallNotification(invoke: Invoke) {
        try {
            val reqId = invoke.parseArgs(CancelCallNotifArgs::class.java).request_id
            CallNotifier.cancelIncomingCall(activity.applicationContext, reqId)
            invoke.resolve()
        } catch (err: Exception) {
            invoke.reject(err.message ?: "Could not cancel call notification.")
        }
    }
}
