import { useCallback, useEffect, useMemo, useRef, useState } from 'react'
import { isUnauthorized, messageKey, type ChamberMessage } from '../api/types'
import { sortByKey } from '../api/hubClient'
import { useAppStore, useHubCapabilities } from '../store/appStore'

export const MAX_VISITOR_FEEDBACK_CHARS = 2000

function localIsoNow(): string {
  const now = new Date()
  const pad = (n: number) => String(n).padStart(2, '0')
  return `${now.getFullYear()}-${pad(now.getMonth() + 1)}-${pad(now.getDate())}T${pad(now.getHours())}:${pad(now.getMinutes())}:${pad(now.getSeconds())}`
}

/**
 * Isolated private stream for Discuss-only Visitors:
 * - Fetches ONLY the visitor's own past voice calls via `GET /my-calls` when
 *   supported by the hub (never touches internal dev chat or other people's calls).
 * - Polls briefly after a call ends so slow remote summaries still land cleanly.
 * - Appends private feedback submitted in this session as self-authored stream items.
 */
export function useVisitorStream({
  chamberId,
  enabled,
  activeCallHere,
  selfName,
}: {
  chamberId: string
  enabled: boolean
  activeCallHere: boolean
  selfName?: string
}) {
  const client = useAppStore((s) => s.client)
  const caps = useHubCapabilities(chamberId)
  const historySupported = caps?.visitor_call_history === true
  const [myCalls, setMyCalls] = useState<ChamberMessage[]>([])
  const [sentFeedback, setSentFeedback] = useState<ChamberMessage[]>([])
  const [loading, setLoading] = useState(false)
  const [error, setError] = useState(false)
  const prevActiveCallRef = useRef(activeCallHere)
  const myCallsCountRef = useRef(0)
  const reqSeqRef = useRef(0)
  const feedbackSeqRef = useRef(0)

  const refresh = useCallback(
    async (opts?: { silent?: boolean }) => {
      const fn = client?.chamberMyCalls
      if (!enabled || !historySupported || !fn) {
        myCallsCountRef.current = 0
        setMyCalls([])
        setLoading(false)
        setError(false)
        return 0
      }
      const seq = ++reqSeqRef.current
      if (!opts?.silent) setLoading(true)
      setError(false)
      try {
        const list = await fn.call(client, chamberId)
        if (reqSeqRef.current !== seq) return myCallsCountRef.current
        myCallsCountRef.current = list.length
        setMyCalls(list)
        return list.length
      } catch (e) {
        if (reqSeqRef.current !== seq) return myCallsCountRef.current
        if (isUnauthorized(e)) return myCallsCountRef.current
        if (!opts?.silent) setError(true)
        return myCallsCountRef.current
      } finally {
        if (reqSeqRef.current === seq) setLoading(false)
      }
    },
    [client, chamberId, enabled, historySupported],
  )

  useEffect(() => {
    reqSeqRef.current += 1
    myCallsCountRef.current = 0
    setMyCalls([])
    setSentFeedback([])
    setError(false)
    if (enabled && historySupported) {
      void refresh()
    } else {
      setLoading(false)
    }
  }, [chamberId, enabled, historySupported, refresh])

  // Reconcile private call history when a visitor's voice call ends, with
  // bounded follow-up polls so slow remote summarization still lands cleanly.
  useEffect(() => {
    const wasActive = prevActiveCallRef.current
    prevActiveCallRef.current = activeCallHere
    if (!enabled || !wasActive || activeCallHere || !historySupported) return
    const baselineCount = myCallsCountRef.current
    let cancelled = false
    const timers: ReturnType<typeof setTimeout>[] = []
    void refresh().then((count) => {
      if (cancelled || count > baselineCount) return
      for (const delayMs of [3_000, 8_000, 18_000]) {
        timers.push(
          setTimeout(() => {
            if (cancelled || myCallsCountRef.current > baselineCount) return
            void refresh({ silent: true })
          }, delayMs),
        )
      }
    })
    return () => {
      cancelled = true
      for (const id of timers) clearTimeout(id)
    }
  }, [activeCallHere, enabled, historySupported, refresh])

  const submitFeedback = useCallback(
    async (text: string) => {
      if (!client?.submitFeedback) return
      const created = await client.submitFeedback(chamberId, text)
      const seq = ++feedbackSeqRef.current
      const entry: ChamberMessage = {
        id: `visitor-feedback-${Date.now()}-${seq}`,
        chamberId,
        direction: 'inbox',
        sender: selfName ?? 'You',
        subject: '',
        body: text,
        timestamp: created?.created?.trim() || localIsoNow(),
        session: null,
        isQuestion: false,
      }
      setSentFeedback((prev) => [...prev, entry])
    },
    [chamberId, client, selfName],
  )

  const messages = useMemo(() => {
    if (!enabled) return []
    const combined = [...myCalls, ...sentFeedback]
    for (let i = 1; i < combined.length; i += 1) {
      if (messageKey(combined[i - 1]) > messageKey(combined[i])) {
        return sortByKey(combined)
      }
    }
    return combined
  }, [enabled, myCalls, sentFeedback])

  return {
    messages,
    historySupported,
    canSubmitFeedback: Boolean(client?.submitFeedback),
    loading,
    error,
    refresh,
    submitFeedback,
  }
}
