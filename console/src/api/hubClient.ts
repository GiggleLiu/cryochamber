import { ApiError, isUnauthorized, messageKey } from './types'
import { readSse } from './sse'
import type {
  AccessLevel,
  CallRequestMeta,
  CallSummaryMeta,
  Chamber,
  ChamberMessage,
  HubCapabilities,
  IncomingCall,
  InviteAccess,
  MissedCallSummary,
  VoiceAgentInfo,
  WorkerAgentInfo,
} from './types'

function parseMissedCallSummary(raw: unknown): MissedCallSummary | null {
  if (!raw || typeof raw !== 'object') return null
  const m = raw as Record<string, unknown>
  if (typeof m.request_id !== 'string' || !m.request_id) return null
  return {
    requestId: m.request_id,
    subject: typeof m.subject === 'string' ? m.subject : '',
    urgency: m.urgency === 'urgent' ? 'urgent' : 'normal',
    createdAt: typeof m.created_at === 'string' ? m.created_at : '',
  }
}

/** Raw hub index row → `Chamber`. Absent liveness flags stay absent because
 * the hub has not said the chamber is stopped. A stopped chamber's schedule
 * is a stale leftover and never shown. */
export function toChamber(raw: Record<string, unknown>): Chamber {
  const running = typeof raw.running === 'boolean' ? raw.running : undefined
  return {
    id: String(raw.id ?? ''),
    name: String(raw.name ?? raw.id ?? ''),
    running,
    agentRunning: typeof raw.agent_running === 'boolean' ? raw.agent_running : undefined,
    session:
      typeof raw.session === 'number' && Number.isFinite(raw.session)
        ? Math.floor(raw.session)
        : null,
    nextWakeDisplay:
      running === true && typeof raw.next_wake_display === 'string'
        ? raw.next_wake_display
        : null,
    completed: raw.completed === true,
    archived: raw.archived === true,
    hasOpenQuestion: raw.has_open_question === true,
    hasMissedCall: raw.has_missed_call === true,
    latestMissedCall: parseMissedCallSummary(raw.latest_missed_call),
    openFeedbackCount:
      typeof raw.open_feedback_count === 'number' &&
      Number.isFinite(raw.open_feedback_count) &&
      raw.open_feedback_count > 0
        ? Math.floor(raw.open_feedback_count)
        : 0,
  }
}

function parseCallMeta(raw: unknown): CallSummaryMeta | undefined {
  if (!raw || typeof raw !== 'object') return undefined
  const m = raw as Record<string, unknown>
  if (typeof m.caller !== 'string') return undefined
  return {
    caller: m.caller,
    duration_secs: typeof m.duration_secs === 'number' ? m.duration_secs : 0,
    ...(typeof m.transcript === 'string' ? { transcript: m.transcript } : {}),
    ...(typeof m.call_id === 'string' ? { call_id: m.call_id } : {}),
    ...(typeof m.started_at === 'string' ? { started_at: m.started_at } : {}),
    ...(typeof m.created_todos_count === 'number' && Number.isFinite(m.created_todos_count)
      ? { created_todos_count: Math.max(0, Math.floor(m.created_todos_count)) }
      : {}),
    ...(typeof m.delegated_tasks_count === 'number' && Number.isFinite(m.delegated_tasks_count)
      ? { delegated_tasks_count: Math.max(0, Math.floor(m.delegated_tasks_count)) }
      : {}),
  }
}

function parseCallRequestMeta(raw: unknown): CallRequestMeta | undefined {
  if (!raw || typeof raw !== 'object') return undefined
  const m = raw as Record<string, unknown>
  if (typeof m.request_id !== 'string' || m.request_id === '') return undefined
  const urgency = m.urgency === 'urgent' ? 'urgent' : 'normal'
  const status =
    m.status === 'ringing' ||
    m.status === 'claimed' ||
    m.status === 'completed' ||
    m.status === 'declined' ||
    m.status === 'missed'
      ? m.status
      : undefined
  const files = Array.isArray(m.files)
    ? m.files.filter((f): f is string => typeof f === 'string')
    : undefined
  return {
    request_id: m.request_id,
    subject: typeof m.subject === 'string' ? m.subject : '',
    urgency,
    ...(files && files.length > 0 ? { files } : {}),
    ...(status ? { status } : {}),
  }
}

export function toIncomingCall(raw: unknown): IncomingCall | null {
  if (!raw || typeof raw !== 'object') return null
  const m = raw as Record<string, unknown>
  if (typeof m.chamber_id !== 'string' || !m.chamber_id) return null
  if (typeof m.request_id !== 'string' || !m.request_id) return null
  return {
    chamberId: m.chamber_id,
    chamberName: typeof m.chamber_name === 'string' && m.chamber_name ? m.chamber_name : m.chamber_id,
    requestId: m.request_id,
    subject: typeof m.subject === 'string' ? m.subject : 'Incoming call',
    brief: typeof m.brief === 'string' ? m.brief : '',
    files: Array.isArray(m.files) ? m.files.filter((f): f is string => typeof f === 'string') : [],
    urgency: m.urgency === 'urgent' ? 'urgent' : 'normal',
    createdAt: typeof m.created_at === 'string' ? m.created_at : '',
    expiresAt: typeof m.expires_at === 'string' ? m.expires_at : '',
    ...(typeof m.expires_at_ms === 'number' && Number.isFinite(m.expires_at_ms)
      ? { expiresAtMs: m.expires_at_ms }
      : {}),
  }
}

/** Raw mailbox message (REST or SSE payload) → `ChamberMessage`. */
export function toChamberMessage(
  raw: Record<string, unknown>,
  chamberId: string,
): ChamberMessage {
  const callMeta = parseCallMeta(raw.call_meta)
  const callRequest = parseCallRequestMeta(raw.call_request)
  return {
    id: String(raw.id ?? ''),
    chamberId,
    direction: raw.direction === 'outbox' ? 'outbox' : 'inbox',
    sender: typeof raw.from === 'string' ? raw.from : '',
    subject: typeof raw.subject === 'string' ? raw.subject : '',
    body: typeof raw.body === 'string' ? raw.body : '',
    timestamp: typeof raw.timestamp === 'string' ? raw.timestamp : '',
    session: typeof raw.session === 'number' ? raw.session : null,
    isQuestion: raw.is_question === true,
    ...(typeof raw.kind === 'string' ? { kind: raw.kind } : {}),
    ...(callMeta ? { callMeta } : {}),
    ...(callRequest ? { callRequest } : {}),
  }
}

/** Time order. Mailbox ids are `{inbox|outbox}/{filename}`, so sorting on the
 * id alone interleaves the two directions wrongly — the timestamp leads and
 * the id only breaks ties. */
export function sortByKey(msgs: ChamberMessage[]): ChamberMessage[] {
  return [...msgs].sort((a, b) => {
    const ka = messageKey(a)
    const kb = messageKey(b)
    return ka < kb ? -1 : ka > kb ? 1 : 0
  })
}

export interface Invite {
  name: string
  chambers: string[]
  access?: InviteAccess
  created_at: string
  revoked_at: string | null
}

export interface VoiceTicketOptions {
  callRequestId?: string
  callback?: boolean
  agentId?: string
}

export interface VoiceTicketResponse {
  ticket: string
  expires_in: number
  ws_path: string
  access: AccessLevel
  can_act: boolean
  max_secs: number | null
  agent?: VoiceAgentInfo
  voice_agents?: VoiceAgentInfo[]
}

export interface DailyDigest {
  date: string
  total_sessions: number
  failed_sessions: number
  latest_session: number
}

export interface SettingsRow {
  key: string
  value: string
  kind: string
}

export interface TodoItem {
  id: number
  text: string
  done: boolean
  claimed: boolean
  at: string
  created: string
}

export type FeedbackSource = 'voice' | 'text'
export type FeedbackStatus = 'open' | 'promoted' | 'dismissed'

export interface FeedbackItem {
  id: string
  author: string
  text: string
  source: FeedbackSource
  status: FeedbackStatus
  created: string
  call_id?: string | null
  promoted_todo_id?: number | null
  promoted_at?: string | null
}

export interface PromoteFeedbackResult {
  item: FeedbackItem
  todo_id: number
  at: string
  via_daemon: boolean
}

export interface HostConfig {
  default_agent: string
  worker_agents?: WorkerAgentInfo[]
  worker_agents_error?: string | null
}

/** `POST /api/chambers/{id}/agent`. */
export interface ChamberAgentUpdate {
  agent: string
  /** The chamber is running, so the daemon is still on the old runner. */
  restart_required: boolean
  /** A `cryo start --agent` override in `timer.json` wins over `cryo.toml`,
   * so a restart alone will not put this runner in charge. */
  override_active: boolean
}

export interface NewChamberResult {
  id: string
  started: boolean
  start_error: string | null
}

/** `GET /api/chambers/{id}/status`. The raw `cryo.toml` is deliberately absent
 * from the hub's payload (it can hold an API key); `has_config` plus the masked
 * `settings_rows` are what the UI gets. */
export interface ChamberStatus {
  running: boolean
  agent_running: boolean
  session: number
  /** What will actually run: a `cryo start --agent` override when one is in
   * force, else `cryo.toml`'s `agent`. */
  agent: string
  /** What `cryo.toml` says — the value the agent dropdown edits. Differs from
   * `agent` only while a CLI override is in force. */
  config_agent: string
  log_tail: string
  daily_digests: DailyDigest[]
  next_wake: string | null
  notes_html: string
  plan_html: string
  /** Raw `plan.md`, which the plan editor writes back. Safe to ship (unlike
   * `cryo.toml`): a plan holds no credentials. */
  plan_content: string
  /** Cryohub v2 standing instructions (`AGENTS.md`) raw + rendered HTML. */
  instructions_content?: string
  instructions_html?: string
  /** False when `AGENTS.md` is oversized, binary/invalid UTF-8, or a non-regular file. */
  instructions_editable?: boolean
  instructions_error?: string | null
  /** Open visitor feedback items for this chamber (owner-only). */
  open_feedback_count?: number
  has_config: boolean
  settings_rows: SettingsRow[]
  project_dirs?: string[]
  /** True when the chamber directory lives directly under cryohub's chamber root
   * so Delete removes its files; false when external (Delete only unregisters). */
  managed_by_hub?: boolean
  task: string | null
  session_summary: string | null
  completed: boolean
  completion_summary: string | null
}

/** True when a `/status` payload came from a Cryohub v2 runtime (SQLite + AGENTS.md). */
export function isV2ChamberStatus(status: ChamberStatus): boolean {
  return (
    status.instructions_content !== undefined ||
    status.instructions_html !== undefined ||
    status.instructions_editable !== undefined
  )
}

/** Every lifecycle route the hub actually serves. There is no `wake` route. */
export type LifecycleAction =
  | 'start'
  | 'stop'
  | 'restart'
  | 'reset'
  | 'archive'
  | 'unarchive'
  | 'delete'

/** The `{ok, message}` shape every lifecycle action answers with. */
export interface ActionResult {
  ok: boolean
  message: string
  deleted_files?: boolean
}

export interface NewChamberPayload {
  name: string
  start?: boolean
  agent?: string
  git_url?: string
  api_key_provider?: string
  api_key?: string
  model?: string
}

/** The hub's own words for a failure, from either error shape. */
function apiMessage(body: unknown): string | undefined {
  if (!body || typeof body !== 'object') return undefined
  const b = body as { error?: unknown; message?: unknown }
  if (typeof b.error === 'string' && b.error) return b.error
  if (typeof b.message === 'string' && b.message) return b.message
  return undefined
}

/** A 200 the hub used to say no: `{ok:false, message}` on lifecycle actions. */
function isRefusal(body: unknown): boolean {
  return !!body && typeof body === 'object' && (body as { ok?: unknown }).ok === false
}

export interface HubClientOptions {
  token: string
  /** Absolute hub origin (`http://hub.local:8765`), no trailing slash. Empty
   * (the default) keeps today's same-origin relative paths: the browser
   * console is served by the hub it talks to. The app sets it per hub. */
  baseUrl?: string
  /** Runs once per 401 before the ApiError propagates: the app's single
   * logout path. Nothing else in the client interprets 401. */
  onAuthFailure?: () => void
  fetch?: typeof fetch
}

/** `GET /api/whoami`. An owner token answers with its owner name; an invite
 * token also lists the chambers it reaches. */
export interface WhoAmI {
  role: 'owner' | 'invite'
  access?: AccessLevel
  name?: string
  chambers?: string[]
  hub_version?: string
  voice_enabled?: boolean
  voice_agents?: VoiceAgentInfo[]
  worker_agents?: WorkerAgentInfo[]
  worker_agents_error?: string | null
  capabilities?: HubCapabilities
}

/**
 * The app's only client: listChambers/getMessages/sendMessage/… over the
 * chamber hub's REST API. Bearer token auth; every mutating call also carries
 * the `X-Cryo-CSRF` header the hub requires.
 *
 * Stateless with respect to identity: the hub's own ids are what the store
 * keys on, so there is no name→id map to register, go stale, or disagree with
 * the cache after a reload.
 */
/** Initial message page size fetched on cold open — ~5–8 mobile screenfuls,
 * cutting cold-open JSON transfer by 2.5× compared to fetching 100 at once,
 * while paging deeper history ("Earlier messages") uses the full 100-item window. */
export const INITIAL_MESSAGE_PAGE_LIMIT = 40
export const OLDER_MESSAGE_PAGE_LIMIT = 100

/** Bounded per-client ETag cache for conditional GETs (`If-None-Match` → 304).
 * Scoped to one `HubClient` (one token), so logout/re-auth drops it cleanly. */
const MAX_ETAG_ENTRIES = 64

export class HubClient {
  private readonly token: string
  private readonly base: string
  private readonly onAuthFailure: (() => void) | undefined
  private readonly fetchFn: typeof fetch
  private readonly etagCache = new Map<string, { etag: string; body: unknown }>()
  private authFailed = false

  constructor(opts: HubClientOptions) {
    this.token = opts.token
    this.base = opts.baseUrl ?? ''
    this.onAuthFailure = opts.onAuthFailure
    // Native window.fetch throws "Illegal invocation" when called as a member
    // (this.fetchFn(...) binds `this` to the client). Bind to undefined so
    // every call is the browser-legal bare invocation.
    this.fetchFn = (opts.fetch ?? fetch).bind(undefined)
  }

  authHeaderValue(): string {
    return `Bearer ${this.token}`
  }

  baseUrl(): string {
    return this.base
  }

  /** Every hub request goes through here: bearer header always, CSRF header on
   * anything that is not a GET, and the one place a 401 is noticed. Nothing
   * may build its own fetch call. A hub-relative path picks up `base`; an
   * already-absolute URL (an attachment link the hub minted) passes through. */
  private async send(path: string, init: RequestInit = {}): Promise<Response> {
    const target = /^https?:\/\//.test(path) ? path : this.base + path
    const headers: Record<string, string> = {
      Authorization: this.authHeaderValue(),
      ...((init.headers as Record<string, string>) ?? {}),
    }
    // The hub rejects state-changing requests without this header.
    if (init.method && init.method !== 'GET') headers['X-Cryo-CSRF'] = '1'
    const res = await this.fetchFn(target, { ...init, headers })
    if (res.status === 401) this.noteAuthFailure()
    return res
  }

  /** Once per client: a revoked token fails every in-flight call at once and
   * logout must not run for each of them. */
  private noteAuthFailure(): void {
    if (this.authFailed) return
    this.authFailed = true
    this.onAuthFailure?.()
  }

  /** Every JSON call goes through here. Two failure shapes exist on the hub —
   * a non-2xx `{error}` and a 200 `{ok:false, message}` — and both become one
   * `ApiError` carrying the hub's own words, so no caller reads a body twice.
   * Conditional GETs reuse `ETag`/`If-None-Match` so unchanged polls answer 304
   * with zero body transfer across both browsers and native Tauri shells. */
  private async request<T>(path: string, init: RequestInit = {}): Promise<T> {
    const isGet = !init.method || init.method.toUpperCase() === 'GET'
    const cached = isGet ? this.etagCache.get(path) : undefined
    const reqInit: RequestInit =
      cached !== undefined
        ? {
            ...init,
            headers: {
              ...((init.headers as Record<string, string>) ?? {}),
              'If-None-Match': cached.etag,
            },
          }
        : init
    let res = await this.send(path, reqInit)
    if (isGet && res.status === 304) {
      if (cached !== undefined) return cached.body as T
      // Spurious 304 on a GET without a local representation: refetch unconditionally.
      res = await this.send(path, init)
    }
    let body: unknown = null
    let decodedOk = false
    try {
      body = await res.json()
      decodedOk = true
    } catch {
      body = null
    }
    const said = apiMessage(body)
    if (!res.ok) throw new ApiError(res.status, said ?? `HTTP ${res.status}`, said !== undefined, body)
    if (!decodedOk) {
      // Never poison the ETag cache (or callers expecting JSON) with a null
      // placeholder from a truncated/corrupt 2xx body.
      throw new ApiError(res.status, 'Invalid response from hub')
    }
    if (isRefusal(body)) {
      throw new ApiError(res.status, said ?? 'Request refused', said !== undefined, body)
    }
    if (isGet && body !== null && body !== undefined) {
      const etag = res.headers?.get?.('etag')
      if (etag) {
        if (this.etagCache.has(path)) {
          this.etagCache.delete(path)
        } else if (this.etagCache.size >= MAX_ETAG_ENTRIES) {
          const oldest = this.etagCache.keys().next().value
          if (oldest !== undefined) this.etagCache.delete(oldest)
        }
        this.etagCache.set(path, { etag, body })
      }
    }
    return body as T
  }

  async whoami(): Promise<WhoAmI> {
    return this.request<WhoAmI>('/api/whoami')
  }

  /** Authenticated fetch of a chamber attachment (or any file URL on this
   * hub's own origin). A foreign origin is refused outright: `send` attaches
   * the bearer header, and this hub's token must never travel anywhere else. */
  async fetchBlob(url: string): Promise<Blob> {
    if (/^https?:\/\//i.test(url)) {
      const own = new URL(this.base || window.location.origin).origin
      if (new URL(url).origin !== own) {
        throw new ApiError(0, 'Refusing to send credentials to a foreign origin')
      }
    }
    const res = await this.send(url)
    if (!res.ok) throw new ApiError(res.status, `HTTP ${res.status}`)
    return res.blob()
  }

  /** ConsoleClient-shape alias: the browser client has exactly one hub, so
   * the chamber key adds nothing — it is the chamber id. */
  fetchBlobFor(_chamberKey: string, url: string): Promise<Blob> {
    return this.fetchBlob(url)
  }

  async fetchText(url: string): Promise<string> {
    const blob = await this.fetchBlob(url)
    return blob.text()
  }

  fetchTextFor(_chamberKey: string, url: string): Promise<string> {
    return this.fetchText(url)
  }

  async setProjectDirs(chamberId: string, projectDirs: string[]): Promise<string[]> {
    const body = await this.request<{ project_dirs?: string[] }>(
      `/api/chambers/${encodeURIComponent(chamberId)}/project-dirs`,
      {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ project_dirs: projectDirs }),
      },
    )
    return Array.isArray(body.project_dirs) ? body.project_dirs : projectDirs
  }

  async createVoiceTicket(
    chamberId: string,
    opts?: VoiceTicketOptions,
  ): Promise<VoiceTicketResponse> {
    const payload: Record<string, unknown> = {}
    if (opts?.callRequestId) {
      payload.call_request_id = opts.callRequestId
      payload.callback = opts.callback === true
    }
    if (opts?.agentId) {
      payload.agent_id = opts.agentId
    }
    const hasBody = Object.keys(payload).length > 0
    return this.request<VoiceTicketResponse>(
      `/api/chambers/${encodeURIComponent(chamberId)}/voice/ticket`,
      hasBody
        ? {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify(payload),
          }
        : { method: 'POST' },
    )
  }

  /** Owner-only list of currently ringing agent-initiated call requests. */
  async listRingingCalls(): Promise<IncomingCall[]> {
    const body = await this.request<{ calls?: unknown[] }>('/api/calls/ringing')
    if (!Array.isArray(body.calls)) return []
    return body.calls.map(toIncomingCall).filter((c): c is IncomingCall => c !== null)
  }

  /** Owner-only decline of a ringing agent-initiated call request. */
  async declineCallRequest(chamberId: string, requestId: string): Promise<void> {
    await this.request(
      `/api/chambers/${encodeURIComponent(chamberId)}/calls/requests/${encodeURIComponent(requestId)}/decline`,
      { method: 'POST' },
    )
  }

  /** Owner-only dismissal of a missed or declined call notification. */
  async dismissCallRequest(chamberId: string, requestId: string): Promise<void> {
    await this.request(
      `/api/chambers/${encodeURIComponent(chamberId)}/calls/requests/${encodeURIComponent(requestId)}/dismiss`,
      { method: 'POST' },
    )
  }

  /** Owner-only VAPID public key for browser/PWA Web Push registration. */
  async getVapidKey(): Promise<{ public_key: string; subscription_count: number }> {
    return this.request<{ public_key: string; subscription_count: number }>('/api/push/vapid-key')
  }

  /** Owner-only register/update a Web Push subscription on this hub. */
  async subscribePush(payload: {
    endpoint: string
    keys: { p256dh: string; auth: string }
    label?: string
  }): Promise<{ subscription_count: number }> {
    return this.request<{ subscription_count: number }>('/api/push/subscribe', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(payload),
    })
  }

  /** Owner-only remove a Web Push subscription from this hub. */
  async unsubscribePush(endpoint: string): Promise<{ subscription_count: number }> {
    return this.request<{ subscription_count: number }>('/api/push/unsubscribe', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ endpoint }),
    })
  }

  /** Owner-only send a test Web Push / webhook notification. */
  async testPush(): Promise<{ delivered: number; pruned: number; webhook_sent: boolean }> {
    return this.request<{ delivered: number; pruned: number; webhook_sent: boolean }>(
      '/api/push/test',
      { method: 'POST' },
    )
  }

  /** The one `/api/events` stream. A 401 on connect takes the same hook. */
  async events(
    onEvent: (event: string, data: string) => void,
    signal: AbortSignal,
    onOpen?: () => void,
  ): Promise<void> {
    try {
      await readSse(this.base + '/api/events', {
        signal,
        headers: { Authorization: this.authHeaderValue() },
        onOpen,
        onEvent,
        fetch: this.fetchFn,
      })
    } catch (e) {
      if (isUnauthorized(e)) this.noteAuthFailure()
      throw e
    }
  }

  async listChambers(): Promise<Chamber[]> {
    const raw = await this.request<Record<string, unknown>[]>('/api/chambers')
    return (Array.isArray(raw) ? raw : []).map(toChamber).filter((c) => c.id !== '')
  }

  /** The mailbox returns the whole history in one fetch — there is never an
   * earlier window to ask for. */
  async getMessages(chamberId: string): Promise<ChamberMessage[]> {
    const raw = await this.request<Record<string, unknown>[]>(
      `/api/chambers/${encodeURIComponent(chamberId)}/messages`,
    )
    return sortByKey((Array.isArray(raw) ? raw : []).map((m) => toChamberMessage(m, chamberId)))
  }

  async getMessagePage(chamberId: string, before?: string): Promise<{ messages: ChamberMessage[]; next: string | null }> {
    const limit = before ? OLDER_MESSAGE_PAGE_LIMIT : INITIAL_MESSAGE_PAGE_LIMIT
    const query = new URLSearchParams({ limit: String(limit) })
    if (before) query.set('before', before)
    const raw = await this.request<{ messages: Record<string, unknown>[]; next: string | null } | Record<string, unknown>[]>(
      `/api/chambers/${encodeURIComponent(chamberId)}/messages?${query}`,
    )
    // Older hubs ignore query parameters and return the full array.
    const rows = Array.isArray(raw) ? raw : raw.messages
    return {
      messages: sortByKey(rows.map((m) => toChamberMessage(m, chamberId))),
      next: Array.isArray(raw) ? null : raw.next,
    }
  }

  /** SSE `message` payload → store message; null when it names no chamber.
   * The store keys by chamber id, so a payload without one has nowhere to go. */
  toEventMessage(payload: unknown): ChamberMessage | null {
    if (!payload || typeof payload !== 'object') return null
    const raw = payload as Record<string, unknown>
    if (typeof raw.chamber_id !== 'string' || raw.chamber_id === '') return null
    return toChamberMessage(raw, raw.chamber_id)
  }

  /** The hub stamps the sender and answers with the mailbox id it minted;
   * that id is what the outbox waits for. */
  async sendMessage(chamberId: string, body: string): Promise<{ id: string }> {
    const res = await this.request<{ id?: string }>(
      `/api/chambers/${encodeURIComponent(chamberId)}/send`,
      {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ body }),
      },
    )
    return { id: typeof res.id === 'string' ? res.id : '' }
  }

  async uploadFile(file: File, chamberId: string): Promise<string> {
    const form = new FormData()
    form.append('file', file)
    // No manual Content-Type: the browser must set the multipart boundary.
    const body = await this.request<{ name?: string; markdown?: string }>(
      `/api/chambers/${encodeURIComponent(chamberId)}/uploads`,
      { method: 'POST', body: form },
    )
    const match = /\(([^)]+)\)$/.exec(body.markdown ?? '')
    return match ? match[1] : `/api/chambers/${chamberId}/files/${body.name ?? ''}`
  }

  /** Owner-only chamber detail. Every id is encoded: a chamber id can carry a
   * path separator, and an unencoded one would address a different route. */
  async chamberStatus(chamberId: string): Promise<ChamberStatus> {
    return this.request<ChamberStatus>(`/api/chambers/${encodeURIComponent(chamberId)}/status`)
  }

  /** Set one chamber's `agent` in its own `cryo.toml`. The daemon reads that
   * file when it starts, so `restart_required` says whether the chamber has to
   * be restarted before the new runner is the one that actually wakes. */
  async setChamberAgent(chamberId: string, agent: string): Promise<ChamberAgentUpdate> {
    const body = await this.request<Partial<ChamberAgentUpdate>>(
      `/api/chambers/${encodeURIComponent(chamberId)}/agent`,
      {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ agent }),
      },
    )
    return {
      agent: typeof body.agent === 'string' ? body.agent : agent,
      restart_required: body.restart_required === true,
      override_active: body.override_active === true,
    }
  }

  /** Replace a chamber's `plan.md` (legacy v1 endpoint). */
  async setChamberPlan(chamberId: string, content: string): Promise<void> {
    await this.request(`/api/chambers/${encodeURIComponent(chamberId)}/plan`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ content }),
    })
  }

  /** Replace a chamber's standing instructions (`AGENTS.md` on v2 hubs),
   * falling back transparently to `POST /plan` on older v1 hubs. */
  async setChamberInstructions(chamberId: string, content: string): Promise<void> {
    try {
      await this.request(`/api/chambers/${encodeURIComponent(chamberId)}/instructions`, {
        method: 'PUT',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ content }),
      })
    } catch (err) {
      if (err instanceof ApiError && (err.status === 404 || err.status === 405)) {
        await this.setChamberPlan(chamberId, content)
        return
      }
      throw err
    }
  }

  async chamberTodos(chamberId: string): Promise<TodoItem[]> {
    return this.request<TodoItem[]>(`/api/chambers/${encodeURIComponent(chamberId)}/todos`)
  }

  /** Owner-only list of visitor feedback items for a chamber. */
  async chamberFeedback(chamberId: string): Promise<FeedbackItem[]> {
    return this.request<FeedbackItem[]>(`/api/chambers/${encodeURIComponent(chamberId)}/feedback`)
  }

  /** Private call history scoped strictly to the caller's own invite token
   * (used by Discuss-only Visitors inside VisitorRoom). Returns `[]` on 404
   * when talking to an older hub that does not expose `/my-calls`. */
  async chamberMyCalls(chamberId: string): Promise<ChamberMessage[]> {
    try {
      const body = await this.request<{
        calls?: Array<{
          call_id: string
          caller: string
          started_at: string
          duration_secs: number
          body: string
          created_at?: string
        }>
      }>(`/api/chambers/${encodeURIComponent(chamberId)}/my-calls`)
      const list = Array.isArray(body?.calls) ? body.calls : []
      return list.map((c) => ({
        id: c.call_id,
        chamberId,
        direction: 'outbox' as const,
        sender: 'voice',
        subject: '',
        body: c.body,
        timestamp: c.created_at || c.started_at,
        session: null,
        isQuestion: false,
        kind: 'call_summary',
        callMeta: {
          call_id: c.call_id,
          caller: c.caller,
          duration_secs: Number.isFinite(c.duration_secs) ? Math.max(0, Math.floor(c.duration_secs)) : 0,
          started_at: c.started_at,
          transcript: c.call_id,
        },
      }))
    } catch (e) {
      if (e instanceof ApiError && (e.status === 404 || e.status === 403)) return []
      throw e
    }
  }

  /** Submit text feedback for a chamber (allowed for Visitor, Collaborator,
   * and Owner; never writes to inbox or wakes the coding agent). */
  async submitFeedback(chamberId: string, text: string): Promise<FeedbackItem> {
    const body = await this.request<{ item?: FeedbackItem }>(
      `/api/chambers/${encodeURIComponent(chamberId)}/feedback`,
      {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ text }),
      },
    )
    if (!body.item) {
      throw new ApiError(201, 'Feedback was submitted but the hub did not return the item')
    }
    return body.item
  }

  /** Owner-only: promote a feedback item into a scheduled TODO. */
  async promoteFeedback(
    chamberId: string,
    feedbackId: string,
    at?: string,
  ): Promise<PromoteFeedbackResult> {
    const body = await this.request<{
      item?: FeedbackItem
      todo_id?: number
      at?: string
      via_daemon?: boolean
    }>(
      `/api/chambers/${encodeURIComponent(chamberId)}/feedback/${encodeURIComponent(feedbackId)}/promote`,
      {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify(at ? { at } : {}),
      },
    )
    if (!body.item || typeof body.todo_id !== 'number') {
      throw new ApiError(200, 'The hub did not return the promoted feedback item')
    }
    return {
      item: body.item,
      todo_id: body.todo_id,
      at: typeof body.at === 'string' ? body.at : '',
      via_daemon: body.via_daemon === true,
    }
  }

  /** Owner-only: dismiss an open feedback item. */
  async dismissFeedback(chamberId: string, feedbackId: string): Promise<FeedbackItem> {
    const body = await this.request<{ item?: FeedbackItem }>(
      `/api/chambers/${encodeURIComponent(chamberId)}/feedback/${encodeURIComponent(feedbackId)}/dismiss`,
      { method: 'POST' },
    )
    if (!body.item) {
      throw new ApiError(200, 'The hub did not return the dismissed feedback item')
    }
    return body.item
  }

  /** The hub answers 200 with `{ok:false, message}` for a refused action;
   * `request` raises that as an `ApiError` carrying `message`, so a refusal and
   * a transport failure reach the caller's catch by the same door. */
  async lifecycle(chamberId: string, action: LifecycleAction): Promise<ActionResult> {
    return this.request<ActionResult>(`/api/chambers/${encodeURIComponent(chamberId)}/${action}`, {
      method: 'POST',
    })
  }

  /** 201 → the new chamber id and launch outcome. A rejected name or failed
   * preflight answers 400 with `{error}`, which `request` turns into that
   * sentence. */
  async createChamber(payload: NewChamberPayload): Promise<NewChamberResult> {
    const body = await this.request<{
      id?: string
      started?: boolean
      start_error?: string | null
    }>('/api/chambers/new', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(payload),
    })
    // The hub answers 201 with an empty id when the new chamber is missing
    // from its refreshed index (`post_new` falls back to default). A 201 with
    // an empty id is a chamber the caller cannot open.
    if (typeof body.id !== 'string' || body.id === '') {
      throw new ApiError(201, 'Chamber was created but the hub did not report its id')
    }
    return {
      id: body.id,
      started: body.started === true,
      start_error: typeof body.start_error === 'string' ? body.start_error : null,
    }
  }

  /** Re-scan the workspace. The hub also emits an `index` SSE event, which is
   * what makes the app re-register; the returned list is not needed here. */
  async refreshIndex(): Promise<void> {
    await this.request('/api/chambers/refresh', { method: 'POST' })
  }

  async hostConfig(): Promise<HostConfig> {
    return this.request<HostConfig>('/api/config')
  }

  async updateHostConfig(defaultAgent: string): Promise<HostConfig> {
    return this.request<HostConfig>('/api/config', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ default_agent: defaultAgent }),
    })
  }

  async listInvites(): Promise<Invite[]> {
    const body = await this.request<{ invites: Invite[] }>('/api/tokens')
    return body.invites
  }

  /** Mints an invite. A rejected name (the hub refuses a duplicate among active
   * invites) comes back as a 400, sometimes with words of its own and sometimes
   * bare; `request` gives the caller the hub's text when there is any and
   * `HTTP 400` when there is not, so the sheet can tell the two apart. */
  async createInvite(
    name: string,
    chambers: string[],
    access: InviteAccess = 'collaborator',
  ): Promise<{ token: string; access?: InviteAccess; visitorIsolated?: boolean }> {
    const body = await this.request<{
      token?: string
      access?: InviteAccess
      visitor_isolated?: boolean
    }>('/api/tokens', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ name, chambers, access }),
    })
    // A 200 without a token would become an `#invite=` link the sheet says
    // it copied and can never show again — fail loudly instead.
    if (typeof body.token !== 'string' || body.token === '') {
      throw new ApiError(200, 'The hub did not return an invite token')
    }
    return {
      token: body.token,
      access: body.access,
      ...(typeof body.visitor_isolated === 'boolean'
        ? { visitorIsolated: body.visitor_isolated }
        : {}),
    }
  }

  async revokeInvite(name: string): Promise<void> {
    await this.request(`/api/tokens/${encodeURIComponent(name)}/revoke`, { method: 'POST' })
  }
}
