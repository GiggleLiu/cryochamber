import { describe, it, expect, afterEach } from 'vitest'
import { isTauri, isAndroidTauri, isMacosTauri, supportsNativeBgRing } from './env'

declare global {
  interface Window {
    __TAURI_INTERNALS__?: unknown
  }
}

const originalUa = navigator.userAgent

function setUserAgent(ua: string) {
  Object.defineProperty(navigator, 'userAgent', { value: ua, configurable: true })
}

afterEach(() => {
  delete window.__TAURI_INTERNALS__
  setUserAgent(originalUa)
})

describe('isTauri', () => {
  it('is false in a plain browser', () => {
    expect(isTauri()).toBe(false)
    expect(supportsNativeBgRing()).toBe(false)
  })

  it('is true when the Tauri runtime injected its internals', () => {
    window.__TAURI_INTERNALS__ = {}
    expect(isTauri()).toBe(true)
  })

  it('distinguishes macOS and Android Tauri shells for native background ringing', () => {
    window.__TAURI_INTERNALS__ = {}

    setUserAgent(
      'Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko)',
    )
    expect(isMacosTauri()).toBe(true)
    expect(isAndroidTauri()).toBe(false)
    expect(supportsNativeBgRing()).toBe(true)

    setUserAgent('Mozilla/5.0 (Linux; Android 14; Pixel 8) AppleWebKit/537.36')
    expect(isMacosTauri()).toBe(false)
    expect(isAndroidTauri()).toBe(true)
    expect(supportsNativeBgRing()).toBe(true)

    setUserAgent('Mozilla/5.0 (iPhone; CPU iPhone OS 18_0 like Mac OS X) AppleWebKit/605.1.15')
    expect(isMacosTauri()).toBe(false)
    expect(isAndroidTauri()).toBe(false)
    expect(supportsNativeBgRing()).toBe(false)
  })
})
