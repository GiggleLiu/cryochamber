import { act, render, screen, waitFor } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { ControlsSheet, statePillLabel } from './ControlsSheet'
import { HubClient, type ChamberStatus } from '../api/hubClient'
import { useAppStore, resetAppStore } from '../store/appStore'
import { emitChamberEvent } from '../store/chamberEvents'
import { makeHubAccount, MemoryHubsBackend } from '../store/hubs'
import { chamberKey } from '../lib/hubKeys'
import { ApiError } from '../api/types'
import type { Credentials } from '../api/types'

const creds: Credentials = { token: 'k', name: 'Owner', role: 'owner' }

function status(overrides: Partial<ChamberStatus> = {}): ChamberStatus {
  return {
    running: false, agent_running: false, session: 7, agent: 'opencode', config_agent: 'opencode',
    log_tail: '', daily_digests: [], next_wake: null,
    notes_html: '', plan_html: '', plan_content: '', has_config: false, settings_rows: [],
    task: null, session_summary: null, completed: false, completion_summary: null,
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

function renderSheet(archived = false) {
  return render(
    <ControlsSheet
      chamberId="cham-a"
      chamberName="alpha"
      archived={archived}
      onClose={() => {}}
    />,
  )
}

/** A promise the test decides when to settle, so the window between a POST
 * answering and the refetch answering can be inspected. */
function deferred<T>() {
  let resolve!: (value: T) => void
  const promise = new Promise<T>((r) => {
    resolve = r
  })
  return { promise, resolve }
}

/** Let every already-resolved promise and its re-render finish. */
async function settle() {
  await act(async () => {
    await Promise.resolve()
  })
}

beforeEach(() => {
  resetAppStore()
  useAppStore.setState({ creds, hubRole: 'owner', client: makeHub() })
})

test('the status group names the chamber and its state, and nothing that belongs to the log', async () => {
  useAppStore.setState({
    client: makeHub(status({ running: true, agent_running: true, next_wake: 'in 2 h', session_summary: 'swept the decoders' })),
  })
  renderSheet()
  expect(await screen.findByText('Working')).toBeInTheDocument()
  // The sheet is titled by the chamber, the way the gear's sheet is titled by
  // what it is about.
  expect(screen.getByRole('heading', { name: 'alpha' })).toBeInTheDocument()
  expect(screen.getByText('in 2 h')).toBeInTheDocument()
  // The session number and the agent's summary are the log's business now:
  // the controls sheet is opened for the state and the buttons, and must not
  // scroll to reach them.
  expect(screen.queryByText('#7')).toBeNull()
  expect(screen.queryByText('swept the decoders')).toBeNull()
  expect(screen.queryByText(/^Session/)).toBeNull()
})

test('a stopped chamber hides the wake line and a completed plan is called out', async () => {
  useAppStore.setState({ client: makeHub(status({ running: false, next_wake: 'in 2 h', completed: true })) })
  renderSheet()
  expect(await screen.findByText('Stopped')).toBeInTheDocument()
  expect(screen.queryByText(/Next wake/)).toBeNull()
  expect(screen.getByText('✓ complete')).toBeInTheDocument()
})

test('state pill wording covers every state', () => {
  expect(statePillLabel(status({ running: true, agent_running: true }), false)).toBe('Working')
  expect(statePillLabel(status({ running: true, agent_running: false }), false)).toBe('Asleep')
  expect(statePillLabel(status({ running: false }), false)).toBe('Stopped')
  // Archived wins: an archived chamber is put away whatever its runtime says.
  expect(statePillLabel(status({ running: true, agent_running: true }), true)).toBe('Archived')
})

describe('lifecycle row', () => {
  test('a stopped chamber offers Start and Archive, with Reset chamber tucked inside Danger zone', async () => {
    renderSheet()
    await screen.findByText('Stopped')
    expect(screen.getByRole('button', { name: 'Start' })).toBeInTheDocument()
    expect(screen.getByRole('button', { name: 'Archive' })).toBeInTheDocument()
    expect(screen.getByText('Danger zone').closest('details')).not.toHaveAttribute('open')
    expect(screen.getByRole('button', { name: 'Reset chamber…' })).toBeInTheDocument()
    expect(screen.queryByRole('button', { name: 'Stop' })).toBeNull()
  })

  test('a running chamber offers Stop and Restart, with Reset chamber tucked inside Danger zone', async () => {
    useAppStore.setState({ client: makeHub(status({ running: true, agent_running: true })) })
    renderSheet()
    await screen.findByText('Working')
    expect(screen.getByRole('button', { name: 'Stop' })).toBeInTheDocument()
    expect(screen.getByRole('button', { name: 'Restart' })).toBeInTheDocument()
    expect(screen.getByText('Danger zone').closest('details')).not.toHaveAttribute('open')
    expect(screen.getByRole('button', { name: 'Reset chamber…' })).toBeInTheDocument()
    expect(screen.queryByRole('button', { name: 'Start' })).toBeNull()
    expect(screen.queryByRole('button', { name: 'Archive' })).toBeNull()
  })

  test('an archived chamber offers Unarchive in the top strip and Delete chamber in Danger zone', async () => {
    renderSheet(true)
    await screen.findByText('Archived')
    expect(screen.getByRole('button', { name: 'Unarchive' })).toBeInTheDocument()
    for (const name of ['Start', 'Stop', 'Restart', 'Archive', 'Reset chamber…']) {
      expect(screen.queryByRole('button', { name })).toBeNull()
    }
    expect(screen.getByText('Danger zone').closest('details')).not.toHaveAttribute('open')
    expect(screen.getByRole('button', { name: 'Delete chamber…' })).toBeInTheDocument()
  })

  test('Start posts start, re-reads status, and shows what the hub said', async () => {
    const hub = useAppStore.getState().client as HubClient
    const refetch = deferred<ChamberStatus>()
    renderSheet()
    await screen.findByText('Stopped')
    vi.mocked(hub.chamberStatus).mockReturnValue(refetch.promise)
    await userEvent.click(screen.getByRole('button', { name: 'Start' }))
    expect(hub.lifecycle).toHaveBeenCalledWith('cham-a', 'start')
    // No optimistic UI: the POST has already answered, but until the refetch
    // does the pill still reports what the hub last said.
    await waitFor(() => expect(hub.chamberStatus).toHaveBeenCalledTimes(2))
    expect(screen.getByText('Stopped')).toBeInTheDocument()
    expect(screen.queryByRole('status')).toBeNull()
    refetch.resolve(status({ running: true, agent_running: true }))
    expect(await screen.findByText('Working')).toBeInTheDocument()
    expect(screen.getByRole('status')).toHaveTextContent('Started')
  })

  test('the lifecycle buttons are disabled while an action is in flight', async () => {
    const hub = useAppStore.getState().client as HubClient
    const posted = deferred<{ ok: boolean; message: string }>()
    vi.mocked(hub.lifecycle).mockReturnValue(posted.promise)
    renderSheet()
    await screen.findByText('Stopped')
    await userEvent.click(screen.getByRole('button', { name: 'Start' }))
    for (const name of ['Start', 'Archive', 'Reset chamber…']) {
      expect(screen.getByRole('button', { name })).toBeDisabled()
    }
    posted.resolve({ ok: true, message: 'Started' })
    expect(await screen.findByRole('status')).toHaveTextContent('Started')
    expect(screen.getByRole('button', { name: 'Start' })).toBeEnabled()
  })

  test('a message-less response falls back to the action word', async () => {
    const hub = useAppStore.getState().client as HubClient
    vi.mocked(hub.lifecycle).mockResolvedValue({ ok: true, message: '' })
    renderSheet()
    await screen.findByText('Stopped')
    await userEvent.click(screen.getByRole('button', { name: 'Archive' }))
    expect(await screen.findByRole('status')).toHaveTextContent('archived')
  })

  test('an ok:false response is shown as an error and the buttons come back', async () => {
    const hub = useAppStore.getState().client as HubClient
    vi.mocked(hub.lifecycle).mockRejectedValue(
      new ApiError(200, 'Unarchive the chamber before launching it', true),
    )
    renderSheet()
    await screen.findByText('Stopped')
    await userEvent.click(screen.getByRole('button', { name: 'Start' }))
    expect(await screen.findByRole('alert')).toHaveTextContent(
      'Unarchive the chamber before launching it',
    )
    expect(screen.getByRole('button', { name: 'Start' })).toBeEnabled()
  })

  test('a refusal outlives the status events that keep arriving', async () => {
    const hub = useAppStore.getState().client as HubClient
    vi.mocked(hub.lifecycle).mockRejectedValue(
      new ApiError(200, 'Unarchive the chamber before launching it', true),
    )
    renderSheet()
    await screen.findByText('Stopped')
    await userEvent.click(screen.getByRole('button', { name: 'Start' }))
    await screen.findByRole('alert')
    // The hub emits `status` every few seconds while a session runs; a
    // successful refetch must not quietly erase what the refusal said.
    emitChamberEvent({ type: 'status', chamberId: 'cham-a' })
    await settle()
    expect(hub.chamberStatus).toHaveBeenCalledTimes(3)
    expect(screen.getByRole('alert')).toHaveTextContent(
      'Unarchive the chamber before launching it',
    )
  })

  test('Reset chamber asks first with full history-archive warning on v1 and permanent-delete warning on v2', async () => {
    const hub = useAppStore.getState().client as HubClient
    const { unmount } = renderSheet()
    await screen.findByText('Stopped')
    await userEvent.click(screen.getByText('Danger zone'))
    await userEvent.click(screen.getByRole('button', { name: 'Reset chamber…' }))
    expect(hub.lifecycle).not.toHaveBeenCalled()
    expect(
      screen.getByText(
        /Stops the chamber and archives all messages, call history, notes, todos, and logs/,
      ),
    ).toBeInTheDocument()
    await userEvent.click(screen.getByRole('button', { name: 'Reset alpha' }))
    expect(hub.lifecycle).toHaveBeenCalledWith('cham-a', 'reset')
    unmount()

    const v2Hub = makeHub(status({ instructions_content: '', instructions_editable: true }))
    useAppStore.setState({ client: v2Hub })
    renderSheet()
    await screen.findByText('Stopped')
    await userEvent.click(screen.getByText('Danger zone'))
    await userEvent.click(screen.getByRole('button', { name: 'Reset chamber…' }))
    expect(
      screen.getByText(
        /permanently clears all messages, call history, todos, visitor feedback, and logs/,
      ),
    ).toBeInTheDocument()
  })

  test('Stop asks first when the agent is actively working, but stops immediately when asleep', async () => {
    const workingHub = makeHub(status({ running: true, agent_running: true }))
    useAppStore.setState({ client: workingHub })
    const { unmount } = renderSheet()
    await screen.findByText('Working')
    await userEvent.click(screen.getByRole('button', { name: 'Stop' }))
    expect(workingHub.lifecycle).not.toHaveBeenCalled()
    expect(screen.getByText(/while the agent is working/i)).toBeInTheDocument()
    await userEvent.click(screen.getByRole('button', { name: 'Stop alpha' }))
    expect(workingHub.lifecycle).toHaveBeenCalledWith('cham-a', 'stop')
    unmount()

    const asleepHub = makeHub(status({ running: true, agent_running: false }))
    useAppStore.setState({ client: asleepHub })
    renderSheet()
    await screen.findByText('Asleep')
    await userEvent.click(screen.getByRole('button', { name: 'Stop' }))
    expect(asleepHub.lifecycle).toHaveBeenCalledWith('cham-a', 'stop')
  })

  test('cancelling the reset confirm posts nothing', async () => {
    const hub = useAppStore.getState().client as HubClient
    renderSheet()
    await screen.findByText('Stopped')
    await userEvent.click(screen.getByText('Danger zone'))
    await userEvent.click(screen.getByRole('button', { name: 'Reset chamber…' }))
    await userEvent.click(screen.getByRole('button', { name: 'Cancel' }))
    expect(hub.lifecycle).not.toHaveBeenCalled()
    expect(screen.queryByText(/archives all messages/)).toBeNull()
  })

  test('Delete chamber asks first, adapts copy for external chambers, prunes the store, and closes', async () => {
    const hub = makeHub(status({ managed_by_hub: true }))
    useAppStore.setState({
      client: hub,
      chambers: [
        {
          id: 'cham-a',
          name: 'alpha',
          running: false,
          agentRunning: false,
          nextWakeDisplay: null,
          completed: false,
          archived: false,
          hasOpenQuestion: false,
        },
      ],
      view: { name: 'conversation', chamberId: 'cham-a' },
    })
    const onClose = vi.fn()
    render(
      <ControlsSheet chamberId="cham-a" chamberName="alpha" archived={false} onClose={onClose} />,
    )
    await screen.findByText('Stopped')
    await userEvent.click(screen.getByText('Danger zone'))
    await userEvent.click(screen.getByRole('button', { name: 'Delete chamber…' }))
    expect(hub.lifecycle).not.toHaveBeenCalled()
    expect(screen.getByText(/Delete alpha permanently\?/)).toBeInTheDocument()
    await userEvent.click(screen.getByRole('button', { name: 'Delete alpha' }))
    expect(hub.lifecycle).toHaveBeenCalledWith('cham-a', 'delete')
    await waitFor(() => expect(onClose).toHaveBeenCalledTimes(1))
    expect(useAppStore.getState().chambers).toEqual([])
    expect(useAppStore.getState().view).toEqual({ name: 'projects' })
    // Deleting must not trigger a post-delete GET /status (which would 404).
    expect(hub.chamberStatus).toHaveBeenCalledTimes(1)
  })

  test('Delete chamber explains files are kept for external chambers and disables while in a call', async () => {
    useAppStore.setState({
      client: makeHub(status({ managed_by_hub: false })),
      activeCallChamberId: 'cham-a',
    })
    renderSheet()
    await screen.findByText('Stopped')
    await userEvent.click(screen.getByText('Danger zone'))
    expect(screen.getByRole('button', { name: 'Delete chamber…' })).toBeDisabled()

    act(() => {
      useAppStore.setState({ activeCallChamberId: null })
    })
    const delBtn = screen.getByRole('button', { name: 'Delete chamber…' })
    expect(delBtn).toBeEnabled()
    await userEvent.click(delBtn)
    expect(screen.getByText(/Files on disk are kept/)).toBeInTheDocument()
  })

  test('a 401 from an action stays silent — the client already signed out', async () => {
    const hub = useAppStore.getState().client as HubClient
    vi.mocked(hub.lifecycle).mockRejectedValue(new ApiError(401, 'HTTP 401'))
    renderSheet()
    await screen.findByText('Stopped')
    await userEvent.click(screen.getByRole('button', { name: 'Start' }))
    await waitFor(() => expect(hub.lifecycle).toHaveBeenCalled())
    expect(screen.queryByRole('alert')).toBeNull()
  })

  test('a transport failure is reported as one, not as words the hub never said', async () => {
    const hub = useAppStore.getState().client as HubClient
    vi.mocked(hub.lifecycle).mockRejectedValue(new ApiError(502, 'HTTP 502'))
    renderSheet()
    await screen.findByText('Stopped')
    await userEvent.click(screen.getByRole('button', { name: 'Start' }))
    expect(await screen.findByRole('alert')).toHaveTextContent(
      /Could not start alpha\. Check your connection/,
    )
  })
})

test('a status event for this chamber re-reads the detail', async () => {
  const hub = useAppStore.getState().client as HubClient
  renderSheet()
  await screen.findByText('Stopped')
  vi.mocked(hub.chamberStatus).mockResolvedValue(status({ running: true, agent_running: true }))
  emitChamberEvent({ type: 'status', chamberId: 'cham-a' })
  expect(await screen.findByText('Working')).toBeInTheDocument()
  expect(hub.chamberStatus).toHaveBeenCalledTimes(2)
})

test('a status event for another chamber is ignored', async () => {
  const hub = useAppStore.getState().client as HubClient
  renderSheet()
  await screen.findByText('Stopped')
  emitChamberEvent({ type: 'status', chamberId: 'cham-b' })
  await settle()
  expect(hub.chamberStatus).toHaveBeenCalledTimes(1)
  // …while the subscription is genuinely live: our own chamber still lands.
  emitChamberEvent({ type: 'status', chamberId: 'cham-a' })
  await settle()
  expect(hub.chamberStatus).toHaveBeenCalledTimes(2)
})

test('closing the sheet unsubscribes from its chamber', async () => {
  const hub = useAppStore.getState().client as HubClient
  const { unmount } = renderSheet()
  await screen.findByText('Stopped')
  unmount()
  emitChamberEvent({ type: 'status', chamberId: 'cham-a' })
  await settle()
  expect(hub.chamberStatus).toHaveBeenCalledTimes(1)
})

test('a failed status load stays inline in the sheet', async () => {
  const hub = useAppStore.getState().client as HubClient
  vi.mocked(hub.chamberStatus).mockRejectedValue(new ApiError(500, 'HTTP 500'))
  renderSheet()
  expect(await screen.findByRole('alert')).toHaveTextContent(
    'Could not load alpha. Check your connection and try again.',
  )
  expect(screen.getByRole('dialog', { name: 'Chamber controls' })).toBeInTheDocument()
})

describe('detail sections', () => {
  /** Workspace focuses on Todos and Feedback; Settings holds agent selection,
   * standing instructions (AGENTS.md), and maintainer diagnostics (agent.log). */
  const open = (name: 'Workspace' | 'Settings') =>
    userEvent.click(screen.getByRole('button', { name: new RegExp(`^${name}`) }))
  const selectTab = (name: 'Todos' | 'Feedback') =>
    userEvent.click(screen.getByRole('tab', { name }))
  const closeTop = () => userEvent.click(screen.getAllByRole('button', { name: /close/i }).at(-1)!)

  test('Workspace starts closed and Todos fetches when Workspace opens', async () => {
    const hub = makeHub()
    vi.spyOn(hub, 'chamberTodos').mockResolvedValue([])
    useAppStore.setState({ client: hub })
    renderSheet()
    await screen.findByText('Stopped')
    expect(hub.chamberTodos).not.toHaveBeenCalled()
    await open('Workspace')
    await waitFor(() => expect(hub.chamberTodos).toHaveBeenCalledTimes(1))
  })

  test('Workspace exposes only Todos and Feedback (no Notes tab), while Instructions and Diagnostics live under Settings', async () => {
    useAppStore.setState({
      client: makeHub(
        status({
          plan_html: '<p>the instructions</p>',
          instructions_html: '<p>the instructions</p>',
          notes_html: '<p>retired notes</p>',
          log_tail: 'boot line one',
        }),
      ),
    })
    renderSheet()
    await screen.findByText('Stopped')

    await open('Workspace')
    expect(screen.getByRole('dialog', { name: /alpha Workspace/ })).toBeInTheDocument()
    expect(screen.queryByRole('tab', { name: 'Notes' })).toBeNull()
    expect(screen.queryByRole('tab', { name: 'Plan' })).toBeNull()
    expect(screen.queryByRole('tab', { name: 'Log' })).toBeNull()
    expect(await screen.findByText('No todos in this chamber.')).toBeInTheDocument()

    await selectTab('Feedback')
    expect(await screen.findByText('No visitor feedback yet.')).toBeInTheDocument()

    await closeTop()
    await open('Settings')
    await userEvent.click(screen.getByRole('button', { name: /Instructions \(AGENTS\.md\)/ }))
    expect(await screen.findByText('the instructions')).toBeInTheDocument()

    await closeTop()
    await userEvent.click(screen.getByRole('button', { name: /Diagnostics \(agent\.log\)/ }))
    expect(await screen.findByText(/boot line one/)).toBeInTheDocument()
    expect(screen.getByText('Session #7')).toBeInTheDocument()
  })

  test('open_feedback_count defaults Workspace to Feedback tab and renders feedback badge', async () => {
    useAppStore.setState({
      client: makeHub(status({ open_feedback_count: 3 })),
    })
    renderSheet()
    await screen.findByText('Stopped')
    expect(screen.getByText('3 feedback')).toBeInTheDocument()
    await open('Workspace')
    expect(screen.getByRole('tab', { name: /Feedback/ })).toHaveAttribute('aria-selected', 'true')
  })

  test('closing Workspace returns to ControlsSheet with actions reachable again', async () => {
    useAppStore.setState({
      client: makeHub(status()),
    })
    renderSheet()
    await screen.findByText('Stopped')
    await open('Workspace')
    expect(await screen.findByText('No todos in this chamber.')).toBeInTheDocument()
    await closeTop()
    expect(screen.queryByText('No todos in this chamber.')).toBeNull()
    expect(screen.getByRole('button', { name: 'Start' })).toBeInTheDocument()
  })

  test('escape closes the detail, not the whole stack', async () => {
    const onClose = vi.fn()
    useAppStore.setState({ client: makeHub(status()) })
    render(
      <ControlsSheet chamberId="cham-a" chamberName="alpha" archived={false} onClose={onClose} />,
    )
    await screen.findByText('Stopped')
    await open('Workspace')
    await screen.findByText('No todos in this chamber.')
    await userEvent.keyboard('{Escape}')
    expect(screen.queryByText('No todos in this chamber.')).toBeNull()
    expect(onClose).not.toHaveBeenCalled()
    expect(screen.getByRole('button', { name: 'Start' })).toBeInTheDocument()
  })

  test('the Settings section is wired to this chamber and hides internal watch_dirs', async () => {
    const hub = makeHub(
      status({
        has_config: true,
        config_agent: 'claude',
        settings_rows: [
          { key: 'agent', value: 'claude', kind: 'scalar' },
          { key: 'watch_dirs', value: '["messages/inbox"]', kind: 'scalar' },
          { key: 'provider', value: 'anthropic · env: ANTHROPIC_API_KEY', kind: 'section' },
        ],
      }),
    )
    useAppStore.setState({ client: hub })
    renderSheet()
    await screen.findByText('Stopped')
    await open('Settings')
    expect(await screen.findByRole('combobox', { name: 'Agent' })).toHaveValue('claude')
    expect(screen.getByText('anthropic · env: ANTHROPIC_API_KEY')).toBeInTheDocument()
    expect(screen.queryByText('["messages/inbox"]')).toBeNull()
  })

  test('there is no Sync section', async () => {
    renderSheet()
    await screen.findByText('Stopped')
    expect(screen.queryByRole('button', { name: /^Sync/ })).toBeNull()
  })

  test('empty instructions say AGENTS.md is missing under Settings', async () => {
    useAppStore.setState({ client: makeHub(status({ plan_html: '', instructions_html: '' })) })
    renderSheet()
    await screen.findByText('Stopped')
    await open('Settings')
    await userEvent.click(screen.getByRole('button', { name: /Instructions \(AGENTS\.md\)/ }))
    expect(await screen.findByText('No AGENTS.md in this chamber.')).toBeInTheDocument()
  })
})

/**
 * The sheet under a real `HubRouter`, which is the only client app mode has.
 * Everything here is chamber-scoped, so every call has to reach the hub the
 * chamber key names — and no other hub the app happens to remember.
 */
describe('app mode', () => {
  const hubA = makeHubAccount({
    url: 'http://a.local:1', token: 'ta', trust: { kind: 'plain-http' },
  })
  const hubB = makeHubAccount({
    url: 'http://b.local:2', token: 'tb', trust: { kind: 'plain-http' },
  })
  const keyA = chamberKey(hubA.id, 'cham-a')

  /** Both hubs behind one router over a fetch that records which host each
   * request actually reached. Returns that log. */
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

  function renderAppSheet() {
    return render(
      <ControlsSheet chamberId={keyA} chamberName="alpha" archived={false} onClose={() => {}} />,
    )
  }

  /** Each detail opens a sheet of its own, listed by a row underneath. */
  const openDetail = (name: string) =>
    userEvent.click(screen.getByRole('button', { name: new RegExp(`^${name}`) }))

  test('the status load reaches the hub the chamber key names', async () => {
    const calls = enterAppMode(status({ running: true, agent_running: true, next_wake: 'in 2 h' }))
    renderAppSheet()
    expect(await screen.findByText('Working')).toBeInTheDocument()
    expect(screen.getByText('in 2 h')).toBeInTheDocument()
    expect(calls).toContain('GET http://a.local:1/api/chambers/cham-a/status')
    expect(calls.some((c) => c.includes('b.local'))).toBe(false)
  })

  test('a lifecycle action posts to that hub and re-reads its status', async () => {
    const calls = enterAppMode()
    renderAppSheet()
    await screen.findByText('Stopped')
    await userEvent.click(screen.getByRole('button', { name: 'Start' }))
    expect(await screen.findByText('Started')).toBeInTheDocument()
    expect(calls).toContain('POST http://a.local:1/api/chambers/cham-a/start')
    expect(calls.filter((c) => c.endsWith('/api/chambers/cham-a/status'))).toHaveLength(2)
  })

  test('the detail sheets are live too — todos, instructions and settings all load', async () => {
    const calls = enterAppMode(
      status({
        plan_html: '<p>the plan</p>',
        plan_content: 'the plan',
        has_config: true,
        config_agent: 'claude',
        settings_rows: [{ key: 'watch_dirs', value: '["messages/inbox"]', kind: 'scalar' }],
      }),
    )
    renderAppSheet()
    await screen.findByText('Stopped')

    await openDetail('Workspace')
    expect(await screen.findByText('sweep the decoders')).toBeInTheDocument()
    expect(calls).toContain('GET http://a.local:1/api/chambers/cham-a/todos')

    await userEvent.click(screen.getAllByRole('button', { name: /close/i }).at(-1)!)
    await openDetail('Settings')
    const agent = await screen.findByRole('combobox', { name: 'Agent' })
    expect(agent).toHaveValue('claude')
    expect(agent).toBeEnabled()
    await userEvent.click(screen.getByRole('button', { name: /Instructions \(plan\.md\)/ }))
    expect(await screen.findByRole('button', { name: /Edit instructions/ })).toBeInTheDocument()
  })

  test('saving instructions and changing the agent both write to that hub', async () => {
    const calls = enterAppMode(
      status({ plan_content: 'old brief', has_config: true, config_agent: 'claude' }),
    )
    renderAppSheet()
    await screen.findByText('Stopped')

    await openDetail('Settings')
    await userEvent.click(screen.getByRole('button', { name: /Instructions \(plan\.md\)/ }))
    await userEvent.click(await screen.findByRole('button', { name: /Edit instructions/ }))
    await userEvent.click(screen.getByRole('button', { name: /Save instructions/ }))
    await waitFor(() =>
      expect(calls).toContain('PUT http://a.local:1/api/chambers/cham-a/instructions'),
    )

    await userEvent.click(screen.getAllByRole('button', { name: /close/i }).at(-1)!)
    await userEvent.selectOptions(await screen.findByRole('combobox', { name: 'Agent' }), 'pi')
    await waitFor(() => expect(calls).toContain('POST http://a.local:1/api/chambers/cham-a/agent'))
    expect(calls.some((c) => c.includes('b.local'))).toBe(false)
  })
})

describe('Instructions safety guards', () => {
  test('closing Instructions sheet while dirty prompts to discard unsaved edits', async () => {
    useAppStore.setState({
      client: makeHub(
        status({
          plan_content: 'original plan',
          plan_html: '<p>original plan</p>',
          instructions_content: 'original plan',
          instructions_html: '<p>original plan</p>',
        }),
      ),
    })
    renderSheet()
    await screen.findByText('Stopped')

    await userEvent.click(screen.getByRole('button', { name: /^Settings/ }))
    await userEvent.click(screen.getByRole('button', { name: /Instructions \(AGENTS\.md\)/ }))
    await userEvent.click(await screen.findByRole('button', { name: /Edit instructions/ }))
    const editor = screen.getByRole('textbox', { name: 'Instructions markdown' })
    await userEvent.type(editor, ' + unsaved edit')

    // Trying to close while dirty prompts instead of silently discarding edits.
    await userEvent.click(screen.getAllByRole('button', { name: /close/i }).at(-1)!)
    expect(screen.getByText('Discard unsaved changes to AGENTS.md?')).toBeInTheDocument()

    // Keep editing preserves the draft.
    await userEvent.click(screen.getByRole('button', { name: 'Keep editing' }))
    expect(screen.getByRole('textbox', { name: 'Instructions markdown' })).toHaveValue(
      'original plan + unsaved edit',
    )

    // Trying to close again and confirming Discard closes cleanly back to Settings.
    await userEvent.click(screen.getAllByRole('button', { name: /close/i }).at(-1)!)
    await userEvent.click(screen.getByRole('button', { name: 'Discard' }))
    expect(screen.queryByRole('textbox', { name: 'Instructions markdown' })).toBeNull()
  })

  test('switching chamberId resets Instructions draft so chamber A text can never save into chamber B', async () => {
    const hub = makeHub(
      status({
        plan_content: 'plan A',
        plan_html: '<p>plan A</p>',
        instructions_content: 'plan A',
        instructions_html: '<p>plan A</p>',
      }),
    )
    const saveSpy = vi.spyOn(hub, 'setChamberInstructions')
    useAppStore.setState({ client: hub })
    const { rerender } = render(
      <ControlsSheet chamberId="cham-a" chamberName="alpha" archived={false} onClose={() => {}} />,
    )
    await screen.findByText('Stopped')
    await userEvent.click(screen.getByRole('button', { name: /^Settings/ }))
    await userEvent.click(screen.getByRole('button', { name: /Instructions \(AGENTS\.md\)/ }))
    await userEvent.click(await screen.findByRole('button', { name: /Edit instructions/ }))
    await userEvent.type(screen.getByRole('textbox', { name: 'Instructions markdown' }), ' secret-A')

    vi.mocked(hub.chamberStatus).mockResolvedValue(
      status({
        plan_content: 'plan B',
        plan_html: '<p>plan B</p>',
        instructions_content: 'plan B',
        instructions_html: '<p>plan B</p>',
      }),
    )
    rerender(
      <ControlsSheet chamberId="cham-b" chamberName="beta" archived={false} onClose={() => {}} />,
    )
    await waitFor(() => expect(screen.queryByDisplayValue(/secret-A/)).toBeNull())
    expect(saveSpy).not.toHaveBeenCalled()
  })
})
