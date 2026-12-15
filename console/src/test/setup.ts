import '@testing-library/jest-dom/vitest'
import { resetLanguage } from '../lib/i18n'

// JSDOM has no native dialog implementation. Real focus containment is
// checked in e2e/smoke.spec.ts; unit tests only need its open/close state.
HTMLDialogElement.prototype.showModal = function () { this.open = true }
HTMLDialogElement.prototype.close = function () { this.open = false }

// MessageBody imports the markdown renderer lazily. Loading it here keeps its
// first (heavy) transform out of an individual test's timeout budget.
await import('../lib/markdown')

// Node ≥ 22.4 defines an experimental global `localStorage` getter that returns
// undefined unless --localstorage-file is passed, which also makes vitest's
// jsdom environment skip populating `localStorage` from the jsdom window.
// Bind `globalThis.localStorage` to the active jsdom window's Storage,
// unconditionally and without reading the existing property (so Node's
// experimental getter never fires), then restore the original descriptor in
// afterAll so storage from a closed JSDOM instance cannot leak forward.
const originalLocalStorage = Object.getOwnPropertyDescriptor(globalThis, 'localStorage')
const jsdomWindow = (globalThis as { jsdom?: { window: Window } }).jsdom?.window
if (jsdomWindow) {
  Object.defineProperty(globalThis, 'localStorage', {
    value: jsdomWindow.localStorage,
    configurable: true,
  })
}

afterAll(() => {
  if (originalLocalStorage) {
    Object.defineProperty(globalThis, 'localStorage', originalLocalStorage)
  } else {
    delete (globalThis as { localStorage?: unknown }).localStorage
  }
})

afterEach(() => {
  localStorage.clear()
  resetLanguage()
})
