package com.cryochamber.console

import android.Manifest
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.content.pm.PackageManager
import android.media.AudioDeviceCallback
import android.media.AudioDeviceInfo
import android.media.AudioManager
import android.os.Build
import android.os.Handler
import android.os.Looper
import androidx.annotation.RequiresApi
import androidx.core.content.ContextCompat
import app.tauri.plugin.JSArray
import app.tauri.plugin.JSObject

/**
 * Process-scoped Android audio output route controller for live WebView voice calls.
 *
 * Uses `AudioManager.getAvailableCommunicationDevices()` / `setCommunicationDevice()`
 * on Android 12+ (API 31+) and falls back to `MODE_IN_COMMUNICATION` +
 * `isSpeakerphoneOn` / Bluetooth SCO on Android 7–11 (API 24–30).
 *
 * Never holds an Activity reference — always operates on `applicationContext`.
 */
object CallAudioRouter {
    private const val ANDROID_ID_PREFIX = "android:"
    private const val ROUTE_RECHECK_MS = 1_500L
    private const val LEGACY_EARPIECE_ID = "earpiece"
    private const val LEGACY_SPEAKER_ID = "speaker"
    private const val LEGACY_WIRED_ID = "wired"
    private const val LEGACY_BLUETOOTH_ID = "bluetooth"

    private data class DeviceEntry(
        val id: String,
        val label: String,
        val kind: String,
        val rawId: Int? = null,
        val isBleHeadset: Boolean = false,
        val address: String = ""
    )

    private val lock = Any()
    private val mainHandler = Handler(Looper.getMainLooper())

    private var activeCallRouting: Boolean = false
    private var savedAudioMode: Int? = null
    private var savedSpeakerphone: Boolean? = null
    private var scoConnected = false
    private val recheckRoute = Runnable { MainActivity.notifyAudioOutputsChanged() }
    private var scoRequested: Boolean = false

    private var deviceCallback: AudioDeviceCallback? = null
    private var commDeviceListener: Any? = null
    private var scoReceiver: BroadcastReceiver? = null
    private var registeredAppContext: Context? = null

    @Suppress("DEPRECATION")
    fun prepare(context: Context): JSObject {
        val appCtx = context.applicationContext
        val am = appCtx.getSystemService(Context.AUDIO_SERVICE) as AudioManager
        synchronized(lock) {
            if (!activeCallRouting && Build.VERSION.SDK_INT < Build.VERSION_CODES.S) {
                savedSpeakerphone = am.isSpeakerphoneOn
                scoConnected = am.isBluetoothScoOn
            }
            activeCallRouting = true
            if (savedAudioMode == null && am.mode != AudioManager.MODE_IN_COMMUNICATION) {
                savedAudioMode = am.mode
            }
            try {
                am.mode = AudioManager.MODE_IN_COMMUNICATION
            } catch (_: Exception) {
                // Best-effort: some restricted audio configs reject mode transitions.
            }
            registerListenersLocked(appCtx, am)
        }
        return list(appCtx)
    }

    fun list(context: Context): JSObject {
        val appCtx = context.applicationContext
        val am = appCtx.getSystemService(Context.AUDIO_SERVICE) as AudioManager
        return if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
            listApi31(appCtx, am)
        } else {
            listLegacy(am)
        }
    }

    fun setOutput(context: Context, deviceId: String): JSObject {
        val appCtx = context.applicationContext
        val am = appCtx.getSystemService(Context.AUDIO_SERVICE) as AudioManager
        val trimmed = deviceId.trim()
        if (trimmed.isEmpty()) {
            throw IllegalArgumentException("Audio device id cannot be empty.")
        }
        return synchronized(lock) {
            check(activeCallRouting) { "Call has ended." }
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
                setOutputApi31(appCtx, am, trimmed)
            } else {
                setOutputLegacy(am, trimmed)
            }
        }
    }

    fun reset(context: Context) {
        val appCtx = context.applicationContext
        val am = appCtx.getSystemService(Context.AUDIO_SERVICE) as AudioManager
        synchronized(lock) {
            if (!activeCallRouting) return
            mainHandler.removeCallbacks(recheckRoute)
            unregisterListenersLocked(am)
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
                resetApi31(am)
            } else {
                resetLegacy(am)
            }
            savedAudioMode?.let { prevMode ->
                try {
                    am.mode = prevMode
                } catch (_: Exception) {
                    /* ignore */
                }
            }
            savedAudioMode = null
            activeCallRouting = false
            scoRequested = false
            savedSpeakerphone = null
            scoConnected = false
        }
    }

    private fun registerListenersLocked(appCtx: Context, am: AudioManager) {
        registeredAppContext = appCtx
        if (deviceCallback == null) {
            val cb = object : AudioDeviceCallback() {
                override fun onAudioDevicesAdded(addedDevices: Array<out AudioDeviceInfo>) {
                    MainActivity.notifyAudioOutputsChanged()
                }

                override fun onAudioDevicesRemoved(removedDevices: Array<out AudioDeviceInfo>) {
                    MainActivity.notifyAudioOutputsChanged()
                }
            }
            try {
                am.registerAudioDeviceCallback(cb, mainHandler)
                deviceCallback = cb
            } catch (_: Exception) {
                deviceCallback = null
            }
        }
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
            registerCommDeviceListenerApi31Locked(appCtx, am)
        } else {
            registerScoReceiverLegacyLocked(appCtx)
        }
    }

    private fun unregisterListenersLocked(am: AudioManager) {
        deviceCallback?.let { cb ->
            try {
                am.unregisterAudioDeviceCallback(cb)
            } catch (_: Exception) {
                /* ignore */
            }
            deviceCallback = null
        }
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
            unregisterCommDeviceListenerApi31Locked(am)
        } else {
            unregisterScoReceiverLegacyLocked()
        }
        registeredAppContext = null
    }

    @RequiresApi(Build.VERSION_CODES.S)
    private fun registerCommDeviceListenerApi31Locked(appCtx: Context, am: AudioManager) {
        if (commDeviceListener != null) return
        val listener = AudioManager.OnCommunicationDeviceChangedListener {
            MainActivity.notifyAudioOutputsChanged()
        }
        try {
            am.addOnCommunicationDeviceChangedListener(
                ContextCompat.getMainExecutor(appCtx),
                listener
            )
            commDeviceListener = listener
        } catch (_: Exception) {
            commDeviceListener = null
        }
    }

    @RequiresApi(Build.VERSION_CODES.S)
    private fun unregisterCommDeviceListenerApi31Locked(am: AudioManager) {
        val listener = commDeviceListener as? AudioManager.OnCommunicationDeviceChangedListener
        if (listener != null) {
            try {
                am.removeOnCommunicationDeviceChangedListener(listener)
            } catch (_: Exception) {
                /* ignore */
            }
        }
        commDeviceListener = null
    }

    @Suppress("DEPRECATION")
    private fun registerScoReceiverLegacyLocked(appCtx: Context) {
        if (scoReceiver != null) return
        val receiver = object : BroadcastReceiver() {
            override fun onReceive(context: Context?, intent: Intent?) {
                if (intent?.action != AudioManager.ACTION_SCO_AUDIO_STATE_UPDATED) return
                val state = intent.getIntExtra(
                    AudioManager.EXTRA_SCO_AUDIO_STATE,
                    AudioManager.SCO_AUDIO_STATE_DISCONNECTED
                )
                synchronized(lock) {
                    if (this !== scoReceiver || !activeCallRouting) return
                    scoConnected = state == AudioManager.SCO_AUDIO_STATE_CONNECTED
                    if (scoRequested && !isInitialStickyBroadcast) {
                        val am = appCtx.getSystemService(Context.AUDIO_SERVICE) as AudioManager
                        when (state) {
                            AudioManager.SCO_AUDIO_STATE_CONNECTED -> am.isBluetoothScoOn = true
                            AudioManager.SCO_AUDIO_STATE_DISCONNECTED,
                            AudioManager.SCO_AUDIO_STATE_ERROR -> stopScoLocked(am)
                        }
                    }
                }
                MainActivity.notifyAudioOutputsChanged()
            }
        }
        try {
            appCtx.registerReceiver(
                receiver,
                IntentFilter(AudioManager.ACTION_SCO_AUDIO_STATE_UPDATED)
            )
            scoReceiver = receiver
        } catch (_: Exception) {
            scoReceiver = null
        }
    }

    private fun unregisterScoReceiverLegacyLocked() {
        val receiver = scoReceiver ?: return
        val appCtx = registeredAppContext
        if (appCtx != null) {
            try {
                appCtx.unregisterReceiver(receiver)
            } catch (_: Exception) {
                /* ignore */
            }
        }
        scoReceiver = null
    }

    @RequiresApi(Build.VERSION_CODES.S)
    private fun resetApi31(am: AudioManager) {
        try {
            am.clearCommunicationDevice()
        } catch (_: Exception) {
            /* ignore */
        }
    }

    @Suppress("DEPRECATION")
    private fun stopScoLocked(am: AudioManager) {
        if (!scoRequested) return
        scoRequested = false
        scoConnected = false
        try {
            am.stopBluetoothSco()
            am.isBluetoothScoOn = false
        } catch (_: Exception) {
            // Device may already be gone.
        }
    }

    @Suppress("DEPRECATION")
    private fun resetLegacy(am: AudioManager) {
        stopScoLocked(am)
        try {
            savedSpeakerphone?.let { am.isSpeakerphoneOn = it }
        } catch (_: Exception) {
            // Best effort on teardown.
        }
    }

    @RequiresApi(Build.VERSION_CODES.S)
    private fun listApi31(
        appCtx: Context,
        am: AudioManager
    ): JSObject {
        val hasBtPermission = hasBluetoothConnectPermission(appCtx)
        val rawDevices = try {
            am.availableCommunicationDevices
        } catch (_: Exception) {
            emptyList()
        }

        val entries = mutableListOf<DeviceEntry>()
        val seenRawIds = mutableSetOf<Int>()
        val aliasMap = mutableMapOf<Int, String>()
        var hasEarpiece = false
        var hasSpeaker = false

        for (device in rawDevices) {
            if (!seenRawIds.add(device.id)) continue
            if (shouldSkipDevice(device.type)) continue
            val kind = classifyDeviceType(device.type)
            if (kind == "earpiece") {
                if (hasEarpiece) continue
                hasEarpiece = true
            } else if (kind == "speaker") {
                if (hasSpeaker) continue
                hasSpeaker = true
            }
            val id = "$ANDROID_ID_PREFIX${device.id}"
            val label = sanitizeProductLabel(device.productName?.toString(), kind)
            val address = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.P) {
                try {
                    device.address.orEmpty().trim()
                } catch (_: SecurityException) {
                    ""
                }
            } else {
                ""
            }
            val isBleHeadset = device.type == AudioDeviceInfo.TYPE_BLE_HEADSET
            val entry = DeviceEntry(
                id = id,
                label = label,
                kind = kind,
                rawId = device.id,
                isBleHeadset = isBleHeadset,
                address = address
            )

            // Deduplicate LE Audio + HFP SCO pairs representing the same headset.
            if (kind == "bluetooth" && (isBleHeadset || device.type == AudioDeviceInfo.TYPE_BLUETOOTH_SCO)) {
                val peerIdx = entries.indexOfFirst { existing ->
                    existing.kind == "bluetooth" &&
                        existing.isBleHeadset != isBleHeadset &&
                        sameBluetoothPeer(existing, entry)
                }
                if (peerIdx >= 0) {
                    val existing = entries[peerIdx]
                    if (isBleHeadset && !existing.isBleHeadset) {
                        existing.rawId?.let { oldRaw -> aliasMap[oldRaw] = entry.id }
                        entries[peerIdx] = entry
                    } else {
                        aliasMap[device.id] = existing.id
                    }
                    continue
                }
            }

            entries.add(entry)
        }

        entries.sortBy { kindSortRank(it.kind) }

        val hasConnectedBtOutput = hasConnectedBluetoothOutput(am)
        val needsBtPermission = !hasBtPermission && hasConnectedBtOutput

        val activeId = resolveActiveIdApi31(am, entries, aliasMap)
        return buildResultJson(entries, activeId, needsBtPermission)
    }

    private fun sameBluetoothPeer(a: DeviceEntry, b: DeviceEntry): Boolean {
        if (a.address.isNotEmpty() && b.address.isNotEmpty()) {
            return a.address.equals(b.address, ignoreCase = true)
        }
        return a.label.isNotEmpty() && b.label.isNotEmpty() &&
            a.label.equals(b.label, ignoreCase = true)
    }

    @RequiresApi(Build.VERSION_CODES.S)
    private fun resolveActiveIdApi31(
        am: AudioManager,
        entries: List<DeviceEntry>,
        aliasMap: Map<Int, String>
    ): String {
        if (entries.isEmpty()) return ""
        val current = try {
            am.communicationDevice
        } catch (_: Exception) {
            null
        }
        if (current != null) {
            val mapped = aliasMap[current.id] ?: "$ANDROID_ID_PREFIX${current.id}"
            entries.firstOrNull { it.id == mapped }?.let { return it.id }
            val kind = classifyDeviceType(current.type)
            if (kind == "speaker" || kind == "earpiece") {
                return entries.firstOrNull { it.kind == kind }?.id.orEmpty()
            }
        }
        return ""
    }

    @RequiresApi(Build.VERSION_CODES.S)
    private fun setOutputApi31(appCtx: Context, am: AudioManager, deviceId: String): JSObject {
        val rawId = deviceId.removePrefix(ANDROID_ID_PREFIX).toIntOrNull()
            ?: throw IllegalArgumentException("Invalid audio output device id.")
        val target = am.availableCommunicationDevices.firstOrNull { it.id == rawId }
            ?: throw IllegalStateException("Selected audio device is no longer available.")
        val targetKind = classifyDeviceType(target.type)
        if (targetKind == "bluetooth" && !hasBluetoothConnectPermission(appCtx)) {
            throw SecurityException("Bluetooth permission is required to switch to this headset.")
        }
        try {
            am.mode = AudioManager.MODE_IN_COMMUNICATION
        } catch (_: Exception) {
            /* ignore */
        }
        // An accepted request may take time to become active. Keep reporting
        // the actual route and refresh even if Android omits the callback.
        if (!am.setCommunicationDevice(target)) {
            throw IllegalStateException("Could not switch audio output to selected device.")
        }
        mainHandler.removeCallbacks(recheckRoute)
        mainHandler.postDelayed(recheckRoute, ROUTE_RECHECK_MS)
        return listApi31(appCtx, am)
    }

    @Suppress("DEPRECATION")
    private fun listLegacy(am: AudioManager): JSObject {
        val outputs = try {
            am.getDevices(AudioManager.GET_DEVICES_OUTPUTS)
        } catch (_: Exception) {
            emptyArray()
        }

        var hasBluetooth = false
        var hasWired = false
        var hasEarpiece = false
        var hasSpeaker = false
        var btLabel = ""
        var wiredLabel = ""

        for (device in outputs) {
            when {
                device.type == AudioDeviceInfo.TYPE_BLUETOOTH_SCO -> {
                    if (am.isBluetoothScoAvailableOffCall) {
                        hasBluetooth = true
                        if (btLabel.isEmpty()) {
                            btLabel = sanitizeProductLabel(device.productName?.toString(), "bluetooth")
                        }
                    }
                }
                isWiredType(device.type) -> {
                    hasWired = true
                    if (wiredLabel.isEmpty()) {
                        wiredLabel = sanitizeProductLabel(device.productName?.toString(), "wired")
                    }
                }
                device.type == AudioDeviceInfo.TYPE_BUILTIN_EARPIECE -> hasEarpiece = true
                device.type == AudioDeviceInfo.TYPE_BUILTIN_SPEAKER -> hasSpeaker = true
            }
        }

        val entries = mutableListOf<DeviceEntry>()
        if (hasBluetooth) {
            entries.add(DeviceEntry(LEGACY_BLUETOOTH_ID, btLabel, "bluetooth"))
        }
        if (hasWired) {
            entries.add(DeviceEntry(LEGACY_WIRED_ID, wiredLabel, "wired"))
        }
        // On API 24-30, Android routes non-speakerphone calls to wired headsets
        // whenever plugged in, so only expose Earpiece when no wired headset exists.
        if (hasEarpiece && !hasWired) {
            entries.add(DeviceEntry(LEGACY_EARPIECE_ID, "", "earpiece"))
        }
        if (hasSpeaker) {
            entries.add(DeviceEntry(LEGACY_SPEAKER_ID, "", "speaker"))
        }

        val activeId = when {
            hasBluetooth && synchronized(lock) { scoConnected } -> LEGACY_BLUETOOTH_ID
            hasSpeaker && am.isSpeakerphoneOn -> LEGACY_SPEAKER_ID
            hasWired -> LEGACY_WIRED_ID
            entries.any { it.id == LEGACY_EARPIECE_ID } -> LEGACY_EARPIECE_ID
            hasSpeaker -> LEGACY_SPEAKER_ID
            else -> entries.firstOrNull()?.id.orEmpty()
        }

        return buildResultJson(entries, activeId, needsBluetoothPermission = false)
    }

    @Suppress("DEPRECATION")
    private fun setOutputLegacy(am: AudioManager, deviceId: String): JSObject {
        try {
            am.mode = AudioManager.MODE_IN_COMMUNICATION
        } catch (_: Exception) {
            /* ignore */
        }
        when (deviceId) {
            LEGACY_SPEAKER_ID, LEGACY_EARPIECE_ID, LEGACY_WIRED_ID -> {
                stopScoLocked(am)
                am.isSpeakerphoneOn = deviceId == LEGACY_SPEAKER_ID
            }
            LEGACY_BLUETOOTH_ID -> {
                if (!am.isBluetoothScoAvailableOffCall || scoReceiver == null ||
                    am.getDevices(AudioManager.GET_DEVICES_OUTPUTS).none {
                        it.type == AudioDeviceInfo.TYPE_BLUETOOTH_SCO
                    }
                ) {
                    throw IllegalStateException("Bluetooth call audio is unavailable on this device.")
                }
                if (!scoRequested) {
                    am.startBluetoothSco()
                    scoRequested = true
                }
                am.isSpeakerphoneOn = false
            }
            else -> throw IllegalArgumentException("Unknown audio output device id.")
        }
        return listLegacy(am)
    }

    private fun hasBluetoothConnectPermission(appCtx: Context): Boolean {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.S) return true
        return ContextCompat.checkSelfPermission(
            appCtx,
            Manifest.permission.BLUETOOTH_CONNECT
        ) == PackageManager.PERMISSION_GRANTED
    }

    private fun hasConnectedBluetoothOutput(am: AudioManager): Boolean {
        val outputs = try {
            am.getDevices(AudioManager.GET_DEVICES_OUTPUTS)
        } catch (_: Exception) {
            return false
        }
        return outputs.any { device ->
            device.type == AudioDeviceInfo.TYPE_BLUETOOTH_SCO ||
                device.type == AudioDeviceInfo.TYPE_BLUETOOTH_A2DP ||
                (Build.VERSION.SDK_INT >= Build.VERSION_CODES.P &&
                    device.type == AudioDeviceInfo.TYPE_HEARING_AID) ||
                (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S &&
                    (device.type == AudioDeviceInfo.TYPE_BLE_HEADSET ||
                        device.type == AudioDeviceInfo.TYPE_BLE_SPEAKER)) ||
                (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU &&
                    device.type == AudioDeviceInfo.TYPE_BLE_BROADCAST)
        }
    }

    private fun shouldSkipDevice(type: Int): Boolean {
        if (type == AudioDeviceInfo.TYPE_TELEPHONY) return true
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R &&
            type == AudioDeviceInfo.TYPE_BUILTIN_SPEAKER_SAFE
        ) {
            return true
        }
        return false
    }

    private fun isWiredType(type: Int): Boolean {
        if (type == AudioDeviceInfo.TYPE_WIRED_HEADSET ||
            type == AudioDeviceInfo.TYPE_WIRED_HEADPHONES ||
            type == AudioDeviceInfo.TYPE_USB_DEVICE ||
            type == AudioDeviceInfo.TYPE_LINE_ANALOG ||
            type == AudioDeviceInfo.TYPE_LINE_DIGITAL
        ) {
            return true
        }
        return Build.VERSION.SDK_INT >= Build.VERSION_CODES.O &&
            type == AudioDeviceInfo.TYPE_USB_HEADSET
    }

    private fun classifyDeviceType(type: Int): String {
        if (type == AudioDeviceInfo.TYPE_BUILTIN_EARPIECE) return "earpiece"
        if (type == AudioDeviceInfo.TYPE_BUILTIN_SPEAKER) return "speaker"
        if (isWiredType(type)) return "wired"
        if (type == AudioDeviceInfo.TYPE_BLUETOOTH_SCO) return "bluetooth"
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.P &&
            type == AudioDeviceInfo.TYPE_HEARING_AID
        ) {
            return "bluetooth"
        }
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S &&
            (type == AudioDeviceInfo.TYPE_BLE_HEADSET ||
                type == AudioDeviceInfo.TYPE_BLE_SPEAKER)
        ) {
            return "bluetooth"
        }
        return "other"
    }

    private fun sanitizeProductLabel(raw: String?, kind: String): String {
        if (kind == "earpiece" || kind == "speaker") return ""
        val cleaned = raw?.trim().orEmpty()
        if (cleaned.isEmpty()) return ""
        if (cleaned.equals(Build.MODEL, ignoreCase = true)) return ""
        return cleaned.filter { !it.isISOControl() }.take(80).trim()
    }

    private fun kindSortRank(kind: String): Int = when (kind) {
        "bluetooth" -> 0
        "wired" -> 1
        "earpiece" -> 2
        "speaker" -> 3
        else -> 4
    }

    private fun buildResultJson(
        entries: List<DeviceEntry>,
        activeId: String,
        needsBluetoothPermission: Boolean
    ): JSObject {
        val arr = JSArray()
        for (entry in entries) {
            arr.put(
                JSObject().apply {
                    put("id", entry.id)
                    put("label", entry.label)
                    put("kind", entry.kind)
                }
            )
        }
        return JSObject().apply {
            put("supported", true)
            put("devices", arr)
            put("activeId", activeId)
            put("needsBluetoothPermission", needsBluetoothPermission)
        }
    }
}
