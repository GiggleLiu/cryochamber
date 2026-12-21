import { render, screen, waitFor } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { VisitorFeedbackBox, MAX_VISITOR_FEEDBACK_CHARS } from './VisitorFeedbackBox'
import { HubClient, type FeedbackItem } from '../api/hubClient'
import { ApiError } from '../api/types'
import { resetAppStore, useAppStore } from '../store/appStore'

function makeItem(overrides: Partial<FeedbackItem> = {}): FeedbackItem {
  return {
    id: 'fb-0001',
    author: 'guest',
    text: 'Please export CSV',
    source: 'text',
    status: 'open',
    created: '2026-12-21T10:00:00',
    ...overrides,
  }
}

beforeEach(() => {
  resetAppStore()
})

test('submits text feedback, clears the draft, and shows a confirmation notice', async () => {
  const client = new HubClient({ token: 'tok', fetch: vi.fn() })
  const submitSpy = vi.spyOn(client, 'submitFeedback').mockResolvedValue(makeItem())
  useAppStore.setState({ client })

  render(<VisitorFeedbackBox chamberId="cham-a" />)
  const input = screen.getByLabelText('Leave feedback for the owner')
  const btn = screen.getByRole('button', { name: 'Send feedback' })
  expect(btn).toBeDisabled()

  await userEvent.type(input, '  Please export CSV  ')
  expect(btn).toBeEnabled()
  await userEvent.click(btn)

  await waitFor(() => expect(submitSpy).toHaveBeenCalledWith('cham-a', 'Please export CSV'))
  expect(await screen.findByRole('status')).toHaveTextContent(
    'Feedback sent for the owner to review.',
  )
  expect(input).toHaveValue('')
  expect(btn).toBeDisabled()
})

test('surfaces hub errors inline without clearing the draft', async () => {
  const client = new HubClient({ token: 'tok', fetch: vi.fn() })
  vi.spyOn(client, 'submitFeedback').mockRejectedValue(
    new ApiError(429, 'rate limited', true),
  )
  useAppStore.setState({ client })

  render(<VisitorFeedbackBox chamberId="cham-a" />)
  const input = screen.getByLabelText('Leave feedback for the owner')
  await userEvent.type(input, 'Too fast')
  await userEvent.click(screen.getByRole('button', { name: 'Send feedback' }))

  expect(await screen.findByRole('alert')).toHaveTextContent('rate limited')
  expect(input).toHaveValue('Too fast')
})

test('validates maximum character length locally before posting', async () => {
  const client = new HubClient({ token: 'tok', fetch: vi.fn() })
  const submitSpy = vi.spyOn(client, 'submitFeedback').mockResolvedValue(makeItem())
  useAppStore.setState({ client })

  render(<VisitorFeedbackBox chamberId="cham-a" />)
  const input = screen.getByLabelText('Leave feedback for the owner')
  const oversized = 'a'.repeat(MAX_VISITOR_FEEDBACK_CHARS + 1)
  await userEvent.click(input)
  await userEvent.paste(oversized)
  await userEvent.click(screen.getByRole('button', { name: 'Send feedback' }))

  expect(await screen.findByRole('alert')).toHaveTextContent(
    `Feedback is too long (max ${MAX_VISITOR_FEEDBACK_CHARS} characters).`,
  )
  expect(submitSpy).not.toHaveBeenCalled()
})

test('resets draft and status notice when switching chambers', async () => {
  const client = new HubClient({ token: 'tok', fetch: vi.fn() })
  vi.spyOn(client, 'submitFeedback').mockResolvedValue(makeItem())
  useAppStore.setState({ client })

  const { rerender } = render(<VisitorFeedbackBox chamberId="cham-a" />)
  const input = screen.getByLabelText('Leave feedback for the owner')
  await userEvent.type(input, 'Draft for A')
  rerender(<VisitorFeedbackBox chamberId="cham-b" />)
  expect(input).toHaveValue('')
})

test('only submits on Enter when a hardware keyboard is present', async () => {
  const client = new HubClient({ token: 'tok', fetch: vi.fn() })
  const submitSpy = vi.spyOn(client, 'submitFeedback').mockResolvedValue(makeItem())
  useAppStore.setState({ client })

  // Touch device: Enter inserts a newline instead of submitting.
  vi.stubGlobal('matchMedia', vi.fn(() => ({ matches: false })))
  render(<VisitorFeedbackBox chamberId="cham-a" />)
  const input = screen.getByLabelText('Leave feedback for the owner')
  await userEvent.type(input, 'Line one{Enter}Line two')
  expect(submitSpy).not.toHaveBeenCalled()

  // Hardware keyboard: Enter submits.
  vi.stubGlobal('matchMedia', vi.fn(() => ({ matches: true })))
  await userEvent.type(input, '{Enter}')
  await waitFor(() => expect(submitSpy).toHaveBeenCalledWith('cham-a', 'Line one\nLine two'))
  vi.unstubAllGlobals()
})
