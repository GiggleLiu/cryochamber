import { useState } from 'react'
import { useI18n } from '../lib/i18n'
import { Logo } from './Icon'

export function AuthHeader({
  title,
  tagline,
  compact = false,
}: {
  title: string
  tagline: string
  compact?: boolean
}) {
  return (
    <div className="login-head">
      {!compact && <Logo className="login-mark" />}
      <h1>{title}</h1>
      <p className="login-tagline">{tagline}</p>
    </div>
  )
}

export function TokenField({
  label,
  value,
  onChange,
  required = false,
}: {
  label: string
  value: string
  onChange: (value: string) => void
  required?: boolean
}) {
  const { t } = useI18n()
  const [showToken, setShowToken] = useState(false)
  return (
    <label className="field">
      <span>{label}</span>
      <span className="token-field">
        <input
          type={showToken ? 'text' : 'password'}
          required={required}
          autoComplete="off"
          autoCapitalize="none"
          autoCorrect="off"
          spellCheck={false}
          value={value}
          onChange={(e) => onChange(e.target.value)}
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
  )
}

export function AuthFooter({ compact = false }: { compact?: boolean }) {
  const { locale, t, setLanguage } = useI18n()
  return (
    <>
      <p className="login-hint">
        {t('login.hintPrefix')} <code>cryohub token owner</code>
        {t('login.hintSuffix')}
      </p>
      {!compact && (
        <button
          type="button"
          className="login-lang-toggle"
          onClick={() => setLanguage(locale === 'zh' ? 'en' : 'zh')}
        >
          {locale === 'zh' ? 'English' : '中文'}
        </button>
      )}
    </>
  )
}
