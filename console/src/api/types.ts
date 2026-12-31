export type InviteAccess = 'visitor' | 'collaborator'
export type AccessLevel = 'owner' | InviteAccess

export interface VoiceAgentInfo {
  id: string
  name: string
  provider: string
  languages: string[]
  default?: boolean
}

export interface WorkerAgentInfo {
  id: string
  name: string
  runner: string
  default?: boolean
  configured?: boolean
}

export interface HubCapabilities {
  visitor_isolated?: boolean
  collaborator_todos?: boolean
  visitor_call_history?: boolean
  voice_agent_switching?: boolean
  worker_agent_profiles?: boolean
}

export interface CallSummaryMeta {
  caller: string
  duration_secs: number
  transcript?: string
  call_id?: string
  started_at?: string
  created_todos_count?: number
  delegated_tasks_count?: number
}

export interface CallRequestMeta {
  request_id: string
  subject: string
  urgency: 'normal' | 'urgent'
  files?: string[]
  status?: 'ringing' | 'claimed' | 'completed' | 'declined' | 'missed'
}

export interface MissedCallSummary {
  requestId: string
  subject: string
  urgency: 'normal' | 'urgent'
  createdAt: string
}

export interface IncomingCall {
  chamberId: string
  chamberName: string
  requestId: string
  subject: string
  brief: string
  files: string[]
  urgency: 'normal' | 'urgent'
  createdAt: string
  expiresAt: string
  /** Unambiguous UTC epoch-millisecond deadline sent by the hub. */
  expiresAtMs?: number
}

/** The whole identity on a hub: the bearer token, the name the hub labels
 * this token's messages with (`whoami.name`), and the role behind it. Origin
 * is implicit — the console is served by the hub it talks to. */
export interface Credentials {
  token: string
  name: string
  role: 'owner' | 'invite'
}

/** A chamber as the projects list needs it. Liveness stays optional because
 * an absent hub flag says nothing about whether the chamber is stopped. */
export interface Chamber {
  /** The console-side chamber key: the hub's own chamber id in browser mode,
   * `"{hubId}:{chamberId}"` in app mode. */
  id: string
  /** Which hub this row came from, stamped by the router in app mode. Absent
   * is browser mode's one implicit hub — the same thing `''` says, and what
   * the pre-multi-hub cache holds. */
  hubId?: string
  name: string
  /** The chamber daemon holds its lock (the chamber is started). */
  running?: boolean
  /** A session is executing right now; implies `running`. */
  agentRunning?: boolean
  /** Current or latest session number, when reported by the hub. */
  session?: number | null
  /** Display form of the next scheduled wake; null for a stopped chamber. */
  nextWakeDisplay: string | null
  completed: boolean
  archived: boolean
  hasOpenQuestion: boolean
  hasMissedCall?: boolean
  latestMissedCall?: MissedCallSummary | null
  /** Number of unreviewed visitor feedback items (owner-only; 0 for guests). */
  openFeedbackCount?: number
}

export interface ChamberMessage {
  /** The hub's mailbox id, `"{inbox|outbox}/{filename}"`. Unique per chamber,
   * NOT time-ordered across directions — order by `messageKey`. */
  id: string
  chamberId: string
  direction: 'inbox' | 'outbox'
  sender: string
  subject: string
  /** Markdown source, rendered client-side. */
  body: string
  /** `%Y-%m-%dT%H:%M:%S`, local time as the hub formats it. */
  timestamp: string
  session: number | null
  isQuestion: boolean
  kind?: string
  callMeta?: CallSummaryMeta
  callRequest?: CallRequestMeta
}

/** The sort/watermark key: timestamp first, id as the tie-breaker. String
 * comparison on it is time order. */
export function messageKey(m: Pick<ChamberMessage, 'id' | 'timestamp'>): string {
  return `${m.timestamp} ${m.id}`
}

/** Every failed hub call, whatever the transport said: `status` is the HTTP
 * status (200 when the hub answered `{ok:false}`), `message` is the hub's own
 * sentence when it gave one — and `hubSaid` is how a caller knows which of the
 * two it holds. A synthesized `HTTP 502` is not something to show a user; the
 * hub's own sentence is the most useful thing on the screen. */
export class ApiError extends Error {
  constructor(
    public readonly status: number,
    message: string,
    /** True only when the hub's response body carried the words in `message`. */
    public readonly hubSaid: boolean = false,
    /** Parsed JSON error payload when the hub returned structured metadata (e.g. `voice_agents`). */
    public readonly body?: unknown,
  ) {
    super(message)
    this.name = 'ApiError'
  }
}

/** A revoked or foreign token. The `HubClient` that raised it has already run
 * its `onAuthFailure` hook — the app's one logout path — so callers use this
 * only to skip their own inline error path. */
export function isUnauthorized(e: unknown): boolean {
  return e instanceof ApiError && e.status === 401
}
