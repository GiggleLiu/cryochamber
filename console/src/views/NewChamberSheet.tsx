import { useCallback, useEffect, useRef, useState } from 'react'
import { type NewChamberPayload } from '../api/hubClient'
import { HubRouter } from '../api/hubRouter'
import { useAppStore } from '../store/appStore'
import { useOwnerHub } from '../hooks/useOwnerHub'
import { chamberKey } from '../lib/hubKeys'
import { isUnauthorized, type WorkerAgentInfo } from '../api/types'
import { parseWorkerAgents } from '../api/agents'
import { AgentSelect } from '../components/AgentSelect'
import { Sheet } from '../components/Sheet'
import { NoticeBanner } from '../components/NoticeBanner'
import { renderUiMessage, t as tr, useI18n, type MessageKey, type UiMessage } from '../lib/i18n'

/** Derive a clean default chamber name from a remote Git URL, e.g.
 * `https://github.com/org/fugu.git` → `fugu`, `git@github.com:org/my-repo` → `my-repo`. */
export function chamberNameFromGitUrl(raw: string): string {
  const trimmed = raw.trim().replace(/\/+$/, '')
  if (!trimmed) return ''
  const withoutGit = trimmed.replace(/\.git$/i, '')
  const tail = withoutGit.split(/[/:]/).pop() ?? ''
  return tail
    .replace(/^\.+/, '')
    .replace(/[^A-Za-z0-9._-]/g, '-')
    .replace(/-+/g, '-')
    .replace(/^-|-$/g, '')
    .slice(0, 64)
}

function validateGitUrlKey(raw: string): MessageKey | null {
  const url = raw.trim()
  if (!url) return null
  if (url.length > 2048) return 'newChamber.errGitTooLong'
  if (url.startsWith('-')) return 'newChamber.errGitIllegal'
  if (/[\s\p{Cc}]/u.test(url)) return 'newChamber.errGitWhitespace'

  const schemeMatch = /^(https|http|ssh):\/\/([^/]+)\/(.+)$/.exec(url)
  if (schemeMatch) {
    if (schemeMatch[2].startsWith('-')) return 'newChamber.errGitHostPath'
    return null
  }
  if (url.includes('://') || url.includes('::')) {
    return 'newChamber.errGitFormat'
  }
  const scpMatch = /^([A-Za-z0-9._-]+)@([A-Za-z0-9.-]+):(.+)$/.exec(url)
  if (
    scpMatch &&
    !scpMatch[1].startsWith('-') &&
    !scpMatch[2].startsWith('-') &&
    !scpMatch[2].startsWith('.') &&
    !scpMatch[3].startsWith('-') &&
    !scpMatch[3].startsWith('/') &&
    !scpMatch[3].split('/').includes('..')
  ) {
    return null
  }
  return 'newChamber.errGitFormat'
}

/** Validate an optional Git remote URL before posting to the hub. Mirrors the
 * hub's `validate_git_url` guard so mistakes report immediately on the phone. */
export function validateGitUrlClient(raw: string): string | null {
  const key = validateGitUrlKey(raw)
  return key ? tr(key) : null
}

function validateNewChamberPayload(fields: {
  name: string
  agent?: string
  gitUrl?: string
}): NewChamberPayload | { key: MessageKey } {
  const name = fields.name.trim()
  const agent = (fields.agent ?? '').trim()
  const gitUrl = (fields.gitUrl ?? '').trim()
  if (!name) return { key: 'newChamber.errNameEmpty' }
  const gitErrKey = validateGitUrlKey(gitUrl)
  if (gitErrKey) return { key: gitErrKey }
  return {
    name,
    start: true,
    ...(agent ? { agent } : {}),
    ...(gitUrl ? { git_url: gitUrl } : {}),
  }
}

/** Validate the form and shape the request body, or return the message to show. */
export function buildNewChamberPayload(fields: {
  name: string
  agent?: string
  gitUrl?: string
}): NewChamberPayload | string {
  const result = validateNewChamberPayload(fields)
  return 'key' in result ? tr(result.key) : result
}

/** Create a chamber from the phone: name, optional Git remote link to clone
 * into the chamber, and which agent runner to use (defaulting to the hub's
 * configured default agent). */
export function NewChamberSheet({
  onClose,
  initialHubId,
}: {
  onClose: () => void
  initialHubId?: string
}) {
  const { locale, t } = useI18n()
  const client = useAppStore((s) => s.client)
  const navigate = useAppStore((s) => s.navigate)
  const { ownedHubs, ownerHubId, ownerHub, chooseHub } = useOwnerHub(initialHubId)
  const storeWorkerAgents = useAppStore((s) =>
    ownerHubId !== '' ? s.workerAgentsByHub[ownerHubId] : s.workerAgents,
  )
  const setWorkerAgents = useAppStore((s) => s.setWorkerAgents)
  const [gitUrl, setGitUrl] = useState('')
  const [name, setName] = useState('')
  const [agent, setAgent] = useState('')
  const [loadedWorkerAgents, setLoadedWorkerAgents] = useState<WorkerAgentInfo[] | null>(null)
  const [workerCatalogError, setWorkerCatalogError] = useState<string | null>(null)
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<UiMessage | null>(null)
  const lastAutoNameRef = useRef('')
  const userPickedAgentRef = useRef(false)
  const hub = ownerHub

  useEffect(() => {
    if (!hub) return
    let cancelled = false
    userPickedAgentRef.current = false
    setAgent('')
    setLoadedWorkerAgents(null)
    setWorkerCatalogError(null)
    if (typeof hub.hostConfig !== 'function') return
    void hub
      .hostConfig()
      .then((cfg) => {
        if (cancelled || useAppStore.getState().client !== client) {
          return
        }
        const catalogErr =
          typeof cfg.worker_agents_error === 'string' && cfg.worker_agents_error.trim()
            ? cfg.worker_agents_error.trim()
            : null
        setWorkerCatalogError(catalogErr)
        if (catalogErr) {
          setLoadedWorkerAgents([])
          setWorkerAgents([], ownerHubId)
        } else {
          const parsed = parseWorkerAgents(cfg.worker_agents)
          if (parsed.length > 0) {
            setLoadedWorkerAgents(parsed)
            setWorkerAgents(parsed, ownerHubId)
          }
        }
        if (!userPickedAgentRef.current && typeof cfg.default_agent === 'string') {
          setAgent(cfg.default_agent)
        }
      })
      .catch(() => {
        // Optional hint: if hostConfig fails or is absent on an older hub, the
        // server falls back to its default_agent when `agent` is omitted.
      })
    return () => {
      cancelled = true
    }
  }, [hub, ownerHubId, client, setWorkerAgents])

  // Dismissing mid-request would drop the outcome on the floor: a failure's
  // message would land on an unmounted sheet, and a success would still
  // navigate into a chamber the user just walked away from. The sheet stays
  // until the request answers.
  const guardedClose = useCallback(() => {
    if (!busy) onClose()
  }, [busy, onClose])

  function handleGitUrlChange(nextUrl: string) {
    setGitUrl(nextUrl)
    const derived = chamberNameFromGitUrl(nextUrl)
    if (name.trim() === '' || name === lastAutoNameRef.current) {
      setName(derived)
      lastAutoNameRef.current = derived
    }
  }

  async function create() {
    if (!hub || busy) return
    const payload = validateNewChamberPayload({ name, agent, gitUrl })
    if ('key' in payload) {
      setError(payload)
      return
    }
    setBusy(true)
    setError(null)
    // The hub this create is for. The picker is disabled while it is in flight,
    // so it cannot move under the request.
    const hubId = ownerHubId
    // A completion after a logout or account switch belongs to a session that
    // no longer exists: neither its result nor its 401 may touch the new one.
    const stale = () => useAppStore.getState().client !== client
    try {
      const { id, start_error: startError } = await hub.createChamber(payload)
      const list =
        client instanceof HubRouter ? await client.listChambersFor(hubId) : await hub.listChambers()
      if (stale()) return
      useAppStore.getState().setChambersForHub(hubId, list)
      onClose()
      navigate({ name: 'conversation', chamberId: chamberKey(hubId, id) })
      if (startError) {
        useAppStore
          .getState()
          .setAccessNotice(`Chamber was created but could not start: ${startError}`)
      }
    } catch (e) {
      if (stale()) return
      if (isUnauthorized(e)) return
      setError({ raw: e instanceof Error ? e.message : String(e) })
    } finally {
      setBusy(false)
    }
  }

  return (
    <Sheet title={t('newChamber.title')} label={t('newChamber.title')} onClose={guardedClose}>
      {error && <NoticeBanner>{renderUiMessage(error, locale)}</NoticeBanner>}

      <div className="group">
        {ownedHubs.length > 1 && (
          <label className="row">
            {t('newChamber.hub')}
            <select
              className="row-input is-select"
              aria-label={t('newChamber.hub')}
              value={ownerHubId}
              disabled={busy}
              onChange={(e) => chooseHub(e.target.value)}
            >
              {ownedHubs.map((h) => (
                <option key={h.id} value={h.id}>
                  {h.label}
                </option>
              ))}
            </select>
          </label>
        )}
        <label className="row">
          {t('newChamber.gitRepo')}
          <input
            className="row-input"
            type="url"
            value={gitUrl}
            disabled={busy}
            placeholder="https://github.com/org/repo.git"
            autoCapitalize="none"
            autoCorrect="off"
            spellCheck={false}
            onChange={(e) => handleGitUrlChange(e.target.value)}
          />
        </label>
        <label className="row">
          {t('newChamber.name')}
          <input
            className="row-input"
            value={name}
            disabled={busy}
            placeholder="my-chamber"
            autoCapitalize="none"
            autoCorrect="off"
            spellCheck={false}
            onChange={(e) => setName(e.target.value)}
          />
        </label>
        <AgentSelect
          label={t('newChamber.agent')}
          value={agent}
          agents={workerCatalogError ? [] : (loadedWorkerAgents ?? storeWorkerAgents)}
          disabled={busy}
          onChange={(next) => {
            userPickedAgentRef.current = true
            setAgent(next)
          }}
        />
      </div>
      {workerCatalogError && (
        <p className="group-hint" role="alert">
          {workerCatalogError}
        </p>
      )}
      <p className="group-hint">{t('newChamber.gitHint')}</p>

      <div className="sheet-action">
        <button className="btn-primary" onClick={create} disabled={busy}>
          {busy
            ? gitUrl.trim()
              ? t('newChamber.cloning')
              : t('newChamber.creating')
            : t('newChamber.submit')}
        </button>
      </div>
    </Sheet>
  )
}
