import { useEffect, useRef, useState, type FormEvent } from 'react'
import { HubClient } from '../api/hubClient'
import { appRuntime, bootApp, parseInviteLink } from '../lib/appBoot'
import { makeHubAccount, type HubAccount, type HubTrust } from '../store/hubs'
import { normalizeHubUrl } from '../lib/hubKeys'
import { probeHub } from '../lib/tauriRuntime'
import { isTauri } from '../lib/env'
import { useAppStore } from '../store/appStore'
import { isUnauthorized } from '../api/types'
import { AlertCircle, Logo } from '../components/Icon'
import { Sheet } from '../components/Sheet'
import {
  renderUiMessage,
  translateKnownNotice,
  useI18n,
  type MessageKey,
  type UiMessage,
} from '../lib/i18n'

/** The one thing a user can act on when a hub answers 401: the address was
 * right, the token was not. */
export const REJECTED_TOKEN_ERROR = 'The hub rejected this token'

function parseAddress(raw: string): { url: string } | { errorKey: MessageKey } | null {
  const trimmed = raw.trim()
  if (trimmed === '') return null
  try {
    return { url: normalizeHubUrl(trimmed) }
  } catch (err) {
    // `new URL` raises TypeError on garbage; a parsed URL with a scheme we do
    // not speak is normalizeHubUrl's own Error.
    return { errorKey: err instanceof TypeError ? 'addHub.badUrl' : 'addHub.badScheme' }
  }
}

/** The fingerprint as an operator reads it out — the grouping
 * `openssl x509 -fingerprint -sha256` prints, so the two can be compared
 * character by character instead of eyeballed as one 64-character run. */
function groupFingerprint(sha256: string): string {
  return (sha256.toUpperCase().match(/../g) ?? []).join(':')
}

/** What to put on screen for a probe that failed. */
function errorMessage(err: unknown): UiMessage {
  if (isUnauthorized(err)) return { raw: REJECTED_TOKEN_ERROR }
  return err instanceof Error && err.message ? { raw: err.message } : { key: 'addHub.unreachable' }
}

/** A candidate account is not live state yet, so its failed token probe must
 * not mark a saved account with the same URL offline. */
function verificationClient(account: HubAccount): HubClient {
  const runtime = appRuntime()
  return new HubClient({
    token: account.token,
    baseUrl: account.url,
    fetch: runtime.transportFor(account),
  })
}

/** Adding a hub is the app's whole onboarding: an address, a token, and — for
 * a hub reached over plain HTTP — an explicit acknowledgement that everything
 * between here and it travels in the clear. */
export function AddHubView({
  onAdded,
  onCommittingChange,
  initialLink = '',
  initialUrl = '',
  initialToken = '',
  initialLabel = '',
  repairMode,
  compact = false,
}: {
  onAdded?: (account: HubAccount) => void
  /** Notifies a hosting Sheet while verified hub state is being persisted so
   * closing mid-save waits for the outcome instead of stranding a dismissed write. */
  onCommittingChange?: (committing: boolean) => void
  initialLink?: string
  initialUrl?: string
  initialToken?: string
  initialLabel?: string
  /** When repairing a saved hub's certificate pin or rotating its token, lock
   * the hub origin so credentials can never be redirected to another host, and
   * on `repin` always require explicit replacement-fingerprint confirmation. */
  repairMode?: 'repin' | 'token'
  compact?: boolean
}) {
  const { locale, t, setLanguage } = useI18n()
  const initial = parseInviteLink(initialLink)
  const lockedOrigin = repairMode && initialUrl ? normalizeHubUrl(initialUrl) : null
  const [link, setLink] = useState('')
  const [url, setUrl] = useState(lockedOrigin ?? initial?.url ?? initialUrl)
  const [token, setToken] = useState(initial?.token ?? initialToken)
  const [label, setLabel] = useState(initialLabel)
  const [showToken, setShowToken] = useState(false)
  const [acknowledged, setAcknowledged] = useState(false)
  const [confirmOverwrite, setConfirmOverwrite] = useState(false)
  const [retryingBoot, setRetryingBoot] = useState(false)
  const [error, setError] = useState<UiMessage | null>(null)
  const [busy, setBusy] = useState(false)
  // The hub the probe found an untrusted certificate on, built from the same
  // parse the form judged — waiting on the one question only the user can
  // answer: is this the certificate the operator read out?
  const [pin, setPin] = useState<{ sha256: string; account: HubAccount } | null>(null)
  const mountedRef = useRef(true)
  useEffect(() => {
    mountedRef.current = true
    return () => {
      mountedRef.current = false
    }
  }, [])
  // Why this screen is up at all, when it is not a first run: a hub store the
  // boot could not read. What the form itself says wins — that is about the
  // address in front of the user, not about the boot.
  const bootError = useAppStore((s) => s.loginReason)
  const hubLoadFailed = useAppStore((s) => s.hubLoadFailed)

  const address = parseAddress(url)
  // The parsed answer whenever there is one. The raw scheme test is only the
  // live hint while a half-typed address does not parse yet — by submit time
  // an unparseable address is refused, so nothing is ever stored on its word.
  const plainHttp =
    address && 'url' in address
      ? address.url.startsWith('http://')
      : /^http:\/\//i.test(url.trim())
  // A refused address still submits: a button that quietly will not press says
  // less than the sentence explaining what is wrong with what was typed.
  const ready =
    address !== null &&
    token.trim() !== '' &&
    (!plainHttp || acknowledged) &&
    (!hubLoadFailed || confirmOverwrite)

  async function retryLoadHubs() {
    if (retryingBoot) return
    setRetryingBoot(true)
    setError(null)
    try {
      await bootApp(appRuntime())
    } finally {
      setRetryingBoot(false)
    }
  }

  /** The acknowledgement is about one address, so a changed address asks
   * again — otherwise a box ticked for one host silently covers the next. */
  function changeUrl(next: string) {
    if (lockedOrigin) return
    setUrl(next)
    setAcknowledged(false)
  }

  /** A pasted invite link carries both halves — take them and drop the link,
   * so the token is only ever left in the field that masks it. */
  function takeLink(text: string) {
    const invite = parseInviteLink(text)
    if (!invite) {
      setLink(text)
      return
    }
    if (lockedOrigin && normalizeHubUrl(invite.url) !== lockedOrigin) {
      setError({ key: 'addHub.lockedOrigin', vars: { origin: lockedOrigin } })
      return
    }
    setLink('')
    if (!lockedOrigin) changeUrl(invite.url)
    setToken(invite.token)
  }

  async function submit(e: FormEvent) {
    e.preventDefault()
    if (!ready || busy) return
    // The form is still in the document behind the pin sheet: a keyboard user
    // can reach its submit button and press it, which would probe again and
    // stack a second question on top of the one already asked.
    if (pin) return
    // Nothing is asked of an address we could not parse: no request leaves the
    // machine, and no record is written for a hub we cannot name.
    if (address === null || 'errorKey' in address) {
      setError({ key: address?.errorKey ?? 'addHub.badUrl' })
      return
    }
    setBusy(true)
    setError(null)
    try {
      // Inside the shell, an https hub is looked at before a token is sent to
      // it: Rust can say *which* certificate a hub presents, so an untrusted
      // one becomes a question instead of an unexplained network error. A
      // browser has no such power — there the flow is exactly what it was, and
      // a bad certificate still surfaces as the whoami's own failure.
      if (isTauri() && !plainHttp) {
        const report = await probeHub(address.url)
        if (!mountedRef.current) return
        // On explicit certificate re-pin, ALWAYS require confirming the
        // replacement fingerprint — even if the new cert passes system trust —
        // so re-pinning never silently drops pinning or leaks the existing
        // bearer token before confirmation.
        if (repairMode === 'repin') {
          if (!report.fingerprint) {
            setError({ key: 'addHub.repinNoFingerprint' })
            return
          }
          setPin({
            sha256: report.fingerprint,
            account: makeHubAccount({
              url: address.url,
              token: token.trim(),
              label: label.trim(),
              trust: { kind: 'pinned', sha256: report.fingerprint },
            }),
          })
          return
        }
        // No fingerprint means no handshake at all: the hub is unreachable, and
        // the whoami below says so in the words the user already knows.
        if (!report.https_valid && report.fingerprint) {
          setPin({
            sha256: report.fingerprint,
            account: makeHubAccount({
              url: address.url,
              token: token.trim(),
              label: label.trim(),
              trust: { kind: 'pinned', sha256: report.fingerprint },
            }),
          })
          return
        }
      }
      // Both from the same parse: the acknowledgement the user gave and the
      // trust the record keeps are about the same address.
      const trust: HubTrust = plainHttp ? { kind: 'plain-http' } : { kind: 'https' }
      const account = makeHubAccount({
        url: address.url,
        token: token.trim(),
        label: label.trim(),
        trust,
      })
      const who = await verificationClient(account).whoami()
      if (!mountedRef.current) return
      const saved: HubAccount = { ...account, role: who.role, name: who.name ?? account.name }
      onCommittingChange?.(true)
      try {
        await useAppStore
          .getState()
          .addHub(
            saved,
            {
              access: who.access ?? (who.role === 'owner' ? 'owner' : 'collaborator'),
              capabilities: who.capabilities ?? {},
              voiceEnabled: who.voice_enabled === true,
              version: who.hub_version ?? null,
            },
          )
      } finally {
        onCommittingChange?.(false)
      }
      // Do NOT gate `onAdded` on `mountedRef`: adding the very first hub
      // unmounts the onboarding `AddHubView`, and callers still rely on
      // `onAdded` (e.g. clearing `openedLink` in `App.tsx`).
      onAdded?.(saved)
    } catch (err) {
      if (!mountedRef.current) return
      setError(errorMessage(err))
    } finally {
      if (mountedRef.current) setBusy(false)
    }
  }

  /** The user says the fingerprint is the operator's. From here the hub is
   * reached over a certificate only this record trusts. */
  async function confirmPin() {
    if (!pin || busy) return
    setBusy(true)
    setError(null)
    try {
      // The same question every other hub is asked, over the transport this
      // account's trust decision earned it: the factory routes a pinned hub
      // through Rust, where the fingerprint the user just confirmed is what
      // decides the handshake. A hub that will not answer — or will not take
      // this token — is not stored, exactly as on the unpinned path.
      const who = await verificationClient(pin.account).whoami()
      if (!mountedRef.current) return
      const saved: HubAccount = {
        ...pin.account,
        role: who.role,
        name: who.name ?? pin.account.name,
      }
      onCommittingChange?.(true)
      try {
        await useAppStore
          .getState()
          .addHub(
            saved,
            {
              access: who.access ?? (who.role === 'owner' ? 'owner' : 'collaborator'),
              capabilities: who.capabilities ?? {},
              voiceEnabled: who.voice_enabled === true,
              version: who.hub_version ?? null,
            },
          )
      } finally {
        onCommittingChange?.(false)
      }
      if (mountedRef.current) setPin(null)
      onAdded?.(saved)
    } catch (err) {
      if (!mountedRef.current) return
      // The form behind is where an error is read, so the sheet gets out of
      // the way rather than holding a message the user cannot act on.
      setPin(null)
      setError(errorMessage(err))
    } finally {
      if (mountedRef.current) setBusy(false)
    }
  }

  const displayError = renderUiMessage(error, locale) ?? translateKnownNotice(bootError, locale)

  return (
    <div className={`login-screen${compact ? ' is-compact' : ''}`}>
      <div className="login-head">
        {!compact && <Logo className="login-mark" />}
        <h1>{t('addHub.title')}</h1>
        <p className="login-tagline">{t('addHub.tagline')}</p>
      </div>

      {displayError && (
        <div className="alert login-notice" role="alert">
          <AlertCircle size={18} />
          <div className="alert-body">
            <p>{displayError}</p>
            {hubLoadFailed && !error && (
              <>
                <button
                  type="button"
                  className="alert-action"
                  disabled={retryingBoot}
                  onClick={() => void retryLoadHubs()}
                >
                  {retryingBoot ? t('addHub.retrying') : t('addHub.retryUnlock')}
                </button>
                <label className="check-field">
                  <input
                    type="checkbox"
                    checked={confirmOverwrite}
                    onChange={(e) => setConfirmOverwrite(e.target.checked)}
                  />
                  {t('addHub.confirmOverwrite')}
                </label>
              </>
            )}
          </div>
        </div>
      )}

      <form className="login" onSubmit={submit}>
        {repairMode !== 'repin' && (
          <label className="field">
            <span>{t('addHub.linkLabel')}</span>
            <input
              type="text"
              autoComplete="off"
              autoCapitalize="none"
              autoCorrect="off"
              spellCheck={false}
              placeholder={t('addHub.linkPlaceholder')}
              value={link}
              onChange={(e) => takeLink(e.target.value)}
            />
          </label>
        )}
        <label className="field">
          <span>{t('addHub.addressLabel')}</span>
          <input
            type="text"
            inputMode="url"
            autoComplete="off"
            autoCapitalize="none"
            autoCorrect="off"
            spellCheck={false}
            placeholder="https://hub.example:8765"
            value={url}
            readOnly={Boolean(lockedOrigin)}
            onChange={(e) => changeUrl(e.target.value)}
          />
        </label>
        {repairMode !== 'repin' && (
          <label className="field">
            <span>{t('addHub.tokenLabel')}</span>
            <span className="token-field">
              <input
                type={showToken ? 'text' : 'password'}
                autoComplete="off"
                autoCapitalize="none"
                autoCorrect="off"
                spellCheck={false}
                value={token}
                onChange={(e) => setToken(e.target.value)}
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
        )}
        <label className="field">
          <span>{t('addHub.labelField')}</span>
          <input
            type="text"
            autoComplete="off"
            placeholder={t('addHub.labelPlaceholder')}
            value={label}
            onChange={(e) => setLabel(e.target.value)}
          />
        </label>

        {plainHttp && (
          <div className="alert">
            <AlertCircle size={18} />
            <span className="alert-body">
              <strong>{t('addHub.plainHttpTitle')}</strong> {t('addHub.plainHttpBody')}
              <label className="check-field">
                <input
                  type="checkbox"
                  checked={acknowledged}
                  onChange={(e) => setAcknowledged(e.target.checked)}
                />
                {t('addHub.plainHttpAck')}
              </label>
            </span>
          </div>
        )}

        <button className="btn-primary" type="submit" disabled={!ready || busy}>
          {busy ? t('addHub.connecting') : t('addHub.submit')}
        </button>
      </form>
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

      {pin && (
        <Sheet
          title={t('addHub.pinTitle')}
          label={t('addHub.pinTitle')}
          onClose={() => setPin(null)}
        >
          <div className="pin-sheet">
            <p className="alert" role="alert">
              <AlertCircle size={18} />
              <span className="alert-body">
                <strong>{t('addHub.pinStrong')}</strong> {t('addHub.pinBody')}
              </span>
            </p>
            <p className="pin-host">{pin.account.url}</p>
            <p className="pin-fingerprint">{groupFingerprint(pin.sha256)}</p>
            <p className="login-hint">
              {t('addHub.pinHintPrefix')}{' '}
              <code>openssl x509 -fingerprint -sha256 -noout</code>
              {t('addHub.pinHintSuffix')}
            </p>
            <div className="pin-actions">
              <button className="btn-primary" type="button" onClick={confirmPin} disabled={busy}>
                {busy ? t('addHub.pinAdding') : t('addHub.pinConfirm')}
              </button>
              <button
                className="btn-quiet"
                type="button"
                onClick={() => setPin(null)}
                disabled={busy}
              >
                {t('common.cancel')}
              </button>
            </div>
          </div>
        </Sheet>
      )}
    </div>
  )
}
