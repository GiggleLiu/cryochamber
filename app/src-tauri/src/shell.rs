//! Native shell helpers: opening external URLs in the OS browser, saving or
//! sharing downloaded blobs on Android via `FileProvider`, and minimizing the
//! Android activity when Back is pressed on the root screen.

#[cfg(target_os = "android")]
use tauri::Manager;

#[cfg(target_os = "android")]
struct ShellBridge(tauri::plugin::PluginHandle<tauri::Wry>);

/// Maximum decoded size accepted by `save_or_share_file` (50 MiB).
const MAX_DOWNLOAD_BYTES: usize = 50 * 1024 * 1024;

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
}

/// Start or stop the native Android foreground call-monitor service.
/// No-op on non-Android platforms.
pub fn set_android_background_monitor(
    _app: &tauri::AppHandle,
    _enabled: bool,
) -> Result<(), String> {
    #[cfg(target_os = "android")]
    {
        _app.state::<ShellBridge>()
            .0
            .run_mobile_plugin::<serde_json::Value>(
                "setBackgroundMonitor",
                serde_json::json!({ "enabled": _enabled }),
            )
            .map(|_| ())
            .map_err(|e| e.to_string())
    }
    #[cfg(not(target_os = "android"))]
    {
        Ok(())
    }
}

/// Post a native Android high-priority incoming-call notification with ringtone
/// and lock-screen full-screen intent. No-op on non-Android platforms.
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
        Ok(())
    }
}

/// Cancel an active native Android incoming-call notification and stop its
/// ringtone immediately. No-op on non-Android platforms.
pub fn cancel_android_call_notification(
    _app: &tauri::AppHandle,
    _request_id: &str,
) -> Result<(), String> {
    #[cfg(target_os = "android")]
    {
        _app.state::<ShellBridge>()
            .0
            .run_mobile_plugin::<serde_json::Value>(
                "cancelCallNotification",
                serde_json::json!({ "request_id": _request_id }),
            )
            .map(|_| ())
            .map_err(|e| e.to_string())
    }
    #[cfg(not(target_os = "android"))]
    {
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
}
