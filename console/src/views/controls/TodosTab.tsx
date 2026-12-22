import { useCallback, useEffect, useState } from 'react'
import type { TodoItem } from '../../api/hubClient'
import { useAppStore } from '../../store/appStore'
import { subscribeChamberEvents } from '../../store/chamberEvents'
import { ApiError, isUnauthorized } from '../../api/types'
import { AlertCircle } from '../../components/Icon'
import { useI18n, type MessageKey } from '../../lib/i18n'

/**
 * Active (`claimed`) tasks first so what the worker is doing right now reads
 * at the top, followed by upcoming scheduled TODOs ordered by `at` (undated
 * last, then id); done newest-first for quick history scanning.
 */
export function sortTodos(items: TodoItem[]): { pending: TodoItem[]; done: TodoItem[] } {
  const pending = items
    .filter((t) => !t.done)
    .slice()
    .sort((a, b) => {
      if (a.claimed !== b.claimed) return a.claimed ? -1 : 1
      if (a.at && b.at) return a.at < b.at ? -1 : a.at > b.at ? 1 : 0
      if (a.at) return -1
      if (b.at) return 1
      return a.id - b.id
    })
  const done = items
    .filter((t) => t.done)
    .slice()
    .sort((a, b) => b.id - a.id)
  return { pending, done }
}

/** Read-only, exactly as in the control panel: todos are the agent's own
 * schedule, and editing them behind its back is how a wake gets lost. */
export function TodosTab({ chamberId }: { chamberId: string }) {
  const { t } = useI18n()
  const client = useAppStore((s) => s.client)
  const [items, setItems] = useState<TodoItem[] | null>(null)
  // The tab's own error slot: the sheet's `loadError`/`actionError` belong to
  // the status load and the lifecycle buttons, and a todo fetch failing must
  // not overwrite either of them.
  const [errorKey, setErrorKey] = useState<MessageKey | null>(null)

  const load = useCallback(async () => {
    if (!client) return
    try {
      setItems(await client.chamberTodos(chamberId))
      setErrorKey(null)
    } catch (e) {
      if (isUnauthorized(e)) return
      setErrorKey(
        e instanceof ApiError && e.status === 403 ? 'todos.olderHubForbidden' : 'todos.loadError',
      )
    }
  }, [client, chamberId])

  useEffect(() => {
    void load()
  }, [load])

  useEffect(
    () =>
      subscribeChamberEvents(chamberId, (ev) => {
        if (ev.type === 'status') void load()
      }),
    [chamberId, load],
  )

  // A failed *refresh* must not blank a list that is already on screen: status
  // events arrive every few seconds while a session runs, and one flaky reply
  // would otherwise flicker the whole panel into an error line and back.
  const alert = errorKey ? (
    <p className="alert" role="alert">
      <AlertCircle size={18} />
      <span className="alert-body">{t(errorKey)}</span>
    </p>
  ) : null
  if (items === null) return alert ?? <p className="tab-empty">{t('common.loading')}</p>
  if (items.length === 0) {
    return (
      <>
        {alert}
        <p className="tab-empty">{t('todos.empty')}</p>
      </>
    )
  }

  const { pending, done } = sortTodos(items)
  const row = (tItem: TodoItem) => (
    <li className={`todo-row${tItem.done ? ' is-done' : ''}`} key={tItem.id}>
      <span className="todo-text">{tItem.text}</span>
      {tItem.at && <span className="todo-when">{tItem.at}</span>}
      {!tItem.done && tItem.claimed && (
        <span className="todo-claimed" aria-label={t('todos.inProgress')}>{t('todos.inProgress')}</span>
      )}
    </li>
  )

  return (
    <>
      {alert}
      {pending.length > 0 && <ul className="todo-list">{pending.map(row)}</ul>}
      {done.length > 0 && (
        <details className="todo-history">
          <summary>{t('todos.history', { count: done.length })}</summary>
          <ul className="todo-list">{done.map(row)}</ul>
        </details>
      )}
    </>
  )
}
