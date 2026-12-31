package com.cryochamber.console

import android.content.Context
import android.content.Intent
import android.net.Uri
import android.provider.OpenableColumns
import android.system.Os
import android.util.Base64
import androidx.core.content.IntentCompat
import app.tauri.plugin.JSArray
import app.tauri.plugin.JSObject
import java.io.File
import java.io.FileOutputStream
import java.util.UUID
import java.util.concurrent.Executors

/**
 * Memory-bounded, security-hardened inbound share queue capturing Android
 * `ACTION_SEND`, `ACTION_SEND_MULTIPLE`, and `content://` `ACTION_VIEW` intents
 * into isolated temporary files under `cacheDir/inbound-shares/` off the UI
 * thread. React drains metadata first, lets the user pick a chamber, and pulls
 * one file at a time via `takeSharedFile`.
 */
object SharedInboundQueue {
    private const val MAX_BATCHES = 4
    private const val MAX_FILES_PER_BATCH = 10
    private const val MAX_SHARED_FILE_BYTES = 25 * 1024 * 1024
    private const val CACHE_TTL_MS = 60 * 60 * 1000L
    private const val CACHE_DIR_NAME = "inbound-shares"
    private const val COPY_BUF_BYTES = 16 * 1024
    private val SAFE_ID_REGEX = Regex("^[a-f0-9-]{8,64}$")

    private val lock = Any()
    private val ioExecutor = Executors.newSingleThreadExecutor()
    private val batches = ArrayDeque<SharedBatch>()

    data class SharedFileMeta(
        val fileId: String,
        val filename: String,
        val mime: String,
        val size: Long
    ) {
        fun toJs(): JSObject = JSObject().apply {
            put("fileId", fileId)
            put("filename", filename)
            put("mime", mime)
            put("size", size)
        }
    }

    data class SharedBatch(
        val batchId: String,
        val source: String,
        val text: String,
        val files: MutableList<SharedFileMeta>,
        val oversizedFiles: List<String>,
        val failedFiles: List<String>,
        val truncatedCount: Int
    ) {
        fun toJs(): JSObject = JSObject().apply {
            put("batchId", batchId)
            put("source", source)
            put("text", text)
            val fileArr = JSArray()
            for (f in files) fileArr.put(f.toJs())
            put("files", fileArr)
            val overArr = JSArray()
            for (name in oversizedFiles) overArr.put(name)
            put("oversizedFiles", overArr)
            val failArr = JSArray()
            for (name in failedFiles) failArr.put(name)
            put("failedFiles", failArr)
            put("truncatedCount", truncatedCount)
        }
    }

    private fun sanitizeName(raw: String, fallback: String): String {
        val base = raw.substringAfterLast('/').substringAfterLast('\\').trim().trim('.')
        return base.filter { !it.isISOControl() && it != '/' && it != '\\' }
            .take(180)
            .ifEmpty { fallback }
    }

    private fun collectStreamUris(intent: Intent): List<Uri> {
        val out = mutableListOf<Uri>()
        when (intent.action) {
            Intent.ACTION_SEND -> {
                IntentCompat.getParcelableExtra(intent, Intent.EXTRA_STREAM, Uri::class.java)
                    ?.let { out.add(it) }
                if (out.isEmpty()) {
                    val clip = intent.clipData
                    if (clip != null) {
                        for (i in 0 until clip.itemCount) {
                            clip.getItemAt(i).uri?.let { out.add(it) }
                        }
                    }
                }
            }
            Intent.ACTION_SEND_MULTIPLE -> {
                IntentCompat.getParcelableArrayListExtra(
                    intent,
                    Intent.EXTRA_STREAM,
                    Uri::class.java
                )?.let { out.addAll(it) }
                if (out.isEmpty()) {
                    val clip = intent.clipData
                    if (clip != null) {
                        for (i in 0 until clip.itemCount) {
                            clip.getItemAt(i).uri?.let { out.add(it) }
                        }
                    }
                }
            }
            Intent.ACTION_VIEW -> {
                val data = intent.data
                if (data != null && data.scheme?.lowercase() == "content") {
                    out.add(data)
                }
            }
        }
        return out
    }

    private fun extractSharedText(intent: Intent, hasStreamUris: Boolean): String {
        if (intent.action != Intent.ACTION_SEND && intent.action != Intent.ACTION_SEND_MULTIPLE) {
            return ""
        }
        val extraText = intent.getCharSequenceExtra(Intent.EXTRA_TEXT)?.toString()?.trim().orEmpty()
        if (extraText.isNotEmpty()) return extraText
        if (hasStreamUris) return ""
        val clip = intent.clipData ?: return ""
        for (i in 0 until clip.itemCount) {
            val txt = clip.getItemAt(i).text?.toString()?.trim().orEmpty()
            if (txt.isNotEmpty()) return txt
        }
        return ""
    }

    private fun isInviteShareText(text: String): Boolean {
        val lower = text.lowercase()
        return lower.contains("#invite=") || lower.contains("cryochamber://add")
    }

    /**
     * Inspect an incoming launcher/share intent. Leaves `#invite=` /
     * `cryochamber://add` text shares untouched for Tauri's existing invite
     * handler, consumes all other file/text shares once, and copies bounded
     * `content://` payloads off the UI thread.
     */
    fun maybeCaptureIntent(activity: MainActivity, intent: Intent?) {
        if (intent == null) return
        val action = intent.action ?: return
        val isSupported = action == Intent.ACTION_SEND ||
            action == Intent.ACTION_SEND_MULTIPLE ||
            (action == Intent.ACTION_VIEW && intent.data?.scheme?.lowercase() == "content")
        if (!isSupported) return

        val uris = collectStreamUris(intent)
        val sharedText = extractSharedText(intent, uris.isNotEmpty())
        val fallbackMime = intent.type?.takeIf { it.isNotBlank() && it != "*/*" }

        // Preserve Cryochamber invite link sharing via Tauri's RunEvent::Opened.
        if (uris.isEmpty() && (sharedText.isBlank() || isInviteShareText(sharedText))) {
            return
        }

        // Consume once so rotation/recreation never duplicates this batch.
        intent.action = Intent.ACTION_MAIN
        intent.data = null
        intent.clipData = null
        intent.removeExtra(Intent.EXTRA_STREAM)
        intent.removeExtra(Intent.EXTRA_TEXT)
        intent.removeExtra(Intent.EXTRA_SUBJECT)

        val source = if (action == Intent.ACTION_VIEW) "view" else "send"
        val appCtx = activity.applicationContext
        ioExecutor.execute {
            captureOffUiThread(appCtx, source, uris, sharedText, fallbackMime)
        }
    }

    private fun canonicalPrefix(dir: File): String? {
        return try {
            dir.canonicalFile.path.trimEnd(File.separatorChar) + File.separator
        } catch (_: Exception) {
            null
        }
    }

    private fun isInsidePrivateAppStorage(context: Context, fd: Int): Boolean {
        val fdPath = try {
            Os.readlink("/proc/self/fd/$fd")
        } catch (_: Exception) {
            return false
        }
        val normalized = try {
            if (fdPath.startsWith("/")) File(fdPath).canonicalFile.path else fdPath
        } catch (_: Exception) {
            fdPath
        }
        val blockedRoots = listOfNotNull(
            context.applicationInfo.dataDir?.let { File(it) },
            context.filesDir,
            context.cacheDir
        )
        for (root in blockedRoots) {
            val prefix = canonicalPrefix(root) ?: continue
            val bare = prefix.trimEnd(File.separatorChar)
            if (normalized == bare || normalized.startsWith(prefix)) {
                return true
            }
        }
        return false
    }

    private fun queryDisplayName(context: Context, uri: Uri, index: Int): String {
        try {
            context.contentResolver.query(
                uri,
                arrayOf(OpenableColumns.DISPLAY_NAME),
                null,
                null,
                null
            )?.use { cursor ->
                if (cursor.moveToFirst()) {
                    val col = cursor.getColumnIndex(OpenableColumns.DISPLAY_NAME)
                    if (col >= 0) {
                        val raw = cursor.getString(col)
                        if (!raw.isNullOrBlank()) {
                            return sanitizeName(raw, "shared-file-${index + 1}")
                        }
                    }
                }
            }
        } catch (_: Exception) {
            // Fall back to URI segment below.
        }
        val seg = uri.lastPathSegment.orEmpty()
        return sanitizeName(seg, "shared-file-${index + 1}")
    }

    private fun pruneStaleDirs(rootDir: File) {
        val cutoff = System.currentTimeMillis() - CACHE_TTL_MS
        rootDir.listFiles()?.forEach { entry ->
            if (entry.lastModified() < cutoff) {
                entry.deleteRecursively()
            }
        }
    }

    private fun captureOffUiThread(
        context: Context,
        source: String,
        uris: List<Uri>,
        sharedText: String,
        fallbackMime: String?
    ) {
        val rootDir = File(context.cacheDir, CACHE_DIR_NAME).apply { mkdirs() }
        pruneStaleDirs(rootDir)

        val batchId = UUID.randomUUID().toString()
        val batchDir = File(rootDir, batchId).apply { mkdirs() }
        val truncatedCount = (uris.size - MAX_FILES_PER_BATCH).coerceAtLeast(0)
        val boundedUris = uris.take(MAX_FILES_PER_BATCH)

        val copiedFiles = mutableListOf<SharedFileMeta>()
        val oversizedFiles = mutableListOf<String>()
        val failedFiles = mutableListOf<String>()
        val selfFileProvider = "${context.packageName.lowercase()}.fileprovider"
        val buf = ByteArray(COPY_BUF_BYTES)

        for ((index, uri) in boundedUris.withIndex()) {
            // Confetti / symlink / self-FileProvider defense: strictly allow
            // external `content://` URIs whose resolved FD lies outside our
            // own private app storage directories.
            val safeName = queryDisplayName(context, uri, index)
            if (uri.scheme?.lowercase() != "content" || uri.authority?.lowercase() == selfFileProvider) {
                failedFiles.add(safeName)
                continue
            }

            val mime = context.contentResolver.getType(uri)
                ?.takeIf { it.isNotBlank() && it != "*/*" }
                ?: fallbackMime
                ?: "application/octet-stream"
            val fileId = UUID.randomUUID().toString()
            val outFile = File(batchDir, fileId)

            try {
                val afd = context.contentResolver.openAssetFileDescriptor(uri, "r")
                if (afd == null) {
                    failedFiles.add(safeName)
                    continue
                }
                afd.use { descriptor ->
                    if (isInsidePrivateAppStorage(context, descriptor.parcelFileDescriptor.fd)) {
                        failedFiles.add(safeName)
                        return@use
                    }
                    val declaredLen = descriptor.length
                    if (declaredLen > MAX_SHARED_FILE_BYTES.toLong()) {
                        oversizedFiles.add(safeName)
                        return@use
                    }
                    var total = 0L
                    var exceeded = false
                    descriptor.createInputStream().use { input ->
                        FileOutputStream(outFile).use { output ->
                            while (true) {
                                val read = input.read(buf)
                                if (read <= 0) break
                                total += read.toLong()
                                if (total > MAX_SHARED_FILE_BYTES.toLong()) {
                                    exceeded = true
                                    break
                                }
                                output.write(buf, 0, read)
                            }
                        }
                    }
                    if (exceeded) {
                        outFile.delete()
                        oversizedFiles.add(safeName)
                    } else {
                        copiedFiles.add(SharedFileMeta(fileId, safeName, mime, total))
                    }
                }
            } catch (_: Exception) {
                outFile.delete()
                failedFiles.add(safeName)
            }
        }

        if (copiedFiles.isEmpty() && oversizedFiles.isEmpty() && failedFiles.isEmpty() && sharedText.isBlank()) {
            batchDir.deleteRecursively()
            return
        }

        synchronized(lock) {
            while (batches.size >= MAX_BATCHES) {
                val evicted = batches.removeFirst()
                File(rootDir, evicted.batchId).deleteRecursively()
            }
            batches.addLast(
                SharedBatch(
                    batchId = batchId,
                    source = source,
                    text = sharedText,
                    files = copiedFiles,
                    oversizedFiles = oversizedFiles,
                    failedFiles = failedFiles,
                    truncatedCount = truncatedCount
                )
            )
        }
        MainActivity.notifyPendingSharedItems()
    }

    fun peekAll(): JSArray {
        synchronized(lock) {
            val arr = JSArray()
            for (batch in batches) {
                arr.put(batch.toJs())
            }
            return arr
        }
    }

    fun takeFile(context: Context, batchId: String, fileId: String): JSObject {
        if (!SAFE_ID_REGEX.matches(batchId) || !SAFE_ID_REGEX.matches(fileId)) {
            throw IllegalArgumentException("Invalid shared file identifier.")
        }
        val meta = synchronized(lock) {
            val batch = batches.find { it.batchId == batchId }
                ?: throw IllegalArgumentException("Shared batch not found.")
            val idx = batch.files.indexOfFirst { it.fileId == fileId }
            if (idx < 0) throw IllegalArgumentException("Shared file not found.")
            batch.files.removeAt(idx)
        }

        val rootDir = File(context.cacheDir, CACHE_DIR_NAME)
        val rootCanonical = rootDir.canonicalFile.path + File.separator
        val target = File(File(rootDir, batchId), fileId)
        if (!target.canonicalFile.path.startsWith(rootCanonical) || !target.isFile) {
            throw IllegalStateException("Shared file is no longer available.")
        }
        if (target.length() > MAX_SHARED_FILE_BYTES.toLong()) {
            target.delete()
            throw IllegalStateException("Shared file exceeds the 25 MiB upload limit.")
        }
        val bytes = try {
            target.readBytes()
        } finally {
            target.delete()
        }
        return JSObject().apply {
            put("filename", meta.filename)
            put("mime", meta.mime)
            put("data_b64", Base64.encodeToString(bytes, Base64.NO_WRAP))
        }
    }

    fun discardBatch(context: Context, batchId: String) {
        if (!SAFE_ID_REGEX.matches(batchId)) return
        synchronized(lock) {
            batches.removeAll { it.batchId == batchId }
        }
        val rootDir = File(context.cacheDir, CACHE_DIR_NAME)
        val rootCanonical = rootDir.canonicalFile.path + File.separator
        val batchDir = File(rootDir, batchId)
        if (batchDir.canonicalFile.path.startsWith(rootCanonical)) {
            batchDir.deleteRecursively()
        }
    }
}
