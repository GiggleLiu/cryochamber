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

/** The one thing a user can act on when a hub answers 401: the address was
 * right, the token was not. */
export const REJECTED_TOKEN_ERROR = 'The hub rejected this token'

const BAD_URL_ERROR =
  'That is not a hub address. Use the full address, like https://hub.example:8765.'

/** `normalizeHubUrl` refuses a scheme it cannot speak; it says so in the
 * language of the code, and this is the same thing said to a person. */
const BAD_SCHEME_ERROR = 'Enter an http:// or https:// hub address.'

/** The typed address as the stored account will actually record it. Parsed
 * exactly once and shared by the warning and the trust decision, so the two can
 * never disagree: `http:/hub.local` — one slash — is a hub reached in the
 * clear, and a scheme test on the raw text would call it HTTPS and store that. */
function parseAddress(raw: string): { url: string } | { error: string } | null {
  const trimmed = raw.trim()
  if (trimmed === '') return null
  try {
    return { url: normalizeHubUrl(trimmed) }
  } catch (err) {
    // `new URL` raises TypeError on garbage; a parsed URL with a scheme we do
    // not speak is normalizeHubUrl's own Error.
    return { error: err instanceof TypeError ? BAD_URL_ERROR : BAD_SCHEME_ERROR }
  }
}

/** The fingerprint as an operator reads it out — the grouping
 * `openssl x509 -fingerprint -sha256` prints, so the two can be compared
 * character by character instead of eyeballed as one 64-character run. */
function groupFingerprint(sha256: string): string {
  return (sha256.toUpperCase().match(/../g) ?? []).join(':')
}

/** What to put on screen for a probe that failed. */
function errorText(err: unknown): string {
  if (isUnauthorized(err)) return REJECTED_TOKEN_ERROR
  return err instanceof Error && err.message ? err.message : 'Could not reach that hub.'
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
  const [error, setError] = useState<string | null>(null)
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
      setError(`This repair flow is locked to ${lockedOrigin}. Paste a link for that hub.`)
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
    if (address === null || 'error' in address) {
      setError(address?.error ?? BAD_URL_ERROR)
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
            setError('Could not read a replacement TLS certificate fingerprint from this hub.')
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
      setError(errorText(err))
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
      setError(errorText(err))
    } finally {
      if (mountedRef.current) setBusy(false)
    }
  }

  return (
    <div className={`login-screen${compact ? ' is-compact' : ''}`}>
      <div className="login-head">
        {!compact && <Logo className="login-mark" />}
        <h1>Add a chamber</h1>
        <p className="login-tagline">Paste an admin or invite link to add the chambers it can access.</p>
      </div>

      {(error ?? bootError) && (
        <div className="alert login-notice" role="alert">
          <AlertCircle size={18} />
          <div className="alert-body">
            <p>{error ?? bootError}</p>
            {hubLoadFailed && !error && (
              <>
                <button
                  type="button"
                  className="alert-action"
                  disabled={retryingBoot}
                  onClick={() => void retryLoadHubs()}
                >
                  {retryingBoot ? 'Retrying…' : 'Retry unlocking saved hubs'}
                </button>
                <label className="check-field">
                  <input
                    type="checkbox"
                    checked={confirmOverwrite}
                    onChange={(e) => setConfirmOverwrite(e.target.checked)}
                  />
                  Replace unreadable saved hubs when adding below
                </label>
              </>
            )}
          </div>
        </div>
      )}

      <form className="login" onSubmit={submit}>
        {repairMode !== 'repin' && (
          <label className="field">
            <span>Admin or invite link</span>
            <input
              type="text"
              autoComplete="off"
              autoCapitalize="none"
              autoCorrect="off"
              spellCheck={false}
              placeholder="Paste a link to fill in both fields"
              value={link}
              onChange={(e) => takeLink(e.target.value)}
            />
          </label>
        )}
        <label className="field">
          <span>Hub address</span>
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
            <span>Access token</span>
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
                {showToken ? 'Hide' : 'Show'}
              </button>
            </span>
          </label>
        )}
        <label className="field">
          <span>Label (optional)</span>
          <input
            type="text"
            autoComplete="off"
            placeholder="What to call this hub"
            value={label}
            onChange={(e) => setLabel(e.target.value)}
          />
        </label>

        {plainHttp && (
          <div className="alert">
            <AlertCircle size={18} />
            <span className="alert-body">
              <strong>This hub is plain HTTP.</strong> The token and every message you send it
              travel unencrypted, readable by anything on the way.
              <label className="check-field">
                <input
                  type="checkbox"
                  checked={acknowledged}
                  onChange={(e) => setAcknowledged(e.target.checked)}
                />
                I understand traffic to this hub is unencrypted
              </label>
            </span>
          </div>
        )}

        <button className="btn-primary" type="submit" disabled={!ready || busy}>
          {busy ? 'Connecting…' : 'Add chamber'}
        </button>
      </form>
      <p className="login-hint">
        The hub operator can print a token with <code>cryohub token owner</code>.
      </p>

      {pin && (
        <Sheet
          title="Untrusted certificate"
          label="Untrusted certificate"
          onClose={() => setPin(null)}
        >
          <div className="pin-sheet">
            <p className="alert" role="alert">
              <AlertCircle size={18} />
              <span className="alert-body">
                <strong>This hub’s certificate is not trusted by your system.</strong> Only continue
                if this fingerprint matches the one shown by the hub’s operator.
              </span>
            </p>
            <p className="pin-host">{pin.account.url}</p>
            <p className="pin-fingerprint">{groupFingerprint(pin.sha256)}</p>
            <p className="login-hint">
              The operator can print it with{' '}
              <code>openssl x509 -fingerprint -sha256 -noout</code>. If it does not match, someone
              else is answering for this hub.
            </p>
            <div className="pin-actions">
              <button className="btn-primary" type="button" onClick={confirmPin} disabled={busy}>
                {busy ? 'Adding…' : 'Add chamber anyway'}
              </button>
              <button
                className="btn-quiet"
                type="button"
                onClick={() => setPin(null)}
                disabled={busy}
              >
                Cancel
              </button>
            </div>
          </div>
        </Sheet>
      )}
    </div>
  )
}
