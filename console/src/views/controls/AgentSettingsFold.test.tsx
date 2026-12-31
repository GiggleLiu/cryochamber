import { render, screen, waitFor } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { vi } from 'vitest'
import { AgentSettingsFold } from './AgentSettingsFold'
import { HubClient, type ChamberStatus } from '../../api/hubClient'
import { resetAppStore, useAppStore } from '../../store/appStore'
import { ApiError } from '../../api/types'

function status(overrides: Partial<ChamberStatus> = {}): ChamberStatus {
  return {
    running: false,
    agent_running: false,
    session: 1,
    agent: 'opencode',
    config_agent: 'opencode',
    log_tail: '',
    daily_digests: [],
    next_wake: null,
    notes_html: '',
    plan_html: '',
    plan_content: '',
    has_config: true,
    settings_rows: [],
    task: null,
    session_summary: null,
    completed: false,
    completion_summary: null,
    ...overrides,
  }
}

function ownerHub() {
  const client = new HubClient({ token: 'k', fetch: vi.fn() })
  vi.spyOn(client, 'setChamberAgent').mockImplementation(async (_id, agent) => ({
    agent,
    restart_required: false,
    override_active: false,
  }))
  useAppStore.setState({ client })
  return client
}

beforeEach(() => {
  resetAppStore()
})

test('Agent settings renders read-only Worker agent when 0 or 1 server profiles exist and opens Diagnostics', async () => {
  ownerHub()
  const onOpenDiagnostics = vi.fn()
  const { rerender } = render(
    <AgentSettingsFold
      chamberId="cham-a"
      isOwner
      status={status({ has_config: true, config_agent: 'opencode' })}
      onAgentChanged={vi.fn()}
      onOpenDiagnostics={onOpenDiagnostics}
    />,
  )
  expect(screen.queryByText('Agent settings')).toBeNull()
  expect(screen.queryByRole('combobox', { name: 'Worker agent' })).toBeNull()
  expect(screen.getByText('Worker agent')).toBeInTheDocument()
  expect(screen.getByText('opencode')).toBeInTheDocument()

  // Unconfigured PATH runners from older hubs (`configured: false`) stay read-only too.
  useAppStore.setState({
    workerAgents: [
      { id: 'pi', name: 'pi', runner: 'pi', default: true, configured: false },
      { id: 'codex', name: 'codex', runner: 'codex', default: false, configured: false },
    ],
  })
  rerender(
    <AgentSettingsFold
      chamberId="cham-a"
      isOwner
      status={status({ has_config: true, config_agent: 'opencode' })}
      onAgentChanged={vi.fn()}
      onOpenDiagnostics={onOpenDiagnostics}
    />,
  )
  expect(screen.queryByRole('combobox', { name: 'Worker agent' })).toBeNull()
  expect(screen.getByText('opencode')).toBeInTheDocument()

  // Single configured server profile also renders as read-only display name (no hardcoded fallback choices).
  useAppStore.setState({
    workerAgents: [
      { id: 'profile:codex-fast', name: 'Codex (GPT-5.5)', runner: 'codex', default: true, configured: true },
    ],
  })
  rerender(
    <AgentSettingsFold
      chamberId="cham-a"
      isOwner
      status={status({ has_config: true, config_agent: 'profile:codex-fast' })}
      onAgentChanged={vi.fn()}
      onOpenDiagnostics={onOpenDiagnostics}
    />,
  )
  expect(screen.queryByRole('combobox', { name: 'Worker agent' })).toBeNull()
  expect(screen.getByText('Codex (GPT-5.5)')).toBeInTheDocument()

  await userEvent.click(screen.getByRole('button', { name: /Diagnostics/ }))
  expect(onOpenDiagnostics).toHaveBeenCalledTimes(1)
})

const TWO_PROFILES = [
  { id: 'profile:codex-fast', name: 'Codex (GPT-5.5)', runner: 'codex', default: true, configured: true },
  { id: 'profile:pi-deep', name: 'Pi Deep', runner: 'pi', default: false, configured: true },
  { id: 'profile:agy', name: 'Antigravity', runner: 'agy', default: false, configured: true },
]

test('Worker agent selector lists only server-configured profiles plus current custom command and refetches status', async () => {
  const client = ownerHub()
  const onAgentChanged = vi.fn()
  useAppStore.setState({ workerAgents: TWO_PROFILES })
  render(
    <AgentSettingsFold
      chamberId="cham-a"
      isOwner
      status={status({ has_config: true, agent: 'pi --thinking high', config_agent: 'pi --thinking high' })}
      onAgentChanged={onAgentChanged}
    />,
  )
  const select = screen.getByRole('combobox', { name: 'Worker agent' })
  expect(select).toHaveValue('pi --thinking high')
  expect(Array.from(select.querySelectorAll('option')).map((o) => o.value)).toEqual([
    'pi --thinking high',
    'profile:codex-fast',
    'profile:pi-deep',
    'profile:agy',
  ])

  await userEvent.selectOptions(select, 'profile:agy')
  expect(client.setChamberAgent).toHaveBeenCalledWith('cham-a', 'profile:agy')
  await waitFor(() => expect(onAgentChanged).toHaveBeenCalled())
  expect(select).toHaveValue('profile:agy')
})

test('running chamber shows restart hint, override hint, and restores runner on error', async () => {
  const client = ownerHub()
  useAppStore.setState({ workerAgents: TWO_PROFILES })
  vi.mocked(client.setChamberAgent).mockResolvedValueOnce({
    agent: 'profile:agy',
    restart_required: true,
    override_active: false,
  })
  const { rerender } = render(
    <AgentSettingsFold
      chamberId="cham-a"
      isOwner
      status={status({ has_config: true, agent: 'profile:pi-deep', config_agent: 'profile:pi-deep', running: true })}
      onAgentChanged={vi.fn()}
    />,
  )
  await userEvent.selectOptions(screen.getByRole('combobox', { name: 'Worker agent' }), 'profile:agy')
  expect(await screen.findByRole('status')).toHaveTextContent('Restart this chamber')

  vi.mocked(client.setChamberAgent).mockResolvedValueOnce({
    agent: 'profile:codex-fast',
    restart_required: true,
    override_active: true,
  })
  rerender(
    <AgentSettingsFold
      chamberId="cham-a"
      isOwner
      status={status({ has_config: true, agent: 'pi', config_agent: 'profile:agy', running: true })}
      onAgentChanged={vi.fn()}
    />,
  )
  await userEvent.selectOptions(screen.getByRole('combobox', { name: 'Worker agent' }), 'profile:codex-fast')
  const hint = await screen.findByRole('status')
  expect(hint).toHaveTextContent('cryo start --agent pi')
  expect(hint).toHaveTextContent('wins until it is started again without the flag')

  vi.mocked(client.setChamberAgent).mockRejectedValueOnce(
    new ApiError(400, 'invalid agent command: Agent command is empty'),
  )
  await userEvent.selectOptions(screen.getByRole('combobox', { name: 'Worker agent' }), 'profile:pi-deep')
  expect(await screen.findByRole('alert')).toHaveTextContent('invalid agent command')
  expect(screen.getByRole('combobox', { name: 'Worker agent' })).toHaveValue('profile:codex-fast')
})

test('status poll resyncs Worker agent and re-picking the active runner is a no-op', async () => {
  const client = ownerHub()
  useAppStore.setState({ workerAgents: TWO_PROFILES })
  const { rerender } = render(
    <AgentSettingsFold
      chamberId="cham-a"
      isOwner
      status={status({ has_config: true, agent: 'profile:pi-deep', config_agent: 'profile:pi-deep' })}
      onAgentChanged={vi.fn()}
    />,
  )
  await userEvent.selectOptions(screen.getByRole('combobox', { name: 'Worker agent' }), 'profile:pi-deep')
  expect(client.setChamberAgent).not.toHaveBeenCalled()

  rerender(
    <AgentSettingsFold
      chamberId="cham-a"
      isOwner
      status={status({ has_config: true, agent: 'profile:codex-fast', config_agent: 'profile:codex-fast' })}
      onAgentChanged={vi.fn()}
    />,
  )
  expect(screen.getByRole('combobox', { name: 'Worker agent' })).toHaveValue('profile:codex-fast')
})

test('configured worker profiles render display names and submit profile ids', async () => {
  const client = ownerHub()
  useAppStore.setState({
    workerAgents: [
      { id: 'profile:codex-fast', name: 'Codex (GPT-5.5)', runner: 'codex', default: true, configured: true },
      { id: 'profile:pi-deep', name: 'Pi Deep', runner: 'pi', default: false, configured: true },
    ],
  })
  render(
    <AgentSettingsFold
      chamberId="cham-a"
      isOwner
      status={status({ has_config: true, agent: 'pi --thinking high', config_agent: 'pi --thinking high' })}
      onAgentChanged={vi.fn()}
    />,
  )
  const select = screen.getByRole('combobox', { name: 'Worker agent' })
  expect(select).toHaveValue('pi --thinking high')
  expect(screen.getByRole('option', { name: 'Codex (GPT-5.5)' })).toHaveValue('profile:codex-fast')
  await userEvent.selectOptions(select, 'profile:codex-fast')
  expect(client.setChamberAgent).toHaveBeenCalledWith('cham-a', 'profile:codex-fast')
})

test('Voice model shows read-only label for 1 voice agent, selector for >= 2, and scopes strictly per chamber', async () => {
  const voiceAgents = [
    {
      id: 'doubao-zh',
      name: 'Doubao',
      provider: 'doubao-seed-realtime',
      languages: ['zh'],
      default: true,
    },
    {
      id: 'qwen-en',
      name: 'Jennifer',
      provider: 'qwen-omni-realtime',
      languages: ['en'],
      default: false,
    },
  ]
  const langSpy = vi.spyOn(navigator, 'languages', 'get').mockReturnValue(['en-US'])
  try {
    ownerHub()
    useAppStore.setState({ voiceAgents: [voiceAgents[0]], voiceAgentPrefByChamber: {} })
    const { rerender } = render(
      <AgentSettingsFold
        chamberId="cham-a"
        isOwner
        status={status({ has_config: true })}
        onAgentChanged={vi.fn()}
      />,
    )
    expect(screen.queryByRole('combobox', { name: 'Voice model' })).toBeNull()
    expect(screen.getByText('Voice model')).toBeInTheDocument()
    expect(screen.getByText('Doubao (中文)')).toBeInTheDocument()

    // 2+ voice agents: shows Auto (Jennifer) and persists strictly for cham-a.
    useAppStore.setState({ voiceAgents })
    rerender(
      <AgentSettingsFold
        chamberId="cham-a"
        isOwner
        status={status({ has_config: true })}
        onAgentChanged={vi.fn()}
      />,
    )
    const selectA = screen.getByRole('combobox', { name: 'Voice model' })
    expect(selectA).toHaveValue('')
    expect(screen.getByRole('option', { name: 'Auto (Jennifer)' })).toBeInTheDocument()
    await userEvent.selectOptions(selectA, 'doubao-zh')
    expect(useAppStore.getState().voiceAgentPrefByChamber['cham-a']).toBe('doubao-zh')
    expect(useAppStore.getState().voiceAgentPrefByChamber['cham-b']).toBeUndefined()

    // A second chamber on the same hub keeps its own independent preference.
    rerender(
      <AgentSettingsFold
        chamberId="cham-b"
        isOwner
        status={status({ has_config: true })}
        onAgentChanged={vi.fn()}
      />,
    )
    const selectB = screen.getByRole('combobox', { name: 'Voice model' })
    expect(selectB).toHaveValue('')
    await userEvent.selectOptions(selectB, 'qwen-en')
    expect(useAppStore.getState().voiceAgentPrefByChamber['cham-b']).toBe('qwen-en')
    expect(useAppStore.getState().voiceAgentPrefByChamber['cham-a']).toBe('doubao-zh')

    // Multi-cryohub app mode scopes by composite `<hubId>:<chamberId>`.
    const hubB = 'deadbeef'
    useAppStore.setState({ voiceAgentsByHub: { [hubB]: voiceAgents } })
    rerender(
      <AgentSettingsFold
        chamberId={`${hubB}:cham-a`}
        isOwner
        status={status({ has_config: true })}
        onAgentChanged={vi.fn()}
      />,
    )
    const appSelect = screen.getByRole('combobox', { name: 'Voice model' })
    expect(appSelect).toHaveValue('')
    await userEvent.selectOptions(appSelect, 'doubao-zh')
    expect(useAppStore.getState().voiceAgentPrefByChamber[`${hubB}:cham-a`]).toBe('doubao-zh')
  } finally {
    langSpy.mockRestore()
  }
})

test('Collaborator sees flat Voice model row when >= 1 voice agent exists', async () => {
  const voiceAgents = [
    { id: 'doubao-zh', name: 'Doubao', provider: 'doubao-seed-realtime', languages: ['zh'], default: true },
    { id: 'qwen-en', name: 'Jennifer', provider: 'qwen-omni-realtime', languages: ['en'], default: false },
  ]
  useAppStore.setState({ voiceAgents: [] })
  const { rerender } = render(
    <AgentSettingsFold chamberId="cham-a" isOwner={false} status={null} />,
  )
  expect(screen.queryByText('Voice model')).toBeNull()

  useAppStore.setState({ voiceAgents: [voiceAgents[0]] })
  rerender(<AgentSettingsFold chamberId="cham-a" isOwner={false} status={null} />)
  expect(screen.getByText('Voice model')).toBeInTheDocument()
  expect(screen.getByText('Doubao (中文)')).toBeInTheDocument()
  expect(screen.queryByRole('combobox', { name: 'Voice model' })).toBeNull()

  useAppStore.setState({ voiceAgents })
  rerender(<AgentSettingsFold chamberId="cham-a" isOwner={false} status={null} />)
  expect(screen.getByRole('combobox', { name: 'Voice model' })).toBeInTheDocument()
  expect(screen.queryByRole('combobox', { name: 'Worker agent' })).toBeNull()
  expect(screen.queryByRole('button', { name: /Diagnostics/ })).toBeNull()
})
