import { render, screen, waitFor } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { vi } from 'vitest'
import { PlanTab } from './PlanTab'
import { HubClient, type ChamberStatus } from '../../api/hubClient'
import { useAppStore } from '../../store/appStore'
import { ApiError } from '../../api/types'

function status(overrides: Partial<ChamberStatus> = {}): ChamberStatus {
  return {
    running: false, agent_running: false, session: 1, agent: 'pi', config_agent: 'pi',
    log_tail: '', daily_digests: [], next_wake: null, notes_html: '',
    plan_html: '<h1>Brief</h1>', plan_content: '# Brief\n', has_config: true,
    settings_rows: [], task: null, session_summary: null,
    completed: false, completion_summary: null, ...overrides,
  }
}

function ownerHub() {
  const client = new HubClient({ token: 'k', fetch: vi.fn() })
  vi.spyOn(client, 'setChamberInstructions').mockResolvedValue(undefined)
  useAppStore.setState({ client })
  return client
}

function renderTab(over: Partial<ChamberStatus> = {}, onSaved = vi.fn()) {
  return render(<PlanTab status={status(over)} chamberId="cham-a" onSaved={onSaved} />)
}

test('the instructions are rendered, not editable, until Edit is pressed', () => {
  ownerHub()
  const { container } = renderTab()
  expect(container.querySelector('.tab-html')?.innerHTML).toContain('Brief')
  expect(screen.queryByRole('textbox', { name: 'Instructions markdown' })).not.toBeInTheDocument()
  expect(screen.getByRole('button', { name: 'Edit instructions' })).toBeInTheDocument()
})

test('empty instructions say which file is missing and still offer to write one', () => {
  ownerHub()
  const { rerender } = renderTab({
    plan_html: '',
    plan_content: '',
    instructions_html: '',
    instructions_content: '',
  })
  expect(screen.getByText('No AGENTS.md in this chamber.')).toBeInTheDocument()
  expect(screen.getByRole('button', { name: 'Edit instructions' })).toBeInTheDocument()

  // V1 hubs omit instructions_* fields and reference plan.md accurately.
  rerender(<PlanTab status={status({ plan_html: '', plan_content: '' })} chamberId="cham-a" onSaved={vi.fn()} />)
  expect(screen.getByText('No plan.md in this chamber.')).toBeInTheDocument()
})

test('uneditable oversized or invalid instructions disable editing and display the error', () => {
  ownerHub()
  renderTab({
    instructions_content: '',
    instructions_html: '',
    instructions_editable: false,
    instructions_error: 'AGENTS.md is 2000000 bytes, exceeding the 1048576-byte editor limit.',
  })
  expect(screen.getByRole('alert')).toHaveTextContent(/exceeding the 1048576-byte editor limit/)
  expect(screen.queryByRole('button', { name: 'Edit instructions' })).not.toBeInTheDocument()
})

test('Edit opens the source — not the rendered HTML — and Save posts it', async () => {
  const client = ownerHub()
  const onSaved = vi.fn()
  renderTab({}, onSaved)

  await userEvent.click(screen.getByRole('button', { name: 'Edit instructions' }))
  const editor = screen.getByRole('textbox', { name: 'Instructions markdown' })
  expect(editor).toHaveValue('# Brief\n')

  await userEvent.clear(editor)
  await userEvent.type(editor, '# New brief')
  await userEvent.click(screen.getByRole('button', { name: 'Save instructions' }))

  expect(client.setChamberInstructions).toHaveBeenCalledWith('cham-a', '# New brief')
  await waitFor(() => expect(onSaved).toHaveBeenCalled())
  expect(screen.queryByRole('textbox', { name: 'Instructions markdown' })).not.toBeInTheDocument()
})

test('Cancel asks before discarding dirty edits and writes nothing', async () => {
  const client = ownerHub()
  renderTab()

  await userEvent.click(screen.getByRole('button', { name: 'Edit instructions' }))
  await userEvent.type(screen.getByRole('textbox', { name: 'Instructions markdown' }), ' extra')
  await userEvent.click(screen.getByRole('button', { name: 'Cancel' }))

  expect(screen.getByText(/discard unsaved changes/i)).toBeInTheDocument()
  await userEvent.click(screen.getByRole('button', { name: 'Keep editing' }))
  expect(screen.getByRole('textbox', { name: 'Instructions markdown' })).toHaveValue('# Brief\n extra')

  await userEvent.click(screen.getByRole('button', { name: 'Cancel' }))
  await userEvent.click(screen.getByRole('button', { name: 'Discard' }))

  expect(client.setChamberInstructions).not.toHaveBeenCalled()
  await userEvent.click(screen.getByRole('button', { name: 'Edit instructions' }))
  expect(screen.getByRole('textbox', { name: 'Instructions markdown' })).toHaveValue('# Brief\n')

  await userEvent.click(screen.getByRole('button', { name: 'Cancel' }))
  expect(screen.queryByRole('textbox', { name: 'Instructions markdown' })).not.toBeInTheDocument()
})

test('a rejected save keeps the editor open with the draft intact', async () => {
  const client = ownerHub()
  vi.mocked(client.setChamberInstructions).mockRejectedValue(
    new ApiError(413, 'instructions are 1048577 bytes; the limit is 1048576'),
  )
  const onSaved = vi.fn()
  renderTab({}, onSaved)

  await userEvent.click(screen.getByRole('button', { name: 'Edit instructions' }))
  await userEvent.type(screen.getByRole('textbox', { name: 'Instructions markdown' }), ' more')
  await userEvent.click(screen.getByRole('button', { name: 'Save instructions' }))

  expect(await screen.findByRole('alert')).toHaveTextContent('the limit is 1048576')
  expect(screen.getByRole('textbox', { name: 'Instructions markdown' })).toHaveValue('# Brief\n more')
  expect(onSaved).not.toHaveBeenCalled()
})

test('a guest client gets the instructions to read and no way to change them', () => {
  useAppStore.setState({ client: null })
  renderTab()
  expect(screen.queryByRole('button', { name: 'Edit instructions' })).not.toBeInTheDocument()
})
