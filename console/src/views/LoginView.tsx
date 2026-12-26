import { useState, type FormEvent } from 'react'
import { isUnauthorized } from '../api/types'
import { signInWithHubToken } from '../lib/hubSignIn'
import { useAppStore } from '../store/appStore'
import { AuthFooter, AuthHeader, TokenField } from '../components/AuthPrimitives'
import { NoticeBanner } from '../components/NoticeBanner'
import { renderUiMessage, translateKnownNotice, useI18n, type UiMessage } from '../lib/i18n'

export function LoginView() {
  const { locale, t } = useI18n()
  const [hubToken, setHubToken] = useState('')
  const [error, setError] = useState<UiMessage | null>(null)
  const [busy, setBusy] = useState(false)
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
      <AuthHeader title={t('login.title')} tagline={t('login.tagline')} />

      {notice && <NoticeBanner className="login-notice">{notice}</NoticeBanner>}

      <form className="login" onSubmit={submit}>
        <TokenField
          label={t('login.accessToken')}
          value={hubToken}
          onChange={setHubToken}
          required
        />
        <button className="btn-primary" type="submit" disabled={busy}>
          {busy ? t('login.signingIn') : t('login.signIn')}
        </button>
      </form>
      <AuthFooter />
    </div>
  )
}
