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
  test('a stopped chamber offers Launch, Archive and Reset', async () => {
    renderSheet()
    await screen.findByText('Stopped')
    expect(screen.getByRole('button', { name: 'Launch' })).toBeInTheDocument()
    expect(screen.getByRole('button', { name: 'Archive' })).toBeInTheDocument()
    expect(screen.getByRole('button', { name: 'Reset…' })).toBeInTheDocument()
    expect(screen.queryByRole('button', { name: 'Stop' })).toBeNull()
  })

  test('a running chamber offers Stop, Restart and Reset', async () => {
    useAppStore.setState({ client: makeHub(status({ running: true, agent_running: true })) })
    renderSheet()
    await screen.findByText('Working')
    expect(screen.getByRole('button', { name: 'Stop' })).toBeInTheDocument()
    expect(screen.getByRole('button', { name: 'Restart' })).toBeInTheDocument()
    expect(screen.getByRole('button', { name: 'Reset…' })).toBeInTheDocument()
    expect(screen.queryByRole('button', { name: 'Launch' })).toBeNull()
    expect(screen.queryByRole('button', { name: 'Archive' })).toBeNull()
  })

  test('an archived chamber offers Unarchive and nothing else', async () => {
    renderSheet(true)
    await screen.findByText('Archived')
    expect(screen.getByRole('button', { name: 'Unarchive' })).toBeInTheDocument()
    for (const name of ['Launch', 'Stop', 'Restart', 'Archive', 'Reset…']) {
      expect(screen.queryByRole('button', { name })).toBeNull()
    }
  })

  test('Launch posts start, re-reads status, and shows what the hub said', async () => {
    const hub = useAppStore.getState().client as HubClient
    const refetch = deferred<ChamberStatus>()
    renderSheet()
    await screen.findByText('Stopped')
    vi.mocked(hub.chamberStatus).mockReturnValue(refetch.promise)
    await userEvent.click(screen.getByRole('button', { name: 'Launch' }))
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
    await userEvent.click(screen.getByRole('button', { name: 'Launch' }))
    for (const name of ['Launch', 'Archive', 'Reset…']) {
      expect(screen.getByRole('button', { name })).toBeDisabled()
    }
    posted.resolve({ ok: true, message: 'Started' })
    expect(await screen.findByRole('status')).toHaveTextContent('Started')
    expect(screen.getByRole('button', { name: 'Launch' })).toBeEnabled()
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
    await userEvent.click(screen.getByRole('button', { name: 'Launch' }))
    expect(await screen.findByRole('alert')).toHaveTextContent(
      'Unarchive the chamber before launching it',
    )
    expect(screen.getByRole('button', { name: 'Launch' })).toBeEnabled()
  })

  test('a refusal outlives the status events that keep arriving', async () => {
    const hub = useAppStore.getState().client as HubClient
    vi.mocked(hub.lifecycle).mockRejectedValue(
      new ApiError(200, 'Unarchive the chamber before launching it', true),
    )
    renderSheet()
    await screen.findByText('Stopped')
    await userEvent.click(screen.getByRole('button', { name: 'Launch' }))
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

  test('Reset asks first and only then posts', async () => {
    const hub = useAppStore.getState().client as HubClient
    renderSheet()
    await screen.findByText('Stopped')
    await userEvent.click(screen.getByRole('button', { name: 'Reset…' }))
    expect(hub.lifecycle).not.toHaveBeenCalled()
    expect(
      screen.getByText(
        'Reset alpha? The session state and log are archived and the chamber starts fresh.',
      ),
    ).toBeInTheDocument()
    await userEvent.click(screen.getByRole('button', { name: 'Reset alpha' }))
    expect(hub.lifecycle).toHaveBeenCalledWith('cham-a', 'reset')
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
    await userEvent.click(screen.getByRole('button', { name: 'Reset…' }))
    await userEvent.click(screen.getByRole('button', { name: 'Cancel' }))
    expect(hub.lifecycle).not.toHaveBeenCalled()
    expect(screen.queryByText(/starts fresh/)).toBeNull()
  })

  test('a 401 from an action stays silent — the client already signed out', async () => {
    const hub = useAppStore.getState().client as HubClient
    vi.mocked(hub.lifecycle).mockRejectedValue(new ApiError(401, 'HTTP 401'))
    renderSheet()
    await screen.findByText('Stopped')
    await userEvent.click(screen.getByRole('button', { name: 'Launch' }))
    await waitFor(() => expect(hub.lifecycle).toHaveBeenCalled())
    expect(screen.queryByRole('alert')).toBeNull()
  })

  test('a transport failure is reported as one, not as words the hub never said', async () => {
    const hub = useAppStore.getState().client as HubClient
    vi.mocked(hub.lifecycle).mockRejectedValue(new ApiError(502, 'HTTP 502'))
    renderSheet()
    await screen.findByText('Stopped')
    await userEvent.click(screen.getByRole('button', { name: 'Launch' }))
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
  /** Each detail opens a sheet of its own, listed by a row in the controls
   * sheet underneath. */
  const open = (name: string) => userEvent.click(screen.getByRole('button', { name: new RegExp(`^${name}`) }))
  const closeTop = () => userEvent.click(screen.getAllByRole('button', { name: /close/i }).at(-1)!)

  test('every section starts closed, and opening one fetches once', async () => {
    // Closed by default: the state and the actions are what the sheet is
    // opened for, and a closed section costs no request at all.
    const hub = makeHub()
    vi.spyOn(hub, 'chamberTodos').mockResolvedValue([])
    useAppStore.setState({ client: hub })
    renderSheet()
    await screen.findByText('Stopped')
    expect(hub.chamberTodos).not.toHaveBeenCalled()
    await open('Todos')
    await waitFor(() => expect(hub.chamberTodos).toHaveBeenCalledTimes(1))
  })

  test('Plan and Notes render their status HTML with their own empty copy', async () => {
    useAppStore.setState({
      client: makeHub(status({ plan_html: '<p>the plan</p>', notes_html: '' })),
    })
    renderSheet()
    await screen.findByText('Stopped')

    await open('Plan')
    expect(await screen.findByText('the plan')).toBeInTheDocument()

    await open('Notes')
    expect(await screen.findByText('No NOTES.md in this chamber.')).toBeInTheDocument()
  })

  test('a detail opens over the controls and closing returns to them', async () => {
    useAppStore.setState({
      client: makeHub(status({ plan_html: '<p>the plan</p>', notes_html: '<p>the notes</p>' })),
    })
    renderSheet()
    await screen.findByText('Stopped')
    await open('Plan')
    // Its own dialog, named for what it is reading, over the one that listed it.
    expect(await screen.findByText('the plan')).toBeInTheDocument()
    expect(screen.getByRole('dialog', { name: /alpha Plan/ })).toBeInTheDocument()
    await closeTop()
    expect(screen.queryByText('the plan')).toBeNull()
    // Back on the controls, with the actions reachable again.
    expect(screen.getByRole('button', { name: 'Launch' })).toBeInTheDocument()
    await open('Notes')
    expect(await screen.findByText('the notes')).toBeInTheDocument()
  })

  test('escape closes the detail, not the whole stack', async () => {
    // Both sheets listen on the document; one keypress must not take both.
    const onClose = vi.fn()
    useAppStore.setState({ client: makeHub(status({ plan_html: '<p>the plan</p>' })) })
    render(
      <ControlsSheet chamberId="cham-a" chamberName="alpha" archived={false} onClose={onClose} />,
    )
    await screen.findByText('Stopped')
    await open('Plan')
    await screen.findByText('the plan')
    await userEvent.keyboard('{Escape}')
    expect(screen.queryByText('the plan')).toBeNull()
    expect(onClose).not.toHaveBeenCalled()
    expect(screen.getByRole('button', { name: 'Launch' })).toBeInTheDocument()
  })

  test('the Settings and Log sections are wired to this chamber', async () => {
    const hub = makeHub(
      status({
        log_tail: 'boot line one',
        has_config: true,
        config_agent: 'claude',
        settings_rows: [
          { key: 'agent', value: 'claude', kind: 'scalar' },
          { key: 'watch_dirs', value: '["messages/inbox"]', kind: 'scalar' },
        ],
      }),
    )
    useAppStore.setState({ client: hub })
    renderSheet()
    await screen.findByText('Stopped')
    await open('Log')
    expect(await screen.findByText(/boot line one/)).toBeInTheDocument()
    // The Log sheet is where the session number lives now.
    expect(screen.getByText('Session #7')).toBeInTheDocument()
    await open('Settings')
    // The runner is the dropdown; the read-only rows carry the rest of the file.
    expect(await screen.findByRole('combobox', { name: 'Agent' })).toHaveValue('claude')
    expect(screen.getByText('["messages/inbox"]')).toBeInTheDocument()
  })

  test('there is no Sync section', async () => {
    renderSheet()
    await screen.findByText('Stopped')
    expect(screen.queryByRole('button', { name: /^Sync/ })).toBeNull()
  })

  test('an empty plan says which file is missing', async () => {
    useAppStore.setState({ client: makeHub(status({ plan_html: '' })) })
    renderSheet()
    await screen.findByText('Stopped')
    await open('Plan')
    expect(await screen.findByText('No plan.md in this chamber.')).toBeInTheDocument()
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
    // The hub id is the router's routing key; the hub itself only ever sees
    // the plain chamber id.
    expect(calls).toContain('GET http://a.local:1/api/chambers/cham-a/status')
    expect(calls.some((c) => c.includes('b.local'))).toBe(false)
  })

  test('a lifecycle action posts to that hub and re-reads its status', async () => {
    const calls = enterAppMode()
    renderAppSheet()
    await screen.findByText('Stopped')
    await userEvent.click(screen.getByRole('button', { name: 'Launch' }))
    expect(await screen.findByText('Started')).toBeInTheDocument()
    expect(calls).toContain('POST http://a.local:1/api/chambers/cham-a/start')
    expect(calls.filter((c) => c.endsWith('/api/chambers/cham-a/status'))).toHaveLength(2)
  })

  test('the detail sheets are live too — todos, plan and cryo.toml all load', async () => {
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

    await openDetail('Todos')
    expect(await screen.findByText('sweep the decoders')).toBeInTheDocument()
    expect(calls).toContain('GET http://a.local:1/api/chambers/cham-a/todos')

    await openDetail('Plan')
    // The edit affordance is the proof the tab found a client at all: it is
    // rendered only when one is reachable.
    expect(await screen.findByRole('button', { name: /Edit plan/ })).toBeInTheDocument()

    await openDetail('Settings')
    const agent = await screen.findByRole('combobox', { name: 'Agent' })
    expect(agent).toHaveValue('claude')
    expect(agent).toBeEnabled()
  })

  test('saving the plan and changing the agent both write to that hub', async () => {
    const calls = enterAppMode(
      status({ plan_content: 'old brief', has_config: true, config_agent: 'claude' }),
    )
    renderAppSheet()
    await screen.findByText('Stopped')

    await openDetail('Plan')
    await userEvent.click(await screen.findByRole('button', { name: /Edit plan/ }))
    await userEvent.click(screen.getByRole('button', { name: /Save plan/ }))
    await waitFor(() => expect(calls).toContain('POST http://a.local:1/api/chambers/cham-a/plan'))

    await userEvent.click(screen.getAllByRole('button', { name: /close/i }).at(-1)!)
    await openDetail('Settings')
    await userEvent.selectOptions(await screen.findByRole('combobox', { name: 'Agent' }), 'pi')
    await waitFor(() => expect(calls).toContain('POST http://a.local:1/api/chambers/cham-a/agent'))
    expect(calls.some((c) => c.includes('b.local'))).toBe(false)
  })
})

describe('PlanTab safety guards', () => {
  test('closing a dirty Plan detail sheet prompts to discard unsaved edits before closing', async () => {
    useAppStore.setState({
      client: makeHub(status({ plan_content: 'original plan', plan_html: '<p>original plan</p>' })),
    })
    renderSheet()
    await screen.findByText('Stopped')

    await userEvent.click(screen.getByRole('button', { name: /^Plan/ }))
    await userEvent.click(await screen.findByRole('button', { name: /Edit plan/ }))
    const editor = screen.getByRole('textbox', { name: 'Plan markdown' })
    await userEvent.type(editor, ' + unsaved edit')

    // Closing the Plan sheet via its Close button must prompt instead of losing edits.
    await userEvent.click(screen.getAllByRole('button', { name: /close/i }).at(-1)!)
    expect(screen.getByText('Discard unsaved changes to plan.md?')).toBeInTheDocument()

    // Keep editing preserves the draft and keeps the sheet open.
    await userEvent.click(screen.getByRole('button', { name: 'Keep editing' }))
    expect(screen.getByRole('textbox', { name: 'Plan markdown' })).toHaveValue(
      'original plan + unsaved edit',
    )

    // Trying again and confirming Discard closes the Plan sheet.
    await userEvent.click(screen.getAllByRole('button', { name: /close/i }).at(-1)!)
    await userEvent.click(screen.getByRole('button', { name: 'Discard' }))
    expect(screen.queryByRole('textbox', { name: 'Plan markdown' })).toBeNull()
  })

  test('switching chamberId resets PlanTab draft so chamber A text can never save into chamber B', async () => {
    const hub = makeHub(status({ plan_content: 'plan A', plan_html: '<p>plan A</p>' }))
    const saveSpy = vi.spyOn(hub, 'setChamberPlan')
    useAppStore.setState({ client: hub })
    const { rerender } = render(
      <ControlsSheet chamberId="cham-a" chamberName="alpha" archived={false} onClose={() => {}} />,
    )
    await screen.findByText('Stopped')
    await userEvent.click(screen.getByRole('button', { name: /^Plan/ }))
    await userEvent.click(await screen.findByRole('button', { name: /Edit plan/ }))
    await userEvent.type(screen.getByRole('textbox', { name: 'Plan markdown' }), ' secret-A')

    vi.mocked(hub.chamberStatus).mockResolvedValue(
      status({ plan_content: 'plan B', plan_html: '<p>plan B</p>' }),
    )
    rerender(
      <ControlsSheet chamberId="cham-b" chamberName="beta" archived={false} onClose={() => {}} />,
    )
    await waitFor(() => expect(screen.queryByDisplayValue(/secret-A/)).toBeNull())
    expect(saveSpy).not.toHaveBeenCalled()
  })
})
