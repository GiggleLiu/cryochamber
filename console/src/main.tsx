import { StrictMode } from 'react'
import { createRoot } from 'react-dom/client'
import 'katex/dist/katex.min.css'
import './styles.css'
import App from './App'
import { applyStoredTheme } from './lib/theme'
import { applyStoredLanguage } from './lib/i18n'
import { wireUpdateFlow } from './lib/swUpdate'
import { isTauri } from './lib/env'
import { setAppRuntime } from './lib/appBoot'
import { makeTauriRuntime } from './lib/tauriRuntime'
import { useAppStore } from './store/appStore'
import { flushCachedState } from './store/cache'

// Before the first paint: a dark-mode user must never see a white flash,
// and the chosen/detected language is set on <html lang> immediately.
applyStoredTheme()
applyStoredLanguage()

// Track the visual viewport height so mobile virtual keyboards (especially on
// iOS Safari, where `100vh`/`100dvh` may not shrink while typing) keep the
// composer pinned right above the keyboard without pushing the topbar off.
function syncVisualViewport() {
  const vv = window.visualViewport
  const height = vv ? Math.round(vv.height) : window.innerHeight
  if (height > 0) {
    document.documentElement.style.setProperty('--vvh', `${height}px`)
  }
}
syncVisualViewport()
window.visualViewport?.addEventListener('resize', syncVisualViewport)
window.addEventListener('resize', syncVisualViewport)

// Inside the shell, app mode gets the store-backed hub list and the plugin
// transport. In a browser this is skipped entirely and nothing changes.
if (isTauri()) setAppRuntime(makeTauriRuntime())

createRoot(document.getElementById('root')!).render(
  <StrictMode>
    <App />
  </StrictMode>,
)

// The last chance to persist: on mobile a hidden page is often never unloaded,
// and `pagehide` is the only event that reliably fires before it is frozen.
window.addEventListener('pagehide', flushCachedState)

// Browser only. Inside the shell the console *is* the bundle on disk, replaced
// wholesale by an app update — a worker caching it would keep serving the old
// one afterwards, and there is no server to fetch a new `sw.js` from anyway.
if (import.meta.env.PROD && !isTauri() && 'serviceWorker' in navigator) {
  navigator.serviceWorker
    .register('/sw.js')
    .then((reg) => wireUpdateFlow(reg, () => useAppStore.getState().setUpdateAvailable(true)))
    .catch(() => {
      // A failed registration only costs offline support; the app still runs.
    })
}
