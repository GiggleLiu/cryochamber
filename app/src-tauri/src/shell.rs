//! Native shell helpers: opening external URLs in the OS browser, saving or
//! sharing downloaded blobs on Android via `FileProvider`, and minimizing the
//! Android activity when Back is pressed on the root screen.

#[cfg(any(target_os = "android", target_os = "macos", target_os = "linux"))]
use tauri::Manager;

#[cfg(target_os = "android")]
struct ShellBridge(tauri::plugin::PluginHandle<tauri::Wry>);

/// Maximum decoded size accepted by `save_or_share_file` / `open_pdf_file` (50 MiB).
const MAX_DOWNLOAD_BYTES: usize = 50 * 1024 * 1024;
const MAX_DOWNLOAD_B64_LEN: usize = MAX_DOWNLOAD_BYTES.div_ceil(3) * 4;
const PDF_MAGIC: &[u8] = b"%PDF-";

#[cfg(any(target_os = "android", target_os = "macos", target_os = "linux", test))]
const PDF_CACHE_TTL: std::time::Duration = std::time::Duration::from_secs(24 * 60 * 60);
#[cfg(any(target_os = "android", target_os = "macos", target_os = "linux", test))]
static PDF_TEMP_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

pub fn init() -> tauri::plugin::TauriPlugin<tauri::Wry> {
    tauri::plugin::Builder::new("cryo-shell")
        .setup(|_app, _api| {
            #[cfg(target_os = "android")]
            _app.manage(ShellBridge(_api.register_android_plugin(
                "com.cryochamber.console",
                "ShellPlugin",
            )?));
            Ok(())
        })
        .build()
}

/// Only `http://` and `https://` URLs may be handed to the OS browser.
/// Rejecting every other scheme (`file:`, `javascript:`, `intent:`, `data:`,
/// etc.) keeps untrusted message links from reaching local files or intents.
pub fn validate_external_url(raw: &str) -> Result<reqwest::Url, String> {
    let parsed = reqwest::Url::parse(raw.trim()).map_err(|_| "Invalid external URL".to_string())?;
    match parsed.scheme() {
        "http" | "https" => Ok(parsed),
        scheme => Err(format!("Unsupported external URL scheme: {scheme}")),
    }
}

/// Sanitize a download filename so it can never traverse outside the cache
/// directory or contain control characters.
pub fn sanitize_download_filename(raw: &str) -> String {
    let base = raw
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or("")
        .trim()
        .trim_matches('.');
    let cleaned: String = base
        .chars()
        .filter(|c| !c.is_control() && *c != '/' && *c != '\\' && *c != '\0')
        .take(180)
        .collect();
    if cleaned.is_empty() {
        "download".to_string()
    } else {
        cleaned
    }
}

#[tauri::command]
pub async fn open_external_url(_app: tauri::AppHandle, url: String) -> Result<(), String> {
    let parsed = validate_external_url(&url)?;
    let target = parsed.to_string();

    #[cfg(target_os = "android")]
    {
        _app.state::<ShellBridge>()
            .0
            .run_mobile_plugin::<serde_json::Value>(
                "openExternalUrl",
                serde_json::json!({ "url": target }),
            )
            .map(|_| ())
            .map_err(|e| e.to_string())
    }

    #[cfg(target_os = "macos")]
    {
        tauri::async_runtime::spawn_blocking(move || {
            let status = std::process::Command::new("open")
                .arg("--")
                .arg(&target)
                .status()
                .map_err(|e| format!("Could not launch browser: {e}"))?;
            if status.success() {
                Ok(())
            } else {
                Err("Could not open link in browser.".to_string())
            }
        })
        .await
        .map_err(|e| e.to_string())?
    }

    #[cfg(target_os = "linux")]
    {
        tauri::async_runtime::spawn_blocking(move || {
            let status = std::process::Command::new("xdg-open")
                .arg(&target)
                .status()
                .map_err(|e| format!("Could not launch browser: {e}"))?;
            if status.success() {
                Ok(())
            } else {
                Err("Could not open link in browser.".to_string())
            }
        })
        .await
        .map_err(|e| e.to_string())?
    }

    #[cfg(not(any(target_os = "android", target_os = "macos", target_os = "linux")))]
    {
        let _ = target;
        Err("Opening external links is not supported on this platform.".to_string())
    }
}

#[tauri::command]
pub async fn save_or_share_file(
    _app: tauri::AppHandle,
    filename: String,
    mime: String,
    data_b64: String,
) -> Result<(), String> {
    use base64::engine::general_purpose::STANDARD;
    use base64::Engine;

    let decoded_len = STANDARD
        .decode(data_b64.as_bytes())
        .map_err(|_| "Invalid base64 download payload.".to_string())?
        .len();
    if decoded_len > MAX_DOWNLOAD_BYTES {
        return Err("File exceeds the 50 MiB download limit.".to_string());
    }
    let safe_name = sanitize_download_filename(&filename);
    let safe_mime = if mime.trim().is_empty() {
        "application/octet-stream".to_string()
    } else {
        mime.trim().to_string()
    };

    #[cfg(target_os = "android")]
    {
        _app.state::<ShellBridge>()
            .0
            .run_mobile_plugin::<serde_json::Value>(
                "saveOrShareFile",
                serde_json::json!({
                    "filename": safe_name,
                    "mime": safe_mime,
                    "data_b64": data_b64,
                }),
            )
            .map(|_| ())
            .map_err(|e| e.to_string())
    }

    #[cfg(not(target_os = "android"))]
    {
        let _ = (safe_name, safe_mime);
        Err("Native file sharing is only used on Android.".to_string())
    }
}

/// Sanitize a PDF preview filename and enforce a `.pdf` extension so native
/// viewers can never be asked to open arbitrary executable or markup files.
pub fn sanitize_pdf_filename(raw: &str) -> String {
    let base = sanitize_download_filename(raw);
    if base.len() > 4 && base.to_ascii_lowercase().ends_with(".pdf") {
        return base;
    }
    let stem: String = base.chars().take(176).collect();
    let stem = stem.trim_end_matches('.');
    if stem.is_empty() {
        "document.pdf".to_string()
    } else {
        format!("{stem}.pdf")
    }
}

/// Decode a base64 payload for `open_pdf_file`, enforcing the 50 MiB cap
/// before and after decoding plus the `%PDF-` magic header.
pub fn decode_verified_pdf(data_b64: &str) -> Result<Vec<u8>, String> {
    use base64::engine::general_purpose::STANDARD;
    use base64::Engine;

    if data_b64.len() > MAX_DOWNLOAD_B64_LEN {
        return Err("File exceeds the 50 MiB download limit.".to_string());
    }
    let bytes = STANDARD
        .decode(data_b64.as_bytes())
        .map_err(|_| "Invalid base64 download payload.".to_string())?;
    if bytes.len() > MAX_DOWNLOAD_BYTES {
        return Err("File exceeds the 50 MiB download limit.".to_string());
    }
    if !bytes.starts_with(PDF_MAGIC) {
        return Err("File is not a valid PDF document.".to_string());
    }
    Ok(bytes)
}

#[cfg(any(target_os = "android", target_os = "macos", target_os = "linux", test))]
pub fn write_cached_pdf(
    cache_root: &std::path::Path,
    safe_pdf_name: &str,
    bytes: &[u8],
) -> Result<std::path::PathBuf, String> {
    use std::io::Write;
    use std::sync::atomic::Ordering;
    use std::time::{SystemTime, UNIX_EPOCH};

    let previews_dir = cache_root.join("pdf-previews");
    std::fs::create_dir_all(&previews_dir)
        .map_err(|e| format!("Could not prepare PDF cache directory: {e}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&previews_dir, std::fs::Permissions::from_mode(0o700));
    }

    let now = SystemTime::now();
    if let Ok(entries) = std::fs::read_dir(&previews_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            let stale = entry
                .metadata()
                .and_then(|m| m.modified())
                .ok()
                .and_then(|modified| now.duration_since(modified).ok())
                .is_some_and(|age| age > PDF_CACHE_TTL);
            if stale {
                if path.is_dir() {
                    let _ = std::fs::remove_dir_all(&path);
                } else {
                    let _ = std::fs::remove_file(&path);
                }
            }
        }
    }

    let nanos = now
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let seq = PDF_TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let transfer_dir = previews_dir.join(format!("{}-{nanos}-{seq}", std::process::id()));
    std::fs::create_dir(&transfer_dir)
        .map_err(|e| format!("Could not create PDF preview directory: {e}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&transfer_dir, std::fs::Permissions::from_mode(0o700));
    }

    let out_path = transfer_dir.join(safe_pdf_name);
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let write_res = (|| -> std::io::Result<()> {
        let mut file = opts.open(&out_path)?;
        file.write_all(bytes)?;
        Ok(())
    })();
    if let Err(e) = write_res {
        let _ = std::fs::remove_dir_all(&transfer_dir);
        return Err(format!("Could not write PDF preview file: {e}"));
    }
    Ok(out_path)
}

#[tauri::command]
pub async fn open_pdf_file(
    _app: tauri::AppHandle,
    filename: String,
    data_b64: String,
) -> Result<(), String> {
    let bytes = decode_verified_pdf(&data_b64)?;
    let safe_name = sanitize_pdf_filename(&filename);

    #[cfg(target_os = "android")]
    {
        let cache_root = _app
            .path()
            .app_cache_dir()
            .map_err(|e| format!("Could not resolve cache directory: {e}"))?;
        let (transfer_id, safe_name_out) = tauri::async_runtime::spawn_blocking(move || {
            let out_path = write_cached_pdf(&cache_root, &safe_name, &bytes)?;
            let transfer_id = out_path
                .parent()
                .and_then(|p| p.file_name())
                .and_then(|n| n.to_str())
                .ok_or_else(|| "Could not determine PDF transfer id.".to_string())?
                .to_string();
            Ok::<_, String>((transfer_id, safe_name))
        })
        .await
        .map_err(|e| e.to_string())??;
        _app.state::<ShellBridge>()
            .0
            .run_mobile_plugin::<serde_json::Value>(
                "openPdfFile",
                serde_json::json!({
                    "transfer_id": transfer_id,
                    "filename": safe_name_out,
                }),
            )
            .map(|_| ())
            .map_err(|e| e.to_string())
    }

    #[cfg(target_os = "macos")]
    {
        let cache_root = _app
            .path()
            .app_cache_dir()
            .map_err(|e| format!("Could not resolve cache directory: {e}"))?;
        tauri::async_runtime::spawn_blocking(move || {
            let out_path = write_cached_pdf(&cache_root, &safe_name, &bytes)?;
            let status = std::process::Command::new("open")
                .arg("--")
                .arg(&out_path)
                .status()
                .map_err(|e| format!("Could not open PDF in system viewer: {e}"))?;
            if status.success() {
                Ok(())
            } else {
                Err("Could not open PDF in system viewer.".to_string())
            }
        })
        .await
        .map_err(|e| e.to_string())?
    }

    #[cfg(target_os = "linux")]
    {
        let cache_root = _app
            .path()
            .app_cache_dir()
            .map_err(|e| format!("Could not resolve cache directory: {e}"))?;
        tauri::async_runtime::spawn_blocking(move || {
            let out_path = write_cached_pdf(&cache_root, &safe_name, &bytes)?;
            let status = std::process::Command::new("xdg-open")
                .arg(&out_path)
                .status()
                .map_err(|e| format!("Could not open PDF in system viewer: {e}"))?;
            if status.success() {
                Ok(())
            } else {
                Err("Could not open PDF in system viewer.".to_string())
            }
        })
        .await
        .map_err(|e| e.to_string())?
    }

    #[cfg(not(any(target_os = "android", target_os = "macos", target_os = "linux")))]
    {
        let _ = (bytes, safe_name);
        Err("Opening PDF files natively is not supported on this platform.".to_string())
    }
}

#[tauri::command]
pub async fn minimize_app(_app: tauri::AppHandle) -> Result<(), String> {
    #[cfg(target_os = "android")]
    {
        _app.state::<ShellBridge>()
            .0
            .run_mobile_plugin::<serde_json::Value>("minimizeApp", ())
            .map(|_| ())
            .map_err(|e| e.to_string())
    }

    #[cfg(not(target_os = "android"))]
    {
        Ok(())
    }
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct CallNotificationPayload {
    pub hub_id: String,
    pub chamber_id: String,
    pub chamber_name: String,
    pub request_id: String,
    pub subject: String,
    pub brief: String,
    pub urgency: String,
    pub timeout_ms: u64,
}

#[allow(dead_code)]
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct AndroidMonitorStatus {
    pub fgs_running: bool,
    pub notifications_enabled: bool,
    pub call_channel_enabled: bool,
    pub full_screen_allowed: bool,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingCallAction {
    pub id: String,
    pub action: String,
    pub hub_id: String,
    pub chamber_id: String,
    pub request_id: String,
    pub created_at_ms: i64,
}

#[cfg(target_os = "android")]
#[derive(Debug, Clone, serde::Deserialize)]
pub struct PendingNativeDecline {
    pub hub_id: String,
    pub chamber_id: String,
    pub request_id: String,
}

/// Start or stop the native Android foreground call-monitor service, returning
/// the truthful permission and service state. Unsupported on non-Android.
#[cfg(target_os = "android")]
pub fn set_android_background_monitor(
    app: &tauri::AppHandle,
    enabled: bool,
    request_permission: bool,
) -> Result<AndroidMonitorStatus, String> {
    app.state::<ShellBridge>()
        .0
        .run_mobile_plugin::<AndroidMonitorStatus>(
            "setBackgroundMonitor",
            serde_json::json!({
                "enabled": enabled,
                "request_permission": request_permission,
            }),
        )
        .map_err(|e| e.to_string())
}

#[cfg(target_os = "android")]
pub fn get_android_background_monitor_status(
    app: &tauri::AppHandle,
) -> Result<AndroidMonitorStatus, String> {
    app.state::<ShellBridge>()
        .0
        .run_mobile_plugin::<AndroidMonitorStatus>("getBackgroundMonitorStatus", ())
        .map_err(|e| e.to_string())
}

/// Post a native Android high-priority incoming-call notification with ringtone
/// and lock-screen full-screen intent. Returns an error on non-Android platforms.
#[allow(dead_code)]
pub fn show_android_call_notification(
    _app: &tauri::AppHandle,
    _payload: &CallNotificationPayload,
) -> Result<(), String> {
    #[cfg(target_os = "android")]
    {
        _app.state::<ShellBridge>()
            .0
            .run_mobile_plugin::<serde_json::Value>("showCallNotification", _payload)
            .map(|_| ())
            .map_err(|e| e.to_string())
    }
    #[cfg(not(target_os = "android"))]
    {
        Err("Native incoming-call notifications are only supported on Android.".to_string())
    }
}

/// Cancel an active native Android incoming-call notification and stop its
/// ringtone immediately. No-op on non-Android platforms.
#[allow(dead_code)]
pub fn cancel_android_call_notification(
    _app: &tauri::AppHandle,
    _hub_id: &str,
    _request_id: &str,
) -> Result<(), String> {
    #[cfg(target_os = "android")]
    {
        _app.state::<ShellBridge>()
            .0
            .run_mobile_plugin::<serde_json::Value>(
                "cancelCallNotification",
                serde_json::json!({ "hub_id": _hub_id, "request_id": _request_id }),
            )
            .map(|_| ())
            .map_err(|e| e.to_string())
    }
    #[cfg(not(target_os = "android"))]
    {
        Ok(())
    }
}

#[cfg(target_os = "android")]
pub fn take_android_pending_declines(
    app: &tauri::AppHandle,
) -> Result<Vec<PendingNativeDecline>, String> {
    #[derive(serde::Deserialize)]
    struct Wrapper {
        #[serde(default)]
        declines: Vec<PendingNativeDecline>,
    }
    app.state::<ShellBridge>()
        .0
        .run_mobile_plugin::<Wrapper>("takePendingNativeDeclines", ())
        .map(|w| w.declines)
        .map_err(|e| e.to_string())
}

#[cfg(target_os = "android")]
pub fn ack_android_call_action_by_request(
    app: &tauri::AppHandle,
    hub_id: &str,
    request_id: &str,
    action: &str,
) -> Result<(), String> {
    app.state::<ShellBridge>()
        .0
        .run_mobile_plugin::<serde_json::Value>(
            "ackCallAction",
            serde_json::json!({
                "id": "",
                "hub_id": hub_id,
                "request_id": request_id,
                "action": action,
            }),
        )
        .map(|_| ())
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn drain_pending_call_actions(
    _app: tauri::AppHandle,
) -> Result<Vec<PendingCallAction>, String> {
    #[cfg(target_os = "android")]
    {
        #[derive(serde::Deserialize)]
        struct Wrapper {
            #[serde(default)]
            actions: Vec<PendingCallAction>,
        }
        _app.state::<ShellBridge>()
            .0
            .run_mobile_plugin::<Wrapper>("drainPendingCallActions", ())
            .map(|w| w.actions)
            .map_err(|e| e.to_string())
    }
    #[cfg(not(target_os = "android"))]
    {
        Ok(Vec::new())
    }
}

#[tauri::command]
pub async fn ack_call_action(_app: tauri::AppHandle, id: String) -> Result<(), String> {
    #[cfg(target_os = "android")]
    {
        _app.state::<ShellBridge>()
            .0
            .run_mobile_plugin::<serde_json::Value>(
                "ackCallAction",
                serde_json::json!({
                    "id": id,
                    "hub_id": "",
                    "request_id": "",
                    "action": "",
                }),
            )
            .map(|_| ())
            .map_err(|e| e.to_string())
    }
    #[cfg(not(target_os = "android"))]
    {
        let _ = id;
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AudioOutputDevice {
    pub id: String,
    pub label: String,
    pub kind: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AudioOutputList {
    pub supported: bool,
    #[serde(default)]
    pub devices: Vec<AudioOutputDevice>,
    #[serde(default)]
    pub active_id: String,
    #[serde(default)]
    pub needs_bluetooth_permission: bool,
}

/// Validate an audio output device identifier crossing the IPC bridge.
pub fn validate_audio_device_id(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Audio device id cannot be empty.".to_string());
    }
    if trimmed.len() > 128 || !trimmed.chars().all(|c| c.is_ascii_graphic()) {
        return Err("Invalid audio output device id.".to_string());
    }
    Ok(trimmed.to_string())
}

#[tauri::command]
pub async fn prepare_call_audio(_app: tauri::AppHandle) -> Result<AudioOutputList, String> {
    #[cfg(target_os = "android")]
    {
        _app.state::<ShellBridge>()
            .0
            .run_mobile_plugin::<AudioOutputList>("prepareCallAudio", ())
            .map_err(|e| e.to_string())
    }
    #[cfg(not(target_os = "android"))]
    {
        Ok(AudioOutputList::default())
    }
}

#[tauri::command]
pub async fn list_audio_outputs(
    _app: tauri::AppHandle,
    request_bluetooth_permission: Option<bool>,
) -> Result<AudioOutputList, String> {
    #[cfg(target_os = "android")]
    {
        let req_bt = request_bluetooth_permission.unwrap_or(false);
        _app.state::<ShellBridge>()
            .0
            .run_mobile_plugin::<AudioOutputList>(
                "listAudioOutputs",
                serde_json::json!({ "request_bluetooth_permission": req_bt }),
            )
            .map_err(|e| e.to_string())
    }
    #[cfg(not(target_os = "android"))]
    {
        let _ = request_bluetooth_permission;
        Ok(AudioOutputList::default())
    }
}

#[tauri::command]
pub async fn set_audio_output(
    _app: tauri::AppHandle,
    device_id: String,
) -> Result<AudioOutputList, String> {
    let validated = validate_audio_device_id(&device_id)?;
    #[cfg(target_os = "android")]
    {
        _app.state::<ShellBridge>()
            .0
            .run_mobile_plugin::<AudioOutputList>(
                "setAudioOutput",
                serde_json::json!({ "device_id": validated }),
            )
            .map_err(|e| e.to_string())
    }
    #[cfg(not(target_os = "android"))]
    {
        let _ = validated;
        Err("Native audio output switching is only used on Android.".to_string())
    }
}

#[tauri::command]
pub async fn reset_audio_output(_app: tauri::AppHandle) -> Result<(), String> {
    #[cfg(target_os = "android")]
    {
        _app.state::<ShellBridge>()
            .0
            .run_mobile_plugin::<serde_json::Value>("resetAudioOutput", ())
            .map(|_| ())
            .map_err(|e| e.to_string())
    }
    #[cfg(not(target_os = "android"))]
    {
        Ok(())
    }
}

#[tauri::command]
pub async fn open_notification_settings(_app: tauri::AppHandle) -> Result<(), String> {
    #[cfg(target_os = "android")]
    {
        _app.state::<ShellBridge>()
            .0
            .run_mobile_plugin::<serde_json::Value>("openNotificationSettings", ())
            .map(|_| ())
            .map_err(|e| e.to_string())
    }
    #[cfg(not(target_os = "android"))]
    {
        Err("Notification settings shortcut is only available on Android.".to_string())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SharedInboundFileMeta {
    pub file_id: String,
    pub filename: String,
    pub mime: String,
    pub size: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SharedInboundBatch {
    pub batch_id: String,
    #[serde(default)]
    pub source: String,
    pub text: String,
    pub files: Vec<SharedInboundFileMeta>,
    pub oversized_files: Vec<String>,
    #[serde(default)]
    pub failed_files: Vec<String>,
    pub truncated_count: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SharedFilePayload {
    pub filename: String,
    pub mime: String,
    pub data_b64: String,
}

#[cfg(target_os = "android")]
#[derive(Debug, serde::Deserialize)]
struct PendingSharedItemsResponse {
    #[serde(default)]
    batches: Vec<SharedInboundBatch>,
}

#[tauri::command]
pub async fn drain_pending_shared_items(
    _app: tauri::AppHandle,
) -> Result<Vec<SharedInboundBatch>, String> {
    #[cfg(target_os = "android")]
    {
        let resp = _app
            .state::<ShellBridge>()
            .0
            .run_mobile_plugin::<PendingSharedItemsResponse>("drainPendingSharedItems", ())
            .map_err(|e| e.to_string())?;
        Ok(resp.batches)
    }
    #[cfg(not(target_os = "android"))]
    {
        Ok(Vec::new())
    }
}

#[tauri::command]
pub async fn take_shared_file(
    _app: tauri::AppHandle,
    batch_id: String,
    file_id: String,
) -> Result<SharedFilePayload, String> {
    #[cfg(target_os = "android")]
    {
        _app.state::<ShellBridge>()
            .0
            .run_mobile_plugin::<SharedFilePayload>(
                "takeSharedFile",
                serde_json::json!({
                    "batch_id": batch_id,
                    "file_id": file_id,
                }),
            )
            .map_err(|e| e.to_string())
    }
    #[cfg(not(target_os = "android"))]
    {
        let _ = (batch_id, file_id);
        Err("Inbound file sharing is only available on Android.".to_string())
    }
}

#[tauri::command]
pub async fn discard_shared_batch(_app: tauri::AppHandle, batch_id: String) -> Result<(), String> {
    #[cfg(target_os = "android")]
    {
        _app.state::<ShellBridge>()
            .0
            .run_mobile_plugin::<serde_json::Value>(
                "discardSharedBatch",
                serde_json::json!({ "batch_id": batch_id }),
            )
            .map(|_| ())
            .map_err(|e| e.to_string())
    }
    #[cfg(not(target_os = "android"))]
    {
        let _ = batch_id;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn external_url_validation_allows_only_http_and_https() {
        assert!(
            validate_external_url("https://github.com/GiggleLiu/cryochamber/issues/new").is_ok()
        );
        assert!(validate_external_url("http://example.com/path?q=1").is_ok());
        assert!(validate_external_url("javascript:alert(1)").is_err());
        assert!(validate_external_url("file:///etc/passwd").is_err());
        assert!(validate_external_url("intent://scan/#Intent;end").is_err());
        assert!(validate_external_url("data:text/html,hi").is_err());
        assert!(validate_external_url("not a url").is_err());
    }

    #[test]
    fn sanitize_download_filename_strips_paths_and_control_chars() {
        assert_eq!(sanitize_download_filename("report.pdf"), "report.pdf");
        assert_eq!(sanitize_download_filename("../../etc/passwd"), "passwd");
        assert_eq!(sanitize_download_filename("a\\b\\chart.png"), "chart.png");
        assert_eq!(sanitize_download_filename("..."), "download");
        assert_eq!(sanitize_download_filename("a\nb\0.txt"), "ab.txt");
    }

    #[test]
    fn sanitize_pdf_filename_enforces_pdf_extension_and_strips_traversal() {
        assert_eq!(sanitize_pdf_filename("report.pdf"), "report.pdf");
        assert_eq!(sanitize_pdf_filename("REPORT.PDF"), "REPORT.PDF");
        assert_eq!(
            sanitize_pdf_filename("../../evil.command"),
            "evil.command.pdf"
        );
        assert_eq!(sanitize_pdf_filename(".pdf"), "pdf.pdf");
        assert_eq!(sanitize_pdf_filename("..."), "download.pdf");
        assert_eq!(sanitize_pdf_filename("a\nb\0.apk"), "ab.apk.pdf");
        let long_name = "x".repeat(200);
        let sanitized = sanitize_pdf_filename(&long_name);
        assert!(sanitized.ends_with(".pdf"));
        assert_eq!(sanitized.len(), 180);
    }

    #[test]
    fn decode_verified_pdf_validates_magic_bytes_and_size() {
        use base64::engine::general_purpose::STANDARD;
        use base64::Engine;

        let valid = STANDARD.encode(b"%PDF-1.4\nbody");
        assert_eq!(decode_verified_pdf(&valid).unwrap(), b"%PDF-1.4\nbody");

        let html = STANDARD.encode(b"<html><script>alert(1)</script>");
        assert!(decode_verified_pdf(&html).is_err());

        let short = STANDARD.encode(b"%PDF");
        assert!(decode_verified_pdf(&short).is_err());

        assert!(decode_verified_pdf("").is_err());
        assert!(decode_verified_pdf("!!!not-base64!!!").is_err());

        let oversized = "A".repeat(MAX_DOWNLOAD_B64_LEN + 4);
        assert_eq!(
            decode_verified_pdf(&oversized).unwrap_err(),
            "File exceeds the 50 MiB download limit."
        );
    }

    #[test]
    fn write_cached_pdf_creates_isolated_file_and_prunes_stale_dirs() {
        let now_nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let temp_root =
            std::env::temp_dir().join(format!("cryo-pdf-test-{}-{now_nanos}", std::process::id()));
        std::fs::create_dir_all(&temp_root).unwrap();

        let path = write_cached_pdf(&temp_root, "review.pdf", b"%PDF-1.7\nhello").unwrap();
        assert!(path.exists());
        assert_eq!(
            path.file_name().and_then(|n| n.to_str()),
            Some("review.pdf")
        );
        assert_eq!(std::fs::read(&path).unwrap(), b"%PDF-1.7\nhello");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }

        let second = write_cached_pdf(&temp_root, "review.pdf", b"%PDF-1.7\nworld").unwrap();
        assert_ne!(path, second);
        assert_eq!(std::fs::read(&second).unwrap(), b"%PDF-1.7\nworld");

        let _ = std::fs::remove_dir_all(&temp_root);
    }

    #[test]
    fn validate_audio_device_id_accepts_valid_ids_and_rejects_bad_input() {
        assert_eq!(
            validate_audio_device_id("android:12").unwrap(),
            "android:12"
        );
        assert_eq!(validate_audio_device_id(" speaker ").unwrap(), "speaker");
        assert!(validate_audio_device_id("").is_err());
        assert!(validate_audio_device_id("   ").is_err());
        assert!(validate_audio_device_id("bad id").is_err());
        assert!(validate_audio_device_id("bad\nid").is_err());
        assert!(validate_audio_device_id("非ascii").is_err());
        assert!(validate_audio_device_id(&"a".repeat(129)).is_err());
        assert!(validate_audio_device_id(&"a".repeat(128)).is_ok());
    }

    #[test]
    fn audio_output_list_serializes_in_camel_case() {
        let list = AudioOutputList {
            supported: true,
            devices: vec![AudioOutputDevice {
                id: "android:7".to_string(),
                label: "AirPods".to_string(),
                kind: "bluetooth".to_string(),
            }],
            active_id: "android:7".to_string(),
            needs_bluetooth_permission: true,
        };
        let json = serde_json::to_value(&list).unwrap();
        assert_eq!(json["supported"], true);
        assert_eq!(json["activeId"], "android:7");
        assert_eq!(json["needsBluetoothPermission"], true);
        assert_eq!(json["devices"][0]["id"], "android:7");
        assert_eq!(json["devices"][0]["label"], "AirPods");
        assert_eq!(json["devices"][0]["kind"], "bluetooth");
        let parsed: AudioOutputList = serde_json::from_value(json).unwrap();
        assert_eq!(parsed, list);
    }
}
