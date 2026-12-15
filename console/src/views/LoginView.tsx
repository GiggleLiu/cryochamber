import { useState, type FormEvent } from 'react'
import { isUnauthorized } from '../api/types'
import { signInWithHubToken } from '../lib/hubSignIn'
import { useAppStore } from '../store/appStore'
import { AlertCircle, Logo } from '../components/Icon'
import { renderUiMessage, translateKnownNotice, useI18n, type UiMessage } from '../lib/i18n'

export function LoginView() {
  const { locale, t, setLanguage } = useI18n()
  const [hubToken, setHubToken] = useState('')
  const [error, setError] = useState<UiMessage | null>(null)
  const [busy, setBusy] = useState(false)
  const [showToken, setShowToken] = useState(false)
  const loginReason = useAppStore((s) => s.loginReason)

  async function submit(e: FormEvent) {
    e.preventDefault()
    setBusy(true)
    setError(null)
    try {
      // The hub has no accounts: one token is the whole identity, and whoami
      // resolves the display name and the role behind it.
      await signInWithHubToken(hubToken.trim())
    } catch (err) {
      if (isUnauthorized(err)) {
        setError({ key: 'login.tokenRejected' })
      } else {
        setError({ key: 'login.hubUnreachable' })
      }
    } finally {
      setBusy(false)
    }
  }

  const notice = translateKnownNotice(loginReason, locale) ?? renderUiMessage(error, locale)

  return (
    <div className="login-screen">
      <div className="login-head">
        <Logo className="login-mark" />
        <h1>{t('login.title')}</h1>
        <p className="login-tagline">{t('login.tagline')}</p>
      </div>

      {notice && (
        <p className="alert login-notice" role="alert">
          <AlertCircle size={18} />
          <span className="alert-body">{notice}</span>
        </p>
      )}

      <form className="login" onSubmit={submit}>
        <label className="field">
          <span>{t('login.accessToken')}</span>
          <span className="token-field">
            <input
              type={showToken ? 'text' : 'password'}
              required
              autoComplete="off"
              autoCapitalize="none"
              autoCorrect="off"
              spellCheck={false}
              value={hubToken}
              onChange={(e) => setHubToken(e.target.value)}
            />
            <button
              type="button"
              className="token-toggle"
              aria-pressed={showToken}
              onClick={() => setShowToken((shown) => !shown)}
            >
              {showToken ? t('common.hide') : t('common.show')}
            </button>
          </span>
        </label>
        <button className="btn-primary" type="submit" disabled={busy}>
          {busy ? t('login.signingIn') : t('login.signIn')}
        </button>
      </form>
      <p className="login-hint">
        {t('login.hintPrefix')} <code>cryohub token owner</code>
        {t('login.hintSuffix')}
      </p>
      <button
        type="button"
        className="login-lang-toggle"
        onClick={() => setLanguage(locale === 'zh' ? 'en' : 'zh')}
      >
        {locale === 'zh' ? 'English' : '中文'}
      </button>
    </div>
  )
}
