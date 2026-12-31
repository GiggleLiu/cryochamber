import { act, render, screen, waitFor } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { ChamberSettingsSheet, ChamberStatusSheet, statePillLabel } from './ControlsSheet'
import { HubClient, type ChamberStatus } from '../api/hubClient'
import { useAppStore, resetAppStore } from '../store/appStore'
import { emitChamberEvent } from '../store/chamberEvents'
import { makeHubAccount, MemoryHubsBackend } from '../store/hubs'
import { chamberKey } from '../lib/hubKeys'
import { ApiError, type Chamber, type Credentials } from '../api/types'

const creds: Credentials = { token: 'k', name: 'Owner', role: 'owner' }

function makeChamber(overrides: Partial<Chamber> = {}): Chamber {
  return {
    id: 'cham-a',
    name: 'alpha',
    running: false,
    agentRunning: false,
    session: 7,
    nextWakeDisplay: null,
    completed: false,
    archived: false,
    hasOpenQuestion: false,
    ...overrides,
  }
}

function status(overrides: Partial<ChamberStatus> = {}): ChamberStatus {
  return {
    running: false,
    agent_running: false,
    session: 7,
    agent: 'opencode',
    config_agent: 'opencode',
    log_tail: '',
    daily_digests: [],
    next_wake: null,
    notes_html: '',
    plan_html: '',
    plan_content: '',
    has_config: false,
    settings_rows: [],
    task: null,
    session_summary: null,
    completed: false,
    completion_summary: null,
    ...overrides,
  }
}

function makeHub(s: ChamberStatus = status()): HubClient {
  const client = new HubClient({ token: creds.token, fetch: vi.fn() })
  vi.spyOn(client, 'chamberStatus').mockResolvedValue(s)
  vi.spyOn(client, 'chamberTodos').mockResolvedValue([])
  vi.spyOn(client, 'chamberFeedback').mockResolvedValue([])
  vi.spyOn(client, 'lifecycle').mockResolvedValue({ ok: true, message: 'Started' })
  return client
}

function renderStatusSheet(opts: { archived?: boolean; isOwner?: boolean; chamber?: Chamber } = {}) {
  const ch = opts.chamber ?? makeChamber({ archived: opts.archived ?? false })
  return render(
    <ChamberStatusSheet
      chamber={ch}
      isOwner={opts.isOwner ?? true}
      onClose={() => {}}
    />,
  )
}

function renderSettingsSheet(archived = false, onClose: () => void = () => {}) {
  return render(
    <ChamberSettingsSheet
      chamberId="cham-a"
      chamberName="alpha"
      archived={archived}
      onClose={onClose}
    />,
  )
}

function deferred<T>() {
  let resolve!: (value: T) => void
  const promise = new Promise<T>((r) => {
    resolve = r
  })
  return { promise, resolve }
}

async function settle() {
  await act(async () => {
    await Promise.resolve()
  })
}

beforeEach(() => {
  resetAppStore()
  useAppStore.setState({ creds, hubRole: 'owner', client: makeHub() })
})

test('state pill wording covers every state', () => {
  expect(statePillLabel(status({ running: true, agent_running: true }), false)).toBe('Working')
  expect(statePillLabel(status({ running: true, agent_running: false }), false)).toBe('Asleep')
  expect(statePillLabel(status({ running: false }), false)).toBe('Stopped')
  expect(statePillLabel(status({ running: true, agent_running: true }), true)).toBe('Archived')
})

describe('ChamberStatusSheet (Top Status — dynamic state + Todos/Feedback)', () => {
  test('shows live state without session or next wake, and opens directly on Todos tab for Owner', async () => {
    const hub = makeHub(
      status({ running: true, agent_running: true, session: 7, next_wake: 'in 2 h' }),
    )
    useAppStore.setState({ client: hub })
    renderStatusSheet()
    expect(await screen.findByText('Working')).toBeInTheDocument()
    expect(screen.getByRole('heading', { name: 'alpha' })).toBeInTheDocument()
    expect(screen.queryByText('#7')).toBeNull()
    expect(screen.queryByText('in 2 h')).toBeNull()
    expect(screen.queryByText('Session')).toBeNull()
    expect(screen.queryByText(/Next wake/)).toBeNull()
    expect(screen.getByRole('tab', { name: 'Todos' })).toHaveAttribute('aria-selected', 'true')
    expect(await screen.findByText('No todos in this chamber.')).toBeInTheDocument()
    expect(hub.chamberTodos).toHaveBeenCalledTimes(1)
  })

  test('stopped chamber highlights completed plan', async () => {
    useAppStore.setState({
      client: makeHub(status({ running: false, next_wake: 'in 2 h', completed: true })),
    })
    renderStatusSheet()
    expect(await screen.findByText('Stopped')).toBeInTheDocument()
    expect(screen.queryByText(/Next wake/)).toBeNull()
    expect(screen.getByText('✓ complete')).toBeInTheDocument()
  })

  test('open_feedback_count badges the Feedback tab while keeping Todos immediately visible', async () => {
    useAppStore.setState({
      client: makeHub(status({ open_feedback_count: 3 })),
    })
    renderStatusSheet()
    await screen.findByText('Stopped')
    expect(screen.getByRole('tab', { name: 'Todos' })).toHaveAttribute('aria-selected', 'true')
    const fbTab = screen.getByRole('tab', { name: /Feedback/ })
    expect(fbTab).toHaveTextContent('3')
    await userEvent.click(fbTab)
    expect(await screen.findByText('No visitor feedback yet.')).toBeInTheDocument()
  })

  test('Collaborator status sheet reads live state without GET /status and renders Todos directly with no tab bar', async () => {
    const hub = makeHub()
    useAppStore.setState({
      creds: { token: 'c', name: 'Partner', role: 'invite' },
      hubRole: 'invite',
      hubAccess: 'collaborator',
      client: hub,
    })
    renderStatusSheet({
      isOwner: false,
      chamber: makeChamber({ running: true, agentRunning: true, session: 4, nextWakeDisplay: 'in 15 m' }),
    })
    expect(screen.getByText('Working')).toBeInTheDocument()
    expect(screen.queryByText('#4')).toBeNull()
    expect(screen.queryByText('in 15 m')).toBeNull()
    expect(hub.chamberStatus).not.toHaveBeenCalled()
    expect(screen.queryByRole('button', { name: 'Stop' })).toBeNull()
    expect(screen.queryByRole('tablist')).toBeNull()
    expect(screen.queryByRole('tab', { name: 'Feedback' })).toBeNull()
    expect(screen.queryByRole('tab', { name: 'Calls' })).toBeNull()
    expect(screen.queryByText('Voice model')).toBeNull()
    expect(await screen.findByText('No todos in this chamber.')).toBeInTheDocument()
  })

  test('Owner sees flat Worker agent, Voice model, and Diagnostics inside Top Status', async () => {
    const voiceAgents = [
      { id: 'doubao-zh', name: 'Doubao', provider: 'doubao-seed-realtime', languages: ['zh'], default: true },
      { id: 'qwen-en', name: 'Jennifer', provider: 'qwen-omni-realtime', languages: ['en'], default: false },
    ]
    const workerAgents = [
      { id: 'profile:codex', name: 'Codex', runner: 'codex', default: true, configured: true },
      { id: 'profile:pi', name: 'Pi', runner: 'pi', default: false, configured: true },
    ]
    useAppStore.setState({
      client: makeHub(
        status({
          has_config: true,
          config_agent: 'profile:codex',
          log_tail: 'boot line one',
          instructions_content: '# standing',
        }),
      ),
      voiceAgents,
      workerAgents,
    })
    renderStatusSheet()
    await screen.findByText('Stopped')
    expect(screen.queryByText('Agent settings')).toBeNull()
    expect(screen.queryByRole('tab', { name: 'Calls' })).toBeNull()
    expect(screen.getByRole('combobox', { name: 'Worker agent' })).toHaveValue('profile:codex')
    expect(screen.getByRole('combobox', { name: 'Voice model' })).toHaveValue('')
    await userEvent.selectOptions(screen.getByRole('combobox', { name: 'Voice model' }), 'doubao-zh')
    expect(useAppStore.getState().voiceAgentPrefByChamber['cham-a']).toBe('doubao-zh')

    await userEvent.click(screen.getByRole('button', { name: /Diagnostics \(agent\.log\)/ }))
    expect(await screen.findByText(/boot line one/)).toBeInTheDocument()
    expect(screen.getByText('Session #7')).toBeInTheDocument()
  })

  test('Collaborator gets flat Voice model when >= 2 voice agents exist', async () => {
    const hub = makeHub()
    useAppStore.setState({
      creds: { token: 'c', name: 'Partner', role: 'invite' },
      hubRole: 'invite',
      hubAccess: 'collaborator',
      client: hub,
      voiceAgents: [
        { id: 'doubao-zh', name: 'Doubao', provider: 'doubao-seed-realtime', languages: ['zh'], default: true },
        { id: 'qwen-en', name: 'Jennifer', provider: 'qwen-omni-realtime', languages: ['en'], default: false },
      ],
    })
    renderStatusSheet({ isOwner: false })
    expect(screen.getByRole('combobox', { name: 'Voice model' })).toBeInTheDocument()
    expect(screen.queryByRole('combobox', { name: 'Worker agent' })).toBeNull()
    expect(screen.queryByRole('button', { name: /Diagnostics/ })).toBeNull()
    expect(hub.chamberStatus).not.toHaveBeenCalled()
  })

  test('Worker agent save disables Restart while in flight, and Restart clears the restart reminder', async () => {
    const hub = makeHub(status({ running: true, has_config: true, config_agent: 'profile:pi' }))
    const saveReq = deferred<{ agent: string; restart_required: boolean; override_active: boolean }>()
    vi.spyOn(hub, 'setChamberAgent').mockReturnValue(saveReq.promise)
    vi.mocked(hub.lifecycle).mockResolvedValue({ ok: true, message: 'Restarted' })
    useAppStore.setState({
      client: hub,
      workerAgents: [
        { id: 'profile:pi', name: 'Pi', runner: 'pi', default: true, configured: true },
        { id: 'profile:codex', name: 'Codex', runner: 'codex', default: false, configured: true },
      ],
    })

    renderStatusSheet()
    await screen.findByText('Asleep')

    const select = screen.getByRole('combobox', { name: 'Worker agent' })
    const restartBtn = screen.getByRole('button', { name: 'Restart' })
    const changePromise = userEvent.selectOptions(select, 'profile:codex')
    await waitFor(() => expect(restartBtn).toBeDisabled())

    saveReq.resolve({ agent: 'profile:codex', restart_required: true, override_active: false })
    await changePromise
    expect(await screen.findByText(/Restart this chamber/)).toBeInTheDocument()
    expect(restartBtn).not.toBeDisabled()

    await userEvent.click(restartBtn)
    await waitFor(() => expect(hub.lifecycle).toHaveBeenCalledWith('cham-a', 'restart'))
    expect(screen.queryByText(/Restart this chamber/)).toBeNull()
  })

  test('Owner still sees Voice model when GET /status fails', async () => {
    const hub = makeHub()
    vi.mocked(hub.chamberStatus).mockRejectedValue(new ApiError(500, 'HTTP 500'))
    useAppStore.setState({
      client: hub,
      voiceAgents: [
        { id: 'doubao-zh', name: 'Doubao', provider: 'doubao-seed-realtime', languages: ['zh'], default: true },
        { id: 'qwen-en', name: 'Jennifer', provider: 'qwen-omni-realtime', languages: ['en'], default: false },
      ],
    })
    renderStatusSheet()
    expect(await screen.findByRole('alert')).toHaveTextContent('Could not load alpha')
    expect(screen.getByRole('combobox', { name: 'Voice model' })).toBeInTheDocument()
    expect(screen.queryByRole('combobox', { name: 'Worker agent' })).toBeNull()
    expect(screen.queryByRole('button', { name: /Diagnostics/ })).toBeNull()
  })

  test('stopped chamber offers Start and Archive; running offers Stop and Restart; archived offers Unarchive', async () => {
    const { unmount } = renderStatusSheet()
    await screen.findByText('Stopped')
    expect(screen.getByRole('button', { name: 'Start' })).toBeInTheDocument()
    expect(screen.getByRole('button', { name: 'Archive' })).toBeInTheDocument()
    expect(screen.queryByRole('button', { name: 'Stop' })).toBeNull()
    unmount()

    useAppStore.setState({ client: makeHub(status({ running: true, agent_running: true })) })
    const r2 = renderStatusSheet()
    await screen.findByText('Working')
    expect(screen.getByRole('button', { name: 'Stop' })).toBeInTheDocument()
    expect(screen.getByRole('button', { name: 'Restart' })).toBeInTheDocument()
    r2.unmount()

    renderStatusSheet({ archived: true })
    await screen.findByText('Archived')
    expect(screen.getByRole('button', { name: 'Unarchive' })).toBeInTheDocument()
    for (const name of ['Start', 'Stop', 'Restart', 'Archive']) {
      expect(screen.queryByRole('button', { name })).toBeNull()
    }
  })

  test('Start posts start, re-reads status without optimistic UI, and shows hub notice', async () => {
    const hub = useAppStore.getState().client as HubClient
    const refetch = deferred<ChamberStatus>()
    renderStatusSheet()
    await screen.findByText('Stopped')
    vi.mocked(hub.chamberStatus).mockReturnValue(refetch.promise)
    await userEvent.click(screen.getByRole('button', { name: 'Start' }))
    expect(hub.lifecycle).toHaveBeenCalledWith('cham-a', 'start')
    await waitFor(() => expect(hub.chamberStatus).toHaveBeenCalledTimes(2))
    expect(screen.getByText('Stopped')).toBeInTheDocument()
    refetch.resolve(status({ running: true, agent_running: true }))
    expect(await screen.findByText('Working')).toBeInTheDocument()
    expect(screen.getByRole('status')).toHaveTextContent('Started')
  })

  test('Stop asks first when working, stops immediately when asleep', async () => {
    const workingHub = makeHub(status({ running: true, agent_running: true }))
    useAppStore.setState({ client: workingHub })
    const { unmount } = renderStatusSheet()
    await screen.findByText('Working')
    await userEvent.click(screen.getByRole('button', { name: 'Stop' }))
    expect(workingHub.lifecycle).not.toHaveBeenCalled()
    expect(screen.getByText(/while the agent is working/i)).toBeInTheDocument()
    await userEvent.click(screen.getByRole('button', { name: 'Stop alpha' }))
    expect(workingHub.lifecycle).toHaveBeenCalledWith('cham-a', 'stop')
    unmount()

    const asleepHub = makeHub(status({ running: true, agent_running: false }))
    useAppStore.setState({ client: asleepHub })
    renderStatusSheet()
    await screen.findByText('Asleep')
    await userEvent.click(screen.getByRole('button', { name: 'Stop' }))
    expect(asleepHub.lifecycle).toHaveBeenCalledWith('cham-a', 'stop')
  })

  test('a refusal outlives status SSE refetches and a status event refreshes live', async () => {
    const hub = useAppStore.getState().client as HubClient
    vi.mocked(hub.lifecycle).mockRejectedValue(
      new ApiError(200, 'Unarchive the chamber before launching it', true),
    )
    renderStatusSheet()
    await screen.findByText('Stopped')
    await userEvent.click(screen.getByRole('button', { name: 'Start' }))
    await screen.findByRole('alert')
    emitChamberEvent({ type: 'status', chamberId: 'cham-a' })
    await settle()
    expect(hub.chamberStatus).toHaveBeenCalledTimes(3)
    expect(screen.getByRole('alert')).toHaveTextContent(
      'Unarchive the chamber before launching it',
    )
  })

  test('a status event for another chamber is ignored and unmount unsubscribes', async () => {
    const hub = useAppStore.getState().client as HubClient
    const { unmount } = renderStatusSheet()
    await screen.findByText('Stopped')
    emitChamberEvent({ type: 'status', chamberId: 'cham-b' })
    await settle()
    expect(hub.chamberStatus).toHaveBeenCalledTimes(1)
    unmount()
    emitChamberEvent({ type: 'status', chamberId: 'cham-a' })
    await settle()
    expect(hub.chamberStatus).toHaveBeenCalledTimes(1)
  })
})

describe('ChamberSettingsSheet (⋯ — room/storage settings)', () => {
  test('renders Project folders, Config details, and Danger zone without Worker agent, Diagnostics, State, or Todos', async () => {
    useAppStore.setState({
      client: makeHub(
        status({
          has_config: true,
          config_agent: 'codex',
          project_dirs: ['/home/user/repo'],
          log_tail: 'boot line one',
          instructions_content: '# standing',
          instructions_html: '<p>standing</p>',
          settings_rows: [
            { key: 'agent', value: 'codex', kind: 'scalar' },
            { key: 'watch_dirs', value: '["messages/inbox"]', kind: 'scalar' },
            { key: 'provider', value: 'anthropic · env: ANTHROPIC_API_KEY', kind: 'section' },
          ],
        }),
      ),
    })
    renderSettingsSheet()
    expect(await screen.findByText('/home/user/repo')).toBeInTheDocument()
    expect(screen.getByText('anthropic · env: ANTHROPIC_API_KEY')).toBeInTheDocument()
    expect(screen.queryByText('["messages/inbox"]')).toBeNull()
    // Agent runner & Diagnostics live in Top Status -> Agent settings, not here.
    expect(screen.queryByRole('combobox', { name: 'Worker agent' })).toBeNull()
    expect(screen.queryByRole('combobox', { name: 'Agent' })).toBeNull()
    expect(screen.queryByRole('button', { name: /Diagnostics/ })).toBeNull()
    // No redundant State / Todos / Workspace / AGENTS.md editor in Settings.
    expect(screen.queryByText('Stopped')).toBeNull()
    expect(screen.queryByRole('button', { name: /Workspace/ })).toBeNull()
    expect(screen.queryByRole('button', { name: /Instructions/ })).toBeNull()
    expect(screen.getByText('Danger zone')).toBeInTheDocument()
  })

  test('Reset chamber asks first with v1/v2 copy and Delete prunes the store and closes', async () => {
    const hub = makeHub(
      status({ managed_by_hub: true, instructions_content: '', instructions_editable: true }),
    )
    useAppStore.setState({
      client: hub,
      chambers: [makeChamber()],
      view: { name: 'conversation', chamberId: 'cham-a' },
    })
    const onClose = vi.fn()
    renderSettingsSheet(false, onClose)
    await screen.findByText('Danger zone')
    await userEvent.click(screen.getByText('Danger zone'))

    await userEvent.click(screen.getByRole('button', { name: 'Reset chamber…' }))
    expect(
      screen.getByText(
        /permanently clears all messages, call history, todos, visitor feedback, and logs/,
      ),
    ).toBeInTheDocument()
    await userEvent.click(screen.getByRole('button', { name: 'Cancel' }))
    expect(hub.lifecycle).not.toHaveBeenCalled()

    await userEvent.click(screen.getByRole('button', { name: 'Delete chamber…' }))
    await userEvent.click(screen.getByRole('button', { name: 'Delete alpha' }))
    expect(hub.lifecycle).toHaveBeenCalledWith('cham-a', 'delete')
    await waitFor(() => expect(onClose).toHaveBeenCalledTimes(1))
    expect(useAppStore.getState().chambers).toEqual([])
    expect(useAppStore.getState().view).toEqual({ name: 'projects' })
    expect(hub.chamberStatus).toHaveBeenCalledTimes(1)
  })

  test('Delete chamber disables while in an active call and adapts copy for external chambers', async () => {
    useAppStore.setState({
      client: makeHub(status({ managed_by_hub: false })),
      activeCallChamberId: 'cham-a',
    })
    renderSettingsSheet()
    await screen.findByText('Danger zone')
    await userEvent.click(screen.getByText('Danger zone'))
    expect(screen.getByRole('button', { name: 'Delete chamber…' })).toBeDisabled()

    act(() => {
      useAppStore.setState({ activeCallChamberId: null })
    })
    await userEvent.click(screen.getByRole('button', { name: 'Delete chamber…' }))
    expect(screen.getByText(/Files on disk are kept/)).toBeInTheDocument()
  })

  test('a failed status load stays inline in the settings sheet', async () => {
    const hub = useAppStore.getState().client as HubClient
    vi.mocked(hub.chamberStatus).mockRejectedValue(new ApiError(500, 'HTTP 500'))
    renderSettingsSheet()
    expect(await screen.findByRole('alert')).toHaveTextContent(
      'Could not load alpha. Check your connection and try again.',
    )
    expect(screen.getByRole('dialog', { name: 'Chamber settings' })).toBeInTheDocument()
  })
})

describe('app mode', () => {
  const hubA = makeHubAccount({
    url: 'http://a.local:1',
    token: 'ta',
    trust: { kind: 'plain-http' },
  })
  const hubB = makeHubAccount({
    url: 'http://b.local:2',
    token: 'tb',
    trust: { kind: 'plain-http' },
  })
  const keyA = chamberKey(hubA.id, 'cham-a')

  function enterAppMode(s: ChamberStatus = status()): string[] {
    const calls: string[] = []
    const fetchFn = (async (url: RequestInfo | URL, init?: RequestInit) => {
      const target = String(url)
      calls.push(`${init?.method ?? 'GET'} ${target}`)
      if (target.endsWith('/status')) return new Response(JSON.stringify(s), { status: 200 })
      if (target.endsWith('/todos')) {
        return new Response(
          JSON.stringify([
            { id: 1, text: 'sweep the decoders', at: null, done: false, claimed: false },
          ]),
          { status: 200 },
        )
      }
      return new Response(JSON.stringify({ ok: true, message: 'Started' }), { status: 200 })
    }) as typeof fetch
    useAppStore
      .getState()
      .initApp(
        [hubA, hubB],
        new MemoryHubsBackend(),
        (h) => new HubClient({ token: h.token, baseUrl: h.url, fetch: fetchFn }),
      )
    return calls
  }

  test('status sheet and settings sheet reach only the hub named by the chamber key', async () => {
    const calls = enterAppMode(
      status({
        running: false,
        has_config: true,
        config_agent: 'profile:codex',
        settings_rows: [{ key: 'watch_dirs', value: '["messages/inbox"]', kind: 'scalar' }],
      }),
    )
    useAppStore.setState({
      workerAgentsByHub: {
        [hubA.id]: [
          { id: 'profile:codex', name: 'Codex', runner: 'codex', default: true, configured: true },
          { id: 'profile:pi', name: 'Pi', runner: 'pi', default: false, configured: true },
        ],
      },
    })
    const { unmount } = render(
      <ChamberStatusSheet
        chamber={makeChamber({ id: keyA, hubId: hubA.id })}
        isOwner
        onClose={() => {}}
      />,
    )
    expect(await screen.findByText('sweep the decoders')).toBeInTheDocument()
    await userEvent.click(screen.getByRole('button', { name: 'Start' }))
    expect(await screen.findByText('Started')).toBeInTheDocument()
    await userEvent.selectOptions(await screen.findByRole('combobox', { name: 'Worker agent' }), 'profile:pi')
    await waitFor(() => expect(calls).toContain('POST http://a.local:1/api/chambers/cham-a/agent'))
    expect(calls).toContain('GET http://a.local:1/api/chambers/cham-a/status')
    expect(calls).toContain('GET http://a.local:1/api/chambers/cham-a/todos')
    expect(calls).toContain('POST http://a.local:1/api/chambers/cham-a/start')
    expect(calls.some((c) => c.includes('b.local'))).toBe(false)
    unmount()

    render(
      <ChamberSettingsSheet
        chamberId={keyA}
        chamberName="alpha"
        archived={false}
        onClose={() => {}}
      />,
    )
    expect(await screen.findByText('Danger zone')).toBeInTheDocument()
    expect(calls.some((c) => c.includes('b.local'))).toBe(false)
  })
})
