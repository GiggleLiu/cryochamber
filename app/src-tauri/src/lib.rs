mod call_monitor;
mod credentials;
mod macos_tray;
mod pinned;
mod probe;
mod shell;

use std::sync::Mutex;

#[cfg(any(target_os = "macos", target_os = "ios", target_os = "android"))]
use tauri::{Emitter, Manager};

#[derive(Default)]
struct OpenedUrls(Mutex<Vec<String>>);

#[tauri::command]
fn take_opened_urls(urls: tauri::State<'_, OpenedUrls>) -> Vec<String> {
    std::mem::take(&mut *urls.0.lock().unwrap_or_else(|e| e.into_inner()))
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let builder = tauri::Builder::default()
        .plugin(credentials::init())
        .plugin(shell::init())
        .plugin(tauri_plugin_http::init())
        .plugin(tauri_plugin_store::Builder::default().build())
        // The live event streams and voice WebSocket sessions, so a cancel or
        // send from the console can find the connection it means.
        .manage(pinned::SseStreams::default())
        .manage(pinned::PinnedWsSessions::default())
        .manage(call_monitor::BackgroundCallMonitor::default())
        .manage(OpenedUrls::default());

    #[cfg(target_os = "macos")]
    let builder = builder
        .manage(macos_tray::MacosLifecycleState::default())
        .manage(macos_tray::MacosRingState::default())
        .setup(|app| {
            macos_tray::setup_tray(app.handle())?;
            Ok(())
        });

    builder
        .invoke_handler(tauri::generate_handler![
            take_opened_urls,
            credentials::load_credentials,
            credentials::save_credentials,
            shell::open_external_url,
            shell::save_or_share_file,
            shell::open_pdf_file,
            shell::minimize_app,
            shell::drain_pending_call_actions,
            shell::ack_call_action,
            shell::drain_pending_shared_items,
            shell::take_shared_file,
            shell::discard_shared_batch,
            shell::open_notification_settings,
            shell::prepare_call_audio,
            shell::list_audio_outputs,
            shell::set_audio_output,
            shell::reset_audio_output,
            call_monitor::configure_background_monitor,
            call_monitor::get_background_monitor_status,
            call_monitor::cancel_call_notification,
            call_monitor::trigger_test_ring_notification,
            probe::probe_hub,
            pinned::http::pinned_fetch,
            pinned::sse::pinned_sse,
            pinned::sse::native_sse,
            pinned::sse::pinned_sse_cancel,
            pinned::ws::pinned_ws_connect,
            pinned::ws::pinned_ws_send_bin,
            pinned::ws::pinned_ws_send_text,
            pinned::ws::pinned_ws_close
        ])
        .build(tauri::generate_context!())
        .expect("error while building cryochamber app")
        .run(|_app, _event| {
            #[cfg(any(target_os = "macos", target_os = "ios", target_os = "android"))]
            if let tauri::RunEvent::Opened { urls } = &_event {
                let urls = urls.iter().map(|url| url.to_string()).collect::<Vec<_>>();
                _app.state::<OpenedUrls>()
                    .0
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .extend(urls.clone());
                let _ = _app.emit("open-urls", urls);
                #[cfg(target_os = "macos")]
                macos_tray::show_main_window(_app);
            }

            #[cfg(target_os = "macos")]
            match &_event {
                tauri::RunEvent::Reopen { .. } => {
                    macos_tray::show_main_window(_app);
                }
                tauri::RunEvent::ExitRequested { .. } | tauri::RunEvent::Exit => {
                    _app.state::<macos_tray::MacosLifecycleState>()
                        .mark_quitting();
                    _app.state::<call_monitor::BackgroundCallMonitor>()
                        .shutdown();
                    _app.state::<macos_tray::MacosRingState>().stop();
                }
                _ => {}
            }
        });
}
