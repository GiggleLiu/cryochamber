//! macOS menu bar tray icon, stay-resident window lifecycle, and native
//! incoming-call alerts (Notification Center banner, bounded system ringtone,
//! Dock bounce, and bring-to-front).
//!
//! Pure formatting/sanitization helpers compile on every target so they are
//! exercised by `cargo test` everywhere; AppKit / TrayIcon runtime hooks are
//! gated on `#[cfg(target_os = "macos")]`.

use crate::shell::CallNotificationPayload;

#[cfg(target_os = "macos")]
use std::sync::{
    atomic::{AtomicBool, AtomicU64, Ordering},
    Arc, Mutex,
};
#[cfg(target_os = "macos")]
use std::time::{Duration, Instant};

#[cfg(target_os = "macos")]
use tauri::{
    menu::{Menu, MenuItem, PredefinedMenuItem},
    tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
    AppHandle, Manager, UserAttentionType, WindowEvent,
};

#[allow(dead_code)]
pub const TRAY_ID: &str = "cryochamber-tray";
#[allow(dead_code)]
pub const TRAY_DEFAULT_TOOLTIP: &str = "Cryochamber";
#[allow(dead_code)]
pub const TRAY_RINGING_TITLE: &str = " ● Call";
#[cfg(target_os = "macos")]
const MACOS_RING_SOUND: &str = "/System/Library/Sounds/Glass.aiff";
#[cfg(target_os = "macos")]
const MAX_MACOS_RING_TIMEOUT_MS: u64 = 90_000;
#[cfg(target_os = "macos")]
const MIN_MACOS_RING_TIMEOUT_MS: u64 = 3_000;

/// Collapse control characters and whitespace to single spaces and truncate
/// safely on Unicode scalar boundaries.
pub fn sanitize_single_line(raw: &str, max_chars: usize) -> String {
    let mut out = String::new();
    let mut pending_space = false;
    let mut count = 0usize;
    for ch in raw.chars() {
        let mapped = if ch.is_control() || ch.is_whitespace() {
            ' '
        } else {
            ch
        };
        if mapped == ' ' {
            if !out.is_empty() {
                pending_space = true;
            }
            continue;
        }
        if pending_space {
            if count + 1 >= max_chars {
                break;
            }
            out.push(' ');
            count += 1;
            pending_space = false;
        }
        if count >= max_chars {
            break;
        }
        out.push(mapped);
        count += 1;
    }
    out
}

/// Build `(title, subtitle, body)` arguments for macOS Notification Center.
/// All values are passed via `osascript` `argv` (never interpolated into source).
pub fn build_notification_args(payload: &CallNotificationPayload) -> (String, String, String) {
    let title = if payload.urgency.eq_ignore_ascii_case("urgent") {
        "Urgent — Cryochamber".to_string()
    } else {
        "Cryochamber".to_string()
    };
    let chamber = sanitize_single_line(&payload.chamber_name, 80);
    let subtitle = if chamber.is_empty() {
        "Agent call".to_string()
    } else {
        chamber
    };
    let subject = sanitize_single_line(&payload.subject, 120);
    let brief = sanitize_single_line(&payload.brief, 180);
    let body = match (subject.is_empty(), brief.is_empty()) {
        (false, false) if brief != subject => {
            sanitize_single_line(&format!("{subject} — {brief}"), 180)
        }
        (false, _) => subject,
        (true, false) => brief,
        (true, true) => "Incoming agent call".to_string(),
    };
    (title, subtitle, body)
}

/// Compact single-line tooltip shown while hovering the menu bar icon during an
/// active call ring.
pub fn format_ring_tooltip(chamber_name: &str, subject: &str) -> String {
    let chamber = sanitize_single_line(chamber_name, 48);
    let subject = sanitize_single_line(subject, 72);
    match (chamber.is_empty(), subject.is_empty()) {
        (false, false) => format!("Incoming call: {chamber} — {subject}"),
        (false, true) => format!("Incoming call: {chamber}"),
        (true, false) => format!("Incoming call: {subject}"),
        (true, true) => "Incoming agent call".to_string(),
    }
}

/// Tracks whether the macOS app is explicitly quitting (Cmd+Q or Tray → Quit)
/// vs. closing the main window to stay resident in the menu bar.
#[cfg(target_os = "macos")]
#[derive(Default)]
pub struct MacosLifecycleState {
    allow_quit: AtomicBool,
}

#[cfg(target_os = "macos")]
impl MacosLifecycleState {
    pub fn mark_quitting(&self) {
        self.allow_quit.store(true, Ordering::Release);
    }

    pub fn is_quitting(&self) -> bool {
        self.allow_quit.load(Ordering::Acquire)
    }
}

/// Coordinates the bounded macOS ringtone playback loop so answering, declining,
/// cancellation, or app exit stops audio immediately with zero leaked processes.
#[cfg(target_os = "macos")]
#[derive(Default)]
pub struct MacosRingState {
    generation: Arc<AtomicU64>,
    active_child: Arc<Mutex<Option<std::process::Child>>>,
}

#[cfg(target_os = "macos")]
impl MacosRingState {
    fn bump_and_kill(&self) -> u64 {
        let next = self.generation.fetch_add(1, Ordering::AcqRel) + 1;
        if let Ok(mut guard) = self.active_child.lock() {
            if let Some(mut child) = guard.take() {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
        next
    }

    pub fn stop(&self) {
        let _ = self.bump_and_kill();
    }
}

/// Unhide, unminimize, and focus the primary Cryochamber window.
#[cfg(target_os = "macos")]
pub fn show_main_window(app: &AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.unminimize();
        let _ = window.show();
        let _ = window.set_focus();
    }
}

/// Set up the macOS menu bar icon and close-to-tray behavior on the main window.
#[cfg(target_os = "macos")]
pub fn setup_tray(app: &AppHandle) -> tauri::Result<()> {
    let show_item = MenuItem::with_id(app, "show", "Show Cryochamber", true, None::<&str>)?;
    let sep = PredefinedMenuItem::separator(app)?;
    let quit_item = MenuItem::with_id(app, "quit", "Quit Cryochamber", true, Some("CmdOrCtrl+Q"))?;
    let menu = Menu::with_items(app, &[&show_item, &sep, &quit_item])?;

    let mut builder = TrayIconBuilder::with_id(TRAY_ID)
        .menu(&menu)
        .tooltip(TRAY_DEFAULT_TOOLTIP)
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| match event.id().as_ref() {
            "show" => show_main_window(app),
            "quit" => {
                app.state::<MacosLifecycleState>().mark_quitting();
                app.state::<MacosRingState>().stop();
                app.exit(0);
            }
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                show_main_window(tray.app_handle());
            }
        });

    if let Some(icon) = app.default_window_icon().cloned() {
        builder = builder.icon(icon);
    }

    let _tray = builder.build(app)?;

    if let Some(window) = app.get_webview_window("main") {
        let app_handle = app.clone();
        let win_clone = window.clone();
        window.on_window_event(move |event| {
            if let WindowEvent::CloseRequested { api, .. } = event {
                if !app_handle.state::<MacosLifecycleState>().is_quitting() {
                    api.prevent_close();
                    let _ = win_clone.hide();
                }
            }
        });
    }

    Ok(())
}

/// Update menu bar tray indicator and Dock attention state while ringing.
#[cfg(target_os = "macos")]
fn set_tray_ringing(app: &AppHandle, tooltip: Option<&str>) {
    if let Some(tray) = app.tray_by_id(TRAY_ID) {
        if let Some(tip) = tooltip {
            let _ = tray.set_title(Some(TRAY_RINGING_TITLE));
            let _ = tray.set_tooltip(Some(tip));
        } else {
            let _ = tray.set_title(None::<&str>);
            let _ = tray.set_tooltip(Some(TRAY_DEFAULT_TOOLTIP));
        }
    }
    if let Some(window) = app.get_webview_window("main") {
        if tooltip.is_some() {
            let _ = window.request_user_attention(Some(UserAttentionType::Critical));
        } else {
            let _ = window.request_user_attention(None);
        }
    }
}

/// Trigger macOS incoming-call alert: update menu bar tray, bring window to
/// front with Dock bounce, post Notification Center banner via safe `osascript`
/// argv, and start a bounded cancellable `afplay` ringtone chime.
#[cfg(target_os = "macos")]
pub fn show_macos_call_notification(
    app: &AppHandle,
    payload: &CallNotificationPayload,
) -> Result<(), String> {
    let tooltip = format_ring_tooltip(&payload.chamber_name, &payload.subject);
    set_tray_ringing(app, Some(&tooltip));
    show_main_window(app);

    let (title, subtitle, body) = build_notification_args(payload);
    std::thread::spawn(move || {
        let _ = std::process::Command::new("/usr/bin/osascript")
            .arg("-e")
            .arg("on run argv")
            .arg("-e")
            .arg("display notification (item 3 of argv) with title (item 1 of argv) subtitle (item 2 of argv)")
            .arg("-e")
            .arg("end run")
            .arg("--")
            .arg(&title)
            .arg(&subtitle)
            .arg(&body)
            .status();
    });

    let ring_state = app.state::<MacosRingState>();
    let my_gen = ring_state.bump_and_kill();
    let gen_ref = Arc::clone(&ring_state.generation);
    let child_ref = Arc::clone(&ring_state.active_child);
    let app_clone = app.clone();
    let timeout_ms = payload
        .timeout_ms
        .clamp(MIN_MACOS_RING_TIMEOUT_MS, MAX_MACOS_RING_TIMEOUT_MS);

    std::thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_millis(timeout_ms);
        while Instant::now() < deadline && gen_ref.load(Ordering::Acquire) == my_gen {
            let spawned = std::process::Command::new("/usr/bin/afplay")
                .arg(MACOS_RING_SOUND)
                .spawn();
            if let Ok(child) = spawned {
                if let Ok(mut guard) = child_ref.lock() {
                    if gen_ref.load(Ordering::Acquire) != my_gen {
                        let mut c = child;
                        let _ = c.kill();
                        let _ = c.wait();
                        break;
                    }
                    *guard = Some(child);
                }
                // Poll briefly so cancel stops audio promptly instead of waiting
                // for the full sound clip or sleep interval.
                loop {
                    if gen_ref.load(Ordering::Acquire) != my_gen || Instant::now() >= deadline {
                        if let Ok(mut guard) = child_ref.lock() {
                            if let Some(mut c) = guard.take() {
                                let _ = c.kill();
                                let _ = c.wait();
                            }
                        }
                        break;
                    }
                    let done = if let Ok(mut guard) = child_ref.lock() {
                        match guard.as_mut() {
                            Some(c) => match c.try_wait() {
                                Ok(Some(_)) => {
                                    let _ = guard.take();
                                    true
                                }
                                Ok(None) => false,
                                Err(_) => {
                                    let _ = guard.take();
                                    true
                                }
                            },
                            None => true,
                        }
                    } else {
                        true
                    };
                    if done {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(120));
                }
            }
            // Pause ~2.2s between chimes while staying responsive to cancellation.
            let next_chime = Instant::now() + Duration::from_millis(2200);
            while Instant::now() < next_chime && Instant::now() < deadline {
                if gen_ref.load(Ordering::Acquire) != my_gen {
                    break;
                }
                std::thread::sleep(Duration::from_millis(150));
            }
        }
        // Only clear tray/attention if no newer ring has taken over.
        if gen_ref.load(Ordering::Acquire) == my_gen {
            set_tray_ringing(&app_clone, None);
        }
    });

    Ok(())
}

/// Immediately stop macOS ringtone playback, reset tray indicator, and clear
/// Dock bounce.
#[cfg(target_os = "macos")]
pub fn cancel_macos_call_notification(app: &AppHandle) -> Result<(), String> {
    app.state::<MacosRingState>().stop();
    set_tray_ringing(app, None);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_payload() -> CallNotificationPayload {
        CallNotificationPayload {
            hub_id: "hub-1".into(),
            chamber_id: "fugu".into(),
            chamber_name: "Fugu\n\"Research\"".into(),
            request_id: "req-1".into(),
            subject: "Approve\tdeploy \"v0.4\"?".into(),
            brief: "Tests passed;\nready to tag.".into(),
            urgency: "normal".into(),
            timeout_ms: 90_000,
        }
    }

    #[test]
    fn sanitize_single_line_collapses_control_chars_and_respects_unicode_bounds() {
        assert_eq!(
            sanitize_single_line("  hello\r\n\tworld  ", 64),
            "hello world"
        );
        assert_eq!(
            sanitize_single_line("量子计算架构讨论🚀完成", 5),
            "量子计算架"
        );
        assert_eq!(sanitize_single_line("\n\t  ", 20), "");
    }

    #[test]
    fn build_notification_args_formats_normal_and_urgent_safely() {
        let p = sample_payload();
        let (title, subtitle, body) = build_notification_args(&p);
        assert_eq!(title, "Cryochamber");
        assert_eq!(subtitle, "Fugu \"Research\"");
        assert_eq!(
            body,
            "Approve deploy \"v0.4\"? — Tests passed; ready to tag."
        );
        assert!(!subtitle.contains('\n'));
        assert!(!body.contains('\n'));

        let mut urgent = p;
        urgent.urgency = "urgent".into();
        urgent.brief = urgent.subject.clone();
        let (title, _, body) = build_notification_args(&urgent);
        assert_eq!(title, "Urgent — Cryochamber");
        assert_eq!(body, "Approve deploy \"v0.4\"?");
    }

    #[test]
    fn format_ring_tooltip_handles_missing_fields() {
        assert_eq!(
            format_ring_tooltip("fugu", "Need review"),
            "Incoming call: fugu — Need review"
        );
        assert_eq!(format_ring_tooltip("fugu", ""), "Incoming call: fugu");
        assert_eq!(
            format_ring_tooltip("", "Need review"),
            "Incoming call: Need review"
        );
        assert_eq!(format_ring_tooltip("", ""), "Incoming agent call");
    }
}
