/** True when this bundle is running inside the Tauri shell (the "app").
 * The shell injects `__TAURI_INTERNALS__` before any script runs, so this is
 * stable from the first render. Everything multi-hub is gated on it; in a
 * browser the console stays the single-hub app the hub served. */
export function isTauri(): boolean {
  return typeof window !== 'undefined' && '__TAURI_INTERNALS__' in window
}

/** True when running inside the Android Tauri shell (where `blob:` anchor
 * downloads are dropped by Android WebView and must route through `FileProvider`). */
export function isAndroidTauri(): boolean {
  return isTauri() && typeof navigator !== 'undefined' && /Android/i.test(navigator.userAgent)
}

/** True when running inside the macOS desktop Tauri shell (WKWebView on macOS). */
export function isMacosTauri(): boolean {
  if (!isTauri() || typeof navigator === 'undefined') return false
  const ua = navigator.userAgent || ''
  return /Macintosh|Mac OS X/i.test(ua) && !/iPhone|iPad|iPod|Android/i.test(ua)
}

/** True when the native shell supports the Rust background SSE call monitor
 * (Android foreground service or macOS menu bar tray + native ringtone). */
export function supportsNativeBgRing(): boolean {
  return isAndroidTauri() || isMacosTauri()
}
