import { act, render, screen, waitFor } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { FeedbackTab, partitionFeedback } from './FeedbackTab'
import { HubClient, type FeedbackItem } from '../../api/hubClient'
import { ApiError } from '../../api/types'
import { resetAppStore, useAppStore } from '../../store/appStore'
import { emitChamberEvent } from '../../store/chamberEvents'

function item(overrides: Partial<FeedbackItem> = {}): FeedbackItem {
  return {
    id: 'fb-0001',
    author: 'guest-visitor',
    text: 'Add a calibration plot',
    source: 'voice',
    status: 'open',
    created: '2026-12-21T10:00:00',
    ...overrides,
  }
}

beforeEach(() => {
  resetAppStore()
})

test('partitionFeedback separates open and reviewed newest-first', () => {
  const { open, reviewed } = partitionFeedback([
    item({ id: 'fb-1', status: 'open' }),
    item({ id: 'fb-2', status: 'promoted', promoted_todo_id: 5 }),
    item({ id: 'fb-3', status: 'open' }),
    item({ id: 'fb-4', status: 'dismissed' }),
  ])
  expect(open.map((i) => i.id)).toEqual(['fb-3', 'fb-1'])
  expect(reviewed.map((i) => i.id)).toEqual(['fb-4', 'fb-2'])
})

test('promotes and dismisses feedback items and moves them to Reviewed', async () => {
  const client = new HubClient({ token: 'tok', fetch: vi.fn() })
  const initial = [
    item({ id: 'fb-1', text: 'Plot temperature curve', source: 'voice' }),
    item({ id: 'fb-2', text: 'Fix typo in README', source: 'text', author: 'bob' }),
  ]
  const afterDismiss = [initial[0], { ...initial[1], status: 'dismissed' as const }]
  const afterPromote = [
    {
      ...initial[0],
      status: 'promoted' as const,
      promoted_todo_id: 7,
      promoted_at: '2026-12-21T11:00',
    },
    afterDismiss[1],
  ]
  vi.spyOn(client, 'chamberFeedback')
    .mockResolvedValueOnce(initial)
    .mockResolvedValueOnce(afterDismiss)
    .mockResolvedValueOnce(afterPromote)
  const promoteSpy = vi.spyOn(client, 'promoteFeedback').mockResolvedValue({
    item: afterPromote[0],
    todo_id: 7,
    at: '2026-12-21T11:00',
    via_daemon: false,
  })
  const dismissSpy = vi.spyOn(client, 'dismissFeedback').mockResolvedValue(afterDismiss[1])
  useAppStore.setState({ client })

  render(<FeedbackTab chamberId="cham-a" />)
  expect(await screen.findByText('Plot temperature curve')).toBeInTheDocument()
  expect(screen.getByText('Fix typo in README')).toBeInTheDocument()

  // Newest-first order: item fb-2 is first, item fb-1 is second.
  const dismissButtons = screen.getAllByRole('button', { name: 'Dismiss' })
  await userEvent.click(dismissButtons[0])
  await waitFor(() => expect(dismissSpy).toHaveBeenCalledWith('cham-a', 'fb-2'))
  expect(await screen.findByText('Reviewed (1)')).toBeInTheDocument()

  await userEvent.click(screen.getByRole('button', { name: 'Promote to TODO (+1h)' }))
  await waitFor(() => expect(promoteSpy).toHaveBeenCalledWith('cham-a', 'fb-1'))
  expect(await screen.findByText('Reviewed (2)')).toBeInTheDocument()
  expect(screen.getByText('TODO #7')).toBeInTheDocument()
  expect(screen.getByText('2026-12-21 11:00')).toBeInTheDocument()
  expect(screen.getByText('Dismissed')).toBeInTheDocument()
})

test('refreshes on status SSE events without blanking the list on transient errors', async () => {
  const client = new HubClient({ token: 'tok', fetch: vi.fn() })
  const loadSpy = vi
    .spyOn(client, 'chamberFeedback')
    .mockResolvedValueOnce([item({ id: 'fb-1', text: 'Keep me visible' })])
    .mockRejectedValueOnce(new ApiError(502, 'HTTP 502'))
  useAppStore.setState({ client })

  render(<FeedbackTab chamberId="cham-a" />)
  expect(await screen.findByText('Keep me visible')).toBeInTheDocument()

  emitChamberEvent({ type: 'status', chamberId: 'cham-a' })
  await waitFor(() => expect(loadSpy).toHaveBeenCalledTimes(2))
  expect(await screen.findByRole('alert')).toHaveTextContent(/Could not load feedback/)
  expect(screen.getByText('Keep me visible')).toBeInTheDocument()
})

test('discards stale overlapping GETs while still picking up new feedback submitted during triage', async () => {
  let resolveStaleGet!: (rows: FeedbackItem[]) => void
  let resolvePostMutateGet!: (rows: FeedbackItem[]) => void
  const openItem = item({ id: 'fb-1', text: 'Stale race check' })
  const promotedItem: FeedbackItem = {
    ...openItem,
    status: 'promoted',
    promoted_todo_id: 9,
    promoted_at: '2026-12-21T12:00',
  }
  const newVisitorItem = item({ id: 'fb-2', text: 'Arrived during triage', source: 'text' })

  const client = new HubClient({ token: 'tok', fetch: vi.fn() })
  const loadSpy = vi
    .spyOn(client, 'chamberFeedback')
    .mockResolvedValueOnce([openItem])
    .mockImplementationOnce(
      () =>
        new Promise<FeedbackItem[]>((resolve) => {
          resolveStaleGet = resolve
        }),
    )
    .mockImplementationOnce(
      () =>
        new Promise<FeedbackItem[]>((resolve) => {
          resolvePostMutateGet = resolve
        }),
    )
  vi.spyOn(client, 'promoteFeedback').mockResolvedValue({
    item: promotedItem,
    todo_id: 9,
    at: '2026-12-21T12:00',
    via_daemon: false,
  })
  useAppStore.setState({ client })

  render(<FeedbackTab chamberId="cham-a" />)
  expect(await screen.findByText('Stale race check')).toBeInTheDocument()

  // Trigger an overlapping background refresh before promoting.
  emitChamberEvent({ type: 'status', chamberId: 'cham-a' })
  await waitFor(() => expect(loadSpy).toHaveBeenCalledTimes(2))

  // Promote settles BEFORE the stale GET resolves and triggers fresh GET #3.
  await userEvent.click(screen.getByRole('button', { name: 'Promote to TODO (+1h)' }))
  expect(await screen.findByText('TODO #9')).toBeInTheDocument()
  await waitFor(() => expect(loadSpy).toHaveBeenCalledTimes(3))

  // Older GET #2 settles with pre-promotion state — must be ignored.
  await act(async () => {
    resolveStaleGet([openItem])
    await Promise.resolve()
  })
  expect(screen.getByText('TODO #9')).toBeInTheDocument()
  expect(screen.queryByRole('button', { name: 'Promote to TODO (+1h)' })).toBeNull()

  // Fresh GET #3 settles with both promoted item AND new visitor feedback submitted concurrently.
  await act(async () => {
    resolvePostMutateGet([promotedItem, newVisitorItem])
    await Promise.resolve()
  })
  expect(screen.getByText('Arrived during triage')).toBeInTheDocument()
  expect(screen.getByText('TODO #9')).toBeInTheDocument()
})
