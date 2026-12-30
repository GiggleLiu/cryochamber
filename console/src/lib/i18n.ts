import { useCallback, useSyncExternalStore } from 'react'
import { en, zh, type MessageKey } from './messages'

export type { MessageKey }

export const LANGUAGE_KEY = 'agent-console.language'

/** `''` means follow the OS / browser language (auto-detected). */
export type LanguagePref = '' | 'en' | 'zh'
export type Locale = 'en' | 'zh'

const CATALOGS: Record<Locale, Record<MessageKey, string>> = { en, zh }

function isLanguagePref(value: string | null): value is LanguagePref {
  return value === 'en' || value === 'zh'
}

export function readLanguagePref(): LanguagePref {
  try {
    const raw = localStorage.getItem(LANGUAGE_KEY)
    return isLanguagePref(raw) ? raw : ''
  } catch {
    return ''
  }
}

/** Pick the first supported locale from the browser/OS preference list. */
export function resolveLocale(pref: LanguagePref, langs?: readonly string[]): Locale {
  if (pref === 'en' || pref === 'zh') return pref
  const candidates =
    langs ??
    (typeof navigator !== 'undefined'
      ? navigator.languages && navigator.languages.length > 0
        ? navigator.languages
        : navigator.language
          ? [navigator.language]
          : []
      : [])
  for (const tag of candidates) {
    const lower = tag.trim().toLowerCase()
    if (lower === 'zh' || lower.startsWith('zh-')) return 'zh'
    if (lower === 'en' || lower.startsWith('en-')) return 'en'
  }
  return 'en'
}

interface Snapshot {
  pref: LanguagePref
  locale: Locale
}

let snapshot: Snapshot = {
  pref: '',
  locale: resolveLocale(''),
}

const listeners = new Set<() => void>()

function emit() {
  for (const listener of listeners) listener()
}

function syncDocumentLang(locale: Locale): void {
  if (typeof document === 'undefined' || !document.documentElement) return
  document.documentElement.lang = locale === 'zh' ? 'zh-CN' : 'en'
}

function updateSnapshot(pref: LanguagePref): void {
  const locale = resolveLocale(pref)
  syncDocumentLang(locale)
  if (snapshot.pref === pref && snapshot.locale === locale) return
  snapshot = { pref, locale }
  emit()
}

export function applyLanguage(pref: LanguagePref): void {
  try {
    if (pref) localStorage.setItem(LANGUAGE_KEY, pref)
    else localStorage.removeItem(LANGUAGE_KEY)
  } catch {
    /* storage unavailable: preference still applies for this session */
  }
  updateSnapshot(pref)
}

export function applyStoredLanguage(): void {
  updateSnapshot(readLanguagePref())
}

/** Reset in-memory state from current storage + navigator (used in tests). */
export function resetLanguage(): void {
  updateSnapshot(readLanguagePref())
}

if (typeof window !== 'undefined' && typeof window.addEventListener === 'function') {
  window.addEventListener('languagechange', () => {
    if (snapshot.pref === '') updateSnapshot('')
  })
}

function subscribe(listener: () => void): () => void {
  listeners.add(listener)
  return () => {
    listeners.delete(listener)
  }
}

export function getLocale(): Locale {
  return snapshot.locale
}

export function getLanguagePref(): LanguagePref {
  return snapshot.pref
}

export function useLocale(): Locale {
  return useSyncExternalStore(
    subscribe,
    () => snapshot.locale,
    () => 'en',
  )
}

export function useLanguagePref(): LanguagePref {
  return useSyncExternalStore(
    subscribe,
    () => snapshot.pref,
    () => '',
  )
}

export function t(
  key: MessageKey,
  vars?: Record<string, string | number>,
  locale: Locale = snapshot.locale,
): string {
  const template = CATALOGS[locale][key]
  if (!vars) return template
  return template.replace(/\{([a-zA-Z0-9_]+)\}/g, (match, name: string) =>
    Object.prototype.hasOwnProperty.call(vars, name) ? String(vars[name]) : match,
  )
}

export function useI18n() {
  const locale = useLocale()
  const translate = useCallback(
    (key: MessageKey, vars?: Record<string, string | number>) => t(key, vars, locale),
    [locale],
  )
  return { locale, t: translate, setLanguage: applyLanguage }
}

/** Language-independent UI status/error message stored in React state so
 * switching language re-renders active alerts/toasts immediately. */
export type UiMessage =
  | { key: MessageKey; vars?: Record<string, string | number> }
  | { raw: string }

const KNOWN_NOTICES = new Map<string, MessageKey>([
  // Store / auth / boot notices
  ['This invite link is no longer valid.', 'notice.invalidInvite'],
  ['This invite link is not valid.', 'notice.malformedInvite'],
  ['Your session is no longer valid — please sign in again.', 'notice.sessionInvalid'],
  ['You no longer have access to this chamber.', 'notice.accessRevoked'],
  ['The hub rejected this token', 'notice.rejectedToken'],
  ['End your current voice call before starting another.', 'notice.callAlreadyActive'],
  [
    'Could not read this device’s saved hubs. Adding a hub here replaces the saved list.',
    'notice.hubLoadError',
  ],
  [
    'This hub runs in open mode (no authentication), so invite links cannot work. Restart it with `cryohub start` — bearer auth is the default — to enable sharing.',
    'notice.openMode',
  ],
  ['Unarchive the chamber before launching it', 'controls.unarchiveFirst'],
  ['Stop the chamber before archiving it', 'controls.stopBeforeArchive'],

  // Console-generated hubClient errors
  ['Invalid response from hub', 'api.invalidResponse'],
  ['Request refused', 'api.requestRefused'],
  ['Refusing to send credentials to a foreign origin', 'api.foreignOrigin'],
  ['Chamber was created but the hub did not report its id', 'api.missingChamberId'],
  ['The hub did not return an invite token', 'api.missingInviteToken'],

  // Native credential store errors (tauriRuntime.ts)
  ['Invalid native credential record', 'native.invalidCredentialRecord'],
  [
    'Native credential verification failed; previous hub settings were preserved',
    'native.credentialVerifyFailed',
  ],
  [
    'A saved hub token is unavailable in device storage. Restore credential access before continuing.',
    'native.savedTokenUnavailable',
  ],

  // Voice session phase details, tool labels, warnings & client-side errors
  ['Connecting to voice room…', 'voice.connectingRoom'],
  ['Starting voice session…', 'voice.startingSession'],
  ['Loading project context…', 'voice.loadingContext'],
  ['Switching voice agent…', 'voice.switchingAgent'],
  ['Saving call summary…', 'call.phase.ending'],
  ['Reading project file…', 'voice.tool.readingFile'],
  ['Searching project…', 'voice.tool.searchingProject'],
  ['Browsing project files…', 'voice.tool.browsingFiles'],
  ['Checking room context…', 'voice.tool.checkingContext'],
  ['Searching web…', 'voice.tool.searchingWeb'],
  ['Preparing visual card…', 'voice.tool.preparingCard'],
  ['Adding TODO…', 'voice.tool.addingTodo'],
  ['Handing task to chamber agent…', 'voice.tool.delegating'],
  ['1 minute remaining on this call.', 'voice.warn.oneMinLeft'],
  ['Call duration limit reached; wrapping up.', 'voice.warn.durationLimit'],
  ['Note limit reached for this call.', 'voice.warn.noteLimit'],
  ['Tap Connect to enable microphone and speaker audio.', 'call.tapToConnectDetail'],
  ['Voice call canceled before connecting.', 'voice.canceled'],
  ['Timed out connecting to voice room.', 'voice.connectTimeout'],
  ['Voice WebSocket connection failed.', 'voice.wsFailed'],
  [
    'Microphone access requires HTTPS on mobile browsers. Open this hub over HTTPS (or use the Cryochamber app).',
    'voice.micRequiresHttps',
  ],
  ['Microphone is not supported in this browser.', 'voice.micUnsupported'],
  [
    'Microphone permission was denied. Enable Microphone for Cryochamber in Android Settings → Apps → Cryochamber → Permissions, then try again.',
    'voice.micDeniedAndroid',
  ],
  [
    'Microphone permission was denied. Tap the address bar settings icon (aA) → Website Settings → Microphone → Allow, then try again.',
    'voice.micDeniedIos',
  ],
  [
    'Microphone permission was denied. Allow microphone access for this site in your browser settings, then try again.',
    'voice.micDeniedBrowser',
  ],

  // Web Push & native background call monitor errors / warnings
  ['Service Worker is not available in this browser.', 'push.swUnavailable'],
  ['Service Worker did not become ready. Reload and try again.', 'push.swTimeout'],
  [
    'On iPhone, tap Share → Add to Home Screen first, then open Cryochamber from your Home Screen to enable background calls.',
    'push.iosNeedsPwa',
  ],
  ['This browser does not support background Web Push notifications.', 'push.unsupported'],
  [
    'Notification permission was denied. Enable notifications in your browser settings.',
    'push.denied',
  ],
  ['Browser returned an incomplete push subscription.', 'push.incompleteSub'],
  [
    'Native background call notifications are only available on Android and macOS.',
    'settings.bgRingUnsupported',
  ],
  [
    'Native background call ringing is only available on Android and macOS.',
    'settings.bgRingUnsupported',
  ],
  [
    'Notifications are disabled for Cryochamber in Android settings.',
    'settings.androidNotifDisabled',
  ],
  [
    'The "Incoming agent calls" notification channel is disabled in Android settings.',
    'settings.androidChannelDisabled',
  ],
  [
    'Android blocked starting the background listener service. Reopen Cryochamber to retry.',
    'settings.androidFgsBlocked',
  ],
  [
    'Full-screen lock-screen alerts are disabled in Android settings; calls will ring as heads-up notifications.',
    'settings.androidFullscreenDisabled',
  ],
])

const DYNAMIC_NOTICE_PATTERNS: Array<{
  re: RegExp
  render: (m: RegExpExecArray, locale: Locale) => string
}> = [
  {
    re: /^Could not access microphone: (.+)$/,
    render: (m, locale) => t('voice.micAccessError', { detail: m[1] }, locale),
  },
  {
    re: /^Voice WebSocket blocked by page CSP \((.+)\) — reload the page to update\.$/,
    render: (m, locale) => t('voice.wsCspBlocked', { directive: m[1] }, locale),
  },
  {
    re: /^Voice WebSocket blocked by browser \((.+)\)\.$/,
    render: (m, locale) => t('voice.wsBrowserBlocked', { detail: m[1] }, locale),
  },
  {
    re: /^Voice WebSocket connection failed(?: \(code (\d+)\))?(?:: (.+))?\.$/,
    render: (m, locale) => {
      const code = m[1]
      const reason = m[2]
      if (code && reason) return t('voice.wsFailedCodeReason', { code, reason }, locale)
      if (code) return t('voice.wsFailedCode', { code }, locale)
      if (reason) return t('voice.wsFailedReason', { reason }, locale)
      return t('voice.wsFailed', undefined, locale)
    },
  },
  {
    re: /^Monitoring up to (\d+) hubs; (\d+) additional hub\(s\) excluded\.$/,
    render: (m, locale) =>
      t('settings.bgRingExcludedHubs', { max: m[1], excluded: m[2] }, locale),
  },
  {
    re: /^Chamber was created but could not start: (.+)$/,
    render: (m, locale) => t('newChamber.startErrorNotice', { error: m[1] }, locale),
  },
  {
    re: /^Reading (.+)…$/s,
    render: (m, locale) => t('voice.tool.readingPath', { path: m[1] }, locale),
  },
  {
    re: /^Searching web: "(.+)"…$/s,
    render: (m, locale) => t('voice.tool.searchingWebQuery', { query: m[1] }, locale),
  },
  {
    re: /^Searching "(.+)"…$/s,
    render: (m, locale) => t('voice.tool.searchingQuery', { query: m[1] }, locale),
  },
  {
    re: /^Running (.+)…$/s,
    render: (m, locale) => t('voice.tool.running', { tool: m[1] }, locale),
  },
]

/** Localize known built-in store/error sentinel strings while preserving
 * dynamic server-supplied messages verbatim. */
export function translateKnownNotice(
  message: string | null | undefined,
  locale: Locale = snapshot.locale,
): string | null {
  if (!message) return null
  const key = KNOWN_NOTICES.get(message)
  if (key) return t(key, undefined, locale)
  for (const rule of DYNAMIC_NOTICE_PATTERNS) {
    const match = rule.re.exec(message)
    if (match) return rule.render(match, locale)
  }
  return message
}

/** Render a stored `UiMessage` in the active locale. */
export function renderUiMessage(
  msg: UiMessage | null | undefined,
  locale: Locale = snapshot.locale,
): string | null {
  if (!msg) return null
  if ('key' in msg) return t(msg.key, msg.vars, locale)
  return translateKnownNotice(msg.raw, locale)
}
