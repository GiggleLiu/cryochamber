const GRADLE: &str = include_str!("../gen/android/app/build.gradle.kts");
const MANIFEST: &str = include_str!("../gen/android/app/src/main/AndroidManifest.xml");
const MAIN_ACTIVITY: &str =
    include_str!("../gen/android/app/src/main/java/com/cryochamber/console/MainActivity.kt");
const SHELL_PLUGIN: &str =
    include_str!("../gen/android/app/src/main/java/com/cryochamber/console/ShellPlugin.kt");
const CALL_MONITOR_SERVICE: &str =
    include_str!("../gen/android/app/src/main/java/com/cryochamber/console/CallMonitorService.kt");
const SHARED_INBOUND_QUEUE: &str =
    include_str!("../gen/android/app/src/main/java/com/cryochamber/console/SharedInboundQueue.kt");
const CALL_AUDIO_ROUTER: &str =
    include_str!("../gen/android/app/src/main/java/com/cryochamber/console/CallAudioRouter.kt");
const APP_LIB: &str = include_str!("../src/lib.rs");
const MACOS_PLIST: &str = include_str!("../Info.plist");
const RELEASE_WORKFLOW: &str = include_str!("../../../.github/workflows/release.yml");
const BRAND_ICON: &[u8] = include_bytes!("../icons/android/mipmap-xxxhdpi/ic_launcher.png");
const BRAND_FOREGROUND: &[u8] =
    include_bytes!("../icons/android/mipmap-xxxhdpi/ic_launcher_foreground.png");
const BRAND_ROUND: &[u8] = include_bytes!("../icons/android/mipmap-xxxhdpi/ic_launcher_round.png");
const ANDROID_ICON: &[u8] =
    include_bytes!("../gen/android/app/src/main/res/mipmap-xxxhdpi/ic_launcher.png");
const ANDROID_FOREGROUND: &[u8] =
    include_bytes!("../gen/android/app/src/main/res/mipmap-xxxhdpi/ic_launcher_foreground.png");
const ANDROID_ROUND: &[u8] =
    include_bytes!("../gen/android/app/src/main/res/mipmap-xxxhdpi/ic_launcher_round.png");

#[test]
fn android_release_stays_signed_and_allows_confirmed_http_hubs() {
    assert!(GRADLE.contains("keystore.properties"));
    assert!(GRADLE.contains("signingConfig = signingConfigs.getByName(\"release\")"));
    assert!(GRADLE.contains("manifestPlaceholders[\"usesCleartextTraffic\"] = \"true\""));
    assert!(RELEASE_WORKFLOW.contains("tauri android build --apk --target aarch64"));
    assert!(RELEASE_WORKFLOW.contains("apksigner\" verify --print-certs"));
}

#[test]
fn android_launcher_uses_the_cryochamber_mark() {
    assert_eq!(ANDROID_ICON, BRAND_ICON);
    assert_eq!(ANDROID_FOREGROUND, BRAND_FOREGROUND);
    assert_eq!(ANDROID_ROUND, BRAND_ROUND);
}

#[test]
fn android_opens_cryochamber_links_and_shared_text() {
    assert!(MANIFEST.contains("android.intent.action.VIEW"));
    assert!(MANIFEST.contains("android:scheme=\"cryochamber\" android:host=\"add\""));
    assert!(MANIFEST.contains("android.intent.action.SEND"));
    assert!(MANIFEST.contains("android:mimeType=\"text/plain\""));
}

#[test]
fn native_shell_declares_microphone_permissions_for_voice_calls() {
    assert!(MANIFEST.contains("android.permission.RECORD_AUDIO"));
    assert!(MANIFEST.contains("android.permission.MODIFY_AUDIO_SETTINGS"));
    assert!(MACOS_PLIST.contains("NSMicrophoneUsageDescription"));
}

#[test]
fn mobile_and_macos_shell_support_deep_links_insets_and_back_navigation() {
    assert!(MANIFEST.contains("android:windowSoftInputMode=\"adjustResize\""));
    assert!(MAIN_ACTIVITY.contains("WindowInsetsCompat.Type.ime()"));
    assert!(MAIN_ACTIVITY.contains("OnBackPressedCallback"));
    assert!(MAIN_ACTIVITY.contains("cryo:android-back"));
    assert!(MACOS_PLIST.contains("<key>CFBundleURLTypes</key>"));
    assert!(MACOS_PLIST.contains("<string>cryochamber</string>"));
}

#[test]
fn native_shell_supports_verified_pdf_opening() {
    assert!(APP_LIB.contains("shell::open_pdf_file"));
    assert!(SHELL_PLUGIN.contains("fun openPdfFile("));
    assert!(SHELL_PLUGIN.contains("transfer_id"));
    assert!(SHELL_PLUGIN.contains("pdf-previews"));
    assert!(SHELL_PLUGIN.contains("Intent.ACTION_VIEW"));
    assert!(SHELL_PLUGIN.contains("\"application/pdf\""));
    assert!(SHELL_PLUGIN.contains("FLAG_GRANT_READ_URI_PERMISSION"));
    assert!(SHELL_PLUGIN.contains("ActivityNotFoundException"));
    assert!(SHELL_PLUGIN.contains("0x25, 0x50, 0x44, 0x46, 0x2D"));
}

#[test]
fn native_shell_supports_audio_output_routing() {
    assert!(MANIFEST.contains("android.permission.BLUETOOTH\" android:maxSdkVersion=\"30\""));
    assert!(MANIFEST.contains("android.permission.BLUETOOTH_CONNECT"));
    assert!(APP_LIB.contains("shell::prepare_call_audio"));
    assert!(APP_LIB.contains("shell::list_audio_outputs"));
    assert!(APP_LIB.contains("shell::set_audio_output"));
    assert!(APP_LIB.contains("shell::reset_audio_output"));
    assert!(SHELL_PLUGIN.contains("fun prepareCallAudio("));
    assert!(SHELL_PLUGIN.contains("fun listAudioOutputs("));
    assert!(SHELL_PLUGIN.contains("fun setAudioOutput("));
    assert!(SHELL_PLUGIN.contains("fun resetAudioOutput("));
    assert!(MAIN_ACTIVITY.contains("requestBluetoothConnectPermission"));
    assert!(MAIN_ACTIVITY.contains("cryo:audio-outputs-changed"));
    assert!(MAIN_ACTIVITY.contains("CallAudioRouter.reset(applicationContext)"));
    assert!(CALL_AUDIO_ROUTER.contains("availableCommunicationDevices"));
    assert!(CALL_AUDIO_ROUTER.contains("setCommunicationDevice"));
    assert!(CALL_AUDIO_ROUTER.contains("clearCommunicationDevice"));
    assert!(CALL_AUDIO_ROUTER.contains("isSpeakerphoneOn"));
    assert!(CALL_AUDIO_ROUTER.contains("startBluetoothSco"));
}

#[test]
fn android_supports_share_in_and_callstyle_foreground_hidden_monitor() {
    assert!(MANIFEST.contains("android.intent.action.SEND_MULTIPLE"));
    assert!(MANIFEST.contains("android:mimeType=\"*/*\""));
    assert!(MANIFEST.contains("android:scheme=\"content\" android:mimeType=\"*/*\""));

    assert!(APP_LIB.contains("shell::drain_pending_shared_items"));
    assert!(APP_LIB.contains("shell::take_shared_file"));
    assert!(APP_LIB.contains("shell::discard_shared_batch"));
    assert!(SHELL_PLUGIN.contains("fun drainPendingSharedItems("));
    assert!(SHELL_PLUGIN.contains("fun takeSharedFile("));
    assert!(SHELL_PLUGIN.contains("fun discardSharedBatch("));
    assert!(MAIN_ACTIVITY.contains("SharedInboundQueue.maybeCaptureIntent"));
    assert!(MAIN_ACTIVITY.contains("cryo:shared-items-pending"));
    assert!(SHARED_INBOUND_QUEUE.contains("uri.scheme?.lowercase() != \"content\""));
    assert!(SHARED_INBOUND_QUEUE.contains(".fileprovider"));
    assert!(SHARED_INBOUND_QUEUE.contains("Os.readlink"));
    assert!(SHARED_INBOUND_QUEUE.contains("25 * 1024 * 1024"));

    assert!(CALL_MONITOR_SERVICE.contains("MONITOR_CHANNEL_ID = \"cryo_bg_monitor_v3\""));
    assert!(CALL_MONITOR_SERVICE.contains("NotificationManager.IMPORTANCE_MIN"));
    assert!(CALL_MONITOR_SERVICE.contains("FOREGROUND_SERVICE_DEFERRED"));
    assert!(
        CALL_MONITOR_SERVICE.contains("!isTest && Build.VERSION.SDK_INT >= Build.VERSION_CODES.S")
    );
    assert!(CALL_MONITOR_SERVICE.contains("CallStyle.forIncomingCall"));
    assert!(CALL_MONITOR_SERVICE.contains("fun onAppForegrounded("));
    assert!(CALL_MONITOR_SERVICE.contains("fun onAppBackgrounded("));
    assert!(SHELL_PLUGIN.contains("EXTRA_EXCLUDE_COMPONENTS"));
    assert!(MAIN_ACTIVITY.contains("CallMonitorService.onAppForegrounded(applicationContext)"));
    assert!(MAIN_ACTIVITY.contains("CallMonitorService.onAppBackgrounded(applicationContext)"));
}
