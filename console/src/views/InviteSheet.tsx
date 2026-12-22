import { useCallback, useEffect, useRef, useState } from 'react'
import QRCode from 'qrcode'
import { HubClient, type Invite } from '../api/hubClient'
import { HubRouter, type ConsoleClient } from '../api/hubRouter'
import { ApiError, isUnauthorized, type InviteAccess } from '../api/types'
import { hubIdOf, useAppStore, useHubCapabilities } from '../store/appStore'
import type { HubAccount } from '../store/hubs'
import { splitChamberKey } from '../lib/hubKeys'
import { relativeTimeLabel } from '../lib/format'
import { Sheet } from '../components/Sheet'
import { AlertCircle } from '../components/Icon'
import { renderUiMessage, useI18n, type UiMessage } from '../lib/i18n'

/** First unused `guest-<N>`, so an unnamed link still gets a name the owner can
 * recognise in the list — and one the hub will accept. It refuses a duplicate
 * among *all* active invites, chamber scope notwithstanding, so this must be
 * fed the whole active list and not the slice this sheet displays. */
export function defaultInviteLabel(invites: Invite[]): string {
  const taken = new Set(invites.map((i) => i.name))
  let n = 1
  while (taken.has(`guest-${n}`)) n += 1
  return `guest-${n}`
}

/**
 * What to say when the mint failed. A 4xx is the hub's considered answer about
 * this request, so telling the owner to check their connection would send them
 * to fix something that is not broken. The hub's own words win when it sent
 * any; its token route answers a bare 400 for exactly one reason — the name is
 * taken — while a silent 403 (owner rights lost mid-session) is a refusal that
 * renaming would not cure, so it must not be dressed up as one.
 */
/** The hub answers 503 on every token route while it runs in open (loopback)
 * mode: there is no access control to share, so invites cannot exist. That is
 * a configuration fact, not a connectivity problem, and is worded as one. */
export const OPEN_MODE_MESSAGE =
  'This hub runs in open mode (no authentication), so invite links cannot work. Restart it with `cryohub start` — bearer auth is the default — to enable sharing.'

function isOpenMode(e: unknown): boolean {
  return e instanceof ApiError && e.status === 503
}

function mintErrorMessage(e: unknown): UiMessage {
  if (isOpenMode(e)) return { raw: OPEN_MODE_MESSAGE }
  if (e instanceof ApiError && e.status >= 400 && e.status < 500) {
    if (e.hubSaid) return { raw: e.message }
    return e.status === 400 ? { key: 'invite.errLabelInUse' } : { key: 'invite.errRefused' }
  }
  return { key: 'invite.errCreate' }
}

/**
 * Which hub an invite to this chamber is minted on, and the address the link
 * has to point at.
 *
 * Browser mode: the one hub that served this page, and this page's origin —
 * the two are the same machine by construction. App mode: the hub the chamber
 * lives on, at the URL the app remembers reaching it by. The app's own origin
 * is a Tauri shell that no invited phone can open, so it may never be the base.
 *
 * An invite is *about* a hub, not about a chamber, so it takes the concrete
 * `HubClient` rather than going through the router.
 */
export function inviteScopeFor(
  s: { mode: 'browser' | 'app'; client: ConsoleClient | null; hubs: HubAccount[] },
  chamberKey: string,
): { hub: HubClient | null; inviteBase: string } {
  if (s.mode !== 'app') {
    return {
      hub: s.client instanceof HubClient ? s.client : null,
      inviteBase: window.location.origin,
    }
  }
  const { hubId } = splitChamberKey(chamberKey)
  return {
    // Null for a hub the router does not hold — the same hub whose URL is
    // unknown below, so there is never a base without a client to mint with.
    hub: s.client instanceof HubRouter ? s.client.forHub(hubId) : null,
    inviteBase: s.hubs.find((h) => h.id === hubId)?.url ?? '',
  }
}

/**
 * Sharing, the way a meeting host shares: one button that mints a link for
 * *this* chamber, and a list of who currently holds one.
 *
 * The minted link is shown once, and is copied to the clipboard in the same
 * gesture that creates it: the console never persists it, so once this sheet
 * closes the only remaining copy is the hub's own token file (0600) — not
 * somewhere an owner should have to go digging to re-send a link.
 *
 * `hub` and `inviteBase` come from the caller (`inviteScopeFor`), because
 * which hub this is and where its links point is a question about the chamber
 * that was opened, not about the session.
 */
export function InviteSheet({
  chamberId,
  chamberName,
  hub,
  inviteBase,
  onClose,
}: {
  /** The console-side chamber key: `{hubId}:{id}` in app mode. */
  chamberId: string
  chamberName: string
  hub: HubClient | null
  inviteBase: string
  onClose: () => void
}) {
  const { locale, t } = useI18n()
  const mode = useAppStore((s) => s.mode)
  const chambers = useAppStore((s) => s.chambers)
  const hubCapabilities = useHubCapabilities(chamberId)
  // Older hubs already accepted `access: "visitor"` without isolating dev chat
  // or files. Never advertise or mint an isolated Discuss link unless the hub
  // explicitly confirms `visitor_isolated`.
  const knownLegacyDiscussHub =
    hubCapabilities !== null && hubCapabilities.visitor_isolated !== true
  // Every active invite, not just this chamber's: the name of one scoped
  // elsewhere is still a name this hub will refuse.
  const [active, setActive] = useState<Invite[] | null>(null)
  const [listError, setListError] = useState<UiMessage | null>(null)
  const [label, setLabel] = useState('')
  const [access, setAccess] = useState<InviteAccess>('visitor')
  const [link, setLink] = useState<string | null>(null)
  const [copied, setCopied] = useState(false)
  const [copyFailed, setCopyFailed] = useState(false)
  const [qrFailed, setQrFailed] = useState(false)
  const qrCanvasRef = useRef<HTMLCanvasElement>(null)
  const [busy, setBusy] = useState(false)
  const [confirming, setConfirming] = useState<string | null>(null)
  const [error, setError] = useState<UiMessage | null>(null)
  // Chamber ids are the hub's own words: unique per hub, and never carrying the
  // `{hubId}:` prefix the console keys its rows by. Asked only in app mode —
  // a browser-mode id beginning `{8 hex}:` would otherwise be truncated.
  const app = mode === 'app'
  const scope = app ? splitChamberKey(chamberId) : { hubId: '', chamberId }

  /** Every invite still live. Revoked ones are not "people with access", so
   * they are not shown at all — and they free their name on the hub too. */
  const refresh = useCallback(() => {
    if (!hub) return
    hub
      .listInvites()
      .then((all) => {
        setActive(all.filter((i) => i.revoked_at === null))
        setListError(null)
      })
      .catch((e) => {
        if (isUnauthorized(e)) return
        setListError(
          isOpenMode(e) ? { raw: OPEN_MODE_MESSAGE } : { key: 'invite.errList' },
        )
      })
  }, [hub])

  useEffect(refresh, [refresh])

  /** The people this sheet is about: active invites whose scope covers this
   * chamber. */
  const people = active?.filter((i) => i.chambers.includes(scope.chamberId)) ?? null
  // Minting before the list arrives would pick a `guest-N` blind, and the hub
  // would reject the collision. A list that failed to load is different: the
  // names are simply unknown, and a 400 then says so honestly.
  const listPending = active === null && listError === null

  /** Names of the other chambers an invite also reaches. Chambers outside our
   * own scope are not in the list and are left unnamed. An invite is one hub's,
   * so only that hub's rows can match — another hub's chamber may answer to the
   * same raw id and is a different chamber entirely. */
  function alsoNames(invite: Invite): string[] {
    return chambers
      .filter((c) => c.id !== chamberId && (!app || hubIdOf(c) === scope.hubId))
      .filter((c) => invite.chambers.includes(app ? splitChamberKey(c.id).chamberId : c.id))
      .map((c) => c.name)
  }

  function selectAccess(next: InviteAccess) {
    if (busy || next === access) return
    setAccess(next)
    setLink(null)
    setCopied(false)
    setCopyFailed(false)
    setError(null)
  }

  async function copyLink() {
    if (!hub || busy || listPending) return
    const mintedAccess = access
    if (mintedAccess === 'visitor' && knownLegacyDiscussHub) {
      setLink(null)
      setError({ key: 'invite.olderHubDiscuss' })
      return
    }
    setBusy(true)
    setError(null)
    setCopied(false)
    setCopyFailed(false)
    try {
      const name = label.trim() || defaultInviteLabel(active ?? [])
      const {
        token,
        access: grantedAccess,
        visitorIsolated,
      } = await hub.createInvite(name, [scope.chamberId], mintedAccess)
      // Older hubs either ignore `access` or allow Visitors to read messages
      // and files. Never present an unconfirmed token as an isolated Discuss
      // link — revoke it best-effort and explain why.
      if (mintedAccess === 'visitor' && (grantedAccess !== 'visitor' || visitorIsolated !== true)) {
        void hub.revokeInvite(name).catch(() => {})
        setLink(null)
        refresh()
        setError({ key: 'invite.olderHubDiscuss' })
        return
      }
      const minted = `${inviteBase}/#invite=${token}`
      setLink(minted)
      setQrFailed(false)
      setLabel('')
      refresh()
      // "Copied" is a promise that the string is on the clipboard, so it waits
      // for the write to resolve; a refusal keeps the field on screen to be
      // selected by hand.
      try {
        if (!navigator.clipboard) throw new Error('clipboard unavailable')
        await navigator.clipboard.writeText(minted)
        setCopied(true)
      } catch {
        setCopyFailed(true)
      }
    } catch (e) {
      if (isUnauthorized(e)) return
      setError(mintErrorMessage(e))
    } finally {
      setBusy(false)
    }
  }

  function remove(invite: Invite) {
    if (!hub) return
    setConfirming(null)
    setError(null)
    hub
      .revokeInvite(invite.name)
      .then(refresh)
      .catch((e) => {
        if (isUnauthorized(e)) return
        setError({ key: 'invite.errRemove', vars: { name: invite.name } })
      })
  }

  /** Render the invite link as a QR code, so a phone can open the console and
   * sign in by scanning instead of typing a long token. The link is the same
   * one that was copied — the QR is just a carrier for it, so it inherits the
   * same trust model and the same one-time visibility. */
  useEffect(() => {
    const canvas = qrCanvasRef.current
    if (!link || !canvas) return
    let cancelled = false
    setQrFailed(false)
    QRCode.toCanvas(canvas, link, { width: 176, margin: 2, errorCorrectionLevel: 'M' }).catch(
      () => {
        if (!cancelled) setQrFailed(true)
      },
    )
    return () => {
      cancelled = true
    }
  }, [link])

  return (
    <Sheet title={t('invite.title', { name: chamberName })} label={t('invite.label')} onClose={onClose}>
      {error && (
        <p className="alert" role="alert">
          <AlertCircle size={18} />
          <span className="alert-body">{renderUiMessage(error, locale)}</span>
        </p>
      )}

      <div className="group">
        <label className="row">
          {t('invite.whoFor')}
          <input
            className="row-input"
            value={label}
            placeholder={t('invite.whoPlaceholder')}
            autoCapitalize="words"
            autoCorrect="off"
            spellCheck={false}
            onChange={(e) => setLabel(e.target.value)}
          />
        </label>
        <div className="row access-picker-row">
          <span>{t('invite.linkType')}</span>
          <div className="access-picker" role="radiogroup" aria-label={t('invite.linkType')}>
            <button
              type="button"
              role="radio"
              aria-checked={access === 'visitor'}
              disabled={busy}
              className={`access-opt${access === 'visitor' ? ' is-selected' : ''}`}
              onClick={() => selectAccess('visitor')}
            >
              {t('role.discuss')}
            </button>
            <button
              type="button"
              role="radio"
              aria-checked={access === 'collaborator'}
              disabled={busy}
              className={`access-opt${access === 'collaborator' ? ' is-selected' : ''}`}
              onClick={() => selectAccess('collaborator')}
            >
              {t('role.collaborator')}
            </button>
          </div>
        </div>
      </div>
      <p className="group-hint">
        {access === 'visitor'
          ? knownLegacyDiscussHub
            ? t('invite.hintDiscussLegacy')
            : t('invite.hintDiscuss')
          : t('invite.hintCollaborator')}
      </p>
      <div className="sheet-action">
        <button className="btn-primary" onClick={copyLink} disabled={busy || listPending}>
          {busy ? t('invite.creating') : t('invite.copyLink')}
        </button>
      </div>

      {link && (
        <div className="invite-copy">
          <div className="group">
            <div className="row">
              <input
                className="link-field"
                aria-label={t('invite.linkAria')}
                readOnly
                value={link}
                onFocus={(e) => e.currentTarget.select()}
              />
            </div>
          </div>
          <p className="group-hint" role="status">
            {copied ? t('common.copied') : copyFailed ? t('invite.copyFailed') : ''}
          </p>
          {qrFailed ? (
            <p className="group-hint">{t('invite.qrFailed')}</p>
          ) : (
            <figure className="invite-qr">
              {/* keyed by link: a re-mint remounts the canvas, so a slow
                  earlier render can never draw over the new code */}
              <canvas
                key={link}
                ref={qrCanvasRef}
                role="img"
                aria-label={t('invite.qrAria')}
              />
              <figcaption className="group-hint">{t('invite.qrCaption')}</figcaption>
            </figure>
          )}
          <p className="group-hint">{t('invite.shownOnce')}</p>
        </div>
      )}

      <p className="group-label">{t('invite.peopleLabel')}</p>
      {listError ? (
        // The list failed, so say that here rather than leaving "Loading…" to
        // spin for ever over a list that is never coming.
        <div className="group">
          <p className="row row-muted" role="alert">
            {renderUiMessage(listError, locale)}
          </p>
        </div>
      ) : people === null || people.length === 0 ? (
        <div className="group">
          <p className="row row-muted">
            {people === null ? t('common.loading') : t('invite.nobodyElse')}
          </p>
        </div>
      ) : (
        <ul className="group">
          {people.map((invite) => {
            const also = alsoNames(invite)
            return (
              <li key={invite.name}>
                <div className="row invite-row">
                  <div className="invite-main">
                    <span className="invite-name">
                      {invite.name}
                      <span className="invite-access-pill">
                        {invite.access === 'visitor' ? t('role.discuss') : t('role.collaborator')}
                      </span>
                    </span>
                    <span className="invite-meta">
                      {t('invite.added', { when: relativeTimeLabel(invite.created_at, undefined, locale) })}
                    </span>
                    {also.length > 0 && (
                      <span className="invite-scope">
                        {t('invite.also', { names: also.join(', ') })}
                      </span>
                    )}
                  </div>
                  <button
                    className="row-action row-action-danger"
                    onClick={() => setConfirming(invite.name)}
                  >
                    {t('common.remove')}
                  </button>
                </div>
                {confirming === invite.name && (
                  <div className="row confirm-row">
                    <span className="confirm-question">
                      {t('invite.confirmRemove', { name: invite.name })}
                    </span>
                    <button className="row-action" onClick={() => setConfirming(null)}>
                      {t('common.cancel')}
                    </button>
                    <button
                      className="row-action row-action-danger"
                      onClick={() => remove(invite)}
                    >
                      {t('invite.removeNamed', { name: invite.name })}
                    </button>
                  </div>
                )}
              </li>
            )
          })}
        </ul>
      )}
    </Sheet>
  )
}
