export const THEME_KEY = 'agent-console.theme'

/** `''` means "follow the system", which is the default and is expressed by the
 * absence of a `data-theme` attribute — the stylesheet's media query then wins. */
export type Theme = 'light' | 'dark' | ''

function isTheme(value: string | null): value is Theme {
  return value === 'light' || value === 'dark'
}

export function readTheme(): Theme {
  try {
    const raw = localStorage.getItem(THEME_KEY)
    return isTheme(raw) ? raw : ''
  } catch {
    return ''
  }
}

const THEME_COLOR_LIGHT = '#f5f5f6'
const THEME_COLOR_DARK = '#0f0f10'

function syncThemeColorMeta(theme: Theme): void {
  if (typeof document === 'undefined' || !document.head) return
  const metas = Array.from(document.head.querySelectorAll<HTMLMetaElement>('meta[name="theme-color"]'))
  if (theme === 'light' || theme === 'dark') {
    const color = theme === 'dark' ? THEME_COLOR_DARK : THEME_COLOR_LIGHT
    const [primary, ...rest] = metas
    for (const extra of rest) extra.remove()
    const tag = primary ?? document.createElement('meta')
    tag.name = 'theme-color'
    tag.removeAttribute('media')
    tag.content = color
    if (!primary) document.head.appendChild(tag)
    return
  }
  // System mode: restore media-scoped light and dark meta tags.
  for (const tag of metas) tag.remove()
  const light = document.createElement('meta')
  light.name = 'theme-color'
  light.media = '(prefers-color-scheme: light)'
  light.content = THEME_COLOR_LIGHT
  const dark = document.createElement('meta')
  dark.name = 'theme-color'
  dark.media = '(prefers-color-scheme: dark)'
  dark.content = THEME_COLOR_DARK
  document.head.appendChild(light)
  document.head.appendChild(dark)
}

export function applyTheme(theme: Theme): void {
  const root = document.documentElement
  try {
    if (theme) {
      root.dataset.theme = theme
      localStorage.setItem(THEME_KEY, theme)
    } else {
      delete root.dataset.theme
      localStorage.removeItem(THEME_KEY)
    }
  } catch {
    /* storage unavailable: the choice still applies for this session */
  }
  syncThemeColorMeta(theme)
}

/** Called before the first paint so a dark-mode user never sees a white flash. */
export function applyStoredTheme(): void {
  applyTheme(readTheme())
}
